//! Edge router and read services. Apply run selection to all API routes,
//! then cover both API and panel traffic with the browser guard.
use crate::{
    axis_capture, commands, logs, operation_routes, panic_guard, status, wait_for_shutdown,
    AppState,
};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use ia2_engine::{monitor, DeviceReport};
use project::StoreError;
use serde::Serialize;
use std::{path::Path, sync::Arc};
use tokio_stream::{wrappers::BroadcastStream, StreamExt as _};

pub(super) fn router(
    state: AppState,
    static_dir: Option<&Path>,
    browser_guard: &ia2_http::Guard,
) -> Router {
    let app = panic_guard::with_api_layers(
        Router::new()
            .route("/health", get(status::health))
            .route("/status", get(status::read))
            .route("/timing", get(timing))
            .route("/retain", get(retain_status))
            .route("/retain/checkpoint", get(retain_checkpoint))
            .route("/retain/resolve", post(retain_resolve))
            .route("/events", get(events))
            .merge(logs::routes())
            .route("/discover", get(discover))
            .route("/sdo", get(sdo_upload))
            .merge(axis_capture::routes())
            .route("/engineering-state", get(engineering_history))
            .route("/engineering-state/refresh", post(engineering_refresh))
            .route("/system", get(system))
            .merge(commands::routes())
            .route("/history", get(history::<false>))
            .route("/history/previous", get(history::<true>))
            .route("/alarms", get(alarms_state))
            .route("/alarms/{id}/ack", post(alarms_ack))
            .route("/alarms-journal", get(alarms_journal))
            .route("/stop", post(stop_handler))
            .route("/api/runtime/operations", get(operation_routes::discover))
            .route(
                "/api/runtime/operations/{group}",
                get(operation_routes::status).post(operation_routes::command),
            )
            .route(
                "/api/runtime/operations/{group}/receipts/{id}",
                get(operation_routes::receipt),
            )
            .route("/api/hmi", get(hmi_list))
            .route("/api/hmi/{path}", get(hmi_get))
            .layer(axum::middleware::from_fn_with_state(
                Arc::<str>::from(state.handle.run_id()),
                panic_guard::select_run,
            )),
    )
    .with_state(state);

    // ---- Standalone HMI panel (optional) ----
    // With `--static-dir` pointing at the built web assets, operator
    // clients on the plant network open screens directly off this box:
    // `/hmi` lists the deployed screens, `/hmi/<screen>` renders one,
    // live against this runtime's own /events + /write. Assets resolve
    // through ServeDir; the panel shell is a separate vite entry
    // (`hmi.html`) so none of the IDE bundle loads on an edge client.
    // No flag: fall back to the deploy layout's sibling web/ so edges
    // whose unit predates `--static-dir` still serve the panel.
    let app = if let Some(dir) = static_dir {
        if !dir.join("hmi.html").exists() {
            // Routes still mount (they answer 404 with a hint) — this
            // warn is for the journal, where "why is /hmi empty" gets
            // debugged. A deploy without web assets lands here.
            tracing::warn!(static_dir = %dir.display(), "no hmi.html under --static-dir; panel disabled until assets arrive");
        }
        let panel = ia2_http::assets::panel(dir);
        app.route(
            "/",
            get(|| async { axum::response::Redirect::temporary("/hmi") }),
        )
        .route("/hmi", panel.clone())
        .route("/hmi/", panel.clone())
        .route("/hmi/{*rest}", panel)
        .fallback_service(ia2_http::assets::files(dir))
    } else {
        app
    };

    panic_guard::guard_browsers(app, browser_guard)
}

async fn timing(State(state): State<AppState>) -> Response {
    ia2_http::json::timing(state.handle.timing()).await
}

