//! The registry lock protects names, window order and selection only.
//! Each open has a separate queue for document I/O. A long edit on one
//! project must not prevent another project from reporting its status.

use std::sync::Arc;

use project::ProjectStore;
use tokio::sync::RwLock;

use crate::error::ApiError;

#[derive(Clone)]
pub struct ProjectSession {
    pub store: ProjectStore,
    pub documents: Arc<RwLock<()>>,
}

#[derive(Default)]
pub struct ProjectRegistry {
    open: Vec<ProjectSession>,
    active: Option<String>,
}

impl ProjectRegistry {
    /// Look up a project by name. Returns `None` if no such project
    /// is open in this server.
    pub fn get(&self, name: &str) -> Option<&ProjectStore> {
        self.iter().find(|p| p.name() == name)
    }

    /// Selecting a named project also updates the headerless fallback.
    pub fn select(&mut self, name: Option<&str>) -> Result<ProjectSession, ApiError> {
        let selected = name.or(self.active.as_deref()).ok_or(ApiError::NoProject)?;
        let session = self
            .open
            .iter()
            .find(|p| p.store.name() == selected)
            .ok_or_else(|| {
                ApiError::BadRequest(format!("project '{selected}' is not open on this server"))
            })?;
        if let Some(name) = name {
            self.active = Some(name.to_owned());
        }
        Ok(session.clone())
    }

    /// Callers must release the registry before waiting on this lock.
    pub fn documents(&self, name: &str) -> Option<Arc<RwLock<()>>> {
        self.open
            .iter()
            .find(|p| p.store.name() == name)
            .map(|p| p.documents.clone())
    }

    /// Only the original open can authorize an operation completed off-lock.
    pub fn check_open(&self, pinned: &ProjectStore) -> Result<(), ApiError> {
        let current = self.get(pinned.name()).ok_or(ApiError::NoProject)?;
        if !current.same_open(pinned) {
            return Err(ApiError::Conflict("project reopened during request".into()));
        }
        Ok(())
    }

    /// Currently-active project (the default target when an HTTP
    /// request doesn't specify one). `None` until at least one
    /// project is opened.
    pub fn active(&self) -> Option<&ProjectStore> {
        self.active.as_deref().and_then(|n| self.get(n))
    }

    /// Name of the active project, if any.
    pub fn active_name(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// Project names are selectors on every API, including the live write
    /// endpoints. A second directory cannot borrow a name, or vice versa.
    pub fn check_identity(&self, store: &ProjectStore) -> Result<(), project::StoreError> {
        for existing in self.iter() {
            let same_name = store.name() == existing.name();
            let same_root = store.root() == existing.root();
            if same_name != same_root {
                return Err(project::StoreError::ProjectConflict(format!(
                    "project '{}' at '{}' conflicts with open project '{}' at '{}'. Close it before switching directories or names",
                    store.name(), store.root().display(), existing.name(), existing.root().display()
                )));
            }
        }
        Ok(())
    }

    /// A reopen refreshes the manifest and preserves window order.
    pub fn insert_and_activate(&mut self, store: ProjectStore) -> Result<(), project::StoreError> {
        self.check_identity(&store)?;
        let name = store.name().to_owned();
        let session = ProjectSession {
            store,
            documents: Arc::default(),
        };
        if let Some(slot) = self.open.iter_mut().find(|p| p.store.name() == name) {
            *slot = session;
        } else {
            self.open.push(session);
        }
        self.active = Some(name);
        Ok(())
    }

    /// Mark an already-open project as active. No-op if name isn't
    /// open. Used by the routes that take an `X-IA2-Project` header
    /// — touching a project promotes it (LRU-ish behaviour).
    pub fn set_active(&mut self, name: &str) -> bool {
        if self.get(name).is_some() {
            self.active = Some(name.to_string());
            true
        } else {
            false
        }
    }

    /// Remove a project. Returns `true` if it was open. If the closed
    /// project was active, the most-recently-inserted remaining
    /// project becomes active (or `None` if the set is now empty).
    pub fn remove(&mut self, name: &str) -> bool {
        let initial_len = self.open.len();
        self.open.retain(|p| p.store.name() != name);
        let removed = self.open.len() != initial_len;
        if removed && self.active.as_deref() == Some(name) {
            self.active = self.open.last().map(|p| p.store.name().to_string());
        }
        removed
    }

    /// Snapshot of currently-open projects, in insertion order, for
    /// the `GET /api/projects` endpoint and persistence on shutdown.
    pub fn iter(&self) -> impl Iterator<Item = &ProjectStore> {
        self.open.iter().map(|session| &session.store)
    }

    pub fn len(&self) -> usize {
        self.open.len()
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }
}
