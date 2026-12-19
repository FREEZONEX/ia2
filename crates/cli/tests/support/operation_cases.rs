use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};

use super::{copy_dir, cs, repo_root, spawn_server, TestServer};

const GROUP: &str = "runtime/operations/cycle";
const API: &str = "/api/runtime/operations/cycle";

fn id(n: u32) -> String {
    format!("a0000000-0000-4000-8000-{n:012}")
}

// Windows can keep a process alive for seconds after it has printed its
// response. Act on that response immediately so the PLC's lease and short
// receipt states are measured independently of process teardown.
#[derive(Default)]
struct Replies(RefCell<Vec<(Child, i32)>>);

impl Replies {
    fn read(&self, server: &TestServer, args: &[&str], input: Option<Value>, code: i32) -> Value {
        let cli = cs(&server.base);
        let mut cmd = Command::new(cli.get_program());
        cmd.args(cli.get_args())
            .args(["--project", "operation_smoke", "--json"])
            .args(args);
        if input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        if code == 0 {
            cmd.stdout(Stdio::piped());
        } else {
            cmd.stderr(Stdio::piped());
        }

        self.reap(false);
        let mut pending = self.0.borrow_mut();
        pending.push((cmd.spawn().expect("start cs"), code));
        let (child, _) = pending.last_mut().unwrap();
        if let Some(body) = input {
            serde_json::to_writer(child.stdin.take().unwrap(), &body).unwrap();
        }
        let output: &mut dyn Read = if code == 0 {
            child.stdout.as_mut().unwrap()
        } else {
            child.stderr.as_mut().unwrap()
        };
        let mut reader = BufReader::new(output);
        if code != 0 {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            assert!(header.starts_with("error: "), "{header}");
        }
        let mut json = serde_json::Deserializer::from_reader(&mut reader);
        let reply = Value::deserialize(&mut json).expect("CLI JSON reply");
        assert!(reader.buffer().iter().all(u8::is_ascii_whitespace));
        reply
    }

    fn reap(&self, wait: bool) {
        let mut pending = self.0.borrow_mut();
        let mut failures = Vec::new();
        for i in (0..pending.len()).rev() {
            if !wait && pending[i].0.try_wait().unwrap().is_none() {
                continue;
            }
            let (child, code) = pending.swap_remove(i);
            let result = child.wait_with_output();
            if !matches!(&result, Ok(out) if out.status.code() == Some(code)
                && out.stdout.iter().chain(&out.stderr).all(u8::is_ascii_whitespace))
            {
                failures.push((code, result));
            }
        }
        if !std::thread::panicking() {
            assert!(
                failures.is_empty(),
                "unexpected cs exit or output: {failures:?}"
            );
        }
    }
}

impl Drop for Replies {
    fn drop(&mut self) {
        // Join outstanding commands even when the scenario fails.
        self.reap(true);
    }
}

