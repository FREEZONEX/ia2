//! Runtime lifecycle (`cs run` / `cs stop`) and the online debug verbs
//! (`cs runtime pause/resume/step/status/snapshot/force/unforce/write`),
//! plus the value-encoding helpers the force/write paths use. These
//! stay porcelain — force/write carry type-aware bit-packing and the
//! whole family has safety semantics a generic verb shouldn't blur.

use std::path::Path;

use anyhow::{Context, Result};
use ia2_engine::{DebugValue, Scalar};

use crate::http::{print_json, url_encode, Client};
use crate::RuntimeCmd;

/// Older status documents have no deadline samples. Preserve the
/// original failure even if this optional detail is missing.
pub(super) fn watchdog_detail(timer: &serde_json::Value) -> Option<String> {
    let window = &timer["watchdog"];
    let period = window["period_ms"].as_u64()?;
    let threshold = period.checked_mul(1_000_000)?;
    let misses = window["misses"].as_array()?;
    if misses.is_empty() || threshold == 0 {
        return None;
    }
    let (mut late, mut delay, mut duration) = (0, 0, 0);
    for miss in misses {
        let start = miss["start_delay_ns"].as_u64()?;
        late += usize::from(start >= threshold);
        delay = delay.max(start);
        duration = duration.max(miss["duration_ns"].as_u64()?);
    }
    Some(format!(
        "{period} ms period, {late}/{} already late at input dispatch, max start delay {} us, max duration {} us",
        misses.len(), delay / 1000, duration / 1000
    ))
}

pub(crate) fn cmd_run(client: &Client, program: Option<&str>, file: Option<&Path>) -> Result<i32> {
    let body = match (program, file) {
        (None, None) => serde_json::json!({ "kind": "project" }),
        (Some(name), None) => serde_json::json!({
            "kind": "isolated",
            "program": name,
        }),
        (Some(name), Some(path)) => {
            let slug = resolve_pou_slug_for_run(client, path)?;
            serde_json::json!({
                "kind": "isolated",
                "program": name,
                "file_path": slug,
            })
        }
        (None, Some(_)) => {
            return Err(crate::http::UsageError::wrap(anyhow::anyhow!(
                "--file requires --program to name the PROGRAM inside it"
            )));
        }
    };
    let resp = client.post("/api/run", &body)?;
    print_json(&resp)
}

/// Convert a `--file` path (`pous/main.st`, `/abs/proj/pous/sub/ctrl.st`, or
/// already-extensionless `sub/ctrl`) into the project-relative POU slug that
/// `/api/run` expects.
fn resolve_pou_slug_for_run(client: &Client, path: &Path) -> Result<String> {
    let mut rel = path.to_path_buf();
    if let Ok(abs) = path.canonicalize() {
        if let Ok(proj) = client.get("/api/project") {
            if let Some(root_str) = proj.get("path").and_then(|v| v.as_str()) {
                let root = Path::new(root_str)
                    .canonicalize()
                    .unwrap_or_else(|_| Path::new(root_str).to_path_buf());
                if let Ok(stripped) = abs.strip_prefix(&root) {
                    rel = stripped.to_path_buf();
                }
            }
        }
    }
    let normalized = rel.to_string_lossy().replace('\\', "/");
    let trimmed = normalized
        .trim_start_matches("./")
        .strip_prefix("pous/")
        .unwrap_or(normalized.trim_start_matches("./"));
    let slug = trimmed
        .strip_suffix(".ld.json")
        .or_else(|| trimmed.strip_suffix(".fbd.json"))
        .or_else(|| trimmed.strip_suffix(".sfc.json"))
        .or_else(|| trimmed.strip_suffix(".st"))
        .unwrap_or(trimmed);
    if slug.is_empty() || slug.starts_with('/') {
        return Err(crate::http::UsageError::wrap(anyhow::anyhow!(
            "cannot resolve `{}` to a project POU slug under pous/",
            path.display()
        )));
    }
    Ok(slug.to_string())
}

pub(crate) fn cmd_stop(client: &Client) -> Result<i32> {
    let resp = client.post("/api/stop", &serde_json::json!({}))?;
    print_json(&resp)
}

