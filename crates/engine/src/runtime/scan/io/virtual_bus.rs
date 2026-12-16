//! A logical release cannot poll a driver or wait for a thread. Each
//! isolated model advances from the previous PLC outputs before the
//! first PROGRAM due at this timestamp. Models only interact via VMs.
use super::*;
use iomap_ethercat::VirtualEthercat;

const MAX_GEAR_TICKS: u64 = 1_000_000;

struct Device {
    model: VirtualEthercat,
    axes: u64,
    period_us: u64,
    cycles: u64,
}

#[derive(Default)]
struct Routes {
    inputs: Vec<ResolvedMapping>,
    outputs: Vec<ResolvedMapping>,
}

pub(crate) struct VirtualIo {
    devices: Vec<Device>,
    routes: Vec<Routes>,
    pub(crate) ticks: u64,
}

impl VirtualIo {
    pub(crate) fn new(
        devices: &[project::Device],
        mappings: Vec<Mapping>,
        units: &[ProgramUnit],
        bindings: &Bindings,
    ) -> Result<Option<Self>, String> {
        if devices.is_empty() && mappings.is_empty() {
            return Ok(None);
        }
        let mut by_name = HashMap::with_capacity(devices.len());
        let mut models = Vec::with_capacity(devices.len());
        for device in devices {
            let ProtocolConfig::Ethercat(config) = &device.config else {
                return Err(format!(
                    "device '{}' requires a live run. Only explicit EtherCAT _sim is supported",
                    device.name
                ));
            };
            let model = VirtualEthercat::new(&device.name, config).map_err(|e| e.to_string())?;
            if by_name.insert(device.name.as_str(), models.len()).is_some() {
                return Err(format!("duplicate device '{}'", device.name));
            }
            models.push(Device {
                model,
                axes: config.gear.len() as u64,
                period_us: u64::from(config.cycle_us),
                cycles: 0,
            });
        }
        let mut routes: Vec<Routes> = (0..units.len()).map(|_| Routes::default()).collect();
        for m in mappings {
            let &index = by_name
                .get(m.device.as_str())
                .ok_or_else(|| format!("unknown device '{}'", m.device))?;
            let (unit, route) = ResolvedMapping::bind(&m, bindings, units, index)?;
            match m.direction {
                Direction::Input => routes[unit].inputs.push(route),
                Direction::Output => routes[unit].outputs.push(route),
            }
        }
        Ok(Some(Self {
            devices: models,
            routes,
            ticks: 0,
        }))
    }

    pub(crate) fn advance(
        &mut self,
        us: u64,
        check: impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        // Publish the count only after all buses reach the same point.
        // An interrupted step discards the private models.
        let mut ticks = self.ticks;
        for d in &mut self.devices {
            if d.axes == 0 {
                continue;
            }
            let due = us / d.period_us;
            if due - d.cycles > (MAX_GEAR_TICKS - ticks) / d.axes {
                return Err(format!(
                    "virtual simulation exceeds {MAX_GEAR_TICKS} gear ticks"
                ));
            }
            while d.cycles < due {
                // Check cancellation at least once per 256 axis updates,
                // or before every bus tick for larger models.
                if ticks % 256 < d.axes {
                    check()?;
                }
                d.model.tick();
                ticks += d.axes;
                d.cycles += 1;
            }
        }
        self.ticks = ticks;
        Ok(())
    }

    pub(crate) fn read(&self, unit: usize, vm: &mut Vm<'_>) -> Result<(), String> {
        for route in &self.routes[unit].inputs {
            let value = self.devices[route.device_index]
                .model
                .read(&route.channel)
                .map_err(|e| e.to_string())?;
            route
                .set_input(vm, value)
                .map_err(|e| format!("virtual input '{}' rejected: {e:?}", route.channel))?;
        }
        Ok(())
    }

    pub(crate) fn write(&mut self, unit: usize, vm: &Vm<'_>) -> Result<(), String> {
        for route in &self.routes[unit].outputs {
            self.devices[route.device_index]
                .model
                .write(&route.channel, route.output(vm)?)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
