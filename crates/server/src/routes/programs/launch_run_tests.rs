use super::launch_run;
use crate::events::AppEvent;
use crate::state::AppState;
use std::time::Duration;

fn state() -> AppState {
    AppState::new(None, None)
}

/// Spawn a one-unit run of a counting PROGRAM and launch it the way
/// `POST /api/run` does after compiling.
fn launch(state: &AppState, start_fails: bool) -> ia2_engine::ProgramHandle {
    let mut compiled = ia2_engine::compile(
        "PROGRAM main\n\
            VAR x : INT; END_VAR\n\
            x := x + 1;\n\
        END_PROGRAM",
    )
    .expect("program compiles");
    if start_fails {
        // `start()` refuses a program that declares no call depth,
        // before any init code runs.
        compiled.max_call_depth = 0;
    }
    let unit = ia2_engine::ProgramUnit {
        instance: "main_inst".into(),
        task_name: "t".into(),
        interval_ms: 10,
        priority: 1,
        compiled,
    };
    let handle = ia2_engine::spawn_units(
        vec![unit],
        Vec::new(),
        Vec::new(),
        None,
        project::WriteGovernance::default(),
    );
    launch_run(
        state,
        state.program.lock(),
        super::RunningProgram {
            project_name: "p".into(),
            handle: handle.clone(),
            info: super::RunningInfo::Scheduled {
                programs: vec!["main".into()],
            },
            layout: project::RuntimeLayout {
                program_instances: vec!["main_inst".into()],
                devices: vec![],
            },
        },
        handle.subscribe(),
        Default::default(),
    );
    handle
}

/// A run whose VM fails to start must not stay registered as running.
/// It did: Run answered ok, the program slot kept the dead run, and
/// `/api/runtime/status` said `running: true`, `scan_count: 0`,
/// `last_error: null` with no `Error` or `Stopped` event, for good.
#[tokio::test]
async fn a_run_whose_vm_fails_to_start_is_not_left_running() {
    let state = state();
    let mut events = state.event_tx.subscribe();
    launch(&state, true);

    let mut seen = Vec::new();
    let stopped = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.expect("event channel open") {
                AppEvent::Started => seen.push("started"),
                AppEvent::Error(_) => seen.push("error"),
                AppEvent::Stopped => {
                    seen.push("stopped");
                    break;
                }
                _ => {}
            }
        }
    })
    .await;
    assert!(stopped.is_ok(), "no Stopped event; saw {seen:?}");
    assert_eq!(seen, ["started", "error", "stopped"]);
    assert!(
        state.program.lock().is_none(),
        "the dead run holds the slot"
    );
    let err = state
        .telemetry_owner
        .read()
        .as_ref()
        .and_then(|run| run.last_error.clone())
        .expect("last_error is set");
    assert!(
        err.contains("failed to start") && err.contains("main_inst"),
        "{err}"
    );
}

/// A handle to a run that traps on its first scan, spawned without being
/// launched (so it never occupies the program slot).
fn spawn_trapping() -> ia2_engine::ProgramHandle {
    let compiled = ia2_engine::compile(
        "PROGRAM main\n\
            VAR x : DINT; z : DINT; END_VAR\n\
            x := 1 / z;\n\
        END_PROGRAM",
    )
    .expect("program compiles");
    let unit = ia2_engine::ProgramUnit {
        instance: "old_inst".into(),
        task_name: "t".into(),
        interval_ms: 10,
        priority: 1,
        compiled,
    };
    ia2_engine::spawn_units(
        vec![unit],
        Vec::new(),
        Vec::new(),
        None,
        project::WriteGovernance::default(),
    )
}

/// A fault belongs to the run that had it. If a newer run owns the slot
/// by the time an older run's fault is reported, the newer run must not
/// inherit the error or a `Stopped` event, and keeps its slot.
#[tokio::test]
async fn a_fault_from_a_replaced_run_is_not_reported_against_the_newer_run() {
    let state = state();
    let old = spawn_trapping();
    tokio::time::timeout(
        Duration::from_secs(5),
        old.fault_watch().wait_for(|f| f.is_some()),
    )
    .await
    .expect("the trap is recorded")
    .expect("watch open");
    let newer = launch(&state, false);
    let mut events = state.event_tx.subscribe();

    super::settle_fault(&state, &old);

    assert!(
        state
            .telemetry_owner
            .read()
            .as_ref()
            .is_none_or(|run| run.last_error.is_none()),
        "the newer run was marked failed"
    );
    assert!(state
        .program
        .lock()
        .as_ref()
        .is_some_and(|rp| rp.handle.same_run(&newer)));
    assert!(
        events.try_recv().is_err(),
        "no Error or Stopped for the newer run"
    );
    tokio::time::timeout(Duration::from_secs(5), newer.shutdown())
        .await
        .expect("shutdown");
}

/// The other half: with nothing newer in the slot, the fault is reported,
/// the slot is released, and the run is retired rather than forgotten.
#[tokio::test]
async fn a_fault_with_no_newer_run_is_reported_and_the_run_is_retired() {
    let state = state();
    let mut events = state.event_tx.subscribe();
    let dead = spawn_trapping();
    // A stop releases the live slot but keeps the telemetry owner.
    *state.telemetry_owner.write() = Some(super::RunOwner::new("p".into(), &dead));
    tokio::time::timeout(
        Duration::from_secs(5),
        dead.fault_watch().wait_for(|f| f.is_some()),
    )
    .await
    .expect("the trap is recorded")
    .expect("watch open");

    super::settle_fault(&state, &dead);

    let err = state
        .telemetry_owner
        .read()
        .as_ref()
        .and_then(|run| run.last_error.clone())
        .expect("last_error is set");
    assert!(err.contains("old_inst"), "{err}");
    assert!(matches!(events.try_recv(), Ok(AppEvent::Error(_))));
    assert!(matches!(events.try_recv(), Ok(AppEvent::Stopped)));
    // Retired exactly once even if reported again (a stop racing the
    // fault forwarder does this).
    super::settle_fault(&state, &dead);
    assert!(state.draining.lock().len() <= 1);
    state
        .wait_until_drained(Duration::from_secs(5))
        .await
        .expect("the dead run finishes tearing down");
}

/// Closing a project stops its run but not another project's, and the
/// stopped run stays tracked until its scan thread has finished.
#[tokio::test]
async fn closing_a_project_retires_only_its_own_run() {
    let state = state();
    let run = launch(&state, false); // registered under project "p"

    super::stop_program_of(&state, "other");
    assert!(
        state.program.lock().is_some(),
        "another project's close stopped this run"
    );
    assert!(state.draining.lock().is_empty());

    super::stop_program_of(&state, "p");
    assert!(state.program.lock().is_none());
    assert_eq!(state.draining.lock().len(), 1, "the stopped run is tracked");
    state
        .wait_until_drained(Duration::from_secs(5))
        .await
        .expect("teardown ends");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), run.shutdown())
            .await
            .is_ok()
    );
}

/// The other side: a run that starts stays registered, error-free.
#[tokio::test]
async fn a_run_that_starts_stays_registered() {
    let state = state();
    let handle = launch(&state, false);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(state
        .program
        .lock()
        .as_ref()
        .is_some_and(|rp| rp.handle.same_run(&handle)));
    assert!(state
        .telemetry_owner
        .read()
        .as_ref()
        .is_none_or(|run| run.last_error.is_none()));
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}
