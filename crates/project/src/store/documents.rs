//! A revision binds an exact file and its contents. An absent optional
//! config and an empty file are distinct. The response version comes from
//! the bytes handed to the atomic writer, even if another save has already
//! landed by the time the server serializes its response.

use super::{
    leaf_segment, reject_project_symlinks, validate_alarm_ids, validate_edge_target, ProjectStore,
};
use crate::ContentHash;
use crate::{
    hmi::HmiDoc, library_transaction, write_atomic_checked, AlarmConfig, AtomicGuard, Device, Edge,
    IoMap, NorthboundConfig, StoreError, Tasks,
};
use std::{
    borrow::Cow,
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

/// Charge bytes actually read instead of trusting an earlier metadata size.
/// The store and offline CLI enforce the same limit before collecting POUs.
#[derive(Default)]
pub struct SourceReader {
    used: usize,
    count: usize,
}
pub(crate) const MAX_SOURCE_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_SOURCE_FILES: usize = 4096;
impl SourceReader {
    pub fn read(&mut self, path: &Path) -> Result<String, StoreError> {
        self.decode(open_regular(path)?)
    }

    pub(super) fn decode(&mut self, file: fs::File) -> Result<String, StoreError> {
        self.count += 1;
        if self.count > MAX_SOURCE_FILES {
            return Err(StoreError::SourceLimit("4,096 files"));
        }
        let remaining = MAX_SOURCE_BYTES - self.used;
        let bytes = read_bytes(file, remaining)?;
        self.used += bytes.len();
        String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e).into())
    }
}

pub(crate) fn read_bytes(file: fs::File, remaining: usize) -> Result<Vec<u8>, StoreError> {
    crate::fsutil::read_limited(file, remaining).map_err(|error| {
        if error.kind() == ErrorKind::FileTooLarge {
            StoreError::SourceLimit("16 MiB")
        } else {
            error.into()
        }
    })
}

#[derive(Debug, PartialEq, Eq)]
pub struct DocumentVersion {
    path: PathBuf,
    digest: ContentHash,
    pub exists: bool,
}

impl DocumentVersion {
    fn digest(contents: Option<&[u8]>) -> ContentHash {
        ContentHash::prefixed(
            &[u8::from(contents.is_some())],
            contents.unwrap_or_default(),
        )
    }

    /// Hash an already captured source with the same presence marker as
    /// GET. This does not create a write precondition for an arbitrary path.
    pub fn content_etag(contents: &[u8]) -> String {
        format!(r#""{}""#, Self::digest(Some(contents)).hex())
    }

    fn new(path: PathBuf, contents: Option<&[u8]>) -> Self {
        Self {
            path,
            digest: Self::digest(contents),
            exists: contents.is_some(),
        }
    }

    pub fn hex(&self) -> String {
        self.digest.hex()
    }

    fn check(&self, path: &Path) -> io::Result<()> {
        self.digest.check(path, &[1])
    }
}

fn open_regular(path: &Path) -> io::Result<fs::File> {
    crate::open_regular(path, fs::OpenOptions::new().read(true))
}

/// Decode and hash the exact same read. Holding the bytes across a
/// read/modify/write also avoids reading another editor's intermediate data.
pub struct DocumentFile {
    path: PathBuf,
    contents: Option<Vec<u8>>,
}

impl DocumentFile {
    pub fn read(path: &Path) -> Result<Self, StoreError> {
        let contents = match open_regular(path) {
            Ok(file) => Some(read_bytes(file, MAX_SOURCE_BYTES)?),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path: path.to_owned(),
            contents,
        })
    }

    pub(super) fn bytes(&self) -> Option<&[u8]> {
        self.contents.as_deref()
    }

    pub fn version(&self) -> DocumentVersion {
        DocumentVersion::new(self.path.clone(), self.contents.as_deref())
    }

    fn text(self) -> Result<Option<String>, StoreError> {
        self.contents
            .map(|bytes| {
                String::from_utf8(bytes)
                    .map_err(|e| io::Error::new(ErrorKind::InvalidData, e).into())
            })
            .transpose()
    }

    pub fn pou(self, name: &str) -> Result<String, StoreError> {
        self.text()?
            .ok_or_else(|| StoreError::PouNotFound(name.into()))
    }

