//! Status fields are current for this request. Large immutable RETAIN
//! lists and the last snapshot already have a wire image shared by readers.
use super::{
    buffer::Buffer,
    gzip::{self, Packet},
    Coding,
};
use axum::{
    body::Bytes,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};
use ia2_engine::{retain::RetainStatus, ForceSnapshot};
use serde::Serialize;
use std::{
    io::{self, Write},
    sync::Arc,
};
use tokio::sync::Semaphore;

// Independent of snapshots. Slow debug readers must not exhaust the
// telemetry pool. The small operator view bypasses both pools.
static MEMORY: Semaphore = Semaphore::const_new(128 * 1024 * 1024);

struct Fragment {
    raw: Arc<serde_json::value::RawValue>,
    // Force versions can change on every request. Bound the old images
    // slow clients can pin independently of the number of current runs.
    _lease: Option<tokio::sync::SemaphorePermit<'static>>,
}

impl AsRef<[u8]> for Fragment {
    fn as_ref(&self) -> &[u8] {
        self.raw.get().as_bytes()
    }
}

struct Output<'a> {
    retain: Option<&'a RetainStatus>,
    forces: Option<&'a ForceSnapshot>,
    pending: Buffer,
    chunks: Vec<Bytes>,
}

impl Write for Output<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.write_all(data)?;
        Ok(data.len())
    }

    #[inline]
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        // The JSON formatter normally emits a RawValue in one write.
        // Splits and copies simply follow the ordinary bounded path.
        if data.len() >= 8192 {
            let shared = if let Some(raw) = self.retain.and_then(|r| r.shared_json(data)) {
                Some(Fragment { raw, _lease: None })
            } else if let Some(raw) = self.forces.and_then(|f| f.shared_json(data)) {
                let len = u32::try_from(data.len()).map_err(io::Error::other)?;
                let permit = MEMORY.try_acquire_many(len).map_err(|_| {
                    io::Error::new(io::ErrorKind::WouldBlock, "transport memory limit reached")
                })?;
                Some(Fragment {
                    raw,
                    _lease: Some(permit),
                })
            } else {
                None
            };
            if let Some(fragment) = shared {
                self.flush()?;
                self.chunks.push(Bytes::from_owner(fragment));
                return Ok(());
            }
        }
        self.pending.write_all(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.pending.bytes.is_empty() {
            let part = std::mem::replace(&mut self.pending, Buffer::new(&MEMORY));
            self.chunks.push(Bytes::from_owner(part));
        }
        Ok(())
    }
}

pub fn retain(status: &RetainStatus) -> Response {
    response(status, Some(status), None, None)
}

/// Keep Content-Length and the same JSON object as a flat encoding.
pub fn response(
    data: &impl Serialize,
    retain: Option<&RetainStatus>,
    forces: Option<&ForceSnapshot>,
    snapshot: Option<(Coding, Packet)>,
) -> Response {
    let mut out = Output {
        retain,
        forces,
        pending: Buffer::new(&MEMORY),
        chunks: Vec::new(),
    };
    if let Err(error) = serde_json::to_writer(&mut out, data) {
        let code = if error.io_error_kind() == Some(io::ErrorKind::WouldBlock) {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        return (code, error.to_string()).into_response();
    }
    if snapshot.is_some() && out.pending.bytes.pop() != Some(b'}') {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if out.chunks.is_empty() && snapshot.is_none() {
        return (
            [(header::CONTENT_TYPE, "application/json")],
            Bytes::from_owner(out.pending),
        )
            .into_response();
    }
    out.chunks.push(Bytes::from_owner(out.pending));
    if let Some((coding, snapshot)) = snapshot {
        out.chunks.push(Bytes::from_static(b",\"last_snapshot\":"));
        return coding.response(out.chunks, snapshot, Bytes::from_static(b"}"));
    }
    gzip::json_parts(out.chunks)
}
