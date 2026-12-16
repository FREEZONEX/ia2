use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ia2_engine::ProgramHandle;
use iomap_modbus::DemoSlave;
use tokio::sync::broadcast;

use crate::edges::AttachmentRegistry;
use crate::events::{AgentActivity, AppEvent, MutationDetail, MutationEvent};

mod projects;
pub use projects::ProjectRegistry;

/// Tracks agent activity — the source of truth for the IDE's
/// "agent in control" takeover overlay. Two distinct shapes:
///
///   1. **Session** (`AgentSession`) — an *explicit* enter / leave
///      pair around a coherent stretch of work. The agent decides
///      when control starts (e.g. "rebuilding tank controller") and
///      when it ends. While the session is open the overlay stays
///      ON; individual heartbeats only matter for crash detection.
///      This is the recommended path for any multi-step agent
///      workflow.
///
///   2. **Transient heartbeats** — a single `cs` command that posts
///      to `/api/agent/heartbeat` without holding a session. The
///      overlay flashes on, then ages out after `TRANSIENT_TTL`.
///      Kept for back-compat with simple one-off CLI calls (and as
///      the underlying mechanism for session crash recovery).
///
/// The `active` field is the union — true if a session is open OR a
/// recent transient heartbeat hasn't aged out. The watchdog task in
/// `main.rs` is responsible for clearing both and re-emitting
/// AgentActivity SSE on the trailing edge.
#[derive(Debug, Default)]
pub struct AgentActivityState {
    /// `None` until at least one heartbeat is received. Holds the
    /// latest heartbeat time after that.
    pub last_heartbeat: Option<Instant>,
    /// What the agent identified itself as ("pou create", "runtime
    /// force", etc.). Surfaced in the IDE banner when no session is
    /// active.
    pub command: Option<String>,
    /// Stable per-CLI-run identifier sent on individual heartbeats —
    /// distinct from the session id below. Lets us tell "one agent
    /// running fast" apart from "many agents".
    pub session_hint: Option<String>,
    /// When `maybe_attribute_external` last flashed an external-writer
    /// label. Kept separate from `last_heartbeat` because a session's
    /// 1 s keep-alive pings refresh `last_heartbeat` forever — the
    /// watchdog needs this independent clock to age an external flash
    /// back out to the session's own banner.
    pub external_flash_at: Option<Instant>,
    /// Long-running session, if the agent opened one with
    /// `/api/agent/session/start`. None when no session is active.
    pub session: Option<AgentSession>,
    /// Public flag — true when EITHER `session` is Some OR a
    /// transient heartbeat is still inside its TTL. Mirrored as a
    /// field (not recomputed each read) so the watchdog can emit
    /// edge-transition SSE events without comparing against the
    /// previous tick.
    pub active: bool,
}

/// One open agent takeover session. Lifetime: `POST /api/agent/session/start`
/// → server creates this; `POST /api/agent/session/end { id }` (or the
/// watchdog detecting no-heartbeat-for-too-long) → drops it.
#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
#[ts(export)]
pub struct AgentSession {
    /// Client-generated unique id. Used by `end` to confirm the
    /// caller owns the session it's ending (so a stale `cs agent
    /// leave` from an old terminal can't kick a fresh agent).
    pub id: String,
    /// Human-readable label for the IDE banner ("rebuilding tank
    /// controller", "running tests", "agent: investigating leak").
    pub label: String,
    /// Microseconds since UNIX epoch — for "started 12 s ago" UI
    /// rendering. We don't use `Instant` because that's not
    /// serializable.
    pub started_us: u64,
    /// Last heartbeat we got for THIS session. Drives crash
    /// recovery: if the agent process dies, we age the session out
    /// instead of leaving the overlay stuck on forever. Skipped on
    /// the wire — the watchdog cares but the frontend doesn't.
    #[serde(skip)]
    #[ts(skip)]
    pub last_heartbeat: Instant,
}

pub type SnapshotFrame = ia2_http::telemetry::Frame;

/// One shared window per IDE run, newest first. Readers hold at most
/// the selected frame after releasing the watch guard.
#[derive(Default)]
pub struct SnapshotWindow([Option<SnapshotFrame>; 8]);

impl SnapshotWindow {
    pub(crate) fn as_ref(&self) -> Option<&SnapshotFrame> {
        self.0[0].as_ref()
    }

    pub(crate) fn after(&self, sequence: u64, next: bool) -> Option<&SnapshotFrame> {
        let later = |frame: &&SnapshotFrame| frame.sequence.is_some_and(|s| s > sequence);
        if next {
            self.0.iter().rev().flatten().find(later)
        } else {
            self.as_ref().filter(later)
        }
    }

