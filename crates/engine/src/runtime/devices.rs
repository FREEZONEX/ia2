//! Connection, clock-source admission, retry and late-adapter teardown.
use super::*;

/// Where the scan thread gets its `IoDevice`s. Production always connects
/// from `DeviceSpec`s; tests inject pre-built devices so the failsafe /
/// shutdown sequencing can be asserted without real hardware.
pub(super) enum DeviceSource {
    Specs(Vec<DeviceSpec>),
    #[cfg(test)]
    Prebuilt(Vec<Box<dyn IoDevice>>),
    /// Simulated adapters on a private, auto-advancing Tokio scan clock.
    #[cfg(test)]
    PrebuiltWithPausedTime(Vec<Box<dyn IoDevice>>),
    #[cfg(test)]
    PrebuiltWithRetries(Vec<Box<dyn IoDevice>>, Vec<DeviceSpec>),
}

pub(super) fn validate_scan_clock(
    source: &DeviceSource,
    units: &[ProgramUnit],
) -> Result<Option<Duration>, String> {
    #[allow(irrefutable_let_patterns)]
    if let DeviceSource::Specs(specs) = source {
        for spec in specs {
            if let ProtocolConfig::Ethercat(c) = &spec.config {
                if let Some(why) = c.scan_sync_error() {
                    return Err(why.into());
                }
            }
        }
    }
    let periods: Vec<Duration> = match source {
        DeviceSource::Specs(specs) => specs
            .iter()
            .filter_map(|d| match &d.config {
                ProtocolConfig::Ethercat(c) if c.scan_sync => {
                    Some(Duration::from_micros(u64::from(c.cycle_us)))
                }
                _ => None,
            })
            .collect(),
        #[cfg(test)]
        DeviceSource::Prebuilt(devices)
        | DeviceSource::PrebuiltWithPausedTime(devices)
        | DeviceSource::PrebuiltWithRetries(devices, _) => {
            devices.iter().filter_map(|d| d.cycle_period()).collect()
        }
    };
    match periods.as_slice() {
        [] => Ok(None),
        [period] if units.iter().all(|u| u.interval() == *period) => Ok(Some(*period)),
        _ => Err(
            "scan_sync requires exactly one clock source and all PLC tasks at its cycle_us".into(),
        ),
    }
}

#[derive(Default)]
pub(super) struct Acquisition {
    pub(super) devices: Vec<Box<dyn IoDevice>>,
    pub(super) reports: Vec<DeviceReport>,
    pub(super) pending: Vec<DeviceSpec>,
    pub(super) fault: Option<String>,
}

pub(super) async fn acquire_devices(
    source: DeviceSource,
    stop: &AtomicBool,
    wake: &ScanWake,
) -> Acquisition {
    match source {
        DeviceSource::Specs(specs) => connect_devices(specs, stop, wake).await,
        #[cfg(test)]
        DeviceSource::Prebuilt(devices) | DeviceSource::PrebuiltWithPausedTime(devices) => {
            prebuilt_devices(devices, Vec::new())
        }
        #[cfg(test)]
        DeviceSource::PrebuiltWithRetries(devices, retries) => prebuilt_devices(devices, retries),
    }
}

#[cfg(test)]
fn prebuilt_devices(devices: Vec<Box<dyn IoDevice>>, retries: Vec<DeviceSpec>) -> Acquisition {
    let reports = devices
        .iter()
        .map(|d| DeviceReport {
            name: d.name().to_string(),
            protocol: "mock".into(),
            connected: true,
            error: None,
            slaves: Vec::new(),
        })
        .collect();
    Acquisition {
        devices,
        reports,
        pending: retries,
        fault: None,
    }
}

