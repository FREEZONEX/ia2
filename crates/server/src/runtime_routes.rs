//! Runtime-monitor routes — the IDE server's half of the shared
//! online-debug surface. The SEMANTICS (pulse reset, force
//! bookkeeping, mode ops, wire shapes) live once in
//! `ironplc_bridge::monitor`; the edge runtime mounts the same ops on
//! its own router. This file is only the IDE-side axum glue.

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use ironplc_bridge::{DeviceHealth, ProgramHandle, RuntimeMode, VarSnapshot};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::ApiError;
use crate::routes::ProjectName;
use crate::state::{AppState, RunningInfo};

// ============================================================
//  Runtime — synchronous queries + variable writes
// ============================================================

fn check_owner(project: &ProjectName, owner: &str) -> Result<(), ApiError> {
    if project.as_deref().is_some_and(|name| name != owner) {
        return Err(ApiError::Conflict(format!(
            "runtime belongs to project '{owner}'"
        )));
    }
    Ok(())
}

// Caches outlive Stop. Keep the owner stable through the read or alarm
// acknowledgement so a concurrent run can't substitute another project.
fn telemetry<'a>(
    state: &'a AppState,
    project: &ProjectName,
) -> Result<parking_lot::RwLockReadGuard<'a, Option<String>>, ApiError> {
    let owner = state.telemetry_owner.read();
    if let Some(name) = owner.as_deref() {
        check_owner(project, name)?;
    }
    Ok(owner)
}

