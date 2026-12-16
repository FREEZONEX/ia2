//! Start independent VMs, schedule their invocations and publish only
//! complete ticks. The owner outside this module always retains adapters
//! and outstanding safe-value jobs for teardown, including after a panic.
mod commands;
mod dispatch;
mod io;
mod policy;
mod simulation;
pub use simulation::{SimulationClamp, SimulationReport, SimulationTrace, TraceColumn, TraceRow};
mod protection;
mod timing;
use super::*;
use commands::{Allowance, PulseDeadlines};
use io::IoPlan;
use policy::WritePolicy;

const PAUSED_PERIOD: Duration = Duration::from_millis(10);

/// The clock for scan deadlines, VM time, and snapshot cadence.
#[derive(Clone, Copy)]
pub(super) enum ScanClock {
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

    pub(super) fn is_system(self) -> bool {
        matches!(self, Self::System)
    }
}

#[derive(Clone, Copy)]
struct Invocation {
    unit: usize,
    task: usize,
}

/// All programs assigned to a task see the same release time. Only its
/// last program advances the clock, even if an earlier program ran late.
struct TaskClock {
    next_due: Instant,
    interval: Duration,
    last_unit: usize,
}

impl TaskClock {
    fn deadline(&self) -> Instant {
        self.next_due + self.interval
    }

    fn new(last_unit: usize, units: &[ProgramUnit], next_due: Instant) -> Self {
        Self {
            next_due,
            interval: units[last_unit].interval(),
            last_unit,
        }
    }
}

fn start_instances(units: &[ProgramUnit]) -> Result<Vec<Vm<'_>>, String> {
    let mut vms = Vec::with_capacity(units.len());
    for unit in units {
        if unit.compiled.schedule.entries.len() != 1 {
            return Err(format!(
                "VM requires exactly one program instance in {}",
                unit.instance
            ));
        }
        vms.push(
            unit.compiled
                .start()
                .map_err(|e| format!("VM failed to start in {}: {e:?}", unit.instance))?,
        );
    }
    Ok(vms)
}

// Both clocks release the last program of each task in this order.
fn schedule(units: &[ProgramUnit]) -> (Vec<Invocation>, impl Iterator<Item = usize> + '_) {
    // Project tasks have unique names. Direct embedders can also
    // reuse a label for units with different periods or priorities.
    let mut tasks = indexmap::IndexMap::with_capacity(units.len());
    let mut order = Vec::with_capacity(units.len());
    for (unit, u) in units.iter().enumerate() {
        let key = (u.task_name.as_str(), u.interval(), u.priority);
        let (task, _) = tasks.insert_full(key, unit);
        order.push(Invocation { unit, task });
    }
    order.sort_by_key(|call| (units[call.unit].priority, call.unit));
    (order, tasks.into_values())
}

#[derive(Clone, Default)]
struct UnitProgress {
    scan_count: u64,
    deadline_misses: u64,
    consecutive_overruns: u32,
    warned_overrun: bool,
}

pub(super) struct ScanTask<'a> {
    #[cfg(feature = "scan-trace")]
    pub(super) trace_done: &'a mut crate::scan_trace::Completion,
    pub(super) state: &'a RunState,
    pub(super) stop: &'a AtomicBool,
    pub(super) fault: &'a tokio::sync::watch::Sender<Option<String>>,
    pub(super) scan_clock: ScanClock,
    pub(super) expected_cycle: Option<Duration>,
    pub(super) units: &'a [ProgramUnit],
    pub(super) origins: &'a [crate::Origin],
    pub(super) mappings: Vec<Mapping>,
    pub(super) governance: WriteGovernance,
    pub(super) cmd_rx: tokio::sync::mpsc::Receiver<RuntimeCommand>,
    pub(super) latch_rx: tokio::sync::mpsc::Receiver<LatchRequest>,
    pub(super) reconnect: &'a ReconnectState,
    pub(super) restored: retain::Restored,
    pub(super) retain_writer: Option<&'a mut retain::RetainWriter>,
}

type Devices = Vec<Box<dyn IoDevice>>;

impl<'a> ScanTask<'a> {
    pub(super) async fn run(self, devices: &'a mut Devices, jobs: &'a mut FailsafeJobs) {
        let fault = self.fault;
        match Scan::prepare(self, devices, jobs) {
            Ok(mut scan) => scan.drive().await,
            Err(reason) => record_fault(fault, reason),
        }
    }
}

#[derive(Default)]
struct Stall {
    ms: u64,
    remaining: u32,
}

