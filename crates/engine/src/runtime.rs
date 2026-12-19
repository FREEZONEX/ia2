//! The host owns task cadence and device handoff. A dedicated scan
//! thread dispatches the due instances in priority and declaration order.
//! Adapter workers, snapshot formatting and persistence run separately.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::monitor::operations::Operations;
use crate::retain;
use crate::DebugValue;
use ia2_st::{run_scan, DebugInfo, Scalar, ScanOutcome, Vm};
use iocore::{ChannelValue, IoDevice};

mod bindings;
mod delivery;
mod devices;
mod executors;
mod failsafe;
mod fault;
use fault::VmFault;
pub use fault::{FaultFrame, FaultRange, FaultTrace};
mod forces;
pub use forces::ForceSnapshot;
use forces::ForceTable;
mod handle;
mod host;
mod mode;
mod model;
pub use host::PreparedProgram;
use mode::AtomicMode;
pub use mode::RuntimeMode;
pub use model::*;
mod scan;
mod snapshot;
mod timing;
use crate::CompiledProgram;
pub(crate) use bindings::validate_bindings;
use bindings::{channel_bits, encode_write, Bindings};
#[cfg(test)]
use delivery::attempt_device_failsafe;
use delivery::{isolate_device_call, SharedFailsafeStatus};
use devices::*;
use failsafe::FailsafeJobs;
use project::{Direction, Mapping, ProtocolConfig, WriteGovernance, WriteMode};
use scan::{ScanClock, ScanTask};
pub use scan::{SimulationClamp, SimulationReport, SimulationTrace, TraceColumn, TraceRow};
use snapshot::SnapshotPublisher;
pub use timing::{Distribution, InstanceTiming, TimingReader, TimingReport};
use tokio::sync::broadcast;

/// One poll on the dedicated scan thread. Tokio try_recv may park on
/// a slot whose producer was preempted before publishing. Commands and
/// latch requests signal ScanWake after sending. Recycled buffers can
/// wait until the next capture. No other task waits on these receivers.
#[inline]
pub(crate) fn receive_ready<T>(rx: &mut tokio::sync::mpsc::Receiver<T>) -> Option<T> {
    use futures_util::FutureExt;
    if rx.is_empty() {
        return None;
    }
    // The scan already bounds the FIFO drain. A depleted async task
    // budget must not hide a ready latch or discard an available frame.
    tokio::task::coop::unconstrained(rx.recv())
        .now_or_never()
        .flatten()
}

type LatchAck = tokio::sync::oneshot::Sender<Result<bool, OutputLatchError>>;

struct LatchRequest {
    reason: String,
    ack: LatchAck,
}

const COMMAND_QUEUE_CAPACITY: usize = 128;
const COMMANDS_PER_ROUND: usize = 16;
const PULSE_RESETS_PER_ROUND: usize = 16;

type VarSlot = (usize, u16);

/// FIFO requests accepted between scan rounds. Each receipt goes only
/// to its original caller. A dropped caller cannot redirect a response.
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
        value: DebugValue,
        pulse_ms: Option<u32>,
        ack: tokio::sync::oneshot::Sender<Result<WriteOutcome, RuntimeWriteError>>,
    },
    /// Register a write after input sampling and before logic. A program
    /// can still assign that variable later in the same scan.
    ForceVariable {
        name: String,
        value: DebugValue,
        ack: tokio::sync::oneshot::Sender<Result<DebugValue, RuntimeWriteError>>,
    },
    /// Stop pinning a variable. The variable resumes normal program-
    /// driven behaviour from the next scan onwards. No-op if the name
    /// wasn't currently forced.
    UnforceVariable {
        name: String,
        ack: tokio::sync::oneshot::Sender<Result<(), RuntimeWriteError>>,
    },
    /// A measured delay per tick, including ticks with several units.
    InjectScanStall {
        stall_ms: u64,
        scans: u32,
        ack: tokio::sync::oneshot::Sender<()>,
    },
}

type AxisCaptureSlot = std::sync::OnceLock<(String, Arc<dyn iocore::axis_capture::AxisCapture>)>;

/// Only client handles hold the control block. Dropping the last one
/// requests a cooperative stop, even if the caller was cancelled.
/// Call [Self::wait_for_teardown] before starting a replacement.
#[derive(Clone)]
pub struct ProgramHandle {
    control: Arc<Control>,
    state: Arc<RunState>,
}

/// A command can arrive as the scan switches between a native timer and
/// an asynchronous wait (startup or fallback). Signal both. Each
/// retains at most one permit, and only the scan thread consumes them.
#[derive(Default)]
struct ScanWake {
    fallback: tokio::sync::Notify,
    timer: std::sync::OnceLock<iocore::realtime::TimerWake>,
}

impl ScanWake {
    // During initial acquisition this is the only consumer. An ordinary
    // command also wakes us but remains queued for its scan boundary.
    async fn startup_stop(&self, stop: &AtomicBool) {
        while !stop.load(Ordering::Acquire) {
            self.fallback.notified().await;
        }
    }

    fn notify(&self) {
        self.fallback.notify_one();
        if let Some(timer) = self.timer.get() {
            if let Err(error) = timer.wake() {
                // The request is still queued. The next scheduled round
                // will service it, so do not report a rejected write.
                tracing::warn!(%error, "scan wake failed; waiting for next deadline");
            }
        }
    }
}

struct Control {
    wake: Arc<ScanWake>,
    stop: Arc<AtomicBool>,
    cmd_tx: tokio::sync::mpsc::Sender<RuntimeCommand>,
    latch_tx: tokio::sync::mpsc::Sender<LatchRequest>,
    // Only the scan thread owns the sender. A send wakes the fault
    // forwarder on a trap, closure wakes it on a normal exit.
    fault: tokio::sync::watch::Receiver<Option<String>>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    // Closes after the last late adapter and its I/O runtime have dropped.
    reconnect_done: tokio::sync::watch::Receiver<()>,
}

