use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use ironplc_bridge::monitor::operations::{self, Action, Operations};

use crate::{
    error::ApiError,
    routes::{resolve_project_name, ProjectName},
    state::AppState,
};

fn control(
    state: &AppState,
    project: &ProjectName,
    group: Option<&str>,
) -> Result<Arc<Operations>, ApiError> {
    let project = resolve_project_name(state, project)?;
    state
        .operation_controls
        .lock()
        .get(&project)
        .filter(|op| group.is_none_or(|group| op.target.group == group))
        .cloned()
        .ok_or_else(|| ApiError::Operation(operations::Error::unavailable()))
}

pub async fn discover(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<operations::View>, ApiError> {
    Ok(Json(control(&state, &project, None)?.status()))
}

pub async fn status(
    State(state): State<AppState>,
    project: ProjectName,
    Path(group): Path<String>,
) -> Result<Json<operations::View>, ApiError> {
    Ok(Json(control(&state, &project, Some(&group))?.status()))
}

pub async fn command(
    State(state): State<AppState>,
    project: ProjectName,
    Path(group): Path<String>,
    headers: HeaderMap,
    Json(request): Json<operations::Request>,
) -> Result<Json<operations::Reply>, ApiError> {
    let operation = control(&state, &project, Some(&group))?;
    let origin = crate::runtime_routes::origin_of(&headers);
    if matches!(
        request.command,
        Action::Commit { .. } | Action::Start { .. } | Action::Stop { .. }
    ) {
        state.maybe_attribute_external(
            origin.as_deref(),
            format!("operation {}", request.command.name()),
        );
    }
    operation
        .request(request, origin.as_deref().unwrap_or("anonymous"))
        .map(Json)
        .map_err(ApiError::Operation)
}

pub async fn receipt(
    State(state): State<AppState>,
    project: ProjectName,
    Path((group, id)): Path<(String, String)>,
) -> Result<Json<operations::Receipt>, ApiError> {
    control(&state, &project, Some(&group))?
        .receipt(&id)
        .map(Json)
        .map_err(ApiError::Operation)
}
