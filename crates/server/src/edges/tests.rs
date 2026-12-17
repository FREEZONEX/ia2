use super::*;
use super::{
    deploy::*,
    health::{watch_restarted_program, StatusReading},
    proxy::{origin_header_arg, parse_edge_runtime_response},
    ssh::{forward_options, sh_squote, EDGE_UNIT},
};
use std::time::Duration;

mod r11_fixture_export;

/// `ExitOnForwardFailure=yes` must stay on the attach command line: it
/// is what turns a lost local-port race into an ssh exit instead of a
/// live tunnel that forwards nothing while the readiness probe talks to
/// whoever won the port.
#[test]
fn the_attach_forward_exits_on_bind_failure_and_targets_edge_loopback() {
    let opts = forward_options(45_000, 13_001);
    assert_eq!(opts[0], "-o");
    assert_eq!(opts[1], "ExitOnForwardFailure=yes");
    assert_eq!(opts[2], "-L");
    assert_eq!(
        opts[3], "127.0.0.1:45000:127.0.0.1:13001",
        "both local and remote ends stay pinned to loopback"
    );
}

/// Hermetic end-to-end run of `remote_deploy_script` — the exact
/// bytes we ssh to edges — under a local bash with a tar stream on
/// stdin, against a tmpdir INSTALL_DIR. macOS `mv` lacks GNU's
/// `-Tf`, so the test PATH carries a tiny shim that emulates the
/// one invocation shape the script uses (replace a symlink).
#[cfg(unix)]
fn run_deploy_script(
    install_dir: &std::path::Path,
    script: &InstallScript,
    tar_dir: &std::path::Path,
    tar_args: &[&str],
) -> std::process::Output {
    use std::io::Write as _;
    use std::process::{Command as StdCommand, Stdio as StdStdio};

    // PATH shim dir with a GNU-flavoured `mv`.
    let shim = install_dir.join(".shim");
    std::fs::create_dir_all(&shim).unwrap();
    let mv = shim.join("mv");
    std::fs::write(
        &mv,
        "#!/bin/bash\nif [ \"$1\" = \"-Tf\" ]; then rm -rf \"$3\"; exec /bin/mv \"$2\" \"$3\"; fi\nexec /bin/mv \"$@\"\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&mv, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let tar_bytes = StdCommand::new("tar")
        .arg("-cf")
        .arg("-")
        .args(host_tar_metadata_flags())
        .arg("-C")
        .arg(tar_dir)
        .args(tar_args)
        .output()
        .unwrap();
    assert!(tar_bytes.status.success(), "local tar failed");

    let path = format!(
        "{}:{}",
        shim.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut child = StdCommand::new("bash")
        .arg("-c")
        .arg(&script.command)
        .env("PATH", path)
        .stdin(StdStdio::piped())
        .stdout(StdStdio::piped())
        .stderr(StdStdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&tar_bytes.stdout)
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(script.trailer.as_bytes())
        .unwrap();
    drop(child.stdin.take());
    child.wait_with_output().unwrap()
}

#[cfg(unix)]
#[test]
fn deploy_script_extracts_swaps_symlink_and_prints_version() {
    let tmp = tempfile::tempdir().unwrap();
    let install = tmp.path().join("ia2");
    std::fs::create_dir_all(&install).unwrap();

    // A minimal "project" dir + a fake runtime binary to stream in.
    let stage = tmp.path().join("stage");
    std::fs::create_dir_all(stage.join("myproj/pous")).unwrap();
    std::fs::write(stage.join("myproj/project.toml"), "name = \"myproj\"\n").unwrap();
    std::fs::write(stage.join("ia2-runtime"), "#!/bin/sh\nexit 0\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            stage.join("ia2-runtime"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }

    let script = remote_deploy_script(
        install.to_str().unwrap(),
        "myproj",
        Some("ia2-runtime"),
        None,
    );
    let out = run_deploy_script(&install, &script, &stage, &["myproj", "ia2-runtime"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "script failed: status={:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );

    // VERSION= printed, version dir laid out, symlink swapped.
    let version = stdout
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("VERSION="))
        .expect("script must print VERSION=");
    let vdir = install.join("versions").join(version);
    assert!(
        vdir.join("project/project.toml").is_file(),
        "project normalised"
    );
    assert!(vdir.join("runtime").is_file(), "binary renamed to runtime");
    let current = std::fs::read_link(install.join("current")).unwrap();
    assert_eq!(current, vdir, "current symlink points at the new version");
}

/// Write PATH shims that make the script's restart branch reachable and
/// controllable: `systemctl is-enabled` succeeds only when the `enabled`
/// marker exists, and any `restart` fails. `sudo -n <cmd>` just runs
/// `<cmd>`, so the sudo path reaches the same shim.
#[cfg(unix)]
fn write_systemctl_shims(install_dir: &std::path::Path) {
    let shim = install_dir.join(".shim");
    std::fs::create_dir_all(&shim).unwrap();
    std::fs::write(
        shim.join("systemctl"),
        "#!/bin/bash\n\
         for a in \"$@\"; do\n\
         case \"$a\" in\n\
         is-enabled) [ -f \"$(dirname \"$0\")/enabled\" ] && exit 0; exit 1 ;;\n\
         show) echo inactive; exit 0 ;;\n\
         restart) echo \"Job for ia2.service failed\" >&2; exit 1 ;;\n\
         esac\n\
         done\n\
         exit 0\n",
    )
    .unwrap();
    std::fs::write(
        shim.join("sudo"),
        "#!/bin/bash\n[ \"$1\" = \"-n\" ] && shift\nexec \"$@\"\n",
    )
    .unwrap();
    // Force two deployments into the same timestamp: a rollback must
    // not point at a directory the failed deployment already overwrote.
    std::fs::write(shim.join("date"), "#!/bin/sh\necho 2026-09-17T00-00-00Z\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        for f in ["systemctl", "sudo", "date"] {
            std::fs::set_permissions(shim.join(f), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

#[cfg(unix)]
fn stage_project(tmp: &std::path::Path, marker: &str) -> std::path::PathBuf {
    let stage = tmp.join(format!("stage-{marker}"));
    std::fs::create_dir_all(stage.join("myproj")).unwrap();
    std::fs::write(
        stage.join("myproj/project.toml"),
        format!("name = \"myproj\"\nmarker = \"{marker}\"\n"),
    )
    .unwrap();
    std::fs::write(stage.join("ia2-runtime"), "#!/bin/sh\nexit 0\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            stage.join("ia2-runtime"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    stage
}

/// Regression: the symlink swap happens BEFORE the restart, so a deploy
/// whose restart failed used to leave `current` pointing at a version the
/// box had never successfully started — while the error told the operator
/// "the edge still runs the previous version". Neither that process
/// claim nor the next restart target was guaranteed.
#[cfg(unix)]
#[test]
fn a_failed_restart_rolls_the_current_symlink_back() {
    let tmp = tempfile::tempdir().unwrap();
    let install = tmp.path().join("ia2");
    std::fs::create_dir_all(&install).unwrap();
    write_systemctl_shims(&install);

    // First deploy: unit not enabled -> staged, nothing restarted, ok.
    let v1 = stage_project(tmp.path(), "v1");
    let script = remote_deploy_script(
        install.to_str().unwrap(),
        "myproj",
        Some("ia2-runtime"),
        None,
    );
    let out = run_deploy_script(&install, &script, &v1, &["myproj", "ia2-runtime"]);
    assert!(out.status.success(), "first deploy must succeed");
    // `readlink -f` in the script resolves symlinks, and on macOS a
    // tmpdir's /var is really /private/var — compare canonical paths.
    let good = std::fs::canonicalize(install.join("current")).unwrap();

    // Second deploy: unit now "enabled", every restart fails.
    std::fs::write(install.join(".shim/enabled"), "").unwrap();
    let v2 = stage_project(tmp.path(), "v2");
    let script = remote_deploy_script(
        install.to_str().unwrap(),
        "myproj",
        Some("ia2-runtime"),
        None,
    );
    let out = run_deploy_script(&install, &script, &v2, &["myproj", "ia2-runtime"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(3),
        "a failed restart fails the deploy: {stderr}"
    );
    assert!(stderr.contains("ROLLED_BACK="), "{stderr}");
    assert!(
        stderr.contains("Job for ia2.service failed"),
        "the restart's own reason must survive, not be swallowed: {stderr}"
    );
    assert_eq!(
        std::fs::canonicalize(install.join("current")).unwrap(),
        good,
        "current must point back at the version this box actually started"
    );
    // The new files are still on disk for a human to inspect / re-swap.
    let staged = String::from_utf8_lossy(&out.stdout);
    let version = staged
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("VERSION="))
        .expect("VERSION= is still printed before the restart");
    assert_ne!(
        install
            .join("versions")
            .join(version)
            .canonicalize()
            .unwrap(),
        good
    );
    let prior = std::fs::read_to_string(good.join("project/project.toml")).unwrap();
    assert!(
        prior.contains("marker = \"v1\""),
        "rollback payload was overwritten: {prior}"
    );
    assert!(
        install
            .join("versions")
            .join(version)
            .join("runtime")
            .is_file(),
        "the rolled-back version stays staged"
    );
}

#[cfg(unix)]
#[test]
fn first_install_restart_failure_removes_unconfirmed_current() {
    let tmp = tempfile::tempdir().unwrap();
    let install = tmp.path().join("ia2");
    std::fs::create_dir_all(&install).unwrap();
    write_systemctl_shims(&install);
    std::fs::write(install.join(".shim/enabled"), "").unwrap();
    let stage = stage_project(tmp.path(), "first");
    let script = remote_deploy_script(
        install.to_str().unwrap(),
        "myproj",
        Some("ia2-runtime"),
        None,
    );
    let out = run_deploy_script(&install, &script, &stage, &["myproj", "ia2-runtime"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{stderr}");
    assert!(std::fs::symlink_metadata(install.join("current")).is_err());
    assert!(
        !stderr.contains("still runs the previous version"),
        "{stderr}"
    );
    assert!(stderr.contains("runtime state is unconfirmed"), "{stderr}");
    assert!(std::fs::read_dir(install.join("versions"))
        .unwrap()
        .next()
        .is_some());
}

#[cfg(unix)]
#[test]
fn deploy_script_fails_loudly_without_runtime_binary() {
    let tmp = tempfile::tempdir().unwrap();
    let install = tmp.path().join("ia2");
    std::fs::create_dir_all(&install).unwrap();
    let stage = tmp.path().join("stage");
    std::fs::create_dir_all(stage.join("myproj")).unwrap();
    std::fs::write(stage.join("myproj/project.toml"), "name = \"myproj\"\n").unwrap();

    // No binary in the stream and no prior `current` to carry from.
    let script = remote_deploy_script(install.to_str().unwrap(), "myproj", None, None);
    let out = run_deploy_script(&install, &script, &stage, &["myproj"]);
    assert_eq!(out.status.code(), Some(2), "documented exit for no-runtime");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no runtime binary"),
        "expected the no-runtime message, got:\n{stderr}"
    );
    // And crucially: `current` was never flipped.
    assert!(!install.join("current").exists());
}

#[test]
fn sh_squote_neutralizes_command_substitution() {
    assert_eq!(sh_squote("/opt/ia2"), "'/opt/ia2'");
    // `$(…)` and backticks are inert inside single quotes.
    assert_eq!(sh_squote("/opt/$(reboot)"), "'/opt/$(reboot)'");
    // an embedded single quote is closed, escaped, reopened.
    assert_eq!(sh_squote("a'b"), r"'a'\''b'");
}

#[test]
fn deploy_script_keeps_metachars_single_quoted() {
    let s = remote_deploy_script(
        "/opt/$(reboot)",
        "proj$(touch /tmp/x)",
        Some("rt`whoami`"),
        Some("dist$(id)"),
    )
    .command;
    // Dangerous values appear only inside single-quoted words, so the
    // remote shell treats them as literals rather than evaluating them.
    assert!(s.contains("INSTALL_DIR='/opt/$(reboot)'"), "{s}");
    assert!(s.contains("PROJECT='proj$(touch /tmp/x)'"), "{s}");
    assert!(s.contains(r"'rt`whoami`'"), "{s}");
    assert!(s.contains("'dist$(id)'"), "{s}");
    // The pre-fix bug: the value inside a double-quoted assignment.
    assert!(!s.contains(r#"INSTALL_DIR="/opt/$(reboot)""#), "{s}");
}

#[test]
fn bsdtar_gets_metadata_suppression_flags() {
    // The exact set measured to yield a pax-record-free archive on
    // macOS bsdtar 3.5.3 (see host_tar_metadata_flags).
    assert_eq!(
        tar_metadata_flags("bsdtar 3.5.3 - libarchive 3.7.4 zlib/1.2.12"),
        ["--no-xattrs", "--no-fflags", "--no-mac-metadata"]
    );
}

#[test]
fn gnu_and_unknown_tars_get_no_flags() {
    // GNU tar stores no xattrs/fflags unless asked — and rejects the
    // bsdtar-only flags as unknown options.
    assert!(tar_metadata_flags("tar (GNU tar) 1.35").is_empty());
    // A failed probe must not break packing.
    assert!(tar_metadata_flags("").is_empty());
}

#[test]
fn deploy_log_drops_pax_keyword_warnings_only() {
    let noisy =
        "tar: Ignoring unknown extended header keyword 'LIBARCHIVE.xattr.com.apple.provenance'\n\
                 tar: Ignoring unknown extended header keyword 'SCHILY.fflags'\n\
                 real error: disk full";
    assert_eq!(strip_pax_keyword_warnings(noisy), "real error: disk full");
    // All-noise stderr collapses to empty, which keeps the
    // `--stderr--` section out of the report entirely.
    assert_eq!(
        strip_pax_keyword_warnings(
            "tar: Ignoring unknown extended header keyword 'LIBARCHIVE.xattr.com.apple.FinderInfo'\n"
        ),
        ""
    );
}

#[test]
fn deploy_script_normalises_web_assets_and_carries_forward() {
    let s = remote_deploy_script("/opt/ia2", "proj", None, Some("dist")).command;
    // Bundled `dist/` is renamed to the fixed `web/` the systemd
    // unit's --static-dir points at.
    assert!(s.contains(r#"mv "$DEST/"'dist' "$DEST/web""#), "{s}");
    // A deploy without web assets keeps the previous version's panel.
    assert!(
        s.contains(r#"cp -R "$INSTALL_DIR/current/web" "$DEST/web""#),
        "{s}"
    );
    // Already-named `web` needs no rename step.
    let s2 = remote_deploy_script("/opt/ia2", "proj", None, Some("web")).command;
    assert!(!s2.contains(r#""$DEST/"'web' "$DEST/web""#), "{s2}");
}

/// A runtime that answers /health while one of its buses is down must
/// NOT probe as plain "reachable and fine" — that reads as a healthy
/// edge in the IDE badge and in `cs probe`, while inputs are frozen
/// and outputs are being dropped.
#[test]
fn probe_surfaces_a_down_fieldbus_on_a_reachable_edge() {
    let probe = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":704,"scan_count":351667,
            "fieldbus_healthy":false,
            "devices":[{"name":"coupler","healthy":false},
                       {"name":"servo","healthy":true}]}"#,
    );
    assert!(probe.reachable, "the runtime did answer");
    assert_eq!(probe.fieldbus_healthy, Some(false));
    assert_eq!(probe.unhealthy_devices, vec!["coupler".to_string()]);
    assert!(probe.error.is_none());
}

/// A runtime whose program died still answers `/health` with
/// `status: "ok"`. The probe must carry the fault through, or the IDE
/// badge and `cs probe` call a dead edge running.
#[test]
fn probe_carries_the_fault_of_a_reachable_edge() {
    let probe = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":90,"scan_count":0,
            "fieldbus_healthy":true,"devices":[],"watchdog_tripped":false,
            "fault":"VM trap in main_inst: DivideByZero"}"#,
    );
    assert!(probe.reachable, "the runtime did answer");
    assert_eq!(
        probe.fault.as_deref(),
        Some("VM trap in main_inst: DivideByZero")
    );
    assert!(probe.error.is_none());
}

/// A runtime whose feeding task has ended still answers `/health` with
/// `status: "ok"` and a climbing-or-frozen scan count. The probe must
/// carry the tap state through, or the badge and `cs probe` call an edge
/// that records no history and evaluates no alarms healthy.
#[test]
fn probe_carries_the_snapshot_tap_of_a_reachable_edge() {
    let probe = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":90,"scan_count":4,
            "fieldbus_healthy":true,"devices":[],"watchdog_tripped":false,
            "fault":null,
            "snapshot_tap":{"running":false,"faults":3,
                            "last_fault":"the alarms stage panicked on scan 4: boom"}}"#,
    );
    assert!(probe.reachable, "the runtime did answer");
    let tap = probe.snapshot_tap.expect("carried through");
    assert!(!tap.running);
    assert_eq!(tap.faults, 3);
    assert_eq!(
        tap.last_fault.as_deref(),
        Some("the alarms stage panicked on scan 4: boom")
    );
    assert!(probe.error.is_none());
}

#[test]
fn probe_carries_the_supervision_policy_and_reads_an_older_edge_as_none() {
    let probe = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":9,"scan_count":4,
            "supervision":{"on_loss":"safe_state","grace_secs":45}}"#,
    );
    let policy = probe.supervision.expect("carried through");
    assert_eq!(
        (policy.on_loss.as_str(), policy.grace_secs),
        ("safe_state", 45)
    );
    assert_eq!(
        (policy.lost_for_ms, policy.latch_in_ms),
        (None, None),
        "a runtime that predates the countdown fields reports none"
    );
    let older = probe_from_health_body(r#"{"status":"ok","uptime_secs":9,"scan_count":4}"#);
    assert_eq!(older.supervision, None, "unknown, not report");
}

/// While alarm evaluation is lost the edge says for how long and how long is
/// left before `safe_state` acts; the probe carries both through, so `cs
/// probe` and the IDE can show them.
#[test]
fn probe_carries_how_long_alarms_have_been_lost_and_when_the_policy_acts() {
    let probe = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":9,"scan_count":4,
            "supervision":{"on_loss":"safe_state","grace_secs":45,
                           "lost_for_ms":12400,"latch_in_ms":32600}}"#,
    );
    let policy = probe.supervision.expect("carried through");
    assert_eq!(policy.lost_for_ms, Some(12_400));
    assert_eq!(policy.latch_in_ms, Some(32_600));
    let calm = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":9,"scan_count":4,
            "supervision":{"on_loss":"report","grace_secs":30,
                           "lost_for_ms":null,"latch_in_ms":null}}"#,
    );
    let policy = calm.supervision.expect("carried through");
    assert_eq!((policy.lost_for_ms, policy.latch_in_ms), (None, None));
}

/// A newer runtime may report a mode this server has never heard of. The
/// probe must still read the edge, not call the whole thing unreachable.
#[test]
fn probe_survives_a_supervision_mode_it_does_not_know() {
    let probe = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":9,"scan_count":4,
            "supervision":{"on_loss":"a_future_mode","grace_secs":10,"extra":true}}"#,
    );
    assert!(probe.reachable, "{probe:?}");
    assert_eq!(probe.supervision.unwrap().on_loss, "a_future_mode");
}

#[test]
fn probe_reports_a_fully_healthy_edge_cleanly() {
    let probe = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":10,"scan_count":20,
            "fieldbus_healthy":true,
            "devices":[{"name":"servo","healthy":true}]}"#,
    );
    assert_eq!(probe.fieldbus_healthy, Some(true));
    assert!(probe.unhealthy_devices.is_empty());
}

/// An edge running a build that predates per-device health still probes
/// fine; the health fields degrade to "unknown" rather than failing the
/// parse and reporting the whole edge unreachable.
#[test]
fn probe_tolerates_a_runtime_without_health_fields() {
    let probe = probe_from_health_body(r#"{"status":"ok","uptime_secs":5,"scan_count":9}"#);
    assert!(probe.reachable);
    assert_eq!(probe.scan_count, Some(9));
    assert_eq!(probe.fieldbus_healthy, None, "unknown, not false");
    assert!(probe.unhealthy_devices.is_empty());
    assert_eq!(probe.fault, None);
    assert_eq!(probe.snapshot_tap, None, "unknown, not stopped");
}

/// The proxy must carry the edge's own status through — a
/// governance 403 stays a 403 with the edge's error text verbatim
/// (ADR-0002: all four write paths report policy denials the same
/// way), and a 409 stays a 409 (api.md: "All return 409 when
/// nothing is running" includes the proxy path).
#[test]
fn edge_runtime_response_keeps_status_and_body() {
    assert_eq!(
        parse_edge_runtime_response("{\"ok\":true,\"value\":10}\n200").unwrap(),
        (200, r#"{"ok":true,"value":10}"#.into())
    );
    assert_eq!(
        parse_edge_runtime_response("write to 'x' rejected by project governance\n403"),
        Err(EdgeRuntimeError::Status {
            code: 403,
            body: "write to 'x' rejected by project governance".into(),
        })
    );
    assert_eq!(
        parse_edge_runtime_response("scan loop has stopped\n409"),
        Err(EdgeRuntimeError::Status {
            code: 409,
            body: "scan loop has stopped".into(),
        })
    );
    // Multi-line error bodies survive intact — only the trailing
    // status marker is consumed.
    assert_eq!(
        parse_edge_runtime_response("line one\nline two\n500"),
        Err(EdgeRuntimeError::Status {
            code: 500,
            body: "line one\nline two".into(),
        })
    );
}

#[test]
fn edge_runtime_response_without_status_marker_is_a_transport_fault() {
    let err = parse_edge_runtime_response("<html>502 Bad Gateway</html>").unwrap_err();
    assert!(matches!(err, EdgeRuntimeError::Transport(m) if m.contains("status marker")));
    // 2xx with a non-JSON body is also a fault of the hop, not a
    // fabricated edge answer.
    let err = parse_edge_runtime_response("not json\n200").unwrap_err();
    assert!(matches!(err, EdgeRuntimeError::Transport(m) if m.contains("unexpected")));
}

/// A declared origin is sanitized for the remote shell, never
/// silently dropped — otherwise the edge audit records "anonymous"
/// for a write the server-side overlay attributed to a label.
#[test]
fn origin_header_is_sanitized_not_dropped() {
    assert_eq!(origin_header_arg(Some("gui")), "-H 'x-ia2-origin: gui' ");
    assert_eq!(
        origin_header_arg(Some("a_b.c-d")),
        "-H 'x-ia2-origin: a_b.c-d' "
    );
    // Space and shell metacharacters are removed, label kept.
    assert_eq!(
        origin_header_arg(Some("my bridge")),
        "-H 'x-ia2-origin: mybridge' "
    );
    assert_eq!(
        origin_header_arg(Some("a'b$(reboot)`x`")),
        "-H 'x-ia2-origin: abrebootx' "
    );
    // Over-long labels are capped at 64 chars.
    let long = "x".repeat(70);
    assert_eq!(
        origin_header_arg(Some(&long)),
        format!("-H 'x-ia2-origin: {}' ", "x".repeat(64))
    );
    // Absent or empty-after-sanitize → no header at all.
    assert_eq!(origin_header_arg(None), "");
    assert_eq!(origin_header_arg(Some("")), "");
    assert_eq!(origin_header_arg(Some("!!!")), "");
}

#[test]
fn probe_rejects_a_non_ok_runtime_and_garbage() {
    let bad = probe_from_health_body(r#"{"status":"degraded","uptime_secs":1,"scan_count":1}"#);
    assert!(!bad.reachable);
    assert!(bad.error.unwrap().contains("degraded"));

    let junk = probe_from_health_body("<html>502 Bad Gateway</html>");
    assert!(!junk.reachable);
    assert!(junk.error.unwrap().contains("unexpected body"));
}

/// Run the post-restart check against scripted `/status` reads (the
/// last one repeats), in a short window so a check that never settles
/// ends quickly.
async fn watch(reads: Vec<Result<serde_json::Value, String>>) -> DeployHealth {
    watch_declaring(reads, &project::SupervisionConfig::default()).await
}

/// The same, for a project that declares `declared`.
async fn watch_declaring(
    reads: Vec<Result<serde_json::Value, String>>,
    declared: &project::SupervisionConfig,
) -> DeployHealth {
    let mut queue = std::collections::VecDeque::from(reads);
    watch_restarted_program(
        move || {
            let read = if queue.len() > 1 {
                queue.pop_front()
            } else {
                queue.front().cloned()
            }
            .expect("at least one scripted read");
            async move { serde_json::from_value(read?).map_err(|e| e.to_string()) }
        },
        Duration::from_millis(200),
        Duration::from_millis(5),
        declared,
    )
    .await
}

fn status(scan_count: u64, fault: Option<&str>) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({
        "scan_count": scan_count,
        "uptime_secs": 10,
        "runtime_id": "test-process",
        "mode": {"kind": "running"},
        "fault": fault,
        "watchdog_tripped": false,
        "device_health": [],
    }))
}

#[tokio::test]
async fn a_restarted_program_that_scans_is_running() {
    let health = watch(vec![status(0, None), status(3, None), status(9, None)]).await;
    assert_eq!(health.state, DeployHealthState::Running, "{health:?}");
    assert!(health.detail.contains("9 scans"), "{health:?}");
    assert!(health.state.deploy_ok());
}

/// systemd reported the restart fine; the program trapped on its first
/// scan. Deploy used to report success.
#[tokio::test]
async fn a_restarted_program_that_traps_is_faulted() {
    let trap = "VM trap in main_inst: DivideByZero";
    let health = watch(vec![status(0, None), status(0, Some(trap))]).await;
    assert_eq!(health.state, DeployHealthState::Faulted, "{health:?}");
    assert!(health.detail.contains(trap), "{health:?}");
    assert!(!health.state.deploy_ok());
}

/// One read showing scans is not enough: the confirming read a poll
/// later catches a trap right after the first scans.
#[tokio::test]
async fn a_trap_after_the_first_scans_is_caught_by_the_confirming_read() {
    let trap = "VM trap in main_inst: DivideByZero";
    let health = watch(vec![status(2, None), status(2, Some(trap))]).await;
    assert_eq!(health.state, DeployHealthState::Faulted, "{health:?}");
}

/// A VM that never starts records no fault on an older edge build; it
/// just never scans. That must not pass either.
#[tokio::test]
async fn a_restarted_program_that_never_scans_is_unconfirmed() {
    let health = watch(vec![status(0, None)]).await;
    assert_eq!(health.state, DeployHealthState::Unknown, "{health:?}");
    assert!(
        health.detail.contains("progress was not confirmed"),
        "{health:?}"
    );
    assert!(!health.state.deploy_ok());
}

#[tokio::test]
async fn a_runtime_that_never_answers_is_unknown() {
    let health = watch(vec![Err("curl: connection refused".into())]).await;
    assert_eq!(health.state, DeployHealthState::Unknown, "{health:?}");
    assert!(health.detail.contains("connection refused"), "{health:?}");
}

#[tokio::test]
async fn a_runtime_that_answers_late_is_waited_for() {
    let health = watch(vec![
        Err("curl: connection refused".into()),
        Err("curl: connection refused".into()),
        status(1, None),
        status(4, None),
    ])
    .await;
    assert_eq!(health.state, DeployHealthState::Running, "{health:?}");
}

/// The latch is one flag, set by the scan watchdog or by the project's
/// supervision policy. A verdict that blames the watchdog for the latter
/// sends the operator to the wrong fault.
#[tokio::test]
async fn a_latch_the_runtime_explains_is_faulted_with_its_own_reason() {
    let latched = Ok(serde_json::json!({
        "scan_count": 40, "fault": null, "watchdog_tripped": true, "device_health": [],
        "latch_reason": "alarm supervision lost for 30 s: the snapshot task has stopped",
    }));
    let health = watch(vec![latched]).await;
    assert_eq!(health.state, DeployHealthState::Faulted, "{health:?}");
    assert!(
        health.detail.contains("alarm supervision lost for 30 s"),
        "{health:?}"
    );
    assert!(!health.detail.contains("scan watchdog"), "{health:?}");
}

#[test]
fn probe_carries_the_latch_reason_and_reads_an_older_edge_as_none() {
    let probe = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":9,"scan_count":4,"watchdog_tripped":true,
            "latch_reason":"alarm supervision lost for 30 s: the snapshot task has stopped"}"#,
    );
    assert_eq!(probe.watchdog_tripped, Some(true));
    assert_eq!(
        probe.latch_reason.as_deref(),
        Some("alarm supervision lost for 30 s: the snapshot task has stopped")
    );
    let older = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":9,"scan_count":4,"watchdog_tripped":true}"#,
    );
    assert_eq!(
        older.latch_reason, None,
        "unknown, and the old wording stands"
    );
}

