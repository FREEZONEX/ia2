//! `cs sim run` — scenario-driven simulation harness.
//!
//! A live scenario drives the selected server through the debugger API.
//! Virtual scenarios use a private logical clock on that server or, with
//! `--project-dir`, the same engine directly in this process.
//!
//! Scenario file (TOML), executed top to bottom:
//!
//! ```toml
//! description = "tank fills, high alarm raises and acks"
//!
//! [[steps]]                      # let the scan loop settle
//! wait_ms = 300
//!
//! [[steps]]                      # play the plant: set an input
//! set = { var = "inlet_cmd", value = true }
//!
//! [[steps]]                      # assert with a deadline
//! expect = { var = "level", op = "gt", value = 10.0, within_ms = 5000 }
//!
//! [[steps]]                      # safety property over a window
//! expect_never = { var = "overflow", op = "is_true", during_ms = 2000 }
//!
//! [[steps]]                      # alarms are first-class assertables
//! expect_alarm = { id = "level_high", active = true, within_ms = 3000 }
//!
//! [[steps]]                      # fault injection: stall N scans so the
//! inject = { scan_stall_ms = 25 } # scan watchdog trips through its real path
//!
//! [[steps]]                      # assert on the watchdog latch itself:
//! expect_watchdog = { tripped = true, within_ms = 3000 }   # reached by deadline
//! # …or `{ tripped = false, during_ms = 800 }` — HOLDS for the whole window
//! # (the right shape for a negative control before inject)
//!
//! [[steps]]                      # terminal failure, including an infinite loop
//! expect_fault = { contains = "VM execution budget exceeded", within_ms = 5000 }
//! ```
//!
//! Exit codes follow the CLI contract: 0 = every expectation held,
//! 1 = an expectation failed (the report names step, deadline and the
//! last observed value), 2/3 = usage / infrastructure.
//!
//! `--trace out.jsonl` records every polled sample for post-mortem;
//! `--keep-running` leaves the program running after the scenario.

mod number;
mod samples;
use ia2_engine::SimulationClamp;
use project::scenario::{
    default_within, validate, AlarmStep, ExpectStep, NeverStep, Scenario, Step,
};
mod virtual_clock;
use project::NumericValue as Number;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::http::{url_encode, Client, UsageError};

const POLL_MS: u64 = 100;

type TraceFile = std::io::BufWriter<std::fs::File>;

#[derive(serde::Serialize)]
#[serde(untagged)]
enum Trace<'a> {
    Snapshot {
        snapshot: &'a serde_json::Value,
        step: usize,
    },
    Status {
        status: &'a serde_json::Value,
        step: usize,
    },
}

impl Trace<'_> {
    /// Stream borrowed values in chunks. Flush at each record boundary
    /// so live readers see complete lines and a failed write fails the step.
    fn append(self, file: &mut TraceFile) -> Result<(), StepError> {
        serde_json::to_writer(&mut *file, &self)
            .map_err(std::io::Error::from)
            .and_then(|()| file.write_all(b"\n"))
            .and_then(|()| file.flush())
            .context("writing trace file")
            .map_err(StepError::Fatal)
    }
}

pub(crate) struct SimArgs<'a> {
    pub scenario: &'a str,
    pub program: Option<&'a str>,
    pub trace: Option<&'a str>,
    pub virtual_time: bool,
    pub project_dir: Option<&'a std::path::Path>,
    pub watch: &'a [String],
    pub keep_running: bool,
    pub no_run: bool,
}

/// Neither clock should replace a pipe or wait for a reader before it starts.
/// Keep symlinks to regular files working, including after the live preflight.
fn trace_target(path: &Path, scenario: &Path) -> Result<PathBuf> {
    let target = match path.canonicalize() {
        Ok(target) => target,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(path.into()),
        Err(e) => return Err(e.into()),
    };
    if !target.metadata()?.is_file() {
        bail!("expected a regular file for the trace");
    }
    if project::same_file(scenario, &target)? {
        bail!("trace would overwrite the scenario");
    }
    Ok(target)
}

