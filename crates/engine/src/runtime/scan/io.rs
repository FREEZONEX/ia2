//! Resolve each channel once. Health rows keep their configured order.
//! The live adapter vector grows only when a background retry succeeds.
mod virtual_bus;
use super::*;
use indexmap::IndexMap;
use iocore::ChannelTransfer;
use iomap_modbus::ModbusDevice;
use project::ModbusDiagnostic;
use std::collections::HashSet;
pub(super) use virtual_bus::VirtualIo;

/// A bus channel ↔ VM variable pair, resolved to indices and routed to
/// one unit.
struct ResolvedMapping {
    device_index: usize,
    channel: String,
    var_index: u16,
    // Input indices never change, including when a parked device attaches.
    quality_index: usize,
    type_tag: Scalar,
    diagnostic: Option<ModbusDiagnostic>,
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
                quality_index: usize::MAX,
                type_tag,
                diagnostic: None,
                warned: false,
            },
        ))
    }
    fn input_bits(&self, value: ChannelValue) -> u64 {
        // A long outage must not wrap a narrow age counter back to "fresh".
        let value = match (self.diagnostic, value) {
            (Some(ModbusDiagnostic::PollAgeMs), ChannelValue::I32(ms)) => {
                let limit = match self.type_tag {
                    Scalar::Sint => i8::MAX.into(),
                    Scalar::Usint | Scalar::Byte => u8::MAX.into(),
                    Scalar::Int => i16::MAX.into(),
                    Scalar::Uint | Scalar::Word => u16::MAX.into(),
                    _ => i32::MAX,
                };
                ChannelValue::I32(ms.min(limit))
            }
            _ => value,
        };
        channel_bits(self.type_tag, value)
    }

    fn set_input(&self, vm: &mut Vm<'_>, value: ChannelValue) -> Result<(), ia2_st::Trap> {
        vm.write_variable_raw(self.var_index, self.input_bits(value))
    }

    fn offline_bits(&self) -> Option<u64> {
        self.diagnostic
            .map(|point| self.input_bits(ModbusDevice::offline_diagnostic(point)))
    }

    fn output(&self, vm: &Vm<'_>) -> Result<ChannelValue, String> {
        let raw = vm
            .read_variable_raw(self.var_index)
            .map_err(|error| format!("output slot {}: {error:?}", self.var_index))?;
        Ok(value_for_type(raw, self.type_tag))
    }
}

/// Bind once in device order. Unbuffered adapters retain the original
/// channel order, including interleaved channels on different devices.
#[derive(Default)]
struct Routes {
    singles: Vec<ResolvedMapping>,
    images: std::collections::BTreeMap<usize, Batch>,
}

#[derive(Default)]
struct Batch {
    routes: Vec<ResolvedMapping>,
    points: Vec<ChannelTransfer>,
}

impl Routes {
    fn push(&mut self, mapping: ResolvedMapping, device: &dyn IoDevice) {
        let Some(image) = device.process_image() else {
            self.singles.push(mapping);
            return;
        };
        let batch = self.images.entry(mapping.device_index).or_default();
        batch.points.push(ChannelTransfer {
            index: image.resolve(&mapping.channel),
            name: mapping.channel.clone(),
            value: Ok(ChannelValue::Bool(false)),
        });
        batch.routes.push(mapping);
    }

    fn len(&self) -> usize {
        self.singles.len() + self.images.values().map(|b| b.points.len()).sum::<usize>()
    }

    fn iter(&self) -> impl Iterator<Item = &ResolvedMapping> {
        self.singles
            .iter()
            .chain(self.images.values().flat_map(|b| &b.routes))
    }
}

pub(super) struct IoPlan {
    inputs: Vec<Routes>,
    outputs: Vec<Routes>,
    pub(super) quality: Vec<IndexMap<u16, InputQuality>>,
    pub(super) parked_outputs: Vec<HashMap<u16, Vec<String>>>,
    parked_diagnostics: Vec<IndexMap<u16, u64>>,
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
        let modbus: HashSet<_> = health
            .iter()
            .filter(|row| row.modbus.is_some())
            .map(|row| row.name.as_str())
            .collect();
        let n_units = units.len();
        let mut parked_diagnostics = vec![IndexMap::new(); n_units];
        // ---- Resolve mappings into index pairs, routed per unit ----
        let device_index_by_name: HashMap<String, usize> = devices
            .iter()
            .enumerate()
            .map(|(i, d)| (d.name().to_string(), i))
            .collect();

