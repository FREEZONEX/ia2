//! Debug locations and source fingerprints are shared by every scheduled
//! image. An editor can also reuse them across successive builds.
use super::{Catalog, File, Source};
use crate::{Diagnostic, LineIndex, Program};
use std::sync::Arc;

/// One revision of a small project. Only derived data that depends on
/// the exact bytes of a single file can cross revisions.
#[derive(Default, Clone)]
pub struct SourceCache {
    text: Arc<[Box<str>]>,
    table: Arc<[Source]>,
}

impl SourceCache {
    /// Compile all entries, reusing only unchanged source indexes and hashes.
    pub fn build(
        &mut self,
        files: &[File<'_>],
        entries: &[&str],
    ) -> Result<Vec<Program>, Diagnostic> {
        super::build_with_sources(files, entries, Some(self))
    }

    pub(super) fn refresh(&mut self, catalog: &Catalog<'_>, files: &[File<'_>]) {
        // Larger projects still compile, but do not keep a second text image.
        const MAX_CACHED_BYTES: u64 = 1024 * 1024;
        if files.iter().map(|f| f.source.len() as u64).sum::<u64>() > MAX_CACHED_BYTES {
            *self = Self::default();
            return;
        }
        let table = catalog
            .sources
            .get_or_init(|| source_table(files, Some(self)));
        *self = Self {
            text: files.iter().map(|f| Box::from(f.source)).collect(),
            table: table.clone(),
        };
    }

    fn unchanged(&self, i: usize, source: &str) -> Option<&Source> {
        self.table
            .get(i)
            .filter(|_| self.text[i].as_ref() == source)
    }
}

impl Catalog<'_> {
    pub(crate) fn sources(&self, files: &[File<'_>]) -> Arc<[Source]> {
        self.sources
            .get_or_init(|| source_table(files, None))
            .clone()
    }
}

fn source_table(files: &[File<'_>], previous: Option<&SourceCache>) -> Arc<[Source]> {
    files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let (content_hash, lines) = match previous.and_then(|p| p.unchanged(i, f.source)) {
                Some(old) => (old.content_hash, old.lines.clone()),
                None => (
                    *blake3::hash(f.source.as_bytes()).as_bytes(),
                    LineIndex::new(f.source),
                ),
            };
            // File IDs, paths and parsed declarations belong to this build.
            Source {
                path: f.path.into(),
                content_hash,
                id: f.id,
                lines,
                routines: f
                    .pous
                    .iter()
                    .map(|p| (p.start, p.name.text.into()))
                    .collect(),
            }
        })
        .collect()
}
