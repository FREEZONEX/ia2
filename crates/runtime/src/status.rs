//! Operator health and debug status share the live run. The panel never
//! builds the variable image, pin table or RETAIN recovery lists.
use super::{runtime_instance_id, AppState};
use axum::{
    body::Bytes,
    extract::{Query, State},
    response::{IntoResponse, Response},
};
use ia2_engine::{monitor, DeviceHealth, ForceSnapshot, ProgramHandle, RuntimeMode};
use ia2_http::{StatusQuery, StatusView};
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct Health {
    console_dropped: u64,
    retain: ia2_engine::retain::RetainStatus,
    status: &'static str,
    uptime_secs: u64,
    scan_count: u64,
    /// `true` only when every configured device's transport is live.
    /// `false` means at least one device failed to connect or its
    /// background link is down — input variables from that device are
    /// frozen at last-known values, even though `scan_count` keeps
    /// climbing and `/status` keeps serving snapshots.
    fieldbus_healthy: bool,
    /// Per-device breakdown behind `fieldbus_healthy`.
    devices: Vec<DeviceHealth>,
    /// `true` once the scan watchdog latched the outputs off. A monitoring
    /// probe that only checks `status: "ok"` would otherwise call a latched
    /// runtime healthy — it is still serving HTTP and still scanning.
    watchdog_tripped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    timer: Option<ia2_engine::TimerStatus>,
    /// Why the program stopped, if it did — the same message as `/status`'s
    /// `fault`, `null` while it runs. `status` stays `"ok"` because it only
    /// says the process answers, and a runtime whose program died still
    /// does: without this field a probe of `/health` called such an edge
    /// healthy while it ran nothing.
    fault: Option<String>,
    /// Why the outputs are latched off, once `watchdog_tripped` is true: the
    /// scan watchdog, an execution-budget trap, or the project's
    /// alarm-supervision policy (see `alarms.toml`). `null` while they are
    /// not latched.
    latch_reason: Option<String>,
    /// Per-adapter pending/acknowledged/unconfirmed safe-value attempts.
    /// Adapter acknowledgement does not establish physical safety.
    failsafe_status: Option<ia2_engine::FailsafeStatus>,
    /// Whether history, process alarms and `scan_count` are still being fed
    /// from the scan loop. The scan loop is a separate thread: when this
    /// task stops, or fails on every snapshot, the program keeps running and
    /// `status` stays `"ok"`, while history stops recording, process alarms
    /// stop being evaluated and `scan_count` freezes. `running: false` means
    /// the task ended; a `faults` count that climbs between two polls means a
    /// stage is failing now.
    snapshot_tap: monitor::SnapshotTapHealth,
    snapshot_dropped: u64,
    history_persist_dropped: u64,
    /// The alarm-supervision policy this process is enforcing (what it read at
    /// startup, not what `alarms.toml` says now): what happens if alarm
    /// evaluation is lost. A reader compares it with what the project declares;
    /// a runtime built before the field omits it, which for a project that
    /// declares `safe_state` means that protection is NOT in force.
    supervision: monitor::SupervisionInForce,
}

pub(super) async fn health(State(state): State<AppState>) -> Response {
    let scan_count = state
        .latest
        .lock()
        .as_ref()
        .map(|s| s.scan_count)
        .unwrap_or(0);
    let health = health_of(
        &state.handle,
        scan_count,
        state.start_time.elapsed().as_secs(),
        state.tap.health(),
        state.historian.persist_dropped(),
        state.supervision.in_force(),
    );
    ia2_http::status::response(&health, Some(&health.retain), None, None)
}

