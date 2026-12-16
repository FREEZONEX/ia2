//! One coherent sample of the global run and the selected project's layout.
//! No filesystem access on live polls. A stopped program's last snapshot
//! may still be available, so its run_id outlives its live layout.

use super::{ApiError, AppState, ForceEntry, ProgramHandle, RunTarget, RunningProgram};
use crate::state::RunningInfo;
use axum::{extract::State, response::Response};
use ia2_engine::{DeviceHealth, RuntimeMode};
use project::{ProjectStore, RuntimeLayout};
use serde::Serialize;
use ts_rs::TS;

#[derive(Debug, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ConfigurationSource {
    Running,
    Project,
    Unavailable,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct RuntimeStatus {
    /// Owner of the live slot or last stopped telemetry. Always emitted,
    /// including null before the first run or after closing the project.
    #[ts(optional = nullable)]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub retain: Option<ia2_engine::retain::RetainStatus>,
    pub running: bool,
    /// Owner of the global live program. `project` is the queried project.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub running_project: Option<String>,
    pub project: Option<String>,
    /// Source of both lists. Absent when there is no selected project.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub configuration_source: Option<ConfigurationSource>,
    /// A configuration read failed. Empty lists are not proof of an empty project.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub configuration_error: Option<String>,
    pub program_instances: Vec<String>,
    /// Configured names. See `device_health` for connectivity of the live run.
    pub devices: Vec<String>,
    /// Live per-device fieldbus health from the running program: `healthy:
    /// false` means that device's inputs are frozen at last-known values and
    /// its outputs are being dropped, while the scan loop keeps running and
    /// `running` stays `true`. Empty when nothing is running.
    ///
    /// Without this, a UI built on `/api/runtime/status` cannot distinguish a
    /// healthy plant from one whose bus died — the variable values alone never
    /// reveal it (see `DeviceHealth`).
    pub device_health: Vec<DeviceHealth>,
    /// Normal output publication is inhibited until this run is restarted.
    /// The VM may keep computing. This flag does not confirm any device's
    /// safe-value writes; inspect `failsafe_status` separately.
    pub watchdog_tripped: bool,
    pub latch_reason: Option<String>,
    /// Latest attempts on owned adapters. Acknowledgement is adapter-scoped,
    /// not wire delivery or physical readback. None before an attempt.
    pub failsafe_status: Option<ia2_engine::FailsafeStatus>,
    /// Fastest task interval in ms — the cadence at which `scan_count` can
    /// advance, since it is the max across units. A client judging "is this
    /// live data current?" needs this: `interval_ms` has no upper bound, and
    /// on a 5 s-cycle project a 4 s-old value is the newest one that exists,
    /// so a fixed staleness window would refuse every operator write between
    /// scans. It says nothing about how long a scan actually takes — the
    /// overrun watchdog owns that.
    /// `None` when nothing is running.
    pub scan_period_ms: Option<u32>,
    /// Scan deadlines missed since the program started, summed over units, and
    /// the longest streak any unit is currently on.
    ///
    /// The overrun log line fires ONCE per unit and then suppresses itself, so
    /// after it scrolls away nothing else answers "is this runtime still
    /// missing deadlines?". `watchdog_tripped` only covers the terminal case.
    /// A total that climbs between two polls means it is missing them now; the
    /// streak is the distance to the trip threshold.
    ///
    /// This is the ACHIEVED cadence. `scan_period_ms` is the configured one and
    /// says nothing about whether it is being met.
    /// Both `None` when nothing is running.
    pub scan_overruns: Option<u64>,
    pub consecutive_scan_overruns: Option<u32>,
    /// Scheduled samples skipped by the publisher before broadcast.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub snapshot_dropped: Option<u64>,
    /// Execution time of the most recent scan tick in µs (`None` when stopped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_scan_us: Option<u64>,
    /// Peak observed scan tick duration in µs since program start (`None` when stopped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub max_scan_us: Option<u64>,
    /// Scheduler delay at input dispatch. Absent with a bus clock.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub timer: Option<ia2_engine::TimerStatus>,
    /// Scan count from the most recent snapshot; 0 before the first one.
    pub scan_count: u64,
    /// Timestamp_us of the most recent snapshot, or 0.
    pub last_snapshot_us: u64,
    pub last_error: Option<String>,
    /// Only for the selected project's most recent interrupted invocation.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fault_trace: Option<std::sync::Arc<ia2_engine::FaultTrace>>,
    /// Absent before the first stop, during a live run and after close.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub teardown: Option<crate::state::RunTeardown>,
    /// What kind of run is active (isolated vs scheduled) and which
    /// PROGRAM(s) it covers. Owned by the live slot and cleared with it.
    pub running_info: Option<RunningInfo>,
    /// Current scan-loop mode (`running` / `paused` / `step{remaining}`).
    /// `None` when nothing's running.
    pub mode: Option<RuntimeMode>,
    /// Currently-forced variables in `name=value` pairs, sorted by name.
    /// Empty when no force is active.
    #[ts(as = "Vec<ForceEntry>")]
    pub forces: ia2_engine::ForceSnapshot,
}