pub(crate) fn cmd_sim_run(client: &Client, args: &SimArgs<'_>, json: bool) -> Result<i32> {
    let trace_path = args
        .trace
        .map(|path| {
            trace_target(path.as_ref(), args.scenario.as_ref())
                .with_context(|| format!("checking trace file {path}"))
        })
        .transpose()
        .map_err(UsageError::wrap)?;
    let text = std::fs::read_to_string(args.scenario)
        .with_context(|| format!("reading {}", args.scenario))
        .map_err(UsageError::wrap)?;
    let scenario: Scenario = toml::from_str(&text)
        .with_context(|| format!("parsing {}", args.scenario))
        .map_err(UsageError::wrap)?;
    validate(&scenario)
        .map_err(anyhow::Error::msg)
        .map_err(UsageError::wrap)?;

    if args.virtual_time {
        return virtual_clock::run(client, args, &text, &scenario, trace_path.as_deref(), json);
    }

    if let Some(d) = &scenario.description {
        eprintln!("sim: {d}");
    }

    // Probe before starting. A server predating run selection would
    // silently ignore our guard and stop an unrelated successor.
    let status = client.get("/api/runtime/status")?;
    if status.get("run_id").is_none() {
        bail!("server lacks run_id support, refusing to start an unguarded scenario");
    }
    if args.no_run && status["running"].as_bool() != Some(true) {
        bail!("--no-run requires a running program");
    }
    // Verify writability before starting a run. Keep existing samples
    // intact until the host has actually admitted the requested program.
    let mut trace = match trace_path {
        Some(path) => Some(
            project::open_regular(&path, std::fs::OpenOptions::new().write(true).create(true))
                .map(|file| TraceFile::with_capacity(64 * 1024, file))
                .with_context(|| format!("creating trace file {}", path.display()))
                .map_err(UsageError::wrap)?,
        ),
        None => None,
    };

    let run = if args.no_run {
        client.for_run(&status)?
    } else {
        let body = match args.program {
            Some(p) => serde_json::json!({ "program": p }),
            None => serde_json::json!({}),
        };
        client.for_run(&client.post("/api/run", &body)?)?
    };

    let started = Instant::now();
    let mut clamps = Vec::new();
    let result = execute(&run, &scenario, &mut trace, &mut clamps);
    // Attempt cleanup on *every* exit, including assertion, trace and
    // transport failures. A missing stop receipt can never yield success.
    let retired = if args.no_run || args.keep_running {
        None
    } else {
        Some(stop_scenario(&run).map_err(|error| {
            match &result {
                Err(cause) => eprintln!("scenario error: {cause:#}"),
                Ok(failures) if !failures.is_empty() => eprintln!("{}", failures.join("; ")),
                _ => {}
            }
            error.context("scenario stop unconfirmed")
        })?)
    };
    let mut failures = result?;
    if let Some(status) = &retired {
        // A scan already in progress at Stop can still trip or fault.
        if let Some(problem) = end_failure(&scenario, status, true)? {
            if !failures.contains(&problem) {
                failures.push(problem);
            }
        }
    }
    let passed = failures.is_empty();
    let status = match retired {
        Some(status) => status,
        None if !passed || scenario.steps.iter().any(|s| s.expect_fault.is_some()) => {
            run.get("/api/runtime/status")?
        }
        None => serde_json::Value::Null,
    };
    let trace = status.get("fault_trace");
    if json {
        let mut summary = serde_json::json!({
            "ok": passed,
            "scenario": args.scenario,
            "steps": scenario.steps.len(),
            "elapsed_ms": started.elapsed().as_millis() as u64,
            "failures": failures,
        });
        if let Some(trace) = trace {
            summary["fault_trace"] = trace.clone();
        }
        if !clamps.is_empty() {
            summary["clamps"] = serde_json::to_value(clamps)?;
        }
        crate::http::print_json(&summary)?;
    } else if passed {
        eprintln!(
            "✓ scenario passed — {} step(s) in {:.1}s",
            scenario.steps.len(),
            started.elapsed().as_secs_f64()
        );
    } else {
        eprintln!("✗ scenario FAILED — {}", failures.join("; "));
    }
    if !json {
        if let Some(trace) = trace {
            eprint!(
                "{}",
                super::runtime::format_trace(&serde_json::from_value(trace.clone())?)
            );
        }
    }
    Ok(if passed { 0 } else { 1 })
}

/// A Stop receipt only releases the live slot. Do not report a passing
/// scenario while an adapter can still be writing or has refused its reset.
fn stop_scenario(run: &Client) -> Result<serde_json::Value> {
    run.post("/api/stop", &serde_json::json!({}))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut delay = Duration::from_millis(10);
    loop {
        let status = run.get("/api/runtime/status")?;
        if status["running"].as_bool() != Some(false) {
            bail!("scenario still running after Stop");
        }
        let receipt = &status["teardown"];
        match receipt["pending"].as_bool() {
            Some(false) => {
                match receipt.get("error") {
                    Some(serde_json::Value::Null) => {}
                    Some(serde_json::Value::String(error)) => bail!("{error}"),
                    _ => bail!("invalid device teardown result"),
                }
                return Ok(status);
            }
            Some(true) => {
                if Instant::now() >= deadline {
                    bail!("device teardown still pending after 10 seconds");
                }
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(200));
            }
            None => bail!("server did not provide a teardown receipt"),
        }
    }
}

