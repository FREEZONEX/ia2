//! The scan owns the per-unit writes. Readers need an ordered, consistent
//! image, including while paused. Publish only a new directory and the
//! small sorted page touched by a command. No reader holds a lock that
//! the scan needs, and readers share the wire image for that revision.
use super::DebugValue;
use crate::monitor::ForceEntry;
use arc_swap::ArcSwap;
use serde::{Serialize, Serializer};
use serde_json::value::RawValue;
use std::sync::{Arc, OnceLock};

const PAGE: usize = 128;
type Page = Vec<Arc<ForceEntry>>;

#[derive(Default, Debug)]
struct Directory {
    pages: Vec<Arc<Page>>,
    json: OnceLock<Option<Arc<RawValue>>>,
}

#[derive(Default)]
pub(super) struct ForceTable(ArcSwap<Directory>);

#[derive(Clone, Debug, Default)]
pub struct ForceSnapshot(Arc<Directory>);

impl ForceTable {
    pub(super) fn read(&self) -> ForceSnapshot {
        ForceSnapshot(self.0.load_full())
    }

    /// Only the scan thread calls this, with the canonical published name.
    pub(super) fn set(&self, name: String, value: Option<DebugValue>) {
        let prior = self.0.load_full();
        let mut pages = prior.pages.clone();
        // The first row belongs to its own page. An exclusive bound
        // here would leave that row visible after a successful unforce.
        let index = pages
            .partition_point(|p| p[0].name <= name)
            .saturating_sub(1);
        if pages.is_empty() {
            pages.push(Arc::default());
        }
        let page = Arc::make_mut(&mut pages[index]);
        let at = page.binary_search_by(|e| e.name.cmp(&name));
        match (at, value) {
            (Ok(i), Some(value)) => {
                if page[i].value == value {
                    return;
                }
                page[i] = Arc::new(ForceEntry { name, value });
            }
            (Err(i), Some(value)) => {
                page.insert(i, Arc::new(ForceEntry { name, value }));
                if page.len() > PAGE {
                    let right = page.split_off(PAGE / 2);
                    pages.insert(index + 1, Arc::new(right));
                }
            }
            (Ok(i), None) => {
                page.remove(i);
                if page.is_empty() {
                    pages.remove(index);
                } else if page.len() < PAGE / 2 && pages.len() > 1 {
                    let left = index.min(pages.len() - 2);
                    if pages[left].len() + pages[left + 1].len() <= PAGE {
                        let right = pages.remove(left + 1);
                        Arc::make_mut(&mut pages[left]).extend(right.iter().cloned());
                    }
                }
            }
            (Err(_), None) => return,
        }
        self.0.store(Arc::new(Directory {
            pages,
            json: OnceLock::new(),
        }));
    }
}

impl ForceSnapshot {
    /// A response can borrow a complete immutable array if the serializer
    /// handed it these exact bytes. Memory admission belongs to the host.
    pub fn shared_json(&self, data: &[u8]) -> Option<Arc<RawValue>> {
        self.0
            .json
            .get()?
            .as_ref()
            .filter(|raw| std::ptr::eq(raw.get().as_bytes(), data))
            .cloned()
    }

    pub fn iter(&self) -> impl Iterator<Item = &ForceEntry> {
        self.0
            .pages
            .iter()
            .flat_map(|page| page.iter().map(Arc::as_ref))
    }
}

struct Rows<'a>(&'a ForceSnapshot);

impl Serialize for Rows<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter())
    }
}

impl Serialize for ForceSnapshot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let rows = Rows(self);
        if !self.0.pages.is_empty() && serializer.is_human_readable() {
            if let Some(raw) = self
                .0
                .json
                .get_or_init(|| serde_json::value::to_raw_value(&rows).ok().map(Arc::from))
            {
                return raw.serialize(serializer);
            }
        }
        rows.serialize(serializer)
    }
}
