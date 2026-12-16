//! Runtime-monitor routes — the IDE server's half of the shared
//! online-debug surface. The SEMANTICS (pulse reset, force
//! bookkeeping, mode ops, wire shapes) live once in
//! `ia2_engine::monitor`; the edge runtime mounts the same ops on
//! its own router. This file is only the IDE-side axum glue.

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use ia2_engine::{DebugValue, ProgramHandle};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::ApiError;
use crate::routes::{access, ProjectName};
use crate::state::{AppState, RunOwner, RunningProgram};

// ============================================================
//  Runtime — synchronous queries + variable writes
// ============================================================

/// Optional run selector for clients that need a consistent observation
/// across several requests, including same-project replacements.
pub struct RunTarget {
    project: ProjectName,
    id: Option<String>,
}

use ia2_http::{requested_run, RUN_HEADER};

impl RunTarget {
    fn parse(headers: &axum::http::HeaderMap) -> Result<Self, ApiError> {
        let id = requested_run(headers)
            .map_err(|reason| ApiError::BadRequest(reason.into()))?
            .map(str::to_owned);
        Ok(Self {
            project: crate::routes::parse_project_header(headers)?,
            id,
        })
    }

    pub(crate) fn for_stop(headers: &axum::http::HeaderMap) -> Result<Option<Self>, ApiError> {
        headers
            .contains_key(RUN_HEADER)
            .then(|| Self::parse(headers))
            .transpose()
    }

    fn check(&self, project: &str, id: &str) -> Result<(), ApiError> {
        if self.project.as_deref().is_some_and(|name| name != project) {
            return Err(ApiError::Conflict(format!(
                "runtime belongs to project '{project}'"
            )));
        }
        if self.id.as_deref().is_some_and(|expected| expected != id) {
            return Err(ApiError::Conflict(
                "run replaced, X-IA2-Run-Id no longer matches".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn check_owner(&self, owner: Option<&RunOwner>) -> Result<(), ApiError> {
        match owner {
            Some(run) => self.check(&run.project, &run.id),
            None if self.id.is_some() => Err(ApiError::Conflict("run no longer exists".into())),
            None => Ok(()),
        }
    }

    fn live<'a>(&self, run: Option<&'a RunningProgram>) -> Result<&'a ProgramHandle, ApiError> {
        let run = run.ok_or_else(|| ApiError::Conflict("no program running".into()))?;
        self.check(&run.project_name, run.handle.run_id())?;
        if self.id.is_some() {
            if let Some(fault) = run.handle.fault() {
                return Err(ApiError::Conflict(format!("run faulted: {fault}")));
            }
        }
        Ok(&run.handle)
    }
}

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for RunTarget {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _: &S,
    ) -> Result<Self, ApiError> {
        Self::parse(&parts.headers)
    }
}

// Unscoped reads may inspect stopped data. An explicitly named run must
// still be live. Take locks in start order (slot, owner), then pin the
// cache generation through the actual read or acknowledgement.
fn telemetry<'a>(
    state: &'a AppState,
    target: &RunTarget,
) -> Result<parking_lot::RwLockReadGuard<'a, Option<RunOwner>>, ApiError> {
    let slot = target.id.as_ref().map(|_| state.program.lock());
    let owner = state.telemetry_owner.read();
    target.check_owner(owner.as_ref())?;
    if let Some(slot) = slot {
        if slot.is_none() {
            let reason = owner
                .as_ref()
                .and_then(|run| run.last_error.as_deref())
                .unwrap_or("program stopped");
            return Err(ApiError::Conflict(format!("run ended: {reason}")));
        }
        target.live(slot.as_ref())?;
    }
    Ok(owner)
}

#[derive(Deserialize)]
pub struct SampleQuery {
    after: Option<u64>,
    #[serde(default)]
    next: bool,
    #[serde(default)]
    wait_ms: u64,
}

/// A guarded read can wait for a strictly later sample. Subscribe before
/// reading and recheck ownership on every wakeup, including a timeout.
/// Guarded readers can request the next retained sample in publication order.
pub async fn runtime_snapshot(
    State(state): State<AppState>,
    project: RunTarget,
    coding: ia2_http::Coding,
    axum::extract::Query(query): axum::extract::Query<SampleQuery>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    let Some(sample) = wait_for_sample(&state, &project, query).await? else {
        return Ok(coding.json(axum::body::Bytes::from_static(b"null")));
    };
    let data = sample.json(coding).await;
    // The blocking pool may have taken time. Do not deliver a snapshot
    // of a replaced run to a guarded reader queued during that interval.
    let _owner = telemetry(&state, &project)?;
    Ok(match data {
        Ok(packet) => coding.json(packet),
        Err(error) => error.into_response(),
    })
}

