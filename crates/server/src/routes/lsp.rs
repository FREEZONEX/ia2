//! WebSocket bridge to a per-connection IA2 LSP child process.

use super::{access, ApiError, ProjectName};
use crate::{
    events::{AppEvent, MutationDetail},
    state::AppState,
};
use project::{DocumentVersion, PouLanguage, ProjectStore};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use axum::{
    extract::{
        ws::{close_code, CloseFrame, Message, WebSocket, WebSocketUpgrade},
        Query, State,
    },
    response::IntoResponse,
};
use futures_util::{SinkExt, StreamExt as FuturesStreamExt};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{broadcast, Semaphore};

/// Maximum concurrent `lsp-launcher` child processes so a reconnect loop or
/// misbehaving browser cannot exhaust process/memory resources on the PLC host.
const MAX_CONCURRENT_LSP_SESSIONS: usize = 16;

fn lsp_slots() -> &'static Arc<Semaphore> {
    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SLOTS.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_LSP_SESSIONS)))
}

/// A project change is a normal IDE refresh, independent of service
/// restarts. WebKit maps 1012 to an empty Close, so use an application code.
const SOURCES_CHANGED: u16 = 4001;

/// Ceiling on one LSP message body from the child. Semantic tokens for a
/// large POU are measured in kilobytes; 16 MiB is far above anything real and
/// far below "allocate whatever the stream claims".
const MAX_LSP_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Ceiling on one header line. `read_line` grows its buffer until a newline
/// arrives, so a child emitting none would grow it without limit.
const MAX_LSP_HEADER_BYTES: usize = 8 * 1024;

#[derive(serde::Deserialize)]
pub struct Selection {
    project: Option<String>,
}

pub async fn lsp(
    State(state): State<AppState>,
    header: ProjectName,
    Query(query): Query<Selection>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    if let (Some(a), Some(b)) = (header.as_deref(), query.project.as_deref()) {
        if a != b {
            return Err(ApiError::BadRequest(
                "conflicting LSP project selectors".into(),
            ));
        }
    }
    // A library editor without a selector is deliberately isolated. Never
    // inject the most recently activated project's sources into that socket.
    let project = query.project.or(header.0);
    Ok(ws
        .max_message_size(MAX_LSP_BODY_BYTES)
        .max_frame_size(MAX_LSP_BODY_BYTES)
        .on_upgrade(move |socket| handle_lsp_ws(socket, state, project)))
}

struct ProjectInput {
    manifest: Vec<u8>,
    sources: Vec<String>,
}

fn project_input(store: &ProjectStore) -> Result<ProjectInput, ApiError> {
    // Match pouDocumentUri in the IDE, including encodeURIComponent's
    // punctuation. This path is relative to the project, never the OS.
    const ESCAPE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'/')
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'!')
        .remove(b'~')
        .remove(b'*')
        .remove(b'\'')
        .remove(b'(')
        .remove(b')');
    let mut entries = Vec::new();
    let mut sources = Vec::new();
    for pou in store.read_pous()? {
        if pou.language != PouLanguage::St {
            continue;
        }
        let path = percent_encoding::utf8_percent_encode(&pou.path, ESCAPE);
        let uri = format!("file:///{path}.st");
        if uri.len() > 8192 {
            return Err(ApiError::PayloadTooLarge("LSP URI too long".into()));
        }
        let etag = DocumentVersion::content_etag(pou.source.as_bytes());
        entries.push((uri, etag));
        sources.push(pou.source);
    }
    let manifest = serde_json::to_vec(&entries).map_err(|e| ApiError::Internal(e.to_string()))?;
    if manifest.len() > MAX_LSP_BODY_BYTES {
        return Err(ApiError::PayloadTooLarge(
            "LSP source manifest too large".into(),
        ));
    }
    Ok(ProjectInput { manifest, sources })
}

async fn invalidated(project: Option<String>, mut events: broadcast::Receiver<AppEvent>) {
    let Some(name) = project else {
        return std::future::pending().await;
    };
    while let Ok(event) = events.recv().await {
        if let AppEvent::Mutation(change) = event {
            if change.project == name
                && matches!(
                    change.detail,
                    MutationDetail::PouUpdated { .. }
                        | MutationDetail::PouCreated { .. }
                        | MutationDetail::PouDeleted { .. }
                        | MutationDetail::LibraryImported { .. }
                        | MutationDetail::LibraryRemoved { .. }
                        | MutationDetail::ProjectOpened { .. }
                        | MutationDetail::ProjectClosed
                        | MutationDetail::ProjectCreated { .. }
                )
            {
                break;
            }
        }
    }
    // Also restart after broadcast lag. A missed save could change bindings.
}

