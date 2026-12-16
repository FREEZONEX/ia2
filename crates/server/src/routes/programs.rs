//! Admit one run, replace the previous owner and retire the scanner.

use super::{language_job, owned_store, ProjectName, RunResponse};
use crate::error::ApiError;
use crate::events::AppEvent;
use crate::state::{AppState, RunOwner, RunningInfo, RunningProgram};
use axum::extract::State;
use axum::Json;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[cfg(test)]
use super::projects::stop_program_of;

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct StartResponse {
    pub ok: bool,
    pub run_id: String,
}

/// Body for /api/run. Two modes:
///
/// - `{}` (empty) — uses the project's `tasks.toml` as the schedule.
///   Runs every PROGRAM instance declared there. Used by the Tasks
///   pane's Run button and any agent that wants the production schedule.
///
/// - `{ "program": "<iec_name>" }` — ad-hoc single-PROGRAM run. The
///   server synthesizes a minimal schedule (one default task + one
///   instance of the named PROGRAM) without touching tasks.toml.
///   Used by the ProgramPane's Run button so "click Run while looking
///   at cascade_pid" runs cascade_pid, period — matching engineer
///   intuition even when tasks.toml schedules something else.
#[derive(Debug, Default, Deserialize, TS)]
#[ts(export)]
pub struct RunRequest {
    /// IEC POU identifier of the PROGRAM to run in ad-hoc mode. None =
    /// fall back to tasks.toml.
    #[serde(default)]
    pub program: Option<String>,
    /// Select a primary POU file. A file-scoped run includes valid
    /// declaration-only siblings and omits other PROGRAM files.
    /// Each VM exports only its own PROGRAM and global symbols.
    ///
    /// Ignored when `program` is None.
    #[serde(default)]
    pub file_path: Option<String>,
}

pub async fn run(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    body: Option<Json<RunRequest>>,
) -> Result<Json<StartResponse>, ApiError> {
    let stop_generation = state
        .stop_generation
        .load(std::sync::atomic::Ordering::SeqCst);
    let check_cancelled = || {
        if state.closing.is_cancelled() {
            return Err(ApiError::Conflict("server is shutting down".into()));
        }
        if state
            .stop_generation
            .load(std::sync::atomic::Ordering::SeqCst)
            != stop_generation
        {
            return Err(ApiError::Conflict("start cancelled by a later stop".into()));
        }
        Ok(())
    };
    check_cancelled()?;
    let req = body.map(|Json(b)| b).unwrap_or_default();
    // Starting a program IS driving the plant — an unattributed run
    // flashes the takeover overlay like any other mutating route.
    state.maybe_attribute_external(
        crate::runtime_routes::origin_of(&headers).as_deref(),
        "run".into(),
    );

    // Resolve and pin the open project in a single registry operation.
    let schedules = state.schedules.clone();
    let store = owned_store(&state, &project)?;
    let project_name = store.name().to_owned();
    let (store, prepared, info, layout, alarms) = language_job(move || -> Result<_, ApiError> {
        use ia2_engine::RunTarget;
        let target = match req.program.as_deref() {
            Some(name) => RunTarget::Program {
                name,
                file: req.file_path.as_deref(),
            },
            None => RunTarget::Scheduled,
        };
        let plan = schedules.prepare_run(store, target)?;
        let info = match (req.program, req.file_path) {
            (Some(program), Some(file_path)) => RunningInfo::Isolated { program, file_path },
            _ => RunningInfo::Scheduled {
                programs: plan
                    .tasks()
                    .programs
                    .iter()
                    .map(|p| p.program.clone())
                    .collect(),
            },
        };
        let path = plan
            .has_retain_identity()
            .then(|| plan.store().root().join("retain-state/retain.json"));
        let project = plan.bind(path);
        Ok((
            project.store,
            project.program,
            info,
            project.layout,
            project.alarms,
        ))
    })
    .await
    .map_err(ApiError::from)??;

    // One start at a time, held until the new run owns the slot: two
    // overlapping requests would otherwise both pass the wait below and both
    // spawn.
    let _start = state.run_gate.lock().await;

    // A close/reopen may reuse both the name and path while compile was
    // unlocked. Never stop an unrelated run on behalf of that stale request.
    state.projects.lock().check_open(&store)?;

    // Stopping returns at once, but the old run's scan thread then still
    // drives outputs safe and shuts its devices down. Starting the new run
    // meanwhile would have it connect to (or write to) devices the old run
    // is still tearing down, and the old run's shutdown could land after the
    // new run's first outputs. The same holds for a run that faulted: it left
    // the slot when the fault was reported, long before its teardown ended.
    {
        let mut slot = state.program.lock();
        check_cancelled()?;
        // Publish the vacancy immediately. The client may disconnect
        // during the drain, or the OS may refuse the next scan thread.
        if state.stop_current(&mut slot) {
            let _ = state.event_tx.send(AppEvent::Stopped);
        }
    }
    if let Err(busy) = state.wait_until_drained(state.run_handover_timeout).await {
        return Err(ApiError::Conflict(format!(
            "the previous run is still shutting down its devices ({busy} not finished after {} s); \
             nothing was started — retry once it has finished",
            state.run_handover_timeout.as_secs_f32()
        )));
    }

    // Stop is independent of the compile/drain gate. The final cancellation
    // check, spawn and registration must be indivisible with respect to Stop.
    let slot = state.program.lock();
    check_cancelled()?;
    let ia2_engine::StartedProgram { handle, snapshots } = prepared
        .start()
        .map_err(|e| ApiError::Unavailable(format!("cannot start scan thread: {e}")))?;
    let run_id = handle.run_id().to_owned();
    {
        let mut controls = state.operation_controls.lock();
        if let Some(operations) = handle.operations() {
            controls.insert(project_name.clone(), operations);
        } else {
            controls.remove(&project_name);
        }
    }
    launch_run(
        &state,
        slot,
        RunningProgram {
            project_name,
            handle,
            info,
            layout,
        },
        snapshots,
        alarms,
    );

    Ok(Json(StartResponse { ok: true, run_id }))
}

