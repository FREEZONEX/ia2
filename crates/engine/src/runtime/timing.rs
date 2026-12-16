//! One writer per run. Readers copy a recent window, then sort their own
//! copy. A query never holds a control handle or a lock on the scan thread.
use super::{
    MissedDeadline, ProgramHandle, ProgramUnit, WatchdogWindow, WATCHDOG_OVERRUN_THRESHOLD,
};
use serde::Serialize;
use std::{
    sync::{
        atomic::{
            AtomicU64,
            Ordering::{Acquire, Release},
        },
        Arc,
    },
    time::Duration,
};

const WINDOW: usize = 1024;
const SLOTS: usize = WINDOW + 1;
const NO_TIMER: u64 = u64::MAX;

#[derive(Default)]
struct Sample {
    duration: AtomicU64,
    delay: AtomicU64,
    misses: AtomicU64,
}

struct History {
    instance: Arc<str>,
    task: Arc<str>,
    period_ms: u64,
    priority: i32,
    completed: AtomicU64,
    slots: Box<[Sample]>,
}

#[derive(Clone)]
pub struct TimingReader {
    run_id: Arc<str>,
    units: Arc<[History]>,
}

#[derive(Serialize)]
pub struct TimingReport {
    pub run_id: Arc<str>,
    pub window: usize,
    pub instances: Vec<InstanceTiming>,
}

#[derive(Serialize)]
pub struct InstanceTiming {
    pub instance: Arc<str>,
    pub task: Arc<str>,
    pub period_ms: u64,
    pub priority: i32,
    pub completed: u64,
    pub deadline_misses: u64,
    pub duration_ns: Option<Distribution>,
    pub start_delay_ns: Option<Distribution>,
}

#[derive(Serialize)]
pub struct Distribution {
    pub count: usize,
    pub last: u64,
    pub min: u64,
    pub p50: u64,
    pub p95: u64,
    pub p99: u64,
    pub max: u64,
}

fn distribution(values: &mut [u64]) -> Option<Distribution> {
    let &last = values.last()?;
    values.sort_unstable();
    let count = values.len();
    let percentile = |p: usize| values[(count * p).div_ceil(100) - 1];
    Some(Distribution {
        count,
        last,
        min: values[0],
        p50: percentile(50),
        p95: percentile(95),
        p99: percentile(99),
        max: values[count - 1],
    })
}

impl ProgramHandle {
    pub fn timing(&self) -> TimingReader {
        self.state.timing.clone()
    }
}

impl TimingReader {
    pub(super) fn new(run_id: &str, units: &[ProgramUnit]) -> Self {
        Self {
            run_id: run_id.into(),
            units: units
                .iter()
                .map(|unit| History {
                    instance: unit.instance.as_str().into(),
                    task: unit.task_name.as_str().into(),
                    period_ms: unit.interval().as_millis() as u64,
                    priority: unit.priority,
                    completed: AtomicU64::new(0),
                    slots: std::iter::repeat_with(Sample::default)
                        .take(SLOTS)
                        .collect(),
                })
                .collect(),
        }
    }

    #[inline]
    pub(super) fn record(
        &self,
        unit: usize,
        completed: u64,
        duration: Duration,
        delay: Option<Duration>,
        misses: u64,
    ) {
        let history = &self.units[unit];
        let sample = &history.slots[((completed - 1) % SLOTS as u64) as usize];
        sample.duration.store(duration.as_nanos() as u64, Release);
        sample
            .delay
            .store(delay.map_or(NO_TIMER, |d| d.as_nanos() as u64), Release);
        sample.misses.store(misses, Release);
        history.completed.store(completed, Release);
    }

    /// Only the scan writer calls this, immediately after recording the
    /// final miss. No slot can turn over while this copy is in progress.
    pub(super) fn watchdog_window(&self, unit: usize, completed: u64) -> WatchdogWindow {
        const COUNT: usize = WATCHDOG_OVERRUN_THRESHOLD as usize;
        const _: () = assert!(COUNT > 0 && COUNT <= WINDOW);
        let history = &self.units[unit];
        let first = completed - (COUNT - 1) as u64;
        WatchdogWindow {
            instance: history.instance.clone(),
            period_ms: history.period_ms,
            misses: std::array::from_fn(|i| {
                let scan_count = first + i as u64;
                let slot = &history.slots[((scan_count - 1) % SLOTS as u64) as usize];
                MissedDeadline {
                    scan_count,
                    start_delay_ns: slot.delay.load(Acquire),
                    duration_ns: slot.duration.load(Acquire),
                }
            }),
        }
    }

    /// The report covers the same run throughout. Individual units have
    /// different periods, so each row carries its own completion count.
    pub fn report(&self) -> Option<TimingReport> {
        let mut durations = Vec::with_capacity(WINDOW);
        let mut delays = Vec::with_capacity(WINDOW);
        let mut instances = Vec::with_capacity(self.units.len());
        for unit in &*self.units {
            let (completed, deadline_misses) = unit.read(&mut durations, &mut delays)?;
            instances.push(InstanceTiming {
                instance: unit.instance.clone(),
                task: unit.task.clone(),
                period_ms: unit.period_ms,
                priority: unit.priority,
                completed,
                deadline_misses,
                duration_ns: distribution(&mut durations),
                start_delay_ns: distribution(&mut delays),
            });
        }
        Some(TimingReport {
            run_id: self.run_id.clone(),
            window: WINDOW,
            instances,
        })
    }
}

impl History {
    fn read(&self, durations: &mut Vec<u64>, delays: &mut Vec<u64>) -> Option<(u64, u64)> {
        // The next writer always uses the spare slot outside this window.
        // Reusing a slot in the window requires publishing at least one
        // later completion first. Acquiring even one recycled field makes
        // that publication visible to the final check. Limit retries if
        // the reader keeps being preempted.
        for _ in 0..4 {
            let end = self.completed.load(Acquire);
            let mut misses = 0;
            durations.clear();
            delays.clear();
            for i in end.saturating_sub(WINDOW as u64)..end {
                let sample = &self.slots[(i % SLOTS as u64) as usize];
                durations.push(sample.duration.load(Acquire));
                let delay = sample.delay.load(Acquire);
                if delay != NO_TIMER {
                    delays.push(delay);
                }
                misses = sample.misses.load(Acquire);
            }
            if self.completed.load(Acquire) == end {
                return Some((end, misses));
            }
        }
        None
    }
}
