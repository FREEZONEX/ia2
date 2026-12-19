//! Modbus TCP / RTU device adapter.
//!
//! The commissioning probe and runtime share one bulk read planner.
//! Reads stage into a second image. A single swap publishes each complete
//! refresh without holding the scan thread's lock during wire I/O.
//!
//! The output mailbox keeps the latest encoded command per channel.
//! Adjacent registers and coils use FC16 and FC15. Packed bits use FC22
//! where supported. Each link enforces its own turnaround delay and
//! validates write acknowledgements before counting a completed frame.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use iocore::{ChannelValue, HealthTracker, HealthTransition, IoDevice, IoError, ModbusDiagnostics};
#[cfg(target_os = "linux")]
use project::ModbusRs485;
use project::{
    ModbusAccess, ModbusChannel, ModbusChannelKind, ModbusConfig, ModbusDataBits, ModbusDataType,
    ModbusFailsafe, ModbusParity, ModbusStopBits, ModbusTransport, ModbusWordOrder,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_modbus::client::{rtu, tcp, Context};
use tokio_modbus::{ExceptionCode, Request, Response, Slave};

use tokio_serial::{
    DataBits as SerialDataBits, Parity as SerialParity, SerialStream, StopBits as SerialStopBits,
};

mod dispatch;
mod image;
mod link;
use dispatch::WriteBatch;
use image::PendingState;
use link::Link;

/// Default address gap bridged into one read span (overridable via
/// `ModbusConfig.max_span_gap`).
const DEFAULT_MAX_SPAN_GAP: u16 = 8;
/// Protocol limits per read/write request (with headroom under spec maxima
/// of 125 registers / 2000 bits).
const MAX_REGS_PER_READ: u16 = 120;
const MAX_BITS_PER_READ: u16 = 1968;
const MAX_REGS_PER_WRITE: usize = 120;
const MAX_COILS_PER_WRITE: usize = 1968;

/// Default consecutive failed mirror refreshes before the device flips
/// unhealthy (overridable via `ModbusConfig.unhealthy_after_failures`).
const DEFAULT_UNHEALTHY_AFTER_FAILURES: u32 = 3;
/// Default per-request timeout (TCP connect + every Modbus request) when
/// `ModbusConfig.timeout_ms` is unset.
const DEFAULT_TIMEOUT_MS: u32 = 1_000;
/// Default initial reconnect backoff when `reconnect_backoff_ms` is unset.
const DEFAULT_RECONNECT_BACKOFF_MS: u32 = 1_000;
/// Reconnect backoff doubles per failed attempt up to this cap.
const RECONNECT_BACKOFF_CAP: Duration = Duration::from_secs(10);

/// Per-request timeout from config (adapter default when unset).
fn request_timeout(config: &ModbusConfig) -> Duration {
    Duration::from_millis(config.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS).max(1) as u64)
}

/// Initial reconnect backoff from config (adapter default when unset).
fn initial_backoff(config: &ModbusConfig) -> Duration {
    let ms = config
        .reconnect_backoff_ms
        .unwrap_or(DEFAULT_RECONNECT_BACKOFF_MS)
        .max(10);
    Duration::from_millis(ms as u64)
}

/// Effective poll interval: TCP loops can sample down to 5 ms; RTU serial is
/// floored at 10 ms to avoid starving the UART.
fn effective_poll_interval(config: &ModbusConfig) -> Duration {
    let min_ms = match config.transport {
        ModbusTransport::Tcp(_) => 5,
        ModbusTransport::Rtu(_) => 10,
    };
    Duration::from_millis(config.poll_interval_ms.max(min_ms) as u64)
}

/// Keep the poll phase after a slow request without replaying skipped
/// reads. The period is a positive u32 count of milliseconds, so its
/// remainder in nanoseconds always fits in u64.
fn advance_poll(due: tokio::time::Instant, period: Duration) -> tokio::time::Instant {
    let now = tokio::time::Instant::now();
    let late = now.duration_since(due);
    if late < period {
        return due + period;
    }
    let offset = late.as_nanos() % period.as_nanos();
    now + (period - Duration::from_nanos(offset as u64))
}

fn unhealthy_threshold(config: &ModbusConfig) -> u32 {
    config
        .unhealthy_after_failures
        .unwrap_or(DEFAULT_UNHEALTHY_AFTER_FAILURES)
        .max(1)
}

/// Exponential reconnect backoff: starts at `initial`, doubles per
/// failed attempt, saturates at `cap`, resets on a healthy poll.
#[derive(Debug)]
struct Backoff {
    initial: Duration,
    cap: Duration,
    next: Duration,
}

impl Backoff {
    fn new(initial: Duration, cap: Duration) -> Self {
        let initial = initial.min(cap);
        Self {
            initial,
            cap,
            next: initial,
        }
    }

    fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = (self.next * 2).min(self.cap);
        delay
    }

    fn reset(&mut self) {
        self.next = self.initial;
    }
}

/// Internal transfer-failure classification.
/// - `Exception` — slave answered with a Modbus exception code (link alive).
/// - `Protocol` — invalid channel value on read or write.
/// - `Inhibited` — control interrupted work between requests.
/// - `Transport` — socket/serial error or request timeout (link dead/desynced).
#[derive(Debug)]
enum XferError {
    Exception(ExceptionCode, String),
    Inhibited,
    Protocol(String),
    Transport(String),
}

impl XferError {
    fn message(&self) -> &str {
        match self {
            Self::Exception(_, m) | Self::Protocol(m) | Self::Transport(m) => m,
            Self::Inhibited => "ordinary outputs inhibited",
        }
    }

    fn into_io(self) -> IoError {
        match self {
            Self::Exception(_, m) | Self::Protocol(m) => IoError::Protocol(m),
            Self::Inhibited => inhibited_output_error(),
            XferError::Transport(m) => IoError::Transport(m),
        }
    }
}

/// One contiguous read of `count` units starting at `start` for a
/// function-code group.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Span {
    kind: ModbusChannelKind,
    start: u16,
    count: u16,
    indices: Vec<usize>,
}

/// All supported numeric registers fit inline. The representation
/// preserves the width of a zero high word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Words {
    Single(u16),
    Pair([u16; 2]),
}

impl Words {
    fn as_slice(&self) -> &[u16] {
        match self {
            Self::Single(word) => std::slice::from_ref(word),
            Self::Pair(words) => words,
        }
    }
}

/// Compare after scaling and saturation so an unchanged command never
/// allocates a register buffer or reaches the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WireValue {
    Coil(bool),
    Regs(Words),
    Bit { bit: u8, on: bool },
}

#[derive(Debug, Clone, Copy)]
struct PendingWrite {
    index: usize,
    address: u16,
    wire: WireValue,
    epoch: u64,
}

/// High-priority lifecycle commands (Failsafe / Stop). Ordinary writes bypass
/// this channel and ride the latest-value-wins `PendingState` mailbox instead.
enum CtrlCmd {
    Failsafe {
        ack: oneshot::Sender<Result<(), IoError>>,
    },
    Stop,
}

#[derive(Debug, Default)]
struct DiagState {
    connected: bool,
    polls_healthy: bool,
    healthy: Arc<AtomicBool>,
    // Only a matching channel acknowledgement clears a wire failure. A
    // late reply cannot clear a newer value that failed local encoding.
    unconfirmed: BTreeMap<String, (u64, String)>,
    span_count: u16,
    poll_count: u64,
    poll_overruns: u64,
    last_poll_ms: f32,
    avg_rtt_ms: f32,
    max_rtt_ms: f32,
    max_poll_gap_ms: Option<f32>,
    last_good_poll: Option<Instant>,
    write_count: u64,
    transport_errors: u64,
    protocol_errors: u64,
    consecutive_failures: u32,
    last_error: Option<String>,
}

impl DiagState {
    fn update_health(&self) {
        let ready = self.connected && self.polls_healthy && self.unconfirmed.is_empty();
        self.healthy.store(ready, Ordering::Release);
    }

    fn output_result(
        &mut self,
        channels: &[ModbusChannel],
        run: &[PendingWrite],
        error: Option<&XferError>,
    ) {
        if error.is_none() {
            self.write_count = self.write_count.saturating_add(1);
            if self.unconfirmed.is_empty() {
                return;
            }
        }
        for item in run {
            let name = &channels[item.index].name;
            if self
                .unconfirmed
                .get(name)
                .is_some_and(|(epoch, _)| *epoch > item.epoch)
            {
                continue;
            }
            if let Some(e) = error {
                self.unconfirmed
                    .insert(name.clone(), (item.epoch, e.message().into()));
            } else {
                self.unconfirmed.remove(name);
            }
        }
        self.update_health();
    }

    fn snapshot(&self, coalesced_writes: u64) -> ModbusDiagnostics {
        let last_good_age_ms = self
            .last_good_poll
            .map(|t| t.elapsed().as_millis() as u64)
            .unwrap_or(0);
        ModbusDiagnostics {
            connected: self.connected,
            span_count: self.span_count,
            poll_count: self.poll_count,
            poll_overruns: self.poll_overruns,
            last_poll_ms: self.last_poll_ms,
            avg_rtt_ms: self.avg_rtt_ms,
            max_rtt_ms: self.max_rtt_ms,
            max_poll_gap_ms: self.max_poll_gap_ms,
            last_good_age_ms,
            write_count: self.write_count,
            unconfirmed_outputs: self.unconfirmed.len() as u32,
            output_error: self
                .unconfirmed
                .first_key_value()
                .map(|(name, (_, error))| format!("{name}: {error}")),
            coalesced_writes,
            transport_errors: self.transport_errors,
            protocol_errors: self.protocol_errors,
            consecutive_failures: self.consecutive_failures,
            last_error: self.last_error.clone(),
        }
    }

    fn record_poll_ok(&mut self, elapsed: Duration, budget: Duration) {
        let precise_ms = elapsed.as_secs_f32() * 1000.0;
        self.connected = true;
        self.poll_count = self.poll_count.saturating_add(1);
        self.last_poll_ms = precise_ms;
        self.max_rtt_ms = self.max_rtt_ms.max(precise_ms);
        if self.poll_count == 1 {
            self.avg_rtt_ms = precise_ms;
        } else {
            // Smooth EWMA (alpha = 0.2) for live telemetry readability.
            self.avg_rtt_ms += 0.2 * (precise_ms - self.avg_rtt_ms);
        }
        if elapsed > budget {
            self.poll_overruns = self.poll_overruns.saturating_add(1);
        }
        let now = Instant::now();
        if let Some(previous) = self.last_good_poll.replace(now) {
            let gap = now.duration_since(previous).as_secs_f32() * 1000.0;
            self.max_poll_gap_ms = Some(gap.max(self.max_poll_gap_ms.unwrap_or_default()));
        }
        self.consecutive_failures = 0;
        self.polls_healthy = true;
        self.update_health();
    }

    fn record_error(&mut self, err: &XferError, consecutive_failures: u32) {
        match err {
            XferError::Transport(_) => {
                self.transport_errors = self.transport_errors.saturating_add(1);
            }
            XferError::Inhibited => return,
            XferError::Protocol(_) | XferError::Exception(_, _) => {
                self.protocol_errors = self.protocol_errors.saturating_add(1);
            }
        }
        self.consecutive_failures = consecutive_failures;
        self.last_error = Some(err.message().to_string());
    }
}

