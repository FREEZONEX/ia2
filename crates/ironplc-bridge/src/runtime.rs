//! Bridges the ironplc VM scan loop to:
//!  - `tokio::sync::broadcast` for streaming `VarSnapshot`s to subscribers.
//!  - `iocore::IoDevice` adapters for reading inputs before `run_round` and
//!    writing outputs after.
//!
//! The scan thread is a dedicated `std::thread` that hosts a single-thread
//! tokio runtime; everything bus-related runs inside it. ironplc's
//! VM execution is synchronous but interruptible through its instruction hook.
//!
//! Multi-PROGRAM execution (ADR-0001): the one scan thread hosts N
//! `VmRunning` instances ("units"), one per scheduled PROGRAM instance,
//! each compiled into its own `Container`. Every unit keeps its own
//! cadence anchor from its task's interval; units due on the same tick
//! run in task-priority order (then tasks.toml declaration order).
//! Devices stay owned by the thread and are shared across units
//! sequentially — no concurrency on the bus.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::execution::{run_scan, ScanOutcome};
use crate::monitor::operations::Operations;
use crate::retain;
use iocore::{ChannelValue, IoDevice};

#[path = "runtime_failsafe.rs"]
mod runtime_failsafe;
#[path = "runtime_snapshot.rs"]
mod runtime_snapshot;
use ironplc_container::debug_format::VariableRenderer;
use ironplc_container::debug_section::iec_type_tag;
use ironplc_container::Container;
use ironplc_container::VarIndex;
use ironplc_vm::{Vm, VmBuffers, VmRunning};
use project::{Direction, Mapping, ProtocolConfig, WriteGovernance, WriteMode};
use runtime_failsafe::FailsafeJobs;
use runtime_snapshot::SnapshotPublisher;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct VarValue {
    pub name: String,
    pub type_name: String,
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

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct VarSnapshot {
    pub timestamp_us: u64,
    pub scan_count: u64,
    pub vars: Vec<VarValue>,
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
/// loop every round from [`IoDevice::is_healthy`]. This is the monitor-layer
/// consumer that flag was designed for: while a device's background link is
/// down its inputs keep serving the last-known mirror, and nothing in the
/// variable values themselves reveals that — only this flag does.
///
/// Devices that failed the initial connect appear here too, permanently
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

#[derive(Clone, Debug)]
pub struct DeviceSpec {
    pub name: String,
    pub config: ProtocolConfig,
}

/// An applied write, plus whether it can currently reach the field.
///
/// `value` always landed in the VM. A refusal would be the wrong answer
/// here: the variable may be a Stop, and a Stop that reaches the plant
/// late when the link comes back beats one that was never commanded.
/// What must not happen is reporting a bare success — the operator would
/// read "sent" as "stopped".
///
/// `undelivered_device` names the device whose transport is down, when the
/// variable has an Output mapping onto one. `None` means either the value
/// is reaching the field or the variable is internal to the program (no
/// Output mapping — nothing to deliver).
///
/// This is transport health only. A healthy link does NOT prove the value
/// took effect: a slave can sit in SAFEOP, mask its own outputs, or hold
/// configured safe values after a watchdog trip. The HMI's Stop is not a
/// safety function under any of these outcomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOutcome {
    pub value: i32,
    pub undelivered_device: Option<String>,
}

/// Reasons a variable write can't be honoured.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeWriteError {
    #[error("unknown variable '{0}' — not in the program's debug map")]
    UnknownVariable(String),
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

type SharedFailsafeStatus = Arc<std::sync::Mutex<Option<FailsafeStatus>>>;

type LatchAck = tokio::sync::oneshot::Sender<Result<bool, OutputLatchError>>;

struct LatchRequest {
    reason: String,
    ack: LatchAck,
}

const COMMAND_QUEUE_CAPACITY: usize = 128;
const COMMANDS_PER_ROUND: usize = 16;
const PULSE_RESETS_PER_ROUND: usize = 16;

type VarSlot = (usize, u16);

/// Keep only the current pulse per resolved slot. The deadline index lets
/// the scan check for expired pulses without walking long-running timers.
#[derive(Default)]
struct PulseDeadlines {
    slots: HashMap<VarSlot, Instant>,
    deadlines: BTreeSet<(Instant, VarSlot)>,
}

impl PulseDeadlines {
    fn clear(&mut self, slot: VarSlot) {
        if let Some(deadline) = self.slots.remove(&slot) {
            self.deadlines.remove(&(deadline, slot));
        }
    }

    fn set(&mut self, slot: VarSlot, deadline: Option<Instant>) {
        self.clear(slot);
        if let Some(deadline) = deadline {
            self.slots.insert(slot, deadline);
            self.deadlines.insert((deadline, slot));
        }
    }

    fn pop_expired(&mut self, now: Instant) -> Option<VarSlot> {
        let &(deadline, slot) = self.deadlines.first()?;
        if deadline > now {
            return None;
        }
        self.clear(slot);
        Some(slot)
    }
}

/// Out-of-band commands the scan loop drains between rounds. Used so
/// HTTP handlers (in the server's tokio runtime) can poke the VM (which
/// lives on a dedicated std::thread + current_thread runtime).
// The "Variable" postfix on every variant is intentional — these are
// commands that target a named runtime variable, and the postfix makes
// `RuntimeCommand::WriteVariable` self-documenting at the call site.
#[allow(clippy::enum_variant_names)]
enum RuntimeCommand {
    SdoHandle {
        name: String,
        ack: tokio::sync::oneshot::Sender<
            Result<Arc<dyn iocore::sdo::SdoUpload>, iocore::sdo::SdoError>,
        >,
    },
    /// One-shot variable write — applied once, may be overwritten by
    /// the program in subsequent scans. Use `ForceVariable` to keep a
    /// value pinned. A successful write replaces any earlier pulse owner.
    WriteVariable {
        name: String,
        value: i32,
        pulse_ms: Option<u32>,
        ack: tokio::sync::oneshot::Sender<Result<WriteOutcome, RuntimeWriteError>>,
    },
    /// Pin a variable's value: every scan begins by writing `value`
    /// into the VM after the input phase but before `run_round`, so the
    /// program sees the forced value and field outputs reflect it.
    /// Calling Force again with the same name updates the value.
    ForceVariable {
        name: String,
        value: i32,
        ack: tokio::sync::oneshot::Sender<Result<i32, RuntimeWriteError>>,
    },
    /// Stop pinning a variable. The variable resumes normal program-
    /// driven behaviour from the next scan onwards. No-op if the name
    /// wasn't currently forced.
    UnforceVariable {
        name: String,
        ack: tokio::sync::oneshot::Sender<Result<(), RuntimeWriteError>>,
    },
    /// Fault injection: stall each of the next `scans` **ticks** by
    /// `stall_ms` of real wall-clock time. The stall happens INSIDE the
    /// measured scan window, so the cadence check at the bottom of the
    /// scan sees a genuinely late scan and the overrun watchdog trips
    /// through its production code path — no test-only shortcut. This is
    /// the only way a `cs sim` scenario can drive a timing fault
    /// deterministically; a CPU-burn program depends on host speed and
    /// proves nothing on a fast machine.
    InjectScanStall {
        stall_ms: u64,
        scans: u32,
        ack: tokio::sync::oneshot::Sender<()>,
    },
}

/// Scan-loop execution mode. Mutated by the HTTP API / CLI via
/// `ProgramHandle::pause / resume / step`; the scan loop reads it at
/// the top of every round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RuntimeMode {
    /// Default — run continuously at the configured cycle rate.
    Running,
    /// Halt scan execution: no inputs are read into the program, the
    /// program does NOT advance, and the scan loop pushes no new
    /// outputs. Variable writes still update the VM between rounds.
    /// Force commands register overrides while paused; those overrides
    /// are applied to the VM on the next scan. Output synchronization
    /// resumes on the first round after `resume` / `step`.
    ///
    /// This is NOT a safe state and does not stop the plant. Only the scan
    /// loop pauses: each adapter's own worker (the EtherCAT cyclic thread
    /// with its gear tick, the Modbus poll task) keeps running and keeps
    /// sending whatever it was last given, so a drive that was moving keeps
    /// the last target it had. Latching inhibits normal output publication
    /// and requests configured safe values; inspect the acknowledgement
    /// report rather than treating that request as de-energisation.
    Paused,
    /// Run `remaining` scan cycles then automatically transition to
    /// `Paused`. Decremented atomically at the bottom of each cycle.
    Step { remaining: u32 },
}

/// Lock-free atomic representation of [`RuntimeMode`]:
///   - `0` = `Running`
///   - `1` = `Paused`
///   - `(2 << 32) | remaining` = `Step { remaining }`
///
/// The scan thread reads this on every tick without taking any mutex, and
/// `finish_step_tick` uses a compare-exchange loop so a concurrent `pause()`
/// or `resume()` that lands during a stepped tick is never overwritten.
struct AtomicMode(AtomicU64);

impl AtomicMode {
    const RUNNING: u64 = 0;
    const PAUSED: u64 = 1;
    const STEP_TAG: u64 = 2 << 32;

    fn new(mode: RuntimeMode) -> Self {
        Self(AtomicU64::new(Self::encode(mode)))
    }

    fn encode(mode: RuntimeMode) -> u64 {
        match mode {
            RuntimeMode::Running => Self::RUNNING,
            RuntimeMode::Paused => Self::PAUSED,
            RuntimeMode::Step { remaining } => Self::STEP_TAG | u64::from(remaining),
        }
    }

    fn decode(raw: u64) -> RuntimeMode {
        match raw >> 32 {
            0 if raw == Self::RUNNING => RuntimeMode::Running,
            0 => RuntimeMode::Paused,
            _ => RuntimeMode::Step {
                remaining: raw as u32,
            },
        }
    }

    fn load(&self) -> RuntimeMode {
        Self::decode(self.0.load(Ordering::Acquire))
    }

    fn store(&self, mode: RuntimeMode) {
        self.0.store(Self::encode(mode), Ordering::Release);
    }
}

/// Book one finished scheduler tick against a `Step` request. Decides from the
/// mode as it is NOW, not as the tick began: a `pause` or `resume` that
/// arrived during the tick stands, instead of being overwritten with a stale
/// `Step { remaining - 1 }` that would keep a paused program stepping.
fn finish_step_tick(mode: &AtomicMode) {
    let mut cur = mode.0.load(Ordering::Acquire);
    while let RuntimeMode::Step { remaining } = AtomicMode::decode(cur) {
        let next = if remaining <= 1 {
            AtomicMode::PAUSED
        } else {
            AtomicMode::STEP_TAG | u64::from(remaining - 1)
        };
        match mode
            .0
            .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => break,
            Err(observed) => cur = observed,
        }
    }
}

type AxisCaptureSlot = std::sync::OnceLock<(String, Arc<dyn iocore::axis_capture::AxisCapture>)>;

/// Cheap-to-clone handle to a running scan loop. Multiple clones share the
/// same `stop` flag, snapshot fan-out, and command queue. Drop the last
/// clone to let resources go; explicit `.stop()` is preferred for clean
/// shutdown.
#[derive(Clone)]
pub struct ProgramHandle {
    /// There can be at most one scan-synchronized adapter. Keep its
    /// passive observer accessible without queuing work on the scan loop.
    axis_capture: Arc<AxisCaptureSlot>,
    observation_session: String,
    stop: Arc<AtomicBool>,
    retain: Arc<retain::RetainControl>,
    operations: Option<Arc<Operations>>,
    snapshot_tx: broadcast::Sender<VarSnapshot>,
    cmd_tx: tokio::sync::mpsc::Sender<RuntimeCommand>,
    latch_tx: tokio::sync::mpsc::Sender<LatchRequest>,
    /// Shared lock-free execution mode. Updated by HTTP/CLI threads and read
    /// by the scan thread every tick with zero mutex contention.
    mode: Arc<AtomicMode>,
    /// Currently-forced variables: name → pinned i32 value. The scan
    /// loop applies these in order on every cycle (after input read,
    /// before run_round). Mirrored here so the HTTP layer can return
    /// the active force set without a round-trip through the cmd
    /// queue.
    forces: Arc<std::sync::Mutex<HashMap<String, i32>>>,
    /// Scan deadlines missed since this program started, summed over units,
    /// and the longest streak any unit is currently on.
    ///
    /// The log says this ONCE per unit and then suppresses itself, so after
    /// the first line scrolls away nothing answers "is it still overrunning?".
    /// `watchdog_tripped` only answers the terminal case. These two cover the
    /// middle: a total that climbs between polls means deadlines are being
    /// missed right now, and the streak is the distance to
    /// [`WATCHDOG_OVERRUN_THRESHOLD`].
    ///
    /// They describe the ACHIEVED cadence, which `scan_period_ms` — a
    /// configured number — cannot.
    scan_overruns: Arc<AtomicU64>,
    consecutive_scan_overruns: Arc<AtomicU32>,
    /// Execution time of the most recent scan tick and peak scan tick in
    /// microseconds (lock-free, updated once per tick on the scan thread).
    last_scan_us: Arc<AtomicU64>,
    max_scan_us: Arc<AtomicU64>,
    /// The fastest unit's task interval, in ms, normalised exactly as
    /// `UnitClock::interval` is. Fixed for the life of a run, so a plain
    /// value rather than a shared cell.
    ///
    /// This is the cadence at which a snapshot's `scan_count` can advance —
    /// `scan_count` is the max across units, so the fastest task sets it.
    /// Clients that judge "is this live data current?" need it: `interval_ms`
    /// has no upper bound, and on a 5 s-cycle project a 4 s-old value is the
    /// newest one that exists. Without this they have to guess from observed
    /// gaps, which a stalled stream inflates.
    scan_period_ms: u32,
    /// Per-device connect reports (connected/failed + EtherCAT topology),
    /// set once after the initial connect pass. Shared so the HTTP layer
    /// can serve /discover without a scan-loop round-trip.
    device_reports: Arc<std::sync::Mutex<Vec<DeviceReport>>>,
    /// Live per-device transport health, seeded after the connect pass and
    /// refreshed by the scan loop each round. Shared so the HTTP layer can
    /// serve health without a scan-loop round-trip.
    device_health: Arc<std::sync::Mutex<Vec<DeviceHealth>>>,
    /// Latched `true` once output writes are inhibited. This remains true
    /// even when adapter safe-value calls fail; it does not establish the
    /// field's actual state. Monotonic — only a restart clears it.
    ///
    /// Shared for the same reason `device_health` is: after a trip the VM
    /// keeps computing, `scan_count` keeps advancing and every variable
    /// looks normal, so nothing in a snapshot reveals that the plant has
    /// stopped being driven. Without this flag a UI cannot tell a healthy
    /// run from a latched one.
    watchdog_tripped: Arc<AtomicBool>,
    /// Why the outputs are latched off, once they are: the scan watchdog
    /// (with the unit and the streak), an execution-budget trap, or an
    /// explicit [`ProgramHandle::latch_outputs_off`] request. Written BEFORE
    /// `watchdog_tripped` is set, so a reader that sees the latch sees its
    /// reason; the first reason stands.
    latch_reason: Arc<std::sync::Mutex<Option<String>>>,
    /// Adapter acknowledgements are tracked independently of output inhibition.
    failsafe_status: SharedFailsafeStatus,
    /// Why the scan loop died, if it died: set exactly once — to the trap
    /// message when a VM trap stops the plant, or to the panic payload if
    /// the loop panicked — and never on a clean stop. A `watch` channel
    /// rather than a plain slot because the handle itself keeps the
    /// snapshot broadcast alive, so "stream closed" can never signal a
    /// fault — watchers must be woken by the fault WRITE itself. The
    /// sender lives on the scan thread; it drops (closing the watch) on
    /// clean exit.
    fault: tokio::sync::watch::Receiver<Option<String>>,
    /// The scan thread's join handle, shared so `shutdown` can join it
    /// from any clone. `Some` until the first `shutdown` takes it. Joining
    /// is how a caller waits for the always-run failsafe pass + per-device
    /// teardown (EtherCAT thread join) to actually finish.
    thread: Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>>,
    /// Never sends a value. Closes only after the reconnect worker has
    /// dropped its adapters and I/O runtime, including on panic.
    reconnect_done: tokio::sync::watch::Receiver<()>,
}

impl ProgramHandle {
    pub fn axis_capture(&self, device: &str) -> Option<Arc<dyn iocore::axis_capture::AxisCapture>> {
        self.axis_capture
            .get()
            .filter(|(name, _)| name == device)
            .map(|(_, capture)| capture.clone())
    }

    /// Call after shutdown, while this handle still owns the passive observer.
    pub fn freeze_axis_capture_for_shutdown(&self) -> Option<Arc<iocore::axis_capture::Capture>> {
        let (_, capture) = self.axis_capture.get()?;
        capture.freeze_for_shutdown()
    }

    pub fn retain(&self) -> Arc<retain::RetainControl> {
        self.retain.clone()
    }

    pub fn operations(&self) -> Option<Arc<Operations>> {
        self.operations.clone()
    }

    /// Identity of this run, not of a drive power cycle or a mechanical origin.
    pub fn observation_session(&self) -> &str {
        &self.observation_session
    }

