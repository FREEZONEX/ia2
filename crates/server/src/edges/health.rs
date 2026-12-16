//! Verify continuous scan progress from one deployed version and process.
//! Decode only fields needed for this decision. A legacy runtime might
//! include every variable even for a panel request.
use super::deploy::{DeployHealth, DeployHealthState};
use super::proxy_edge_runtime_get;
use project::Edge;
use serde::Deserialize;
use std::time::Duration;

pub(super) async fn read_status(edge: &Edge, expected: &str) -> Result<StatusReading, String> {
    let (_, data) = proxy_edge_runtime_get(edge, "status?view=panel")
        .await
        .map_err(|e| e.detail())?;
    let observed = ia2_engine::background::run(move || {
        serde_json::from_slice::<StatusReading>(&data).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    match observed.deployment_version.as_deref() {
        Some(version) if version == expected => Ok(observed),
        Some(other) => Err(format!("runtime loaded version {other}, expected {expected}")),
        None => Err(format!("runtime did not identify deployment {expected}. Check the runtime version and project directory")),
    }
}

#[derive(Deserialize)]
pub(super) struct StatusReading {
    deployment_version: Option<String>,
    scan_count: Option<u64>,
    uptime_secs: Option<u64>,
    runtime_id: Option<String>,
    mode: Option<Mode>,
    fault: Option<String>,
    watchdog_tripped: Option<bool>,
    #[serde(default)]
    device_health: Vec<Device>,
    snapshot_tap: Option<Tap>,
    latch_reason: Option<String>,
    supervision: Option<ia2_engine::monitor::SupervisionInForce>,
}

#[derive(Deserialize)]
struct Mode {
    kind: String,
}
#[derive(Deserialize)]
struct Device {
    name: String,
    healthy: bool,
}

#[derive(Default, Deserialize)]
struct Tap {
    running: Option<bool>,
    faults: Option<u64>,
    last_fault: Option<String>,
    stalled_for_ms: Option<u64>,
}

/// Whether the policy the project declares is the one the runtime reports it is
/// enforcing; `Some(why not)` when it is not.
///
/// A runtime that reports nothing is an older build that ignores `[supervision]`:
/// that is only a problem for a project that declares something other than the
/// default (`report` asks for nothing to be enforced). For `report` the grace is
/// irrelevant and not compared.
fn supervision_not_in_force(
    declared: &project::SupervisionConfig,
    reported: Option<&ia2_engine::monitor::SupervisionInForce>,
) -> Option<String> {
    use project::SupervisionAction::{Report, SafeState};
    let want = match declared.on_loss {
        Report => "report",
        SafeState => "safe_state",
    };
    match reported {
        None => (declared.on_loss == SafeState).then(|| {
            format!(
                "the project declares `[supervision] on_loss = \"safe_state\"` (grace {} s), but \
                 the runtime on this edge does not report an alarm-supervision policy: it \
                 predates the setting and ignores it, so the declared protection is NOT in \
                 force. Deploy a runtime built from this version (a deploy that ships no \
                 binary keeps the edge's own)",
                declared.grace_secs
            )
        }),
        Some(policy) => {
            let (mode, grace) = (&policy.on_loss, policy.grace_secs);
            let same = mode == want
                && (declared.on_loss != SafeState || grace == u64::from(declared.grace_secs));
            (!same).then(|| {
                format!(
                    "the project declares on_loss = {want}{}, but the runtime on this edge \
                     reports on_loss = {mode}, grace {grace} s: the declared policy is NOT the \
                     one in force",
                    if declared.on_loss == SafeState {
                        format!(", grace_secs = {}", declared.grace_secs)
                    } else {
                        String::new()
                    }
                )
            })
        }
    }
}

impl StatusReading {
    fn advances_from(&self, previous: &Self) -> bool {
        let counters_advance = matches!((previous.scan_count, self.scan_count),
            (Some(before), Some(after)) if before > 0 && after > before);
        let uptime_continues = matches!((previous.uptime_secs, self.uptime_secs),
            (Some(before), Some(after)) if after >= before);
        // New runtimes supply a process identity. Older runtimes can only
        // offer the weaker evidence of a counter and uptime that did not reset.
        let same_process = match (&previous.runtime_id, &self.runtime_id) {
            (Some(before), Some(after)) => before == after,
            (None, None) => uptime_continues,
            _ => false,
        };
        counters_advance && uptime_continues && same_process
    }
}

/// Observe advancing scans in continuous mode. Equal counters are inconclusive:
/// a valid long-period task may not advance every poll. The entire check,
/// including SSH reads and sleeps, shares one hard deadline.
pub(super) async fn watch_restarted_program<F, Fut>(
    mut read: F,
    window: Duration,
    poll: Duration,
    declared: &project::SupervisionConfig,
) -> DeployHealth
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<StatusReading, String>>,
{
    let verdict = |state, detail: String, unhealthy_devices| DeployHealth {
        state,
        detail,
        unhealthy_devices,
    };
    let deadline = tokio::time::Instant::now() + window;
    let mut previous: Option<StatusReading> = None;
    // The tap's fault count at the previous read, kept across every mode: a
    // count that rises between two reads means it is failing now.
    let mut tap_faults_before: Option<u64> = None;
    let mut detail = "no status observation".to_string();
    loop {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        match tokio::time::timeout_at(deadline, read()).await {
            Ok(Ok(mut r)) => {
                let unhealthy_devices = std::mem::take(&mut r.device_health)
                    .into_iter()
                    .filter(|d| !d.healthy)
                    .map(|d| d.name)
                    .collect();
                let tap = r.snapshot_tap.take().unwrap_or_default();
                if let Some(fault) = r.fault {
                    return verdict(
                        DeployHealthState::Faulted,
                        format!("the program stopped: {fault}"),
                        unhealthy_devices,
                    );
                }
                if r.watchdog_tripped == Some(true) {
                    // The flag is one latch, whoever set it; the reason says who.
                    let detail = match r.latch_reason.as_deref() {
                        Some(why) => format!("the runtime latched its output phase off: {why}"),
                        None => "the scan watchdog latched the runtime's output phase off".into(),
                    };
                    return verdict(DeployHealthState::Faulted, detail, unhealthy_devices);
                }
                // The declared policy must be the one in force, whatever else is
                // true: a project that asked for `safe_state` and runs under a
                // runtime that ignores it is unprotected, and nothing else here
                // would say so.
                if let Some(detail) = supervision_not_in_force(declared, r.supervision.as_ref()) {
                    return verdict(DeployHealthState::Unprotected, detail, unhealthy_devices);
                }
                // Before the mode and progress checks: a stopped tap freezes
                // the very `scan_count` they read, and the specific cause
                // beats a generic "progress not confirmed".
                let latest = tap
                    .last_fault
                    .as_deref()
                    .map(|t| format!(" (latest: {t})"))
                    .unwrap_or_default();
                if tap.running == Some(false) {
                    return verdict(
                        DeployHealthState::Unmonitored,
                        format!(
                            "the runtime's snapshot task has stopped: no history is recorded \
                             and no alarm is evaluated, and the scan count this check reads is \
                             frozen with it, so the program's progress cannot be confirmed{latest}"
                        ),
                        unhealthy_devices,
                    );
                }
                if let Some(ms) = tap.stalled_for_ms {
                    return verdict(
                        DeployHealthState::Unmonitored,
                        format!(
                            "the runtime's snapshot task is stuck on one snapshot ({ms} ms): \
                             history, process alarms, the scan count and the live feed are not \
                             updating, so the program's progress cannot be confirmed{latest}"
                        ),
                        unhealthy_devices,
                    );
                }
                if let (Some(before), Some(now)) = (tap_faults_before, tap.faults) {
                    if now > before {
                        return verdict(
                            DeployHealthState::Unmonitored,
                            format!(
                                "the runtime's snapshot task is failing ({before} -> {now} faults \
                                 between two reads): history and alarm evaluation are missing \
                                 snapshots{latest}"
                            ),
                            unhealthy_devices,
                        );
                    }
                }
                if tap.faults.is_some() {
                    tap_faults_before = tap.faults;
                }
                // A fault that has not recurred does not fail the deploy, but
                // the verdict must not read as if there had been none.
                let tap_note = match tap.faults {
                    Some(n) if n > 0 => format!(
                        "; the snapshot task recorded {n} fault(s) since the runtime started{latest}"
                    ),
                    _ => String::new(),
                };
                match r.mode.as_ref().map(|mode| mode.kind.as_str()) {
                    Some("paused" | "step") => {
                        return verdict(
                            DeployHealthState::NotRunning,
                            "the program is paused or single-stepping, not running continuously"
                                .into(),
                            unhealthy_devices,
                        )
                    }
                    Some("running") => {
                        if previous.as_ref().is_some_and(|p| r.advances_from(p)) {
                            return verdict(
                                DeployHealthState::Running,
                                format!(
                                    "the program is running ({} scans){tap_note}",
                                    r.scan_count.unwrap()
                                ),
                                unhealthy_devices,
                            );
                        }
                        detail = format!(
                            "runtime answered, but continuous scan progress was not confirmed \
                            (scan_count={:?}, uptime_secs={:?})",
                            r.scan_count, r.uptime_secs
                        );
                        previous = Some(r);
                    }
                    _ => {
                        detail = "runtime did not report a recognized execution mode".into();
                        previous = None;
                    }
                }
            }
            Ok(Err(e)) => {
                detail = e;
                previous = None;
            }
            Err(_) => {
                detail = "status read did not complete before the deadline".into();
                break;
            }
        }
        tokio::time::sleep_until((tokio::time::Instant::now() + poll).min(deadline)).await;
    }
    verdict(
        DeployHealthState::Unknown,
        format!(
            "program state unknown after {} s: {detail}; stopped state is not confirmed",
            window.as_secs()
        ),
        Vec::new(),
    )
}
