//! One extension order for the directory walk, individual documents and
//! group reads. A dangling link cannot silently select another language.
use super::{validate_path, PouFileSource, PouLanguage, ProjectStore, SourceReader, StoreError};
use std::path::PathBuf;

const ORDER: [PouLanguage; 4] = [
    PouLanguage::St,
    PouLanguage::Ld,
    PouLanguage::Fbd,
    PouLanguage::Sfc,
];

fn suffix(language: PouLanguage) -> &'static str {
    match language {
        PouLanguage::St => ".st",
        PouLanguage::Ld => ".ld.json",
        PouLanguage::Fbd => ".fbd.json",
        PouLanguage::Sfc => ".sfc.json",
    }
}

pub(super) fn stem(name: &str) -> Option<&str> {
    ORDER
        .into_iter()
        .find_map(|lang| name.strip_suffix(suffix(lang)))
}

impl ProjectStore {
    pub(super) fn pou_path(&self, slug: &str, language: PouLanguage) -> PathBuf {
        self.root
            .join("pous")
            .join(format!("{slug}{}", suffix(language)))
    }

    /// Locate the file. The caller checks path components before access.
    pub fn pou_file_path(&self, slug: &str) -> Option<(PathBuf, PouLanguage)> {
        ORDER.into_iter().find_map(|lang| {
            let path = self.pou_path(slug, lang);
            path.symlink_metadata().ok().map(|_| (path, lang))
        })
    }
}

/// A single reader per group, scoped to the project read guard. Sorted
/// inputs usually share a parent. Never cache bytes or handles across reads.
pub(super) struct PouReader<'a> {
    store: &'a ProjectStore,
    sources: SourceReader,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    parent: Option<(String, std::fs::File)>,
}

impl<'a> PouReader<'a> {
    pub(super) fn new(store: &'a ProjectStore) -> Self {
        Self {
            store,
            sources: SourceReader::default(),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            parent: None,
        }
    }

    pub(super) fn read(&mut self, path: &str) -> Result<PouFileSource, StoreError> {
        validate_path(path)?;
        let (file, language) = self.open(path)?;
        Ok(PouFileSource {
            path: path.into(),
            source: self.sources.decode(file)?,
            language,
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn open(&mut self, path: &str) -> Result<(std::fs::File, PouLanguage), StoreError> {
        let (file, language) = self
            .store
            .pou_file_path(path)
            .ok_or_else(|| StoreError::PouNotFound(path.into()))?;
        super::reject_project_symlinks(&self.store.root, &file)?;
        Ok((
            crate::open_regular(&file, std::fs::OpenOptions::new().read(true))?,
            language,
        ))
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn open(&mut self, path: &str) -> Result<(std::fs::File, PouLanguage), StoreError> {
        use rustix::fs::{openat, statat, AtFlags, FileType, Mode, OFlags, CWD};
        use rustix::io::Errno;
        use std::io::{self, ErrorKind};

        let (dir, leaf) = path.rsplit_once('/').unwrap_or(("", path));
        let locate = |e: Errno| match e {
            Errno::NOENT => StoreError::PouNotFound(path.into()),
            _ => io::Error::from(e).into(),
        };
        let flags =
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
        let parent = match &self.parent {
            Some((name, fd)) if name == dir => fd,
            _ => {
                // Each argument beneath the project root is one validated
                // component, so NOFOLLOW covers the whole chain.
                let dirs = flags | OFlags::DIRECTORY;
                let mut fd = openat(CWD, self.store.root.join("pous"), dirs, Mode::empty())
                    .map_err(locate)?;
                for component in dir.split_terminator('/') {
                    fd = openat(&fd, component, dirs, Mode::empty()).map_err(locate)?;
                }
                &self.parent.insert((dir.into(), fd.into())).1
            }
        };
        for lang in ORDER {
            let name = format!("{leaf}{}", suffix(lang));
            let meta = match statat(parent, &name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(m) => m,
                Err(Errno::NOENT) => continue,
                Err(e) => return Err(locate(e)),
            };
            // Reject special files before opening. read_limited checks the
            // actual descriptor again, including its size, after the open.
            if !FileType::from_raw_mode(meta.st_mode).is_file() {
                return Err(
                    io::Error::new(ErrorKind::InvalidInput, "expected a regular POU file").into(),
                );
            }
            let fd = openat(parent, &name, flags, Mode::empty()).map_err(locate)?;
            return Ok((fd.into(), lang));
        }
        Err(StoreError::PouNotFound(path.into()))
    }
}
