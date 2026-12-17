//! Crash-safe file replacement — the one way project and state files are
//! written.
//!
//! `fs::write` truncates the file before writing it. A save that stops
//! partway — the process killed, the disk full, the power lost — has by then
//! already destroyed the previous version. Worse, the commonest torn state
//! is an empty file, and every optional project file (`iomap.toml`,
//! `tasks.toml`, `alarms.toml`, `northbound.toml`) parses an empty file
//! *successfully*, as "nothing configured": the IO mapping, the schedule or
//! the alarm definitions vanish without an error. A cut at a TOML table
//! boundary does the same for part of a file.

mod guard;
mod regular;
pub use guard::AtomicGuard;
pub(crate) use guard::{move_new, Staged};
pub(crate) use regular::read_limited;
pub use regular::{
    discard_interrupted_writes, open_regular, read_regular, write_versioned, ContentHash,
};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

/// Unix needs a separate directory barrier after a rename. Windows
/// requests write-through at the time the staged file is published.
pub fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return fs::File::open(path)?.sync_all();
    #[cfg(not(unix))]
    {
        if !fs::metadata(path)?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(())
    }
}

/// Replace `path` with `contents` so that a reader — or the next start after
/// a crash — sees either the whole previous file or the whole new one.
///
/// The data is written to a temporary in the same directory, flushed to
/// disk and renamed over the target. Unix syncs the parent directory;
/// Windows requests a write-through move. A fallback rename over an open
/// file reports unconfirmed durability. The temporary is a dot-file ending in
/// `.tmp`, which every project listing already skips; a crash can leave one
/// behind. Readers never load it as live state.
///
/// A symlinked `path` is written through to its target, as `fs::write`
/// would, rather than replaced by a regular file.
/// The resolved destination must be absent or a regular file. Renaming
/// over a FIFO, for example, would silently disconnect its readers.
/// Existing file permissions are retained. On Unix a new file, and every
/// temporary while its contents are being written, is private (mode 0600,
/// subject to umask); saving a private device config must not expose its
/// credentials through a replacement created with the default 0666 mode.
pub fn write_atomic(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    write_atomic_receipt(path, contents).map(|_| ())
}

/// A replacement can succeed even when its directory could not be synced.
/// Existing callers retain their best-effort contract; durable state callers
/// must inspect this receipt and must not report that case as durable.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct AtomicWriteReceipt {
    pub replaced: bool,
    pub durable: bool,
    pub directory_sync_error: Option<String>,
}