async fn write_frame(
    out: &mut (impl tokio::io::AsyncWrite + Unpin),
    bytes: &[u8],
) -> std::io::Result<()> {
    let header = format!("Content-Length: {}\r\n\r\n", bytes.len());
    out.write_all(header.as_bytes()).await?;
    out.write_all(bytes).await
}

fn lsp_launcher_path() -> PathBuf {
    if let Ok(p) = std::env::var("LSP_LAUNCHER") {
        return PathBuf::from(p);
    }
    let mut path = std::env::current_exe().expect("current_exe");
    path.pop();
    #[cfg(windows)]
    {
        let packaged = path.join("bin/lsp-launcher.exe");
        if packaged.is_file() {
            return packaged;
        }
    }
    path.join(format!("lsp-launcher{}", std::env::consts::EXE_SUFFIX))
}

async fn handle_lsp_ws(mut socket: WebSocket, state: AppState, project: Option<String>) {
    let Ok(_permit) = lsp_slots().clone().try_acquire_owned() else {
        tracing::warn!(
            limit = MAX_CONCURRENT_LSP_SESSIONS,
            "refusing LSP websocket: concurrent session ceiling reached"
        );
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code: 1013, // try again later
                reason: "too many concurrent LSP sessions".into(),
            })))
            .await;
        return;
    };
    // Subscribe before reading, closing the change-between-read-and-watch
    // gap. Neither the project guard nor AppState lives in the child.
    let events = state.event_tx.subscribe();
    let closing = state.closing.clone();
    let snapshot = if let Some(name) = &project {
        let selector = ProjectName(Some(name.clone()));
        match access::inspect(state, selector, project_input).await {
            Ok(input) => Some(input),
            Err(e) => {
                tracing::warn!(?e, "cannot read selected LSP project");
                let _ = socket
                    .send(Message::Close(Some(CloseFrame {
                        code: close_code::POLICY,
                        reason: "selected project sources unavailable".into(),
                    })))
                    .await;
                return;
            }
        }
    } else {
        drop(state);
        None
    };
    let cmd = lsp_launcher_path();
    let mut command = Command::new(&cmd);
    if snapshot.is_some() {
        command.arg("--project-input");
    }
    let mut child = match command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(path = %cmd.display(), %e, "failed to spawn lsp-launcher");
            // Close with a reason instead of dropping the socket cold:
            // the browser's devtools then show WHY the LSP died (a
            // missing sidecar binary — i.e. an incomplete install)
            // rather than a bare disconnect. The editor keeps working
            // either way; diagnostics come from /api/check.
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 1011, // internal error
                    // Close reasons allow only 123 UTF-8 bytes; the full path
                    // is already in the server log and may be arbitrarily long.
                    reason: "lsp-launcher not available — reinstall (the binary ships alongside ia2-server)"
                        .into(),
                })))
                .await;
            return;
        }
    };
    tracing::info!(path = %cmd.display(), "lsp-launcher spawned for ws client");

    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let (mut ws_tx, mut ws_rx) = FuturesStreamExt::split(socket);

    let to_child = async {
        // Only the bridge writes the prelude. Even an empty snapshot must
        // precede any initialize packet supplied by the client.
        if let Some(input) = snapshot {
            write_frame(&mut stdin, &input.manifest).await?;
            for text in input.sources {
                write_frame(&mut stdin, text.as_bytes()).await?;
            }
        }
        while let Some(Ok(msg)) = FuturesStreamExt::next(&mut ws_rx).await {
            match msg {
                Message::Text(t) => write_frame(&mut stdin, t.as_bytes()).await?,
                Message::Close(_) => return std::io::Result::Ok(true),
                _ => continue,
            }
            stdin.flush().await?;
        }
        Ok(false)
    };

    // child stdout → WS: strip LSP Content-Length framing.
    let from_child = async {
        let mut reader = BufReader::new(stdout);
        loop {
            match read_lsp_frame(&mut reader).await {
                Ok(Some(text)) => {
                    if ws_tx.send(Message::Text(text.into())).await.is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(why) => {
                    tracing::error!(%why, "lsp stdout stopped being LSP framing; closing the bridge");
                    return;
                }
            }
        }
    };

    let end = tokio::select! {
        biased;
        _ = closing.cancelled() => Some((close_code::AWAY, "server shutting down")),
        _ = invalidated(project, events) => Some((SOURCES_CHANGED, "project sources changed")),
        peer = to_child => if matches!(peer, Ok(true)) { None } else { Some((close_code::ERROR, "LSP input ended")) },
        _ = from_child => Some((close_code::NORMAL, "language service exited")),
    };
    let _ = child.kill().await;
    // tungstenite queues the peer's Close reply. Flushing it before
    // dropping the split socket prevents an abnormal EOF in the editor.
    let finish = async {
        if let Some((code, reason)) = end {
            let close = Message::Close(Some(CloseFrame {
                code,
                reason: reason.into(),
            }));
            if ws_tx.send(close).await.is_ok() {
                while let Some(Ok(message)) = FuturesStreamExt::next(&mut ws_rx).await {
                    if matches!(message, Message::Close(_)) {
                        break;
                    }
                }
            }
        }
        let _ = ws_tx.flush().await;
    };
    let _ = tokio::time::timeout(std::time::Duration::from_secs(1), finish).await;
}

