//! Edge online control. Native MQTT and HTTP share audit semantics.
use crate::AppState;
use axum::{
    extract::State,
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use ia2_engine::{
    monitor::{self, ModeResponse},
    DebugValue, ProgramHandle, RuntimeWriteError, WriteOutcome,
};
use parking_lot::Mutex;
use serde::Serialize;
use std::{collections::VecDeque, sync::Arc};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/pause", post(rt_pause))
        .route("/resume", post(rt_resume))
        .route("/step", post(rt_step))
        .route("/write", post(rt_write))
        .route("/force", post(rt_force))
        .route("/unforce", post(rt_unforce))
        .route("/inject-scan-stall", post(rt_inject_scan_stall))
        .route("/audit", get(rt_audit))
}

async fn rt_pause(State(state): State<AppState>, _body: axum::body::Bytes) -> Json<ModeResponse> {
    Json(monitor::pause(&state.handle))
}

async fn rt_resume(State(state): State<AppState>, _body: axum::body::Bytes) -> Json<ModeResponse> {
    Json(monitor::resume(&state.handle))
}

async fn rt_step(
    State(state): State<AppState>,
    Json(req): Json<monitor::StepRequest>,
) -> Json<ModeResponse> {
    Json(monitor::step(&state.handle, req.cycles))
}

#[derive(serde::Deserialize)]
struct VarWriteReq {
    name: String,
    /// Same typed literal or legacy word as the IDE's write/force routes.
    value: DebugValue,
    /// Momentary hold: after `pulse_ms` the RUNTIME writes 0 back, so a
    /// dead operator tab can't leave a momentary command latched. Same
    /// contract as the IDE server's write route; latest-write-wins on
    /// overlap.
    #[serde(default)]
    pulse_ms: Option<u32>,
}

#[derive(serde::Deserialize)]
struct VarNameReq {
    name: String,
}

// ---- Write audit (ADR-0002 attribution on the runtime write path) ----
//
// Every write that reaches this process — HTTP /write·/force·/unforce,
// MQTT northbound — is recorded here with its origin (`X-IA2-Origin`
// header, `mqtt`, or `anonymous`). Bounded ring; `GET /audit` serves it.
// The edge binds localhost-only, so the audit is read over the same SSH
// tunnel the writes arrive through.

/// One recorded write attempt. Both sides of the attempt are stored —
/// what the caller ASKED for and what actually LANDED — with a
/// `result` distinguishing ok / clamped / the error text, so denied
/// (governance 403), failed, and clamped writes are as visible as
/// clean ones. An audit that only showed the applied value would let
/// "mqtt asked 150, governance wrote 100" read as "mqtt asked 100" —
/// lying by omission.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct AuditEntry {
    /// Seconds since UNIX epoch (wall clock, like the historian).
    ts_unix_secs: u64,
    /// What the caller SAYS it is (`X-IA2-Origin`: `gui`, `cs`, …, or
    /// `anonymous`). Anyone who can reach the socket can claim any label;
    /// read it as a label, not as proof.
    pub(crate) origin: String,
    /// The HTTP `Origin` header the request actually carried, when it had
    /// one. A browser sets it and a page cannot change it, so it says which
    /// page a browser-made write came from (the operator panel served by this
    /// runtime shows up as its own address); curl, `cs` and the IDE server's
    /// proxy send none. Absent for MQTT northbound writes.
    #[serde(skip_serializing_if = "Option::is_none")]
    http_origin: Option<String>,
    pub(crate) op: String,
    pub(crate) name: String,
    /// Requested value in the original encoding. Absent for unforce.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) requested: Option<DebugValue>,
    /// What was actually written after governance. Present only when
    /// the write was applied; `applied != requested` ⇔ `result` is
    /// "clamped".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) applied: Option<DebugValue>,
    /// "ok", "clamped", or the error text verbatim (a governance
    /// denial records its reason here).
    pub(crate) result: String,
}

pub(crate) type AuditLog = Arc<Mutex<VecDeque<AuditEntry>>>;

