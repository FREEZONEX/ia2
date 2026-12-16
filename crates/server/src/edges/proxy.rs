//! Bounded HTTP exchanges through the edge's configured SSH endpoint.
//! Keep the received JSON intact, including decimal lexemes and whitespace.

use super::ssh::{capture, first_line, query_service, sh_squote, EDGE_UNIT};
use axum::body::Bytes;
use project::Edge;
use tokio::sync::Semaphore;

static READS: Semaphore = Semaphore::const_new(8);
static COMMANDS: Semaphore = Semaphore::const_new(8);
const MAX_READ: usize = 32 * 1024 * 1024;
const MAX_COMMAND: usize = 1024 * 1024;
const TRAILER: usize = 4; // LF and a 3-digit HTTP status

/// Result of one `ssh host curl …` attempt, split so callers can tell
/// "the box is unreachable" (ssh) apart from "nothing is listening on that
/// port" (curl) — the two need very different remedies.
enum CurlOutcome {
    Body(Vec<u8>),
    /// curl ran but couldn't connect (e.g. exit 7) — runtime not on that port.
    NotListening,
    SshFailed(String),
}

async fn run_ssh_curl(
    edge: &Edge,
    remote_cmd: &str,
    stdin_body: Option<&[u8]>,
    limit: usize,
) -> CurlOutcome {
    let out = match capture(edge, remote_cmd, stdin_body, limit + TRAILER).await {
        Ok(out) => out,
        Err(e) => return CurlOutcome::SshFailed(e.to_string()),
    };
    if out.status.success() {
        return CurlOutcome::Body(out.stdout);
    }
    let code = out.status.code();
    let stderr_first = first_line(&String::from_utf8_lossy(&out.stderr)).to_string();
    // curl exit 7 = Failed to connect() to host or proxy → nothing listening on that port.
    // Any other non-zero exit (ssh 255, curl 28 timeout, 127 curl missing, etc.) is reported
    // explicitly rather than mislabelled as "not listening".
    if code == Some(7) {
        CurlOutcome::NotListening
    } else if code == Some(255) {
        CurlOutcome::SshFailed(stderr_first)
    } else if !stderr_first.is_empty() {
        CurlOutcome::SshFailed(format!(
            "remote command exited {} ({stderr_first})",
            code.unwrap_or(-1)
        ))
    } else if code == Some(28) {
        CurlOutcome::SshFailed("remote curl timed out waiting for edge runtime".into())
    } else if code == Some(127) {
        CurlOutcome::SshFailed("remote `curl` binary not found on edge host".into())
    } else {
        CurlOutcome::SshFailed(format!(
            "remote curl exited with code {}",
            code.unwrap_or(-1)
        ))
    }
}

/// Reach the edge runtime over ssh+curl without hanging on one fixed port.
/// Strategy: try the configured port first (the fast common case); if
/// nothing answers there, consult systemd — is the service even running,
/// and what port did it actually bind? Returns the body or a layered,
/// actionable error. `make_cmd(port)` builds the remote curl command.
async fn edge_runtime_curl(
    edge: &Edge,
    make_cmd: impl Fn(u16) -> String,
    stdin_body: Option<&[u8]>,
    limit: usize,
) -> Result<Vec<u8>, String> {
    match run_ssh_curl(edge, &make_cmd(edge.runtime_port), stdin_body, limit).await {
        CurlOutcome::Body(b) => return Ok(b),
        CurlOutcome::SshFailed(e) => return Err(format!("ssh to {} failed: {e}", edge.host)),
        CurlOutcome::NotListening => {} // fall through to the source of truth
    }

    let svc = query_service(edge).await.map_err(|e| {
        format!("runtime port did not answer and the service state is unknown: {e}")
    })?;
    if !svc.is_active() {
        let state = if svc.active_state.is_empty() {
            "not installed".to_string()
        } else {
            svc.active_state.clone()
        };
        return Err(format!(
            "runtime not reachable on {host}: systemd unit '{EDGE_UNIT}' is {state} \
             — start it with `sudo systemctl start {EDGE_UNIT}`",
            host = edge.host,
        ));
    }
    match svc.bind_port {
        // Active, but on a different port than configured — recover via the real one.
        Some(p) if p != edge.runtime_port => {
            match run_ssh_curl(edge, &make_cmd(p), stdin_body,limit).await {
                CurlOutcome::Body(b) => Ok(b),
                CurlOutcome::SshFailed(e) => Err(format!("ssh to {} failed: {e}", edge.host)),
                CurlOutcome::NotListening => Err(format!(
                    "'{EDGE_UNIT}' is active on {host} bound to :{p}, but the edge config has \
                     runtime_port={cfg} and neither answers — reconcile runtime_port with the unit",
                    host = edge.host,
                    cfg = edge.runtime_port,
                )),
            }
        }
        _ => Err(format!(
            "'{EDGE_UNIT}' is active on {host} but not answering on :{} — health endpoint may be down",
            edge.runtime_port,
            host = edge.host,
        )),
    }
}

/// Error from proxying an online-debug op to the edge runtime.
/// `Status` carries the edge's own non-2xx answer so the route can
/// replay status + body VERBATIM (ADR-0002 truthfulness: a governance
/// 403 on the edge must still be a 403 after the ssh hop — collapsing
/// it into a 500 would misreport a policy denial as an infrastructure
/// failure). `Transport` is everything that prevented an HTTP
/// conversation with the edge (ssh, curl, an unparseable response).
#[derive(Debug, PartialEq)]
pub enum EdgeRuntimeError {
    Status { code: u16, body: Bytes },
    Transport(String),
    Busy,
}

