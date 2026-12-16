//! A deployment uploads the same private project copy that passed preflight.

use std::path::{Path, PathBuf};

/// Only `prepare` constructs this value. Keeping it alive retains the checked
/// files until the upload finishes (or the request is cancelled).
pub(crate) struct DeploySnapshot {
    directory: tempfile::TempDir,
    has_runtime: bool,
    project_dir: PathBuf,
    /// The alarm-supervision policy this project declares, read by the same
    /// preflight that validated it. The post-restart check compares it with the
    /// policy the edge's runtime reports it is enforcing.
    supervision: project::SupervisionConfig,
}

impl DeploySnapshot {
    pub(crate) const PROJECT: &'static str = "project";
    pub(crate) const RUNTIME: &'static str = "runtime";

    pub(crate) fn prepare(source: &Path) -> Result<Self, String> {
        let directory = tempfile::Builder::new()
            .prefix("ia2-deploy-")
            .tempdir()
            .map_err(|e| format!("creating deploy snapshot: {e}"))?;
        let project_dir = directory.path().join(Self::PROJECT);
        project::ProjectStore::with_snapshot_files(source, || copy_tree(source, &project_dir, 0))
            .map_err(|e| format!("copying deploy snapshot: {e}"))?;
        // The library commit cannot overlap the copy. Validation and upload
        // use these same independent bytes.
        let loaded = ia2_engine::load_edge_project(&project_dir)?;
        #[cfg(not(unix))]
        remove_preflight_lock(&project_dir)
            .map_err(|e| format!("removing deploy snapshot lock: {e}"))?;
        Ok(Self {
            directory,
            has_runtime: false,
            project_dir,
            supervision: loaded.supervision().clone(),
        })
    }

    /// Freeze the selected file under a known tar member name. Resolving
    /// an alias on only the packing side can silently select the old binary.
    pub(crate) fn with_runtime(mut self) -> Result<Self, String> {
        let target = self.root().join(Self::RUNTIME);
        let explicit = std::env::var_os("IA2_RUNTIME_BIN");
        if let Some(path) = explicit {
            let file = Path::new(&path);
            self.has_runtime = stage_runtime(file, &target)
                .map_err(|e| format!("IA2_RUNTIME_BIN {}: {e}", file.display()))?;
            if !self.has_runtime {
                return Err(format!(
                    "IA2_RUNTIME_BIN {} is not an ELF executable",
                    file.display()
                ));
            }
        } else if let Ok(exe) = std::env::current_exe() {
            // The installed sibling wins. A native macOS build is not an
            // edge candidate. In its absence the edge keeps its own runtime.
            let sibling = exe.with_file_name("ia2-runtime");
            let release = exe
                .parent()
                .and_then(Path::parent)
                .map(|dir| dir.join("release/ia2-runtime"));
            for file in std::iter::once(sibling).chain(release) {
                if file.is_file()
                    && stage_runtime(&file, &target)
                        .map_err(|e| format!("reading {}: {e}", file.display()))?
                {
                    self.has_runtime = true;
                    break;
                }
            }
        }
        Ok(self)
    }

    pub(crate) fn root(&self) -> &Path {
        self.directory.path()
    }

    pub(crate) fn runtime_name(&self) -> Option<&'static str> {
        self.has_runtime.then_some(Self::RUNTIME)
    }

    pub(crate) fn supervision(&self) -> &project::SupervisionConfig {
        &self.supervision
    }

    pub(crate) fn project_dir(&self) -> &Path {
        &self.project_dir
    }
}

/// Read through one handle, including when the chosen name is a symlink.
/// Only the private copy is inspected further or sent to tar.
fn stage_runtime(source: &Path, target: &Path) -> std::io::Result<bool> {
    use std::fs::File;
    use std::io::{self, Read, Write};
    let mut file = project::open_regular(
        &source.canonicalize()?,
        std::fs::OpenOptions::new().read(true),
    )?;
    let len = file.metadata()?.len();
    let mut magic = [0; 4];
    if len < 4 {
        return Ok(false);
    }
    file.read_exact(&mut magic)?;
    if &magic != b"\x7fELF" {
        return Ok(false);
    }
    let mut copy = File::create_new(target)?;
    copy.write_all(&magic)?;
    if io::copy(&mut file.take(len - 4), &mut copy)? != len - 4 {
        return Err(io::Error::other(
            "runtime truncated while preparing deployment",
        ));
    }
    check_executable(copy, len)?;
    Ok(true)
}

