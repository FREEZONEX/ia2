//! Own the process and its pipes in one future. No cancellation path
//! leaves a writer task running or an unread pipe blocking a child.

use project::Edge;
use std::{
    io,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
};

const MAX_STDERR: usize = 128 * 1024;
/// Hard outer timeout on short ssh+curl / systemd control hops so a wedged
/// remote shell or half-open TCP link cannot block an HTTP handler forever.
const SSH_CONTROL_TIMEOUT: Duration = Duration::from_secs(15);

/// Read at most one byte beyond the limit. A complete marker cannot
/// turn a truncated response into a successful command.
async fn read_pipe(
    mut pipe: impl AsyncRead + Unpin,
    limit: usize,
    stream: &str,
) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut chunk = vec![0; 16 * 1024];
    loop {
        let count = chunk.len().min(limit + 1 - data.len());
        let n = pipe.read(&mut chunk[..count]).await?;
        if n == 0 {
            return Ok(data);
        }
        if n > limit - data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{stream} exceeds the {limit}-byte limit"),
            ));
        }
        // A four-byte curl trailer must not double a full buffer.
        if data.len() + n > data.capacity() && data.capacity() > limit / 2 {
            data.reserve_exact(limit - data.len());
        }
        data.extend_from_slice(&chunk[..n]);
    }
}

pub(super) async fn collect(mut child: Child, limit: usize) -> io::Result<Output> {
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (status, stdout, stderr) = tokio::try_join!(
        child.wait(),
        read_pipe(stdout, limit, "ssh stdout"),
        read_pipe(stderr, MAX_STDERR, "ssh stderr")
    )?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

pub(super) async fn capture(
    edge: &Edge,
    remote: &str,
    payload: Option<&[u8]>,
    limit: usize,
) -> io::Result<Output> {
    let mut child = ssh_cmd(edge)
        .arg(remote)
        .stdin(if payload.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take();
    tokio::time::timeout(SSH_CONTROL_TIMEOUT, async move {
        let send = async move {
            if let (Some(mut pipe), Some(bytes)) = (stdin, payload) {
                pipe.write_all(bytes).await?;
                pipe.shutdown().await?;
            }
            Ok::<_, io::Error>(())
        };
        let (out, sent) = tokio::join!(collect(child, limit), send);
        let out = out?;
        // Let the remote process explain an early failure. Never accept
        // success if we failed to supply all of the requested body.
        if out.status.success() {
            sent?;
        }
        Ok(out)
    })
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "ssh command timed out after {} s",
                SSH_CONTROL_TIMEOUT.as_secs()
            ),
        )
    })?
}

/// systemd unit name for the edge runtime. The unit is the single source
/// of truth on the box for *where* the runtime listens (its `--bind` port)
/// and *which* project dir it runs — so when the configured port doesn't
/// answer we ask systemd rather than failing blind on one fixed port.
pub(super) const EDGE_UNIT: &str = "ia2";

/// What the box's service manager reports about the runtime. Authoritative:
/// the edge config's `runtime_port` is only a fast-path hint, so a port/path
/// drift (or a stopped service) yields a real answer instead of a bare
/// connection failure.
#[derive(Debug, Default)]
pub(super) struct ServiceState {
    /// `ActiveState` verbatim (`active`|`inactive`|`failed`|…). Empty when
    /// systemd or the unit isn't present (non-systemd edge / not installed).
    pub(super) active_state: String,
    /// Port parsed from the unit's ExecStart `--bind 127.0.0.1:PORT`.
    pub(super) bind_port: Option<u16>,
    /// `--project-dir` from ExecStart — lets deploy detect path drift.
    pub(super) project_dir: Option<String>,
}

impl ServiceState {
    pub(super) fn is_active(&self) -> bool {
        self.active_state == "active"
    }
}

