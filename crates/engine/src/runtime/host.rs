//! Prepare all source-sized state before publication. Starting an admitted
//! run only creates the control channels and the owner thread. That thread
//! keeps all connected adapters alive through the last cleanup attempt.
use super::executors::Runtimes;
use super::*;
use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;
use tokio::sync::{mpsc, watch};

/// A complete in-memory launch. No thread, file lease, or device exists yet.
/// The server can abandon this value while a previous run is retiring.
pub struct PreparedProgram {
    state: Arc<RunState>,
    snapshots: SnapshotReceiver,
    source: DeviceSource,
    work: Workload,
}

struct Workload {
    origins: Arc<[crate::Origin]>,
    units: Vec<ProgramUnit>,
    mappings: Vec<Mapping>,
    governance: WriteGovernance,
    reconnect_join_grace: Duration,
}

struct Inbox {
    commands: mpsc::Receiver<RuntimeCommand>,
    latches: mpsc::Receiver<LatchRequest>,
    reconnect_done: watch::Sender<()>,
}

impl PreparedProgram {
    pub fn run_id(&self) -> &str {
        self.state.retain.run_id()
    }

    pub(crate) fn new(
        schedule: crate::CompiledSchedule,
        devices: Vec<DeviceSpec>,
        mappings: Vec<Mapping>,
        retain: Arc<retain::RetainControl>,
        governance: WriteGovernance,
        operations: Option<Arc<Operations>>,
    ) -> Self {
        Self::configure(
            schedule,
            DeviceSource::Specs(devices),
            mappings,
            retain,
            governance,
            RECONNECT_JOIN_GRACE,
            operations,
        )
    }

    pub(super) fn configure(
        crate::CompiledSchedule { units, origins }: crate::CompiledSchedule,
        source: DeviceSource,
        mappings: Vec<Mapping>,
        retain: Arc<retain::RetainControl>,
        governance: WriteGovernance,
        reconnect_join_grace: Duration,
        operations: Option<Arc<Operations>>,
    ) -> Self {
        let scan_period_ms = units
            .iter()
            .map(|u| u.interval().as_millis() as u32)
            .min()
            .unwrap_or(DEFAULT_SCAN_INTERVAL_MS as u32);
        let snapshot_capacity = snapshot::queue_len(&units);
        let (snapshot_tx, snapshots) = broadcast::channel(snapshot_capacity);
        let state = Arc::new(RunState {
            bindings: Bindings::new(&units),
            meta: Arc::new(units.iter().map(|u| u.compiled.debug().clone()).collect()),
            wake: Arc::default(),
            axis_capture: AxisCaptureSlot::new(),
            observation_session: uuid::Uuid::new_v4().to_string(),
            timing: TimingReader::new(retain.run_id(), &units),
            watchdog_window: std::sync::OnceLock::new(),
            retain,
            operations,
            snapshot_tx,
            snapshot_capacity,
            mode: AtomicMode::new(RuntimeMode::Running),
            forces: ForceTable::default(),
            scan_period_ms,
            scan_overruns: AtomicU64::new(0),
            consecutive_scan_overruns: AtomicU32::new(0),
            last_scan_us: AtomicU64::new(0),
            last_start_delay_us: AtomicU64::new(u64::MAX),
            max_start_delay_us: AtomicU64::new(0),
            late_starts: AtomicU64::new(0),
            macos_budget_us: AtomicU32::new(0),
            macos_precedence: AtomicU32::new(0),
            linux_rt_priority: AtomicU32::new(0),
            windows_priority: AtomicU32::new(0),
            max_scan_us: AtomicU64::new(0),
            snapshot_dropped: AtomicU64::new(0),
            device_reports: Arc::default(),
            device_health: std::sync::Mutex::default(),
            watchdog_tripped: AtomicBool::new(false),
            fault_trace: std::sync::OnceLock::new(),
            latch_reason: std::sync::Mutex::default(),
            failsafe_status: Arc::default(),
            shutdown_errors: Arc::default(),
        });
        Self {
            state,
            snapshots,
            source,
            work: Workload {
                origins,
                units,
                mappings,
                governance,
                reconnect_join_grace,
            },
        }
    }

