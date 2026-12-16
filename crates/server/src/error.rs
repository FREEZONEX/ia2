use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use ia2_engine::EngineError;
use project::StoreError;

/// Unified API error → HTTP response.
#[derive(Debug)]
pub enum ApiError {
    NoProject,
    NotFound(String),
    Conflict(String),
    TooManyRequests(String),
    PreconditionRequired,
    PreconditionFailed,
    BadRequest(String),
    PayloadTooLarge(String),
    /// 422 — the request was well-formed but the resulting state fails
    /// validation (e.g. an HMI ops batch whose result has structural
    /// errors).
    Unprocessable(String),
    /// 403 — the request was understood but project policy forbids it
    /// (write governance denied the write).
    Forbidden(String),
    Unavailable(String),
    Internal(String),
    Operation(ia2_engine::monitor::operations::Error),
}

impl From<ia2_engine::background::WorkError> for ApiError {
    fn from(error: ia2_engine::background::WorkError) -> Self {
        use ia2_engine::background::WorkError;
        match error {
            WorkError::Unavailable => Self::Unavailable(error.to_string()),
            WorkError::Worker(_) => Self::Internal(error.to_string()),
        }
    }
}

impl From<ia2_engine::monitor::history::HistoryError> for ApiError {
    fn from(e: ia2_engine::monitor::history::HistoryError) -> Self {
        use ia2_engine::monitor::history::HistoryError::*;
        match e {
            NoPrevious => Self::NotFound(e.to_string()),
            InvalidFilter => Self::BadRequest(e.to_string()),
            SeriesLimit | PointLimit => Self::Unprocessable(e.to_string()),
        }
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        match e {
            e @ StoreError::SourceLimit(_) => Self::PayloadTooLarge(e.to_string()),
            StoreError::NotFound(p) => Self::NotFound(format!("project not found: {p}")),
            StoreError::DocumentChanged => Self::PreconditionFailed,
            StoreError::ProjectConflict(reason) => Self::Conflict(reason),
            StoreError::AlreadyExists(p) => Self::Conflict(format!("already exists: {p}")),
            StoreError::InvalidName(n) => Self::BadRequest(format!("invalid name: {n}")),
            e @ StoreError::InvalidEdgeTarget { .. } => Self::BadRequest(e.to_string()),
            e @ StoreError::TomlDe(..) => Self::BadRequest(e.to_string()),
            StoreError::Io(ref err) if err.kind() == std::io::ErrorKind::InvalidInput => {
                Self::BadRequest(err.to_string())
            }
            StoreError::PouNotFound(n) => Self::NotFound(format!("POU '{n}' not found")),
            StoreError::HmiNotFound(n) => Self::NotFound(format!("HMI screen '{n}' not found")),
            e @ StoreError::HmiCorrupt(..) => Self::BadRequest(e.to_string()),
            StoreError::DeviceNotFound(n) => Self::NotFound(format!("device '{n}' not found")),
            StoreError::EdgeNotFound(n) => Self::NotFound(format!("edge '{n}' not found")),
            StoreError::FolderNotFound(n) => Self::NotFound(format!("folder '{n}' not found")),
            StoreError::FolderNotEmpty(n) => Self::Conflict(format!("folder '{n}' not empty")),
            e @ (StoreError::LibraryPathConflict(..)
            | StoreError::LibraryPermissionConflict { .. }) => Self::Conflict(e.to_string()),
            e @ (StoreError::LibraryBusy
            | StoreError::LibraryRecoveryRequired(..)
            | StoreError::LibraryCommitUnconfirmed(..)) => Self::Unavailable(e.to_string()),
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<EngineError> for ApiError {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::Input(e) => e.source.into(),
            other => Self::BadRequest(other.to_string()),
        }
    }
}

/// One canonical mapping for the runtime write/force family — the same
/// three-way split that write / force / unforce each hand-rolled before:
/// unknown variable → 404, scan loop gone → 409, VM trap → 500.
impl From<ia2_engine::RuntimeWriteError> for ApiError {
    fn from(e: ia2_engine::RuntimeWriteError) -> Self {
        use ia2_engine::RuntimeWriteError as E;
        match e {
            E::UnknownVariable(n) => Self::NotFound(format!("variable '{n}' not declared")),
            E::InvalidTarget(msg) => Self::Unprocessable(msg),
            E::Disconnected => Self::Conflict("scan loop has stopped".into()),
            E::Busy => Self::TooManyRequests(e.to_string()),
            E::Vm(msg) => Self::Internal(msg),
            E::GovernanceDenied(n) => {
                Self::Forbidden(format!("write to '{n}' rejected by project governance"))
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = match self {
            Self::NoProject => (StatusCode::CONFLICT, "no project open".to_string()),
            Self::NotFound(s) => (StatusCode::NOT_FOUND, s),
            Self::Conflict(s) => (StatusCode::CONFLICT, s),
            Self::TooManyRequests(s) => (StatusCode::TOO_MANY_REQUESTS, s),
            Self::PreconditionRequired => (
                StatusCode::PRECONDITION_REQUIRED,
                "HMI ops require If-Match with the ETag from the original screen read; use If-Match: * only to edit an existing screen without comparing its version".into(),
            ),
            Self::PreconditionFailed => (StatusCode::PRECONDITION_FAILED,
                "document changed since it was read; re-read it and reapply your edit (local edits have not been saved)".into()),
            Self::BadRequest(s) => (StatusCode::BAD_REQUEST, s),
            Self::PayloadTooLarge(s) => (StatusCode::PAYLOAD_TOO_LARGE, s),
            Self::Unprocessable(s) => (StatusCode::UNPROCESSABLE_ENTITY, s),
            Self::Forbidden(s) => (StatusCode::FORBIDDEN, s),
            Self::Unavailable(s) => (StatusCode::SERVICE_UNAVAILABLE, s),
            Self::Internal(s) => (StatusCode::INTERNAL_SERVER_ERROR, s),
            Self::Operation(err) => {
                let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                return (status, axum::Json(err)).into_response();
            }
        };
        (status, body).into_response()
    }
}

/// What a request gets when its handler panics: a `500` with the panic
/// text, like any other server bug. Without this the connection just
/// closes with no response, which a client cannot tell from a network
/// fault. Mounted on the whole router through `CatchPanicLayer::custom`.
///
/// The handler may have got part of the way before it panicked, so the
/// body does not claim that nothing happened.
pub fn handler_panic_response(payload: Box<dyn std::any::Any + Send + 'static>) -> Response {
    // The body is the one the edge runtime answers with too.
    ApiError::Internal(ia2_engine::monitor::handler_panic_body(payload.as_ref())).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt;
    use tower_http::catch_panic::CatchPanicLayer;

    async fn answer(app: Router, url: &str) -> (StatusCode, String) {
        let response = app
            .oneshot(Request::get(url).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    async fn literal() -> &'static str {
        panic!("no group at index")
    }

    async fn formatted() -> &'static str {
        let n = 2;
        panic!("no group at index '{n}'")
    }

    async fn other_payload() -> &'static str {
        std::panic::panic_any(42_u32)
    }

    fn app_with_panicking_handlers() -> Router {
        Router::new()
            .route("/ok", get(|| async { "fine" }))
            .route("/literal", get(literal))
            .route("/formatted", get(formatted))
            .route("/other", get(other_payload))
            .layer(CatchPanicLayer::custom(handler_panic_response))
    }

    #[tokio::test]
    async fn handler_panic_when_message_is_a_literal_then_500_with_the_message() {
        let (status, body) = answer(app_with_panicking_handlers(), "/literal").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.contains("no group at index"), "{body}");
        assert!(body.contains("handler panicked"), "{body}");
    }