async fn wait_for_sample(
    state: &AppState,
    project: &RunTarget,
    query: SampleQuery,
) -> Result<Option<crate::state::SnapshotFrame>, ApiError> {
    use tokio::time::{timeout_at, Duration, Instant};
    static WAITERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(128);
    if query.wait_ms > 5_000 || (query.wait_ms != 0 && query.after.is_none()) {
        return Err(ApiError::BadRequest(
            "wait_ms requires after and must be 0..5000".into(),
        ));
    }
    let Some(after) = query.after else {
        if query.next {
            return Err(ApiError::BadRequest("next requires after".into()));
        }
        let _owner = telemetry(state, project)?;
        return Ok(state.last_snapshot.borrow().as_ref().cloned());
    };
    if project.id.is_none() {
        return Err(ApiError::BadRequest("after requires X-IA2-Run-Id".into()));
    }
    let mut samples = state.last_snapshot.subscribe();
    let deadline = Instant::now() + Duration::from_millis(query.wait_ms);
    let mut permit = None;
    loop {
        {
            let _owner = telemetry(state, project)?;
            let sample = samples.borrow_and_update();
            if let Some(frame) = sample.after(after, query.next) {
                return Ok(Some(frame.clone()));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
        if permit.is_none() {
            permit = Some(WAITERS.try_acquire().map_err(|_| {
                ApiError::TooManyRequests("Too many pending snapshot reads".into())
            })?);
        }
        // A sender lives in `state` throughout the request.
        let _ = timeout_at(deadline, samples.changed()).await;
    }
}

// ============================================================
//  History + alarms — served by the shared monitor layer
// ============================================================

/// Downsampled history for the named variables (min/max/last buckets).
/// Backed by the in-memory historian on the IDE server; the edge
/// runtime serves the same shape from its current recording at /history.
pub async fn runtime_history<const PREVIOUS: bool>(
    State(state): State<AppState>,
    project: RunTarget,
    axum::extract::Query(q): axum::extract::Query<ia2_engine::monitor::HistoryQuery>,
) -> axum::response::Response {
    ia2_http::json::HISTORY
        .respond(move || {
            let _owner = telemetry(&state, &project)?;
            q.resolve(&state.historian, PREVIOUS)
                .map_err(ApiError::from)
        })
        .await
}

/// Live alarm states (severity-major, standing first). Defined by the
/// project's alarms.toml; evaluated while a program runs.
pub async fn runtime_alarms(
    State(state): State<AppState>,
    project: RunTarget,
) -> Result<Json<Vec<ia2_engine::monitor::AlarmState>>, ApiError> {
    let _owner = telemetry(&state, &project)?;
    Ok(Json(state.alarms.lock().states()))
}

/// Acknowledge one alarm. 404 for an unknown id.
pub async fn runtime_alarm_ack(
    State(state): State<AppState>,
    project: RunTarget,
    headers: axum::http::HeaderMap,
    AxumPath(id): AxumPath<String>,
    _body: axum::body::Bytes,
) -> Result<Json<ia2_engine::monitor::AlarmState>, ApiError> {
    let _owner = telemetry(&state, &project)?;
    // Masking a standing alarm is a mutating operator action —
    // attributed like every other mutating runtime route (ADR-0002).
    state.maybe_attribute_external(origin_of(&headers).as_deref(), format!("ack {id}"));
    let now_us = ia2_engine::monitor::wall_now_us();
    state
        .alarms
        .lock()
        .ack(&id, now_us)
        .map(Json)
        .map_err(ApiError::NotFound)
}

#[derive(Debug, Deserialize)]
pub struct JournalQuery {
    #[serde(default = "default_journal_limit")]
    pub limit: usize,
}

fn default_journal_limit() -> usize {
    100
}

/// Most-recent-first alarm journal (raised / acked / returned).
pub async fn runtime_alarm_journal(
    State(state): State<AppState>,
    project: RunTarget,
    axum::extract::Query(q): axum::extract::Query<JournalQuery>,
) -> Result<Json<Vec<ia2_engine::monitor::AlarmJournalEntry>>, ApiError> {
    let _owner = telemetry(&state, &project)?;
    Ok(Json(state.alarms.lock().journal(q.limit)))
}

mod status;
use ia2_engine::monitor::ForceEntry;
pub use status::runtime_status;

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct WriteVariableRequest {
    /// A signed word or a typed IEC scalar matching the declaration.
    pub value: DebugValue,
    /// Momentary hold: after `pulse_ms` the SERVER writes 0 back. The
    /// reset guarantee lives here — not in a page timer — so a closed
    /// tab or suspended tablet can't leave a momentary command latched
    /// (the HMI pulse action's contract). Overlapping pulses on one
    /// variable are latest-write-wins.
    #[serde(default)]
    pub pulse_ms: Option<u32>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct WriteVariableResponse {
    pub sample_after: u64,
    pub name: String,
    pub value: DebugValue,
    /// Set when the value landed in the VM but the device carrying this
    /// variable has a dead transport, so it is NOT reaching the field.
    /// The write is still applied — a Stop that arrives late when the link
    /// returns beats one that was never commanded — but a caller that
    /// reports a bare success here would be telling the operator the plant
    /// obeyed. `null` on an internal variable with no Output mapping, and
    /// on a healthy link, which is transport health only: it does not
    /// prove the value took effect.
    pub undelivered_device: Option<String>,
}

/// Poke a variable while the program is running. Applied between scan
/// rounds (so the next round's logic sees the new value). 404 if the
/// name doesn't resolve to any declared variable; 409 if no program is
/// running.
pub async fn write_runtime_variable(
    State(state): State<AppState>,
    project: RunTarget,
    headers: axum::http::HeaderMap,
    AxumPath(name): AxumPath<String>,
    Json(req): Json<WriteVariableRequest>,
) -> Result<Json<WriteVariableResponse>, ApiError> {
    let handle = live_program(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), format!("write {name}"));
    // The momentary-pulse reset guarantee lives in the shared monitor
    // core — one implementation for IDE server and edge runtime.
    let outcome =
        ia2_engine::monitor::write_with_pulse(&handle, &name, req.value, req.pulse_ms).await?;
    Ok(Json(WriteVariableResponse {
        sample_after: outcome.sample_after,
        name,
        value: outcome.value,
        undelivered_device: outcome.undelivered_device,
    }))
}

// ============================================================
//  Debug control trio: pause / resume / step + force / unforce
//
//  All four endpoints share the same "look up the live handle, 409
//  if nothing running" pattern as `write_runtime_variable`. Mode
//  toggles are synchronous on the bridge side (just a mutex write);
//  force commands round-trip through the cmd channel so the scan
//  loop can validate the variable name before the ack comes back.
// ============================================================

pub use ia2_engine::monitor::{ModeResponse, StepRequest};

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct ForceRequest {
    pub value: DebugValue,
}

/// Origin of a mutating request for attribution (ADR-0002): the
/// sanitized `X-IA2-Origin` header value (`gui`, `cs`, `hmi`, `mqtt`,
/// …). The label is self-declared — NOT authentication — so it is
/// sanitized (`state::sanitize_origin`: charset + length cap) rather
/// than trusted or silently dropped. `None` means no usable label
/// arrived: an unattributed external writer, for which the server
/// flashes the takeover overlay. This is the server crate's ONE
/// header-reading implementation — route handlers must not re-read
/// the header themselves.
pub(crate) fn origin_of(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get("x-ia2-origin")
        .and_then(|v| v.to_str().ok())
        .and_then(crate::state::sanitize_origin)
}

/// Check an explicit selector and clone the handle in the same critical
/// section. A run in another window may have replaced the observed one
/// between the client's status read and this request.
fn live_program(state: &AppState, target: &RunTarget) -> Result<ProgramHandle, ApiError> {
    target.live(state.program.lock().as_ref()).cloned()
}

pub async fn runtime_pause(
    State(state): State<AppState>,
    project: RunTarget,
    headers: axum::http::HeaderMap,
    _body: axum::body::Bytes,
) -> Result<Json<ModeResponse>, ApiError> {
    let handle = live_program(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), "pause".into());
    Ok(Json(ia2_engine::monitor::pause(&handle)))
}

pub async fn runtime_resume(
    State(state): State<AppState>,
    project: RunTarget,
    headers: axum::http::HeaderMap,
    _body: axum::body::Bytes,
) -> Result<Json<ModeResponse>, ApiError> {
    let handle = live_program(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), "resume".into());
    Ok(Json(ia2_engine::monitor::resume(&handle)))
}