/// Surface a run's fault, if it has one: record `last_error`, release the
/// dead run's program slot, and emit `Error` + `Stopped`, so
/// `/api/runtime/status` and SSE watchers see the fault instead of a
/// forever-stale "running". The run is retired rather than forgotten: its
/// scan thread is still failsafing and shutting devices down, and the next
/// `POST /api/run` waits for that.
///
/// A stopped run can finish with an error. A closed or replaced run
/// cannot change the current project's error or emit events on its behalf.
fn settle_fault(state: &AppState, run: &ia2_engine::ProgramHandle) {
    let Some(msg) = run.fault() else { return };
    let mut slot = state.program.lock();
    let mut telemetry = state.telemetry_owner.write();
    let Some(owner) = telemetry
        .as_mut()
        .filter(|current| current.id == run.run_id())
    else {
        return;
    };
    if slot
        .as_ref()
        .is_some_and(|current| !current.handle.same_run(run))
    {
        return;
    }

    slot.take();
    state.retire(run.clone(), Some(owner));
    if owner.last_error.is_some() {
        return;
    }
    owner.fault_trace = run.fault_trace();
    owner.last_error = Some(msg.clone());
    state
        .run_epoch
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    state.last_snapshot.send_modify(|_| {});
    let _ = state.event_tx.send(AppEvent::Error(msg));
    let _ = state.event_tx.send(AppEvent::Stopped);
}