#[test]
fn probe_preserves_unconfirmed_failsafe_on_a_healthy_transport() {
    let probe = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":9,"scan_count":4,
            "fieldbus_healthy":true,"watchdog_tripped":true,
            "failsafe_status":{"pending":["coupler"],"acknowledged":["sensor"],
                "unconfirmed":[{"device":"drive","error":"protocol rejection"}]}}"#,
    );
    assert!(probe.reachable);
    assert_eq!(probe.fieldbus_healthy, Some(true));
    let report = probe.failsafe_status.unwrap();
    assert_eq!(report.pending, vec!["coupler"]);
    assert_eq!(report.acknowledged, vec!["sensor"]);
    assert_eq!(report.unconfirmed[0].device, "drive");
    assert_eq!(report.unconfirmed[0].error, "protocol rejection");
    let older = probe_from_health_body(
        r#"{"status":"ok","uptime_secs":9,"scan_count":4,"watchdog_tripped":true}"#,
    );
    assert!(older.failsafe_status.is_none());
    assert!(unreachable_probe("offline".into())
        .failsafe_status
        .is_none());
}

#[tokio::test]
async fn a_latched_watchdog_is_faulted() {
    let latched = Ok(serde_json::json!({
        "scan_count": 40, "fault": null, "watchdog_tripped": true, "device_health": [],
    }));
    let health = watch(vec![latched]).await;
    assert_eq!(health.state, DeployHealthState::Faulted, "{health:?}");
    assert!(health.detail.contains("watchdog"), "{health:?}");
}