    pub(crate) fn publish(
        tx: &tokio::sync::watch::Sender<Self>,
        frame: SnapshotFrame,
        capacity: usize,
    ) {
        // Fixed for a run. Use at most an eighth of its broadcast depth
        // for replay. Large layouts keep just the latest frame.
        let mut incoming = Some(frame);
        tx.send_modify(|window| {
            let depth = (capacity / 8).clamp(1, window.0.len());
            for slot in &mut window.0[..depth] {
                std::mem::swap(slot, &mut incoming);
            }
        });
        // Release any evicted variable rows and wire buffers outside the lock.
    }
}

#[derive(Clone)]
pub struct AppState {
    pub checks: Arc<ia2_engine::CheckCache>,
    pub schedules: Arc<ia2_engine::ScheduleCache>,
    pub start_time: Instant,
    /// All currently-open projects, plus which one is the implicit
    /// target for requests that don't supply `X-IA2-Project`.
    pub projects: Arc<Mutex<ProjectRegistry>>,
    /// The single PROGRAM the server is currently running. Global —
    /// the hardware (Modbus, EtherCAT) can only be controlled by one
    /// PROGRAM at a time. When set, also records which project the
    /// running program belongs to so the IDE can show
    /// "running: foo's main" across windows.
    pub program: Arc<Mutex<Option<RunningProgram>>>,
    /// Runs that have left `program` (stopped, replaced, project closed or
    /// faulted) whose scan thread may still be driving outputs safe and
    /// tearing devices down. `POST /api/run` starts nothing until this is
    /// empty, so a new run never connects to, or writes to, a device that
    /// the previous run is still shutting down. Entries leave on their own
    /// once the scan thread has finished.
    pub draining: Arc<Mutex<Vec<ProgramHandle>>>,
    retired: Arc<tokio::sync::Notify>,
    /// Serialize create/open/close and the handover phase of `POST /api/run`.
    /// Compiles and Stop do not wait on filesystem work under this gate.
    pub run_gate: Arc<tokio::sync::Mutex<()>>,
    /// Stop cancels starts still compiling or draining, even with an empty slot.
    /// Incremented under the program lock. Never wait on run_gate to stop.
    pub stop_generation: Arc<std::sync::atomic::AtomicU64>,
    /// Unlike an operator Stop, process shutdown rejects all future starts.
    pub closing: tokio_util::sync::CancellationToken,
    pub engineering: Arc<ia2_engine::monitor::engineering::EngineeringService>,
    /// How long `POST /api/run` waits for retired runs to finish tearing
    /// down before it refuses to start. A field so a test can shorten it.
    pub run_handover_timeout: Duration,
    pub event_tx: broadcast::Sender<AppEvent>,
    /// Dedicated broadcast channel for high-rate VarSnapshot frames so a slow
    /// SSE subscriber lagging on 10 Hz snapshots never drops low-frequency
    /// structural events (`Mutation`, `Started`, `Stopped`, `Error`, `AgentActivity`).
    pub snapshot_event_tx: broadcast::Sender<(u64, SnapshotFrame)>,
    pub demo_slave: DemoSlave,
    /// Published only after binding. A failed listener must not
    /// advertise another process's address as our demo.
    demo_listener: Arc<OnceLock<(std::net::SocketAddr, tokio::task::JoinHandle<()>)>>,
    /// Currently-open `ssh -N -L` tunnels to edge boxes, keyed by
    /// `(project_name, edge_name)` so two projects with the same edge
    /// name don't fight over the tunnel. Lifecycle is owned by the
    /// server process — dropping an entry kills the child via
    /// `kill_on_drop`.
    pub attachments: Arc<AttachmentRegistry>,
    /// Recent measured snapshots for reads and guarded waits. Updated by the
    /// SSE forwarder task; persists across stop so the Monitor pane (and
    /// debug agents) can read the last-known state after the program
    /// ends. Cleared on close-project.
    pub last_snapshot: tokio::sync::watch::Sender<SnapshotWindow>,
    /// Held for reading during a project-scoped telemetry request or
    /// snapshot update. Switch under a write guard, including all caches.
    /// Never acquire the program slot while holding this guard.
    pub telemetry_owner: Arc<parking_lot::RwLock<Option<RunOwner>>>,
    pub operation_controls: SharedOperations,
    pub retain_controls:
        Arc<Mutex<std::collections::HashMap<String, Arc<ia2_engine::retain::RetainControl>>>>,
    /// Heartbeat tracking for the "agent is in control" IDE overlay.
    /// Updated by `POST /api/agent/heartbeat`; aged out by the
    /// background watchdog task in main.rs.
    pub agent: Arc<Mutex<AgentActivityState>>,
    /// Root of the importable FB-library registry (`--library-dir` /
    /// `IA2_LIBRARY_DIR`, defaulting to `./library` when that exists).
    /// `None` = no registry on this install; /api/library lists empty.
    pub library_dir: Option<std::path::PathBuf>,
    /// The `--static-dir` this server serves the IDE from, if any.
    /// Deploy bundles it to the edge so `ia2-runtime --static-dir`
    /// can serve the standalone HMI panel there; `None` (dev servers
    /// behind vite) deploys without the panel assets.
    pub web_dist: Option<std::path::PathBuf>,
    /// In-memory historian fed by the run forwarder (1 Hz sampling,
    /// ~2 h window). IDE-side runs are ephemeral, so no persistence —
    /// the edge runtime is the one that persists history to disk.
    /// Survives stop and same-project restarts. Cleared on owner change or close.
    pub historian: Arc<ia2_engine::monitor::Historian>,
    /// Alarm engine rebuilt from `alarms.toml` on every /api/run;
    /// evaluated by the run forwarder on each snapshot. Survives stop
    /// so "what fired" outlives the run; cleared on close-project.
    pub alarms: Arc<Mutex<ia2_engine::monitor::AlarmEngine>>,
    /// Monotonic generation stamped on every launched run and bumped whenever
    /// runtime caches are wiped (e.g. on close-project), so a trailing snapshot
    /// from an old forwarder task cannot repopulate cleared caches.
    pub run_epoch: Arc<std::sync::atomic::AtomicU64>,
}

