//! Edge configuration, remote commands and listener ownership.

use super::{access, resolve_project_name, CreateFolderRequest, ProjectName, RunResponse};
use crate::conditional::{self, Versioned};
use crate::edges::{deploy_to_edge, probe_edge, AttachInfo, DeployReport, EdgeProbe};
use crate::error::ApiError;
use crate::events::{topic, MutationDetail};
use crate::state::AppState;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::Json;
use project::{Document, Edge};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct CreateEdgeRequest {
    pub name: String,
    /// SSH host or ~/.ssh/config alias. Anything ssh(1) would accept.
    pub host: String,
}

pub async fn get_edge(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Result<axum::response::Response, ApiError> {
    conditional::get(&state, &project, move |store| {
        let file = conditional::file(store, "edges", &name)?;
        conditional::read(&file, |doc| Ok(doc.edge(&name)?))
    })
    .await
}

pub async fn create_edge(
    State(state): State<AppState>,
    project: ProjectName,
    Json(req): Json<CreateEdgeRequest>,
) -> Result<Versioned<Edge>, ApiError> {
    access::edit(state, project, move |state, store| {
        let (value, version) = store.create_edge(&req.name, &req.host)?;
        let edge = conditional::reply(&version, value);
        state.emit_mutation(
            store.name(),
            topic::EDGES,
            MutationDetail::EdgeUpserted {
                name: edge.1.name.clone(),
            },
        );
        Ok(edge)
    })
    .await
}

pub async fn update_edge(
    State(state): State<AppState>,
    project: ProjectName,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
    Json(edge): Json<Edge>,
) -> Result<Versioned<RunResponse>, ApiError> {
    if edge.name != name {
        return Err(ApiError::BadRequest(format!(
            "path name '{name}' does not match body name '{}'",
            edge.name
        )));
    }
    access::edit(state, project, move |state, store| {
        let version = conditional::save(store, Document::Edge(&edge), &headers)?;
        if state.attachments.invalidate_changed(store.name(), &edge) {
            state.emit_mutation(
                store.name(),
                topic::edge(&name),
                MutationDetail::EdgeDetached { name: name.clone() },
            );
        }
        let response = conditional::written(&version, RunResponse { ok: true });
        state.emit_mutation(
            store.name(),
            topic::EDGES,
            MutationDetail::EdgeUpserted { name: name.clone() },
        );
        state.emit_mutation(
            store.name(),
            topic::edge(&name),
            MutationDetail::EdgeUpserted { name },
        );
        Ok(response)
    })
    .await
}

pub async fn delete_edge(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    _body: axum::body::Bytes,
) -> Result<Json<RunResponse>, ApiError> {
    access::edit(state, project, move |state, store| {
        store.delete_edge(&name)?;

        // Drop any active attachment for this edge so we don't leak ssh procs.
        state.attachments.detach(store.name(), &name, None);
        state.emit_mutation(
            store.name(),
            topic::EDGES,
            MutationDetail::EdgeDeleted { name },
        );
        Ok(Json(RunResponse { ok: true }))
    })
    .await
}

pub async fn create_edge_folder(
    State(state): State<AppState>,
    project: ProjectName,
    Json(req): Json<CreateFolderRequest>,
) -> Result<Json<RunResponse>, ApiError> {
    access::edit(state, project, move |state, store| {
        store.create_edge_folder(&req.path)?;
        state.emit_mutation(
            store.name(),
            topic::EDGES,
            MutationDetail::EdgeFolderCreated { path: req.path },
        );
        Ok(Json(RunResponse { ok: true }))
    })
    .await
}

pub async fn probe_edge_route(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<EdgeProbe>, ApiError> {
    let edge = access::edge(state, project, name).await?;
    Ok(Json(probe_edge(&edge).await))
}

#[derive(serde::Deserialize)]
pub struct LogsQuery {
    pub tail: Option<usize>,
}

/// Pull the last `tail` (default 200, capped 2000) log lines from the
/// edge runtime over ssh. Returns the runtime's `{ "lines": [...] }`
/// body so the IDE/CLI can show edge-side truth (EtherCAT discovery,
/// bus health, connect failures) that otherwise only hits journald.
pub async fn logs_edge_route(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    axum::extract::Query(q): axum::extract::Query<LogsQuery>,
) -> Result<axum::response::Response, ApiError> {
    let edge = access::edge(state, project, name).await?;
    let tail = q.tail.unwrap_or(200).min(2000);
    crate::runtime_routes::edge_proxy_response(
        crate::edges::proxy_edge_runtime_get(&edge, &format!("logs?tail={tail}")).await,
    )
}

/// Pull per-device connect status + discovered EtherCAT topology from
/// the edge runtime over ssh. Backs `cs get edges/<n>/scan` / the IDE's discovery
/// pane so PDO maps can be authored against the real bus.
pub async fn discover_edge_route(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Result<axum::response::Response, ApiError> {
    let edge = access::edge(state, project, name).await?;
    crate::runtime_routes::edge_proxy_response(
        crate::edges::proxy_edge_runtime_get(&edge, "discover").await,
    )
}

/// Edge interfaces / serial ports / arch (for authoring device configs
/// against real edge facts). Backs `cs get edges/<n>/system`.
pub async fn system_edge_route(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Result<axum::response::Response, ApiError> {
    let edge = access::edge(state, project, name).await?;
    crate::runtime_routes::edge_proxy_response(
        crate::edges::proxy_edge_runtime_get(&edge, "system").await,
    )
}

/// Edge runtime `/status` (project + scan count + debug mode/forces +
/// last snapshot with variable types). Backs `cs runtime --edge` status
/// reads and force/write value-packing.
pub async fn status_edge_route(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    Query(query): Query<ia2_http::StatusQuery>,
) -> Result<Response, ApiError> {
    let edge = access::edge(state, project, name).await?;
    crate::runtime_routes::edge_proxy_response(
        crate::edges::proxy_edge_runtime_get(&edge, query.view.edge_path()).await,
    )
}

pub async fn deploy_edge_route(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
    _body: axum::body::Bytes,
) -> Result<Json<DeployReport>, ApiError> {
    let (edge, precheck) = access::inspect(state.clone(), project, move |store| {
        let path = conditional::file(store, "edges", &name)?;
        let (file, version) = conditional::checked_read(&path, &headers)?;
        let edge = file.edge(&name)?;
        let prepared = crate::deploy_snapshot::DeploySnapshot::prepare(store.root());
        if let Ok(snapshot) = &prepared {
            // The selected target must be the one in the validated copy.
            // Cross-process or external editors may have changed either.
            let relative = path
                .strip_prefix(store.root())
                .map_err(|_| ApiError::BadRequest("invalid edge path".into()))?;
            let frozen =
                project::DocumentFile::read(&snapshot.project_dir().join(relative))?.version();
            if frozen.hex() != version.hex()
                || project::DocumentFile::read(&path)?.version() != version
            {
                return Err(ApiError::PreconditionFailed);
            }
        }
        Ok((edge, prepared.and_then(|snapshot| snapshot.with_runtime())))
    })
    .await?;
    let snapshot = match precheck {
        Ok(snapshot) => snapshot,
        Err(reason) => {
            return Ok(Json(DeployReport {
                ok: false,
                version: String::new(),
                log: format!(
                    "Refused before upload — nothing on the edge changed. \
                 Project snapshot preparation or runtime pre-check failed:\n{reason}\n"
                ),
                warning: None,
                health: None,
            }))
        }
    };
    match deploy_to_edge(&edge, &snapshot, state.web_dist.as_deref()).await {
        Ok(report) => Ok(Json(report)),
        // A remote script failure is a deploy OUTCOME, not an infra
        // fault: return it as ok:false with the full log so `cs deploy`
        // can print the story and exit 1 (its documented remote-failure
        // code). 5xx stays reserved for local/transport faults.
        Err(crate::edges::DeployError::Remote(code, log)) => Ok(Json(DeployReport {
            ok: false,
            version: String::new(),
            log: format!("remote deploy script exited with status {code}\n{log}"),
            warning: None,
            health: None,
        })),
        Err(e) => Err(ApiError::Internal(e.to_string())),
    }
}

pub async fn attach_edge_route(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
    _body: axum::body::Bytes,
) -> Result<Json<AttachInfo>, ApiError> {
    let requested = name.clone();
    let pending = access::edit(state.clone(), project, move |state, store| {
        let path = conditional::file(store, "edges", &requested)?;
        let (file, _) = conditional::checked_read(&path, &headers)?;
        let edge = file.edge(&requested)?;
        Ok(state.attachments.begin(store.name(), edge))
    })
    .await?;
    let info = pending
        .connect(|owner, local_port| {
            state.emit_mutation(
                owner,
                topic::edge(&name),
                MutationDetail::EdgeAttached { name, local_port },
            );
        })
        .await
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::Interrupted => ApiError::Conflict(error.to_string()),
            _ => ApiError::Internal(error.to_string()),
        })?;
    Ok(Json(info))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetachQuery {
    attachment_id: Option<String>,
}

pub async fn detach_edge_route(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    Query(expected): Query<DetachQuery>,
    _body: axum::body::Bytes,
) -> Result<Json<RunResponse>, ApiError> {
    let result = access::edit(state, project, move |state, store| {
        if !state
            .attachments
            .detach(store.name(), &name, expected.attachment_id.as_deref())
        {
            return Err(ApiError::Conflict("edge attachment replaced".into()));
        }
        state.emit_mutation(
            store.name(),
            topic::edge(&name),
            MutationDetail::EdgeDetached { name },
        );
        Ok(())
    })
    .await;
    match result {
        // Detaching from a closed or absent project is idempotent.
        Ok(()) | Err(ApiError::NoProject | ApiError::BadRequest(_)) => {
            Ok(Json(RunResponse { ok: true }))
        }
        Err(error) => Err(error),
    }
}

/// Convenience: the IDE keeps showing the local /api/events stream by
/// default; switching to an attached edge means changing the SSE source
/// URL on the client. Rather than build a streaming proxy, we tell the
/// client where to point — `attach` already returns the local port.
///
/// This endpoint lets the UI ask "is anything attached right now, and at
/// what port?" on page load (so a detach across reload is visible).
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct AttachmentStatus {
    pub attached: bool,
    pub attachment_id: Option<String>,
    pub local_port: Option<u16>,
}

pub async fn attachment_status(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Json<AttachmentStatus> {
    let project_name = resolve_project_name(&state, &project).ok();
    let active = project_name
        .as_deref()
        .and_then(|pname| state.attachments.current(pname, &name));
    Json(AttachmentStatus {
        attached: active.is_some(),
        local_port: active.as_ref().map(|info| info.local_port),
        attachment_id: active.map(|info| info.attachment_id),
    })
}

pub async fn delete_edge_folder(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
    _body: axum::body::Bytes,
) -> Result<Json<RunResponse>, ApiError> {
    access::edit(state, project, move |state, store| {
        store.delete_edge_folder(&path)?;
        state.emit_mutation(
            store.name(),
            topic::EDGES,
            MutationDetail::EdgeFolderDeleted { path },
        );
        Ok(Json(RunResponse { ok: true }))
    })
    .await
}

#[cfg(test)]
mod deploy_precheck_tests;
