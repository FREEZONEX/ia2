use super::*;
use iocore::IoError;

include!("tests/regressions.rs");
include!("tests/pulse_tests.rs");
include!("tests/latch_tests.rs");

/// Records the order of the safety-critical shutdown callbacks so a
/// test can assert `enter_failsafe` runs before `shutdown` — the
/// sequence that guarantees zeroed outputs reach the wire before a
/// device joins its background I/O thread.
struct MockDevice {
    name: String,
    failsafe_called: Arc<AtomicBool>,
    shutdown_called: Arc<AtomicBool>,
    failsafe_before_shutdown: Arc<AtomicBool>,
    /// Shared health flag so a test can flip transport health
    /// mid-run and watch it surface through the handle.
    healthy: Arc<AtomicBool>,
}

impl MockDevice {
    fn named(name: &str) -> (Self, Arc<AtomicBool>) {
        let healthy = Arc::new(AtomicBool::new(true));
        (
            MockDevice {
                name: name.into(),
                failsafe_called: Arc::new(AtomicBool::new(false)),
                shutdown_called: Arc::new(AtomicBool::new(false)),
                failsafe_before_shutdown: Arc::new(AtomicBool::new(false)),
                healthy: healthy.clone(),
            },
            healthy,
        )
    }
}

#[async_trait::async_trait]
impl IoDevice for MockDevice {
    fn name(&self) -> &str {
        &self.name
    }
    async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
        Ok(ChannelValue::I32(0))
    }
    async fn write_channel(&mut self, _channel: &str, _value: ChannelValue) -> Result<(), IoError> {
        Ok(())
    }
    async fn enter_failsafe(&mut self) -> Result<(), IoError> {
        self.failsafe_called.store(true, Ordering::Relaxed);
        Ok(())
    }
    async fn shutdown(&mut self) -> Result<(), IoError> {
        if self.failsafe_called.load(Ordering::Relaxed) {
            self.failsafe_before_shutdown.store(true, Ordering::Relaxed);
        }
        self.shutdown_called.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn is_healthy(&self) -> bool {
        self.healthy.load(Ordering::Relaxed)
    }
}

fn trivial_program() -> CompiledProgram {
    // A PROGRAM that starts cleanly; mirrors the lib.rs test source.
    crate::compile(
        "PROGRAM main\n\
            VAR x : INT := 1; END_VAR\n\
            x := x + 1;\n\
        END_PROGRAM",
    )
    .expect("trivial program compiles")
}

/// One unit named `"main"` — the conventional instance name for a
/// single-program run; tests exercising that path use this to stay
/// representative of production call sites.
fn single_unit(compiled: CompiledProgram, interval_ms: u64) -> ProgramUnit {
    unit("main", compiled, interval_ms, 1)
}

fn unit(instance: &str, compiled: CompiledProgram, interval_ms: u64, priority: i32) -> ProgramUnit {
    ProgramUnit {
        instance: instance.into(),
        task_name: "plc_task".into(),
        interval_ms,
        priority,
        compiled,
    }
}

/// Wait for snapshots and return the last one received before
/// `deadline` elapses. Panics if no snapshot arrived at all.
async fn last_snapshot_within(
    rx: &mut broadcast::Receiver<Arc<VarSnapshot>>,
    deadline: Duration,
) -> Arc<VarSnapshot> {
    let until = Instant::now() + deadline;
    let mut last: Option<Arc<VarSnapshot>> = None;
    loop {
        let now = Instant::now();
        if now >= until {
            break;
        }
        match tokio::time::timeout(until - now, rx.recv()).await {
            Ok(Ok(snap)) => last = Some(snap),
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => break,
        }
    }
    last.expect("scan loop emitted at least one snapshot")
}

/// Follow actual published scans. The wall-clock timeout only bounds a
/// broken or stopped test; the assertions use the scan thread's clock.
async fn wait_for_scan(
    handle: &ProgramHandle,
    observed: impl Fn(&VarSnapshot) -> bool,
) -> Arc<VarSnapshot> {
    let mut snapshots = handle.subscribe();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match snapshots.recv().await {
                Ok(scan) if observed(&scan) => return scan,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => panic!("scan publisher closed"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        handle.stop();
        panic!(
            "scan condition timed out: overruns={}, streak={}, latch={:?}, fault={:?}",
            handle.scan_overruns(),
            handle.consecutive_scan_overruns(),
            handle.latch_reason(),
            handle.fault()
        )
    })
}

fn var_value(snap: &VarSnapshot, name: &str) -> String {
    snap.vars
        .iter()
        .find(|v| v.name == name)
        .unwrap_or_else(|| {
            let names: Vec<&str> = snap.vars.iter().map(|v| v.name.as_str()).collect();
            panic!("variable '{name}' not in snapshot; have: {names:?}")
        })
        .value
        .clone()
}

#[tokio::test]
async fn shutdown_runs_failsafe_then_device_shutdown_then_joins() {
    let failsafe_called = Arc::new(AtomicBool::new(false));
    let shutdown_called = Arc::new(AtomicBool::new(false));
    let order_ok = Arc::new(AtomicBool::new(false));
    let dev = MockDevice {
        name: "mock".into(),
        failsafe_called: failsafe_called.clone(),
        shutdown_called: shutdown_called.clone(),
        failsafe_before_shutdown: order_ok.clone(),
        healthy: Arc::new(AtomicBool::new(true)),
    };
    let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];

    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 10)],
        DeviceSource::Prebuilt(devices),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    // Let a few scans run so we're stopping a live loop, not a cold one.
    tokio::time::sleep(Duration::from_millis(40)).await;

    // The whole drain must finish well within the supervisor budget;
    // the timeout also keeps a regression from hanging the suite.
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joined the scan thread within 5s");

    assert!(
        failsafe_called.load(Ordering::Relaxed),
        "failsafe must run on a clean stop"
    );
    assert!(
        shutdown_called.load(Ordering::Relaxed),
        "device shutdown must run on a clean stop"
    );
    assert!(
        order_ok.load(Ordering::Relaxed),
        "failsafe must precede device shutdown so zeroed outputs flush before the join"
    );
}

/// Repro device for the scan-thread panic path. `is_healthy` runs every
/// round inside the `catch_unwind`ed loop, so arming `loop_panic` is a
/// scan-loop panic; `failsafe_panics` models an adapter whose failsafe
/// itself panics (e.g. an `.expect` on a poisoned lock).
struct PanicDevice {
    name: String,
    loop_panic: Arc<AtomicBool>,
    failsafe_panics: bool,
    shutdown_panics: bool,
    failsafe_called: Arc<AtomicBool>,
    shutdown_called: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl IoDevice for PanicDevice {
    fn name(&self) -> &str {
        &self.name
    }
    async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
        Ok(ChannelValue::I32(0))
    }
    async fn write_channel(&mut self, _channel: &str, _value: ChannelValue) -> Result<(), IoError> {
        Ok(())
    }
    async fn enter_failsafe(&mut self) -> Result<(), IoError> {
        self.failsafe_called.store(true, Ordering::Relaxed);
        if self.failsafe_panics {
            panic!("injected failsafe panic");
        }
        Ok(())
    }
    async fn shutdown(&mut self) -> Result<(), IoError> {
        self.shutdown_called.store(true, Ordering::Relaxed);
        if self.shutdown_panics {
            panic!("injected shutdown panic");
        }
        Ok(())
    }
    fn is_healthy(&self) -> bool {
        if self.loop_panic.load(Ordering::Relaxed) {
            panic!("injected scan-loop panic");
        }
        true
    }
}

fn panic_device(
    name: &str,
    loop_panic: &Arc<AtomicBool>,
    failsafe_panics: bool,
) -> (PanicDevice, Arc<AtomicBool>, Arc<AtomicBool>) {
    let failsafe_called = Arc::new(AtomicBool::new(false));
    let shutdown_called = Arc::new(AtomicBool::new(false));
    (
        PanicDevice {
            name: name.into(),
            loop_panic: loop_panic.clone(),
            failsafe_panics,
            shutdown_panics: false,
            failsafe_called: failsafe_called.clone(),
            shutdown_called: shutdown_called.clone(),
        },
        failsafe_called,
        shutdown_called,
    )
}

/// Run `devices` until `armed` flips, then wait for the fault the panic
/// must leave behind. Returns the handle (still joinable).
async fn run_until_loop_panic(
    devices: Vec<Box<dyn IoDevice>>,
    armed: &Arc<AtomicBool>,
) -> (ProgramHandle, Option<String>) {
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 5)],
        DeviceSource::Prebuilt(devices),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    armed.store(true, Ordering::Relaxed);
    let fault = tokio::time::timeout(
        Duration::from_secs(3),
        handle.fault_watch().wait_for(|f| f.is_some()),
    )
    .await
    .ok()
    .and_then(|r| r.ok().and_then(|f| f.clone()));
    (handle, fault)
}

/// COVERAGE GAP 1: nothing in the suite ever panics the scan loop, so
/// "a panic still fails every device safe and is reported as a fault"
/// was only ever read off the code. This runs it.
#[tokio::test]
async fn a_scan_loop_panic_still_fails_every_device_safe_and_records_the_fault() {
    let armed = Arc::new(AtomicBool::new(false));
    let (a, a_fs, a_sd) = panic_device("a", &armed, false);
    let (b, b_fs, b_sd) = panic_device("b", &Arc::new(AtomicBool::new(false)), false);
    let (handle, fault) = run_until_loop_panic(vec![Box::new(a), Box::new(b)], &armed).await;

    let fault = fault.expect("a scan-loop panic must be recorded as a fault");
    assert!(
        fault.contains("scan loop panicked") && fault.contains("injected scan-loop panic"),
        "{fault}"
    );
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("joined");
    for (what, flag) in [
        ("a failsafe", &a_fs),
        ("a shutdown", &a_sd),
        ("b failsafe", &b_fs),
        ("b shutdown", &b_sd),
    ] {
        assert!(
            flag.load(Ordering::Relaxed),
            "{what} must run after a panic"
        );
    }
}

#[test]
fn the_closing_log_line_is_clean_only_when_nothing_failed() {
    use ScanEnd::*;
    let quiet = ReconnectEnd::default();
    let late_failure = ReconnectEnd {
        failed: 1,
        unconfirmed: false,
    };
    let in_flight = ReconnectEnd {
        failed: 0,
        unconfirmed: true,
    };
    for (panicked, faulted, fs, sd, reconnect, want) in [
        (false, false, 0, 0, &quiet, Clean),
        (false, false, 1, 0, &quiet, StoppedButDevicesFailed),
        (false, false, 0, 2, &quiet, StoppedButDevicesFailed),
        // A late-connecting device's failed cleanup, or a panicked
        // worker, is a device failure too — not a clean exit.
        (false, false, 0, 0, &late_failure, StoppedButDevicesFailed),
        // Still mid-connect: neither clean nor a known failure.
        (false, false, 0, 0, &in_flight, ReconnectUnconfirmed),
        (false, false, 1, 0, &in_flight, StoppedButDevicesFailed),
        (false, true, 0, 0, &quiet, Fault),
        (false, true, 3, 3, &late_failure, Fault),
        (false, true, 0, 0, &in_flight, Fault),
        (true, false, 0, 0, &quiet, Panicked),
        (true, true, 5, 5, &late_failure, Panicked),
    ] {
        assert_eq!(
            classify_scan_end(panicked, faulted, fs, sd, reconnect),
            want,
            "panicked={panicked} faulted={faulted} failsafe_failed={fs} \
             shutdown_failed={sd} reconnect={reconnect:?}"
        );
    }
}