    /// Cooperative stop. The scan loop checks the flag between rounds, so a
    /// healthy scan in flight finishes, publishes, and the final RETAIN
    /// checkpoint is written. A scan still running `STOP_GRACE` after the flag
    /// was first sampled (sampled every 256 VM opcodes) is treated as hung and
    /// discarded: nothing of it is published and the final RETAIN flush is
    /// skipped. Adapter calls still finish under their own timeout/teardown
    /// policies.
    ///
    /// Fire-and-forget: returns immediately, doesn't wait for the failsafe
    /// pass. Use `shutdown` to wait for the bounded failsafe/teardown
    /// attempts before proceeding (clean process exit).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Graceful, awaitable stop for a clean process exit. Requests stop,
    /// then JOINS the scan thread — which runs its always-on failsafe pass
    /// (request each adapter's configured safe values) and each device's
    /// `shutdown` before it returns. Safe-value results remain available in
    /// [`Self::failsafe_status`]; device failures are also logged. Completion
    /// does not establish transmission or physical output state.
    ///
    /// The scan thread waits at most `RECONNECT_JOIN_GRACE` for the background
    /// reconnect worker, so a device still mid-connect delays this by at most
    /// that long; the closing log line then says the worker's outcome is
    /// unconfirmed rather than "exited cleanly".
    /// Use [`Self::wait_for_teardown`] before starting a replacement run;
    /// a worker beyond this grace may still write its late failsafe.
    ///
    /// Unlike `stop`, this waits for completion, so the runtime can drive
    /// the plant safe before exiting rather than racing the service
    /// supervisor's kill timeout. Polling completion before joining keeps
    /// cancellation safe: a caller's timeout cannot leave a blocking join
    /// behind that wedges Tokio runtime destruction. Concurrent callers all
    /// wait for completion; one joins the finished thread.
    pub async fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        loop {
            let finished = {
                let mut slot = self.thread.lock().unwrap_or_else(|e| e.into_inner());
                match slot.as_ref() {
                    None => return,
                    Some(thread) if thread.is_finished() => slot.take(),
                    Some(_) => None,
                }
            };
            if let Some(thread) = finished {
                if thread.join().is_err() {
                    tracing::error!(
                        "scan thread panicked during shutdown; inspect preceding failsafe errors"
                    );
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Stop and wait for both the scan thread and any late reconnect cleanup.
    /// Unlike `shutdown`, this has no reconnect grace limit. A caller may
    /// time out or cancel its wait, but must not start a replacement until a
    /// subsequent wait completes. Clones can wait independently. Completion
    /// means no further calls from this run, not confirmed physical safety.
    pub async fn wait_for_teardown(&self) {
        self.shutdown().await;
        // No values are sent, so closure is the only possible notification.
        let _ = self.reconnect_done.clone().changed().await;
    }

    /// Subscribe to the per-cycle VarSnapshot stream.
    pub fn subscribe(&self) -> broadcast::Receiver<VarSnapshot> {
        self.snapshot_tx.subscribe()
    }

    /// Poke a variable while the program is running. Used by debug agents
    /// to force a state (toggle a setpoint, simulate an event flag, etc.).
    ///
    /// The write is applied between scan rounds, so it's seen by the next
    /// cycle's logic. Returns the value that was written; an error if the
    /// name doesn't resolve to a known variable or the VM traps.
    ///
    /// Name resolution (multi-PROGRAM runs): a bare name targets the
    /// first unit (tasks.toml declaration order) that declares it;
    /// `instance.variable` targets that PROGRAM instance explicitly
    /// (instance match is case-insensitive).
    pub async fn write_variable(
        &self,
        name: &str,
        value: i32,
    ) -> Result<WriteOutcome, RuntimeWriteError> {
        self.queue_write(name, value, None)?.await
    }

    /// The scan owns both halves of the pulse as soon as it applies the write.
    pub(crate) async fn write_pulse(
        &self,
        name: &str,
        value: i32,
        pulse_ms: u32,
    ) -> Result<WriteOutcome, RuntimeWriteError> {
        self.queue_write(name, value, Some(pulse_ms))?.await
    }

    /// Resolve on the scan thread, then await the mailbox OUTSIDE that thread.
    pub async fn sdo_upload(
        &self,
        device: &str,
        address: iocore::sdo::SdoAddress,
    ) -> Result<iocore::sdo::SdoValue, iocore::sdo::SdoError> {
        use iocore::sdo::SdoError;
        let (ack, rx) = tokio::sync::oneshot::channel();
        self.queue_command(RuntimeCommand::SdoHandle {
            name: device.into(),
            ack,
        })
        .map_err(|error| match error {
            RuntimeWriteError::Busy => SdoError::Busy,
            _ => SdoError::Unavailable("program stopped".into()),
        })?;
        let handle = tokio::time::timeout(Duration::from_secs(1), rx)
            .await
            .map_err(|_| SdoError::Timeout)?
            .map_err(|_| SdoError::Unavailable("program stopped".into()))??;
        handle.upload(address).await
    }

    fn queue_command(&self, command: RuntimeCommand) -> Result<(), RuntimeWriteError> {
        use tokio::sync::mpsc::error::TrySendError;
        self.cmd_tx.try_send(command).map_err(|error| match error {
            TrySendError::Full(_) => RuntimeWriteError::Busy,
            TrySendError::Closed(_) => RuntimeWriteError::Disconnected,
        })
    }

    /// Send the write command now; the returned future waits for its ack.
    fn queue_write(
        &self,
        name: &str,
        value: i32,
        pulse_ms: Option<u32>,
    ) -> Result<
        impl std::future::Future<Output = Result<WriteOutcome, RuntimeWriteError>> + Send + 'static,
        RuntimeWriteError,
    > {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        self.queue_command(RuntimeCommand::WriteVariable {
            name: name.to_string(),
            value,
            pulse_ms,
            ack: ack_tx,
        })?;
        Ok(async move { ack_rx.await.unwrap_or(Err(RuntimeWriteError::Disconnected)) })
    }

    /// Pin a variable to a fixed value. Until `unforce_variable` is
    /// called with the same name, the scan loop will write `value`
    /// back into the VM at the start of every cycle — so program
    /// writes get overridden each round and field inputs can't push
    /// through. Forces survive across scan cycles, unlike one-shot
    /// `write_variable`. Returns the value that was applied.
    ///
    /// Names resolve like `write_variable`: bare → first unit that has
    /// the variable, `instance.variable` → that unit explicitly.
    pub async fn force_variable(&self, name: &str, value: i32) -> Result<i32, RuntimeWriteError> {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        self.queue_command(RuntimeCommand::ForceVariable {
            name: name.to_string(),
            value,
            ack: ack_tx,
        })?;
        ack_rx.await.map_err(|_| RuntimeWriteError::Disconnected)?
    }

    /// Inject an artificial stall into the next `scans` **ticks**,
    /// `stall_ms` each. Counted in ticks, not unit-scans: the watchdog
    /// counts consecutive overruns *per unit*, and one stall makes every
    /// unit due in that tick late, so a per-unit-scan budget burned N x
    /// too fast on an N-unit project and never reached the threshold. With `stall_ms` comfortably over the task interval and
    /// `scans` at least `WATCHDOG_OVERRUN_THRESHOLD + 1`, the scan
    /// watchdog trips through its real code path a few hundred
    /// milliseconds later. Backs `POST /api/runtime/inject-scan-stall`
    /// and the `inject` scenario step — a test primitive; on a live
    /// plant this deliberately drives the runtime into failsafe.
    pub async fn inject_scan_stall(
        &self,
        stall_ms: u64,
        scans: u32,
    ) -> Result<(), RuntimeWriteError> {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        self.queue_command(RuntimeCommand::InjectScanStall {
            stall_ms,
            scans,
            ack: ack_tx,
        })?;
        ack_rx.await.map_err(|_| RuntimeWriteError::Disconnected)
    }

    /// Release a forced variable. The variable resumes program-driven
    /// behaviour next scan. No-op if the variable wasn't forced.
    pub async fn unforce_variable(&self, name: &str) -> Result<(), RuntimeWriteError> {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        self.queue_command(RuntimeCommand::UnforceVariable {
            name: name.to_string(),
            ack: ack_tx,
        })?;
        ack_rx.await.map_err(|_| RuntimeWriteError::Disconnected)?
    }

    /// List currently-forced (name, value) pairs. Cheap — reads from
    /// the shared map, no scan-loop round-trip.
    pub fn forces(&self) -> Vec<(String, i32)> {
        self.forces
            .lock()
            .ok()
            .map(|m| {
                let mut out: Vec<(String, i32)> = m.iter().map(|(k, &v)| (k.clone(), v)).collect();
                out.sort_by(|a, b| a.0.cmp(&b.0));
                out
            })
            .unwrap_or_default()
    }

    /// Read the current execution mode (Running / Paused / Step{N}).
    pub fn mode(&self) -> RuntimeMode {
        self.mode.load()
    }

    /// Halt the scan loop. The current round finishes first; subsequent
    /// rounds are skipped until `resume` or `step` is called. The program
    /// stops advancing and no new outputs are pushed, but adapters keep
    /// sending what they were last given — see [`RuntimeMode::Paused`]; this
    /// is a debug stop, not a way to de-energise.
    pub fn pause(&self) {
        self.mode.store(RuntimeMode::Paused);
    }

    /// Resume normal continuous scanning. No-op if already running.
    pub fn resume(&self) {
        self.mode.store(RuntimeMode::Running);
    }

    /// Run `cycles` scan rounds then auto-pause. Calling `step` while
    /// in Step mode resets the remaining count.
    pub fn step(&self, cycles: u32) {
        self.mode.store(if cycles == 0 {
            RuntimeMode::Paused
        } else {
            RuntimeMode::Step { remaining: cycles }
        });
    }

    /// Snapshot of per-device connect reports (connected/failed + EtherCAT
    /// topology). Empty until the initial connect pass completes.
    pub fn device_reports(&self) -> Vec<DeviceReport> {
        self.device_reports
            .lock()
            .map(|r| r.clone())
            .unwrap_or_default()
    }

    /// Live per-device transport health (see [`DeviceHealth`]). Empty until
    /// the initial connect pass completes. A device that failed to connect
    /// is reported permanently unhealthy; a connected device reflects its
    /// adapter's [`IoDevice::is_healthy`] as of the last scan round.
    pub fn device_health(&self) -> Vec<DeviceHealth> {
        self.device_health
            .lock()
            .map(|h| h.clone())
            .unwrap_or_default()
    }

    /// The fastest task interval in ms — the cadence at which `scan_count`
    /// can advance. See the field docs for why a client needs it.
    pub fn scan_period_ms(&self) -> u32 {
        self.scan_period_ms
    }

    /// Scan deadlines missed since start, summed over units. Climbing between
    /// two reads means the runtime is missing them now.
    pub fn scan_overruns(&self) -> u64 {
        self.scan_overruns.load(Ordering::Relaxed)
    }

    /// Longest overrun streak any unit is currently on; 0 when every unit made
    /// its last deadline. Reaching [`WATCHDOG_OVERRUN_THRESHOLD`] trips.
    pub fn consecutive_scan_overruns(&self) -> u32 {
        self.consecutive_scan_overruns.load(Ordering::Relaxed)
    }

    /// Execution duration of the most recent completed scan tick, in µs.
    pub fn last_scan_us(&self) -> u64 {
        self.last_scan_us.load(Ordering::Relaxed)
    }

    /// Peak observed scan tick duration since program start, in µs.
    pub fn max_scan_us(&self) -> u64 {
        self.max_scan_us.load(Ordering::Relaxed)
    }

    /// `true` once the outputs are latched off, whatever latched them: the
    /// scan watchdog, an execution-budget trap, or [`Self::latch_outputs_off`].
    /// [`Self::latch_reason`] says which.
    pub fn watchdog_tripped(&self) -> bool {
        self.watchdog_tripped.load(Ordering::Acquire)
    }

    /// Why the outputs are latched off; `None` while they are not. The first
    /// reason stands.
    pub fn latch_reason(&self) -> Option<String> {
        self.latch_reason.lock().ok().and_then(|r| r.clone())
    }

    /// Adapter safe-value results, or `None` before any attempt. Pending
    /// calls and failures are visible independently of the software inhibit.
    pub fn failsafe_status(&self) -> Option<FailsafeStatus> {
        self.failsafe_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Inhibit ordinary output writes until a program restart, and request
    /// each adapter's configured safe values. Failures return an error while
    /// leaving the inhibit and first reason intact. Calling again explicitly
    /// retries only unconfirmed adapters. `Ok(true)` means newly inhibited;
    /// `Ok(false)` means already inhibited and all attempts acknowledged.
    /// Adapter acknowledgement does not prove wire or physical state.
    pub async fn latch_outputs_off(
        &self,
        reason: impl Into<String>,
    ) -> Result<bool, OutputLatchError> {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        self.latch_tx
            .send(LatchRequest {
                reason: reason.into(),
                ack: ack_tx,
            })
            .await
            .map_err(|_| OutputLatchError::Disconnected)?;
        ack_rx.await.map_err(|_| OutputLatchError::Disconnected)?
    }

    /// Why the scan loop died, if it died: `Some(message)` after a VM trap,
    /// a VM that failed to start, a scan-thread panic, or any other end of
    /// the scan thread nobody requested; `None` while running or after a
    /// requested stop.
    /// Callers watching the snapshot stream use this at stream close to
    /// tell fault from stop.
    pub fn fault(&self) -> Option<String> {
        self.fault.borrow().clone()
    }

    /// Watch half of [`ProgramHandle::fault`], for callers that must be
    /// WOKEN on fault (the server's snapshot forwarder): `changed()`
    /// fires when the fault is written, and errors when the scan thread
    /// exits cleanly (sender dropped) — both are "stop watching" edges.
    pub fn fault_watch(&self) -> tokio::sync::watch::Receiver<Option<String>> {
        self.fault.clone()
    }

    /// True when `other` is a clone of this same spawned run — not merely a
    /// handle to an identically-shaped one. The server's stream forwarder
    /// uses this to release the program slot only if the slot still holds
    /// the run it was watching (a newer run may have replaced it).
    pub fn same_run(&self, other: &ProgramHandle) -> bool {
        Arc::ptr_eq(&self.stop, &other.stop)
    }
}

/// Default scan period when the caller doesn't request one. 100 ms
/// matches what Codesys-class tools default to and is plenty for
/// every demo we ship. Anything below ~10 ms starts taxing the
/// snapshot fan-out without giving the user faster perception.
pub const DEFAULT_SCAN_INTERVAL_MS: u64 = 100;

/// How often to flush retained variable values to disk during normal
/// operation. This is a sampling interval, NOT a maximum loss window.
/// Completion latency and durability are reported by the RETAIN controller.
pub const RETAIN_FLUSH_INTERVAL: Duration = Duration::from_secs(5);

/// One scheduled PROGRAM instance: its own compiled `Container` plus the
/// scheduling facts the scan thread needs to run it as an independent
/// "unit". Built by `ironplc_bridge::compile_project_units` (one per
/// `tasks.toml` program entry) or hand-rolled for ad-hoc single runs.
#[derive(Debug)]
pub struct ProgramUnit {
    /// PROGRAM instance name from tasks.toml (`PROGRAM <instance> WITH
    /// <task> : <program>;`). Used to route `Mapping.application`, to
    /// prefix colliding snapshot/retain names, and for the
    /// `instance.variable` write/force syntax.
    pub instance: String,
    /// Task this instance is bound to — informational (logs).
    pub task_name: String,
    /// Cycle period in milliseconds. `0` falls back to
    /// `DEFAULT_SCAN_INTERVAL_MS`.
    pub interval_ms: u64,
    /// IEC task priority — lower runs first when several units are due
    /// on the same tick.
    pub priority: i32,
    /// Bytecode compiled from this instance's PROGRAM + the project's
    /// FUNCTION_BLOCK / FUNCTION POUs + a synthesized single-task
    /// CONFIGURATION.
    pub container: Container,
    /// `VAR RETAIN` names declared by this unit's source.
    pub retain_vars: Vec<String>,
}

/// Start the scan thread hosting one `VmRunning` per unit.
///
/// Each unit is throttled to its own `interval_ms` regardless of its
/// compiled CONFIGURATION. Before loading the VM, its task table is made
/// freewheeling: IA2's UnitClock is the sole scheduler, including re-anchoring
/// on resume and executing individual paused steps. Upstream's cyclic task
/// timer must not silently skip a scan that IA2 has already counted.
///
/// Persistent callers should use `spawn_units_with_retain` with an explicit
/// project identity and policy. Ephemeral callers keep using this wrapper.
pub fn spawn_units(
    units: Vec<ProgramUnit>,
    device_specs: Vec<DeviceSpec>,
    mappings: Vec<Mapping>,
    state_path: Option<PathBuf>,
    governance: WriteGovernance,
) -> ProgramHandle {
    spawn_units_inner(
        units,
        DeviceSource::Specs(device_specs),
        mappings,
        state_path,
        governance,
    )
}

pub fn spawn_units_with_retain(
    units: Vec<ProgramUnit>,
    device_specs: Vec<DeviceSpec>,
    mappings: Vec<Mapping>,
    config: retain::RetainConfig,
    governance: WriteGovernance,
) -> ProgramHandle {
    spawn_units_with_operations(units, device_specs, mappings, config, governance, None)
}

pub fn spawn_units_with_operations(
    units: Vec<ProgramUnit>,
    device_specs: Vec<DeviceSpec>,
    mappings: Vec<Mapping>,
    config: retain::RetainConfig,
    governance: WriteGovernance,
    operations: Option<Arc<Operations>>,
) -> ProgramHandle {
    spawn_units_configured(
        units,
        DeviceSource::Specs(device_specs),
        mappings,
        config,
        governance,
        RECONNECT_JOIN_GRACE,
        operations,
    )
}

/// Where the scan thread gets its `IoDevice`s. Production always connects
/// from `DeviceSpec`s; tests inject pre-built devices so the failsafe /
/// shutdown sequencing can be asserted without real hardware.
enum DeviceSource {
    Specs(Vec<DeviceSpec>),
    #[cfg(test)]
    Prebuilt(Vec<Box<dyn IoDevice>>),
    /// Simulated adapters on a private, auto-advancing Tokio scan clock.
    #[cfg(test)]
    PrebuiltWithPausedTime(Vec<Box<dyn IoDevice>>),
    #[cfg(test)]
    PrebuiltWithRetries(Vec<Box<dyn IoDevice>>, Vec<DeviceSpec>),
}

fn validate_scan_clock(
    source: &DeviceSource,
    units: &[ProgramUnit],
) -> Result<Option<Duration>, String> {
    #[allow(irrefutable_let_patterns)]
    if let DeviceSource::Specs(specs) = source {
        for spec in specs {
            if let ProtocolConfig::Ethercat(c) = &spec.config {
                if let Some(why) = c.scan_sync_error() {
                    return Err(why.into());
                }
            }
        }
    }
    let periods: Vec<Duration> = match source {
        DeviceSource::Specs(specs) => specs
            .iter()
            .filter_map(|d| match &d.config {
                ProtocolConfig::Ethercat(c) if c.scan_sync => {
                    Some(Duration::from_micros(u64::from(c.cycle_us)))
                }
                _ => None,
            })
            .collect(),
        #[cfg(test)]
        DeviceSource::Prebuilt(devices)
        | DeviceSource::PrebuiltWithPausedTime(devices)
        | DeviceSource::PrebuiltWithRetries(devices, _) => {
            devices.iter().filter_map(|d| d.cycle_period()).collect()
        }
    };
    match periods.as_slice() {
        [] => Ok(None),
        [period]
            if units.iter().all(|u| {
                Duration::from_millis(if u.interval_ms == 0 {
                    DEFAULT_SCAN_INTERVAL_MS
                } else {
                    u.interval_ms
                }) == *period
            }) =>
        {
            Ok(Some(*period))
        }
        _ => Err(
            "scan_sync requires exactly one clock source and all PLC tasks at its cycle_us".into(),
        ),
    }
}

fn latch_cycle_fault(
    jobs: &mut FailsafeJobs,
    devices: &mut [Box<dyn IoDevice>],
    latch: &AtomicBool,
    reason: &std::sync::Mutex<Option<String>>,
    failsafe_status: &SharedFailsafeStatus,
    why: &str,
) {
    if latch.load(Ordering::Relaxed) {
        return;
    }
    begin_failsafe_attempts(failsafe_status, devices.iter().map(|dev| dev.name()));
    note_latch_reason(reason, format!("cycle handoff fault: {why}"));
    latch.store(true, Ordering::Release);
    tracing::error!(%why, "cycle handoff fault; outputs latched off until program restart");
    jobs.start(devices, failsafe_status, |_, _| true);
}

async fn acquire_devices(
    source: DeviceSource,
) -> (Vec<Box<dyn IoDevice>>, Vec<DeviceReport>, Vec<DeviceSpec>) {
    match source {
        DeviceSource::Specs(specs) => connect_devices(specs).await,
        #[cfg(test)]
        DeviceSource::Prebuilt(devices) | DeviceSource::PrebuiltWithPausedTime(devices) => {
            prebuilt_devices(devices, Vec::new())
        }
        #[cfg(test)]
        DeviceSource::PrebuiltWithRetries(devices, retries) => prebuilt_devices(devices, retries),
    }
}

#[cfg(test)]
fn prebuilt_devices(
    devices: Vec<Box<dyn IoDevice>>,
    retries: Vec<DeviceSpec>,
) -> (Vec<Box<dyn IoDevice>>, Vec<DeviceReport>, Vec<DeviceSpec>) {
    let reports = devices
        .iter()
        .map(|d| DeviceReport {
            name: d.name().to_string(),
            protocol: "mock".into(),
            connected: true,
            error: None,
            slaves: Vec::new(),
        })
        .collect();
    (devices, reports, retries)
}

fn spawn_units_inner(
    units: Vec<ProgramUnit>,
    device_source: DeviceSource,
    mappings: Vec<Mapping>,
    state_path: Option<PathBuf>,
    governance: WriteGovernance,
) -> ProgramHandle {
    spawn_units_with_grace(
        units,
        device_source,
        mappings,
        state_path,
        governance,
        RECONNECT_JOIN_GRACE,
    )
}

/// `spawn_units_inner` with the reconnect worker's wait made explicit, so a
/// test can exercise the abandoned-worker path without waiting out the default.
fn spawn_units_with_grace(
    units: Vec<ProgramUnit>,
    device_source: DeviceSource,
    mappings: Vec<Mapping>,
    state_path: Option<PathBuf>,
    governance: WriteGovernance,
    reconnect_join_grace: Duration,
) -> ProgramHandle {
    spawn_units_configured(
        units,
        device_source,
        mappings,
        retain::RetainConfig {
            path: state_path,
            policy: Default::default(),
        },
        governance,
        reconnect_join_grace,
        None,
    )
}

fn spawn_units_configured(
    units: Vec<ProgramUnit>,
    device_source: DeviceSource,
    mappings: Vec<Mapping>,
    retain_config: retain::RetainConfig,
    governance: WriteGovernance,
    reconnect_join_grace: Duration,
    operations: Option<Arc<Operations>>,
) -> ProgramHandle {
    let scan_operations = operations.clone();
    let retain = retain::RetainControl::new(retain_config, &units);
    let retain_thread = retain.clone();
    let stop = Arc::new(AtomicBool::new(false));
    // Normalised exactly as `UnitClock::interval` below, and MIN across
    // units because `scan_count` is the max across units — the fastest task
    // is the one that makes the counter move.
    let scan_period_ms = units
        .iter()
        .map(|u| {
            if u.interval_ms == 0 {
                DEFAULT_SCAN_INTERVAL_MS
            } else {
                u.interval_ms
            }
            .max(1)
            .min(u32::MAX as u64) as u32
        })
        .min()
        .unwrap_or(DEFAULT_SCAN_INTERVAL_MS as u32);
    let scan_overruns = Arc::new(AtomicU64::new(0));
    let consecutive_scan_overruns = Arc::new(AtomicU32::new(0));
    let last_scan_us = Arc::new(AtomicU64::new(0));
    let max_scan_us = Arc::new(AtomicU64::new(0));
    let (snapshot_tx, _) = broadcast::channel(64);
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::channel(COMMAND_QUEUE_CAPACITY);
    let (latch_tx, latch_rx) = tokio::sync::mpsc::channel(1);
    let mode = Arc::new(AtomicMode::new(RuntimeMode::Running));
    let forces = Arc::new(std::sync::Mutex::new(HashMap::<String, i32>::new()));
    let axis_capture = Arc::new(AxisCaptureSlot::new());
    let axis_capture_slot = axis_capture.clone();
    let device_reports = Arc::new(std::sync::Mutex::new(Vec::<DeviceReport>::new()));
    let device_health = Arc::new(std::sync::Mutex::new(Vec::<DeviceHealth>::new()));
    let watchdog_tripped = Arc::new(AtomicBool::new(false));
    let latch_reason = Arc::new(std::sync::Mutex::new(None::<String>));
    let failsafe_status = Arc::new(std::sync::Mutex::new(None::<FailsafeStatus>));
    let (fault_tx, fault_rx) = tokio::sync::watch::channel(None::<String>);
    let (reconnect_done_tx, reconnect_done_rx) = tokio::sync::watch::channel(());

    let stop_clone = stop.clone();
    let stop_reconnect = stop.clone();
    let stop_exit = stop.clone();
    let snapshot_tx_clone = snapshot_tx.clone();
    let mode_clone = mode.clone();
    let forces_clone = forces.clone();
    let device_reports_clone = device_reports.clone();
    let device_health_clone = device_health.clone();
    let watchdog_tripped_clone = watchdog_tripped.clone();
    let latch_reason_clone = latch_reason.clone();
    let failsafe_status_clone = failsafe_status.clone();
    let scan_overruns_clone = scan_overruns.clone();
    let consecutive_overruns_clone = consecutive_scan_overruns.clone();
    let last_scan_us_clone = last_scan_us.clone();
    let max_scan_us_clone = max_scan_us.clone();
    let device_reports_reconnect = device_reports.clone();

    let join_handle = std::thread::spawn(move || {
        // A failed writer must not make explicit resolution available while
        // the scan thread still owns live VM state. Cover early returns/panics.
        struct RetainScanGuard(Arc<retain::RetainControl>);
        impl Drop for RetainScanGuard {
            fn drop(&mut self) {
                self.0.scan_finished();
            }
        }
        let _retain_scan = RetainScanGuard(retain_thread.clone());
        struct OperationScanGuard(Option<Arc<Operations>>);
        impl Drop for OperationScanGuard {
            fn drop(&mut self) {
                if let Some(operations) = &self.0 {
                    operations.closed();
                }
            }
        }
        let operation_scan = OperationScanGuard(scan_operations);
        // Owns the fault sender for the whole thread, so however the
        // thread ends, a run nobody asked to stop reads as a fault.
        let exit = ExitGuard {
            stop: stop_exit,
            fault: fault_tx,
        };
        let fault_tx = &exit.fault;
        // Southbound adapters get their own I/O runtime, and devices are
        // connected HERE — at the top of the thread, before the scan
        // runtime exists — so every background task an adapter spawns
        // during connect (the Modbus poll task, the CANopen bus task)
        // lands on the "ia2-io" worker and NEVER shares the scan
        // thread. Measured cost of sharing: a 9600-baud Modbus refresh
        // interleaving its serial round-trips between 2 ms scan rounds
        // lost ~20% cadence on a mixed servo+coupler bench (issue #30).
        // The runtime lives on this thread's stack below the scan
        // block_on, so it outlives the failsafe + teardown writes that
        // flow through those poll tasks.
        let io_rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("ia2-io")
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                tracing::error!(%e, "failed to create io runtime");
                record_fault(fault_tx, format!("failed to create io runtime: {e}"));
                retain_thread.finish_without_writer();
                return;
            }
        };
        // Connect devices OUTSIDE the panic-guarded run_loop so that,
        // no matter how the loop exits (clean stop, VM trap, or panic),
        // we still own the `devices` vec and can attempt each adapter's
        // configured safe values.
        let expected_cycle = match validate_scan_clock(&device_source, &units) {
            Ok(period) => period,
            Err(why) => {
                record_fault(fault_tx, why);
                retain_thread.finish_without_writer();
                return;
            }
        };
        // Admission precedes any connection/output arming. A failed RETAIN
        // restore cannot be bypassed by resume, step, or a healthy scan counter.
        let (restored, mut retain_writer) = match retain_thread.prepare(io_rt.handle()) {
            Ok(prepared) => prepared,
            Err(reason) => {
                note_latch_reason(&latch_reason_clone, format!("RETAIN recovery: {reason}"));
                watchdog_tripped_clone.store(true, Ordering::Release);
                record_fault(fault_tx, format!("RETAIN recovery: {reason}"));
                return;
            }
        };
        let scan_clock = match &device_source {
            #[cfg(test)]
            DeviceSource::PrebuiltWithPausedTime(_) => ScanClock::PausedTokio,
            _ => ScanClock::System,
        };
        // Ensure `io_rt` always tears down with a bounded grace period even on
        // early return, panic unwind, or a wedged blocking failsafe/RETAIN task.
        struct IoRtGuard(Option<tokio::runtime::Runtime>);
        impl Drop for IoRtGuard {
            fn drop(&mut self) {
                if let Some(rt) = self.0.take() {
                    rt.shutdown_timeout(Duration::from_millis(200));
                }
            }
        }
        let io_rt_guard = IoRtGuard(Some(io_rt));
        let io_rt = io_rt_guard.0.as_ref().expect("io runtime present");

        let (mut devices, reports, failed_specs) = io_rt.block_on(acquire_devices(device_source));

        if let Some(capture) = devices.iter().find_map(|device| {
            device
                .axis_capture_handle()
                .map(|handle| (device.name().to_owned(), handle))
        }) {
            let _ = axis_capture_slot.set(capture);
        }

        let mut scan_runtime = tokio::runtime::Builder::new_current_thread();
        #[cfg(test)]
        scan_runtime.start_paused(!scan_clock.is_system());
        let rt = match scan_runtime.enable_all().build() {
            Ok(rt) => rt,
            Err(e) => {
                tracing::error!(%e, "failed to create scan-thread runtime");
                record_fault(
                    fault_tx,
                    format!("failed to create scan-thread runtime: {e}"),
                );
                // Any devices already connected must still be driven safe and
                // shut down, and the RETAIN writer must release its lease.
                io_rt.block_on(async {
                    let mut jobs = FailsafeJobs::new(io_rt.handle().clone());
                    let _ = jobs.shutdown(&mut devices, &failsafe_status_clone).await;
                    if let Some(writer) = retain_writer {
                        writer.finish().await;
                    } else {
                        retain_thread.finish_without_writer();
                    }
                });
                return;
            }
        };
        let io_handle = io_rt.handle().clone();

        rt.block_on(async move {
            // Seed health from the connect outcomes: configured devices
            // that failed to connect start unhealthy (the per-round
            // refresh doesn't touch them until a background reconnect
            // brings them into `devices`); connected ones start from
            // their adapter's flag.
            if let Ok(mut slot) = device_health_clone.lock() {
                *slot = reports
                    .iter()
                    .map(|r| DeviceHealth {
                        cycle: None,
                        modbus: devices
                            .iter()
                            .find(|d| d.name() == r.name)
                            .and_then(|d| d.modbus_diagnostics()),
                        name: r.name.clone(),
                        healthy: r.connected
                            && devices
                                .iter()
                                .find(|d| d.name() == r.name)
                                .map(|d| d.is_healthy())
                                .unwrap_or(false),
                    })
                    .collect();
            }
            if let Ok(mut slot) = device_reports_clone.lock() {
                *slot = reports;
            }

            // Devices that failed the initial connect are retried in the
            // background on a dedicated thread (own runtime, so a slow
            // EtherCAT bring-up can never stall scan rounds). Reconnected
            // adapters are handed to the scan loop over this channel; the
            // loop binds their parked mappings and the per-round health
            // refresh flips them healthy. Scan exit closes the handoff before
            // draining its queued adapters along with the adopted devices.
            let reconnect = Arc::new(ReconnectState::default());
            // Always release the reconnect worker on scope exit (including
            // panic unwind) so it never blocks forever waiting on `drained`.
            struct ReconnectDrainGuard(Arc<ReconnectState>);
            impl Drop for ReconnectDrainGuard {
                fn drop(&mut self) {
                    self.0.drained.store(true, Ordering::Release);
                }
            }
            let _reconnect_drain_guard = ReconnectDrainGuard(reconnect.clone());
            let reconnect_thread = if !failed_specs.is_empty() {
                let worker_state = reconnect.clone();
                let spawned = std::thread::Builder::new()
                    .name("ia2-reconnect".into())
                    .spawn(move || {
                        // Keep this guard until reconnect_worker returns and
                        // its I/O runtime has dropped, even when it panics.
                        let _done = reconnect_done_tx;
                        reconnect_worker(
                            failed_specs,
                            device_reports_reconnect,
                            stop_reconnect,
                            worker_state,
                        )
                    });
                match spawned {
                    Ok(thread) => Some(thread),
                    Err(e) => {
                        tracing::error!(%e, "failed to spawn reconnect thread; unconnected devices stay down");
                        None
                    }
                }
            } else { None };

            // Wrap the scan loop in catch_unwind so a panic in the VM
            // glue / iomap / snapshot fan-out doesn't skip failsafe.
            // `AssertUnwindSafe` is needed because `&mut Vec<...>` is
            // not auto-UnwindSafe; we accept that risk because the
            // only failure mode here is "panic in async code", and
            // we're about to discard the VMs anyway.
            use futures_util::FutureExt;
            use std::panic::AssertUnwindSafe;
            let mut failsafe_jobs = FailsafeJobs::new(io_handle.clone());
            let result = AssertUnwindSafe(run_loop_async(
                &io_handle,
                &mut failsafe_jobs,
                scan_clock,
                expected_cycle,
                units,
                &mut devices,
                mappings,
                governance,
                stop_clone,
                snapshot_tx_clone,
                cmd_rx,
                latch_rx,
                mode_clone,
                forces_clone,
                device_health_clone,
                watchdog_tripped_clone,
                latch_reason_clone,
                failsafe_status_clone.clone(),
                scan_overruns_clone,
                consecutive_overruns_clone,
                last_scan_us_clone,
                max_scan_us_clone,
                fault_tx,
                &reconnect,
                &retain_thread,
                operation_scan.0.as_deref(),
                &restored,
                retain_writer.as_mut(),
            ))
            .catch_unwind()
            .await;
            if let Some(operations) = &operation_scan.0 {
                operations.closed();
            }
            // Close delivery and take queued devices in one critical section.
            // Nothing can be handed to a dead scan after this point. Adapters
            // queued just before the exit join the same failsafe pass.
            devices.extend(reconnect.finish());
            // A panic is a fault too: record it so the HTTP layer can
            // surface WHY the run died, not just that snapshots stopped.
            // (The failsafe + teardown below still run either way.)
            if let Err(panic) = &result {
                record_fault(
                    fault_tx,
                    format!("scan loop panicked: {}", panic_message(panic.as_ref())),
                );
            }

            // Each device gets a final safe attempt before its own shutdown.
            // A previous owner can hold its slot, but cannot delay peers.
            let dev_count = devices.len();
            let shutdown_failed = failsafe_jobs.shutdown(&mut devices, &failsafe_status_clone).await;
            let failsafe_failed = failsafe_status_clone
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map_or(0, |status| status.unconfirmed.len());
            // Failsafe + teardown done: release the reconnect worker (it
            // holds the runtime that late-connected adapters' background
            // tasks live on, and must outlive the writes above).
            reconnect.drained.store(true, Ordering::Release);
            // Bounded: a worker still inside a device connect must not hold
            // the scan thread (and `shutdown()`) for the adapter's connect time.
            let reconnect_end = match reconnect_thread {
                Some(thread) => collect_reconnect_worker(thread, reconnect_join_grace).await,
                None => ReconnectEnd::default(),
            };
            // Finish the last RETAIN checkpoint only after the field devices
            // have been driven safe and drained. No writer from this run may
            // remain when a replacement run reloads the same checkpoint.
            if let Some(writer) = retain_writer { writer.finish().await; }
            else { retain_thread.finish_without_writer(); }
            // "Cleanly" only when nothing faulted AND no device's failsafe or
            // shutdown call failed: a VM trap or a failed start also returns
            // normally, and a panicking or erroring adapter used to leave this
            // line reading as a clean exit with the failure only in a field.
            let recorded = fault_tx.borrow().clone();
            let reconnect_failed = reconnect_end.failed;
            let reconnect_unconfirmed = reconnect_end.unconfirmed;
            let scan_end = classify_scan_end(
                result.is_err(),
                recorded.is_some(),
                failsafe_failed,
                shutdown_failed,
                &reconnect_end,
            );
            #[cfg(test)]
            record_scan_end(scan_end);
            match scan_end {
                ScanEnd::Clean => tracing::info!(
                    devices = dev_count,
                    failsafe_failed,
                    shutdown_failed,
                    reconnect_failed,
                    "scan loop exited cleanly; failsafe and shutdown attempts completed"
                ),
                ScanEnd::StoppedButDevicesFailed => tracing::error!(
                    devices = dev_count,
                    failsafe_failed,
                    shutdown_failed,
                    reconnect_failed,
                    reconnect_unconfirmed,
                    "scan loop stopped, but failsafe or shutdown calls FAILED on some devices \
                     (including a late-connecting one or its worker); their outputs are not \
                     confirmed safe"
                ),
                ScanEnd::ReconnectUnconfirmed => tracing::warn!(
                    devices = dev_count,
                    failsafe_failed,
                    shutdown_failed,
                    "scan loop stopped and every connected device was failsafed and shut down, \
                     but a reconnect attempt was still in flight; any adapter it produces is \
                     cleaned up by its worker later and that outcome is NOT confirmed"
                ),
                ScanEnd::Fault => tracing::error!(
                    devices = dev_count,
                    failsafe_failed,
                    shutdown_failed,
                    reconnect_failed,
                    reconnect_unconfirmed,
                    fault = %recorded.as_deref().unwrap_or_default(),
                    "scan loop ended on a fault; failsafe and shutdown attempts completed"
                ),
                ScanEnd::Panicked => tracing::error!(
                    devices = dev_count,
                    failsafe_failed,
                    shutdown_failed,
                    reconnect_failed,
                    reconnect_unconfirmed,
                    "scan loop PANICKED; failsafe and shutdown attempts completed before re-panic"
                ),
            }
            if let Err(panic) = result {
                // Re-raise so the thread dies with a useful backtrace
                // in tests / logs. Failsafe was attempted on every device.
                std::panic::resume_unwind(panic);
            }
        });
        drop(io_rt_guard);
    });

    ProgramHandle {
        axis_capture,
        observation_session: format!("{}-{}", std::process::id(), crate::monitor::wall_now_us()),
        stop,
        retain,
        operations,
        snapshot_tx,
        cmd_tx,
        latch_tx,
        mode,
        forces,
        scan_overruns,
        consecutive_scan_overruns,
        last_scan_us,
        max_scan_us,
        scan_period_ms,
        device_reports,
        device_health,
        watchdog_tripped,
        latch_reason,
        failsafe_status,
        fault: fault_rx,
        thread: Arc::new(std::sync::Mutex::new(Some(join_handle))),
        reconnect_done: reconnect_done_rx,
    }
}

/// How the scan thread ended, for its closing log line. A pure classification
/// so the wording is testable without capturing another thread's log output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanEnd {
    /// Stopped as asked (or ended on its own) with every failsafe and shutdown
    /// call delivered.
    Clean,
    /// Ended without a fault, but at least one device's failsafe or shutdown
    /// call returned an error or panicked, or a late-connecting device's
    /// cleanup failed, or the reconnect worker itself panicked.
    StoppedButDevicesFailed,
    /// Every connected device was driven safe, but the reconnect worker was
    /// still mid-connect when the scan thread stopped waiting for it: whatever
    /// adapter it produces is failsafed later, off this thread, unconfirmed.
    ReconnectUnconfirmed,
    /// A VM trap or a failed start recorded a fault.
    Fault,
    /// The scan loop itself panicked.
    Panicked,
}

/// Test builds only: how each scan thread's closing line was classified, by
/// thread, so a test can check what the scan thread concluded instead of
/// capturing log output. A real thread's id is never reused while it is alive.
#[cfg(test)]
static SCAN_ENDS: std::sync::Mutex<Vec<(std::thread::ThreadId, ScanEnd)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn record_scan_end(end: ScanEnd) {
    SCAN_ENDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((std::thread::current().id(), end));
}

/// A panic outranks a fault, which outranks failed device calls (including the
/// reconnect worker's), which outrank an unconfirmed reconnect, which outranks
/// "clean".
fn classify_scan_end(
    panicked: bool,
    faulted: bool,
    failsafe_failed: usize,
    shutdown_failed: usize,
    reconnect: &ReconnectEnd,
) -> ScanEnd {
    if panicked {
        ScanEnd::Panicked
    } else if faulted {
        ScanEnd::Fault
    } else if failsafe_failed > 0 || shutdown_failed > 0 || reconnect.failed > 0 {
        ScanEnd::StoppedButDevicesFailed
    } else if reconnect.unconfirmed {
        ScanEnd::ReconnectUnconfirmed
    } else {
        ScanEnd::Clean
    }
}

/// Record why the outputs are being latched off; the first reason stands.
fn note_latch_reason(slot: &std::sync::Mutex<Option<String>>, reason: String) {
    if let Ok(mut r) = slot.lock() {
        if r.is_none() {
            *r = Some(reason);
        }
    }
}

/// The text of a panic payload, for logs and the recorded fault.
pub(crate) fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".into())
}

