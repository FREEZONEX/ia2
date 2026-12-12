//! Runtime lifecycle (`cs run` / `cs stop`) and the online debug verbs
//! (`cs runtime pause/resume/step/status/snapshot/force/unforce/write`),
//! plus the value-encoding helpers the force/write paths use. These
//! stay porcelain — force/write carry type-aware bit-packing and the
//! whole family has safety semantics a generic verb shouldn't blur.

use std::path::Path;

use anyhow::{Context, Result};

use crate::http::{print_json, url_encode, Client};
use crate::RuntimeCmd;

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
            let resp = match &edge {
                Some(e) => {
                    let encoded = parse_edge_value(client, e, &name, &value)?;
                    client.post(
                        &format!("/api/edges/{}/runtime/force", url_encode(e)),
                        &serde_json::json!({ "name": name, "value": encoded }),
                    )?
                }
                None => {
                    let encoded = parse_value(client, &name, &value)?;
                    client.post(
                        &format!("/api/runtime/forces/{}", url_encode(&name)),
                        &serde_json::json!({ "value": encoded }),
                    )?
                }
            };
            print_json(&resp)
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
            let resp = match &edge {
                Some(e) => {
                    let encoded = parse_edge_value(client, e, &name, &value)?;
                    client.post(
                        &format!("/api/edges/{}/runtime/write", url_encode(e)),
                        &serde_json::json!({ "name": name, "value": encoded }),
                    )?
                }
                None => {
                    let encoded = parse_value(client, &name, &value)?;
                    client.post(
                        &format!("/api/runtime/variables/{}", url_encode(&name)),
                        &serde_json::json!({ "value": encoded }),
                    )?
                }
            };
            print_json(&resp)
        }
    }
}