/// Connect every `DeviceSpec` into a live `IoDevice` adapter. A
/// connect failure for one device is logged and the device is skipped
/// rather than aborting the whole scan — partial bus connectivity is
/// a common operational state and we'd rather run the rest of the
/// program than refuse to start. The engine's `enter_failsafe` pass
/// at shutdown only touches devices that DID connect.
async fn connect_devices(
    device_specs: Vec<DeviceSpec>,
    stop: &AtomicBool,
    wake: &ScanWake,
) -> Acquisition {
    use futures_util::FutureExt;
    let mut field = Acquisition::default();
    field.devices.reserve(device_specs.len());
    field.reports.reserve(device_specs.len());
    for spec in device_specs {
        if stop.load(Ordering::Acquire) {
            break;
        }
        // TCP Modbus only opens a private socket and seeds the mirror
        // with reads before returning. It creates its poller *after* the
        // final await, so cancelling here cannot orphan an adapter. Other
        // transports can already own bus workers: let acquisition finish.
        let interruptible = matches!(&spec.config, ProtocolConfig::Modbus(cfg)
            if matches!(cfg.transport, project::ModbusTransport::Tcp(_)));
        let (device, report) = tokio::select! {
            biased;
            _ = wake.startup_stop(stop), if interruptible => break,
            result = std::panic::AssertUnwindSafe(connect_one(&spec, stop)).catch_unwind() => {
                match result {
                    Ok(pair) => pair,
                    Err(panic) => {
                        field.fault = Some(format!("device '{}' panicked during connect: {}", spec.name, panic_message(panic.as_ref())));
                        break;
                    }
                }
            },
        };
        match device {
            Some(d) => field.devices.push(d),
            None => field.pending.push(spec),
        }
        field.reports.push(report);
    }
    field
}