    /// Real hosts reject a refused OS thread launch before publishing a run.
    pub fn start(self) -> std::io::Result<StartedProgram> {
        let (program, status) = self.launch();
        status.map(|()| program)
    }

    /// Keep the same failure available through the handle for callers of
    /// the older infallible spawn helpers.
    pub(super) fn launch(self) -> (StartedProgram, std::io::Result<()>) {
        let Self {
            state,
            snapshots,
            source,
            work,
        } = self;
        let stop = Arc::new(AtomicBool::new(false));
        let (cmd_tx, commands) = mpsc::channel(COMMAND_QUEUE_CAPACITY);
        let (latch_tx, latches) = mpsc::channel(1);
        let (fault_tx, fault) = watch::channel(None);
        let (done, reconnect_done) = watch::channel(());
        let inbox = Inbox {
            commands,
            latches,
            reconnect_done: done,
        };
        let worker = state.clone();
        let requested = stop.clone();
        let errors = fault_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("ia2-scan".into())
            .spawn(move || {
                // This guard owns the only long-lived fault sender. Its drop
                // wakes all shutdown waiters even on a startup error or panic.
                let exit = ExitGuard {
                    stop: requested,
                    fault: errors,
                };
                let mut session = Session::new(&worker);
                if let Err(reason) = session.run(&exit, source, work, inbox) {
                    tracing::error!(%reason, "cannot start scanner");
                    record_fault(&exit.fault, reason);
                }
            });
        let (thread, status) = match spawned {
            Ok(thread) => (Some(thread), Ok(())),
            Err(error) => {
                record_fault(&fault_tx, format!("cannot start scan thread: {error}"));
                drop(Session::new(&state));
                (None, Err(error))
            }
        };
        let control = Arc::new(Control {
            wake: state.wake.clone(),
            stop,
            cmd_tx,
            latch_tx,
            fault,
            thread: std::sync::Mutex::new(thread),
            reconnect_done,
        });
        let handle = ProgramHandle { state, control };
        (StartedProgram { handle, snapshots }, status)
    }
}

/// Close operator leases exactly once, before field teardown. Keep recovery
/// decisions unavailable until the scan and any persistence writer finish.
struct Session<'a> {
    run: &'a RunState,
    operations: Option<&'a Operations>,
    has_writer: bool,
    teardown_complete: bool,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        if !self.teardown_complete && std::thread::panicking() {
            let _ = self
                .run
                .shutdown_errors
                .scan
                .set("scan owner panicked during execution or teardown".into());
        }
        self.close_operations();
        if !self.has_writer {
            self.run.retain.finish_without_writer();
        }
        self.run.retain.scan_finished();
    }
}

impl<'a> Session<'a> {
    fn new(run: &'a RunState) -> Self {
        Self {
            run,
            operations: run.operations.as_deref(),
            has_writer: false,
            teardown_complete: false,
        }
    }

    fn close_operations(&mut self) {
        if let Some(operations) = self.operations.take() {
            operations.closed();
        }
    }