const AUDIT_CAP: usize = 256;

pub(crate) fn record_audit(
    log: &AuditLog,
    origin: &str,
    op: &str,
    name: &str,
    requested: Option<DebugValue>,
    applied: Option<DebugValue>,
    result: &str,
) {
    push_audit(
        log,
        audit_entry(origin, None, op, name, requested, applied, result),
    );
}

/// [`record_audit`] for a request that came in over HTTP: the self-declared
/// label from `X-IA2-Origin` plus the real `Origin` header, if any.
fn record_audit_http(
    log: &AuditLog,
    headers: &axum::http::HeaderMap,
    op: &str,
    name: &str,
    requested: Option<DebugValue>,
    applied: Option<DebugValue>,
    result: &str,
) {
    let http_origin = http_origin_of(headers);
    push_audit(
        log,
        audit_entry(
            origin_of(headers),
            http_origin.as_deref(),
            op,
            name,
            requested,
            applied,
            result,
        ),
    );
}

fn truncate_audit_field(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn audit_entry(
    origin: &str,
    http_origin: Option<&str>,
    op: &str,
    name: &str,
    requested: Option<DebugValue>,
    applied: Option<DebugValue>,
    result: &str,
) -> AuditEntry {
    let ts_unix_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    AuditEntry {
        ts_unix_secs,
        origin: truncate_audit_field(origin, 64),
        http_origin: http_origin.map(str::to_string),
        op: truncate_audit_field(op, 32),
        name: truncate_audit_field(name, 128),
        requested,
        applied,
        result: truncate_audit_field(result, 256),
    }
}

fn push_audit(log: &AuditLog, entry: AuditEntry) {
    let mut g = log.lock();
    if g.len() >= AUDIT_CAP {
        g.pop_front();
    }
    g.push_back(entry);
}

/// Audit outcome for one write/force attempt: `(applied, result)`
/// derived from the requested value and what the runtime answered.
/// "clamped" is claimed exactly when governance altered the value —
/// the log must never say a write landed as asked when it did not,
/// nor the reverse.
pub(crate) fn audit_outcome(
    requested: DebugValue,
    result: &Result<DebugValue, RuntimeWriteError>,
) -> (Option<DebugValue>, String) {
    match result {
        Ok(v) if *v == requested => (Some(*v), "ok".to_string()),
        Ok(v) => (Some(*v), "clamped".to_string()),
        Err(e) => (None, e.to_string()),
    }
}

/// Writes carry delivery state on top of the applied value. An undelivered
/// write IS an applied write — the ring records what the VM took — so the
/// distinction rides in the outcome text, where the trail shows the value
/// never reached that device. Forces use [`audit_outcome`] directly; they
/// pin a VM value and make no claim about the field.
pub(crate) fn write_audit_outcome(
    requested: DebugValue,
    result: &Result<WriteOutcome, RuntimeWriteError>,
) -> (Option<DebugValue>, String) {
    match result {
        Ok(o) => {
            let (applied, base) =
                audit_outcome(requested, &Ok::<DebugValue, RuntimeWriteError>(o.value));
            match &o.undelivered_device {
                Some(device) => (
                    applied,
                    format!("{base}; not delivered to device '{device}' (link down)"),
                ),
                None => (applied, base),
            }
        }
        Err(e) => (None, e.to_string()),
    }
}

/// Origin of a mutating request for the audit ring: the `X-IA2-Origin`
/// header (`gui`, `cs`, …) or `anonymous` when absent. The header value
/// is only ever stored/printed, never interpolated into a command.
pub(crate) fn origin_of(headers: &axum::http::HeaderMap) -> &str {
    headers
        .get("x-ia2-origin")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or("anonymous")
}

/// The HTTP `Origin` header of a request, for the audit ring: only text, with
/// anything that is not printable ASCII replaced, and cut at 200 characters
/// (a header can be 8 KB; the ring keeps 256 entries).
fn http_origin_of(headers: &axum::http::HeaderMap) -> Option<String> {
    let raw = headers.get(axum::http::header::ORIGIN)?.to_str().ok()?;
    Some(
        raw.chars()
            .take(200)
            .map(|c| if c.is_ascii_graphic() { c } else { '?' })
            .collect(),
    )
}

fn write_err(e: RuntimeWriteError) -> (StatusCode, String) {
    match e {
        RuntimeWriteError::UnknownVariable(n) => {
            (StatusCode::NOT_FOUND, format!("unknown variable '{n}'"))
        }
        RuntimeWriteError::InvalidTarget(msg) => (StatusCode::UNPROCESSABLE_ENTITY, msg),
        RuntimeWriteError::Disconnected => {
            (StatusCode::CONFLICT, "scan loop has stopped".to_string())
        }
        RuntimeWriteError::Busy => (StatusCode::TOO_MANY_REQUESTS, e.to_string()),
        RuntimeWriteError::Vm(e) => (StatusCode::INTERNAL_SERVER_ERROR, e),
        RuntimeWriteError::GovernanceDenied(n) => (
            StatusCode::FORBIDDEN,
            format!("write to '{n}' rejected by project governance"),
        ),
    }
}

/// The `/write` success body.
///
/// Extracted so its KEYS are covered by a test. They are hand-written strings
/// here — unlike the IDE server's typed `WriteVariableResponse`, which the
/// compiler checks — and the operator panel reads them by name, so a typo
/// would compile, deploy, and silently drop the undelivered warning.
///
/// `ok` stays in the body: `cs edge` reads it (crates/cli/src/cmd/edge.rs).
fn write_response(name: &str, outcome: &WriteOutcome) -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "name": name,
        "value": outcome.value,
        "sample_after": outcome.sample_after,
        // Same contract as the IDE server's WriteVariableResponse: the write
        // was applied, and this names the device it cannot currently reach.
        "undelivered_device": outcome.undelivered_device,
    })
}

