//! Single owner for Modbus request timing and acknowledgement checks.
//! The same link serves the seed, periodic reads, output batches and stop.

use super::dispatch::BatchLimits;
use super::{establish, request_timeout, ModbusConfig, ModbusTransport, XferError};
#[cfg(windows)]
use iocore::realtime::AsyncDeadlineTimer;
use iocore::IoError;
use project::{ModbusParity, ModbusStopBits};
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_modbus::{
    client::{Client, Context},
    ExceptionCode, Request, Response,
};

/// Reads on the client are always waiting for a reply. Report EOF here:
/// tokio-modbus 0.17 otherwise calls last_os_error() on a clean peer close,
/// which can report a stale socket error or even "operation successful".
#[derive(Debug)]
pub(super) struct TcpReplies(pub(super) TcpStream);

impl AsyncRead for TcpReplies {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let space = buf.remaining();
        std::task::ready!(Pin::new(&mut self.0).poll_read(cx, buf))?;
        if space != 0 && space == buf.remaining() {
            return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for TcpReplies {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

pub(super) struct Link {
    context: Context,
    timeout: Duration,
    settle: Duration,
    next_request: Instant,
    #[cfg(windows)]
    timer: Option<AsyncDeadlineTimer>,
    pub(super) ordinary_limits: BatchLimits,
    pub(super) stop_limits: BatchLimits,
    mask_write: bool,
}

// Modbus over Serial Line v1.02 §2.5.1.1. Use at least the standard
// 11-bit character even for common 8N1 adapters. Round UP to avoid
// shortening t3.5. An explicitly slower slave can require more time.
fn minimum_silence(transport: &ModbusTransport) -> Duration {
    let ModbusTransport::Rtu(port) = transport else {
        return Duration::ZERO;
    };
    if port.baud_rate > 19_200 {
        return Duration::from_micros(1_750);
    }
    let long_char = port.stop_bits == ModbusStopBits::Two && port.parity != ModbusParity::None;
    let bits = if long_char { 12_u64 } else { 11 };
    Duration::from_nanos((bits * 3_500_000_000).div_ceil(u64::from(port.baud_rate)))
}

impl Link {
    pub(super) async fn connect(config: &ModbusConfig) -> Result<Self, IoError> {
        let timeout = request_timeout(config);
        let context = establish(&config.transport, config.slave_id, timeout).await?;
        let silence = minimum_silence(&config.transport);
        Ok(Self {
            context,
            timeout,
            settle: silence.max(Duration::from_millis(
                config.inter_frame_delay_ms.unwrap_or(0).into(),
            )),
            next_request: Instant::now() + silence,
            #[cfg(windows)]
            timer: AsyncDeadlineTimer::open()
                .inspect_err(|error| tracing::warn!(%error, "using Tokio for Modbus timing"))
                .ok(),
            ordinary_limits: BatchLimits::NORMAL,
            stop_limits: BatchLimits::default(),
            mask_write: true,
        })
    }

    /// The single link owner waits for polls, output refresh and wire
    /// turnaround in sequence. On Windows a coarse async sleep can turn a
    /// 5 ms deadline into a 15.6 ms wait on a quiet connection.
    pub(super) async fn wait_until(&mut self, deadline: Instant) {
        #[cfg(windows)]
        if let Some(timer) = &mut self.timer {
            match timer.wait(deadline.into_std()).await {
                Ok(()) => return,
                Err(error) => {
                    tracing::warn!(%error, "using Tokio for Modbus timing");
                    self.timer = None;
                }
            }
        }
        tokio::time::sleep_until(deadline).await;
    }

    /// `inhibit` is supplied only for ordinary output operations, including
    /// all frames in a fallback. Never admit a queued write after a stop
    /// arrived during the turnaround delay.
    pub(super) async fn request(
        &mut self,
        req: Request<'_>,
        inhibit: Option<&AtomicBool>,
    ) -> Result<Response, XferError> {
        if !self.settle.is_zero() && Instant::now() < self.next_request {
            self.wait_until(self.next_request).await;
        }
        if inhibit.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(XferError::Inhibited);
        }
        // Only borrowed payloads are used for multi-writes, so cloning
        // retains the echo fields without copying a frame's worth of data.
        let result = tokio::time::timeout(self.timeout, self.context.call(req.clone())).await;
        if !self.settle.is_zero() {
            self.next_request = Instant::now() + self.settle;
        }
        let response = match result {
            Err(_) => {
                return Err(XferError::Transport(format!(
                    "FC{:02} request timed out after {}ms",
                    req.function_code().value(),
                    self.timeout.as_millis()
                )))
            }
            Ok(Err(tokio_modbus::Error::Transport(e)))
                if e.kind() == io::ErrorKind::UnexpectedEof =>
            {
                return Err(XferError::Transport(format!(
                    "FC{:02} link closed before the reply",
                    req.function_code().value()
                )))
            }
            Ok(Err(e)) => {
                return Err(XferError::Transport(format!(
                    "FC{:02} transfer failed: {e}",
                    req.function_code().value()
                )))
            }
            Ok(Ok(Err(code))) => {
                return Err(XferError::Exception(
                    code,
                    format!(
                        "modbus exception: {code} (FC{:02})",
                        req.function_code().value()
                    ),
                ))
            }
            Ok(Ok(Ok(response))) => response,
        };

        // tokio-modbus 0.17's Reader/Writer helpers check quantities and
        // echoes only with debug_assert. Enforce the same contract in
        // release, without panicking in debug or counting a wrong echo
        // as a successful write. A bad reply can indicate a stale frame.
        let valid = match (&req, &response) {
            (Request::ReadCoils(_, n), Response::ReadCoils(bits))
            | (Request::ReadDiscreteInputs(_, n), Response::ReadDiscreteInputs(bits)) => {
                bits.len() == usize::from(*n).next_multiple_of(8)
            }
            (Request::ReadHoldingRegisters(_, n), Response::ReadHoldingRegisters(values))
            | (Request::ReadInputRegisters(_, n), Response::ReadInputRegisters(values)) => {
                values.len() == usize::from(*n)
            }
            (Request::WriteSingleCoil(a, v), Response::WriteSingleCoil(b, w)) => a == b && v == w,
            (Request::WriteSingleRegister(a, v), Response::WriteSingleRegister(b, w)) => {
                a == b && v == w
            }
            (Request::WriteMultipleCoils(a, v), Response::WriteMultipleCoils(b, n)) => {
                a == b && v.len() == usize::from(*n)
            }
            (Request::WriteMultipleRegisters(a, v), Response::WriteMultipleRegisters(b, n)) => {
                a == b && v.len() == usize::from(*n)
            }
            (Request::MaskWriteRegister(a, x, y), Response::MaskWriteRegister(b, u, v)) => {
                a == b && x == u && y == v
            }
            _ => false,
        };
        if !valid {
            return Err(XferError::Transport(format!(
                "FC{:02} response length or write acknowledgement does not match request",
                req.function_code().value()
            )));
        }
        Ok(response)
    }

    /// FC22 lets the slave preserve unrelated bits atomically. Older
    /// devices may only offer FC03+FC06. In that case read the live word
    /// immediately before writing it, never a past poll or a guessed zero.
    pub(super) async fn masked_write(
        &mut self,
        address: u16,
        and_mask: u16,
        or_mask: u16,
        inhibit: Option<&AtomicBool>,
    ) -> Result<(), XferError> {
        if self.mask_write {
            let req = Request::MaskWriteRegister(address, and_mask, or_mask);
            match self.request(req, inhibit).await {
                Ok(_) => return Ok(()),
                Err(XferError::Exception(ExceptionCode::IllegalFunction, _)) => {
                    self.mask_write = false
                }
                Err(e) => return Err(e),
            }
        }
        let response = self
            .request(Request::ReadHoldingRegisters(address, 1), inhibit)
            .await?;
        let Response::ReadHoldingRegisters(words) = response else {
            unreachable!("request validated the reply")
        };
        let value = (words[0] & and_mask) | (or_mask & !and_mask);
        self.request(Request::WriteSingleRegister(address, value), inhibit)
            .await?;
        Ok(())
    }
}