/// How long `POST /api/run` waits for the previous run to finish its failsafe
/// pass and device teardown. Teardown is normally tens of milliseconds; the
/// worst legitimate case is several devices whose adapters each take a couple
/// of seconds to stop, plus the bridge's 2 s wait for its reconnect worker.
/// Under the `cs` client's 30 s request timeout, which also covers compiling.
pub const RUN_HANDOVER_TIMEOUT: Duration = Duration::from_secs(10);

/// Identifies the live or last stopped run behind the observation caches.
pub struct RunOwner {
    pub project: String,
    pub id: String,
    pub last_error: Option<String>,
    pub fault_trace: Option<Arc<ia2_engine::FaultTrace>>,
    pub teardown: Option<RunTeardown>,
}

impl RunOwner {
    pub fn new(project: String, run: &ProgramHandle) -> Self {
        Self {
            project,
            id: run.run_id().to_owned(),
            last_error: None,
            fault_trace: None,
            teardown: None,
        }
    }
}

/// Only exposed after the live slot has been released. The final receipt
/// stays with this run until its project closes or a new run takes over.
#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
#[ts(export)]
pub struct RunTeardown {
    pub project: String,
    pub pending: bool,
    pub watchdog_tripped: bool,
    pub latch_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub timer: Option<ia2_engine::TimerStatus>,
    pub failsafe_status: Option<ia2_engine::FailsafeStatus>,
    pub error: Option<String>,
}

/// Pairs the active `ProgramHandle` with the name of the project it
/// belongs to. Stored together so `/api/runtime/status` can answer
/// "what's running, and whose project does it belong to?" without an
/// extra cross-reference table.
pub struct RunningProgram {
    pub project_name: String,
    pub handle: ProgramHandle,
    pub info: RunningInfo,
    pub layout: project::RuntimeLayout,
}

/// Same shape the frontend uses, on the server side, so /api/runtime/status
/// can report it back across the wire (via `RuntimeStatus.running_info`).
#[derive(Debug, Clone, serde::Serialize, ts_rs::TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunningInfo {
    /// `compile_isolated` path: one PROGRAM from one
    /// .st file.
    Isolated { program: String, file_path: String },
    /// `compile_project_units` path: the tasks.toml schedule, or a
    /// synthetic single-PROGRAM schedule for `program`-only runs.
    /// Programs are the PROGRAM names, not the instance names — that's
    /// what makes sense to a human at a glance.
    Scheduled { programs: Vec<String> },
}

type SharedOperations =
    Arc<Mutex<std::collections::HashMap<String, Arc<ia2_engine::monitor::operations::Operations>>>>;

impl AppState {
    pub async fn start_demo(&self, configured: &str) -> anyhow::Result<()> {
        let addr = configured.parse::<std::net::SocketAddr>()?;
        let listener = tokio::net::TcpListener::bind(addr).await?;
        let local = listener.local_addr()?;
        let slave = self.demo_slave.clone();
        self.demo_listener.get_or_init(|| {
            let task = tokio::spawn(async move {
                if let Err(e) = iomap_modbus::serve_demo_slave(listener, slave).await {
                    tracing::error!(%e, addr = %local, "demo modbus slave exited");
                }
            });
            (local, task)
        });
        Ok(())
    }

