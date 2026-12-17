//! Bound channel slots and one mailbox handoff per PROGRAM invocation.
//! Neither the scan nor the worker holds a guard during transport I/O.
use super::*;
use iocore::{ChannelTransfer, ProcessImage};
use project::ModbusDiagnostic;

#[derive(Debug, Default, Clone)]
struct Slot {
    last: Option<(WireValue, f64)>,
    next: Option<PendingWrite>,
    // At most one index in ready, even if an earlier batch takes the
    // latest command or the PLC invalidates a value before dispatch.
    queued: bool,
    invalid: bool,
}

#[derive(Debug)]
pub(super) struct PendingState {
    slots: Vec<Slot>,
    ready: Vec<usize>,
    epoch: u64,
    pub(super) coalesced_writes: u64,
}

impl PendingState {
    pub(super) fn new(count: usize) -> Self {
        Self {
            slots: vec![Slot::default(); count],
            ready: Vec::with_capacity(count),
            epoch: 0,
            coalesced_writes: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn last(&self, index: usize) -> Option<WireValue> {
        self.slots[index].last.map(|(wire, _)| wire)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ready.is_empty()
    }

    fn stage(&mut self, item: PendingWrite) {
        let slot = &mut self.slots[item.index];
        if !slot.queued {
            slot.queued = true;
            self.ready.push(item.index);
        }
        if slot.next.replace(item).is_some() {
            self.coalesced_writes = self.coalesced_writes.saturating_add(1);
        }
    }

    pub(super) fn drain(&mut self, batch: &mut Vec<PendingWrite>) {
        for i in self.ready.drain(..) {
            let slot = &mut self.slots[i];
            slot.queued = false;
            if let Some(item) = slot.next.take() {
                batch.push(item);
            }
        }
    }

    /// The worker calls this just before each run. An invalid replacement
    /// cancels an earlier unsent command rather than silently reviving it.
    pub(super) fn update(&mut self, item: &mut PendingWrite) -> bool {
        let slot = &mut self.slots[item.index];
        if let Some(newer) = slot.next.take() {
            *item = newer;
            self.coalesced_writes = self.coalesced_writes.saturating_add(1);
        }
        !slot.invalid
    }

    pub(super) fn restore_unsent(&mut self, item: PendingWrite) {
        let slot = &self.slots[item.index];
        if !slot.invalid && slot.next.is_none() {
            self.stage(item);
        }
    }

    pub(super) fn rejected(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        if slot.next.is_none() {
            slot.last = None;
        }
    }

    pub(super) fn refresh(&mut self) {
        for slot in &mut self.slots {
            slot.last = None;
        }
    }

    pub(super) fn discard(&mut self) {
        for i in self.ready.drain(..) {
            self.slots[i].queued = false;
            self.slots[i].next = None;
        }
    }
}

struct Sample<'a> {
    values: std::sync::RwLockReadGuard<'a, Vec<ChannelValue>>,
    healthy: bool,
    fresh: bool,
    age: i32,
}

fn diagnostic(point: ModbusDiagnostic, healthy: bool, age: i32) -> ChannelValue {
    match point {
        ModbusDiagnostic::Healthy => ChannelValue::Bool(healthy),
        ModbusDiagnostic::PollAgeMs => ChannelValue::I32(age),
    }
}

impl ModbusDevice {
    /// No image is available yet. Never present a PLC initializer or
    /// a retained value as a successful poll of this device.
    pub fn offline_diagnostic(point: ModbusDiagnostic) -> ChannelValue {
        diagnostic(point, false, i32::MAX)
    }

    fn sample_image(&self) -> Result<Sample<'_>, IoError> {
        let values = self
            .mirror
            .read()
            .map_err(|_| IoError::Transport("Modbus input image unavailable".into()))?;
        let d = self
            .diag
            .lock()
            .map_err(|_| IoError::Transport("Modbus diagnostics unavailable".into()))?;
        Ok(Sample {
            values,
            healthy: self.is_healthy(),
            fresh: d.connected && d.consecutive_failures == 0 && d.polls_healthy,
            age: d.last_good_poll.map_or(i32::MAX, |t| {
                t.elapsed().as_millis().min(i32::MAX as u128) as i32
            }),
        })
    }

