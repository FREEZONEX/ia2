//! `POST /api/run` must not start a run while the previous one is still
//! failsafing and tearing down its devices. Complete the cancellable seed
//! read and hold a real poll open on an established connection. Even an
//! immediate Stop must let that adapter finish its cleanup.

use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    routing::post,
    Router,
};
use tower::ServiceExt;

use crate::state::AppState;

const HOLD: Duration = Duration::from_millis(1200);

async fn hold_active_poll(listener: &TcpListener) -> TcpStream {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut read = [0u8; 12];
        stream.read_exact(&mut read).await.unwrap();
        assert_eq!(&read[7..], &[1, 0, 0, 0, 1]);
        // Reply to Read Coils at offset 0 with one byte of zeroes.
        read[5] = 4;
        read[8] = 1;
        stream.write_all(&read[..10]).await.unwrap();
        stream.read_exact(&mut read).await.unwrap();
        assert_eq!(&read[7..], &[1, 0, 0, 0, 1]);
        stream
    })
    .await
    .expect("a connected adapter must begin polling")
}

pub(super) fn modbus_device(name: &str, addr: std::net::SocketAddr) -> project::Device {
    project::Device {
        name: name.into(),
        config: project::ProtocolConfig::Modbus(project::ModbusConfig {
            transport: project::ModbusTransport::Tcp(project::ModbusTcpParams {
                host: addr.ip().to_string(),
                port: addr.port(),
            }),
            slave_id: 1,
            poll_interval_ms: 20,
            timeout_ms: Some(HOLD.as_millis() as u32),
            reconnect_backoff_ms: None,
            inter_frame_delay_ms: None,
            max_span_gap: None,
            unhealthy_after_failures: None,
            output_refresh_ms: None,
            // The adapter's connect-time seed read has to ask something
            // of the silent slave, or it connects at once.
            channels: vec![project::ModbusChannel {
                name: "c0".into(),
                kind: project::ModbusChannelKind::Coil,
                address: 0,
                data_type: Default::default(),
                word_order: Default::default(),
                access: Default::default(),
                scale: None,
                bit: None,
                deadband: None,
                failsafe: None,
            }],
        }),
    }
}

const IDLE: &str = "PROGRAM main\n VAR x : INT; END_VAR\n x := x + 1;\nEND_PROGRAM";
const TRAP: &str = "PROGRAM main\n VAR x : DINT; z : DINT := 1; END_VAR\n x := 1 / z;\nEND_PROGRAM";

pub(super) fn app_with(
    dir: &std::path::Path,
    source: &str,
    device: project::Device,
    handover_timeout: Duration,
) -> (Router, AppState) {
    let store = project::ProjectStore::create(dir.join("p"), "p").unwrap();
    store.write_pou_source("main", source).unwrap();
    store.write_device(&device).unwrap();
    let mut state = AppState::new(None, None);
    state.run_handover_timeout = handover_timeout;
    state.projects.lock().insert_and_activate(store).unwrap();
    let app = Router::new()
        .route("/api/run", post(super::run))
        .route("/api/stop", post(super::stop))
        .with_state(state.clone());
    (app, state)
}

