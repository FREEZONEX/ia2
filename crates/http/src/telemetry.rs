//! One wire image per sample and encoding. IDE and edge readers share
//! the same encoder, including concurrent requests and slow SSE sockets.
pub use crate::gzip::Packet;
use crate::{
    buffer::Buffer,
    gzip::{self, Cache},
    Coding,
};
use axum::{body::Bytes, http::StatusCode, response::Response};
use futures_util::{
    future::{BoxFuture, FutureExt, Shared},
    stream, Stream, StreamExt,
};
use ia2_engine::{DeviceHealth, VarSnapshot, VarValue};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    ops::{Deref, Range},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;
use ts_rs::TS;

static MEMORY: Semaphore = Semaphore::const_new(256 * 1024 * 1024);
static ENCODERS: Semaphore = Semaphore::const_new(4);

struct Encoded {
    cache: Cache,
    event: Bytes,
    payload: Range<usize>,
}

type Encoding = Shared<BoxFuture<'static, Result<Arc<Encoded>, Arc<str>>>>;

/// The first frame on each connection is complete. Full frames also
/// bound the recovery time for a client that discards a damaged delta.
const REFRESH: u64 = 300;

#[derive(Default, Deserialize)]
pub struct Subscription {
    #[serde(default)]
    pub delta: bool,
}

/// Each pair replaces one entire row. Device health and sampling metadata
/// always describe this sample, including when none of the rows changed.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SnapshotDelta {
    pub run_id: String,
    #[ts(type = "number")]
    pub base_sequence: u64,
    #[ts(type = "number")]
    pub sequence: u64,
    pub timestamp_us: u64,
    pub scan_count: u64,
    pub count: usize,
    pub changes: Vec<(u32, Arc<VarValue>)>,
    pub device_health: Option<Vec<DeviceHealth>>,
}

impl SnapshotDelta {
    fn from_sample(value: &VarSnapshot) -> Option<Self> {
        let sequence = value.sequence?;
        let changes = value
            .changes
            .as_ref()?
            .iter()
            .map(|&i| Some((i, value.vars.get(i as usize)?.clone())))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            run_id: value.run_id.clone()?,
            base_sequence: sequence.checked_sub(1)?,
            sequence,
            timestamp_us: value.timestamp_us,
            scan_count: value.scan_count,
            count: value.vars.len(),
            changes,
            device_health: value.device_health.clone(),
        })
    }
}

/// A per-connection cursor keeps only identity and order. It cannot pin
/// an old snapshot, even if the connection stays idle indefinitely.
pub struct Cursor {
    coding: Coding,
    delta: bool,
    run: Option<String>,
    sequence: Option<u64>,
}

impl Cursor {
    pub fn new(options: Subscription, coding: Coding) -> Self {
        Self {
            coding,
            delta: options.delta,
            run: None,
            sequence: None,
        }
    }

    /// Streams await these futures in order and terminate on encode error.
    /// After a skipped broadcast, a new run or a new connection, send a
    /// complete frame even if another client can use the cached delta.
    pub fn event(
        &mut self,
        frame: Frame,
    ) -> impl std::future::Future<Output = io::Result<Packet>> + Send + 'static {
        let delta = self.delta
            && frame.changes.is_some()
            && frame.run_id.is_some()
            && self.run == frame.run_id
            && frame
                .sequence
                .is_some_and(|n| n > 1 && n % REFRESH != 1 && self.sequence == Some(n - 1));
        if self.delta {
            self.sequence = frame.sequence;
            self.run.clone_from(&frame.run_id);
        }
        let coding = self.coding;
        async move {
            let wire = frame
                .encoded(delta)
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;
            Ok(wire
                .cache
                .packet(wire.event.clone(), wire.payload.clone(), coding)
                .await)
        }
    }
}

struct Sample {
    value: Arc<VarSnapshot>,
    publisher: Publisher,
    full: Mutex<Option<Encoding>>,
    delta: Mutex<Option<Encoding>>,
}

#[derive(Clone)]
pub struct Frame(Arc<Sample>);

impl Deref for Frame {
    type Target = VarSnapshot;
    fn deref(&self) -> &Self::Target {
        &self.0.value
    }
}

/// Each live run owns its own compression history.
#[derive(Clone, Default)]
pub struct Publisher {
    project: Option<Arc<str>>,
    pages: gzip::Pages,
}

impl Publisher {
    pub fn new(project: Arc<str>) -> Self {
        Self {
            project: Some(project),
            ..Self::default()
        }
    }