/// Join `thread` if it ends within `limit`; otherwise hand the un-joined
/// handle back. It polls `is_finished` and joins only once that is true,
/// so the join returns at once and a thread that never exits cannot hang
/// the runtime. (`spawn_blocking(thread.join())` under a timeout does not
/// have that property: the timeout abandons the future but not the blocking
/// task, and dropping the runtime then waits for it forever.)
async fn join_within<T>(
    thread: std::thread::JoinHandle<T>,
    limit: Duration,
) -> Result<std::thread::Result<T>, std::thread::JoinHandle<T>> {
    let deadline = Instant::now() + limit;
    while !thread.is_finished() {
        if Instant::now() >= deadline {
            return Err(thread);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(thread.join())
}

/// Join the scan thread itself. `ProgramHandle::shutdown` swallows the
/// join error (it only logs it), so a test that waits on `shutdown` alone
/// cannot tell a thread that finished its pass from one that unwound out
/// of it — nor that it finished at all, if the result is dropped. A thread
/// that does not exit within 5 s fails the test instead of hanging it.
async fn join_scan_thread(handle: &ProgramHandle) -> std::thread::Result<()> {
    let thread = handle
        .control
        .thread
        .lock()
        .unwrap()
        .take()
        .expect("the scan thread handle is still held");
    match join_within(thread, Duration::from_secs(5)).await {
        Ok(joined) => joined,
        Err(_still_running) => panic!("the scan thread must exit within 5s"),
    }
}

#[tokio::test]
async fn join_within_returns_the_result_of_a_thread_that_ends() {
    let quick = std::thread::spawn(|| std::thread::sleep(Duration::from_millis(30)));
    let joined = join_within(quick, Duration::from_secs(5))
        .await
        .expect("a thread that ends in time is joined");
    assert!(joined.is_ok());

    let panicking = std::thread::Builder::new()
        .spawn(|| panic!("injected thread panic"))
        .unwrap();
    let joined = join_within(panicking, Duration::from_secs(5))
        .await
        .expect("a thread that panics is still joined");
    assert_eq!(
        panic_message(joined.expect_err("it panicked").as_ref()),
        "injected thread panic"
    );
}

/// The point of the helper: a thread that never exits gives up at the
/// limit and returns the handle, rather than waiting on it.
#[tokio::test]
async fn join_within_gives_up_on_a_thread_that_never_exits() {
    let (release, parked) = std::sync::mpsc::channel::<()>();
    let stuck = std::thread::spawn(move || {
        let _ = parked.recv();
    });
    let started = Instant::now();
    let stuck = join_within(stuck, Duration::from_millis(150))
        .await
        .expect_err("a parked thread is not joined");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "gave up promptly, took {:?}",
        started.elapsed()
    );

    release.send(()).unwrap();
    stuck.join().expect("the parked thread ends once released");
}

/// The post-panic failsafe pass runs OUTSIDE the loop's `catch_unwind`,
/// so each device's call is isolated: one adapter whose failsafe panics
/// must not stop the devices after it from getting `enter_failsafe` and
/// `shutdown`. The thread still ends by re-raising the ORIGINAL scan-loop
/// panic — by design, so it dies with a backtrace — and not the failsafe's.
#[tokio::test]
async fn one_devices_panicking_failsafe_must_not_skip_the_others() {
    let armed = Arc::new(AtomicBool::new(false));
    let (a, _a_fs, _a_sd) = panic_device("a", &armed, true); // panics in failsafe
    let (b, b_fs, b_sd) = panic_device("b", &Arc::new(AtomicBool::new(false)), false);
    let (handle, _fault) = run_until_loop_panic(vec![Box::new(a), Box::new(b)], &armed).await;
    let joined = join_scan_thread(&handle).await;
    let (fs, sd) = (b_fs.load(Ordering::Relaxed), b_sd.load(Ordering::Relaxed));
    assert!(
        fs && sd,
        "a's failsafe panic skipped device b: failsafe_ran={fs} shutdown_ran={sd}"
    );
    let payload = joined.expect_err("the original scan-loop panic is re-raised");
    assert_eq!(
        panic_message(payload.as_ref()),
        "injected scan-loop panic",
        "the thread must die of the scan loop's panic, not a failsafe's"
    );
}

/// Same isolation for the teardown pass: a device whose `shutdown`
/// panics must not stop the next device being shut down. As above, the
/// thread ends with the original scan-loop panic (re-raised on purpose),
/// not a clean exit.
#[tokio::test]
async fn one_devices_panicking_shutdown_must_not_skip_the_others() {
    let armed = Arc::new(AtomicBool::new(false));
    let (mut a, a_fs, _a_sd) = panic_device("a", &armed, false);
    a.shutdown_panics = true;
    let (b, b_fs, b_sd) = panic_device("b", &Arc::new(AtomicBool::new(false)), false);
    let (handle, _fault) = run_until_loop_panic(vec![Box::new(a), Box::new(b)], &armed).await;
    let joined = join_scan_thread(&handle).await;
    assert!(a_fs.load(Ordering::Relaxed), "a was driven safe first");
    assert!(
        b_fs.load(Ordering::Relaxed) && b_sd.load(Ordering::Relaxed),
        "a's shutdown panic skipped device b: failsafe_ran={} shutdown_ran={}",
        b_fs.load(Ordering::Relaxed),
        b_sd.load(Ordering::Relaxed)
    );
    let payload = joined.expect_err("the original scan-loop panic is re-raised");
    assert_eq!(
        panic_message(payload.as_ref()),
        "injected scan-loop panic",
        "the thread must die of the scan loop's panic, not a shutdown's"
    );
}

/// The path the first two do not cover: nothing is wrong with the scan
/// loop, the operator just asks it to stop, and an adapter's failsafe AND
/// shutdown both panic. Unisolated, that unwound the scan thread out of an
/// otherwise clean stop; isolated, the later device is still handled and
/// the thread exits CLEANLY, with no fault recorded.
#[tokio::test]
async fn a_requested_stop_survives_devices_that_panic_while_stopping() {
    let (mut a, a_fs, a_sd) = panic_device("a", &Arc::new(AtomicBool::new(false)), true);
    a.shutdown_panics = true;
    let (b, b_fs, b_sd) = panic_device("b", &Arc::new(AtomicBool::new(false)), false);
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 5)],
        DeviceSource::Prebuilt(vec![Box::new(a), Box::new(b)]),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(handle.fault(), None, "precondition: the loop is healthy");

    handle.stop();
    join_scan_thread(&handle)
        .await
        .expect("a clean stop must end in a clean thread exit");

    for (what, flag) in [
        ("a failsafe attempted", &a_fs),
        ("a shutdown attempted", &a_sd),
        ("b failsafe", &b_fs),
        ("b shutdown", &b_sd),
    ] {
        assert!(flag.load(Ordering::Relaxed), "{what}");
    }
    assert_eq!(
        handle.fault(),
        None,
        "a stop the operator asked for is not a fault"
    );
}

/// A device that fails its initial connect must come back through the
/// background reconnect worker: /discover flips to connected, health
/// flips true, and — the part an operator actually cares about — the
/// mapping that was parked at startup binds, so the device's register
/// value flows into the PLC variable mid-run without a restart.
#[tokio::test]
async fn background_reconnect_adopts_failed_device_and_binds_mappings() {
    use project::{
        ModbusChannel, ModbusChannelKind, ModbusConfig, ModbusDataType, ModbusTcpParams,
        ModbusTransport, ModbusWordOrder,
    };

    // Reserve a port, then close the listener → initial connect refused.
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve port");
    let addr = reserved.local_addr().expect("local addr");
    drop(reserved);

    let spec = DeviceSpec {
        name: "pm".into(),
        config: ProtocolConfig::Modbus(ModbusConfig {
            transport: ModbusTransport::Tcp(ModbusTcpParams {
                host: addr.ip().to_string(),
                port: addr.port(),
            }),
            slave_id: 1,
            poll_interval_ms: 20,
            timeout_ms: Some(200),
            reconnect_backoff_ms: None,
            inter_frame_delay_ms: None,
            max_span_gap: None,
            unhealthy_after_failures: None,
            output_refresh_ms: None,
            channels: vec![ModbusChannel {
                name: "hr0".into(),
                kind: ModbusChannelKind::HoldingRegister,
                address: 0,
                data_type: ModbusDataType::U16,
                word_order: ModbusWordOrder::HiLo,
                access: Default::default(),
                scale: None,
                bit: None,
                deadband: None,
                failsafe: None,
            }],
        }),
    };
    let mapping = Mapping {
        application: "main".into(),
        variable: "x".into(),
        direction: Direction::Input,
        device: "pm".into(),
        channel: "hr0".into(),
        unit: None,
        min: None,
        max: None,
        description: None,
    };
    // `y := x` so the input mapping's value is observable unmodified.
    let compiled = crate::compile(
        "PROGRAM main\n\
            VAR x : INT; y : INT; END_VAR\n\
            y := x;\n\
        END_PROGRAM",
    )
    .expect("program compiles");

    let handle = spawn_units_inner(
        vec![single_unit(compiled, 10)],
        DeviceSource::Specs(vec![spec]),
        vec![mapping],
        None,
        WriteGovernance::default(),
    );

    // Startup outcome: configured but down, and visibly so.
    let deadline = Instant::now() + Duration::from_secs(5);
    while handle.device_reports().is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let reports = handle.device_reports();
    assert_eq!(reports.len(), 1);
    assert!(!reports[0].connected, "no endpoint yet — connect must fail");
    assert!(
        !handle.device_health()[0].healthy,
        "failed connect must surface as unhealthy"
    );
    let mut rx = handle.subscribe();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
    let quality = snap
        .vars
        .iter()
        .find(|v| v.name == "x")
        .unwrap()
        .input
        .as_ref()
        .unwrap();
    assert!(quality.stale, "a never-connected input is not a fresh zero");
    assert_eq!(quality.device, "pm");
    assert_eq!(quality.channel, "hr0");
    assert!(snap
        .vars
        .iter()
        .find(|v| v.name == "y")
        .unwrap()
        .input
        .is_none());

    // Bring a real slave up on the reserved port with hr[0] = 42.
    let slave = iomap_modbus::DemoSlave::new();
    slave.holding_registers().lock().expect("hr")[0] = 42;
    let server = tokio::spawn(iomap_modbus::run_demo_slave(addr, slave));

    // Worker backoff is 1 s, 2 s, 4 s… — well within this budget.
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if handle.device_reports()[0].connected && handle.device_health()[0].healthy {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        handle.device_reports()[0].connected,
        "background reconnect must flip the /discover report"
    );
    assert!(
        handle.device_health()[0].healthy,
        "adopted device must go healthy"
    );

    // The parked mapping must now be live: register 42 → x → y.
    let mut rx = handle.subscribe();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = false;
    while Instant::now() < deadline && !seen {
        let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
        seen = var_value(&snap, "x") == "42"
            && snap
                .vars
                .iter()
                .find(|v| v.name == "x")
                .unwrap()
                .input
                .as_ref()
                .is_some_and(|q| !q.stale);
    }
    assert!(
        seen,
        "register value must flow through the late-bound mapping"
    );

    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
    server.abort();
}

struct UploadDevice(Arc<tokio::sync::Notify>);
#[async_trait::async_trait]
impl iocore::sdo::SdoUpload for UploadDevice {
    async fn upload(
        &self,
        address: iocore::sdo::SdoAddress,
    ) -> Result<iocore::sdo::SdoValue, iocore::sdo::SdoError> {
        self.0.notify_one();
        tokio::time::sleep(Duration::from_millis(500)).await;
        Ok(iocore::sdo::SdoValue {
            address,
            bytes: vec![42],
            unsigned: 42,
            signed: 42,
            vendor_id: 1,
            product_id: 2,
            revision: 3,
            serial: 4,
            sampled_at_unix_ms: 1,
        })
    }
}
#[async_trait::async_trait]
impl IoDevice for UploadDevice {
    fn name(&self) -> &str {
        "bus"
    }
    fn sdo_upload_handle(&self) -> Option<Arc<dyn iocore::sdo::SdoUpload>> {
        Some(Arc::new(Self(self.0.clone())))
    }
    async fn read_channel(&mut self, _: &str) -> Result<ChannelValue, IoError> {
        Ok(ChannelValue::U16(0))
    }
    async fn write_channel(&mut self, _: &str, _: ChannelValue) -> Result<(), IoError> {
        panic!("diagnostic must not write a channel")
    }
}
#[tokio::test]
async fn sdo_upload_does_not_pause_scan_or_write_outputs() {
    let started = Arc::new(tokio::sync::Notify::new());
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 5)],
        DeviceSource::Prebuilt(vec![Box::new(UploadDevice(started.clone()))]),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    let mut snapshots = handle.subscribe();
    let caller = handle.clone();
    let address = iocore::sdo::SdoAddress {
        slave: 1,
        index: 0x2008,
        subindex: 1,
    };
    let upload = tokio::spawn(async move { caller.sdo_upload("bus", address).await });
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    let before = snapshots.recv().await.unwrap();
    let after = tokio::time::timeout(Duration::from_millis(300), snapshots.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        !upload.is_finished(),
        "snapshot must advance while upload is pending"
    );
    let result = upload.await.unwrap().unwrap();
    assert_eq!(result.bytes, vec![42]);
    assert!(after.scan_count > before.scan_count);
    assert!(matches!(
        handle.sdo_upload("missing", address).await,
        Err(iocore::sdo::SdoError::NotFound(_))
    ));
    handle.shutdown().await;
}

