//! Workspace selection, project lifecycle and durable open-window state.

use super::{access, language_job, resolve_project_name, ProjectName, RunResponse};
use crate::error::ApiError;
use crate::events::{topic, AppEvent, MutationDetail};
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::Json;
use project::{
    default_projects_dir, display_path, load_last_opened, save_last_opened, PouFile,
    ProjectListing, ProjectManifest, ProjectStore, ProjectTree, WorkspacePaths,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use ts_rs::TS;

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ProjectInfo {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct CreateProjectRequest {
    pub name: String,
}

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct OpenProjectRequest {
    pub path: String,
}

pub async fn list_projects() -> Result<Json<Vec<ProjectListing>>, ApiError> {
    language_job(|| Json(scan_projects()))
        .await
        .map_err(ApiError::from)
}

/// One sub-directory in a filesystem-browse listing.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct FsEntry {
    pub name: String,
    pub path: String,
    /// `true` when this directory is itself an IA2 project (contains
    /// `project.toml`), so the UI can offer to open it directly.
    pub is_project: bool,
}

/// A browsable directory: where we are, the parent to go up to, and the
/// child directories. Used by the "Open project" folder picker — a browser
/// can't surface a native OS path dialog, so the local server (which has
/// filesystem access) lists directories for the UI to navigate.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct FsListing {
    pub path: String,
    pub parent: Option<String>,
    /// `true` when `path` itself is an IA2 project directory.
    pub is_project: bool,
    pub entries: Vec<FsEntry>,
}

#[derive(Debug, Deserialize)]
pub struct BrowseQuery {
    /// Absolute directory to list. Empty/missing → the default projects
    /// directory (`~/Documents/IA2`).
    pub path: Option<String>,
}

/// List the sub-directories of `path` (default: the projects dir) for the
/// Open-project folder picker. Directories only — never file contents — and
/// dotfiles are hidden. A non-existent / non-directory path falls back to
/// the projects dir so the picker always lands somewhere sane.
pub async fn fs_browse(Query(q): Query<BrowseQuery>) -> Result<Json<FsListing>, ApiError> {
    language_job(move || Json(browse(q)))
        .await
        .map_err(ApiError::from)
}

fn browse(q: BrowseQuery) -> FsListing {
    let dir = match q.path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => {
            let pb = resolve_user_path(p);
            if pb.is_dir() {
                pb
            } else {
                default_projects_dir()
            }
        }
        None => default_projects_dir(),
    };

    let parent = dir.parent().map(display_path).filter(|s| !s.is_empty());

    let mut entries = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue; // hide dotfiles
            }
            let is_project = p.join("project.toml").is_file();
            entries.push(FsEntry {
                name,
                path: display_path(&p),
                is_project,
            });
        }
    }
    // Project dirs first, then alphabetical.
    entries.sort_by(|a, b| {
        b.is_project
            .cmp(&a.is_project)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    FsListing {
        is_project: dir.join("project.toml").is_file(),
        path: display_path(&dir),
        parent,
        entries,
    }
}

/// Keep filesystem work off Tokio's event loop. A disconnected client
/// cannot release the gate halfway through saving the registry.
async fn change_registry<T: Send + 'static>(
    state: AppState,
    change: impl FnOnce(&AppState) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let gate = state.run_gate.clone().lock_owned().await;
    ia2_engine::background::run(move || {
        let _gate = gate;
        change(&state)
    })
    .await
    .map_err(ApiError::from)?
}

pub async fn create_project(
    State(state): State<AppState>,
    Json(req): Json<CreateProjectRequest>,
) -> Result<Json<ProjectInfo>, ApiError> {
    change_registry(state, move |state| {
        if let Some(existing) = state.projects.lock().get(&req.name) {
            return Err(ApiError::Conflict(format!(
                "project '{}' is already open at '{}'",
                req.name,
                display_path(existing.root())
            )));
        }
        let root = default_projects_dir().join(&req.name);
        let store = ProjectStore::create(root, &req.name)?;
        activate(state, store, |name, path| MutationDetail::ProjectCreated {
            name,
            path,
        })
    })
    .await
}

pub async fn open_project(
    State(state): State<AppState>,
    Json(req): Json<OpenProjectRequest>,
) -> Result<Json<ProjectInfo>, ApiError> {
    change_registry(state, move |state| {
        let store = ProjectStore::open_checked(resolve_user_path(&req.path), |store| {
            state.projects.lock().check_identity(store)
        })?;
        activate(state, store, |name, path| MutationDetail::ProjectOpened {
            name,
            path,
        })
    })
    .await
}

fn activate(
    state: &AppState,
    store: ProjectStore,
    detail: impl FnOnce(String, String) -> MutationDetail,
) -> Result<Json<ProjectInfo>, ApiError> {
    let info = ProjectInfo {
        name: store.name().into(),
        path: display_path(store.root()),
    };
    let root = store.root().to_owned();
    let previous = state.projects.lock().documents(store.name());
    let _exclusive = previous.as_ref().map(|gate| gate.blocking_write());
    state.projects.lock().insert_and_activate(store)?;
    save_open_projects(state);
    save_last_opened(&root);
    state.emit_mutation(
        &info.name,
        topic::PROJECT_META,
        detail(info.name.clone(), info.path.clone()),
    );
    Ok(Json(info))
}

