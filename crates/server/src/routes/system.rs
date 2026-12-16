//! Agent sessions, host health, the demonstration slave and the IDE event stream.

use super::{ProjectName, RunResponse};
use crate::error::ApiError;
use crate::events::AppEvent;
use crate::state::AppState;
use axum::extract::{Path as AxumPath, Query, State};
use axum::response::Response;
use axum::Json;
use futures_util::StreamExt;
use ia2_http::telemetry;
use serde::{Deserialize, Serialize};
use tokio_stream::wrappers::BroadcastStream;
use ts_rs::TS;

#[derive(Deserialize, Debug, Default)]
pub struct AgentHeartbeatRequest {
    /// Short label for *what* the agent is currently doing — usually
    /// the `cs` subcommand path (e.g. "pou create"). Optional so a
    /// minimal "I'm alive" beacon works too.
    #[serde(default)]
    pub command: Option<String>,
    /// Stable identifier for this CLI run. The CLI generates a UUID
    /// once at process start and reuses it for every subsequent
    /// command, letting the frontend tell apart a single agent doing
    /// many things from multiple concurrent agents.
    #[serde(default)]
    pub session: Option<String>,
}

/// Heartbeat from an external agent (typically `cs` CLI). Updates the
/// "agent active" state used by the IDE's takeover overlay. Returns
/// instantly; the actual SSE event broadcast happens inside
/// `record_agent_heartbeat` on the leading edge, and inside the
/// `agent_watchdog` task on the trailing edge.
///
/// Returns the canonical `{ok: true}` to keep the wire-shape
/// consistent with other agent-friendly endpoints.
pub async fn agent_heartbeat(
    State(state): State<AppState>,
    Json(req): Json<AgentHeartbeatRequest>,
) -> Json<RunResponse> {
    state.record_agent_heartbeat(req.command, req.session);
    Json(RunResponse { ok: true })
}

