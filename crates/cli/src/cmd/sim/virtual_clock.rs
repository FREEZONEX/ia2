//! The virtual clock never starts a live run. Select the same engine
//! through HTTP or a local project directory, then share all reporting.
use super::{Client, Scenario, SimArgs, UsageError};
use anyhow::{bail, Context, Result};
use ia2_engine::{RunTarget, SimulationReport, SimulationTrace};
use serde_json::json;
use std::{sync::atomic::AtomicBool, time::Instant};

#[derive(serde::Serialize)]
struct Receipt<'a> {
    scenario: &'a str,
    clock: &'static str,
    elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace_file: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace_rows: Option<usize>,
    #[serde(flatten)]
    report: &'a SimulationReport,
}

pub(super) fn run(
    client: &Client,
    args: &SimArgs<'_>,
    source: &str,
    scenario: &Scenario,
    trace_path: Option<&std::path::Path>,
    json: bool,
) -> Result<i32> {
    if args.trace.is_some() && args.watch.is_empty() {
        return Err(UsageError::wrap(anyhow::anyhow!(
            "a virtual --trace requires --watch NAME,..."
        )));
    }
    let start = Instant::now();
    let mut report: SimulationReport = if let Some(dir) = args.project_dir {
        let store = super::super::project::open_project(dir).map_err(UsageError::wrap)?;
        let plan = ia2_engine::prepare_run(store, RunTarget::scenario(args.program))
            .map_err(|e| UsageError::wrap(e.into()))?;
        plan.simulate_watching(scenario, args.watch, &AtomicBool::new(false))
            .map_err(|e| UsageError::wrap(anyhow::Error::msg(e)))?
    } else {
        let mut body = json!({"program":args.program, "scenario":source});
        if !args.watch.is_empty() {
            body["watch"] = json!(args.watch);
        }
        client.post_as("/api/sim/run", &body)?
    };

    let steps = scenario.steps.len();
    if report.steps != steps
        || report.ok != report.failures.is_empty()
        || (report.ok && (report.completed_steps != steps || report.invocations == 0))
        || !matches_request(&report, args.watch)
    {
        bail!("inconsistent virtual simulation result");
    }
    let elapsed = start.elapsed();
    let mut rows_saved = None;
    if let Some(path) = trace_path {
        let trace = report.trace.take().context("missing virtual trace")?;
        save(path, &trace).with_context(|| format!("writing trace file {}", path.display()))?;
        rows_saved = Some(trace.rows.len());
    }
    if json {
        crate::http::print_json(&Receipt {
            scenario: args.scenario,
            clock: "virtual",
            elapsed_ms: elapsed.as_millis() as u64,
            trace_file: args.trace,
            trace_rows: rows_saved,
            report: &report,
        })?;
    } else {
        for change in &report.clamps {
            eprintln!(
                "  step {}: set {} := {} (clamped, applied {})",
                change.step, change.variable, change.requested, change.applied
            );
        }
        if let Some(trace) = &report.trace {
            preview(trace);
        }
        if let (Some(n), Some(path)) = (rows_saved, args.trace) {
            eprintln!("{n} virtual samples written to {path}");
        }
        if report.ok {
            eprintln!("✓ virtual scenario passed — {steps} step(s), {} invocation(s), {} µs simulated in {:.3}s",
                report.invocations, report.simulated_us, elapsed.as_secs_f64());
        } else {
            eprintln!("✗ virtual scenario FAILED — {}", report.failures.join("; "));
        }
        if let Some(trace) = &report.fault_trace {
            eprint!("{}", super::super::runtime::format_trace(trace));
        }
    }
    Ok(if report.ok { 0 } else { 1 })
}

fn matches_request(report: &SimulationReport, watch: &[String]) -> bool {
    let Some(trace) = &report.trace else {
        return watch.is_empty();
    };
    !watch.is_empty()
        && trace.columns.iter().map(|c| &c.name).eq(watch)
        && trace.rows.len() as u64 <= report.releases
        && trace.rows.iter().all(|row| row.values.len() == watch.len())
}

fn save(path: &std::path::Path, trace: &SimulationTrace) -> Result<()> {
    let mut output = serde_json::to_vec(&json!({"clock":"virtual", "columns":trace.columns}))?;
    output.push(b'\n');
    for row in &trace.rows {
        serde_json::to_writer(&mut output, row)?;
        output.push(b'\n');
    }
    project::write_atomic(path, output)?;
    Ok(())
}

fn preview(trace: &SimulationTrace) {
    let names: Vec<_> = trace.columns.iter().map(|c| c.name.as_str()).collect();
    eprintln!("time (µs)\t{}", names.join("\t"));
    let n = trace.rows.len();
    for (i, row) in trace.rows.iter().enumerate() {
        if n > 20 && (10..n - 10).contains(&i) {
            if i == 10 {
                eprintln!("… {} more rows (use --json or --trace for all) …", n - 20);
            }
            continue;
        }
        eprint!("{}", row.timestamp_us);
        for v in &row.values {
            if v.is_null() {
                eprint!("\t·");
            } else {
                eprint!("\t{v}");
            }
        }
        eprintln!();
    }
}