/// The handle must mirror a device's live transport health: `true`
/// while the adapter reports healthy, `false` within a scan round of
/// the adapter flipping (cable pulled / poll loop failing), and back —
/// this is the surface /health and /status serve to operators, whose
/// only other signal is "variable values stopped changing".
#[tokio::test]
async fn device_health_mirrors_adapter_flag() {
    let (dev, healthy) = MockDevice::named("bus0");
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 5)],
        DeviceSource::Prebuilt(vec![Box::new(dev)]),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );

    // Wait for the connect pass to seed the health list.
    let deadline = Instant::now() + Duration::from_secs(2);
    while handle.device_health().is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let seeded = handle.device_health();
    assert_eq!(seeded.len(), 1, "one configured device");
    assert_eq!(seeded[0].name, "bus0");
    assert!(seeded[0].healthy, "healthy adapter seeds healthy");

    // Flip the adapter's flag; the scan loop refreshes each round.
    healthy.store(false, Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(2);
    while handle.device_health()[0].healthy && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        !handle.device_health()[0].healthy,
        "unhealthy adapter must surface through the handle"
    );

    // And recovery propagates too.
    healthy.store(true, Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !handle.device_health()[0].healthy && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(handle.device_health()[0].healthy, "recovery must surface");

    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

#[tokio::test]
async fn input_quality_latches_loss_until_a_post_recovery_input_read() {
    let (dev, healthy) = MockDevice::named("bus0");
    let compiled = crate::compile(
        "PROGRAM main VAR x: INT; local: INT; END_VAR local := local + 1; END_PROGRAM",
    )
    .unwrap();
    let handle = spawn_units_inner(
        vec![single_unit(compiled, 5)],
        DeviceSource::Prebuilt(vec![Box::new(dev)]),
        vec![Mapping {
            application: "main".into(),
            variable: "x".into(),
            direction: Direction::Input,
            device: "bus0".into(),
            channel: "input".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        }],
        None,
        WriteGovernance::default(),
    );
    let mut rx = handle.subscribe();
    let quality = |s: &VarSnapshot| {
        s.vars
            .iter()
            .find(|v| v.name == "x")
            .unwrap()
            .input
            .as_ref()
            .unwrap()
            .clone()
    };
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
    assert!(!quality(&snap).stale);
    assert!(snap
        .vars
        .iter()
        .find(|v| v.name == "local")
        .unwrap()
        .input
        .is_none());
    handle.pause();
    healthy.store(false, Ordering::Relaxed);
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
    assert!(quality(&snap).stale);
    assert!(!snap.device_health.as_ref().unwrap()[0].healthy);
    healthy.store(true, Ordering::Relaxed);
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
    assert!(snap.device_health.as_ref().unwrap()[0].healthy);
    assert!(
        quality(&snap).stale,
        "link recovery alone does not refresh a paused input"
    );
    handle.resume();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
    assert!(
        !quality(&snap).stale,
        "successful input read restores freshness"
    );
    handle.shutdown().await;
}

/// Simulate a panicking thread touching the handle's mode state.
/// `AtomicMode` is lock-free so a panicking caller can never poison it.
fn poison_mode(handle: &ProgramHandle) {
    let state = handle.state.clone();
    let poisoner = std::thread::spawn(move || {
        let _ = state.mode.load();
        panic!("test: panic while reading atomic mode");
    });
    assert!(poisoner.join().is_err());
}

/// Scans completed in `window`, read off the snapshot counter.
async fn scans_in(handle: &ProgramHandle, window: Duration) -> u64 {
    let mut rx = handle.subscribe();
    let first = last_snapshot_within(&mut rx, Duration::from_millis(150)).await;
    let last = last_snapshot_within(&mut rx, window).await;
    last.scan_count - first.scan_count
}

/// The failure direction of the mode lock. A poisoned lock used to read
/// as `Running` and silently swallow `pause`, so a program an operator had
/// stopped kept scanning (and writing) while the API still answered
/// success.
#[tokio::test]
async fn a_poisoned_mode_lock_still_pauses_and_reports_the_truth() {
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 5)],
        DeviceSource::Prebuilt(vec![]),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    // Negative control: the fixture scans at all.
    assert!(scans_in(&handle, Duration::from_millis(200)).await > 5);

    poison_mode(&handle);
    assert_eq!(handle.mode(), RuntimeMode::Running, "last value survives");

    handle.pause();
    assert_eq!(handle.mode(), RuntimeMode::Paused);
    tokio::time::sleep(Duration::from_millis(100)).await; // a round may be mid-flight
    assert_eq!(
        scans_in(&handle, Duration::from_millis(250)).await,
        0,
        "a pause that was acknowledged must stop the scan loop"
    );

    // The scanner may finish the first step before step() returns.
    // Measure the completed work between the two paused states.
    let timing = handle.timing();
    let completed = || timing.report().unwrap().instances[0].completed;
    let before = completed();
    handle.step(3);
    tokio::time::timeout(Duration::from_secs(1), async {
        while matches!(handle.mode(), RuntimeMode::Step { .. }) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("step request did not finish");
    assert_eq!(
        handle.mode(),
        RuntimeMode::Paused,
        "the scan loop still finishes a step on a poisoned lock"
    );
    assert_eq!(completed() - before, 3);

    handle.resume();
    assert_eq!(handle.mode(), RuntimeMode::Running);
    assert!(scans_in(&handle, Duration::from_millis(200)).await > 5);
    handle.shutdown().await;
}

/// A `pause` that arrives while a stepped tick is running must outlive that
/// tick's bookkeeping. The old code decremented from the mode it had read
/// at the top of the tick and so rewrote `Paused` as `Step`.
#[test]
fn finishing_a_step_tick_decides_from_the_mode_as_it_is_now() {
    let at = AtomicMode::new;

    let m = at(RuntimeMode::Step { remaining: 3 });
    m.finish_step(m.request());
    assert_eq!(m.load(), RuntimeMode::Step { remaining: 2 });
    m.finish_step(m.request());
    m.finish_step(m.request());
    assert_eq!(m.load(), RuntimeMode::Paused, "last step pauses");

    let m = at(RuntimeMode::Step { remaining: 3 });
    let tick = m.request();
    m.store(RuntimeMode::Paused);
    m.finish_step(tick); // pause() landed during the tick
    assert_eq!(m.load(), RuntimeMode::Paused);

    let m = at(RuntimeMode::Step { remaining: 3 });
    let tick = m.request();
    m.store(RuntimeMode::Running);
    m.finish_step(tick); // resume() landed during the tick
    assert_eq!(m.load(), RuntimeMode::Running);
}

/// Overruns short of the watchdog threshold are invisible today: the log
/// warns once per unit and then suppresses itself, and `watchdog_tripped`
/// only covers the terminal case. A runtime quietly missing every fourth
/// deadline looks identical on /status to one meeting all of them.
///
/// These counters are what make "configured 2 ms, achieving something
/// else" answerable without grepping a journal that has already rolled.
#[tokio::test]
async fn scan_overruns_are_counted_and_the_streak_clears() {
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 5)],
        DeviceSource::PrebuiltWithPausedTime(vec![]),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );

    // Negative control. Without it a fixture that overruns on its own
    // would make the assertions below pass for the wrong reason.
    wait_for_scan(&handle, |s| s.scan_count >= 40).await;
    assert_eq!(handle.scan_overruns(), 0, "an idle 5 ms unit must keep up");
    assert_eq!(handle.consecutive_scan_overruns(), 0);

    // Stay UNDER the trip threshold: this is the middle ground that had
    // no signal at all, not the latched end state.
    let injected = WATCHDOG_OVERRUN_THRESHOLD - 1;
    handle
        .inject_scan_stall(12, injected)
        .await
        .expect("inject reaches the loop");
    wait_for_scan(&handle, |_| {
        handle.scan_overruns() >= u64::from(injected) && handle.consecutive_scan_overruns() == 0
    })
    .await;
    assert_eq!(handle.scan_overruns(), u64::from(injected));
    assert!(
        !handle.watchdog_tripped(),
        "a recovered streak below the threshold must not trip"
    );

    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// The other door to "this write is not reaching the field": a device that
/// never connected at all. Its mappings are parked rather than bound, so
/// the live-device lookup finds nothing and — before this — the write came
/// back a clean success. Partial bus connectivity is an ordinary
/// operational state here (the runtime deliberately starts anyway), so
/// this is not an exotic path.
#[tokio::test]
async fn a_write_to_a_device_that_never_connected_is_undelivered_too() {
    let compiled = crate::compile(
        "PROGRAM main\n\
            VAR tick : INT := 1; stop_cmd : INT; internal : INT; END_VAR\n\
            tick := tick + 1;\n\
        END_PROGRAM",
    )
    .expect("program compiles");

    let handle = spawn_units_inner(
        vec![single_unit(compiled, 5)],
        // No devices come up at all.
        DeviceSource::Prebuilt(vec![]),
        vec![project::Mapping {
            application: "main".into(),
            variable: "stop_cmd".into(),
            direction: project::Direction::Output,
            device: "absent_bus".into(),
            channel: "coil".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        }],
        None,
        WriteGovernance::default(),
    );

    let parked = handle.write_variable("stop_cmd", 1).await.unwrap();
    assert_eq!(
        parked.value.word().unwrap(),
        1,
        "the write still applies to the VM"
    );
    assert_eq!(
        parked.undelivered_device.as_deref(),
        Some("absent_bus"),
        "a device that never connected cannot carry the value either"
    );

    // Control: no Output mapping means nothing to deliver, and the parked
    // table must not start answering for unmapped variables.
    let internal = handle.write_variable("internal", 7).await.unwrap();
    assert_eq!(internal.undelivered_device, None);

    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// The empirical claim the whole write-freshness design rests on, which
/// until now was only inferred from reading this file: on a project whose
/// task is slower than the snapshot period, the snapshot stream KEEPS
/// FLOWING while `scan_count` sits still between scans.
///
/// That shape is why a fixed staleness window was the wrong question. A
/// client watching only `scan_count` sees a counter that is frozen most of
/// the time and concludes the data is stale, when in fact the newest value
/// that exists is exactly the one it is holding. `scan_period_ms` is what
/// lets it tell that apart from a genuinely dead feed.
///
/// 600 ms rather than a realistic 5 s: the relationship under test is
/// "task interval >> snapshot period", and 600 ms exercises it in a
/// second and a half instead of half a minute.
#[tokio::test]
async fn a_slow_task_keeps_streaming_while_its_scan_count_sits_still() {
    const SLOW_MS: u64 = 600;
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), SLOW_MS)],
        DeviceSource::Prebuilt(vec![]),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    assert_eq!(
        handle.scan_period_ms(),
        SLOW_MS as u32,
        "the reported period is what a client sizes its window from"
    );

    let mut rx = handle.subscribe();
    let mut snaps: Vec<Arc<VarSnapshot>> = Vec::new();
    let until = Instant::now() + Duration::from_millis(1_500);
    while Instant::now() < until {
        let left = until - Instant::now();
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(s)) => snaps.push(s),
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            _ => break,
        }
    }
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");

    // A liveness floor, not a cadence assertion: ~13 arrive on an idle
    // machine, and the ratio below is the structural claim. Loose enough
    // that a loaded host does not turn this into a false red.
    assert!(
        snaps.len() >= 5,
        "stream went quiet: only {} snapshots",
        snaps.len()
    );
    let advances = snaps
        .windows(2)
        .filter(|w| w[1].scan_count > w[0].scan_count)
        .count();
    let frozen = snaps
        .windows(2)
        .filter(|w| w[1].scan_count == w[0].scan_count && w[1].timestamp_us > w[0].timestamp_us)
        .count();

    // The point: far more frames carry a frozen counter than a fresh scan.
    assert!(
        frozen > advances,
        "a {SLOW_MS} ms task against a {SNAPSHOT_PERIOD:?} snapshot period must \
         deliver mostly frozen-counter frames; got {frozen} frozen vs {advances} advancing"
    );
    assert!(
        advances >= 1,
        "the scan must still advance sometimes, or the fixture proves nothing"
    );
    // And those frozen frames are LIVE data, not a stalled stream: their
    // timestamps moved. Anything judging freshness on the counter alone
    // cannot tell this apart from a dead feed.
    assert!(
        frozen >= 1,
        "expected frozen-counter frames with advancing timestamps"
    );
}