    pub fn frame(&self, value: Arc<VarSnapshot>) -> Frame {
        Frame(Arc::new(Sample {
            value,
            publisher: self.clone(),
            full: Mutex::new(None),
            delta: Mutex::new(None),
        }))
    }
}

impl Frame {
    pub fn new(value: Arc<VarSnapshot>, project: Option<Arc<str>>) -> Self {
        Publisher {
            project,
            ..Publisher::default()
        }
        .frame(value)
    }

    fn encoded(&self, delta: bool) -> Encoding {
        // Share pending work even if the initiating request is cancelled.
        // A transient capacity error must not poison a stopped run's last
        // complete sample. Let a later request retry it.
        let mut slot = if delta { &self.0.delta } else { &self.0.full }.lock();
        if let Some(job) = slot.as_ref() {
            if !matches!(job.peek(), Some(Err(_))) {
                return job.clone();
            }
        }
        let value = self.0.value.clone();
        let publisher = self.0.publisher.clone();
        let job = async move {
            let permit = ENCODERS
                .try_acquire()
                .map_err(|_| Arc::from("snapshot encoders busy"))?;
            ia2_engine::background::run(move || {
                let _permit = permit;
                let project = publisher.project.as_deref();
                if delta {
                    let data = SnapshotDelta::from_sample(&value)
                        .ok_or_else(|| io::Error::other("invalid snapshot delta"))?;
                    encode(&data, project, "snapshot_delta", None)
                } else {
                    // A dense update will usually invalidate every block.
                    let sparse = value
                        .changes
                        .as_ref()
                        .is_some_and(|c| c.len() <= value.vars.len() / 8);
                    encode(
                        &*value,
                        project,
                        "snapshot",
                        sparse.then_some(publisher.pages),
                    )
                }
            })
            .await
            .map_err(|e| Arc::from(e.to_string()))?
            .map(Arc::new)
            .map_err(|e| Arc::from(e.to_string()))
        }
        .boxed()
        .shared();
        *slot = Some(job.clone());
        job
    }

    pub async fn json(&self, coding: Coding) -> Result<Packet, (StatusCode, String)> {
        let wire = self
            .encoded(false)
            .await
            .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
        let raw = wire.event.slice(wire.payload.clone());
        let range = 0..raw.len();
        Ok(wire.cache.packet(raw, range, coding).await)
    }
}

fn encode<T: Serialize>(
    value: &T,
    project: Option<&str>,
    kind: &str,
    pages: Option<gzip::Pages>,
) -> io::Result<Encoded> {
    let mut out = Buffer::new(&MEMORY);
    out.write_all(b"data: ")?;
    if let Some(name) = project {
        out.write_all(b"{\"project\":")?;
        serde_json::to_writer(&mut out, name)?;
        out.write_all(b",\"type\":")?;
        serde_json::to_writer(&mut out, kind)?;
        out.write_all(b",\"data\":")?;
    }
    let start = out.bytes.len();
    serde_json::to_writer(&mut out, value)?;
    let payload = start..out.bytes.len();
    if project.is_some() {
        out.write_all(b"}")?;
    }
    check_line(&out.bytes)?;
    out.write_all(b"\n\n")?;
    Ok(Encoded {
        cache: Cache::new(pages),
        event: Bytes::from_owner(out),
        payload,
    })
}

/// Structural events have a separate queue and do not compete with
/// telemetry for buffer permits.
pub fn event(value: &impl Serialize) -> io::Result<Packet> {
    let mut data = Vec::from(&b"data: "[..]);
    serde_json::to_writer(&mut data, value)?;
    check_line(&data)?;
    data.extend_from_slice(b"\n\n");
    Ok(Bytes::from(data).into())
}

fn check_line(bytes: &[u8]) -> io::Result<()> {
    // Compact JSON escapes CR and LF. Reject raw multiline fragments
    // instead of allowing them to introduce an extra SSE field.
    if memchr::memchr2(b'\r', b'\n', bytes).is_some() {
        return Err(io::Error::other("multiline JSON in an event"));
    }
    Ok(())
}

/// Pull the next immutable frame only when the transport is writable.
pub fn events(
    coding: Coding,
    input: impl Stream<Item = io::Result<Packet>> + Send + 'static,
) -> Response {
    let stream = stream::unfold(Box::pin(input), |mut input| async move {
        let item = tokio::time::timeout(Duration::from_secs(15), input.next())
            .await
            .unwrap_or_else(|_| Some(Ok(Bytes::from_static(b":\n\n").into())))?;
        Some((item, input))
    });
    gzip::events(coding, stream)
}