/// Stop the running program if it belongs to `project`, and retire it so a
/// later start waits for its teardown. Another project's run is left alone.
pub(super) fn stop_program_of(state: &AppState, project: &str) -> bool {
    let mut slot = state.program.lock();
    slot.as_ref().is_some_and(|rp| rp.project_name == project) && state.stop_current(&mut slot)
}

pub async fn close_project(
    State(state): State<AppState>,
    project: ProjectName,
    _body: axum::body::Bytes,
) -> Result<Json<RunResponse>, ApiError> {
    change_registry(state, move |state| close(state, &project)).await
}

fn close(state: &AppState, project: &ProjectName) -> Result<Json<RunResponse>, ApiError> {
    let target = resolve_project_name(state, project)?;
    let was_running_for_target = stop_program_of(state, &target);
    let documents = state
        .projects
        .lock()
        .documents(&target)
        .ok_or(ApiError::NoProject)?;
    let _exclusive = documents.blocking_write();
    // Tear down any ssh tunnels attached to this project's edges.
    state.attachments.detach_all_for_project(&target);
    let removed = state.projects.lock().remove(&target);
    if !removed {
        return Err(ApiError::NoProject);
    }
    state.operation_controls.lock().remove(&target);
    state.retain_controls.lock().remove(&target);
    // Preserve another project's telemetry, even after a stop.
    let mut owner = state.telemetry_owner.write();
    if was_running_for_target || owner.as_ref().is_some_and(|run| run.project == target) {
        *owner = None;
        // Bump run_epoch BEFORE clearing caches so any trailing snapshot from
        // the retiring forwarder task is ignored rather than repopulating them.
        state
            .run_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        state.last_snapshot.send_replace(Default::default());
        state.historian.clear();
        *state.alarms.lock() = ia2_engine::monitor::AlarmEngine::default();
        if was_running_for_target {
            let _ = state.event_tx.send(AppEvent::Stopped);
        }
    }
    drop(owner);
    save_open_projects(state);
    state.emit_mutation(target, topic::PROJECT_META, MutationDetail::ProjectClosed);
    Ok(Json(RunResponse { ok: true }))
}

