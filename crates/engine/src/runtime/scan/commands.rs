//! Drain bounded command batches before sampling process inputs.
use super::*;

/// Keep only the current pulse per resolved slot. The deadline index lets
/// the scan check for expired pulses without walking long-running timers.
#[derive(Default)]
pub(super) struct PulseDeadlines {
    slots: HashMap<VarSlot, Instant>,
    deadlines: BTreeMap<(Instant, VarSlot), Option<usize>>,
}

impl PulseDeadlines {
    pub(super) fn reset_retained(&self, raw: &mut [u64]) {
        // Only live pulses have deadlines. The scan records each optional
        // RETAIN index once, when it applies the write to the VM.
        for &index in self.deadlines.values().flatten() {
            raw[index] = 0;
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub(super) fn clear(&mut self, slot: VarSlot) {
        if let Some(deadline) = self.slots.remove(&slot) {
            self.deadlines.remove(&(deadline, slot));
        }
    }

    pub(super) fn set(
        &mut self,
        slot: VarSlot,
        deadline: Option<Instant>,
        retained: Option<usize>,
    ) {
        self.clear(slot);
        if let Some(deadline) = deadline {
            self.slots.insert(slot, deadline);
            self.deadlines.insert((deadline, slot), retained);
        }
    }

    pub(super) fn pop_expired(&mut self, now: Instant) -> Option<VarSlot> {
        let (&(deadline, slot), _) = self.deadlines.first_key_value()?;
        if deadline > now {
            return None;
        }
        self.clear(slot);
        Some(slot)
    }
}

/// Device-free runs can serve commands between PLC ticks. Refresh on
/// demand so a slow, idle program still sleeps until its next sample.
const IDLE_WINDOW: Duration = Duration::from_millis(1);

/// A wake is not a fresh allowance. Never refill per message.
pub(super) struct Allowance {
    pub(super) since: Instant,
    commands: usize,
    resets: usize,
}

impl Allowance {
    pub(super) fn new(since: Instant) -> Self {
        Self {
            since,
            commands: COMMANDS_PER_ROUND,
            resets: PULSE_RESETS_PER_ROUND,
        }
    }
}

impl Scan<'_> {
    fn idle_window(&self, paused: bool) -> Option<Duration> {
        // Health includes disconnected devices. Do not switch service
        // rates when a configured adapter drops out or comes back.
        if self.io.health.is_empty() && self.devices.is_empty() {
            Some(IDLE_WINDOW)
        } else if paused {
            Some(PAUSED_PERIOD)
        } else if self.long_period() {
            Some(SNAPSHOT_PERIOD)
        } else {
            None
        }
    }

    /// The scan owns both queues. Wake for the next admission window
    /// only if there is unserved work. Later commands bring their own wake.
    pub(super) fn service_before(&self, target: Instant, paused: bool) -> Instant {
        let pulse = if self.task.scan_clock.is_system() {
            self.pulses
                .deadlines
                .first_key_value()
                .map(|(&(at, _), _)| at)
        } else {
            None
        };
        let mut next = target;
        if self.allowance.resets > 0 {
            if let Some(deadline) = pulse {
                next = next.min(deadline);
            }
        }
        if !self.task.cmd_rx.is_empty() || (self.allowance.resets == 0 && pulse.is_some()) {
            if let Some(window) = self.idle_window(paused) {
                next = next.min(self.allowance.since + window);
            }
        }
        next
    }

    /// FIFO ordering, with at least one command allowed at short bus periods.
    pub(super) fn drain(&mut self, paused: bool) {
        let window = self.idle_window(paused);
        if let Some(span) = window {
            let now = self.task.scan_clock.now();
            if now >= self.allowance.since + span {
                self.allowance = Allowance::new(now);
            }
        }
        let started = Instant::now();
        let deadline = self.task.expected_cycle.or(window).map(|t| started + t / 8);
        for index in 0..self.allowance.commands {
            if self.stop_requested() || (index > 0 && deadline.is_some_and(|t| Instant::now() >= t))
            {
                break;
            }
            let Some(command) = receive_ready(&mut self.task.cmd_rx) else {
                break;
            };
            self.allowance.commands -= 1;
            self.apply_command(command);
        }
        if self.stop_requested() {
            return;
        }
        // Overwrites supersede older pulse deadlines when they reach the VM.
        for _ in 0..self.allowance.resets {
            let Some((unit, slot)) = self.pulses.pop_expired(started) else {
                break;
            };
            self.allowance.resets -= 1;
            let name = self.meta[unit].var(slot).map_or("?", |v| &v.name);
            match self.vms[unit].write_variable(slot, 0) {
                Ok(()) => {
                    self.task.state.retain.mark_write(unit, slot);
                    if let Some(device) = self.io.undelivered_device(unit, slot, self.devices) {
                        tracing::warn!(variable=%name,%device,"pulse reset applied to VM but device delivery is unconfirmed");
                    }
                }
                Err(trap) => tracing::warn!(variable=%name,?trap,"pulse reset write failed"),
            }
        }
    }

    fn apply_command(&mut self, command: RuntimeCommand) {
        let operations = self.task.state.operations.as_deref();
        let visible = &self.task.state.forces;
        match command {
            RuntimeCommand::SdoHandle { name, ack } => {
                if ack.is_closed() {
                    return;
                }
                let result = self
                    .devices
                    .iter()
                    .find(|d| d.name() == name)
                    .ok_or(iocore::sdo::SdoError::NotFound(name))
                    .and_then(|device| {
                        if !device.is_healthy() {
                            return Err(iocore::sdo::SdoError::Unavailable(
                                "device unhealthy".into(),
                            ));
                        }
                        device
                            .sdo_upload_handle()
                            .ok_or(iocore::sdo::SdoError::Unsupported)
                    });
                let _ = ack.send(result);
            }
            RuntimeCommand::WriteVariable {
                name,
                value,
                pulse_ms,
                ack,
            } => {
                let result =
                    self.bindings
                        .writable(&name, operations)
                        .and_then(|target @ (unit, slot)| {
                            let value = self.policy.apply(&name, target, value)?;
                            let bits = encode_write(&self.meta[unit], slot, &name, value)?;
                            self.vms[unit]
                                .write_variable_raw(slot, bits)
                                .map_err(|trap| RuntimeWriteError::Vm(format!("{trap:?}")))?;
                            let retained = self.task.state.retain.mark_write(unit, slot);
                            self.pulses.set(
                                target,
                                pulse_ms
                                    .map(|ms| Instant::now() + Duration::from_millis(ms.into())),
                                retained,
                            );
                            Ok(WriteOutcome {
                                sample_after: self.snapshots.sequence,
                                value,
                                undelivered_device: self.io.undelivered_device(
                                    unit,
                                    slot,
                                    self.devices,
                                ),
                            })
                        });
                let _ = ack.send(result);
            }
            RuntimeCommand::ForceVariable { name, value, ack } => {
                let result = self
                    .bindings
                    .writable(&name, operations)
                    .and_then(|(unit, slot)| {
                        let bits = encode_write(&self.meta[unit], slot, &name, value)?;
                        // A force made through any alias must be visible
                        // under the same spelling as the published tag.
                        let symbol = self.meta[unit].var(slot).expect("resolved public tag");
                        let name = self
                            .bindings
                            .snapshot_name(&self.task.units[unit].instance, &symbol.name);
                        let write = self.vms[unit]
                            .prepare_write(slot, bits)
                            .map_err(|trap| RuntimeWriteError::Vm(format!("{trap:?}")))?;
                        self.forced[unit].insert(slot, write);
                        visible.set(name, Some(value));
                        Ok(value)
                    });
                let _ = ack.send(result);
            }
            RuntimeCommand::UnforceVariable { name, ack } => {
                let result = self.bindings.lookup(&name).map(|target| {
                    if let Some((unit, slot)) = target {
                        if self.forced[unit].swap_remove(&slot).is_some() {
                            let symbol = self.meta[unit].var(slot).expect("resolved public tag");
                            let name = self
                                .bindings
                                .snapshot_name(&self.task.units[unit].instance, &symbol.name);
                            visible.set(name, None);
                        }
                    }
                });
                let _ = ack.send(result);
            }
            RuntimeCommand::InjectScanStall {
                stall_ms,
                scans,
                ack,
            } => {
                self.stall.ms = stall_ms.min(MAX_INJECT_STALL_MS);
                self.stall.remaining = scans.min(MAX_INJECT_SCANS);
                tracing::warn!(
                    requested_ms = stall_ms,
                    requested_scans = scans,
                    stall_ms = self.stall.ms,
                    scans = self.stall.remaining,
                    "scan-stall injection armed"
                );
                let _ = ack.send(());
            }
        }
    }

    /// Charge a deliberate delay once per due tick, including multi-task ticks.
    pub(super) async fn stall_if_requested(&mut self, now: Instant) {
        if self.stall.remaining == 0 || !self.clocks.iter().any(|c| c.next_due <= now) {
            return;
        }
        self.stall.remaining -= 1;
        let mut left = Duration::from_millis(self.stall.ms);
        while !left.is_zero() && !self.stop_requested() {
            let slice = left.min(INJECT_STALL_SLICE);
            tokio::time::sleep(slice).await;
            left -= slice;
        }
    }
}