        let mut unit_inputs: Vec<Routes> = (0..n_units).map(|_| Routes::default()).collect();
        let mut unit_outputs: Vec<Routes> = (0..n_units).map(|_| Routes::default()).collect();
        // Resolve the PROGRAM slot once. Reconnection only supplies a device index.
        let mut pending_mappings: HashMap<String, Vec<(usize, Direction, ResolvedMapping)>> =
            HashMap::new();
        let mut input_quality: Vec<IndexMap<u16, InputQuality>> =
            (0..n_units).map(|_| IndexMap::new()).collect();
        let mut parked_output_device: Vec<HashMap<u16, Vec<String>>> =
            (0..n_units).map(|_| HashMap::new()).collect();
        for m in mappings {
            let device_index = device_index_by_name.get(&m.device).copied();
            let (unit, mut rm) = match ResolvedMapping::bind(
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
                rm.diagnostic = ModbusDiagnostic::from_channel(&m.channel)
                    .filter(|_| modbus.contains(m.device.as_str()));
                (rm.quality_index, _) = input_quality[unit].insert_full(
                    rm.var_index,
                    InputQuality {
                        device: m.device.clone(),
                        channel: m.channel,
                        stale: true,
                    },
                );
            }
            if let Some(index) = device_index {
                let device = devices[index].as_ref();
                match m.direction {
                    Direction::Input => unit_inputs[unit].push(rm, device),
                    Direction::Output => unit_outputs[unit].push(rm, device),
                }
            } else {
                if m.direction == Direction::Output {
                    parked_output_device[unit]
                        .entry(rm.var_index)
                        .or_default()
                        .push(m.device.clone());
                } else if let Some(bits) = rm.offline_bits() {
                    parked_diagnostics[unit].insert(rm.var_index, bits);
                }
                pending_mappings
                    .entry(m.device)
                    .or_default()
                    .push((unit, m.direction, rm));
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
            parked_diagnostics,
            pending: pending_mappings,
            health,
            rows,
            dirty: false,
            last_diagnostics: None,
        }
    }

