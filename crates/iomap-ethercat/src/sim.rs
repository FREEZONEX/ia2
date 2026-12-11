//! In-memory PDO buffer ("sim mode"). Selected when `EthercatConfig.nic`
//! equals `"_sim"`. Used for:
//!  - macOS development (raw L2 sockets need root + BPF; not portable)
//!  - Demo / IDE round-trip verification without hardware
//!  - CI tests of the iomap layer
//!
//! Output channels echo what the program writes; input channels start
//! at zero. Channel references (unknown slave index, duplicate name) and
//! PDI ranges are validated exactly as in real mode, so those iomap
//! mistakes surface early.
//!
//! Channel *shapes* are not: sim keeps values per name and never touches the
//! bit packers, so entries real mode refuses (a lane narrower than the
//! entry, a non-byte-aligned multi-bit entry, a zero bit_length) still
//! connect here — deliberately, so legacy sim-only configs keep working.
//! They are logged as a WARN naming what the real bus will do, because a
//! sim run is meant to be evidence about the bench.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use iocore::axis_capture::{AxisCapture, SlaveIdentity};
use iocore::{ChannelValue, IoDevice, IoError};
use project::{EthercatChannel, EthercatConfig, EthercatDataType, EthercatPdoDirection};

use crate::axis_capture::{Recorder, Reply};
use crate::validate;

type SimImage = HashMap<String, ChannelValue>;
pub struct SimEthercat {
    capture: Option<Arc<Recorder>>,
    cycle: Option<Arc<crate::cycle::Gate<SimImage>>>,
    staged: Option<(crate::cycle::Ticket, SimImage)>,
    name: String,
    values: Arc<Mutex<HashMap<String, ChannelValue>>>,
    channels: HashMap<String, EthercatChannel>,
    /// Slow-plane routing for in-cycle gear parameter channels (same
    /// surface as the real device).
    gear_routing: crate::gear::GearRouting,
    outputs_inhibited: Arc<AtomicBool>,
    /// Stops the sim gear/cycle ticker threads on drop/shutdown.
    gear_stop: Arc<AtomicBool>,
    gear_thread: Option<std::thread::JoinHandle<()>>,
    cycle_thread: Option<std::thread::JoinHandle<()>>,
    discovered: Vec<crate::SlaveDiscovery>,
}