    pub fn demo_modbus_addr(&self) -> String {
        self.demo_listener
            .get()
            .filter(|(_, task)| !task.is_finished())
            .map(|(addr, _)| addr.to_string())
            .unwrap_or_default()
    }

    pub fn new(
        library_dir: Option<std::path::PathBuf>,
        web_dist: Option<std::path::PathBuf>,
    ) -> Self {
        let (event_tx, _) = broadcast::channel(256);
        // Telemetry is latest-only. Slow readers skip superseded frames.
        let (snapshot_event_tx, _) = broadcast::channel(1);
        Self {
            checks: Arc::default(),
            schedules: Arc::default(),
            start_time: Instant::now(),
            projects: Arc::new(Mutex::new(ProjectRegistry::default())),
            program: Arc::new(Mutex::new(None)),
            draining: Arc::new(Mutex::new(Vec::new())),
            retired: Arc::default(),
            run_gate: Arc::new(tokio::sync::Mutex::new(())),
            engineering: Arc::default(),
            run_handover_timeout: RUN_HANDOVER_TIMEOUT,
            event_tx,
            snapshot_event_tx,
            demo_slave: DemoSlave::new(),
            demo_listener: Arc::default(),
            attachments: AttachmentRegistry::new(),
            last_snapshot: tokio::sync::watch::Sender::new(SnapshotWindow::default()),
            telemetry_owner: Arc::default(),
            operation_controls: Arc::default(),
            retain_controls: Arc::new(Mutex::new(std::collections::HashMap::new())),
            agent: Arc::new(Mutex::new(AgentActivityState::default())),
            library_dir,
            web_dist,
            historian: Arc::new(ia2_engine::monitor::Historian::in_memory()),
            alarms: Arc::new(Mutex::new(ia2_engine::monitor::AlarmEngine::default())),
            stop_generation: Arc::default(),
            closing: Default::default(),
            run_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    /// Take a run out of service without losing track of its teardown.
    ///
    /// Invalidate the publication epoch before releasing the slot. A
    /// replacement cannot be admitted until this run has joined the drain.
    pub fn stop_current(&self, slot: &mut Option<RunningProgram>) -> bool {
        let Some(run) = slot.take() else { return false };
        self.run_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        run.handle.stop();
        // Signal the scan first. Then finish any in-flight monitor
        // publication before telling guarded readers the run has ended.
        let mut owner = self.telemetry_owner.write();
        self.last_snapshot.send_modify(|_| {});
        self.retire(run.handle, owner.as_mut());
        true
    }

    pub fn begin_shutdown(&self) -> Vec<ProgramHandle> {
        let mut slot = self.program.lock();
        self.closing.cancel();
        let mut pending = self.draining.lock().clone();
        if let Some(run) = slot.as_ref() {
            pending.push(run.handle.clone());
        }
        self.stop_current(&mut slot);
        pending
    }

    /// Called with both the slot and telemetry write guard held. Mark
    /// retirement once, before a start can observe an empty live slot.
    pub fn retire(&self, handle: ProgramHandle, owner: Option<&mut RunOwner>) {
        if let Some(owner) = owner.filter(|owner| owner.id == handle.run_id()) {
            if owner.teardown.is_some() {
                return;
            }
            owner.teardown = Some(RunTeardown {
                project: owner.project.clone(),
                pending: true,
                watchdog_tripped: handle.watchdog_tripped(),
                latch_reason: handle.latch_reason(),
                timer: handle.timer_status(),
                failsafe_status: None,
                error: None,
            });
        }
        self.draining.lock().push(handle.clone());
        let draining = self.draining.clone();
        let retired = self.retired.clone();
        let owner = self.telemetry_owner.clone();
        let events = self.event_tx.clone();
        tokio::spawn(async move {
            // Neither the scan nor a late reconnect may write again.
            handle.wait_for_teardown().await;
            if let Some(current) = owner
                .write()
                .as_mut()
                .filter(|run| run.id == handle.run_id())
            {
                let failure = handle.teardown_error();
                current.fault_trace = handle.fault_trace();
                current.teardown = Some(RunTeardown {
                    project: current.project.clone(),
                    pending: false,
                    watchdog_tripped: handle.watchdog_tripped(),
                    latch_reason: handle.latch_reason(),
                    timer: handle.timer_status(),
                    failsafe_status: handle.failsafe_status(),
                    error: failure.clone(),
                });
                // The forwarder can already have reported the scan fault.
                // Include a later cleanup failure once, even after Stop.
                let message = match (handle.fault(), failure) {
                    (Some(prior), Some(reason)) => Some(format!("{prior}. {reason}")),
                    (None, Some(reason)) => Some(reason),
                    (prior, None) => prior,
                };
                if let Some(new) = message.filter(|msg| Some(msg) != current.last_error.as_ref()) {
                    current.last_error = Some(new.clone());
                    let _ = events.send(AppEvent::Error(new));
                }
            }
            draining.lock().retain(|h| !h.same_run(&handle));
            retired.notify_waiters();
        });
    }

    /// Wait until no retired run is still tearing down. `Err(n)`: `n` still
    /// were when `timeout` passed.
    pub async fn wait_until_drained(&self, timeout: Duration) -> Result<(), usize> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            // Subscribe before checking so retirement cannot race the wait.
            let changed = self.retired.notified();
            let busy = self.draining.lock().len();
            if busy == 0 {
                return Ok(());
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return match self.draining.lock().len() {
                    0 => Ok(()),
                    remaining => Err(remaining),
                };
            }
        }
    }

