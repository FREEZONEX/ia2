//! A tracing sink shared by the tail and live stream endpoints.
use crate::{wait_for_shutdown, AppState};
use axum::{
    extract::{Query, State},
    response::sse::{Event, KeepAlive, Sse},
    response::Response,
    routing::get,
    Router,
};
use futures_util::stream::Stream;
use parking_lot::Mutex;
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{collections::VecDeque, convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::broadcast;
use tokio_stream::{wrappers::BroadcastStream, StreamExt as _};
use tracing_subscriber::EnvFilter;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/logs", get(logs))
        .route("/logs/stream", get(logs_stream))
}

const MAX_RING_BYTES: usize = 4 * 1024 * 1024;

struct Ring {
    lines: VecDeque<Arc<str>>,
    bytes: usize,
}

#[derive(Clone)]
pub(super) struct LogCapture {
    buf: Arc<Mutex<Ring>>,
    tx: broadcast::Sender<Arc<str>>,
    dropped: Arc<AtomicU64>,
    cap: usize,
}

impl LogCapture {
    fn new(cap: usize) -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            buf: Arc::new(Mutex::new(Ring {
                lines: VecDeque::with_capacity(cap),
                bytes: 0,
            })),
            tx,
            dropped: Arc::new(AtomicU64::new(0)),
            cap,
        }
    }

    fn push_line(&self, line: Arc<str>) {
        let Some(mut ring) = self.buf.try_lock() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        while ring.lines.len() >= self.cap || ring.bytes + line.len() > MAX_RING_BYTES {
            let Some(oldest) = ring.lines.pop_front() else {
                break;
            };
            ring.bytes -= oldest.len();
        }
        ring.bytes += line.len();
        ring.lines.push_back(line.clone());
        drop(ring);
        let _ = self.tx.send(line);
    }

    /// Clone only references while holding the ring. Read the contents
    /// and encode the response on a separate HTTP worker.
    fn tail(&self, n: usize) -> Vec<Arc<str>> {
        let ring = self.buf.lock();
        let start = ring.lines.len().saturating_sub(n);
        ring.lines.range(start..).cloned().collect()
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
    type Writer = Self;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl std::io::Write for LogCapture {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        // The tracing formatter calls write_all once per complete event.
        if data.len() > ia2_http::console::MAX_EVENT_BYTES {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        } else {
            for line in String::from_utf8_lossy(data).lines().map(str::trim_end) {
                if !line.is_empty() {
                    self.push_line(line.into());
                }
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Keep console backpressure out of the scanner and the live log ring.
/// Offline resolution reserves stdout exclusively for its JSON receipt.
pub(super) fn init_logging(
    offline: bool,
) -> std::io::Result<(LogCapture, ia2_http::console::Drain)> {
    let (console, drain) = if offline {
        ia2_http::console::start(std::io::stderr())?
    } else {
        ia2_http::console::start(std::io::stdout())?
    };
    use tracing_subscriber::prelude::*;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "ia2_runtime=info,ia2_engine=info,iomap_modbus=info,iomap_ethercat=info,info",
        )
    });
    let capture = LogCapture::new(2000);
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(move || console.clone()))
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(capture.clone()),
        )
        .init();
    Ok((capture, drain))
}

#[derive(serde::Deserialize)]
struct LogQuery {
    /// How many recent lines to return (default 200).
    tail: Option<usize>,
}

#[derive(Serialize)]
struct LogsResponse {
    lines: Vec<Arc<str>>,
    dropped: u64,
}

/// One-shot: the most recent `tail` (default 200) captured log lines.
/// This is what `cs get edges/<n>/logs` pulls over the SSH tunnel — surfacing
/// EtherCAT discovery / bus-health / connect errors that previously
/// only existed in journald on the edge.
async fn logs(State(state): State<AppState>, Query(q): Query<LogQuery>) -> Response {
    ia2_http::json::LOGS
        .respond(move || {
            Ok::<_, Infallible>(LogsResponse {
                lines: state.logs.tail(q.tail.unwrap_or(200)),
                dropped: state.logs.dropped.load(Ordering::Relaxed),
            })
        })
        .await
}

/// SSE: live log lines as they're emitted. No backlog — pair with
/// GET /logs for history (same split as /events vs /status).
async fn logs_stream(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.logs.tx.subscribe();
    let stream = BroadcastStream::new(rx).map(|res| {
        use tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged;
        Ok(match res {
            Ok(line) => Event::default().data(line.as_ref()),
            Err(Lagged(n)) => Event::default().event("lag").data(n.to_string()),
        })
    });
    let stream =
        futures_util::StreamExt::take_until(stream, wait_for_shutdown(state.shutdown.subscribe()));
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

#[cfg(test)]
pub(super) fn assert_recovery_after_panic() {
    let capture = LogCapture::new(10);
    capture.push_line("before".into());
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _held = capture.buf.lock();
        panic!("a caller died holding the log buffer");
    }));
    assert!(caught.is_err());
    capture.push_line("after".into());
    assert_eq!(capture.tail(10), ["before", "after"].map(Arc::<str>::from));
}

#[cfg(test)]
mod tests {
    /// `tail` is what `GET /logs?tail=` asks for: any count, including none
    /// and more than exists, is a bound on the answer and nothing else.
    #[test]
    fn log_tail_is_a_bound_not_a_size() {
        use std::sync::Arc;
        let capture = super::LogCapture::new(3);
        for i in 0..5 {
            capture.push_line(format!("line {i}").into());
        }
        assert!(capture.tail(0).is_empty());
        assert_eq!(capture.tail(2), ["line 3", "line 4"].map(Arc::<str>::from));
        assert_eq!(
            capture.tail(usize::MAX),
            ["line 2", "line 3", "line 4"].map(Arc::<str>::from),
            "the ring keeps its cap; a huge request gets what there is"
        );
    }
}