fn until(mut poll: impl FnMut() -> Option<Value>) -> Value {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if let Some(result) = poll() {
            return result;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for PLC or receipt"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Run<'a> {
    server: &'a TestServer,
    target: Value,
    renew_every: Duration,
    replies: Replies,
}

impl<'a> Run<'a> {
    fn begin(server: &'a TestServer) -> Self {
        cs(&server.base)
            .args(["--project", "operation_smoke", "run"])
            .assert()
            .success();
        let replies = Replies::default();
        let view = until(|| {
            let status = replies.read(server, &["get", GROUP], None, 0);
            (status["fresh"] == true).then_some(status)
        });
        Self {
            server,
            replies,
            target: view["target"].clone(),
            renew_every: Duration::from_millis(view["lease_ms"].as_u64().unwrap() / 3),
        }
    }

    // Match the operator panel's renewals. Starting a sequence of CLI
    // processes on a busy Windows host can itself outlast a control lease.
    // Stop and join before a handoff or the deliberate expiry under test.
    fn renew_until_stopped(&self, lease: &str) -> impl FnOnce() {
        let url = format!("{}{API}", self.server.base);
        let body = json!({"target": self.target, "command": {"action":"renew", "lease":lease}});
        let interval = self.renew_every;
        let (stop, receiver) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let client = ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(2))
                .build();
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                receiver.recv_timeout(interval)
            {
                client
                    .post(&url)
                    .set("X-IA2-Project", "operation_smoke")
                    .set("X-IA2-Origin", "cs")
                    .send_json(&body)
                    .unwrap()
                    .into_json::<Value>()
                    .unwrap();
            }
        });
        move || {
            drop(stop);
            worker.join().unwrap();
        }
    }

    fn status(&self) -> Value {
        self.replies.read(self.server, &["get", GROUP], None, 0)
    }

    fn command(&self, command: Value, code: i32) -> Value {
        let body = json!({ "target": self.target, "command": command });
        let value = self.replies.read(
            self.server,
            &["api", "POST", API, "--from", "-"],
            Some(body),
            code,
        );
        println!(
            "cs {} expected exit {code}: {}",
            command["action"],
            if command["action"] == "acquire" || command["action"] == "transfer" {
                &value["controller"]
            } else {
                &value
            }
        );
        value
    }

    fn write(&self, name: &str, value: i32, expected_code: i32) {
        let response = cs(&self.server.base)
            .args([
                "--project",
                "operation_smoke",
                "runtime",
                "write",
                name,
                &value.to_string(),
            ])
            .output()
            .unwrap();
        eprintln!(
            "legacy write {name} exit {:?}: {}",
            response.status.code(),
            String::from_utf8_lossy(&response.stderr)
        );
        assert_eq!(response.status.code(), Some(expected_code));
    }

    fn read_receipt(&self, receipt: &str) -> Value {
        self.replies.read(
            self.server,
            &["get", &format!("{GROUP}/receipts/{receipt}")],
            None,
            0,
        )
    }

    fn receipt(&self, receipt: &str, status: &str) -> Value {
        let result = until(|| {
            let result = self.read_receipt(receipt);
            (result["status"] == status).then_some(result)
        });
        println!("receipt {result}");
        result
    }

    fn check(&self, lease: &str, speed: &str, ramp: &str, hold: &str, code: i32) -> Value {
        self.command(json!({"action": "check", "lease": lease, "values": { "speed": speed, "ramp": ramp, "hold": hold }}), code)
    }

    fn commit(&self, lease: &str, check: &Value, n: u32, status: &str) -> Value {
        self.command(json!({"action": "commit", "lease": lease, "check_id": check["check_id"], "operation_id": id(n)}), 0);
        self.receipt(&id(n), status)
    }
}