/// The `/health` body for the run behind `handle`. Split out of the
/// handler so the contract is testable without a whole `AppState`.
pub(super) fn health_of(
    handle: &ProgramHandle,
    scan_count: u64,
    uptime_secs: u64,
    snapshot_tap: monitor::SnapshotTapHealth,
    history_persist_dropped: u64,
    supervision: monitor::SupervisionInForce,
) -> Health {
    let devices = handle.device_health();
    Health {
        console_dropped: ia2_http::console::dropped(),
        retain: handle.retain().status(),
        status: "ok",
        uptime_secs,
        scan_count,
        fieldbus_healthy: devices.iter().all(|d| d.healthy),
        devices,
        watchdog_tripped: handle.watchdog_tripped(),
        timer: handle.timer_status(),
        fault: handle.fault(),
        latch_reason: handle.latch_reason(),
        failsafe_status: handle.failsafe_status(),
        snapshot_tap,
        snapshot_dropped: handle.snapshot_dropped(),
        history_persist_dropped,
        supervision,
    }
}

#[derive(Serialize)]
struct PanelRetain {
    attention: Option<String>,
}

#[derive(Serialize)]
struct Status<'a, R> {
    /// Resolved at project open. Never follow a new `current` link on a read.
    deployment_version: Option<&'a str>,
    run_id: &'a str,
    retain: R,
    runtime_id: &'static str,
    version: &'static str,
    /// What built this binary: the source commit (suffixed `-dirty` when the
    /// tree had uncommitted changes) and the compiler version, stamped in at
    /// compile time by `build.rs`.
    ///
    /// A deployed runtime is a bare file on a box with nothing beside it
    /// recording its origin; without this, "which commit is the bench
    /// running?" has no answer months later. Either may be `unknown` when the
    /// build could not see a git tree and none was supplied — an absent
    /// provenance, not a guessed one.
    build_commit: &'static str,
    build_rustc: &'static str,
    project: &'a str,
    /// PROGRAM instances scheduled by the project's tasks.toml.
    program_instances: &'a [String],
    devices: &'a [String],
    /// Live transport health per configured device. A `healthy: false`
    /// entry means that device's input variables in `last_snapshot` are
    /// frozen at last-known values (link down or connect failed).
    device_health: Vec<DeviceHealth>,
    /// Normal output publication is inhibited until this run is restarted.
    /// The VM may keep computing; safe-value attempts are reported separately
    /// in `failsafe_status` and do not prove physical safety.
    watchdog_tripped: bool,
    /// Fastest task interval in ms — the cadence at which `scan_count` can
    /// advance, since it is the max across units. A client judging "is this
    /// live data current?" needs this: `interval_ms` has no upper bound, and
    /// on a 5 s-cycle project a 4 s-old value is the newest one that exists,
    /// so a fixed staleness window would refuse every operator write between
    /// scans. It says nothing about how long a scan actually takes — the
    /// overrun watchdog owns that.
    scan_period_ms: u32,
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
    scan_overruns: u64,
    consecutive_scan_overruns: u32,
    last_scan_us: u64,
    max_scan_us: u64,
    timer: Option<ia2_engine::TimerStatus>,
    uptime_secs: u64,
    scan_count: u64,
    /// Scan-loop execution mode (running / paused / step) — debug state
    /// so an attached IDE can show "paused" / step progress.
    mode: RuntimeMode,
    /// Currently-forced variables (name → pinned value).
    #[serde(skip_serializing_if = "Option::is_none")]
    forces: Option<ForceSnapshot>,
    /// Why the scan loop died, if it died: a VM trap, a VM that failed to
    /// start, or a panic. `null` while running or after a requested stop.
    /// Agents watching an edge poll this to tell "still scanning" from
    /// "faulted and halted" — without it a trapped program looks like a
    /// frozen snapshot.
    fault: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fault_trace: Option<std::sync::Arc<ia2_engine::FaultTrace>>,
    /// Alarms needing operator attention (active or cleared-unacked).
    /// The full list is one GET /alarms away; the count rides on
    /// /status so panels see it on their existing poll.
    alarms_standing: usize,
    /// Why the outputs are latched off; see `/health`.
    latch_reason: Option<String>,
    /// Same per-adapter acknowledgement report as `/health`.
    failsafe_status: Option<ia2_engine::FailsafeStatus>,
    /// The alarm-supervision policy in force; see `/health`.
    supervision: monitor::SupervisionInForce,
    /// Same as `/health`'s `snapshot_tap`. Read it before trusting
    /// `last_snapshot`, `scan_count` and `alarms_standing`: if the tap has
    /// ended they stop moving, and `alarms_standing: 0` then means "nothing
    /// is evaluating alarms", not "no alarms".
    snapshot_tap: monitor::SnapshotTapHealth,
    snapshot_dropped: u64,
    history_persist_dropped: u64,
}

