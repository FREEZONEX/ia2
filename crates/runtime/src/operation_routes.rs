use std::borrow::Cow;
use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use ia2_engine::monitor::operations::{self, Operations};

use crate::AppState;

type HttpError = (StatusCode, Json<operations::Error>);

fn error(err: operations::Error) -> HttpError {
    (
        StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(err),
    )
}

fn control(
    state: &AppState,
    headers: &HeaderMap,
    group: Option<&str>,
) -> Result<Arc<Operations>, HttpError> {
    let operation = state
        .handle
        .operations()
        .filter(|op| group.is_none_or(|group| op.target.group == group))
        .ok_or_else(|| error(operations::Error::unavailable()))?;
    if let Some(project) = headers.get("x-ia2-project") {
        let selected =
            project
                .to_str()
                .ok()
                .and_then(|name| match headers.get("x-ia2-project-encoding") {
                    None => Some(Cow::Borrowed(name.trim())),
                    Some(encoding) if encoding == "percent" => {
                        percent_encoding::percent_decode_str(name)
                            .decode_utf8()
                            .ok()
                    }
                    _ => None,
                });
        if selected.as_deref() != Some(operation.target.project.as_str()) {
            return Err(error(operations::Error {
                status: 409,
                code: "target_changed",
                message: "The selected project differs from this runtime's project.".into(),
            }));
        }
    }
    Ok(operation)
}

pub(super) async fn discover(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<operations::View>, HttpError> {
    Ok(Json(control(&state, &headers, None)?.status()))
}

pub(super) async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group): Path<String>,
) -> Result<Json<operations::View>, HttpError> {
    Ok(Json(control(&state, &headers, Some(&group))?.status()))
}

pub(super) async fn command(
    State(state): State<AppState>,
    Path(group): Path<String>,
    headers: HeaderMap,
    Json(request): Json<operations::Request>,
) -> Result<Json<operations::Reply>, HttpError> {
    control(&state, &headers, Some(&group))?
        .request(request, crate::commands::origin_of(&headers))
        .map(Json)
        .map_err(error)
}

pub(super) async fn receipt(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((group, id)): Path<(String, String)>,
) -> Result<Json<operations::Receipt>, HttpError> {
    control(&state, &headers, Some(&group))?
        .receipt(&id)
        .map(Json)
        .map_err(error)
}