/// Run one device's failsafe/shutdown call so that a panic in it fails THAT
/// device only. These calls run after the scan loop has ended, outside its
/// `catch_unwind`: unguarded, one adapter's panic (say an `.expect` on a
/// poisoned lock) unwound the whole pass, and every device after it was
/// never driven safe or shut down.
async fn isolate_device_call<F>(call: F) -> Result<Result<(), iocore::IoError>, String>
where
    F: std::future::Future<Output = Result<(), iocore::IoError>>,
{
    use futures_util::FutureExt;
    std::panic::AssertUnwindSafe(call)
        .catch_unwind()
        .await
        .map_err(|panic| panic_message(panic.as_ref()))
}

/// Publish the whole target set before awaiting the first adapter. Preserve
/// failures until an attempt succeeds, including while a retry is pending.
fn begin_failsafe_attempts<'a>(
    shared: &SharedFailsafeStatus,
    names: impl IntoIterator<Item = &'a str>,
) {
    let mut slot = shared.lock().unwrap_or_else(|e| e.into_inner());
    let status = slot.get_or_insert_with(FailsafeStatus::default);
    for name in names {
        status
            .acknowledged
            .retain(|acknowledged| acknowledged != name);
        if !status.pending.iter().any(|pending| pending == name) {
            status.pending.push(name.to_string());
        }
    }
}

fn acknowledge_latch(ack: LatchAck, newly: bool, shared: &SharedFailsafeStatus) {
    let errors = shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|status| status.unconfirmed.clone())
        .unwrap_or_default();
    let _ = ack.send(if errors.is_empty() {
        Ok(newly)
    } else {
        Err(OutputLatchError::FailsafeUnconfirmed { errors })
    });
}

fn failsafe_ack_pending(shared: &SharedFailsafeStatus) -> bool {
    shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|status| !status.pending.is_empty())
}

fn record_failsafe_result(
    shared: &SharedFailsafeStatus,
    name: &str,
    error: Option<DeviceFailsafeError>,
) {
    let mut slot = shared.lock().unwrap_or_else(|e| e.into_inner());
    let status = slot.get_or_insert_with(FailsafeStatus::default);
    status.pending.retain(|pending| pending != name);
    status.unconfirmed.retain(|failure| failure.device != name);
    if let Some(error) = error {
        status
            .acknowledged
            .retain(|acknowledged| acknowledged != name);
        status.unconfirmed.push(error);
    } else if !status
        .acknowledged
        .iter()
        .any(|acknowledged| acknowledged == name)
    {
        status.acknowledged.push(name.into());
    }
}

/// Publish an unconfirmed result after the observation window. The owner
/// continues its safe-value operation so a slow link can finish its sweep.
const FAILSAFE_ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// Every runtime-owned safe-value pass uses the same per-device accounting
/// and panic boundary. Callers mark the target batch pending first.
async fn attempt_device_failsafe(
    device: &mut dyn IoDevice,
    shared: &SharedFailsafeStatus,
) -> Result<(), DeviceFailsafeError> {
    let name = device.name().to_string();
    let started = Instant::now();
    let operation = isolate_device_call(device.enter_failsafe());
    tokio::pin!(operation);
    let outcome = match tokio::time::timeout(FAILSAFE_ACK_TIMEOUT, &mut operation).await {
        Ok(outcome) => outcome,
        Err(_) => {
            record_failsafe_result(
                shared,
                &name,
                Some(DeviceFailsafeError {
                    device: name.clone(),
                    error: "safe-value acknowledgement timed out; attempt still in progress".into(),
                }),
            );
            tracing::warn!(device = %name, "adapter failsafe acknowledgement timed out");
            operation.await
        }
    };
    let result = match outcome {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(DeviceFailsafeError {
            device: name.clone(),
            error: error.to_string(),
        }),
        Err(panic) => Err(DeviceFailsafeError {
            device: name.clone(),
            error: format!("adapter panicked: {panic}"),
        }),
    };
    tracing::info!(device = %name, elapsed_us = started.elapsed().as_micros() as u64,
        acknowledged = result.is_ok(), "adapter failsafe attempt finished");
    record_failsafe_result(shared, &name, result.as_ref().err().cloned());
    if let Err(error) = &result {
        tracing::error!(device = %error.device, error = %error.error, "adapter safe-value call unconfirmed; ordinary output inhibition is unchanged");
    }
    result
}

/// Connect every `DeviceSpec` into a live `IoDevice` adapter. A
/// connect failure for one device is logged and the device is skipped
/// rather than aborting the whole scan — partial bus connectivity is
/// a common operational state and we'd rather run the rest of the
/// program than refuse to start. The bridge's `enter_failsafe` pass
/// at shutdown only touches devices that DID connect.
async fn connect_devices(
    device_specs: Vec<DeviceSpec>,
) -> (Vec<Box<dyn IoDevice>>, Vec<DeviceReport>, Vec<DeviceSpec>) {
    let mut devices: Vec<Box<dyn IoDevice>> = Vec::with_capacity(device_specs.len());
    let mut reports: Vec<DeviceReport> = Vec::with_capacity(device_specs.len());
    let mut failed: Vec<DeviceSpec> = Vec::new();
    for spec in device_specs {
        let (device, report) = connect_one(&spec).await;
        match device {
            Some(d) => devices.push(d),
            None => failed.push(spec),
        }
        reports.push(report);
    }
    (devices, reports, failed)
}

/// Connect a single `DeviceSpec` into a live `IoDevice` adapter plus its
/// connect report. Shared by the initial connect pass and the background
/// reconnect worker so both paths produce identical devices and reports.
async fn connect_one(spec: &DeviceSpec) -> (Option<Box<dyn IoDevice>>, DeviceReport) {
    match &spec.config {
        ProtocolConfig::Modbus(cfg) => {
            match iomap_modbus::ModbusDevice::connect(spec.name.clone(), cfg).await {
                Ok(d) => {
                    // Log the transport-relevant detail so the
                    // operator sees "tcp 192.168.x.y:502" vs
                    // "rtu /dev/ttyUSB0 @ 9600" — same line
                    // pattern, transport-specific payload.
                    match &cfg.transport {
                        project::ModbusTransport::Tcp(p) => {
                            tracing::info!(name = %spec.name, transport = "tcp", host = %p.host, port = p.port, "modbus connected");
                        }
                        project::ModbusTransport::Rtu(p) => {
                            tracing::info!(
                                name = %spec.name,
                                transport = "rtu",
                                device = %p.serial_device,
                                baud = p.baud_rate,
                                "modbus connected"
                            );
                        }
                    }
                    (
                        Some(Box::new(d) as Box<dyn IoDevice>),
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "modbus".into(),
                            connected: true,
                            error: None,
                            slaves: Vec::new(),
                        },
                    )
                }
                Err(e) => {
                    tracing::warn!(name = %spec.name, %e, "modbus connect failed");
                    (
                        None,
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "modbus".into(),
                            connected: false,
                            error: Some(e.to_string()),
                            slaves: Vec::new(),
                        },
                    )
                }
            }
        }
        ProtocolConfig::Ethercat(cfg) => {
            // The EtherCAT bring-up (init_single_group / DC sync) can
            // lose the first PDU right after a fresh link/bind and fail
            // with a transient Timeout(Pdu). A failed connect() exits its
            // worker thread cleanly, so retry a few times with a short
            // backoff — otherwise one transient timeout leaves the bus
            // (and the motor) dead until a manual restart.
            const MAX_ATTEMPTS: u32 = 3;
            let mut attempt: u32 = 1;
            let connected = loop {
                match iomap_ethercat::EthercatDevice::connect(spec.name.clone(), cfg).await {
                    Ok(d) => break Ok(d),
                    Err(e) if attempt < MAX_ATTEMPTS => {
                        tracing::warn!(
                            name = %spec.name, attempt, max = MAX_ATTEMPTS, %e,
                            "ethercat connect failed; retrying after backoff"
                        );
                        tokio::time::sleep(Duration::from_millis(800)).await;
                        attempt += 1;
                    }
                    Err(e) => break Err(e),
                }
            };
            match connected {
                Ok(d) => {
                    tracing::info!(name = %spec.name, nic = %cfg.nic, "ethercat connected");
                    // Pull the discovered topology before boxing the
                    // device into the trait object.
                    let slaves = d
                        .discovered()
                        .into_iter()
                        .map(|s| DiscoveredSlave {
                            index: s.index,
                            name: s.name,
                            vendor_id: s.vendor_id,
                            product_id: s.product_id,
                            input_bytes: s.input_bytes,
                            output_bytes: s.output_bytes,
                        })
                        .collect();
                    (
                        Some(Box::new(d) as Box<dyn IoDevice>),
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "ethercat".into(),
                            connected: true,
                            error: None,
                            slaves,
                        },
                    )
                }
                Err(e) => {
                    tracing::warn!(name = %spec.name, %e, "ethercat connect failed");
                    (
                        None,
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "ethercat".into(),
                            connected: false,
                            error: Some(e.to_string()),
                            slaves: Vec::new(),
                        },
                    )
                }
            }
        }
        ProtocolConfig::Opcua(cfg) => {
            match iomap_opcua::OpcuaDevice::connect(spec.name.clone(), cfg).await {
                Ok(d) => {
                    tracing::info!(
                        name = %spec.name,
                        endpoint = %cfg.endpoint_url,
                        tags = cfg.channels.len(),
                        "opcua connected"
                    );
                    (
                        Some(Box::new(d) as Box<dyn IoDevice>),
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "opcua".into(),
                            connected: true,
                            error: None,
                            slaves: Vec::new(),
                        },
                    )
                }
                Err(e) => {
                    tracing::warn!(name = %spec.name, %e, "opcua connect failed");
                    (
                        None,
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "opcua".into(),
                            connected: false,
                            error: Some(e.to_string()),
                            slaves: Vec::new(),
                        },
                    )
                }
            }
        }
        ProtocolConfig::Canopen(cfg) => {
            match iomap_canopen::CanopenDevice::connect(spec.name.clone(), cfg).await {
                Ok(d) => {
                    tracing::info!(
                        name = %spec.name,
                        interface = %cfg.interface,
                        node = cfg.node_id,
                        channels = cfg.channels.len(),
                        "canopen connected"
                    );
                    (
                        Some(Box::new(d) as Box<dyn IoDevice>),
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "canopen".into(),
                            connected: true,
                            error: None,
                            slaves: Vec::new(),
                        },
                    )
                }
                Err(e) => {
                    tracing::warn!(name = %spec.name, %e, "canopen connect failed");
                    (
                        None,
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "canopen".into(),
                            connected: false,
                            error: Some(e.to_string()),
                            slaves: Vec::new(),
                        },
                    )
                }
            }
        }
    }
}

/// A closed handoff stops retries immediately, independently of a requested
/// Stop. `drained` is separate: the worker must still drive the I/O tasks of
/// adapters already handed off until their failsafe/shutdown calls finish.
struct ReconnectState {
    devices: std::sync::Mutex<Option<Vec<Box<dyn IoDevice>>>>,
    drained: AtomicBool,
}

impl Default for ReconnectState {
    fn default() -> Self {
        Self {
            devices: std::sync::Mutex::new(Some(Vec::new())),
            drained: AtomicBool::new(false),
        }
    }
}

impl ReconnectState {
    fn finished(&self) -> bool {
        self.devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    }

    fn deliver(&self, device: Box<dyn IoDevice>) -> Result<(), Box<dyn IoDevice>> {
        let mut slot = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_mut() {
            Some(devices) => {
                devices.push(device);
                Ok(())
            }
            None => Err(device),
        }
    }

    fn take_devices(&self) -> Vec<Box<dyn IoDevice>> {
        self.devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }

    fn finish(&self) -> Vec<Box<dyn IoDevice>> {
        self.devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_default()
    }
}

/// How long the scan thread waits, after its own failsafe/shutdown pass, for
/// the reconnect worker to report. The worker may be inside an in-flight
/// `connect_one`, which is deliberately not cancelled (an adapter can own a bus
/// worker before it returns), so an unbounded wait would hold the scan thread
/// and `ProgramHandle::shutdown` for as long as the adapter's connect takes.
/// Past the grace the worker is left to finish alone: it still failsafes and
/// shuts down any late adapter on its own runtime, but that outcome is
/// reported as unconfirmed. Kept well under the edge runtime's 7 s drain.
const RECONNECT_JOIN_GRACE: Duration = Duration::from_secs(2);

/// What the reconnect worker reports when it exits. Adapters that connect after
/// the scan has already ended are failsafed and shut down by the worker
/// itself, so a failure there has to travel back to the exit summary.
#[derive(Debug, Default, PartialEq, Eq)]
struct ReconnectOutcome {
    late_failsafe_failed: usize,
    late_shutdown_failed: usize,
}

impl ReconnectOutcome {
    fn failures(&self) -> usize {
        self.late_failsafe_failed + self.late_shutdown_failed
    }
}

/// What the scan thread knows about the worker's cleanup once it stopped waiting.
#[derive(Debug, Default, PartialEq, Eq)]
struct ReconnectEnd {
    /// Failed late-adapter cleanup calls, plus one if the worker panicked.
    failed: usize,
    /// The worker was still busy after the grace: its outcome is not known.
    unconfirmed: bool,
}

/// Wait at most `grace` for the reconnect worker, then stop waiting. Dropping
/// the handle of a worker that is still running detaches it; it owns everything
/// it touches (its runtime, the shared handoff, cloned `Arc`s) and exits by itself.
async fn collect_reconnect_worker(
    thread: std::thread::JoinHandle<ReconnectOutcome>,
    grace: Duration,
) -> ReconnectEnd {
    let deadline = Instant::now() + grace;
    while !thread.is_finished() {
        if Instant::now() >= deadline {
            tracing::error!(
                grace_ms = grace.as_millis() as u64,
                "reconnect worker is still inside a device connect; leaving it to clean up \
                 any late adapter on its own — that outcome is NOT confirmed"
            );
            return ReconnectEnd {
                failed: 0,
                unconfirmed: true,
            };
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    match thread.join() {
        Ok(outcome) => ReconnectEnd {
            failed: outcome.failures(),
            unconfirmed: false,
        },
        Err(_) => {
            tracing::error!("reconnect worker panicked during shutdown");
            ReconnectEnd {
                failed: 1,
                unconfirmed: false,
            }
        }
    }
}

/// An adapter that connected after the handoff had closed. Nobody will drive
/// it any more, so drive it safe and shut it down here, on the runtime it
/// lives on, and count what failed. Each call is isolated, so a panic in one
/// does not skip the other.
async fn clean_up_late_adapter(
    name: &str,
    mut device: Box<dyn IoDevice>,
    outcome: &mut ReconnectOutcome,
) {
    if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        device.inhibit_outputs();
    })) {
        let error = panic_message(panic.as_ref());
        tracing::error!(device = %name, %error, "late connection output inhibit panicked");
    }
    let failsafe = match tokio::time::timeout(
        Duration::from_secs(3),
        isolate_device_call(device.enter_failsafe()),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Ok(Err(iocore::IoError::Transport(
            "late connection failsafe timed out after 3s".into(),
        ))),
    };
    if !matches!(failsafe, Ok(Ok(()))) {
        outcome.late_failsafe_failed += 1;
        tracing::error!(device = %name, ?failsafe, "late connection failsafe failed");
    }
    let shutdown = match tokio::time::timeout(
        Duration::from_secs(3),
        isolate_device_call(device.shutdown()),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Ok(Err(iocore::IoError::Transport(
            "late connection shutdown timed out after 3s".into(),
        ))),
    };
    if !matches!(shutdown, Ok(Ok(()))) {
        outcome.late_shutdown_failed += 1;
        tracing::error!(device = %name, ?shutdown, "late connection shutdown failed");
    }
}

/// Background retry loop for devices that failed the initial connect.
///
/// Runs on its own OS thread with a dedicated single-thread runtime so a
/// slow bus bring-up (EtherCAT walk, DC sync, TCP timeouts) can never
/// stall scan rounds. Retries every pending spec with a shared doubling
/// backoff (1 s → 30 s cap); each success rewrites that device's
/// /discover report in place and hands the live adapter to the scan
/// loop, which binds the mappings it parked at startup. Retries stop when
/// the scan ends (including faults) or Stop is requested, checked in ≤200 ms
/// backoff slices. In-flight connects finish before their adapter is drained;
/// delivered adapters keep this runtime alive until scan teardown completes.
/// Returns the result of any late-adapter cleanup it had to do itself.
fn reconnect_worker(
    mut pending: Vec<DeviceSpec>,
    reports: Arc<std::sync::Mutex<Vec<DeviceReport>>>,
    stop: Arc<AtomicBool>,
    state: Arc<ReconnectState>,
) -> ReconnectOutcome {
    const BACKOFF_START: Duration = Duration::from_secs(1);
    const BACKOFF_CAP: Duration = Duration::from_secs(30);
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!(%e, "failed to create reconnect runtime; unconnected devices stay down");
            return ReconnectOutcome::default();
        }
    };
    // Everything runs inside one block_on: adapters connected here spawn
    // their background tasks (Modbus poll loop, OPC-UA session) onto THIS
    // runtime, and a current-thread runtime only makes progress while it's
    // being driven — so the worker must keep awaiting for as long as any
    // device it delivered is in service.
    rt.block_on(async move {
        tracing::warn!(
            devices = pending.len(),
            "entering background reconnect for devices that failed to connect"
        );
        let mut outcome = ReconnectOutcome::default();
        let mut delivered_any = false;
        let mut backoff = BACKOFF_START;
        let finished = || stop.load(Ordering::Relaxed) || state.finished();
        while !pending.is_empty() && !finished() {
            let deadline = Instant::now() + backoff;
            loop {
                if finished() {
                    break;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                tokio::time::sleep(remaining.min(Duration::from_millis(200))).await;
            }
            if finished() {
                break;
            }
            let mut still_pending = Vec::with_capacity(pending.len());
            for spec in pending {
                if finished() {
                    break;
                }
                let (device, report) = connect_one(&spec).await;
                match device {
                    Some(d) => {
                        // Do not cancel connect_one midway: some adapters own
                        // a bus worker already. Finish acquisition, then drain
                        // an unadopted adapter on its owning runtime.
                        if let Err(d) = state.deliver(d) {
                            clean_up_late_adapter(&spec.name, d, &mut outcome).await;
                            break;
                        }
                        tracing::info!(device = %spec.name, "background reconnect succeeded");
                        if let Ok(mut slot) = reports.lock() {
                            if let Some(r) = slot.iter_mut().find(|r| r.name == report.name) {
                                *r = report;
                            }
                        }
                        delivered_any = true;
                    }
                    None => still_pending.push(spec),
                }
            }
            pending = still_pending;
            backoff = (backoff * 2).min(BACKOFF_CAP);
        }
        if pending.is_empty() && !finished() {
            tracing::info!("background reconnect complete; all configured devices connected");
        }
        if !delivered_any {
            return outcome; // nothing spawned onto this runtime; safe to wind down
        }
        // Keep driving the delivered adapters' background tasks until the
        // scan thread reports its failsafe/shutdown pass is DONE (`drained`).
        // Exiting on `stop` alone would race that pass: dropping this
        // runtime kills the poll tasks the failsafe writes go through.
        while !state.drained.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        outcome
    })
}

/// Trip the watchdog after this many consecutive scan deadline overruns
/// on any single unit. Each overrun means that unit's scan body didn't
/// finish within its interval. 5 in a row → the simulation has lost
/// real-time guarantees; engage failsafe and don't re-arm until the
/// program is restarted.
pub const WATCHDOG_OVERRUN_THRESHOLD: u32 = 5;

/// Upper bounds on fault injection. A stall is a deliberate denial of
/// service against the scan loop; unbounded, one typo (or a hostile
/// caller) parks the runtime for hours with no way back but a restart.
/// 1 s is already ~500x the 2 ms motion cadence — far past anything a
/// test needs. Values above the cap are clamped and warned, not
/// rejected: a scenario that asked for too much still gets its fault.
pub const MAX_INJECT_STALL_MS: u64 = 1_000;
/// Ditto for the scan budget. THRESHOLD + 1 is the useful value; this
/// only stops a runaway.
pub const MAX_INJECT_SCANS: u32 = 1_000;

/// An injected stall is slept in slices this long so a stop request is
/// observed promptly. Sleeping the full stall in one call made
/// `shutdown` wait it out.
const INJECT_STALL_SLICE: Duration = Duration::from_millis(20);

/// Snapshot fan-out cadence (and the cap on idle sleeps, so stop /
/// command latency stays bounded even when every task interval is long).
const SNAPSHOT_PERIOD: Duration = Duration::from_millis(100);

/// A bus channel ↔ VM variable pair, resolved to indices and routed to
/// one unit.
struct ResolvedMapping {
    device_index: usize,
    channel: String,
    var_index: u16,
    type_tag: u8,
    /// REAL var — channel values cross the VM boundary as IEEE-754
    /// bits instead of numeric i32 (see `ChannelValue::to_vm_bits`).
    is_real: bool,
    /// LREAL var — crosses as a full 64-bit double via
    /// `write_variable_raw` (the i32 lane would truncate).
    is_lreal: bool,
}

/// Resolve one iomap `Mapping` against a connected device: route it to a
/// PROGRAM unit and produce the index-level `ResolvedMapping` the scan
/// loop consumes. Shared by the startup resolution pass and the mid-run
/// bind that happens when a device joins after a background reconnect.
///
/// Routing: by PROGRAM instance name (`Mapping.application`,
/// case-insensitive). An empty/unknown application falls back to the
/// first unit that declares the variable — the exact pre-multi-program
/// resolution, so legacy iomaps keep working; warns only when there's
/// real ambiguity (>1 unit). Returns `None` (with a warn) when the
/// variable can't be routed at all.
fn resolve_mapping(
    m: &Mapping,
    device_index: usize,
    instances: &[String],
    var_index_by_name: &[HashMap<String, u16>],
    debug_maps: &[VariableRenderer],
) -> Option<(usize, Direction, ResolvedMapping)> {
    let n_units = instances.len();
    let unit_index = match instances
        .iter()
        .position(|i| i.eq_ignore_ascii_case(&m.application))
    {
        Some(i) => {
            if !var_index_by_name[i].contains_key(&m.variable) {
                tracing::warn!(
                    application = %m.application,
                    var = %m.variable,
                    "mapping's variable not declared by its routed instance, skipping"
                );
                return None;
            }
            i
        }
        None => {
            let Some(i) = (0..n_units).find(|&i| var_index_by_name[i].contains_key(&m.variable))
            else {
                tracing::warn!(var = %m.variable, "mapping references unknown variable, skipping");
                return None;
            };
            if n_units > 1 {
                tracing::warn!(
                    application = %m.application,
                    var = %m.variable,
                    routed_to = %instances[i],
                    "mapping's application doesn't name a PROGRAM instance; \
                     falling back to the first unit that declares the variable"
                );
            }
            i
        }
    };
    let var_index = var_index_by_name[unit_index][&m.variable];
    let type_tag = debug_maps[unit_index]
        .var(var_index)
        .map(|d| d.iec_type_tag)
        .unwrap_or(0);
    Some((
        unit_index,
        m.direction,
        ResolvedMapping {
            device_index,
            channel: m.channel.clone(),
            var_index,
            type_tag,
            is_real: type_tag == iec_type_tag::REAL,
            is_lreal: type_tag == iec_type_tag::LREAL,
        },
    ))
}

/// The clock for scan deadlines, VM time, and snapshot cadence.
#[derive(Clone, Copy)]
enum ScanClock {
    System,
    #[cfg(test)]
    PausedTokio,
}

impl ScanClock {
    fn now(self) -> Instant {
        match self {
            Self::System => Instant::now(),
            #[cfg(test)]
            Self::PausedTokio => tokio::time::Instant::now().into_std(),
        }
    }

    fn elapsed_since(self, instant: Instant) -> Duration {
        self.now().saturating_duration_since(instant)
    }

    fn is_system(self) -> bool {
        matches!(self, Self::System)
    }
}

/// Per-unit scheduling state. Lives in a Vec parallel to `runnings`
/// (the `VmRunning`s borrow their containers, so unit bookkeeping stays
/// in plain owned data).
struct UnitClock {
    /// When this unit's next scan is due. Anchored, not drifting:
    /// advances by `interval` after each run; slides to `now +
    /// interval` on overrun so we don't burn CPU catching up.
    next_due: Instant,
    interval: Duration,
    scan_count: u64,
    consecutive_overruns: u32,
    warned_overrun: bool,
}

/// Resolve a runtime variable reference against all units. A bare name
/// matches the first unit (tasks.toml declaration order) that declares
/// it — which is also exactly the pre-multi-program behaviour when
/// there's one unit. `instance.variable` (instance match case-
/// insensitive) targets that unit explicitly. Bare lookup runs first so
/// a literal debug name containing a dot keeps resolving as it did
/// before multi-program support.
fn resolve_var(
    name: &str,
    instances: &[String],
    var_index_by_name: &[HashMap<String, u16>],
) -> Option<(usize, u16)> {
    for (i, m) in var_index_by_name.iter().enumerate() {
        if let Some(&idx) = m.get(name) {
            return Some((i, idx));
        }
    }
    let (prefix, rest) = name.split_once('.')?;
    let i = instances
        .iter()
        .position(|inst| inst.eq_ignore_ascii_case(prefix))?;
    var_index_by_name[i].get(rest).map(|&idx| (i, idx))
}

/// A value has already landed in the VM; report its own transport only.
fn mapped_write_outcome(
    value: i32,
    idx: u16,
    outputs: &[ResolvedMapping],
    parked: &HashMap<u16, String>,
    devices: &[Box<dyn IoDevice>],
) -> WriteOutcome {
    WriteOutcome {
        value,
        undelivered_device: outputs.iter().find(|rm| rm.var_index == idx).map_or_else(
            // No live mapping: internal variable or device never connected.
            || parked.get(&idx).cloned(),
            |rm| {
                devices
                    .get(rm.device_index)
                    .filter(|dev| !dev.is_healthy())
                    .map(|dev| dev.name().to_string())
            },
        ),
    }
}

/// Apply the project's write governance to a resolved `/write`. Returns
/// the value to actually write — clamped to the matching rule's
/// min/max when declared — or a governance denial.
///
/// Enforcement never panics: this runs on the scan thread, where a
/// panic kills the whole run, so a rule whose bounds don't form a valid
/// range (min > max, or a NaN bound that slipped past load validation)
/// DENIES the write instead — `f64::clamp` would panic on exactly those
/// bounds and is never used here. Clamping happens in the written
/// value's own domain so the applied value is always within [min, max]:
/// the integer lane clamps to ceil(min)..=floor(max) (denying when that
/// range is empty), the REAL lane steps an f32 bound one ULP inward
/// when f64→f32 rounding would escape it.
///
/// Force/unforce deliberately never come through here: force is the
/// pure debug override and stays ungoverned (ADR-0002 records the
/// decision; a governed force would no longer be a debug override, and
/// an ungoverned exported force would be a hole — so force is simply
/// never exported on any northbound surface). The monitor's pulse
/// reset bypasses too: it is the
/// runtime's own safety action, not an external write.
pub(crate) fn enforce_write_governance(
    governance: &WriteGovernance,
    name: &str,
    unit: usize,
    var_index: u16,
    value: i32,
    instances: &[String],
    debug_maps: &[VariableRenderer],
) -> Result<i32, RuntimeWriteError> {
    if governance.write_mode == WriteMode::Open {
        return Ok(value);
    }
    // Identify the variable before judging it. `resolve_var` found this
    // index in a map built from the same debug info, so a miss here is
    // unreachable — but the two fallbacks it used to have disagreed with
    // each other: an absent name became "" (matching nothing, denying for
    // the wrong reason) while an absent type became "not REAL" (taking the
    // integer lane for a REAL, comparing IEEE-754 bits as an integer).
    // A variable we cannot identify is one we cannot bound. Deny.
    let Some(info) = debug_maps[unit].var(var_index) else {
        return Err(RuntimeWriteError::GovernanceDenied(format!(
            "{name} (no debug entry for this variable — cannot check it against any rule)"
        )));
    };
    // Candidate rule keys: the qualified `instance.variable` form and
    // the bare debug name — matching is case-insensitive, like the IEC.
    let bare = info.name.to_lowercase();
    let qualified = format!("{}.{}", instances[unit].to_lowercase(), bare);
    let rule = governance.rules.iter().find(|r| {
        let key = r.variable.to_lowercase();
        key == bare || key == qualified
    });
    let Some(rule) = rule else {
        return Err(RuntimeWriteError::GovernanceDenied(format!(
            "{name} (write_mode = allowlist, no rule allows it)"
        )));
    };
    if rule.min.is_none() && rule.max.is_none() {
        return Ok(value);
    }
    let lo = rule.min.unwrap_or(f64::NEG_INFINITY);
    let hi = rule.max.unwrap_or(f64::INFINITY);
    // Degenerate bounds should be rejected at project load; if a bad
    // rule slips through anyway, deny rather than guess a range the
    // author never declared.
    if lo > hi || lo.is_nan() || hi.is_nan() {
        return Err(RuntimeWriteError::GovernanceDenied(format!(
            "{name} (rule bounds min {lo} / max {hi} do not form a valid range — fix project.toml)"
        )));
    }
    // REAL is IEEE-754 bits in the i32 slot. Everything else — LREAL
    // included — compares as a plain integer: every writer that can
    // reach governance (HTTP i32 body, northbound numeric lane)
    // encodes LREAL as a plain number, nothing produces f32 bits for
    // it, and the 64-bit engineering path (iomap inputs) uses
    // `write_variable_raw` and never comes through here. Clamping the
    // value the writer actually sent keeps governed and ungoverned
    // LREAL writes consistent.
    // `starts_with("REAL")` and not `== "REAL"` by intent, and LREAL does
    // not match it — "LREAL" starts with L. Unsigned types wider than i32
    // compare as signed here, which the i32 write API already bounds: a
    // caller cannot express a value that would expose the difference.
    let is_real = info.type_name.to_ascii_uppercase().starts_with("REAL");
    if is_real {
        let current = f32::from_bits(value as u32);
        if current.is_nan() {
            // NaN is unorderable: it cannot be clamped, and writing it
            // through would void the min/max envelope while the log
            // claimed "clamped". Deny, honestly.
            return Err(RuntimeWriteError::GovernanceDenied(format!(
                "{name} (value NaN cannot be checked against the rule's min/max)"
            )));
        }
        // Convert the f64 bounds to f32 INWARD, so round-to-nearest
        // can never let the written f32 escape the declared [min, max].
        let mut lo_f = lo as f32;
        if (lo_f as f64) < lo {
            lo_f = lo_f.next_up();
        }
        let mut hi_f = hi as f32;
        if (hi_f as f64) > hi {
            hi_f = hi_f.next_down();
        }
        // A finite bound past f32 range saturates to ±inf on the far
        // side (inward stepping can't reach it): the rule admits no
        // representable REAL, and "clamping" would write literal
        // infinity into the scan. Deny, like the integer lane.
        if (lo.is_finite() && lo_f == f32::INFINITY)
            || (hi.is_finite() && hi_f == f32::NEG_INFINITY)
            || lo_f > hi_f
        {
            return Err(RuntimeWriteError::GovernanceDenied(format!(
                "{name} (rule range [{lo}, {hi}] contains no representable REAL value)"
            )));
        }
        let clamped = current.max(lo_f).min(hi_f);
        if clamped == current {
            return Ok(value);
        }
        warn_clamped(name, current as f64, clamped as f64);
        Ok(clamped.to_bits() as i32)
    } else {
        // Integer lane: clamp to the integers inside [min, max] —
        // rounding the clamped f64 could otherwise step OUTSIDE a
        // fractional bound (e.g. max = 10.6 rounding up to 11).
        let lo_i = lo.ceil().max(i32::MIN as f64);
        let hi_i = hi.floor().min(i32::MAX as f64);
        if lo_i > hi_i {
            return Err(RuntimeWriteError::GovernanceDenied(format!(
                "{name} (rule range [{lo}, {hi}] contains no writable integer value)"
            )));
        }
        let current = value as f64;
        let clamped = current.max(lo_i).min(hi_i);
        if clamped == current {
            return Ok(value);
        }
        warn_clamped(name, current, clamped);
        Ok(clamped as i32)
    }
}

