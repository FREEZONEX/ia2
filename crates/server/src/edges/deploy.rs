//! Package a checked snapshot, transfer it and observe the restarted runtime.
use super::{
    health::{read_status, watch_restarted_program},
    ssh::{collect, first_line, query_service, sh_squote, ssh_cmd, EDGE_UNIT},
};
use crate::deploy_snapshot::DeploySnapshot;
use project::Edge;
use serde::Serialize;
use std::{io, process::Stdio, sync::OnceLock, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use ts_rs::TS;

/// Hard outer timeout on the remote deploy transfer + restart script.
const SSH_DEPLOY_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct DeployReport {
    pub ok: bool,
    /// Timestamped version directory created on the edge (e.g.
    /// `2026-05-12T08-30-00`).
    pub version: String,
    /// Tail of stdout/stderr from the remote script — useful for
    /// surfacing the "what just happened" to the user.
    pub log: String,
    /// Structured caveat on an otherwise-successful deploy: the
    /// install_dir/systemd drift warning, or a fieldbus device still down
    /// when the health check passed. `None` = nothing to flag.
    /// Machine-readable so clients don't have to grep the log.
    pub warning: Option<String>,
    /// What the restarted runtime reported: whether the deployed program
    /// is actually running. `ok` is `false` when continuous operation is
    /// not confirmed after a restart, although the
    /// new version is installed and current. `None` when the deploy failed
    /// before anything was restarted.
    pub health: Option<DeployHealth>,
}

/// The deployed program's state after the restart, read from the edge
/// runtime's `/status`.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct DeployHealth {
    pub state: DeployHealthState,
    /// What the check saw: the scan count, the fault, what never happened,
    /// or why nothing was checked.
    pub detail: String,
    /// Devices down at the last read. The program runs, but inputs from
    /// these are frozen; right after a restart a device may still be
    /// connecting.
    pub unhealthy_devices: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum DeployHealthState {
    /// Consecutive reads show continuous mode and advancing scans without a fault.
    Running,
    /// The runtime answers, but its program stopped (the fault is in
    /// `detail`) or its scan watchdog latched the outputs off.
    Faulted,
    /// The runtime explicitly reports paused or single-step mode.
    NotRunning,
    /// The program may well be running, but the alarm-supervision policy the
    /// project declares (`[supervision] on_loss = "safe_state"`) is NOT the one
    /// the edge's runtime is enforcing: most often a runtime built before the
    /// setting, which ignores it without a word (a deploy that ships no binary
    /// keeps the edge's own). The declared protection does not exist. Fails
    /// the deploy.
    Unprotected,
    /// The runtime answers, but the task that feeds its history, its process
    /// alarms and the scan counter this check reads has stopped, or is
    /// failing right now. Nothing is recorded and no alarm is evaluated, and
    /// because `scan_count` freezes with it, the program's progress cannot be
    /// confirmed either. Fails the deploy: a runtime that cannot raise an
    /// alarm is not one to leave running unattended.
    Unmonitored,
    /// The check could not confirm progress within its deadline. This is
    /// not evidence that the program or the physical equipment stopped.
    Unknown,
    /// Nothing to check: no restart happened, or the service runs from
    /// another install_dir (see `warning`).
    NotChecked,
}

impl DeployHealthState {
    /// Whether the deploy achieved what it is for: the new program running.
    pub(super) fn deploy_ok(self) -> bool {
        matches!(self, Self::Running | Self::NotChecked)
    }
}

/// How long deploy waits after a restart for the new program's first scan.
/// Devices connect before the first scan (an EtherCAT walk, a slow Modbus
/// connect), so this is generous; a healthy program answers in seconds.
const HEALTH_WINDOW: Duration = Duration::from_secs(30);
/// Between two reads of the edge's `/status`.
const HEALTH_POLL: Duration = Duration::from_secs(1);

#[derive(Debug, thiserror::Error)]
pub enum DeployError {
    #[error("packaging project: {0}")]
    Pack(String),
    #[error("ssh: {0}")]
    Ssh(#[from] io::Error),
    #[error("remote script failed (exit {0}):\n{1}")]
    Remote(i32, String),
}

/// Deploy a project directory + optional runtime binary to one edge.
///
/// `snapshot`        private project copy that passed the runtime preflight.
/// `web_dist`        built web assets (the IDE server's own
///                   `--static-dir`). Optional — when present they land
///                   at `<install_dir>/current/web` so the edge runtime
///                   can serve the standalone HMI panel; when None the
///                   remote script carries the previous version's `web/`
///                   forward (same rule as the binary).
pub async fn deploy_to_edge(
    edge: &Edge,
    snapshot: &DeploySnapshot,
    web_dist: Option<&std::path::Path>,
) -> Result<DeployReport, DeployError> {
    // ---- Pack the checked project (+ optional binary) into a tar stream ----
    // Stream the checked copy with `tar -cf -` into SSH; no additional
    // archive file is needed. The script on the edge extracts to a
    // timestamped dir and atomically flips the symlink.
    let mut tar = Command::new("tar");
    tar.arg("-cf").arg("-");
    // Keep host-only metadata out of the archive — a macOS bsdtar
    // otherwise embeds pax records the edge's GNU tar warns about once
    // per entry, drowning the deploy log.
    tar.args(host_tar_metadata_flags());
    tar.arg("-C")
        .arg(snapshot.root())
        .arg(DeploySnapshot::PROJECT);
    if let Some(name) = snapshot.runtime_name() {
        tar.arg(name);
    }
    let web_basename = match web_dist {
        Some(dir) => {
            let dir = dir
                .canonicalize()
                .map_err(|e| DeployError::Pack(e.to_string()))?;
            let name = dir
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_string)
                .ok_or_else(|| DeployError::Pack("web dist dir has no utf-8 name".into()))?;
            if matches!(
                name.as_str(),
                DeploySnapshot::PROJECT | DeploySnapshot::RUNTIME
            ) {
                return Err(DeployError::Pack(format!(
                    "reserved web archive name: {name}"
                )));
            }
            tar.arg("-C")
                .arg(dir.parent().unwrap())
                .arg(format!("./{name}"));
            Some(name)
        }
        None => None,
    };
    tar.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut tar_child = tar.spawn().map_err(|e| DeployError::Pack(e.to_string()))?;
    let mut tar_stdout = tar_child
        .stdout
        .take()
        .ok_or_else(|| DeployError::Pack("tar stdout missing".into()))?;
    let tar_stderr = tar_child.stderr.take().expect("piped tar stderr");
    // ---- ssh remote script ----
    let script = remote_deploy_script(
        &edge.install_dir,
        DeploySnapshot::PROJECT,
        snapshot.runtime_name(),
        web_basename.as_deref(),
    );

    let mut ssh = ssh_cmd(edge)
        .arg(format!("bash -c {}", sh_squote(&script.command)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut ssh_stdin = ssh.stdin.take().expect("ssh stdin");

    // One deadline owns both children and every pipe. On transfer
    // failure drop both ends of the pump before waiting for either process.
    // A tar reader may accept EOF between two members. Only release
    // the per-transfer trailer after the producer has reported success.
    let pump = async move {
        let sent = tokio::io::copy(&mut tar_stdout, &mut ssh_stdin).await;
        drop(tar_stdout);
        let status = tar_child.wait().await?;
        if sent.is_ok() && status.success() {
            ssh_stdin.write_all(script.trailer.as_bytes()).await?;
            ssh_stdin.shutdown().await?;
        }
        Ok::<_, io::Error>((status, sent))
    };
    let drain = async move {
        let mut input = tar_stderr.take(64 * 1024);
        let mut head = Vec::new();
        input.read_to_end(&mut head).await?;
        tokio::io::copy(&mut input.into_inner(), &mut tokio::io::sink()).await?;
        Ok::<_, io::Error>(head)
    };
    let (out, pump_result, tar_errors) =
        tokio::time::timeout(SSH_DEPLOY_TIMEOUT, async {
            tokio::join!(collect(ssh, 4 * 1024 * 1024), pump, drain)
        }).await.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, format!(
            "deploy transfer or script timed out after {} s. Check the remote state before retrying",
            SSH_DEPLOY_TIMEOUT.as_secs())))?;
    let out = out?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = strip_pax_keyword_warnings(&String::from_utf8_lossy(&out.stderr));
    let combined = format!(
        "{stdout}{}{stderr}",
        if !stderr.is_empty() {
            "\n--stderr--\n"
        } else {
            ""
        }
    );

    if !out.status.success() {
        // A remote failure can break the local pipe. Retain both
        // diagnostics, especially when a producer failure withheld the trailer.
        let mut log = combined;
        if let Ok((status, _)) = pump_result {
            if !status.success() {
                let detail = tar_errors.as_deref().unwrap_or_default();
                log.push_str(&format!(
                    "\nLocal tar exited with {status}: {}",
                    first_line(&String::from_utf8_lossy(detail))
                ));
            }
        }
        return Err(DeployError::Remote(out.status.code().unwrap_or(-1), log));
    }
    let (tar_status, sent) =
        pump_result.map_err(|e| DeployError::Pack(format!("streaming tar: {e}")))?;
    if !tar_status.success() {
        return Err(DeployError::Pack(format!(
            "local tar exited with {tar_status}, publication unconfirmed"
        )));
    }
    sent.map_err(|e| {
        DeployError::Pack(format!("tar stream to the edge aborted mid-transfer: {e}"))
    })?;

    // The script prints `VERSION=<ts>` as its last informational line.
    // Its absence from a "successful" run means the script we shipped
    // and the script that ran have drifted — refuse to guess.
    let Some(version) = stdout
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("VERSION="))
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 128
                && v.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
        })
        .map(str::to_string)
    else {
        return Err(DeployError::Remote(
            0,
            format!("remote script succeeded but printed no VERSION= line — deploy state unknown\n{combined}"),
        ));
    };

    // Guard the classic drift: deploying to an `install_dir` the running
    // service doesn't actually read. systemd is the source of truth — if its
    // ExecStart runs from a different tree, this deploy is invisible to it.
    // Surfaced BOTH as a structured `warning` field and prepended to the
    // log, so agents don't have to grep prose.
    let mut combined = combined;
    let mut warning = None;
    let mut service_error = None;
    let restart_marker = format!("RESTARTED={EDGE_UNIT}");
    let restarted = stdout.lines().any(|line| line == restart_marker);
    let svc = match query_service(edge).await {
        Ok(svc) => svc,
        Err(e) => {
            if restarted {
                let msg =
                    format!("Cannot confirm the project directory for the restarted unit: {e}");
                combined = format!("WARNING: {msg}\n{combined}");
                service_error = Some(msg);
            }
            Default::default()
        }
    };
    if let Some(svc_root) = svc
        .project_dir
        .as_deref()
        .map(|pd| pd.strip_suffix("/current/project").unwrap_or(pd))
    {
        if svc_root != edge.install_dir {
            let msg = format!(
                "deployed to install_dir={} but systemd '{EDGE_UNIT}' runs from {} — \
                 the service will NOT see this deploy. Reconcile the edge's install_dir with the \
                 unit's INSTALL_DIR.",
                edge.install_dir, svc_root,
            );
            combined = format!("WARNING: {msg}\n{combined}");
            warning = Some(msg);
        }
    }

    // A restart that succeeded says nothing about the program: it may
    // fault on its first scan, or its VM may never start, while systemd
    // reports the unit active. Ask the runtime itself.
    let health = if let Some(detail) = service_error {
        DeployHealth {
            state: DeployHealthState::Unknown,
            detail,
            unhealthy_devices: Vec::new(),
        }
    } else if warning.is_some() {
        DeployHealth {
            state: DeployHealthState::NotChecked,
            detail: "the service directory could not be matched to this deploy".into(),
            unhealthy_devices: Vec::new(),
        }
    } else if !restarted {
        DeployHealth {
            state: DeployHealthState::NotChecked,
            detail: format!(
                "nothing was restarted ({EDGE_UNIT}.service is not enabled or systemd is absent)"
            ),
            unhealthy_devices: Vec::new(),
        }
    } else {
        watch_restarted_program(
            || read_status(edge, &version),
            HEALTH_WINDOW,
            HEALTH_POLL,
            snapshot.supervision(),
        )
        .await
    };
    let ok = health.state.deploy_ok();
    combined = format!("{combined}\nHEALTH={:?}: {}\n", health.state, health.detail);
    if !ok {
        let prev = stdout
            .lines()
            .find_map(|l| l.strip_prefix("PREV="))
            .filter(|p| !p.is_empty());
        combined.push_str(&format!(
            "The installer selected version {version}, but continuous operation was not confirmed. \
             Inspect runtime and plant state before redeploying or rolling back{} \
             (docs/edge-deploy.md, Rollback).\n",
            prev.map(|p| format!(" to {p}")).unwrap_or_default()
        ));
    } else if health.state == DeployHealthState::Running && !health.unhealthy_devices.is_empty() {
        warning = Some(format!(
            "the program runs, but {} {} down at the check (it may still be connecting): {}",
            health.unhealthy_devices.len(),
            if health.unhealthy_devices.len() == 1 {
                "device was"
            } else {
                "devices were"
            },
            health.unhealthy_devices.join(", ")
        ));
    }

    Ok(DeployReport {
        ok,
        version,
        log: combined,
        warning,
        health: Some(health),
    })
}