/// Reject a truncated image before upload. Inspect only ELF and program
/// headers. The edge checks the machine without running the staged code.
fn check_executable(file: std::fs::File, len: u64) -> std::io::Result<()> {
    use std::io::{self, BufReader, Read, Seek, SeekFrom};
    let invalid = || io::Error::other("invalid or truncated ELF executable");
    let mut file = BufReader::new(file);
    file.rewind()?;
    let mut h = [0; 64];
    file.read_exact(&mut h)?;
    if !matches!(h[5], 1 | 2) || h[6] != 1 {
        return Err(invalid());
    }
    let field = |bytes: &[u8]| {
        let mut value = [0u8; 8];
        if h[5] == 1 {
            value[..bytes.len()].copy_from_slice(bytes);
            u64::from_le_bytes(value)
        } else {
            value[8 - bytes.len()..].copy_from_slice(bytes);
            u64::from_be_bytes(value)
        }
    };
    // ET_EXEC or PIE. Read the ELF32 or ELF64 program table.
    let (entry, offset, size, count) = match h[4] {
        1 if field(&h[40..42]) == 52 && field(&h[42..44]) == 32 => {
            (field(&h[24..28]), field(&h[28..32]), 32, field(&h[44..46]))
        }
        2 if field(&h[52..54]) == 64 && field(&h[54..56]) == 56 => {
            (field(&h[24..32]), field(&h[32..40]), 56, field(&h[56..58]))
        }
        _ => return Err(invalid()),
    };
    if !matches!(field(&h[16..18]), 2 | 3)
        || field(&h[18..20]) == 0
        || entry == 0
        || offset > len
        || count * size > len - offset
    {
        return Err(invalid());
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut executable = false;
    let mut ph = [0; 56];
    for _ in 0..count {
        file.read_exact(&mut ph[..size as usize])?;
        let (start, bytes, flags) = if size == 32 {
            (field(&ph[4..8]), field(&ph[16..20]), field(&ph[24..28]))
        } else {
            (field(&ph[8..16]), field(&ph[32..40]), field(&ph[4..8]))
        };
        if start > len || bytes > len - start {
            return Err(invalid());
        }
        // At least one nonempty executable PT_LOAD segment.
        executable |= field(&ph[..4]) == 1 && bytes > 0 && flags & 1 != 0;
    }
    executable.then_some(()).ok_or_else(invalid)
}

#[cfg(not(unix))]
fn remove_preflight_lock(project_dir: &Path) -> std::io::Result<()> {
    // The filtered copy belongs to this snapshot. Opening it for preflight
    // can create a new lock sidecar that would otherwise enter the archive.
    for entry in std::fs::read_dir(project_dir)? {
        let entry = entry?;
        if project::is_library_transaction_artifact(&entry.file_name()) {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path, depth: usize) -> std::io::Result<()> {
    let kind = std::fs::symlink_metadata(source)?.file_type();
    if kind.is_dir() {
        std::fs::create_dir(destination)?;
        let project_root = depth == 0;
        let project_state = depth == 1 && source.file_name().is_some_and(|name| name == "state");
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            let name = entry.file_name();
            if (project_root
                && (project::is_library_transaction_artifact(&name) || name == "retain-state"))
                || (project_state && name == "engineering")
            {
                continue;
            }
            copy_tree(&entry.path(), &destination.join(name), depth + 1)?;
        }
    } else if kind.is_file() {
        std::fs::copy(source, destination)?;
    } else {
        // Keeping symlinks would reopen the mutable-source window at compile
        // or upload time. Do not silently omit or deploy special files either.
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} is a symlink or special file; deploy requires regular files and directories",
                source.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use project::ProjectStore;

    #[test]
    fn local_observations_are_not_deployed_as_edge_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::create(dir.path().join("source"), "source").unwrap();
        std::fs::create_dir_all(store.root().join("state/engineering")).unwrap();
        std::fs::write(
            store.root().join("state/engineering/observations.json"),
            "local evidence",
        )
        .unwrap();
        std::fs::write(
            store.root().join("state/other.json"),
            "preserve unrelated content",
        )
        .unwrap();
        let snapshot = DeploySnapshot::prepare(store.root()).unwrap();
        assert!(!snapshot.project_dir().join("state/engineering").exists());
        assert!(snapshot.project_dir().join("state/other.json").is_file());
    }

    #[test]
    fn edits_after_preflight_cannot_change_the_uploaded_archive() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::create(dir.path().join("source"), "source").unwrap();
        let snapshot = DeploySnapshot::prepare(store.root()).unwrap();
        let checked_source = std::fs::read(snapshot.project_dir().join("pous/main.st")).unwrap();
        store
            .write_pou_source(
                "main",
                "PROGRAM main\nVAR x : INT; END_VAR\nx := ghost;\nEND_PROGRAM",
            )
            .unwrap();
        assert!(ia2_engine::load_edge_project(store.root()).is_err());

        let archive = dir.path().join("upload.tar");
        assert!(std::process::Command::new("tar")
            .args(["-cf"])
            .arg(&archive)
            .arg("-C")
            .arg(snapshot.project_dir().parent().unwrap())
            .arg("project")
            .status()
            .unwrap()
            .success());
        let unpacked = dir.path().join("unpacked");
        std::fs::create_dir(&unpacked).unwrap();
        assert!(std::process::Command::new("tar")
            .arg("-xf")
            .arg(&archive)
            .arg("-C")
            .arg(&unpacked)
            .status()
            .unwrap()
            .success());
        let uploaded = unpacked.join("project");
        assert_eq!(
            std::fs::read(uploaded.join("pous/main.st")).unwrap(),
            checked_source
        );
        assert!(ia2_engine::load_edge_project(&uploaded).is_ok());
    }

    /// The post-restart check compares the edge's reported policy with the one
    /// the project declares; it can only do so if the preflight that already
    /// read the project hands that policy on.
    #[test]
    fn the_snapshot_carries_the_policy_the_project_declares() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::create(dir.path().join("source"), "source").unwrap();
        let snapshot = DeploySnapshot::prepare(store.root()).unwrap();
        assert_eq!(
            snapshot.supervision(),
            &project::SupervisionConfig::default()
        );

        std::fs::write(
            store.root().join("alarms.toml"),
            "[supervision]\non_loss = \"safe_state\"\ngrace_secs = 45\n",
        )
        .unwrap();
        let snapshot = DeploySnapshot::prepare(store.root()).unwrap();
        assert_eq!(
            snapshot.supervision().on_loss,
            project::SupervisionAction::SafeState
        );
        assert_eq!(snapshot.supervision().grace_secs, 45);
    }

    #[test]
    fn invalid_content_never_produces_a_deployable_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::create(dir.path().join("source"), "source").unwrap();
        store
            .write_pou_source("main", "PROGRAM main\nx := ghost;\nEND_PROGRAM")
            .unwrap();
        let error = DeploySnapshot::prepare(store.root()).err().unwrap();
        assert!(error.contains("compiling project"), "{error}");
    }

    #[test]
    fn snapshot_lifetime_is_independent_of_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::create(dir.path().join("source"), "source").unwrap();
        let snapshot = DeploySnapshot::prepare(store.root()).unwrap();
        std::fs::remove_dir_all(store.root()).unwrap();
        let copied = snapshot.project_dir().to_path_buf();
        assert!(ia2_engine::load_edge_project(&copied).is_ok());
        drop(snapshot);
        assert!(!copied.exists(), "temporary snapshot must be cleaned up");
    }

    #[cfg(unix)]
    #[test]
    fn mutable_symlink_targets_are_refused_before_preflight() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::create(dir.path().join("source"), "source").unwrap();
        let original = store.root().join("pous/main.st");
        let target = dir.path().join("linked.st");
        std::fs::rename(&original, &target).unwrap();
        std::os::unix::fs::symlink(&target, &original).unwrap();
        let error = DeploySnapshot::prepare(store.root()).err().unwrap();
        assert!(error.contains("symlink or special file"), "{error}");
    }

    #[test]
    fn library_artifacts_are_excluded_and_pending_recovery_blocks_preflight() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::create(dir.path().join("source"), "source").unwrap();
        let local_state = store.root().join("retain-state");
        std::fs::create_dir(&local_state).unwrap();
        std::fs::write(local_state.join("retain.json"), "private retained data").unwrap();
        let staging = store.root().join(".ia2-library-stage");
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(staging.join("new-0"), "staged bytes").unwrap();
        let snapshot = DeploySnapshot::prepare(store.root()).unwrap();
        assert!(!snapshot.project_dir().join("retain-state").exists());
        assert!(local_state.join("retain.json").is_file());
        assert!(!snapshot.project_dir().join(".ia2-library-stage").exists());
        assert!(!snapshot.project_dir().join(".ia2-library-lock").exists());
        assert!(staging.join("new-0").is_file());
        let active = store.root().join(".ia2-library-import");
        std::fs::create_dir(&active).unwrap();
        let error = DeploySnapshot::prepare(store.root()).err().unwrap();
        assert!(
            error.contains("library import recovery required"),
            "{error}"
        );
    }
}