/// Most recent VarSnapshot from the running bridge, or `null` when
/// nothing has been snapshotted in the current session (no run, or
/// project was just closed). Lets agents poll one-shot without
/// subscribing to /api/events SSE.
pub async fn runtime_snapshot(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<Option<std::sync::Arc<VarSnapshot>>>, ApiError> {
    let _owner = telemetry(&state, &project)?;
    Ok(Json(state.last_snapshot.lock().clone()))
}

// ============================================================
//  History + alarms — served by the shared monitor layer
// ============================================================

#[derive(Debug, Deserialize)]
pub struct HistoryQuery {
    /// Comma-separated variable names; empty/missing = all recorded.
    #[serde(default)]
    pub vars: String,
    #[serde(default)]
    pub from_us: u64,
    /// 0 = no upper bound.
    #[serde(default)]
    pub to_us: u64,
    /// Bucket width; defaults to 1000 ms.
    #[serde(default = "default_step_ms")]
    pub step_ms: u64,
}

fn default_step_ms() -> u64 {
    1000
}

/// Downsampled history for the named variables (min/max/last buckets).
/// Backed by the in-memory historian on the IDE server; the edge
/// runtime serves the same shape from its persisted rings at /history.
pub async fn runtime_history(
    State(state): State<AppState>,
    project: ProjectName,
    axum::extract::Query(q): axum::extract::Query<HistoryQuery>,
) -> Result<Json<ironplc_bridge::monitor::HistoryResponse>, ApiError> {
    let _owner = telemetry(&state, &project)?;
    let vars: Vec<String> = q
        .vars
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    Ok(Json(
        state.historian.query(&vars, q.from_us, q.to_us, q.step_ms),
    ))
}

/// Live alarm states (severity-major, standing first). Defined by the
/// project's alarms.toml; evaluated while a program runs.
pub async fn runtime_alarms(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<Vec<ironplc_bridge::monitor::AlarmState>>, ApiError> {
    let _owner = telemetry(&state, &project)?;
    Ok(Json(state.alarms.lock().states()))
}

/// Acknowledge one alarm. 404 for an unknown id.
pub async fn runtime_alarm_ack(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ironplc_bridge::monitor::AlarmState>, ApiError> {
    let _owner = telemetry(&state, &project)?;
    // Masking a standing alarm is a mutating operator action —
    // attributed like every other mutating runtime route (ADR-0002).
    state.maybe_attribute_external(origin_of(&headers).as_deref(), format!("ack {id}"));
    let now_us = ironplc_bridge::monitor::wall_now_us();
    state
        .alarms
        .lock()
        .ack(&id, now_us)
        .map(Json)
        .map_err(ApiError::NotFound)
}

#[derive(Debug, Deserialize)]
pub struct JournalQuery {
    #[serde(default = "default_journal_limit")]
    pub limit: usize,
}

fn default_journal_limit() -> usize {
    100
}

/// Most-recent-first alarm journal (raised / acked / returned).
pub async fn runtime_alarm_journal(
    State(state): State<AppState>,
    project: ProjectName,
    axum::extract::Query(q): axum::extract::Query<JournalQuery>,
) -> Result<Json<Vec<ironplc_bridge::monitor::AlarmJournalEntry>>, ApiError> {
    let _owner = telemetry(&state, &project)?;
    Ok(Json(state.alarms.lock().journal(q.limit)))
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct RuntimeStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub retain: Option<ironplc_bridge::retain::RetainStatus>,
    pub running: bool,
    /// Owner of the global live program. `project` is the queried project.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub running_project: Option<String>,
    pub project: Option<String>,
    /// Program instances declared in tasks.toml (what's actually scheduled).
    pub program_instances: Vec<String>,
    /// Device names declared in the project's `devices/` files — configuration,
    /// not connectivity. See `device_health` for whether they are actually up.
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
    pub failsafe_status: Option<ironplc_bridge::FailsafeStatus>,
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
    /// Execution time of the most recent scan tick in µs (`None` when stopped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub last_scan_us: Option<u64>,
    /// Peak observed scan tick duration in µs since program start (`None` when stopped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub max_scan_us: Option<u64>,
    /// Scan count from the most recent snapshot; 0 before the first one.
    pub scan_count: u64,
    /// Timestamp_us of the most recent snapshot, or 0.
    pub last_snapshot_us: u64,
    pub last_error: Option<String>,
    /// What kind of run is active (isolated vs scheduled) and which
    /// PROGRAM(s) it covers. Populated from `AppState.running_info`
    /// which the /api/run handler writes when it starts a program;
    /// cleared on /api/stop and on close-project. `None` here just
    /// means nothing is currently running.
    pub running_info: Option<RunningInfo>,
    /// Current scan-loop mode (`running` / `paused` / `step{remaining}`).
    /// `None` when nothing's running.
    pub mode: Option<RuntimeMode>,
    /// Currently-forced variables in `name=value` pairs, sorted by name.
    /// Empty when no force is active. The shape matches the in-memory
    /// HashMap snapshot from `ProgramHandle::forces()`.
    pub forces: Vec<ForceEntry>,
}

pub use ironplc_bridge::monitor::ForceEntry;

/// One-shot overview of the runtime — designed for agents who want
/// "what's going on right now" without composing /health + /api/project
/// + the SSE stream.
///
/// Multi-project note: status is scoped to whichever project the
/// caller named in `X-IA2-Project` (falling back to active). The
/// `running_info` field reports the globally-running program even if
/// it doesn't belong to the queried project; the IDE renders this as
/// "running: <project>/<program>" so the user can see when their
/// window is observing a sibling project's run.
pub async fn runtime_status(
    State(state): State<AppState>,
    project: ProjectName,
) -> Json<RuntimeStatus> {
    // Project-scoped fields: pulled from whichever project the
    // header (or active fallback) names. Cached by (tasks.toml mtime,
    // devices/ mtime) + invalidated on mutations so 1 Hz status polling
    // avoids re-reading and parsing every TOML file on disk.
    let (project_name, programs, devices) =
        {
            let guard = state.projects.lock();
            let store = match project.as_deref() {
                Some(name) => guard.get(name),
                None => guard.active(),
            };
            match store {
                Some(store) => {
                    let name = store.name().to_string();
                    let root = store.root();
                    let tasks_mtime = std::fs::metadata(root.join("tasks.toml"))
                        .and_then(|m| m.modified())
                        .ok();
                    let devices_mtime = std::fs::metadata(root.join("devices"))
                        .and_then(|m| m.modified())
                        .ok();
                    let cached = state.status_meta_cache.lock().get(&name).and_then(
                        |(tm, dm, progs, devs)| {
                            (*tm == tasks_mtime && *dm == devices_mtime)
                                .then(|| (progs.clone(), devs.clone()))
                        },
                    );
                    let (programs, devices) = match cached {
                        Some(hit) => hit,
                        None => {
                            let tasks = store.read_tasks().ok().flatten().unwrap_or_default();
                            let programs: Vec<String> =
                                tasks.programs.iter().map(|p| p.instance.clone()).collect();
                            let devices: Vec<String> = store
                                .list_devices()
                                .map(|ds| ds.iter().map(|d| d.name.clone()).collect())
                                .unwrap_or_default();
                            state.status_meta_cache.lock().insert(
                                name.clone(),
                                (
                                    tasks_mtime,
                                    devices_mtime,
                                    programs.clone(),
                                    devices.clone(),
                                ),
                            );
                            (programs, devices)
                        }
                    };
                    (Some(name), programs, devices)
                }
                None => (None, vec![], vec![]),
            }
        };
    // Read counters and errors from the same generation as running_project.
    let guard = state.program.lock();
    let (scan_count, last_snapshot_us) = {
        let snap = state.last_snapshot.lock();
        match snap.as_ref() {
            Some(s) => (s.scan_count, s.timestamp_us),
            None => (0, 0),
        }
    };
    let last_error = state.last_error.lock().clone();
    let (
        running_project,
        running_info,
        mode,
        forces,
        device_health,
        watchdog_tripped,
        latch_reason,
        failsafe_status,
        scan_period_ms,
        scan_overruns,
        consecutive_scan_overruns,
        last_scan_us,
        max_scan_us,
    ) = {
        match guard.as_ref() {
            Some(rp) => (
                Some(rp.project_name.clone()),
                state.running_info.lock().clone(),
                Some(rp.handle.mode()),
                ironplc_bridge::monitor::force_entries(&rp.handle),
                rp.handle.device_health(),
                rp.handle.watchdog_tripped(),
                rp.handle.latch_reason(),
                rp.handle.failsafe_status(),
                Some(rp.handle.scan_period_ms()),
                Some(rp.handle.scan_overruns()),
                Some(rp.handle.consecutive_scan_overruns()),
                Some(rp.handle.last_scan_us()),
                Some(rp.handle.max_scan_us()),
            ),
            None => (
                None,
                None,
                None,
                vec![],
                vec![],
                false,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            ),
        }
    };
    drop(guard);
    let retain = project_name
        .as_ref()
        .and_then(|name| state.retain_controls.lock().get(name).cloned())
        .map(|c| c.status());
    Json(RuntimeStatus {
        retain,
        running: running_project.is_some(),
        running_project,
        project: project_name,
        program_instances: programs,
        devices,
        device_health,
        watchdog_tripped,
        latch_reason,
        failsafe_status,
        scan_period_ms,
        scan_overruns,
        consecutive_scan_overruns,
        last_scan_us,
        max_scan_us,
        scan_count,
        last_snapshot_us,
        last_error,
        running_info,
        mode,
        forces,
    })
}

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct WriteVariableRequest {
    /// Raw i32 value to write — the VM's variable-write primitive is
    /// `write_variable(VarIndex, i32)`, so callers map their domain type
    /// to an i32 (BOOL → 0/1, USINT/UINT → numeric, etc.).
    pub value: i32,
    /// Momentary hold: after `pulse_ms` the SERVER writes 0 back. The
    /// reset guarantee lives here — not in a page timer — so a closed
    /// tab or suspended tablet can't leave a momentary command latched
    /// (the HMI pulse action's contract). Overlapping pulses on one
    /// variable are latest-write-wins.
    #[serde(default)]
    pub pulse_ms: Option<u32>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct WriteVariableResponse {
    pub name: String,
    pub value: i32,
    /// Set when the value landed in the VM but the device carrying this
    /// variable has a dead transport, so it is NOT reaching the field.
    /// The write is still applied — a Stop that arrives late when the link
    /// returns beats one that was never commanded — but a caller that
    /// reports a bare success here would be telling the operator the plant
    /// obeyed. `null` on an internal variable with no Output mapping, and
    /// on a healthy link, which is transport health only: it does not
    /// prove the value took effect.
    pub undelivered_device: Option<String>,
}

/// Poke a variable while the program is running. Applied between scan
/// rounds (so the next round's logic sees the new value). 404 if the
/// name doesn't resolve to any declared variable; 409 if no program is
/// running.
pub async fn write_runtime_variable(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    AxumPath(name): AxumPath<String>,
    Json(req): Json<WriteVariableRequest>,
) -> Result<Json<WriteVariableResponse>, ApiError> {
    let handle = live_program(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), format!("write {name}"));
    // The momentary-pulse reset guarantee lives in the shared monitor
    // core — one implementation for IDE server and edge runtime.
    let outcome =
        ironplc_bridge::monitor::write_with_pulse(&handle, &name, req.value, req.pulse_ms).await?;
    Ok(Json(WriteVariableResponse {
        name,
        value: outcome.value,
        undelivered_device: outcome.undelivered_device,
    }))
}

// ============================================================
//  Debug control trio: pause / resume / step + force / unforce
//
//  All four endpoints share the same "look up the live handle, 409
//  if nothing running" pattern as `write_runtime_variable`. Mode
//  toggles are synchronous on the bridge side (just a mutex write);
//  force commands round-trip through the cmd channel so the scan
//  loop can validate the variable name before the ack comes back.
// ============================================================

pub use ironplc_bridge::monitor::{ModeResponse, StepRequest};

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct ForceRequest {
    pub value: i32,
}

/// Origin of a mutating request for attribution (ADR-0002): the
/// sanitized `X-IA2-Origin` header value (`gui`, `cs`, `hmi`, `mqtt`,
/// …). The label is self-declared — NOT authentication — so it is
/// sanitized (`state::sanitize_origin`: charset + length cap) rather
/// than trusted or silently dropped. `None` means no usable label
/// arrived: an unattributed external writer, for which the server
/// flashes the takeover overlay. This is the server crate's ONE
/// header-reading implementation — route handlers must not re-read
/// the header themselves.
pub(crate) fn origin_of(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get("x-ia2-origin")
        .and_then(|v| v.to_str().ok())
        .and_then(crate::state::sanitize_origin)
}

/// Check an explicit selector and clone the handle in the same critical
/// section. A run in another window may have replaced the observed one
/// between the client's status read and this request.
fn live_program(state: &AppState, project: &ProjectName) -> Result<ProgramHandle, ApiError> {
    let slot = state.program.lock();
    let rp = slot
        .as_ref()
        .ok_or_else(|| ApiError::Conflict("no program running".into()))?;
    check_owner(project, &rp.project_name)?;
    Ok(rp.handle.clone())
}

pub async fn runtime_pause(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
) -> Result<Json<ModeResponse>, ApiError> {
    let handle = live_program(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), "pause".into());
    Ok(Json(ironplc_bridge::monitor::pause(&handle)))
}

pub async fn runtime_resume(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
) -> Result<Json<ModeResponse>, ApiError> {
    let handle = live_program(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), "resume".into());
    Ok(Json(ironplc_bridge::monitor::resume(&handle)))
}

pub async fn runtime_step(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    body: Option<Json<StepRequest>>,
) -> Result<Json<ModeResponse>, ApiError> {
    let handle = live_program(&state, &project)?;
    let cycles = body.map(|Json(r)| r.cycles).unwrap_or(1);
    state.maybe_attribute_external(origin_of(&headers).as_deref(), format!("step {cycles}"));
    Ok(Json(ironplc_bridge::monitor::step(&handle, cycles)))
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ForceResponse {
    pub name: String,
    pub value: i32,
}

/// Pin a variable's value. The scan loop applies it on every cycle
/// until `unforce_runtime_variable` is called. 404 if the variable
/// isn't declared in this POU; 409 if nothing's running.
pub async fn force_runtime_variable(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    AxumPath(name): AxumPath<String>,
    Json(req): Json<ForceRequest>,
) -> Result<Json<ForceResponse>, ApiError> {
    let handle = live_program(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), format!("force {name}"));
    let value = handle.force_variable(&name, req.value).await?;
    Ok(Json(ForceResponse { name, value }))
}

/// Release a forced variable. No-op (200) if the variable wasn't
/// forced — convenient for idempotent agent retries.
pub async fn unforce_runtime_variable(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let handle = live_program(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), format!("unforce {name}"));
    handle.unforce_variable(&name).await?;
    Ok(Json(serde_json::json!({ "name": name, "forced": false })))
}

