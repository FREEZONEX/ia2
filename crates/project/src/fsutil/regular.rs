//! Keep the checked descriptor through the read. On Unix a final symlink
//! or FIFO swapped in after a path check cannot redirect or stall the open.
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::path::Path;

/// For reads or creation of advisory lock files. Never pass truncating
/// options: descriptor validation necessarily follows the open.
pub fn open_regular(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    let invalid = || io::Error::new(ErrorKind::InvalidInput, "expected a regular file");
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => return Err(invalid()),
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid());
    }
    Ok(file)
}

pub fn read_regular(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    read_limited(open_regular(path, OpenOptions::new().read(true))?, limit)
}

/// Reject sparse oversize files before allocation and enforce the same
/// bound on bytes actually read in case the file grew after the stat.
pub(crate) fn read_limited(file: File, limit: usize) -> io::Result<Vec<u8>> {
    let too_large = || {
        io::Error::new(
            ErrorKind::FileTooLarge,
            format!("file exceeds {limit} bytes"),
        )
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    let len = metadata.len();
    if len > limit as u64 {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(too_large());
    }
    Ok(bytes)
}

/// Stream serialized data and file reads through the same digest.
#[derive(Default)]
struct HashWriter(Sha256, u64);

impl io::Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        self.1 += bytes.len() as u64;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// SHA-256 and length of one complete read. Rechecking a large checkpoint
/// streams the displaced file without allocating another checkpoint buffer.
#[derive(Debug, PartialEq, Eq)]
pub struct ContentHash {
    digest: sha2::digest::Output<Sha256>,
    length: u64,
}

impl ContentHash {
    pub fn new(bytes: &[u8]) -> Self {
        Self::prefixed(&[], bytes)
    }

    pub(crate) fn prefixed(prefix: &[u8], bytes: &[u8]) -> Self {
        Self {
            digest: Sha256::new()
                .chain_update(prefix)
                .chain_update(bytes)
                .finalize(),
            length: bytes.len() as u64,
        }
    }

    /// Hash the exact compact JSON representation without allocating it.
    pub fn json<T: serde::Serialize + ?Sized>(value: &T) -> serde_json::Result<Self> {
        let mut output = HashWriter::default();
        serde_json::to_writer(&mut output, value)?;
        Ok(Self {
            digest: output.0.finalize(),
            length: output.1,
        })
    }

    pub fn hex(&self) -> String {
        hex::encode(self.digest)
    }

    pub(crate) fn check(&self, path: &Path, prefix: &[u8]) -> io::Result<()> {
        let changed =
            || io::Error::new(ErrorKind::AlreadyExists, "file changed outside its writer");
        let file = open_regular(path, OpenOptions::new().read(true)).map_err(|e| {
            if e.kind() == ErrorKind::InvalidInput {
                changed()
            } else {
                e
            }
        })?;
        if file.metadata()?.len() != self.length {
            return Err(changed());
        }
        if Self::read(file, self.length, prefix)? != *self {
            return Err(changed());
        }
        Ok(())
    }

    fn read(file: File, length: u64, prefix: &[u8]) -> io::Result<Self> {
        // One extra byte detects growth during the check. A BufReader
        // lets io::copy transfer large files in 128 KiB chunks.
        let bound = length.saturating_add(1);
        let mut reader =
            io::BufReader::with_capacity(bound.min(128 * 1024) as usize, file.take(bound));
        let mut hash = HashWriter(Sha256::new().chain_update(prefix), 0);
        if io::copy(&mut reader, &mut hash)? != length {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                "file changed outside its writer",
            ));
        }
        Ok(Self {
            digest: hash.0.finalize(),
            length,
        })
    }
}

/// An exchange leaves one of two files at the temporary name. Record
/// both digests in one order-independent fingerprint. A PID, an age or
/// even a valid checkpoint on its own cannot identify a disposable file.
fn pair_tag(a: &ContentHash, b: &ContentHash) -> String {
    let (lo, hi) = if a.digest < b.digest { (a, b) } else { (b, a) };
    format!(
        ".ia2-{}",
        ContentHash::prefixed(&lo.digest, &hi.digest).hex()
    )
}

/// Carry the intended digest as well as a commitment to the previous
/// version. An interrupted exclusive create can then be identified even
/// before its first write. The direction matters for an empty file.
fn stage_tag(previous: &ContentHash, planned: &str) -> String {
    let seal = ContentHash::prefixed(&previous.digest, planned.as_bytes()).hex();
    format!(".ia2-v2-{planned}-{seal}")
}

fn matches_stage(tag: &str, current: &ContentHash, other: &ContentHash) -> bool {
    if current.length == 0 {
        return false;
    }
    let Some(v2) = tag.strip_prefix(".ia2-v2-") else {
        return other.length != 0 && tag == pair_tag(current, other);
    };
    let Some((planned, _)) = v2.split_once('-') else {
        return false;
    };
    if planned == ContentHash::new(&[]).hex() {
        return false;
    }
    if planned == current.hex() {
        // The target has been installed. Keep a displaced empty file:
        // it could have been supplied by an external writer.
        other.length != 0 && other != current && tag == stage_tag(other, planned)
    } else {
        (other.length == 0 || planned == other.hex()) && tag == stage_tag(current, planned)
    }
}

fn interrupted_tag<'a>(file: &'a str, prefix: &str) -> Option<&'a str> {
    let suffix = file.strip_prefix(prefix)?.strip_suffix(".tmp")?;
    let (id, hash) = suffix.split_once(".ia2-")?;
    let (pid, seq) = id.split_once('.')?;
    pid.parse::<u32>().ok()?;
    seq.parse::<u64>().ok()?;
    let digest = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let v2 = hash.strip_prefix("v2-").and_then(|s| s.split_once('-'));
    (digest(hash) || v2.is_some_and(|(a, b)| digest(a) && digest(b))).then_some(&suffix[id.len()..])
}

