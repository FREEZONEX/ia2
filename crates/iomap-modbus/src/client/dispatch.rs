//! Resume a sparse output batch after a poll without restarting from
//! the lowest address. Only complete register values cross a frame boundary.
use super::*;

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
                    && count + values.as_slice().len() <= MAX_REGS_PER_WRITE =>
            {
                count += values.as_slice().len();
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
                    Some(inhibit),
                )
                .await?;
        }
        WireValue::Coil(_) => {
            let mut values = [false; MAX_COILS_PER_WRITE];
            for (dst, item) in values.iter_mut().zip(run) {
                *dst = matches!(item.wire, WireValue::Coil(true));
            }
            client
                .request(
                    Request::WriteMultipleCoils(address, (&values[..run.len()]).into()),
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

impl WriteBatch {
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
            let mut len = run_length(&batch[cursor..], client);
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
            match write_run(client, run, outputs_inhibited).await {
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
