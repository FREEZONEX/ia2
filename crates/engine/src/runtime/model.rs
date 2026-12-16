//! Observations and command results shared by the IDE and edge hosts.
use crate::DebugValue;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use ts_rs::TS;

/// Static access for the current project. Runtime state, transport and
/// value bounds still apply independently at command execution.
#[derive(Debug, Clone, Copy, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum VarAccess {
    ReadOnly,
    ForceOnly,
    Write,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct VarValue {
    pub name: String,
    pub type_name: std::borrow::Cow<'static, str>,
    /// Display-formatted value (IDE-facing): `12.5`, `16#1637`,
    /// `TRUE`, `'text'`.
    pub value: String,
    /// Raw 64-bit VM slot the display string was formatted from.
    /// Decode with `monitor::typed_value` (REAL = IEEE-754 bits in the
    /// low 32, LREAL = full 64). STRING values don't live in the slot —
    /// their bits are 0 and `value` is authoritative.
    ///
    /// NOTE for JS consumers: serialized as a JSON number, exact only
    /// up to 2^53 — decode bits in Rust (northbound/alarms do), not in
    /// the browser.
    #[ts(type = "number")]
    pub bits: u64,
    /// Numeric reading for charts and bindings. TIME is in ms, LTIME in ns.
    /// Null for non-numeric types, non-finite values and integers outside
    /// the JavaScript safe range. Absent on older runtimes.
    #[ts(optional = nullable)]
    pub numeric: Option<f64>,
    /// Older snapshots do not report access.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub access: Option<VarAccess>,
    /// Field input provenance and quality. Absent for internal/output variables.
    /// A stale value is last-known (or not yet acquired), never live feedback.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub input: Option<InputQuality>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct InputQuality {
    pub device: String,
    pub channel: String,
    pub stale: bool,
}

/// A contiguous run of snapshot rows in the order of `vars`. Zero-row
/// instances are permitted. The layout is fixed until the next run.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SnapshotInstance {
    pub instance: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct VarSnapshot {
    /// A command derived from this frame can name the run it belongs to.
    #[ts(optional)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Monotonic per-run capture attempt, including while paused.
    /// Publisher drops leave a gap. Distinguish an old cached frame from a
    /// post-command capture without relying on wall-clock ordering.
    #[ts(optional)]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "number")]
    pub sequence: Option<u64>,
    pub timestamp_us: u64,
    pub scan_count: u64,
    /// Ownership for tags published bare. Older runtimes omit the layout.
    #[ts(optional)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instances: Option<Arc<Vec<SnapshotInstance>>>,
    pub vars: Vec<Arc<VarValue>>,
    /// Sorted zero-based indices changed since sequence - 1. None
    /// means a full sample is required. Never part of snapshot JSON.
    #[serde(skip)]
    #[ts(skip)]
    pub changes: Option<Vec<u32>>,
    /// Health sampled with these values, including devices that never connected.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub device_health: Option<Vec<DeviceHealth>>,
}

/// One subdevice on an EtherCAT bus, as reported by `/discover`.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct DiscoveredSlave {
    pub index: u16,
    pub name: String,
    pub vendor_id: u32,
    pub product_id: u32,
    pub input_bytes: u16,
    pub output_bytes: u16,
}

/// Per-device connect outcome plus (for EtherCAT) the discovered bus
/// topology. Surfaced by the runtime's `/discover` endpoint so the IDE
/// can see which devices actually connected, why a connect failed, and
/// what's on the bus — the truth that otherwise only hits the logs.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct DeviceReport {
    pub name: String,
    /// `"modbus"` | `"ethercat"`.
    pub protocol: String,
    pub connected: bool,
    /// Connect error (first line) when `connected` is false.
    pub error: Option<String>,
    /// EtherCAT subdevices (empty for Modbus / failed connects).
    pub slaves: Vec<DiscoveredSlave>,
}