/// Snapshot variable names come from the compiler's debug map verbatim,
/// and the alarm engine matches them with `==`. Anything validating an
/// alarm definition statically against ST source therefore depends on the
/// two spellings agreeing — including case. Pin it rather than assume it.
#[tokio::test]
async fn snapshot_names_match_the_declared_spelling() {
    let src = "PROGRAM main\n\
            VAR Level_SP : INT := 1; tick : INT := 1; END_VAR\n\
            tick := tick + 1;\n\
        END_PROGRAM";
    let declared: Vec<String> = crate::extract_variables(src)
        .into_iter()
        .map(|v| v.name)
        .collect();
    let handle = spawn_units_inner(
        vec![single_unit(crate::compile(src).expect("compiles"), 5)],
        DeviceSource::Prebuilt(vec![]),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    let mut rx = handle.subscribe();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(500)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");

    let in_snapshot: Vec<&str> = snap.vars.iter().map(|v| v.name.as_str()).collect();
    assert!(
        in_snapshot.contains(&"Level_SP"),
        "snapshot should carry the declared spelling; got {in_snapshot:?}"
    );
    assert!(
        declared.contains(&"Level_SP".to_string()),
        "static extraction should carry the declared spelling; got {declared:?}"
    );
}

/// `scan_count` is the MAX across units, so the fastest task is what
/// makes it move — and that is the number a client needs to size a
/// staleness window. Taking the max here (or the first unit's) would
/// hand out a window several times too wide on a mixed-cadence project.
#[tokio::test]
async fn scan_period_reports_the_fastest_unit() {
    let handle = spawn_units_inner(
        vec![
            unit("slow", trivial_program(), 5_000, 1),
            unit("fast", trivial_program(), 20, 1),
        ],
        DeviceSource::Prebuilt(vec![]),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    assert_eq!(handle.scan_period_ms(), 20);
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");

    // Normalised exactly as UnitClock is: 0 means "unspecified", which
    // the scheduler runs at the default rather than as a busy loop.
    let handle = spawn_units_inner(
        vec![unit("default", trivial_program(), 0, 1)],
        DeviceSource::Prebuilt(vec![]),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    assert_eq!(handle.scan_period_ms(), DEFAULT_SCAN_INTERVAL_MS as u32);
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// A write must be judged against the device that carries THAT
/// variable, not against the health of the device list as a whole.
///
/// An operator's Stop is a variable write. Refusing it because some
/// unrelated island dropped costs a control that would still have
/// worked, and there is no coupling declaration anywhere in the schema
/// that could honestly widen the blocked set — a device does not report
/// what it is coupled to. So the scope is the mapping, and the answer is
/// a report, not a refusal: the value lands in the VM and flushes if the
/// link returns, which beats a Stop that was never commanded.
#[tokio::test]
async fn a_write_names_only_its_own_down_device() {
    let compiled = crate::compile(
        "PROGRAM main\n\
            VAR tick : INT := 1; stop_cmd : INT; internal : INT; END_VAR\n\
            tick := tick + 1;\n\
        END_PROGRAM",
    )
    .expect("program compiles");

    let (mapped, mapped_healthy) = MockDevice::named("bus_mapped");
    let (unrelated, unrelated_healthy) = MockDevice::named("bus_unrelated");
    let handle = spawn_units_inner(
        vec![single_unit(compiled, 5)],
        DeviceSource::Prebuilt(vec![Box::new(mapped), Box::new(unrelated)]),
        vec![project::Mapping {
            application: "main".into(),
            variable: "stop_cmd".into(),
            direction: project::Direction::Output,
            device: "bus_mapped".into(),
            channel: "coil".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        }],
        None,
        WriteGovernance::default(),
    );

    let health_of = |name: &str| {
        handle
            .device_health()
            .into_iter()
            .find(|d| d.name == name)
            .map(|d| d.healthy)
    };
    let settle = |name: &'static str, want: bool| async move {
        let deadline = Instant::now() + Duration::from_secs(2);
        while health_of(name) != Some(want) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(health_of(name), Some(want), "{name} health must settle");
    };

    settle("bus_mapped", true).await;
    let delivered = handle.write_variable("stop_cmd", 1).await.unwrap();
    assert_eq!(
        delivered.undelivered_device, None,
        "healthy link warns nobody"
    );

    mapped_healthy.store(false, Ordering::Relaxed);
    settle("bus_mapped", false).await;
    let undelivered = handle.write_variable("stop_cmd", 1).await.unwrap();
    assert_eq!(
        undelivered.value.word().unwrap(),
        1,
        "an undelivered write is still applied"
    );
    assert_eq!(
        undelivered.undelivered_device.as_deref(),
        Some("bus_mapped"),
        "the operator must not read this as a plant that obeyed"
    );

    // The point of the whole change: someone else's dead bus is not a
    // reason to take this control away.
    mapped_healthy.store(true, Ordering::Relaxed);
    settle("bus_mapped", true).await;
    unrelated_healthy.store(false, Ordering::Relaxed);
    settle("bus_unrelated", false).await;
    let unaffected = handle.write_variable("stop_cmd", 1).await.unwrap();
    assert_eq!(
        unaffected.undelivered_device, None,
        "an unrelated island going down must not cost this control"
    );

    // No Output mapping means nothing to deliver — not a silent warning.
    let internal = handle.write_variable("internal", 7).await.unwrap();
    assert_eq!(internal.undelivered_device, None);

    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// F64 device channel → LREAL var → F64 device channel, verifying
/// the 64-bit lane end to end. The probe value carries more
/// precision than an f32 can hold, so any accidental trip through
/// the 32-bit path fails the exact-equality assert.
struct LrealLoopDevice {
    name: String,
    input_value: f64,
    written: Arc<std::sync::Mutex<Option<f64>>>,
}

#[async_trait::async_trait]
impl IoDevice for LrealLoopDevice {
    fn name(&self) -> &str {
        &self.name
    }
    async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
        Ok(ChannelValue::F64(self.input_value))
    }
    async fn write_channel(&mut self, _channel: &str, value: ChannelValue) -> Result<(), IoError> {
        if let ChannelValue::F64(v) = value {
            *self.written.lock().unwrap() = Some(v);
        }
        Ok(())
    }
}

#[tokio::test]
async fn lreal_mapping_round_trips_full_double_precision() {
    // Needs 64-bit mantissa: f32 would collapse the tail digits.
    let probe = 1234.5678901234567_f64;
    assert_ne!(
        probe as f32 as f64, probe,
        "probe must exceed f32 precision"
    );

    let compiled = crate::compile(
        "PROGRAM main\n\
            VAR lr_in : LREAL; lr_out : LREAL; END_VAR\n\
            lr_out := lr_in;\n\
        END_PROGRAM",
    )
    .expect("LREAL program compiles");

    let written = Arc::new(std::sync::Mutex::new(None));
    let dev = LrealLoopDevice {
        name: "mock".into(),
        input_value: probe,
        written: written.clone(),
    };
    let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
    let mappings = vec![
        project::Mapping {
            application: "main".into(),
            variable: "lr_in".into(),
            direction: project::Direction::Input,
            device: "mock".into(),
            channel: "ain".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        },
        project::Mapping {
            application: "main".into(),
            variable: "lr_out".into(),
            direction: project::Direction::Output,
            device: "mock".into(),
            channel: "aout".into(),
            unit: None,
            min: None,
            max: None,
            description: None,
        },
    ];

    let handle = spawn_units_inner(
        vec![single_unit(compiled, 10)],
        DeviceSource::Prebuilt(devices),
        mappings,
        None,
        WriteGovernance::default(),
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");

    let got = written.lock().unwrap().expect("output channel was written");
    assert_eq!(
        got, probe,
        "LREAL must cross device→VM→device without 32-bit truncation"
    );
}

/// Blows the scan deadline from inside the output phase, then counts
/// every write that still arrives after the watchdog engaged failsafe.
/// A latched watchdog must leave that count at zero — the zeros written
/// by `enter_failsafe` have to survive until the program is restarted.
struct StallingDevice {
    name: String,
    stall: Duration,
    failsafe_engaged: Arc<AtomicBool>,
    writes_after_failsafe: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl IoDevice for StallingDevice {
    fn name(&self) -> &str {
        &self.name
    }
    async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
        Ok(ChannelValue::I32(0))
    }
    async fn write_channel(&mut self, _channel: &str, _value: ChannelValue) -> Result<(), IoError> {
        // Stalling here is what makes the scan overrun its interval; it
        // also puts the counter on the exact path the guard protects.
        if !self.stall.is_zero() {
            tokio::time::sleep(self.stall).await;
        }
        if self.failsafe_engaged.load(Ordering::Relaxed) {
            self.writes_after_failsafe.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
    async fn enter_failsafe(&mut self) -> Result<(), IoError> {
        self.failsafe_engaged.store(true, Ordering::Relaxed);
        Ok(())
    }
    async fn shutdown(&mut self) -> Result<(), IoError> {
        Ok(())
    }
    fn is_healthy(&self) -> bool {
        true
    }
}

#[tokio::test(start_paused = true)]
async fn zero_stall_device_writes_complete_without_waiting_for_a_timer() {
    use futures_util::FutureExt;
    let mut device = StallingDevice {
        name: "mock".into(),
        stall: Duration::ZERO,
        failsafe_engaged: Arc::new(AtomicBool::new(false)),
        writes_after_failsafe: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    // Move off the timer wheel's millisecond boundary.
    tokio::time::advance(Duration::from_micros(500)).await;
    device
        .write_channel("aout", ChannelValue::I32(1))
        .now_or_never()
        .expect("zero delay must complete on the first poll, even with a delayed timer wake")
        .expect("write");
    device.stall = Duration::from_millis(12);
    assert!(device
        .write_channel("aout", ChannelValue::I32(2))
        .now_or_never()
        .is_none());
}

/// Regression gate: once the scan watchdog trips, the normal output
/// phase must not write again until an explicit restart. This uses
/// a local adapter and makes no statement about a physical bus.
///
/// Before the latch existed this failed by design: `enter_failsafe`
/// zeroed the output mirror exactly once, the trip flag only stopped
/// failsafe from firing a *second* time, and the very next scan pushed
/// freshly computed values straight back over the zeros. The comment
/// promised "outputs stay safe until the program is restarted"; nothing
/// in the executable path delivered it.
#[tokio::test]
async fn watchdog_trip_latches_outputs_off_until_restart() {
    let compiled = crate::compile(
        "PROGRAM main\n\
            VAR n : INT := 0; END_VAR\n\
            n := n + 1;\n\
        END_PROGRAM",
    )
    .expect("counter program compiles");

    let failsafe_engaged = Arc::new(AtomicBool::new(false));
    let writes_after_failsafe = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dev = StallingDevice {
        name: "mock".into(),
        // Comfortably over the 5 ms interval so every scan overruns and
        // the 5-in-a-row threshold is reached in well under the budget.
        stall: Duration::from_millis(12),
        failsafe_engaged: failsafe_engaged.clone(),
        writes_after_failsafe: writes_after_failsafe.clone(),
    };
    let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
    let mappings = vec![project::Mapping {
        application: "main".into(),
        variable: "n".into(),
        direction: project::Direction::Output,
        device: "mock".into(),
        channel: "aout".into(),
        unit: None,
        min: None,
        max: None,
        description: None,
    }];

    let handle = spawn_units_inner(
        vec![single_unit(compiled, 5)],
        DeviceSource::Prebuilt(devices),
        mappings,
        None,
        WriteGovernance::default(),
    );
    // ~5 stalled scans trip the watchdog; the rest of the window is the
    // part that matters — it is where a non-latching build writes again.
    tokio::time::sleep(Duration::from_millis(400)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");

    assert!(
        failsafe_engaged.load(Ordering::Relaxed),
        "watchdog must trip when every scan overruns its interval"
    );
    assert_eq!(
        writes_after_failsafe.load(Ordering::Relaxed),
        0,
        "no output may be written after the watchdog latched — the zeros \
         from enter_failsafe must hold until an explicit restart"
    );
}

/// A latched run must be distinguishable from a healthy one. After the
/// trip the VM keeps computing and `scan_count` keeps advancing, so
/// variable values alone never reveal that the bus is holding zeros —
/// the flag on the handle is the only honest signal.
#[tokio::test]
async fn watchdog_latch_surfaces_on_the_handle() {
    let compiled = crate::compile(
        "PROGRAM main\n\
            VAR n : INT := 0; END_VAR\n\
            n := n + 1;\n\
        END_PROGRAM",
    )
    .expect("counter program compiles");

    let dev = StallingDevice {
        name: "mock".into(),
        stall: Duration::from_millis(12),
        failsafe_engaged: Arc::new(AtomicBool::new(false)),
        writes_after_failsafe: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
    let mappings = vec![project::Mapping {
        application: "main".into(),
        variable: "n".into(),
        direction: project::Direction::Output,
        device: "mock".into(),
        channel: "aout".into(),
        unit: None,
        min: None,
        max: None,
        description: None,
    }];

    let handle = spawn_units_inner(
        vec![single_unit(compiled, 5)],
        DeviceSource::Prebuilt(devices),
        mappings,
        None,
        WriteGovernance::default(),
    );
    assert!(
        !handle.watchdog_tripped(),
        "a fresh run must not report a tripped watchdog"
    );

    tokio::time::sleep(Duration::from_millis(300)).await;
    let tripped = handle.watchdog_tripped();
    let reason = handle.latch_reason();

    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");

    assert!(
        tripped,
        "the latch must be visible through the handle, or a UI cannot \
         tell a latched run from a healthy one"
    );
    let reason = reason.expect("a latched run says why");
    assert!(
        reason.starts_with("scan watchdog:") && reason.contains("overruns on main"),
        "{reason}"
    );
}

/// The caller has decided the run must not drive the plant any more (the
/// runtime's alarm-supervision policy). It must land exactly like a
/// watchdog trip — devices in failsafe, no further output writes — while
/// the loop keeps scanning so the live state stays visible, the first
/// reason stands, and nothing here ever un-latches it.
#[tokio::test]
async fn latch_outputs_off_on_request_failsafes_devices_and_stops_the_output_phase() {
    let compiled = crate::compile(
        "PROGRAM main\n\
            VAR n : INT := 0; END_VAR\n\
            n := n + 1;\n\
        END_PROGRAM",
    )
    .expect("counter program compiles");
    let failsafe_engaged = Arc::new(AtomicBool::new(false));
    let writes_after_failsafe = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dev = StallingDevice {
        name: "mock".into(),
        stall: Duration::ZERO,
        failsafe_engaged: failsafe_engaged.clone(),
        writes_after_failsafe: writes_after_failsafe.clone(),
    };
    let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
    let mappings = vec![project::Mapping {
        application: "main".into(),
        variable: "n".into(),
        direction: project::Direction::Output,
        device: "mock".into(),
        channel: "aout".into(),
        unit: None,
        min: None,
        max: None,
        description: None,
    }];
    let handle = spawn_units_inner(
        vec![single_unit(compiled, 5)],
        DeviceSource::Prebuilt(devices),
        mappings,
        None,
        WriteGovernance::default(),
    );
    let mut snapshots = handle.subscribe();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!handle.watchdog_tripped(), "a healthy run is not latched");
    assert_eq!(handle.latch_reason(), None);

    let first = handle
        .latch_outputs_off("alarm supervision lost for 30 s")
        .await
        .expect("the loop answers");
    assert!(first, "this call did the latching");
    assert!(
        failsafe_engaged.load(Ordering::Relaxed),
        "devices were failsafed"
    );
    assert!(handle.watchdog_tripped(), "the one latch flag answers");
    assert_eq!(
        handle.latch_reason().as_deref(),
        Some("alarm supervision lost for 30 s")
    );

    let second = handle
        .latch_outputs_off("something else")
        .await
        .expect("the loop answers");
    assert!(!second, "already latched");
    assert_eq!(
        handle.latch_reason().as_deref(),
        Some("alarm supervision lost for 30 s"),
        "the first reason stands"
    );

    // The loop keeps scanning, and nothing more reaches the bus.
    let before = snapshots.recv().await.map(|s| s.scan_count).unwrap_or(0);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let mut after = before;
    while let Ok(s) = snapshots.try_recv() {
        after = after.max(s.scan_count);
    }
    assert!(
        after > before,
        "scans continue after the latch: {before} -> {after}"
    );
    assert_eq!(
        writes_after_failsafe.load(Ordering::Relaxed),
        0,
        "no output write may follow the failsafe"
    );

    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");
}

/// The injection primitive must trip the watchdog through the real
/// overrun path — and must be the ONLY reason it trips. The device
/// here never stalls; the first half of the test proves the run is
/// healthy on its own (the falsifiability guard: remove the inject
/// call and the second half fails), the second half proves the
/// injected stall alone reaches the latch, with outputs held off.
#[tokio::test]
async fn scan_stall_injection_trips_watchdog_through_the_real_path() {
    let compiled = crate::compile(
        "PROGRAM main\n\
            VAR n : INT := 0; END_VAR\n\
            n := n + 1;\n\
        END_PROGRAM",
    )
    .expect("counter program compiles");

    let failsafe_engaged = Arc::new(AtomicBool::new(false));
    let writes_after_failsafe = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dev = StallingDevice {
        name: "mock".into(),
        // Zero stall: the device is innocent. Only the injection may
        // blow the budget.
        stall: Duration::ZERO,
        failsafe_engaged: failsafe_engaged.clone(),
        writes_after_failsafe: writes_after_failsafe.clone(),
    };
    let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
    let mappings = vec![project::Mapping {
        application: "main".into(),
        variable: "n".into(),
        direction: project::Direction::Output,
        device: "mock".into(),
        channel: "aout".into(),
        unit: None,
        min: None,
        max: None,
        description: None,
    }];

    let handle = spawn_units_inner(
        vec![single_unit(compiled, 5)],
        DeviceSource::PrebuiltWithPausedTime(devices),
        mappings,
        None,
        WriteGovernance::default(),
    );

    // Negative control: with no injection the run must stay healthy.
    wait_for_scan(&handle, |s| s.scan_count >= 40).await;
    assert_eq!(handle.scan_overruns(), 0);
    assert!(
        !handle.watchdog_tripped(),
        "a zero-stall device must not trip the watchdog by itself — \
         if this fires, the fixture is broken and the test proves nothing"
    );

    // Inject: 12 ms stalls against a 5 ms interval, six scans — one
    // more than WATCHDOG_OVERRUN_THRESHOLD.
    handle
        .inject_scan_stall(12, WATCHDOG_OVERRUN_THRESHOLD + 1)
        .await
        .expect("inject reaches the loop");
    let safe = wait_for_scan(&handle, |_| failsafe_engaged.load(Ordering::Relaxed)).await;
    assert!(handle.watchdog_tripped());
    assert_eq!(
        handle.latch_reason(),
        Some(format!(
            "scan watchdog: {WATCHDOG_OVERRUN_THRESHOLD} consecutive overruns on main"
        )),
    );
    wait_for_scan(&handle, |s| s.scan_count >= safe.scan_count + 10).await;
    assert_eq!(
        handle.scan_overruns(),
        u64::from(WATCHDOG_OVERRUN_THRESHOLD + 1)
    );
    assert_eq!(
        writes_after_failsafe.load(Ordering::Relaxed),
        0,
        "the injected trip must latch outputs off exactly like a real one"
    );
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");
}

/// R1 regression: the injection budget is counted in TICKS, not
/// unit-scans. The watchdog counts consecutive overruns PER UNIT and
/// one stall makes every unit due in that tick late — so budgeting
/// per unit-scan drained `scans` N x faster than it produced late
/// ticks, and on a two-unit project the documented default
/// (THRESHOLD + 1) never reached the threshold. The primitive
/// silently no-opped exactly where multi-task projects live.
///
/// Falsifiability: revert the hoist (decrement inside the unit loop)
/// and this test fails while the single-unit one above still passes —
/// which is precisely how the defect hid.
#[tokio::test]
async fn scan_stall_injection_trips_a_multi_unit_project_on_the_default_budget() {
    let src = "PROGRAM main\n\
            VAR n : INT := 0; END_VAR\n\
            n := n + 1;\n\
        END_PROGRAM";
    let a = crate::compile(src).expect("counter program compiles");
    let b = crate::compile(src).expect("counter program compiles");

    let handle = spawn_units_inner(
        vec![unit("a", a, 8, 1), unit("b", b, 8, 1)],
        DeviceSource::PrebuiltWithPausedTime(Vec::new()),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );

    // Negative control: two idle units must not trip on their own,
    // or the rest of the test proves nothing.
    wait_for_scan(&handle, |s| s.scan_count >= 40).await;
    assert_eq!(handle.scan_overruns(), 0);
    assert!(
        !handle.watchdog_tripped(),
        "two idle 8ms units must not trip the watchdog by themselves"
    );

    // Exactly the documented default — what the server fills in when
    // a scenario omits `scans`.
    handle
        .inject_scan_stall(12, WATCHDOG_OVERRUN_THRESHOLD + 1)
        .await
        .expect("inject reaches the loop");
    let expected = 2 * u64::from(WATCHDOG_OVERRUN_THRESHOLD + 1);
    wait_for_scan(&handle, |_| handle.scan_overruns() >= expected).await;
    assert_eq!(handle.scan_overruns(), expected);
    let tripped = handle.watchdog_tripped();
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");
    assert!(
        tripped,
        "the default budget (THRESHOLD + 1) must trip the watchdog on a \
         two-unit project too — if this fails the budget is being spent \
         per unit-scan again"
    );
}

/// A 2 ms free-running task should average about 500 Hz on Linux.
/// Individual deadlines can be missed on a shared host.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn free_running_2ms_scan_holds_cadence_with_native_monotonic_sleep() {
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 2)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );

    let mut rx = handle.subscribe();
    let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("first snapshot in time")
        .expect("scan loop started");
    let last = last_snapshot_within(&mut rx, Duration::from_millis(600)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");

    let scans = last.scan_count - first.scan_count;
    let elapsed_us = last.timestamp_us - first.timestamp_us;
    let hz = scans as f64 * 1_000_000.0 / elapsed_us as f64;
    assert!(
        (450.0..=550.0).contains(&hz),
        "2 ms scans averaged {hz:.1} Hz"
    );
    assert!(!handle.watchdog_tripped(), "{:?}", handle.latch_reason());
}

/// R3 regression: an injected stall must not outlive a stop request.
/// The stall used to be one uninterruptible sleep, so `shutdown`
/// waited out the whole thing; with the ceiling at 1 s that is a 1 s
/// hang on every scenario teardown, and before the ceiling existed it
/// was unbounded.
#[tokio::test]
async fn shutdown_is_not_blocked_by_an_injected_stall() {
    let compiled = crate::compile(
        "PROGRAM main\n\
            VAR n : INT := 0; END_VAR\n\
            n := n + 1;\n\
        END_PROGRAM",
    )
    .expect("counter program compiles");

    let handle = spawn_units_inner(
        vec![single_unit(compiled, 5)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );

    // Ask for the maximum the clamp allows, many times over.
    handle
        .inject_scan_stall(MAX_INJECT_STALL_MS, 50)
        .await
        .expect("inject reaches the loop");
    tokio::time::sleep(Duration::from_millis(60)).await;

    let t0 = Instant::now();
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");
    let took = t0.elapsed();
    assert!(
        took < Duration::from_millis(MAX_INJECT_STALL_MS),
        "shutdown took {took:?} — a pending stall must be abandoned on \
         stop, not slept out"
    );
}

#[tokio::test]
async fn shutdown_is_idempotent() {
    let (dev, _healthy) = MockDevice::named("mock");
    let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 10)],
        DeviceSource::Prebuilt(devices),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );

    handle.shutdown().await;
    // Second call has no thread left to join; must return immediately.
    tokio::time::timeout(Duration::from_secs(1), handle.shutdown())
        .await
        .expect("second shutdown returns immediately");
}

/// Two units at different intervals: the 10 ms unit must rack up
/// notably more scans than the 50 ms unit over the same window.
/// Per-unit scan counts are observed via each program's own
/// increment-per-scan counter variable (distinct names → bare names
/// in the merged snapshot).
#[tokio::test]
async fn two_units_scan_at_their_own_intervals() {
    let fast = crate::compile(
        "PROGRAM pfast\n\
            VAR fast_count : DINT; END_VAR\n\
            fast_count := fast_count + 1;\n\
        END_PROGRAM",
    )
    .expect("fast program compiles");
    let slow = crate::compile(
        "PROGRAM pslow\n\
            VAR slow_count : DINT; END_VAR\n\
            slow_count := slow_count + 1;\n\
        END_PROGRAM",
    )
    .expect("slow program compiles");

    let handle = spawn_units_inner(
        vec![
            unit("fast_inst", fast, 10, 1),
            unit("slow_inst", slow, 50, 2),
        ],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    let mut rx = handle.subscribe();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(250)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");

    let fast_scans: i64 = var_value(&snap, "fast_count")
        .parse()
        .expect("fast_count is numeric");
    let slow_scans: i64 = var_value(&snap, "slow_count")
        .parse()
        .expect("slow_count is numeric");
    assert!(slow_scans >= 1, "slow unit must run at all: {slow_scans}");
    // Nominal ratio is 5 (10 ms vs 50 ms); CI scheduling jitter
    // eats some of it, but anything ≤ 2 means per-unit cadence is
    // broken (both units sharing one clock would give ratio 1).
    assert!(
        fast_scans > 2 * slow_scans,
        "fast unit must scan >2x more often: fast={fast_scans} slow={slow_scans}"
    );
}

/// Constant-value input device: every `read_channel` yields the same
/// i32 so routing tests can tell which unit's variable was fed.
struct ConstInputDevice {
    name: String,
    value: i32,
}

#[async_trait::async_trait]
impl IoDevice for ConstInputDevice {
    fn name(&self) -> &str {
        &self.name
    }
    async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
        Ok(ChannelValue::I32(self.value))
    }
    async fn write_channel(&mut self, _channel: &str, _value: ChannelValue) -> Result<(), IoError> {
        Ok(())
    }
}

/// `Mapping.application` routes a device channel to ONE unit: both
/// units declare a variable `x`, the mapping names instance "a", so
/// only a's x sees the bus value while b's stays at its initial 0.
/// The colliding name is read back instance-prefixed from the
/// merged snapshot.
#[tokio::test]
async fn mapping_routes_to_the_named_instance_only() {
    let prog = |name: &str| {
        crate::compile(&format!(
            "PROGRAM {name}\n\
                VAR x : INT; mirror : INT; END_VAR\n\
                mirror := x;\n\
            END_PROGRAM"
        ))
        .expect("program compiles")
    };

    let dev = ConstInputDevice {
        name: "mock".into(),
        value: 42,
    };
    let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(dev)];
    let mappings = vec![project::Mapping {
        application: "a".into(),
        variable: "x".into(),
        direction: project::Direction::Input,
        device: "mock".into(),
        channel: "ain".into(),
        unit: None,
        min: None,
        max: None,
        description: None,
    }];

    let handle = spawn_units_inner(
        vec![unit("a", prog("pa"), 10, 1), unit("b", prog("pb"), 10, 1)],
        DeviceSource::Prebuilt(devices),
        mappings,
        None,
        WriteGovernance::default(),
    );
    let mut rx = handle.subscribe();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(150)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");

    assert_eq!(
        var_value(&snap, "a.x"),
        "42",
        "instance a's x must receive the device input"
    );
    assert_eq!(
        var_value(&snap, "b.x"),
        "0",
        "instance b's x must NOT receive the device input"
    );
    // The program logic of the routed unit also saw the value.
    assert_eq!(var_value(&snap, "a.mirror"), "42");
    assert_eq!(var_value(&snap, "b.mirror"), "0");
}

/// A device that parks a two's-complement bit pattern in the unsigned
/// `U16` lane — what the EtherCAT and OPC UA adapters used to do for
/// signed 8/16-bit fields.
///
/// This test is the *consequence* half of that bug, and it is why the
/// adapter-level fix matters: the bridge's input phase converts with
/// `to_vm_bits(false)` -> `to_i32()`, which widens `U16` without sign
/// extension. A 16-bit variable hides the error, because the VM
/// truncates the slot back to 16 bits on read; anything wider does
/// not. Adapters must decode signed fields to `ChannelValue::I32`
/// (see the type-level note on `ChannelValue`).
struct RawU16Device {
    name: String,
    raw: u16,
}

#[async_trait::async_trait]
impl IoDevice for RawU16Device {
    fn name(&self) -> &str {
        &self.name
    }
    async fn read_channel(&mut self, _channel: &str) -> Result<ChannelValue, IoError> {
        Ok(ChannelValue::U16(self.raw))
    }
    async fn write_channel(&mut self, _channel: &str, _value: ChannelValue) -> Result<(), IoError> {
        Ok(())
    }
}

#[tokio::test]
async fn unsigned_lane_widens_without_a_sign() {
    let prog = crate::compile(
        "PROGRAM p\n\
            VAR narrow : INT; wide : DINT; n_mirror : INT; w_mirror : DINT; END_VAR\n\
            n_mirror := narrow;\n\
            w_mirror := wide;\n\
        END_PROGRAM",
    )
    .expect("compiles");

    // 0xFFFE is what the EtherCAT lane produces for an I16 reading -2.
    let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(RawU16Device {
        name: "ec".into(),
        raw: 0xFFFEu16,
    })];
    let m = |var: &str| project::Mapping {
        application: "p".into(),
        variable: var.into(),
        direction: project::Direction::Input,
        device: "ec".into(),
        channel: "sig".into(),
        unit: None,
        min: None,
        max: None,
        description: None,
    };
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(devices),
        vec![m("narrow"), m("wide")],
        None,
        WriteGovernance::default(),
    );
    let mut rx = handle.subscribe();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(250)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");

    // The 16-bit variable is right either way — the VM truncates the
    // slot, so the bug is invisible here. This is documented rather
    // than asserted-as-correct: it is the reason the defect survived.
    assert_eq!(var_value(&snap, "narrow"), "-2");
    assert_eq!(var_value(&snap, "n_mirror"), "-2");
    // The wide variable is where an unsigned widening shows: a `U16`
    // lane carrying 0xFFFE reads 65534 here instead of -2.
    assert_eq!(
        var_value(&snap, "wide"),
        "65534",
        "U16 is the UNSIGNED lane — widening it must not invent a sign"
    );
    assert_eq!(var_value(&snap, "w_mirror"), "65534");
}

/// The same value decoded the correct way round: on the `I32` lane
/// every variable width agrees.
///
/// This pins the assumption the adapter-side fix rests on — it is not
/// itself red without that fix, because it feeds the bridge `I32`
/// directly. The red half lives in the adapters
/// (`bits::tests::i16_negative_roundtrip`,
/// `iomap-opcua … negative_int16_tag_stays_negative`).
#[tokio::test]
async fn signed_channel_reaches_a_wide_variable_intact() {
    let prog = crate::compile(
        "PROGRAM p\n\
            VAR narrow : INT; wide : DINT; scaled : REAL; END_VAR\n\
        END_PROGRAM",
    )
    .expect("compiles");

    let devices: Vec<Box<dyn IoDevice>> = vec![Box::new(ConstInputDevice {
        name: "ec".into(),
        value: -2,
    })];
    let m = |var: &str| project::Mapping {
        application: "p".into(),
        variable: var.into(),
        direction: project::Direction::Input,
        device: "ec".into(),
        channel: "sig".into(),
        unit: None,
        min: None,
        max: None,
        description: None,
    };
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(devices),
        vec![m("narrow"), m("wide"), m("scaled")],
        None,
        WriteGovernance::default(),
    );
    let mut rx = handle.subscribe();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(250)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");

    assert_eq!(var_value(&snap, "narrow"), "-2");
    assert_eq!(
        var_value(&snap, "wide"),
        "-2",
        "the width must not change the value"
    );
    assert_eq!(var_value(&snap, "scaled"), "-2", "REAL target too");
}

