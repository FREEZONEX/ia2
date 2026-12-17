use super::*;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

const MAX_CHECKPOINT_BYTES: usize = 64 * 1024 * 1024;

fn read_checkpoint(path: &Path) -> io::Result<Vec<u8>> {
    project::read_regular(path, MAX_CHECKPOINT_BYTES).map_err(|error| {
        if error.kind() == io::ErrorKind::FileTooLarge {
            io::Error::new(io::ErrorKind::InvalidData, "RETAIN file exceeds 64 MiB")
        } else {
            error
        }
    })
}

pub(super) struct Lease {
    path: PathBuf,
    _lock: File,
    expected: Option<project::ContentHash>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self._lock.unlock();
    }
}
impl Lease {
    pub fn acquire(path: &Path) -> Result<Self, String> {
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            Some(_) => Path::new("."),
            None => return Err("RETAIN path needs a parent".into()),
        };
        create_durable_dirs(parent)?;
        let path = fs::canonicalize(parent)
            .map_err(|e| e.to_string())?
            .join(path.file_name().ok_or("RETAIN filename missing")?);
        let lock_path = path.with_extension("lock");
        reject_non_regular(&path)?;
        reject_non_regular(&lock_path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = project::open_regular(&lock_path, &mut options).map_err(|e| e.to_string())?;
        lock.try_lock()
            .map_err(|e| format!("RETAIN writer lock unavailable: {e}"))?;
        Ok(Self {
            path,
            _lock: lock,
            expected: None,
        })
    }
    pub fn read(&mut self) -> Result<Option<Vec<u8>>, String> {
        reject_non_regular(&self.path)?;
        let bytes = match read_checkpoint(&self.path) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.to_string()),
        };
        self.expected = bytes.as_deref().map(project::ContentHash::new);
        Ok(bytes)
    }
    pub fn archive(&self, bytes: &[u8], reason: &str) -> Result<String, String> {
        let parent = self.path.parent().unwrap();
        let dir = parent.join("retain-archive");
        if let Ok(meta) = fs::symlink_metadata(&dir) {
            if !meta.is_dir() {
                return Err("RETAIN archive is not a real directory".into());
            }
        }
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        project::sync_directory(parent).map_err(|e| format!("archive parent sync: {e}"))?;
        let hash = digest(bytes);
        let path = dir.join(format!("{hash}.json"));
        preserve(&path, bytes)?;
        let metadata = serde_json::to_vec_pretty(&serde_json::json!({"source_sha256": hash, "reason": reason, "source_path": self.path, "recorded_at_unix_ms": now_ms()})).map_err(|e| e.to_string())?;
        let note = dir.join(format!("{hash}.metadata.json"));
        if !note.exists() {
            preserve(&note, &metadata)?;
        }
        project::sync_directory(&dir).map_err(|e| format!("archive directory sync: {e}"))?;
        Ok(path.to_string_lossy().into_owned())
    }
    pub fn save(
        &mut self,
        state: &RetainState,
    ) -> Result<(project::AtomicWriteReceipt, String), String> {
        self.save_bytes(codec::encode(state, Vec::new())?.as_bytes())
    }

    pub fn save_bytes(
        &mut self,
        bytes: &[u8],
    ) -> Result<(project::AtomicWriteReceipt, String), String> {
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err("RETAIN checkpoint exceeds 64 MiB".into());
        }
        reject_non_regular(&self.path)?;
        let (receipt, version) =
            project::write_versioned(&self.path, bytes, self.expected.as_ref())
                .map_err(|e| format!("RETAIN checkpoint: {e}"))?;
        let hash = version.hex();
        self.expected = Some(version);
        Ok((receipt, hash))
    }
}
fn reject_non_regular(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => Err(format!("{} is not a regular file", path.display())),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}
// Persist newly created directory entries all the way to an existing parent.
fn create_durable_dirs(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() || path.is_dir() {
        return Ok(());
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    create_durable_dirs(parent)?;
    match fs::create_dir(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => (),
        Err(e) => return Err(e.to_string()),
    }
    let sync_parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    project::sync_directory(sync_parent).map_err(|e| format!("state directory creation sync: {e}"))
}

fn preserve(path: &Path, bytes: &[u8]) -> Result<(), String> {
    reject_non_regular(path)?;
    if path.exists() {
        if read_checkpoint(path).map_err(|e| e.to_string())? != bytes {
            return Err("archive name exists with different bytes; original preserved".into());
        }
        // FlushFileBuffers requires a writable handle on Windows.
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        options.write(true);
        return project::open_regular(path, &mut options)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string());
    }
    let receipt = project::write_atomic_checked(path, bytes, project::AtomicGuard::Missing)
        .map_err(|e| e.to_string())?;
    if let Some(error) = receipt.directory_sync_error {
        return Err(format!("archive directory sync: {error}"));
    }
    Ok(())
}

