//! Resolve each channel once. Health rows keep their configured order.
//! The live adapter vector grows only when a background retry succeeds.
mod virtual_bus;
use super::*;
pub(super) use virtual_bus::VirtualIo;

/// A bus channel ↔ VM variable pair, resolved to indices and routed to
/// one unit.
struct ResolvedMapping {
    device_index: usize,
    channel: String,
    var_index: u16,
    type_tag: Scalar,
    warned: bool,
}

impl ResolvedMapping {
    fn bind(
        m: &Mapping,
        bindings: &Bindings,
        units: &[ProgramUnit],
        device_index: usize,
    ) -> Result<(usize, Self), String> {
        let (unit, var_index, type_tag) = bindings.bind(m, units)?;
        Ok((
            unit,
            Self {
                device_index,
                channel: m.channel.clone(),
                var_index,
                type_tag,
                warned: false,
            },
        ))
    }
    fn set_input(&self, vm: &mut Vm<'_>, value: ChannelValue) -> Result<(), ia2_st::Trap> {
        vm.write_variable_raw(self.var_index, channel_bits(self.type_tag, value))
    }
    fn output(&self, vm: &Vm<'_>) -> Result<ChannelValue, String> {
        let raw = vm
            .read_variable_raw(self.var_index)
            .map_err(|error| format!("output slot {}: {error:?}", self.var_index))?;
        Ok(value_for_type(raw, self.type_tag))
    }
}

pub(super) struct IoPlan {
    inputs: Vec<Vec<ResolvedMapping>>,
    outputs: Vec<Vec<ResolvedMapping>>,
    pub(super) quality: Vec<HashMap<u16, InputQuality>>,
    pub(super) parked_outputs: Vec<HashMap<u16, String>>,
    pending: HashMap<String, Vec<(usize, Direction, ResolvedMapping)>>,
    pub(super) health: Arc<Vec<DeviceHealth>>,
    rows: Vec<Option<usize>>,
    dirty: bool,
    last_diagnostics: Option<Instant>,
}

impl IoPlan {
    pub(super) fn new(
        devices: &[Box<dyn IoDevice>],
        units: &[ProgramUnit],
        mappings: Vec<Mapping>,
        bindings: &Bindings,
        health: Arc<Vec<DeviceHealth>>,
    ) -> Self {
        let n_units = units.len();
        // ---- Resolve mappings into index pairs, routed per unit ----
        let device_index_by_name: HashMap<String, usize> = devices
            .iter()
            .enumerate()
            .map(|(i, d)| (d.name().to_string(), i))
            .collect();

        let mut unit_inputs: Vec<Vec<ResolvedMapping>> = (0..n_units).map(|_| Vec::new()).collect();
        let mut unit_outputs: Vec<Vec<ResolvedMapping>> =
            (0..n_units).map(|_| Vec::new()).collect();
        // Resolve the PROGRAM slot once. Reconnection only supplies a device index.
        let mut pending_mappings: HashMap<String, Vec<(usize, Direction, ResolvedMapping)>> =
            HashMap::new();
        let mut input_quality: Vec<HashMap<u16, InputQuality>> =
            (0..n_units).map(|_| HashMap::new()).collect();
        let mut parked_output_device: Vec<HashMap<u16, String>> =
            (0..n_units).map(|_| HashMap::new()).collect();
        for m in mappings {
            let device_index = device_index_by_name.get(&m.device).copied();
            let (unit, rm) = match ResolvedMapping::bind(
                &m,
                bindings,
                units,
                device_index.unwrap_or(usize::MAX),
            ) {
                Ok(t) => t,
                Err(reason) => {
                    // An isolated PROGRAM can omit variables in sibling files.
                    // Scheduled runs reject such mappings during prepare_run.
                    tracing::warn!(%reason, "skipping unbound mapping");
                    continue;
                }
            };
            if m.direction == Direction::Input {
                input_quality[unit].insert(
                    rm.var_index,
                    InputQuality {
                        device: m.device.clone(),
                        channel: m.channel,
                        stale: true,
                    },
                );
            }
            if device_index.is_none() {
                if m.direction == Direction::Output {
                    parked_output_device[unit].insert(rm.var_index, m.device.clone());
                }
                pending_mappings
                    .entry(m.device)
                    .or_default()
                    .push((unit, m.direction, rm));
            } else {
                match m.direction {
                    Direction::Input => unit_inputs[unit].push(rm),
                    Direction::Output => unit_outputs[unit].push(rm),
                }
            }
        }

        for (i, unit) in units.iter().enumerate() {
            tracing::info!(
                instance = %unit.instance,
                task = %unit.task_name,
                interval_ms = unit.interval_ms,
                priority = unit.priority,
                inputs = unit_inputs[i].len(),
                outputs = unit_outputs[i].len(),
                retain_vars = unit.compiled.debug().retained.len(),
                "unit scheduled"
            );
        }
        tracing::info!(units = n_units, devices = devices.len(), "scan loop ready");

        let rows = health
            .iter()
            .map(|entry| device_index_by_name.get(&entry.name).copied())
            .collect();
        Self {
            inputs: unit_inputs,
            outputs: unit_outputs,
            quality: input_quality,
            parked_outputs: parked_output_device,
            pending: pending_mappings,
            health,
            rows,
            dirty: false,
            last_diagnostics: None,
        }
    }