pub(super) async fn post_run(app: &Router) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(
            Request::post("/api/run")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"program":"main"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

pub(super) async fn post_stop(app: &Router) {
    let response = app
        .clone()
        .oneshot(Request::post("/api/stop").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

pub(super) fn current(state: &AppState) -> ia2_engine::ProgramHandle {
    state
        .program
        .lock()
        .as_ref()
        .expect("a run owns the slot")
        .handle
        .clone()
}

async fn finished(handle: &ia2_engine::ProgramHandle) -> bool {
    tokio::time::timeout(Duration::from_millis(100), handle.shutdown())
        .await
        .is_ok()
}

/// Replacing a run used to stop the old one without waiting: the new run
/// connected while the old scan thread was still failsafing and shutting
/// its devices down, and the old run's last device calls could land
/// after the new run's first outputs.
#[tokio::test]
async fn a_new_run_waits_for_the_replaced_run_to_finish_tearing_down() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (app, state) = app_with(
        dir.path(),
        IDLE,
        modbus_device("field", addr),
        crate::state::RUN_HANDOVER_TIMEOUT,
    );

    assert_eq!(post_run(&app).await.0, StatusCode::OK);
    let _active = hold_active_poll(&listener).await;
    let first = current(&state);
    let asked = Instant::now();
    assert_eq!(post_run(&app).await.0, StatusCode::OK);

    assert!(
        asked.elapsed() >= Duration::from_millis(700),
        "the second run started after only {:?}",
        asked.elapsed()
    );
    assert!(
        finished(&first).await,
        "the new run started while the old scan thread still ran"
    );
    assert!(!state
        .program
        .lock()
        .as_ref()
        .is_some_and(|rp| rp.handle.same_run(&first)));
    post_stop(&app).await;
    state
        .wait_until_drained(Duration::from_secs(10))
        .await
        .expect("teardown ends");
}

/// `POST /api/stop` returns at once, but the run is still tearing down;
/// the next start has to wait for that.
#[tokio::test]
async fn a_run_started_after_stop_waits_for_the_stopped_run() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (app, state) = app_with(
        dir.path(),
        IDLE,
        modbus_device("field", addr),
        crate::state::RUN_HANDOVER_TIMEOUT,
    );

    assert_eq!(post_run(&app).await.0, StatusCode::OK);
    let _active = hold_active_poll(&listener).await;
    let first = current(&state);
    post_stop(&app).await;
    assert!(state.program.lock().is_none());
    assert_eq!(
        state.draining.lock().len(),
        1,
        "a stopped run is tracked until its thread has finished"
    );
    let asked = Instant::now();
    assert_eq!(post_run(&app).await.0, StatusCode::OK);

    assert!(
        asked.elapsed() >= Duration::from_millis(700),
        "started after only {:?}",
        asked.elapsed()
    );
    assert!(finished(&first).await);
    post_stop(&app).await;
    state
        .wait_until_drained(Duration::from_secs(10))
        .await
        .expect("teardown ends");
}

/// A start that cannot get the devices to itself is refused, saying why,
/// and starts nothing; once the old run has finished, a start works.
#[tokio::test]
async fn a_start_is_refused_while_the_previous_run_is_still_tearing_down() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (app, state) = app_with(
        dir.path(),
        IDLE,
        modbus_device("field", addr),
        Duration::from_millis(150),
    );

    assert_eq!(post_run(&app).await.0, StatusCode::OK);
    let _active = hold_active_poll(&listener).await;
    let (status, body) = post_run(&app).await;

    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("still shutting down"), "{body}");
    assert!(
        state.program.lock().is_none(),
        "a refused start must not leave a run behind"
    );
    assert_eq!(state.draining.lock().len(), 1);

    state
        .wait_until_drained(Duration::from_secs(10))
        .await
        .expect("teardown ends");
    assert_eq!(post_run(&app).await.0, StatusCode::OK);
    assert!(state.program.lock().is_some());
    post_stop(&app).await;
    state
        .wait_until_drained(Duration::from_secs(10))
        .await
        .expect("teardown ends");
}

/// Several `POST /api/run` at once must leave exactly one run behind. Each
/// later start retires the one before it; if two starts overlapped, one
/// run would be displaced from the slot without being stopped and would
/// keep publishing snapshots for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_starts_leave_exactly_one_run() {
    const STARTS: usize = 8;
    let dir = tempfile::tempdir().unwrap();
    let store = project::ProjectStore::create(dir.path().join("p"), "p").unwrap();
    store.write_pou_source("main", IDLE).unwrap();
    let state = AppState::new(None, None);
    state.projects.lock().insert_and_activate(store).unwrap();
    let app = Router::new()
        .route("/api/run", post(super::run))
        .route("/api/stop", post(super::stop))
        .with_state(state.clone());

    let mut starts = tokio::task::JoinSet::new();
    for _ in 0..STARTS {
        let app = app.clone();
        starts.spawn(async move { post_run(&app).await.0 });
    }
    while let Some(status) = starts.join_next().await {
        assert_eq!(status.unwrap(), StatusCode::OK);
    }
    assert!(state.program.lock().is_some());

    post_stop(&app).await;
    state
        .wait_until_drained(Duration::from_secs(10))
        .await
        .expect("teardown ends");
    // Everything is stopped and drained: no snapshot may still arrive.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let before = state
        .last_snapshot
        .borrow()
        .as_ref()
        .map(|s| s.timestamp_us);
    tokio::time::sleep(Duration::from_millis(350)).await;
    let after = state
        .last_snapshot
        .borrow()
        .as_ref()
        .map(|s| s.timestamp_us);
    assert_eq!(
        before, after,
        "a run is still publishing after everything was stopped"
    );
}

/// A run that faults leaves the program slot when the fault is reported,
/// long before its teardown ends. It must stay tracked until then, or the
/// next start would not know there is anything to wait for.
#[tokio::test]
async fn a_faulted_run_stays_tracked_until_its_thread_has_finished() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (app, state) = app_with(
        dir.path(),
        TRAP,
        modbus_device("field", listener.local_addr().unwrap()),
        crate::state::RUN_HANDOVER_TIMEOUT,
    );

    assert_eq!(post_run(&app).await.0, StatusCode::OK);
    let _active = hold_active_poll(&listener).await;
    let first = current(&state);
    first.write_variable("z", 0).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while state
        .telemetry_owner
        .read()
        .as_ref()
        .is_none_or(|run| run.last_error.is_none())
    {
        assert!(Instant::now() < deadline, "the trap was never reported");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(
        state.program.lock().is_none(),
        "the faulted run left the slot"
    );
    assert_eq!(
        state.draining.lock().len(),
        1,
        "but it is still tearing down, and must be tracked"
    );
    state
        .wait_until_drained(Duration::from_secs(10))
        .await
        .expect("teardown ends");
    assert!(finished(&first).await);
}