pub(super) struct Prepared {
    pub result: RecoveryResult,
    pub restored: Restored,
    pub lease: Option<Lease>,
}
pub(super) fn prepare(path: Option<&Path>, policy: &RetainPolicy, plan: &Plan) -> Prepared {
    let failure = |kind, reason| Prepared {
        result: RecoveryResult::new(kind, false, reason),
        restored: Vec::new(),
        lease: None,
    };
    let Some(path) = path else {
        return if policy.required.is_empty() {
            Prepared {
                result: RecoveryResult::new(
                    RecoveryKind::Disabled,
                    true,
                    "ephemeral run; no RETAIN storage",
                ),
                restored: Vec::new(),
                lease: None,
            }
        } else {
            failure(
                RecoveryKind::ConfigurationError,
                "required RETAIN data needs persistent storage".into(),
            )
        };
    };
    if plan.entries.is_empty() {
        return Prepared {
            result: RecoveryResult::new(
                RecoveryKind::Disabled,
                true,
                "no retained scalar declarations; existing file untouched",
            ),
            restored: Vec::new(),
            lease: None,
        };
    }
    if policy.project_id.is_none() {
        return failure(RecoveryKind::ConfigurationError, "persistent RETAIN requires an explicit project.toml [retain].project_id; legacy files are not automatically claimed".into());
    }
    let mut lease = match Lease::acquire(path) {
        Ok(l) => l,
        Err(e) => {
            let kind = if e.contains("lock unavailable") {
                RecoveryKind::WriterBusy
            } else {
                RecoveryKind::ReadFailed
            };
            return failure(kind, e);
        }
    };
    let bytes = match lease.read() {
        Ok(b) => b,
        Err(e) => return failure(RecoveryKind::ReadFailed, e),
    };
    let mut result = RecoveryResult::new(RecoveryKind::FirstStart, false, "no RETAIN checkpoint");
    let mut restored = Vec::new();
    if let Some(bytes) = &bytes {
        result.source_sha256 = lease.expected.as_ref().map(project::ContentHash::hex);
        let decoded = codec::decode(bytes).and_then(|snapshot| {
            let values = compare_layouts(&snapshot, &plan.initial, policy)?;
            Ok((snapshot, values))
        });
        match decoded {
            Ok((old, values)) => {
                result.kind = RecoveryKind::Restored;
                result.admitted = true;
                result.reason = "identity and scalar layouts compatible".into();
                result.restored = values.restored;
                result.removed = values.removed;
                result.initialized = values.initialized;
                restored = values
                    .values
                    .into_iter()
                    .map(|(index, bits)| (plan.entries[plan.wire_order[index]], bits))
                    .collect();
                result.resolution = old.resolution;
                if old.data_generation == 0 {
                    if let Some(origin) = &result.resolution {
                        result.kind = match origin.action {
                            ResolutionAction::Migrate => RecoveryKind::Migrated,
                            _ => RecoveryKind::ColdStart,
                        };
                        result.reason = format!(
                            "explicit {:?} checkpoint recovered; source {}",
                            origin.action, origin.source_sha256
                        );
                    }
                }
            }
            Err((kind, reason)) => {
                result.kind = kind;
                result.reason = reason;
            }
        }
        // Protect the complete source before ANY new checkpoint, including
        // compatible upgrades that drop variables needed by rollback.
        match lease.archive(bytes, &result.reason) {
            Ok(path) => result.archive_path = Some(path),
            Err(e) => {
                result.source_kind = result.kind;
                result.kind = RecoveryKind::ProtectionFailed;
                result.reason = e;
                result.admitted = false;
                return Prepared {
                    result,
                    restored: Vec::new(),
                    lease: None,
                };
            }
        }
        if let (true, Some(version)) = (result.admitted, &lease.expected) {
            project::discard_interrupted_writes(&lease.path, version, MAX_CHECKPOINT_BYTES as u64);
        }
    }
    result.source_kind = result.kind;
    if bytes.is_none() {
        if let Some(first) = policy.required.first() {
            result.reason = if policy.required.len() == 1 {
                format!("required RETAIN data missing: {first}")
            } else {
                format!("{} required RETAIN keys missing, starting with {first}. See retain.policy.required", policy.required.len())
            };
        }
    }
    if !result.admitted
        && policy.required.is_empty()
        && result
            .kind
            .cold_condition()
            .is_some_and(|c| policy.allow_cold_start.contains(&c))
    {
        result.admitted = true;
        if result.kind != RecoveryKind::FirstStart {
            result.kind = RecoveryKind::ColdStart;
        }
    }
    if result.restored.is_empty() && result.initialized.is_empty() {
        result.initialized = plan.initial.vars.keys().cloned().collect();
    }
    result.writes_enabled = result.admitted;
    if result.admitted {
        Prepared {
            result,
            restored,
            lease: Some(lease),
        }
    } else {
        Prepared {
            result,
            restored: Vec::new(),
            lease: None,
        }
    }
}
pub(super) fn resolve(
    path: Option<&Path>,
    policy: &RetainPolicy,
    plan: &Plan,
    request: &ResolveRequest,
) -> Result<ResolveResult, String> {
    let path = path.ok_or("no RETAIN storage")?;
    if policy.project_id.is_none() {
        return Err("configure project_id before resolving RETAIN".into());
    }
    let mut lease = Lease::acquire(path)?;
    let bytes = lease.read()?.unwrap_or_default();
    let hash = digest(&bytes);
    if hash != request.expected_source_sha256 {
        return Err("RETAIN source changed; re-read its SHA256 before resolving".into());
    }
    let selected = if let Some(selected_hash) = &request.migration_source_sha256 {
        if request.action != ResolutionAction::Migrate {
            return Err("migration_source_sha256 is only valid for migration".into());
        }
        if selected_hash.len() != 64 || !selected_hash.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("invalid archived source SHA256".into());
        }
        let dir = lease.path.parent().unwrap().join("retain-archive");
        if !fs::symlink_metadata(&dir)
            .map_err(|e| e.to_string())?
            .is_dir()
        {
            return Err("archive directory is not a real directory".into());
        }
        let selected_path = dir.join(format!("{}.json", selected_hash.to_lowercase()));
        reject_non_regular(&selected_path)?;
        let selected = read_checkpoint(&selected_path).map_err(|e| e.to_string())?;
        if digest(&selected) != selected_hash.to_lowercase() {
            return Err("archived source SHA256 mismatch".into());
        }
        std::borrow::Cow::Owned(selected)
    } else {
        std::borrow::Cow::Borrowed(bytes.as_slice())
    };
    let mut state = match request.action {
        ResolutionAction::Migrate => codec::migrate(&selected, request, plan, policy)?,
        ResolutionAction::ColdStart | ResolutionAction::Discard => {
            if !policy.required.is_empty() && !request.initialize_required {
                return Err("initializing required data needs initialize_required=true".into());
            }
            if !request.rules.is_empty() {
                return Err("cold start/discard does not accept migration rules".into());
            }
            plan.initial.clone()
        }
    };
    let source_sha256 = request
        .migration_source_sha256
        .as_ref()
        .map_or_else(|| hash.clone(), |selected| selected.to_ascii_lowercase());
    state.resolution = Some(ResolutionEvidence {
        action: request.action,
        source_sha256: source_sha256.clone(),
        replaced_source_sha256: Some(hash.clone()),
    });
    state.saved_at_unix_ms = now_ms();
    let preserved_current_path = lease.archive(
        &bytes,
        &format!("replaced by explicit {:?}", request.action),
    )?;
    let archive_path = if source_sha256 == hash {
        preserved_current_path.clone()
    } else {
        lease.archive(
            &selected,
            &format!("source of explicit {:?}", request.action),
        )?
    };
    let (receipt, checkpoint_sha256) = lease.save(&state)?;
    Ok(ResolveResult {
        replaced_source_sha256: hash,
        preserved_current_path,
        action: request.action,
        source_sha256,
        archive_path,
        checkpoint_sha256,
        receipt,
        restart_required: true,
    })
}
