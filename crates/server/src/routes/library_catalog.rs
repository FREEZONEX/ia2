//! Library import/removal and device-catalog HTTP handlers.

use std::collections::HashMap;

use axum::{
    extract::{Path as AxumPath, Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{owned_store, ProjectName, RunResponse};
use crate::error::ApiError;
use crate::events::{topic, MutationDetail};
use crate::state::AppState;

/// GET /api/library — every library in the server's registry, each
/// decorated with its imported state in the addressed project (when
/// one is open; browse works without).
pub async fn list_libraries(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<Vec<crate::library::LibrarySummary>>, ApiError> {
    let store = match owned_store(&state, &project) {
        Ok(store) => Some(store),
        Err(ApiError::NoProject) if project.as_deref().is_none() => None,
        Err(error) => return Err(error),
    };
    super::language_job(move || {
        let mut out = crate::library::summaries(state.library_dir.as_deref())?;
        if let Some(store) = store {
            let (versions, slugs) = store.library_state()?;
            for summary in &mut out {
                summary.imported_version = versions.get(&summary.name).cloned();
                let prefix = format!("{}/{}/", project::LIBRARY_SLUG_PREFIX, summary.name);
                summary.imported_files = slugs
                    .iter()
                    .filter_map(|s| s.strip_prefix(&prefix))
                    .filter(|rest| !rest.contains('/'))
                    .map(str::to_string)
                    .collect();
            }
        }
        Ok(Json(out))
    })
    .await
    .map_err(ApiError::from)?
}

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct ImportLibraryRequest {
    /// Registry library name, e.g. `process-control`.
    pub library: String,
    /// Bare block file names to import (`fb_pid.st`). Empty / omitted
    /// imports every block in the library. Re-importing overwrites —
    /// that's the update path.
    #[serde(default)]
    pub blocks: Vec<String>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ImportLibraryResponse {
    pub library: String,
    pub version: String,
    /// Block files written under `pous/lib/<library>/`.
    pub imported: Vec<String>,
}

/// POST /api/library/import — vendor registry blocks into the project.
pub async fn import_library(
    State(state): State<AppState>,
    project: ProjectName,
    Json(req): Json<ImportLibraryRequest>,
) -> Result<Json<ImportLibraryResponse>, ApiError> {
    super::access::edit(state, project, move |state, store| {
        let lib =
            crate::library::find(state.library_dir.as_deref(), &req.library)?.ok_or_else(|| {
                ApiError::NotFound(format!("library '{}' not in registry", req.library))
            })?;
        // Preserve the caller's order and exact repeats in the receipt, but
        // move every source at most once, including for a repeated selector.
        let imported = if req.blocks.is_empty() {
            lib.blocks.iter().map(|block| block.file.clone()).collect()
        } else {
            req.blocks
        };
        let mut available: HashMap<_, _> = lib
            .blocks
            .into_iter()
            .map(|block| (block.file, Some(block.source)))
            .collect();
        let mut files = Vec::with_capacity(available.len().min(imported.len()));
        for name in &imported {
            let source = available.get_mut(name).ok_or_else(|| {
                ApiError::BadRequest(format!("library '{}' has no block file '{name}'", lib.name))
            })?;
            if let Some(contents) = source.take() {
                files.push((name.clone(), contents));
            }
        }
        store.import_library(&lib.name, &lib.version, &files)?;
        state.emit_mutation(
            store.name(),
            topic::PROJECT,
            MutationDetail::LibraryImported {
                name: lib.name.clone(),
            },
        );
        Ok(Json(ImportLibraryResponse {
            library: lib.name,
            version: lib.version,
            imported,
        }))
    })
    .await
}

/// GET /api/device-catalog — validated device templates from
/// `<library-dir>/devices/` (see library/devices/README.md).
pub async fn list_device_catalog(
    State(state): State<AppState>,
) -> Result<Json<Vec<crate::catalog::CatalogEntry>>, ApiError> {
    super::language_job(move || Json(crate::catalog::scan(state.library_dir.as_deref())))
        .await
        .map_err(ApiError::from)
}

#[derive(Debug, Deserialize)]
pub struct CatalogMatchQuery {
    pub vendor_id: u32,
    pub product_id: u32,
}

/// GET /api/device-catalog/match?vendor_id=&product_id= — resolve a
/// discovered slave's identity to a catalog template, so the IDE /
/// agent can pre-fill a device from a bus scan instead of hand-typing
/// PDI offsets. 404 when the identity isn't in the catalog.
pub async fn match_device_catalog(
    State(state): State<AppState>,
    Query(q): Query<CatalogMatchQuery>,
) -> Result<Json<crate::catalog::CatalogEntry>, ApiError> {
    let Json(entries) = list_device_catalog(State(state)).await?;
    crate::catalog::match_identity(&entries, q.vendor_id, q.product_id)
        .cloned()
        .map(Json)
        .ok_or_else(|| {
            ApiError::NotFound(format!(
                "no catalog entry for vendor_id={} product_id={}",
                q.vendor_id, q.product_id
            ))
        })
}

/// DELETE /api/library/{name} — drop `pous/lib/<name>/` and the
/// project.toml entry. Idempotent on the directory.
pub async fn remove_library(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    _body: axum::body::Bytes,
) -> Result<Json<RunResponse>, ApiError> {
    super::access::edit(state, project, move |state, store| {
        store.remove_library(&name)?;
        state.emit_mutation(
            store.name(),
            topic::PROJECT,
            MutationDetail::LibraryRemoved { name },
        );
        Ok(Json(RunResponse { ok: true }))
    })
    .await
}