/// Make a freshly spawned run the server's running program: clear the
/// previous run's error, register it in the program slot with its
/// `info`, announce `Started`, then forward its snapshots to the caches
/// and SSE. The forwarder also surfaces the run's fault if it records
/// one.
fn launch_run(
    state: &AppState,
    mut slot: parking_lot::MutexGuard<'_, Option<RunningProgram>>,
    run: RunningProgram,
    mut rx: ia2_engine::SnapshotReceiver,
    alarms: ia2_engine::monitor::AlarmEngine,
) {
    let handle = &run.handle;
    let snapshot_event_tx = state.snapshot_event_tx.clone();
    let last_snapshot_cache = state.last_snapshot.clone();
    let snapshot_capacity = handle.snapshot_capacity();
    let historian = state.historian.clone();
    let alarm_engine = state.alarms.clone();
    let telemetry_owner = state.telemetry_owner.clone();
    let epoch = {
        let mut owner = telemetry_owner.write();
        let epoch = state
            .run_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        last_snapshot_cache.send_replace(Default::default());
        if owner
            .as_ref()
            .is_none_or(|old| old.project != run.project_name)
        {
            historian.clear();
        }
        historian.start_run(handle.run_id());
        *alarm_engine.lock() = alarms;
        let retain = handle.retain();
        state
            .retain_controls
            .lock()
            .insert(run.project_name.clone(), retain.clone());
        retain.supervise(alarm_engine.clone());
        *owner = Some(RunOwner::new(run.project_name.clone(), handle));
        epoch
    };
    let run_epoch = state.run_epoch.clone();
    let fault_state = state.clone();
    let fault_handle = handle.clone();
    let mut fault_rx = handle.fault_watch();
    let publisher = ia2_http::telemetry::Publisher::new(run.project_name.as_str().into());
    let forward = async move {
        // Forward snapshots until the run ends. "Ends" cannot be seen on
        // the broadcast stream alone — this task and the program slot both
        // hold ProgramHandle clones whose snapshot sender keeps the channel
        // open — so select on the fault watch too: it fires when the run
        // records a fault (a VM trap, a VM that failed to start, a panic),
        // and closes (Err) when the scan thread exits after a stop.
        loop {
            tokio::select! {
                res = rx.recv() => match res {
                    Ok(snap) => {
                        let _owner = telemetry_owner.read();
                        if run_epoch.load(std::sync::atomic::Ordering::SeqCst) != epoch {
                            break;
                        }
                        historian.note_snapshot(&snap);
                        alarm_engine
                            .lock()
                            .note_snapshot(&snap, ia2_engine::monitor::wall_now_us());
                        // The REST cache and all windows share one wire
                        // image, encoded lazily outside the monitor task.
                        let frame = publisher.frame(snap);
                        crate::state::SnapshotWindow::publish(
                            &last_snapshot_cache,
                            frame.clone(),
                            snapshot_capacity,
                        );
                        let _ = snapshot_event_tx.send((epoch, frame));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                        tracing::warn!(count, "IDE monitor missed snapshots after broadcast");
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                // `wait_for` (not `changed`) on purpose: it tests the
                // CURRENT value, so a trap that fires on the very first
                // scan — possibly before this task even started — still
                // resolves immediately. `changed()` would count that
                // early write as already-seen and sleep forever.
                res = fault_rx.wait_for(|f| f.is_some()) => {
                    let _ = res; // Ok = fault present; Err = clean exit
                    break;
                }
            }
        }
        // A clean stop leaves `fault()` empty (the stop handler already
        // cleared state and emitted Stopped). A VM trap / scan-thread
        // panic set it — and this task is the only one that notices.
        settle_fault(&fault_state, &fault_handle);
    };

    slot.replace(run);
    let _ = state.event_tx.send(AppEvent::Started);
    drop(slot);

    // Spawned only now, so that however soon the run faults (a VM can
    // fail to start before this function returns), the forwarder finds
    // it registered and its Error + Stopped follow Started. Spawned
    // first, it could act before the registration above and leave the
    // dead run reported as running.
    tokio::spawn(forward);
}

pub async fn stop(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    _body: axum::body::Bytes,
) -> Result<Json<RunResponse>, ApiError> {
    let target = crate::runtime_routes::RunTarget::for_stop(&headers)?;
    let mut slot = state.program.lock();
    if let Some(target) = target {
        // A scenario owns one start only. Its cleanup cannot cancel
        // another client's pending start, even during device teardown.
        target.check_owner(state.telemetry_owner.read().as_ref())?;
        if slot.is_none() {
            return Ok(Json(RunResponse { ok: true }));
        }
    } else {
        // Explicit operator Stop is global and cancels pending starts.
        state
            .stop_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    state.maybe_attribute_external(
        crate::runtime_routes::origin_of(&headers).as_deref(),
        "stop".into(),
    );
    state.stop_current(&mut slot);
    let _ = state.event_tx.send(AppEvent::Stopped);
    Ok(Json(RunResponse { ok: true }))
}

#[cfg(test)]
mod launch_run_tests;

#[cfg(test)]
mod run_handover_tests;

#[cfg(test)]
mod reconnect_handover_tests;