    pub(super) fn attach(&mut self, name: &str, index: usize) {
        if let Some(row) = self.health.iter().position(|d| d.name == name) {
            self.rows[row] = Some(index);
        }
        let parked = self.pending.remove(name).unwrap_or_default();
        tracing::info!(device = %name, mappings = parked.len(), "device joined after reconnect");
        for (unit, direction, mut mapping) in parked {
            mapping.device_index = index;
            match direction {
                Direction::Input => self.inputs[unit].push(mapping),
                Direction::Output => {
                    self.parked_outputs[unit].remove(&mapping.var_index);
                    self.outputs[unit].push(mapping);
                }
            }
        }
        self.last_diagnostics = None;
    }

    pub(super) fn refresh(&mut self, devices: &[Box<dyn IoDevice>], state: &RunState) {
        let diagnose = self
            .last_diagnostics
            .is_none_or(|last| last.elapsed() >= SNAPSHOT_PERIOD);
        for (row, index) in self.rows.iter().enumerate() {
            let Some(i) = index else { continue };
            let dev = &devices[*i];
            let live = dev.is_healthy();
            let cycle = diagnose.then(|| dev.cycle_status()).flatten();
            let modbus = diagnose.then(|| dev.modbus_diagnostics()).flatten();
            if self.health[row].healthy == live && cycle.is_none() && modbus.is_none() {
                continue;
            }
            let entry = &mut Arc::make_mut(&mut self.health)[row];
            entry.healthy = live;
            if cycle.is_some() {
                entry.cycle = cycle;
            }
            if modbus.is_some() {
                entry.modbus = modbus;
            }
            self.dirty = true;
        }
        if diagnose {
            self.last_diagnostics = Some(Instant::now());
        }
        // Reading HTTP status never holds up the scan or postpones a sample.
        if self.dirty {
            if let Ok(mut shared) = state.device_health.try_lock() {
                *shared = self.health.clone();
                self.dirty = false;
            }
        }
    }

    pub(super) fn undelivered_device(
        &self,
        unit: usize,
        slot: u16,
        devices: &[Box<dyn IoDevice>],
    ) -> Option<String> {
        let device = self.outputs[unit].iter().find(|rm| rm.var_index == slot);
        match device {
            None => self.parked_outputs[unit].get(&slot).cloned(),
            Some(rm) => devices
                .get(rm.device_index)
                .filter(|dev| !dev.is_healthy())
                .map(|dev| dev.name().to_owned()),
        }
    }

    pub(super) async fn read(
        &mut self,
        unit: usize,
        vm: &mut Vm<'_>,
        devices: &mut [Box<dyn IoDevice>],
        sync: bool,
    ) -> Result<(), String> {
        for rm in &self.inputs[unit] {
            let dev = &mut devices[rm.device_index];
            let quality = self.quality[unit]
                .get_mut(&rm.var_index)
                .expect("resolved input");
            match dev.read_channel(&rm.channel).await {
                Ok(value) => match rm.set_input(vm, value) {
                    Ok(()) => quality.stale = !dev.is_healthy(),
                    Err(error) => {
                        quality.stale = true;
                        if sync {
                            return Err(format!(
                                "cycle input rejected on {}: {error:?}",
                                rm.channel
                            ));
                        }
                        tracing::debug!(channel=%rm.channel, ?error, "input rejected by VM");
                    }
                },
                Err(e) => {
                    quality.stale = true;
                    if sync {
                        return Err(format!("cycle input failed: {e}"));
                    }
                    tracing::debug!(channel=%rm.channel,%e,"input read failed");
                }
            }
        }
        Ok(())
    }

    pub(super) async fn write(
        &mut self,
        unit: usize,
        vm: &Vm<'_>,
        devices: &mut [Box<dyn IoDevice>],
        sync: bool,
        may_publish: impl Fn() -> bool,
    ) -> Result<(), String> {
        for rm in &mut self.outputs[unit] {
            let value = rm.output(vm)?;
            // A previous adapter may have yielded past the deadline.
            if !may_publish() {
                break;
            }
            let dev = &mut devices[rm.device_index];
            if let Err(e) = dev.write_channel(&rm.channel, value).await {
                if sync {
                    return Err(format!("cycle output failed: {e}"));
                }
                if !rm.warned {
                    rm.warned = true;
                    tracing::warn!(device=%dev.name(), channel=%rm.channel,%e,"output write failed (repeats at debug)");
                } else {
                    tracing::debug!(device=%dev.name(), channel=%rm.channel,%e,"output write failed");
                }
            }
        }
        Ok(())
    }
}

fn value_for_type(raw: u64, type_tag: Scalar) -> ChannelValue {
    match type_tag {
        Scalar::Bool => ChannelValue::Bool(raw != 0),
        Scalar::Usint | Scalar::Uint | Scalar::Byte | Scalar::Word => ChannelValue::U16(raw as u16),
        // REAL vars store IEEE-754 bits in the VM cell — decode to a true
        // float so analog outputs keep their fraction on the bus.
        Scalar::Real => ChannelValue::Real(f32::from_bits(raw as u32)),
        Scalar::Udint | Scalar::Dword => ChannelValue::U32(raw as u32),
        // LREAL: the slot is the double's full bit pattern.
        Scalar::Lreal => ChannelValue::F64(f64::from_bits(raw)),
        _ => ChannelValue::I32(raw as i32),
    }
}
