//! Shared screen discovery. The IDE keeps damaged screens visible for
//! repair. An operator panel can only open a decodable deployed screen.
use super::{
    reject_project_symlinks, validate_path, Document, DocumentFile, DocumentVersion, ProjectStore,
    StoreError, MAX_SOURCE_FILES, MAX_WALK_DEPTH,
};
use crate::library_transaction;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Debug, serde::Serialize, ts_rs::TS)]
#[ts(export)]
pub struct HmiListEntry {
    pub path: String,
    pub title: String,
    pub level: u8,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScreenList {
    Editor,
    Panel,
}

/// Only successful typed decodes can populate the index. The lookup is by
/// exact content, independent of path or mtime. Never cache whole node trees.
#[derive(Default)]
pub(super) struct Headers(Mutex<HashMap<blake3::Hash, (String, u8)>>);

impl Headers {
    fn read(&self, path: &str, file: DocumentFile) -> Result<(String, u8), StoreError> {
        let bytes = file
            .bytes()
            .ok_or_else(|| StoreError::HmiNotFound(path.into()))?;
        let key = blake3::hash(bytes);
        let lock = || self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(header) = lock().get(&key).cloned() {
            return Ok(header);
        }
        let doc = file.hmi(path)?;
        let header = (doc.title, doc.level);
        if header.0.len() <= 1024 {
            let mut cache = lock();
            if cache.len() == MAX_SOURCE_FILES {
                cache.clear();
            }
            cache.insert(key, header.clone());
        }
        Ok(header)
    }
}

impl ProjectStore {
    /// Keep just one document in memory at a time. Charge the bytes read
    /// from the checked descriptor even when the document fails to decode.
    /// Per-file failures belong to the consumer; a batch overflow fails
    /// the whole operation rather than reporting a partial list as complete.
    pub fn visit_hmis(
        &self,
        names: Vec<String>,
        mut visit: impl FnMut(String, Result<DocumentFile, StoreError>),
    ) -> Result<(), StoreError> {
        if names.len() > MAX_SOURCE_FILES {
            return Err(StoreError::SourceLimit("4,096 HMI screens"));
        }
        let mut remaining = 64 * 1024 * 1024usize;
        for name in names {
            let file = self
                .document_path("hmi", &name)
                .and_then(|p| DocumentFile::read(&p));
            if let Ok(file) = &file {
                remaining = remaining
                    .checked_sub(file.bytes().map_or(0, <[u8]>::len))
                    .ok_or(StoreError::SourceLimit("64 MiB of HMI documents"))?;
            }
            visit(name, file);
        }
        Ok(())
    }

    pub fn hmi_entries(&self, audience: ScreenList) -> Result<Vec<HmiListEntry>, StoreError> {
        let mut entries = Vec::new();
        self.visit_hmis(self.list_hmis()?, |path, file| {
            let (title, level) = match file.and_then(|file| self.screens.read(&path, file)) {
                Ok(header) => header,
                Err(_) if audience == ScreenList::Editor => (path.clone(), 0),
                Err(_) => return,
            };
            entries.push(HmiListEntry { path, title, level });
        })?;
        Ok(entries)
    }

    /// Slugs of every screen under `hmi/`, sorted. Same identity rules as
    /// POU paths (slash-separated, no extension).
    pub fn list_hmis(&self) -> Result<Vec<String>, StoreError> {
        let root = self.root.join("hmi");
        if !root.exists() {
            return Ok(vec![]);
        }
        reject_project_symlinks(&self.root, &root)?;
        let mut out = Vec::new();
        fn walk(
            dir: &Path,
            prefix: &str,
            depth: usize,
            out: &mut Vec<String>,
        ) -> Result<(), StoreError> {
            if depth > MAX_WALK_DEPTH {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("hmi directory nesting exceeds {MAX_WALK_DEPTH} levels"),
                )
                .into());
            }
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let ftype = entry.file_type()?;
                if ftype.is_symlink() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                let path = entry.path();
                if ftype.is_dir() {
                    let next = if prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{prefix}/{name}")
                    };
                    walk(&path, &next, depth + 1, out)?;
                } else if ftype.is_file() {
                    if let Some(slug) = name.strip_suffix(".hmi.json") {
                        if out.len() == MAX_SOURCE_FILES {
                            return Err(StoreError::SourceLimit("4,096 HMI screens"));
                        }
                        out.push(if prefix.is_empty() {
                            slug.to_string()
                        } else {
                            format!("{prefix}/{slug}")
                        });
                    }
                }
            }
            Ok(())
        }
        walk(&root, "", 0, &mut out)?;
        out.sort();
        Ok(out)
    }

    pub(super) fn hmi_file(&self, path: &str) -> PathBuf {
        self.root.join("hmi").join(format!("{path}.hmi.json"))
    }

    /// Parse the screen at `path`. `HmiNotFound` when the file is absent;
    /// `HmiCorrupt` when it exists but fails JSON parse (the editor shows
    /// it — same philosophy as POU files that fail to parse).
    pub fn read_hmi(&self, path: &str) -> Result<crate::hmi::HmiDoc, StoreError> {
        DocumentFile::read(&self.document_path("hmi", path)?)?.hmi(path)
    }

    /// Create a fresh empty screen. `AlreadyExists` if the slug is taken.
    pub fn create_hmi(
        &self,
        path: &str,
        title: &str,
    ) -> Result<(crate::hmi::HmiDoc, DocumentVersion), StoreError> {
        let doc = crate::hmi::empty_hmi(title);
        let revision = self.insert_document(Document::Hmi(path, &doc))?;
        Ok((doc, revision))
    }

    /// Serialize + write the screen through the atomic writer, like every
    /// other project file — a crash mid-save must not corrupt a screen.
    pub fn write_hmi(&self, path: &str, doc: &crate::hmi::HmiDoc) -> Result<(), StoreError> {
        self.save_document(Document::Hmi(path, doc), None)
            .map(|_| ())
    }

    pub fn delete_hmi(&self, path: &str) -> Result<(), StoreError> {
        let _guard = library_transaction::try_write_guard(&self.root)?;
        validate_path(path)?;
        let file = self.hmi_file(path);
        reject_project_symlinks(&self.root, &file)?;
        if !file.exists() {
            return Err(StoreError::HmiNotFound(path.into()));
        }
        fs::remove_file(file)?;
        Ok(())
    }
}