/// Connect a single `DeviceSpec` into a live `IoDevice` adapter plus its
/// connect report. Shared by the initial connect pass and the background
/// reconnect worker so both paths produce identical devices and reports.
async fn connect_one(
    spec: &DeviceSpec,
    stop: &AtomicBool,
) -> (Option<Box<dyn IoDevice>>, DeviceReport) {
    match &spec.config {
        ProtocolConfig::Modbus(cfg) => {
            match iomap_modbus::ModbusDevice::connect(spec.name.clone(), cfg).await {
                Ok(d) => {
                    // Log the transport-relevant detail so the
                    // operator sees "tcp 192.168.x.y:502" vs
                    // "rtu /dev/ttyUSB0 @ 9600" — same line
                    // pattern, transport-specific payload.
                    match &cfg.transport {
                        project::ModbusTransport::Tcp(p) => {
                            tracing::info!(name = %spec.name, transport = "tcp", host = %p.host, port = p.port, "modbus connected");
                        }
                        project::ModbusTransport::Rtu(p) => {
                            tracing::info!(
                                name = %spec.name,
                                transport = "rtu",
                                device = %p.serial_device,
                                baud = p.baud_rate,
                                "modbus connected"
                            );
                        }
                    }
                    (
                        Some(Box::new(d) as Box<dyn IoDevice>),
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "modbus".into(),
                            connected: true,
                            error: None,
                            slaves: Vec::new(),
                        },
                    )
                }
                Err(e) => {
                    tracing::warn!(name = %spec.name, %e, "modbus connect failed");
                    (
                        None,
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "modbus".into(),
                            connected: false,
                            error: Some(e.to_string()),
                            slaves: Vec::new(),
                        },
                    )
                }
            }
        }
        ProtocolConfig::Ethercat(cfg) => {
            // The EtherCAT bring-up (init_single_group / DC sync) can
            // lose the first PDU right after a fresh link/bind and fail
            // with a transient Timeout(Pdu). A failed connect() exits its
            // worker thread cleanly, so retry a few times with a short
            // backoff — otherwise one transient timeout leaves the bus
            // (and the motor) dead until a manual restart.
            const MAX_ATTEMPTS: u32 = 3;
            let mut attempt: u32 = 1;
            let connected = loop {
                match iomap_ethercat::EthercatDevice::connect(spec.name.clone(), cfg).await {
                    Ok(d) => break Ok(d),
                    Err(e) if attempt < MAX_ATTEMPTS && !stop.load(Ordering::Acquire) => {
                        tracing::warn!(
                            name = %spec.name, attempt, max = MAX_ATTEMPTS, %e,
                            "ethercat connect failed; retrying after backoff"
                        );
                        tokio::time::sleep(Duration::from_millis(800)).await;
                        if stop.load(Ordering::Acquire) {
                            break Err(e);
                        }
                        attempt += 1;
                    }
                    Err(e) => break Err(e),
                }
            };
            match connected {
                Ok(d) => {
                    tracing::info!(name = %spec.name, nic = %cfg.nic, "ethercat connected");
                    // Pull the discovered topology before boxing the
                    // device into the trait object.
                    let slaves = d
                        .discovered()
                        .into_iter()
                        .map(|s| DiscoveredSlave {
                            index: s.index,
                            name: s.name,
                            vendor_id: s.vendor_id,
                            product_id: s.product_id,
                            input_bytes: s.input_bytes,
                            output_bytes: s.output_bytes,
                        })
                        .collect();
                    (
                        Some(Box::new(d) as Box<dyn IoDevice>),
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "ethercat".into(),
                            connected: true,
                            error: None,
                            slaves,
                        },
                    )
                }
                Err(e) => {
                    tracing::warn!(name = %spec.name, %e, "ethercat connect failed");
                    (
                        None,
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "ethercat".into(),
                            connected: false,
                            error: Some(e.to_string()),
                            slaves: Vec::new(),
                        },
                    )
                }
            }
        }
        ProtocolConfig::Opcua(cfg) => {
            match iomap_opcua::OpcuaDevice::connect(spec.name.clone(), cfg).await {
                Ok(d) => {
                    tracing::info!(
                        name = %spec.name,
                        endpoint = %cfg.endpoint_url,
                        tags = cfg.channels.len(),
                        "opcua connected"
                    );
                    (
                        Some(Box::new(d) as Box<dyn IoDevice>),
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "opcua".into(),
                            connected: true,
                            error: None,
                            slaves: Vec::new(),
                        },
                    )
                }
                Err(e) => {
                    tracing::warn!(name = %spec.name, %e, "opcua connect failed");
                    (
                        None,
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "opcua".into(),
                            connected: false,
                            error: Some(e.to_string()),
                            slaves: Vec::new(),
                        },
                    )
                }
            }
        }
        ProtocolConfig::Canopen(cfg) => {
            match iomap_canopen::CanopenDevice::connect(spec.name.clone(), cfg).await {
                Ok(d) => {
                    tracing::info!(
                        name = %spec.name,
                        interface = %cfg.interface,
                        node = cfg.node_id,
                        channels = cfg.channels.len(),
                        "canopen connected"
                    );
                    (
                        Some(Box::new(d) as Box<dyn IoDevice>),
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "canopen".into(),
                            connected: true,
                            error: None,
                            slaves: Vec::new(),
                        },
                    )
                }
                Err(e) => {
                    tracing::warn!(name = %spec.name, %e, "canopen connect failed");
                    (
                        None,
                        DeviceReport {
                            name: spec.name.clone(),
                            protocol: "canopen".into(),
                            connected: false,
                            error: Some(e.to_string()),
                            slaves: Vec::new(),
                        },
                    )
                }
            }
        }
    }
}

/// A closed handoff stops retries immediately, independently of a requested
/// Stop. `drained` is separate: the worker must still drive the I/O tasks of
/// adapters already handed off until their failsafe/shutdown calls finish.
pub(super) struct ReconnectState {
    devices: std::sync::Mutex<Option<Vec<Box<dyn IoDevice>>>>,
    closed: tokio::sync::Notify,
    drained: tokio::sync::Notify,
    pending: AtomicBool,
}

impl Default for ReconnectState {
    fn default() -> Self {
        Self {
            devices: std::sync::Mutex::new(Some(Vec::new())),
            closed: tokio::sync::Notify::new(),
            drained: tokio::sync::Notify::new(),
            pending: AtomicBool::new(false),
        }
    }
}

impl ReconnectState {
    fn finished(&self) -> bool {
        self.devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    }

    pub(super) fn deliver(&self, device: Box<dyn IoDevice>) -> Result<(), Box<dyn IoDevice>> {
        let mut slot = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_mut() {
            Some(devices) => {
                devices.push(device);
                self.pending.store(true, Ordering::Release);
                Ok(())
            }
            None => Err(device),
        }
    }

