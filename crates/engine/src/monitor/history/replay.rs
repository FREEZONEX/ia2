//! Validate an entire line before advancing the recording's clock.
//! A corrupt or incomplete tail must not retire a previously usable run.
use super::{
    persistence::{MAX_ROW_BYTES, SEGMENT_BYTES},
    Cell, Frame, Windows, MAX_SAMPLES,
};
use indexmap::IndexMap;
use serde::de::{Error, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::path::Path;
use std::{io, sync::Arc};

// Covers a 260-byte PROGRAM instance, separator and 255-byte ST name.
const MAX_TAG_BYTES: usize = 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record<'a> {
    #[serde(borrow)]
    scope: Option<&'a str>,
    #[serde(borrow)]
    run_id: Option<&'a str>,
    t: u64,
    #[serde(deserialize_with = "values")]
    v: IndexMap<String, Cell>,
    #[serde(default, deserialize_with = "quality")]
    stale: Vec<String>,
}

fn values<'de, D: Deserializer<'de>>(input: D) -> Result<IndexMap<String, Cell>, D::Error> {
    struct Values;
    impl<'de> Visitor<'de> for Values {
        type Value = IndexMap<String, Cell>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object of distinct numeric samples")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut out = IndexMap::new();
            while let Some(name) = map.next_key::<String>()? {
                if out.len() >= ia2_st::MAX_PUBLIC_SYMBOLS
                    || name.is_empty()
                    || name.len() > MAX_TAG_BYTES
                {
                    return Err(M::Error::custom("invalid history tag or count"));
                }
                let value = map.next_value::<f64>()?;
                if !value.is_finite()
                    || out
                        .insert(
                            name,
                            Cell {
                                value,
                                stale: false,
                            },
                        )
                        .is_some()
                {
                    return Err(M::Error::custom("invalid or duplicate history reading"));
                }
            }
            Ok(out)
        }
    }
    input.deserialize_map(Values)
}

fn quality<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<String>, D::Error> {
    struct Stale;
    impl<'de> Visitor<'de> for Stale {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a list of stale tag names")
        }
        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
            let mut out = Vec::new();
            while let Some(name) = seq.next_element::<String>()? {
                if out.len() >= ia2_st::MAX_PUBLIC_SYMBOLS || name.len() > MAX_TAG_BYTES {
                    return Err(S::Error::custom("invalid history quality list"));
                }
                out.push(name);
            }
            Ok(out)
        }
    }
    input.deserialize_seq(Stale)
}

impl Record<'_> {
    fn validate(&mut self) -> bool {
        if self.v.is_empty()
            || (self.scope.is_some() && self.run_id.is_none())
            || self.run_id.is_some_and(|id| {
                id.is_empty()
                    || id.len() > 128
                    || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
        {
            return false;
        }
        for name in &self.stale {
            let Some(cell) = self.v.get_mut(name) else {
                return false;
            };
            if cell.stale {
                return false;
            }
            cell.stale = true;
        }
        true
    }

    /// Append in reverse chronological order. Stop at a different run,
    /// a legacy clock reset, or a full window. An old, wide segment must
    /// not force reconstruction of rows that will immediately be evicted.
    fn prepend(self, memory: &mut Windows) -> bool {
        if let Some(first) = memory.current.frames.front() {
            if memory.current.run_id.as_deref() != self.run_id || self.t > first.timestamp {
                return true;
            }
            if self.t == first.timestamp {
                return false;
            }
        } else {
            memory.begin(self.run_id, self.t, 0);
        }
        let names = &memory.current.names;
        if self.v.len() + names.len() > ia2_st::MAX_PUBLIC_SYMBOLS
            && self
                .v
                .keys()
                .filter(|k| !names.contains(k.as_str()))
                .count()
                + names.len()
                > ia2_st::MAX_PUBLIC_SYMBOLS
        {
            return true;
        }
        if let Some(cells) =
            memory.collect(self.v.iter().map(|(name, cell)| (name.as_str(), *cell)))
        {
            Arc::make_mut(&mut memory.current)
                .frames
                .push_front(Frame::new(
                    self.t,
                    Arc::new(super::RowValues::from_values(cells)),
                ));
        }
        // A scoped edge immediately archives the restored run on startup.
        memory.trim(if self.scope.is_some() {
            MAX_SAMPLES / 2
        } else {
            MAX_SAMPLES
        })
    }
}

pub(super) fn load(path: &Path, memory: &mut Windows, scope: Option<&str>) -> io::Result<bool> {
    // Read each regular file through its verified descriptor. The newest
    // complete line terminates at the final newline, even after a crash.
    let bytes = project::read_regular(path, SEGMENT_BYTES + MAX_ROW_BYTES)?;
    let mut lines = bytes.rsplit(|b| *b == b'\n');
    let mut invalid = usize::from(lines.next().is_some_and(|tail| !tail.is_empty()));
    let mut done = false;
    for line in lines {
        if line.len() >= MAX_ROW_BYTES {
            invalid += 1;
            continue;
        }
        let Ok(mut row) = serde_json::from_slice::<Record>(line) else {
            invalid += 1;
            continue;
        };
        if row.scope != scope {
            continue;
        }
        if !row.validate() {
            invalid += 1;
            continue;
        }
        if row.prepend(memory) {
            done = true;
            break;
        }
    }
    if invalid != 0 {
        tracing::warn!(invalid,path=%path.display(),"ignored incomplete or invalid history rows");
    }
    Ok(done)
}