#[derive(Deserialize, Debug)]
pub struct StartAgentSessionRequest {
    /// Client-generated unique id. `end` must pass the same id back
    /// — a stale `cs agent leave` from an old terminal won't kick a
    /// fresh agent that's already taken over.
    pub id: String,
    /// Human-readable label rendered in the IDE banner.
    /// "rebuilding tank controller" / "running tests" / etc.
    pub label: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct AgentSessionResponse {
    pub ok: bool,
    /// Echo back the started session so the client knows the
    /// authoritative server-side state (in case the request was
    /// re-tried and an older session was replaced).
    pub session: crate::state::AgentSession,
}

/// Open an explicit agent takeover session. The IDE's overlay
/// banner stays on with the supplied label until the matching
/// `/api/agent/session/end` arrives — replaces the old "every
/// command blinks the overlay" pattern with explicit enter/leave.
///
/// Policy: a fresh `start` replaces any existing session (single
/// human, single agent at a time — strict-locking with 409 errors
/// would be more frustrating than useful here).
pub async fn start_agent_session(
    State(state): State<AppState>,
    Json(req): Json<StartAgentSessionRequest>,
) -> Json<AgentSessionResponse> {
    let session = state.start_agent_session(req.id, req.label);
    Json(AgentSessionResponse { ok: true, session })
}

#[derive(Deserialize, Debug, Default)]
pub struct EndAgentSessionRequest {
    /// Session id to end. Server only closes if this matches the
    /// currently-open session. Omit (or send `null`) to force-end
    /// whatever session is open — the IDE's "kick agent" button
    /// uses this empty-body form.
    #[serde(default)]
    pub id: Option<String>,
}

/// Close an agent takeover session. Idempotent. Returns `{ok}`
/// indicating whether a session was actually closed (false if the
/// id didn't match or no session was open). Same shape as `stop`
/// so the CLI can treat them uniformly.
pub async fn end_agent_session(
    State(state): State<AppState>,
    body: Option<Json<EndAgentSessionRequest>>,
) -> Json<RunResponse> {
    let id = body.and_then(|Json(b)| b.id);
    let ok = state.end_agent_session(id.as_deref());
    Json(RunResponse { ok })
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct DemoSlaveSnapshot {
    pub coils: Vec<bool>,
    pub discrete_inputs: Vec<bool>,
    pub holding_registers: Vec<u16>,
    pub input_registers: Vec<u16>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct HealthStatus {
    pub status: String,
    pub uptime_secs: u64,
    pub project_open: bool,
    pub program_running: bool,
    /// Where the bundled demo Modbus TCP slave is listening, or empty
    /// when disabled or unavailable.
    pub demo_modbus_addr: String,
    #[ts(type = "number")]
    pub console_dropped: u64,
}

pub async fn health(State(state): State<AppState>) -> Json<HealthStatus> {
    let elapsed = state.start_time.elapsed().as_secs();
    let project_open = !state.projects.lock().is_empty();
    let program_running = state.program.lock().is_some();
    Json(HealthStatus {
        status: "ok".into(),
        uptime_secs: elapsed,
        project_open,
        program_running,
        demo_modbus_addr: state.demo_modbus_addr(),
        console_dropped: ia2_http::console::dropped(),
    })
}

/// /api/health alias — same payload as /health. Exists so agents that
/// scope to /api/* don't have to special-case liveness.
pub async fn api_health(State(state): State<AppState>) -> Json<HealthStatus> {
    health(State(state)).await
}

/// First 32 entries of each address space in the in-process demo slave.
/// Useful for verifying that the scan loop wrote to / read from the bus.
pub async fn demo_slave(State(state): State<AppState>) -> Json<DemoSlaveSnapshot> {
    const N: usize = 32;
    let coils = state.demo_slave.coils().lock().unwrap()[..N].to_vec();
    let discrete_inputs = state.demo_slave.discrete_inputs().lock().unwrap()[..N].to_vec();
    let holding_registers = state.demo_slave.holding_registers().lock().unwrap()[..N].to_vec();
    let input_registers = state.demo_slave.input_registers().lock().unwrap()[..N].to_vec();
    Json(DemoSlaveSnapshot {
        coils,
        discrete_inputs,
        holding_registers,
        input_registers,
    })
}

pub async fn events(
    State(state): State<AppState>,
    coding: ia2_http::Coding,
    Query(options): Query<telemetry::Subscription>,
) -> Response {
    let mut cursor = telemetry::Cursor::new(options, coding);
    // Subscribe before reading the replay to avoid missing a concurrent
    // change in agent activity. Structural events have an independent queue.
    let events = state.event_tx.subscribe();
    let samples = state.snapshot_event_tx.subscribe();
    let initial = telemetry::event(&AppEvent::AgentActivity(state.current_agent_activity()));
    let structural = BroadcastStream::new(events)
        .filter_map(|event| async move { event.ok().map(|e| telemetry::event(&e)) });
    let epoch = state.run_epoch.clone();
    let snapshots = BroadcastStream::new(samples).filter_map(move |result| {
        let epoch = epoch.clone();
        let event = result
            .ok()
            .filter(|(run, _)| *run == epoch.load(std::sync::atomic::Ordering::SeqCst))
            .map(|(run, frame)| (run, cursor.event(frame)));
        async move {
            let (run, event) = event?;
            let data = event.await;
            (run == epoch.load(std::sync::atomic::Ordering::SeqCst)).then_some(data)
        }
    });
    let live = futures_util::stream::select(structural, snapshots);
    let stream = tokio_stream::iter([initial])
        .chain(live)
        .take_until(state.closing.cancelled_owned());
    telemetry::events(coding, stream)
}

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct DemoSlavePoke {
    /// For coil / discrete_input, value is interpreted as boolean
    /// (non-zero = TRUE); for holding_register / input_register it's
    /// truncated to u16.
    pub value: i32,
}

/// Write a single address in the in-process demo Modbus slave. Useful
/// for simulating input signals during agent-driven testing — e.g.,
/// flip a discrete_input to test a fault path without driving Modbus
/// from real hardware. `kind` matches `ModbusChannelKind`.
pub async fn poke_demo_slave(
    State(state): State<AppState>,
    // The demo slave is a process-wide singleton — there's only one,
    // regardless of which project is open. We still accept the header
    // for transport symmetry but don't use it for routing.
    _project: ProjectName,
    AxumPath((kind, addr)): AxumPath<(String, u16)>,
    Json(req): Json<DemoSlavePoke>,
) -> Result<Json<RunResponse>, ApiError> {
    let addr = addr as usize;
    // Bind each Arc<Mutex<...>> to a named local so the temporary lives
    // through the .lock() borrow — otherwise the returned Arc is dropped
    // at the end of the same statement.
    match kind.as_str() {
        "coil" => {
            let arc = state.demo_slave.coils();
            let mut guard = arc.lock().unwrap();
            *guard
                .get_mut(addr)
                .ok_or_else(|| ApiError::BadRequest("address out of range".into()))? =
                req.value != 0;
        }
        "discrete_input" => {
            let arc = state.demo_slave.discrete_inputs();
            let mut guard = arc.lock().unwrap();
            *guard
                .get_mut(addr)
                .ok_or_else(|| ApiError::BadRequest("address out of range".into()))? =
                req.value != 0;
        }
        "holding_register" => {
            let arc = state.demo_slave.holding_registers();
            let mut guard = arc.lock().unwrap();
            *guard
                .get_mut(addr)
                .ok_or_else(|| ApiError::BadRequest("address out of range".into()))? =
                req.value as u16;
        }
        "input_register" => {
            let arc = state.demo_slave.input_registers();
            let mut guard = arc.lock().unwrap();
            *guard
                .get_mut(addr)
                .ok_or_else(|| ApiError::BadRequest("address out of range".into()))? =
                req.value as u16;
        }
        other => {
            return Err(ApiError::BadRequest(format!(
                "unknown kind '{other}' — use coil / discrete_input / holding_register / input_register"
            )));
        }
    }
    Ok(Json(RunResponse { ok: true }))
}