/// Runs a control command and records its audit entry in a task of its own.
/// hyper drops a handler's future when its client disconnects, but a command
/// already queued to the scan loop still runs; recorded from the handler, its
/// audit entry was lost with the future, leaving an applied write with no
/// `/audit` row. A panic in the task still reaches the handler's panic layer.
async fn run_detached<T: Send + 'static>(
    work: impl std::future::Future<Output = Result<T, (StatusCode, String)>> + Send + 'static,
) -> Result<T, (StatusCode, String)> {
    match tokio::spawn(work).await {
        Ok(result) => result,
        Err(e) => match e.try_into_panic() {
            Ok(payload) => std::panic::resume_unwind(payload),
            Err(_) => Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "runtime is shutting down".to_string(),
            )),
        },
    }
}

async fn rt_write(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(req): Json<VarWriteReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let name = req.name.clone();
    let outcome = audited_write(state.handle.clone(), state.audit.clone(), headers, req).await?;
    Ok(Json(write_response(&name, &outcome)))
}

async fn audited_write(
    handle: ProgramHandle,
    audit: AuditLog,
    headers: axum::http::HeaderMap,
    req: VarWriteReq,
) -> Result<WriteOutcome, (StatusCode, String)> {
    run_detached(async move {
        // The momentary-pulse reset guarantee lives in the shared monitor
        // core — one implementation for IDE server and edge runtime.
        let result = monitor::write_with_pulse(&handle, &req.name, req.value, req.pulse_ms).await;
        let (applied, outcome) = write_audit_outcome(req.value, &result);
        record_audit_http(
            &audit,
            &headers,
            "write",
            &req.name,
            Some(req.value),
            applied,
            &outcome,
        );
        result.map_err(write_err)
    })
    .await
}

async fn rt_force(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(req): Json<VarWriteReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let name = req.name.clone();
    let v = audited_force(state.handle.clone(), state.audit.clone(), headers, req).await?;
    Ok(Json(
        serde_json::json!({ "ok": true, "name": name, "value": v }),
    ))
}

