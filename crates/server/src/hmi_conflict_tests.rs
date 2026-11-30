use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    response::Response,
    routing::{get, post},
    Router,
};
use serde_json::{json, Value};
use tokio::sync::{broadcast, Barrier};
use tower::ServiceExt;

use crate::events::{AppEvent, MutationDetail};
use crate::state::AppState;

const SCREEN: &str = "/api/hmi/overview";
const OPS: &str = "/api/hmi/overview/ops";

struct Fixture {
    dir: tempfile::TempDir,
    app: Router,
    events: broadcast::Receiver<AppEvent>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = project::ProjectStore::create(dir.path().join("sim"), "sim").unwrap();
        store.create_hmi("overview", "Original").unwrap();
        let state = AppState::new(iomap_modbus::DemoSlave::new(), String::new(), None, None);
        let events = state.event_tx.subscribe();
        state.projects.lock().insert_and_activate(store);
        let app = Router::new()
            .route("/api/hmi/{path}", get(super::get_hmi).put(super::put_hmi))
            .route("/api/hmi/{path}/ops", post(super::hmi_ops))
            .with_state(state);
        Self { dir, app, events }
    }

    async fn read(&self) -> (String, Value) {
        let response = self
            .app
            .clone()
            .oneshot(Request::get(SCREEN).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let version = response.headers()[header::ETAG].to_str().unwrap().into();
        let bytes = to_bytes(response.into_body(), 16_384).await.unwrap();
        (version, serde_json::from_slice(&bytes).unwrap())
    }

    async fn ops(&self, ops: Value, versions: &[&str]) -> Response {
        self.app
            .clone()
            .oneshot(request(Method::POST, OPS, json!({ "ops": ops }), versions))
            .await
            .unwrap()
    }

    fn file(&self) -> std::path::PathBuf {
        self.dir.path().join("sim/hmi/overview.hmi.json")
    }

    fn one_event(&mut self) {
        let AppEvent::Mutation(event) = self.events.try_recv().unwrap() else {
            panic!("expected an HMI mutation");
        };
        assert_eq!(event.project, "sim");
        assert_eq!(event.topic, "hmi");
        assert!(matches!(
            event.detail,
            MutationDetail::HmiUpserted { path, .. } if path == "overview"
        ));
        self.no_event();
    }

    fn no_event(&mut self) {
        assert!(matches!(
            self.events.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }
}

fn request(method: Method, url: &str, body: Value, versions: &[&str]) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(url)
        .header(header::CONTENT_TYPE, "application/json");
    for version in versions {
        builder = builder.header(header::IF_MATCH, *version);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

fn title(title: &str) -> Value {
    json!([{ "op": "set_meta", "title": title }])
}

#[tokio::test]
async fn stale_ops_leave_the_winning_bytes_and_emit_one_mutation() {
    let mut fixture = Fixture::new();
    let (a, _) = fixture.read().await;
    let (b, _) = fixture.read().await;
    assert_eq!(a, b);
    let first = fixture.ops(title("A"), &[&a]).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert!(!first.headers().contains_key(header::ETAG));
    let winning_bytes = std::fs::read(fixture.file()).unwrap();
    for change in [title("B"), json!([{ "op": "set_meta", "level": 1 }])] {
        let second = fixture.ops(change, &[&b]).await;
        assert_eq!(second.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(std::fs::read(fixture.file()).unwrap(), winning_bytes);
    }
    let (saved, body) = fixture.read().await;
    assert_eq!(first.headers()["X-IA2-Version"], saved);
    assert_eq!(body["title"], "A");
    fixture.one_event();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_base_concurrent_ops_and_conditional_put_have_one_winner() {
    for put in [false, true] {
        let mut fixture = Fixture::new();
        let (version, mut doc) = fixture.read().await;
        doc["title"] = json!("B");
        let a = request(Method::POST, OPS, json!({ "ops": title("A") }), &[&version]);
        let b = if put {
            request(Method::PUT, SCREEN, doc, &[&version])
        } else {
            request(Method::POST, OPS, json!({ "ops": title("B") }), &[&version])
        };
        let barrier = std::sync::Arc::new(Barrier::new(2));
        let run = |req| {
            let app = fixture.app.clone();
            let barrier = barrier.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                app.oneshot(req).await.unwrap()
            })
        };
        let (a, b) = (run(a), run(b));
        let (a, b) = (a.await.unwrap(), b.await.unwrap());
        let (winner, loser, expected) = if a.status() == StatusCode::OK {
            (a, b, "A")
        } else {
            (b, a, "B")
        };
        assert_eq!(winner.status(), StatusCode::OK);
        assert_eq!(loser.status(), StatusCode::PRECONDITION_FAILED);
        let (saved, body) = fixture.read().await;
        assert_eq!(body["title"], expected);
        assert_eq!(winner.headers()["X-IA2-Version"], saved);
        let disk: Value = serde_json::from_slice(&std::fs::read(fixture.file()).unwrap()).unwrap();
        assert_eq!(disk, body);
        fixture.one_event();
    }
}

#[tokio::test]
async fn invalid_batches_and_conditions_leave_no_partial_write_or_mutation() {
    let mut fixture = Fixture::new();
    let (version, _) = fixture.read().await;
    let original = std::fs::read(fixture.file()).unwrap();
    let weak = format!("W/{version}");
    let list = format!("{version}, \"another\"");
    for (headers, status) in [
        (vec![], StatusCode::PRECONDITION_REQUIRED),
        (vec![weak.as_str()], StatusCode::PRECONDITION_FAILED),
        (vec!["invalid"], StatusCode::BAD_REQUEST),
        (vec![list.as_str()], StatusCode::BAD_REQUEST),
        (vec![version.as_str(), "*"], StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(
            fixture.ops(title("refused"), &headers).await.status(),
            status
        );
    }
    assert_eq!(
        fixture.ops(json!([]), &[&version]).await.status(),
        StatusCode::BAD_REQUEST
    );
    let invalid_op = json!([
        { "op": "set_meta", "title": "would change" },
        { "op": "remove_node", "id": "nonexistent" }
    ]);
    assert_eq!(
        fixture.ops(invalid_op, &[&version]).await.status(),
        StatusCode::BAD_REQUEST
    );
    let invalid_doc = json!([
        { "op": "set_meta", "title": "would change" },
        { "op": "update_node", "id": "root", "patch": {
            "action": { "tap": { "kind": "write", "variable": "value", "value": 1, "confirm": true } }
        } }
    ]);
    assert_eq!(
        fixture.ops(invalid_doc, &[&version]).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(std::fs::read(fixture.file()).unwrap(), original);
    fixture.no_event();

    let force = fixture.ops(title("explicit force"), &["*"]).await;
    assert_eq!(force.status(), StatusCode::OK);
    assert_eq!(fixture.read().await.1["title"], "explicit force");
    fixture.one_event();
    std::fs::remove_file(fixture.file()).unwrap();
    assert_eq!(
        fixture.ops(title("absent"), &["*"]).await.status(),
        StatusCode::PRECONDITION_FAILED
    );
    fixture.no_event();
}

#[tokio::test]
async fn unchanged_bytes_keep_the_version_and_an_external_change_invalidates_it() {
    let mut fixture = Fixture::new();
    let (version, _) = fixture.read().await;
    let no_change = fixture.ops(title("Original"), &[&version]).await;
    assert_eq!(no_change.status(), StatusCode::OK);
    assert_eq!(no_change.headers()["X-IA2-Version"], version);
    fixture.one_event();

    let mut external = std::fs::read(fixture.file()).unwrap();
    external.push(b'\n');
    std::fs::write(fixture.file(), &external).unwrap();
    assert_eq!(
        fixture.ops(title("stale"), &[&version]).await.status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(std::fs::read(fixture.file()).unwrap(), external);
    fixture.no_event();
}