/// One-shot overview of the runtime — designed for agents who want
/// "what's going on right now" without composing /health + /api/project
/// + the SSE stream.
///
/// Multi-project note: status is scoped to whichever project the
/// caller named in `X-IA2-Project` (falling back to active). The
/// `running_info` field reports the globally-running program even if
/// it doesn't belong to the queried project; the IDE renders this as
/// `running: <project>/<program>` so the user can see when their
/// window is observing a sibling project's run.
pub async fn runtime_status(
    State(state): State<AppState>,
    project: RunTarget,
) -> Result<Response, ApiError> {
    let status = sample(state, project).await?;
    Ok(ia2_http::status::response(
        &status,
        status.retain.as_ref(),
        Some(&status.forces),
        None,
    ))
}

async fn sample(state: AppState, project: RunTarget) -> Result<RuntimeStatus, ApiError> {
    let selected = {
        let projects = state.projects.lock();
        match project.project.as_deref() {
            Some(name) => projects.get(name),
            None => projects.active(),
        }
        .cloned()
    };
    let name = selected.as_ref().map(|store| store.name().to_owned());
    let layout = if let Some(store) = selected {
        {
            let slot = state.program.lock();
            if slot
                .as_ref()
                .is_some_and(|run| run.project_name == store.name())
            {
                return capture(&state, &project, slot.as_ref(), name, None);
            }
        }
        let layout = read_layout(store.clone()).await;
        state.projects.lock().check_open(&store)?;
        Some(layout)
    } else {
        None
    };
    // A start or replacement could have finished during disk I/O. Sample
    // again and always prefer the configuration of the actual running slot.
    let slot = state.program.lock();
    capture(&state, &project, slot.as_ref(), name, layout)
}

async fn read_layout(store: ProjectStore) -> Result<RuntimeLayout, String> {
    static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = READERS
        .acquire()
        .await
        .expect("static semaphore is never closed");
    ia2_engine::background::run(move || {
        let _permit = permit;
        store.runtime_layout().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("reading project configuration: {error}"))?
}

fn capture(
    state: &AppState,
    project: &RunTarget,
    running: Option<&RunningProgram>,
    name: Option<String>,
    configured: Option<Result<RuntimeLayout, String>>,
) -> Result<RuntimeStatus, ApiError> {
    let owner = state.telemetry_owner.read();
    if project.id.is_some() {
        project.check_owner(owner.as_ref())?;
    }
    let live = running.filter(|run| Some(&run.project_name) == name.as_ref());
    let (layout, configuration_source, configuration_error) = match (live, configured) {
        (Some(run), _) => (run.layout.clone(), Some(ConfigurationSource::Running), None),
        (_, Some(Ok(layout))) => (layout, Some(ConfigurationSource::Project), None),
        (_, Some(Err(error))) => (
            RuntimeLayout::default(),
            Some(ConfigurationSource::Unavailable),
            Some(error),
        ),
        (_, None) => (RuntimeLayout::default(), None, None),
    };
    let (scan_count, last_snapshot_us) = state
        .last_snapshot
        .borrow()
        .as_ref()
        .map_or((0, 0), |s| (s.scan_count, s.timestamp_us));
    let retain = name
        .as_ref()
        .and_then(|name| state.retain_controls.lock().get(name).cloned());
    let handle = running.map(|run| &run.handle);
    Ok(RuntimeStatus {
        run_id: owner.as_ref().map(|run| run.id.clone()),
        retain: retain.map(|control| control.status()),
        running: running.is_some(),
        running_project: running.map(|run| run.project_name.clone()),
        running_info: running.map(|run| run.info.clone()),
        fault_trace: owner
            .as_ref()
            .filter(|run| Some(&run.project) == name.as_ref())
            .and_then(|run| run.fault_trace.clone()),
        project: name,
        configuration_source,
        configuration_error,
        program_instances: layout.program_instances,
        devices: layout.devices,
        device_health: handle.map(ProgramHandle::device_health).unwrap_or_default(),
        watchdog_tripped: handle.is_some_and(ProgramHandle::watchdog_tripped),
        latch_reason: handle.and_then(ProgramHandle::latch_reason),
        failsafe_status: handle.and_then(ProgramHandle::failsafe_status),
        scan_period_ms: handle.map(ProgramHandle::scan_period_ms),
        scan_overruns: handle.map(ProgramHandle::scan_overruns),
        consecutive_scan_overruns: handle.map(ProgramHandle::consecutive_scan_overruns),
        last_scan_us: handle.map(ProgramHandle::last_scan_us),
        max_scan_us: handle.map(ProgramHandle::max_scan_us),
        timer: handle.and_then(ProgramHandle::timer_status),
        snapshot_dropped: handle.map(ProgramHandle::snapshot_dropped),
        scan_count,
        last_snapshot_us,
        last_error: owner.as_ref().and_then(|run| run.last_error.clone()),
        teardown: owner.as_ref().and_then(|run| run.teardown.clone()),
        mode: handle.map(ProgramHandle::mode),
        forces: handle
            .map(ProgramHandle::force_snapshot)
            .unwrap_or_default(),
    })
}
