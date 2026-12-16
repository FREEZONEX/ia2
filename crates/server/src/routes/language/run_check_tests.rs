use super::{run_check, CHECK_ABORTED_CODE, CHECK_PANIC_CODE};

#[tokio::test]
async fn run_check_when_check_returns_then_its_diagnostics_pass_through() {
    let diags = run_check(|| {
        vec![super::CheckDiagnostic::project(
            "P0002",
            "Syntax error".into(),
        )]
    })
    .await;
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].code, "P0002");
    assert!(
        run_check(Vec::new).await.is_empty(),
        "a clean check stays empty"
    );
}

#[tokio::test]
async fn run_check_when_check_panics_with_str_then_error_diagnostic_not_empty() {
    let diags = run_check(|| panic!("no group at index")).await;
    assert_eq!(diags.len(), 1, "a panic must not look like a clean file");
    assert_eq!(diags[0].severity, "error");
    assert_eq!(diags[0].code, CHECK_PANIC_CODE);
    assert!(
        diags[0].message.contains("no group at index"),
        "{}",
        diags[0].message
    );
    assert!(
        diags[0].message.contains("NOT checked"),
        "{}",
        diags[0].message
    );
}

#[tokio::test]
async fn run_check_when_check_panics_with_string_then_message_is_reported() {
    let n = 2;
    let diags = run_check(move || panic!("no group at index '{n}'")).await;
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].code, CHECK_PANIC_CODE);
    assert!(
        diags[0].message.contains("no group at index '2'"),
        "{}",
        diags[0].message
    );
}

#[tokio::test]
async fn run_check_when_check_panics_with_other_payload_then_still_an_error() {
    let diags = run_check(|| std::panic::panic_any(42_u32)).await;
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].code, CHECK_PANIC_CODE);
    assert!(
        diags[0].message.contains("no panic message"),
        "{}",
        diags[0].message
    );
}

#[test]
fn join_error_diagnostic_when_task_was_cancelled_then_aborted_error_not_clean() {
    // One blocking thread: the second task cannot start while the first
    // holds it, so aborting it cancels it before it ever runs.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let diag = rt.block_on(async {
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let first = tokio::task::spawn_blocking(move || {
            let _ = hold.recv();
        });
        let second = tokio::task::spawn_blocking(|| vec![0_u8]);
        second.abort();
        // The cancellation is only noticed when a blocking thread reaches
        // the queued task, so free the thread before awaiting it.
        release.send(()).unwrap();
        first.await.unwrap();
        let err = second
            .await
            .expect_err("a cancelled task must not yield a value");
        assert!(err.is_cancelled());
        super::join_error_diagnostic(err)
    });
    assert_eq!(diag.severity, "error");
    assert_eq!(diag.code, CHECK_ABORTED_CODE);
    assert!(diag.message.contains("NOT checked"), "{}", diag.message);
}