    pub(super) fn take_devices(&self) -> Vec<Box<dyn IoDevice>> {
        // The common path is one load. A reconnect must not block a scan.
        if !self.pending.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut slot = match self.devices.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return Vec::new(),
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        };
        self.pending.store(false, Ordering::Release);
        slot.as_mut().map(std::mem::take).unwrap_or_default()
    }

    pub(super) fn finish(&self) -> Vec<Box<dyn IoDevice>> {
        let queued = self
            .devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_default();
        self.closed.notify_one();
        queued
    }

    pub(super) fn release(&self) {
        self.drained.notify_one();
    }
}

/// How long the scan thread waits, after its own failsafe/shutdown pass, for
/// the reconnect worker to report. The worker may be inside an in-flight
/// `connect_one`, which is deliberately not cancelled (an adapter can own a bus
/// worker before it returns), so an unbounded wait would hold the scan thread
/// and `ProgramHandle::shutdown` for as long as the adapter's connect takes.
/// Past the grace the worker is left to finish alone: it still failsafes and
/// shuts down any late adapter on its own runtime, but that outcome is
/// reported as unconfirmed. Kept well under the edge runtime's 7 s drain.
pub(super) const RECONNECT_JOIN_GRACE: Duration = Duration::from_secs(2);

/// What the reconnect worker reports when it exits. Adapters that connect after
/// the scan has already ended are failsafed and shut down by the worker
/// itself, so a failure there has to travel back to the exit summary.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ReconnectOutcome {
    pub(super) late_failsafe_failed: usize,
    pub(super) late_shutdown_failed: usize,
}

impl ReconnectOutcome {
    pub(super) fn failures(&self) -> usize {
        self.late_failsafe_failed + self.late_shutdown_failed
    }
}

/// What the scan thread knows about the worker's cleanup once it stopped waiting.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ReconnectEnd {
    /// Failed late-adapter cleanup calls, plus one if the worker panicked.
    pub(super) failed: usize,
    /// The worker was still busy after the grace: its outcome is not known.
    pub(super) unconfirmed: bool,
}

/// Wait at most `grace` for the reconnect worker, then stop waiting. Dropping
/// the handle of a worker that is still running detaches it; it owns everything
/// it touches (its runtime, the shared handoff, cloned `Arc`s) and exits by itself.
pub(super) async fn collect_reconnect_worker(
    thread: std::thread::JoinHandle<ReconnectOutcome>,
    grace: Duration,
) -> ReconnectEnd {
    let deadline = Instant::now() + grace;
    while !thread.is_finished() {
        if Instant::now() >= deadline {
            tracing::error!(
                grace_ms = grace.as_millis() as u64,
                "reconnect worker is still inside a device connect; leaving it to clean up \
                 any late adapter on its own — that outcome is NOT confirmed"
            );
            return ReconnectEnd {
                failed: 0,
                unconfirmed: true,
            };
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    match thread.join() {
        Ok(outcome) => ReconnectEnd {
            failed: outcome.failures(),
            unconfirmed: false,
        },
        Err(_) => {
            tracing::error!("reconnect worker panicked during shutdown");
            ReconnectEnd {
                failed: 1,
                unconfirmed: false,
            }
        }
    }
}

/// An adapter that connected after the handoff had closed. Nobody will drive
/// it any more, so drive it safe and shut it down here, on the runtime it
/// lives on, and count what failed. Each call is isolated, so a panic in one
/// does not skip the other.
pub(super) async fn clean_up_late_adapter(
    name: &str,
    mut device: Box<dyn IoDevice>,
    outcome: &mut ReconnectOutcome,
) {
    if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        device.inhibit_outputs();
    })) {
        let error = panic_message(panic.as_ref());
        tracing::error!(device = %name, %error, "late connection output inhibit panicked");
    }
    let failsafe = match tokio::time::timeout(
        Duration::from_secs(3),
        isolate_device_call(device.enter_failsafe()),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Ok(Err(iocore::IoError::Transport(
            "late connection failsafe timed out after 3s".into(),
        ))),
    };
    if !matches!(failsafe, Ok(Ok(()))) {
        outcome.late_failsafe_failed += 1;
        tracing::error!(device = %name, ?failsafe, "late connection failsafe failed");
    }
    if super::failsafe::close_device(device.as_mut())
        .await
        .is_err()
    {
        outcome.late_shutdown_failed += 1;
    }
}