    #[tokio::test]
    async fn handler_panic_when_message_is_formatted_then_500_with_the_message() {
        let (status, body) = answer(app_with_panicking_handlers(), "/formatted").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.contains("no group at index '2'"), "{body}");
    }

    #[tokio::test]
    async fn handler_panic_when_payload_is_not_text_then_still_500() {
        let (status, body) = answer(app_with_panicking_handlers(), "/other").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.contains("non-string panic payload"), "{body}");
    }

    #[tokio::test]
    async fn handler_panic_layer_when_handler_returns_then_answer_is_untouched() {
        let (status, body) = answer(app_with_panicking_handlers(), "/ok").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "fine");
    }

    /// The negative path the governance feature exists for: a policy
    /// denial is a 403 with an explanatory body — not a 404, not a
    /// 500 — matching the edge runtime's own mapping so all four
    /// write paths report denials identically (ADR-0002).
    #[test]
    fn governance_denied_maps_to_forbidden_403() {
        let api: ApiError = ia2_engine::RuntimeWriteError::GovernanceDenied(
            "x (write_mode = allowlist, no rule allows it)".into(),
        )
        .into();
        assert!(
            matches!(&api, ApiError::Forbidden(msg) if msg.contains("governance")),
            "expected Forbidden with a governance message, got {api:?}"
        );
        assert_eq!(api.into_response().status(), StatusCode::FORBIDDEN);
    }
}