/// Call only under the lifetime writer lock, after admitting the current
/// version. Never recover live state from a temporary. Bound the work
/// even if the state directory also contains old or unrelated files.
pub fn discard_interrupted_writes(path: &Path, current: &ContentHash, limit: u64) {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return;
    }
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let prefix = format!(".{name}.");
    let mut budget = limit.saturating_mul(2);
    let mut candidates = 0;
    for entry in entries.take(4096).flatten() {
        let file = entry.file_name();
        let Some(tag) = file.to_str().and_then(|s| interrupted_tag(s, &prefix)) else {
            continue;
        };
        let original = entry.path();
        let Ok(meta) = fs::symlink_metadata(&original) else {
            continue;
        };
        if !meta.is_file()
            || meta.len() > limit
            || meta.len() > budget
            || (meta.len() == 0 && !tag.starts_with(".ia2-v2-"))
        {
            continue;
        }
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
            continue;
        }
        candidates += 1;
        if candidates > 8 {
            break;
        }
        budget -= meta.len();
        let Ok(file) = open_regular(&original, OpenOptions::new().read(true)) else {
            continue;
        };
        let Ok(other) = ContentHash::read(file, meta.len(), &[]) else {
            continue;
        };
        if !matches_stage(tag, current, &other) {
            continue;
        }

        // Claim a fresh name without overwriting anything, then verify
        // both files again. On conflict leave the actual bytes available.
        let claimed = super::temporary_path(dir, name, tag);
        if claimed == original || super::move_new(&original, &claimed).is_err() {
            continue;
        }
        let cleanup = (|| {
            current.check(path, &[])?;
            other.check(&claimed, &[])?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let now = fs::symlink_metadata(&claimed)?;
                if now.dev() != meta.dev() || now.ino() != meta.ino() || now.nlink() != 1 {
                    return Err(io::Error::other("staging file identity changed"));
                }
            }
            fs::remove_file(&claimed)
        })();
        if let Err(error) = cleanup {
            if let Err(restore) = super::move_new(&claimed, &original) {
                tracing::warn!(path = %claimed.display(), %error, %restore, "inspect interrupted write");
            }
        }
    }
}

/// Until every byte is written, a killed writer leaves no directory entry.
/// Link the complete inode under the usual private name *before* syncing
/// it. Publication and displaced-file verification remain identical.
#[cfg(target_os = "linux")]
pub(super) fn write_unnamed(
    dir: &Path,
    target: &Path,
    tag: &str,
    bytes: &[u8],
) -> io::Result<Option<(super::Staged, File)>> {
    use rustix::fs::{linkat, openat, AtFlags, Mode, OFlags, CWD};
    use std::io::Write;
    use std::os::fd::AsRawFd;

    // Old kernels, filesystems without O_TMPFILE, and sandboxes without
    // procfs can still use create_new. Never mask a failed write or sync.
    let unavailable = |code| {
        matches!(
            code,
            libc::EOPNOTSUPP
                | libc::EISDIR
                | libc::EINVAL
                | libc::ENOSYS
                | libc::ENOENT
                | libc::ENOTDIR
                | libc::EACCES
                | libc::EPERM
                | libc::EXDEV
        )
    };
    let flags = OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC;
    let mut file = match openat(CWD, dir, flags, Mode::RUSR | Mode::WUSR) {
        Ok(fd) => File::from(fd),
        Err(e) if unavailable(e.raw_os_error()) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    file.write_all(bytes)?;
    // Following our own live descriptor also works for an unprivileged
    // service account without CAP_DAC_READ_SEARCH.
    let fd_path = format!("/proc/self/fd/{}", file.as_raw_fd());
    let link = super::stage_new(dir, target, tag, |name| {
        linkat(CWD, fd_path.as_str(), CWD, name, AtFlags::SYMLINK_FOLLOW).map_err(Into::into)
    });
    match link {
        Ok((tmp, ())) => Ok(Some((tmp, file))),
        Err(e) if e.raw_os_error().is_some_and(unavailable) => Ok(None),
        Err(e) => Err(e),
    }
}

/// A state file read under a lifetime writer lease. A missing preimage
/// authorizes creation only. Return the installed revision even when
/// directory sync fails, and report durability separately.
pub fn write_versioned(
    path: &Path,
    bytes: &[u8],
    expected: Option<&ContentHash>,
) -> io::Result<(super::AtomicWriteReceipt, ContentHash)> {
    use super::AtomicGuard;
    let check;
    let guard = match expected {
        Some(previous) => {
            check = |at: &Path| previous.check(at, &[]);
            AtomicGuard::Matches(&check)
        }
        None => AtomicGuard::Missing,
    };
    let installed = ContentHash::new(bytes);
    // Keep room for the PID, sequence and suffix in one 255-byte component.
    let name = path.file_name().and_then(|n| n.to_str());
    let tag = match (expected, name) {
        (Some(previous), Some(n))
            if n.len() <= 76
                && previous.length != 0
                && !bytes.is_empty()
                && *previous != installed =>
        {
            stage_tag(previous, &installed.hex())
        }
        (Some(previous), Some(n)) if n.len() <= 140 => pair_tag(previous, &installed),
        _ => String::new(),
    };
    let receipt = super::commit(path.to_path_buf(), bytes, Some(guard), Some(&tag), |_| {
        Ok(())
    })?;
    Ok((receipt, installed))
}