pub(crate) fn cmd_runtime(client: &Client, cmd: RuntimeCmd, json: bool) -> Result<i32> {
    match cmd {
        RuntimeCmd::Pause { edge } => {
            let resp = post_op(client, edge.as_deref(), "pause", &serde_json::json!({}))?;
            print_json(&resp)
        }
        RuntimeCmd::Resume { edge } => {
            let resp = post_op(client, edge.as_deref(), "resume", &serde_json::json!({}))?;
            print_json(&resp)
        }
        RuntimeCmd::Step { cycles, edge } => {
            let body = serde_json::json!({ "cycles": cycles });
            let resp = post_op(client, edge.as_deref(), "step", &body)?;
            print_json(&resp)
        }
        RuntimeCmd::Status { edge } => {
            let status = match &edge {
                Some(e) => client.get(&format!("/api/edges/{}/status", url_encode(e)))?,
                None => client.get("/api/runtime/status")?,
            };
            if json {
                return print_json(&status);
            }
            print_runtime_status(&status);
            Ok(0)
        }
        RuntimeCmd::Snapshot { vars, edge } => {
            // The one runtime READ agents need most: current values.
            // Local: /api/runtime/snapshot. Edge: last_snapshot off the
            // proxied /status (the edge monitor keeps it fresh).
            let snap = match &edge {
                Some(e) => {
                    let status = client.get(&format!("/api/edges/{}/status", url_encode(e)))?;
                    status
                        .get("last_snapshot")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null)
                }
                None => client.get("/api/runtime/snapshot")?,
            };
            let filtered = match &vars {
                Some(list) => filter_snapshot(&snap, list),
                None => snap,
            };
            // Snapshot output is inherently machine data — always JSON.
            print_json(&filtered)
        }
        RuntimeCmd::Force { name, value, edge } => {
            send_value(client, edge.as_deref(), &name, &value, true)
        }
        RuntimeCmd::Unforce { name, edge } => {
            let resp = match &edge {
                Some(e) => client.post(
                    &format!("/api/edges/{}/runtime/unforce", url_encode(e)),
                    &serde_json::json!({ "name": name }),
                )?,
                None => client.delete(&format!("/api/runtime/forces/{}", url_encode(&name)))?,
            };
            print_json(&resp)
        }
        RuntimeCmd::Ack { id, edge } => {
            let resp = match &edge {
                Some(e) => client.post(
                    &format!(
                        "/api/edges/{}/runtime/alarms/{}/ack",
                        url_encode(e),
                        url_encode(&id)
                    ),
                    &serde_json::json!({}),
                )?,
                None => client.post(
                    &format!("/api/runtime/alarms/{}/ack", url_encode(&id)),
                    &serde_json::json!({}),
                )?,
            };
            print_json(&resp)
        }
        RuntimeCmd::Write { name, value, edge } => {
            send_value(client, edge.as_deref(), &name, &value, false)
        }
    }
}

fn send_value(
    client: &Client,
    edge: Option<&str>,
    name: &str,
    raw: &str,
    force: bool,
) -> Result<i32> {
    let (write, path, body) = if let Some(edge) = edge {
        let write = parse_edge_value(client, edge, name, raw)?;
        let op = if force { "force" } else { "write" };
        let body = serde_json::json!({ "name": name, "value": write.encoded });
        (
            write,
            format!("/api/edges/{}/runtime/{op}", url_encode(edge)),
            body,
        )
    } else {
        let write = parse_value(client, name, raw)?;
        let collection = if force { "forces" } else { "variables" };
        let body = serde_json::json!({ "value": write.encoded });
        (
            write,
            format!("/api/runtime/{collection}/{}", url_encode(name)),
            body,
        )
    };
    print_json(&write.run.post(&path, &body)?)
}

