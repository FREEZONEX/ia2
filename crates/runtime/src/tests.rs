//! Runtime status and lifecycle checks using live scan threads.
use crate::status::health_of;

/// The policy a project that declares nothing runs with.
fn default_policy() -> ia2_engine::monitor::SupervisionInForce {
    crate::supervisor::Policy::from(&project::SupervisionConfig::default()).in_force()
}

/// Spawn a one-unit run of `body` (the statements of PROGRAM main,
/// which declares `x` and `z : INT`).
pub(crate) fn spawn_main(body: &str) -> ia2_engine::ProgramHandle {
    let compiled = ia2_engine::compile(&format!(
        "PROGRAM main\n VAR x : INT; z : INT; END_VAR\n {body}\nEND_PROGRAM"
    ))
    .expect("program compiles");
    ia2_engine::spawn_units(
        vec![ia2_engine::ProgramUnit {
            instance: "main_inst".into(),
            task_name: "t".into(),
            interval_ms: 10,
            priority: 1,
            compiled,
        }],
        Vec::new(),
        Vec::new(),
        None,
        project::WriteGovernance::default(),
    )
}

/// `/health` said `"status": "ok"` and nothing else for a runtime whose
/// program had died, so `cs probe` and the IDE's edge badge reported a
/// dead edge as running. It now carries the fault, `status` unchanged.
#[tokio::test]
async fn health_carries_the_fault_of_a_program_that_died() {
    let handle = spawn_main("x := 1 / z;");
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        handle.fault_watch().wait_for(|f| f.is_some()),
    )
    .await
    .expect("the division by zero traps within 5 s")
    .expect("the trap is recorded as a fault");

    let body = serde_json::to_value(health_of(
        &handle,
        0,
        1,
        crate::tap::TapStatus::new().health(),
        0,
        default_policy(),
    ))
    .unwrap();
    assert_eq!(body["status"], "ok", "the process still answers");
    let fault = body["fault"].as_str().expect("fault is a string");
    assert!(fault.contains("main_inst"), "{fault}");
}

