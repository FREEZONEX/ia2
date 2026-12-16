//! Headless edge runtime for IA2.
//!
//! Load and check the deployed schedule, start the scan and publish
//! monitoring services for the operator panel and the IDE.
//!
//! Bind is `127.0.0.1` by default — remote access must go through SSH
//! port-forward, not direct exposure. There's intentionally no auth on
//! this server; the security perimeter is "only reachable via ssh".

use anyhow::{anyhow, Context, Result};
use commands::AuditLog;
use ia2_engine::ProgramHandle;
use logs::LogCapture;
use parking_lot::Mutex;
use project::{ProjectStore, ProtocolConfig};
use std::{
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

mod api;
mod axis_capture;
mod cli;
mod commands;
mod logs;
mod northbound;
mod operation_routes;
mod panic_guard;
mod status;
mod supervisor;
mod tap;
#[cfg(test)]
mod tests;

type SnapshotFrame = ia2_http::telemetry::Frame;

/// Upper bound on graceful shutdown. The bridge drain (stop scan loop ->
/// failsafe -> join the EtherCAT cyclic thread) gets the full budget.
/// Saving a retained capture can only use time left over. The bound is
/// under systemd's `TimeoutStopSec=10s` so a clean exit wins the race against
/// SIGKILL; if a wedged bus blows this budget we log and exit anyway,
/// falling back to the drive's own watchdog.
const BRIDGE_DRAIN_TIMEOUT: Duration = Duration::from_secs(7);

/// Every request clones one Arc, irrespective of the device and task count.
type AppState = Arc<Services>;

struct Services {
    engineering: Arc<ia2_engine::monitor::engineering::EngineeringService>,
    engineering_dir: PathBuf,
    project_name: String,
    /// PROGRAM instances actually scheduled, derived from tasks.toml.
    /// Reported by /status so attached IDEs / operators can see what's
    /// running without reading the project off-disk.
    program_instances: Vec<String>,
    devices: Vec<String>,
    /// Wall-clock when the runtime started accepting requests.
    start_time: Instant,
    /// Sender side of the runtime's snapshot fan-out. SSE handlers
    /// subscribe; the bridge subscriber task publishes.
    snapshot_tx: broadcast::Sender<SnapshotFrame>,
    /// Most recent snapshot, kept so /status can return the latest scan
    /// count without subscribing.
    latest: Arc<Mutex<Option<SnapshotFrame>>>,
    /// Flips true when /stop or OS signal arrives; the main loop watches this and exits.
    shutdown: tokio::sync::watch::Sender<bool>,
    /// Captured tracing output (ring buffer + live broadcast) backing
    /// GET /logs and /logs/stream.
    logs: LogCapture,
    /// Handle to the running scan loop — used by /discover to read the
    /// per-device connect reports (connected/failed + EtherCAT topology).
    handle: ProgramHandle,
    /// Read-only view of the deployed project — backs the /api/hmi
    /// routes so operator panels can load screens off the edge box.
    store: Arc<ProjectStore>,
    /// Persisted historian (JSONL segments under the state dir) —
    /// backs GET /history.
    historian: Arc<ia2_engine::monitor::Historian>,
    /// Alarm engine over the deployed alarms.toml — backs GET /alarms,
    /// POST /alarms/{id}/ack, GET /alarms-journal.
    alarms: Arc<Mutex<ia2_engine::monitor::AlarmEngine>>,
    /// Bounded ring of every write attempt (HTTP + MQTT northbound)
    /// with its origin — backs GET /audit (ADR-0002 attribution).
    audit: AuditLog,
    /// The task feeding history, alarms and `latest` — reported on /health
    /// and /status so its failure is not silent.
    tap: Arc<tap::TapStatus>,
    /// The alarm-supervision policy this process is enforcing, and where its
    /// supervisor says alarm evaluation stands.
    supervision: Arc<supervisor::SupervisionStatus>,
}

fn main() -> Result<ExitCode> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building edge tokio runtime")?;
    let outcome = rt.block_on(async_main());
    // Bounded teardown so a wedged blocking I/O or driver worker cannot hold
    // the process past systemd's TimeoutStopSec after bridge drain finished.
    rt.shutdown_timeout(Duration::from_millis(500));
    outcome
}