/// A device still down runs the program all the same; it is reported,
/// not failed.
#[tokio::test]
async fn a_down_device_is_reported_on_a_running_program() {
    let degraded = |n: u64| {
        Ok(serde_json::json!({
            "scan_count": n, "uptime_secs": 10, "runtime_id": "test-process",
            "mode": {"kind": "running"}, "fault": null, "watchdog_tripped": false,
            "device_health": [{"name": "coupler", "healthy": false},
                              {"name": "servo", "healthy": true}],
        }))
    };
    let health = watch(vec![degraded(1), degraded(5)]).await;
    assert_eq!(health.state, DeployHealthState::Running, "{health:?}");
    assert_eq!(health.unhealthy_devices, vec!["coupler".to_string()]);
}
/// A stage that blocks neither panics nor lags: `running` stays true and
/// `faults` stays 0. The runtime reports it as `stalled_for_ms`, and the
/// check must treat it like a stopped task, since history, alarms and the
/// scan count have stopped moving all the same.
#[tokio::test]
async fn a_snapshot_task_stuck_on_one_snapshot_fails_the_deploy() {
    let mut stuck = with_tap(12, true, 0, None).unwrap();
    stuck["snapshot_tap"]["stalled_for_ms"] = serde_json::json!(4200);
    let health = watch(vec![Ok(stuck)]).await;
    assert_eq!(health.state, DeployHealthState::Unmonitored, "{health:?}");
    assert!(
        health.detail.contains("stuck on one snapshot (4200 ms)"),
        "{health:?}"
    );
    assert!(!health.state.deploy_ok());
}