    pub(super) fn attach(&mut self, device: &dyn IoDevice, index: usize) {
        let name = device.name();
        if let Some(row) = self.health.iter().position(|d| d.name == name) {
            self.rows[row] = Some(index);
        }
        let parked = self.pending.remove(name).unwrap_or_default();
        tracing::info!(device = %name, mappings = parked.len(), "device joined after reconnect");
        for (unit, direction, mut mapping) in parked {
            mapping.device_index = index;
            match direction {
                Direction::Input => {
                    if mapping.diagnostic.is_some() {
                        self.parked_diagnostics[unit].swap_remove(&mapping.var_index);
                    }
                    self.inputs[unit].push(mapping, device);
                }
                Direction::Output => {
                    if let Some(owners) = self.parked_outputs[unit].get_mut(&mapping.var_index) {
                        owners.retain(|owner| owner != name);
                        if owners.is_empty() {
                            self.parked_outputs[unit].remove(&mapping.var_index);
                        }
                    }
                    self.outputs[unit].push(mapping, device);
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
            let diagnose = diagnose || self.health[row].healthy != live;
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
        if let Some(device) = self.parked_outputs[unit].get(&slot).and_then(|v| v.first()) {
            return Some(device.clone());
        }
        self.outputs[unit]
            .iter()
            .filter(|rm| rm.var_index == slot)
            .find_map(|rm| {
                let dev = devices.get(rm.device_index)?;
                (!dev.output_available(&rm.channel)).then(|| dev.name().to_owned())
            })
    }

    pub(super) async fn read(
        &mut self,
        unit: usize,
        vm: &mut Vm<'_>,
        devices: &mut [Box<dyn IoDevice>],
        sync: bool,
    ) -> Result<(), String> {
        // A parked device has no adapter to sample. Apply only its diagnostic
        // inputs on every invocation, including after RETAIN or a PLC write.
        // Measurements keep their existing stale values until attach().
        for (&slot, &bits) in &self.parked_diagnostics[unit] {
            vm.write_variable_raw(slot, bits)
                .map_err(|error| format!("offline diagnostic slot {slot}: {error:?}"))?;
        }
        let routes = &mut self.inputs[unit];
        let mut accept = |rm: &ResolvedMapping,
                          value: Result<&ChannelValue, &iocore::IoError>,
                          fresh: bool| {
            let quality = &mut self.quality[unit][rm.quality_index];
            quality.stale = true;
            match value {
                Ok(value) => match rm.set_input(vm, *value) {
                    Ok(()) => quality.stale = !fresh,
                    Err(error) if sync => {
                        return Err(format!("cycle input rejected on {}: {error:?}", rm.channel))
                    }
                    Err(error) => {
                        tracing::debug!(channel=%rm.channel, ?error, "input rejected by VM")
                    }
                },
                Err(e) if sync => return Err(format!("cycle input failed: {e}")),
                Err(e) => {
                    if let Some(bits) = rm.offline_bits() {
                        vm.write_variable_raw(rm.var_index, bits).map_err(|error| {
                            format!("unavailable diagnostic {}: {error:?}", rm.channel)
                        })?;
                    }
                    tracing::debug!(channel=%rm.channel, %e, "input read failed");
                }
            }
            Ok(())
        };
        for (&index, batch) in &mut routes.images {
            let Some(image) = devices[index].process_image() else {
                // A temporary slot owns no adapter during a safe-value job.
                for rm in &batch.routes {
                    accept(
                        rm,
                        Err(&iocore::IoError::Transport(
                            "input image unavailable".into(),
                        )),
                        false,
                    )?;
                }
                continue;
            };
            let fresh = image.sample(&mut batch.points);
            for (rm, point) in batch.routes.iter().zip(&batch.points) {
                accept(rm, point.value.as_ref(), fresh)?;
            }
        }
        for rm in &routes.singles {
            let dev = &mut devices[rm.device_index];
            let value = dev.read_channel(&rm.channel).await;
            accept(rm, value.as_ref(), dev.is_healthy())?;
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
        let routes = &mut self.outputs[unit];
        let rejected = |rm: &mut ResolvedMapping, dev: &dyn IoDevice, e: &iocore::IoError| {
            if sync {
                return Err(format!("cycle output failed: {e}"));
            }
            if !rm.warned {
                rm.warned = true;
                tracing::warn!(device=%dev.name(), channel=%rm.channel,%e,"output write failed (repeats at debug)");
            } else {
                tracing::debug!(device=%dev.name(), channel=%rm.channel,%e,"output write failed");
            }
            Ok(())
        };
        for (&index, batch) in &mut routes.images {
            if !may_publish() {
                return Ok(());
            }
            let dev = devices[index].as_ref();
            let Some(image) = dev.process_image() else {
                return Err(format!("output image unavailable on {}", dev.name()));
            };
            for (rm, point) in batch.routes.iter().zip(&mut batch.points) {
                point.value = Ok(rm.output(vm)?);
            }
            image.queue(&mut batch.points, &may_publish);
            for (rm, point) in batch.routes.iter_mut().zip(&batch.points) {
                if let Err(e) = &point.value {
                    rejected(rm, dev, e)?;
                }
            }
        }
        for rm in &mut routes.singles {
            let value = rm.output(vm)?;
            // A previous adapter may have yielded past the deadline.
            if !may_publish() {
                break;
            }
            let dev = &mut devices[rm.device_index];
            if let Err(e) = dev.write_channel(&rm.channel, value).await {
                rejected(rm, dev.as_ref(), &e)?;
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
        Scalar::Sint | Scalar::Int | Scalar::Dint => ChannelValue::I32(raw as i32),
        // The adapters scale, round and saturate numeric outputs in f64.
        // Widen from the actual VM type before doing so. Passing through
        // i32 would wrap even a perfectly representable U32 wire value.
        _ if type_tag.is_signed() => ChannelValue::F64(raw as i64 as f64),
        _ => ChannelValue::F64(raw as f64),
    }
}