    /// Stamp a heartbeat from an agent client. If `session_id`
    /// matches the currently-open session, refresh its watchdog
    /// timer (and ignore the command label — the session label wins).
    /// Otherwise, fall into the legacy "transient" path: refresh the
    /// per-heartbeat command + age out after TRANSIENT_TTL.
    ///
    /// The heartbeat protocol is the `cs` CLI's announcement channel
    /// (`cs`'s announce.rs is its only writer), so the stored banner
    /// label carries the `cs ` prefix HERE — the web renders labels
    /// verbatim and never invents the prefix itself (ADR-0002:
    /// truthfulness on every surface; externally-attributed writers get
    /// their labels from `maybe_attribute_external` instead).
    ///
    /// The leading-edge AgentActivity event fires when overall
    /// activity transitions from inactive → active; the trailing
    /// edge is the watchdog's job.
    pub fn record_agent_heartbeat(&self, command: Option<String>, session_id: Option<String>) {
        let command = command.map(|c| format!("cs {c}"));
        let edge = {
            let mut s = self.agent.lock();
            let was_active = s.active;
            let now = Instant::now();
            // If a session is open and the heartbeat's session_id
            // matches, refresh the session's own watchdog. We still
            // bump `last_heartbeat` so a "session is active" view
            // and a "wire still healthy" view stay in sync.
            if let (Some(sess), Some(id)) = (s.session.as_mut(), session_id.as_deref()) {
                if sess.id == id {
                    sess.last_heartbeat = now;
                }
            }
            s.last_heartbeat = Some(now);
            // A command-less heartbeat is a pure keep-alive (session
            // watchdog food); it must not blank the "what is the agent
            // doing" label the last real command set.
            if command.is_some() {
                s.command = command.clone();
            }
            s.session_hint = session_id.clone();
            s.active = true;
            !was_active
        };
        if edge {
            // Snapshot the session label so the wire event carries
            // it (the frontend renders the label as the banner text).
            let label = self
                .agent
                .lock()
                .session
                .as_ref()
                .map(|sess| sess.label.clone());
            let _ = self.event_tx.send(AppEvent::AgentActivity(AgentActivity {
                active: true,
                command,
                session: session_id,
                session_label: label,
                since_ms: 0,
            }));
        }
    }

    /// Auto-attribution for mutating requests (ADR-0002: any non-`cs`
    /// operator must surface through the attribution mechanism, or a
    /// surface does not ship). `action` is the bare operation label
    /// ("write x", "pause", "write on edge pi") — the origin decoration
    /// is appended HERE, in the one place that knows the rules:
    ///
    /// - `gui` → suppressed. The IDE user drives the banner UI itself;
    ///   their own clicks never take the banner.
    /// - `cs` → refreshes the open agent session's liveness (a long
    ///   `cs sim run` inside `cs agent run` must not age out mid-
    ///   scenario) and is suppressed exactly while that session is
    ///   open. Outside a session the banner says so truthfully:
    ///   `<action> — cs (no session)`.
    /// - any other non-empty label → banner ALWAYS, even during an
    ///   active session: `<action> — <origin> (self-declared)`. The
    ///   declared label is rendered verbatim (sanitized), never
    ///   discarded — mislabelling a self-attributed writer as
    ///   "unattributed" would be a lie on the operator surface.
    /// - no usable label → banner ALWAYS: `<action> (unattributed)`.
    ///
    /// Origins are self-declared strings, NOT authentication; they are
    /// sanitized (charset + length) before display.
    pub fn maybe_attribute_external(&self, origin: Option<&str>, action: String) {
        match origin.and_then(sanitize_origin).as_deref() {
            Some("gui") => {}
            Some("cs") => {
                let session_refreshed = {
                    let mut s = self.agent.lock();
                    match s.session.as_mut() {
                        Some(sess) => {
                            let now = Instant::now();
                            sess.last_heartbeat = now;
                            s.last_heartbeat = Some(now);
                            true
                        }
                        None => false,
                    }
                };
                if !session_refreshed {
                    self.flash_external(format!("{action} — cs (no session)"));
                }
            }
            Some(origin) => self.flash_external(format!("{action} — {origin} (self-declared)")),
            None => self.flash_external(format!("{action} (unattributed)")),
        }
    }