/// A running-mode `/status` read where the runtime reports the policy it
/// is enforcing (`None` = a runtime that predates the field).
fn with_policy(scan_count: u64, policy: Option<(&str, u64)>) -> Result<serde_json::Value, String> {
    let mut v = status(scan_count, None).unwrap();
    if let Some((on_loss, grace_secs)) = policy {
        v["supervision"] = serde_json::json!({"on_loss": on_loss, "grace_secs": grace_secs});
    }
    Ok(v)
}

fn declares(on_loss: project::SupervisionAction, grace_secs: u32) -> project::SupervisionConfig {
    project::SupervisionConfig {
        on_loss,
        grace_secs,
    }
}

/// The deploy carried an older runtime forward; the project declares
/// `safe_state`; the older runtime ignores the table. Every other signal is
/// green (reachable, scanning, no fault), and the protection the project
/// asked for does not exist. The check must say so and fail the deploy.
#[tokio::test]
async fn a_declared_safe_state_that_an_older_runtime_ignores_fails_the_deploy() {
    use project::SupervisionAction::SafeState;
    let declared = declares(SafeState, 45);
    let health = watch_declaring(vec![with_policy(1, None), with_policy(5, None)], &declared).await;
    assert_eq!(health.state, DeployHealthState::Unprotected, "{health:?}");
    assert!(!health.state.deploy_ok());
    assert!(health.detail.contains("predates the setting"), "{health:?}");
    assert!(health.detail.contains("NOT in force"), "{health:?}");
    assert!(health.detail.contains("45 s"), "{health:?}");
}