#[tokio::test]
async fn health_of_a_running_program_has_a_null_fault() {
    let handle = spawn_main("x := x + 1;");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let body = serde_json::to_value(health_of(
        &handle,
        0,
        1,
        crate::tap::TapStatus::new().health(),
        0,
        default_policy(),
    ))
    .unwrap();
    assert_eq!(body["status"], "ok");
    assert!(
        body.get("fault").is_some_and(|f| f.is_null()),
        "present and null, so clients can rely on the key: {body}"
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// A snapshot task that has ended, watched by the real supervisor against a
/// real run: under `safe_state` the outputs are latched off once the grace
/// runs out, and say why; under `report` (the default) nothing is stopped,
/// however long it stays lost.
#[tokio::test]
async fn the_supervisor_latches_the_outputs_only_when_the_project_asks_for_it() {
    use ia2_engine::monitor::SnapshotTapHealth;
    use project::SupervisionAction;
    use std::time::Duration;

    async fn lost_tap() -> std::sync::Arc<crate::tap::TapStatus> {
        // A tap that ended: `run` clears `running` as it goes away.
        let (tx, rx) = tokio::sync::broadcast::channel(2);
        let status = crate::tap::TapStatus::new();
        let task = tokio::spawn(crate::tap::run(rx, vec![], status.clone()));
        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;
        drop(tx);
        let health: SnapshotTapHealth = status.health();
        assert!(!health.running, "the tap is lost");
        status
    }

    for (on_loss, expect_latched) in [
        (SupervisionAction::SafeState, true),
        (SupervisionAction::Report, false),
    ] {
        let handle = spawn_main("x := x + 1;");
        let tap = lost_tap().await;
        let alarms = std::sync::Arc::new(parking_lot::Mutex::new(
            ia2_engine::monitor::AlarmEngine::default(),
        ));
        let supervisor = tokio::spawn(crate::supervisor::supervise_every(
            Duration::from_millis(20),
            tap,
            handle.clone(),
            alarms.clone(),
            crate::supervisor::SupervisionStatus::new(crate::supervisor::Policy {
                on_loss,
                grace: Duration::from_millis(100),
            }),
        ));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(handle.watchdog_tripped(), expect_latched, "{on_loss:?}");
        // Whatever the policy, the loss is a standing alarm in the list.
        let listed = alarms.lock().states();
        let sup = listed
            .iter()
            .find(|a| a.id == project::SUPERVISION_ALARM_ID)
            .unwrap_or_else(|| panic!("{on_loss:?}: not in the alarm list: {listed:?}"));
        assert!(sup.active && sup.standing(), "{on_loss:?}: {sup:?}");
        assert!(sup.message.contains("has stopped"), "{sup:?}");
        if expect_latched {
            let reason = handle.latch_reason().expect("a latched run says why");
            assert!(
                reason.contains("alarm supervision lost") && reason.contains("has stopped"),
                "{reason}"
            );
        } else {
            assert_eq!(handle.latch_reason(), None, "report stops nothing");
        }
        supervisor.abort();
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }
}

/// The alarm engine being wedged is one way alarm evaluation gets lost, and
/// the supervisor must not be taken down with it: the policy still acts on
/// time while the engine's lock is held elsewhere, and the alarm appears as
/// soon as the lock is free.
#[tokio::test]
async fn a_wedged_alarm_engine_does_not_stop_the_supervisor_or_its_policy() {
    use std::time::Duration;

    let handle = spawn_main("x := x + 1;");
    let (tx, rx) = tokio::sync::broadcast::channel(2);
    let tap = crate::tap::TapStatus::new();
    let task = tokio::spawn(crate::tap::run(rx, vec![], tap.clone()));
    tokio::task::yield_now().await;
    task.abort();
    let _ = task.await;
    drop(tx);

    let alarms = std::sync::Arc::new(parking_lot::Mutex::new(
        ia2_engine::monitor::AlarmEngine::default(),
    ));
    // Another thread holds the engine's lock for 700 ms, as if it were stuck.
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let wedge = {
        let alarms = alarms.clone();
        std::thread::spawn(move || {
            let _guard = alarms.lock();
            held_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(700));
        })
    };
    held_rx.recv().expect("the other thread holds the lock");
    let supervisor = tokio::spawn(crate::supervisor::supervise_every(
        Duration::from_millis(20),
        tap,
        handle.clone(),
        alarms.clone(),
        crate::supervisor::SupervisionStatus::new(crate::supervisor::Policy {
            on_loss: project::SupervisionAction::SafeState,
            grace: Duration::from_millis(100),
        }),
    ));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        handle.watchdog_tripped(),
        "the policy must act even though the alarm engine cannot be locked"
    );

    wedge.join().unwrap(); // the lock is free again
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        alarms
            .lock()
            .states()
            .iter()
            .any(|a| a.id == project::SUPERVISION_ALARM_ID && a.active),
        "and the alarm appears once the engine is free"
    );
    supervisor.abort();
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// While alarm evaluation is lost, `/health` says for how long and, under
/// `safe_state`, how long is left before the outputs are latched; both are
/// `null` while nothing is lost, and after the latch (the latch itself, and
/// its reason, are then the answer). A panel shows these to the operator.
#[tokio::test]
async fn health_says_how_long_alarms_have_been_lost_and_when_the_policy_acts() {
    use crate::supervisor::{Policy, SupervisionStatus};
    use project::SupervisionAction;
    use std::time::Duration;

    async fn lost_tap() -> std::sync::Arc<crate::tap::TapStatus> {
        let (tx, rx) = tokio::sync::broadcast::channel(2);
        let status = crate::tap::TapStatus::new();
        let task = tokio::spawn(crate::tap::run(rx, vec![], status.clone()));
        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;
        drop(tx);
        status
    }
    let alarms = || {
        std::sync::Arc::new(parking_lot::Mutex::new(
            ia2_engine::monitor::AlarmEngine::default(),
        ))
    };

    // safe_state with a long grace: lost, and a countdown that has not run out.
    let handle = spawn_main("x := x + 1;");
    let status = SupervisionStatus::new(Policy {
        on_loss: SupervisionAction::SafeState,
        grace: Duration::from_secs(60),
    });
    let nothing = status.in_force();
    assert_eq!((nothing.lost_for_ms, nothing.latch_in_ms), (None, None));
    let supervisor = tokio::spawn(crate::supervisor::supervise_every(
        Duration::from_millis(20),
        lost_tap().await,
        handle.clone(),
        alarms(),
        status.clone(),
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let body = serde_json::to_value(health_of(
        &handle,
        0,
        1,
        crate::tap::TapStatus::new().health(),
        0,
        status.in_force(),
    ))
    .unwrap();
    let lost_for = body["supervision"]["lost_for_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("lost_for_ms: {body}"));
    let latch_in = body["supervision"]["latch_in_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("latch_in_ms: {body}"));
    assert!((100..5_000).contains(&lost_for), "{body}");
    assert!(
        (55_000..60_000).contains(&latch_in),
        "60 s grace, a fraction of a second used: {body}"
    );
    assert!(!handle.watchdog_tripped(), "the grace has not run out");
    supervisor.abort();
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");

    // The same loss under `report`: how long, and nothing pending. Then a
    // short-grace `safe_state`: once it has latched there is nothing pending
    // either, while it is still lost.
    for (on_loss, grace) in [
        (SupervisionAction::Report, Duration::from_secs(30)),
        (SupervisionAction::SafeState, Duration::from_millis(100)),
    ] {
        let handle = spawn_main("x := x + 1;");
        let status = SupervisionStatus::new(Policy { on_loss, grace });
        let supervisor = tokio::spawn(crate::supervisor::supervise_every(
            Duration::from_millis(20),
            lost_tap().await,
            handle.clone(),
            alarms(),
            status.clone(),
        ));
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = status.in_force();
        assert!(
            now.lost_for_ms.is_some(),
            "{on_loss:?}: still lost: {now:?}"
        );
        assert_eq!(
            now.latch_in_ms, None,
            "{on_loss:?}: nothing pending: {now:?}"
        );
        assert_eq!(
            handle.watchdog_tripped(),
            on_loss == SupervisionAction::SafeState
        );
        supervisor.abort();
        tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
            .await
            .expect("shutdown");
    }

    // Latched by someone else already (the scan watchdog, say): alarm
    // evaluation is lost, but there is nothing left for the policy to do.
    let handle = spawn_main("x := x + 1;");
    assert!(handle.latch_outputs_off("scan watchdog").await.unwrap());
    let status = SupervisionStatus::new(Policy {
        on_loss: SupervisionAction::SafeState,
        grace: Duration::from_secs(60),
    });
    let supervisor = tokio::spawn(crate::supervisor::supervise_every(
        Duration::from_millis(20),
        lost_tap().await,
        handle.clone(),
        alarms(),
        status.clone(),
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let now = status.in_force();
    assert!(now.lost_for_ms.is_some(), "still lost: {now:?}");
    assert_eq!(now.latch_in_ms, None, "already latched: {now:?}");
    assert_eq!(handle.latch_reason().as_deref(), Some("scan watchdog"));
    supervisor.abort();
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// `/health` says which alarm-supervision policy this process is enforcing.
/// A reader compares it with what the project declares: a runtime that does
/// not know the setting omits the key, and a declared `safe_state` is then
/// not in force.
#[tokio::test]
async fn health_reports_the_alarm_supervision_policy_in_force() {
    use project::{SupervisionAction, SupervisionConfig};

    let handle = spawn_main("x := x + 1;");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let tap = crate::tap::TapStatus::new().health();

    let report =
        serde_json::to_value(health_of(&handle, 0, 1, tap.clone(), 0, default_policy())).unwrap();
    assert_eq!(report["supervision"]["on_loss"], "report", "{report}");
    assert_eq!(report["supervision"]["grace_secs"], 30);
    // Present and null while nothing is lost: absent would read as a runtime
    // that predates the fields.
    for key in ["lost_for_ms", "latch_in_ms"] {
        assert!(
            report["supervision"].get(key).is_some_and(|v| v.is_null()),
            "{key}: {report}"
        );
    }

    let safe = crate::supervisor::Policy::from(&SupervisionConfig {
        on_loss: SupervisionAction::SafeState,
        grace_secs: 45,
    })
    .in_force();
    let body = serde_json::to_value(health_of(&handle, 0, 1, tap, 0, safe)).unwrap();
    assert_eq!(body["supervision"]["on_loss"], "safe_state", "{body}");
    assert_eq!(body["supervision"]["grace_secs"], 45);
    tokio::time::timeout(std::time::Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// The latch is one flag, `watchdog_tripped`, whoever set it. `/health`
/// says why, so a reader does not blame the scan watchdog for a latch the
/// project's supervision policy asked for.
#[tokio::test]
async fn health_says_why_the_outputs_are_latched() {
    let handle = spawn_main("x := x + 1;");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let healthy = crate::tap::TapStatus::new().health();
    let before = serde_json::to_value(health_of(
        &handle,
        0,
        1,
        healthy.clone(),
        0,
        default_policy(),
    ))
    .unwrap();
    assert_eq!(before["watchdog_tripped"], false);
    assert!(before["failsafe_status"].is_null());
    assert!(
        before["latch_reason"].is_null(),
        "present and null: {before}"
    );

    assert!(handle
        .latch_outputs_off("alarm supervision lost for 30 s")
        .await
        .unwrap());
    let after =
        serde_json::to_value(health_of(&handle, 0, 1, healthy, 0, default_policy())).unwrap();
    assert_eq!(after["watchdog_tripped"], true);
    assert_eq!(after["failsafe_status"]["pending"], serde_json::json!([]));
    assert_eq!(
        after["failsafe_status"]["unconfirmed"],
        serde_json::json!([])
    );
    assert_eq!(after["latch_reason"], "alarm supervision lost for 30 s");
    tokio::time::timeout(std::time::Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// `/health` says whether history and alarms are still being fed: a
/// program that keeps scanning while its tap is gone must not read as
/// healthy, and an older client that ignores the key must still parse
/// the rest (it is a new key, not a changed one).
#[tokio::test]
async fn health_carries_the_snapshot_tap_state() {
    let handle = spawn_main("x := x + 1;");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let tap = ia2_engine::monitor::SnapshotTapHealth {
        running: false,
        faults: 7,
        last_fault: Some("the alarms stage panicked on scan 12: boom".into()),
        stalled_for_ms: Some(2500),
        last_fault_age_ms: Some(300),
    };
    let body = serde_json::to_value(health_of(&handle, 12, 1, tap, 0, default_policy())).unwrap();
    assert_eq!(body["status"], "ok", "the process still answers");
    assert_eq!(body["snapshot_tap"]["running"], false);
    assert_eq!(body["snapshot_tap"]["faults"], 7);
    assert_eq!(body["snapshot_tap"]["stalled_for_ms"], 2500);
    assert_eq!(body["snapshot_tap"]["last_fault_age_ms"], 300);
    assert!(body["snapshot_tap"]["last_fault"]
        .as_str()
        .is_some_and(|t| t.contains("alarms stage panicked")));

    let healthy = crate::tap::TapStatus::new().health();
    let body =
        serde_json::to_value(health_of(&handle, 0, 1, healthy, 0, default_policy())).unwrap();
    assert_eq!(body["snapshot_tap"]["running"], true);
    assert!(body["snapshot_tap"]["last_fault"].is_null(), "{body}");
    assert!(body["snapshot_tap"]["stalled_for_ms"].is_null(), "{body}");
    tokio::time::timeout(std::time::Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// A provenance stamp that silently degrades to an empty string is worse
/// than none — `/status` would serve a field that looks answered. Assert
/// the shape, including the honest `unknown` fallback.
#[test]
fn the_build_stamp_is_present_and_shaped() {
    let commit = env!("IA2_BUILD_COMMIT");
    let rustc = env!("IA2_BUILD_RUSTC");
    assert!(!commit.is_empty(), "commit stamp must never be empty");
    assert!(!rustc.is_empty(), "rustc stamp must never be empty");
    assert!(
        rustc == "unknown" || rustc.starts_with("rustc "),
        "rustc stamp should be a version line or the honest fallback: {rustc}"
    );
    eprintln!("build stamp: commit={commit} rustc={rustc}");
}