/// A STRING var initialised to a literal must surface as the quoted
/// IEC value in the snapshot. Exercises the data-region read path
/// (`[max_len][cur_len][char_width][bytes…]` at the layout-table offset)
/// end to end through the per-unit snapshot buffers.
#[tokio::test]
async fn snapshot_renders_string_var_as_quoted_iec_literal() {
    let prog = crate::compile(
        "PROGRAM string_smoke\n\
            VAR operating_mode : STRING := 'STARTUP'; END_VAR\n\
        END_PROGRAM",
    )
    .expect("string program compiles");

    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    let mut rx = handle.subscribe();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(250)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown joins");

    assert_eq!(var_value(&snap, "operating_mode"), "'STARTUP'");
}

// ---- Write governance (project.toml [governance]) ----

fn governance(mode: WriteMode, rules: Vec<project::WriteRule>) -> WriteGovernance {
    WriteGovernance {
        write_mode: mode,
        rules,
    }
}

/// Allowlist mode rejects a write to any variable no rule names —
/// the write never reaches the VM, and the caller gets an explicit
/// GovernanceDenied, not a silent skip.
#[tokio::test]
async fn governance_allowlist_denies_unlisted_write() {
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![project::WriteRule {
                variable: "somebody_else".into(),
                min: None,
                max: None,
            }],
        ),
    );
    let err = handle
        .write_variable("x", 5)
        .await
        .expect_err("unlisted variable must be denied");
    // The payload names the variable AND the reason, so the HTTP
    // layers' "write to '{payload}' rejected" wrap stays specific.
    assert!(
        matches!(&err, RuntimeWriteError::GovernanceDenied(n)
            if n.starts_with("x ") && n.contains("no rule allows it")),
        "unexpected error: {err:?}"
    );
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// A listed variable writes freely inside its rule's range; outside
/// it the value is clamped to the bound and the ack echoes the
/// clamped value (REAL travels as IEEE-754 bits in the i32 slot).
#[tokio::test]
async fn governance_clamps_real_write_to_rule_range() {
    let prog = crate::compile(
        "PROGRAM main\n\
            VAR sp : REAL := 0.0; END_VAR\n\
            sp := sp + 0.0;\n\
        END_PROGRAM",
    )
    .expect("real program compiles");
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![project::WriteRule {
                variable: "sp".into(),
                min: Some((0.0).into()),
                max: Some((100.0).into()),
            }],
        ),
    );
    let bits = |f: f32| f.to_bits() as i32;
    // Inside the range: written as asked.
    let v = handle
        .write_variable("sp", bits(42.5))
        .await
        .unwrap()
        .value
        .word()
        .unwrap();
    assert_eq!(v, bits(42.5));
    // Above max: clamped to 100, and the ack says so.
    let v = handle
        .write_variable("sp", bits(150.0))
        .await
        .unwrap()
        .value
        .word()
        .unwrap();
    assert_eq!(v, bits(100.0));
    // Below min: clamped to 0.
    let v = handle
        .write_variable("sp", bits(-3.0))
        .await
        .unwrap()
        .value
        .word()
        .unwrap();
    assert_eq!(v, bits(0.0));
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// Integer variables clamp through the integer lane.
#[tokio::test]
async fn governance_clamps_int_write() {
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![project::WriteRule {
                variable: "main.x".into(), // qualified rule key also matches
                min: Some((0.0).into()),
                max: Some((10.0).into()),
            }],
        ),
    );
    let v = handle
        .write_variable("x", 99)
        .await
        .unwrap()
        .value
        .word()
        .unwrap();
    assert_eq!(v, 10);
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// Force is the debug override: it bypasses governance entirely
/// (ADR-0002) — the allowlist doesn't gate it (forcing an unlisted
/// variable succeeds) and a rule's min/max don't clamp it: forcing
/// a value OUTSIDE the rule's range pins that value unclamped,
/// while a plain write of the same value is clamped to the bound.
#[tokio::test]
async fn governance_does_not_constrain_force() {
    // `y := x` never writes x, so the forced value is observable
    // in snapshots instead of being overwritten each scan.
    let prog = crate::compile(
        "PROGRAM main\n\
            VAR x : INT; y : INT; END_VAR\n\
            y := x;\n\
        END_PROGRAM",
    )
    .expect("program compiles");
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![project::WriteRule {
                variable: "x".into(),
                min: Some((0.0).into()),
                max: Some((10.0).into()),
            }],
        ),
    );
    // Baseline: a plain write of 77 IS clamped to the rule's max.
    assert_eq!(
        handle
            .write_variable("x", 77)
            .await
            .unwrap()
            .value
            .word()
            .unwrap(),
        10
    );
    // Unlisted variable: write denied, force allowed.
    handle
        .write_variable("y", 5)
        .await
        .expect_err("y has no rule — plain write must be denied");
    assert_eq!(
        handle.force_variable("y", 5).await.unwrap().word().unwrap(),
        5
    );
    handle.unforce_variable("y").await.unwrap();
    // Force of the same out-of-range value: unclamped…
    let v = handle
        .force_variable("x", 77)
        .await
        .unwrap()
        .word()
        .unwrap();
    assert_eq!(v, 77, "force must bypass the rule's min/max");
    // …and actually pinned at 77 in the VM, not just echoed.
    let mut rx = handle.subscribe();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
    let bits = snap
        .vars
        .iter()
        .find(|v| v.name == "x")
        .expect("x in snapshot")
        .bits;
    assert_eq!(
        bits as u32 as i32, 77,
        "forced value must survive scans unclamped"
    );
    handle.unforce_variable("x").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// A degenerate rule (min > max, or a NaN bound — TOML 1.0 accepts