async fn retain_status(State(state): State<AppState>) -> Response {
    ia2_http::status::retain(&state.handle.retain().status())
}
async fn retain_checkpoint(State(state): State<AppState>) -> Response {
    ia2_http::json::CHECKPOINT
        .respond(move || {
            state.handle.retain().checkpoint().ok_or((
                StatusCode::CONFLICT,
                "no durability-confirmed RETAIN checkpoint from this run",
            ))
        })
        .await
}
async fn retain_resolve(
    State(state): State<AppState>,
    Json(request): Json<ia2_engine::retain::ResolveRequest>,
) -> Result<Json<ia2_engine::retain::ResolveResult>, (axum::http::StatusCode, String)> {
    let control = state.handle.retain();
    ia2_engine::background::run(move || control.resolve(&request))
        .await
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map(Json)
        .map_err(|e| (axum::http::StatusCode::CONFLICT, e))
}

async fn history<const PREVIOUS: bool>(
    State(state): State<AppState>,
    axum::extract::Query(q): axum::extract::Query<monitor::HistoryQuery>,
) -> Response {
    use monitor::history::HistoryError::*;
    ia2_http::json::HISTORY
        .respond(move || {
            q.resolve(&state.historian, PREVIOUS).map_err(|error| {
                let status = match error {
                    NoPrevious => StatusCode::NOT_FOUND,
                    InvalidFilter => StatusCode::BAD_REQUEST,
                    SeriesLimit | PointLimit => StatusCode::UNPROCESSABLE_ENTITY,
                };
                (status, error.to_string())
            })
        })
        .await
}

async fn alarms_state(State(state): State<AppState>) -> Json<Vec<ia2_engine::monitor::AlarmState>> {
    Json(state.alarms.lock().states())
}

async fn alarms_ack(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    _body: axum::body::Bytes,
) -> Result<Json<ia2_engine::monitor::AlarmState>, (StatusCode, String)> {
    let now_us = ia2_engine::monitor::wall_now_us();
    state
        .alarms
        .lock()
        .ack(&id, now_us)
        .map(Json)
        .map_err(|e| (StatusCode::NOT_FOUND, e))
}

#[derive(serde::Deserialize)]
struct JournalQuery {
    #[serde(default = "default_journal_limit")]
    limit: usize,
}

fn default_journal_limit() -> usize {
    100
}

async fn alarms_journal(
    State(state): State<AppState>,
    axum::extract::Query(q): axum::extract::Query<JournalQuery>,
) -> Json<Vec<ia2_engine::monitor::AlarmJournalEntry>> {
    Json(state.alarms.lock().journal(q.limit))
}

async fn hmi_list(State(state): State<AppState>) -> Response {
    let store = state.store.clone();
    ia2_http::json::document(None, move || {
        store
            .hmi_entries(project::ScreenList::Panel)
            .map(|rows| (axum::http::HeaderMap::new(), rows))
            .map_err(|error| hmi_read_error("", &error))
    })
    .await
}

async fn hmi_get(State(state): State<AppState>, AxumPath(path): AxumPath<String>) -> Response {
    let store = state.store.clone();
    ia2_http::json::document(None, move || {
        store
            .read_hmi(&path)
            .map(|doc| (axum::http::HeaderMap::new(), doc))
            .map_err(|error| hmi_read_error(&path, &error))
    })
    .await
}