pub(super) fn format_trace(trace: &ia2_engine::FaultTrace) -> String {
    use std::fmt::Write;
    let mut out = format!(
        "  {} · task {} · {} invocation {} at {} µs\n",
        trace.kind, trace.task, trace.instance, trace.invocation, trace.timestamp_us
    );
    if let Some(operation) = &trace.operation {
        let _ = writeln!(out, "    {operation}");
    }
    if let Some(range) = &trace.range {
        let _ = writeln!(
            out,
            "    {} outside {}..{}",
            range.value, range.low, range.high
        );
    }
    for (n, frame) in trace.frames.iter().enumerate() {
        let label = if n == 0 { "at" } else { "called from" };
        let _ = write!(
            out,
            "    {label} {} ({}:{}:{})",
            frame.pou, frame.path, frame.line, frame.column
        );
        out.push_str(&super::analysis::diagram_hint(
            frame.ld_location.as_ref(),
            frame.fbd_location.as_ref(),
            frame.sfc_location.as_ref(),
        ));
        out.push('\n');
    }
    out
}

/// Render a human-readable summary of `/api/runtime/status` (or `/api/edges/{n}/status`),
/// including scan timing, watchdog latch, device/Modbus telemetry, active forces, and errors.
fn print_runtime_status(status: &serde_json::Value) {
    let fault = status["fault"].as_str();
    // An edge keeps the final scan mode after the VM has retired.
    let mode = status.get("mode").filter(|_| fault.is_none());
    let mode_str = match mode.and_then(|m| m.get("kind")).and_then(|k| k.as_str()) {
        Some("step") => {
            let n = mode
                .and_then(|m| m.get("remaining"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            format!("step({n})")
        }
        Some(k) => k.to_string(),
        None => "stopped".to_string(),
    };
    let running = status
        .get("running")
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| fault.is_none() && mode_str != "stopped");
    let forces = status
        .get("forces")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut header = format!("running: {running}  mode: {mode_str}");
    if let Some(owner) = status.get("running_project").and_then(|v| v.as_str()) {
        header.push_str(&format!("  running_project: {owner}"));
        if let Some(selected) = status.get("project").and_then(|v| v.as_str()) {
            if owner != selected {
                header.push_str(&format!("  selected: {selected} (different project)"));
            }
        }
    }
    if let Some(info) = status.get("running_info") {
        match info.get("kind").and_then(|k| k.as_str()) {
            Some("project" | "scheduled") => header.push_str("  target: project"),
            Some("isolated") => {
                let prog = info.get("program").and_then(|p| p.as_str()).unwrap_or("?");
                header.push_str(&format!("  target: {prog}"));
            }
            _ => {}
        }
    }
    header.push_str(&format!("  forces: {}", forces.len()));
    println!("{header}");
    if let Some(error) = status.get("configuration_error").and_then(|s| s.as_str()) {
        eprintln!("project configuration unavailable: {error}");
    }

    // Scan telemetry line (when present)
    let mut scan_parts: Vec<String> = Vec::new();
    if let Some(scans) = status.get("scan_count").and_then(|v| v.as_u64()) {
        if running || scans > 0 {
            scan_parts.push(format!("scans={scans}"));
        }
    }
    if let Some(period) = status.get("scan_period_ms").and_then(|v| v.as_u64()) {
        scan_parts.push(format!("period={period}ms"));
    }
    if let Some(last_us) = status.get("last_scan_us").and_then(|v| v.as_u64()) {
        let max_us = status
            .get("max_scan_us")
            .and_then(|v| v.as_u64())
            .unwrap_or(last_us);
        scan_parts.push(format!("scan={last_us}µs (max {max_us}µs)"));
    }
    let timer = status
        .get("timer")
        .filter(|t| t.is_object())
        .unwrap_or(&status["teardown"]["timer"]);
    if let (Some(peak), Some(late)) = (
        timer["max_start_delay_us"].as_u64(),
        timer["late_starts"].as_u64(),
    ) {
        scan_parts.push(format!("max start delay={peak}µs (late starts={late})"));
    }
    if let Some(priority) = timer["linux_rt_priority"].as_u64() {
        scan_parts.push(format!("SCHED_RR priority={priority}"));
    }
    if let Some(priority) = timer["windows_priority"].as_u64() {
        scan_parts.push(format!("Windows scan priority=+{priority}"));
    }
    if let Some(importance) = timer["macos_precedence"].as_u64() {
        scan_parts.push(format!("Mach precedence={importance}"));
    }
    if let Some(budget) = timer["macos_budget_us"].as_u64() {
        scan_parts.push(format!("Mach budget={budget}µs"));
    }
    if let Some(overruns) = status.get("scan_overruns").and_then(|v| v.as_u64()) {
        if overruns > 0 {
            let streak = status
                .get("consecutive_scan_overruns")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            scan_parts.push(format!("overruns={overruns} (streak={streak})"));
        }
    }
    if !scan_parts.is_empty() {
        println!("  {}", scan_parts.join("  "));
    }

    if status
        .get("watchdog_tripped")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        let reason = status
            .get("latch_reason")
            .and_then(|v| v.as_str())
            .unwrap_or("latched");
        println!("  watchdog: TRIPPED ({reason})");
    }

    if status["teardown"]["pending"].as_bool() == Some(true) {
        println!("  device shutdown pending");
    }
    if status["teardown"]["watchdog_tripped"].as_bool() == Some(true) {
        let reason = status["teardown"]["latch_reason"]
            .as_str()
            .unwrap_or("unknown reason");
        println!("  watchdog tripped before shutdown ({reason})");
    }
    if let Some(detail) = watchdog_detail(timer) {
        println!("  {detail}");
    }
    let report = [
        &status["failsafe_status"],
        &status["teardown"]["failsafe_status"],
    ]
    .into_iter()
    .find(|value| value.is_object());
    if report.is_some() || status["watchdog_tripped"].as_bool() == Some(true) {
        for line in super::edge::failsafe_lines(report) {
            println!("{line}");
        }
    }
    if let Some(err) = status["last_error"].as_str().or(fault) {
        println!("  last_error: {err}");
    }
    if let Some(value) = status.get("fault_trace") {
        match serde_json::from_value::<ia2_engine::FaultTrace>(value.clone()) {
            Ok(trace) => print!("{}", format_trace(&trace)),
            Err(error) => eprintln!("Invalid fault trace: {error}"),
        }
    }

    if let Some(devs) = status.get("device_health").and_then(|v| v.as_array()) {
        if !devs.is_empty() {
            println!("devices ({}):", devs.len());
            for d in devs {
                let name = d.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                let healthy = d.get("healthy").and_then(|v| v.as_bool()).unwrap_or(false);
                let mark = if healthy { "✓" } else { "✗" };
                let mut line = format!("  {mark} {name}");
                if let Some(mb) = d.get("modbus").filter(|m| !m.is_null()) {
                    let avg = mb.get("avg_rtt_ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let max = mb.get("max_rtt_ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let polls = mb.get("poll_count").and_then(|v| v.as_u64()).unwrap_or(0);
                    let writes = mb.get("write_count").and_then(|v| v.as_u64()).unwrap_or(0);
                    let errs = mb
                        .get("transport_errors")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0)
                        + mb.get("protocol_errors")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                    if polls > 0 {
                        line.push_str(&format!("  rtt={avg:.2}ms(max {max:.2}ms)"));
                    }
                    line.push_str(&format!("  polls={polls}  writes={writes}"));
                    if let Some(age) = mb
                        .get("last_good_age_ms")
                        .and_then(|v| v.as_u64())
                        .filter(|_| polls > 0)
                    {
                        line.push_str(&format!("  last_good_age={age}ms"));
                    }
                    if let Some(gap) = mb.get("max_poll_gap_ms").and_then(|v| v.as_f64()) {
                        line.push_str(&format!("  max_poll_gap={gap:.2}ms"));
                    }
                    if let Some(n) = mb
                        .get("poll_overruns")
                        .and_then(|v| v.as_u64())
                        .filter(|&n| n > 0)
                    {
                        line.push_str(&format!("  poll_overruns={n}"));
                    }
                    if errs > 0 {
                        line.push_str(&format!("  errors={errs}"));
                    }
                    let output = mb.get("output_error").and_then(|v| v.as_str());
                    if let Some(n) = mb
                        .get("unconfirmed_outputs")
                        .and_then(|v| v.as_u64())
                        .filter(|&n| n != 0)
                    {
                        line.push_str(&format!("  unconfirmed_outputs={n}"));
                    }
                    if let Some(message) = output {
                        line.push_str(&format!("  output_error={message:?}"));
                    }
                    if let Some(le) = mb.get("last_error").and_then(|v| v.as_str()) {
                        if Some(le) != output {
                            line.push_str(&format!("  last_error={le:?}"));
                        }
                    }
                }
                println!("{line}");
            }
        }
    }

    if !forces.is_empty() {
        println!("forces ({}):", forces.len());
        for f in &forces {
            if let (Some(n), Some(v)) = (f.get("name").and_then(|v| v.as_str()), f.get("value")) {
                println!("  {n} := {v}");
            }
        }
    }
}

