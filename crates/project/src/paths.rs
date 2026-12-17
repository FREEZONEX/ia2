use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Brand directory name used inside `~/Documents/` and the per-user
/// config dir. Single source of truth so changing it here updates
/// both the projects root and the state file location.
const BRAND_DIR: &str = "IA2";

/// Legacy directory name from the project's pre-IA2 working title.
/// Migrated on first run via [`migrate_legacy_dirs`]; kept here so
/// existing dev installs don't lose their projects or last-opened
/// state.
const LEGACY_BRAND_DIR: &str = "controlsoftware";

/// Keep canonical paths for file operations and persisted identity. Show
/// the ordinary drive/UNC form only when it round-trips through Win32.
pub fn display_path(path: &Path) -> String {
    #[cfg(windows)]
    if let Some(display) = ordinary_path(path) {
        return display;
    }
    path.to_string_lossy().into_owned()
}

#[cfg(windows)]
fn ordinary_path(path: &Path) -> Option<String> {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Foundation::MAX_PATH;

    let rest = path.to_str()?.strip_prefix(r"\\?\")?;
    let mut components = path.components();
    let Component::Prefix(prefix) = components.next()? else {
        return None;
    };
    let display = match prefix.kind() {
        Prefix::VerbatimDisk(_) => rest.to_owned(),
        Prefix::VerbatimUNC(..) => format!(r"\\{}", rest.strip_prefix(r"UNC\")?),
        _ => return None,
    };
    // MAX_PATH includes the terminating NUL. A device name or a trailing
    // dot can resolve to a different object without the extended prefix.
    if display.encode_utf16().count() >= MAX_PATH as usize {
        return None;
    }
    components
        .all(|part| match part {
            Component::RootDir => true,
            Component::Normal(s) => s.to_str().is_some_and(windows_name),
            _ => false,
        })
        .then_some(display)
}

/// Windows resolves device names even with an extension. A name like
/// "CON.st" or a folder ending in "." cannot be edited normally in Explorer.
#[cfg(windows)]
pub(crate) fn windows_name(name: &str) -> bool {
    if name.ends_with([' ', '.'])
        || name.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
        || name.chars().any(|c| c < ' ')
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !matches!(
        stem.strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT")),
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

/// A portable build or test may supply its own workspace. In particular
/// Windows Known Folders ignore HOME, USERPROFILE and the XDG variables.
/// Keep settings, discovery and relative project paths in the same tree.
fn portable_home() -> Option<PathBuf> {
    std::env::var_os("IA2_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Project roots in the two startup files. A copied portable workspace
/// must reopen its own files even when the old installation still exists.
/// Paths to external projects and pre-existing absolute records stay absolute.
pub struct WorkspacePaths(Option<PathBuf>);

impl WorkspacePaths {
    pub fn current() -> Self {
        Self(portable_home().and_then(|home| home.canonicalize().ok()))
    }

    pub fn record(&self, root: &Path) -> PathBuf {
        self.0
            .as_ref()
            .and_then(|base| root.strip_prefix(base).ok())
            .filter(|relative| !relative.as_os_str().is_empty())
            .unwrap_or(root)
            .to_owned()
    }

    pub fn restore(&self, path: PathBuf) -> PathBuf {
        match &self.0 {
            Some(base) if path.is_relative() => base.join(path),
            _ => path,
        }
    }
}

/// Default directory where new projects are created.
///
/// Resolves to `~/Documents/IA2/` on macOS,
/// `$XDG_DOCUMENTS_DIR/IA2/` on Linux,
/// `~/Documents/IA2/` on Windows. Falls back to `./projects/`
/// only if the platform's documents dir can't be located.
pub fn default_projects_dir() -> PathBuf {
    if let Some(home) = portable_home() {
        return home.join("projects");
    }
    dirs::document_dir()
        .map(|d| d.join(BRAND_DIR))
        .unwrap_or_else(|| PathBuf::from("./projects"))
}

/// The current user's home directory, resolved robustly.
///
/// We deliberately go through `dirs::home_dir()` (which falls back to
/// `getpwuid` on macOS) rather than reading `$HOME` directly: a macOS
/// app launched from Finder / `open` / launchd does NOT inherit the
/// shell's `$HOME`, so `std::env::var("HOME")` returns `None` there.
/// `dirs` is what `default_projects_dir` already relies on, which is
/// why project discovery works in the desktop app — path expansion
/// must use the same source or it'll silently fail in the GUI.
pub fn home_dir() -> Option<PathBuf> {
    portable_home().or_else(dirs::home_dir)
}

/// Path to the persisted "last opened project" state file. Lives under the
/// platform's per-user config dir.
pub fn default_state_path() -> PathBuf {
    if let Some(home) = portable_home() {
        return home.join("config/state.toml");
    }
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join(BRAND_DIR).join("state.toml")
}

/// One-time migration: if the new IA2 directories don't exist but
/// the legacy `controlsoftware/` ones do, rename them in place. Idem-
/// potent and silent — log warnings on errors but never fail startup.
///
/// We do this rather than supporting both paths because:
///   - Two paths means two truths; users will get confused which one
///     is "real" when they move files manually.
///   - Renaming is atomic, fast, and preserves all timestamps.
///   - When the legacy directory doesn't exist, this is a no-op.
pub fn migrate_legacy_dirs() {
    if portable_home().is_some() {
        return;
    }
    if let Some(docs) = dirs::document_dir() {
        let new_dir = docs.join(BRAND_DIR);
        let old_dir = docs.join(LEGACY_BRAND_DIR);
        if !new_dir.exists() && old_dir.exists() {
            match fs::rename(&old_dir, &new_dir) {
                Ok(()) => tracing::info!(
                    from = %old_dir.display(),
                    to = %new_dir.display(),
                    "migrated legacy projects directory"
                ),
                Err(e) => tracing::warn!(
                    from = %old_dir.display(),
                    %e,
                    "failed to migrate legacy projects directory"
                ),
            }
        }
    }
    if let Some(cfg) = dirs::config_dir() {
        let new_dir = cfg.join(BRAND_DIR);
        let old_dir = cfg.join(LEGACY_BRAND_DIR);
        if !new_dir.exists() && old_dir.exists() {
            if let Err(e) = fs::rename(&old_dir, &new_dir) {
                tracing::warn!(
                    from = %old_dir.display(),
                    %e,
                    "failed to migrate legacy config dir"
                );
            }
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AppState {
    last_opened: Option<PathBuf>,
}

/// Read the most recently opened project path, if any. Silently treats
/// missing or corrupt state files as "no last opened" — startup should
/// not fail on a bad state file.
pub fn load_last_opened() -> Option<PathBuf> {
    let path = default_state_path();
    let text = crate::SourceReader::default().read(&path).ok()?;
    let state: AppState = toml::from_str(&text).ok()?;
    state
        .last_opened
        .map(|p| WorkspacePaths::current().restore(p))
}

/// Persist the most recently opened project path. Creates the parent
/// config directory as needed; logs and swallows any I/O error.
pub fn save_last_opened(project_path: &Path) {
    let state_path = default_state_path();
    if let Some(parent) = state_path.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            tracing::warn!(?parent, %e, "failed to create state dir");
            return;
        }
    }
    let state = AppState {
        last_opened: Some(WorkspacePaths::current().record(project_path)),
    };
    match toml::to_string(&state) {
        Ok(text) => {
            if let Err(e) = crate::fsutil::write_atomic(&state_path, text) {
                tracing::warn!(?state_path, %e, "failed to write state file");
            }
        }
        Err(e) => tracing::warn!(%e, "failed to serialize app state"),
    }
}
