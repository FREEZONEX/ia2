//! Editing and inspecting individual program files.

use super::{access, language_job, owned_store, CreateFolderRequest, ProjectName, RunResponse};
use crate::conditional::{self, Versioned};
use crate::error::ApiError;
use crate::events::{topic, MutationDetail};
use crate::state::AppState;
use axum::extract::{Path as AxumPath, State};
use axum::http::HeaderMap;
use axum::Json;
use ia2_engine::VariableInfo;
use project::{Document, Pou, PouLanguage, PouType};
use serde::Deserialize;
use ts_rs::TS;

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct CreatePouRequest {
    /// Project-relative slash-path under `pous/`, without `.st`. The
    /// leaf is also used as the IEC POU identifier in the seeded source.
    pub path: String,
    #[serde(rename = "type")]
    pub type_: PouType,
    pub language: PouLanguage,
}

// Identifier convention: `path` = slash-separated location under
// `pous/`, no `.st` extension. Same shape as the old
// `/api/applications/{name}` route — only the noun changes.

/// Read a POU file: raw source + parsed declarations (PROGRAM/FB/FN found
/// inside). The IDE editor uses the source verbatim; agents and the Tasks
/// pane use the declaration list to drive scheduling.
pub async fn get_pou(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
) -> Result<axum::response::Response, ApiError> {
    conditional::get(&state, &project, move |store| {
        store.with_pou_file(&path, |file, language| {
            conditional::read(file, |doc| {
                let source = doc.pou(&path)?;
                Ok(Pou {
                    path: path.clone(),
                    declarations: ia2_engine::extract_pou_declarations(&source, language),
                    source,
                })
            })
        })
    })
    .await
}

pub async fn create_pou(
    State(state): State<AppState>,
    project: ProjectName,
    Json(req): Json<CreatePouRequest>,
) -> Result<Versioned<Pou>, ApiError> {
    reject_library_path(&req.path)?;
    let created_path = req.path.clone();
    access::edit(state, project, move |state, store| {
        let language = req.language;
        let (source, version) = store.create_pou_file(&req.path, req.type_, language)?;
        let pou = conditional::reply(
            &version,
            Pou {
                path: req.path,
                declarations: ia2_engine::extract_pou_declarations(&source, language),
                source,
            },
        );
        state.emit_mutation(
            store.name(),
            topic::PROJECT,
            MutationDetail::PouCreated { path: created_path },
        );
        Ok(pou)
    })
    .await
}

pub async fn save_pou(
    State(state): State<AppState>,
    project: ProjectName,
    headers: HeaderMap,
    AxumPath(path): AxumPath<String>,
    body: super::source::Source,
) -> Result<Versioned<RunResponse>, ApiError> {
    reject_library_path(&path)?;
    access::edit(state, project, move |state, store| {
        let version = conditional::save(store, Document::Pou(&path, &body), &headers)?;
        let response = conditional::written(&version, RunResponse { ok: true });
        // Fire two topics: the per-POU one (specific editor refetches its
        // own source) AND the project-wide one (declarations may have
        // changed, so the tree should re-derive symbols).
        state.emit_mutation(
            store.name(),
            topic::pou(&path),
            MutationDetail::PouUpdated { path: path.clone() },
        );
        state.emit_mutation(
            store.name(),
            topic::PROJECT,
            MutationDetail::PouUpdated { path },
        );
        Ok(response)
    })
    .await
}

pub async fn delete_pou(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
    _body: axum::body::Bytes,
) -> Result<Json<RunResponse>, ApiError> {
    reject_library_path(&path)?;
    access::edit(state, project, move |state, store| {
        store.delete_pou_file(&path)?;
        state.emit_mutation(
            store.name(),
            topic::PROJECT,
            MutationDetail::PouDeleted { path },
        );
        Ok(Json(RunResponse { ok: true }))
    })
    .await
}

pub async fn create_pou_folder(
    State(state): State<AppState>,
    project: ProjectName,
    Json(req): Json<CreateFolderRequest>,
) -> Result<Json<RunResponse>, ApiError> {
    reject_library_path(&req.path)?;
    access::edit(state, project, move |state, store| {
        store.create_pou_folder(&req.path)?;
        state.emit_mutation(
            store.name(),
            topic::PROJECT,
            MutationDetail::PouFolderCreated { path: req.path },
        );
        Ok(Json(RunResponse { ok: true }))
    })
    .await
}

pub async fn delete_pou_folder(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
    _body: axum::body::Bytes,
) -> Result<Json<RunResponse>, ApiError> {
    reject_library_path(&path)?;
    access::edit(state, project, move |state, store| {
        store.delete_pou_folder(&path)?;
        state.emit_mutation(
            store.name(),
            topic::PROJECT,
            MutationDetail::PouFolderDeleted { path },
        );
        Ok(Json(RunResponse { ok: true }))
    })
    .await
}

// Libraries

/// The `pous/lib/**` subtree only mutates through /api/library — the
/// generic POU CRUD refuses it so an imported block can't silently
/// drift from its registry source. Reading (GET) stays open; "I want
/// to change FB_PID" = copy it out of `lib/` and own the copy.
fn reject_library_path(path: &str) -> Result<(), ApiError> {
    if project::is_library_slug(path) {
        return Err(ApiError::Conflict(
            "library files are read-only — import / update / remove them via /api/library, \
             or copy the POU out of lib/ to make it editable"
                .into(),
        ));
    }
    Ok(())
}

/// Variables declared inside any POU in this file. Empty list if parse
/// fails — handy for mid-typing editor calls.
pub async fn pou_variables(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
) -> Result<Json<Vec<VariableInfo>>, ApiError> {
    let store = owned_store(&state, &project)?;
    language_job(move || -> Result<_, ApiError> {
        let (source, language) =
            store.with_pou_file(&path, |file, lang| -> Result<_, ApiError> {
                Ok((project::SourceReader::default().read(file)?, lang))
            })?;
        Ok(Json(ia2_engine::extract_symbols(&source, language)))
    })
    .await
    .map_err(ApiError::from)?
}