/// `nan`) that slipped past load validation must DENY the write,
/// never panic the scan thread (`f64::clamp` panics on exactly
/// these bounds, and a scan-thread panic kills the whole run). The
/// loop stays ALIVE: a well-ruled write on the same run still lands.
#[tokio::test]
async fn governance_degenerate_rule_denies_write_and_scan_loop_survives() {
    let prog = crate::compile(
        "PROGRAM main\n\
            VAR a : INT; b : INT; c : INT; END_VAR\n\
            c := c;\n\
        END_PROGRAM",
    )
    .expect("program compiles");
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![
                project::WriteRule {
                    variable: "a".into(),
                    min: Some((5.0).into()), // swapped-bounds typo
                    max: Some((1.0).into()),
                },
                project::WriteRule {
                    variable: "b".into(),
                    min: Some((f64::NAN).into()),
                    max: Some((10.0).into()),
                },
                project::WriteRule {
                    variable: "c".into(),
                    min: None,
                    max: None,
                },
            ],
        ),
    );
    let err = handle
        .write_variable("a", 3)
        .await
        .expect_err("swapped bounds must deny, not clamp or panic");
    assert!(
        matches!(&err, RuntimeWriteError::GovernanceDenied(n) if n.contains("valid range")),
        "unexpected error: {err:?}"
    );
    let err = handle
        .write_variable("b", 3)
        .await
        .expect_err("NaN bound must deny");
    assert!(
        matches!(&err, RuntimeWriteError::GovernanceDenied(_)),
        "unexpected error: {err:?}"
    );
    // Not Disconnected above, and this ack proves the drain still
    // runs: the denials left the scan loop alive.
    assert_eq!(
        handle
            .write_variable("c", 9)
            .await
            .unwrap()
            .value
            .word()
            .unwrap(),
        9
    );
    assert!(handle.fault().is_none(), "no fault may be recorded");
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// Writing NaN to a min/max-ruled REAL is DENIED: NaN is
/// unorderable, so it cannot be clamped, and passing it through
/// would void the envelope while the log claimed "clamped".
#[tokio::test]
async fn governance_denies_nan_write_to_ruled_real() {
    let prog = crate::compile(
        "PROGRAM main\n\
            VAR sp : REAL := 0.0; END_VAR\n\
            sp := sp + 0.0;\n\
        END_PROGRAM",
    )
    .expect("real program compiles");
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![project::WriteRule {
                variable: "sp".into(),
                min: Some((0.0).into()),
                max: Some((100.0).into()),
            }],
        ),
    );
    let err = handle
        .write_variable("sp", f32::NAN.to_bits() as i32)
        .await
        .expect_err("NaN write must be denied, not 'clamped'");
    assert!(
        matches!(&err, RuntimeWriteError::GovernanceDenied(n) if n.contains("NaN")),
        "unexpected error: {err:?}"
    );
    // Envelope intact and loop alive: a finite write still works
    // and the VM value is that write, not NaN.
    let bits = |f: f32| f.to_bits() as i32;
    assert_eq!(
        handle
            .write_variable("sp", bits(42.5))
            .await
            .unwrap()
            .value
            .word()
            .unwrap(),
        bits(42.5)
    );
    let mut rx = handle.subscribe();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
    let sp = snap
        .vars
        .iter()
        .find(|v| v.name == "sp")
        .expect("sp in snapshot");
    assert_eq!(f32::from_bits(sp.bits as u32), 42.5);
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// Fractional bounds clamp in the INTEGER domain, so the applied
/// value is always within [min, max] — `.round()` on the clamped
/// f64 would otherwise step outside (10.6 → 11, 0.4 → 0).
#[tokio::test]
async fn governance_integer_clamp_never_exceeds_fractional_bounds() {
    let handle = spawn_units_inner(
        vec![single_unit(trivial_program(), 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![project::WriteRule {
                variable: "x".into(),
                min: Some((0.4).into()),
                max: Some((10.6).into()),
            }],
        ),
    );
    // Above: floor(10.6) = 10, never 11.
    assert_eq!(
        handle
            .write_variable("x", 99)
            .await
            .unwrap()
            .value
            .word()
            .unwrap(),
        10
    );
    // Below: ceil(0.4) = 1, never 0.
    assert_eq!(
        handle
            .write_variable("x", -5)
            .await
            .unwrap()
            .value
            .word()
            .unwrap(),
        1
    );
    // Inside: untouched.
    assert_eq!(
        handle
            .write_variable("x", 5)
            .await
            .unwrap()
            .value
            .word()
            .unwrap(),
        5
    );
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// A rule range containing no integer (min 10.2 / max 10.8 on an
/// INT lane) cannot produce an in-range value — the write is
/// denied, not rounded to a value outside the declared bounds. The
/// scan loop survives the denial.
#[tokio::test]
async fn governance_denies_int_write_when_rule_range_has_no_integer() {
    let prog = crate::compile(
        "PROGRAM main\n\
            VAR x : INT; y : INT; END_VAR\n\
            y := y;\n\
        END_PROGRAM",
    )
    .expect("program compiles");
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![
                project::WriteRule {
                    variable: "x".into(),
                    min: Some((10.2).into()),
                    max: Some((10.8).into()),
                },
                project::WriteRule {
                    variable: "y".into(),
                    min: None,
                    max: None,
                },
            ],
        ),
    );
    let err = handle
        .write_variable("x", 5)
        .await
        .expect_err("empty integer range must deny");
    assert!(
        matches!(&err, RuntimeWriteError::GovernanceDenied(n) if n.contains("integer")),
        "unexpected error: {err:?}"
    );
    // Loop alive after the denial.
    assert_eq!(
        handle
            .write_variable("y", 7)
            .await
            .unwrap()
            .value
            .word()
            .unwrap(),
        7
    );
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// f64 bounds convert to f32 INWARD: the f32 nearest to 0.1 is
/// strictly ABOVE 0.1, so a max = 0.1 clamp target steps one ULP
/// down (and a min = 0.1 target stays above) — the written f32
/// never escapes the declared f64 range.
#[tokio::test]
async fn governance_real_clamp_stays_inside_f64_bounds() {
    let prog = crate::compile(
        "PROGRAM main\n\
            VAR hi_sp : REAL := 0.0; lo_sp : REAL := 0.0; END_VAR\n\
            hi_sp := hi_sp + 0.0;\n\
        END_PROGRAM",
    )
    .expect("real program compiles");
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![
                project::WriteRule {
                    variable: "hi_sp".into(),
                    min: None,
                    max: Some((0.1).into()),
                },
                project::WriteRule {
                    variable: "lo_sp".into(),
                    min: Some((0.1).into()),
                    max: None,
                },
            ],
        ),
    );
    let bits = |f: f32| f.to_bits() as i32;
    let v = handle
        .write_variable("hi_sp", bits(0.5))
        .await
        .unwrap()
        .value
        .word()
        .unwrap();
    let f = f32::from_bits(v as u32);
    assert!(
        (f as f64) <= 0.1,
        "applied value {f} escapes the declared max 0.1"
    );
    assert!((f as f64) > 0.09, "clamp target should stay near the bound");
    let v = handle
        .write_variable("lo_sp", bits(0.0))
        .await
        .unwrap()
        .value
        .word()
        .unwrap();
    let f = f32::from_bits(v as u32);
    assert!(
        (f as f64) >= 0.1,
        "applied value {f} escapes the declared min 0.1"
    );
    assert!((f as f64) < 0.11, "clamp target should stay near the bound");
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// A finite f64 bound past f32 range (e.g. `min = 1.0e39`) admits no
/// representable REAL — the conversion saturates to +inf on the far
/// side, where inward stepping can't reach. The write must be denied
/// like the integer lane's empty range, never "clamped" to literal
/// infinity; and a NEAR-side out-of-range bound (min = -1.0e39, which
/// every f32 satisfies) must keep behaving as no bound at all.
#[tokio::test]
async fn governance_denies_real_rule_beyond_f32_range() {
    let prog = crate::compile(
        "PROGRAM main\n\
            VAR far_sp : REAL := 0.0; near_sp : REAL := 0.0; END_VAR\n\
            far_sp := far_sp + 0.0;\n\
        END_PROGRAM",
    )
    .expect("real program compiles");
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![
                project::WriteRule {
                    variable: "far_sp".into(),
                    min: Some((1.0e39).into()),
                    max: None,
                },
                project::WriteRule {
                    variable: "near_sp".into(),
                    min: Some((-1.0e39).into()),
                    max: None,
                },
            ],
        ),
    );
    let bits = |f: f32| f.to_bits() as i32;
    let err = handle
        .write_variable("far_sp", bits(5.0))
        .await
        .expect_err("a rule no REAL can satisfy must deny, not clamp to inf");
    assert!(
        err.to_string().contains("no representable REAL value"),
        "unexpected denial reason: {err}"
    );
    let v = handle
        .write_variable("near_sp", bits(-5.0))
        .await
        .unwrap()
        .value
        .word()
        .unwrap();
    assert_eq!(
        f32::from_bits(v as u32),
        -5.0,
        "a lower bound below -f32::MAX admits every REAL — write passes unclamped"
    );
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// LREAL rides the integer lane, like every writer that can reach
/// governance: HTTP bodies and the northbound numeric lane send a
/// plain number, and nothing encodes LREAL as f32 bits. Governance
/// must clamp the value the writer actually sent — not a
/// reinterpretation of its bits.
#[tokio::test]
async fn governance_clamps_lreal_write_in_the_writers_encoding() {
    let prog = crate::compile(
        "PROGRAM main\n\
            VAR sp : LREAL := 0.0; END_VAR\n\
            sp := sp + 0.0;\n\
        END_PROGRAM",
    )
    .expect("lreal program compiles");
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![project::WriteRule {
                variable: "sp".into(),
                min: Some((0.0).into()),
                max: Some((100.0).into()),
            }],
        ),
    );
    // In range: passes through numerically unchanged (the f32-bits
    // decode would have read 50 as 7e-44 and "clamped" it).
    assert_eq!(
        handle
            .write_variable("sp", 50)
            .await
            .unwrap()
            .value
            .word()
            .unwrap(),
        50
    );
    // Out of range: clamped in the numeric domain the writer used.
    assert_eq!(
        handle
            .write_variable("sp", 150)
            .await
            .unwrap()
            .value
            .word()
            .unwrap(),
        100
    );
    assert_eq!(
        handle
            .write_variable("sp", -5)
            .await
            .unwrap()
            .value
            .word()
            .unwrap(),
        0
    );
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