impl Drop for Control {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake.notify();
    }
}

/// Shared by the scan and observers. No command sender or join handle
/// belongs here, so the scan cannot accidentally keep its owner alive.
struct RunState {
    // Hosts resolving engineering values use the same immutable index as
    // the scan. A sampled snapshot may be late or absent at startup.
    bindings: Bindings,
    meta: Arc<Vec<Arc<DebugInfo>>>,
    // There is a single scan thread. Commands, mode changes and stop share
    // one outstanding wake permit and are rechecked at the next boundary.
    wake: Arc<ScanWake>,
    axis_capture: AxisCaptureSlot,
    observation_session: String,
    retain: Arc<retain::RetainControl>,
    operations: Option<Arc<Operations>>,
    snapshot_tx: broadcast::Sender<Arc<VarSnapshot>>,
    snapshot_capacity: usize,
    mode: AtomicMode,
    forces: ForceTable,
    scan_period_ms: u32,
    timing: TimingReader,
    watchdog_window: std::sync::OnceLock<WatchdogWindow>,
    fault_trace: std::sync::OnceLock<Arc<FaultTrace>>,
    scan_overruns: AtomicU64,
    consecutive_scan_overruns: AtomicU32,
    last_scan_us: AtomicU64,
    last_start_delay_us: AtomicU64,
    max_start_delay_us: AtomicU64,
    late_starts: AtomicU64,
    macos_budget_us: AtomicU32,
    macos_precedence: AtomicU32,
    linux_rt_priority: AtomicU32,
    windows_priority: AtomicU32,
    max_scan_us: AtomicU64,
    snapshot_dropped: AtomicU64,
    device_reports: Arc<std::sync::Mutex<Vec<DeviceReport>>>,
    device_health: std::sync::Mutex<Arc<Vec<DeviceHealth>>>,
    // Ordinary output inhibition and safe-value acknowledgement are
    // independent. Publish the reason before raising the latch.
    watchdog_tripped: AtomicBool,
    latch_reason: std::sync::Mutex<Option<String>>,
    failsafe_status: SharedFailsafeStatus,
    shutdown_errors: Arc<delivery::ShutdownErrors>,
}

/// Default for an ad-hoc program with no requested interval.
pub const DEFAULT_SCAN_INTERVAL_MS: u64 = 100;

/// Default sampling interval. A project may override it. Durability
/// depends on the writer's receipt.
pub const RETAIN_FLUSH_INTERVAL: Duration =
    Duration::from_millis(project::RetainPolicy::DEFAULT_SAMPLE_INTERVAL_MS);

/// One scheduled PROGRAM instance with its own VM and a task clock
/// shared by all instances of the same task. Built by
/// `ia2_engine::compile_project_units` (one per
/// `tasks.toml` program entry) or hand-rolled for ad-hoc single runs.
#[derive(Debug, Clone)]
pub struct ProgramUnit {
    /// PROGRAM instance name from tasks.toml (`PROGRAM <instance> WITH
    /// <task> : <program>;`). Used to route `Mapping.application`, to
    /// prefix colliding snapshot/retain names, and for the
    /// `instance.variable` write/force syntax.
    pub instance: String,
    /// Instances with the same task name, priority and period share a deadline.
    pub task_name: String,
    /// Cycle period in milliseconds. `0` falls back to
    /// `DEFAULT_SCAN_INTERVAL_MS`.
    pub interval_ms: u64,
    /// IEC task priority — lower runs first when several units are due
    /// on the same tick.
    pub priority: i32,
    /// Immutable code and initial state for the selected PROGRAM.
    pub compiled: CompiledProgram,
}

impl ProgramUnit {
    fn interval(&self) -> Duration {
        // Match the project format and the public scan_period_ms field.
        let ms = if self.interval_ms == 0 {
            DEFAULT_SCAN_INTERVAL_MS
        } else {
            self.interval_ms.min(u64::from(u32::MAX))
        };
        Duration::from_millis(ms)
    }
}

/// Start the scan thread hosting one `Vm` per unit.
///
/// The host scheduler owns cadence, pause and stepping. A dispatch
/// invokes the program exactly once regardless of its source period.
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
    spawn_units_with_operations(units, device_specs, mappings, config, governance, None).handle
}

/// The monitoring receiver exists before the scan thread. A subscription
/// created after startup can miss scan 1 and every alarm unique to it.
pub struct StartedProgram {
    pub handle: ProgramHandle,
    pub snapshots: SnapshotReceiver,
}

pub type SnapshotReceiver = broadcast::Receiver<Arc<VarSnapshot>>;

pub fn spawn_units_with_operations(
    units: Vec<ProgramUnit>,
    device_specs: Vec<DeviceSpec>,
    mappings: Vec<Mapping>,
    config: retain::RetainConfig,
    governance: WriteGovernance,
    operations: Option<Arc<Operations>>,
) -> StartedProgram {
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
    .handle
}

fn spawn_units_configured(
    units: Vec<ProgramUnit>,
    device_source: DeviceSource,
    mappings: Vec<Mapping>,
    retain_config: retain::RetainConfig,
    governance: WriteGovernance,
    reconnect_join_grace: Duration,
    operations: Option<Arc<Operations>>,
) -> StartedProgram {
    let retain = retain::RetainControl::new(retain_config, &units);
    PreparedProgram::configure(
        crate::CompiledSchedule {
            units,
            origins: Arc::default(),
        },
        device_source,
        mappings,
        retain,
        governance,
        reconnect_join_grace,
        operations,
    )
    .launch()
    .0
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

#[cfg(test)]
mod tests;