/// Status and body for a failed `read_hmi` of the screen `path`.
///
/// - `InvalidName` (the screen name breaks the store's path grammar:
///   empty, an empty or dot-prefixed segment, `\` or `:`) is the caller's
///   mistake → 400, with the store's own message stating the rule. Same
///   status the IDE server answers for it.
/// - `HmiNotFound` → 404.
/// - `HmiCorrupt` stays 500, unlike the IDE server (which answers 400
///   because there the broken file is the user's own saved document):
///   here the request is fine and the DEPLOYED file is bad — a fault on
///   the edge box, not something the caller can fix by changing the request.
/// - Anything else (I/O, …) is a genuine server-side failure → 500.
fn hmi_read_error(path: &str, e: &StoreError) -> (StatusCode, String) {
    match e {
        StoreError::InvalidName(_) => (StatusCode::BAD_REQUEST, e.to_string()),
        StoreError::SourceLimit(_) => (StatusCode::PAYLOAD_TOO_LARGE, e.to_string()),
        StoreError::HmiNotFound(_) => (
            StatusCode::NOT_FOUND,
            format!("no HMI screen '{path}' in the deployed project"),
        ),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn events(
    State(state): State<AppState>,
    coding: ia2_http::Coding,
    Query(options): Query<ia2_http::telemetry::Subscription>,
) -> Response {
    let mut cursor = ia2_http::telemetry::Cursor::new(options, coding);
    // A slow subscriber skips superseded frames. All active clients
    // share the bytes of any frame they do observe.
    let rx = state.snapshot_tx.subscribe();
    let stream = BroadcastStream::new(rx)
        .filter_map(Result::ok)
        .then(move |frame| cursor.event(frame));
    let stream =
        futures_util::StreamExt::take_until(stream, wait_for_shutdown(state.shutdown.subscribe()));
    ia2_http::telemetry::events(coding, stream)
}

/// Per-device connect reports + discovered EtherCAT topology. Powers
/// `cs get edges/<n>/scan` — the IDE authors PDO maps against the real bus.
async fn discover(State(state): State<AppState>) -> Json<Vec<DeviceReport>> {
    Json(state.handle.device_reports())
}

#[derive(Serialize)]
struct Nic {
    name: String,
    mac: String,
    /// `up` / `down` / `unknown` from the kernel.
    operstate: String,
    /// Whether a link partner is detected (cable in + powered).
    carrier: bool,
}

#[derive(Serialize)]
struct SystemInfo {
    arch: String,
    os: String,
    /// Network interfaces — pick one for an EtherCAT device's `nic`.
    nics: Vec<Nic>,
    /// Serial device paths — pick one for a Modbus RTU device.
    serial_ports: Vec<String>,
}

/// Enumerate the edge's interfaces / serial ports / arch so the IDE can
/// author device configs against real facts (which NIC has carrier for
/// EtherCAT, which /dev/tty* exists for Modbus RTU) instead of guessing.
/// Non-privileged: reads /sys/class/net and lists /dev.
fn collect_system_info() -> SystemInfo {
    let mut nics = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let p = e.path();
            let read = |f: &str| std::fs::read_to_string(p.join(f)).unwrap_or_default();
            nics.push(Nic {
                mac: read("address").trim().to_string(),
                operstate: read("operstate").trim().to_string(),
                carrier: read("carrier").trim() == "1",
                name,
            });
        }
    }
    nics.sort_by(|a, b| a.name.cmp(&b.name));

    let mut serial_ports = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/dev") {
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            // USB-serial adapters (the common Modbus RTU case) + macOS
            // callout devices. `ttyS*` (builtin UARTs) are skipped — they
            // exist as nodes even with no hardware and just add noise.
            if n.starts_with("ttyUSB") || n.starts_with("ttyACM") || n.starts_with("cu.") {
                serial_ports.push(format!("/dev/{n}"));
            }
        }
    }
    serial_ports.sort();

    SystemInfo {
        arch: std::env::consts::ARCH.to_string(),
        os: std::env::consts::OS.to_string(),
        nics,
        serial_ports,
    }
}

