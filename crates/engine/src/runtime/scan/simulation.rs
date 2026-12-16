//! Isolated cold runs. Advance directly to a task release, without
//! owning a live run, opening an adapter or publishing a checkpoint.
mod calendar;
mod recording;
use super::*;
use crate::{
    monitor::{numeric_reading, AlarmEngine},
    RunPlan,
};
use calendar::Calendar;
use project::{
    scenario::{self, Scenario, Step},
    NumericValue,
};
use recording::Recorder;
pub use recording::{SimulationTrace, TraceColumn, TraceRow};
use serde::Serialize;

const MAX_STEPS: usize = 4096;
const MAX_INVOCATIONS: u64 = 1_000_000;
const HORIZON: Duration = Duration::from_secs(365 * 86400);
const WORK_LIMIT: Duration = Duration::from_secs(5);

#[derive(Debug, Serialize, serde::Deserialize)]
pub struct SimulationReport {
    pub ok: bool,
    pub steps: usize,
    pub completed_steps: usize,
    pub simulated_us: u64,
    pub releases: u64,
    pub invocations: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub simulated_devices: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gear_ticks: Option<u64>,
    pub failures: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clamps: Vec<SimulationClamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fault: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fault_trace: Option<FaultTrace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<SimulationTrace>,
}

/// Preserve both the requested and the effective engineering value.
/// A JSON number would lose precision for 64-bit identifiers.
#[derive(Debug, Serialize, serde::Deserialize)]
pub struct SimulationClamp {
    pub step: usize,
    pub variable: String,
    pub requested: String,
    pub applied: String,
}

impl SimulationClamp {
    pub fn from_write(
        step: usize,
        set: &scenario::SetStep,
        ty: Scalar,
        requested: DebugValue,
        applied: DebugValue,
    ) -> Result<Option<Self>, String> {
        if applied == requested {
            return Ok(None);
        }
        if applied.scalar() != requested.scalar() {
            return Err("applied value has a different encoding".into());
        }
        let applied = match applied.word() {
            Some(word) if ty == Scalar::Real => f32::from_bits(word as u32).to_string(),
            Some(word) => ty.debug_integer(word).to_string(),
            None => applied.to_string(),
        };
        Ok(Some(Self {
            step,
            variable: set.var.clone(),
            requested: set.engineering(),
            applied,
        }))
    }
}

impl RunPlan {
    pub fn simulate(
        self,
        scenario: &Scenario,
        stop: &AtomicBool,
    ) -> Result<SimulationReport, String> {
        self.simulate_watching(scenario, &[], stop)
    }

    pub fn simulate_watching(
        self,
        scenario: &Scenario,
        watch: &[String],
        stop: &AtomicBool,
    ) -> Result<SimulationReport, String> {
        scenario::validate(scenario)?;
        if scenario.steps.len() > MAX_STEPS {
            return Err(format!("virtual runs support at most {MAX_STEPS} steps"));
        }
        if self.schedule.units.is_empty() {
            return Err("virtual runs require a nonempty task schedule".into());
        }
        if self.operations.is_some()
            || self.retained_words() != 0
            || !self.retain_policy.required.is_empty()
        {
            return Err("operation contracts and RETAIN recovery require a live run".into());
        }
        for (i, step) in scenario.steps.iter().enumerate() {
            if step.inject.is_some() || step.expect_watchdog.is_some() {
                return Err(format!(
                    "step {}: injection and watchdog assertions require a live run",
                    i + 1
                ));
            }
            if step.expect_fault.is_some() && i + 1 != scenario.steps.len() {
                return Err("a virtual fault assertion must be the last step".into());
            }
        }
        let mut run = Simulation::new(
            &self.schedule,
            &self.governance,
            self.alarms,
            &self.devices,
            self.iomap.mappings,
            stop,
        )?;
        run.recorder = Recorder::bind(&self.schedule.units, &run.bindings, watch)?;
        let mut completed = 0;
        let mut failures = vec![];
        for (index, step) in scenario.steps.iter().enumerate() {
            run.step_number = index + 1;
            if let Err(error) = run.step(step) {
                failures.push(format!("step {}: {error}", index + 1));
                break;
            }
            completed += 1;
        }
        if failures.is_empty() && run.fault.is_none() {
            // Never report a write as successful without letting the
            // instance consume it. This also catches a final scan fault.
            if let Err(reason) = run.finish() {
                failures.push(reason);
            }
        }
        Ok(SimulationReport {
            ok: failures.is_empty(),
            steps: scenario.steps.len(),
            completed_steps: completed,
            simulated_us: run.time_us(),
            releases: run.releases,
            invocations: run.invocations,
            simulated_devices: self.devices.into_iter().map(|d| d.name).collect(),
            gear_ticks: run.io.as_ref().map(|io| io.ticks),
            failures,
            clamps: run.clamps,
            fault: run.fault,
            fault_trace: run.fault_trace,
            trace: run.recorder.map(|r| r.trace),
        })
    }
}