/// Clamps are loud, not silent: the log says what was asked vs written,
/// and the write's ack echoes the clamped value.
fn warn_clamped(name: &str, requested: f64, written: f64) {
    tracing::warn!(
        variable = %name,
        requested,
        written,
        "write clamped to the governance rule's range"
    );
}

/// Record why the run ended. The first reason wins: anything recorded
/// later (the exit guard, say) only describes a consequence of it.
fn record_fault(fault: &tokio::sync::watch::Sender<Option<String>>, reason: String) {
    fault.send_if_modified(|f| {
        if f.is_none() {
            *f = Some(reason);
            true
        } else {
            false
        }
    });
}

/// Owns the scan thread's fault sender and, when the thread ends without
/// a stop request, records a fault unless one is already recorded. Every
/// deliberate end of a run sets the stop flag (`stop` / `shutdown`) and
/// every known failure records its own reason first, so this speaks only
/// for an exit nothing else explained. Without it such a run reads as a
/// clean stop to every caller that tells the two apart by this watch —
/// the server keeps it registered as running, the edge reports no fault.
/// Dropping the sender afterwards closes the watch, as before.
struct ExitGuard {
    stop: Arc<AtomicBool>,
    fault: tokio::sync::watch::Sender<Option<String>>,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        if !self.stop.load(Ordering::Relaxed) {
            record_fault(
                &self.fault,
                "scan thread exited without a stop request".into(),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_loop_async(
    io_handle: &tokio::runtime::Handle,
    failsafe_jobs: &mut FailsafeJobs,
    scan_clock: ScanClock,
    expected_cycle: Option<Duration>,
    mut units: Vec<ProgramUnit>,
    // Devices are borrowed so the outer wrapper retains ownership for
    // its always-run failsafe pass (see `spawn_units_inner`'s async
    // block).
    devices: &mut Vec<Box<dyn IoDevice>>,
    mappings: Vec<Mapping>,
    governance: WriteGovernance,
    stop: Arc<AtomicBool>,
    snapshot_tx: broadcast::Sender<VarSnapshot>,
    mut cmd_rx: tokio::sync::mpsc::Receiver<RuntimeCommand>,
    mut latch_rx: tokio::sync::mpsc::Receiver<LatchRequest>,
    mode: Arc<AtomicMode>,
    forces: Arc<std::sync::Mutex<HashMap<String, i32>>>,
    device_health: Arc<std::sync::Mutex<Vec<DeviceHealth>>>,
    // The watchdog latch. Shared rather than local so the HTTP layer can
    // tell a latched run from a healthy one — see the field docs on
    // `ProgramHandle::watchdog_tripped`.
    watchdog_tripped: Arc<AtomicBool>,
    // Why it is latched; see `ProgramHandle::latch_reason`.
    latch_reason: Arc<std::sync::Mutex<Option<String>>>,
    failsafe_status: SharedFailsafeStatus,
    // Achieved-cadence counters for /status: deadlines missed since start and
    // the longest current streak. The overrun log line fires once per unit and
    // then suppresses itself, so it cannot answer "still overrunning?".
    scan_overruns: Arc<AtomicU64>,
    consecutive_scan_overruns: Arc<AtomicU32>,
    last_scan_us: Arc<AtomicU64>,
    max_scan_us: Arc<AtomicU64>,
    // Borrowed: the wrapper keeps ownership so its panic path can also
    // record into the same channel (and so the sender drops — closing
    // the watch — only when the scan thread exits).
    fault: &tokio::sync::watch::Sender<Option<String>>,
    reconnect: &ReconnectState,
    retain_control: &retain::RetainControl,
    operations: Option<&Operations>,
    restored: &BTreeMap<String, u64>,
    mut retain_writer: Option<&mut retain::RetainWriter>,
) {
    if units.is_empty() {
        tracing::error!("no program units to run — scan loop not started");
        record_fault(
            fault,
            "no program units to run — scan loop not started".into(),
        );
        return;
    }
    let n_units = units.len();
    let clock_devices: Vec<_> = devices
        .iter()
        .enumerate()
        .filter_map(|(i, d)| d.cycle_period().map(|p| (i, p)))
        .collect();
    let sync_device = match clock_devices.as_slice() {
        [] if expected_cycle.is_none() => None,
        [(i, period)] if Some(*period) == expected_cycle => Some(*i),
        _ => {
            record_fault(
                fault,
                "configured scan clock unavailable; refusing timer fallback".into(),
            );
            return;
        }
    };

    // The interruptible upstream driver executes one instance. This matches
    // compile_project_units; reject foreign multi-instance containers instead
    // of silently skipping their later programs or running them unbounded.
    for unit in &units {
        if unit.container.task_table.programs.len() != 1 {
            record_fault(
                fault,
                format!(
                    "VM requires exactly one program instance in {}",
                    unit.instance
                ),
            );
            return;
        }
    }
    let execution_tasks: Vec<_> = units
        .iter()
        .map(|unit| {
            let id = unit.container.task_table.programs[0].task_id;
            unit.container
                .task_table
                .tasks
                .iter()
                .find(|task| task.task_id == id)
                .map(|task| (task.flags & 1 != 0, task.watchdog_us))
                .unwrap_or((false, 0))
        })
        .collect();

    // IA2 owns cadence, pause and step. Upstream now compiles cyclic task
    // tables; normalize even caller-supplied CONFIGURATIONs so every bridge
    // scan executes exactly once, without a second scheduler skipping it.
    for unit in &mut units {
        for task in &mut unit.container.task_table.tasks {
            task.task_type = ironplc_container::TaskType::Freewheeling;
            task.interval_us = 0;
        }
    }

    // ---- Start one VM per unit ----
    // `VmRunning` borrows its container and its buffers, so both live
    // in Vecs that outlive `runnings` and are never structurally
    // touched again (`iter_mut` hands out disjoint element borrows).
    let mut bufs: Vec<VmBuffers> = units
        .iter()
        .map(|u| VmBuffers::from_container(&u.container))
        .collect();
    let mut runnings: Vec<VmRunning<'_>> = Vec::with_capacity(n_units);
    for (unit, buf) in units.iter().zip(bufs.iter_mut()) {
        match Vm::new()
            .load(&unit.container, buf)
            .map_err(|trap| ironplc_vm::FaultContext {
                trap,
                task_id: ironplc_container::TaskId::DEFAULT,
                instance_id: ironplc_container::InstanceId::DEFAULT,
            })
            .and_then(|ready| ready.start())
        {
            Ok(r) => runnings.push(r),
            Err(ctx) => {
                tracing::error!(instance = %unit.instance, ?ctx.trap, "vm failed to start");
                // Record WHY, as a trap during a scan does: a run that ends
                // with no fault reads as a clean stop to every caller, so a
                // program that never ran kept being reported as running.
                record_fault(
                    fault,
                    format!("VM failed to start in {}: {:?}", unit.instance, ctx.trap),
                );
                return;
            }
        }
    }

    let debug_maps: Arc<Vec<VariableRenderer>> = Arc::new(
        units
            .iter()
            .map(|u| crate::global_variable_renderer(&u.container))
            .collect(),
    );
    let var_index_by_name: Vec<HashMap<String, u16>> = units
        .iter()
        .map(|unit| {
            let mut map = HashMap::new();
            for info in crate::global_var_entries(&unit.container) {
                map.entry(info.name.clone()).or_insert(info.var_index.raw());
            }
            map
        })
        .collect();
    let instances: Vec<String> = units.iter().map(|u| u.instance.clone()).collect();

    // Variable names declared by more than one unit get the
    // `instance.` prefix in snapshots (and retain keys) so they stay
    // distinguishable; unique names stay bare — zero churn for
    // single-program projects.
    let shared_names: std::collections::HashSet<String> = if n_units > 1 {
        let mut counts: HashMap<&String, u32> = HashMap::new();
        for m in &var_index_by_name {
            for name in m.keys() {
                *counts.entry(name).or_insert(0) += 1;
            }
        }
        counts
            .into_iter()
            .filter(|&(_, c)| c > 1)
            .map(|(n, _)| n.clone())
            .collect()
    } else {
        Default::default()
    };

    // ---- Resolve mappings into index pairs, routed per unit ----
    let device_index_by_name: HashMap<String, usize> = devices
        .iter()
        .enumerate()
        .map(|(i, d)| (d.name().to_string(), i))
        .collect();

    let mut unit_inputs: Vec<Vec<ResolvedMapping>> = (0..n_units).map(|_| Vec::new()).collect();
    let mut unit_outputs: Vec<Vec<ResolvedMapping>> = (0..n_units).map(|_| Vec::new()).collect();
    // Mappings whose device isn't connected are parked, not dropped: the
    // background reconnect worker may still deliver that device mid-run,
    // at which point they bind exactly like the startup ones below.
    let mut pending_mappings: Vec<Mapping> = Vec::new();
    let mut input_quality: Vec<HashMap<u16, InputQuality>> =
        (0..n_units).map(|_| HashMap::new()).collect();
    for m in mappings {
        // Resolve input provenance even if connect failed: its initial VM
        // value is not a measurement. Recovery clears stale only after a read.
        if m.direction == Direction::Input {
            if let Some((u, _, rm)) =
                resolve_mapping(&m, usize::MAX, &instances, &var_index_by_name, &debug_maps)
            {
                input_quality[u].insert(
                    rm.var_index,
                    InputQuality {
                        device: m.device.clone(),
                        channel: m.channel.clone(),
                        stale: true,
                    },
                );
            }
        }
        let Some(&device_index) = device_index_by_name.get(&m.device) else {
            tracing::warn!(
                device = %m.device,
                "mapping references a device that isn't connected; parked until it reconnects"
            );
            pending_mappings.push(m);
            continue;
        };
        if let Some((unit_index, direction, rm)) = resolve_mapping(
            &m,
            device_index,
            &instances,
            &var_index_by_name,
            &debug_maps,
        ) {
            match direction {
                Direction::Input => unit_inputs[unit_index].push(rm),
                Direction::Output => unit_outputs[unit_index].push(rm),
            }
        }
    }
    // Output mappings whose device never connected, resolved once, silently.
    //
    // `unit_outputs` only holds mappings bound to a LIVE device, so a write to
    // a variable on a device that never came up would find nothing there and
    // report a clean success — the exact silence this crate's undelivered
    // reporting exists to end, just via a different door than a link that
    // dropped after connecting. Resolved here because `pending_mappings` is
    // drained by the reconnect worker, and because doing it per write would
    // re-log every routing warning on every write.
    let mut parked_output_device: Vec<HashMap<u16, String>> =
        (0..n_units).map(|_| HashMap::new()).collect();
    for m in &pending_mappings {
        if let Some((unit_index, Direction::Output, rm)) =
            resolve_mapping(m, usize::MAX, &instances, &var_index_by_name, &debug_maps)
        {
            parked_output_device[unit_index].insert(rm.var_index, m.device.clone());
        }
    }

    for (i, unit) in units.iter().enumerate() {
        tracing::info!(
            instance = %unit.instance,
            task = %unit.task_name,
            interval_ms = unit.interval_ms,
            priority = unit.priority,
            inputs = unit_inputs[i].len(),
            outputs = unit_outputs[i].len(),
            retain_vars = unit.retain_vars.len(),
            "unit scheduled"
        );
    }
    tracing::info!(units = n_units, devices = devices.len(), "scan loop ready");

    // The complete identity/layout decision was made before devices connected.
    // Every slot is validated before scanning; a trap faults the run before
    // outputs, and no partially restored checkpoint is ever queued.
    for entry in retain_control.entries() {
        if let Some(value) = restored.get(&entry.key) {
            if let Err(error) =
                runnings[entry.unit].write_variable_raw(VarIndex::new(entry.slot), *value)
            {
                note_latch_reason(&latch_reason, format!("RETAIN VM restore: {error:?}"));
                watchdog_tripped.store(true, Ordering::Release);
                record_fault(fault, format!("RETAIN VM restore: {error:?}"));
                return;
            }
        }
    }

    let snapshots = SnapshotPublisher::new(
        io_handle,
        snapshot_tx,
        &runnings,
        debug_maps.clone(),
        instances.clone(),
        shared_names,
    );

    // ---- Scan loop ----
    #[cfg(feature = "scan-trace")]
    let scan_trace = if scan_clock.is_system() {
        crate::scan_trace::Recorder::from_env(&instances)
    } else {
        // Virtual deadlines cannot be correlated with CLOCK_MONOTONIC traces.
        crate::scan_trace::Recorder::disabled()
    };
    #[cfg(feature = "scan-trace")]
    let mut trace_sleep = None;
    let mut pulses = PulseDeadlines::default();
    let mut local_forces: Vec<(usize, u16, i32)> = Vec::new();
    let mut output_write_warned: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let start = scan_clock.now();
    let mut last_snapshot: Option<Instant> = None;
    let mut last_retain_flush = Instant::now();
    // Every unit is due immediately on the first tick (matches the old
    // single-unit loop, which ran its first scan right away).
    let mut clocks: Vec<UnitClock> = units
        .iter()
        .map(|u| UnitClock {
            next_due: start,
            interval: Duration::from_millis(
                if u.interval_ms == 0 {
                    DEFAULT_SCAN_INTERVAL_MS
                } else {
                    u.interval_ms
                }
                .max(1),
            ),
            scan_count: 0,
            consecutive_overruns: 0,
            warned_overrun: false,
        })
        .collect();
    // Same-tick execution order: task priority (lower runs first),
    // then tasks.toml declaration order.
    let mut exec_order: Vec<usize> = (0..n_units).collect();
    exec_order.sort_by_key(|&i| (units[i].priority, i));
    // Any unit accumulating WATCHDOG_OVERRUN_THRESHOLD consecutive
    // overruns inhibits ordinary outputs until restart, and requests each
    // adapter's safe values once. The loop keeps computing for observation.
    //
    // The latch guards ordinary output writes even if a safe-value request
    // fails. Successful requests must not be overwritten on the next scan;
    // failed requests remain visible in failsafe_status until explicitly
    // retried or attempted again during cleanup.
    //
    // It is the shared flag rather than a local, so exactly one piece of
    // state answers "are outputs latched off" for both the loop and the
    // HTTP layer.
    let mut prev_paused = false;
    let mut using_observation_clock = false;
    let mut pending_latch_ack: Option<(bool, LatchAck)> = None;
    let mut scan_aborted = false;
    // Pending fault injection (InjectScanStall). Owned by the loop:
    // written from the command drain, consumed one TICK at a time.
    let mut inject_stall_ms: u64 = 0;
    let mut inject_stall_scans: u32 = 0;
    let mut last_cycle_diagnostics: Option<Instant> = None;

    // Device I/O, reconnect and diagnostic writer threads already exist. Apply
    // only to this dedicated scan thread, before the first begin_cycle arms the
    // output gate. A requested policy must never silently fall back to CFS.
    // A paused test runtime advances only through Tokio's timer.
    let mut use_native_sleep = cfg!(target_os = "linux") && scan_clock.is_system();
    if use_native_sleep {
        if let Err(error) = iocore::realtime::set_current_thread_min_timerslack() {
            tracing::warn!(
                %error,
                "failed to tighten scan thread timer slack; keeping kernel default"
            );
        }
    }
    if sync_device.is_some() {
        match iocore::realtime::configured_priority("IA2_SCAN_SYNC_RT_PRIORITY").and_then(
            |priority| {
                if let Some(priority) = priority {
                    iocore::realtime::set_current_thread_round_robin(priority)?;
                    tracing::info!(priority, "synchronized PLC scan thread uses SCHED_RR");
                }
                Ok(())
            },
        ) {
            Ok(()) => (),
            Err(error) => {
                record_fault(
                    fault,
                    format!("synchronized PLC scheduling failed: {error}"),
                );
                return; // The owning thread still executes failsafe and shutdown.
            }
        }
    }

    loop {
        #[cfg(feature = "scan-trace")]
        let (trace_tick, preceding_sleep) = (scan_trace.point(), trace_sleep.take());
        if stop.load(Ordering::Relaxed) {
            break;
        }

        if retain_control.must_inhibit() && !watchdog_tripped.load(Ordering::Relaxed) {
            note_latch_reason(
                &latch_reason,
                "RETAIN persistence loss budget exceeded".into(),
            );
            watchdog_tripped.store(true, Ordering::Release);
            begin_failsafe_attempts(&failsafe_status, devices.iter().map(|dev| dev.name()));
            failsafe_jobs.start(devices, &failsafe_status, |_, _| true);
        }
        failsafe_jobs.collect_ready(devices, &failsafe_status).await;
        if pending_latch_ack.is_some() && !failsafe_ack_pending(&failsafe_status) {
            if let Some((newly, ack)) = pending_latch_ack.take() {
                acknowledge_latch(ack, newly, &failsafe_status);
            }
        }

        // Adopt any devices the background reconnect worker delivered:
        // append to the device set and bind the mappings that were parked
        // at startup because this device wasn't there. Runs before the
        // health refresh so the adopted device flips healthy this round.
        for dev in reconnect.take_devices() {
            let name = dev.name().to_string();
            let device_index = devices.len();
            devices.push(dev);
            let mut bound = 0usize;
            let mut parked = Vec::with_capacity(pending_mappings.len());
            for m in pending_mappings.drain(..) {
                if m.device != name {
                    parked.push(m);
                    continue;
                }
                if let Some((unit_index, direction, rm)) = resolve_mapping(
                    &m,
                    device_index,
                    &instances,
                    &var_index_by_name,
                    &debug_maps,
                ) {
                    match direction {
                        Direction::Input => unit_inputs[unit_index].push(rm),
                        Direction::Output => unit_outputs[unit_index].push(rm),
                    }
                    bound += 1;
                }
            }
            pending_mappings = parked;
            // Rebuild parked_output_device from the remaining unconnected output
            // mappings so operations and WriteOutcome immediately see that this
            // reconnected device is now live.
            for map in &mut parked_output_device {
                map.clear();
            }
            for m in &pending_mappings {
                if let Some((unit_index, Direction::Output, rm)) =
                    resolve_mapping(m, usize::MAX, &instances, &var_index_by_name, &debug_maps)
                {
                    parked_output_device[unit_index].insert(rm.var_index, m.device.clone());
                }
            }
            tracing::info!(
                device = %name,
                mappings = bound,
                "device joined after background reconnect; its variables are live"
            );
            // A device that joins AFTER the watchdog latched never sees
            // the failsafe pass — that ran once, over the device set as
            // it stood then — and the output phase is skipped for as
            // long as the latch holds. Without this it would sit at
            // whatever its transport defaults to, and for CANopen /
            // OPC UA the explicit failsafe VALUES (not just zeros) would
            // never be written at all.
            if watchdog_tripped.load(Ordering::Relaxed) {
                let last = devices.len() - 1;
                failsafe_jobs.start(devices, &failsafe_status, |index, _| index == last);
            }
        }

        // Mirror each live device's transport health for the monitor layer.
        // Cheap: one atomic load per device, and the lock is uncontended
        // except when an HTTP handler snapshots it. Entries for devices
        // that never connected aren't in `devices` and stay `false`.
        let refresh_diagnostics =
            last_cycle_diagnostics.is_none_or(|last| last.elapsed() >= SNAPSHOT_PERIOD);
        if let Ok(mut health) = device_health.try_lock() {
            for entry in health.iter_mut() {
                if let Some(d) = devices.iter().find(|d| d.name() == entry.name) {
                    entry.healthy = d.is_healthy();
                    if refresh_diagnostics {
                        if let Some(cycle) = d.cycle_status() {
                            entry.cycle = Some(cycle);
                        }
                        if let Some(modbus) = d.modbus_diagnostics() {
                            entry.modbus = Some(modbus);
                        }
                    }
                }
            }
            if refresh_diagnostics {
                last_cycle_diagnostics = Some(Instant::now());
            }
        }

        if pending_latch_ack.is_none() {
            if let Ok(LatchRequest { reason, ack }) = latch_rx.try_recv() {
                let newly = !watchdog_tripped.load(Ordering::Relaxed);
                if newly {
                    begin_failsafe_attempts(&failsafe_status, devices.iter().map(|dev| dev.name()));
                    note_latch_reason(&latch_reason, reason.clone());
                    watchdog_tripped.store(true, Ordering::Release);
                    tracing::error!(%reason, "outputs inhibited on request; requesting adapter safe values");
                    failsafe_jobs.start(devices, &failsafe_status, |_, _| true);
                } else {
                    let unconfirmed: Vec<String> = failsafe_status
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .map(|status| {
                            status
                                .unconfirmed
                                .iter()
                                .map(|error| error.device.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    failsafe_jobs.start(devices, &failsafe_status, |_, name| {
                        unconfirmed.iter().any(|device| device == name)
                    });
                }
                if !failsafe_ack_pending(&failsafe_status) {
                    acknowledge_latch(ack, newly, &failsafe_status);
                } else {
                    pending_latch_ack = Some((newly, ack));
                }
            }
        }

        // Ordinary commands can arrive faster than a scan can apply them.
        // Keep FIFO order across rounds and leave most of the bus period to
        // the cycle handoff. Admit one command even at very short periods.
        let command_start = Instant::now();
        let command_deadline = expected_cycle.map(|period| command_start + period / 8);
        for index in 0..COMMANDS_PER_ROUND {
            if stop.load(Ordering::Relaxed)
                || (index > 0 && command_deadline.is_some_and(|end| Instant::now() >= end))
            {
                break;
            }
            let Ok(cmd) = cmd_rx.try_recv() else { break };
            match cmd {
                RuntimeCommand::SdoHandle { name, ack } => {
                    if !ack.is_closed() {
                        let result = devices
                            .iter()
                            .find(|d| d.name() == name)
                            .ok_or(iocore::sdo::SdoError::NotFound(name))
                            .and_then(|d| {
                                if !d.is_healthy() {
                                    Err(iocore::sdo::SdoError::Unavailable(
                                        "device unhealthy".into(),
                                    ))
                                } else {
                                    d.sdo_upload_handle()
                                        .ok_or(iocore::sdo::SdoError::Unsupported)
                                }
                            });
                        let _ = ack.send(result);
                    }
                }
                RuntimeCommand::WriteVariable {
                    name,
                    value,
                    pulse_ms,
                    ack,
                } => {
                    let result = match resolve_var(&name, &instances, &var_index_by_name) {
                        Some((u, idx)) if operations.is_some_and(|op| op.plc.reserves(u, idx)) => {
                            Err(RuntimeWriteError::GovernanceDenied(format!(
                                "{name} (reserved by the operation contract)"
                            )))
                        }
                        Some((u, idx)) => {
                            let allowed = enforce_write_governance(
                                &governance,
                                &name,
                                u,
                                idx,
                                value,
                                &instances,
                                &debug_maps,
                            );
                            match allowed {
                                Ok(v) => match runnings[u].write_variable(VarIndex::new(idx), v) {
                                    Ok(()) => {
                                        retain_control.mark_write(u, idx);
                                        // Only an accepted write supersedes a pulse;
                                        // governance/VM failures leave its reset live.
                                        pulses.set(
                                            (u, idx),
                                            pulse_ms.map(|ms| {
                                                Instant::now()
                                                    + Duration::from_millis(u64::from(ms))
                                            }),
                                        );
                                        Ok(mapped_write_outcome(
                                            v,
                                            idx,
                                            &unit_outputs[u],
                                            &parked_output_device[u],
                                            devices,
                                        ))
                                    }
                                    Err(trap) => Err(RuntimeWriteError::Vm(format!("{trap:?}"))),
                                },
                                Err(e) => Err(e),
                            }
                        }
                        None => Err(RuntimeWriteError::UnknownVariable(name)),
                    };
                    let _ = ack.send(result);
                }
                RuntimeCommand::ForceVariable { name, value, ack } => {
                    // Reject unknown names early so the caller gets
                    // immediate feedback instead of a silent no-op.
                    let result = match resolve_var(&name, &instances, &var_index_by_name) {
                        Some((u, idx)) if operations.is_some_and(|op| op.plc.reserves(u, idx)) => {
                            Err(RuntimeWriteError::GovernanceDenied(format!(
                                "{name} (reserved by the operation contract)"
                            )))
                        }
                        Some((u, idx)) => {
                            if let Ok(mut f) = forces.lock() {
                                // Remove any alias (e.g. `main.x` vs `x`) that
                                // resolves to the same slot so one variable
                                // cannot accumulate conflicting force entries.
                                f.retain(|existing, _| {
                                    resolve_var(existing, &instances, &var_index_by_name)
                                        != Some((u, idx))
                                });
                                f.insert(name, value);
                                pulses.clear((u, idx));
                            }
                            if let Some(slot) = local_forces
                                .iter_mut()
                                .find(|(lu, lidx, _)| *lu == u && *lidx == idx)
                            {
                                slot.2 = value;
                            } else {
                                local_forces.push((u, idx, value));
                            }
                            Ok(value)
                        }
                        None => Err(RuntimeWriteError::UnknownVariable(name)),
                    };
                    let _ = ack.send(result);
                }
                RuntimeCommand::UnforceVariable { name, ack } => {
                    let target = resolve_var(&name, &instances, &var_index_by_name);
                    if let Ok(mut f) = forces.lock() {
                        f.remove(&name);
                        if let Some(slot) = target {
                            f.retain(|existing, _| {
                                resolve_var(existing, &instances, &var_index_by_name) != Some(slot)
                            });
                        }
                        local_forces.clear();
                        for (fname, &fval) in f.iter() {
                            if let Some((u, idx)) =
                                resolve_var(fname, &instances, &var_index_by_name)
                            {
                                if !local_forces
                                    .iter()
                                    .any(|(lu, lidx, _)| *lu == u && *lidx == idx)
                                {
                                    local_forces.push((u, idx, fval));
                                }
                            }
                        }
                    }
                    let _ = ack.send(Ok(()));
                }
                RuntimeCommand::InjectScanStall {
                    stall_ms,
                    scans,
                    ack,
                } => {
                    let clamped_ms = stall_ms.min(MAX_INJECT_STALL_MS);
                    let clamped_scans = scans.min(MAX_INJECT_SCANS);
                    if clamped_ms != stall_ms || clamped_scans != scans {
                        tracing::warn!(
                            requested_stall_ms = stall_ms,
                            requested_scans = scans,
                            stall_ms = clamped_ms,
                            scans = clamped_scans,
                            "scan-stall injection clamped to the safety ceiling"
                        );
                    }
                    let stall_ms = clamped_ms;
                    let scans = clamped_scans;
                    inject_stall_ms = stall_ms;
                    inject_stall_scans = scans;
                    tracing::warn!(
                        stall_ms,
                        scans,
                        "scan-stall injection armed — the next scans will \
                         deliberately overrun; expect the watchdog to trip"
                    );
                    let _ = ack.send(());
                }
            }
        }

        if stop.load(Ordering::Relaxed) {
            break;
        }

        // Reserve bounded work for expiry, independent of queue capacity.
        // Accepted writes and forces have cancelled their old deadlines.
        for _ in 0..PULSE_RESETS_PER_ROUND {
            let Some((unit, index)) = pulses.pop_expired(command_start) else {
                break;
            };
            let variable = debug_maps[unit].var(index).map_or("?", |info| &info.name);
            match runnings[unit].write_variable(VarIndex::new(index), 0) {
                Ok(()) => {
                    retain_control.mark_write(unit, index);
                    let outcome = mapped_write_outcome(
                        0,
                        index,
                        &unit_outputs[unit],
                        &parked_output_device[unit],
                        devices,
                    );
                    if let Some(device) = outcome.undelivered_device {
                        tracing::warn!(variable, %device, "pulse reset applied to the VM but device delivery is unconfirmed");
                    }
                }
                Err(trap) => tracing::warn!(variable, ?trap, "pulse reset write failed"),
            }
        }

        // Mode check. Paused → skip every unit's cycle (no input read, no
        // run, no output push); adapter workers keep running, see
        // `RuntimeMode::Paused`. Step{remaining}
        // → execute this tick, decrement at the bottom; when remaining
        // hits 0 transition to Paused. Snapshots still go out while
        // paused (at the regular 10 Hz cadence) so Monitor keeps
        // showing the frozen state.
        let current_mode = mode.load();
        if sync_device.is_some()
            && !matches!(current_mode, RuntimeMode::Running)
            && !watchdog_tripped.load(Ordering::Relaxed)
        {
            latch_cycle_fault(
                failsafe_jobs,
                devices,
                &watchdog_tripped,
                &latch_reason,
                &failsafe_status,
                "pause/step interrupts synchronized scans",
            );
        }
        if matches!(current_mode, RuntimeMode::Paused) {
            if let Some(operations) = operations {
                operations.paused();
            }
            prev_paused = true;
            if last_retain_flush.elapsed() >= retain_control.sample_interval() {
                if let Some(writer) = retain_writer.as_deref_mut() {
                    queue_retain_values(writer, retain_control, &runnings, &clocks, false);
                }
                last_retain_flush = Instant::now();
            }
            if last_snapshot.is_none_or(|last| scan_clock.elapsed_since(last) >= SNAPSHOT_PERIOD) {
                snapshots.publish(
                    &runnings,
                    &mut input_quality,
                    &device_health,
                    scan_clock.elapsed_since(start).as_micros() as u64,
                    max_scan_count(&clocks),
                );
                last_snapshot = Some(scan_clock.now());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            continue;
        }
        if prev_paused {
            // Coming out of a pause (resume or step): re-anchor every
            // unit so the frozen time isn't booked as overruns, and
            // every unit runs on this first tick — a step from pause
            // advances the entire plant by one scan.
            let now = scan_clock.now();
            for c in clocks.iter_mut() {
                c.next_due = now;
            }
            prev_paused = false;
        }

        // Pre-resolved scan-thread-local forces (`local_forces`) eliminate
        // per-tick mutex locks, String clones, and HashMap lookups.

        let sync_active = sync_device.is_some() && !watchdog_tripped.load(Ordering::Relaxed);
        if sync_active {
            let dev = &mut devices[sync_device.expect("active clock")];
            let wait_deadline = Instant::now()
                + expected_cycle
                    .unwrap_or_default()
                    .saturating_mul(2)
                    .max(Duration::from_millis(100));
            let wait = loop {
                let slice = wait_deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(100));
                let result = tokio::time::timeout(slice, dev.begin_cycle()).await;
                if result.is_ok() || stop.load(Ordering::Relaxed) || Instant::now() >= wait_deadline
                {
                    break result;
                }
            };
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let reason = match wait {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(format!("cycle wait failed: {error}")),
                Err(_) => Some("cycle clock wait timed out".to_owned()),
            };
            if let Some(reason) = reason {
                latch_cycle_fault(
                    failsafe_jobs,
                    devices,
                    &watchdog_tripped,
                    &latch_reason,
                    &failsafe_status,
                    &reason,
                );
                continue;
            }
        }
        let tick_now = scan_clock.now();
        if sync_active || (sync_device.is_some() && !using_observation_clock) {
            for clock in &mut clocks {
                clock.next_due = tick_now;
            }
            using_observation_clock = !sync_active;
        }
        let mut ran_any = false;

        // Fault injection: one stall per TICK, ahead of the unit loop.
        // Budgeting per unit-scan was wrong twice over: the watchdog
        // counts consecutive overruns PER UNIT, and a single stall makes
        // every unit due in this tick late — so an N-unit project drained
        // `scans` N x faster than it produced late ticks and the
        // documented default (THRESHOLD + 1) could never reach the
        // threshold. Sleeping here still lands inside every due unit's
        // measured window: each unit's cadence check compares `next_due`
        // against the clock read AFTER its scan body.
        if inject_stall_scans > 0 && exec_order.iter().any(|&i| clocks[i].next_due <= tick_now) {
            inject_stall_scans -= 1;
            let mut left = Duration::from_millis(inject_stall_ms);
            while !left.is_zero() {
                if stop.load(Ordering::Relaxed) {
                    // Abandon the rest of the budget: a stop request
                    // outranks a test fault.
                    inject_stall_scans = 0;
                    break;
                }
                let slice = left.min(INJECT_STALL_SLICE);
                tokio::time::sleep(slice).await;
                left -= slice;
            }
        }

        for &i in &exec_order {
            if clocks[i].next_due > tick_now {
                continue;
            }
            ran_any = true;

            #[cfg(feature = "scan-trace")]
            let trace_due = clocks[i].next_due;
            #[cfg(feature = "scan-trace")]
            let trace_input = scan_trace.point();

            // Input phase: bus → this unit's VM variables
            for rm in &unit_inputs[i] {
                let Some(dev) = devices.get_mut(rm.device_index) else {
                    continue;
                };
                match dev.read_channel(&rm.channel).await {
                    Ok(value) => {
                        let written = if rm.is_lreal {
                            // 64-bit lane: any channel value widens to f64
                            // losslessly; the slot takes the double's bits.
                            runnings[i].write_variable_raw(
                                VarIndex::new(rm.var_index),
                                value.to_f64().to_bits(),
                            )
                        } else {
                            runnings[i].write_variable(
                                VarIndex::new(rm.var_index),
                                value.to_vm_bits(rm.is_real),
                            )
                        };
                        if let Some(q) = input_quality[i].get_mut(&rm.var_index) {
                            q.stale = written.is_err() || !dev.is_healthy();
                        }
                    }
                    Err(e) => {
                        if let Some(q) = input_quality[i].get_mut(&rm.var_index) {
                            q.stale = true;
                        }
                        tracing::debug!(channel = %rm.channel, %e, "input read failed");
                        if sync_active {
                            latch_cycle_fault(
                                failsafe_jobs,
                                devices,
                                &watchdog_tripped,
                                &latch_reason,
                                &failsafe_status,
                                &format!("cycle input failed: {e}"),
                            );
                            break;
                        }
                    }
                }
            }

            #[cfg(feature = "scan-trace")]
            let trace_inputs_done = scan_trace.point();

            // Force phase: apply pinned variables that resolve to this
            // unit AFTER its input read (a forced value beats the bus)
            // and BEFORE its run_round (the program sees the forced
            // value).
            for &(u, idx, value) in &local_forces {
                if u == i {
                    let _ = runnings[i].write_variable(VarIndex::new(idx), value);
                }
            }

            #[cfg(feature = "scan-trace")]
            let trace_logic = scan_trace.point();

            let operation_health = operations.map(|operations| {
                let healthy = matches!(current_mode, RuntimeMode::Running)
                    && !stop.load(Ordering::Relaxed)
                    && !watchdog_tripped.load(Ordering::Relaxed)
                    && local_forces.is_empty()
                    && input_quality[i].values().all(|input| !input.stale)
                    && devices.iter().all(|device| device.is_healthy())
                    && parked_output_device[i].is_empty();
                operations.before_scan(
                    &mut runnings[i],
                    clocks[i].scan_count + 1,
                    healthy,
                    |slot, value| {
                        let name = debug_maps[i]
                            .var(slot)
                            .map_or("operation variable", |v| &v.name);
                        enforce_write_governance(
                            &governance,
                            name,
                            i,
                            slot,
                            value,
                            &instances,
                            &debug_maps,
                        )
                    },
                );
                (operations, healthy)
            });

            // Run one scan for this unit
            let now_us = scan_clock.elapsed_since(start).as_micros() as u64;
            let result = if execution_tasks[i].0 {
                run_scan(&mut runnings[i], now_us, &stop, execution_tasks[i].1)
            } else {
                Ok(ScanOutcome::Completed)
            };
            match result {
                Ok(ScanOutcome::Completed) => {}
                Ok(ScanOutcome::Stopped) => {
                    // Stop outlasted its grace inside this scan (a hung
                    // program): the partial scan is never published or
                    // persisted. A scan that finishes returns Completed and
                    // the loop-top Stop check ends the run normally.
                    scan_aborted = true;
                    break;
                }
                Ok(ScanOutcome::BudgetExceeded(budget)) => {
                    begin_failsafe_attempts(&failsafe_status, devices.iter().map(|dev| dev.name()));
                    note_latch_reason(
                        &latch_reason,
                        format!(
                            "VM execution budget exceeded in {}: {}",
                            instances[i],
                            budget.describe()
                        ),
                    );
                    watchdog_tripped.store(true, Ordering::Release);
                    record_fault(
                        fault,
                        format!(
                            "VM execution budget exceeded in {}: {}",
                            instances[i],
                            budget.describe()
                        ),
                    );
                    scan_aborted = true;
                    break;
                }
                Err(ctx) => {
                    tracing::error!(instance = %instances[i], ?ctx.trap, "vm trap during run_round");
                    // Record WHY before breaking — the watch write is what
                    // wakes the HTTP layer's forwarder, turning a silent halt
                    // into a visible fault on /status + SSE.
                    record_fault(
                        fault,
                        format!("VM trap in {}: {:?}", instances[i], ctx.trap),
                    );
                    // One faulted unit stops the whole plant — consistent
                    // with pause semantics ("the plant freezes together")
                    // and the safest default; the wrapper then attempts
                    // each adapter's configured safe values.
                    scan_aborted = true;
                    break;
                }
            }
            clocks[i].scan_count += 1;
            #[cfg(feature = "scan-trace")]
            let trace_logic_done = scan_trace.point();

            // Output phase: this unit's VM variables → bus.
            //
            // Once inhibited, never overwrite an adapter's requested safe
            // values with normal VM output. This guard also holds when its
            // safe-value attempt failed; failsafe_status reports that result
            // separately. Adapter workers retain their own transport behavior.
            if !watchdog_tripped.load(Ordering::Relaxed) {
                for rm in &unit_outputs[i] {
                    let Ok(raw) = runnings[i].read_variable_raw(VarIndex::new(rm.var_index)) else {
                        continue;
                    };
                    let value = value_for_type(raw, rm.type_tag);
                    let Some(dev) = devices.get_mut(rm.device_index) else {
                        continue;
                    };
                    if let Err(e) = dev.write_channel(&rm.channel, value).await {
                        if sync_active {
                            latch_cycle_fault(
                                failsafe_jobs,
                                devices,
                                &watchdog_tripped,
                                &latch_reason,
                                &failsafe_status,
                                &format!("cycle output failed: {e}"),
                            );
                            break;
                        }
                        // RTSO-HOLD-0731: first failure per channel per run
                        // lands at warn; repeats stay at debug without locking
                        // a global mutex or allocating on repeat scans.
                        let first = if output_write_warned.contains(rm.channel.as_str()) {
                            false
                        } else {
                            output_write_warned.insert(rm.channel.clone())
                        };
                        if first {
                            tracing::warn!(
                                channel = %rm.channel, %e,
                                "output write failed (first occurrence for this \
                                 channel; repeats at debug)"
                            );
                        } else {
                            tracing::debug!(channel = %rm.channel, %e, "output write failed");
                        }
                    }
                }
            }

            if let Some((operations, healthy)) = operation_health {
                operations.after_scan(
                    &runnings[i],
                    clocks[i].scan_count,
                    healthy
                        && !watchdog_tripped.load(Ordering::Relaxed)
                        && devices.iter().all(|device| device.is_healthy()),
                );
            }

            // Cadence advance + per-unit watchdog accounting. An
            // in-time scan clears the unit's overrun streak; an
            // overrun slides its anchor to `now + interval` so we
            // don't burn CPU catching up.
            let interval = clocks[i].interval;
            clocks[i].next_due += interval;
            let after = scan_clock.now();
            if sync_active || clocks[i].next_due > after {
                clocks[i].consecutive_overruns = 0;
            } else {
                clocks[i].consecutive_overruns = clocks[i].consecutive_overruns.saturating_add(1);
                // Counted every time, unlike the warning below, which fires
                // once per unit and then goes quiet for the life of the run.
                let trace_total = scan_overruns
                    .fetch_add(1, Ordering::Relaxed)
                    .wrapping_add(1);
                #[cfg(not(feature = "scan-trace"))]
                let _ = trace_total;
                #[cfg(feature = "scan-trace")]
                if let (Some(tick), Some(input), Some(inputs_done), Some(logic), Some(logic_done)) = (
                    trace_tick,
                    trace_input,
                    trace_inputs_done,
                    trace_logic,
                    trace_logic_done,
                ) {
                    scan_trace.miss(crate::scan_trace::Miss {
                        unit: i,
                        scan: clocks[i].scan_count,
                        total: trace_total,
                        interval,
                        points: [
                            trace_due,
                            tick,
                            input,
                            inputs_done,
                            logic,
                            logic_done,
                            after,
                        ],
                        sleep: preceding_sleep,
                    });
                }
                if !clocks[i].warned_overrun {
                    let overrun = after - clocks[i].next_due;
                    tracing::warn!(
                        instance = %instances[i],
                        overrun_us = overrun.as_micros() as u64,
                        interval_us = clocks[i].interval.as_micros() as u64,
                        "scan overran its budget — sliding cadence forward and \
                         suppressing further overrun warnings (the trace will \
                         show the drift in scan_count vs wall clock)"
                    );
                    clocks[i].warned_overrun = true;
                }
                if !watchdog_tripped.load(Ordering::Relaxed)
                    && clocks[i].consecutive_overruns >= WATCHDOG_OVERRUN_THRESHOLD
                {
                    // fallthrough below trips the watchdog
                    tracing::error!(
                        instance = %instances[i],
                        consecutive = clocks[i].consecutive_overruns,
                        threshold = WATCHDOG_OVERRUN_THRESHOLD,
                        interval_us = clocks[i].interval.as_micros() as u64,
                        "watchdog tripped — inhibiting ordinary outputs and requesting \
                         adapter safe values; restart the program to re-arm"
                    );
                    begin_failsafe_attempts(&failsafe_status, devices.iter().map(|dev| dev.name()));
                    // Inhibit ordinary writes before any safe-value attempt.
                    note_latch_reason(
                        &latch_reason,
                        format!(
                            "scan watchdog: {} consecutive overruns on {}",
                            clocks[i].consecutive_overruns, instances[i]
                        ),
                    );
                    watchdog_tripped.store(true, Ordering::Release);
                    failsafe_jobs.start(devices, &failsafe_status, |_, _| true);
                }
                clocks[i].next_due = after + clocks[i].interval;
            }
        }
        if scan_aborted {
            break;
        }
        if ran_any {
            // Publish the longest per-unit streak once per scheduler tick.
            // The watchdog above still checks each unit as soon as it runs.
            consecutive_scan_overruns.store(
                clocks
                    .iter()
                    .map(|c| c.consecutive_overruns)
                    .max()
                    .unwrap_or(0),
                Ordering::Relaxed,
            );
            let elapsed_us = scan_clock.elapsed_since(tick_now).as_micros() as u64;
            last_scan_us.store(elapsed_us, Ordering::Relaxed);
            max_scan_us.fetch_max(elapsed_us, Ordering::Relaxed);
        }
        if sync_active && !matches!(mode.load(), RuntimeMode::Running) {
            latch_cycle_fault(
                failsafe_jobs,
                devices,
                &watchdog_tripped,
                &latch_reason,
                &failsafe_status,
                "pause/step interrupts synchronized scans",
            );
        }
        if sync_active && !watchdog_tripped.load(Ordering::Relaxed) {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if let Err(e) = devices[sync_device.expect("active clock")]
                .finish_cycle()
                .await
            {
                latch_cycle_fault(
                    failsafe_jobs,
                    devices,
                    &watchdog_tripped,
                    &latch_reason,
                    &failsafe_status,
                    &format!("cycle commit failed: {e}"),
                );
            }
        }

        // If we're stepping, decrement once per tick in which at least
        // one unit ran, and auto-pause at 0. Done AFTER the tick so
        // `step(1)` means "advance by exactly one scheduler tick"
        // (from pause, that's one scan of every unit).
        if ran_any && matches!(current_mode, RuntimeMode::Step { .. }) {
            finish_step_tick(&mode);
        }

        // Snapshot at ~10 Hz (also when no unit was due this tick —
        // idle wake-ups are capped at SNAPSHOT_PERIOD below).
        if last_snapshot.is_none_or(|last| scan_clock.elapsed_since(last) >= SNAPSHOT_PERIOD) {
            snapshots.publish(
                &runnings,
                &mut input_quality,
                &device_health,
                scan_clock.elapsed_since(start).as_micros() as u64,
                max_scan_count(&clocks),
            );
            last_snapshot = Some(scan_clock.now());
        }

        retain_control.mark_scan(clocks.iter().map(|c| c.scan_count).sum());
        if last_retain_flush.elapsed() >= retain_control.sample_interval() {
            if let Some(writer) = retain_writer.as_deref_mut() {
                queue_retain_values(writer, retain_control, &runnings, &clocks, false);
            }
            last_retain_flush = Instant::now();
        }

        // Sleep until the earliest due unit. Capped at SNAPSHOT_PERIOD
        // so stop requests, commands, and paused-state snapshots stay
        // responsive even when every task interval is long.
        let earliest = clocks
            .iter()
            .map(|c| c.next_due)
            .min()
            .expect("at least one unit");
        let now = scan_clock.now();
        if !sync_active && earliest > now {
            let target = earliest.min(now + SNAPSHOT_PERIOD);
            #[cfg(feature = "scan-trace")]
            let trace_request = scan_trace.point();
            // This executor owns only the scan. Fieldbus, RETAIN, reconnect
            // and snapshot workers run on a separate runtime. On macOS a
            // timer-wheel tick can cost an entire short scan period. Sleep
            // on the dedicated thread, using the remaining monotonic time.
            // Keep virtual time, pause and synchronized handoff unchanged.
            if cfg!(target_os = "macos") && scan_clock.is_system() {
                if let Some(delay) = target.checked_duration_since(Instant::now()) {
                    std::thread::sleep(delay);
                }
            } else if use_native_sleep {
                if let Err(error) = iocore::realtime::sleep_until(target) {
                    tracing::warn!(
                        %error,
                        "native monotonic scan sleep failed; falling back to Tokio timer"
                    );
                    use_native_sleep = false;
                    tokio::time::sleep_until(tokio::time::Instant::from_std(target)).await;
                }
            } else {
                tokio::time::sleep_until(tokio::time::Instant::from_std(target)).await;
            }
            #[cfg(feature = "scan-trace")]
            {
                trace_sleep = trace_request
                    .zip(scan_trace.point())
                    .map(|(requested, returned)| [requested, target, returned]);
            }
        }
    }

    // Final RETAIN flush on graceful exit. Captures whatever the
    // last completed scan produced — that's the right "checkpoint"
    // value to reload on next startup. Skipped after an abort (VM trap,
    // exhausted budget, or a Stop that found a hung scan): the interrupted
    // unit's variables are partial, so the last periodic checkpoint stands.
    if !scan_aborted {
        retain_control.mark_scan(clocks.iter().map(|c| c.scan_count).sum());
        if let Some(writer) = retain_writer {
            queue_retain_values(writer, retain_control, &runnings, &clocks, true);
        }
    }

    for running in runnings {
        let _ = running.stop();
    }
}

/// The merged snapshot's scan_count: the max across units (the fastest
/// unit's count — closest analogue of the old single-unit counter).
fn max_scan_count(clocks: &[UnitClock]) -> u64 {
    clocks.iter().map(|c| c.scan_count).max().unwrap_or(0)
}

fn value_for_type(raw: u64, type_tag: u8) -> ChannelValue {
    match type_tag {
        iec_type_tag::BOOL => ChannelValue::Bool(raw != 0),
        iec_type_tag::USINT | iec_type_tag::UINT | iec_type_tag::BYTE | iec_type_tag::WORD => {
            ChannelValue::U16(raw as u16)
        }
        // REAL vars store IEEE-754 bits in the VM cell — decode to a true
        // float so analog outputs keep their fraction on the bus.
        iec_type_tag::REAL => ChannelValue::Real(f32::from_bits(raw as u32)),
        // LREAL: the slot is the double's full bit pattern.
        iec_type_tag::LREAL => ChannelValue::F64(f64::from_bits(raw)),
        _ => ChannelValue::I32(raw as i32),
    }
}

fn queue_retain_values(
    writer: &mut retain::RetainWriter,
    control: &retain::RetainControl,
    runnings: &[VmRunning],
    clocks: &[UnitClock],
    final_sample: bool,
) {
    if !final_sample && !writer.can_accept_sample() {
        return;
    }
    let mut vars = BTreeMap::new();
    for entry in control.entries() {
        let Ok(raw) = runnings[entry.unit].read_variable_raw(VarIndex::new(entry.slot)) else {
            return;
        };
        vars.insert(entry.key.clone(), raw);
    }
    writer.sample(vars, max_scan_count(clocks), final_sample);
}

#[cfg(test)]
mod tests {
    use super::*;
    use iocore::IoError;

    include!("runtime_regressions.rs");
    include!("runtime_pulse_tests.rs");
    include!("runtime_latch_tests.rs");

    /// Records the order of the safety-critical shutdown callbacks so a
    /// test can assert `enter_failsafe` runs before `shutdown` — the
    /// sequence that guarantees zeroed outputs reach the wire before a
    /// device joins its background I/O thread.
    struct MockDevice {
        name: String,
        failsafe_called: Arc<AtomicBool>,
        shutdown_called: Arc<AtomicBool>,
        failsafe_before_shutdown: Arc<AtomicBool>,
        /// Shared health flag so a test can flip transport health
        /// mid-run and watch it surface through the handle.
        healthy: Arc<AtomicBool>,
    }

    impl MockDevice {
        fn named(name: &str) -> (Self, Arc<AtomicBool>) {
            let healthy = Arc::new(AtomicBool::new(true));
            (
                MockDevice {
                    name: name.into(),
                    failsafe_called: Arc::new(AtomicBool::new(false)),
                    shutdown_called: Arc::new(AtomicBool::new(false)),
                    failsafe_before_shutdown: Arc::new(AtomicBool::new(false)),
                    healthy: healthy.clone(),
                },
                healthy,
            )
        }
    }

    #[async_trait::async_trait]
    impl IoDevice for MockDevice {
        fn name(&self) -> &str {
            &self.name
        }
        async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
            Ok(ChannelValue::I32(0))
        }
        async fn write_channel(
            &mut self,
            _channel: &str,
            _value: ChannelValue,
        ) -> Result<(), IoError> {
            Ok(())
        }
        async fn enter_failsafe(&mut self) -> Result<(), IoError> {
            self.failsafe_called.store(true, Ordering::Relaxed);
            Ok(())
        }
        async fn shutdown(&mut self) -> Result<(), IoError> {
            if self.failsafe_called.load(Ordering::Relaxed) {
                self.failsafe_before_shutdown.store(true, Ordering::Relaxed);
            }
            self.shutdown_called.store(true, Ordering::Relaxed);
            Ok(())
        }
        fn is_healthy(&self) -> bool {
            self.healthy.load(Ordering::Relaxed)
        }
    }

    fn trivial_container() -> Container {
        // A PROGRAM that starts cleanly; mirrors the lib.rs test source.
        crate::compile(
            "PROGRAM main\n\
                VAR x : INT := 1; END_VAR\n\
                x := x + 1;\n\
            END_PROGRAM",
        )
        .expect("trivial program compiles")
    }

    /// One unit named `"main"` — the conventional instance name for a
    /// single-program run; tests exercising that path use this to stay
    /// representative of production call sites.
    fn single_unit(container: Container, interval_ms: u64) -> ProgramUnit {
        unit("main", container, interval_ms, 1)
    }

    fn unit(instance: &str, container: Container, interval_ms: u64, priority: i32) -> ProgramUnit {
        ProgramUnit {
            instance: instance.into(),
            task_name: "plc_task".into(),
            interval_ms,
            priority,
            container,
            retain_vars: Vec::new(),
        }
    }

    /// Wait for snapshots and return the last one received before
    /// `deadline` elapses. Panics if no snapshot arrived at all.
    async fn last_snapshot_within(
        rx: &mut broadcast::Receiver<VarSnapshot>,
        deadline: Duration,
    ) -> VarSnapshot {
        let until = Instant::now() + deadline;
        let mut last: Option<VarSnapshot> = None;
        loop {
            let now = Instant::now();
            if now >= until {
                break;
            }
            match tokio::time::timeout(until - now, rx.recv()).await {
                Ok(Ok(snap)) => last = Some(snap),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => break,
            }
        }
        last.expect("scan loop emitted at least one snapshot")
    }

    /// Follow actual published scans. The wall-clock timeout only bounds a
    /// broken or stopped test; the assertions use the scan thread's clock.
    async fn wait_for_scan(
        handle: &ProgramHandle,
        observed: impl Fn(&VarSnapshot) -> bool,
    ) -> VarSnapshot {
        let mut snapshots = handle.subscribe();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match snapshots.recv().await {
                    Ok(scan) if observed(&scan) => return scan,
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => panic!("scan publisher closed"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            handle.stop();
            panic!(
                "scan condition timed out: overruns={}, streak={}, latch={:?}, fault={:?}",
                handle.scan_overruns(),
                handle.consecutive_scan_overruns(),
                handle.latch_reason(),
                handle.fault()
            )
        })
    }

    fn var_value(snap: &VarSnapshot, name: &str) -> String {
        snap.vars
            .iter()
            .find(|v| v.name == name)
            .unwrap_or_else(|| {
                let names: Vec<&str> = snap.vars.iter().map(|v| v.name.as_str()).collect();
                panic!("variable '{name}' not in snapshot; have: {names:?}")
            })
            .value
            .clone()
    }

    #[tokio::test]
    async fn shutdown_runs_failsafe_then_device_shutdown_then_joins() {
        let failsafe_called = Arc::new(AtomicBool::new(false));
        let shutdown_called = Arc::new(AtomicBool::new(false));
        let order_ok = Arc::new(AtomicBool::new(false));
        let dev = MockDevice {
            name: "mock".into(),
            failsafe_called: failsafe_called.clone(),
            shutdown_called: shutdown_called.clone(),
            failsafe_before_shutdown: order_ok.clone(),
            healthy: Arc::new(AtomicBool::new(true)),
        };
        let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];

        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 10)],
            DeviceSource::Prebuilt(devices),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        // Let a few scans run so we're stopping a live loop, not a cold one.
        tokio::time::sleep(Duration::from_millis(40)).await;

        // The whole drain must finish well within the supervisor budget;
        // the timeout also keeps a regression from hanging the suite.
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joined the scan thread within 5s");

        assert!(
            failsafe_called.load(Ordering::Relaxed),
            "failsafe must run on a clean stop"
        );
        assert!(
            shutdown_called.load(Ordering::Relaxed),
            "device shutdown must run on a clean stop"
        );
        assert!(
            order_ok.load(Ordering::Relaxed),
            "failsafe must precede device shutdown so zeroed outputs flush before the join"
        );
    }

    /// Repro device for the scan-thread panic path. `is_healthy` runs every
    /// round inside the `catch_unwind`ed loop, so arming `loop_panic` is a
    /// scan-loop panic; `failsafe_panics` models an adapter whose failsafe
    /// itself panics (e.g. an `.expect` on a poisoned lock).
    struct PanicDevice {
        name: String,
        loop_panic: Arc<AtomicBool>,
        failsafe_panics: bool,
        shutdown_panics: bool,
        failsafe_called: Arc<AtomicBool>,
        shutdown_called: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl IoDevice for PanicDevice {
        fn name(&self) -> &str {
            &self.name
        }
        async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
            Ok(ChannelValue::I32(0))
        }
        async fn write_channel(
            &mut self,
            _channel: &str,
            _value: ChannelValue,
        ) -> Result<(), IoError> {
            Ok(())
        }
        async fn enter_failsafe(&mut self) -> Result<(), IoError> {
            self.failsafe_called.store(true, Ordering::Relaxed);
            if self.failsafe_panics {
                panic!("injected failsafe panic");
            }
            Ok(())
        }
        async fn shutdown(&mut self) -> Result<(), IoError> {
            self.shutdown_called.store(true, Ordering::Relaxed);
            if self.shutdown_panics {
                panic!("injected shutdown panic");
            }
            Ok(())
        }
        fn is_healthy(&self) -> bool {
            if self.loop_panic.load(Ordering::Relaxed) {
                panic!("injected scan-loop panic");
            }
            true
        }
    }

    fn panic_device(
        name: &str,
        loop_panic: &Arc<AtomicBool>,
        failsafe_panics: bool,
    ) -> (PanicDevice, Arc<AtomicBool>, Arc<AtomicBool>) {
        let failsafe_called = Arc::new(AtomicBool::new(false));
        let shutdown_called = Arc::new(AtomicBool::new(false));
        (
            PanicDevice {
                name: name.into(),
                loop_panic: loop_panic.clone(),
                failsafe_panics,
                shutdown_panics: false,
                failsafe_called: failsafe_called.clone(),
                shutdown_called: shutdown_called.clone(),
            },
            failsafe_called,
            shutdown_called,
        )
    }

    /// Run `devices` until `armed` flips, then wait for the fault the panic
    /// must leave behind. Returns the handle (still joinable).
    async fn run_until_loop_panic(
        devices: Vec<Box<dyn IoDevice>>,
        armed: &Arc<AtomicBool>,
    ) -> (ProgramHandle, Option<String>) {
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 5)],
            DeviceSource::Prebuilt(devices),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        tokio::time::sleep(Duration::from_millis(60)).await;
        armed.store(true, Ordering::Relaxed);
        let fault = tokio::time::timeout(
            Duration::from_secs(3),
            handle.fault_watch().wait_for(|f| f.is_some()),
        )
        .await
        .ok()
        .and_then(|r| r.ok().and_then(|f| f.clone()));
        (handle, fault)
    }