/// Body for `POST /api/runtime/inject-scan-stall`.
#[derive(Deserialize)]
pub struct InjectScanStallRequest {
    /// Wall-clock stall per scan, in milliseconds. Pick something
    /// comfortably over the task interval or nothing overruns.
    pub stall_ms: u64,
    /// How many consecutive scans to stall. Defaults to one more than
    /// the watchdog threshold — enough to trip it.
    #[serde(default = "default_inject_scans")]
    pub scans: u32,
}

fn default_inject_scans() -> u32 {
    ironplc_bridge::WATCHDOG_OVERRUN_THRESHOLD + 1
}

/// Fault injection: deliberately stall the next N scans so the scan
/// watchdog trips through its real code path. This is the test
/// primitive behind the `inject` scenario step — the only way a
/// scenario can drive a timing fault deterministically. On a live
/// plant this drives the runtime into latched failsafe on purpose;
/// there is no undo other than restarting the program.
pub async fn inject_scan_stall(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    Json(req): Json<InjectScanStallRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let handle = live_program(&state, &project)?;
    // Deliberately latching the runtime into failsafe is the LAST
    // mutating route that may run in silence — attributed like the
    // rest (ADR-0002; api.md's "every mutating runtime route" claim).
    state.maybe_attribute_external(origin_of(&headers).as_deref(), "inject-scan-stall".into());
    handle.inject_scan_stall(req.stall_ms, req.scans).await?;
    Ok(Json(
        serde_json::json!({ "injected": { "stall_ms": req.stall_ms, "scans": req.scans } }),
    ))
}