/// The scan thread is the only writer of this image. Its VMs borrow the
/// immutable compiled units for the lifetime of one scheduler invocation.
struct Scan<'a> {
    task: ScanTask<'a>,
    devices: &'a mut Devices,
    jobs: &'a mut FailsafeJobs,
    io: IoPlan,
    bindings: &'a Bindings,
    policy: WritePolicy,
    vms: Vec<Vm<'a>>,
    meta: Arc<Vec<Arc<DebugInfo>>>,
    forced: Vec<indexmap::IndexMap<u16, ia2_st::CellWrite<'a>>>,
    pulses: PulseDeadlines,
    allowance: Allowance,
    stall: Stall,
    latch_ack: Option<(bool, LatchAck)>,
    sync: Option<usize>,
    order: Vec<Invocation>,
    clocks: Vec<TaskClock>,
    progress: Vec<UnitProgress>,
    started: Instant,
    timer: Option<iocore::realtime::DeadlineTimer>,
    snapshots: SnapshotPublisher,
    last_sample: Option<Instant>,
    last_flush: Instant,
    #[cfg(feature = "scan-trace")]
    trace: crate::scan_trace::Recorder,
    #[cfg(feature = "scan-trace")]
    sleep_points: Option<[Instant; 3]>,
}

impl<'a> Scan<'a> {
    fn prepare(
        mut task: ScanTask<'a>,
        devices: &'a mut Devices,
        jobs: &'a mut FailsafeJobs,
    ) -> Result<Self, String> {
        let units = task.units;
        if units.is_empty() {
            return Err("no program units to run — scan loop not started".into());
        }
        let sync = Self::synchronized_device(devices, task.expected_cycle)?;
        let mut vms = start_instances(units)?;
        // Admission and checkpoint validation preceded device connection.
        // Reject a VM restore failure before any outputs or sample can escape.
        for (entry, bits) in std::mem::take(&mut task.restored) {
            if let Err(error) = vms[entry.unit].restore_retained(entry.slot, bits) {
                let why = format!("RETAIN VM restore: {error:?}");
                note_latch_reason(&task.state.latch_reason, why.clone());
                task.state.watchdog_tripped.store(true, Ordering::Release);
                return Err(why);
            }
        }
        let bindings = &task.state.bindings;
        let policy = WritePolicy::bind(&std::mem::take(&mut task.governance), units);
        let health = task
            .state
            .device_health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let io = IoPlan::new(
            devices,
            units,
            std::mem::take(&mut task.mappings),
            bindings,
            health,
        );
        let meta = task.state.meta.clone();
        let instances: Vec<_> = units.iter().map(|u| u.instance.clone()).collect();
        let snapshots = SnapshotPublisher::new(
            task.state,
            &io.quality,
            meta.clone(),
            &instances,
            bindings,
            &io.health,
            |unit, symbol| policy.access(unit, symbol, task.state.operations.as_deref()),
        )
        .map_err(|e| format!("starting snapshot publisher: {e}"))?;
        #[cfg(feature = "scan-trace")]
        let trace = if task.scan_clock.is_system() {
            crate::scan_trace::Recorder::from_env(&instances, task.trace_done)
        } else {
            crate::scan_trace::Recorder::disabled()
        };
        let (order, last_units) = schedule(units);
        let progress = vec![UnitProgress::default(); units.len()];
        let timer = Self::configure_clock(&task, sync.is_some())?;
        let started = task.scan_clock.now();
        let clocks = last_units
            .map(|i| TaskClock::new(i, units, started))
            .collect();
        Ok(Self {
            task,
            devices,
            jobs,
            io,
            bindings,
            policy,
            vms,
            meta,
            forced: vec![indexmap::IndexMap::new(); units.len()],
            pulses: PulseDeadlines::default(),
            allowance: Allowance::new(started),
            stall: Stall::default(),
            latch_ack: None,
            sync,
            order,
            clocks,
            progress,
            started,
            timer,
            snapshots,
            last_sample: None,
            last_flush: Instant::now(),
            #[cfg(feature = "scan-trace")]
            trace,
            #[cfg(feature = "scan-trace")]
            sleep_points: None,
        })
    }

    fn long_period(&self) -> bool {
        Duration::from_millis(u64::from(self.task.state.scan_period_ms)) > SNAPSHOT_PERIOD
    }

    fn stop_requested(&self) -> bool {
        self.task.stop.load(Ordering::Relaxed)
    }