    /// COVERAGE GAP 1: nothing in the suite ever panics the scan loop, so
    /// "a panic still fails every device safe and is reported as a fault"
    /// was only ever read off the code. This runs it.
    #[tokio::test]
    async fn a_scan_loop_panic_still_fails_every_device_safe_and_records_the_fault() {
        let armed = Arc::new(AtomicBool::new(false));
        let (a, a_fs, a_sd) = panic_device("a", &armed, false);
        let (b, b_fs, b_sd) = panic_device("b", &Arc::new(AtomicBool::new(false)), false);
        let (handle, fault) = run_until_loop_panic(vec![Box::new(a), Box::new(b)], &armed).await;

        let fault = fault.expect("a scan-loop panic must be recorded as a fault");
        assert!(
            fault.contains("scan loop panicked") && fault.contains("injected scan-loop panic"),
            "{fault}"
        );
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("joined");
        for (what, flag) in [
            ("a failsafe", &a_fs),
            ("a shutdown", &a_sd),
            ("b failsafe", &b_fs),
            ("b shutdown", &b_sd),
        ] {
            assert!(
                flag.load(Ordering::Relaxed),
                "{what} must run after a panic"
            );
        }
    }

    #[test]
    fn the_closing_log_line_is_clean_only_when_nothing_failed() {
        use ScanEnd::*;
        let quiet = ReconnectEnd::default();
        let late_failure = ReconnectEnd {
            failed: 1,
            unconfirmed: false,
        };
        let in_flight = ReconnectEnd {
            failed: 0,
            unconfirmed: true,
        };
        for (panicked, faulted, fs, sd, reconnect, want) in [
            (false, false, 0, 0, &quiet, Clean),
            (false, false, 1, 0, &quiet, StoppedButDevicesFailed),
            (false, false, 0, 2, &quiet, StoppedButDevicesFailed),
            // A late-connecting device's failed cleanup, or a panicked
            // worker, is a device failure too — not a clean exit.
            (false, false, 0, 0, &late_failure, StoppedButDevicesFailed),
            // Still mid-connect: neither clean nor a known failure.
            (false, false, 0, 0, &in_flight, ReconnectUnconfirmed),
            (false, false, 1, 0, &in_flight, StoppedButDevicesFailed),
            (false, true, 0, 0, &quiet, Fault),
            (false, true, 3, 3, &late_failure, Fault),
            (false, true, 0, 0, &in_flight, Fault),
            (true, false, 0, 0, &quiet, Panicked),
            (true, true, 5, 5, &late_failure, Panicked),
        ] {
            assert_eq!(
                classify_scan_end(panicked, faulted, fs, sd, reconnect),
                want,
                "panicked={panicked} faulted={faulted} failsafe_failed={fs} \
                 shutdown_failed={sd} reconnect={reconnect:?}"
            );
        }
    }

