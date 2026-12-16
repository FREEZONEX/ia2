//! Wait for samples by sequence. Variable observations do not run on an
//! independent poll timer. A negative window needs a gap-free series of
//! published samples that spans the requested duration on the run clock.
use super::{
    default_within, number::numeric_value, AlarmStep, Client, ExpectStep, NeverStep, Number, Step,
    StepError, Trace, TraceFile, Window,
};
use anyhow::Context;
use serde_json::Value;
use std::time::Duration;

type Result<T> = std::result::Result<T, StepError>;

pub(super) fn observe(
    client: &Client,
    step: &Step,
    number: usize,
    trace: &mut Option<TraceFile>,
    after: u64,
) -> Result<String> {
    let mut samples = Samples {
        client,
        number,
        trace: trace.as_mut(),
        after,
    };
    if let Some(expect) = &step.expect {
        samples.eventually(expect)
    } else if let Some(never) = &step.expect_never {
        samples.never(never)
    } else {
        samples.alarm(
            step.expect_alarm
                .as_ref()
                .expect("validated observation step"),
        )
    }
}

struct Samples<'a> {
    client: &'a Client,
    number: usize,
    trace: Option<&'a mut TraceFile>,
    after: u64,
}

impl Samples<'_> {
    fn next(&mut self, deadline: &Window, ordered: bool) -> Result<Option<Value>> {
        let order = if ordered { "&next=true" } else { "" };
        loop {
            let ms = deadline.remaining().as_millis().min(5_000);
            let snapshot = self
                .client
                .get(&format!(
                    "/api/runtime/snapshot?after={}&wait_ms={ms}{order}",
                    self.after
                ))
                .map_err(StepError::Fatal)?;
            if let Some(output) = &mut self.trace {
                Trace::Snapshot {
                    snapshot: &snapshot,
                    step: self.number,
                }
                .append(output)?;
            }
            if !snapshot.is_null() {
                let sequence = snapshot["sequence"]
                    .as_u64()
                    .filter(|seq| *seq > self.after)
                    .context("server did not honor the snapshot sequence guard")
                    .map_err(StepError::Fatal)?;
                self.after = sequence;
                return Ok(Some(snapshot));
            }
            // A timeout returns null. Finish on the last sub-millisecond
            // remainder instead of spinning on a zero-length server wait.
            if deadline.remaining() < Duration::from_millis(1) {
                return Ok(None);
            }
        }
    }

    fn eventually(&mut self, exp: &ExpectStep) -> Result<String> {
        let window = Window::new(exp.within_ms);
        let mut observed = None;
        while let Some(snapshot) = self.next(&window, false)? {
            let value = read(&snapshot, &exp.var)?;
            if exp.op.eval(value, exp.value) {
                return Ok(format!(
                    "{} {} (observed {value})",
                    exp.var,
                    exp.op.describe(exp.value)
                ));
            }
            observed = Some(value);
            if window.remaining().is_zero() {
                break;
            }
        }
        let last = observed.map_or_else(|| "nothing (no fresh sample)".into(), |v| v.to_string());
        Err(StepError::Assertion(format!(
            "expected {} {} within {}ms — last observed {last}",
            exp.var,
            exp.op.describe(exp.value),
            exp.within_ms
        )))
    }

    fn never(&mut self, never: &NeverStep) -> Result<String> {
        let mut deadline = Window::new(default_within());
        let mut start = None;
        let duration = Duration::from_millis(never.during_ms);
        loop {
            let previous = self.after;
            // Open the window on the latest post-write sample. Only then
            // read in order, so an earlier step cannot enter this window.
            let Some(snapshot) = self.next(&deadline, start.is_some())? else {
                return Err(StepError::Assertion(format!(
                    "expect_never {} needs fresh samples covering {}ms",
                    never.var, never.during_ms
                )));
            };
            if start.is_some() && self.after != previous + 1 {
                return Err(StepError::Assertion(format!(
                    "missing sample of {} between sequences {previous} and {}",
                    never.var, self.after
                )));
            }
            let value = read(&snapshot, &never.var)?;
            if never.op.eval(value, never.value) {
                return Err(StepError::Assertion(format!(
                    "{} {} observed (value {value}) inside the {}ms window",
                    never.var,
                    never.op.describe(never.value),
                    never.during_ms
                )));
            }
            let now = snapshot["timestamp_us"]
                .as_u64()
                .context("snapshot lacks timestamp_us")
                .map_err(StepError::Fatal)?;
            let first = *start.get_or_insert_with(|| {
                deadline = Window::new(never.during_ms.saturating_add(default_within()));
                now
            });
            let elapsed = now
                .checked_sub(first)
                .context("sample clock went backwards")
                .map_err(StepError::Fatal)?;
            if Duration::from_micros(elapsed) >= duration {
                return Ok(format!(
                    "{} never {} for {}ms",
                    never.var,
                    never.op.describe(never.value),
                    never.during_ms
                ));
            }
            if deadline.remaining().is_zero() {
                return Err(StepError::Assertion(format!(
                    "{} sample clock did not advance",
                    never.var
                )));
            }
        }
    }

    fn alarm(&mut self, alarm: &AlarmStep) -> Result<String> {
        let window = Window::new(alarm.within_ms);
        let mut seen = false;
        // The server evaluates alarms before publishing the frame.
        // Do not treat the inactive default as a measured condition.
        while self.next(&window, false)?.is_some() {
            let states = self
                .client
                .get("/api/runtime/alarms")
                .with_context(|| format!("expect_alarm {}", alarm.id))
                .map_err(StepError::Fatal)?;
            let active = states
                .as_array()
                .and_then(|items| items.iter().find(|s| s["id"] == alarm.id))
                .and_then(|s| s["active"].as_bool());
            if active == Some(alarm.active) {
                return Ok(format!(
                    "alarm {} {}",
                    alarm.id,
                    if alarm.active { "active" } else { "inactive" }
                ));
            }
            seen |= active.is_some();
            if window.remaining().is_zero() {
                break;
            }
        }
        Err(StepError::Assertion(format!(
            "alarm {} did not become {} within {}ms{}",
            alarm.id,
            alarm.active,
            alarm.within_ms,
            if seen {
                ""
            } else {
                " (no fresh sample or id not defined in alarms.toml?)"
            }
        )))
    }
}

fn read(snapshot: &Value, name: &str) -> Result<Number> {
    let vars = snapshot["vars"]
        .as_array()
        .context("snapshot lacks variables")
        .map_err(StepError::Fatal)?;
    let Some(var) = crate::cmd::runtime::snapshot_variable(snapshot, name) else {
        let available = vars
            .iter()
            .filter_map(|v| v["name"].as_str())
            .take(12)
            .collect::<Vec<_>>();
        let more = vars.len().saturating_sub(available.len());
        let suffix = if more > 0 {
            format!(", … (+{more} more)")
        } else {
            String::new()
        };
        return Err(StepError::Assertion(format!(
            "{name} missing from snapshot (available: {}{suffix})",
            available.join(", ")
        )));
    };
    if !var["input"].is_null() && var["input"]["stale"].as_bool() != Some(false) {
        return Err(StepError::Assertion(format!(
            "{name} input is stale or quality is unknown"
        )));
    }
    numeric_value(var).ok_or_else(|| {
        StepError::Assertion(format!(
            "{name} is not a finite numeric value ({})",
            var["type_name"]
        ))
    })
}
