//! A large full sample often differs only in its counters and a few rows.
//! Split from the end so changes in the length of the leading timestamps
//! leave the rest aligned. Byte equality is the only reuse condition.
use super::{Block, MEMORY};
use crate::buffer::Buffer;
use axum::body::Bytes;
use flate2::{write::DeflateEncoder, Compression, Crc};
use parking_lot::Mutex;
use std::{
    io::{self, Write},
    ops::Range,
    sync::Arc,
};

const PAGE: usize = 64 * 1024;
const LIMIT: usize = 8 * 1024 * 1024;

struct Page {
    compressed: Range<usize>,
    crc: Crc,
}

struct Index {
    raw: Bytes,
    encoded: Bytes,
    pages: Vec<Page>,
}

/// One previous encoding per run. No links to earlier frames or jobs.
#[derive(Clone, Default)]
pub(crate) struct Pages(Arc<Mutex<Option<Index>>>);

fn write(out: &mut Buffer, data: &[u8]) -> io::Result<Crc> {
    let mut encoder = DeflateEncoder::new(out, Compression::fast());
    encoder.write_all(data)?;
    encoder.flush_finish()?;
    let mut crc = Crc::new();
    crc.update(data);
    Ok(crc)
}

pub(super) fn compress(raw: Bytes, reuse: Option<Pages>) -> io::Result<Block> {
    let mut out = Buffer::new(&MEMORY);
    let Some(reuse) = reuse.filter(|_| (4 * PAGE..=LIMIT).contains(&raw.len())) else {
        let crc = write(&mut out, &raw)?;
        return Ok(Block {
            bytes: Bytes::from_owner(out),
            crc,
        });
    };

    // Take ownership briefly under the mutex. Concurrent or out-of-order
    // readers may lose a cache hit, but never wait for compression.
    let mut previous = reuse.0.lock().take();
    let mut pages = Vec::with_capacity(raw.len().div_ceil(PAGE));
    let mut crc = Crc::new();
    for (index, data) in raw.rchunks(PAGE).enumerate().rev() {
        let start = out.bytes.len();
        let matched = previous.as_mut().and_then(|old| {
            if old.raw.rchunks(PAGE).nth(index)? != data {
                return None;
            }
            let i = old.pages.len().checked_sub(index + 1)?;
            let page = &mut old.pages[i];
            Some((
                &old.encoded[page.compressed.clone()],
                std::mem::take(&mut page.crc),
            ))
        });
        let part = if let Some((bytes, saved)) = matched {
            out.write_all(bytes)?;
            saved
        } else {
            write(&mut out, data)?
        };
        crc.combine(&part);
        pages.push(Page {
            compressed: start..out.bytes.len(),
            crc: part,
        });
    }
    let bytes = Bytes::from_owner(out);
    *reuse.0.lock() = Some(Index {
        raw,
        encoded: bytes.clone(),
        pages,
    });
    Ok(Block { bytes, crc })
}