/// Metadata-suppression flags for the host `tar`, probed once per
/// process. bsdtar (the macOS default) records xattrs as
/// `LIBARCHIVE.xattr.*` pax headers, BSD file flags as `SCHILY.fflags`,
/// and Finder blobs as AppleDouble `._*` copies; the edge's GNU tar
/// prints "Ignoring unknown extended header keyword" for each such
/// record. `--no-xattrs` drops the xattr headers, `--no-fflags` the
/// fflags, `--no-mac-metadata` the AppleDouble copies. The
/// COPYFILE_DISABLE=1 env only gates that last, AppleDouble path —
/// measured on bsdtar 3.5.3 the pax headers still get written with it
/// set, so the env var alone doesn't cut it. GNU tar stores none of
/// this unless asked but rejects the two bsdtar-only flags as unknown
/// options, hence the version sniff rather than passing them blindly.
pub(super) fn host_tar_metadata_flags() -> &'static [&'static str] {
    static FLAGS: OnceLock<&'static [&'static str]> = OnceLock::new();
    FLAGS.get_or_init(|| {
        let version = std::process::Command::new("tar")
            .arg("--version")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        tar_metadata_flags(&version)
    })
}

pub(super) fn tar_metadata_flags(version: &str) -> &'static [&'static str] {
    if version.contains("bsdtar") {
        &["--no-xattrs", "--no-fflags", "--no-mac-metadata"]
    } else {
        &[]
    }
}