/// Edge interfaces / serial ports / arch — powers `cs get edges/<n>/system`.
async fn system() -> Result<Json<SystemInfo>, (StatusCode, String)> {
    ia2_engine::background::run(collect_system_info)
        .await
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn stop_handler(
    State(state): State<AppState>,
    _body: axum::body::Bytes,
) -> impl IntoResponse {
    tracing::info!("received /stop");
    let _ = state.shutdown.send(true);
    Json(serde_json::json!({"ok": true}))
}

async fn sdo_upload(
    State(state): State<AppState>,
    Query(query): Query<ia2_engine::monitor::sdo::UploadQuery>,
) -> impl IntoResponse {
    let (status, body) = ia2_engine::monitor::sdo::upload(&state.handle, query).await;
    (
        StatusCode::from_u16(status).expect("SDO status code"),
        Json(body),
    )
}

async fn engineering_history(State(state): State<AppState>) -> axum::response::Response {
    match state
        .engineering
        .history(state.engineering_dir.clone())
        .await
    {
        Ok(history) => Json(history).into_response(),
        Err(message) => (StatusCode::SERVICE_UNAVAILABLE, message).into_response(),
    }
}

async fn engineering_refresh(
    State(state): State<AppState>,
    Json(target): Json<ia2_engine::monitor::engineering::EngineeringTarget>,
) -> axum::response::Response {
    match state
        .engineering
        .refresh(
            state.engineering_dir.clone(),
            state.project_name.clone(),
            target,
            state.handle.clone(),
        )
        .await
    {
        Ok(result) => Json(result).into_response(),
        Err((status, message)) => (
            StatusCode::from_u16(status).expect("engineering status"),
            message,
        )
            .into_response(),
    }
}

#[cfg(test)]
mod hmi_read_error_tests {
    use super::{hmi_read_error, StatusCode, StoreError};
    use project::ProjectStore;

    /// A store with one deployed screen `ok`, one unparseable screen
    /// `broken`, and a nested slug `loops/overview`.
    fn store_with_screens() -> (tempfile::TempDir, ProjectStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::create(dir.path().join("p"), "p").unwrap();
        store.create_hmi("ok", "Ok").unwrap();
        store.create_hmi("loops/overview", "Overview").unwrap();
        store.create_hmi("broken", "Broken").unwrap();
        std::fs::write(dir.path().join("p/hmi/broken.hmi.json"), "{ not json").unwrap();
        (dir, store)
    }

    /// What `GET /api/hmi/{path}` answers when `read_hmi` fails for `path`.
    fn answer(store: &ProjectStore, path: &str) -> (StatusCode, String) {
        let e = store
            .read_hmi(path)
            .err()
            .unwrap_or_else(|| panic!("'{path}' unexpectedly read"));
        hmi_read_error(path, &e)
    }

    #[test]
    fn a_screen_name_the_store_rejects_is_a_bad_request() {
        let (_dir, store) = store_with_screens();
        // Every shape `validate_path` refuses: empty, empty segment (leading,
        // trailing, doubled), dot-prefixed segment, backslash, colon.
        for bad in [
            "", "/a", "a/", "a//b", ".x", "..", "a/.x", "a/../b", "a\\b", "a:b",
        ] {
            let (status, body) = answer(&store, bad);
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "'{bad}' is the caller's mistake, not a server bug"
            );
            assert!(
                body.contains("invalid name") && body.contains("must be non-empty"),
                "the body must state the naming rule, got: {body}"
            );
        }
    }

    #[test]
    fn a_well_formed_name_with_no_screen_is_still_404_with_its_text() {
        let (_dir, store) = store_with_screens();
        for absent in ["ghost", "loops/ghost", "ok/child"] {
            let (status, body) = answer(&store, absent);
            assert_eq!(status, StatusCode::NOT_FOUND, "'{absent}'");
            assert_eq!(
                body,
                format!("no HMI screen '{absent}' in the deployed project"),
                "the 404 text is unchanged"
            );
        }
    }

    #[test]
    fn a_deployed_screen_that_will_not_parse_is_a_server_fault() {
        // The request is fine; the file on the edge box is bad. Deliberately
        // 500 here although the IDE server answers 400 for the same error.
        let (_dir, store) = store_with_screens();
        let (status, body) = answer(&store, "broken");
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.contains("not a valid document"), "got: {body}");
    }

    #[test]
    fn other_store_failures_stay_500() {
        let io = StoreError::Io(std::io::Error::other("disk gone"));
        let (status, body) = hmi_read_error("ok", &io);
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.contains("disk gone"), "got: {body}");
        // A variant `read_hmi` never returns still lands on the fall-through,
        // not on 400/404 by accident.
        let other = StoreError::PouNotFound("x".into());
        assert_eq!(
            hmi_read_error("ok", &other).0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn the_valid_screens_the_other_cases_rely_on_do_read() {
        // Guards the fixtures above: if `ok` / the nested slug stopped
        // reading, the "absent" and "broken" cases would prove nothing.
        let (_dir, store) = store_with_screens();
        assert!(store.read_hmi("ok").is_ok());
        assert!(store.read_hmi("loops/overview").is_ok());
    }
}