pub async fn runtime_step(
    State(state): State<AppState>,
    project: RunTarget,
    headers: axum::http::HeaderMap,
    body: Option<Json<StepRequest>>,
) -> Result<Json<ModeResponse>, ApiError> {
    let handle = live_program(&state, &project)?;
    let cycles = body.map(|Json(r)| r.cycles).unwrap_or(1);
    state.maybe_attribute_external(origin_of(&headers).as_deref(), format!("step {cycles}"));
    Ok(Json(ia2_engine::monitor::step(&handle, cycles)))
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ForceResponse {
    pub name: String,
    pub value: DebugValue,
}

/// Pin a variable's value. The scan loop applies it on every cycle
/// until `unforce_runtime_variable` is called. 404 if the variable
/// isn't declared in this POU; 409 if nothing's running.
pub async fn force_runtime_variable(
    State(state): State<AppState>,
    project: RunTarget,
    headers: axum::http::HeaderMap,
    AxumPath(name): AxumPath<String>,
    Json(req): Json<ForceRequest>,
) -> Result<Json<ForceResponse>, ApiError> {
    let handle = live_program(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), format!("force {name}"));
    let value = handle.force_variable(&name, req.value).await?;
    Ok(Json(ForceResponse { name, value }))
}

/// Release a forced variable. No-op (200) if the variable wasn't
/// forced — convenient for idempotent agent retries.
pub async fn unforce_runtime_variable(
    State(state): State<AppState>,
    project: RunTarget,
    headers: axum::http::HeaderMap,
    AxumPath(name): AxumPath<String>,
    _body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let handle = live_program(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), format!("unforce {name}"));
    handle.unforce_variable(&name).await?;
    Ok(Json(serde_json::json!({ "name": name, "forced": false })))
}