/// pause/resume/step against the local runtime or an edge proxy.
fn post_op(
    client: &Client,
    edge: Option<&str>,
    op: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    match edge {
        Some(e) => client.post(&format!("/api/edges/{}/runtime/{op}", url_encode(e)), body),
        None => client.post(&format!("/api/runtime/{op}"), body),
    }
}

/// Keep only the named vars (comma-separated) in a snapshot payload.
fn filter_snapshot(snap: &serde_json::Value, vars: &str) -> serde_json::Value {
    let wanted: Vec<&str> = vars
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let Some(arr) = snap.get("vars").and_then(|v| v.as_array()) else {
        return snap.clone();
    };
    let filtered: Vec<serde_json::Value> = arr
        .iter()
        .filter(|v| {
            v.get("name")
                .and_then(|n| n.as_str())
                .map(|n| wanted.contains(&n))
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    let mut out = snap.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.insert("vars".into(), serde_json::Value::Array(filtered));
    }
    out
}

pub(super) struct PreparedWrite {
    pub run: Client,
    pub encoded: DebugValue,
    pub ty: Scalar,
}

/// Resolve the snapshot type and preserve the same run for the mutation.
/// Typed literals carry full-width values through JSON without rounding.
pub(super) fn parse_value(client: &Client, name: &str, raw: &str) -> Result<PreparedWrite> {
    // Type lookup and write must address one run. Otherwise an INT from
    // the old image could become a REAL bit pattern on its successor.
    let run = if client.is_scoped() {
        client.clone()
    } else {
        match client.get("/api/runtime/status") {
            Ok(status) => client.for_run(&status)?,
            Err(error) => return Err(lookup_error(name, raw, error)),
        }
    };
    let ty = snapshot_var_type(&run, name).map_err(|e| lookup_error(name, raw, e))?;
    encode_known(run, name, ty, raw)
}

fn lookup_error(name: &str, raw: &str, error: anyhow::Error) -> anyhow::Error {
    // With no response, preserve the CLI's distinction between malformed
    // input and an unavailable server. Never send this tentative encoding.
    if matches!(
        error.downcast_ref::<crate::http::ApiError>(),
        Some(crate::http::ApiError::Transport { .. })
    ) {
        if raw.parse::<DebugValue>().is_ok()
            || raw.parse::<i64>().is_ok()
            || raw.parse::<u64>().is_ok()
            || raw.parse::<f64>().is_ok_and(f64::is_finite)
        {
            return error;
        }
        if let Err(usage) = pack_value(name, None, raw) {
            return crate::http::UsageError::wrap(usage);
        }
    }
    error
}

fn encode_known(run: Client, name: &str, ty: Option<String>, raw: &str) -> Result<PreparedWrite> {
    let ty = ty
        .with_context(|| format!("no IEC type for {name} in the snapshot, refusing to guess"))
        .map_err(crate::http::UsageError::wrap)?;
    let ty = write_type(&ty).map_err(crate::http::UsageError::wrap)?;
    Ok(PreparedWrite {
        run,
        encoded: DebugValue::engineering(ty, raw)
            .map_err(anyhow::Error::msg)
            .map_err(crate::http::UsageError::wrap)?,
        ty,
    })
}

fn write_type(ty: &str) -> Result<Scalar> {
    Scalar::from_name(ty).with_context(|| format!("unsupported write type {ty}"))
}

fn encode_as(ty: &str, raw: &str) -> Result<DebugValue> {
    DebugValue::engineering(write_type(ty)?, raw).map_err(anyhow::Error::msg)
}

/// The edge supplies its run and typed snapshot together. Use that run
/// on the subsequent proxy request even if the target restarts in between.
fn parse_edge_value(client: &Client, edge: &str, name: &str, raw: &str) -> Result<PreparedWrite> {
    let status = client
        .get(&format!("/api/edges/{}/status", url_encode(edge)))
        .map_err(|e| lookup_error(name, raw, e))?;
    let run = client.for_run(&status)?;
    let snapshot = &status["last_snapshot"];
    if status["run_id"] != snapshot["run_id"] {
        anyhow::bail!("edge has no snapshot for the current run, refusing to write");
    }
    encode_known(run, name, snapshot_type(snapshot, name), raw)
}

/// Qualified reads must prove ownership even when the wire omits the
/// prefix on a unique name. Old hosts can prove an exact match only.
pub(super) fn snapshot_variable<'a>(
    snapshot: &'a serde_json::Value,
    name: &str,
) -> Option<&'a serde_json::Value> {
    let vars = snapshot["vars"].as_array()?;
    let (rows, key) = match (name.split_once('.'), snapshot.get("instances")) {
        (Some((instance, leaf)), Some(layout)) => {
            let instance = instance.to_lowercase();
            let mut start = 0usize;
            let mut found = None;
            for section in layout.as_array()? {
                let count = usize::try_from(section["count"].as_u64()?).ok()?;
                let end = start.checked_add(count)?;
                if section["instance"].as_str()?.to_lowercase() == instance {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(vars.get(start..end)?);
                }
                start = end;
            }
            if start != vars.len() {
                return None;
            }
            (found?, leaf)
        }
        _ => (vars.as_slice(), name),
    };
    rows.iter().find(|row| {
        row["name"].as_str().is_some_and(|published| {
            project::same_tag(published, name) || published.eq_ignore_ascii_case(key)
        })
    })
}