    fn run(
        &mut self,
        exit: &ExitGuard,
        source: DeviceSource,
        work: Workload,
        inbox: Inbox,
    ) -> Result<(), String> {
        let expected_cycle = validate_scan_clock(&source, &work.units)?;
        let clock = match &source {
            #[cfg(test)]
            DeviceSource::PrebuiltWithPausedTime(_) => ScanClock::PausedTokio,
            _ => ScanClock::System,
        };
        let runtimes = Runtimes::new(&source, clock)?;
        let (restored, mut writer) = self.run.retain.prepare().map_err(|reason| {
            let why = format!("RETAIN recovery: {reason}");
            note_latch_reason(&self.run.latch_reason, why.clone());
            self.run.watchdog_tripped.store(true, Ordering::Release);
            why
        })?;
        self.has_writer = writer.is_some();

        // Admission precedes even the first connection. Adapters that
        // spawn pollers at connect time always use the I/O executor.
        let (mut field, mut jobs) = runtimes.acquire(source, &exit.stop, &self.run.wake);
        let retry = Retries::start(self.run, exit, &mut field, inbox.reconnect_done);
        #[cfg(feature = "scan-trace")]
        let mut trace_done = crate::scan_trace::Completion::default();
        let task = ScanTask {
            #[cfg(feature = "scan-trace")]
            trace_done: &mut trace_done,
            state: self.run,
            stop: &exit.stop,
            fault: &exit.fault,
            scan_clock: clock,
            expected_cycle,
            units: &work.units,
            origins: &work.origins,
            mappings: work.mappings,
            governance: work.governance,
            cmd_rx: inbox.commands,
            latch_rx: inbox.latches,
            reconnect: &retry.state,
            restored,
            retain_writer: writer.as_mut(),
        };
        // The panic boundary includes the first adapter health read. The
        // devices and in-flight safe-value jobs live outside that boundary.
        let outcome = runtimes.scan().block_on(
            AssertUnwindSafe(async {
                if let Some(reason) = field.fault.take() {
                    record_fault(task.fault, reason);
                    return;
                }
                self.run.seed_devices(&field.devices);
                if !exit.stop.load(Ordering::Acquire) {
                    task.run(&mut field.devices, &mut jobs).await;
                }
            })
            .catch_unwind(),
        );
        self.close_operations();
        if let Err(panic) = &outcome {
            record_fault(
                &exit.fault,
                format!("scan loop panicked: {}", panic_message(panic.as_ref())),
            );
        }

        // Take queued adapters under the same lock that closes delivery.
        // A later arrival stays with its worker for independent cleanup.
        field.devices.extend(retry.state.finish());
        let shutdown_failed = runtimes
            .scan()
            .block_on(jobs.shutdown(&mut field.devices, &self.run.failsafe_status));
        let reconnect = runtimes
            .scan()
            .block_on(retry.collect(work.reconnect_join_grace));
        if let Some(writer) = writer {
            runtimes.scan().block_on(writer.finish());
        }
        #[cfg(feature = "scan-trace")]
        if let Err(error) = trace_done.finish() {
            tracing::error!(%error, "scan trace incomplete at shutdown");
        }
        self.report(
            exit,
            outcome.is_err(),
            field.devices.len(),
            shutdown_failed,
            reconnect,
        );
        self.teardown_complete = true;
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
        Ok(())
    }

    fn report(
        &self,
        exit: &ExitGuard,
        panicked: bool,
        devices: usize,
        close_errors: Vec<String>,
        reconnect: ReconnectEnd,
    ) {
        let attempts = self.run.failsafe_status.failures();
        let retain_error = self.run.retain.final_error();
        if let Some(error) = &retain_error {
            tracing::error!(run_id = self.run.retain.run_id(), %error, "RETAIN shutdown failure");
        }
        self.run
            .shutdown_errors
            .record(&attempts, &close_errors, retain_error);
        let failsafe_failed = attempts.len();
        let shutdown_failed = close_errors.len();
        let recorded = exit.fault.borrow().clone();
        let end = classify_scan_end(
            panicked,
            recorded.is_some(),
            failsafe_failed,
            shutdown_failed,
            &reconnect,
        );
        #[cfg(test)]
        record_scan_end(end);
        let reconnect_failed = reconnect.failed;
        let reconnect_unconfirmed = reconnect.unconfirmed;
        match end {
            ScanEnd::Clean => tracing::info!(
                devices,
                failsafe_failed,
                shutdown_failed,
                reconnect_failed,
                "scan loop stopped; device failsafe and shutdown attempts completed"
            ),
            ScanEnd::StoppedButDevicesFailed => tracing::error!(
                devices,
                failsafe_failed,
                shutdown_failed,
                reconnect_failed,
                reconnect_unconfirmed,
                "scan loop stopped, but failsafe or shutdown calls FAILED on some devices \
                 (including a late-connecting one or its worker); their outputs are not \
                 confirmed safe"
            ),
            ScanEnd::ReconnectUnconfirmed => tracing::warn!(
                devices,
                failsafe_failed,
                shutdown_failed,
                "scan loop stopped and every connected device was failsafed and shut down, \
                 but a reconnect attempt was still in flight; any adapter it produces is \
                 cleaned up by its worker later and that outcome is NOT confirmed"
            ),
            ScanEnd::Fault => tracing::error!(
                devices,
                failsafe_failed,
                shutdown_failed,
                reconnect_failed,
                reconnect_unconfirmed,
                fault = %recorded.as_deref().unwrap_or_default(),
                "scan loop ended on a fault; failsafe and shutdown attempts completed"
            ),
            ScanEnd::Panicked => tracing::error!(
                devices,
                failsafe_failed,
                shutdown_failed,
                reconnect_failed,
                reconnect_unconfirmed,
                "scan loop PANICKED; failsafe and shutdown attempts completed before re-panic"
            ),
        }
    }
}