/// Read one LSP frame from a child's stdout: headers, then exactly
/// `Content-Length` bytes of body.
///
/// `Ok(None)` is a clean EOF. `Err` means the stream stopped being LSP
/// framing and re-syncing it would be guesswork — the caller closes the
/// bridge rather than guess.
///
/// Both reads are bounded. The child is our own lsp-launcher, so this is not
/// a security boundary — it is blast-radius control. A desynced or buggy
/// child announcing a wild `Content-Length` would make `vec![0u8; len]`
/// allocate it verbatim, and THIS process is also the one holding a running
/// PLC program: an OOM abort here stops the plant, not just the editor's
/// autocomplete.
///
/// A header block with no `Content-Length`, and a body that is not UTF-8,
/// are both skipped rather than fatal — that is the pre-existing behaviour
/// and it costs one message, not the session.
async fn read_lsp_frame<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<String>, String> {
    loop {
        let mut content_length: Option<usize> = None;
        loop {
            let mut line = Vec::new();
            let n = match reader
                .take(MAX_LSP_HEADER_BYTES as u64)
                .read_until(b'\n', &mut line)
                .await
            {
                Ok(0) => return Ok(None),
                Ok(n) => n,
                Err(e) => return Err(format!("read: {e}")),
            };
            if n == MAX_LSP_HEADER_BYTES && !line.ends_with(b"\n") {
                return Err(format!("header line exceeded {MAX_LSP_HEADER_BYTES} bytes"));
            }
            let Ok(line) = String::from_utf8(line) else {
                return Err("header line was not UTF-8".into());
            };
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some(v) = trimmed.strip_prefix("Content-Length:") {
                content_length = v.trim().parse().ok();
            }
        }
        let Some(len) = content_length else {
            continue;
        };
        if len > MAX_LSP_BODY_BYTES {
            return Err(format!(
                "Content-Length {len} exceeds the {MAX_LSP_BODY_BYTES}-byte ceiling"
            ));
        }
        let mut body = vec![0u8; len];
        if let Err(e) = reader.read_exact(&mut body).await {
            return Err(format!("body read: {e}"));
        }
        match String::from_utf8(body) {
            Ok(text) => return Ok(Some(text)),
            Err(_) => continue,
        }
    }
}

#[cfg(test)]
mod lsp_frame_tests {
    use super::{read_lsp_frame, MAX_LSP_BODY_BYTES, MAX_LSP_HEADER_BYTES};
    use tokio::io::BufReader;

    async fn frames(input: &[u8]) -> Result<Vec<String>, String> {
        let mut r = BufReader::new(std::io::Cursor::new(input.to_vec()));
        let mut out = Vec::new();
        loop {
            match read_lsp_frame(&mut r).await? {
                Some(t) => out.push(t),
                None => return Ok(out),
            }
        }
    }

