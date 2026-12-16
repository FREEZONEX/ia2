//! Project compilation, graphical front ends and the shared IA2 scan host.
//! Only ia2-st owns language semantics. The server, CLI and edge all use
//! this API to select, validate and run the same program.
pub mod background;
mod capture;
mod compilation;
mod debug_value;
mod diagnostics;
mod symbols;
pub use compilation::*;
pub use debug_value::DebugValue;
pub use diagnostics::*;
pub use ia2_st::{
    Program as CompiledProgram, Scalar, ScalarValue, MAX_INSTANCES, MAX_PUBLIC_SYMBOLS,
    MAX_SOURCE_BYTES,
};
pub use symbols::*;
mod errors;
mod fbd_transpile;
mod ld_transpile;
pub mod monitor;
mod problem_docs;
pub mod retain;
mod runtime;
#[cfg(feature = "scan-trace")]
mod scan_trace;
mod sfc_transpile;
#[cfg(test)]
mod test_vm;

pub use problem_docs::{lookup_problem_doc, lookup_problem_explanation};

pub use fbd_transpile::{
    transpile_to_st_with_map as transpile_fbd_to_st_with_map, FbdLocation, FbdSourceMap,
};
pub use ld_transpile::{
    transpile_to_st_with_map as transpile_ld_to_st_with_map, LdLocation, LdSourceMap,
};
pub use sfc_transpile::{
    transpile_to_st_with_map as transpile_sfc_to_st_with_map, SfcLocation, SfcSourceMap,
};

pub use errors::EngineError;
pub use iocore::{axis_capture, axis_replay};
pub use runtime::{
    spawn_units, spawn_units_with_operations, spawn_units_with_retain, DeviceFailsafeError,
    DeviceHealth, DeviceReport, DeviceSpec, DiscoveredSlave, Distribution, FailsafeStatus,
    FaultFrame, FaultRange, FaultTrace, ForceSnapshot, InputQuality, InstanceTiming,
    MissedDeadline, OutputLatchError, PreparedProgram, ProgramHandle, ProgramUnit, RuntimeMode,
    RuntimeWriteError, SimulationClamp, SimulationReport, SimulationTrace, SnapshotInstance,
    SnapshotReceiver, StartedProgram, TimerStatus, TimingReader, TimingReport, TraceColumn,
    TraceRow, VarAccess, VarSnapshot, VarValue, WatchdogWindow, WriteOutcome,
    DEFAULT_SCAN_INTERVAL_MS, RETAIN_FLUSH_INTERVAL, WATCHDOG_OVERRUN_THRESHOLD,
};