async fn audited_force(
    handle: ProgramHandle,
    audit: AuditLog,
    headers: axum::http::HeaderMap,
    req: VarWriteReq,
) -> Result<DebugValue, (StatusCode, String)> {
    run_detached(async move {
        let result = handle.force_variable(&req.name, req.value).await;
        // Forces bypass governance (ADR-0002), so `applied == requested`
        // on success — audit_outcome would still expose a regression that
        // ever clamped a force, as a "clamped" entry.
        let (applied, outcome) = audit_outcome(req.value, &result);
        record_audit_http(
            &audit,
            &headers,
            "force",
            &req.name,
            Some(req.value),
            applied,
            &outcome,
        );
        result.map_err(write_err)
    })
    .await
}

async fn rt_unforce(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(req): Json<VarNameReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let name = req.name.clone();
    audited_unforce(state.handle.clone(), state.audit.clone(), headers, req).await?;
    Ok(Json(serde_json::json!({ "ok": true, "name": name })))
}

async fn audited_unforce(
    handle: ProgramHandle,
    audit: AuditLog,
    headers: axum::http::HeaderMap,
    req: VarNameReq,
) -> Result<(), (StatusCode, String)> {
    run_detached(async move {
        let result = handle.unforce_variable(&req.name).await;
        let outcome = match &result {
            Ok(()) => "ok".to_string(),
            Err(e) => e.to_string(),
        };
        record_audit_http(&audit, &headers, "unforce", &req.name, None, None, &outcome);
        result.map_err(write_err)
    })
    .await
}

#[derive(serde::Deserialize)]
struct InjectScanStallReq {
    stall_ms: u64,
    #[serde(default = "default_inject_scans")]
    scans: u32,
}

fn default_inject_scans() -> u32 {
    ia2_engine::WATCHDOG_OVERRUN_THRESHOLD + 1
}

/// Fault injection (test primitive): stall the next N scans so the
/// scan watchdog trips through its real path. Deliberately drives the
/// runtime into latched failsafe — bench rehearsals of the watchdog
/// runbook, not normal operation. Restart the service to recover.
async fn rt_inject_scan_stall(
    State(state): State<AppState>,
    Json(req): Json<InjectScanStallReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    state
        .handle
        .inject_scan_stall(req.stall_ms, req.scans)
        .await
        .map_err(write_err)?;
    Ok(Json(
        serde_json::json!({ "injected": { "stall_ms": req.stall_ms, "scans": req.scans } }),
    ))
}

/// The write-audit ring, oldest first. Every HTTP /write·/force·/unforce
/// and every MQTT northbound write lands here with its origin and
/// outcome — denied and failed writes included.
async fn rt_audit(State(state): State<AppState>) -> Json<Vec<AuditEntry>> {
    let entries: Vec<AuditEntry> = state.audit.lock().iter().cloned().collect();
    Json(entries)
}

#[cfg(test)]
mod write_response_tests {
    use super::write_response;
    use ia2_engine::WriteOutcome;

    #[test]
    fn the_body_carries_the_keys_the_panel_reads_by_name() {
        let delivered = write_response(
            "stop_cmd",
            &WriteOutcome {
                sample_after: 0,
                value: 1.into(),
                undelivered_device: None,
            },
        );
        assert_eq!(delivered["ok"], true, "cs edge reads this");
        assert_eq!(delivered["name"], "stop_cmd");
        assert_eq!(delivered["value"], 1);
        assert!(
            delivered["undelivered_device"].is_null(),
            "a delivered write must say so explicitly, not omit the key"
        );

        let stranded = write_response(
            "stop_cmd",
            &WriteOutcome {
                sample_after: 0,
                value: 1.into(),
                undelivered_device: Some("bus_a".into()),
            },
        );
        assert_eq!(
            stranded["value"], 1,
            "an undelivered write is still applied"
        );
        assert_eq!(
            stranded["undelivered_device"], "bus_a",
            "this exact key is what the panel reads; renaming it drops the warning silently"
        );
    }
}

#[cfg(test)]
mod tests;
