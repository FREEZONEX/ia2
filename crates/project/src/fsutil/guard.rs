//! Commit a private, fully synced file. For a checked replacement keep
//! the displaced file until its contents have actually been verified.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Neither path is disposable on failure. Only cooperative writers are
/// covered on platforms without a no-replace rename primitive.
pub(crate) fn move_new(source: &Path, target: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        renameat_with(CWD, source, CWD, target, RenameFlags::NOREPLACE)?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        match fs::symlink_metadata(target) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::rename(source, target),
            Err(e) => Err(e),
            Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        }
    }
}

pub enum AtomicGuard<'a> {
    /// Publish unconditionally at the literal path. Never follow the last
    /// component through a symbolic link.
    Replace,
    /// Creation must fail if the name was claimed during staging.
    Missing,
    /// Check the destination immediately before publication. On Linux
    /// and macOS check the file actually displaced by the exchange too.
    Matches(&'a dyn Fn(&Path) -> io::Result<()>),
}

pub(crate) struct Staged {
    path: PathBuf,
    cleanup: bool,
}

impl Drop for Staged {
    fn drop(&mut self) {
        if self.cleanup {
            if let Err(e) = fs::remove_file(&self.path) {
                tracing::warn!(path = %self.path.display(), error = %e, "temporary file cleanup failed");
            }
        }
    }
}

impl Staged {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            cleanup: true,
        }
    }

    pub(crate) fn publish(
        &mut self,
        target: &Path,
        guard: Option<AtomicGuard<'_>>,
    ) -> io::Result<()> {
        match guard {
            None | Some(AtomicGuard::Replace) => self.replace(target),
            Some(AtomicGuard::Missing) => self.create(target),
            Some(AtomicGuard::Matches(check)) => {
                check(target)?;
                self.exchange_checked(target, check)
            }
        }
    }

    fn replace(&mut self, target: &Path) -> io::Result<()> {
        fs::rename(&self.path, target)?;
        self.cleanup = false;
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn create(&mut self, target: &Path) -> io::Result<()> {
        fs::hard_link(&self.path, target)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn exchange_checked(
        &mut self,
        target: &Path,
        _check: &dyn Fn(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        // Only cooperative writers are covered on platforms without exchange.
        self.replace(target)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Staged {
    fn create(&mut self, target: &Path) -> io::Result<()> {
        move_new(&self.path, target)?;
        self.cleanup = false;
        Ok(())
    }

    fn exchange_checked(
        &mut self,
        target: &Path,
        check: &dyn Fn(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        use std::os::unix::fs::MetadataExt;

        let staged = fs::symlink_metadata(&self.path)?;
        let ours = |p: &Path| {
            fs::symlink_metadata(p)
                .is_ok_and(|m| m.dev() == staged.dev() && m.ino() == staged.ino())
        };
        let swap = || renameat_with(CWD, &self.path, CWD, target, RenameFlags::EXCHANGE);
        swap()?;
        // The temporary name now refers to the old destination. Even a
        // panic in the verifier must not delete unrecognized contents.
        self.cleanup = false;
        if let Err(conflict) = check(&self.path) {
            // A non-cooperating writer can race the precondition. Restore
            // its file only while the destination still names our inode.
            let restored = ours(target) && swap().is_ok() && ours(&self.path);
            self.cleanup = restored;
            let synced = fs::File::open(target.parent().unwrap_or(Path::new(".")))
                .and_then(|dir| dir.sync_all());
            if !restored {
                return Err(io::Error::other(format!(
                    "{conflict}, concurrent change preserved at {}, check both files before recovery",
                    self.path.display()
                )));
            }
            synced
                .map_err(|e| io::Error::other(format!("{conflict}, rollback sync failed: {e}")))?;
            return Err(conflict);
        }
        self.cleanup = true;
        Ok(())
    }
}