/// The pulse reset is the runtime's own safety action, not an
/// external write: it bypasses governance, so a rule with min > 0
/// still releases the momentary command to 0 instead of silently
/// latching it at the clamp floor forever.
#[tokio::test]
async fn pulse_reset_bypasses_governance_and_still_resets_to_zero() {
    // `y := x` never writes x, so the reset's 0 persists.
    let prog = crate::compile(
        "PROGRAM main\n\
            VAR x : INT; y : INT; END_VAR\n\
            y := x;\n\
        END_PROGRAM",
    )
    .expect("program compiles");
    let handle = spawn_units_inner(
        vec![single_unit(prog, 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        governance(
            WriteMode::Allowlist,
            vec![project::WriteRule {
                variable: "x".into(),
                min: Some((1.0).into()),
                max: Some((100.0).into()),
            }],
        ),
    );
    // The operator's write itself is governed and in range.
    let v = crate::monitor::write_with_pulse(&handle, "x", 50, Some(30))
        .await
        .expect("initial pulse write");
    assert_eq!(v.value.word().unwrap(), 50);
    // A virtual-master fixture has no Output mapping for `x`, so there is
    // nothing to deliver and nothing to warn about.
    assert_eq!(v.undelivered_device, None);
    // Give the pulse task and a few scans time to land the reset.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let mut rx = handle.subscribe();
    let snap = last_snapshot_within(&mut rx, Duration::from_millis(300)).await;
    let bits = snap
        .vars
        .iter()
        .find(|v| v.name == "x")
        .expect("x in snapshot")
        .bits;
    assert_eq!(
        bits as u32 as i32, 0,
        "pulse reset must land 0 — a min = 1 rule must not latch the command"
    );
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
}

fn counting_program() -> CompiledProgram {
    crate::compile(
        "PROGRAM main\n\
            VAR x : INT; END_VAR\n\
            x := x + 1;\n\
        END_PROGRAM",
    )
    .expect("program compiles")
}

/// The fault the run records, waiting (bounded) for the scan thread to
/// record one or to exit. `None` means it exited without one — which
/// every caller reads as a clean stop.
async fn recorded_fault(handle: &ProgramHandle) -> Option<String> {
    let mut rx = handle.fault_watch();
    tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|f| f.is_some()))
        .await
        .expect("the scan thread neither faulted nor exited within 5 s")
        .ok()
        .and_then(|f| (*f).clone())
}

