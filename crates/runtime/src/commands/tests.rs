use super::*;
use crate::tests::spawn_main;

/// hyper drops a handler's future when its client disconnects, yet a
/// command already queued to the scan loop still runs. Its audit entry
/// was recorded after the `await`, so it went with the future: `/audit`
/// had no row for a write the plant received.
#[tokio::test]
async fn control_writes_dropped_while_queued_are_still_audited() {
    use std::time::Duration;
    let handle = spawn_main("z := x;");
    let log = AuditLog::default();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("x-ia2-origin", "tier0".parse().unwrap());
    // Hold the scan loop so each command is still queued when dropped.
    handle
        .inject_scan_stall(300, 1)
        .await
        .expect("stall injected");
    tokio::time::sleep(Duration::from_millis(60)).await;
    let write = VarWriteReq {
        name: "x".into(),
        value: 7.into(),
        pulse_ms: None,
    };
    let force = VarWriteReq {
        name: "x".into(),
        value: 9.into(),
        pulse_ms: None,
    };
    let unforce = VarNameReq { name: "x".into() };
    let drop_soon = Duration::from_millis(20);
    let queued = [
        tokio::time::timeout(
            drop_soon,
            audited_write(handle.clone(), log.clone(), headers.clone(), write),
        )
        .await
        .is_err(),
        tokio::time::timeout(
            drop_soon,
            audited_force(handle.clone(), log.clone(), headers.clone(), force),
        )
        .await
        .is_err(),
        tokio::time::timeout(
            drop_soon,
            audited_unforce(handle.clone(), log.clone(), headers, unforce),
        )
        .await
        .is_err(),
    ];
    assert_eq!(queued, [true; 3], "each command was dropped while queued");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while log.lock().len() < 3 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let snap = handle
        .subscribe()
        .recv()
        .await
        .expect("a scan after the stall");
    handle.shutdown().await;
    let x = snap.vars.iter().find(|v| v.name == "x").expect("x").bits;
    // The force and unforce drain in the same pass, before any scan
    // applies the force, so the VM keeps the write's value.
    assert_eq!(x, 7, "the queued write landed");
    let rows: Vec<_> = log
        .lock()
        .iter()
        .map(|e| (e.origin.clone(), e.op.clone(), e.applied, e.result.clone()))
        .collect();
    assert_eq!(
        rows,
        [
            ("tier0".into(), "write".into(), Some(7.into()), "ok".into()),
            ("tier0".into(), "force".into(), Some(9.into()), "ok".into()),
            ("tier0".into(), "unforce".into(), None, "ok".into()),
        ]
    );
}

#[test]
fn audit_ring_is_bounded_and_keeps_the_newest() {
    let log = AuditLog::default();
    for i in 0..(AUDIT_CAP + 10) {
        record_audit(
            &log,
            "anonymous",
            "write",
            &format!("v{i}"),
            Some((i as i32).into()),
            Some((i as i32).into()),
            "ok",
        );
    }
    let g = log.lock();
    assert_eq!(g.len(), AUDIT_CAP);
    // Oldest entries were evicted: the first survivor is v10.
    assert_eq!(g.front().unwrap().name, "v10");
    assert_eq!(g.back().unwrap().name, format!("v{}", AUDIT_CAP + 9));
}

/// The audit ring and the log buffer are shared by every request and by
/// the snapshot task. A panic under one of their locks must free it: if it
/// poisoned, the next write would panic in `record_audit`, and then the
/// one after that.
#[test]
fn a_panic_under_a_shared_lock_does_not_fail_later_callers() {
    let log = AuditLog::default();
    record_audit(
        &log,
        "gui",
        "write",
        "before",
        Some(1.into()),
        Some(1.into()),
        "ok",
    );
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _held = log.lock();
        panic!("a caller died holding the audit lock");
    }));
    assert!(caught.is_err());
    record_audit(
        &log,
        "gui",
        "write",
        "after",
        Some(2.into()),
        Some(2.into()),
        "ok",
    );
    let names: Vec<String> = log.lock().iter().map(|e| e.name.clone()).collect();
    assert_eq!(names, ["before", "after"]);
    crate::logs::assert_recovery_after_panic();
}

/// A clamped write records BOTH sides of the story — the audit
/// must be able to distinguish "asked 150, governance wrote 100"
/// from "asked 100" (docs/api.md `/audit` row).
#[test]
fn clamped_write_records_requested_and_applied() {
    let (applied, outcome) = audit_outcome(150.into(), &Ok(100.into()));
    assert_eq!((applied, outcome.as_str()), (Some(100.into()), "clamped"));

    let log = AuditLog::default();
    record_audit(
        &log,
        "mqtt",
        "write",
        "sp",
        Some(150.into()),
        applied,
        &outcome,
    );
    let g = log.lock();
    let e = g.back().unwrap();
    assert_eq!(e.requested, Some(150.into()));
    assert_eq!(e.applied, Some(100.into()));
    assert_eq!(e.result, "clamped");
}