pub struct ModbusDevice {
    name: String,
    positions: HashMap<String, usize>,
    config: Arc<ModbusConfig>,
    mirror: Arc<RwLock<Vec<ChannelValue>>>,
    healthy: Arc<AtomicBool>,
    outputs_inhibited: Arc<AtomicBool>,
    pending: Arc<Mutex<PendingState>>,
    write_notify: Arc<Notify>,
    diag: Arc<Mutex<DiagState>>,
    ctrl_tx: mpsc::Sender<CtrlCmd>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl ModbusDevice {
    pub async fn connect(name: String, config: &ModbusConfig) -> Result<Self, IoError> {
        validate_connection(&name, config)?;
        validate_modbus_channels(&name, &config.channels)?;
        let timeout = request_timeout(config);
        let mut client = Link::connect(config).await?;

        let positions = Self::positions(config);
        let config = Arc::new(config.clone());
        let max_gap = config.max_span_gap.unwrap_or(DEFAULT_MAX_SPAN_GAP);
        let mut spans = plan_spans_with_gap(&config.channels, max_gap);
        let mut staged = vec![ChannelValue::U16(0); positions.len()];
        let mirror = Arc::new(RwLock::new(staged.clone()));

        // Seed the mirror with one full poll so the first scan sees real
        // values and unreachable slaves fail connect loudly.
        let seed_started = Instant::now();
        poll_once(
            &mut client,
            &mut spans,
            &config.channels,
            &mirror,
            &mut staged,
            None,
        )
        .await
        .map_err(|e| annotate_rtu_connect_failure(&config.transport, e.into_io()))?;
        let seed = seed_started.elapsed();

        let healthy = Arc::new(AtomicBool::new(true));
        let outputs_inhibited = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(Mutex::new(PendingState::new(positions.len())));
        let write_notify = Arc::new(Notify::new());
        let diag = Arc::new(Mutex::new({
            let mut d = DiagState {
                healthy: healthy.clone(),
                connected: true,
                span_count: spans.len() as u16,
                ..Default::default()
            };
            d.record_poll_ok(seed, effective_poll_interval(&config));
            d
        }));
        let (ctrl_tx, ctrl_rx) = mpsc::channel(8);
        let task = tokio::spawn(poll_task(
            name.clone(),
            client,
            config.clone(),
            spans,
            mirror.clone(),
            staged,
            pending.clone(),
            write_notify.clone(),
            ctrl_rx,
            healthy.clone(),
            outputs_inhibited.clone(),
            diag.clone(),
        ));

        tracing::info!(
            device = %name,
            channels = positions.len(),
            poll_ms = effective_poll_interval(&config).as_millis() as u64,
            timeout_ms = timeout.as_millis() as u64,
            seed_ms = seed.as_millis() as u64,
            "modbus connected; mirror seeded"
        );

        Ok(Self {
            name,
            positions,
            config,
            mirror,
            healthy,
            outputs_inhibited,
            pending,
            write_notify,
            diag,
            ctrl_tx,
            task: Some(task),
        })
    }

    fn positions(config: &ModbusConfig) -> HashMap<String, usize> {
        config
            .channels
            .iter()
            .enumerate()
            .map(|(i, ch)| (ch.name.clone(), i))
            .collect()
    }

    fn index(&self, name: &str) -> Result<usize, IoError> {
        self.positions
            .get(name)
            .copied()
            .ok_or_else(|| IoError::UnknownChannel(name.into()))
    }
}

/// One deadline covers DNS and both address families. A failed IPv6
/// handshake can take longer than the whole Modbus timeout on Windows,
/// even when localhost has a working IPv4 station. Only the selected
/// stream is ever handed to Modbus. Losing connects are dropped in place.
async fn connect_tcp(
    host: &str,
    port: u16,
    deadline: tokio::time::Instant,
) -> std::io::Result<tokio::net::TcpStream> {
    use tokio::net::{lookup_host, TcpStream};

    let mut addresses = lookup_host((host, port)).await?.map(|mut addr| {
        // Winsock's IPv6-only client sockets reject IPv4-mapped literals.
        addr.set_ip(addr.ip().to_canonical());
        addr
    });
    let first = addresses.next().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            "host has no addresses",
        )
    })?;
    let Some(second) = addresses.next() else {
        return TcpStream::connect(first).await;
    };
    let (preferred, alternate): (Vec<_>, Vec<_>) = [first, second]
        .into_iter()
        .chain(addresses)
        .partition(|addr| addr.is_ipv4() == first.is_ipv4());
    let primary = TcpStream::connect(preferred.as_slice());
    if alternate.is_empty() {
        return primary.await;
    }

    // Stagger the second family, preserving the resolver's preference.
    // Don't wait out the head start after an immediate refusal.
    let delay = if first.ip().is_loopback() {
        Duration::from_millis(10)
    } else {
        (deadline.saturating_duration_since(tokio::time::Instant::now()) / 4)
            .clamp(Duration::from_millis(10), Duration::from_millis(250))
    };
    let fallback = TcpStream::connect(alternate.as_slice());
    tokio::pin!(primary, fallback);
    match tokio::time::timeout(delay, &mut primary).await {
        Ok(Ok(socket)) => return Ok(socket),
        Ok(Err(_)) => return fallback.await,
        Err(_) => {}
    }
    tokio::select! {
        biased;
        result = &mut primary => match result {
            Ok(socket) => Ok(socket),
            Err(_) => fallback.await,
        },
        result = &mut fallback => match result {
            Ok(socket) => Ok(socket),
            Err(_) => primary.await,
        },
    }
}

/// Open the configured transport: TCP resolves hostnames or IP literals and
/// connects within `timeout`; RTU opens the serial port and applies optional
/// Linux `TIOCSRS485` flags.
async fn establish(
    transport: &ModbusTransport,
    slave_id: u8,
    timeout: Duration,
) -> Result<Context, IoError> {
    match transport {
        ModbusTransport::Tcp(p) => {
            let host = p.host.trim();
            let host = host
                .strip_prefix('[')
                .and_then(|v| v.strip_suffix(']'))
                .unwrap_or(host);
            let deadline = tokio::time::Instant::now() + timeout;
            let stream = tokio::time::timeout_at(deadline, connect_tcp(host, p.port, deadline))
                .await
                .map_err(|_| {
                    IoError::Connect(format!(
                        "connect to {host}:{} timed out after {}ms",
                        p.port,
                        timeout.as_millis()
                    ))
                })?
                .map_err(|e| IoError::Connect(format!("connect to {host}:{}: {e}", p.port)))?;
            Ok(tcp::attach_slave(link::TcpReplies(stream), Slave(slave_id)))
        }
        ModbusTransport::Rtu(p) => {
            // A Windows engineering station can edit a Linux deployment
            // without accidentally driving its local port in another mode.
            #[cfg(windows)]
            if p.rs485.is_some() {
                return Err(IoError::Connect(
                    "transport.rs485 requires Linux RTS direction control. Windows did not open the port. For an auto-direction adapter, set RS485 direction to Off.".into(),
                ));
            }
            #[cfg(windows)]
            let port = p.port_name();
            #[cfg(not(windows))]
            let port = p.serial_device.trim();
            let builder = tokio_serial::new(port, p.baud_rate)
                .data_bits(match p.data_bits {
                    ModbusDataBits::Five => SerialDataBits::Five,
                    ModbusDataBits::Six => SerialDataBits::Six,
                    ModbusDataBits::Seven => SerialDataBits::Seven,
                    ModbusDataBits::Eight => SerialDataBits::Eight,
                })
                .parity(match p.parity {
                    ModbusParity::None => SerialParity::None,
                    ModbusParity::Even => SerialParity::Even,
                    ModbusParity::Odd => SerialParity::Odd,
                })
                .stop_bits(match p.stop_bits {
                    ModbusStopBits::One => SerialStopBits::One,
                    ModbusStopBits::Two => SerialStopBits::Two,
                })
                .timeout(timeout);
            // A slow COM driver must not block other links on the I/O thread.
            #[cfg(windows)]
            let opened = tokio::task::spawn_blocking(move || SerialStream::open(&builder))
                .await
                .map_err(|e| IoError::Connect(format!("opening serial port: {e}")))?;
            #[cfg(not(windows))]
            let opened = SerialStream::open(&builder);
            let stream = opened.map_err(|e| {
                IoError::Connect(format!(
                    "opening serial port {device}: {e}",
                    device = p.serial_device
                ))
            })?;
            #[cfg(not(windows))]
            if let Some(rs485) = &p.rs485 {
                #[cfg(target_os = "linux")]
                apply_rs485_linux(&stream, rs485).map_err(|e| {
                    IoError::Connect(format!(
                        "enabling RS485 mode on {device}: {e}",
                        device = p.serial_device
                    ))
                })?;
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = rs485;
                    tracing::warn!(
                        device = %p.serial_device,
                        "rs485 config ignored: TIOCSRS485 is Linux-only"
                    );
                }
            }
            Ok(rtu::attach_slave(stream, Slave(slave_id)))
        }
    }
}

/// `struct serial_rs485` flag bits and control-byte assembly (linux/serial.h).
#[allow(dead_code)]
mod rs485 {
    use project::ModbusRs485;

    pub const SER_RS485_ENABLED: u32 = 1 << 0;
    pub const SER_RS485_RTS_ON_SEND: u32 = 1 << 1;
    pub const SER_RS485_RTS_AFTER_SEND: u32 = 1 << 2;
    pub const SER_RS485_RX_DURING_TX: u32 = 1 << 4;

