//! Each connection is one gzip member. Independent, byte-aligned DEFLATE
//! blocks let readers reuse a sample in different envelopes and orders.
//! Never carry a dictionary across events or queue work for a slow reader.
mod accept;
mod pages;
pub use accept::Coding;
pub(crate) use pages::Pages;

use axum::{
    body::{Body, Bytes},
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
};
use flate2::Crc;
use futures_util::{
    future::{BoxFuture, FutureExt, Shared},
    stream, Stream, StreamExt, TryStreamExt,
};
use parking_lot::Mutex;
use std::{convert::Infallible, io, ops::Range, sync::Arc};
use tokio::sync::Semaphore;

static MEMORY: Semaphore = Semaphore::const_new(64 * 1024 * 1024);
static COMPRESSORS: Semaphore = Semaphore::const_new(2);

struct Block {
    bytes: Bytes,
    crc: Crc,
}

type Job = Shared<BoxFuture<'static, Option<Arc<Block>>>>;

#[derive(Default)]
pub(crate) struct Cache {
    job: Mutex<Option<Job>>,
    pages: Option<Pages>,
}

impl Cache {
    pub(crate) fn new(pages: Option<Pages>) -> Self {
        Self {
            pages,
            ..Self::default()
        }
    }
    fn start(&self, data: Bytes) -> Job {
        let mut slot = self.job.lock();
        if let Some(job) = slot.as_ref() {
            if !matches!(job.peek(), Some(None)) {
                return job.clone();
            }
        }
        // Capture only a slice of the original buffer, never this cache.
        let pages = self.pages.clone();
        let job = async move {
            let permit = COMPRESSORS.try_acquire().ok()?;
            ia2_engine::background::run(move || {
                let _permit = permit;
                pages::compress(data, pages)
            })
            .await
            .ok()?
            .ok()
            .map(Arc::new)
        }
        .boxed()
        .shared();
        *slot = Some(job.clone());
        job
    }

    pub(crate) async fn packet(&self, raw: Bytes, payload: Range<usize>, coding: Coding) -> Packet {
        let shared = if coding != Coding::Identity && payload.len() >= 16 * 1024 {
            self.start(raw.slice(payload.clone()))
                .await
                .map(|b| (payload, b))
        } else {
            None
        };
        Packet { raw, shared }
    }
}

pub struct Packet {
    raw: Bytes,
    shared: Option<(Range<usize>, Arc<Block>)>,
}

impl From<Bytes> for Packet {
    fn from(raw: Bytes) -> Self {
        Self { raw, shared: None }
    }
}

/// The header is sent once. Each block ends at a byte boundary. Only
/// finish emits BFINAL and the combined RFC 1952 trailer (size mod 2^32).
#[derive(Default)]
struct Member {
    crc: Crc,
    started: bool,
}

impl Member {
    fn start(&mut self, out: &mut Vec<Bytes>) {
        if !self.started {
            out.push(Bytes::from_static(&[31, 139, 8, 0, 0, 0, 0, 0, 4, 255]));
            self.started = true;
        }
    }

    // RFC 1951 stored blocks for small envelopes, keep-alives and the
    // fallback when compression is busy. Keep large status fragments shared.
    fn literal(&mut self, mut data: Bytes, out: &mut Vec<Bytes>) {
        self.crc.update(&data);
        while !data.is_empty() {
            let n = data.len().min(u16::MAX as usize);
            let mut head = Vec::with_capacity(if n <= 4096 { 5 + n } else { 5 });
            head.push(0);
            head.extend_from_slice(&(n as u16).to_le_bytes());
            head.extend_from_slice(&(!(n as u16)).to_le_bytes());
            let chunk = data.split_to(n);
            if n <= 4096 {
                head.extend_from_slice(&chunk);
                out.push(head.into());
            } else {
                out.push(head.into());
                out.push(chunk);
            }
        }
    }

    fn push(&mut self, packet: Packet, out: &mut Vec<Bytes>) {
        self.start(out);
        let Packet { raw, shared } = packet;
        if let Some((range, block)) = shared {
            self.literal(raw.slice(..range.start), out);
            self.crc.combine(&block.crc);
            out.push(block.bytes.clone());
            self.literal(raw.slice(range.end..), out);
        } else {
            self.literal(raw, out);
        }
    }

    fn finish(&mut self, out: &mut Vec<Bytes>) {
        self.start(out);
        // flate2::DeflateEncoder::flush_finish leaves the stream open.
        let mut tail = Vec::with_capacity(10);
        tail.extend_from_slice(&[3, 0]);
        tail.extend_from_slice(&self.crc.sum().to_le_bytes());
        tail.extend_from_slice(&self.crc.amount().to_le_bytes());
        out.push(tail.into());
    }
}

fn vary(mut response: Response, gzip: bool) -> Response {
    let headers = response.headers_mut();
    headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if gzip {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    response
}

impl Coding {
    pub fn json(self, data: impl Into<Packet>) -> Response {
        self.response(Vec::new(), data.into(), Bytes::new())
    }

    pub(crate) fn response(self, mut prefix: Vec<Bytes>, data: Packet, suffix: Bytes) -> Response {
        let gzip = self == Self::GzipRequired || data.shared.is_some();
        let parts = if gzip {
            let mut member = Member::default();
            let mut out = Vec::with_capacity(prefix.len() + 4);
            for part in prefix {
                member.push(part.into(), &mut out);
            }
            member.push(data, &mut out);
            member.literal(suffix, &mut out);
            member.finish(&mut out);
            out
        } else {
            if prefix.is_empty() && suffix.is_empty() {
                return vary(
                    ([(header::CONTENT_TYPE, "application/json")], data.raw).into_response(),
                    false,
                );
            }
            prefix.push(data.raw);
            if !suffix.is_empty() {
                prefix.push(suffix);
            }
            prefix
        };
        vary(json_parts(parts), gzip)
    }
}

pub(crate) fn json_parts(chunks: Vec<Bytes>) -> Response {
    let length: usize = chunks.iter().map(Bytes::len).sum();
    let stream = stream::iter(chunks.into_iter().map(Ok::<_, Infallible>));
    (
        [
            (header::CONTENT_TYPE, "application/json".to_owned()),
            (header::CONTENT_LENGTH, length.to_string()),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

pub(crate) fn events(
    coding: Coding,
    input: impl Stream<Item = io::Result<Packet>> + Send + 'static,
) -> Response {
    let gzip = coding != Coding::Identity;
    let body = if gzip {
        let mut member = Member::default();
        // A normal EOF (including graceful shutdown) finishes this member.
        // A failed event aborts the body instead of sealing a partial stream.
        let events = input
            .map_ok(Some)
            .chain(stream::iter([Ok(None)]))
            .map_ok(move |item| {
                let mut out = Vec::with_capacity(4);
                match item {
                    Some(data) => member.push(data, &mut out),
                    None => member.finish(&mut out),
                }
                stream::iter(out.into_iter().map(Ok::<_, io::Error>))
            })
            .try_flatten();
        Body::from_stream(events)
    } else {
        Body::from_stream(input.map(|item| item.map(|p| p.raw)))
    };
    let response = (
        [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response();
    vary(response, gzip)
}