    /// Flash the takeover banner with an external-writer label. Unlike
    /// a heartbeat, this ALWAYS emits an AgentActivity event — an
    /// external writer must be visible even while a session (or an
    /// earlier flash) already holds `active` true, otherwise a
    /// concurrent writer is silently misattributed to whatever the
    /// banner happened to show. The watchdog ages the flash back out:
    /// to banner-off when no session is open, or back to the session's
    /// own label when one is.
    fn flash_external(&self, label: String) {
        let event = {
            let mut s = self.agent.lock();
            let now = Instant::now();
            s.last_heartbeat = Some(now);
            s.external_flash_at = Some(now);
            s.command = Some(label.clone());
            s.active = true;
            AgentActivity {
                active: true,
                command: Some(label),
                session: s
                    .session
                    .as_ref()
                    .map(|sess| sess.id.clone())
                    .or_else(|| s.session_hint.clone()),
                session_label: s.session.as_ref().map(|sess| sess.label.clone()),
                since_ms: 0,
            }
        };
        let _ = self.event_tx.send(AppEvent::AgentActivity(event));
    }

    /// Open an explicit agent takeover session. The IDE overlay
    /// stays on until `end_agent_session(id)` is called (or the
    /// watchdog ages it out after SESSION_TTL of no heartbeats).
    ///
    /// Returns the session that was actually opened. If another
    /// session is already running, the policy here is **replace** —
    /// a new agent kicks the previous, broadcasting a fresh
    /// AgentActivity event with the new label. That matches the
    /// real-world usage (one human, one agent at a time on a given
    /// server); strict mutex semantics with 409 errors would be
    /// surprising when, say, a previous `cs agent run` left a
    /// session stranded.
    pub fn start_agent_session(&self, id: String, label: String) -> AgentSession {
        let session = AgentSession {
            id: id.clone(),
            label: label.clone(),
            started_us: now_unix_us(),
            last_heartbeat: Instant::now(),
        };
        {
            let mut s = self.agent.lock();
            s.session = Some(session.clone());
            s.last_heartbeat = Some(Instant::now());
            s.active = true;
        }
        // Always emit on session start — even if `active` was already
        // true (a transient heartbeat was in flight), the label now
        // changes, so subscribers need to repaint.
        let _ = self.event_tx.send(AppEvent::AgentActivity(AgentActivity {
            active: true,
            command: None,
            session: Some(id),
            session_label: Some(label),
            since_ms: 0,
        }));
        session
    }

    /// Close the agent takeover session. If `id` is `Some(...)` we
    /// only close when it matches the active session's id —
    /// idempotent + race-safe (a stale `cs agent leave` from an old
    /// terminal won't kick a fresh agent). If `None`, force-close
    /// whatever session is open — this is the "kick" path used by
    /// the IDE's "Take over" button.
    ///
    /// Returns `true` if a session was actually ended.
    pub fn end_agent_session(&self, id: Option<&str>) -> bool {
        let closed = {
            let mut s = self.agent.lock();
            match s.session.as_ref() {
                Some(sess) if id.is_none_or(|i| i == sess.id) => {
                    s.session = None;
                    // Wipe the heartbeat baseline too so the
                    // overlay actually disappears — without this,
                    // a still-fresh `last_heartbeat` would keep
                    // `active` true via the transient path until
                    // its TTL elapsed.
                    s.last_heartbeat = None;
                    s.command = None;
                    s.session_hint = None;
                    s.external_flash_at = None;
                    s.active = false;
                    true
                }
                _ => false,
            }
        };
        if closed {
            let _ = self.event_tx.send(AppEvent::AgentActivity(AgentActivity {
                active: false,
                command: None,
                session: None,
                session_label: None,
                since_ms: 0,
            }));
        }
        closed
    }