pub fn write_atomic_receipt(
    path: impl AsRef<Path>,
    contents: impl AsRef<[u8]>,
) -> io::Result<AtomicWriteReceipt> {
    write_atomic_with(path.as_ref(), contents.as_ref(), |_| Ok(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteStage {
    Write,
    FileSync,
    Rename,
    DirectorySync,
}

fn write_atomic_with(
    path: &Path,
    contents: &[u8],
    stage: impl FnMut(WriteStage) -> io::Result<()>,
) -> io::Result<AtomicWriteReceipt> {
    commit(resolve_symlink(path)?, contents, None, None, stage)
}

/// Keep the destination name literal and enforce the supplied condition
/// at publication time. The caller must hold its writer lock throughout.
pub fn write_atomic_checked(
    path: &Path,
    contents: &[u8],
    guard: AtomicGuard<'_>,
) -> io::Result<AtomicWriteReceipt> {
    commit(path.to_path_buf(), contents, Some(guard), None, |_| Ok(()))
}

/// Compare filesystem identities, including hard links and aliases on
/// case-insensitive volumes. The prospective second path need not exist.
pub fn same_file(target: &Path, other: &Path) -> io::Result<bool> {
    let metadata = match fs::metadata(other) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let target = fs::metadata(target)?;
        Ok((metadata.dev(), metadata.ino()) == (target.dev(), target.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        same_file::is_same_file(target, other)
    }
}

/// Create an append stream with a complete first record. A failed first
/// write must not consume a rotation slot. Keep the same open descriptor
/// after publication. Durability of subsequent appends is up to the caller.
pub fn create_stream(path: &Path, prefix: &[u8]) -> io::Result<fs::File> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let (mut staged, file) = stage_contents(dir, path, Some(""), prefix)?;
    file.sync_data()?;
    staged.publish(path, Some(AtomicGuard::Missing))?;
    Ok(file)
}

pub(crate) fn temporary_file(dir: &Path, target: &Path) -> io::Result<(Staged, fs::File)> {
    create_temporary(dir, target, "")
}

fn temporary_path(dir: &Path, name: &str, tag: &str) -> PathBuf {
    dir.join(format!(
        ".{name}.{}.{}{tag}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

fn create_temporary(dir: &Path, target: &Path, tag: &str) -> io::Result<(Staged, fs::File)> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    stage_new(dir, target, tag, |path| options.open(path))
}

/// Both create_new and linkat acquire the name exclusively. Only arm
/// cleanup after success, even if a recycled PID encounters a stale name.
fn stage_new<T>(
    dir: &Path,
    target: &Path,
    tag: &str,
    mut acquire: impl FnMut(&Path) -> io::Result<T>,
) -> io::Result<(Staged, T)> {
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?
        .to_string_lossy();
    let mut attempt = 0u32;
    loop {
        let candidate = temporary_path(dir, &name, tag);
        match acquire(&candidate) {
            Ok(value) => return Ok((Staged::new(candidate), value)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 64 => attempt += 1,
            Err(e) => return Err(e),
        }
    }
}

fn stage_contents(
    dir: &Path,
    target: &Path,
    version: Option<&str>,
    contents: &[u8],
) -> io::Result<(Staged, fs::File)> {
    #[cfg(target_os = "linux")]
    if let Some(tag) = version {
        if let Some(pair) = regular::write_unnamed(dir, target, tag, contents)? {
            return Ok(pair);
        }
    }
    let (tmp, mut file) = create_temporary(dir, target, version.unwrap_or_default())?;
    file.write_all(contents)?;
    Ok((tmp, file))
}

fn commit(
    target: PathBuf,
    contents: &[u8],
    guard: Option<AtomicGuard<'_>>,
    version: Option<&str>,
    mut stage: impl FnMut(WriteStage) -> io::Result<()>,
) -> io::Result<AtomicWriteReceipt> {
    let permissions = match fs::symlink_metadata(&target) {
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::other(
                "expected a regular file at the destination",
            ));
        }
        // Windows refuses to replace a read-only destination. Copying
        // its attribute onto a temporary would prevent cleanup as well.
        #[cfg(windows)]
        Ok(meta) if meta.permissions().readonly() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "file is read-only",
            ));
        }
        Ok(meta) => Some(meta.permissions()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    stage(WriteStage::Write)?;
    let (mut tmp, file) = stage_contents(&dir, &target, version, contents)?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    stage(WriteStage::FileSync)?;
    file.sync_all()?;
    drop(file);
    stage(WriteStage::Rename)?;
    tmp.publish(&target, guard)?;
    let directory_sync_error = stage(WriteStage::DirectorySync)
        .and_then(|_| tmp.sync_parent(&dir))
        .err()
        .map(|e| e.to_string());
    Ok(AtomicWriteReceipt {
        replaced: true,
        durable: directory_sync_error.is_none(),
        directory_sync_error,
    })
}

fn resolve_symlink(path: &Path) -> io::Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(path),
        _ => Ok(path.to_path_buf()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect()
    }

    #[test]
    fn replaces_and_creates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.toml");
        write_atomic(&path, "one").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "one");
        write_atomic(&path, "two").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
        assert!(leftovers(dir.path()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn replacement_preserves_existing_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.toml");
        for mode in [0o600, 0o640, 0o750] {
            fs::write(&path, "old").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            write_atomic(&path, "new").unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), "new");
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                mode
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn new_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("device.toml");
        write_atomic(&path, "private configuration").unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    }

    #[test]
    fn a_failed_write_leaves_the_target_and_no_temporary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.toml");
        write_atomic(&path, "kept").unwrap();
        // Renaming a file over a non-empty directory fails after the data
        // is written — the last step, so everything before it ran.
        let blocked = dir.path().join("blocked");
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("x"), "").unwrap();
        assert!(write_atomic(&blocked, "lost").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "kept");
        assert!(
            leftovers(dir.path()).is_empty(),
            "{:?}",
            leftovers(dir.path())
        );
    }

    #[cfg(unix)]
    #[test]
    fn writes_through_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.toml");
        let link = dir.path().join("link.toml");
        fs::write(&real, "old").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_atomic(&link, "new").unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "new");
        assert_eq!(
            fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[cfg(test)]
mod durability_tests {
    use super::*;
    #[test]
    fn every_failure_boundary_reports_its_actual_commit_state() {
        for failing in [
            WriteStage::Write,
            WriteStage::FileSync,
            WriteStage::Rename,
            WriteStage::DirectorySync,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("state.json");
            fs::write(&path, "original").unwrap();
            let result = write_atomic_with(&path, b"replacement", |stage| {
                if stage == failing {
                    Err(io::Error::other(format!("injected {stage:?}")))
                } else {
                    Ok(())
                }
            });
            if failing == WriteStage::DirectorySync {
                let receipt = result.unwrap();
                assert!(receipt.replaced);
                assert!(!receipt.durable);
                assert!(receipt
                    .directory_sync_error
                    .unwrap()
                    .contains("DirectorySync"));
                assert_eq!(fs::read(&path).unwrap(), b"replacement");
            } else {
                assert!(result.is_err());
                assert_eq!(fs::read(&path).unwrap(), b"original");
            }
        }
    }
}
