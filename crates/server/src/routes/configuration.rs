//! Versioned I/O mappings, northbound links, alarms and task scheduling.

use super::{access, ProjectName, RunResponse};
use crate::conditional::{self, Versioned};
use crate::error::ApiError;
use crate::events::{topic, MutationDetail};
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use project::{Document, IoMap, MigrationReport, Tasks};
use serde::Serialize;
use ts_rs::TS;

pub async fn get_iomap(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<axum::response::Response, ApiError> {
    conditional::get(&state, &project, move |store| {
        let file = conditional::file(store, "iomap", "")?;
        conditional::read(&file, |doc| Ok(doc.iomap()?))
    })
    .await
}

pub async fn put_iomap(
    State(state): State<AppState>,
    project: ProjectName,
    headers: HeaderMap,
    Json(iomap): Json<IoMap>,
) -> Result<Versioned<RunResponse>, ApiError> {
    access::edit(state, project, move |state, store| {
        let version = conditional::save(store, Document::IoMap(&iomap), &headers)?;
        let response = conditional::written(&version, RunResponse { ok: true });
        state.emit_mutation(store.name(), topic::IOMAP, MutationDetail::IoMapChanged);
        Ok(response)
    })
    .await
}

// Northbound (edge -> platform publishing config)

pub async fn get_northbound(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<axum::response::Response, ApiError> {
    conditional::get(&state, &project, move |store| {
        let file = conditional::file(store, "northbound", "")?;
        conditional::read(&file, |doc| Ok(doc.northbound()?))
    })
    .await
}

pub async fn put_northbound(
    State(state): State<AppState>,
    project: ProjectName,
    headers: HeaderMap,
    Json(config): Json<project::NorthboundConfig>,
) -> Result<Versioned<RunResponse>, ApiError> {
    access::edit(state, project, move |_state, store| {
        let version = conditional::save(store, Document::Northbound(&config), &headers)?;
        let response = conditional::written(&version, RunResponse { ok: true });
        Ok(response)
    })
    .await
}

// Alarms (alarms.toml — declarative alarm definitions)

pub async fn get_alarms(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<axum::response::Response, ApiError> {
    conditional::get(&state, &project, move |store| {
        let file = conditional::file(store, "alarms", "")?;
        conditional::read(&file, |doc| Ok(doc.alarms()?))
    })
    .await
}

/// Replace alarms.toml. Rejects duplicate ids and numeric conditions
/// without a limit — the engine would otherwise treat a missing limit
/// as 0.0 and "work" misleadingly. Definitions apply on the NEXT run
/// (the engine is rebuilt by /api/run).
pub async fn put_alarms(
    State(state): State<AppState>,
    project: ProjectName,
    headers: HeaderMap,
    Json(config): Json<project::AlarmConfig>,
) -> Result<Versioned<RunResponse>, ApiError> {
    if let Some(issue) = project::validate_alarm_definitions(&config.alarms)
        .into_iter()
        .next()
    {
        return Err(ApiError::BadRequest(issue.message));
    }
    access::edit(state, project, move |_state, store| {
        // An omitted supervision policy preserves the one read from this
        // exact revision. An explicit policy can repair an invalid file.
        let version = if config.supervision.is_none() {
            let path = store.document_path("alarms", "")?;
            let (previous, revision) = conditional::checked_read(&path, &headers)?;
            let mut merged = config;
            merged.supervision = previous.alarms()?.supervision;
            store.save_document(Document::Alarms(&merged), Some(&revision))?
        } else {
            conditional::save(store, Document::Alarms(&config), &headers)?
        };
        let response = conditional::written(&version, RunResponse { ok: true });
        Ok(response)
    })
    .await
}

// Tasks (project-level scheduling)

pub async fn get_tasks(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<axum::response::Response, ApiError> {
    conditional::get(&state, &project, move |store| {
        let file = conditional::file(store, "tasks", "")?;
        conditional::read(&file, |doc| Ok(doc.tasks()?.unwrap_or_default()))
    })
    .await
}

pub async fn put_tasks(
    State(state): State<AppState>,
    project: ProjectName,
    headers: HeaderMap,
    Json(tasks): Json<Tasks>,
) -> Result<Versioned<RunResponse>, ApiError> {
    access::edit(state, project, move |state, store| {
        let version = conditional::save(store, Document::Tasks(&tasks), &headers)?;
        let response = conditional::written(&version, RunResponse { ok: true });
        state.emit_mutation(store.name(), topic::TASKS, MutationDetail::TasksChanged);
        Ok(response)
    })
    .await
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct MigrationResponse {
    pub migrated: bool,
    pub tasks_count: usize,
    pub programs_count: usize,
    pub pous_modified: Vec<String>,
}

/// Promote a legacy project (inline CONFIGURATION blocks in each POU) to
/// the new project-level `tasks.toml`. Idempotent — running on an
/// already-migrated project is a no-op.
pub async fn migrate_tasks(
    State(state): State<AppState>,
    project: ProjectName,
    _body: axum::body::Bytes,
) -> Result<Json<MigrationResponse>, ApiError> {
    access::edit(state, project, move |state, store| {
        let report = store.migrate_tasks()?;
        let resp = match report {
            MigrationReport::Skipped => MigrationResponse {
                migrated: false,
                tasks_count: 0,
                programs_count: 0,
                pous_modified: vec![],
            },
            MigrationReport::Migrated {
                tasks_count,
                programs_count,
                pous_modified,
            } => MigrationResponse {
                migrated: true,
                tasks_count,
                programs_count,
                pous_modified,
            },
        };
        if resp.migrated {
            // Migration touches both task config and POU sources, so
            // invalidate the broad project key too. The targeted topics
            // keep individual panes responsive.
            state.emit_mutation(store.name(), topic::TASKS, MutationDetail::TasksMigrated);
            state.emit_mutation(store.name(), topic::PROJECT, MutationDetail::TasksMigrated);
        }
        Ok(Json(resp))
    })
    .await
}