    pub fn hmi(self, name: &str) -> Result<HmiDoc, StoreError> {
        let text = self
            .text()?
            .ok_or_else(|| StoreError::HmiNotFound(name.into()))?;
        serde_json::from_str(&text).map_err(|e| StoreError::HmiCorrupt(name.into(), e.to_string()))
    }

    pub fn device(self, name: &str) -> Result<Device, StoreError> {
        let text = self
            .text()?
            .ok_or_else(|| StoreError::DeviceNotFound(name.into()))?;
        let mut device: Device = toml::from_str(&text)?;
        device.name = name.into();
        Ok(device)
    }

    pub fn edge(self, name: &str) -> Result<Edge, StoreError> {
        let text = self
            .text()?
            .ok_or_else(|| StoreError::EdgeNotFound(name.into()))?;
        let mut edge: Edge = toml::from_str(&text)?;
        edge.name = name.into();
        validate_edge_target(&edge)?;
        Ok(edge)
    }

    fn config<T: serde::de::DeserializeOwned>(self) -> Result<Option<T>, StoreError> {
        Ok(self.text()?.as_deref().map(toml::from_str).transpose()?)
    }

    pub fn tasks(self) -> Result<Option<Tasks>, StoreError> {
        self.config()
    }

    pub fn iomap(self) -> Result<IoMap, StoreError> {
        Ok(self.config()?.unwrap_or_default())
    }

    pub fn alarms(self) -> Result<AlarmConfig, StoreError> {
        let config = self.config()?.unwrap_or_default();
        validate_alarm_ids(&config)?;
        Ok(config)
    }

    pub fn northbound(self) -> Result<NorthboundConfig, StoreError> {
        Ok(self.config()?.unwrap_or_default())
    }
}