fn execute(
    client: &Client,
    scenario: &Scenario,
    trace: &mut Option<TraceFile>,
    clamps: &mut Vec<SimulationClamp>,
) -> Result<Vec<String>> {
    if let Some(file) = trace {
        file.get_ref().set_len(0).context("resetting trace file")?;
    }
    let mut sample_after = 0;
    for (i, step) in scenario.steps.iter().enumerate() {
        let n = i + 1;
        match run_step(client, step, n, trace, &mut sample_after, clamps) {
            Ok(desc) => eprintln!("  ✓ step {n}: {desc}"),
            Err(StepError::Assertion(msg)) => {
                eprintln!("  ✗ step {n}: {msg}");
                return Ok(vec![format!("step {n}: {msg}")]);
            }
            Err(StepError::Fatal(err)) => return Err(err.context(format!("step {n}"))),
        }
    }
    let status = client.get("/api/runtime/status")?;
    Ok(end_failure(scenario, &status, false)?.into_iter().collect())
}

/// A latched run can still advance its counters and satisfy variable
/// assertions. Check both the live slot and the final Stop receipt.
fn end_failure(
    scenario: &Scenario,
    status: &serde_json::Value,
    stopped: bool,
) -> Result<Option<String>> {
    let running = status["running"].as_bool().context("missing run state")?;
    let fault = status["last_error"].as_str();
    let expects_fault = scenario.steps.iter().any(|s| s.expect_fault.is_some());
    if !expects_fault && ((!running && !stopped) || fault.is_some()) {
        return Ok(Some(format!(
            "program ended unexpectedly: {}",
            status["last_error"]
        )));
    }
    let state = if running { status } else { &status["teardown"] };
    let tripped = state["watchdog_tripped"]
        .as_bool()
        .context("missing watchdog result, use a matching server")?;
    let expected = scenario
        .steps
        .iter()
        .any(|s| s.expect_watchdog.as_ref().is_some_and(|w| w.tripped));
    if tripped && !expected {
        let reason = state["latch_reason"].as_str();
        // The terminal fault itself can inhibit outputs (for example
        // a VM budget trap). A different, earlier latch still fails.
        if !expects_fault || reason.is_none() || reason != fault {
            let reason = reason.unwrap_or("unknown reason");
            let mut message = format!("unexpected output inhibition: {reason}");
            if let Some(detail) = super::runtime::watchdog_detail(&state["timer"]) {
                message.push_str(&format!(" ({detail})"));
            }
            return Ok(Some(message));
        }
    }
    Ok(None)
}

struct Window {
    start: Instant,
    length: Duration,
}

impl Window {
    fn new(ms: u64) -> Self {
        Self {
            start: Instant::now(),
            length: Duration::from_millis(ms),
        }
    }

    fn remaining(&self) -> Duration {
        self.length.saturating_sub(self.start.elapsed())
    }

    fn poll(&self) -> bool {
        let remaining = self.remaining();
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(POLL_MS)));
        true
    }
}

enum StepError {
    /// A scenario expectation failed (exit code 1).
    Assertion(String),
    /// An API, transport, usage, or trace-I/O error (propagates exit code 2/3).
    Fatal(anyhow::Error),
}

