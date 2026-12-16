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
use std::net::SocketAddr;
use std::str::FromStr;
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

mod link;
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
/// - `Protocol` — local value cannot be written.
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

/// Wire-encoded representation of a single channel write. Comparing wire
/// values *after* scaling, clamping, and encoding prevents fractional float
/// jitter on integer channels from spamming identical register words.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WireValue {
    Coil(bool),
    Regs(Vec<u16>),
    Bit { bit: u8, on: bool },
}

#[derive(Debug, Clone)]
struct PendingWrite {
    name: String,
    address: u16,
    wire: WireValue,
}

#[derive(Debug, Default)]
struct PendingState {
    /// Latest-value-wins dirty outputs waiting for the wire, keyed by channel name.
    dirty: BTreeMap<String, PendingWrite>,
    /// Last wire value + raw engineering numeric value accepted for each channel.
    last_written: HashMap<String, (WireValue, f64)>,
    /// Number of intermediate writes superseded before reaching the wire.
    coalesced_writes: u64,
}

/// High-priority lifecycle commands (Failsafe / Stop). Ordinary writes bypass
/// this channel and ride the latest-value-wins `PendingState` mailbox instead.
enum CtrlCmd {
    Failsafe {
        ack: oneshot::Sender<Result<(), IoError>>,
    },
    Stop,
}

#[derive(Debug)]
struct DiagState {
    connected: bool,
    span_count: u16,
    poll_count: u64,
    poll_overruns: u64,
    last_poll_ms: u32,
    avg_rtt_ms: f32,
    max_rtt_ms: u32,
    last_good_poll: Option<Instant>,
    write_count: u64,
    transport_errors: u64,
    protocol_errors: u64,
    consecutive_failures: u32,
    last_error: Option<String>,
}

impl Default for DiagState {
    fn default() -> Self {
        Self {
            connected: false,
            span_count: 0,
            poll_count: 0,
            poll_overruns: 0,
            last_poll_ms: 0,
            avg_rtt_ms: 0.0,
            max_rtt_ms: 0,
            last_good_poll: None,
            write_count: 0,
            transport_errors: 0,
            protocol_errors: 0,
            consecutive_failures: 0,
            last_error: None,
        }
    }
}