/// Ask systemd on the edge about the runtime unit (one ssh round-trip).
/// `systemctl show` prints empty values for an unknown unit and still exits
/// 0, so we parse defensively and never error on "no such unit".
pub(super) async fn query_service(edge: &Edge) -> io::Result<ServiceState> {
    let cmd =
        format!("systemctl show {EDGE_UNIT} -p ActiveState -p ExecStart --no-pager 2>/dev/null");
    let out = capture(edge, &cmd, None, 128 * 1024).await?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "systemd query failed ({}) {}",
            out.status,
            first_line(&String::from_utf8_lossy(&out.stderr))
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut st = ServiceState::default();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("ActiveState=") {
            st.active_state = v.trim().to_string();
        } else if line.starts_with("ExecStart=") {
            // The value embeds `argv[]=<bin> --project-dir <dir> --bind host:port ; …`.
            // Scan adjacent tokens for the two flags we care about.
            let toks: Vec<&str> = line.split_whitespace().collect();
            for w in toks.windows(2) {
                match w[0] {
                    "--bind" => st.bind_port = w[1].rsplit(':').next().and_then(|p| p.parse().ok()),
                    "--project-dir" => st.project_dir = Some(w[1].to_string()),
                    _ => {}
                }
            }
        }
    }
    Ok(st)
}

/// Build the base ssh command with our usual options: explicit port,
/// optional user, connect timeout, BatchMode (so we never hang on a
/// password prompt — keys / agent only).
///
/// The destination is an argv entry, not a shell word, so metacharacters in
/// it are inert — but `ssh` parses any argument starting with `-` as an
/// OPTION, and `-oProxyCommand=…` would run a command on this machine. That
/// is why `ProjectStore` refuses such a value on read, write and create
/// (`validate_edge_target`); this function relies on an `Edge` having come
/// through that door.
pub(super) fn ssh_cmd(edge: &Edge) -> Command {
    ssh_with_options(edge, std::iter::empty::<&str>())
}

/// OpenSSH parses everything after `-- destination` as the remote
/// command. Forwarding and session options must precede that boundary.
pub(super) fn ssh_with_options<S: AsRef<std::ffi::OsStr>>(
    edge: &Edge,
    options: impl IntoIterator<Item = S>,
) -> Command {
    let mut c = Command::new("ssh");
    // A cancelled health check must not leave an SSH child waiting forever.
    c.kill_on_drop(true);
    c.arg("-p")
        .arg(edge.ssh_port.to_string())
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("ConnectTimeout=5")
        .arg("-o")
        .arg("ServerAliveInterval=5")
        .arg("-o")
        .arg("ServerAliveCountMax=2")
        .arg("-o")
        .arg("StrictHostKeyChecking=accept-new");
    let target = if edge.ssh_user.is_empty() {
        edge.host.clone()
    } else {
        format!("{}@{}", edge.ssh_user, edge.host)
    };
    c.args(options).arg("--").arg(target);
    c
}

/// The forwarding half of the attach command line.
///
/// `ExitOnForwardFailure=yes` is load-bearing, not hygiene. Without it a
/// failed LOCAL bind is non-fatal to ssh: it logs "bind: Address already in
/// use", stays connected and forwards nothing. The readiness probe in
/// `attachment::open` connects to the port to decide the tunnel is up — and on a
/// lost port race that connect SUCCEEDS, because the process that won the
/// port is listening there. The IDE would then proxy the whole runtime
/// session to an unrelated local listener and call it attached. With the
/// option, ssh exits, `try_wait` sees it, and the caller gets ssh's own
/// error.
pub(super) fn forward_options(local_port: u16, runtime_port: u16) -> [String; 4] {
    [
        "-o".into(),
        "ExitOnForwardFailure=yes".into(),
        "-L".into(),
        // Pin BOTH the local listener and the remote target to loopback so
        // `GatewayPorts yes` in ~/.ssh/config cannot expose an unauthenticated
        // edge runtime to the LAN.
        format!("127.0.0.1:{local_port}:127.0.0.1:{runtime_port}"),
    ]
}

pub(super) fn first_line(s: &str) -> &str {
    let s = s
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim_end();
    &s[..s.floor_char_boundary(512)]
}

/// Quote `s` as a single shell word using single quotes, which disable
/// all expansion. Unlike Rust's `{:?}` Debug formatting — whose
/// double-quote escaping still lets `$(…)` / backticks run — this is safe
/// for interpolating arbitrary values into a remote shell script. An
/// embedded single quote is closed, escaped, and reopened (`'\''`), the
/// same trick `proxy_edge_runtime_op` uses for a URL.
pub(super) fn sh_squote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}