/// Only the installed `versions/<id>/project` layout has a release name.
fn deployment_version(project: &std::path::Path) -> Option<&str> {
    let version = project.parent()?;
    if project.file_name()? != "project" || version.parent()?.file_name()? != "versions" {
        return None;
    }
    version.file_name()?.to_str()
}

fn metadata<R>(
    state: &AppState,
    scan_count: u64,
    retain: R,
    forces: Option<ForceSnapshot>,
) -> Status<'_, R> {
    let alarms_standing = state.alarms.lock().standing_count();
    let fault = state.handle.fault();
    let fault_trace = fault.as_ref().and_then(|_| state.handle.fault_trace());
    Status {
        deployment_version: deployment_version(state.store.root()),
        run_id: state.handle.run_id(),
        retain,
        runtime_id: runtime_instance_id(),
        version: env!("CARGO_PKG_VERSION"),
        build_commit: env!("IA2_BUILD_COMMIT"),
        build_rustc: env!("IA2_BUILD_RUSTC"),
        project: &state.project_name,
        program_instances: &state.program_instances,
        devices: &state.devices,
        device_health: state.handle.device_health(),
        watchdog_tripped: state.handle.watchdog_tripped(),
        scan_period_ms: state.handle.scan_period_ms(),
        scan_overruns: state.handle.scan_overruns(),
        last_scan_us: state.handle.last_scan_us(),
        max_scan_us: state.handle.max_scan_us(),
        timer: state.handle.timer_status(),
        consecutive_scan_overruns: state.handle.consecutive_scan_overruns(),
        uptime_secs: state.start_time.elapsed().as_secs(),
        scan_count,
        mode: state.handle.mode(),
        forces,
        fault,
        fault_trace,
        alarms_standing,
        latch_reason: state.handle.latch_reason(),
        failsafe_status: state.handle.failsafe_status(),
        supervision: state.supervision.in_force(),
        snapshot_tap: state.tap.health(),
        snapshot_dropped: state.handle.snapshot_dropped(),
        history_persist_dropped: state.historian.persist_dropped(),
    }
}

pub(super) async fn read(
    State(state): State<AppState>,
    coding: ia2_http::Coding,
    Query(query): Query<StatusQuery>,
) -> Response {
    let last_snapshot = state.latest.lock().clone();
    let scan_count = last_snapshot.as_ref().map_or(0, |s| s.scan_count);
    let retain = state.handle.retain();
    if let StatusView::Panel = query.view {
        let panel = PanelRetain {
            attention: retain.attention(),
        };
        return match serde_json::to_vec(&metadata(&state, scan_count, panel, None)) {
            Ok(data) => coding.json(Bytes::from(data)),
            Err(e) => {
                (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
            }
        };
    }
    let metadata = metadata(
        &state,
        scan_count,
        retain.status(),
        Some(state.handle.force_snapshot()),
    );
    let snapshot = match last_snapshot {
        Some(frame) => match frame.json(coding).await {
            Ok(data) => data,
            Err(error) => return error.into_response(),
        },
        None => Bytes::from_static(b"null").into(),
    };
    ia2_http::status::response(
        &metadata,
        Some(&metadata.retain),
        metadata.forces.as_ref(),
        Some((coding, snapshot)),
    )
}