    /// Join `thread` if it ends within `limit`; otherwise hand the un-joined
    /// handle back. It polls `is_finished` and joins only once that is true,
    /// so the join returns at once and a thread that never exits cannot hang
    /// the runtime. (`spawn_blocking(thread.join())` under a timeout does not
    /// have that property: the timeout abandons the future but not the blocking
    /// task, and dropping the runtime then waits for it forever.)
    async fn join_within<T>(
        thread: std::thread::JoinHandle<T>,
        limit: Duration,
    ) -> Result<std::thread::Result<T>, std::thread::JoinHandle<T>> {
        let deadline = Instant::now() + limit;
        while !thread.is_finished() {
            if Instant::now() >= deadline {
                return Err(thread);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok(thread.join())
    }

    /// Join the scan thread itself. `ProgramHandle::shutdown` swallows the
    /// join error (it only logs it), so a test that waits on `shutdown` alone
    /// cannot tell a thread that finished its pass from one that unwound out
    /// of it — nor that it finished at all, if the result is dropped. A thread
    /// that does not exit within 5 s fails the test instead of hanging it.
    async fn join_scan_thread(handle: &ProgramHandle) -> std::thread::Result<()> {
        let thread = handle
            .thread
            .lock()
            .unwrap()
            .take()
            .expect("the scan thread handle is still held");
        match join_within(thread, Duration::from_secs(5)).await {
            Ok(joined) => joined,
            Err(_still_running) => panic!("the scan thread must exit within 5s"),
        }
    }

    #[tokio::test]
    async fn join_within_returns_the_result_of_a_thread_that_ends() {
        let quick = std::thread::spawn(|| std::thread::sleep(Duration::from_millis(30)));
        let joined = join_within(quick, Duration::from_secs(5))
            .await
            .expect("a thread that ends in time is joined");
        assert!(joined.is_ok());

        let panicking = std::thread::Builder::new()
            .spawn(|| panic!("injected thread panic"))
            .unwrap();
        let joined = join_within(panicking, Duration::from_secs(5))
            .await
            .expect("a thread that panics is still joined");
        assert_eq!(
            panic_message(joined.expect_err("it panicked").as_ref()),
            "injected thread panic"
        );
    }

    /// The point of the helper: a thread that never exits gives up at the
    /// limit and returns the handle, rather than waiting on it.
    #[tokio::test]
    async fn join_within_gives_up_on_a_thread_that_never_exits() {
        let (release, parked) = std::sync::mpsc::channel::<()>();
        let stuck = std::thread::spawn(move || {
            let _ = parked.recv();
        });
        let started = Instant::now();
        let stuck = join_within(stuck, Duration::from_millis(150))
            .await
            .expect_err("a parked thread is not joined");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "gave up promptly, took {:?}",
            started.elapsed()
        );

        release.send(()).unwrap();
        stuck.join().expect("the parked thread ends once released");
    }

    /// The post-panic failsafe pass runs OUTSIDE the loop's `catch_unwind`,
    /// so each device's call is isolated: one adapter whose failsafe panics
    /// must not stop the devices after it from getting `enter_failsafe` and
    /// `shutdown`. The thread still ends by re-raising the ORIGINAL scan-loop
    /// panic — by design, so it dies with a backtrace — and not the failsafe's.
    #[tokio::test]
    async fn one_devices_panicking_failsafe_must_not_skip_the_others() {
        let armed = Arc::new(AtomicBool::new(false));
        let (a, _a_fs, _a_sd) = panic_device("a", &armed, true); // panics in failsafe
        let (b, b_fs, b_sd) = panic_device("b", &Arc::new(AtomicBool::new(false)), false);
        let (handle, _fault) = run_until_loop_panic(vec![Box::new(a), Box::new(b)], &armed).await;
        let joined = join_scan_thread(&handle).await;
        let (fs, sd) = (b_fs.load(Ordering::Relaxed), b_sd.load(Ordering::Relaxed));
        assert!(
            fs && sd,
            "a's failsafe panic skipped device b: failsafe_ran={fs} shutdown_ran={sd}"
        );
        let payload = joined.expect_err("the original scan-loop panic is re-raised");
        assert_eq!(
            panic_message(payload.as_ref()),
            "injected scan-loop panic",
            "the thread must die of the scan loop's panic, not a failsafe's"
        );
    }

    /// Same isolation for the teardown pass: a device whose `shutdown`
    /// panics must not stop the next device being shut down. As above, the
    /// thread ends with the original scan-loop panic (re-raised on purpose),
    /// not a clean exit.
    #[tokio::test]
    async fn one_devices_panicking_shutdown_must_not_skip_the_others() {
        let armed = Arc::new(AtomicBool::new(false));
        let (mut a, a_fs, _a_sd) = panic_device("a", &armed, false);
        a.shutdown_panics = true;
        let (b, b_fs, b_sd) = panic_device("b", &Arc::new(AtomicBool::new(false)), false);
        let (handle, _fault) = run_until_loop_panic(vec![Box::new(a), Box::new(b)], &armed).await;
        let joined = join_scan_thread(&handle).await;
        assert!(a_fs.load(Ordering::Relaxed), "a was driven safe first");
        assert!(
            b_fs.load(Ordering::Relaxed) && b_sd.load(Ordering::Relaxed),
            "a's shutdown panic skipped device b: failsafe_ran={} shutdown_ran={}",
            b_fs.load(Ordering::Relaxed),
            b_sd.load(Ordering::Relaxed)
        );
        let payload = joined.expect_err("the original scan-loop panic is re-raised");
        assert_eq!(
            panic_message(payload.as_ref()),
            "injected scan-loop panic",
            "the thread must die of the scan loop's panic, not a shutdown's"
        );
    }

    /// The path the first two do not cover: nothing is wrong with the scan
    /// loop, the operator just asks it to stop, and an adapter's failsafe AND
    /// shutdown both panic. Unisolated, that unwound the scan thread out of an
    /// otherwise clean stop; isolated, the later device is still handled and
    /// the thread exits CLEANLY, with no fault recorded.
    #[tokio::test]
    async fn a_requested_stop_survives_devices_that_panic_while_stopping() {
        let (mut a, a_fs, a_sd) = panic_device("a", &Arc::new(AtomicBool::new(false)), true);
        a.shutdown_panics = true;
        let (b, b_fs, b_sd) = panic_device("b", &Arc::new(AtomicBool::new(false)), false);
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 5)],
            DeviceSource::Prebuilt(vec![Box::new(a), Box::new(b)]),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(handle.fault(), None, "precondition: the loop is healthy");

        handle.stop();
        join_scan_thread(&handle)
            .await
            .expect("a clean stop must end in a clean thread exit");