/// Drop the per-record "Ignoring unknown extended header keyword" lines
/// GNU tar prints when pax metadata slips through anyway (a host tar the
/// probe didn't recognise, or an archive packed by an older server).
/// Everything else in stderr is kept verbatim.
pub(super) fn strip_pax_keyword_warnings(stderr: &str) -> String {
    stderr
        .lines()
        .filter(|l| !l.contains("Ignoring unknown extended header keyword"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) struct InstallScript {
    pub(super) command: String,
    pub(super) trailer: String,
}

/// Build the shell snippet that runs on the edge. Reads the project
/// tarball from stdin, extracts into a timestamped version dir, swaps
/// the `current` symlink atomically (rename(2) of a temp symlink), and
/// restarts the enabled system unit. Only the manager whose status we
/// inspect can own this handover. The user manager is independent.
///
/// Stop before each link change. In particular a failed restart can
/// leave a queued retry which would execute the previous program as soon
/// as we put its link back. A restored link never authorizes a restart.
pub(super) fn remote_deploy_script(
    install_dir: &str,
    project_basename: &str,
    binary_basename: Option<&str>,
    web_basename: Option<&str>,
) -> InstallScript {
    let trailer = uuid::Uuid::new_v4().simple().to_string();
    let mut bin_swap = String::new();
    if let Some(name) = binary_basename {
        if name != DeploySnapshot::RUNTIME {
            bin_swap.push_str(&format!(
                "mv \"$DEST/\"{} \"$DEST/runtime\"\n",
                sh_squote(name)
            ));
        }
        bin_swap.push_str("chmod +x \"$DEST/runtime\"\n");
    }
    // Normalise the bundled web assets (whatever their local dir was
    // called, usually `dist`) to `$DEST/web` — the fixed path the systemd
    // unit's `--static-dir` points at.
    let web_swap = match web_basename {
        Some(name) if name != "web" => {
            let web = sh_squote(name);
            format!("if [ -d \"$DEST/\"{web} ]; then\n  mv \"$DEST/\"{web} \"$DEST/web\"\nfi\n",)
        }
        _ => String::new(),
    };
    // Single-quote every value that lands in the remote script. `{:?}`
    // (Debug) is NOT shell quoting: it escapes `"`/`\` but leaves `$(…)`
    // and backticks live inside the resulting double-quoted assignment.
    let install_dir = sh_squote(install_dir);
    let project_basename = sh_squote(project_basename);
    let command = format!(
        r#"set -euo pipefail
INSTALL_DIR={install_dir}
PROJECT={project_basename}
TS=$(date -u +%Y-%m-%dT%H-%M-%SZ)
mkdir -p "$INSTALL_DIR/versions"
DEST=$(mktemp -d "$INSTALL_DIR/versions/$TS.XXXXXX")
PUBLISHING=0
LOCK_DIR=""
TMPLINK=""
cleanup_staged() {{
  if [ -n "$TMPLINK" ] && [ "$(readlink "$TMPLINK" || true)" = "$DEST" ]; then
    rm -- "$TMPLINK" || echo "WARNING: cannot remove $TMPLINK" >&2
  fi
  if [ -n "$LOCK_DIR" ]; then
    rmdir "$LOCK_DIR" || echo "WARNING: cannot release $LOCK_DIR" >&2
  fi
  if [ "$PUBLISHING" -eq 0 ] && [ -n "${{DEST:-}}" ] && [ -d "$DEST" ]; then
    rm -rf -- "$DEST"
  fi
}}
trap cleanup_staged EXIT
# Match the old version-directory traversal permissions; the service may
# run as a different account from the SSH deployer.
chmod 755 "$DEST"
TS=$(basename "$DEST")
# Tee the exact stream into tar (fd 3) and a 32-byte tail. Drain any
# padding or trailer tar left unread. Both pipelines must succeed.
STAMP=$(mktemp "$DEST/.transfer.XXXXXX")
# Minimal Linux images can mount procfs without creating /dev/fd.
if [ -d /dev/fd ]; then FDS=/dev/fd
elif [ -d /proc/self/fd ]; then FDS=/proc/self/fd
else
  echo "deployment requires /dev/fd or /proc/self/fd" >&2
  exit 5
fi
{{ tee "$FDS/3" | tail -c 32 > "$STAMP"; }} 3>&1 | {{
  tar -xf - -C "$DEST" || exit 5
  cat >/dev/null
}}
if ! printf '%s' '{trailer}' | cmp -s - "$STAMP"; then
  echo "incomplete archive transfer; current was not changed" >&2
  exit 5
fi
rm -- "$STAMP"
# If a project subdir was bundled, lift its contents up so the layout is
# always $DEST/project + $DEST/runtime (whether the binary was sent or not).
if [ -d "$DEST/$PROJECT" ] && [ "$PROJECT" != "project" ]; then
  mv "$DEST/$PROJECT" "$DEST/project"
fi
{bin_swap}{web_swap}# Serialize selection, restart and rollback across separate IDE servers.
# Each transfer has a private directory. Only publication needs the lock.
LOCK="$INSTALL_DIR/.ia2-publish"
if command -v flock >/dev/null 2>&1; then
  # This file remains. The descriptor lock expires on process exit.
  exec 9>>"$LOCK"
  if ! flock -n 9; then
    echo "cannot lock $LOCK for publication; check for another deployment" >&2
    exit 4
  fi
else
  # An exclusive directory also conflicts with a file held by flock.
  if ! mkdir "$LOCK"; then
    echo "cannot reserve $LOCK; check for another deployment or an interrupted publish" >&2
    exit 4
  fi
  LOCK_DIR="$LOCK"
fi
PREV=""
if [ -L "$INSTALL_DIR/current" ]; then
  PREV=$(readlink "$INSTALL_DIR/current")
elif [ -e "$INSTALL_DIR/current" ]; then
  echo "ERROR: current exists and is not a version link" >&2
  exit 3
fi
echo "PREV=$PREV"
# Carry forward the runtime binary from `current` if this deploy didn't ship one.
if [ ! -f "$DEST/runtime" ] && [ -f "$INSTALL_DIR/current/runtime" ]; then
  cp "$INSTALL_DIR/current/runtime" "$DEST/runtime"
fi
# Same for the HMI panel assets — a dev-server deploy (no dist) keeps
# whatever panel the edge already had.
if [ ! -d "$DEST/web" ] && [ -d "$INSTALL_DIR/current/web" ]; then
  cp -R "$INSTALL_DIR/current/web" "$DEST/web"
fi
if [ ! -x "$DEST/runtime" ]; then
  echo "no runtime binary in $DEST and no prior current to copy from" >&2
  exit 2
fi
# A script launcher uses its interpreter. For native executables,
# compare ELF magic, class and byte order (0..6) plus e_machine (18..20)
# with the running shell. No test invocation of a staged PLC program.
if ! printf '#!' | cmp -s -n 2 - "$DEST/runtime"; then
  if ! cmp -s -n 6 "$DEST/runtime" "/proc/$$/exe" ||
     ! cmp -s -n 2 "$DEST/runtime" "/proc/$$/exe" 18 18; then
    echo "runtime ELF architecture mismatch or unreadable edge ABI; current unchanged" >&2
    exit 2
  fi
fi
# Prepare everything before interrupting the running service. A manager
# with a scheduled retry must not follow a link as it is switched.
ln -s "$DEST" "$INSTALL_DIR/.current.new.$TS"
TMPLINK="$INSTALL_DIR/.current.new.$TS"
MANAGED=0
if command -v systemctl >/dev/null 2>&1 && systemctl is-enabled --quiet {EDGE_UNIT} 2>/dev/null; then
  MANAGED=1
  if ! sudo -n systemctl stop {EDGE_UNIT} >&2; then
    echo "ERROR: stop failed before activation; current unchanged, runtime state is unconfirmed" >&2
    exit 3
  fi
fi
if [ "$MANAGED" -eq 1 ] || [ -d /run/systemd/system ]; then
  # A successful stop job can leave the unit failed, including after a
  # final checkpoint error. Disabling a unit can leave a retry queued.
  if ! idle=$(systemctl show {EDGE_UNIT} --value -p ActiveState -p Job) || [ "$idle" != inactive ]; then
    echo "ERROR: system unit failed, active, queued or unconfirmed; inspect systemctl status {EDGE_UNIT} before retrying; current unchanged" >&2
    exit 3
  fi
fi
check_selection() {{
  if [ -z "$1" ] && [ ! -L "$INSTALL_DIR/current" ] && [ ! -e "$INSTALL_DIR/current" ]; then
    return 0
  fi
  if [ -z "$1" ] || [ "$(readlink "$INSTALL_DIR/current" || true)" != "$1" ]; then
    PUBLISHING=1
    echo "ERROR: current changed elsewhere; leaving it alone, runtime state is unconfirmed" >&2
    exit 3
  fi
}}
check_selection "$PREV"
# Retain the new version even if interrupted just after rename.
PUBLISHING=1
mv -Tf "$TMPLINK" "$INSTALL_DIR/current"
echo "VERSION=$TS"
if [ "$MANAGED" -eq 0 ]; then
  echo "({EDGE_UNIT}.service not enabled; the new version is staged but nothing restarted)" >&2
elif sudo -n systemctl restart {EDGE_UNIT} >&2; then
  echo "RESTARTED={EDGE_UNIT}"
else
  echo "ERROR: FAILED to restart the {EDGE_UNIT} system unit; runtime state is unconfirmed" >&2
  check_selection "$DEST"
  # A failed restart can already have queued an automatic retry. Only
  # restore the old link after the same manager has cancelled that job.
  if ! sudo -n systemctl stop {EDGE_UNIT} >&2; then
    check_selection "$DEST"
    rm -- "$INSTALL_DIR/current"
    echo "ERROR: stop unconfirmed; removed current to prevent a retry selecting either version. Previous link: $PREV" >&2
    exit 3
  fi
  check_selection "$DEST"
  if [ -n "$PREV" ]; then
    ln -s "$PREV" "$TMPLINK"
    mv -Tf "$TMPLINK" "$INSTALL_DIR/current"
    echo "ROLLED_BACK=$PREV" >&2
  else
    rm -- "$INSTALL_DIR/current"
    echo "ROLLED_BACK=none (no previous current link)" >&2
  fi
  exit 3
fi
"#,
    );
    InstallScript { command, trailer }
}