#[derive(Clone, Copy)]
struct Signal {
    target: VarSlot,
    ty: Scalar,
}

struct Simulation<'a> {
    units: &'a [ProgramUnit],
    origins: &'a [crate::Origin],
    vms: Vec<Vm<'a>>,
    bindings: Bindings,
    io: Option<io::VirtualIo>,
    policy: WritePolicy,
    order: Vec<Invocation>,
    calendar: Calendar,
    pulses: PulseDeadlines,
    fresh: Vec<bool>,
    alarms: AlarmEngine,
    sources: Vec<Signal>,
    origin: Instant,
    now: Instant,
    stop: &'a AtomicBool,
    fault: Option<String>,
    fault_trace: Option<FaultTrace>,
    clamps: Vec<SimulationClamp>,
    recorder: Option<Recorder<'a>>,
    step_number: usize,
    releases: u64,
    invocations: u64,
}

fn resolve(bindings: &Bindings, name: &str) -> Result<VarSlot, String> {
    bindings
        .lookup(name)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("unknown variable '{name}'"))
}

fn signal(units: &[ProgramUnit], bindings: &Bindings, name: &str) -> Result<Signal, String> {
    let target = resolve(bindings, name)?;
    let (unit, slot) = target;
    let ty = units[unit]
        .compiled
        .debug()
        .var(slot)
        .and_then(|v| v.scalar)
        .filter(|t| !t.is_text())
        .ok_or_else(|| format!("'{name}' has no numeric scalar reading"))?;
    Ok(Signal { target, ty })
}

impl<'a> Simulation<'a> {
    fn new(
        crate::CompiledSchedule { units, origins }: &'a crate::CompiledSchedule,
        governance: &WriteGovernance,
        defs: Vec<project::AlarmDef>,
        devices: &[project::Device],
        mappings: Vec<Mapping>,
        stop: &'a AtomicBool,
    ) -> Result<Self, String> {
        let vms = start_instances(units)?;
        let bindings = Bindings::new(units);
        let io = io::VirtualIo::new(devices, mappings, units, &bindings)?;
        let policy = WritePolicy::bind(governance, units);
        let alarms = AlarmEngine::new(defs);
        let sources = alarms
            .process_tags()
            .map(|name| signal(units, &bindings, name))
            .collect::<Result<_, _>>()?;
        let (order, _) = schedule(units);
        let origin = Instant::now();
        let calendar = Calendar::new(units, &order, origin);
        Ok(Self {
            units,
            origins,
            vms,
            bindings,
            io,
            policy,
            order,
            calendar,
            pulses: PulseDeadlines::default(),
            fresh: vec![false; units.len()],
            alarms,
            sources,
            origin,
            now: origin,
            stop,
            fault: None,
            fault_trace: None,
            clamps: Vec::new(),
            recorder: None,
            step_number: 0,
            releases: 0,
            invocations: 0,
        })
    }

    fn time_us(&self) -> u64 {
        self.now.duration_since(self.origin).as_micros() as u64
    }

    fn read(&self, signal: Signal) -> Result<Option<NumericValue>, String> {
        let (unit, slot) = signal.target;
        let bits = self.vms[unit]
            .read_variable_raw(slot)
            .map_err(|t| format!("read failed: {t:?}"))?;
        Ok(numeric_reading(signal.ty, bits))
    }