impl EdgeRuntimeError {
    pub(super) fn detail(self) -> String {
        match self {
            Self::Status { code, body } => format!(
                "edge runtime HTTP {code}: {}",
                first_line(&String::from_utf8_lossy(&body))
            ),
            Self::Transport(error) => error,
            Self::Busy => "Too many edge requests in flight".into(),
        }
    }
}

pub type ProxyReply = Result<(u16, Bytes), EdgeRuntimeError>;

/// Commands have their own capacity. Slow readers cannot occupy it.
async fn exchange(edge: &Edge, path: &str, flags: &str, payload: Option<&[u8]>) -> ProxyReply {
    let (slots, limit, timeout) = if payload.is_some() {
        (&COMMANDS, MAX_COMMAND, 4)
    } else {
        (&READS, MAX_READ, 7)
    };
    let permit = slots.try_acquire().map_err(|_| EdgeRuntimeError::Busy)?;
    let data = edge_runtime_curl(edge, |port| {
        let url = sh_squote(&format!("http://127.0.0.1:{port}/{path}"));
        format!("curl -q --noproxy '*' --silent --max-time {timeout} -w '\\n%{{http_code}}' {flags}{url}")
    }, payload, limit).await.map_err(EdgeRuntimeError::Transport)?;
    let raw = ia2_http::json::leased(data, permit);
    ia2_engine::background::run(move || parse_edge_runtime_response(raw))
        .await
        .map_err(|e| EdgeRuntimeError::Transport(e.to_string()))?
}

pub async fn proxy_edge_runtime_get(edge: &Edge, path: &str) -> ProxyReply {
    proxy_edge_runtime_get_for_run(edge, path, None).await
}

pub async fn proxy_edge_runtime_get_for_run(
    edge: &Edge,
    path: &str,
    run_id: Option<&str>,
) -> ProxyReply {
    exchange(edge, path, &run_header_arg(run_id), None).await
}

fn run_header_arg(run_id: Option<&str>) -> String {
    run_id
        .map(|id| {
            format!(
                "-H {} ",
                sh_squote(&format!("{}: {id}", ia2_http::RUN_HEADER))
            )
        })
        .unwrap_or_default()
}

/// POST a JSON body to an edge runtime control endpoint over ssh+curl
/// (`pause` / `resume` / `step` / `write` / `force` / `unforce`). The
/// caller must whitelist `path` — it's interpolated into the remote
/// command. The payload travels over stdin, outside the command. The
/// remote curl appends the HTTP status on a trailing line (`-w`) so
/// the edge's own 4xx/5xx answers come back typed instead of being
/// collapsed into a transport error.
pub async fn proxy_edge_runtime_op(
    edge: &Edge,
    path: &str,
    body: &serde_json::Value,
    origin: Option<&str>,
    run_id: Option<&str>,
) -> ProxyReply {
    let payload = body.to_string().into_bytes();
    let origin_header = origin_header_arg(origin);
    let run_header = run_header_arg(run_id);
    let flags = format!(
        "-X POST -H 'Content-Type: application/json' {origin_header}{run_header}--data-binary @- "
    );
    exchange(edge, path, &flags, Some(&payload)).await
}

/// Build the `-H 'x-ia2-origin: …'` fragment for the remote curl. The
/// header value is interpolated into a remote shell command, so it
/// must be shell-safe — but a non-empty label is SANITIZED (via the
/// shared `state::sanitize_origin`: `[A-Za-z0-9._-]`, 64-char cap),
/// never silently dropped. Dropping it would make the server-side
/// overlay (which saw the declared origin) and the edge's audit ring
/// (which would record "anonymous") disagree about the same write.
pub(super) fn origin_header_arg(origin: Option<&str>) -> String {
    origin
        .and_then(crate::state::sanitize_origin)
        .map(|o| format!("-H 'x-ia2-origin: {o}' "))
        .unwrap_or_default()
}

/// Curl emits exactly one extra newline and three ASCII digits. Validate
/// the frame before splitting. A diagnostic body may itself end in LF.
pub(super) fn parse_edge_runtime_response(raw: impl Into<Bytes>) -> ProxyReply {
    let bytes = raw.into();
    let resp = std::str::from_utf8(&bytes).map_err(|e| {
        EdgeRuntimeError::Transport(format!("edge runtime response is not UTF-8: {e}"))
    })?;
    let Some((body, code)) = resp.rsplit_once('\n').and_then(|(body, code)| {
        if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let status = code.parse::<u16>().ok()?;
        (200..=599).contains(&status).then_some((body, status))
    }) else {
        return Err(EdgeRuntimeError::Transport(format!(
            "edge runtime answered without a valid status marker: {}",
            first_line(resp)
        )));
    };
    let data = bytes.slice(..body.len());
    if !(200..300).contains(&code) {
        return Err(EdgeRuntimeError::Status { code, body: data });
    }
    serde_json::from_str::<&serde_json::value::RawValue>(body).map_err(|e| {
        EdgeRuntimeError::Transport(format!(
            "unexpected edge runtime body: {} ({e})",
            first_line(body)
        ))
    })?;
    Ok((code, data))
}