/// One step. Ok(human description) / Err(StepError).
fn run_step(
    client: &Client,
    step: &Step,
    n: usize,
    trace: &mut Option<TraceFile>,
    sample_after: &mut u64,
    clamps: &mut Vec<SimulationClamp>,
) -> std::result::Result<String, StepError> {
    if let Some(ms) = step.wait_ms {
        let wait = Window::new(ms);
        while wait.poll() {
            // Check run identity even across a long wait. A terminal
            // fault may be intentional and asserted in the next step.
            client
                .get("/api/runtime/status")
                .map_err(StepError::Fatal)?;
        }
        return Ok(format!("wait {ms}ms"));
    }
    if let Some(set) = &step.set {
        let raw = set.engineering();
        let write = super::runtime::parse_value(client, &set.var, &raw)
            .with_context(|| format!("set {}", set.var))
            .map_err(StepError::Fatal)?;
        let mut payload = serde_json::json!({ "value": write.encoded });
        let duration = if let Some(ms) = set.pulse_ms {
            payload["pulse_ms"] = ms.into();
            format!(" (pulse {ms}ms)")
        } else {
            String::new()
        };
        let receipt = write
            .run
            .post(
                &format!("/api/runtime/variables/{}", url_encode(&set.var)),
                &payload,
            )
            .with_context(|| format!("set {}", set.var))
            .map_err(StepError::Fatal)?;
        *sample_after = receipt["sample_after"]
            .as_u64()
            .context("write response lacks a sample sequence")
            .map_err(StepError::Fatal)?;
        let applied: ia2_engine::DebugValue = serde_json::from_value(receipt["value"].clone())
            .context("write response lacks a valid applied value")
            .map_err(StepError::Fatal)?;
        let changed = if let Some(change) =
            SimulationClamp::from_write(n, set, write.ty, write.encoded, applied)
                .map_err(|e| StepError::Fatal(anyhow::Error::msg(e)))?
        {
            let detail = format!(" (clamped, applied {})", change.applied);
            clamps.push(change);
            detail
        } else {
            String::new()
        };
        return Ok(format!("set {} := {raw}{duration}{changed}", set.var));
    }
    if step.expect.is_some() || step.expect_never.is_some() || step.expect_alarm.is_some() {
        return samples::observe(client, step, n, trace, *sample_after);
    }
    if let Some(inj) = &step.inject {
        let mut body = serde_json::json!({ "stall_ms": inj.scan_stall_ms });
        if let Some(n) = inj.scans {
            body["scans"] = serde_json::json!(n);
        }
        client
            .post("/api/runtime/inject-scan-stall", &body)
            .context("inject")
            .map_err(StepError::Fatal)?;
        return Ok(format!(
            "inject scan stall {}ms x {}",
            inj.scan_stall_ms,
            inj.scans
                .map(|n| n.to_string())
                .unwrap_or_else(|| "default".into())
        ));
    }
    if let Some(wd) = &step.expect_watchdog {
        let read_tripped = || -> std::result::Result<bool, StepError> {
            let status = client
                .get("/api/runtime/status")
                .context("expect_watchdog")
                .map_err(StepError::Fatal)?;
            // A missing field must FAIL, not read as `false`. Against a
            // runtime that predates the latch, `unwrap_or(false)` turned
            // `tripped = false` into a hollow pass: the negative control
            // that guards every scenario below it asserted nothing.
            let tripped = status
                .get("watchdog_tripped")
                .and_then(|v| v.as_bool())
                .ok_or_else(|| {
                    StepError::Assertion(
                        "expect_watchdog: /api/runtime/status carries no boolean \
                         `watchdog_tripped` — this runtime predates the watchdog \
                         latch, so the step cannot be evaluated (upgrade the \
                         runtime, or drop the step)"
                            .to_string(),
                    )
                })?;
            // Nothing running ⇒ the latch means nothing. Without this a
            // scenario whose program never started still "passed" its
            // `tripped = false` control.
            let running = status
                .get("running")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !running {
                return Err(StepError::Assertion(
                    "expect_watchdog: no program is running — the \
                     watchdog state is not meaningful (did the program \
                     fail to start?)"
                        .to_string(),
                ));
            }
            Ok(tripped)
        };
        let word = |b: bool| {
            if b {
                "tripped (latched)"
            } else {
                "not tripped"
            }
        };
        if let Some(during_ms) = wd.during_ms {
            // Hold semantics: the state must match at EVERY poll in the
            // window. First counterexample fails the step.
            let deadline = Window::new(during_ms);
            loop {
                let now = read_tripped()?;
                if now != wd.tripped {
                    return Err(StepError::Assertion(format!(
                        "watchdog became {} inside the {during_ms}ms window (required: stays {})",
                        word(now),
                        word(wd.tripped),
                    )));
                }
                if !deadline.poll() {
                    return Ok(format!("watchdog {} for {during_ms}ms", word(wd.tripped)));
                }
            }
        }
        // Eventually semantics (default): reached by the deadline.
        let within_ms = wd.within_ms.unwrap_or_else(default_within);
        let deadline = Window::new(within_ms);
        loop {
            let last = read_tripped()?;
            if last == wd.tripped {
                return Ok(format!("watchdog {}", word(wd.tripped)));
            }
            if !deadline.poll() {
                return Err(StepError::Assertion(format!(
                    "watchdog_tripped stayed {last} for {within_ms}ms (expected {})",
                    wd.tripped
                )));
            }
        }
    }
    if let Some(expected) = &step.expect_fault {
        let deadline = Window::new(expected.within_ms);
        loop {
            let status = client
                .get("/api/runtime/status")
                .context("expect_fault")
                .map_err(StepError::Fatal)?;
            let running = status
                .get("running")
                .and_then(|v| v.as_bool())
                .ok_or_else(|| {
                    StepError::Assertion("expect_fault: status carries no boolean running".into())
                })?;
            let error = match status.get("last_error") {
                Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(s)) => Some(s.as_str()),
                _ => {
                    return Err(StepError::Assertion(
                        "expect_fault: status carries no string/null last_error".into(),
                    ))
                }
            };
            if let Some(file) = trace {
                Trace::Status {
                    status: &status,
                    step: n,
                }
                .append(file)?;
            }
            if !running && error.is_some_and(|message| message.contains(&expected.contains)) {
                return Ok(format!(
                    "runtime stopped with fault: {}",
                    error.unwrap_or_default()
                ));
            }
            if !deadline.poll() {
                return Err(StepError::Assertion(format!(
                    "expected stopped runtime with fault containing {:?}; running={running}, last_error={error:?}",
                    expected.contains
                )));
            }
        }
    }
    Err(StepError::Assertion("empty step (write one of: wait_ms / set / expect / expect_never / expect_alarm / inject / expect_watchdog / expect_fault)".into()))
}