    #[tokio::test]
    async fn back_to_back_frames_are_split_on_content_length() {
        let got = frames(b"Content-Length: 2\r\n\r\n{}Content-Length: 5\r\n\r\n[1,2]")
            .await
            .expect("well-framed");
        assert_eq!(got, vec!["{}".to_string(), "[1,2]".to_string()]);
    }

    #[tokio::test]
    async fn a_clean_eof_ends_the_stream() {
        assert_eq!(frames(b"").await.unwrap(), Vec::<String>::new());
    }

    /// The lever this guard exists for: `vec![0u8; len]` would have
    /// allocated whatever the stream claimed, in the process that also holds
    /// the running PLC program.
    #[tokio::test]
    async fn an_implausible_content_length_is_refused_not_allocated() {
        let input = format!("Content-Length: {}\r\n\r\n", u32::MAX);
        let err = frames(input.as_bytes()).await.expect_err("must refuse");
        assert!(err.contains("exceeds the"), "{err}");
        assert!(err.contains(&MAX_LSP_BODY_BYTES.to_string()), "{err}");
    }

    /// A child that emits no newline would grow `read_line`'s buffer without
    /// limit — same allocation lever, different door.
    #[tokio::test]
    async fn a_header_line_without_a_newline_is_bounded() {
        let input = vec![b'x'; MAX_LSP_HEADER_BYTES + 10];
        let err = frames(&input).await.expect_err("must refuse");
        assert!(err.contains("header line exceeded"), "{err}");
    }

    /// Pre-existing tolerances kept: a header block with no Content-Length
    /// costs one message, not the session.
    #[tokio::test]
    async fn a_header_block_without_content_length_is_skipped() {
        let got = frames(b"X-Note: hi\r\n\r\nContent-Length: 2\r\n\r\n{}")
            .await
            .expect("skips, then reads");
        assert_eq!(got, vec!["{}".to_string()]);
    }

    #[tokio::test]
    async fn a_body_that_is_not_utf8_costs_one_message_not_the_session() {
        let mut input = b"Content-Length: 2\r\n\r\n".to_vec();
        input.extend_from_slice(&[0xff, 0xfe]);
        input.extend_from_slice(b"Content-Length: 2\r\n\r\n{}");
        let got = frames(&input).await.expect("skips the bad body");
        assert_eq!(got, vec!["{}".to_string()]);
    }

    #[tokio::test]
    async fn a_truncated_body_is_an_error() {
        let err = frames(b"Content-Length: 5\r\n\r\n{}")
            .await
            .expect_err("EOF before the declared body length");
        assert!(err.starts_with("body read:"), "{err}");
    }

    #[tokio::test]
    async fn a_non_utf8_header_is_an_error() {
        let err = frames(b"X-Note: \xff\r\n\r\n")
            .await
            .expect_err("invalid header encoding");
        assert_eq!(err, "header line was not UTF-8");
    }

    #[tokio::test]
    async fn an_unparseable_content_length_is_skipped() {
        for length in ["invalid", "-1", "184467440737095516160"] {
            let input = format!("Content-Length: {length}\r\n\r\nContent-Length: 2\r\n\r\n{{}}");
            assert_eq!(frames(input.as_bytes()).await.unwrap(), vec!["{}"]);
        }
    }

    #[tokio::test]
    async fn eof_before_the_header_block_ends_preserves_the_existing_tolerance() {
        for input in [b"Content-Length: 2".as_slice(), b"Content-Length: 2\r\n"] {
            assert_eq!(frames(input).await.unwrap(), Vec::<String>::new());
        }
    }

    #[tokio::test]
    async fn utf8_byte_lengths_survive_short_reads() {
        use tokio::io::AsyncWriteExt;

        let body = r#"{"text":"中文🙂"}"#;
        let input = format!("Content-Length: {}\r\n\r\n{body}", body.len());
        // One byte of capacity forces fragmented reads, including inside
        // multibyte characters, without timing-dependent sleeps.
        let (mut writer, reader) = tokio::io::duplex(1);
        let write = tokio::spawn(async move {
            writer.write_all(input.as_bytes()).await.unwrap();
        });
        let mut reader = BufReader::new(reader);
        assert_eq!(
            read_lsp_frame(&mut reader).await.unwrap().as_deref(),
            Some(body)
        );
        assert_eq!(read_lsp_frame(&mut reader).await.unwrap(), None);
        write.await.unwrap();
    }
}