/// Typed contents choose both the destination and the disk codec.
pub enum Document<'a> {
    Pou(&'a str, &'a str),
    Hmi(&'a str, &'a HmiDoc),
    Device(&'a Device),
    Edge(&'a Edge),
    IoMap(&'a IoMap),
    Tasks(&'a Tasks),
    Alarms(&'a AlarmConfig),
    Northbound(&'a NorthboundConfig),
}

impl<'a> Document<'a> {
    pub fn path(&self, store: &ProjectStore) -> Result<PathBuf, StoreError> {
        let (kind, name) = match self {
            Self::Pou(path, _) => ("pous", *path),
            Self::Hmi(path, _) => ("hmi", *path),
            Self::Device(device) => ("devices", device.name.as_str()),
            Self::Edge(edge) => ("edges", edge.name.as_str()),
            Self::IoMap(_) => ("iomap", ""),
            Self::Tasks(_) => ("tasks", ""),
            Self::Alarms(_) => ("alarms", ""),
            Self::Northbound(_) => ("northbound", ""),
        };
        store.document_path(kind, name)
    }

    fn encode(self) -> Result<Cow<'a, str>, StoreError> {
        // Nested device/edge names are implicit in their directory. Only
        // store the leaf so the file remains portable between folders.
        Ok(Cow::Owned(match self {
            Self::Pou(_, text) => return Ok(Cow::Borrowed(text)),
            Self::Hmi(_, hmi) => serde_json::to_string_pretty(hmi)
                .map_err(|e| StoreError::InvalidName(format!("serialize hmi: {e}")))?,
            Self::Device(device) => toml::to_string_pretty(&Device {
                name: leaf_segment(&device.name).to_owned(),
                config: device.config.clone(),
            })?,
            Self::Edge(edge) => {
                validate_edge_target(edge)?;
                toml::to_string_pretty(&Edge {
                    name: leaf_segment(&edge.name).to_owned(),
                    ..edge.clone()
                })?
            }
            Self::IoMap(map) => toml::to_string_pretty(map)?,
            Self::Tasks(tasks) => toml::to_string_pretty(tasks)?,
            Self::Alarms(alarms) => {
                validate_alarm_ids(alarms)?;
                toml::to_string_pretty(alarms)?
            }
            Self::Northbound(config) => toml::to_string_pretty(config)?,
        }))
    }
}

impl ProjectStore {
    pub(super) fn seed(&self, tasks: &Tasks) -> Result<(), StoreError> {
        let manifest = self.root.join("project.toml");
        reject_project_symlinks(&self.root, &manifest)?;
        if let Some((path, language)) = self.pou_file_path("main") {
            if language != crate::PouLanguage::St {
                return Err(StoreError::AlreadyExists(path.display().to_string()));
            }
        }
        let map = IoMap::default();
        let seed = [
            Document::Pou("main", super::SAMPLE_MAIN_ST),
            Document::IoMap(&map),
            Document::Tasks(tasks),
        ];
        let mut pending = Vec::new();
        for doc in seed {
            let path = doc.path(self)?;
            let contents = doc.encode()?;
            let default = DocumentVersion::new(path.clone(), Some(contents.as_bytes()));
            match default.check(&path) {
                Ok(()) => continue,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    return Err(StoreError::AlreadyExists(path.display().to_string()));
                }
                Err(e) => return Err(e.into()),
            }
            pending.push((path, contents));
        }
        for name in ["pous", "devices", "edges"] {
            let dir = self.root.join(name);
            reject_project_symlinks(&self.root, &dir)?;
            fs::create_dir_all(dir)?;
        }
        for (path, bytes) in pending {
            self.insert_unlocked(path, &bytes)?;
        }
        self.insert_unlocked(manifest, &toml::to_string_pretty(&*self.manifest)?)?;
        Ok(())
    }

    pub fn save_document(
        &self,
        doc: Document<'_>,
        expected: Option<&DocumentVersion>,
    ) -> Result<DocumentVersion, StoreError> {
        let _guard = library_transaction::try_write_guard(&self.root)?;
        self.save_unlocked(doc, expected)
    }

    pub(super) fn save_unlocked(
        &self,
        doc: Document<'_>,
        expected: Option<&DocumentVersion>,
    ) -> Result<DocumentVersion, StoreError> {
        let path = doc.path(self)?;
        if expected.is_some_and(|revision| revision.path != path) {
            return Err(StoreError::DocumentChanged);
        }
        let contents = doc.encode()?;
        let check;
        let guard = match expected {
            None => AtomicGuard::Replace,
            Some(revision) if revision.exists => {
                check = |p: &Path| revision.check(p);
                AtomicGuard::Matches(&check)
            }
            Some(_) => AtomicGuard::Missing,
        };
        self.commit_document(path, &contents, guard)
    }

    pub(super) fn insert_document(&self, doc: Document<'_>) -> Result<DocumentVersion, StoreError> {
        let _guard = library_transaction::try_write_guard(&self.root)?;
        let path = doc.path(self)?;
        self.insert_unlocked(path, &doc.encode()?)
    }

    pub(super) fn insert_unlocked(
        &self,
        path: PathBuf,
        contents: &str,
    ) -> Result<DocumentVersion, StoreError> {
        let name = path.display().to_string();
        match self.commit_document(path, contents, AtomicGuard::Missing) {
            Err(StoreError::DocumentChanged) => Err(StoreError::AlreadyExists(name)),
            result => result,
        }
    }

    fn commit_document(
        &self,
        path: PathBuf,
        contents: &str,
        guard: AtomicGuard<'_>,
    ) -> Result<DocumentVersion, StoreError> {
        if contents.len() > MAX_SOURCE_BYTES {
            return Err(StoreError::SourceLimit("16 MiB"));
        }
        reject_project_symlinks(&self.root, &path)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let checked = !matches!(guard, AtomicGuard::Replace);
        let bytes = contents.as_bytes();
        match write_atomic_checked(&path, bytes, guard) {
            Err(e)
                if checked
                    && matches!(e.kind(), ErrorKind::AlreadyExists | ErrorKind::NotFound) =>
            {
                Err(StoreError::DocumentChanged)
            }
            #[cfg(windows)]
            Err(e) if e.kind() == ErrorKind::PermissionDenied
                || e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32) =>
            {
                Err(StoreError::ProjectConflict(format!(
                    "Could not save {}. Check folder permissions, read-only attributes and open files. {e}",
                    crate::display_path(&path)
                )))
            }
            Err(e) => Err(e.into()),
            Ok(_) => Ok(DocumentVersion::new(path, Some(bytes))),
        }
    }
}