    fn set(&mut self, set: &scenario::SetStep) -> Result<(), String> {
        let name = &set.var;
        let Signal { target, ty } = signal(self.units, &self.bindings, name)?;
        let (unit, slot) = target;
        let requested = DebugValue::engineering(ty, &set.engineering())?;
        let value = self
            .policy
            .apply(name, target, requested)
            .map_err(|e| e.to_string())?;
        let bits = encode_write(self.units[unit].compiled.debug(), slot, name, value)
            .map_err(|e| e.to_string())?;
        self.vms[unit]
            .write_variable_raw(slot, bits)
            .map_err(|t| format!("set {name}: {t:?}"))?;
        if let Some(change) =
            SimulationClamp::from_write(self.step_number, set, ty, requested, value)?
        {
            self.clamps.push(change);
        }
        self.pulses.set(
            target,
            set.pulse_ms
                .map(|ms| self.now + Duration::from_millis(ms.into())),
            None,
        );
        self.fresh[unit] = false;
        Ok(())
    }

    fn check_work(&self) -> Result<(), String> {
        Self::check_time(self.stop, self.origin)
    }

    fn check_time(stop: &AtomicBool, origin: Instant) -> Result<(), String> {
        if stop.load(Ordering::Relaxed) || origin.elapsed() >= WORK_LIMIT {
            return Err("virtual simulation cancelled or exceeded the 5 s host time limit".into());
        }
        Ok(())
    }

    fn advance(&mut self, when: Instant) -> Result<(), String> {
        if let Some(io) = &mut self.io {
            let us = when.duration_since(self.origin).as_micros() as u64;
            io.advance(us, || Self::check_time(self.stop, self.origin))?;
        }
        self.now = when;
        Ok(())
    }

    // All tasks due together see one logical timestamp. A fault ends
    // the run before any partial release can satisfy an assertion.
    fn release(&mut self, when: Instant) -> Result<(), String> {
        // The step or preceding release already checked the work limit.
        // Device ticks and each invocation check it again below.
        self.advance(when)?;
        while let Some((unit, slot)) = self.pulses.pop_expired(when) {
            self.vms[unit]
                .write_variable(slot, 0)
                .map_err(|t| format!("pulse reset: {t:?}"))?;
            self.fresh[unit] = false;
        }
        let us = self.time_us();
        for pos in self.calendar.take(when) {
            self.check_work()?;
            if self.invocations == MAX_INVOCATIONS {
                return Err(format!(
                    "virtual simulation exceeds {MAX_INVOCATIONS} invocations"
                ));
            }
            self.invocations += 1;
            let i = self.order[pos].unit;
            let unit = &self.units[i];
            let vm = &mut self.vms[i];
            if let Some(io) = &self.io {
                io.read(i, vm)?;
            }
            let fault = match run_scan(vm, us, self.stop) {
                Ok(ScanOutcome::Completed) => {
                    if let Some(io) = &mut self.io {
                        io.write(i, vm)?;
                    }
                    self.fresh[i] = true;
                    continue;
                }
                Ok(ScanOutcome::Stopped) => return Err("virtual simulation cancelled".into()),
                Ok(ScanOutcome::BudgetExceeded(budget)) => VmFault::Budget(budget),
                Err(trap) => VmFault::Trap(trap),
            };
            // A host timeout cannot satisfy a deterministic fault assertion.
            let timed_out = matches!(fault, VmFault::Budget(ia2_st::Budget::Time(_)));
            let invocation = us / unit.interval().as_micros() as u64 + 1;
            let (message, trace) = fault.describe(unit, vm, self.origins, invocation, us);
            self.fault_trace = Some(trace);
            if timed_out {
                return Err(message);
            }
            self.check_work()?;
            self.fault = Some(message);
            return Ok(());
        }
        self.releases += 1;
        if let Some(recorder) = &mut self.recorder {
            recorder.record(&self.vms, self.step_number, us)?;
        }
        for (index, &source) in self.sources.iter().enumerate() {
            if self.fresh[source.target.0] {
                let value = self.read(source)?;
                self.alarms.sample_local(index, value, us);
            }
        }
        self.check_work()
    }