/// Body for `POST /api/runtime/inject-scan-stall`.
#[derive(Deserialize)]
pub struct InjectScanStallRequest {
    /// Wall-clock stall per scan, in milliseconds. Pick something
    /// comfortably over the task interval or nothing overruns.
    pub stall_ms: u64,
    /// How many consecutive scans to stall. Defaults to one more than
    /// the watchdog threshold — enough to trip it.
    #[serde(default = "default_inject_scans")]
    pub scans: u32,
}

fn default_inject_scans() -> u32 {
    ia2_engine::WATCHDOG_OVERRUN_THRESHOLD + 1
}

/// Fault injection: deliberately stall the next N scans so the scan
/// watchdog trips through its real code path. This is the test
/// primitive behind the `inject` scenario step — the only way a
/// scenario can drive a timing fault deterministically. On a live
/// plant this drives the runtime into latched failsafe on purpose;
/// there is no undo other than restarting the program.
pub async fn inject_scan_stall(
    State(state): State<AppState>,
    project: RunTarget,
    headers: axum::http::HeaderMap,
    Json(req): Json<InjectScanStallRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let handle = live_program(&state, &project)?;
    // Deliberately latching the runtime into failsafe is the LAST
    // mutating route that may run in silence — attributed like the
    // rest (ADR-0002; api.md's "every mutating runtime route" claim).
    state.maybe_attribute_external(origin_of(&headers).as_deref(), "inject-scan-stall".into());
    handle.inject_scan_stall(req.stall_ms, req.scans).await?;
    Ok(Json(
        serde_json::json!({ "injected": { "stall_ms": req.stall_ms, "scans": req.scans } }),
    ))
}

/// List currently-forced variables. Returns `[]` when nothing's
/// running (rather than 409) — easier for clients to render.
pub async fn list_runtime_forces(
    State(state): State<AppState>,
    project: RunTarget,
) -> Result<axum::response::Response, ApiError> {
    let view = {
        let slot = state.program.lock();
        if slot.is_none() && project.id.is_none() {
            ia2_engine::ForceSnapshot::default()
        } else {
            project.live(slot.as_ref())?.force_snapshot()
        }
    };
    Ok(ia2_http::status::response(&view, None, Some(&view), None))
}

// ============================================================
//  Edge runtime proxy — the same debug ops, on a deployed edge
// ============================================================