    /// The current agent-activity state as one `AgentActivity`, for
    /// replaying to a client the instant it connects to `/api/events`.
    ///
    /// The SSE stream is delta-only, and agent activity is the one piece
    /// of live state with **no REST read endpoint** — so without this, a
    /// reconnecting / late-joining UI (a reloaded window, a second
    /// window, the desktop webview after a sleep) would not learn about
    /// an already-open takeover session until the next change, leaving
    /// the overlay wrong. Mirrors the event the change-path emits.
    pub fn current_agent_activity(&self) -> AgentActivity {
        let s = self.agent.lock();
        let since_ms = s
            .last_heartbeat
            .map(|t| t.elapsed().as_millis() as u64)
            .unwrap_or(0);
        match s.session.as_ref() {
            // An open session wins — its label is what the banner
            // shows. One exception: a still-fresh external-writer
            // flash (`maybe_attribute_external`) rides along as
            // `command` so a late-joining window sees the concurrent
            // writer too, exactly like a live subscriber did.
            Some(sess) => AgentActivity {
                active: true,
                command: s
                    .external_flash_at
                    .is_some()
                    .then(|| s.command.clone())
                    .flatten(),
                session: Some(sess.id.clone()),
                session_label: Some(sess.label.clone()),
                since_ms,
            },
            // No session: reflect the transient-heartbeat state. `active`
            // may be false — which is exactly what a fresh UI needs so it
            // does NOT paint a stale overlay.
            None => AgentActivity {
                active: s.active,
                command: s.command.clone(),
                session: s.session_hint.clone(),
                session_label: None,
                since_ms,
            },
        }
    }

    /// Fire-and-forget mutation notification scoped to one project.
    /// Called from every CRUD handler after the on-disk write
    /// succeeds. The `project` argument is the project the mutation
    /// belongs to — frontend windows filter SSE events by their
    /// currently-displayed project so window A doesn't react to
    /// window B's POU save.
    ///
    /// `topic` is what the frontend's invalidationBus matches
    /// against; `detail` carries the type-tagged "what specifically
    /// changed" so the toast / auto-jump layer has context.
    ///
    /// We ignore send errors on purpose: if no SSE subscriber is
    /// listening, the broadcast channel returns `Err(NoSubscribers)`
    /// and we move on. Mutations are advisory — the next refetch
    /// will reconcile.
    pub fn emit_mutation(
        &self,
        project: impl Into<String>,
        topic: impl Into<String>,
        detail: MutationDetail,
    ) {
        let project = project.into();
        let topic = topic.into();
        let _ = self.event_tx.send(AppEvent::Mutation(MutationEvent {
            project,
            topic,
            detail,
        }));
    }
}