#[test]
fn operation_api_preserves_versions_across_rejection_handoff_start_and_stop() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("operation_smoke");
    copy_dir(&repo_root().join("examples/operation_smoke"), &project);
    let server = spawn_server(tmp.path());
    server.open_project(&project);
    let scenario = project.join("scenarios/idle_interlocks.toml");
    // The suite may be running against an unpacked release. Run its
    // simulator too, even when a separate development build exists.
    let mut agent = cs(&server.base);
    let simulator = agent.get_program().to_owned();
    let scenario_result = agent
        .args([
            "--project",
            "operation_smoke",
            "agent",
            "run",
            "--label",
            "operation fixture scenario",
            "--",
        ])
        .arg(simulator)
        .args([
            "--server",
            &server.base,
            "--project",
            "operation_smoke",
            "sim",
            "run",
        ])
        .arg(scenario)
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&scenario_result.stdout));
    assert!(
        scenario_result.status.success(),
        "{}",
        String::from_utf8_lossy(&scenario_result.stderr)
    );

    let run = Run::begin(&server);
    let alice = id(1);
    let bob = id(2);
    run.command(json!({"action":"acquire","lease":alice,"owner":"Alice"}), 0);
    let stop_alice = run.renew_until_stopped(&alice);
    assert_eq!(
        run.command(json!({"action":"acquire","lease":bob,"owner":"Bob"}), 2)["code"],
        "controller_busy"
    );
    assert_eq!(
        run.check(&alice, "45", "0.10", "0.50", 2)["message"],
        "Increase ramp time for this speed."
    );
    let check = run.check(&alice, "12.500", "0.20", "0.55", 0);
    assert_eq!(run.status()["plc"]["accepted_version"], 0);
    assert_eq!(run.status()["plc"]["start_seen"], 0);
    let accepted = run.commit(&alice, &check, 11, "accepted");
    assert_eq!(
        accepted["plc_readback"]["encoded"],
        json!({"speed":12500,"ramp":20,"hold":55})
    );
    assert_eq!(run.status()["plc"]["run_version"], 0);

    run.write("staged_speed", 99, 2);
    run.write("pilot", 1, 0);
    let too_high = run.check(&alice, "95", "1.0", "0.50", 0);
    let rejected = run.commit(&alice, &too_high, 12, "rejected");
    assert!(rejected["issued_scan"].is_null());
    assert_eq!(
        run.status()["plc"]["encoded"],
        accepted["plc_readback"]["encoded"]
    );

    run.write("test_reject_commit", 1, 0);
    let staged = run.check(&alice, "14", "0.30", "0.55", 0);
    let rejected = run.commit(&alice, &staged, 13, "rejected");
    assert!(rejected["issued_scan"].is_number());
    assert_eq!(
        rejected["plc_readback"]["accepted_version"],
        accepted["parameter_version"]
    );
    assert_eq!(
        rejected["plc_readback"]["encoded"],
        accepted["plc_readback"]["encoded"]
    );
    run.write("test_reject_commit", 0, 0);

    let stale = run.check(&alice, "15", "0.30", "0.55", 0);
    run.write("test_external_plan", 1, 0);
    until(|| {
        let view = run.status();
        (view["plc"]["accepted_version"] != stale["based_on_version"]).then_some(view)
    });
    assert_eq!(
        run.command(
            json!({
                "action":"commit","lease":alice,"check_id":stale["check_id"],"operation_id":id(14)
            }),
            2
        )["code"],
        "stale_check"
    );

    stop_alice();
    run.command(
        json!({"action":"transfer","lease":alice,"next_lease":bob,"owner":"Bob"}),
        0,
    );
    let stop_bob = run.renew_until_stopped(&bob);
    assert_eq!(
        run.command(json!({"action":"renew","lease":alice}), 2)["code"],
        "lease_required"
    );
    run.command(json!({"action":"renew","lease":bob}), 0);
    let accepted = run.commit(
        &bob,
        &run.check(&bob, "20", "0.40", "1.8", 0),
        15,
        "accepted",
    );
    let version = accepted["parameter_version"].clone();
    let start =
        json!({"action":"start","lease":bob,"accepted_version":version,"operation_id":id(16)});
    run.command(start.clone(), 0);
    run.receipt(&id(16), "running");
    let duplicate = run.command(start, 0);
    assert_eq!(duplicate["operation_id"], id(16));
    assert_eq!(
        run.command(
            json!({"action":"start","lease":bob,"accepted_version":version,"operation_id":id(17)}),
            2
        )["code"],
        "operation_blocked"
    );
    run.write("test_permission", 0, 0);
    let trip = run.receipt(&id(16), "protection_stopped");
    assert_eq!(trip["plc_readback"]["run_version"], version);
    run.write("test_permission", 1, 0);
    run.write("test_feedback_online", 0, 0);
    run.command(json!({"action":"stop","operation_id":id(18)}), 0);
    let stop = run.receipt(&id(18), "stop_unconfirmed");
    assert!(stop["stop_sequence"].is_number());
    assert_eq!(run.status()["plc"]["stop_seen"], stop["stop_sequence"]);
    assert_eq!(run.status()["plc"]["stop_feedback"], false);
    assert_eq!(run.status()["stop_required"], true);
    run.write("test_feedback_online", 1, 0);
    run.command(json!({"action":"stop","operation_id":id(19)}), 0);
    run.receipt(&id(19), "stop_confirmed");

    run.command(json!({"action":"renew","lease":bob}), 0);
    run.write("test_hold_commit", 1, 0);
    let delayed = run.check(&bob, "21", "0.4", "0.5", 0);
    run.commit(&bob, &delayed, 20, "sent");
    run.command(json!({"action":"stop","operation_id":id(21)}), 0);
    run.receipt(&id(21), "stop_confirmed");
    run.receipt(&id(20), "unknown");
    run.write("test_hold_commit", 0, 0);
    stop_bob();
    assert_eq!(run.status()["plc"]["accepted_version"], version);
    assert_eq!(run.status()["armed"], false);
}