/// A VM whose `start()` traps never runs a scan. The run used to end
/// with no fault recorded, so the server kept reporting it as running
/// and the edge reported `fault: null`, while nothing executed.
#[tokio::test]
async fn a_vm_that_fails_to_start_records_why() {
    let mut broken = counting_program();
    // `start()` refuses a program that declares no call depth before
    // any init code runs — on every compiler version, with no
    // compiler bug needed to reach the start-failure path.
    broken.max_call_depth = 0;
    let handle = spawn_units_inner(
        vec![
            unit("a_inst", counting_program(), 10, 1),
            unit("b_inst", broken, 10, 1),
        ],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    let fault = recorded_fault(&handle)
        .await
        .expect("a VM that failed to start must be recorded as a fault");
    assert!(
        fault.contains("failed to start")
            && fault.contains("b_inst")
            && fault.contains("ZeroCallDepth"),
        "{fault}"
    );
}

#[tokio::test]
async fn a_run_with_no_units_records_why() {
    let handle = spawn_units_inner(
        Vec::new(),
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    let fault = recorded_fault(&handle)
        .await
        .expect("a run that never started must be recorded as a fault");
    assert!(fault.contains("no program units"), "{fault}");
}

/// The backstop for any exit nothing else explained: no stop request
/// and no recorded reason means a fault; a stop means none; an earlier
/// reason is kept.
#[test]
fn the_exit_guard_speaks_only_for_unexplained_exits() {
    let ended = |stopped: bool, earlier: Option<&str>| {
        let (tx, rx) = tokio::sync::watch::channel(earlier.map(String::from));
        drop(ExitGuard {
            stop: Arc::new(AtomicBool::new(stopped)),
            fault: tx,
        });
        let fault = rx.borrow().clone();
        fault
    };
    assert_eq!(
        ended(false, None).as_deref(),
        Some("scan thread exited without a stop request")
    );
    assert_eq!(ended(true, None), None);
    assert_eq!(
        ended(false, Some("VM trap in main: X")).as_deref(),
        Some("VM trap in main: X")
    );
}

/// The other side: a requested stop is not a fault.
#[tokio::test]
async fn a_stopped_run_records_no_fault() {
    let handle = spawn_units_inner(
        vec![single_unit(counting_program(), 10)],
        DeviceSource::Prebuilt(Vec::new()),
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.shutdown())
        .await
        .expect("shutdown");
    assert_eq!(recorded_fault(&handle).await, None);
}
fn synchronized_spec() -> DeviceSpec {
    let config = serde_json::from_value(serde_json::json!({
        "protocol":"ethercat", "nic":"_sim", "scan_sync":true,
        "cycle_us":50000, "dc_sync":"sync0"
    }))
    .unwrap();
    DeviceSpec {
        name: "clock".into(),
        config,
    }
}

#[test]
fn requested_scan_scheduling_fails_before_first_scan_and_is_sync_only() {
    const CHILD: &str = "IA2_TEST_SCAN_SCHEDULING_CHILD";
    if let Ok(case) = std::env::var(CHILD) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let c = counting_program();
            let sync = case != "timer";
            let h = spawn_units(
                vec![single_unit(c, 50)],
                if sync {
                    vec![synchronized_spec()]
                } else {
                    Vec::new()
                },
                Vec::new(),
                None,
                WriteGovernance::default(),
            );
            let mut snapshots = h.subscribe();
            if case == "sync" {
                let reason = recorded_fault(&h)
                    .await
                    .expect("scheduling request rejected");
                assert!(
                    reason.starts_with("synchronized PLC scheduling failed:"),
                    "{reason}"
                );
                assert!(
                    snapshots.try_recv().is_err(),
                    "scan ran after rejected scheduling request"
                );
            } else {
                tokio::time::timeout(Duration::from_secs(5), snapshots.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(*h.fault_watch().borrow(), None);
            }
            if case == "sync-rt" {
                let workers = || {
                    let mut io_workers = Vec::new();
                    for entry in std::fs::read_dir("/proc/self/task").unwrap() {
                        let path = entry.unwrap().path();
                        if std::fs::read_to_string(path.join("comm")).unwrap().trim() != "ia2-io" {
                            continue;
                        }
                        let stat = std::fs::read_to_string(path.join("stat")).unwrap();
                        // Field 41 is policy; field 3 follows the final ')' of comm.
                        let policy: u32 = stat
                            .rsplit_once(") ")
                            .unwrap()
                            .1
                            .split_whitespace()
                            .nth(38)
                            .unwrap()
                            .parse()
                            .unwrap();
                        eprintln!("I/O worker {} policy {policy}", path.display());
                        assert_eq!(policy, 0, "I/O worker inherited scan realtime scheduling");
                        io_workers.push(path);
                    }
                    io_workers.sort();
                    io_workers
                };
                let admitted = workers();
                assert_eq!(admitted.len(), 1, "one pre-admitted I/O driver");
                h.latch_outputs_off("verify worker scheduling")
                    .await
                    .unwrap();
                assert_eq!(
                    workers(),
                    admitted,
                    "latching reused the ordinary I/O thread"
                );
            }
            h.shutdown().await;
        });
        return;
    }
    // Each environment configuration gets a separate process, so parallel
    // runtime tests never observe a transient global scheduling override.
    let mut cases = vec![("sync", "invalid"), ("timer", "invalid")];
    if cfg!(target_os = "linux") && std::env::var_os("IA2_REQUIRE_RT_TEST").is_some() {
        cases.push(("sync-rt", "9"));
    }
    for (case, priority) in cases {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "runtime::tests::requested_scan_scheduling_fails_before_first_scan_and_is_sync_only", "--nocapture"])
            .env(CHILD, case)
            .env("IA2_SCAN_SYNC_RT_PRIORITY", priority)
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn synchronized_clock_rejects_ambiguous_or_mismatched_tasks_before_connect() {
    let c = crate::compile("PROGRAM main VAR n:INT; END_VAR n:=n+1; END_PROGRAM").unwrap();
    let units = vec![single_unit(c, 50)];
    assert_eq!(
        validate_scan_clock(&DeviceSource::Specs(vec![synchronized_spec()]), &units).unwrap(),
        Some(Duration::from_millis(50))
    );
    assert!(validate_scan_clock(
        &DeviceSource::Specs(vec![synchronized_spec(), synchronized_spec()]),
        &units
    )
    .is_err());
    let mut wrong = synchronized_spec();
    if let ProtocolConfig::Ethercat(c) = &mut wrong.config {
        c.cycle_us = 2000;
    }
    assert!(validate_scan_clock(&DeviceSource::Specs(vec![wrong]), &units).is_err());
}

#[tokio::test]
async fn synchronized_scan_uses_bus_ticks_and_one_late_scan_latches_without_auto_restart() {
    let c = crate::compile("PROGRAM main VAR n:DINT; END_VAR n:=n+1; END_PROGRAM").unwrap();
    let h = spawn_units(
        vec![single_unit(c, 50)],
        vec![synchronized_spec()],
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    tokio::time::sleep(Duration::from_millis(450)).await;
    let health = h.device_health();
    let cycle = health[0].cycle.as_ref().unwrap();
    assert!(cycle.consumed >= 3 && cycle.consumed <= 12, "{cycle:?}");
    assert!(cycle.fault.is_none(), "{cycle:?}");
    assert!(!h.watchdog_tripped());
    h.inject_scan_stall(150, 1).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(h.watchdog_tripped());
    let consumed = h.device_health()[0].cycle.as_ref().unwrap().consumed;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        h.device_health()[0].cycle.as_ref().unwrap().consumed,
        consumed
    );
    assert!(h.device_health()[0].cycle.as_ref().unwrap().fault.is_some());
    assert_eq!(
        h.scan_overruns(),
        0,
        "the synchronized fault is not an observation overrun"
    );
    h.shutdown().await;
}
#[tokio::test]
async fn absent_configured_clock_does_not_fall_back_to_timed_scans() {
    let c = crate::compile("PROGRAM main VAR n:INT; END_VAR n:=n+1; END_PROGRAM").unwrap();
    let mut spec = synchronized_spec();
    if let ProtocolConfig::Ethercat(cfg) = &mut spec.config {
        // A nonempty topology makes slave 42 invalid (an empty table
        // intentionally accepts arbitrary indices for legacy simulation).
        cfg.slaves.push(project::EthercatSlave {
            index: 0,
            name: "virtual".into(),
            vendor_id: 0,
            product_id: 0,
            dc_sync: None,
            init_sdo: Vec::new(),
        });
        // A local config error, never a physical NIC or network probe.
        cfg.channels.push(project::EthercatChannel {
            name: "bad".into(),
            slave_index: 42,
            direction: project::EthercatPdoDirection::RxPdo,
            pdo_index: 0x7000,
            sub_index: 0,
            bit_length: 16,
            data_type: project::EthercatDataType::U16,
            pdi_byte_offset: 0,
            pdi_bit_offset: 0,
        });
    }
    let h = spawn_units(
        vec![single_unit(c, 50)],
        vec![spec],
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    let mut fault = h.fault_watch();
    tokio::time::timeout(Duration::from_secs(5), fault.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(h.fault().unwrap().contains("refusing timer fallback"));
    h.shutdown().await;
}
#[tokio::test]
async fn synchronized_pause_and_resume_cannot_rearm_outputs() {
    let c = crate::compile("PROGRAM main VAR n:INT; END_VAR n:=n+1; END_PROGRAM").unwrap();
    let h = spawn_units(
        vec![single_unit(c, 50)],
        vec![synchronized_spec()],
        Vec::new(),
        None,
        WriteGovernance::default(),
    );
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(!h.watchdog_tripped());
    h.pause();
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert!(h.watchdog_tripped());
    let consumed = h.device_health()[0].cycle.as_ref().unwrap().consumed;
    h.resume();
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert!(h.watchdog_tripped());
    assert_eq!(
        h.device_health()[0].cycle.as_ref().unwrap().consumed,
        consumed
    );
    h.shutdown().await;
}