/// Background retry loop for devices that failed the initial connect.
///
/// Runs on its own OS thread with a dedicated single-thread runtime so a
/// slow bus bring-up (EtherCAT walk, DC sync, TCP timeouts) can never
/// stall scan rounds. Retries every pending spec with a shared doubling
/// backoff (1 s → 30 s cap); each success rewrites that device's
/// /discover report in place and hands the live adapter to the scan
/// loop, which binds the mappings it parked at startup. Retries stop when
/// the scan ends (including faults). Closing the handoff interrupts
/// backoff. In-flight connects finish before their adapter is drained;
/// delivered adapters keep this runtime alive until scan teardown completes.
/// Returns the result of any late-adapter cleanup it had to do itself.
pub(super) fn reconnect_worker(
    mut pending: Vec<DeviceSpec>,
    reports: Arc<std::sync::Mutex<Vec<DeviceReport>>>,
    stop: Arc<AtomicBool>,
    state: Arc<ReconnectState>,
) -> ReconnectOutcome {
    #[cfg(windows)]
    if executors::has_modbus(&pending) {
        executors::configure_io_thread();
    }
    const BACKOFF_START: Duration = Duration::from_secs(1);
    const BACKOFF_CAP: Duration = Duration::from_secs(30);
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!(%e, "failed to create reconnect runtime; unconnected devices stay down");
            return ReconnectOutcome::default();
        }
    };
    // Everything runs inside one block_on: adapters connected here spawn
    // their background tasks (Modbus poll loop, OPC-UA session) onto THIS
    // runtime, and a current-thread runtime only makes progress while it's
    // being driven — so the worker must keep awaiting for as long as any
    // device it delivered is in service.
    rt.block_on(async move {
        tracing::warn!(
            devices = pending.len(),
            "entering background reconnect for devices that failed to connect"
        );
        let mut outcome = ReconnectOutcome::default();
        let mut delivered_any = false;
        let mut backoff = BACKOFF_START;
        let finished = || stop.load(Ordering::Relaxed) || state.finished();
        while !pending.is_empty() && !finished() {
            tokio::select! {
                biased;
                _ = state.closed.notified() => break,
                _ = tokio::time::sleep(backoff) => {}
            }
            if finished() {
                break;
            }
            let mut still_pending = Vec::with_capacity(pending.len());
            for spec in pending {
                if finished() {
                    break;
                }
                let (device, report) = connect_one(&spec, &stop).await;
                match device {
                    Some(d) => {
                        // Do not cancel connect_one midway: some adapters own
                        // a bus worker already. Finish acquisition, then drain
                        // an unadopted adapter on its owning runtime.
                        if let Err(d) = state.deliver(d) {
                            clean_up_late_adapter(&spec.name, d, &mut outcome).await;
                            break;
                        }
                        tracing::info!(device = %spec.name, "background reconnect succeeded");
                        if let Ok(mut slot) = reports.lock() {
                            if let Some(r) = slot.iter_mut().find(|r| r.name == report.name) {
                                *r = report;
                            }
                        }
                        delivered_any = true;
                    }
                    None => still_pending.push(spec),
                }
            }
            pending = still_pending;
            backoff = (backoff * 2).min(BACKOFF_CAP);
        }
        if pending.is_empty() && !finished() {
            tracing::info!("background reconnect complete; all configured devices connected");
        }
        if !delivered_any {
            return outcome; // nothing spawned onto this runtime; safe to wind down
        }
        // Keep driving the delivered adapters' background tasks until the
        // scan thread reports its failsafe/shutdown pass is DONE (`drained`).
        // Exiting on `stop` alone would race that pass: dropping this
        // runtime kills the poll tasks the failsafe writes go through.
        state.drained.notified().await;
        outcome
    })
}