/// Proxy an online-debug control op to the edge runtime over ssh. `op`
/// is whitelisted (it's interpolated into the remote curl command). The
/// request body (if any) is forwarded as the JSON payload — e.g.
/// `{cycles}` for step, `{name,value}` for write/force.
///
/// The edge's own answer passes through with its ORIGINAL status and
/// body (a governance denial on the edge is a 403 here too, with the
/// edge's error text verbatim — not a 500). ADR-0002's "unlisted
/// writes are 403" must hold on every one of the four write paths,
/// and the CLI's exit-code contract (4xx = caller-fixable, 5xx =
/// infra) depends on the status surviving the ssh hop. Only transport
/// failures (ssh, curl, an unparseable response) are this server's own
/// 500s.
pub async fn edge_runtime_route(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    AxumPath((name, op)): AxumPath<(String, String)>,
    body: Option<Json<serde_json::Value>>,
) -> Result<axum::response::Response, ApiError> {
    const ALLOWED: [&str; 6] = ["pause", "resume", "step", "write", "force", "unforce"];
    if !ALLOWED.contains(&op.as_str()) {
        return Err(ApiError::BadRequest(format!("unknown runtime op '{op}'")));
    }
    let run_id = requested_run(&headers).map_err(|e| ApiError::BadRequest(e.into()))?;
    let origin = origin_of(&headers);
    // An unattributed writer reaching the plant THROUGH the IDE still
    // flashes the takeover overlay (ADR-0002).
    state.maybe_attribute_external(origin.as_deref(), format!("{op} on edge {name}"));
    let edge = access::edge(state, project, name).await?;
    let payload = body
        .map(|Json(v)| v)
        .unwrap_or_else(|| serde_json::json!({}));
    let result =
        crate::edges::proxy_edge_runtime_op(&edge, &op, &payload, origin.as_deref(), run_id).await;
    edge_proxy_response(result)
}

/// Proxy an alarm acknowledgement (`POST /alarms/{id}/ack`) to a deployed
/// edge runtime over ssh. The alarm id is percent-encoded before it enters
/// the remote curl URL so ids containing `:` (like `device:plc1`) stay both
/// intact and shell-safe.
pub async fn edge_alarm_ack_route(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    AxumPath((name, id)): AxumPath<(String, String)>,
    _body: axum::body::Bytes,
) -> Result<axum::response::Response, ApiError> {
    if id.is_empty() {
        return Err(ApiError::BadRequest("alarm id must not be empty".into()));
    }
    let run_id = requested_run(&headers).map_err(|e| ApiError::BadRequest(e.into()))?;
    let origin = origin_of(&headers);
    state.maybe_attribute_external(origin.as_deref(), format!("ack alarm {id} on edge {name}"));
    let edge = access::edge(state, project, name).await?;
    let encoded_id =
        percent_encoding::utf8_percent_encode(&id, percent_encoding::NON_ALPHANUMERIC).to_string();
    let result = crate::edges::proxy_edge_runtime_op(
        &edge,
        &format!("alarms/{encoded_id}/ack"),
        &serde_json::json!({}),
        origin.as_deref(),
        run_id,
    )
    .await;
    edge_proxy_response(result)
}

/// Map the typed proxy result onto the HTTP response: 2xx JSON is
/// re-served as JSON, a non-2xx edge answer is replayed status+body
/// verbatim, and only transport faults become this server's own 500.
/// Split out of the handler so the passthrough is unit-testable.
pub(crate) fn edge_proxy_response(
    result: crate::edges::ProxyReply,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse as _;
    match result {
        Ok((code, body)) => Ok((
            axum::http::StatusCode::from_u16(code).expect("validated HTTP status"),
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response()),
        Err(crate::edges::EdgeRuntimeError::Status { code, body }) => {
            let status = axum::http::StatusCode::from_u16(code)
                .unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
            Ok((
                status,
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/plain; charset=utf-8",
                )],
                body,
            )
                .into_response())
        }
        Err(crate::edges::EdgeRuntimeError::Busy) => Err(ApiError::TooManyRequests(
            "Too many edge requests in flight".into(),
        )),
        Err(crate::edges::EdgeRuntimeError::Transport(e)) => Err(ApiError::Internal(e)),
    }
}