    pub fn flags(cfg: &ModbusRs485) -> u32 {
        let mut f = SER_RS485_ENABLED;
        f |= if cfg.rts_on_send {
            SER_RS485_RTS_ON_SEND
        } else {
            SER_RS485_RTS_AFTER_SEND
        };
        if cfg.rx_during_tx {
            f |= SER_RS485_RX_DURING_TX;
        }
        f
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use project::ModbusRs485;

        fn cfg(rts_on_send: bool, rx_during_tx: bool) -> ModbusRs485 {
            ModbusRs485 {
                rts_on_send,
                rx_during_tx,
                delay_rts_before_send_ms: 0,
                delay_rts_after_send_ms: 0,
            }
        }

        #[test]
        fn rts_on_send_sets_on_send_bit() {
            let f = flags(&cfg(true, false));
            assert_eq!(f, SER_RS485_ENABLED | SER_RS485_RTS_ON_SEND);
            assert_eq!(f & SER_RS485_RTS_AFTER_SEND, 0);
        }

        #[test]
        fn rts_low_sets_after_send_bit() {
            let f = flags(&cfg(false, false));
            assert_eq!(f, SER_RS485_ENABLED | SER_RS485_RTS_AFTER_SEND);
            assert_eq!(f & SER_RS485_RTS_ON_SEND, 0);
        }

        #[test]
        fn rx_during_tx_adds_its_bit() {
            let f = flags(&cfg(true, true));
            assert!(f & SER_RS485_RX_DURING_TX != 0);
            assert_eq!(
                f,
                SER_RS485_ENABLED | SER_RS485_RTS_ON_SEND | SER_RS485_RX_DURING_TX
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn apply_rs485_linux(stream: &SerialStream, cfg: &ModbusRs485) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;

    #[repr(C)]
    struct SerialRs485 {
        flags: u32,
        delay_rts_before_send: u32,
        delay_rts_after_send: u32,
        _padding: [u32; 5],
    }
    const _: () = assert!(std::mem::size_of::<SerialRs485>() == 32);
    const TIOCSRS485: libc::Ioctl = 0x542F;

    let rs = SerialRs485 {
        flags: rs485::flags(cfg),
        delay_rts_before_send: cfg.delay_rts_before_send_ms,
        delay_rts_after_send: cfg.delay_rts_after_send_ms,
        _padding: [0; 5],
    };
    // SAFETY: the fd is open for the duration of the call and `&rs` is a
    // valid, correctly-sized `struct serial_rs485` argument for TIOCSRS485.
    let rc = unsafe { libc::ioctl(stream.as_raw_fd(), TIOCSRS485, &rs) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn annotate_rtu_connect_failure(transport: &ModbusTransport, err: IoError) -> IoError {
    let rtu_without_rs485 = matches!(transport, ModbusTransport::Rtu(p) if p.rs485.is_none());
    let IoError::Transport(msg) = &err else {
        return err;
    };
    let symptom = msg.contains("timed out")
        || msg.contains("Incomplete")
        || msg.contains("CRC")
        || msg.contains("Broken pipe");
    if rtu_without_rs485 && symptom {
        #[cfg(windows)]
        return IoError::Transport(format!(
            "{msg} — the RTU port opened but there was no valid reply. Check baud, parity, slave ID and wiring. Windows needs an auto-direction adapter or driver support. The transport.rs485 setting for RTS-gated adapters requires Linux."
        ));
        #[cfg(not(windows))]
        return IoError::Transport(format!(
            "{msg} — the RTU port opened but no valid response came back. If your USB-485 \
             adapter is RTS-gated (its transmitter is driven by RTS/DE), the master never \
             drives the bus in plain serial mode: set `transport.rs485` (Linux TIOCSRS485). \
             Otherwise verify baud / parity / slave id / A-B polarity / common ground."
        ));
    }
    err
}

fn validate_connection(device: &str, config: &ModbusConfig) -> Result<(), IoError> {
    validate_layout(project::modbus_connection_issues(device, config))
}

fn validate_modbus_channels(device: &str, channels: &[ModbusChannel]) -> Result<(), IoError> {
    validate_layout(project::modbus_channel_issues(device, channels))
}

fn validate_layout(issues: Vec<project::DeviceIssue>) -> Result<(), IoError> {
    match issues.first() {
        Some(issue) => Err(IoError::Connect(format!(
            "device '{}': {}",
            issue.device, issue.message
        ))),
        None => Ok(()),
    }
}

/// Merge the channel list into bulk-read spans per function-code group using
/// the default gap bridge (`DEFAULT_MAX_SPAN_GAP`).
#[cfg(test)]
fn plan_spans(channels: &[ModbusChannel]) -> Vec<Span> {
    plan_spans_with_gap(channels, DEFAULT_MAX_SPAN_GAP)
}

fn plan_spans_with_gap(channels: &[ModbusChannel], max_gap: u16) -> Vec<Span> {
    let mut spans = Vec::new();
    for kind in [
        ModbusChannelKind::Coil,
        ModbusChannelKind::DiscreteInput,
        ModbusChannelKind::HoldingRegister,
        ModbusChannelKind::InputRegister,
    ] {
        let max = match kind {
            ModbusChannelKind::Coil | ModbusChannelKind::DiscreteInput => MAX_BITS_PER_READ,
            _ => MAX_REGS_PER_READ,
        };
        let mut points: Vec<_> = channels
            .iter()
            .enumerate()
            .filter(|(_, c)| c.kind == kind)
            .map(|(i, c)| (c.address, c.width(), i))
            .collect();
        points.sort_unstable();
        let mut current: Option<Span> = None;
        for (addr, len, index) in points {
            let addr_u32 = u32::from(addr);
            let end_u32 = addr_u32 + u32::from(len);
            match current.as_mut() {
                Some(span)
                    if addr_u32
                        <= u32::from(span.start) + u32::from(span.count) + u32::from(max_gap)
                        && end_u32 - u32::from(span.start) <= u32::from(max) =>
                {
                    let new_count = (end_u32 - u32::from(span.start)) as u16;
                    span.count = span.count.max(new_count);
                    span.indices.push(index);
                }
                _ => {
                    if let Some(done) = current.take() {
                        spans.push(done);
                    }
                    current = Some(Span {
                        kind,
                        start: addr,
                        count: len,
                        indices: vec![index],
                    });
                }
            }
        }
        if let Some(done) = current.take() {
            spans.push(done);
        }
    }
    spans
}

// Both directions use the same affine map. The validator checks finite,
// nonzero spans, including scales much smaller than the spacing at 1.0.
fn rescale(value: f64, [x0, x1]: [f64; 2], [y0, y1]: [f64; 2], clamp: bool) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let x = if clamp {
        value.clamp(x0.min(x1), x0.max(x1))
    } else {
        value
    };
    if x == x0 {
        return y0;
    }
    if x == x1 {
        return y1;
    }

    let dx = x - x0;
    let span = x1 - x0;
    let product = dx * (y1 - y0);
    // Keep ordinary integer ratios exact until the division. For extreme
    // scales normalize first to avoid overflowing or losing the product.
    let delta = if product.is_normal() {
        product / span
    } else {
        (dx / span) * (y1 - y0)
    };
    let y = y0 + delta;
    if clamp {
        y.clamp(y0.min(y1), y0.max(y1))
    } else {
        y
    }
}

fn scale_to_eng(ch: &ModbusChannel, raw: f64) -> f64 {
    ch.scale.map_or(raw, |s| {
        rescale(raw, [s.raw_min, s.raw_max], [s.eng_min, s.eng_max], s.clamp)
    })
}

fn scale_to_raw(ch: &ModbusChannel, eng: f64) -> f64 {
    ch.scale.map_or(eng, |s| {
        rescale(eng, [s.eng_min, s.eng_max], [s.raw_min, s.raw_max], s.clamp)
    })
}

fn assemble_u32(a: u16, b: u16, order: ModbusWordOrder) -> u32 {
    let hi_lo = |x: u16, y: u16| ((x as u32) << 16) | (y as u32);
    match order {
        ModbusWordOrder::HiLo => hi_lo(a, b),
        ModbusWordOrder::LoHi => hi_lo(b, a),
        ModbusWordOrder::ByteSwapHiLo => hi_lo(a.swap_bytes(), b.swap_bytes()),
        ModbusWordOrder::ByteSwapLoHi => hi_lo(b.swap_bytes(), a.swap_bytes()),
    }
}

fn split_u32(raw: u32, order: ModbusWordOrder) -> [u16; 2] {
    let (hi, lo) = ((raw >> 16) as u16, raw as u16);
    match order {
        ModbusWordOrder::HiLo => [hi, lo],
        ModbusWordOrder::LoHi => [lo, hi],
        ModbusWordOrder::ByteSwapHiLo => [hi.swap_bytes(), lo.swap_bytes()],
        ModbusWordOrder::ByteSwapLoHi => [lo.swap_bytes(), hi.swap_bytes()],
    }
}

/// Decode one channel's value out of a span's register window (applying bit
/// extraction or linear engineering scaling when configured).
fn decode_regs(ch: &ModbusChannel, regs: &[u16]) -> ChannelValue {
    if let Some(bit) = ch.bit {
        let word = regs.first().copied().unwrap_or(0);
        return ChannelValue::Bool(bit < 16 && ((word >> bit) & 1) != 0);
    }
    match ch.data_type {
        ModbusDataType::U16 => {
            let v = regs.first().copied().unwrap_or(0);
            if ch.scale.is_some() {
                ChannelValue::Real(scale_to_eng(ch, v as f64) as f32)
            } else {
                ChannelValue::U16(v)
            }
        }
        ModbusDataType::I16 => {
            let v = regs.first().copied().unwrap_or(0) as i16 as i32;
            if ch.scale.is_some() {
                ChannelValue::Real(scale_to_eng(ch, v as f64) as f32)
            } else {
                ChannelValue::I32(v)
            }
        }
        ModbusDataType::U32 | ModbusDataType::I32 | ModbusDataType::F32 => {
            let (a, b) = (
                regs.first().copied().unwrap_or(0),
                regs.get(1).copied().unwrap_or(0),
            );
            let raw = assemble_u32(a, b, ch.word_order);
            match ch.data_type {
                ModbusDataType::F32 => {
                    let f = f32::from_bits(raw);
                    if ch.scale.is_some() {
                        ChannelValue::Real(scale_to_eng(ch, f as f64) as f32)
                    } else {
                        ChannelValue::Real(f)
                    }
                }
                ModbusDataType::U32 => {
                    if ch.scale.is_some() {
                        ChannelValue::Real(scale_to_eng(ch, raw as f64) as f32)
                    } else {
                        ChannelValue::U32(raw)
                    }
                }
                ModbusDataType::I32 => {
                    let v = raw as i32;
                    if ch.scale.is_some() {
                        ChannelValue::Real(scale_to_eng(ch, v as f64) as f32)
                    } else {
                        ChannelValue::I32(v)
                    }
                }
                _ => unreachable!(),
            }
        }
    }
}

/// Encode a channel value into 1 or 2 registers with saturating clamping so
/// negative or out-of-range PID outputs never wrap modulo 65536 on the wire.
fn encode_regs(ch: &ModbusChannel, value: ChannelValue) -> Result<Words, IoError> {
    let eng = value.to_f64();
    if !eng.is_finite() {
        return Err(IoError::TypeMismatch {
            channel: ch.name.clone(),
            value,
        });
    }
    let raw_f = scale_to_raw(ch, eng);
    if !raw_f.is_finite() {
        return Err(IoError::TypeMismatch {
            channel: ch.name.clone(),
            value,
        });
    }
    Ok(match ch.data_type {
        ModbusDataType::U16 => Words::Single(raw_f.round().clamp(0.0, u16::MAX as f64) as u16),
        ModbusDataType::I16 => {
            Words::Single(raw_f.round().clamp(i16::MIN as f64, i16::MAX as f64) as i16 as u16)
        }
        ModbusDataType::U32 => {
            let raw = raw_f.round().clamp(0.0, u32::MAX as f64) as u32;
            Words::Pair(split_u32(raw, ch.word_order))
        }
        ModbusDataType::I32 => {
            let raw = raw_f.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32 as u32;
            Words::Pair(split_u32(raw, ch.word_order))
        }
        ModbusDataType::F32 => {
            let f = raw_f as f32;
            if !f.is_finite() {
                return Err(IoError::TypeMismatch {
                    channel: ch.name.clone(),
                    value,
                });
            }
            Words::Pair(split_u32(f.to_bits(), ch.word_order))
        }
    })
}

fn encode_wire(ch: &ModbusChannel, value: ChannelValue) -> Result<WireValue, IoError> {
    if !value.to_f64().is_finite() {
        return Err(IoError::TypeMismatch {
            channel: ch.name.clone(),
            value,
        });
    }
    match ch.kind {
        ModbusChannelKind::Coil => Ok(WireValue::Coil(value.to_f64() != 0.0)),
        ModbusChannelKind::HoldingRegister => {
            if let Some(bit) = ch.bit {
                if bit > 15 {
                    return Err(IoError::TypeMismatch {
                        channel: ch.name.clone(),
                        value,
                    });
                }
                Ok(WireValue::Bit {
                    bit,
                    on: value.to_f64() != 0.0,
                })
            } else {
                Ok(WireValue::Regs(encode_regs(ch, value)?))
            }
        }
        ModbusChannelKind::DiscreteInput | ModbusChannelKind::InputRegister => {
            Err(IoError::TypeMismatch {
                channel: ch.name.clone(),
                value,
            })
        }
    }
}

/// Split at address holes first. A slave with a forbidden gap between
/// two dense banks should need two requests, not one per channel. If a
/// contiguous bank is still rejected, try exact per-channel reads.
fn split_span(span: &Span, channels: &[ModbusChannel]) -> Vec<Span> {
    for exact in [false, true] {
        let mut parts = Vec::<Span>::new();
        for &i in &span.indices {
            let ch = &channels[i];
            let len = ch.width();
            if let Some(last) = parts.last_mut() {
                let offset = ch.address - last.start;
                if (exact && offset == 0 && len == last.count) || (!exact && offset <= last.count) {
                    last.count = last.count.max(offset + len);
                    last.indices.push(i);
                    continue;
                }
            }
            parts.push(Span {
                kind: span.kind,
                start: ch.address,
                count: len,
                indices: vec![i],
            });
        }
        if parts.len() > 1 {
            return parts;
        }
    }
    Vec::new()
}

enum Samples {
    Bits(Vec<bool>),
    Words(Vec<u16>),
}

impl Samples {
    fn decode(&self, offset: usize, channel: &ModbusChannel) -> Result<ChannelValue, XferError> {
        let value = match self {
            Self::Bits(bits) => ChannelValue::Bool(bits[offset]),
            Self::Words(words) => decode_regs(
                channel,
                &words[offset..offset + usize::from(channel.width())],
            ),
        };
        if !value.to_f64().is_finite() {
            return Err(XferError::Protocol(format!(
                "non-finite reading on '{}' at {:?} offset {}",
                channel.name, channel.kind, channel.address
            )));
        }
        Ok(value)
    }
}

async fn read_span(
    client: &mut Link,
    kind: ModbusChannelKind,
    start: u16,
    count: u16,
) -> Result<Samples, XferError> {
    let req = match kind {
        ModbusChannelKind::Coil => Request::ReadCoils(start, count),
        ModbusChannelKind::DiscreteInput => Request::ReadDiscreteInputs(start, count),
        ModbusChannelKind::HoldingRegister => Request::ReadHoldingRegisters(start, count),
        ModbusChannelKind::InputRegister => Request::ReadInputRegisters(start, count),
    };
    Ok(match client.request(req, None).await? {
        Response::ReadCoils(bits) | Response::ReadDiscreteInputs(bits) => Samples::Bits(bits),
        Response::ReadHoldingRegisters(words) | Response::ReadInputRegisters(words) => {
            Samples::Words(words)
        }
        _ => unreachable!("request validated the reply"),
    })
}

/// An empty channel list can still be used for station diagnostics.
/// Opening a socket or a serial port alone proves no station replied.
async fn check_station(client: &mut Link) -> Result<(), XferError> {
    match read_span(client, ModbusChannelKind::HoldingRegister, 0, 1).await {
        Ok(_) | Err(XferError::Exception(_, _)) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Shared read planner for the commissioning probe and normal polling.
/// Each index belongs to exactly one span, including at a frame boundary.
async fn read_spans(
    client: &mut Link,
    spans: &mut Vec<Span>,
    channels: &[ModbusChannel],
    control: Option<&mpsc::Receiver<CtrlCmd>>,
    mut visit: impl FnMut(&Span, Result<&Samples, &XferError>) -> Result<(), XferError>,
) -> Result<(), XferError> {
    let mut first_error = None;
    let mut index = 0;
    while index < spans.len() {
        // Finish the in-flight request so its reply cannot leak into the
        // next operation. Do not wait for a whole sparse bank to finish.
        if control.is_some_and(|rx| !rx.is_empty()) {
            return Err(XferError::Inhibited);
        }
        let span = &spans[index];
        match read_span(client, span.kind, span.start, span.count).await {
            Ok(values) => {
                if let Err(e) = visit(span, Ok(&values)) {
                    first_error.get_or_insert(e);
                }
            }
            Err(e) => {
                if matches!(
                    e,
                    XferError::Exception(
                        ExceptionCode::IllegalDataAddress | ExceptionCode::IllegalDataValue,
                        _
                    )
                ) {
                    let parts = split_span(span, channels);
                    if !parts.is_empty() {
                        tracing::debug!(kind = ?span.kind, start = span.start, count = span.count,
                            parts = parts.len(), "Modbus read rejected, splitting span");
                        spans.splice(index..=index, parts);
                        continue;
                    }
                }
                visit(span, Err(&e))?;
                if matches!(e, XferError::Transport(_)) {
                    return Err(e);
                }
                first_error.get_or_insert(e);
            }
        }
        index += 1;
    }
    first_error.map_or(Ok(()), Err)
}

/// Use two flat buffers in configuration order and a constant-time swap.
/// A failed read keeps the previous complete image: publishing only the
/// successful bank would mix different generations in a control loop.
async fn poll_once(
    client: &mut Link,
    spans: &mut Vec<Span>,
    channels: &[ModbusChannel],
    mirror: &RwLock<Vec<ChannelValue>>,
    staged: &mut Vec<ChannelValue>,
    control: Option<&mpsc::Receiver<CtrlCmd>>,
) -> Result<(), XferError> {
    if channels.is_empty() {
        return check_station(client).await;
    }
    read_spans(client, spans, channels, control, |span, result| {
        if let Ok(samples) = result {
            for &i in &span.indices {
                let ch = &channels[i];
                let offset = usize::from(ch.address - span.start);
                staged[i] = samples.decode(offset, ch)?;
            }
        }
        Ok(())
    })
    .await?;
    std::mem::swap(&mut *mirror.write().expect("mirror poisoned"), staged);
    Ok(())
}

/// The caller has checked kind and access. A two-register channel is
/// always one FC16 transaction, never two independent half-word writes.
async fn write_one(
    client: &mut Link,
    address: u16,
    wire: &WireValue,
    inhibit: Option<&AtomicBool>,
) -> Result<(), XferError> {
    let req = match wire {
        WireValue::Coil(on) => Request::WriteSingleCoil(address, *on),
        WireValue::Regs(Words::Single(word)) => Request::WriteSingleRegister(address, *word),
        WireValue::Regs(Words::Pair(words)) => {
            Request::WriteMultipleRegisters(address, words.as_slice().into())
        }
        WireValue::Bit { bit, on } => {
            let mask = 1u16 << bit;
            return client
                .masked_write(address, !mask, if *on { mask } else { 0 }, inhibit)
                .await;
        }
    };
    client.request(req, inhibit).await?;
    Ok(())
}

fn needs_stop_write(ch: &ModbusChannel) -> bool {
    ch.access == ModbusAccess::Write
        && matches!(
            ch.kind,
            ModbusChannelKind::Coil | ModbusChannelKind::HoldingRegister
        )
        && !matches!(ch.failsafe, Some(ModbusFailsafe::Hold))
}

/// Apply configured safe values to every writable channel.
///
/// Honors `ModbusFailsafe`:
/// - `None | Some(Zero)` → writes 0 (scaled/clamped if scaling is configured
///   only when `Value` is given; `Zero` writes raw 0 for legacy safety)
/// - `Some(Value { value })` → writes the configured safe engineering/raw value
/// - `Some(Hold)` → leaves the channel untouched
///
/// Continues past per-channel *protocol* errors and returns the first; a
/// *transport* error aborts the sweep so shutdown does not burn time timing
/// out on a dead link.
async fn do_failsafe(
    device: &str,
    client: &mut Link,
    channels: &[ModbusChannel],
) -> Result<(), XferError> {
    let mut first_err: Option<XferError> = None;
    for ch in channels.iter().filter(|c| needs_stop_write(c)) {
        let wire = match ch.failsafe {
            Some(ModbusFailsafe::Hold) => continue,
            Some(ModbusFailsafe::Value { value }) => {
                if !value.is_finite() {
                    first_err.get_or_insert_with(|| {
                        XferError::Protocol(format!(
                            "channel '{}' has non-finite failsafe value",
                            ch.name
                        ))
                    });
                    continue;
                }
                let cv = if ch.kind == ModbusChannelKind::Coil || ch.bit.is_some() {
                    ChannelValue::Bool(value != 0.0)
                } else {
                    ChannelValue::F64(value)
                };
                match encode_wire(ch, cv) {
                    Ok(w) => w,
                    Err(e) => {
                        let pe = XferError::Protocol(e.to_string());
                        first_err.get_or_insert(pe);
                        continue;
                    }
                }
            }
            None | Some(ModbusFailsafe::Zero) => match ch.kind {
                ModbusChannelKind::Coil => WireValue::Coil(false),
                ModbusChannelKind::HoldingRegister if ch.bit.is_some() => {
                    let bit = ch.bit.unwrap();
                    if bit > 15 {
                        first_err.get_or_insert_with(|| {
                            XferError::Protocol(format!(
                                "channel '{}' bit index {bit} out of range 0..=15",
                                ch.name
                            ))
                        });
                        continue;
                    }
                    WireValue::Bit { bit, on: false }
                }
                ModbusChannelKind::HoldingRegister => WireValue::Regs(if ch.width() == 2 {
                    Words::Pair([0, 0])
                } else {
                    Words::Single(0)
                }),
                _ => continue,
            },
        };
        match write_one(client, ch.address, &wire, None).await {
            Ok(()) => {}
            Err(e @ XferError::Transport(_)) => {
                tracing::warn!(device = %device, channel = %ch.name, error = %e.message(), "failsafe aborted: transport gone");
                return Err(e);
            }
            Err(e) => {
                tracing::warn!(device = %device, channel = %ch.name, error = %e.message(), "failsafe write failed");
                first_err.get_or_insert(e);
            }
        }
    }
    match first_err {
        Some(e) => {
            tracing::warn!(device = %device, "modbus failsafe sweep completed with rejected writes; some outputs unconfirmed");
            Err(e)
        }
        None => {
            tracing::info!(device = %device, "modbus failsafe applied");
            Ok(())
        }
    }
}

fn drop_link(
    device: &str,
    link: &mut Option<Link>,
    retry_at: &mut tokio::time::Instant,
    backoff: &mut Backoff,
    diag: &Arc<Mutex<DiagState>>,
) {
    *link = None;
    let delay = backoff.next_delay();
    *retry_at = tokio::time::Instant::now() + delay;
    if let Ok(mut d) = diag.lock() {
        d.connected = false;
        d.polls_healthy = false;
        d.update_health();
    }
    tracing::warn!(
        device = %device,
        retry_in_ms = delay.as_millis() as u64,
        "modbus transport error; connection dropped, reconnecting with backoff"
    );
}

fn note_poll_failure(device: &str, health: &mut HealthTracker, error: &str) {
    match health.record_failure() {
        HealthTransition::BecameUnhealthy => {
            tracing::error!(
                device = %device,
                consecutive_failures = health.consecutive_failures(),
                error = %error,
                "modbus device unhealthy; serving last-known values until it recovers"
            );
        }
        _ if health.is_healthy() => {
            tracing::warn!(device = %device, error = %error, "modbus poll failed; serving last-known values");
        }
        _ => {
            tracing::debug!(device = %device, error = %error, "modbus poll still failing");
        }
    }
}

/// Marks the device unhealthy when `poll_task` exits by ANY path, panic included.
struct PollTaskGuard {
    device: String,
    diag: Arc<Mutex<DiagState>>,
    healthy: Arc<AtomicBool>,
}

impl Drop for PollTaskGuard {
    fn drop(&mut self) {
        self.healthy.store(false, Ordering::Relaxed);
        if let Ok(mut diag) = self.diag.lock() {
            diag.connected = false;
            if std::thread::panicking() {
                diag.last_error = Some("Modbus poll task panicked".into());
            }
        }
        if std::thread::panicking() {
            tracing::error!(
                device = %self.device,
                "modbus poll task PANICKED — device marked unhealthy; its inputs stay \
                 frozen at the last values and its outputs are dropped"
            );
        }
    }
}

/// The connection-owning task: priority failsafe/stop, periodic mirror refresh,
/// and coalesced latest-value-wins output flushes.
#[allow(clippy::too_many_arguments)]
async fn poll_task(
    device: String,
    client: Link,
    config: Arc<ModbusConfig>,
    mut spans: Vec<Span>,
    mirror: Arc<RwLock<Vec<ChannelValue>>>,
    mut staged: Vec<ChannelValue>,
    pending: Arc<Mutex<PendingState>>,
    write_notify: Arc<Notify>,
    mut ctrl_rx: mpsc::Receiver<CtrlCmd>,
    healthy: Arc<AtomicBool>,
    outputs_inhibited: Arc<AtomicBool>,
    diag: Arc<Mutex<DiagState>>,
) {
    let _alive = PollTaskGuard {
        device: device.clone(),
        diag: diag.clone(),
        healthy: healthy.clone(),
    };
    let interval = effective_poll_interval(&config);

    let output_refresh = config
        .output_refresh_ms
        .filter(|&ms| ms > 0)
        .map(|ms| Duration::from_millis(ms as u64));
    let refresh_deadline = || output_refresh.map(|period| tokio::time::Instant::now() + period);
    let mut next_refresh = refresh_deadline();
    let mut health = HealthTracker::new(unhealthy_threshold(&config));
    let mut backoff = Backoff::new(initial_backoff(&config), RECONNECT_BACKOFF_CAP);
    let mut link = Some(client);
    let mut retry_at = tokio::time::Instant::now();
    let mut writes = WriteBatch::new(config.channels.len());
    let mut just_polled = false;
    let mut write_until = tokio::time::Instant::now();

    // connect() already ran the seed poll.
    let mut next_poll = tokio::time::Instant::now() + interval;

    loop {
        // Control stays first. If a poll overruns, a permanently ready
        // timer must not starve outputs. Conversely, never let a stream
        // of output notifications starve the next due input poll.
        enum Work {
            Control(Option<CtrlCmd>),
            Poll(tokio::time::Instant),
            Refresh,
            Write,
        }
        let prefer_write = just_polled || tokio::time::Instant::now() < write_until;
        let work = tokio::select! {
            biased;
            cmd = ctrl_rx.recv() => Work::Control(cmd),
            _ = writes.ready(&write_notify), if link.is_some() && prefer_write => Work::Write,
            timed = async {
                let Some(active) = &mut link else {
                    tokio::time::sleep_until(retry_at).await;
                    return Work::Poll(tokio::time::Instant::now());
                };
                // Choose the earlier deadline before waiting. A delayed
                // refresh must not keep overtaking an overdue input poll.
                if let Some(at) = next_refresh.filter(|at| *at <= next_poll) {
                    active.wait_until(at).await;
                    return Work::Refresh;
                }
                let due = next_poll;
                active.wait_until(due).await;
                next_poll = advance_poll(due, interval);
                Work::Poll(due)
            } => timed,
            _ = writes.ready(&write_notify), if link.is_some() && !prefer_write => Work::Write,
        };
        if !matches!(work, Work::Refresh) {
            just_polled = matches!(work, Work::Poll(_));
        }
        match work {
            Work::Control(cmd) => match cmd {
                Some(CtrlCmd::Failsafe { ack }) => {
                    // Discard any remaining queued ordinary writes before safe sweep.
                    writes.clear();
                    if let Ok(mut p) = pending.lock() {
                        p.discard();
                        p.refresh();
                    }
                    let res = match link.as_mut() {
                        Some(client) => do_failsafe(&device, client, &config.channels).await,
                        None if !config.channels.iter().any(needs_stop_write) => Ok(()),
                        None => Err(XferError::Transport(
                            "modbus connection down (reconnecting)".into(),
                        )),
                    };
                    if matches!(res, Err(XferError::Transport(_))) && link.is_some() {
                        drop_link(&device, &mut link, &mut retry_at, &mut backoff, &diag);
                    }
                    let _ = ack.send(res.map_err(XferError::into_io));
                }
                Some(CtrlCmd::Stop) | None => break,
            },
            Work::Refresh => {
                // Invalidate the deduplication cache. Only a later scan can
                // supply a new command, even after a long pause or an outage.
                next_refresh = refresh_deadline();
                if let Ok(mut p) = pending.lock() {
                    p.refresh();
                }
            }
            Work::Poll(due) => {
                let wait = due.elapsed();
                if link.is_none() {
                    match Link::connect(&config).await {
                        Ok(ctx) => {
                            tracing::info!(device = %device, "modbus transport re-established");
                            link = Some(ctx);
                            next_poll = tokio::time::Instant::now() + interval;
                            next_refresh = refresh_deadline();
                            spans = plan_spans_with_gap(
                                &config.channels,
                                config.max_span_gap.unwrap_or(DEFAULT_MAX_SPAN_GAP),
                            );
                            // Publish reconnection only with a complete poll.
                            if let Ok(mut p) = pending.lock() {
                                // Outputs may have watchdog-zeroed during outage;
                                // force next scan push (and wake any waiting dirty writes).
                                p.refresh();
                                if !p.is_empty() {
                                    write_notify.notify_one();
                                }
                            }
                        }
                        Err(e) => {
                            let delay = backoff.next_delay();
                            retry_at = tokio::time::Instant::now() + delay;
                            if let Ok(mut d) = diag.lock() {
                                d.connected = false;
                                d.last_error = Some(e.to_string());
                                d.transport_errors = d.transport_errors.saturating_add(1);
                            }
                            tracing::debug!(
                                device = %device,
                                %e,
                                retry_in_ms = delay.as_millis() as u64,
                                "modbus reconnect attempt failed"
                            );
                        }
                    }
                }

                match link.as_mut() {
                    Some(client) => {
                        let poll_started = Instant::now();
                        let res = poll_once(
                            client,
                            &mut spans,
                            &config.channels,
                            &mirror,
                            &mut staged,
                            Some(&ctrl_rx),
                        )
                        .await;
                        let elapsed = poll_started.elapsed();
                        // A slow read plan can take many periods. Allow up to
                        // one period of queued writes between such polls. If
                        // idle, poll immediately. Check control before each run.
                        write_until = tokio::time::Instant::now();
                        if elapsed >= interval {
                            write_until += interval;
                        }
                        match res {
                            Ok(()) => {
                                backoff.reset();
                                if let Ok(mut d) = diag.lock() {
                                    d.span_count = spans.len() as u16;
                                    // Include time spent behind an in-flight write in
                                    // deadline misses, but keep poll RTT independent.
                                    d.record_poll_ok(elapsed, interval.saturating_sub(wait));
                                }
                                if health.record_success() == HealthTransition::Recovered {
                                    tracing::info!(device = %device, "modbus device recovered; mirror refreshing again");
                                    if let Ok(mut p) = pending.lock() {
                                        p.refresh();
                                    }
                                }
                            }
                            Err(XferError::Inhibited) => continue,
                            Err(e) => {
                                let transport_dead = matches!(e, XferError::Transport(_));
                                note_poll_failure(&device, &mut health, e.message());
                                if let Ok(mut d) = diag.lock() {
                                    d.record_error(&e, health.consecutive_failures());
                                    d.polls_healthy &= health.is_healthy();
                                    d.update_health();
                                }
                                if transport_dead {
                                    drop_link(
                                        &device,
                                        &mut link,
                                        &mut retry_at,
                                        &mut backoff,
                                        &diag,
                                    );
                                    if let Ok(mut p) = pending.lock() {
                                        p.refresh();
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        note_poll_failure(&device, &mut health, "connection down (reconnecting)");
                        if let Ok(mut d) = diag.lock() {
                            d.connected = false;
                            d.consecutive_failures = health.consecutive_failures();
                        }
                    }
                }
            }
            Work::Write => {
                if outputs_inhibited.load(Ordering::Acquire) {
                    writes.clear();
                    if let Ok(mut p) = pending.lock() {
                        p.discard();
                    }
                    continue;
                }
                if let Some(client) = link.as_mut() {
                    let res = writes
                        .send_next(
                            &device,
                            &config.channels,
                            client,
                            &pending,
                            &outputs_inhibited,
                            &diag,
                        )
                        .await;
                    if let Err(e) = res {
                        if let Ok(mut d) = diag.lock() {
                            d.record_error(&e, health.consecutive_failures());
                        }
                        if matches!(e, XferError::Transport(_)) && link.is_some() {
                            drop_link(&device, &mut link, &mut retry_at, &mut backoff, &diag);
                        }
                    }
                }
            }
        }
    }
    tracing::debug!(device = %device, "modbus poll task exited");
}

fn inhibited_output_error() -> IoError {
    IoError::Transport("modbus ordinary outputs are inhibited".into())
}

impl Drop for ModbusDevice {
    fn drop(&mut self) {
        self.outputs_inhibited.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[async_trait]
impl IoDevice for ModbusDevice {
    fn name(&self) -> &str {
        &self.name
    }

    fn modbus_diagnostics(&self) -> Option<ModbusDiagnostics> {
        let coalesced = self.pending.lock().map(|p| p.coalesced_writes).unwrap_or(0);
        self.diag.lock().ok().map(|d| d.snapshot(coalesced))
    }

    fn process_image(&self) -> Option<&dyn iocore::ProcessImage> {
        Some(self)
    }

    async fn read_channel(&mut self, channel: &str) -> Result<ChannelValue, IoError> {
        self.read_one(channel)
    }

    async fn write_channel(&mut self, channel: &str, value: ChannelValue) -> Result<(), IoError> {
        self.queue_one(channel, value)
    }

    fn is_healthy(&self) -> bool {
        self.healthy.load(Ordering::Acquire)
    }

    fn output_available(&self, channel: &str) -> bool {
        !self.outputs_inhibited.load(Ordering::Acquire)
            && self.diag.lock().is_ok_and(|d| {
                d.connected && d.polls_healthy && !d.unconfirmed.contains_key(channel)
            })
    }

    fn inhibit_outputs(&mut self) {
        self.outputs_inhibited.store(true, Ordering::Release);
        if let Ok(mut p) = self.pending.lock() {
            p.discard();
        }
    }

    async fn enter_failsafe(&mut self) -> Result<(), IoError> {
        self.inhibit_outputs();
        let (ack, rx) = oneshot::channel();
        tokio::time::timeout(
            Duration::from_secs(2),
            self.ctrl_tx.send(CtrlCmd::Failsafe { ack }),
        )
        .await
        .map_err(|_| IoError::Transport("modbus poll task busy during failsafe".into()))?
        .map_err(|_| IoError::Transport("modbus poll task gone".into()))?;
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .map_err(|_| IoError::Transport("modbus failsafe timed out".into()))?
            .map_err(|_| IoError::Transport("modbus poll task gone".into()))?
    }

    async fn shutdown(&mut self) -> Result<(), IoError> {
        self.inhibit_outputs();
        let Some(mut task) = self.task.take() else {
            return Ok(());
        };
        // The final safe-value result is already recorded. Let a healthy
        // poller finish its current frame so the peer sees a clean close.
        // A silent peer cannot service Stop, so never wait through another
        // request timeout. In both cases join before releasing the link.
        if self.ctrl_tx.try_send(CtrlCmd::Stop).is_ok() {
            if let Ok(result) = tokio::time::timeout(Duration::from_millis(250), &mut task).await {
                return result
                    .map_err(|e| IoError::Transport(format!("Modbus poller failed: {e}")));
            }
        }
        iocore::abort_and_join(Some(task), "Modbus poller").await
    }
}

// ============================================================
//  Live one-shot Modbus probe (commissioning & word-order check)
// ============================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModbusProbeRequest {
    /// Optional ad-hoc probe target. When omitted, probes all channels
    /// declared in the device config.
    #[serde(default)]
    pub kind: Option<ModbusChannelKind>,
    #[serde(default)]
    pub address: Option<u16>,
    #[serde(default)]
    pub count: Option<u16>,
}

impl ModbusProbeRequest {
    /// A missing range intentionally selects the saved configuration. A
    /// partial range must never fall through to a different set of reads.
    pub fn checked_range(&self) -> Result<Option<(ModbusChannelKind, u16, u16)>, String> {
        match (self.kind, self.address, self.count) {
            (None, None, None) => Ok(None),
            (Some(kind), Some(address), count) => {
                let count = count.unwrap_or(1);
                let max = match kind {
                    ModbusChannelKind::Coil | ModbusChannelKind::DiscreteInput => 2000,
                    ModbusChannelKind::HoldingRegister | ModbusChannelKind::InputRegister => 125,
                };
                if !(1..=max).contains(&count) {
                    return Err(format!("{kind:?} probe count must be in 1..={max}"));
                }
                if address.checked_add(count - 1).is_none() {
                    return Err(format!(
                        "probe range {address}..+{count} exceeds 16-bit Modbus address space"
                    ));
                }
                Ok(Some((kind, address, count)))
            }
            _ => Err("a Modbus probe range requires kind and address together".into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModbusProbeDecodings {
    pub u16: u16,
    pub i16: i16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub u32_hi_lo: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub u32_lo_hi: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub f32_hi_lo: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub f32_lo_hi: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub f32_byte_swap_hi_lo: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub f32_byte_swap_lo_hi: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModbusProbeChannelResult {
    pub name: String,
    pub kind: ModbusChannelKind,
    pub address: u16,
    pub raw_hex: String,
    pub decoded: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decodings: Option<ModbusProbeDecodings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModbusProbeResult {
    pub ok: bool,
    pub rtt_ms: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub channels: Vec<ModbusProbeChannelResult>,
}

fn decodings_for(words: &[u16]) -> ModbusProbeDecodings {
    let w0 = words.first().copied().unwrap_or(0);
    let two = words.len() >= 2;
    let fin = |f: f32| f.is_finite().then_some(f);
    ModbusProbeDecodings {
        u16: w0,
        i16: w0 as i16,
        u32_hi_lo: two.then(|| assemble_u32(words[0], words[1], ModbusWordOrder::HiLo)),
        u32_lo_hi: two.then(|| assemble_u32(words[0], words[1], ModbusWordOrder::LoHi)),
        f32_hi_lo: two
            .then(|| {
                fin(f32::from_bits(assemble_u32(
                    words[0],
                    words[1],
                    ModbusWordOrder::HiLo,
                )))
            })
            .flatten(),
        f32_lo_hi: two
            .then(|| {
                fin(f32::from_bits(assemble_u32(
                    words[0],
                    words[1],
                    ModbusWordOrder::LoHi,
                )))
            })
            .flatten(),
        f32_byte_swap_hi_lo: two
            .then(|| {
                fin(f32::from_bits(assemble_u32(
                    words[0],
                    words[1],
                    ModbusWordOrder::ByteSwapHiLo,
                )))
            })
            .flatten(),
        f32_byte_swap_lo_hi: two
            .then(|| {
                fin(f32::from_bits(assemble_u32(
                    words[0],
                    words[1],
                    ModbusWordOrder::ByteSwapLoHi,
                )))
            })
            .flatten(),
    }
}

// Probes are also read by the CLI. Preserve small signals and distinct
// adjacent REAL values when converting the decoded reading to text.
fn probe_float(value: impl Into<f64> + Copy + std::fmt::Display + std::fmt::LowerExp) -> String {
    let magnitude = value.into().abs();
    if magnitude != 0.0 && !(1e-4..1e10).contains(&magnitude) {
        format!("{value:e}")
    } else if magnitude.fract() == 0.0 {
        format!("{value:.4}")
    } else {
        value.to_string()
    }
}

fn format_channel_value(v: ChannelValue) -> String {
    match v {
        ChannelValue::Bool(b) => if b { "TRUE" } else { "FALSE" }.into(),
        ChannelValue::U16(n) => n.to_string(),
        ChannelValue::U32(n) => n.to_string(),
        ChannelValue::I32(n) => n.to_string(),
        ChannelValue::Real(f) => probe_float(f),
        ChannelValue::F64(f) => probe_float(f),
    }
}

/// Maximum wall-clock budget for a one-shot commissioning probe across all channels.
const PROBE_TOTAL_BUDGET: Duration = Duration::from_secs(15);

/// Connect once to a configured Modbus TCP or RTU device, measure RTT, and
/// read either an ad-hoc register range or all configured channels.
pub async fn probe_modbus(config: &ModbusConfig, req: &ModbusProbeRequest) -> ModbusProbeResult {
    let started = Instant::now();
    let mut channels = Vec::new();
    let error =
        match tokio::time::timeout(PROBE_TOTAL_BUDGET, probe_inner(config, req, &mut channels))
            .await
        {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(annotate_rtu_connect_failure(&config.transport, e).to_string()),
            Err(_) => Some(format!(
                "probe aborted after {}s budget",
                PROBE_TOTAL_BUDGET.as_secs()
            )),
        };
    ModbusProbeResult {
        ok: error.is_none(),
        rtt_ms: started.elapsed().as_millis() as u32,
        error,
        channels: channels.into_iter().flatten().collect(),
    }
}

async fn probe_inner(
    config: &ModbusConfig,
    req: &ModbusProbeRequest,
    results: &mut Vec<Option<ModbusProbeChannelResult>>,
) -> Result<(), IoError> {
    validate_connection("probe", config)?;
    if let Some((kind, address, count)) = req.checked_range().map_err(IoError::Protocol)? {
        let mut client = Link::connect(config).await?;
        let samples = read_span(&mut client, kind, address, count)
            .await
            .map_err(XferError::into_io)?;
        for i in 0..usize::from(count) {
            let addr = address + i as u16;
            let (name, raw_hex, decoded, decodings) = match &samples {
                Samples::Bits(bits) => (
                    format!("{kind:?}@{addr}"),
                    if bits[i] { "0x01" } else { "0x00" }.into(),
                    format_channel_value(ChannelValue::Bool(bits[i])),
                    None,
                ),
                Samples::Words(words) => (
                    format!("reg@{addr}"),
                    format!("0x{:04X}", words[i]),
                    words[i].to_string(),
                    Some(decodings_for(&words[i..])),
                ),
            };
            results.push(Some(ModbusProbeChannelResult {
                name,
                kind,
                address: addr,
                raw_hex,
                decoded,
                decodings,
                error: None,
            }));
        }
        return Ok(());
    }

    validate_modbus_channels("probe", &config.channels)?;
    let mut client = Link::connect(config).await?;
    if config.channels.is_empty() {
        return check_station(&mut client).await.map_err(XferError::into_io);
    }
    let mut spans = plan_spans_with_gap(
        &config.channels,
        config.max_span_gap.unwrap_or(DEFAULT_MAX_SPAN_GAP),
    );
    results.resize(config.channels.len(), None);
    let outcome = read_spans(
        &mut client,
        &mut spans,
        &config.channels,
        None,
        |span, samples| {
            let mut first_invalid = None;
            for &i in &span.indices {
                let ch = &config.channels[i];
                let offset = usize::from(ch.address - span.start);
                let mut row = ModbusProbeChannelResult {
                    name: ch.name.clone(),
                    kind: ch.kind,
                    address: ch.address,
                    raw_hex: String::new(),
                    decoded: String::new(),
                    decodings: None,
                    error: None,
                };
                match samples {
                    Ok(values) => {
                        match values.decode(offset, ch) {
                            Ok(value) => row.decoded = format_channel_value(value),
                            Err(e) => {
                                row.error = Some(e.message().into());
                                first_invalid.get_or_insert(e);
                            }
                        }
                        match values {
                            Samples::Bits(bits) => {
                                row.raw_hex = if bits[offset] { "0x01" } else { "0x00" }.into();
                            }
                            Samples::Words(words) => {
                                let slice = &words[offset..offset + usize::from(ch.width())];
                                row.raw_hex = slice
                                    .iter()
                                    .map(|w| format!("0x{w:04X}"))
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                row.decodings = Some(decodings_for(slice));
                            }
                        }
                    }
                    Err(e) => row.error = Some(e.message().to_owned()),
                }
                results[i] = Some(row);
            }
            first_invalid.map_or(Ok(()), Err)
        },
    )
    .await;
    outcome.map_err(XferError::into_io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use project::{ModbusRs485, ModbusRtuParams, ModbusScaling, ModbusTcpParams};

    fn rtu(rs485: Option<ModbusRs485>) -> ModbusTransport {
        ModbusTransport::Rtu(ModbusRtuParams {
            serial_device: "/dev/ttyUSB0".into(),
            baud_rate: 9600,
            data_bits: Default::default(),
            stop_bits: Default::default(),
            parity: Default::default(),
            rs485,
        })
    }

    fn base_cfg(port: u16, channels: Vec<ModbusChannel>) -> ModbusConfig {
        ModbusConfig {
            transport: ModbusTransport::Tcp(ModbusTcpParams {
                host: "127.0.0.1".into(),
                port,
            }),
            slave_id: 1,
            poll_interval_ms: 100,
            timeout_ms: None,
            reconnect_backoff_ms: None,
            inter_frame_delay_ms: None,
            max_span_gap: None,
            unhealthy_after_failures: None,
            output_refresh_ms: None,
            channels,
        }
    }

    fn reg(name: &str, addr: u16, dt: ModbusDataType, wo: ModbusWordOrder) -> ModbusChannel {
        ModbusChannel {
            name: name.into(),
            kind: ModbusChannelKind::HoldingRegister,
            address: addr,
            data_type: dt,
            word_order: wo,
            access: Default::default(),
            scale: None,
            bit: None,
            deadband: None,
            failsafe: None,
        }
    }

    #[test]
    fn rtu_timeout_without_rs485_gets_the_hint() {
        let err = annotate_rtu_connect_failure(
            &rtu(None),
            IoError::Transport("request timed out after 1000ms".into()),
        );
        let IoError::Transport(m) = err else {
            panic!("expected Transport")
        };
        assert!(m.contains("RTS-gated"), "hint missing: {m}");
        assert!(m.contains("transport.rs485"), "config pointer missing: {m}");
    }

    #[test]
    fn rtu_timeout_with_rs485_already_set_is_not_annotated() {
        let original = "request timed out after 1000ms";
        let err = annotate_rtu_connect_failure(
            &rtu(Some(ModbusRs485 {
                rts_on_send: true,
                rx_during_tx: false,
                delay_rts_before_send_ms: 0,
                delay_rts_after_send_ms: 0,
            })),
            IoError::Transport(original.into()),
        );
        let IoError::Transport(m) = err else {
            panic!("expected Transport")
        };
        assert_eq!(m, original, "should not annotate when rs485 is already set");
    }

    #[test]
    fn tcp_timeout_is_not_annotated_with_rs485_hint() {
        let original = "connect to 1.2.3.4:502 timed out after 1000ms";
        let err = annotate_rtu_connect_failure(
            &ModbusTransport::Tcp(ModbusTcpParams {
                host: "1.2.3.4".into(),
                port: 502,
            }),
            IoError::Transport(original.into()),
        );
        let IoError::Transport(m) = err else {
            panic!("expected Transport")
        };
        assert_eq!(m, original, "TCP must not get the RS485 hint");
    }

    #[test]
    fn non_timeout_rtu_error_is_left_alone() {
        let original = "modbus exception: IllegalDataAddress";
        let err = annotate_rtu_connect_failure(&rtu(None), IoError::Transport(original.into()));
        let IoError::Transport(m) = err else {
            panic!("expected Transport")
        };
        assert_eq!(m, original);
    }

    #[test]
    fn spans_merge_adjacent_and_bridge_small_gaps() {
        let chans = vec![
            reg("a", 0, ModbusDataType::U16, ModbusWordOrder::HiLo),
            reg("b", 1, ModbusDataType::F32, ModbusWordOrder::HiLo),
            reg("c", 7, ModbusDataType::U16, ModbusWordOrder::HiLo),
            reg("far", 1000, ModbusDataType::U16, ModbusWordOrder::HiLo),
        ];
        let spans = plan_spans(&chans);
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert_eq!(spans[0].start, 0);
        assert_eq!(spans[0].count, 8);
        assert_eq!(spans[1].start, 1000);
        assert_eq!(spans[1].count, 1);
    }

    #[test]
    fn spans_plan_without_overflow_at_top_of_address_space() {
        let chans = vec![
            reg("a", 65500, ModbusDataType::U16, ModbusWordOrder::HiLo),
            reg("b", 65507, ModbusDataType::U16, ModbusWordOrder::HiLo),
            reg("c", 65535, ModbusDataType::U16, ModbusWordOrder::HiLo),
        ];
        let spans = plan_spans(&chans);
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert_eq!(spans[0].start, 65500);
        assert_eq!(spans[1].start, 65535);
    }

    #[test]
    fn f32_decodes_all_four_word_and_byte_orders() {
        let bits = 12.7f32.to_bits();
        let (hi, lo) = ((bits >> 16) as u16, bits as u16);
        let abcd = reg("x", 0, ModbusDataType::F32, ModbusWordOrder::HiLo);
        let cdab = reg("x", 0, ModbusDataType::F32, ModbusWordOrder::LoHi);
        let badc = reg("x", 0, ModbusDataType::F32, ModbusWordOrder::ByteSwapHiLo);
        let dcba = reg("x", 0, ModbusDataType::F32, ModbusWordOrder::ByteSwapLoHi);

        assert_eq!(decode_regs(&abcd, &[hi, lo]), ChannelValue::Real(12.7));
        assert_eq!(decode_regs(&cdab, &[lo, hi]), ChannelValue::Real(12.7));
        assert_eq!(
            decode_regs(&badc, &[hi.swap_bytes(), lo.swap_bytes()]),
            ChannelValue::Real(12.7)
        );
        assert_eq!(
            decode_regs(&dcba, &[lo.swap_bytes(), hi.swap_bytes()]),
            ChannelValue::Real(12.7)
        );

        assert_eq!(
            encode_regs(&abcd, ChannelValue::Real(12.7))
                .unwrap()
                .as_slice(),
            vec![hi, lo]
        );
        assert_eq!(
            encode_regs(&cdab, ChannelValue::Real(12.7))
                .unwrap()
                .as_slice(),
            vec![lo, hi]
        );
        assert_eq!(
            encode_regs(&badc, ChannelValue::Real(12.7))
                .unwrap()
                .as_slice(),
            vec![hi.swap_bytes(), lo.swap_bytes()]
        );
        assert_eq!(
            encode_regs(&dcba, ChannelValue::Real(12.7))
                .unwrap()
                .as_slice(),
            vec![lo.swap_bytes(), hi.swap_bytes()]
        );
    }

    #[test]
    fn i16_decodes_negative_values_numerically() {
        let ch = reg("t", 0, ModbusDataType::I16, ModbusWordOrder::HiLo);
        assert_eq!(decode_regs(&ch, &[(-40i16) as u16]), ChannelValue::I32(-40));
    }

    #[test]
    fn u32_decodes_word_orders_and_preserves_large_unsigned_values() {
        let ch = reg("tot", 0, ModbusDataType::U32, ModbusWordOrder::LoHi);
        assert_eq!(
            decode_regs(&ch, &[0x0002, 0x0001]),
            ChannelValue::U32(0x0001_0002)
        );
        // Above i32::MAX (3_000_000_000 = 0xB2D0_5E00) must stay positive!
        let large = decode_regs(&ch, &[0x5E00, 0xB2D0]);
        assert_eq!(large, ChannelValue::U32(3_000_000_000));
        assert_eq!(large.to_f64(), 3_000_000_000.0);
    }

    #[test]
    fn encode_regs_saturates_instead_of_wrapping_and_rejects_nan() {
        let u16_ch = reg("ao", 0, ModbusDataType::U16, ModbusWordOrder::HiLo);
        // Negative PID output must clamp to 0 — NEVER wrap to 65535 (full open!).
        assert_eq!(
            encode_regs(&u16_ch, ChannelValue::I32(-1))
                .unwrap()
                .as_slice(),
            vec![0]
        );
        assert_eq!(
            encode_regs(&u16_ch, ChannelValue::Real(-5.5))
                .unwrap()
                .as_slice(),
            vec![0]
        );
        assert_eq!(
            encode_regs(&u16_ch, ChannelValue::I32(90_000))
                .unwrap()
                .as_slice(),
            vec![u16::MAX]
        );

        let i16_ch = reg("signed", 0, ModbusDataType::I16, ModbusWordOrder::HiLo);
        assert_eq!(
            encode_regs(&i16_ch, ChannelValue::I32(40_000))
                .unwrap()
                .as_slice(),
            vec![i16::MAX as u16]
        );
        assert_eq!(
            encode_regs(&i16_ch, ChannelValue::I32(-40_000))
                .unwrap()
                .as_slice(),
            vec![i16::MIN as u16]
        );

        let f32_ch = reg("f", 0, ModbusDataType::F32, ModbusWordOrder::HiLo);
        assert!(encode_regs(&f32_ch, ChannelValue::Real(f32::NAN)).is_err());
        assert!(encode_regs(&f32_ch, ChannelValue::Real(f32::INFINITY)).is_err());
    }

    #[test]
    fn linear_scaling_converts_and_clamps_both_directions() {
        // NX6 analog channel: 0..32000 raw counts ↔ 0.0..10.0 V
        let mut ch = reg("valve_v", 193, ModbusDataType::U16, ModbusWordOrder::HiLo);
        ch.scale = Some(ModbusScaling {
            raw_min: 0.0,
            raw_max: 32000.0,
            eng_min: 0.0,
            eng_max: 10.0,
            clamp: true,
        });
        assert_eq!(decode_regs(&ch, &[16000]), ChannelValue::Real(5.0));
        assert_eq!(
            encode_regs(&ch, ChannelValue::Real(5.0))
                .unwrap()
                .as_slice(),
            vec![16000]
        );
        // Over-range clamped cleanly to 10.0 V (32000 counts) and 0.0 V (0 counts).
        assert_eq!(
            encode_regs(&ch, ChannelValue::Real(12.5))
                .unwrap()
                .as_slice(),
            vec![32000]
        );
        assert_eq!(
            encode_regs(&ch, ChannelValue::Real(-2.0))
                .unwrap()
                .as_slice(),
            vec![0]
        );
    }

    #[test]
    fn bit_extraction_decodes_individual_bits_of_holding_register() {
        let mut ch = reg("di_3", 0, ModbusDataType::U16, ModbusWordOrder::HiLo);
        ch.bit = Some(3);
        assert_eq!(decode_regs(&ch, &[0b0000_1000]), ChannelValue::Bool(true));
        assert_eq!(decode_regs(&ch, &[0b0000_0111]), ChannelValue::Bool(false));
    }

    #[test]
    fn backoff_doubles_to_cap_and_resets() {
        let mut b = Backoff::new(Duration::from_secs(1), Duration::from_secs(10));
        assert_eq!(b.next_delay(), Duration::from_secs(1));
        assert_eq!(b.next_delay(), Duration::from_secs(2));
        assert_eq!(b.next_delay(), Duration::from_secs(4));
        assert_eq!(b.next_delay(), Duration::from_secs(8));
        assert_eq!(b.next_delay(), Duration::from_secs(10), "caps at 10s");
        assert_eq!(b.next_delay(), Duration::from_secs(10), "stays capped");
        b.reset();
        assert_eq!(b.next_delay(), Duration::from_secs(1), "reset → initial");
    }

    #[test]
    fn backoff_initial_above_cap_is_clamped() {
        let mut b = Backoff::new(Duration::from_secs(60), Duration::from_secs(10));
        assert_eq!(b.next_delay(), Duration::from_secs(10));
        b.reset();
        assert_eq!(b.next_delay(), Duration::from_secs(10));
    }

    #[test]
    fn config_timing_helpers_apply_defaults_and_overrides() {
        let mut cfg = base_cfg(502, vec![]);
        assert_eq!(request_timeout(&cfg), Duration::from_millis(1_000));
        assert_eq!(initial_backoff(&cfg), Duration::from_millis(1_000));
        cfg.timeout_ms = Some(250);
        cfg.reconnect_backoff_ms = Some(50);
        assert_eq!(request_timeout(&cfg), Duration::from_millis(250));
        assert_eq!(initial_backoff(&cfg), Duration::from_millis(50));
        cfg.timeout_ms = Some(0);
        cfg.reconnect_backoff_ms = Some(0);
        assert_eq!(request_timeout(&cfg), Duration::from_millis(1));
        assert_eq!(initial_backoff(&cfg), Duration::from_millis(10));
    }

    fn mailbox_device() -> ModbusDevice {
        let (ctrl_tx, _ctrl_rx) = mpsc::channel(4);
        let mut channels = HashMap::new();
        for ch in [
            reg("ao1", 193, ModbusDataType::U16, ModbusWordOrder::HiLo),
            reg("ao2", 194, ModbusDataType::U16, ModbusWordOrder::HiLo),
        ] {
            channels.insert(ch.name.clone(), ch);
        }
        let mut db_ch = reg("ao_db", 195, ModbusDataType::F32, ModbusWordOrder::HiLo);
        db_ch.deadband = Some(0.5);
        channels.insert(db_ch.name.clone(), db_ch);
        channels.insert(
            "ai1".into(),
            ModbusChannel {
                name: "ai1".into(),
                kind: ModbusChannelKind::InputRegister,
                address: 64,
                data_type: ModbusDataType::U16,
                word_order: ModbusWordOrder::HiLo,
                access: Default::default(),
                scale: None,
                bit: None,
                deadband: None,
                failsafe: None,
            },
        );
        let mut ro = reg("ro_hr", 65, ModbusDataType::U16, ModbusWordOrder::HiLo);
        ro.access = ModbusAccess::Read;
        channels.insert(ro.name.clone(), ro);
        let config = Arc::new(base_cfg(502, channels.into_values().collect()));
        let n = config.channels.len();
        ModbusDevice {
            name: "test".into(),
            mirror: Arc::new(RwLock::new(vec![ChannelValue::U16(0); n])),
            positions: ModbusDevice::positions(&config),
            config,
            healthy: Arc::new(AtomicBool::new(true)),
            outputs_inhibited: Arc::new(AtomicBool::new(false)),
            pending: Arc::new(Mutex::new(PendingState::new(n))),
            write_notify: Arc::new(Notify::new()),
            diag: Arc::new(Mutex::new(DiagState::default())),
            ctrl_tx,
            task: None,
        }
    }

    #[tokio::test]
    async fn duplicate_channel_names_are_refused_before_the_socket_is_opened() {
        let mut cfg = base_cfg(
            502,
            vec![
                reg("flow", 10, ModbusDataType::U16, ModbusWordOrder::HiLo),
                reg("flow", 99, ModbusDataType::U16, ModbusWordOrder::HiLo),
            ],
        );
        cfg.transport = ModbusTransport::Tcp(ModbusTcpParams {
            host: "203.0.113.1".into(),
            port: 502,
        });
        cfg.timeout_ms = Some(30_000);
        let started = std::time::Instant::now();
        let msg = match ModbusDevice::connect("plc".into(), &cfg).await {
            Err(e) => e.to_string(),
            Ok(_) => panic!("a document with a repeated channel name must not connect"),
        };
        assert!(msg.contains("declared more than once"), "{msg}");
        assert!(msg.contains("flow"), "{msg}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the guard must run before establish(), not after its 30 s timeout"
        );
    }

    #[tokio::test]
    async fn latest_value_wins_coalescing_eliminates_fifo_lag_and_float_jitter() {
        let mut dev = mailbox_device();
        // Rapid closed-loop updates on ao1 must coalesce to ONLY the latest
        // value (100) with zero queue-full errors.
        for i in 1..=100 {
            dev.write_channel("ao1", ChannelValue::I32(i))
                .await
                .unwrap();
        }
        // Fractional float jitter that encodes to the identical U16 word 100
        // must be dedup-skipped without touching dirty or coalesced_writes.
        dev.write_channel("ao1", ChannelValue::Real(100.1))
            .await
            .unwrap();
        dev.write_channel("ao1", ChannelValue::Real(100.2))
            .await
            .unwrap();
        {
            let mut p = dev.pending.lock().unwrap();
            let mut batch = Vec::new();
            p.drain(&mut batch);
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].index, dev.positions["ao1"]);
            assert_eq!(batch[0].wire, WireValue::Regs(Words::Single(100)));
            assert_eq!(p.coalesced_writes, 99);
        }
    }

    #[tokio::test]
    async fn deadband_suppresses_sub_threshold_analog_chatter() {
        let mut dev = mailbox_device();
        dev.write_channel("ao_db", ChannelValue::Real(10.0))
            .await
            .unwrap();
        // Drain dirty to simulate wire send.
        dev.pending.lock().unwrap().discard();
        // 0.2 < 0.5 deadband -> suppressed!
        dev.write_channel("ao_db", ChannelValue::Real(10.2))
            .await
            .unwrap();
        assert!(dev.pending.lock().unwrap().is_empty());
        // 0.6 >= 0.5 deadband -> queued!
        dev.write_channel("ao_db", ChannelValue::Real(10.6))
            .await
            .unwrap();
        let mut batch = Vec::new();
        dev.pending.lock().unwrap().drain(&mut batch);
        assert!(batch.iter().any(|w| w.index == dev.positions["ao_db"]));
    }

    #[tokio::test]
    async fn evicted_entry_gets_rewritten() {
        let mut dev = mailbox_device();
        dev.write_channel("ao1", ChannelValue::I32(5))
            .await
            .unwrap();
        dev.pending.lock().unwrap().discard();
        dev.pending.lock().unwrap().rejected(dev.positions["ao1"]);
        dev.write_channel("ao1", ChannelValue::I32(5))
            .await
            .unwrap();
        let mut batch = Vec::new();
        dev.pending.lock().unwrap().drain(&mut batch);
        assert!(batch.iter().any(|w| w.index == dev.positions["ao1"]));
    }

    #[tokio::test]
    async fn readonly_kind_and_access_read_rejected_up_front() {
        let mut dev = mailbox_device();
        assert!(dev
            .write_channel("ai1", ChannelValue::I32(1))
            .await
            .is_err());
        assert!(dev
            .write_channel("ro_hr", ChannelValue::I32(1))
            .await
            .is_err());
        let p = dev.pending.lock().unwrap();
        assert!(p.is_empty());
        assert!(dev.positions.values().all(|&idx| p.last(idx).is_none()));
    }

    #[tokio::test]
    async fn virtual_diagnostic_channels_and_probe_work_end_to_end() {
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let slave = crate::DemoSlave::new();
        {
            let regs = slave.holding_registers();
            let mut r = regs.lock().unwrap();
            r[10] = 16000;
            r[11] = 0b0000_0100; // bit 2 high
        }
        let s = slave.clone();
        tokio::spawn(async move {
            let _ = crate::run_demo_slave(format!("127.0.0.1:{port}").parse().unwrap(), s).await;
        });
        tokio::time::sleep(Duration::from_millis(120)).await;

        let mut scaled = reg("valve_v", 10, ModbusDataType::U16, ModbusWordOrder::HiLo);
        scaled.scale = Some(ModbusScaling {
            raw_min: 0.0,
            raw_max: 32000.0,
            eng_min: 0.0,
            eng_max: 10.0,
            clamp: true,
        });
        scaled.failsafe = Some(ModbusFailsafe::Value { value: 2.0 });
        let mut bit_ch = reg("pump_bit", 11, ModbusDataType::U16, ModbusWordOrder::HiLo);
        bit_ch.bit = Some(2);
        let mut hold_ch = reg("keep_me", 12, ModbusDataType::U16, ModbusWordOrder::HiLo);
        hold_ch.failsafe = Some(ModbusFailsafe::Hold);

        let cfg = base_cfg(port, vec![scaled, bit_ch, hold_ch]);
        let probe_res = probe_modbus(&cfg, &ModbusProbeRequest::default()).await;
        assert!(probe_res.ok, "{probe_res:?}");
        assert_eq!(probe_res.channels.len(), 3);
        assert_eq!(probe_res.channels[0].decoded, "5.0000");
        assert_eq!(probe_res.channels[1].decoded, "TRUE");

        let mut dev = ModbusDevice::connect("cl".into(), &cfg).await.unwrap();
        assert_eq!(
            dev.read_channel("_healthy").await.unwrap(),
            ChannelValue::Bool(true)
        );
        assert!(matches!(
            dev.read_channel("_poll_age_ms").await.unwrap(),
            ChannelValue::I32(ms) if ms < 5_000
        ));
        assert_eq!(
            dev.read_channel("valve_v").await.unwrap(),
            ChannelValue::Real(5.0)
        );
        assert_eq!(
            dev.read_channel("pump_bit").await.unwrap(),
            ChannelValue::Bool(true)
        );

        // Write to keep_me, then trip failsafe -> valve_v goes to 2.0 V (6400),
        // pump_bit clears bit 2, keep_me holds its value!
        dev.write_channel("keep_me", ChannelValue::U16(999))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while slave.holding_registers().lock().unwrap()[12] != 999 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        dev.enter_failsafe().await.unwrap();
        {
            let regs = slave.holding_registers();
            let r = regs.lock().unwrap();
            assert_eq!(r[10], 6400, "custom failsafe Value(2.0V) -> 6400 counts");
            assert_eq!(r[11], 0, "bit 2 cleared by failsafe");
            assert_eq!(r[12], 999, "Hold failsafe preserves last value");
        }
        let diag = dev.modbus_diagnostics().unwrap();
        assert!(diag.poll_count >= 1);
        assert!(diag.connected);
        dev.shutdown().await.unwrap();
    }
}

/// The real `poll_task` dies by panic (mirror lock poisoned): `is_healthy` must
/// flip `false` via `PollTaskGuard`.
#[cfg(test)]
mod poll_task_death {
    use super::*;
    use crate::{run_demo_slave, DemoSlave};
    use project::ModbusTcpParams;

    #[tokio::test]
    async fn a_dead_poll_task_must_not_leave_the_device_reporting_healthy() {
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let slave = DemoSlave::new();
        tokio::spawn(async move {
            let _ = run_demo_slave(format!("127.0.0.1:{port}").parse().unwrap(), slave).await;
        });
        tokio::time::sleep(Duration::from_millis(200)).await;

        let cfg = ModbusConfig {
            transport: ModbusTransport::Tcp(ModbusTcpParams {
                host: "127.0.0.1".into(),
                port,
            }),
            slave_id: 1,
            poll_interval_ms: 20,
            timeout_ms: None,
            reconnect_backoff_ms: None,
            inter_frame_delay_ms: None,
            max_span_gap: None,
            unhealthy_after_failures: None,
            output_refresh_ms: None,
            channels: vec![ModbusChannel {
                name: "pump".into(),
                kind: ModbusChannelKind::Coil,
                address: 0,
                data_type: Default::default(),
                word_order: Default::default(),
                access: Default::default(),
                scale: None,
                bit: None,
                deadband: None,
                failsafe: None,
            }],
        };
        let mut dev = ModbusDevice::connect("m".into(), &cfg).await.unwrap();
        assert!(dev.is_healthy(), "precondition: healthy after connect");

        let mirror = dev.mirror.clone();
        let _ = std::thread::spawn(move || {
            let _held = mirror.write().unwrap();
            panic!("poison the mirror");
        })
        .join();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !dev.task.as_ref().unwrap().is_finished() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            dev.task.as_ref().unwrap().is_finished(),
            "precondition: the real poll task must have died"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;

        let _ = dev.write_channel("pump", ChannelValue::Bool(true)).await;
        let failsafe = dev.enter_failsafe().await;
        assert!(
            !dev.is_healthy(),
            "the poll task is dead (failsafe: {failsafe:?}) yet is_healthy() is still true"
        );
    }

    #[test]
    fn connect_validation_and_span_planning_guard_boundaries_and_nan() {
        let mk_reg = |name: &str, addr: u16, dt: ModbusDataType| ModbusChannel {
            name: name.into(),
            kind: ModbusChannelKind::HoldingRegister,
            address: addr,
            data_type: dt,
            word_order: ModbusWordOrder::HiLo,
            access: ModbusAccess::Write,
            scale: None,
            bit: None,
            deadband: None,
            failsafe: None,
        };
        // Address 65535 + 2-register F32 overflows 16-bit Modbus space.
        let overflow = mk_reg("ovf", 65535, ModbusDataType::F32);
        assert!(validate_modbus_channels("m", &[overflow]).is_err());

        // Bit index >= 16 rejected.
        let mut bad_bit = mk_reg("b", 10, ModbusDataType::U16);
        bad_bit.bit = Some(16);
        assert!(validate_modbus_channels("m", &[bad_bit]).is_err());

        // Single register at 65535 is valid and produces a 1-register span (not 0).
        let last = mk_reg("last", 65535, ModbusDataType::U16);
        assert!(validate_modbus_channels("m", std::slice::from_ref(&last)).is_ok());
        let spans = plan_spans_with_gap(&[last], 8);
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].start, spans[0].count), (65535, 1));

        // NaN written to a Coil must be rejected (never coerced to true).
        let coil = ModbusChannel {
            name: "c".into(),
            kind: ModbusChannelKind::Coil,
            address: 0,
            data_type: Default::default(),
            word_order: Default::default(),
            access: ModbusAccess::Write,
            scale: None,
            bit: None,
            deadband: None,
            failsafe: None,
        };
        assert!(encode_wire(&coil, ChannelValue::Real(f32::NAN)).is_err());
    }
}