#[test]
fn operation_lease_expiration_and_missing_start_echo_have_distinct_receipts() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("operation_smoke");
    copy_dir(&repo_root().join("examples/operation_smoke"), &project);
    let manifest = project.join("project.toml");
    let text = std::fs::read_to_string(&manifest)
        .unwrap()
        .replace("lease_ms = 2400", "lease_ms = 900");
    std::fs::write(manifest, text).unwrap();
    let tasks = project.join("tasks.toml");
    let text = std::fs::read_to_string(&tasks)
        .unwrap()
        .replace("interval_ms = 10", "interval_ms = 20");
    std::fs::write(tasks, text).unwrap();
    let server = spawn_server(tmp.path());
    server.open_project(&project);
    let run = Run::begin(&server);
    let lease = id(51);
    let acquire = json!({"action":"acquire","lease":lease,"owner":"Short-lived controller"});
    run.command(acquire.clone(), 0);
    let stop_renewing = run.renew_until_stopped(&lease);
    let accepted = run.commit(
        &lease,
        &run.check(&lease, "22", "0.5", "1.8", 0),
        52,
        "accepted",
    );
    run.command(json!({"action":"start","lease":lease,"accepted_version":accepted["parameter_version"],"operation_id":id(53)}), 0);
    stop_renewing();
    run.receipt(&id(53), "running");
    let drop = run.receipt(&id(53), "operator_stopped");
    assert_eq!(
        drop["plc_readback"]["run_version"],
        accepted["parameter_version"]
    );
    let expired = run.status();
    assert!(expired["controller"].is_null());
    assert!(expired["recent"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["origin"] == "runtime" && r["status"] == "stop_confirmed"));
    assert_eq!(run.command(acquire, 2)["code"], "lease_reused");

    let fresh = id(54);
    run.command(
        json!({"action":"acquire","lease":fresh,"owner":"Recovered controller"}),
        0,
    );
    let stop_renewing = run.renew_until_stopped(&fresh);
    run.write("test_mute_start", 1, 0);
    let accepted = run.commit(
        &fresh,
        &run.check(&fresh, "10", "0.2", "1.0", 0),
        55,
        "accepted",
    );
    run.command(json!({"action":"renew","lease":fresh}), 0);
    let start = json!({"action":"start","lease":fresh,"accepted_version":accepted["parameter_version"],"operation_id":id(56)});
    run.command(start.clone(), 0);
    let lost = run.receipt(&id(56), "unknown");
    assert!(lost["issued_scan"].is_number());
    assert!(lost["observed_scan"].is_null());
    assert_eq!(run.command(start, 0)["status"], "unknown");
    assert_ne!(
        run.status()["plc"]["run_version"],
        accepted["parameter_version"]
    );

    stop_renewing();
    let restarted = Run::begin(&server);
    assert_ne!(restarted.target["instance"], run.target["instance"]);
    assert_eq!(
        restarted.target["rules_version"],
        run.target["rules_version"]
    );
    assert_eq!(
        run.command(json!({"action":"stop","operation_id":id(57)}), 2)["code"],
        "target_changed"
    );
}