/// Render a human-readable summary of `/api/runtime/status` (or `/api/edges/{n}/status`),
/// including scan timing, watchdog latch, device/Modbus telemetry, active forces, and errors.
fn print_runtime_status(status: &serde_json::Value) {
    let mode = status.get("mode");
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
        .unwrap_or_else(|| mode_str == "running");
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

    if let Some(err) = status.get("last_error").and_then(|v| v.as_str()) {
        println!("  last_error: {err}");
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
                    line.push_str(&format!(
                        "  rtt={avg:.1}ms(max {max:.1}ms)  polls={polls}  writes={writes}"
                    ));
                    if errs > 0 {
                        line.push_str(&format!("  errors={errs}"));
                    }
                    if let Some(le) = mb.get("last_error").and_then(|v| v.as_str()) {
                        line.push_str(&format!("  err=\"{le}\""));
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

/// Convert a human-typed value into the i32 the runtime wire protocol
/// expects, type-aware via the runtime's snapshot.
///
/// Why: the bridge stores all variables — BOOL, INT, REAL, … — in
/// 32-bit slots and the force/write endpoint takes a raw `i32`. For
/// REAL the i32 is the IEEE-754 bit pattern of the float, NOT the
/// integer value. This helper does the conversion so humans (and
/// agents) can use natural notation.
pub(crate) fn parse_value(client: &Client, name: &str, raw: &str) -> Result<i32> {
    match snapshot_var_type(client, name) {
        Ok(var_type) => {
            // A value that doesn't fit its type is the caller's to fix, so it
            // must exit 2 like every other usage problem.
            pack_value(name, var_type.as_deref(), raw).map_err(crate::http::UsageError::wrap)
        }
        Err(lookup_err) => {
            // Even if the server is down, reject syntactically un-packable values
            // as exit-2 usage errors before surfacing the exit-3 server/transport
            // failure — and never proceed to write with a guessed type.
            pack_value(name, None, raw).map_err(crate::http::UsageError::wrap)?;
            Err(lookup_err)
        }
    }
}

fn parse_edge_value(client: &Client, edge: &str, name: &str, raw: &str) -> Result<i32> {
    match edge_var_type(client, edge, name) {
        Ok(var_type) => {
            pack_value(name, var_type.as_deref(), raw).map_err(crate::http::UsageError::wrap)
        }
        Err(lookup_err) => {
            pack_value(name, None, raw).map_err(crate::http::UsageError::wrap)?;
            Err(lookup_err)
        }
    }
}

/// Resolve an edge variable's type from the edge runtime's `/status`
/// (last snapshot, which carries per-variable `type_name`). Propagates
/// transport/server errors rather than guessing an incompatible bit layout.
fn edge_var_type(client: &Client, edge: &str, name: &str) -> Result<Option<String>> {
    let status = client.get(&format!("/api/edges/{}/status", url_encode(edge)))?;
    let Some(vars) = status
        .get("last_snapshot")
        .and_then(|s| s.get("vars"))
        .and_then(|v| v.as_array())
    else {
        return Ok(None);
    };
    for v in vars {
        if v.get("name").and_then(|n| n.as_str()) == Some(name) {
            return Ok(v
                .get("type_name")
                .and_then(|t| t.as_str())
                .map(String::from));
        }
    }
    Ok(None)
}

/// Inclusive value range of an IEC integer type. The i32 force/write wire
/// carries the BITS, so `UDINT`/`DWORD` legitimately exceed `i32::MAX` and
/// are sent as their two's-complement pattern — lossless precisely because
/// the caller range-checks first.
fn int_range(int_type: &str) -> (i64, i64) {
    match int_type {
        "SINT" => (i8::MIN as i64, i8::MAX as i64),
        "USINT" | "BYTE" => (0, u8::MAX as i64),
        "INT" => (i16::MIN as i64, i16::MAX as i64),
        "UINT" | "WORD" => (0, u16::MAX as i64),
        "UDINT" | "DWORD" => (0, u32::MAX as i64),
        // DINT and anything else routed here by the caller's match.
        _ => (i32::MIN as i64, i32::MAX as i64),
    }
}

/// Bit-pack a human value string into the i32 force/write wire, given the
/// variable's IEC `var_type` (None = unknown → guess from value format).
fn pack_value(name: &str, var_type: Option<&str>, raw: &str) -> Result<i32> {
    // BOOL shortcuts apply only to BOOL (or unknown type), never silently
    // packing `1` (a 1.4e-45 subnormal) into a REAL variable.
    if matches!(var_type, Some("BOOL") | None) {
        match raw.to_ascii_lowercase().as_str() {
            "true" => return Ok(1),
            "false" => return Ok(0),
            _ => {}
        }
    }

    match var_type {
        Some("BOOL") => {
            let n: i32 = raw.parse().with_context(|| {
                format!("value `{raw}` doesn't fit BOOL (expected TRUE/FALSE/1/0)")
            })?;
            Ok(if n != 0 { 1 } else { 0 })
        }
        Some("REAL") => {
            let f: f32 = raw
                .parse()
                .with_context(|| format!("value `{raw}` doesn't parse as REAL (32-bit float)"))?;
            // Rust's f32 parse returns Ok(inf) on overflow and Ok(NaN) for
            // "nan", so both would ride the wire as a bit pattern and land in
            // a plant variable. The runtime already refuses NaN where a
            // governance rule has to clamp it; refuse it here too, before it
            // is anyone else's problem.
            if !f.is_finite() {
                anyhow::bail!(
                    "value `{raw}` is not a finite REAL (parsed as {f}) — \
                     a plant variable has no use for it"
                );
            }
            Ok(f.to_bits() as i32)
        }
        Some("LREAL") => {
            anyhow::bail!(
                "LREAL (64-bit float) doesn't fit the 32-bit force wire — \
                 use a REAL variable, or write the low 32 bits manually"
            )
        }
        Some(int_type)
            if matches!(
                int_type,
                "INT" | "DINT" | "SINT" | "UINT" | "UDINT" | "USINT" | "BYTE" | "WORD" | "DWORD"
            ) =>
        {
            let n: i64 = raw.parse().with_context(|| {
                format!("value `{raw}` doesn't parse as integer for {int_type}")
            })?;
            // `n as i32` alone truncates twice over: once here, and again
            // downstream when the runtime stores an i32 into a narrower IEC
            // slot. 40000 into an INT arrives as -25536 — a wrong setpoint,
            // delivered silently, by the one verb that exists BECAUSE it is
            // type-aware. Refuse instead.
            let (lo, hi) = int_range(int_type);
            if n < lo || n > hi {
                anyhow::bail!(
                    "value `{raw}` is outside {int_type} ({lo}..={hi}) — \
                     it would reach the variable truncated"
                );
            }
            // Unsigned types wider than i32 ride the wire as raw bits; the
            // range check above is what makes that lossless.
            Ok(n as i32)
        }
        Some(other) => {
            anyhow::bail!("don't know how to encode value `{raw}` for type {other} (yet)")
        }
        None => {
            // No type info — guess from format and warn loudly.
            let lower = raw.to_ascii_lowercase();
            if raw.contains('.')
                || raw.contains('e')
                || raw.contains('E')
                || lower.contains("nan")
                || lower.contains("inf")
            {
                let f: f32 = raw.parse().with_context(|| {
                    format!("value `{raw}` looks like a float but doesn't parse as f32")
                })?;
                if !f.is_finite() {
                    anyhow::bail!(
                        "value `{raw}` is not a finite REAL (parsed as {f}) — \
                         a plant variable has no use for it"
                    );
                }
                eprintln!(
                    "note: runtime didn't expose `{name}`'s type — guessed REAL from value format"
                );
                Ok(f.to_bits() as i32)
            } else {
                let n: i32 = raw.parse().with_context(|| {
                    format!("value `{raw}` doesn't parse as i32; if you meant REAL, use `{raw}.0`")
                })?;
                eprintln!("note: runtime didn't expose `{name}`'s type — assumed INT family");
                Ok(n)
            }
        }
    }
}

/// Variable type lookup via `/api/runtime/snapshot`. Propagates transport and
/// server errors; returns `Ok(None)` only when the snapshot simply has no
/// entry for `name` (or returned 404/409 because no snapshot exists yet).
fn snapshot_var_type(client: &Client, name: &str) -> Result<Option<String>> {
    let snap = match client.get("/api/runtime/snapshot") {
        Ok(v) => v,
        Err(e) => match e.downcast_ref::<crate::http::ApiError>() {
            Some(crate::http::ApiError::Status {
                code: 404 | 409, ..
            }) => return Ok(None),
            _ => return Err(e),
        },
    };
    let vars = match snap.get("vars").and_then(|v| v.as_array()) {
        Some(a) => a,
        None => return Ok(None),
    };
    for v in vars {
        if v.get("name").and_then(|n| n.as_str()) == Some(name) {
            return Ok(v
                .get("type_name")
                .and_then(|t| t.as_str())
                .map(String::from));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::pack_value;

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
    fn lreal_says_why_it_cannot_ride_the_32_bit_wire() {
        assert!(err("LREAL", "1.5").contains("doesn't fit the 32-bit force wire"));
    }

    #[test]
    fn an_unknown_type_is_named_rather_than_guessed() {
        let e = err("STRING", "hello");
        assert!(e.contains("STRING"), "{e}");
    }

    /// With no type info the packer guesses from the value's shape and says
    /// so on stderr; overflow still fails rather than wrapping.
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