async fn async_main() -> Result<ExitCode> {
    let args = cli::parse_args()?;
    let (log_capture, _drain) = logs::init_logging(args.retain_resolve.is_some())?;

    // Invalid browser-access configuration must fail before compilation,
    // binding, device connections, scan threads or northbound tasks. A `?`
    // after spawn_units would bypass the safety-critical shutdown below.
    let allowed_origins = ia2_http::configured_origins(
        &args.allow_origins,
        std::env::var(ia2_http::ALLOWED_ORIGINS_ENV).ok().as_deref(),
    );
    let browser_guard = panic_guard::browser_guard(args.bind, &allowed_origins)?;

    tracing::info!(
        project_dir = %args.project_dir.display(),
        bind = %args.bind,
        version = env!("CARGO_PKG_VERSION"),
        "ia2-runtime starting"
    );

    // ---- Load + compile the whole project ----
    // The same function the IDE server's deploy runs on the project before
    // uploading it, so whatever it refuses here was refused there first.
    let plan = ia2_engine::load_edge_project(&args.project_dir).map_err(|e| anyhow!(e))?;
    let project_name = plan.store().name().to_string();
    let static_dir = cli::panel_directory(&args, plan.store().root());
    for spec in plan.devices() {
        if let ProtocolConfig::Ethercat(cfg) = &spec.config {
            // iomap-ethercat treats nic="_sim" (or empty) as sim mode and
            // anything else as a real NIC name. We only warn for sim —
            // a real NIC means we'll attempt real fieldbus traffic, and
            // errors there will surface naturally as connect failures.
            if cfg.nic == "_sim" || cfg.nic.is_empty() {
                tracing::warn!(
                    device = %spec.name,
                    "ethercat device is in simulation mode (nic=\"_sim\") — no real fieldbus traffic"
                );
            } else {
                tracing::info!(
                    device = %spec.name,
                    nic = %cfg.nic,
                    "ethercat device configured for real bus"
                );
            }
        }
    }
    tracing::info!(
        devices = plan.devices().len(),
        mappings = plan.mappings().len(),
        tasks = plan.tasks().tasks.len(),
        programs = plan.tasks().programs.len(),
        retain_vars = plan.retained_words(),
        "compiled"
    );

    // A persistent edge requires explicit identity. A project declaring
    // neither identity nor retained cells leaves the state directory alone.
    let state_path = if plan.retained_words() == 0 && !plan.has_retain_identity() {
        None
    } else {
        let p = args.state_dir.join("retain.json");
        tracing::info!(state_path = %p.display(), "RETAIN state file");
        // The documented promise is that retained values survive a deploy,
        // which holds only while the state dir sits OUTSIDE the versioned
        // project tree. The `../state` default lands there for an absolute
        // `--project-dir`; a relative one makes `.parent().parent()` run out
        // of components and fall back to `<project>/state`, which the next
        // symlink swap orphans. Say so rather than let a totalizer vanish on
        // the deploy after next.
        if p.starts_with(&args.project_dir) {
            tracing::warn!(
                state_path = %p.display(),
                project_dir = %args.project_dir.display(),
                "RETAIN state lives INSIDE the project directory: a redeploy \
                 that replaces the project will orphan it. Pass an absolute \
                 --project-dir, or point --state-dir outside the versioned tree."
            );
        }
        Some(p)
    };

    if let Some(request_path) = &args.retain_resolve {
        let request =
            serde_json::from_slice(&project::read_regular(request_path, 16 * 1024 * 1024)?)?;
        let result = plan
            .resolve_stopped(state_path.as_deref(), &request)
            .map_err(|e| anyhow!(e))?;
        println!("{}", serde_json::to_string_pretty(&result)?);
        if !result.receipt.durable {
            return Err(anyhow!(
                "RETAIN replacement completed but durability is unconfirmed"
            ));
        }
        return Ok(ExitCode::SUCCESS);
    }

    // ---- Claim the API socket before anything touches a field device ----
    // `spawn_units` starts the thread that connects the devices and begins
    // driving outputs. If the bind fails after that (the port is held, the
    // address is not ours), `main` returns an error straight past the safety
    // shutdown below: no failsafe pass, and a fieldbus thread that may be
    // mid-bring-up is simply killed with the process. Binding first means a
    // runtime that cannot be reached never starts driving the plant — and a
    // second instance started over a live one (say, a system unit and a user
    // unit on the same port) fails here instead of contending for the bus.
    let listener = tokio::net::TcpListener::bind(args.bind)
        .await
        .with_context(|| format!("binding {}", args.bind))?;
    let local = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let shutdown = ia2_http::shutdown_signal().context("registering process signals")?;
    let signal_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        shutdown.await;
        let _ = signal_tx.send(true);
    });

    // Subprocess callers use the same opt-in announcement as the IDE server.
    // Report the owned socket before starting any device.
    if std::env::var("IA2_PRINT_LISTEN_ADDR").as_deref() == Ok("1") {
        use std::io::Write as _;
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "IA2_LISTEN_ADDR={local}")?;
        stdout.flush()?;
    }

    // Historian: persisted JSONL segments under the state dir so an
    // edge restart (or redeploy — state/ sits beside `current`) keeps
    // recent history for post-event investigation. Zero config.
    let historian = Arc::new(plan.edge_historian(args.state_dir.join("history"))?);

    let ia2_engine::PreparedProject {
        program: prepared,
        store,
        layout:
            project::RuntimeLayout {
                program_instances,
                devices: device_names,
            },
        alarms,
        supervision,
    } = plan.bind(state_path);
    historian.start_run(prepared.run_id());
    let alarms = Arc::new(Mutex::new(alarms));
    // Replay precedes device activity. Do not start a run if a supervisor
    // already requested shutdown while these inputs were being prepared.
    if *shutdown_rx.borrow() {
        return Ok(ExitCode::SUCCESS);
    }
    let ia2_engine::StartedProgram { handle, snapshots } =
        prepared.start().context("starting scan thread")?;

    handle.retain().supervise(alarms.clone());

    // The initial receiver feeds the historian, alarms and /status. Slow
    // SSE readers share a separate latest-only channel.
    let (snapshot_tx, _) = broadcast::channel::<SnapshotFrame>(1);
    let latest: Arc<Mutex<Option<SnapshotFrame>>> = Arc::new(Mutex::new(None));

    let tap = tap::TapStatus::new();
    let supervision = supervisor::Policy::from(&supervision);
    tracing::info!(policy = %supervision.describe(), "alarm supervision policy");
    let supervision = supervisor::SupervisionStatus::new(supervision);
    tokio::spawn(supervisor::supervise(
        tap.clone(),
        handle.clone(),
        alarms.clone(),
        supervision.clone(),
    ));
    tokio::spawn(tap::run(
        snapshots,
        tap::standard_stages(
            historian.clone(),
            alarms.clone(),
            latest.clone(),
            snapshot_tx.clone(),
        ),
        tap.clone(),
    ));

    let store = Arc::new(store);
    let state = Arc::new(Services {
        engineering: Arc::default(),
        engineering_dir: args.state_dir.join("engineering"),
        project_name,
        program_instances,
        devices: device_names,
        start_time: Instant::now(),
        snapshot_tx,
        latest,
        shutdown: shutdown_tx.clone(),
        logs: log_capture,
        handle: handle.clone(),
        store: store.clone(),
        historian,
        alarms,
        audit: AuditLog::default(),
        tap: tap.clone(),
        supervision,
    });

    // ---- Northbound (MQTT -> supOS/Tier0) ----
    let northbound_task = match store.read_northbound() {
        Ok(nb) => {
            if let Some(mqtt) = nb.mqtt.filter(|m| m.enabled) {
                Some(northbound::spawn_with_shutdown(
                    northbound::NorthboundCtx {
                        config: mqtt,
                        project_name: state.project_name.clone(),
                        latest: state.latest.clone(),
                        handle: handle.clone(),
                        audit: state.audit.clone(),
                        tap: state.tap.clone(),
                    },
                    shutdown_rx.clone(),
                ))
            } else {
                tracing::info!("northbound disabled (no enabled [mqtt] in northbound.toml)");
                None
            }
        }
        Err(e) => {
            tracing::warn!(%e, "northbound.toml unreadable; northbound disabled");
            None
        }
    };

    let app = api::router(state, static_dir.as_deref(), &browser_guard);
    tracing::info!(addr = %local, "monitor server listening");

    let ((deadline, drain), http) =
        ia2_http::serve_until(listener, app, wait_for_shutdown(shutdown_rx), async {
            tap.begin_shutdown();
            shutdown_tx.send_replace(true);
            tracing::info!("shutdown signalled; stopping scan and draining adapters");
            let deadline = tokio::time::Instant::now() + BRIDGE_DRAIN_TIMEOUT;
            let drain = tokio::time::timeout_at(deadline, handle.wait_for_teardown()).await;
            (deadline, drain)
        })
        .await;

    // Give northbound a short window to publish its retained "offline" status
    // and disconnect cleanly.
    if let Some(nb) = northbound_task {
        let _ = tokio::time::timeout(Duration::from_millis(400), nb).await;
    }

    if tracing::enabled!(tracing::Level::INFO) {
        let retain = handle.retain().status();
        let receipt = serde_json::json!({
            "run_id": retain.run_id,
            "persistence": retain.persistence,
            "recovery": {"kind": retain.recovery.kind, "admitted": retain.recovery.admitted},
        });
        tracing::info!(retain = %receipt, "RETAIN final receipt");
    }
    // A failed stop needs operator review. The shipped unit keeps EX_IOERR
    // out of Restart=on-failure so the controller stays stopped.
    const STOP_UNCONFIRMED: u8 = 74;
    if drain.is_err() {
        tracing::error!(
            seconds = BRIDGE_DRAIN_TIMEOUT.as_secs(),
            "scan teardown timed out; output delivery unconfirmed"
        );
        return Ok(ExitCode::from(STOP_UNCONFIRMED));
    }
    tracing::info!("bridge drained; scan and device owners have exited");
    let failure = handle.teardown_error();
    axis_capture::save_after_drain(handle, args.state_dir, deadline).await;
    if let Some(error) = failure {
        tracing::error!(%error, "runtime stopped with unconfirmed teardown");
        return Ok(ExitCode::from(STOP_UNCONFIRMED));
    }
    http.context("serving runtime HTTP")?;
    tracing::info!("ia2-runtime exiting");
    Ok(ExitCode::SUCCESS)
}

/// Composite shutdown signal from the OS or POST /stop.
async fn wait_for_shutdown(mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|requested| *requested).await;
}

/// Per-process identity, stable across requests and different after restart.
fn runtime_instance_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        )
    })
}