        for (what, flag) in [
            ("a failsafe attempted", &a_fs),
            ("a shutdown attempted", &a_sd),
            ("b failsafe", &b_fs),
            ("b shutdown", &b_sd),
        ] {
            assert!(flag.load(Ordering::Relaxed), "{what}");
        }
        assert_eq!(
            handle.fault(),
            None,
            "a stop the operator asked for is not a fault"
        );
    }

    /// A device that fails its initial connect must come back through the
    /// background reconnect worker: /discover flips to connected, health
    /// flips true, and — the part an operator actually cares about — the
    /// mapping that was parked at startup binds, so the device's register
    /// value flows into the PLC variable mid-run without a restart.
    #[tokio::test]
    async fn background_reconnect_adopts_failed_device_and_binds_mappings() {
        use project::{
            ModbusChannel, ModbusChannelKind, ModbusConfig, ModbusDataType, ModbusTcpParams,
            ModbusTransport, ModbusWordOrder,
        };

        // Reserve a port, then close the listener → initial connect refused.
        let reserved = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve port");
        let addr = reserved.local_addr().expect("local addr");
        drop(reserved);

        let spec = DeviceSpec {
            name: "pm".into(),
            config: ProtocolConfig::Modbus(ModbusConfig {
                transport: ModbusTransport::Tcp(ModbusTcpParams {
                    host: addr.ip().to_string(),
                    port: addr.port(),
                }),
                slave_id: 1,
                poll_interval_ms: 20,
                timeout_ms: Some(200),
                reconnect_backoff_ms: None,
                inter_frame_delay_ms: None,
                max_span_gap: None,
                unhealthy_after_failures: None,
                output_refresh_ms: None,
                channels: vec![ModbusChannel {
                    name: "hr0".into(),
                    kind: ModbusChannelKind::HoldingRegister,
                    address: 0,
                    data_type: ModbusDataType::U16,
                    word_order: ModbusWordOrder::HiLo,
                    access: Default::default(),
                    scale: None,
                    bit: None,
                    deadband: None,
                    failsafe: None,
                }],
            }),
        };
        let mapping = Mapping {
            application: "main".into(),
            variable: "x".into(),
            direction: Direction::Input,
            device: "pm".into(),
            channel: "hr0".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        };
        // `y := x` so the input mapping's value is observable unmodified.
        let container = crate::compile(
            "PROGRAM main\n\
                VAR x : INT; y : INT; END_VAR\n\
                y := x;\n\
            END_PROGRAM",
        )
        .expect("program compiles");

        let handle = spawn_units_inner(
            vec![single_unit(container, 10)],
            DeviceSource::Specs(vec![spec]),
            vec![mapping],
            None,
            WriteGovernance::default(),
        );

        // Startup outcome: configured but down, and visibly so.
        let deadline = Instant::now() + Duration::from_secs(5);
        while handle.device_reports().is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let reports = handle.device_reports();
        assert_eq!(reports.len(), 1);
        assert!(!reports[0].connected, "no endpoint yet — connect must fail");
        assert!(
            !handle.device_health()[0].healthy,
            "failed connect must surface as unhealthy"
        );
        let mut rx = handle.subscribe();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
        let quality = snap
            .vars
            .iter()
            .find(|v| v.name == "x")
            .unwrap()
            .input
            .as_ref()
            .unwrap();
        assert!(quality.stale, "a never-connected input is not a fresh zero");
        assert_eq!(quality.device, "pm");
        assert_eq!(quality.channel, "hr0");
        assert!(snap
            .vars
            .iter()
            .find(|v| v.name == "y")
            .unwrap()
            .input
            .is_none());

        // Bring a real slave up on the reserved port with hr[0] = 42.
        let slave = iomap_modbus::DemoSlave::new();
        slave.holding_registers().lock().expect("hr")[0] = 42;
        let server = tokio::spawn(iomap_modbus::run_demo_slave(addr, slave));

        // Worker backoff is 1 s, 2 s, 4 s… — well within this budget.
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if handle.device_reports()[0].connected && handle.device_health()[0].healthy {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            handle.device_reports()[0].connected,
            "background reconnect must flip the /discover report"
        );
        assert!(
            handle.device_health()[0].healthy,
            "adopted device must go healthy"
        );

        // The parked mapping must now be live: register 42 → x → y.
        let mut rx = handle.subscribe();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = false;
        while Instant::now() < deadline && !seen {
            let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
            seen = var_value(&snap, "x") == "42"
                && snap
                    .vars
                    .iter()
                    .find(|v| v.name == "x")
                    .unwrap()
                    .input
                    .as_ref()
                    .is_some_and(|q| !q.stale);
        }
        assert!(
            seen,
            "register value must flow through the late-bound mapping"
        );

        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
        server.abort();
    }

    struct UploadDevice(Arc<tokio::sync::Notify>);
    #[async_trait::async_trait]
    impl iocore::sdo::SdoUpload for UploadDevice {
        async fn upload(
            &self,
            address: iocore::sdo::SdoAddress,
        ) -> Result<iocore::sdo::SdoValue, iocore::sdo::SdoError> {
            self.0.notify_one();
            tokio::time::sleep(Duration::from_millis(500)).await;
            Ok(iocore::sdo::SdoValue {
                address,
                bytes: vec![42],
                unsigned: 42,
                signed: 42,
                vendor_id: 1,
                product_id: 2,
                revision: 3,
                serial: 4,
                sampled_at_unix_ms: 1,
            })
        }
    }
    #[async_trait::async_trait]
    impl IoDevice for UploadDevice {
        fn name(&self) -> &str {
            "bus"
        }
        fn sdo_upload_handle(&self) -> Option<Arc<dyn iocore::sdo::SdoUpload>> {
            Some(Arc::new(Self(self.0.clone())))
        }
        async fn read_channel(&mut self, _: &str) -> Result<ChannelValue, IoError> {
            Ok(ChannelValue::U16(0))
        }
        async fn write_channel(&mut self, _: &str, _: ChannelValue) -> Result<(), IoError> {
            panic!("diagnostic must not write a channel")
        }
    }
    #[tokio::test]
    async fn sdo_upload_does_not_pause_scan_or_write_outputs() {
        let started = Arc::new(tokio::sync::Notify::new());
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 5)],
            DeviceSource::Prebuilt(vec![Box::new(UploadDevice(started.clone()))]),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        let mut snapshots = handle.subscribe();
        let caller = handle.clone();
        let address = iocore::sdo::SdoAddress {
            slave: 1,
            index: 0x2008,
            subindex: 1,
        };
        let upload = tokio::spawn(async move { caller.sdo_upload("bus", address).await });
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        let before = snapshots.recv().await.unwrap();
        let after = tokio::time::timeout(Duration::from_millis(300), snapshots.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            !upload.is_finished(),
            "snapshot must advance while upload is pending"
        );
        let result = upload.await.unwrap().unwrap();
        assert_eq!(result.bytes, vec![42]);
        assert!(after.scan_count > before.scan_count);
        assert!(matches!(
            handle.sdo_upload("missing", address).await,
            Err(iocore::sdo::SdoError::NotFound(_))
        ));
        handle.shutdown().await;
    }

    /// The handle must mirror a device's live transport health: `true`
    /// while the adapter reports healthy, `false` within a scan round of
    /// the adapter flipping (cable pulled / poll loop failing), and back —
    /// this is the surface /health and /status serve to operators, whose
    /// only other signal is "variable values stopped changing".
    #[tokio::test]
    async fn device_health_mirrors_adapter_flag() {
        let (dev, healthy) = MockDevice::named("bus0");
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 5)],
            DeviceSource::Prebuilt(vec![Box::new(dev)]),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );

        // Wait for the connect pass to seed the health list.
        let deadline = Instant::now() + Duration::from_secs(2);
        while handle.device_health().is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let seeded = handle.device_health();
        assert_eq!(seeded.len(), 1, "one configured device");
        assert_eq!(seeded[0].name, "bus0");
        assert!(seeded[0].healthy, "healthy adapter seeds healthy");

        // Flip the adapter's flag; the scan loop refreshes each round.
        healthy.store(false, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(2);
        while handle.device_health()[0].healthy && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            !handle.device_health()[0].healthy,
            "unhealthy adapter must surface through the handle"
        );

        // And recovery propagates too.
        healthy.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !handle.device_health()[0].healthy && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(handle.device_health()[0].healthy, "recovery must surface");

        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    #[tokio::test]
    async fn input_quality_latches_loss_until_a_post_recovery_input_read() {
        let (dev, healthy) = MockDevice::named("bus0");
        let container = crate::compile(
            "PROGRAM main VAR x: INT; local: INT; END_VAR local := local + 1; END_PROGRAM",
        )
        .unwrap();
        let handle = spawn_units_inner(
            vec![single_unit(container, 5)],
            DeviceSource::Prebuilt(vec![Box::new(dev)]),
            vec![Mapping {
                application: "main".into(),
                variable: "x".into(),
                direction: Direction::Input,
                device: "bus0".into(),
                channel: "input".into(),
                unit: None,
                min: None,
                max: None,
                description: None,
            }],
            None,
            WriteGovernance::default(),
        );
        let mut rx = handle.subscribe();
        let quality = |s: &VarSnapshot| {
            s.vars
                .iter()
                .find(|v| v.name == "x")
                .unwrap()
                .input
                .as_ref()
                .unwrap()
                .clone()
        };
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
        assert!(!quality(&snap).stale);
        assert!(snap
            .vars
            .iter()
            .find(|v| v.name == "local")
            .unwrap()
            .input
            .is_none());
        handle.pause();
        healthy.store(false, Ordering::Relaxed);
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
        assert!(quality(&snap).stale);
        assert!(!snap.device_health.as_ref().unwrap()[0].healthy);
        healthy.store(true, Ordering::Relaxed);
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
        assert!(snap.device_health.as_ref().unwrap()[0].healthy);
        assert!(
            quality(&snap).stale,
            "link recovery alone does not refresh a paused input"
        );
        handle.resume();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
        assert!(
            !quality(&snap).stale,
            "successful input read restores freshness"
        );
        handle.shutdown().await;
    }

    /// Simulate a panicking thread touching the handle's mode state.
    /// `AtomicMode` is lock-free so a panicking caller can never poison it.
    fn poison_mode(handle: &ProgramHandle) {
        let mode = handle.mode.clone();
        let poisoner = std::thread::spawn(move || {
            let _ = mode.load();
            panic!("test: panic while reading atomic mode");
        });
        assert!(poisoner.join().is_err());
    }

    /// Scans completed in `window`, read off the snapshot counter.
    async fn scans_in(handle: &ProgramHandle, window: Duration) -> u64 {
        let mut rx = handle.subscribe();
        let first = last_snapshot_within(&mut rx, Duration::from_millis(150)).await;
        let last = last_snapshot_within(&mut rx, window).await;
        last.scan_count - first.scan_count
    }

    /// The failure direction of the mode lock. A poisoned lock used to read
    /// as `Running` and silently swallow `pause`, so a program an operator had
    /// stopped kept scanning (and writing) while the API still answered
    /// success.
    #[tokio::test]
    async fn a_poisoned_mode_lock_still_pauses_and_reports_the_truth() {
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 5)],
            DeviceSource::Prebuilt(vec![]),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        // Negative control: the fixture scans at all.
        assert!(scans_in(&handle, Duration::from_millis(200)).await > 5);

        poison_mode(&handle);
        assert_eq!(handle.mode(), RuntimeMode::Running, "last value survives");

        handle.pause();
        assert_eq!(handle.mode(), RuntimeMode::Paused);
        tokio::time::sleep(Duration::from_millis(100)).await; // a round may be mid-flight
        assert_eq!(
            scans_in(&handle, Duration::from_millis(250)).await,
            0,
            "a pause that was acknowledged must stop the scan loop"
        );

        handle.step(3);
        assert_eq!(handle.mode(), RuntimeMode::Step { remaining: 3 });
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            handle.mode(),
            RuntimeMode::Paused,
            "the scan loop still finishes a step on a poisoned lock"
        );

        handle.resume();
        assert_eq!(handle.mode(), RuntimeMode::Running);
        assert!(scans_in(&handle, Duration::from_millis(200)).await > 5);
        handle.shutdown().await;
    }

    /// A `pause` that arrives while a stepped tick is running must outlive that
    /// tick's bookkeeping. The old code decremented from the mode it had read
    /// at the top of the tick and so rewrote `Paused` as `Step`.
    #[test]
    fn finishing_a_step_tick_decides_from_the_mode_as_it_is_now() {
        let at = AtomicMode::new;

        let m = at(RuntimeMode::Step { remaining: 3 });
        finish_step_tick(&m);
        assert_eq!(m.load(), RuntimeMode::Step { remaining: 2 });
        finish_step_tick(&m);
        finish_step_tick(&m);
        assert_eq!(m.load(), RuntimeMode::Paused, "last step pauses");

        let m = at(RuntimeMode::Paused);
        finish_step_tick(&m); // pause() landed during the tick
        assert_eq!(m.load(), RuntimeMode::Paused);

        let m = at(RuntimeMode::Running);
        finish_step_tick(&m); // resume() landed during the tick
        assert_eq!(m.load(), RuntimeMode::Running);
    }

    /// Overruns short of the watchdog threshold are invisible today: the log
    /// warns once per unit and then suppresses itself, and `watchdog_tripped`
    /// only covers the terminal case. A runtime quietly missing every fourth
    /// deadline looks identical on /status to one meeting all of them.
    ///
    /// These counters are what make "configured 2 ms, achieving something
    /// else" answerable without grepping a journal that has already rolled.
    #[tokio::test]
    async fn scan_overruns_are_counted_and_the_streak_clears() {
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 5)],
            DeviceSource::PrebuiltWithPausedTime(vec![]),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );

        // Negative control. Without it a fixture that overruns on its own
        // would make the assertions below pass for the wrong reason.
        wait_for_scan(&handle, |s| s.scan_count >= 40).await;
        assert_eq!(handle.scan_overruns(), 0, "an idle 5 ms unit must keep up");
        assert_eq!(handle.consecutive_scan_overruns(), 0);

        // Stay UNDER the trip threshold: this is the middle ground that had
        // no signal at all, not the latched end state.
        let injected = WATCHDOG_OVERRUN_THRESHOLD - 1;
        handle
            .inject_scan_stall(12, injected)
            .await
            .expect("inject reaches the loop");
        wait_for_scan(&handle, |_| {
            handle.scan_overruns() >= u64::from(injected) && handle.consecutive_scan_overruns() == 0
        })
        .await;
        assert_eq!(handle.scan_overruns(), u64::from(injected));
        assert!(
            !handle.watchdog_tripped(),
            "a recovered streak below the threshold must not trip"
        );

        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// The other door to "this write is not reaching the field": a device that
    /// never connected at all. Its mappings are parked rather than bound, so
    /// the live-device lookup finds nothing and — before this — the write came
    /// back a clean success. Partial bus connectivity is an ordinary
    /// operational state here (the runtime deliberately starts anyway), so
    /// this is not an exotic path.
    #[tokio::test]
    async fn a_write_to_a_device_that_never_connected_is_undelivered_too() {
        let container = crate::compile(
            "PROGRAM main\n\
                VAR tick : INT := 1; stop_cmd : INT; internal : INT; END_VAR\n\
                tick := tick + 1;\n\
            END_PROGRAM",
        )
        .expect("program compiles");

        let handle = spawn_units_inner(
            vec![single_unit(container, 5)],
            // No devices come up at all.
            DeviceSource::Prebuilt(vec![]),
            vec![project::Mapping {
                application: "main".into(),
                variable: "stop_cmd".into(),
                direction: project::Direction::Output,
                device: "absent_bus".into(),
                channel: "coil".into(),
                unit: None,
                min: None,
                max: None,
                description: None,
            }],
            None,
            WriteGovernance::default(),
        );

        let parked = handle.write_variable("stop_cmd", 1).await.unwrap();
        assert_eq!(parked.value, 1, "the write still applies to the VM");
        assert_eq!(
            parked.undelivered_device.as_deref(),
            Some("absent_bus"),
            "a device that never connected cannot carry the value either"
        );

        // Control: no Output mapping means nothing to deliver, and the parked
        // table must not start answering for unmapped variables.
        let internal = handle.write_variable("internal", 7).await.unwrap();
        assert_eq!(internal.undelivered_device, None);

        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// The empirical claim the whole write-freshness design rests on, which
    /// until now was only inferred from reading this file: on a project whose
    /// task is slower than the snapshot period, the snapshot stream KEEPS
    /// FLOWING while `scan_count` sits still between scans.
    ///
    /// That shape is why a fixed staleness window was the wrong question. A
    /// client watching only `scan_count` sees a counter that is frozen most of
    /// the time and concludes the data is stale, when in fact the newest value
    /// that exists is exactly the one it is holding. `scan_period_ms` is what
    /// lets it tell that apart from a genuinely dead feed.
    ///
    /// 600 ms rather than a realistic 5 s: the relationship under test is
    /// "task interval >> snapshot period", and 600 ms exercises it in a
    /// second and a half instead of half a minute.
    #[tokio::test]
    async fn a_slow_task_keeps_streaming_while_its_scan_count_sits_still() {
        const SLOW_MS: u64 = 600;
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), SLOW_MS)],
            DeviceSource::Prebuilt(vec![]),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        assert_eq!(
            handle.scan_period_ms(),
            SLOW_MS as u32,
            "the reported period is what a client sizes its window from"
        );

        let mut rx = handle.subscribe();
        let mut snaps: Vec<VarSnapshot> = Vec::new();
        let until = Instant::now() + Duration::from_millis(1_500);
        while Instant::now() < until {
            let left = until - Instant::now();
            match tokio::time::timeout(left, rx.recv()).await {
                Ok(Ok(s)) => snaps.push(s),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                _ => break,
            }
        }
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");

        // A liveness floor, not a cadence assertion: ~13 arrive on an idle
        // machine, and the ratio below is the structural claim. Loose enough
        // that a loaded host does not turn this into a false red.
        assert!(
            snaps.len() >= 5,
            "stream went quiet: only {} snapshots",
            snaps.len()
        );
        let advances = snaps
            .windows(2)
            .filter(|w| w[1].scan_count > w[0].scan_count)
            .count();
        let frozen = snaps
            .windows(2)
            .filter(|w| w[1].scan_count == w[0].scan_count && w[1].timestamp_us > w[0].timestamp_us)
            .count();

        // The point: far more frames carry a frozen counter than a fresh scan.
        assert!(
            frozen > advances,
            "a {SLOW_MS} ms task against a {SNAPSHOT_PERIOD:?} snapshot period must \
             deliver mostly frozen-counter frames; got {frozen} frozen vs {advances} advancing"
        );
        assert!(
            advances >= 1,
            "the scan must still advance sometimes, or the fixture proves nothing"
        );
        // And those frozen frames are LIVE data, not a stalled stream: their
        // timestamps moved. Anything judging freshness on the counter alone
        // cannot tell this apart from a dead feed.
        assert!(
            frozen >= 1,
            "expected frozen-counter frames with advancing timestamps"
        );
    }

    /// Snapshot variable names come from the compiler's debug map verbatim,
    /// and the alarm engine matches them with `==`. Anything validating an
    /// alarm definition statically against ST source therefore depends on the
    /// two spellings agreeing — including case. Pin it rather than assume it.
    #[tokio::test]
    async fn snapshot_names_match_the_declared_spelling() {
        let src = "PROGRAM main\n\
                VAR Level_SP : INT := 1; tick : INT := 1; END_VAR\n\
                tick := tick + 1;\n\
            END_PROGRAM";
        let declared: Vec<String> = crate::extract_variables(src)
            .into_iter()
            .map(|v| v.name)
            .collect();
        let handle = spawn_units_inner(
            vec![single_unit(crate::compile(src).expect("compiles"), 5)],
            DeviceSource::Prebuilt(vec![]),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        let mut rx = handle.subscribe();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(500)).await;
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");

        let in_snapshot: Vec<&str> = snap.vars.iter().map(|v| v.name.as_str()).collect();
        assert!(
            in_snapshot.contains(&"Level_SP"),
            "snapshot should carry the declared spelling; got {in_snapshot:?}"
        );
        assert!(
            declared.contains(&"Level_SP".to_string()),
            "static extraction should carry the declared spelling; got {declared:?}"
        );
    }

    /// `scan_count` is the MAX across units, so the fastest task is what
    /// makes it move — and that is the number a client needs to size a
    /// staleness window. Taking the max here (or the first unit's) would
    /// hand out a window several times too wide on a mixed-cadence project.
    #[tokio::test]
    async fn scan_period_reports_the_fastest_unit() {
        let handle = spawn_units_inner(
            vec![
                unit("slow", trivial_container(), 5_000, 1),
                unit("fast", trivial_container(), 20, 1),
            ],
            DeviceSource::Prebuilt(vec![]),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        assert_eq!(handle.scan_period_ms(), 20);
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");

        // Normalised exactly as UnitClock is: 0 means "unspecified", which
        // the scheduler runs at the default rather than as a busy loop.
        let handle = spawn_units_inner(
            vec![unit("default", trivial_container(), 0, 1)],
            DeviceSource::Prebuilt(vec![]),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        assert_eq!(handle.scan_period_ms(), DEFAULT_SCAN_INTERVAL_MS as u32);
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// A write must be judged against the device that carries THAT
    /// variable, not against the health of the device list as a whole.
    ///
    /// An operator's Stop is a variable write. Refusing it because some
    /// unrelated island dropped costs a control that would still have
    /// worked, and there is no coupling declaration anywhere in the schema
    /// that could honestly widen the blocked set — a device does not report
    /// what it is coupled to. So the scope is the mapping, and the answer is
    /// a report, not a refusal: the value lands in the VM and flushes if the
    /// link returns, which beats a Stop that was never commanded.
    #[tokio::test]
    async fn a_write_names_only_its_own_down_device() {
        let container = crate::compile(
            "PROGRAM main\n\
                VAR tick : INT := 1; stop_cmd : INT; internal : INT; END_VAR\n\
                tick := tick + 1;\n\
            END_PROGRAM",
        )
        .expect("program compiles");

        let (mapped, mapped_healthy) = MockDevice::named("bus_mapped");
        let (unrelated, unrelated_healthy) = MockDevice::named("bus_unrelated");
        let handle = spawn_units_inner(
            vec![single_unit(container, 5)],
            DeviceSource::Prebuilt(vec![Box::new(mapped), Box::new(unrelated)]),
            vec![project::Mapping {
                application: "main".into(),
                variable: "stop_cmd".into(),
                direction: project::Direction::Output,
                device: "bus_mapped".into(),
                channel: "coil".into(),
                unit: None,
                min: None,
                max: None,
                description: None,
            }],
            None,
            WriteGovernance::default(),
        );

        let health_of = |name: &str| {
            handle
                .device_health()
                .into_iter()
                .find(|d| d.name == name)
                .map(|d| d.healthy)
        };
        let settle = |name: &'static str, want: bool| async move {
            let deadline = Instant::now() + Duration::from_secs(2);
            while health_of(name) != Some(want) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(health_of(name), Some(want), "{name} health must settle");
        };

        settle("bus_mapped", true).await;
        let delivered = handle.write_variable("stop_cmd", 1).await.unwrap();
        assert_eq!(
            delivered.undelivered_device, None,
            "healthy link warns nobody"
        );

        mapped_healthy.store(false, Ordering::Relaxed);
        settle("bus_mapped", false).await;
        let undelivered = handle.write_variable("stop_cmd", 1).await.unwrap();
        assert_eq!(
            undelivered.value, 1,
            "an undelivered write is still applied"
        );
        assert_eq!(
            undelivered.undelivered_device.as_deref(),
            Some("bus_mapped"),
            "the operator must not read this as a plant that obeyed"
        );

        // The point of the whole change: someone else's dead bus is not a
        // reason to take this control away.
        mapped_healthy.store(true, Ordering::Relaxed);
        settle("bus_mapped", true).await;
        unrelated_healthy.store(false, Ordering::Relaxed);
        settle("bus_unrelated", false).await;
        let unaffected = handle.write_variable("stop_cmd", 1).await.unwrap();
        assert_eq!(
            unaffected.undelivered_device, None,
            "an unrelated island going down must not cost this control"
        );

        // No Output mapping means nothing to deliver — not a silent warning.
        let internal = handle.write_variable("internal", 7).await.unwrap();
        assert_eq!(internal.undelivered_device, None);

        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// F64 device channel → LREAL var → F64 device channel, verifying
    /// the 64-bit lane end to end. The probe value carries more
    /// precision than an f32 can hold, so any accidental trip through
    /// the 32-bit path fails the exact-equality assert.
    struct LrealLoopDevice {
        name: String,
        input_value: f64,
        written: Arc<std::sync::Mutex<Option<f64>>>,
    }

    #[async_trait::async_trait]
    impl IoDevice for LrealLoopDevice {
        fn name(&self) -> &str {
            &self.name
        }
        async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
            Ok(ChannelValue::F64(self.input_value))
        }
        async fn write_channel(
            &mut self,
            _channel: &str,
            value: ChannelValue,
        ) -> Result<(), IoError> {
            if let ChannelValue::F64(v) = value {
                *self.written.lock().unwrap() = Some(v);
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn lreal_mapping_round_trips_full_double_precision() {
        // Needs 64-bit mantissa: f32 would collapse the tail digits.
        let probe = 1234.5678901234567_f64;
        assert_ne!(
            probe as f32 as f64, probe,
            "probe must exceed f32 precision"
        );

        let container = crate::compile(
            "PROGRAM main\n\
                VAR lr_in : LREAL; lr_out : LREAL; END_VAR\n\
                lr_out := lr_in;\n\
            END_PROGRAM",
        )
        .expect("LREAL program compiles");

        let written = Arc::new(std::sync::Mutex::new(None));
        let dev = LrealLoopDevice {
            name: "mock".into(),
            input_value: probe,
            written: written.clone(),
        };
        let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
        let mappings = vec![
            project::Mapping {
                application: "main".into(),
                variable: "lr_in".into(),
                direction: project::Direction::Input,
                device: "mock".into(),
                channel: "ain".into(),
                unit: None,
                min: None,
                max: None,
                description: None,
            },
            project::Mapping {
                application: "main".into(),
                variable: "lr_out".into(),
                direction: project::Direction::Output,
                device: "mock".into(),
                channel: "aout".into(),
                unit: None,
                min: None,
                max: None,
                description: None,
            },
        ];

        let handle = spawn_units_inner(
            vec![single_unit(container, 10)],
            DeviceSource::Prebuilt(devices),
            mappings,
            None,
            WriteGovernance::default(),
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");

        let got = written.lock().unwrap().expect("output channel was written");
        assert_eq!(
            got, probe,
            "LREAL must cross device→VM→device without 32-bit truncation"
        );
    }

    /// Blows the scan deadline from inside the output phase, then counts
    /// every write that still arrives after the watchdog engaged failsafe.
    /// A latched watchdog must leave that count at zero — the zeros written
    /// by `enter_failsafe` have to survive until the program is restarted.
    struct StallingDevice {
        name: String,
        stall: Duration,
        failsafe_engaged: Arc<AtomicBool>,
        writes_after_failsafe: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl IoDevice for StallingDevice {
        fn name(&self) -> &str {
            &self.name
        }
        async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
            Ok(ChannelValue::I32(0))
        }
        async fn write_channel(
            &mut self,
            _channel: &str,
            _value: ChannelValue,
        ) -> Result<(), IoError> {
            // Stalling here is what makes the scan overrun its interval; it
            // also puts the counter on the exact path the guard protects.
            if !self.stall.is_zero() {
                tokio::time::sleep(self.stall).await;
            }
            if self.failsafe_engaged.load(Ordering::Relaxed) {
                self.writes_after_failsafe.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }
        async fn enter_failsafe(&mut self) -> Result<(), IoError> {
            self.failsafe_engaged.store(true, Ordering::Relaxed);
            Ok(())
        }
        async fn shutdown(&mut self) -> Result<(), IoError> {
            Ok(())
        }
        fn is_healthy(&self) -> bool {
            true
        }
    }

    #[tokio::test(start_paused = true)]
    async fn zero_stall_device_writes_complete_without_waiting_for_a_timer() {
        use futures_util::FutureExt;
        let mut device = StallingDevice {
            name: "mock".into(),
            stall: Duration::ZERO,
            failsafe_engaged: Arc::new(AtomicBool::new(false)),
            writes_after_failsafe: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        // Move off the timer wheel's millisecond boundary.
        tokio::time::advance(Duration::from_micros(500)).await;
        device
            .write_channel("aout", ChannelValue::I32(1))
            .now_or_never()
            .expect("zero delay must complete on the first poll, even with a delayed timer wake")
            .expect("write");
        device.stall = Duration::from_millis(12);
        assert!(device
            .write_channel("aout", ChannelValue::I32(2))
            .now_or_never()
            .is_none());
    }

    /// Regression gate: once the scan watchdog trips, the normal output
    /// phase must not write again until an explicit restart. This uses
    /// a local adapter and makes no statement about a physical bus.
    ///
    /// Before the latch existed this failed by design: `enter_failsafe`
    /// zeroed the output mirror exactly once, the trip flag only stopped
    /// failsafe from firing a *second* time, and the very next scan pushed
    /// freshly computed values straight back over the zeros. The comment
    /// promised "outputs stay safe until the program is restarted"; nothing
    /// in the executable path delivered it.
    #[tokio::test]
    async fn watchdog_trip_latches_outputs_off_until_restart() {
        let container = crate::compile(
            "PROGRAM main\n\
                VAR n : INT := 0; END_VAR\n\
                n := n + 1;\n\
            END_PROGRAM",
        )
        .expect("counter program compiles");

        let failsafe_engaged = Arc::new(AtomicBool::new(false));
        let writes_after_failsafe = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dev = StallingDevice {
            name: "mock".into(),
            // Comfortably over the 5 ms interval so every scan overruns and
            // the 5-in-a-row threshold is reached in well under the budget.
            stall: Duration::from_millis(12),
            failsafe_engaged: failsafe_engaged.clone(),
            writes_after_failsafe: writes_after_failsafe.clone(),
        };
        let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
        let mappings = vec![project::Mapping {
            application: "main".into(),
            variable: "n".into(),
            direction: project::Direction::Output,
            device: "mock".into(),
            channel: "aout".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        }];

        let handle = spawn_units_inner(
            vec![single_unit(container, 5)],
            DeviceSource::Prebuilt(devices),
            mappings,
            None,
            WriteGovernance::default(),
        );
        // ~5 stalled scans trip the watchdog; the rest of the window is the
        // part that matters — it is where a non-latching build writes again.
        tokio::time::sleep(Duration::from_millis(400)).await;
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");

        assert!(
            failsafe_engaged.load(Ordering::Relaxed),
            "watchdog must trip when every scan overruns its interval"
        );
        assert_eq!(
            writes_after_failsafe.load(Ordering::Relaxed),
            0,
            "no output may be written after the watchdog latched — the zeros \
             from enter_failsafe must hold until an explicit restart"
        );
    }

    /// A latched run must be distinguishable from a healthy one. After the
    /// trip the VM keeps computing and `scan_count` keeps advancing, so
    /// variable values alone never reveal that the bus is holding zeros —
    /// the flag on the handle is the only honest signal.
    #[tokio::test]
    async fn watchdog_latch_surfaces_on_the_handle() {
        let container = crate::compile(
            "PROGRAM main\n\
                VAR n : INT := 0; END_VAR\n\
                n := n + 1;\n\
            END_PROGRAM",
        )
        .expect("counter program compiles");

        let dev = StallingDevice {
            name: "mock".into(),
            stall: Duration::from_millis(12),
            failsafe_engaged: Arc::new(AtomicBool::new(false)),
            writes_after_failsafe: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
        let mappings = vec![project::Mapping {
            application: "main".into(),
            variable: "n".into(),
            direction: project::Direction::Output,
            device: "mock".into(),
            channel: "aout".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        }];

        let handle = spawn_units_inner(
            vec![single_unit(container, 5)],
            DeviceSource::Prebuilt(devices),
            mappings,
            None,
            WriteGovernance::default(),
        );
        assert!(
            !handle.watchdog_tripped(),
            "a fresh run must not report a tripped watchdog"
        );

        tokio::time::sleep(Duration::from_millis(300)).await;
        let tripped = handle.watchdog_tripped();
        let reason = handle.latch_reason();

        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");

        assert!(
            tripped,
            "the latch must be visible through the handle, or a UI cannot \
             tell a latched run from a healthy one"
        );
        let reason = reason.expect("a latched run says why");
        assert!(
            reason.starts_with("scan watchdog:") && reason.contains("overruns on main"),
            "{reason}"
        );
    }

    /// The caller has decided the run must not drive the plant any more (the
    /// runtime's alarm-supervision policy). It must land exactly like a
    /// watchdog trip — devices in failsafe, no further output writes — while
    /// the loop keeps scanning so the live state stays visible, the first
    /// reason stands, and nothing here ever un-latches it.
    #[tokio::test]
    async fn latch_outputs_off_on_request_failsafes_devices_and_stops_the_output_phase() {
        let container = crate::compile(
            "PROGRAM main\n\
                VAR n : INT := 0; END_VAR\n\
                n := n + 1;\n\
            END_PROGRAM",
        )
        .expect("counter program compiles");
        let failsafe_engaged = Arc::new(AtomicBool::new(false));
        let writes_after_failsafe = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dev = StallingDevice {
            name: "mock".into(),
            stall: Duration::ZERO,
            failsafe_engaged: failsafe_engaged.clone(),
            writes_after_failsafe: writes_after_failsafe.clone(),
        };
        let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
        let mappings = vec![project::Mapping {
            application: "main".into(),
            variable: "n".into(),
            direction: project::Direction::Output,
            device: "mock".into(),
            channel: "aout".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        }];
        let handle = spawn_units_inner(
            vec![single_unit(container, 5)],
            DeviceSource::Prebuilt(devices),
            mappings,
            None,
            WriteGovernance::default(),
        );
        let mut snapshots = handle.subscribe();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!handle.watchdog_tripped(), "a healthy run is not latched");
        assert_eq!(handle.latch_reason(), None);

        let first = handle
            .latch_outputs_off("alarm supervision lost for 30 s")
            .await
            .expect("the loop answers");
        assert!(first, "this call did the latching");
        assert!(
            failsafe_engaged.load(Ordering::Relaxed),
            "devices were failsafed"
        );
        assert!(handle.watchdog_tripped(), "the one latch flag answers");
        assert_eq!(
            handle.latch_reason().as_deref(),
            Some("alarm supervision lost for 30 s")
        );

        let second = handle
            .latch_outputs_off("something else")
            .await
            .expect("the loop answers");
        assert!(!second, "already latched");
        assert_eq!(
            handle.latch_reason().as_deref(),
            Some("alarm supervision lost for 30 s"),
            "the first reason stands"
        );

        // The loop keeps scanning, and nothing more reaches the bus.
        let before = snapshots.recv().await.map(|s| s.scan_count).unwrap_or(0);
        tokio::time::sleep(Duration::from_millis(150)).await;
        let mut after = before;
        while let Ok(s) = snapshots.try_recv() {
            after = after.max(s.scan_count);
        }
        assert!(
            after > before,
            "scans continue after the latch: {before} -> {after}"
        );
        assert_eq!(
            writes_after_failsafe.load(Ordering::Relaxed),
            0,
            "no output write may follow the failsafe"
        );

        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");
    }

    /// The injection primitive must trip the watchdog through the real
    /// overrun path — and must be the ONLY reason it trips. The device
    /// here never stalls; the first half of the test proves the run is
    /// healthy on its own (the falsifiability guard: remove the inject
    /// call and the second half fails), the second half proves the
    /// injected stall alone reaches the latch, with outputs held off.
    #[tokio::test]
    async fn scan_stall_injection_trips_watchdog_through_the_real_path() {
        let container = crate::compile(
            "PROGRAM main\n\
                VAR n : INT := 0; END_VAR\n\
                n := n + 1;\n\
            END_PROGRAM",
        )
        .expect("counter program compiles");

        let failsafe_engaged = Arc::new(AtomicBool::new(false));
        let writes_after_failsafe = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dev = StallingDevice {
            name: "mock".into(),
            // Zero stall: the device is innocent. Only the injection may
            // blow the budget.
            stall: Duration::ZERO,
            failsafe_engaged: failsafe_engaged.clone(),
            writes_after_failsafe: writes_after_failsafe.clone(),
        };
        let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
        let mappings = vec![project::Mapping {
            application: "main".into(),
            variable: "n".into(),
            direction: project::Direction::Output,
            device: "mock".into(),
            channel: "aout".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        }];

        let handle = spawn_units_inner(
            vec![single_unit(container, 5)],
            DeviceSource::PrebuiltWithPausedTime(devices),
            mappings,
            None,
            WriteGovernance::default(),
        );

        // Negative control: with no injection the run must stay healthy.
        wait_for_scan(&handle, |s| s.scan_count >= 40).await;
        assert_eq!(handle.scan_overruns(), 0);
        assert!(
            !handle.watchdog_tripped(),
            "a zero-stall device must not trip the watchdog by itself — \
             if this fires, the fixture is broken and the test proves nothing"
        );

        // Inject: 12 ms stalls against a 5 ms interval, six scans — one
        // more than WATCHDOG_OVERRUN_THRESHOLD.
        handle
            .inject_scan_stall(12, WATCHDOG_OVERRUN_THRESHOLD + 1)
            .await
            .expect("inject reaches the loop");
        let safe = wait_for_scan(&handle, |_| failsafe_engaged.load(Ordering::Relaxed)).await;
        assert!(handle.watchdog_tripped());
        assert_eq!(
            handle.latch_reason(),
            Some(format!(
                "scan watchdog: {WATCHDOG_OVERRUN_THRESHOLD} consecutive overruns on main"
            )),
        );
        wait_for_scan(&handle, |s| s.scan_count >= safe.scan_count + 10).await;
        assert_eq!(
            handle.scan_overruns(),
            u64::from(WATCHDOG_OVERRUN_THRESHOLD + 1)
        );
        assert_eq!(
            writes_after_failsafe.load(Ordering::Relaxed),
            0,
            "the injected trip must latch outputs off exactly like a real one"
        );
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");
    }

    /// R1 regression: the injection budget is counted in TICKS, not
    /// unit-scans. The watchdog counts consecutive overruns PER UNIT and
    /// one stall makes every unit due in that tick late — so budgeting
    /// per unit-scan drained `scans` N x faster than it produced late
    /// ticks, and on a two-unit project the documented default
    /// (THRESHOLD + 1) never reached the threshold. The primitive
    /// silently no-opped exactly where multi-task projects live.
    ///
    /// Falsifiability: revert the hoist (decrement inside the unit loop)
    /// and this test fails while the single-unit one above still passes —
    /// which is precisely how the defect hid.
    #[tokio::test]
    async fn scan_stall_injection_trips_a_multi_unit_project_on_the_default_budget() {
        let src = "PROGRAM main\n\
                VAR n : INT := 0; END_VAR\n\
                n := n + 1;\n\
            END_PROGRAM";
        let a = crate::compile(src).expect("counter program compiles");
        let b = crate::compile(src).expect("counter program compiles");

        let handle = spawn_units_inner(
            vec![unit("a", a, 8, 1), unit("b", b, 8, 1)],
            DeviceSource::PrebuiltWithPausedTime(Vec::new()),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );

        // Negative control: two idle units must not trip on their own,
        // or the rest of the test proves nothing.
        wait_for_scan(&handle, |s| s.scan_count >= 40).await;
        assert_eq!(handle.scan_overruns(), 0);
        assert!(
            !handle.watchdog_tripped(),
            "two idle 8ms units must not trip the watchdog by themselves"
        );

        // Exactly the documented default — what the server fills in when
        // a scenario omits `scans`.
        handle
            .inject_scan_stall(12, WATCHDOG_OVERRUN_THRESHOLD + 1)
            .await
            .expect("inject reaches the loop");
        let expected = 2 * u64::from(WATCHDOG_OVERRUN_THRESHOLD + 1);
        wait_for_scan(&handle, |_| handle.scan_overruns() >= expected).await;
        assert_eq!(handle.scan_overruns(), expected);
        let tripped = handle.watchdog_tripped();
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");
        assert!(
            tripped,
            "the default budget (THRESHOLD + 1) must trip the watchdog on a \
             two-unit project too — if this fails the budget is being spent \
             per unit-scan again"
        );
    }

    /// A 2 ms free-running task should average about 500 Hz on Linux.
    /// Individual deadlines can be missed on a shared host.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn free_running_2ms_scan_holds_cadence_with_native_monotonic_sleep() {
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 2)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );

        let mut rx = handle.subscribe();
        let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("first snapshot in time")
            .expect("scan loop started");
        let last = last_snapshot_within(&mut rx, Duration::from_millis(600)).await;
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");

        let scans = last.scan_count - first.scan_count;
        let elapsed_us = last.timestamp_us - first.timestamp_us;
        let hz = scans as f64 * 1_000_000.0 / elapsed_us as f64;
        assert!(
            (450.0..=550.0).contains(&hz),
            "2 ms scans averaged {hz:.1} Hz"
        );
        assert!(!handle.watchdog_tripped(), "{:?}", handle.latch_reason());
    }

    /// R3 regression: an injected stall must not outlive a stop request.
    /// The stall used to be one uninterruptible sleep, so `shutdown`
    /// waited out the whole thing; with the ceiling at 1 s that is a 1 s
    /// hang on every scenario teardown, and before the ceiling existed it
    /// was unbounded.
    #[tokio::test]
    async fn shutdown_is_not_blocked_by_an_injected_stall() {
        let container = crate::compile(
            "PROGRAM main\n\
                VAR n : INT := 0; END_VAR\n\
                n := n + 1;\n\
            END_PROGRAM",
        )
        .expect("counter program compiles");

        let handle = spawn_units_inner(
            vec![single_unit(container, 5)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );

        // Ask for the maximum the clamp allows, many times over.
        handle
            .inject_scan_stall(MAX_INJECT_STALL_MS, 50)
            .await
            .expect("inject reaches the loop");
        tokio::time::sleep(Duration::from_millis(60)).await;

        let t0 = Instant::now();
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");
        let took = t0.elapsed();
        assert!(
            took < Duration::from_millis(MAX_INJECT_STALL_MS),
            "shutdown took {took:?} — a pending stall must be abandoned on \
             stop, not slept out"
        );
    }

    #[tokio::test]
    async fn shutdown_is_idempotent() {
        let (dev, _healthy) = MockDevice::named("mock");
        let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 10)],
            DeviceSource::Prebuilt(devices),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );

        handle.shutdown().await;
        // Second call has no thread left to join; must return immediately.
        tokio::time::timeout(Duration::from_secs(1), handle.shutdown())
            .await
            .expect("second shutdown returns immediately");
    }

    /// Two units at different intervals: the 10 ms unit must rack up
    /// notably more scans than the 50 ms unit over the same window.
    /// Per-unit scan counts are observed via each program's own
    /// increment-per-scan counter variable (distinct names → bare names
    /// in the merged snapshot).
    #[tokio::test]
    async fn two_units_scan_at_their_own_intervals() {
        let fast = crate::compile(
            "PROGRAM pfast\n\
                VAR fast_count : DINT; END_VAR\n\
                fast_count := fast_count + 1;\n\
            END_PROGRAM",
        )
        .expect("fast program compiles");
        let slow = crate::compile(
            "PROGRAM pslow\n\
                VAR slow_count : DINT; END_VAR\n\
                slow_count := slow_count + 1;\n\
            END_PROGRAM",
        )
        .expect("slow program compiles");

        let handle = spawn_units_inner(
            vec![
                unit("fast_inst", fast, 10, 1),
                unit("slow_inst", slow, 50, 2),
            ],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        let mut rx = handle.subscribe();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(250)).await;
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");

        let fast_scans: i64 = var_value(&snap, "fast_count")
            .parse()
            .expect("fast_count is numeric");
        let slow_scans: i64 = var_value(&snap, "slow_count")
            .parse()
            .expect("slow_count is numeric");
        assert!(slow_scans >= 1, "slow unit must run at all: {slow_scans}");
        // Nominal ratio is 5 (10 ms vs 50 ms); CI scheduling jitter
        // eats some of it, but anything ≤ 2 means per-unit cadence is
        // broken (both units sharing one clock would give ratio 1).
        assert!(
            fast_scans > 2 * slow_scans,
            "fast unit must scan >2x more often: fast={fast_scans} slow={slow_scans}"
        );
    }

    /// Constant-value input device: every `read_channel` yields the same
    /// i32 so routing tests can tell which unit's variable was fed.
    struct ConstInputDevice {
        name: String,
        value: i32,
    }

    #[async_trait::async_trait]
    impl IoDevice for ConstInputDevice {
        fn name(&self) -> &str {
            &self.name
        }
        async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
            Ok(ChannelValue::I32(self.value))
        }
        async fn write_channel(
            &mut self,
            _channel: &str,
            _value: ChannelValue,
        ) -> Result<(), IoError> {
            Ok(())
        }
    }

    /// `Mapping.application` routes a device channel to ONE unit: both
    /// units declare a variable `x`, the mapping names instance "a", so
    /// only a's x sees the bus value while b's stays at its initial 0.
    /// The colliding name is read back instance-prefixed from the
    /// merged snapshot.
    #[tokio::test]
    async fn mapping_routes_to_the_named_instance_only() {
        let prog = |name: &str| {
            crate::compile(&format!(
                "PROGRAM {name}\n\
                    VAR x : INT; mirror : INT; END_VAR\n\
                    mirror := x;\n\
                END_PROGRAM"
            ))
            .expect("program compiles")
        };

        let dev = ConstInputDevice {
            name: "mock".into(),
            value: 42,
        };
        let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
        let mappings = vec![project::Mapping {
            application: "a".into(),
            variable: "x".into(),
            direction: project::Direction::Input,
            device: "mock".into(),
            channel: "ain".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        }];

        let handle = spawn_units_inner(
            vec![unit("a", prog("pa"), 10, 1), unit("b", prog("pb"), 10, 1)],
            DeviceSource::Prebuilt(devices),
            mappings,
            None,
            WriteGovernance::default(),
        );
        let mut rx = handle.subscribe();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(150)).await;
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");

        assert_eq!(
            var_value(&snap, "a.x"),
            "42",
            "instance a's x must receive the device input"
        );
        assert_eq!(
            var_value(&snap, "b.x"),
            "0",
            "instance b's x must NOT receive the device input"
        );
        // The program logic of the routed unit also saw the value.
        assert_eq!(var_value(&snap, "a.mirror"), "42");
        assert_eq!(var_value(&snap, "b.mirror"), "0");
    }

    /// A device that parks a two's-complement bit pattern in the unsigned
    /// `U16` lane — what the EtherCAT and OPC UA adapters used to do for
    /// signed 8/16-bit fields.
    ///
    /// This test is the *consequence* half of that bug, and it is why the
    /// adapter-level fix matters: the bridge's input phase converts with
    /// `to_vm_bits(false)` -> `to_i32()`, which widens `U16` without sign
    /// extension. A 16-bit variable hides the error, because the VM
    /// truncates the slot back to 16 bits on read; anything wider does
    /// not. Adapters must decode signed fields to `ChannelValue::I32`
    /// (see the type-level note on `ChannelValue`).
    struct RawU16Device {
        name: String,
        raw: u16,
    }

    #[async_trait::async_trait]
    impl IoDevice for RawU16Device {
        fn name(&self) -> &str {
            &self.name
        }
        async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
            Ok(ChannelValue::U16(self.raw))
        }
        async fn write_channel(
            &mut self,
            _channel: &str,
            _value: ChannelValue,
        ) -> Result<(), IoError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn unsigned_lane_widens_without_a_sign() {
        let prog = crate::compile(
            "PROGRAM p\n\
                VAR narrow : INT; wide : DINT; n_mirror : INT; w_mirror : DINT; END_VAR\n\
                n_mirror := narrow;\n\
                w_mirror := wide;\n\
            END_PROGRAM",
        )
        .expect("compiles");

        // 0xFFFE is what the EtherCAT lane produces for an I16 reading -2.
        let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(RawU16Device {
            name: "ec".into(),
            raw: 0xFFFEu16,
        })];
        let m = |var: &str| project::Mapping {
            application: "p".into(),
            variable: var.into(),
            direction: project::Direction::Input,
            device: "ec".into(),
            channel: "sig".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        };
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(devices),
            vec![m("narrow"), m("wide")],
            None,
            WriteGovernance::default(),
        );
        let mut rx = handle.subscribe();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(250)).await;
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");

        // The 16-bit variable is right either way — the VM truncates the
        // slot, so the bug is invisible here. This is documented rather
        // than asserted-as-correct: it is the reason the defect survived.
        assert_eq!(var_value(&snap, "narrow"), "-2");
        assert_eq!(var_value(&snap, "n_mirror"), "-2");
        // The wide variable is where an unsigned widening shows: a `U16`
        // lane carrying 0xFFFE reads 65534 here instead of -2.
        assert_eq!(
            var_value(&snap, "wide"),
            "65534",
            "U16 is the UNSIGNED lane — widening it must not invent a sign"
        );
        assert_eq!(var_value(&snap, "w_mirror"), "65534");
    }

    /// The same value decoded the correct way round: on the `I32` lane
    /// every variable width agrees.
    ///
    /// This pins the assumption the adapter-side fix rests on — it is not
    /// itself red without that fix, because it feeds the bridge `I32`
    /// directly. The red half lives in the adapters
    /// (`bits::tests::i16_negative_roundtrip`,
    /// `iomap-opcua … negative_int16_tag_stays_negative`).
    #[tokio::test]
    async fn signed_channel_reaches_a_wide_variable_intact() {
        let prog = crate::compile(
            "PROGRAM p\n\
                VAR narrow : INT; wide : DINT; scaled : REAL; END_VAR\n\
            END_PROGRAM",
        )
        .expect("compiles");

        let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(ConstInputDevice {
            name: "ec".into(),
            value: -2,
        })];
        let m = |var: &str| project::Mapping {
            application: "p".into(),
            variable: var.into(),
            direction: project::Direction::Input,
            device: "ec".into(),
            channel: "sig".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        };
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(devices),
            vec![m("narrow"), m("wide"), m("scaled")],
            None,
            WriteGovernance::default(),
        );
        let mut rx = handle.subscribe();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(250)).await;
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");

        assert_eq!(var_value(&snap, "narrow"), "-2");
        assert_eq!(
            var_value(&snap, "wide"),
            "-2",
            "the width must not change the value"
        );
        assert_eq!(var_value(&snap, "scaled"), "-2", "REAL target too");
    }

    /// A STRING var initialised to a literal must surface as the quoted
    /// IEC value in the snapshot. Exercises the data-region read path
    /// (`[max_len][cur_len][char_width][bytes…]` at the layout-table offset)
    /// end to end through the per-unit VariableRenderer and VM data region.
    #[tokio::test]
    async fn snapshot_renders_string_var_as_quoted_iec_literal() {
        let prog = crate::compile(
            "PROGRAM string_smoke\n\
                VAR operating_mode : STRING := 'STARTUP'; END_VAR\n\
            END_PROGRAM",
        )
        .expect("string program compiles");

        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        let mut rx = handle.subscribe();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(250)).await;
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown joins");

        assert_eq!(var_value(&snap, "operating_mode"), "'STARTUP'");
    }

    // ---- Write governance (project.toml [governance]) ----

    fn governance(mode: WriteMode, rules: Vec<project::WriteRule>) -> WriteGovernance {
        WriteGovernance {
            write_mode: mode,
            rules,
        }
    }

    /// Allowlist mode rejects a write to any variable no rule names —
    /// the write never reaches the VM, and the caller gets an explicit
    /// GovernanceDenied, not a silent skip.
    #[tokio::test]
    async fn governance_allowlist_denies_unlisted_write() {
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![project::WriteRule {
                    variable: "somebody_else".into(),
                    min: None,
                    max: None,
                }],
            ),
        );
        let err = handle
            .write_variable("x", 5)
            .await
            .expect_err("unlisted variable must be denied");
        // The payload names the variable AND the reason, so the HTTP
        // layers' "write to '{payload}' rejected" wrap stays specific.
        assert!(
            matches!(&err, RuntimeWriteError::GovernanceDenied(n)
                if n.starts_with("x ") && n.contains("no rule allows it")),
            "unexpected error: {err:?}"
        );
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// A listed variable writes freely inside its rule's range; outside
    /// it the value is clamped to the bound and the ack echoes the
    /// clamped value (REAL travels as IEEE-754 bits in the i32 slot).
    #[tokio::test]
    async fn governance_clamps_real_write_to_rule_range() {
        let prog = crate::compile(
            "PROGRAM main\n\
                VAR sp : REAL := 0.0; END_VAR\n\
                sp := sp + 0.0;\n\
            END_PROGRAM",
        )
        .expect("real program compiles");
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![project::WriteRule {
                    variable: "sp".into(),
                    min: Some(0.0),
                    max: Some(100.0),
                }],
            ),
        );
        let bits = |f: f32| f.to_bits() as i32;
        // Inside the range: written as asked.
        let v = handle.write_variable("sp", bits(42.5)).await.unwrap().value;
        assert_eq!(v, bits(42.5));
        // Above max: clamped to 100, and the ack says so.
        let v = handle
            .write_variable("sp", bits(150.0))
            .await
            .unwrap()
            .value;
        assert_eq!(v, bits(100.0));
        // Below min: clamped to 0.
        let v = handle.write_variable("sp", bits(-3.0)).await.unwrap().value;
        assert_eq!(v, bits(0.0));
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// Integer variables clamp through the integer lane.
    #[tokio::test]
    async fn governance_clamps_int_write() {
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![project::WriteRule {
                    variable: "main.x".into(), // qualified rule key also matches
                    min: Some(0.0),
                    max: Some(10.0),
                }],
            ),
        );
        let v = handle.write_variable("x", 99).await.unwrap().value;
        assert_eq!(v, 10);
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// Force is the debug override: it bypasses governance entirely
    /// (ADR-0002) — the allowlist doesn't gate it (forcing an unlisted
    /// variable succeeds) and a rule's min/max don't clamp it: forcing
    /// a value OUTSIDE the rule's range pins that value unclamped,
    /// while a plain write of the same value is clamped to the bound.
    #[tokio::test]
    async fn governance_does_not_constrain_force() {
        // `y := x` never writes x, so the forced value is observable
        // in snapshots instead of being overwritten each scan.
        let prog = crate::compile(
            "PROGRAM main\n\
                VAR x : INT; y : INT; END_VAR\n\
                y := x;\n\
            END_PROGRAM",
        )
        .expect("program compiles");
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![project::WriteRule {
                    variable: "x".into(),
                    min: Some(0.0),
                    max: Some(10.0),
                }],
            ),
        );
        // Baseline: a plain write of 77 IS clamped to the rule's max.
        assert_eq!(handle.write_variable("x", 77).await.unwrap().value, 10);
        // Unlisted variable: write denied, force allowed.
        handle
            .write_variable("y", 5)
            .await
            .expect_err("y has no rule — plain write must be denied");
        assert_eq!(handle.force_variable("y", 5).await.unwrap(), 5);
        handle.unforce_variable("y").await.unwrap();
        // Force of the same out-of-range value: unclamped…
        let v = handle.force_variable("x", 77).await.unwrap();
        assert_eq!(v, 77, "force must bypass the rule's min/max");
        // …and actually pinned at 77 in the VM, not just echoed.
        let mut rx = handle.subscribe();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
        let bits = snap
            .vars
            .iter()
            .find(|v| v.name == "x")
            .expect("x in snapshot")
            .bits;
        assert_eq!(
            bits as u32 as i32, 77,
            "forced value must survive scans unclamped"
        );
        handle.unforce_variable("x").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// A degenerate rule (min > max, or a NaN bound — TOML 1.0 accepts
    /// `nan`) that slipped past load validation must DENY the write,
    /// never panic the scan thread (`f64::clamp` panics on exactly
    /// these bounds, and a scan-thread panic kills the whole run). The
    /// loop stays ALIVE: a well-ruled write on the same run still lands.
    #[tokio::test]
    async fn governance_degenerate_rule_denies_write_and_scan_loop_survives() {
        let prog = crate::compile(
            "PROGRAM main\n\
                VAR a : INT; b : INT; c : INT; END_VAR\n\
                c := c;\n\
            END_PROGRAM",
        )
        .expect("program compiles");
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![
                    project::WriteRule {
                        variable: "a".into(),
                        min: Some(5.0), // swapped-bounds typo
                        max: Some(1.0),
                    },
                    project::WriteRule {
                        variable: "b".into(),
                        min: Some(f64::NAN),
                        max: Some(10.0),
                    },
                    project::WriteRule {
                        variable: "c".into(),
                        min: None,
                        max: None,
                    },
                ],
            ),
        );
        let err = handle
            .write_variable("a", 3)
            .await
            .expect_err("swapped bounds must deny, not clamp or panic");
        assert!(
            matches!(&err, RuntimeWriteError::GovernanceDenied(n) if n.contains("valid range")),
            "unexpected error: {err:?}"
        );
        let err = handle
            .write_variable("b", 3)
            .await
            .expect_err("NaN bound must deny");
        assert!(
            matches!(&err, RuntimeWriteError::GovernanceDenied(_)),
            "unexpected error: {err:?}"
        );
        // Not Disconnected above, and this ack proves the drain still
        // runs: the denials left the scan loop alive.
        assert_eq!(handle.write_variable("c", 9).await.unwrap().value, 9);
        assert!(handle.fault().is_none(), "no fault may be recorded");
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// Writing NaN to a min/max-ruled REAL is DENIED: NaN is
    /// unorderable, so it cannot be clamped, and passing it through
    /// would void the envelope while the log claimed "clamped".
    #[tokio::test]
    async fn governance_denies_nan_write_to_ruled_real() {
        let prog = crate::compile(
            "PROGRAM main\n\
                VAR sp : REAL := 0.0; END_VAR\n\
                sp := sp + 0.0;\n\
            END_PROGRAM",
        )
        .expect("real program compiles");
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![project::WriteRule {
                    variable: "sp".into(),
                    min: Some(0.0),
                    max: Some(100.0),
                }],
            ),
        );
        let err = handle
            .write_variable("sp", f32::NAN.to_bits() as i32)
            .await
            .expect_err("NaN write must be denied, not 'clamped'");
        assert!(
            matches!(&err, RuntimeWriteError::GovernanceDenied(n) if n.contains("NaN")),
            "unexpected error: {err:?}"
        );
        // Envelope intact and loop alive: a finite write still works
        // and the VM value is that write, not NaN.
        let bits = |f: f32| f.to_bits() as i32;
        assert_eq!(
            handle.write_variable("sp", bits(42.5)).await.unwrap().value,
            bits(42.5)
        );
        let mut rx = handle.subscribe();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
        let sp = snap
            .vars
            .iter()
            .find(|v| v.name == "sp")
            .expect("sp in snapshot");
        assert_eq!(f32::from_bits(sp.bits as u32), 42.5);
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// Fractional bounds clamp in the INTEGER domain, so the applied
    /// value is always within [min, max] — `.round()` on the clamped
    /// f64 would otherwise step outside (10.6 → 11, 0.4 → 0).
    #[tokio::test]
    async fn governance_integer_clamp_never_exceeds_fractional_bounds() {
        let handle = spawn_units_inner(
            vec![single_unit(trivial_container(), 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![project::WriteRule {
                    variable: "x".into(),
                    min: Some(0.4),
                    max: Some(10.6),
                }],
            ),
        );
        // Above: floor(10.6) = 10, never 11.
        assert_eq!(handle.write_variable("x", 99).await.unwrap().value, 10);
        // Below: ceil(0.4) = 1, never 0.
        assert_eq!(handle.write_variable("x", -5).await.unwrap().value, 1);
        // Inside: untouched.
        assert_eq!(handle.write_variable("x", 5).await.unwrap().value, 5);
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// A rule range containing no integer (min 10.2 / max 10.8 on an
    /// INT lane) cannot produce an in-range value — the write is
    /// denied, not rounded to a value outside the declared bounds. The
    /// scan loop survives the denial.
    #[tokio::test]
    async fn governance_denies_int_write_when_rule_range_has_no_integer() {
        let prog = crate::compile(
            "PROGRAM main\n\
                VAR x : INT; y : INT; END_VAR\n\
                y := y;\n\
            END_PROGRAM",
        )
        .expect("program compiles");
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![
                    project::WriteRule {
                        variable: "x".into(),
                        min: Some(10.2),
                        max: Some(10.8),
                    },
                    project::WriteRule {
                        variable: "y".into(),
                        min: None,
                        max: None,
                    },
                ],
            ),
        );
        let err = handle
            .write_variable("x", 5)
            .await
            .expect_err("empty integer range must deny");
        assert!(
            matches!(&err, RuntimeWriteError::GovernanceDenied(n) if n.contains("integer")),
            "unexpected error: {err:?}"
        );
        // Loop alive after the denial.
        assert_eq!(handle.write_variable("y", 7).await.unwrap().value, 7);
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// f64 bounds convert to f32 INWARD: the f32 nearest to 0.1 is
    /// strictly ABOVE 0.1, so a max = 0.1 clamp target steps one ULP
    /// down (and a min = 0.1 target stays above) — the written f32
    /// never escapes the declared f64 range.
    #[tokio::test]
    async fn governance_real_clamp_stays_inside_f64_bounds() {
        let prog = crate::compile(
            "PROGRAM main\n\
                VAR hi_sp : REAL := 0.0; lo_sp : REAL := 0.0; END_VAR\n\
                hi_sp := hi_sp + 0.0;\n\
            END_PROGRAM",
        )
        .expect("real program compiles");
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![
                    project::WriteRule {
                        variable: "hi_sp".into(),
                        min: None,
                        max: Some(0.1),
                    },
                    project::WriteRule {
                        variable: "lo_sp".into(),
                        min: Some(0.1),
                        max: None,
                    },
                ],
            ),
        );
        let bits = |f: f32| f.to_bits() as i32;
        let v = handle
            .write_variable("hi_sp", bits(0.5))
            .await
            .unwrap()
            .value;
        let f = f32::from_bits(v as u32);
        assert!(
            (f as f64) <= 0.1,
            "applied value {f} escapes the declared max 0.1"
        );
        assert!((f as f64) > 0.09, "clamp target should stay near the bound");
        let v = handle
            .write_variable("lo_sp", bits(0.0))
            .await
            .unwrap()
            .value;
        let f = f32::from_bits(v as u32);
        assert!(
            (f as f64) >= 0.1,
            "applied value {f} escapes the declared min 0.1"
        );
        assert!((f as f64) < 0.11, "clamp target should stay near the bound");
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// A finite f64 bound past f32 range (e.g. `min = 1.0e39`) admits no
    /// representable REAL — the conversion saturates to +inf on the far
    /// side, where inward stepping can't reach. The write must be denied
    /// like the integer lane's empty range, never "clamped" to literal
    /// infinity; and a NEAR-side out-of-range bound (min = -1.0e39, which
    /// every f32 satisfies) must keep behaving as no bound at all.
    #[tokio::test]
    async fn governance_denies_real_rule_beyond_f32_range() {
        let prog = crate::compile(
            "PROGRAM main\n\
                VAR far_sp : REAL := 0.0; near_sp : REAL := 0.0; END_VAR\n\
                far_sp := far_sp + 0.0;\n\
            END_PROGRAM",
        )
        .expect("real program compiles");
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![
                    project::WriteRule {
                        variable: "far_sp".into(),
                        min: Some(1.0e39),
                        max: None,
                    },
                    project::WriteRule {
                        variable: "near_sp".into(),
                        min: Some(-1.0e39),
                        max: None,
                    },
                ],
            ),
        );
        let bits = |f: f32| f.to_bits() as i32;
        let err = handle
            .write_variable("far_sp", bits(5.0))
            .await
            .expect_err("a rule no REAL can satisfy must deny, not clamp to inf");
        assert!(
            err.to_string().contains("no representable REAL value"),
            "unexpected denial reason: {err}"
        );
        let v = handle
            .write_variable("near_sp", bits(-5.0))
            .await
            .unwrap()
            .value;
        assert_eq!(
            f32::from_bits(v as u32),
            -5.0,
            "a lower bound below -f32::MAX admits every REAL — write passes unclamped"
        );
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// LREAL rides the integer lane, like every writer that can reach
    /// governance: HTTP bodies and the northbound numeric lane send a
    /// plain number, and nothing encodes LREAL as f32 bits. Governance
    /// must clamp the value the writer actually sent — not a
    /// reinterpretation of its bits.
    #[tokio::test]
    async fn governance_clamps_lreal_write_in_the_writers_encoding() {
        let prog = crate::compile(
            "PROGRAM main\n\
                VAR sp : LREAL := 0.0; END_VAR\n\
                sp := sp + 0.0;\n\
            END_PROGRAM",
        )
        .expect("lreal program compiles");
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![project::WriteRule {
                    variable: "sp".into(),
                    min: Some(0.0),
                    max: Some(100.0),
                }],
            ),
        );
        // In range: passes through numerically unchanged (the f32-bits
        // decode would have read 50 as 7e-44 and "clamped" it).
        assert_eq!(handle.write_variable("sp", 50).await.unwrap().value, 50);
        // Out of range: clamped in the numeric domain the writer used.
        assert_eq!(handle.write_variable("sp", 150).await.unwrap().value, 100);
        assert_eq!(handle.write_variable("sp", -5).await.unwrap().value, 0);
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    /// The pulse reset is the runtime's own safety action, not an
    /// external write: it bypasses governance, so a rule with min > 0
    /// still releases the momentary command to 0 instead of silently
    /// latching it at the clamp floor forever.
    #[tokio::test]
    async fn pulse_reset_bypasses_governance_and_still_resets_to_zero() {
        // `y := x` never writes x, so the reset's 0 persists.
        let prog = crate::compile(
            "PROGRAM main\n\
                VAR x : INT; y : INT; END_VAR\n\
                y := x;\n\
            END_PROGRAM",
        )
        .expect("program compiles");
        let handle = spawn_units_inner(
            vec![single_unit(prog, 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            governance(
                WriteMode::Allowlist,
                vec![project::WriteRule {
                    variable: "x".into(),
                    min: Some(1.0),
                    max: Some(100.0),
                }],
            ),
        );
        // The operator's write itself is governed and in range.
        let v = crate::monitor::write_with_pulse(&handle, "x", 50, Some(30))
            .await
            .expect("initial pulse write");
        assert_eq!(v.value, 50);
        // A virtual-master fixture has no Output mapping for `x`, so there is
        // nothing to deliver and nothing to warn about.
        assert_eq!(v.undelivered_device, None);
        // Give the pulse task and a few scans time to land the reset.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let mut rx = handle.subscribe();
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
        let bits = snap
            .vars
            .iter()
            .find(|v| v.name == "x")
            .expect("x in snapshot")
            .bits;
        assert_eq!(
            bits as u32 as i32, 0,
            "pulse reset must land 0 — a min = 1 rule must not latch the command"
        );
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    fn counting_program() -> Container {
        crate::compile(
            "PROGRAM main\n\
                VAR x : INT; END_VAR\n\
                x := x + 1;\n\
            END_PROGRAM",
        )
        .expect("program compiles")
    }

    /// The fault the run records, waiting (bounded) for the scan thread to
    /// record one or to exit. `None` means it exited without one — which
    /// every caller reads as a clean stop.
    async fn recorded_fault(handle: &ProgramHandle) -> Option<String> {
        let mut rx = handle.fault_watch();
        tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|f| f.is_some()))
            .await
            .expect("the scan thread neither faulted nor exited within 5 s")
            .ok()
            .and_then(|f| (*f).clone())
    }

    /// A VM whose `start()` traps never runs a scan. The run used to end
    /// with no fault recorded, so the server kept reporting it as running
    /// and the edge reported `fault: null`, while nothing executed.
    #[tokio::test]
    async fn a_vm_that_fails_to_start_records_why() {
        let mut broken = counting_program();
        // `start()` refuses a container that declares no call depth before
        // any init code runs — on every compiler version, with no
        // compiler bug needed to reach the start-failure path.
        broken.header.max_call_depth = 0;
        let handle = spawn_units_inner(
            vec![
                unit("a_inst", counting_program(), 10, 1),
                unit("b_inst", broken, 10, 1),
            ],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        let fault = recorded_fault(&handle)
            .await
            .expect("a VM that failed to start must be recorded as a fault");
        assert!(
            fault.contains("failed to start")
                && fault.contains("b_inst")
                && fault.contains("ZeroCallDepth"),
            "{fault}"
        );
    }

    #[tokio::test]
    async fn a_run_with_no_units_records_why() {
        let handle = spawn_units_inner(
            Vec::new(),
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        let fault = recorded_fault(&handle)
            .await
            .expect("a run that never started must be recorded as a fault");
        assert!(fault.contains("no program units"), "{fault}");
    }

    /// The backstop for any exit nothing else explained: no stop request
    /// and no recorded reason means a fault; a stop means none; an earlier
    /// reason is kept.
    #[test]
    fn the_exit_guard_speaks_only_for_unexplained_exits() {
        let ended = |stopped: bool, earlier: Option<&str>| {
            let (tx, rx) = tokio::sync::watch::channel(earlier.map(String::from));
            drop(ExitGuard {
                stop: Arc::new(AtomicBool::new(stopped)),
                fault: tx,
            });
            let fault = rx.borrow().clone();
            fault
        };
        assert_eq!(
            ended(false, None).as_deref(),
            Some("scan thread exited without a stop request")
        );
        assert_eq!(ended(true, None), None);
        assert_eq!(
            ended(false, Some("VM trap in main: X")).as_deref(),
            Some("VM trap in main: X")
        );
    }

    /// The other side: a requested stop is not a fault.
    #[tokio::test]
    async fn a_stopped_run_records_no_fault() {
        let handle = spawn_units_inner(
            vec![single_unit(counting_program(), 10)],
            DeviceSource::Prebuilt(Vec::new()),
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
        assert_eq!(recorded_fault(&handle).await, None);
    }
    fn synchronized_spec() -> DeviceSpec {
        let config = serde_json::from_value(serde_json::json!({
            "protocol":"ethercat", "nic":"_sim", "scan_sync":true,
            "cycle_us":50000, "dc_sync":"sync0"
        }))
        .unwrap();
        DeviceSpec {
            name: "clock".into(),
            config,
        }
    }

    #[test]
    fn requested_scan_scheduling_fails_before_first_scan_and_is_sync_only() {
        const CHILD: &str = "IA2_TEST_SCAN_SCHEDULING_CHILD";
        if let Ok(case) = std::env::var(CHILD) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let c = counting_program();
                let sync = case != "timer";
                let h = spawn_units(
                    vec![single_unit(c, 50)],
                    if sync {
                        vec![synchronized_spec()]
                    } else {
                        Vec::new()
                    },
                    Vec::new(),
                    None,
                    WriteGovernance::default(),
                );
                let mut snapshots = h.subscribe();
                if case == "sync" {
                    let reason = recorded_fault(&h)
                        .await
                        .expect("scheduling request rejected");
                    assert!(
                        reason.starts_with("synchronized PLC scheduling failed:"),
                        "{reason}"
                    );
                    assert!(
                        snapshots.try_recv().is_err(),
                        "scan ran after rejected scheduling request"
                    );
                } else {
                    tokio::time::timeout(Duration::from_secs(5), snapshots.recv())
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(*h.fault_watch().borrow(), None);
                }
                if case == "sync-rt" {
                    h.latch_outputs_off("verify worker scheduling")
                        .await
                        .unwrap();
                    let mut io_workers = 0;
                    for entry in std::fs::read_dir("/proc/self/task").unwrap() {
                        let path = entry.unwrap().path();
                        if std::fs::read_to_string(path.join("comm")).unwrap().trim() != "ia2-io" {
                            continue;
                        }
                        let stat = std::fs::read_to_string(path.join("stat")).unwrap();
                        // Field 41 is policy; field 3 follows the final ')' of comm.
                        let policy: u32 = stat
                            .rsplit_once(") ")
                            .unwrap()
                            .1
                            .split_whitespace()
                            .nth(38)
                            .unwrap()
                            .parse()
                            .unwrap();
                        eprintln!("I/O worker {} policy {policy}", path.display());
                        assert_eq!(policy, 0, "I/O worker inherited scan realtime scheduling");
                        io_workers += 1;
                    }
                    assert!(
                        io_workers >= 3,
                        "failsafe must exercise a newly created worker"
                    );
                }
                h.shutdown().await;
            });
            return;
        }
        // Each environment configuration gets a separate process, so parallel
        // runtime tests never observe a transient global scheduling override.
        let mut cases = vec![("sync", "invalid"), ("timer", "invalid")];
        if cfg!(target_os = "linux") && std::env::var_os("IA2_REQUIRE_RT_TEST").is_some() {
            cases.push(("sync-rt", "9"));
        }
        for (case, priority) in cases {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "runtime::tests::requested_scan_scheduling_fails_before_first_scan_and_is_sync_only", "--nocapture"])
                .env(CHILD, case)
                .env("IA2_SCAN_SYNC_RT_PRIORITY", priority)
                .output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn synchronized_clock_rejects_ambiguous_or_mismatched_tasks_before_connect() {
        let c = crate::compile("PROGRAM main VAR n:INT; END_VAR n:=n+1; END_PROGRAM").unwrap();
        let units = vec![single_unit(c, 50)];
        assert_eq!(
            validate_scan_clock(&DeviceSource::Specs(vec![synchronized_spec()]), &units).unwrap(),
            Some(Duration::from_millis(50))
        );
        assert!(validate_scan_clock(
            &DeviceSource::Specs(vec![synchronized_spec(), synchronized_spec()]),
            &units
        )
        .is_err());
        let mut wrong = synchronized_spec();
        if let ProtocolConfig::Ethercat(c) = &mut wrong.config {
            c.cycle_us = 2000;
        }
        assert!(validate_scan_clock(&DeviceSource::Specs(vec![wrong]), &units).is_err());
    }

    #[tokio::test]
    async fn synchronized_scan_uses_bus_ticks_and_one_late_scan_latches_without_auto_restart() {
        let c = crate::compile("PROGRAM main VAR n:DINT; END_VAR n:=n+1; END_PROGRAM").unwrap();
        let h = spawn_units(
            vec![single_unit(c, 50)],
            vec![synchronized_spec()],
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        tokio::time::sleep(Duration::from_millis(450)).await;
        let health = h.device_health();
        let cycle = health[0].cycle.as_ref().unwrap();
        assert!(cycle.consumed >= 3 && cycle.consumed <= 12, "{cycle:?}");
        assert!(cycle.fault.is_none(), "{cycle:?}");
        assert!(!h.watchdog_tripped());
        h.inject_scan_stall(150, 1).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(h.watchdog_tripped());
        let consumed = h.device_health()[0].cycle.as_ref().unwrap().consumed;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            h.device_health()[0].cycle.as_ref().unwrap().consumed,
            consumed
        );
        assert!(h.device_health()[0].cycle.as_ref().unwrap().fault.is_some());
        assert_eq!(
            h.scan_overruns(),
            0,
            "the synchronized fault is not an observation overrun"
        );
        h.shutdown().await;
    }
    #[tokio::test]
    async fn absent_configured_clock_does_not_fall_back_to_timed_scans() {
        let c = crate::compile("PROGRAM main VAR n:INT; END_VAR n:=n+1; END_PROGRAM").unwrap();
        let mut spec = synchronized_spec();
        if let ProtocolConfig::Ethercat(cfg) = &mut spec.config {
            // A nonempty topology makes slave 42 invalid (an empty table
            // intentionally accepts arbitrary indices for legacy simulation).
            cfg.slaves.push(project::EthercatSlave {
                index: 0,
                name: "virtual".into(),
                vendor_id: 0,
                product_id: 0,
                dc_sync: None,
                init_sdo: Vec::new(),
            });
            // A local config error, never a physical NIC or network probe.
            cfg.channels.push(project::EthercatChannel {
                name: "bad".into(),
                slave_index: 42,
                direction: project::EthercatPdoDirection::RxPdo,
                pdo_index: 0x7000,
                sub_index: 0,
                bit_length: 16,
                data_type: project::EthercatDataType::U16,
                pdi_byte_offset: 0,
                pdi_bit_offset: 0,
            });
        }
        let h = spawn_units(
            vec![single_unit(c, 50)],
            vec![spec],
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        let mut fault = h.fault_watch();
        tokio::time::timeout(Duration::from_secs(5), fault.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(h.fault().unwrap().contains("refusing timer fallback"));
        h.shutdown().await;
    }
    #[tokio::test]
    async fn synchronized_pause_and_resume_cannot_rearm_outputs() {
        let c = crate::compile("PROGRAM main VAR n:INT; END_VAR n:=n+1; END_PROGRAM").unwrap();
        let h = spawn_units(
            vec![single_unit(c, 50)],
            vec![synchronized_spec()],
            Vec::new(),
            None,
            WriteGovernance::default(),
        );
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(!h.watchdog_tripped());
        h.pause();
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert!(h.watchdog_tripped());
        let consumed = h.device_health()[0].cycle.as_ref().unwrap().consumed;
        h.resume();
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert!(h.watchdog_tripped());
        assert_eq!(
            h.device_health()[0].cycle.as_ref().unwrap().consumed,
            consumed
        );
        h.shutdown().await;
    }
}