#[tokio::test]
async fn a_runtime_enforcing_a_different_policy_than_declared_fails_the_deploy() {
    use project::SupervisionAction::{Report, SafeState};
    for (declared, reported, expect) in [
        // reports report, declared safe_state
        (
            declares(SafeState, 45),
            ("report", 30),
            "reports on_loss = report",
        ),
        // right mode, wrong grace
        (declares(SafeState, 45), ("safe_state", 30), "grace 30 s"),
        // declared report but the runtime is enforcing safe_state
        (
            declares(Report, 30),
            ("safe_state", 30),
            "reports on_loss = safe_state",
        ),
    ] {
        let health = watch_declaring(
            vec![
                with_policy(1, Some(reported)),
                with_policy(5, Some(reported)),
            ],
            &declared,
        )
        .await;
        assert_eq!(
            health.state,
            DeployHealthState::Unprotected,
            "{declared:?} vs {reported:?}: {health:?}"
        );
        assert!(health.detail.contains(expect), "{health:?}");
    }
}

/// The check must not cry wolf: matching policies, a project that asks for
/// nothing (`report`) on a runtime that reports nothing, and a grace that
/// does not matter under `report`, all pass as before.
#[tokio::test]
async fn a_matching_or_unneeded_policy_does_not_change_the_verdict() {
    use project::SupervisionAction::{Report, SafeState};
    for (declared, reported) in [
        (declares(SafeState, 45), Some(("safe_state", 45))),
        (declares(Report, 30), Some(("report", 30))),
        (declares(Report, 30), Some(("report", 99))), // grace is irrelevant to report
        (declares(Report, 30), None),                 // older runtime, nothing to enforce
    ] {
        let health = watch_declaring(
            vec![with_policy(1, reported), with_policy(5, reported)],
            &declared,
        )
        .await;
        assert_eq!(
            health.state,
            DeployHealthState::Running,
            "{declared:?} vs {reported:?}: {health:?}"
        );
    }
}

