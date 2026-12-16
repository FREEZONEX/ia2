//! Edge orchestration: SSH-based probe, deploy, and attach.
//!
//! Trust model:
//!  - The dev machine has `ssh` available and resolves `host` via
//!    `~/.ssh/config` (keys, agent, jump hosts).
//!  - The edge box has `ia2-runtime` either pre-installed at
//!    `<install_dir>/current/runtime` (after `infra/install.sh`) or it's
//!    pushed by deploy.
//!  - A bounded SSH command forwards one HTTP request. Live event
//!    streams use a separate loopback listener owned by the attachment.

use ia2_engine::monitor::{SnapshotTapHealth, SupervisionInForce};
use ia2_engine::DeviceHealth;
use project::Edge;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

mod attachment;
mod deploy;
mod health;
mod proxy;
mod ssh;
#[cfg(test)]
mod tests;

pub use attachment::AttachmentRegistry;
pub use deploy::{deploy_to_edge, DeployError, DeployReport};
pub use proxy::{
    proxy_edge_runtime_get, proxy_edge_runtime_get_for_run, proxy_edge_runtime_op,
    EdgeRuntimeError, ProxyReply,
};
use ssh::first_line;

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct EdgeProbe {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub timer: Option<ia2_engine::TimerStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub retain: Option<ia2_engine::retain::RetainStatus>,
    /// `true` when the ssh + curl chain reached the runtime's `/health`.
    pub reachable: bool,
    /// Latest scan count from `/health`, if reachable.
    pub scan_count: Option<u64>,
    /// Uptime reported by the runtime's `/health`, if reachable.
    pub uptime_secs: Option<u64>,
    /// Runtime version (from `/status`), if reachable. Empty if probe
    /// stopped at the cheaper `/health` step.
    pub runtime_version: Option<String>,
    /// Whether every configured fieldbus device on the edge is connected.
    /// `Some(false)` means the runtime is up and scanning but at least one
    /// bus is down — inputs frozen, outputs dropped — which is emphatically
    /// NOT the same as "reachable". `None` when unreachable, or when the
    /// edge runs a build predating per-device health in `/health`.
    pub fieldbus_healthy: Option<bool>,
    /// Names of the devices behind a `fieldbus_healthy: Some(false)`, so a
    /// caller can say *which* bus died without a second round trip.
    pub unhealthy_devices: Vec<String>,
    /// `Some(true)` when the edge's scan watchdog has latched its outputs
    /// off. Such a runtime can remain reachable AND `fieldbus_healthy`
    /// while normal output publication is inhibited. Device safe-value
    /// acknowledgement is separate in `failsafe_status`. `None` when
    /// unreachable, or when the edge runs a build predating the flag.
    pub watchdog_tripped: Option<bool>,
    /// Why the outputs are latched off, when `watchdog_tripped` is true: the
    /// scan watchdog, an execution-budget trap, or the project's
    /// alarm-supervision policy. A reader must not call every latch a watchdog
    /// trip. `None` when not latched, when unreachable, or when the edge runs a
    /// build that predates the field (which could only have latched by the
    /// scan watchdog).
    pub latch_reason: Option<String>,
    /// Latest per-adapter safe-value attempts; null on older runtimes or
    /// before an attempt. Does not establish physical safety or wire delivery.
    pub failsafe_status: Option<ia2_engine::FailsafeStatus>,
    /// Why the edge's program stopped (a VM trap, say), when it did. Such a
    /// runtime is reachable — it answers HTTP — while running nothing, so
    /// like `watchdog_tripped` this must be read before calling the edge
    /// healthy. `None` when unreachable, while the program runs, or when
    /// the edge runs a build whose `/health` predates the field (its
    /// `/status` still carries `fault`).
    pub fault: Option<String>,
    /// Whether the edge's history, process alarms and `scan_count` are still
    /// being fed from its scan loop. A runtime whose feeding task has ended
    /// is reachable, fieldbus-healthy and running its program, while it
    /// records no history and evaluates no alarms, so a gate that reads only
    /// the fields above calls it healthy. `running: false` is the persistent
    /// state; a `faults` count that climbs between two probes means it is
    /// failing now. `None` when unreachable, or when the edge runs a build
    /// whose `/health` predates the field.
    pub snapshot_tap: Option<SnapshotTapHealth>,
    /// Frames skipped by the scan publisher before broadcast.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub snapshot_dropped: Option<u64>,
    /// Counts lost disk rows independently of in-memory snapshot delivery.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub history_persist_dropped: Option<u64>,
    /// The alarm-supervision policy the edge's runtime is actually enforcing
    /// (what it read at startup). `None` when unreachable, or when the runtime
    /// predates the field: for a project that declares `on_loss = "safe_state"`
    /// that means the declared protection is NOT in force, because such a
    /// runtime ignores the table. The post-restart check of a deploy compares
    /// this with the project's declaration.
    pub supervision: Option<SupervisionInForce>,
    /// First line of stderr / error message when unreachable. Gives the
    /// user enough hint to fix `~/.ssh/config` or `install_dir`.
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, TS)]
#[ts(export)]
pub struct AttachInfo {
    /// Unique to this listener. A local port number can be reused.
    pub attachment_id: String,
    /// Local TCP port the IDE backend should proxy to.
    pub local_port: u16,
}