impl RunState {
    fn seed_devices(&self, devices: &[Box<dyn IoDevice>]) {
        let by_name: HashMap<_, _> = devices
            .iter()
            .map(|device| (device.name(), device))
            .collect();
        if let Some(capture) = devices.iter().find_map(|device| {
            device
                .axis_capture_handle()
                .map(|handle| (device.name().to_owned(), handle))
        }) {
            let _ = self.axis_capture.set(capture);
        }
        let reports = self
            .device_reports
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let health = reports
            .iter()
            .map(|report| {
                let device = by_name.get(report.name.as_str());
                DeviceHealth {
                    name: report.name.clone(),
                    cycle: None,
                    // A failed connect or seed read has no adapter to query.
                    // Keep the startup failure visible until a complete image arrives.
                    modbus: device.and_then(|d| d.modbus_diagnostics()).or_else(|| {
                        (!report.connected && report.protocol == "modbus").then(|| {
                            iocore::ModbusDiagnostics {
                                last_error: report.error.clone(),
                                ..Default::default()
                            }
                        })
                    }),
                    healthy: report.connected && device.is_some_and(|d| d.is_healthy()),
                }
            })
            .collect::<Vec<_>>();
        *self.device_health.lock().unwrap_or_else(|e| e.into_inner()) = health.into();
    }
}

struct Retries {
    state: Arc<ReconnectState>,
    thread: Option<std::thread::JoinHandle<ReconnectOutcome>>,
}

impl Retries {
    fn start(
        run: &RunState,
        exit: &ExitGuard,
        field: &mut Acquisition,
        done: watch::Sender<()>,
    ) -> Self {
        let reports = run.device_reports.clone();
        *reports.lock().unwrap_or_else(|e| e.into_inner()) = std::mem::take(&mut field.reports);
        let state = Arc::new(ReconnectState::default());
        let pending = std::mem::take(&mut field.pending);
        if pending.is_empty() || field.fault.is_some() || exit.stop.load(Ordering::Acquire) {
            return Self {
                state,
                thread: None,
            };
        }
        let handoff = state.clone();
        let stop = exit.stop.clone();
        let teardown = run.shutdown_errors.clone();
        let thread = std::thread::Builder::new()
            .name("ia2-reconnect".into())
            .spawn(move || {
                // The worker may outlive the scan owner's grace period.
                // Publish its result before allowing handover.
                let _done = done;
                match std::panic::catch_unwind(AssertUnwindSafe(|| {
                    reconnect_worker(pending, reports, stop, handoff)
                })) {
                    Ok(outcome) => {
                        let failed = outcome.failures();
                        if failed > 0 {
                            let _ = teardown.reconnect.set(format!("late adapter cleanup failures: {failed}"));
                        }
                        outcome
                    }
                    Err(reason) => {
                        let _ = teardown.reconnect.set("late adapter cleanup panicked".into());
                        std::panic::resume_unwind(reason)
                    }
                }
            })
            .map_err(|e| {
                tracing::error!(%e, "failed to spawn reconnect thread, unavailable devices stay down");
            }).ok();
        Self { state, thread }
    }

    async fn collect(mut self, grace: Duration) -> ReconnectEnd {
        // The delivered adapters' pollers can now be released.
        self.state.release();
        match self.thread.take() {
            Some(thread) => collect_reconnect_worker(thread, grace).await,
            None => ReconnectEnd::default(),
        }
    }
}

impl Drop for Retries {
    fn drop(&mut self) {
        if self.thread.is_some() {
            // Covers unwinding during teardown and before collect().
            drop(self.state.finish());
            self.state.release();
        }
    }
}