/// A running-mode `/status` read with the runtime's `snapshot_tap`.
fn with_tap(
    scan_count: u64,
    running: bool,
    faults: u64,
    last_fault: Option<&str>,
) -> Result<serde_json::Value, String> {
    let mut v = status(scan_count, None).unwrap();
    v["snapshot_tap"] =
        serde_json::json!({"running": running, "faults": faults, "last_fault": last_fault});
    Ok(v)
}

/// The task that feeds history and process alarms has ended. The program
/// may well be scanning, but nothing is recorded, no alarm can be raised,
/// and `scan_count` froze with the tap, so the old check could only say
/// "unknown" without saying why. A runtime that cannot raise an alarm
/// fails the deploy, and says so.
#[tokio::test]
async fn a_stopped_snapshot_task_fails_the_deploy_as_unmonitored() {
    let health = watch(vec![with_tap(
        12,
        false,
        2,
        Some("the alarms stage panicked on scan 12: boom"),
    )])
    .await;
    assert_eq!(health.state, DeployHealthState::Unmonitored, "{health:?}");
    assert!(!health.state.deploy_ok(), "{health:?}");
    assert!(
        health.detail.contains("no alarm is evaluated"),
        "{health:?}"
    );
    assert!(
        health.detail.contains("alarms stage panicked"),
        "{health:?}"
    );
}