    async fn drive(&mut self) {
        let clock = self.task.scan_clock;
        let state = self.task.state;
        let mut paused = false;
        let mut stepping = None;
        let mut observation_clock = false;
        while !self.stop_requested() {
            #[cfg(feature = "scan-trace")]
            let tick_point = self.trace.point();
            self.service_devices().await;
            self.drain(paused);
            if self.stop_requested() {
                break;
            }
            let request = state.mode.request();
            let mode = request.mode();
            if self.sync.is_some() && !matches!(mode, RuntimeMode::Running) {
                self.cycle_fault("pause/step interrupts synchronized scans");
            }
            if matches!(mode, RuntimeMode::Paused) {
                if let Some(ops) = &state.operations {
                    ops.paused();
                }
                if !paused {
                    self.allowance.since = clock.now();
                }
                paused = true;
                self.observe();
                let next = self.service_before(self.allowance.since + PAUSED_PERIOD, true);
                if let Err(reason) = self.wait_until(next).await {
                    record_fault(self.task.fault, reason);
                    return;
                }
                continue;
            }
            let sync = self.sync.filter(|_| !self.latched());
            if let Some(device) = sync {
                if !self.wait_cycle(device).await {
                    continue;
                }
            }
            let tick = clock.now();
            // One debug step executes every unit once. The first step
            // starts immediately, the rest follow the shortest period.
            // Intervening sampling/command wakeups consume no steps.
            let step = matches!(mode, RuntimeMode::Step { .. }).then(|| request.version());
            if paused
                || sync.is_some()
                || (self.sync.is_some() && !observation_clock)
                || (step.is_some() && step != stepping)
            {
                for c in &mut self.clocks {
                    c.next_due = tick;
                }
                observation_clock = sync.is_none();
                paused = false;
            } else if step.is_some() && self.clocks.iter().any(|c| c.next_due <= tick) {
                for c in &mut self.clocks {
                    c.next_due = c.next_due.min(tick);
                }
            }
            stepping = step;

            self.stall_if_requested(tick).await;
            let mut ran = false;
            for pos in 0..self.order.len() {
                let call = self.order[pos];
                if self.clocks[call.task].next_due > tick {
                    continue;
                }
                ran = true;
                if !self
                    .dispatch(
                        call,
                        mode,
                        sync.is_some(),
                        #[cfg(feature = "scan-trace")]
                        tick_point,
                    )
                    .await
                {
                    // A stopped or faulted invocation leaves partial state.
                    // Never publish it or replace the last clean checkpoint.
                    return;
                }
            }
            if let Some(device) = sync {
                if !matches!(state.mode.load(), RuntimeMode::Running) {
                    self.cycle_fault("pause/step interrupts synchronized scans");
                }
                if !self.latched() {
                    if self.stop_requested() {
                        break;
                    }
                    if let Err(error) = self.devices[device].finish_cycle().await {
                        self.cycle_fault(&format!("cycle commit failed: {error}"));
                    }
                }
            }
            if ran && step.is_some() {
                state.mode.finish_step(request);
            }
            state
                .retain
                .mark_scan(self.progress.iter().map(|c| c.scan_count).sum());
            self.observe();
            if ran {
                self.allowance = Allowance::new(tick);
                self.update_metrics(tick);
                // An earlier wake may already have been consumed when
                // the previous allowance was empty. The new round can
                // service that backlog without waiting yet another tick.
                if sync.is_none() && !self.task.cmd_rx.is_empty() {
                    tokio::task::yield_now().await;
                    continue;
                }
            }
            if sync.is_none() {
                if let Err(reason) = self.sleep_until_next().await {
                    record_fault(self.task.fault, reason);
                    return;
                }
            }
        }
        state
            .retain
            .mark_scan(self.progress.iter().map(|c| c.scan_count).sum());
        if let Some(writer) = self.task.retain_writer.as_deref_mut() {
            queue_retain_values(writer, &self.vms, &self.progress, &self.pulses, true);
        }
    }

    fn observe(&mut self) {
        let clock = self.task.scan_clock;
        let state = self.task.state;
        if self
            .last_sample
            .is_none_or(|t| clock.elapsed_since(t) >= SNAPSHOT_PERIOD)
        {
            self.snapshots.publish(
                &state.snapshot_dropped,
                &self.vms,
                &mut self.io.quality,
                &self.io.health,
                clock.elapsed_since(self.started).as_micros() as u64,
                max_scan_count(&self.progress),
            );
            self.last_sample = Some(clock.now());
        }
        if self.last_flush.elapsed() >= state.retain.sample_interval() {
            if let Some(writer) = self.task.retain_writer.as_deref_mut() {
                queue_retain_values(writer, &self.vms, &self.progress, &self.pulses, false);
            }
            self.last_flush = Instant::now();
        }
    }
}

/// The merged snapshot's scan_count: the max across units (the fastest
/// unit's count — closest analogue of the old single-unit counter).
fn max_scan_count(progress: &[UnitProgress]) -> u64 {
    progress.iter().map(|c| c.scan_count).max().unwrap_or(0)
}

fn queue_retain_values(
    writer: &mut retain::RetainWriter,
    vms: &[Vm],
    progress: &[UnitProgress],
    pulses: &PulseDeadlines,
    final_sample: bool,
) {
    writer.sample(
        |capture, raw| {
            capture.read(vms, raw).ok()?;
            pulses.reset_retained(raw);
            Some(())
        },
        max_scan_count(progress),
        final_sample,
    );
}