/// An untouched write is plain "ok" — the log must not cry
/// "clamped" when nothing was altered.
#[test]
fn unclamped_write_is_plain_ok() {
    let (applied, outcome) = audit_outcome(42.into(), &Ok(42.into()));
    assert_eq!((applied, outcome.as_str()), (Some(42.into()), "ok"));
}

/// docs/api.md's "denied writes are recorded too" — a governance
/// denial lands in the ring with the requested value, no applied
/// value, and the denial reason verbatim.
#[test]
fn denied_write_is_recorded_with_requested_value_and_reason() {
    let result: Result<ia2_engine::DebugValue, RuntimeWriteError> =
        Err(RuntimeWriteError::GovernanceDenied(
            "sp (write_mode = allowlist, no rule allows it)".into(),
        ));
    let (applied, outcome) = audit_outcome(150.into(), &result);
    assert_eq!(applied, None);

    let log = AuditLog::default();
    record_audit(
        &log,
        "curl",
        "write",
        "sp",
        Some(150.into()),
        applied,
        &outcome,
    );
    let g = log.lock();
    let e = g.back().unwrap();
    assert_eq!(e.requested, Some(150.into()));
    assert_eq!(e.applied, None);
    assert!(
        e.result.contains("allowlist"),
        "denial reason must be recorded verbatim, got: {}",
        e.result
    );
}

/// The status the whole governance feature promises: a policy
/// denial is 403, matching the IDE server's mapping so all four
/// write paths agree (ADR-0002).
#[test]
fn governance_denied_maps_to_403() {
    let (status, body) = write_err(RuntimeWriteError::GovernanceDenied("x".into()));
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("governance"));
    // And the neighbours stay where they were.
    assert_eq!(
        write_err(RuntimeWriteError::UnknownVariable("x".into())).0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        write_err(RuntimeWriteError::Disconnected).0,
        StatusCode::CONFLICT
    );
}

/// The audit origin taxonomy is an OPEN set: any non-empty header
/// value is recorded verbatim; only a missing/empty header is
/// "anonymous" (skill 03 / api.md teach exactly this).
#[test]
fn origin_of_records_declared_labels_verbatim() {
    let mut headers = axum::http::HeaderMap::new();
    assert_eq!(origin_of(&headers), "anonymous");
    headers.insert("x-ia2-origin", "my-bridge".parse().unwrap());
    assert_eq!(origin_of(&headers), "my-bridge");
    headers.insert("x-ia2-origin", "".parse().unwrap());
    assert_eq!(origin_of(&headers), "anonymous");
}

/// The audit's `origin` is whatever the caller wrote in `X-IA2-Origin`; the
/// `Origin` header a browser sets is recorded beside it, so a write a page
/// made while claiming to be `gui` is told apart from one the IDE made.
#[test]
fn audit_records_the_real_http_origin_next_to_the_claimed_label() {
    let log = AuditLog::default();
    let mut forged = axum::http::HeaderMap::new();
    forged.insert("x-ia2-origin", "gui".parse().unwrap());
    forged.insert("origin", "http://edge-1.plant.local:13001".parse().unwrap());
    record_audit_http(
        &log,
        &forged,
        "force",
        "valve",
        Some(1.into()),
        Some(1.into()),
        "ok",
    );
    // curl, `cs` and the IDE server's proxy send no Origin.
    let mut cli = axum::http::HeaderMap::new();
    cli.insert("x-ia2-origin", "cs".parse().unwrap());
    record_audit_http(
        &log,
        &cli,
        "write",
        "valve",
        Some(0.into()),
        Some(0.into()),
        "ok",
    );
    // MQTT northbound writes have no HTTP request at all.
    record_audit(
        &log,
        "mqtt",
        "write",
        "sp",
        Some(5.into()),
        Some(5.into()),
        "ok",
    );

    let json = serde_json::to_value(log.lock().iter().cloned().collect::<Vec<_>>()).unwrap();
    assert_eq!(json[0]["origin"], "gui");
    assert_eq!(json[0]["http_origin"], "http://edge-1.plant.local:13001");
    assert_eq!(json[1]["origin"], "cs");
    assert!(json[1].get("http_origin").is_none(), "{}", json[1]);
    assert!(json[2].get("http_origin").is_none(), "{}", json[2]);
}

#[test]
fn http_origin_is_bounded_printable_text_or_nothing() {
    let mut headers = axum::http::HeaderMap::new();
    assert_eq!(http_origin_of(&headers), None);
    headers.insert("origin", "https://evil.example".parse().unwrap());
    assert_eq!(
        http_origin_of(&headers).as_deref(),
        Some("https://evil.example")
    );
    headers.insert("origin", "x".repeat(5000).parse().unwrap());
    assert_eq!(http_origin_of(&headers).unwrap().len(), 200);
    headers.insert(
        "origin",
        axum::http::HeaderValue::from_bytes(b"http://a\xffb").unwrap(),
    );
    assert_eq!(
        http_origin_of(&headers),
        None,
        "not text: nothing is better than a guess"
    );
}