/// Frozen counters alone stay "unknown"; the tap field is what names
/// the cause, and it wins over the generic verdict.
#[tokio::test]
async fn a_stopped_snapshot_task_is_named_even_when_the_scan_count_is_frozen() {
    let health = watch(vec![
        with_tap(7, false, 0, None),
        with_tap(7, false, 0, None),
    ])
    .await;
    assert_eq!(health.state, DeployHealthState::Unmonitored, "{health:?}");
    assert!(!health.detail.contains("not confirmed by"), "{health:?}");
}

/// A tap that is still running but fails on every snapshot is the same
/// loss of alarms. It shows as a fault count that rises between reads.
#[tokio::test]
async fn a_snapshot_task_whose_fault_count_is_rising_fails_the_deploy() {
    let health = watch(vec![
        with_tap(
            2,
            true,
            3,
            Some("the alarms stage panicked on scan 2: boom"),
        ),
        with_tap(
            6,
            true,
            9,
            Some("the alarms stage panicked on scan 6: boom"),
        ),
    ])
    .await;
    assert_eq!(health.state, DeployHealthState::Unmonitored, "{health:?}");
    assert!(health.detail.contains("3 -> 9 faults"), "{health:?}");
    assert!(health.detail.contains("scan 6"), "{health:?}");
}

