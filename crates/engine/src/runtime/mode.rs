//! Versioned run, pause and step requests shared with the scan thread.
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use ts_rs::TS;

/// Scan-loop execution mode. Mutated by the HTTP API / CLI via
/// `ProgramHandle::pause / resume / step`; the scan loop reads it at
/// the top of every round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RuntimeMode {
    /// Default — run continuously at the configured cycle rate.
    Running,
    /// Hold the program between scans. Plain writes and due resets
    /// still reach VM memory. Forces first apply on a subsequent scan.
    /// The device workers continue independently. Pausing does not
    /// remove power or confirm any physical state. For a synchronized
    /// device clock this also latches normal outputs off until restart.
    Paused,
    /// Run `remaining` scan cycles then automatically transition to
    /// `Paused`. Decremented atomically at the bottom of each cycle.
    Step { remaining: u32 },
}

/// A tick consumes one step only from the specific request that started
/// it. Even replacing `step(3)` with another `step(3)` during execution must
/// leave all three new steps available. The upper 31 bits identify requests.
pub(super) struct AtomicMode(AtomicU64);

#[derive(Clone, Copy)]
pub(super) struct ModeRequest(u64);

impl ModeRequest {
    const STEP: u64 = 1 << 32;
    const VERSION: u64 = 1 << 33;
    const MASK: u64 = Self::VERSION - 1;

    fn encode(mode: RuntimeMode) -> u64 {
        match mode {
            RuntimeMode::Running => 0,
            RuntimeMode::Paused | RuntimeMode::Step { remaining: 0 } => 1,
            RuntimeMode::Step { remaining } => Self::STEP | u64::from(remaining),
        }
    }

    pub(super) fn version(self) -> u64 {
        self.0 & !Self::MASK
    }

    pub(super) fn mode(self) -> RuntimeMode {
        match self.0 & Self::MASK {
            0 => RuntimeMode::Running,
            1 => RuntimeMode::Paused,
            _ => RuntimeMode::Step {
                remaining: self.0 as u32,
            },
        }
    }
}

impl AtomicMode {
    pub(super) fn new(mode: RuntimeMode) -> Self {
        Self(AtomicU64::new(ModeRequest::encode(mode)))
    }

    pub(super) fn request(&self) -> ModeRequest {
        ModeRequest(self.0.load(Ordering::Acquire))
    }

    pub(super) fn load(&self) -> RuntimeMode {
        self.request().mode()
    }

    pub(super) fn store(&self, mode: RuntimeMode) {
        let command = ModeRequest::encode(mode);
        self.0
            .update(Ordering::AcqRel, Ordering::Acquire, |previous| {
                let version = ModeRequest(previous)
                    .version()
                    .wrapping_add(ModeRequest::VERSION);
                version | command
            });
    }

    pub(super) fn finish_step(&self, tick: ModeRequest) {
        if let RuntimeMode::Step { remaining } = tick.mode() {
            let next = ModeRequest::encode(RuntimeMode::Step {
                remaining: remaining - 1,
            });
            // A newer command always wins. Never retry on a different version.
            let _ = self.0.compare_exchange(
                tick.0,
                tick.version() | next,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
}