impl DiagState {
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
            last_good_age_ms,
            write_count: self.write_count,
            coalesced_writes,
            transport_errors: self.transport_errors,
            protocol_errors: self.protocol_errors,
            consecutive_failures: self.consecutive_failures,
            last_error: self.last_error.clone(),
        }
    }

    fn record_poll_ok(&mut self, elapsed: Duration, budget: Duration) {
        let rtt_ms = elapsed.as_millis().min(u128::from(u32::MAX)) as u32;
        let precise_ms = elapsed.as_secs_f32() * 1000.0;
        self.connected = true;
        self.poll_count = self.poll_count.saturating_add(1);
        self.last_poll_ms = rtt_ms;
        self.max_rtt_ms = self.max_rtt_ms.max(rtt_ms);
        if self.poll_count == 1 {
            self.avg_rtt_ms = precise_ms;
        } else {
            // Smooth EWMA (alpha = 0.2) for live telemetry readability.
            self.avg_rtt_ms = self.avg_rtt_ms * 0.8 + precise_ms * 0.2;
        }
        if elapsed > budget {
            self.poll_overruns = self.poll_overruns.saturating_add(1);
        }
        self.last_good_poll = Some(Instant::now());
        self.consecutive_failures = 0;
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
    channels: HashMap<String, (usize, ModbusChannel)>,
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
        let dups =
            project::duplicate_channel_names(config.channels.iter().map(|c| c.name.as_str()));
        if !dups.is_empty() {
            return Err(IoError::Connect(format!(
                "device '{name}': channel name declared more than once: {}",
                dups.join(", ")
            )));
        }
        validate_modbus_channels(&name, &config.channels)?;
        let timeout = request_timeout(config);
        let mut client = Link::connect(config).await?;

        let channels: HashMap<_, _> = config
            .channels
            .iter()
            .enumerate()
            .map(|(i, c)| (c.name.clone(), (i, c.clone())))
            .collect();
        let max_gap = config.max_span_gap.unwrap_or(DEFAULT_MAX_SPAN_GAP);
        let mut spans = plan_spans_with_gap(&config.channels, max_gap);
        let mut staged = vec![ChannelValue::U16(0); channels.len()];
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
        let pending = Arc::new(Mutex::new(PendingState::default()));
        let write_notify = Arc::new(Notify::new());
        let diag = Arc::new(Mutex::new({
            let mut d = DiagState {
                connected: true,
                span_count: spans.len() as u16,
                ..Default::default()
            };
            d.record_poll_ok(seed, effective_poll_interval(config));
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
            channels = channels.len(),
            poll_ms = effective_poll_interval(config).as_millis() as u64,
            timeout_ms = timeout.as_millis() as u64,
            seed_ms = seed.as_millis() as u64,
            "modbus connected; mirror seeded"
        );

        Ok(Self {
            name,
            channels,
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

    fn channel(&self, name: &str) -> Result<&(usize, ModbusChannel), IoError> {
        self.channels
            .get(name)
            .ok_or_else(|| IoError::UnknownChannel(name.into()))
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
            let addr_str = format!("{}:{}", p.host, p.port);
            let socket = match SocketAddr::from_str(&addr_str) {
                Ok(addr) => addr,
                Err(_) => {
                    let resolved = tokio::time::timeout(
                        timeout,
                        tokio::net::lookup_host((p.host.as_str(), p.port)),
                    )
                    .await
                    .map_err(|_| {
                        IoError::Connect(format!(
                            "resolving {addr_str} timed out after {}ms",
                            timeout.as_millis()
                        ))
                    })?
                    .map_err(|e| IoError::Connect(format!("invalid address {addr_str}: {e}")))?
                    .next()
                    .ok_or_else(|| {
                        IoError::Connect(format!("hostname {addr_str} resolved to no addresses"))
                    })?;
                    resolved
                }
            };
            match tokio::time::timeout(timeout, tcp::connect_slave(socket, Slave(slave_id))).await {
                Err(_) => Err(IoError::Connect(format!(
                    "connect to {addr_str} timed out after {}ms",
                    timeout.as_millis()
                ))),
                Ok(Err(e)) => Err(IoError::Connect(e.to_string())),
                Ok(Ok(ctx)) => Ok(ctx),
            }
        }
        ModbusTransport::Rtu(p) => {
            let builder = tokio_serial::new(&p.serial_device, p.baud_rate)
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
            let stream = SerialStream::open(&builder).map_err(|e| {
                IoError::Connect(format!(
                    "opening serial port {device}: {e}",
                    device = p.serial_device
                ))
            })?;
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
        return IoError::Transport(format!(
            "{msg} — the RTU port opened but no valid response came back. If your USB-485 \
             adapter is RTS-gated (its transmitter is driven by RTS/DE), the master never \
             drives the bus in plain serial mode: set `transport.rs485` (Linux TIOCSRS485). \
             Otherwise verify baud / parity / slave id / A-B polarity / common ground."
        ));
    }
    err
}

fn validate_modbus_channels(device: &str, channels: &[ModbusChannel]) -> Result<(), IoError> {
    for ch in channels {
        if let Some(bit) = ch.bit {
            if bit > 15 {
                return Err(IoError::Connect(format!(
                    "device '{device}' channel '{}': bit index {bit} out of range 0..=15",
                    ch.name
                )));
            }
        }
        if let Some(s) = ch.scale {
            if !s.raw_min.is_finite()
                || !s.raw_max.is_finite()
                || !s.eng_min.is_finite()
                || !s.eng_max.is_finite()
            {
                return Err(IoError::Connect(format!(
                    "device '{device}' channel '{}': scaling bounds must be finite",
                    ch.name
                )));
            }
            if (s.raw_max - s.raw_min).abs() < f64::EPSILON
                || (s.eng_max - s.eng_min).abs() < f64::EPSILON
            {
                return Err(IoError::Connect(format!(
                    "device '{device}' channel '{}': scaling raw/eng spans must be non-zero",
                    ch.name
                )));
            }
        }
        if let Some(ModbusFailsafe::Value { value }) = ch.failsafe {
            if !value.is_finite() {
                return Err(IoError::Connect(format!(
                    "device '{device}' channel '{}': failsafe value must be finite",
                    ch.name
                )));
            }
        }
        if let Some(db) = ch.deadband {
            if !db.is_finite() || db < 0.0 {
                return Err(IoError::Connect(format!(
                    "device '{device}' channel '{}': deadband must be finite and >= 0",
                    ch.name
                )));
            }
        }
        let len = unit_len(ch);
        if u32::from(ch.address) + u32::from(len) > 65_536 {
            return Err(IoError::Connect(format!(
                "device '{device}' channel '{}': address {} + width {len} exceeds 16-bit Modbus space",
                ch.name, ch.address
            )));
        }
    }
    Ok(())
}

/// How many addressable units (registers or bits) a channel occupies.
fn unit_len(ch: &ModbusChannel) -> u16 {
    match ch.kind {
        ModbusChannelKind::Coil | ModbusChannelKind::DiscreteInput => 1,
        ModbusChannelKind::HoldingRegister | ModbusChannelKind::InputRegister => {
            ch.data_type.register_len()
        }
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
            .map(|(i, c)| (c.address, unit_len(c), i))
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

fn scale_to_eng(ch: &ModbusChannel, raw: f64) -> f64 {
    let Some(s) = ch.scale else {
        return raw;
    };
    let span = s.raw_max - s.raw_min;
    if !raw.is_finite() || !span.is_finite() || span.abs() < f64::EPSILON {
        return raw;
    }
    let eng = s.eng_min + (raw - s.raw_min) * (s.eng_max - s.eng_min) / span;
    if s.clamp && eng.is_finite() && s.eng_min.is_finite() && s.eng_max.is_finite() {
        let (lo, hi) = if s.eng_min <= s.eng_max {
            (s.eng_min, s.eng_max)
        } else {
            (s.eng_max, s.eng_min)
        };
        eng.clamp(lo, hi)
    } else {
        eng
    }
}

fn scale_to_raw(ch: &ModbusChannel, eng: f64) -> f64 {
    let Some(s) = ch.scale else {
        return eng;
    };
    let span = s.eng_max - s.eng_min;
    if !eng.is_finite() || !span.is_finite() || span.abs() < f64::EPSILON {
        return eng;
    }
    let raw = s.raw_min + (eng - s.eng_min) * (s.raw_max - s.raw_min) / span;
    if s.clamp && raw.is_finite() && s.raw_min.is_finite() && s.raw_max.is_finite() {
        let (lo, hi) = if s.raw_min <= s.raw_max {
            (s.raw_min, s.raw_max)
        } else {
            (s.raw_max, s.raw_min)
        };
        raw.clamp(lo, hi)
    } else {
        raw
    }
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
fn encode_regs(ch: &ModbusChannel, value: ChannelValue) -> Result<Vec<u16>, IoError> {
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
        ModbusDataType::U16 => {
            vec![raw_f.round().clamp(0.0, u16::MAX as f64) as u16]
        }
        ModbusDataType::I16 => {
            vec![raw_f.round().clamp(i16::MIN as f64, i16::MAX as f64) as i16 as u16]
        }
        ModbusDataType::U32 => {
            let raw = raw_f.round().clamp(0.0, u32::MAX as f64) as u32;
            split_u32(raw, ch.word_order).to_vec()
        }
        ModbusDataType::I32 => {
            let raw = raw_f.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32 as u32;
            split_u32(raw, ch.word_order).to_vec()
        }
        ModbusDataType::F32 => {
            let f = raw_f as f32;
            if !f.is_finite() {
                return Err(IoError::TypeMismatch {
                    channel: ch.name.clone(),
                    value,
                });
            }
            split_u32(f.to_bits(), ch.word_order).to_vec()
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
            let len = unit_len(ch);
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
    fn decode(&self, offset: usize, channel: &ModbusChannel) -> ChannelValue {
        match self {
            Self::Bits(bits) => ChannelValue::Bool(bits[offset]),
            Self::Words(words) => decode_regs(
                channel,
                &words[offset..offset + usize::from(unit_len(channel))],
            ),
        }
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

/// Shared read planner for the commissioning probe and normal polling.
/// Each index belongs to exactly one span, including at a frame boundary.
async fn read_spans(
    client: &mut Link,
    spans: &mut Vec<Span>,
    channels: &[ModbusChannel],
    control: Option<&mpsc::Receiver<CtrlCmd>>,
    mut visit: impl FnMut(&Span, Result<&Samples, &XferError>),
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
            Ok(values) => visit(span, Ok(&values)),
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
                visit(span, Err(&e));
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
    read_spans(client, spans, channels, control, |span, result| {
        if let Ok(samples) = result {
            for &i in &span.indices {
                let ch = &channels[i];
                let offset = usize::from(ch.address - span.start);
                staged[i] = samples.decode(offset, ch);
            }
        }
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
        WireValue::Regs(words) if words.len() == 1 => {
            Request::WriteSingleRegister(address, words[0])
        }
        WireValue::Regs(words) => Request::WriteMultipleRegisters(address, words.as_slice().into()),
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

// Only extend a run across explicitly requested, adjacent outputs.
// Leave gaps, read-only registers and unrelated packed bits alone.
fn run_length(items: &[PendingWrite], client: &Link) -> usize {
    let first = &items[0];
    let start = usize::from(first.address);
    let mut count = 0;
    for (i, item) in items.iter().enumerate() {
        let address = usize::from(item.address);
        match (&first.wire, &item.wire) {
            (WireValue::Regs(_), WireValue::Regs(values))
                if client.batch_registers
                    && address == start + count
                    && count + values.len() <= MAX_REGS_PER_WRITE =>
            {
                count += values.len();
            }
            (WireValue::Coil(_), WireValue::Coil(_))
                if client.batch_coils
                    && address == start + count
                    && count < MAX_COILS_PER_WRITE =>
            {
                count += 1;
            }
            (WireValue::Bit { .. }, WireValue::Bit { .. }) if address == start => {}
            _ => return i.max(1),
        }
    }
    items.len()
}

async fn write_run(
    client: &mut Link,
    run: &[PendingWrite],
    inhibit: &AtomicBool,
) -> Result<(), XferError> {
    let address = run[0].address;
    if run.len() == 1 {
        return write_one(client, address, &run[0].wire, Some(inhibit)).await;
    }
    match run[0].wire {
        WireValue::Regs(_) => {
            let mut words = Vec::with_capacity(run.len());
            for item in run {
                if let WireValue::Regs(values) = &item.wire {
                    words.extend_from_slice(values);
                }
            }
            client
                .request(
                    Request::WriteMultipleRegisters(address, words.as_slice().into()),
                    Some(inhibit),
                )
                .await?;
        }
        WireValue::Coil(_) => {
            let values: Vec<_> = run
                .iter()
                .map(|w| matches!(w.wire, WireValue::Coil(true)))
                .collect();
            client
                .request(
                    Request::WriteMultipleCoils(address, values.as_slice().into()),
                    Some(inhibit),
                )
                .await?;
        }
        WireValue::Bit { .. } => {
            let mut and_mask = u16::MAX;
            let mut or_mask = 0;
            for item in run {
                if let WireValue::Bit { bit, on } = item.wire {
                    let mask = 1u16 << bit;
                    and_mask &= !mask;
                    if on {
                        or_mask |= mask;
                    } else {
                        or_mask &= !mask;
                    }
                }
            }
            client
                .masked_write(address, and_mask, or_mask, Some(inhibit))
                .await?;
        }
    }
    Ok(())
}

/// A failed operation must not suppress a retry by the next scan. Preserve
/// newer queued values and their deadband references.
async fn flush_dirty_batch(
    device: &str,
    client: &mut Link,
    mut batch: Vec<PendingWrite>,
    pending: &Mutex<PendingState>,
    outputs_inhibited: &AtomicBool,
    diag: &Mutex<DiagState>,
) -> Result<(), XferError> {
    batch.sort_by_key(|w| {
        (
            match w.wire {
                WireValue::Regs(_) => 0,
                WireValue::Coil(_) => 1,
                WireValue::Bit { .. } => 2,
            },
            w.address,
        )
    });
    let mut cursor = 0;
    while cursor < batch.len() {
        if outputs_inhibited.load(Ordering::Acquire) {
            break;
        }
        let len = run_length(&batch[cursor..], client);
        let run = &mut batch[cursor..cursor + len];
        // A slow first frame may have let newer values accumulate for the
        // rest of the batch. Pick them up before dispatching each run.
        {
            let mut p = pending.lock().expect("pending poisoned");
            for item in run.iter_mut() {
                if let Some(newer) = p.dirty.remove(&item.name) {
                    item.wire = newer.wire;
                    p.coalesced_writes = p.coalesced_writes.saturating_add(1);
                }
            }
        }
        match write_run(client, run, outputs_inhibited).await {
            Ok(()) => {
                if let Ok(mut d) = diag.lock() {
                    d.write_count = d.write_count.saturating_add(1);
                }
            }
            Err(XferError::Inhibited) => break,
            Err(e @ XferError::Transport(_)) => {
                if let Ok(mut p) = pending.lock() {
                    p.last_written.clear();
                    // Never replay the frame whose response was lost. The
                    // remainder never reached the bus. Keep only commands
                    // that have not been superseded or fenced by a stop.
                    if !outputs_inhibited.load(Ordering::Acquire) {
                        for item in batch.into_iter().skip(cursor + len) {
                            p.dirty.entry(item.name.clone()).or_insert(item);
                        }
                    }
                }
                return Err(e);
            }
            Err(e) => {
                // Only explicit rejections of the combined operation
                // permit a retry. Never replay an ambiguous write.
                if len > 1
                    && !matches!(run[0].wire, WireValue::Bit { .. })
                    && matches!(
                        e,
                        XferError::Exception(
                            ExceptionCode::IllegalFunction
                                | ExceptionCode::IllegalDataAddress
                                | ExceptionCode::IllegalDataValue,
                            _
                        )
                    )
                {
                    match &run[0].wire {
                        WireValue::Coil(_) => client.batch_coils = false,
                        WireValue::Regs(_) => client.batch_registers = false,
                        WireValue::Bit { .. } => unreachable!(),
                    }
                    tracing::debug!(
                        device,
                        error = e.message(),
                        "Modbus batch rejected, using per-channel writes"
                    );
                    continue;
                }
                let msg = format!("{}: {}", run[0].name, e.message());
                tracing::debug!(device, error = %msg, "queued write rejected");
                if let Ok(mut p) = pending.lock() {
                    for item in run {
                        if !p.dirty.contains_key(&item.name) {
                            p.last_written.remove(&item.name);
                        }
                    }
                }
                if let Ok(mut d) = diag.lock() {
                    d.protocol_errors = d.protocol_errors.saturating_add(1);
                    d.last_error = Some(msg);
                }
            }
        }
        cursor += len;
    }
    Ok(())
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
    for ch in channels.iter().filter(|c| {
        c.access == ModbusAccess::Write
            && matches!(
                c.kind,
                ModbusChannelKind::Coil | ModbusChannelKind::HoldingRegister
            )
    }) {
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
                ModbusChannelKind::HoldingRegister => {
                    WireValue::Regs(vec![0u16; ch.data_type.register_len() as usize])
                }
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
    config: ModbusConfig,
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
    let mut last_refresh = Instant::now();
    let mut health = HealthTracker::with_flag(unhealthy_threshold(&config), healthy);
    let mut backoff = Backoff::new(initial_backoff(&config), RECONNECT_BACKOFF_CAP);
    let mut link = Some(client);
    let mut retry_at = tokio::time::Instant::now();
    let mut just_polled = false;

    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate tick — connect() already ran the seed poll.
    tick.tick().await;

    loop {
        // Control stays first. If a poll overruns, a permanently ready
        // timer must not starve outputs. Conversely, never let a stream
        // of output notifications starve the next due input poll.
        enum Work {
            Control(Option<CtrlCmd>),
            Poll,
            Write,
        }
        let work = tokio::select! {
            biased;
            cmd = ctrl_rx.recv() => Work::Control(cmd),
            _ = write_notify.notified(), if link.is_some() && just_polled => Work::Write,
            _ = tick.tick() => Work::Poll,
            _ = write_notify.notified(), if link.is_some() && !just_polled => Work::Write,
        };
        just_polled = matches!(work, Work::Poll);
        match work {
            Work::Control(cmd) => match cmd {
                Some(CtrlCmd::Failsafe { ack }) => {
                    // Discard any remaining queued ordinary writes before safe sweep.
                    if let Ok(mut p) = pending.lock() {
                        p.dirty.clear();
                        p.last_written.clear();
                    }
                    let res = match link.as_mut() {
                        Some(client) => do_failsafe(&device, client, &config.channels).await,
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
            Work::Poll => {
                // Reconnect first if the link is down and backoff has elapsed.
                if link.is_none() && tokio::time::Instant::now() >= retry_at {
                    match Link::connect(&config).await {
                        Ok(ctx) => {
                            tracing::info!(device = %device, "modbus transport re-established");
                            link = Some(ctx);
                            spans = plan_spans_with_gap(
                                &config.channels,
                                config.max_span_gap.unwrap_or(DEFAULT_MAX_SPAN_GAP),
                            );
                            if let Ok(mut d) = diag.lock() {
                                d.connected = true;
                            }
                            if let Ok(mut p) = pending.lock() {
                                // Outputs may have watchdog-zeroed during outage;
                                // force next scan push (and wake any waiting dirty writes).
                                p.last_written.clear();
                                if !p.dirty.is_empty() {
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

                // Periodic output refresh: invalidate last_written so a silently
                // power-cycled slave recovers commanded outputs on the next scan.
                if let Some(refresh) = output_refresh {
                    if link.is_some() && last_refresh.elapsed() >= refresh {
                        last_refresh = Instant::now();
                        if let Ok(mut p) = pending.lock() {
                            p.last_written.clear();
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
                        match res {
                            Ok(()) => {
                                backoff.reset();
                                if let Ok(mut d) = diag.lock() {
                                    d.span_count = spans.len() as u16;
                                    d.record_poll_ok(elapsed, interval);
                                }
                                if health.record_success() == HealthTransition::Recovered {
                                    tracing::info!(device = %device, "modbus device recovered; mirror refreshing again");
                                    if let Ok(mut p) = pending.lock() {
                                        p.last_written.clear();
                                    }
                                }
                            }
                            Err(XferError::Inhibited) => continue,
                            Err(e) => {
                                let transport_dead = matches!(e, XferError::Transport(_));
                                note_poll_failure(&device, &mut health, e.message());
                                if let Ok(mut d) = diag.lock() {
                                    d.record_error(&e, health.consecutive_failures());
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
                                        p.last_written.clear();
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
                    if let Ok(mut p) = pending.lock() {
                        p.dirty.clear();
                    }
                    continue;
                }
                let batch: Vec<PendingWrite> = {
                    let mut p = pending.lock().expect("pending poisoned");
                    std::mem::take(&mut p.dirty).into_values().collect()
                };
                if batch.is_empty() {
                    continue;
                }
                if let Some(client) = link.as_mut() {
                    let res = flush_dirty_batch(
                        &device,
                        client,
                        batch,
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

    async fn read_channel(&mut self, channel: &str) -> Result<ChannelValue, IoError> {
        // Virtual diagnostic channels for closed-loop IEC logic (e.g.
        // wiring `FB_PID.track := NOT coupler_ok` for bumpless fault hold).
        if channel == "_healthy" {
            return Ok(ChannelValue::Bool(self.is_healthy()));
        }
        if channel == "_poll_age_ms" {
            let age = self
                .diag
                .lock()
                .ok()
                .and_then(|d| d.last_good_poll)
                .map(|t| t.elapsed().as_millis().min(i32::MAX as u128) as i32)
                .unwrap_or(i32::MAX);
            return Ok(ChannelValue::I32(age));
        }

        let (index, _) = self.channel(channel)?;
        let image = self
            .mirror
            .read()
            .map_err(|_| IoError::Transport("Modbus input image unavailable".into()))?;
        Ok(image[*index])
    }

    async fn write_channel(&mut self, channel: &str, value: ChannelValue) -> Result<(), IoError> {
        if self.outputs_inhibited.load(Ordering::Acquire) {
            return Err(inhibited_output_error());
        }
        if self.task.as_ref().is_some_and(|task| task.is_finished()) {
            return Err(IoError::Transport("modbus poll task gone".into()));
        }
        let (_, ch) = self.channel(channel)?;
        if matches!(
            ch.kind,
            ModbusChannelKind::DiscreteInput | ModbusChannelKind::InputRegister
        ) {
            return Err(IoError::TypeMismatch {
                channel: ch.name.clone(),
                value,
            });
        }
        if ch.access == ModbusAccess::Read {
            return Err(IoError::Protocol(format!(
                "channel '{}' is configured access=read",
                ch.name
            )));
        }
        // Encode + clamp + scale BEFORE deduplicating so tiny float jitter
        // that produces the same integer register word is skipped immediately.
        let wire = encode_wire(ch, value)?;
        let numeric = value.to_f64();

        let should_notify = {
            let mut p = self.pending.lock().expect("pending poisoned");
            if let Some((prev_wire, prev_num)) = p.last_written.get_mut(channel) {
                if *prev_wire == wire {
                    return Ok(());
                }
                if let Some(db) = ch.deadband {
                    if db > 0.0 && (numeric - *prev_num).abs() < db {
                        return Ok(());
                    }
                }
                *prev_wire = wire.clone();
                *prev_num = numeric;
            } else {
                p.last_written
                    .insert(ch.name.clone(), (wire.clone(), numeric));
            }
            let wake = p.dirty.is_empty();
            if let Some(item) = p.dirty.get_mut(channel) {
                item.wire = wire;
                p.coalesced_writes = p.coalesced_writes.saturating_add(1);
            } else {
                p.dirty.insert(
                    ch.name.clone(),
                    PendingWrite {
                        name: ch.name.clone(),
                        address: ch.address,
                        wire,
                    },
                );
            }
            wake
        };
        if should_notify {
            self.write_notify.notify_one();
        }
        Ok(())
    }

    fn is_healthy(&self) -> bool {
        self.healthy.load(Ordering::Relaxed)
    }

    fn inhibit_outputs(&mut self) {
        self.outputs_inhibited.store(true, Ordering::Release);
        if let Ok(mut p) = self.pending.lock() {
            p.dirty.clear();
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
        let _ = tokio::time::timeout(Duration::from_millis(250), self.ctrl_tx.send(CtrlCmd::Stop))
            .await;
        if let Some(mut task) = self.task.take() {
            match tokio::time::timeout(Duration::from_secs(2), &mut task).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    return Err(IoError::Transport(format!(
                        "modbus poll task failed: {error}"
                    )))
                }
                Err(_) => {
                    iocore::abort_and_join(Some(task), "Modbus poller").await?;
                    return Err(IoError::Transport(
                        "modbus poll task did not exit within 2s, aborted".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}

// ============================================================
//  Live one-shot Modbus probe (commissioning & word-order check)
// ============================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

fn format_channel_value(v: ChannelValue) -> String {
    match v {
        ChannelValue::Bool(b) => if b { "TRUE" } else { "FALSE" }.into(),
        ChannelValue::U16(n) => n.to_string(),
        ChannelValue::U32(n) => n.to_string(),
        ChannelValue::I32(n) => n.to_string(),
        ChannelValue::Real(f) => format!("{f:.4}"),
        ChannelValue::F64(f) => format!("{f:.4}"),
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
    if let (Some(kind), Some(address)) = (req.kind, req.address) {
        let count = req.count.unwrap_or(1).clamp(1, MAX_REGS_PER_READ);
        if u32::from(address) + u32::from(count) > 65_536 {
            return Err(IoError::Protocol(format!(
                "probe range {address}..+{count} exceeds 16-bit Modbus address space"
            )));
        }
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
        // An exception is also evidence the addressed station replied.
        return match read_span(&mut client, ModbusChannelKind::HoldingRegister, 0, 1).await {
            Ok(_) | Err(XferError::Exception(_, _)) => Ok(()),
            Err(e) => Err(e.into_io()),
        };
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
                        row.decoded = format_channel_value(values.decode(offset, ch));
                        match values {
                            Samples::Bits(bits) => {
                                row.raw_hex = if bits[offset] { "0x01" } else { "0x00" }.into();
                            }
                            Samples::Words(words) => {
                                let slice = &words[offset..offset + usize::from(unit_len(ch))];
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
            encode_regs(&abcd, ChannelValue::Real(12.7)).unwrap(),
            vec![hi, lo]
        );
        assert_eq!(
            encode_regs(&cdab, ChannelValue::Real(12.7)).unwrap(),
            vec![lo, hi]
        );
        assert_eq!(
            encode_regs(&badc, ChannelValue::Real(12.7)).unwrap(),
            vec![hi.swap_bytes(), lo.swap_bytes()]
        );
        assert_eq!(
            encode_regs(&dcba, ChannelValue::Real(12.7)).unwrap(),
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
            encode_regs(&u16_ch, ChannelValue::I32(-1)).unwrap(),
            vec![0]
        );
        assert_eq!(
            encode_regs(&u16_ch, ChannelValue::Real(-5.5)).unwrap(),
            vec![0]
        );
        assert_eq!(
            encode_regs(&u16_ch, ChannelValue::I32(90_000)).unwrap(),
            vec![u16::MAX]
        );

        let i16_ch = reg("signed", 0, ModbusDataType::I16, ModbusWordOrder::HiLo);
        assert_eq!(
            encode_regs(&i16_ch, ChannelValue::I32(40_000)).unwrap(),
            vec![i16::MAX as u16]
        );
        assert_eq!(
            encode_regs(&i16_ch, ChannelValue::I32(-40_000)).unwrap(),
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
            encode_regs(&ch, ChannelValue::Real(5.0)).unwrap(),
            vec![16000]
        );
        // Over-range clamped cleanly to 10.0 V (32000 counts) and 0.0 V (0 counts).
        assert_eq!(
            encode_regs(&ch, ChannelValue::Real(12.5)).unwrap(),
            vec![32000]
        );
        assert_eq!(encode_regs(&ch, ChannelValue::Real(-2.0)).unwrap(), vec![0]);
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
        ModbusDevice {
            name: "test".into(),
            mirror: Arc::new(RwLock::new(vec![ChannelValue::U16(0); channels.len()])),
            channels: channels
                .into_iter()
                .enumerate()
                .map(|(i, (name, ch))| (name, (i, ch)))
                .collect(),
            healthy: Arc::new(AtomicBool::new(true)),
            outputs_inhibited: Arc::new(AtomicBool::new(false)),
            pending: Arc::new(Mutex::new(PendingState::default())),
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
            let p = dev.pending.lock().unwrap();
            assert_eq!(p.dirty.len(), 1);
            assert_eq!(p.dirty["ao1"].wire, WireValue::Regs(vec![100]));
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
        dev.pending.lock().unwrap().dirty.clear();
        // 0.2 < 0.5 deadband -> suppressed!
        dev.write_channel("ao_db", ChannelValue::Real(10.2))
            .await
            .unwrap();
        assert!(dev.pending.lock().unwrap().dirty.is_empty());
        // 0.6 >= 0.5 deadband -> queued!
        dev.write_channel("ao_db", ChannelValue::Real(10.6))
            .await
            .unwrap();
        assert!(dev.pending.lock().unwrap().dirty.contains_key("ao_db"));
    }

    #[tokio::test]
    async fn evicted_entry_gets_rewritten() {
        let mut dev = mailbox_device();
        dev.write_channel("ao1", ChannelValue::I32(5))
            .await
            .unwrap();
        dev.pending.lock().unwrap().dirty.clear();
        dev.pending.lock().unwrap().last_written.remove("ao1");
        dev.write_channel("ao1", ChannelValue::I32(5))
            .await
            .unwrap();
        assert!(dev.pending.lock().unwrap().dirty.contains_key("ao1"));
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
        assert!(p.dirty.is_empty());
        assert!(p.last_written.is_empty());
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
