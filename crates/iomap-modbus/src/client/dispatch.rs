//! Resume a sparse output batch after a poll without restarting from
//! the lowest address. Only complete register values cross a frame boundary.
use super::*;

/// Zero disables grouping. A single channel always keeps its natural
/// wire width (including a two-word FC16 or a masked bit).
#[derive(Clone, Copy, Default)]
pub(super) struct BatchLimits {
    registers: usize,
    coils: usize,
}

impl BatchLimits {
    pub(super) const NORMAL: Self = Self {
        registers: MAX_REGS_PER_WRITE,
        coils: MAX_COILS_PER_WRITE,
    };
}

pub(super) struct WriteBatch {
    items: Vec<PendingWrite>,
    cursor: usize,
}

impl WriteBatch {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            items: Vec::with_capacity(capacity),
            cursor: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.items.clear();
        self.cursor = 0;
    }

    pub(super) async fn ready(&self, notify: &Notify) {
        if self.cursor == self.items.len() {
            notify.notified().await;
        }
    }
}

// Only extend a run across explicitly requested, adjacent outputs.
// Leave gaps, read-only registers and unrelated packed bits alone.
fn run_length(items: &[PendingWrite], limits: BatchLimits) -> usize {
    let first = &items[0];
    let start = usize::from(first.address);
    let mut count = 0;
    for (i, item) in items.iter().enumerate() {
        let address = usize::from(item.address);
        match (&first.wire, &item.wire) {
            (WireValue::Regs(_), WireValue::Regs(values))
                if address == start + count
                    && count + values.as_slice().len() <= limits.registers =>
            {
                count += values.as_slice().len();
            }
            (WireValue::Coil(_), WireValue::Coil(_))
                if address == start + count && count < limits.coils =>
            {
                count += 1;
            }
            (WireValue::Bit { .. }, WireValue::Bit { .. }) if address == start => {}
            _ => return i.max(1),
        }
    }
    items.len()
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

async fn write_run(
    client: &mut Link,
    run: &[PendingWrite],
    inhibit: Option<&AtomicBool>,
) -> Result<(), XferError> {
    let address = run[0].address;
    if run.len() == 1 {
        return write_one(client, address, &run[0].wire, inhibit).await;
    }
    match run[0].wire {
        WireValue::Regs(_) => {
            let mut words = [0; MAX_REGS_PER_WRITE];
            let mut count = 0;
            for item in run {
                if let WireValue::Regs(values) = &item.wire {
                    let src = values.as_slice();
                    words[count..count + src.len()].copy_from_slice(src);
                    count += src.len();
                }
            }
            client
                .request(
                    Request::WriteMultipleRegisters(address, (&words[..count]).into()),
                    inhibit,
                )
                .await?;
            client.stop_limits.registers = client.stop_limits.registers.max(count);
        }
        WireValue::Coil(_) => {
            let mut values = [false; MAX_COILS_PER_WRITE];
            for (dst, item) in values.iter_mut().zip(run) {
                *dst = matches!(item.wire, WireValue::Coil(true));
            }
            client
                .request(
                    Request::WriteMultipleCoils(address, (&values[..run.len()]).into()),
                    inhibit,
                )
                .await?;
            client.stop_limits.coils = client.stop_limits.coils.max(run.len());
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
                .masked_write(address, and_mask, or_mask, inhibit)
                .await?;
        }
    }
    Ok(())
}

/// These exceptions reject the combined request before applying it.
/// Never split or replay a write on an ambiguous acknowledgement.
fn retry_separately(client: &mut Link, run: &[PendingWrite], error: &XferError) -> bool {
    if run.len() < 2
        || !matches!(
            error,
            XferError::Exception(
                ExceptionCode::IllegalFunction
                    | ExceptionCode::IllegalDataAddress
                    | ExceptionCode::IllegalDataValue,
                _
            )
        )
    {
        return false;
    }
    match run[0].wire {
        WireValue::Coil(_) => {
            client.ordinary_limits.coils = 0;
            client.stop_limits.coils = 0;
        }
        WireValue::Regs(_) => {
            client.ordinary_limits.registers = 0;
            client.stop_limits.registers = 0;
        }
        WireValue::Bit { .. } => return false,
    }
    true
}

impl WriteBatch {
    /// Stop and trip take over the preallocated batch. Keep declaration
    /// order, never consult the ordinary mailbox, and never bridge a gap.
    pub(super) async fn send_failsafe(
        &mut self,
        device: &str,
        channels: &[ModbusChannel],
        link: Option<&mut Link>,
    ) -> Result<(), XferError> {
        self.clear();
        let Some(client) = link else {
            return if channels.iter().any(needs_stop_write) {
                Err(XferError::Transport(
                    "modbus connection down (reconnecting)".into(),
                ))
            } else {
                Ok(())
            };
        };
        let mut first_error = None;
        for (index, ch) in channels
            .iter()
            .enumerate()
            .filter(|(_, ch)| needs_stop_write(ch))
        {
            match stop_wire(ch) {
                Ok(wire) => self.items.push(PendingWrite {
                    index,
                    address: ch.address,
                    wire,
                    epoch: 0, // Only ordinary writes update the mailbox diagnostics.
                }),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        let mut rest = self.items.as_slice();
        while !rest.is_empty() {
            // Never discover FC15/FC16 support during shutdown. Some peers
            // simply close the connection on an unsupported function.
            let (run, tail) = rest.split_at(run_length(rest, client.stop_limits));
            match write_run(client, run, None).await {
                Ok(()) => {}
                Err(e) if retry_separately(client, run, &e) => continue,
                Err(mut e) => {
                    // Include the failing group in the IDE/edge receipt, not
                    // just the server log. Preserve the original error class.
                    let start = &channels[run[0].index];
                    if let XferError::Exception(_, msg)
                    | XferError::Transport(msg)
                    | XferError::Protocol(msg) = &mut e
                    {
                        msg.push_str(&format!(
                            " (stop write starting at {:?}, offset {}, channels: {})",
                            start.name,
                            start.address,
                            run.len()
                        ));
                    }
                    tracing::warn!(device, error = e.message(), "Modbus stop write unconfirmed");
                    if matches!(e, XferError::Transport(_)) {
                        first_error = Some(e);
                        break;
                    }
                    first_error.get_or_insert(e);
                }
            }
            rest = tail;
        }
        self.clear();
        first_error.map_or(Ok(()), Err)
    }

    /// A failed operation must not suppress a retry by the next scan. Preserve
    /// newer queued values and their deadband references.
    pub(super) async fn send_next(
        &mut self,
        device: &str,
        channels: &[ModbusChannel],
        client: &mut Link,
        pending: &Mutex<PendingState>,
        outputs_inhibited: &AtomicBool,
        diag: &Mutex<DiagState>,
    ) -> Result<(), XferError> {
        if self.cursor == self.items.len() {
            self.clear();
            pending
                .lock()
                .expect("pending poisoned")
                .drain(&mut self.items);
            self.items.sort_unstable_by_key(|w| {
                (
                    match w.wire {
                        WireValue::Regs(_) => 0,
                        WireValue::Coil(_) => 1,
                        WireValue::Bit { .. } => 2,
                    },
                    w.address,
                )
            });
        }
        while self.cursor < self.items.len() {
            let cursor = self.cursor;
            let batch = &mut self.items;
            if outputs_inhibited.load(Ordering::Acquire) {
                break;
            }
            let mut len = run_length(&batch[cursor..], client.ordinary_limits);
            // A slow first frame may have let newer values accumulate for the
            // rest of the batch. Pick them up before dispatching each run.
            {
                let mut p = pending.lock().expect("pending poisoned");
                for (i, item) in batch[cursor..cursor + len].iter_mut().enumerate() {
                    // Do not send an old queued value after a newer command
                    // failed conversion. Split around it, preserving addresses.
                    if !p.update(item) {
                        len = i;
                        break;
                    }
                }
            }
            if len == 0 {
                self.cursor += 1;
                continue;
            }
            let run = &batch[cursor..cursor + len];
            match write_run(client, run, Some(outputs_inhibited)).await {
                Ok(()) => {
                    if let Ok(mut d) = diag.lock() {
                        d.output_result(channels, run, None);
                    }
                }
                Err(XferError::Inhibited) => break,
                Err(e @ XferError::Transport(_)) => {
                    if let Ok(mut d) = diag.lock() {
                        d.output_result(channels, run, Some(&e));
                    }
                    if let Ok(mut p) = pending.lock() {
                        p.refresh();
                        // Never replay the frame whose response was lost. The
                        // remainder never reached the bus. Keep only commands
                        // that have not been superseded or fenced by a stop.
                        if !outputs_inhibited.load(Ordering::Acquire) {
                            for item in batch.drain(cursor + len..) {
                                p.restore_unsent(item);
                            }
                        }
                    }
                    self.clear();
                    return Err(e);
                }
                Err(e) => {
                    if retry_separately(client, run, &e) {
                        tracing::debug!(
                            device,
                            error = e.message(),
                            "Modbus batch rejected, using per-channel writes"
                        );
                        continue;
                    }
                    let msg = format!("{}: {}", channels[run[0].index].name, e.message());
                    tracing::debug!(device, error = %msg, "queued write rejected");
                    if let Ok(mut p) = pending.lock() {
                        for item in run.iter() {
                            p.rejected(item.index);
                        }
                    }
                    if let Ok(mut d) = diag.lock() {
                        d.protocol_errors = d.protocol_errors.saturating_add(1);
                        d.last_error = Some(msg);
                        d.output_result(channels, run, Some(&e));
                    }
                }
            }
            self.cursor += len;
            // Return to the controller after each wire operation. The next
            // poll can run without losing progress through sparse outputs.
            return Ok(());
        }
        self.clear();
        Ok(())
    }
}
