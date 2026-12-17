//! Bound expensive read responses across both HTTP hosts. A stalled
//! download must not hold a project lock or fill the blocking pool.
use axum::{
    body::Bytes,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use tokio::sync::{RwLock, Semaphore, SemaphorePermit};

pub static LOGS: Reads = Reads::new("log", 4);
pub static HISTORY: Reads = Reads::new("history", 4);
pub static CHECKPOINT: Reads = Reads::new("RETAIN checkpoint", 2);
static TIMING: Reads = Reads::new("timing", 4);

/// Both hosts copy and sort timing samples on a bounded background worker.
pub async fn timing(reader: ia2_engine::TimingReader) -> Response {
    TIMING
        .respond(move || {
            reader.report().ok_or((
                StatusCode::SERVICE_UNAVAILABLE,
                "Timing window changed during the read. Retry the query.",
            ))
        })
        .await
}

pub struct Reads {
    name: &'static str,
    available: Semaphore,
}

struct Buffer {
    data: Vec<u8>,
    _permit: SemaphorePermit<'static>,
}

impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

/// Retain the admission slot until the HTTP transport drops its last
/// reference, even when the route has already returned.
pub fn leased(data: Vec<u8>, permit: SemaphorePermit<'static>) -> Bytes {
    Bytes::from_owner(Buffer {
        data,
        _permit: permit,
    })
}

impl Reads {
    const fn new(name: &'static str, capacity: usize) -> Self {
        Self {
            name,
            available: Semaphore::const_new(capacity),
        }
    }

    /// Read and encode off the async worker. Any guards local to the
    /// reader expire before encoding. The transport retains the permit
    /// with the bytes, including after cancellation of the request task.
    pub async fn respond<T, E>(
        &'static self,
        read: impl FnOnce() -> Result<T, E> + Send + 'static,
    ) -> Response
    where
        T: serde::Serialize,
        E: IntoResponse,
    {
        let Ok(permit) = self.available.try_acquire() else {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "Too many {} responses in flight. Retry after a read finishes",
                    self.name
                ),
            )
                .into_response();
        };
        encode(permit, None, move || {
            read().map(|body| (HeaderMap::new(), body))
        })
        .await
    }
}

/// Bound both active filesystem/serialization workers and large documents
/// in transit. Normal bursts of parallel opens may queue for a permit.
pub async fn document<T: serde::Serialize, E: IntoResponse>(
    gate: Option<Arc<RwLock<()>>>,
    read: impl FnOnce() -> Result<(HeaderMap, T), E> + Send + 'static,
) -> Response {
    static RESPONSES: Semaphore = Semaphore::const_new(16);
    static WORKERS: Semaphore = Semaphore::const_new(4);
    // No task queues for network capacity while holding a project read
    // lock, or occupies all encoders waiting on one busy project. Join the
    // fair queue for whichever resource is unavailable on each pass.
    let permits = async {
        loop {
            let response = RESPONSES.acquire().await.expect("static semaphore");
            let worker = WORKERS.acquire().await.expect("static semaphore");
            // The edge has no concurrent editor for the deployed copy.
            let Some(gate) = &gate else {
                return (response, worker, None);
            };
            if let Ok(reader) = gate.clone().try_read_owned() {
                return (response, worker, Some(reader));
            }
            drop((response, worker));
            let reader = gate.clone().read_owned().await;
            if let (Ok(response), Ok(worker)) = (RESPONSES.try_acquire(), WORKERS.try_acquire()) {
                return (response, worker, Some(reader));
            }
        }
    };
    let Ok((response, worker, reader)) =
        tokio::time::timeout(std::time::Duration::from_secs(3), permits).await
    else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            "Too many document reads in flight",
        )
            .into_response();
    };
    encode(response, Some(worker), move || {
        let _reader = reader;
        read()
    })
    .await
}

async fn encode<T: serde::Serialize, E: IntoResponse>(
    permit: SemaphorePermit<'static>,
    worker: Option<SemaphorePermit<'static>>,
    read: impl FnOnce() -> Result<(HeaderMap, T), E> + Send + 'static,
) -> Response {
    ia2_engine::background::run(move || {
        let _worker = worker;
        let (headers, value) = match read() {
            Ok(value) => value,
            Err(error) => return error.into_response(),
        };
        match serde_json::to_vec(&value) {
            Ok(data) => {
                let bytes = leased(data, permit);
                // Winsock can accept one write larger than SO_SNDBUF.
                // Present bounded frames to the transport so a stalled
                // reader retains its slot. Slices share the original lease.
                const FRAME: usize = 64 * 1024;
                if cfg!(windows) && bytes.len() > FRAME {
                    let chunks = (0..bytes.len())
                        .step_by(FRAME)
                        .map(|i| bytes.slice(i..(i + FRAME).min(bytes.len())))
                        .collect();
                    return (headers, crate::gzip::json_parts(chunks)).into_response();
                }
                (headers, [(header::CONTENT_TYPE, "application/json")], bytes).into_response()
            }
            Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
        }
    })
    .await
    .unwrap_or_else(|error| (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response())
}