/// Proxy the edge runtime's write-audit ring (`GET /audit`). The ring
/// is the agent-facing "who wrote what" record and the edge binds
/// localhost-only — without this proxy (and the matching
/// `cs get edges/<n>/audit` path) the one resource built FOR
/// auditability would be the only edge read requiring a hand-rolled
/// ssh tunnel.
pub async fn edge_audit_route(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Result<axum::response::Response, ApiError> {
    let edge = access::edge(state, project, name).await?;
    crate::runtime_routes::edge_proxy_response(
        crate::edges::proxy_edge_runtime_get(&edge, "audit").await,
    )
}

/// Read-only diagnostic upload; no write attribution or scan mutation.
pub async fn runtime_sdo_upload(
    State(state): State<AppState>,
    project: RunTarget,
    axum::extract::Query(query): axum::extract::Query<ia2_engine::monitor::sdo::UploadQuery>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    let handle = live_program(&state, &project)?;
    let (status, body) = ia2_engine::monitor::sdo::upload(&handle, query).await;
    Ok((
        axum::http::StatusCode::from_u16(status).expect("SDO status code"),
        Json(body),
    ))
}

pub async fn edge_sdo_upload(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    axum::extract::Query(query): axum::extract::Query<ia2_engine::monitor::sdo::UploadQuery>,
) -> Result<axum::response::Response, ApiError> {
    let address = query
        .address()
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let edge = access::edge(state, project, name).await?;
    let device =
        percent_encoding::utf8_percent_encode(&query.device, percent_encoding::NON_ALPHANUMERIC);
    let path = format!(
        "sdo?device={device}&slave={}&index={}&subindex={}",
        address.slave, address.index, address.subindex
    );
    edge_proxy_response(crate::edges::proxy_edge_runtime_get(&edge, &path).await)
}

/// Stored evidence is available even with no running program; GET never contacts a bus.
pub async fn engineering_history(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<ia2_engine::monitor::engineering::EngineeringHistory>, ApiError> {
    let store = access::owned_store(&state, &project)?;
    let directory = store.root().join("state/engineering");
    state
        .engineering
        .history(directory)
        .await
        .map(Json)
        .map_err(ApiError::Unavailable)
}

pub async fn engineering_refresh(
    State(state): State<AppState>,
    project: ProjectName,
    Json(target): Json<ia2_engine::monitor::engineering::EngineeringTarget>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    target.validate().map_err(ApiError::BadRequest)?;
    let store = access::owned_store(&state, &project)?;
    let name = store.name().to_owned();
    let directory = store.root().join("state/engineering");
    let handle = {
        let program = state.program.lock();
        let running = program.as_ref().filter(|p| p.project_name == name)
            .ok_or_else(|| ApiError::Conflict("No program running for the selected project; observation does not start hardware".into()))?;
        running.handle.clone()
    };
    Ok(
        match state
            .engineering
            .refresh(directory, name, target, handle)
            .await
        {
            Ok(result) => Json(result).into_response(),
            Err((status, message)) => (
                axum::http::StatusCode::from_u16(status).expect("engineering status"),
                message,
            )
                .into_response(),
        },
    )
}

pub async fn edge_engineering_history(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Result<axum::response::Response, ApiError> {
    let edge = access::edge(state, project, name).await?;
    edge_proxy_response(crate::edges::proxy_edge_runtime_get(&edge, "engineering-state").await)
}

pub async fn edge_engineering_refresh(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    Json(target): Json<ia2_engine::monitor::engineering::EngineeringTarget>,
) -> Result<axum::response::Response, ApiError> {
    target.validate().map_err(ApiError::BadRequest)?;
    let edge = access::edge(state, project, name).await?;
    edge_proxy_response(
        crate::edges::proxy_edge_runtime_op(
            &edge,
            "engineering-state/refresh",
            &serde_json::to_value(target).expect("target JSON"),
            None,
            None,
        )
        .await,
    )
}

fn retain_control(
    state: &AppState,
    project: &ProjectName,
) -> Result<std::sync::Arc<ia2_engine::retain::RetainControl>, ApiError> {
    let name = {
        let projects = state.projects.lock();
        match project.as_deref() {
            Some(name) => projects.get(name),
            None => projects.active(),
        }
        .ok_or(ApiError::NoProject)?
        .name()
        .to_owned()
    };
    state.retain_controls.lock().get(&name).cloned().ok_or_else(|| ApiError::Conflict("no RETAIN result for this project's current server session; start the intended run first".into()))
}

/// Keep the route explicit. An older edge may silently ignore a new
/// query flag and return samples from the wrong run.
pub async fn edge_history<const PREVIOUS: bool>(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<ia2_engine::monitor::HistoryQuery>,
) -> Result<axum::response::Response, ApiError> {
    use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
    let run = requested_run(&headers).map_err(|e| ApiError::BadRequest(e.into()))?;
    let route = if PREVIOUS {
        "history/previous"
    } else {
        "history"
    };
    let path = format!(
        "{route}?vars={}&from_us={}&to_us={}&step_ms={}",
        utf8_percent_encode(&q.vars, NON_ALPHANUMERIC),
        q.from_us,
        q.to_us,
        q.step_ms,
    );
    let edge = access::edge(state, project, name).await?;
    edge_proxy_response(crate::edges::proxy_edge_runtime_get_for_run(&edge, &path, run).await)
}

pub async fn edge_timing(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    let run = requested_run(&headers).map_err(|e| ApiError::BadRequest(e.into()))?;
    let edge = access::edge(state, project, name).await?;
    edge_proxy_response(crate::edges::proxy_edge_runtime_get_for_run(&edge, "timing", run).await)
}

pub async fn runtime_timing(
    State(state): State<AppState>,
    target: RunTarget,
) -> Result<axum::response::Response, ApiError> {
    let reader = target.live(state.program.lock().as_ref())?.timing();
    Ok(ia2_http::json::timing(reader).await)
}

pub async fn runtime_retain(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<axum::response::Response, ApiError> {
    Ok(ia2_http::status::retain(
        &retain_control(&state, &project)?.status(),
    ))
}

pub async fn runtime_retain_checkpoint(
    State(state): State<AppState>,
    project: ProjectName,
) -> axum::response::Response {
    ia2_http::json::CHECKPOINT
        .respond(move || {
            retain_control(&state, &project)?
                .checkpoint()
                .ok_or_else(|| {
                    ApiError::Conflict(
                        "no durability-confirmed RETAIN checkpoint from this run".into(),
                    )
                })
        })
        .await
}

pub async fn runtime_retain_resolve(
    State(state): State<AppState>,
    project: ProjectName,
    headers: axum::http::HeaderMap,
    Json(request): Json<ia2_engine::retain::ResolveRequest>,
) -> Result<Json<ia2_engine::retain::ResolveResult>, ApiError> {
    let _gate = state.run_gate.lock().await;
    let control = retain_control(&state, &project)?;
    state.maybe_attribute_external(origin_of(&headers).as_deref(), "resolve RETAIN".into());
    ia2_engine::background::run(move || control.resolve(&request))
        .await?
        .map(Json)
        .map_err(ApiError::Conflict)
}

#[cfg(test)]
mod edge_proxy_tests {
    use super::*;
    use crate::edges::EdgeRuntimeError;

    /// The edge's governance 403 must survive the proxy hop with its
    /// status and body intact — a 500 here would misreport a policy
    /// denial as an infrastructure failure (and flip the CLI's exit
    /// code from 2 to 3).
    #[tokio::test]
    async fn edge_4xx_passes_through_with_status_and_body_verbatim() {
        let denied = edge_proxy_response(Err(EdgeRuntimeError::Status {
            code: 403,
            body: "write to 'x' rejected by project governance".into(),
        }))
        .expect("a status answer is a response, not an ApiError");
        assert_eq!(denied.status(), axum::http::StatusCode::FORBIDDEN);
        let bytes = axum::body::to_bytes(denied.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(bytes, "write to 'x' rejected by project governance");

        let conflict = edge_proxy_response(Err(EdgeRuntimeError::Status {
            code: 409,
            body: "no program running".into(),
        }))
        .unwrap();
        assert_eq!(conflict.status(), axum::http::StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn edge_success_is_served_as_json() {
        let ok = edge_proxy_response(Ok((200, r#"{"ok":true}"#.into()))).unwrap();
        assert_eq!(ok.status(), axum::http::StatusCode::OK);
    }

    #[test]
    fn transport_failures_stay_this_servers_own_500() {
        let err = edge_proxy_response(Err(EdgeRuntimeError::Transport(
            "ssh to pi failed: connection refused".into(),
        )))
        .expect_err("transport faults map to ApiError");
        assert!(matches!(err, ApiError::Internal(msg) if msg.contains("ssh to pi failed")));
    }
}