    fn finish(&mut self) -> Result<(), String> {
        while self.fresh.contains(&false) {
            let when = self.calendar.next();
            if when.duration_since(self.origin) > HORIZON {
                return Err("simulation exceeds the one-year logical time limit".into());
            }
            self.release(when)?;
            if let Some(reason) = &self.fault {
                return Err(reason.clone());
            }
        }
        self.check_work()
    }

    /// Include both endpoints, also when a deadline coincides with a
    /// release. Waiting between releases only advances the logical clock.
    fn observe(
        &mut self,
        ms: u64,
        mut test: impl FnMut(&Self) -> Result<bool, String>,
    ) -> Result<bool, String> {
        let duration = Duration::from_millis(ms);
        if duration > HORIZON.saturating_sub(self.now.duration_since(self.origin)) {
            return Err("simulation exceeds the one-year logical time limit".into());
        }
        let end = self.now + duration;
        loop {
            if test(self)? {
                return Ok(true);
            }
            if let Some(reason) = &self.fault {
                return Err(reason.clone());
            }
            let when = self.calendar.next();
            if when > end {
                self.advance(end)?;
                return Ok(false);
            }
            self.release(when)?;
        }
    }

    fn step(&mut self, step: &Step) -> Result<(), String> {
        self.check_work()?;
        if let Some(set) = &step.set {
            return self.set(set);
        }
        if let Some(ms) = step.wait_ms {
            self.observe(ms, |_| Ok(false))?;
            return Ok(());
        }
        if let Some(fault) = &step.expect_fault {
            self.observe(fault.within_ms, |s| Ok(s.fault.is_some()))?;
            return match &self.fault {
                Some(reason) if reason.contains(&fault.contains) => Ok(()),
                Some(reason) => Err(format!(
                    "expected fault containing {:?}, got {reason}",
                    fault.contains
                )),
                None => Err(format!(
                    "expected fault containing {:?} within {} ms",
                    fault.contains, fault.within_ms
                )),
            };
        }
        if let Some(alarm) = &step.expect_alarm {
            let index = self
                .alarms
                .process_index(&alarm.id)
                .ok_or_else(|| format!("unknown alarm '{}'", alarm.id))?;
            let unit = self.sources[index].target.0;
            if self.observe(alarm.within_ms, |s| {
                if s.fault.is_some() || !s.fresh[unit] {
                    return Ok(false);
                }
                if s.read(s.sources[index])?.is_none() {
                    return Err(format!("alarm '{}' has no valid reading", alarm.id));
                }
                Ok(s.alarms.active(index) == alarm.active)
            })? {
                return Ok(());
            }
            return Err(format!(
                "expected alarm '{}' active={} within {} ms",
                alarm.id, alarm.active, alarm.within_ms
            ));
        }
        let (name, op, value, ms, never) = if let Some(e) = &step.expect {
            (&e.var, e.op, e.value, e.within_ms, false)
        } else if let Some(e) = &step.expect_never {
            (&e.var, e.op, e.value, e.during_ms, true)
        } else {
            return Err("unsupported step".into());
        };
        let input = signal(self.units, &self.bindings, name)?;
        let mut last = None;
        let matched = self.observe(ms, |s| {
            if s.fault.is_some() || !s.fresh[input.target.0] {
                return Ok(false);
            }
            let n = s
                .read(input)?
                .filter(|n| n.is_finite())
                .ok_or_else(|| format!("'{name}' has no finite reading"))?;
            last = Some(n);
            Ok(op.eval(n, value))
        })?;
        let observed =
            last.ok_or_else(|| format!("no completed scan of '{name}' within {ms} ms"))?;
        if matched == never {
            let condition = op.describe(value);
            return Err(if never {
                format!("'{name}' {condition} during exclusion window, observed {observed}")
            } else {
                format!("expected '{name}' {condition} within {ms} ms, last observed {observed}")
            });
        }
        Ok(())
    }
}