/// Live transport health of one configured device, refreshed by the scan
/// loop every round from [`iocore::IoDevice::is_healthy`]. This is the monitor-layer
/// consumer that flag was designed for: while a device's background link is
/// down its inputs keep serving the last-known mirror, and nothing in the
/// variable values themselves reveals that — only this flag does.
///
/// Devices that failed the initial connect appear here too, initially
/// `healthy: false`, so a project configured for a device that never came
/// up is just as visible as one that dropped mid-run.
/// `Deserialize` as well as `Serialize`: the IDE server parses this back
/// out of a *remote* edge runtime's `/health` when probing it, so the same
/// type describes local and edge fieldbus health.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DeviceHealth {
    pub name: String,
    /// `true` = transport believed good, variable values are live.
    /// `false` = connect failed, link down, or a cycle handoff fault; input
    /// variables are frozen at last-known values.
    pub healthy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub cycle: Option<iocore::cycle::CycleStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub modbus: Option<iocore::ModbusDiagnostics>,
}

pub use project::Device as DeviceSpec;

/// Receipt for a write applied to VM memory. A disconnected adapter is
/// reported separately. Even a healthy transport cannot prove that an
/// output reached its device or that a physical action took place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOutcome {
    /// A frame with a strictly larger sequence was captured after this write.
    pub sample_after: u64,
    pub value: DebugValue,
    pub undelivered_device: Option<String>,
}

/// Reasons a variable write can't be honoured.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeWriteError {
    #[error("unknown variable '{0}' — not in the program's debug map")]
    UnknownVariable(String),
    #[error("{0}")]
    InvalidTarget(String),
    #[error("scan loop has stopped — no writes will reach the VM")]
    Disconnected,
    #[error("scan command queue is full")]
    Busy,
    #[error("vm trap during write: {0}")]
    Vm(String),
    /// Denied by the project's `[governance]` table. The payload is the
    /// variable name followed by the specific reason in parentheses —
    /// the HTTP layers wrap it verbatim, so the caller always learns
    /// WHY (no rule, degenerate rule bounds, unclampable value, …).
    #[error("write to '{0}' rejected by project governance")]
    GovernanceDenied(String),
}

/// One adapter whose requested safe-value operation did not acknowledge success.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DeviceFailsafeError {
    pub device: String,
    pub error: String,
}

/// Safe-value attempts for this run, distinct from its software output inhibit.
/// An acknowledgement describes the adapter call only: it does not establish
/// transmission on the wire, physical state, or a universally safe value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct FailsafeStatus {
    /// Attempts queued or currently awaiting an adapter response.
    pub pending: Vec<String>,
    pub acknowledged: Vec<String>,
    /// A previous failure remains here while its explicit retry is pending.
    pub unconfirmed: Vec<DeviceFailsafeError>,
}

/// The output inhibit remains set even when safe-value calls fail.
#[derive(Debug, thiserror::Error)]
pub enum OutputLatchError {
    #[error("scan loop has stopped — output latch acknowledgement unavailable")]
    Disconnected,
    #[error("outputs inhibited, but adapter failsafe acknowledgement failed: {errors:?}")]
    FailsafeUnconfirmed { errors: Vec<DeviceFailsafeError> },
}

/// The completion that missed its deadline. Delay includes earlier
/// programs sharing the same release. Duration begins at input dispatch.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, TS)]
#[ts(export)]
pub struct MissedDeadline {
    pub scan_count: u64,
    pub start_delay_ns: u64,
    pub duration_ns: u64,
}

/// The consecutive misses that triggered output inhibition, oldest first.
#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[ts(export)]
pub struct WatchdogWindow {
    pub instance: Arc<str>,
    pub period_ms: u64,
    pub misses: [MissedDeadline; super::WATCHDOG_OVERRUN_THRESHOLD as usize],
}

/// Timer-driven units only. A late start has already consumed the
/// complete period before any input, program or output work can run.
#[derive(Clone, Debug, Deserialize, Serialize, TS)]
#[ts(export)]
pub struct TimerStatus {
    /// Frozen at the first deadline latch, even as the live metrics advance.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub watchdog: Option<WatchdogWindow>,
    pub last_start_delay_us: u64,
    pub max_start_delay_us: u64,
    pub late_starts: u64,
    /// Optional SCHED_RR priority verified on the Linux timer thread.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub linux_rt_priority: Option<u32>,
    /// Verified Mach thread importance on the ordinary time-sharing path.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub macos_precedence: Option<u32>,
    /// Explicit Mach computation budget verified at startup, when configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub macos_budget_us: Option<u32>,
}