#[cfg(test)]
mod tests {
    use super::number::numeric_value;
    use super::*;
    use project::scenario::CmpOp;

    #[test]
    fn an_expected_fault_requires_a_nonempty_reason_and_its_own_step() {
        for source in [
            "[[steps]]\nexpect_fault = { contains = ' ' }",
            "[[steps]]\nwait_ms = 1\nexpect_fault = { contains = 'budget' }",
        ] {
            let scenario: Scenario = toml::from_str(source).unwrap();
            assert!(validate(&scenario).is_err());
        }
        let scenario: Scenario =
            toml::from_str("[[steps]]\nexpect_fault = { contains = 'budget' }").unwrap();
        validate(&scenario).unwrap();
    }

    #[test]
    fn scenario_parses_and_validates() {
        let s: Scenario = toml::from_str(
            r#"
description = "demo"
[[steps]]
wait_ms = 100
[[steps]]
set = { var = "inlet", value = true }
[[steps]]
expect = { var = "level", op = "gt", value = 10.0, within_ms = 500 }
[[steps]]
expect_never = { var = "overflow", op = "is_true", during_ms = 200 }
[[steps]]
expect_alarm = { id = "level_high", within_ms = 300 }
"#,
        )
        .unwrap();
        validate(&s).unwrap();
        assert_eq!(s.steps.len(), 5);
        assert!(s.steps[4].expect_alarm.as_ref().unwrap().active);
    }

    #[test]
    fn ambiguous_step_rejected() {
        let s: Scenario = toml::from_str(
            r#"
[[steps]]
wait_ms = 100
set = { var = "x", value = 1 }
"#,
        )
        .unwrap();
        assert!(validate(&s).is_err());
    }

    #[test]
    fn unknown_field_rejected_at_parse() {
        let r = toml::from_str::<Scenario>(
            r#"
[[steps]]
expcet = { var = "x", op = "gt", value = 1.0 }
"#,
        );
        assert!(r.is_err(), "typo'd field must not be silently ignored");
    }

    #[test]
    fn cmp_ops_and_value_decode() {
        assert!(CmpOp::Gt.eval(Number::from(2.0), Some(Number::from(1.0))));
        assert!(CmpOp::IsTrue.eval(Number::from(1_i64), None));
        assert!(!CmpOp::IsTrue.eval(Number::from(0_i64), None));
        let v = serde_json::json!({ "name": "x", "type_name": "WORD", "value": "16#FF" });
        assert_eq!(numeric_value(&v), Some(Number::from(255_i64)));
        let b = serde_json::json!({ "name": "b", "type_name": "BOOL", "value": "TRUE" });
        assert_eq!(numeric_value(&b), Some(Number::from(1_i64)));
        // Raw IEEE-754 bits take precedence over rounded display strings.
        let exact = 1.2345679f32;
        let r = serde_json::json!({
            "name": "r",
            "type_name": "REAL",
            "bits": exact.to_bits() as u64,
            "value": "1.23"
        });
        assert_eq!(numeric_value(&r), Some(Number::from(exact as f64)));
        // expect_never rejects non-zero value with is_true/is_false.
        let bad_never: Scenario = toml::from_str(
            "[[steps]]\nexpect_never = { var = 'x', op = 'is_true', value = 1.0, during_ms = 100 }\n",
        )
        .unwrap();
        assert!(validate(&bad_never).is_err());
    }
}