/// Sanitize a self-declared `X-IA2-Origin` label for display and for
/// forwarding: keep only `[A-Za-z0-9._-]`, cap at 64 chars; a label
/// that sanitizes to nothing counts as absent. The ONE sanitizer for
/// the attribution contract — the banner labels and the edge proxy's
/// forwarded header both go through here, so a mangled-but-non-empty
/// label is cleaned up rather than silently dropped (dropping it would
/// make the server's overlay and the edge's audit ring disagree about
/// the same write).
pub(crate) fn sanitize_origin(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(64)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Wall-clock microseconds since the UNIX epoch. Used for session
/// `started_us` so the frontend can render "started 12 s ago". We
/// don't use `Instant` because that's a monotonic-clock-only type
/// (no calendar time) and not serializable.
fn now_unix_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod attribution_tests {
    use super::*;

    fn state() -> AppState {
        AppState::new(None, None)
    }

    #[test]
    fn gui_origin_never_takes_the_banner() {
        let s = state();
        s.maybe_attribute_external(Some("gui"), "write x".into());
        assert!(!s.agent.lock().active);
    }

    #[test]
    fn absent_origin_flashes_as_unattributed() {
        let s = state();
        s.maybe_attribute_external(None, "write x".into());
        let g = s.agent.lock();
        assert!(g.active);
        assert_eq!(g.command.as_deref(), Some("write x (unattributed)"));
    }

    /// A writer that dutifully declares a label must be shown under
    /// that label (marked self-declared), never as "unattributed" —
    /// discarding the label it gave us would be a lie on the operator
    /// surface.
    #[test]
    fn declared_origin_is_rendered_verbatim_and_marked_self_declared() {
        let s = state();
        s.maybe_attribute_external(Some("openai-agent"), "write x".into());
        let g = s.agent.lock();
        assert!(g.active);
        assert_eq!(
            g.command.as_deref(),
            Some("write x — openai-agent (self-declared)")
        );
    }

    /// Origin labels are self-declared header strings: hostile or
    /// mangled values are sanitized (charset + 64-char cap), not
    /// trusted and not silently dropped.
    #[test]
    fn origin_labels_are_sanitized_not_dropped() {
        assert_eq!(sanitize_origin("my bridge"), Some("mybridge".into()));
        assert_eq!(sanitize_origin("a'b$(x)`c"), Some("abxc".into()));
        assert_eq!(sanitize_origin(&"x".repeat(70)), Some("x".repeat(64)));
        assert_eq!(sanitize_origin("!!!"), None);
        assert_eq!(sanitize_origin(""), None);

        let s = state();
        s.maybe_attribute_external(Some("my bridge"), "write x".into());
        assert_eq!(
            s.agent.lock().command.as_deref(),
            Some("write x — mybridge (self-declared)")
        );
        // Sanitizes to nothing → treated as absent, i.e. unattributed.
        let s2 = state();
        s2.maybe_attribute_external(Some("¡™£"), "write x".into());
        assert_eq!(
            s2.agent.lock().command.as_deref(),
            Some("write x (unattributed)")
        );
    }

    /// cs-origin mutating requests keep the open session alive (a long
    /// `cs sim run` under `cs agent run` must not age out mid-scenario)
    /// and are suppressed exactly while that session is open.
    #[test]
    fn cs_origin_refreshes_session_liveness_and_is_suppressed() {
        let s = state();
        s.start_agent_session("s1".into(), "rebuilding tank".into());
        let before = s.agent.lock().session.as_ref().unwrap().last_heartbeat;
        std::thread::sleep(std::time::Duration::from_millis(5));
        s.maybe_attribute_external(Some("cs"), "write x".into());
        let g = s.agent.lock();
        // Suppressed: the session label still owns the banner…
        assert!(g.command.is_none());
        assert_eq!(g.session.as_ref().unwrap().label, "rebuilding tank");
        // …and the session watchdog was fed.
        assert!(g.session.as_ref().unwrap().last_heartbeat > before);
    }

    /// Outside a session, cs writes are labelled truthfully instead of
    /// being suppressed by heartbeat timing (the old fresh-heartbeat
    /// rule falsely relabelled mid-scenario `cs sim run` writes as
    /// "(unattributed)" once the single pre-dispatch heartbeat aged out).
    #[test]
    fn cs_without_session_flashes_no_session_label() {
        let s = state();
        s.record_agent_heartbeat(Some("sim run fill.toml".into()), None);
        s.maybe_attribute_external(Some("cs"), "write inlet_cmd".into());
        assert_eq!(
            s.agent.lock().command.as_deref(),
            Some("write inlet_cmd — cs (no session)")
        );
    }

    /// A fresh heartbeat must NOT swallow a different concurrent
    /// writer — the second writer stays observable under its own label
    /// instead of being misattributed to the first one's banner.
    #[test]
    fn fresh_heartbeat_does_not_mask_a_foreign_writer() {
        let s = state();
        s.record_agent_heartbeat(Some("runtime write".into()), None);
        s.maybe_attribute_external(None, "write y".into());
        assert_eq!(
            s.agent.lock().command.as_deref(),
            Some("write y (unattributed)")
        );
    }

    /// Non-cs writers surface even while an agent session is active:
    /// the flash always emits an AgentActivity event carrying the
    /// writer's label alongside the (preserved) session label.
    #[test]
    fn foreign_writer_flashes_even_during_a_session() {
        let s = state();
        let mut rx = s.event_tx.subscribe();
        s.start_agent_session("s1".into(), "rebuilding tank".into());
        let _ = rx.try_recv(); // drain the session-start event
        s.maybe_attribute_external(Some("mqtt"), "write x".into());
        let ev = rx.try_recv().expect("flash must emit an event");
        match ev {
            AppEvent::AgentActivity(a) => {
                assert!(a.active);
                assert_eq!(a.command.as_deref(), Some("write x — mqtt (self-declared)"));
                assert_eq!(a.session_label.as_deref(), Some("rebuilding tank"));
            }
            other => panic!("expected AgentActivity, got {other:?}"),
        }
        // The session itself is untouched — the flash is a flash, not
        // a takeover of the session's narrative.
        assert!(s.agent.lock().session.is_some());
    }

    /// The heartbeat channel is `cs`'s announcement path — the server
    /// stamps the `cs ` prefix on the banner label so the web can
    /// render labels verbatim without hardcoding the CLI's name.
    #[test]
    fn heartbeat_labels_carry_the_cs_prefix_server_side() {
        let s = state();
        s.record_agent_heartbeat(Some("runtime write".into()), None);
        assert_eq!(s.agent.lock().command.as_deref(), Some("cs runtime write"));
        // A command-less keep-alive doesn't blank the label.
        s.record_agent_heartbeat(None, Some("sess-1".into()));
        assert_eq!(s.agent.lock().command.as_deref(), Some("cs runtime write"));
    }
}