/// GET /api/projects/open — list every project the server currently
/// has open, plus which one is active. Distinct from
/// `/api/projects` (the disk-scan listing); this is the in-memory
/// set the multi-window IDE picks from.
pub async fn list_open_projects(State(state): State<AppState>) -> Json<OpenProjectsList> {
    let guard = state.projects.lock();
    let active = guard.active_name().map(str::to_string);
    let projects = guard
        .iter()
        .map(|store| OpenProjectInfo {
            name: store.name().to_string(),
            path: display_path(store.root()),
        })
        .collect();
    Json(OpenProjectsList { projects, active })
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct OpenProjectInfo {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct OpenProjectsList {
    pub projects: Vec<OpenProjectInfo>,
    /// Server's current "active fallback" project — the one a
    /// header-less request lands on. May be absent if nothing is
    /// open. Frontends with no `?project=` in their URL load this
    /// one by default.
    pub active: Option<String>,
}

pub async fn project_tree(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<ProjectTree>, ApiError> {
    access::inspect_map(
        state,
        project,
        |store| Ok(store.tree_skeleton()?),
        |skel| {
            let pous: Vec<PouFile> = skel
                .pous
                .into_iter()
                .map(|f| PouFile {
                    path: f.path,
                    declarations: ia2_engine::extract_pou_declarations(&f.source, f.language),
                })
                .collect();
            ProjectTree {
                name: skel.name,
                path: skel.path,
                pous,
                pou_folders: skel.pou_folders,
                devices: skel.devices,
                device_folders: skel.device_folders,
                edges: skel.edges,
                edge_folders: skel.edge_folders,
                iomap: skel.iomap,
                tasks: skel.tasks,
            }
        },
    )
    .await
    .map(Json)
}

/// Resolve a user-typed project path into an absolute one. Handles the
/// shapes people actually type in the "Open project" dialog (and that
/// shells don't pre-expand when the path is quoted):
///
/// - leading `~` or `~/...` expands to the user's home directory
/// - a relative path is joined onto the home dir
/// - an already-absolute path passes through untouched
///
/// Leading/trailing whitespace (from copy-paste) is trimmed. We do not
/// canonicalize: the path may not exist yet, and `ProjectStore::open`
/// gives a clearer "no project.toml here" error than a canonicalize
/// failure would.
fn resolve_user_path(raw: &str) -> PathBuf {
    // NOTE: home comes from `project::home_dir()` (→ dirs::home_dir,
    // getpwuid-backed), NOT `$HOME` — a service-manager-launched server
    // (launchd/systemd) may have no `$HOME` in its environment, and the
    // env-var path would make tilde/relative paths silently fail to
    // resolve there.
    let trimmed = raw.trim();
    // Explorer's “Copy as path” includes a pair of quotes. Double quotes
    // are valid filename characters on Unix, so strip them only on Windows.
    #[cfg(windows)]
    let trimmed = trimmed
        .strip_prefix('"')
        .and_then(|path| path.strip_suffix('"'))
        .filter(|path| !path.is_empty())
        .unwrap_or(trimmed);
    if let Some(rest) = trimmed.strip_prefix('~') {
        // `~`, `~/x`, or `~x` (treat `~x` as `~/x` — nobody means a
        // different user's home in this dialog).
        let rest = rest.trim_start_matches(std::path::is_separator);
        if let Some(home) = project::home_dir() {
            return home.join(rest);
        }
    }
    let p = PathBuf::from(trimmed);
    if p.is_absolute() {
        p
    } else if let Some(home) = project::home_dir() {
        // Relative path → anchor to home, where projects live by
        // default (~/Documents/IA2/...). Better than CWD, which for a
        // GUI-launched server is `/`.
        home.join(p)
    } else {
        p
    }
}

/// Write the current set of open projects to disk so a server
/// restart re-opens them. Best-effort — a failure here is logged and
/// swallowed (the server's state is the source of truth at runtime).
///
/// Path: `<projects_dir>/.ia2-open-projects.json`, sibling of the
/// projects so the file travels with the user's workspace.
pub fn save_open_projects(state: &AppState) {
    let path = open_projects_state_path();
    let workspace = WorkspacePaths::current();
    let guard = state.projects.lock();
    let paths = guard
        .iter()
        .map(|store| workspace.record(store.root()))
        .collect();
    let payload = OpenProjectsPersistence {
        paths,
        active: guard.active_name().map(str::to_string),
    };
    drop(guard);
    if let Err(e) = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        project::write_atomic(&path, serde_json::to_vec_pretty(&payload)?)
    })() {
        tracing::warn!(?path, %e, "failed to persist open-projects list");
    }
}

/// Restore the open-projects set saved by `save_open_projects`. Any
/// path that no longer exists on disk is silently dropped — the
/// expected outcome when a user deletes a project directory between
/// sessions.
/// `false` means no registry has ever been saved. Even an empty set is
/// authoritative once present, including when its last project was closed.
pub fn load_open_projects(state: &AppState) -> bool {
    let path = open_projects_state_path();
    let text = match project::SourceReader::default().read(&path) {
        Ok(b) => b,
        Err(project::StoreError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return false
        }
        Err(e) => {
            tracing::warn!(?path, %e, "open-projects file unreadable; starting empty");
            return true;
        }
    };
    let payload: OpenProjectsPersistence = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(?path, %e, "open-projects file is corrupt; starting empty");
            return true;
        }
    };
    let workspace = WorkspacePaths::current();
    let mut guard = state.projects.lock();
    for path in payload.paths {
        let p = workspace.restore(path);
        let opened = ProjectStore::open_checked(p.clone(), |store| guard.check_identity(store));
        if let Err(e) = opened.and_then(|store| guard.insert_and_activate(store)) {
            tracing::warn!(path = %p.display(), %e, "could not re-open project; skipping");
        }
    }
    if let Some(name) = payload.active {
        // `insert_and_activate` left `active` on whichever was
        // restored last. Override with the persisted active so the
        // user lands on the same project they last viewed.
        guard.set_active(&name);
    }
    tracing::info!(open = guard.len(), "restored open projects");
    true
}

fn open_projects_state_path() -> PathBuf {
    default_projects_dir().join(".ia2-open-projects.json")
}

#[derive(Debug, Serialize, Deserialize)]
struct OpenProjectsPersistence {
    paths: Vec<PathBuf>,
    active: Option<String>,
}

/// Walk the default projects dir and surface anything that looks like a
/// project. Also includes the last-opened path if it lives elsewhere.
fn scan_projects() -> Vec<ProjectListing> {
    let last = load_last_opened().and_then(|path| fs::canonicalize(path).ok());
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut include = |path: PathBuf| {
        if seen.insert(path.clone()) {
            if let Some(listing) = listing_for(&path, last.as_deref()) {
                out.push(listing);
            }
        }
    };
    if let Ok(entries) = fs::read_dir(default_projects_dir()) {
        for entry in entries.flatten() {
            if let Ok(path) = fs::canonicalize(entry.path()) {
                include(path);
            }
        }
    }
    if let Some(path) = &last {
        include(path.clone());
    }
    out.sort_by(|a, b| {
        b.is_last_opened
            .cmp(&a.is_last_opened)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn listing_for(path: &Path, last_opened: Option<&Path>) -> Option<ProjectListing> {
    let manifest_path = path.join("project.toml");
    let text = project::SourceReader::default().read(&manifest_path).ok()?;
    let manifest: ProjectManifest = toml::from_str(&text).ok()?;
    Some(ProjectListing {
        name: manifest.name,
        path: display_path(path),
        is_last_opened: last_opened == Some(path),
    })
}

#[cfg(test)]
mod path_resolution_tests;