/// List currently-forced variables. Returns `[]` when nothing's
/// running (rather than 409) — easier for clients to render.
pub async fn list_runtime_forces(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<Vec<ForceEntry>>, ApiError> {
    let slot = state.program.lock();
    if let Some(rp) = slot.as_ref() {
        check_owner(&project, &rp.project_name)?;
        Ok(Json(ironplc_bridge::monitor::force_entries(&rp.handle)))
    } else {
        Ok(Json(vec![]))
    }
}

// ============================================================
//  Edge runtime proxy — the same debug ops, on a deployed edge
// ============================================================

/// Proxy an online-debug control op to the edge runtime over ssh. `op`
/// is whitelisted (it's interpolated into the remote curl command). The
/// request body (if any) is forwarded as the JSON payload — e.g.
/// `{cycles}` for step, `{name,value}` for write/force.
///
/// The edge's own answer passes through with its ORIGINAL status and
/// body (a governance denial on the edge is a 403 here too, with the
/// edge's error text verbatim — not a 500). ADR-0002's "unlisted
/// writes are 403" must hold on every one of the four write paths,
/// and the CLI's exit-code contract (4xx = caller-fixable, 5xx =
/// infra) depends on the status surviving the ssh hop. Only transport
/// failures (ssh, curl, an unparseable response) are this server's own
/// 500s.
pub async fn edge_runtime_route(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    AxumPath((name, op)): AxumPath<(String, String)>,
    body: Option<Json<serde_json::Value>>,
) -> Result<axum::response::Response, ApiError> {
    const ALLOWED: [&str; 6] = ["pause", "resume", "step", "write", "force", "unforce"];
    if !ALLOWED.contains(&op.as_str()) {
        return Err(ApiError::BadRequest(format!("unknown runtime op '{op}'")));
    }
    let origin = origin_of(&headers);
    // An unattributed writer reaching the plant THROUGH the IDE still
    // flashes the takeover overlay (ADR-0002).
    state.maybe_attribute_external(origin.as_deref(), format!("{op} on edge {name}"));
    let edge = crate::routes::with_project(&state, &project, |store| {
        store.read_edge(&name).map_err(Into::into)
    })?;
    let payload = body
        .map(|Json(v)| v)
        .unwrap_or_else(|| serde_json::json!({}));
    let result = crate::edges::proxy_edge_runtime_op(&edge, &op, &payload, origin.as_deref()).await;
    edge_proxy_response(result)
}

/// Proxy an alarm acknowledgement (`POST /alarms/{id}/ack`) to a deployed
/// edge runtime over ssh. The alarm id is percent-encoded before it enters
/// the remote curl URL so ids containing `:` (like `device:plc1`) stay both
/// intact and shell-safe.
pub async fn edge_alarm_ack_route(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    AxumPath((name, id)): AxumPath<(String, String)>,
) -> Result<axum::response::Response, ApiError> {
    if id.is_empty() {
        return Err(ApiError::BadRequest("alarm id must not be empty".into()));
    }
    let origin = origin_of(&headers);
    state.maybe_attribute_external(origin.as_deref(), format!("ack alarm {id} on edge {name}"));
    let edge = crate::routes::with_project(&state, &project, |store| {
        store.read_edge(&name).map_err(Into::into)
    })?;
    let encoded_id =
        percent_encoding::utf8_percent_encode(&id, percent_encoding::NON_ALPHANUMERIC).to_string();
    let result = crate::edges::proxy_edge_runtime_op(
        &edge,
        &format!("alarms/{encoded_id}/ack"),
        &serde_json::json!({}),
        origin.as_deref(),
    )
    .await;
    edge_proxy_response(result)
}

/// Map the typed proxy result onto the HTTP response: 2xx JSON is
/// re-served as JSON, a non-2xx edge answer is replayed status+body
/// verbatim, and only transport faults become this server's own 500.
/// Split out of the handler so the passthrough is unit-testable.
fn edge_proxy_response(
    result: Result<serde_json::Value, crate::edges::EdgeRuntimeError>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse as _;
    match result {
        Ok(v) => Ok(Json(v).into_response()),
        Err(crate::edges::EdgeRuntimeError::Status { code, body }) => {
            let status = axum::http::StatusCode::from_u16(code)
                .unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
            Ok((status, body).into_response())
        }
        Err(crate::edges::EdgeRuntimeError::Transport(e)) => Err(ApiError::Internal(e)),
    }
}

/// Proxy the edge runtime's write-audit ring (`GET /audit`). The ring
/// is the agent-facing "who wrote what" record and the edge binds
/// localhost-only — without this proxy (and the matching
/// `cs get edges/<n>/audit` path) the one resource built FOR
/// auditability would be the only edge read requiring a hand-rolled
/// ssh tunnel.
pub async fn edge_audit_route(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let edge = crate::routes::with_project(&state, &project, |store| {
        store.read_edge(&name).map_err(Into::into)
    })?;
    crate::edges::fetch_edge_json(&edge, "/audit")
        .await
        .map(Json)
        .map_err(ApiError::Internal)
}

/// Read-only diagnostic upload; no write attribution or scan mutation.
pub async fn runtime_sdo_upload(
    State(state): State<AppState>,
    project: ProjectName,
    axum::extract::Query(query): axum::extract::Query<ironplc_bridge::monitor::sdo::UploadQuery>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    let handle = live_program(&state, &project)?;
    let (status, body) = ironplc_bridge::monitor::sdo::upload(&handle, query).await;
    Ok((
        axum::http::StatusCode::from_u16(status).expect("SDO status code"),
        Json(body),
    ))
}

pub async fn edge_sdo_upload(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    axum::extract::Query(query): axum::extract::Query<ironplc_bridge::monitor::sdo::UploadQuery>,
) -> Result<axum::response::Response, ApiError> {
    let address = query
        .address()
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let edge = crate::routes::with_project(&state, &project, |store| {
        store.read_edge(&name).map_err(Into::into)
    })?;
    let device =
        percent_encoding::utf8_percent_encode(&query.device, percent_encoding::NON_ALPHANUMERIC);
    let path = format!(
        "sdo?device={device}&slave={}&index={}&subindex={}",
        address.slave, address.index, address.subindex
    );
    edge_proxy_response(crate::edges::proxy_edge_runtime_get(&edge, &path).await)
}

/// Stored evidence is available even with no running program; GET never contacts a bus.
pub async fn engineering_history(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<ironplc_bridge::monitor::engineering::EngineeringHistory>, ApiError> {
    let directory = crate::routes::with_project(&state, &project, |store| {
        Ok(store.root().join("state/engineering"))
    })?;
    state
        .engineering
        .history(directory)
        .await
        .map(Json)
        .map_err(ApiError::Unavailable)
}

pub async fn engineering_refresh(
    State(state): State<AppState>,
    project: ProjectName,
    Json(target): Json<ironplc_bridge::monitor::engineering::EngineeringTarget>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    target.validate().map_err(ApiError::BadRequest)?;
    let (name, directory) = crate::routes::with_project(&state, &project, |store| {
        Ok((
            store.name().to_owned(),
            store.root().join("state/engineering"),
        ))
    })?;
    let handle = {
        let program = state.program.lock();
        let running = program.as_ref().filter(|p| p.project_name == name)
            .ok_or_else(|| ApiError::Conflict("No program running for the selected project; observation does not start hardware".into()))?;
        running.handle.clone()
    };
    Ok(
        match state
            .engineering
            .refresh(directory, name, target, handle)
            .await
        {
            Ok(result) => Json(result).into_response(),
            Err((status, message)) => (
                axum::http::StatusCode::from_u16(status).expect("engineering status"),
                message,
            )
                .into_response(),
        },
    )
}

pub async fn edge_engineering_history(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Result<axum::response::Response, ApiError> {
    let edge = crate::routes::with_project(&state, &project, |store| {
        store.read_edge(&name).map_err(Into::into)
    })?;
    edge_proxy_response(crate::edges::proxy_edge_runtime_get(&edge, "engineering-state").await)
}

pub async fn edge_engineering_refresh(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    Json(target): Json<ironplc_bridge::monitor::engineering::EngineeringTarget>,
) -> Result<axum::response::Response, ApiError> {
    target.validate().map_err(ApiError::BadRequest)?;
    let edge = crate::routes::with_project(&state, &project, |store| {
        store.read_edge(&name).map_err(Into::into)
    })?;
    edge_proxy_response(
        crate::edges::proxy_edge_runtime_op(
            &edge,
            "engineering-state/refresh",
            &serde_json::to_value(target).expect("target JSON"),
            None,
        )
        .await,
    )
}

fn retain_control(
    state: &AppState,
    project: &ProjectName,
) -> Result<std::sync::Arc<ironplc_bridge::retain::RetainControl>, ApiError> {
    let name = {
        let projects = state.projects.lock();
        match project.as_deref() {
            Some(name) => projects.get(name),
            None => projects.active(),
        }
        .ok_or(ApiError::NoProject)?
        .name()
        .to_owned()
    };
    state.retain_controls.lock().get(&name).cloned().ok_or_else(|| ApiError::Conflict("no RETAIN result for this project's current server session; start the intended run first".into()))
}

pub async fn runtime_retain(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<ironplc_bridge::retain::RetainStatus>, ApiError> {
    Ok(Json(retain_control(&state, &project)?.status()))
}

pub async fn runtime_retain_checkpoint(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<ironplc_bridge::retain::CheckpointExport>, ApiError> {
    retain_control(&state, &project)?
        .checkpoint()
        .map(Json)
        .ok_or_else(|| {
            ApiError::Conflict("no durability-confirmed RETAIN checkpoint from this run".into())
        })
}

pub async fn runtime_retain_resolve(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    Json(request): Json<ironplc_bridge::retain::ResolveRequest>,
) -> Result<Json<ironplc_bridge::retain::ResolveResult>, ApiError> {
    let _gate = state.run_gate.lock().await;
    let control = retain_control(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), "resolve RETAIN".into());
    tokio::task::spawn_blocking(move || control.resolve(&request))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map(Json)
        .map_err(ApiError::Conflict)
}

#[cfg(test)]
mod edge_proxy_tests {
    use super::*;
    use crate::edges::EdgeRuntimeError;

    /// The edge's governance 403 must survive the proxy hop with its
    /// status and body intact — a 500 here would misreport a policy
    /// denial as an infrastructure failure (and flip the CLI's exit
    /// code from 2 to 3).
    #[tokio::test]
    async fn edge_4xx_passes_through_with_status_and_body_verbatim() {
        let denied = edge_proxy_response(Err(EdgeRuntimeError::Status {
            code: 403,
            body: "write to 'x' rejected by project governance".into(),
        }))
        .expect("a status answer is a response, not an ApiError");
        assert_eq!(denied.status(), axum::http::StatusCode::FORBIDDEN);
        let bytes = axum::body::to_bytes(denied.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(bytes, "write to 'x' rejected by project governance");

        let conflict = edge_proxy_response(Err(EdgeRuntimeError::Status {
            code: 409,
            body: "no program running".into(),
        }))
        .unwrap();
        assert_eq!(conflict.status(), axum::http::StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn edge_success_is_served_as_json() {
        let ok = edge_proxy_response(Ok(serde_json::json!({ "ok": true }))).unwrap();
        assert_eq!(ok.status(), axum::http::StatusCode::OK);
    }

    #[test]
    fn transport_failures_stay_this_servers_own_500() {
        let err = edge_proxy_response(Err(EdgeRuntimeError::Transport(
            "ssh to pi failed: connection refused".into(),
        )))
        .expect_err("transport faults map to ApiError");
        assert!(matches!(err, ApiError::Internal(msg) if msg.contains("ssh to pi failed")));
    }
}