    fn sample_point(
        image: &Sample<'_>,
        index: Option<usize>,
        name: &str,
    ) -> Result<ChannelValue, IoError> {
        match index {
            Some(i) => image
                .values
                .get(i)
                .copied()
                .ok_or_else(|| IoError::UnknownChannel(name.into())),
            None => ModbusDiagnostic::from_channel(name)
                .map(|point| diagnostic(point, image.healthy, image.age))
                .ok_or_else(|| IoError::UnknownChannel(name.into())),
        }
    }

    pub(super) fn read_one(&self, name: &str) -> Result<ChannelValue, IoError> {
        Self::sample_point(&self.sample_image()?, self.resolve(name), name)
    }

    fn enqueue(
        &self,
        p: &mut PendingState,
        index: usize,
        ch: &ModbusChannel,
        value: ChannelValue,
    ) -> Result<(), IoError> {
        if self.outputs_inhibited.load(Ordering::Acquire) {
            return Err(inhibited_output_error());
        }
        if self.task.as_ref().is_some_and(|task| task.is_finished()) {
            return Err(IoError::Transport("modbus poll task gone".into()));
        }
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

        let slot = &mut p.slots[index];
        let wire = match encode_wire(ch, value) {
            Ok(wire) => wire,
            Err(error) => {
                slot.next = None;
                slot.last = None;
                if !slot.invalid {
                    slot.invalid = true;
                    p.epoch = p.epoch.saturating_add(1);
                    if let Ok(mut d) = self.diag.lock() {
                        d.unconfirmed
                            .insert(ch.name.clone(), (p.epoch, error.to_string()));
                        d.update_health();
                    }
                }
                return Err(error);
            }
        };
        if slot.invalid {
            slot.invalid = false;
            if let Ok(mut d) = self.diag.lock() {
                if let Some((_, error)) = d.unconfirmed.get_mut(&ch.name) {
                    *error = "waiting for a valid replacement write".into();
                }
            }
        }

        // Deadband is measured in engineering units. The equality test
        // uses the actual encoded representation, including saturation.
        let numeric = value.to_f64();
        if let Some((previous, raw)) = slot.last {
            if previous == wire || ch.deadband.is_some_and(|db| (numeric - raw).abs() < db) {
                return Ok(());
            }
        }
        slot.last = Some((wire, numeric));
        p.stage(PendingWrite {
            index,
            address: ch.address,
            epoch: p.epoch,
            wire,
        });
        Ok(())
    }

    fn submit<T>(&self, update: impl FnOnce(&mut PendingState) -> T) -> T {
        let mut pending = self.pending.lock().expect("pending poisoned");
        let idle = pending.is_empty();
        let result = update(&mut pending);
        let wake = idle && !pending.is_empty();
        drop(pending);
        if wake {
            self.write_notify.notify_one();
        }
        result
    }

    pub(super) fn queue_one(&self, name: &str, value: ChannelValue) -> Result<(), IoError> {
        let index = self.index(name)?;
        self.submit(|p| self.enqueue(p, index, &self.config.channels[index], value))
    }
}

impl ProcessImage for ModbusDevice {
    fn resolve(&self, name: &str) -> Option<usize> {
        self.positions.get(name).copied()
    }

    fn sample(&self, inputs: &mut [ChannelTransfer]) -> bool {
        let image = self.sample_image();
        for input in inputs {
            input.value = match &image {
                Ok(sample) => Self::sample_point(sample, input.index, &input.name),
                Err(e) => Err(IoError::Transport(e.to_string())),
            };
        }
        image.is_ok_and(|sample| sample.fresh)
    }

    fn queue(&self, outputs: &mut [ChannelTransfer], permitted: &dyn Fn() -> bool) {
        self.submit(|p| {
            if !permitted() {
                return;
            }
            for output in outputs {
                if let Ok(value) = output.value {
                    let Some(index) = output.index.filter(|&i| {
                        self.config
                            .channels
                            .get(i)
                            .is_some_and(|ch| ch.name == output.name)
                    }) else {
                        output.value = Err(IoError::UnknownChannel(output.name.clone()));
                        continue;
                    };
                    if let Err(error) = self.enqueue(p, index, &self.config.channels[index], value)
                    {
                        output.value = Err(error);
                    }
                }
            }
        });
    }
}