/// A probe uses the same service lookup and framing as the read proxy.
pub async fn probe_edge(edge: &Edge) -> EdgeProbe {
    let body = match proxy_edge_runtime_get(edge, "health").await {
        Ok((_, body)) => body,
        Err(e) => return unreachable_probe(e.detail()),
    };
    ia2_engine::background::run(move || {
        probe_from_health_body(std::str::from_utf8(&body).expect("validated edge response"))
    })
    .await
    .unwrap_or_else(|e| unreachable_probe(e.to_string()))
}

fn unreachable_probe(error: String) -> EdgeProbe {
    EdgeProbe {
        retain: None,
        reachable: false,
        scan_count: None,
        uptime_secs: None,
        runtime_version: None,
        fieldbus_healthy: None,
        unhealthy_devices: vec![],
        watchdog_tripped: None,
        timer: None,
        latch_reason: None,
        failsafe_status: None,
        fault: None,
        snapshot_tap: None,
        snapshot_dropped: None,
        history_persist_dropped: None,
        supervision: None,
        error: Some(error),
    }
}

/// Map an edge runtime's `/health` body onto an `EdgeProbe`. Split out of
/// `probe_edge` so the wire contract is unit-testable without an ssh hop —
/// the whole class of bug this guards is "a field the edge sent got dropped
/// on the floor here", which no integration test would have caught either.
fn probe_from_health_body(body: &str) -> EdgeProbe {
    #[derive(Deserialize)]
    struct Health {
        // Optional diagnostic detail cannot override probe reachability
        // or obscure the alarm and output state on a different version.
        #[serde(default)]
        timer: Option<serde_json::Value>,
        #[serde(default)]
        retain: Option<ia2_engine::retain::RetainStatus>,
        status: String,
        uptime_secs: u64,
        scan_count: u64,
        /// Defaulted so probing an edge whose runtime predates per-device
        /// health degrades to "unknown" instead of failing the whole probe.
        #[serde(default)]
        fieldbus_healthy: Option<bool>,
        #[serde(default)]
        devices: Vec<DeviceHealth>,
        /// Defaulted for the same reason as `fieldbus_healthy`: an older
        /// edge build simply omits it, which must read as "unknown".
        #[serde(default)]
        watchdog_tripped: Option<bool>,
        /// Absent on an older edge build, which reads as "none reported".
        #[serde(default)]
        latch_reason: Option<String>,
        #[serde(default)]
        failsafe_status: Option<ia2_engine::FailsafeStatus>,
        /// Absent on an older edge build, which reads as "none reported".
        #[serde(default)]
        fault: Option<String>,
        /// Absent on an older edge build, which reads as "unknown".
        #[serde(default)]
        snapshot_tap: Option<SnapshotTapHealth>,
        #[serde(default)]
        snapshot_dropped: Option<u64>,
        #[serde(default)]
        history_persist_dropped: Option<u64>,
        /// Absent on a runtime that predates it, which reads as "unknown".
        #[serde(default)]
        supervision: Option<SupervisionInForce>,
    }
    let Ok(parsed) = serde_json::from_str::<Health>(body) else {
        return unreachable_probe(format!("unexpected body: {}", first_line(body)));
    };
    if parsed.status != "ok" {
        return unreachable_probe(format!("runtime not ok: {}", parsed.status));
    }
    EdgeProbe {
        retain: parsed.retain,
        reachable: true,
        scan_count: Some(parsed.scan_count),
        uptime_secs: Some(parsed.uptime_secs),
        runtime_version: None,
        fieldbus_healthy: parsed.fieldbus_healthy,
        unhealthy_devices: parsed
            .devices
            .iter()
            .filter(|d| !d.healthy)
            .map(|d| d.name.clone())
            .collect(),
        watchdog_tripped: parsed.watchdog_tripped,
        timer: parsed.timer.and_then(|v| serde_json::from_value(v).ok()),
        latch_reason: parsed.latch_reason,
        failsafe_status: parsed.failsafe_status,
        fault: parsed.fault,
        snapshot_tap: parsed.snapshot_tap,
        snapshot_dropped: parsed.snapshot_dropped,
        history_persist_dropped: parsed.history_persist_dropped,
        supervision: parsed.supervision,
        error: None,
    }
}
