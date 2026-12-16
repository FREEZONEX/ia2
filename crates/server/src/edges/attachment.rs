//! Register the intent under the project's edit lock, then release it
//! before starting SSH. Only the current intent can publish a live port.
//! Removal cancels the handshake or drops the established child.

use super::{
    ssh::{first_line, forward_options, ssh_with_options},
    AttachInfo,
};
use parking_lot::Mutex;
use project::Edge;
use std::{collections::HashMap, io, process::Stdio, sync::Arc};
use tokio::{io::AsyncReadExt, net::TcpListener, process::Child};
use tokio_util::sync::CancellationToken;

/// One live `ssh -N -L` child plus the local port it's listening on.
struct ActiveAttachment {
    info: AttachInfo,
    /// Keeping the `Child` alive is the whole point — `kill_on_drop(true)`
    /// is what tears down the tunnel when the entry is removed/replaced.
    child: Child,
    /// Background drainer for `ssh`'s stderr pipe so long-lived tunnels never
    /// stall when ssh logs warnings or keep-alive messages.
    stderr_drain: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for ActiveAttachment {
    fn drop(&mut self) {
        if let Some(h) = self.stderr_drain.take() {
            h.abort();
        }
    }
}

type Key = (String, String);

struct Intent {
    edge: Edge,
    cancel: CancellationToken,
}

struct Slot {
    intent: Arc<Intent>,
    active: Option<ActiveAttachment>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.intent.cancel.cancel();
    }
}

#[derive(Default)]
pub struct AttachmentRegistry(Mutex<HashMap<Key, Slot>>);

impl AttachmentRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn begin(self: &Arc<Self>, project: &str, edge: Edge) -> PendingAttachment {
        let key = (project.to_owned(), edge.name.clone());
        let intent = Arc::new(Intent {
            edge,
            cancel: CancellationToken::new(),
        });
        self.0.lock().insert(
            key.clone(),
            Slot {
                intent: intent.clone(),
                active: None,
            },
        );
        PendingAttachment {
            registry: self.clone(),
            key,
            intent,
        }
    }

    pub fn current(&self, project: &str, name: &str) -> Option<AttachInfo> {
        let mut slots = self.0.lock();
        let key = (project.to_owned(), name.to_owned());
        let active = slots.get_mut(&key)?.active.as_mut()?;
        if matches!(active.child.try_wait(), Ok(None)) {
            Some(active.info.clone())
        } else {
            slots.remove(&key);
            None
        }
    }

    /// A stale browser can tear down its own connection, never the
    /// replacement. An unconditional detach also cancels pending work.
    pub fn detach(&self, project: &str, name: &str, expected: Option<&str>) -> bool {
        let mut slots = self.0.lock();
        let key = (project.to_owned(), name.to_owned());
        if let Some(id) = expected {
            if let Some(slot) = slots.get(&key) {
                if slot
                    .active
                    .as_ref()
                    .is_none_or(|a| a.info.attachment_id != id)
                {
                    return false;
                }
            }
        }
        slots.remove(&key);
        true
    }

    /// Non-transport changes such as notes leave a live tunnel alone.
    pub fn invalidate_changed(&self, project: &str, edge: &Edge) -> bool {
        let mut slots = self.0.lock();
        let key = (project.to_owned(), edge.name.clone());
        if let Some(slot) = slots.get(&key) {
            let old = &slot.intent.edge;
            if old.host != edge.host
                || old.ssh_user != edge.ssh_user
                || old.ssh_port != edge.ssh_port
                || old.runtime_port != edge.runtime_port
            {
                slots.remove(&key);
                return true;
            }
        }
        false
    }

    pub fn detach_all_for_project(&self, project: &str) {
        self.0.lock().retain(|(p, _), _| p != project);
    }

    pub fn detach_all(&self) {
        self.0.lock().clear();
    }
}