impl SimEthercat {
    pub async fn connect(name: String, config: &EthercatConfig) -> Result<Self, IoError> {
        crate::cycle::validate(config)?;
        let cycle = config.scan_sync.then(|| {
            Arc::new(crate::cycle::Gate::<SimImage>::new(
                std::time::Duration::from_micros(u64::from(config.cycle_us)),
            ))
        });
        // Each channel must point at a known slave index, and no two
        // channels may share a name — same references check as the real path.
        validate::validate_channel_refs(&config.channels, &config.slaves)
            .map_err(IoError::Connect)?;

        // Sim stores values per name and never touches the bit packers, so a
        // channel shape the PDI accessors cannot serve connects here and is
        // refused on the real bus. That difference is the point of this
        // warning: proving a project in sim is supposed to be evidence about
        // the bench, and silently accepting what the bench will reject makes
        // it evidence about nothing. WARN rather than refuse — legacy
        // sim-only configs with odd shapes keep working, they just say so.
        if let Err(why) = validate::validate_channel_shapes(&config.channels) {
            tracing::warn!(
                device = %name,
                %why,
                "ethercat sim: channel shapes a real bus would REFUSE at connect — \
                 sim serves them from its per-name value map, real mode cannot"
            );
        }

        let channels: HashMap<String, EthercatChannel> = config
            .channels
            .iter()
            .map(|c| (c.name.clone(), c.clone()))
            .collect();
        let values: HashMap<String, ChannelValue> = config
            .channels
            .iter()
            .map(|c| (c.name.clone(), zero_for(c.data_type)))
            .collect();

        // Sim "discovery": report the configured slaves with PDI extents
        // derived from their channels, so /discover works without hardware
        // (dev / CI / authoring against a sim bus).
        let discovered: Vec<crate::SlaveDiscovery> = config
            .slaves
            .iter()
            .map(|s| {
                let extent = |dir: EthercatPdoDirection| -> u16 {
                    config
                        .channels
                        .iter()
                        .filter(|c| c.slave_index == s.index && c.direction == dir)
                        .map(|c| c.pdi_byte_offset.saturating_add(byte_size(c.bit_length)))
                        .max()
                        .unwrap_or(0)
                };
                crate::SlaveDiscovery {
                    index: s.index,
                    name: s.name.clone(),
                    input_bytes: extent(EthercatPdoDirection::TxPdo),
                    output_bytes: extent(EthercatPdoDirection::RxPdo),
                    vendor_id: s.vendor_id,
                    product_id: s.product_id,
                }
            })
            .collect();

        // Same connect-time PDI range validation as the real path, run
        // against the derived extents. Byte-aligned channels fit their
        // own extent by construction; what this actually catches is a
        // bit-packed entry spilling past the byte its extent accounts
        // for (e.g. bit_offset 7 with bit_length 2) — a layout the real
        // PDI accessors could never serve, surfaced here at connect so
        // sim and real reject the same configs.
        if !config.slaves.is_empty() {
            validate::validate_pdi_ranges(&config.channels, &discovered)
                .map_err(IoError::Connect)?;
        }

        // In-cycle gear axes: same engine + routing as the real device. A
        // background ticker stands in for the cyclic loop, modelling an
        // IDEAL follower drive: always Operation Enabled, actual == last
        // target. Virtual-master gearing is therefore fully exercisable in
        // sim (the engine math itself is unit-tested); an axis master has
        // no live feedback here (sim inputs are all zero), so that path
        // holds position in sim and is validated on the real bus.
        let values = Arc::new(Mutex::new(values));
        // Same channel-uniqueness validation as the real path so sim rejects
        // the same misconfigurations (collisions / PDO shadowing).
        let pdo_names: std::collections::HashSet<&str> =
            config.channels.iter().map(|c| c.name.as_str()).collect();
        crate::gear::validate_channels(&config.gear, &pdo_names).map_err(IoError::Connect)?;
        let (engines, gear_routing) = crate::gear::build(&config.gear);
        let outputs_inhibited = Arc::new(AtomicBool::new(false));
        let gear_stop = Arc::new(AtomicBool::new(false));
        let gear_thread = if !engines.is_empty() {
            // Surface each engine's live target through its follower's
            // target_position RxPDO channel (matched by slave + offset) so
            // /status and iomap inputs can observe it, like the real PDI echo.
            let target_names: Vec<Option<String>> = engines
                .iter()
                .map(|e| {
                    config
                        .channels
                        .iter()
                        .find(|c| {
                            c.slave_index == e.follower_index
                                && c.direction == EthercatPdoDirection::RxPdo
                                && c.pdi_byte_offset as usize == e.target_off
                        })
                        .map(|c| c.name.clone())
                })
                .collect();
            let values_t = values.clone();
            let inhibited = outputs_inhibited.clone();
            let stop_t = gear_stop.clone();
            let cycle = std::time::Duration::from_micros(config.cycle_us.max(100) as u64);
            let mut engines = engines;
            std::thread::Builder::new()
                .name("ec-sim-gear".into())
                .spawn(move || {
                    // Ideal drive: feed the engine its own last target as
                    // the follower actual; statusword = Operation Enabled.
                    let mut last: Vec<i32> = vec![0; engines.len()];
                    while !stop_t.load(Ordering::Relaxed) {
                        for (i, eng) in engines.iter_mut().enumerate() {
                            if inhibited.load(Ordering::Acquire) {
                                eng.inhibit_outputs();
                                continue;
                            }
                            let master = match eng.master {
                                crate::gear::MasterSrc::Virtual => None,
                                crate::gear::MasterSrc::Axis { .. } => Some(0),
                            };
                            let t = eng.tick(0x0027, last[i], master, true);
                            last[i] = t;
                            if let Some(Some(name)) = target_names.get(i) {
                                if let Ok(mut v) = values_t.lock() {
                                    if !inhibited.load(Ordering::Acquire) {
                                        v.insert(name.clone(), ChannelValue::I32(t));
                                    }
                                }
                            }
                        }
                        std::thread::sleep(cycle);
                    }
                })
                .ok()
        } else {
            None
        };

        tracing::info!(
            name = %name,
            slaves = config.slaves.len(),
            channels = config.channels.len(),
            gear_axes = config.gear.len(),
            "ethercat device ready (sim mode)"
        );
        let capture = Recorder::new(&name, config, true);
        let cycle_thread = if let Some(clock) = cycle.clone() {
            let values = values.clone();
            let stop = gear_stop.clone();
            let outputs: Vec<_> = channels
                .values()
                .filter(|c| c.direction == EthercatPdoDirection::RxPdo)
                .map(|c| (c.name.clone(), c.data_type))
                .collect();
            let capture_worker = capture.clone();
            let capture_slaves: Vec<_> = if capture_worker.is_some() {
                discovered
                    .iter()
                    .map(|sd| SlaveIdentity {
                        index: sd.index,
                        name: sd.name.clone(),
                        vendor_id: sd.vendor_id,
                        product_id: sd.product_id,
                        revision: None,
                        serial: None,
                        input_bytes: sd.input_bytes,
                        output_bytes: sd.output_bytes,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let expected_wkc = capture_slaves
                .iter()
                .map(|sd| usize::from(sd.input_bytes > 0) + 2 * usize::from(sd.output_bytes > 0))
                .sum::<usize>();
            let cycle_ns = u64::from(config.cycle_us) * 1_000;
            Some(
                std::thread::Builder::new()
                    .name("ec-sim-cycle".into())
                    .spawn(move || {
                        let capture_session = capture_worker.as_ref().and_then(|capture| {
                            capture.open_session(u16::try_from(expected_wkc).ok()?, capture_slaves)
                        });
                        let mut sequence = 0;
                        while !stop.load(Ordering::Relaxed) {
                            let now = std::time::Instant::now();
                            let selected_ticket = clock.consume(|image| {
                                let mut live = values.lock().expect("sim values poisoned");
                                for (name, ty) in &outputs {
                                    live.insert(
                                        name.clone(),
                                        image
                                            .and_then(|v| v.get(name))
                                            .copied()
                                            .unwrap_or_else(|| zero_for(*ty)),
                                    );
                                }
                            });
                            let deadline = now + clock.period;
                            let image = values.lock().expect("sim values poisoned").clone();
                            sequence += 1;
                            if let Some((session, attempt)) =
                                capture_session.as_ref().and_then(|session| {
                                    session
                                        .begin(sequence, now)
                                        .map(|attempt| (session, attempt))
                                })
                            {
                                let tx = std::time::Instant::now();
                                let (command, feedback) = attempt.sim_pdo(&image).unzip();
                                let reply = Reply::Received {
                                    dc_ns: sequence * cycle_ns,
                                    wkc: session.expected_wkc(),
                                    all_op: true,
                                    feedback,
                                };
                                session.finish(
                                    attempt,
                                    tx,
                                    std::time::Instant::now(),
                                    selected_ticket,
                                    command,
                                    reply,
                                );
                            }
                            clock.publish(image, deadline);
                            std::thread::sleep(
                                deadline.saturating_duration_since(std::time::Instant::now()),
                            );
                        }
                        clock.trip("sim clock stopped");
                    })
                    .map_err(|e| IoError::Connect(e.to_string()))?,
            )
        } else {
            None
        };
        Ok(Self {
            capture,
            cycle,
            staged: None,
            name,
            values,
            channels,
            gear_routing,
            outputs_inhibited,
            gear_stop,
            gear_thread,
            cycle_thread,
            discovered,
        })
    }

    fn channel(&self, name: &str) -> Result<&EthercatChannel, IoError> {
        self.channels
            .get(name)
            .ok_or_else(|| IoError::UnknownChannel(name.into()))
    }

    /// Configured slaves as a discovery report (sim has no real bus).
    pub fn discovered(&self) -> Vec<crate::SlaveDiscovery> {
        self.discovered.clone()
    }
}

#[async_trait]
impl IoDevice for SimEthercat {
    async fn shutdown(&mut self) -> Result<(), IoError> {
        self.enter_failsafe().await?;
        self.gear_stop.store(true, Ordering::Relaxed);
        let gear = self.gear_thread.take();
        let cycle = self.cycle_thread.take();
        if gear.is_some() || cycle.is_some() {
            let _ = tokio::task::spawn_blocking(move || {
                if let Some(t) = gear {
                    let _ = t.join();
                }
                if let Some(t) = cycle {
                    let _ = t.join();
                }
            })
            .await;
        }
        Ok(())
    }
    fn is_healthy(&self) -> bool {
        !self.cycle.as_ref().is_some_and(|c| c.is_faulted())
    }
    fn axis_capture_handle(&self) -> Option<Arc<dyn AxisCapture>> {
        self.capture
            .clone()
            .map(|handle| handle as Arc<dyn AxisCapture>)
    }
    fn cycle_period(&self) -> Option<std::time::Duration> {
        self.cycle.as_ref().map(|c| c.period)
    }
    fn cycle_status(&self) -> Option<iocore::cycle::CycleStatus> {
        self.cycle.as_ref().and_then(|c| c.try_status())
    }
    async fn begin_cycle(&mut self) -> Result<(), IoError> {
        if let Some(cycle) = &self.cycle {
            self.staged = Some(cycle.begin().await?);
        }
        Ok(())
    }
    async fn finish_cycle(&mut self) -> Result<(), IoError> {
        if let Some(cycle) = &self.cycle {
            let (ticket, image) = self
                .staged
                .take()
                .ok_or_else(|| IoError::Protocol("no cycle in progress".into()))?;
            cycle.commit(ticket, image)?;
            // Reads outside a scan must report the consumed image.
        }
        Ok(())
    }
    fn name(&self) -> &str {
        &self.name
    }

    async fn read_channel(&mut self, channel: &str) -> Result<ChannelValue, IoError> {
        if let Some(v) = self.gear_routing.read(channel) {
            return Ok(v);
        }
        let _meta = self.channel(channel)?;
        if let Some((_, image)) = &self.staged {
            return Ok(*image.get(channel).unwrap_or(&ChannelValue::I32(0)));
        }
        Ok(self
            .values
            .lock()
            .expect("sim values poisoned")
            .get(channel)
            .copied()
            .unwrap_or(ChannelValue::I32(0)))
    }

    async fn write_channel(&mut self, channel: &str, value: ChannelValue) -> Result<(), IoError> {
        if self.outputs_inhibited.load(Ordering::Acquire) {
            return Err(IoError::Transport(
                "ethercat ordinary outputs are inhibited".into(),
            ));
        }
        if let Some(res) = self.gear_routing.write(channel, &value) {
            return res;
        }
        let meta = self.channel(channel)?.clone();
        if meta.direction == EthercatPdoDirection::TxPdo {
            return Err(IoError::TypeMismatch {
                channel: channel.into(),
                value,
            });
        }
        let coerced = coerce_to_type(value, meta.data_type);
        if self.cycle.is_some() {
            self.staged
                .as_mut()
                .ok_or_else(|| {
                    IoError::Protocol("scan_sync outputs require an active cycle".into())
                })?
                .1
                .insert(channel.into(), coerced);
        } else {
            self.values
                .lock()
                .expect("sim values poisoned")
                .insert(channel.into(), coerced);
        }
        Ok(())
    }

    fn inhibit_outputs(&mut self) {
        self.outputs_inhibited.store(true, Ordering::Release);
        if let Some(cycle) = &self.cycle {
            if !cycle.is_faulted() {
                cycle.trip("failsafe requested; restart required");
            }
        }
        self.staged = None;
        self.gear_routing.disengage_all();
        let mut values = self.values.lock().expect("sim values poisoned");
        for channel in self.channels.values() {
            if channel.direction == EthercatPdoDirection::RxPdo {
                values.insert(channel.name.clone(), zero_for(channel.data_type));
            }
        }
    }

    /// Zero every RxPDO (output) channel. TxPDO entries are inputs from
    /// the bus and stay untouched. Matches `RealEthercat::enter_failsafe`
    /// semantics so sim and real behave identically from the scan
    /// loop's perspective.
    async fn enter_failsafe(&mut self) -> Result<(), IoError> {
        self.inhibit_outputs();
        tracing::info!(device = %self.name, "ethercat (sim) failsafe applied");
        Ok(())
    }
}

impl Drop for SimEthercat {
    fn drop(&mut self) {
        if let Some(clock) = &self.cycle {
            clock.trip("sim device dropped");
        }
        self.gear_stop.store(true, Ordering::Relaxed);
    }
}

/// Bytes occupied by a PDO entry of `bit_length` bits (rounded up; a
/// sub-byte entry still occupies one byte).
fn byte_size(bit_length: u8) -> u16 {
    (bit_length as u16).div_ceil(8)
}

fn zero_for(ty: EthercatDataType) -> ChannelValue {
    match ty {
        EthercatDataType::Bool => ChannelValue::Bool(false),
        EthercatDataType::U8 | EthercatDataType::U16 => ChannelValue::U16(0),
        EthercatDataType::I8 | EthercatDataType::I16 => ChannelValue::I32(0),
        EthercatDataType::U32 | EthercatDataType::I32 => ChannelValue::I32(0),
        EthercatDataType::Real => ChannelValue::Real(0.0),
    }
}

fn coerce_to_type(value: ChannelValue, ty: EthercatDataType) -> ChannelValue {
    match ty {
        EthercatDataType::Bool => ChannelValue::Bool(value.to_i32() != 0),
        EthercatDataType::U8 | EthercatDataType::U16 => ChannelValue::U16(value.to_i32() as u16),
        // Same lane as the real adapter: signed narrow fields are I32.
        // The sim shared the bug, which is why no sim-backed test caught it.
        EthercatDataType::I8 => ChannelValue::I32(value.to_i32() as i8 as i32),
        EthercatDataType::I16 => ChannelValue::I32(value.to_i32() as i16 as i32),
        EthercatDataType::U32 | EthercatDataType::I32 => ChannelValue::I32(value.to_i32()),
        // Keep the fraction — sim mirrors what a real REAL PDO carries.
        EthercatDataType::Real => ChannelValue::Real(value.to_f32()),
    }
}
