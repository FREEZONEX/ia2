use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    routing::post,
    Router,
};
use tower::ServiceExt;

use crate::state::AppState;

/// A project the edge runtime would refuse at startup is refused before
/// upload. It used to be tarred, shipped and swapped in; the runtime
/// then exited on start and the edge ran nothing.
#[tokio::test]
async fn deploy_refuses_a_project_the_edge_runtime_would_not_start() {
    let dir = tempfile::tempdir().unwrap();
    let store = project::ProjectStore::create(dir.path().join("p"), "p").unwrap();
    store
        .write_pou_source(
            "main",
            "PROGRAM main\n VAR x : INT; END_VAR\n x := ghost;\nEND_PROGRAM",
        )
        .unwrap();
    // An edge no one can reach: had the route got as far as ssh, the
    // report would carry an ssh or remote-script failure instead.
    store
        .create_edge("field", "nobody@ia2-precheck.invalid")
        .unwrap();
    let state = AppState::new(None, None);
    state.projects.lock().insert_and_activate(store).unwrap();
    let app = Router::new()
        .route("/api/edges/{name}/deploy", post(super::deploy_edge_route))
        .with_state(state);

    let response = app
        .oneshot(
            Request::post("/api/edges/field/deploy")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a deploy outcome, not an error"
    );
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["version"], "", "{body}");
    assert!(body["health"].is_null(), "{body}");
    let log = body["log"].as_str().unwrap();
    assert!(
        log.starts_with("Refused before upload — nothing on the edge changed.")
            && log.contains("compiling project:")
            && log.contains("ghost"),
        "{log}"
    );
}