fn snapshot_type(snapshot: &serde_json::Value, name: &str) -> Option<String> {
    snapshot_variable(snapshot, name)?["type_name"]
        .as_str()
        .map(String::from)
}

/// Bit-pack a human value string into the i32 force/write wire, given the
/// variable's IEC `var_type` (None = unknown → guess from value format).
fn pack_value(_name: &str, var_type: Option<&str>, raw: &str) -> Result<i32> {
    if let Some(ty) = var_type {
        return encode_as(ty, raw)?
            .word()
            .context("a typed IEC literal is required");
    }
    // Offline usage check when no server replied. Never issue this encoding.
    let guess = if raw.eq_ignore_ascii_case("true") || raw.eq_ignore_ascii_case("false") {
        Scalar::Bool
    } else if raw.contains(['.', 'e', 'E']) || raw.parse::<f64>().is_ok_and(|n| !n.is_finite()) {
        Scalar::Real
    } else {
        return raw
            .parse()
            .with_context(|| format!("'{raw}' doesn't parse as i32"));
    };
    DebugValue::engineering(guess, raw)
        .map_err(anyhow::Error::msg)?
        .word()
        .context("expected a word")
}

/// Wait for the first frame when writing immediately after Run.
fn snapshot_var_type(client: &Client, name: &str) -> Result<Option<String>> {
    let start = std::time::Instant::now();
    loop {
        let snap = client.get("/api/runtime/snapshot")?;
        if snap["vars"].is_array() {
            return Ok(snapshot_type(&snap, name));
        }
        if !snap.is_null() || start.elapsed() >= std::time::Duration::from_secs(5) {
            anyhow::bail!("no runtime snapshot available to determine the type of {name}");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::{encode_as, pack_value};

    fn ok(ty: &str, raw: &str) -> i32 {
        pack_value("v", Some(ty), raw).unwrap_or_else(|e| panic!("{ty} {raw}: {e:#}"))
    }
    fn err(ty: &str, raw: &str) -> String {
        format!(
            "{:#}",
            pack_value("v", Some(ty), raw).expect_err("{ty} {raw} must be refused")
        )
    }

    #[test]
    fn bools_accept_both_spellings_and_numbers() {
        assert_eq!(ok("BOOL", "TRUE"), 1);
        assert_eq!(ok("BOOL", "false"), 0);
        assert_eq!(ok("BOOL", "7"), 1);
        assert_eq!(ok("BOOL", "0"), 0);
    }

    #[test]
    fn integers_inside_their_type_pack_unchanged() {
        assert_eq!(ok("INT", "-32768"), -32768);
        assert_eq!(ok("INT", "32767"), 32767);
        assert_eq!(ok("SINT", "-128"), -128);
        assert_eq!(ok("USINT", "255"), 255);
        assert_eq!(ok("DINT", "-2147483648"), i32::MIN);
    }

    /// The defect: `n as i32` truncated, and the runtime truncated again into
    /// the narrower IEC slot. 40000 into an INT arrived as -25536 — a wrong
    /// setpoint, silently, from the verb that exists because it is
    /// type-aware.
    #[test]
    fn an_integer_outside_its_type_is_refused_not_truncated() {
        let e = err("INT", "40000");
        assert!(e.contains("outside INT"), "{e}");
        assert!(e.contains("-32768..=32767"), "{e}");
        assert!(e.contains("truncated"), "{e}");

        assert!(err("SINT", "200").contains("outside SINT"));
        assert!(err("USINT", "-1").contains("outside USINT"));
        assert!(err("UINT", "65536").contains("outside UINT"));
        // i64-parseable but far outside i32 — used to wrap to 705032704.
        assert!(err("DINT", "5000000000").contains("outside DINT"));
    }

    /// `UDINT`/`DWORD` legitimately exceed i32 and ride the wire as bits.
    /// The range check is what makes that lossless rather than a wrap.
    #[test]
    fn wide_unsigned_types_ride_the_wire_as_bits() {
        assert_eq!(ok("UDINT", "4294967295"), -1, "0xFFFFFFFF as i32");
        assert_eq!(ok("DWORD", "2147483648"), i32::MIN, "0x80000000 as i32");
        assert!(err("UDINT", "4294967296").contains("outside UDINT"));
        assert!(err("UDINT", "-1").contains("outside UDINT"));
    }

    #[test]
    fn reals_pack_as_ieee_bits() {
        assert_eq!(ok("REAL", "1.5"), 1.5f32.to_bits() as i32);
        assert_eq!(ok("REAL", "-0.25"), (-0.25f32).to_bits() as i32);
    }

    /// Rust parses "1e40" as +inf and "nan" as NaN, both `Ok`. Neither
    /// belongs in a plant variable.
    #[test]
    fn non_finite_reals_are_refused() {
        assert!(err("REAL", "1e40").contains("not a finite REAL"));
        assert!(err("REAL", "nan").contains("not a finite REAL"));
        assert!(err("REAL", "-inf").contains("not a finite REAL"));
    }

    #[test]
    fn lreal_uses_a_typed_literal() {
        assert_eq!(encode_as("LREAL", "1.5").unwrap().to_string(), "LREAL#1.5");
    }

    #[test]
    fn an_unknown_type_is_named_rather_than_guessed() {
        let e = err("STRING", "hello");
        assert!(e.contains("STRING"), "{e}");
    }

    /// Even the offline syntax check rejects overflow.
    #[test]
    fn without_type_info_the_guess_still_refuses_an_overflowing_integer() {
        assert_eq!(pack_value("v", None, "42").unwrap(), 42);
        assert_eq!(
            pack_value("v", None, "1.5").unwrap(),
            1.5f32.to_bits() as i32
        );
        assert!(pack_value("v", None, "5000000000").is_err());
        // Non-finite floats are refused even when type info is unavailable.
        assert!(pack_value("v", None, "nan").is_err());
        assert!(pack_value("v", None, "1e40").is_err());
        assert!(pack_value("v", None, "-inf").is_err());
        // BOOL shortcuts must not silently write bit pattern 1 into REAL/INT.
        assert!(pack_value("v", Some("REAL"), "true").is_err());
        assert!(pack_value("v", Some("INT"), "false").is_err());
    }
}