pub struct PendingAttachment {
    registry: Arc<AttachmentRegistry>,
    key: Key,
    intent: Arc<Intent>,
}

impl PendingAttachment {
    /// The callback only publishes to the broadcast channel. Sending it
    /// under the map lock orders the event before any subsequent detach.
    pub async fn connect(self, publish: impl FnOnce(&str, u16)) -> io::Result<AttachInfo> {
        let cancelled = || io::Error::new(io::ErrorKind::Interrupted, "edge attachment cancelled");
        let active = tokio::select! {
            biased;
            _ = self.intent.cancel.cancelled() => return Err(cancelled()),
            result = open(&self.intent.edge) => result?,
        };
        let mut slots = self.registry.0.lock();
        let slot = slots
            .get_mut(&self.key)
            .filter(|slot| Arc::ptr_eq(&slot.intent, &self.intent))
            .ok_or_else(cancelled)?;
        let info = active.info.clone();
        slot.active = Some(active);
        publish(&self.key.0, info.local_port);
        Ok(info)
    }
}

impl Drop for PendingAttachment {
    fn drop(&mut self) {
        // An error or a disconnected caller can abandon a handshake.
        // Never cancel its replacement, even for exactly the same target.
        let mut slots = self.registry.0.lock();
        if slots
            .get(&self.key)
            .is_some_and(|slot| slot.active.is_none() && Arc::ptr_eq(&slot.intent, &self.intent))
        {
            slots.remove(&self.key);
        }
    }
}

async fn open(edge: &Edge) -> io::Result<ActiveAttachment> {
    // Pick an ephemeral local port by binding briefly then releasing it
    // back to the OS — ssh will grab it a moment later. The race window
    // stays (nothing reserves the port in between), but `forward_options`
    // makes losing it an error instead of a misroute.
    let probe = TcpListener::bind("127.0.0.1:0").await?;
    let local_port = probe.local_addr()?.port();
    drop(probe);

    // The process we own must also own the listener. Do not hand a
    // forwarding request to a persistent master or run in the background.
    let session = [
        "-N",
        "-T",
        "-o",
        "ControlPath=none",
        "-o",
        "ControlMaster=no",
        "-o",
        "ForkAfterAuthentication=no",
    ];
    let forward = forward_options(local_port, edge.runtime_port);
    let options = session
        .into_iter()
        .chain(forward.iter().map(String::as_str));
    let mut child = ssh_with_options(edge, options)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;

    // Briefly wait until the local port is actually accepting connections
    // — otherwise the UI's first /events probe races the tunnel and 502s.
    let mut ready = false;
    for _ in 0..30 {
        if tokio::net::TcpStream::connect(format!("127.0.0.1:{local_port}"))
            .await
            .is_ok()
        {
            ready = child.try_wait()?.is_none();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        // Bail early if ssh already died (bad host, auth failure, etc.).
        if child.try_wait()?.is_some() {
            break;
        }
    }
    if !ready {
        // Kill the hung ssh process FIRST so reading stderr cannot block
        // forever waiting for EOF on a stalled handshake.
        let _ = child.kill().await;
        let _ = child.wait().await;
        let mut err_buf = Vec::new();
        if let Some(stderr) = child.stderr.take() {
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                stderr.take(4096).read_to_end(&mut err_buf),
            )
            .await;
        }
        return Err(io::Error::other(format!(
            "ssh port-forward to {host} never came up: {err}",
            host = edge.host,
            err = first_line(&String::from_utf8_lossy(&err_buf))
        )));
    }

    // Drain ssh stderr continuously while attached so long-running tunnels
    // never block on a full stderr pipe buffer.
    let stderr_drain = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            let mut discard = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut discard).await {
                if n == 0 {
                    break;
                }
            }
        })
    });

    Ok(ActiveAttachment {
        info: AttachInfo {
            local_port,
            attachment_id: uuid::Uuid::new_v4().to_string(),
        },
        child,
        stderr_drain,
    })
}