/// A fault that happened once and has not recurred does not fail the
/// deploy, but the verdict says it happened.
#[tokio::test]
async fn a_steady_fault_count_passes_with_the_fault_in_the_verdict() {
    let health = watch(vec![
        with_tap(
            2,
            true,
            1,
            Some("fell behind the scan loop: 4 snapshots were skipped"),
        ),
        with_tap(
            6,
            true,
            1,
            Some("fell behind the scan loop: 4 snapshots were skipped"),
        ),
        with_tap(
            9,
            true,
            1,
            Some("fell behind the scan loop: 4 snapshots were skipped"),
        ),
    ])
    .await;
    assert_eq!(health.state, DeployHealthState::Running, "{health:?}");
    assert!(health.detail.contains("recorded 1 fault"), "{health:?}");
    assert!(
        health.detail.contains("4 snapshots were skipped"),
        "{health:?}"
    );
}

/// A healthy tap, and a runtime build that predates the field, change
/// nothing about the verdict.
#[tokio::test]
async fn a_healthy_or_missing_snapshot_tap_does_not_change_the_verdict() {
    let healthy = watch(vec![with_tap(1, true, 0, None), with_tap(5, true, 0, None)]).await;
    assert_eq!(healthy.state, DeployHealthState::Running, "{healthy:?}");
    assert!(!healthy.detail.contains("fault"), "{healthy:?}");

    let older = watch(vec![status(1, None), status(5, None)]).await;
    assert_eq!(older.state, DeployHealthState::Running, "{older:?}");
}

fn reading(n: u64, uptime: u64, id: &str, mode: &str) -> Result<serde_json::Value, String> {
    let mut v = status(n, None).unwrap();
    v["uptime_secs"] = uptime.into();
    v["runtime_id"] = id.into();
    v["mode"]["kind"] = mode.into();
    Ok(v)
}

#[tokio::test]
async fn paused_and_single_step_programs_do_not_pass() {
    for mode in ["paused", "step"] {
        let h = watch(vec![reading(3, 10, "a", mode)]).await;
        assert_eq!(h.state, DeployHealthState::NotRunning, "{h:?}");
        assert!(!h.state.deploy_ok());
    }
}

#[tokio::test]
async fn a_frozen_positive_counter_is_unknown_not_running() {
    let h = watch(vec![status(3, None)]).await;
    assert_eq!(h.state, DeployHealthState::Unknown, "{h:?}");
    assert!(!h.state.deploy_ok());
}

#[tokio::test]
async fn restart_must_begin_a_fresh_observation() {
    // A restarted process may already have a greater count by the next poll.
    for (count, uptime, id) in [(2, 0, "a"), (900, 0, "a"), (900, 10, "b")] {
        let h = watch(vec![
            reading(800, 10, "a", "running"),
            reading(count, uptime, id, "running"),
        ])
        .await;
        assert_eq!(h.state, DeployHealthState::Unknown, "{h:?}");
    }
    let h = watch(vec![
        reading(800, 10, "a", "running"),
        reading(2, 0, "b", "running"),
        reading(5, 1, "b", "running"),
    ])
    .await;
    assert_eq!(h.state, DeployHealthState::Running, "{h:?}");
}

#[tokio::test]
async fn equal_counts_between_long_period_scans_are_waited_for() {
    let mut reads = vec![status(3, None); 6];
    for v in reads.iter_mut().flatten() {
        v["scan_period_ms"] = 5000.into();
    }
    reads.push(status(4, None));
    assert_eq!(watch(reads).await.state, DeployHealthState::Running);
}

#[tokio::test]
async fn missing_status_fields_are_not_assumed_healthy() {
    let h = watch(vec![Ok(serde_json::json!({"scan_count": 10}))]).await;
    assert_eq!(h.state, DeployHealthState::Unknown);
    // Older builds without the new identity remain compatible using uptime.
    let mut a = status(3, None).unwrap();
    let mut b = status(4, None).unwrap();
    a.as_object_mut().unwrap().remove("runtime_id");
    b.as_object_mut().unwrap().remove("runtime_id");
    assert_eq!(
        watch(vec![Ok(a), Ok(b)]).await.state,
        DeployHealthState::Running
    );
}

#[tokio::test]
async fn a_read_error_breaks_the_progress_observation() {
    let h = watch(vec![
        status(3, None),
        Err("connection lost".into()),
        status(4, None),
    ])
    .await;
    assert_eq!(h.state, DeployHealthState::Unknown);
}

#[tokio::test]
async fn deadline_cancels_a_hanging_read() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    struct Dropped(Arc<AtomicBool>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicBool::new(false));
    let h = tokio::time::timeout(
        Duration::from_millis(500),
        watch_restarted_program(
            || {
                let guard = Dropped(dropped.clone());
                async move {
                    let _guard = guard;
                    std::future::pending::<Result<StatusReading, String>>().await
                }
            },
            Duration::from_millis(10),
            Duration::from_millis(1),
            &project::SupervisionConfig::default(),
        ),
    )
    .await
    .expect("the health deadline must bound the read");
    assert_eq!(h.state, DeployHealthState::Unknown);
    assert!(h.detail.contains("deadline"));
    assert!(
        dropped.load(Ordering::SeqCst),
        "pending read must be cancelled"
    );
}

#[tokio::test]
async fn deadline_also_bounds_the_poll_sleep() {
    let h = tokio::time::timeout(
        Duration::from_millis(500),
        watch_restarted_program(
            || async { serde_json::from_value(status(0, None)?).map_err(|e| e.to_string()) },
            Duration::from_millis(10),
            Duration::from_secs(60),
            &project::SupervisionConfig::default(),
        ),
    )
    .await
    .expect("poll sleep must not extend the deadline");
    assert_eq!(h.state, DeployHealthState::Unknown);
}
