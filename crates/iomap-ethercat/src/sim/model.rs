//! The in-memory bus. Only channel resolution and discovery need names.
//! Frames contain contiguous values in declaration order.
use std::collections::HashMap;

use iocore::{ChannelValue, IoError};
use project::{EthercatConfig, EthercatDataType, EthercatPdoDirection};

use crate::{bits, gear, validate, SlaveDiscovery};

pub(super) type Image = Box<[ChannelValue]>;

struct Port {
    slot: usize,
    ty: EthercatDataType,
    bits: u8,
    output: bool,
}

impl Port {
    /// Echo exactly what fits on the wire, including signed narrow
    /// fields, rounding, saturation and finite REAL checks. A private
    /// word keeps differently named simulated channels independent.
    fn encode(&self, value: ChannelValue) -> Result<ChannelValue, IoError> {
        let mut bytes = [0; 4];
        bits::write_value(&mut bytes, 0, 0, self.bits, self.ty, value)?;
        bits::read_value(&bytes, 0, 0, self.bits, self.ty)
    }
}

struct Follower {
    engine: gear::GearEngine,
    last: i32,
    target: Option<usize>,
}

pub(super) struct Model {
    ports: HashMap<String, Port>,
    outputs: Vec<(usize, ChannelValue)>,
    values: Image,
    routes: gear::GearRouting,
    followers: Vec<Follower>,
    inhibited: bool,
}

impl Model {
    pub(super) fn load(
        name: &str,
        config: &EthercatConfig,
    ) -> Result<(Self, Vec<SlaveDiscovery>), IoError> {
        validate::validate_channel_refs(&config.channels, &config.slaves)
            .map_err(IoError::Connect)?;
        let discovered = discover(config);
        if !config.slaves.is_empty() {
            validate::validate_pdi_ranges(&config.channels, &discovered)
                .map_err(IoError::Connect)?;
        }
        if let Err(why) = validate::validate_channel_shapes(&config.channels) {
            tracing::warn!(
                device = %name, %why,
                "real EtherCAT would refuse these channels. Simulation uses separate \
                 aligned slots and the type width for invalid bit lengths"
            );
        }
        let mut ports = HashMap::with_capacity(config.channels.len());
        let mut outputs = Vec::new();
        let mut values = Vec::with_capacity(config.channels.len());
        for (slot, c) in config.channels.iter().enumerate() {
            let ty = c.data_type;
            let bits = if bits::check_width(ty, c.bit_length).is_ok() {
                c.bit_length
            } else {
                bits::lane_bits(ty)
            };
            let output = c.direction == EthercatPdoDirection::RxPdo;
            let zero = bits::read_value(&[0; 4], 0, 0, bits, ty)?;
            values.push(zero);
            if output {
                outputs.push((slot, zero));
            }
            ports.insert(
                c.name.clone(),
                Port {
                    slot,
                    ty,
                    bits,
                    output,
                },
            );
        }
        let names = ports.keys().map(String::as_str).collect();
        gear::validate_channels(&config.gear, &names).map_err(IoError::Connect)?;
        let (engines, routes) = gear::build(&config.gear);
        let followers = engines
            .into_iter()
            .map(|engine| {
                let target = config.channels.iter().position(|c| {
                    c.slave_index == engine.follower_index
                        && c.direction == EthercatPdoDirection::RxPdo
                        && c.pdi_byte_offset as usize == engine.target_off
                });
                Follower {
                    engine,
                    last: 0,
                    target,
                }
            })
            .collect();
        Ok((
            Self {
                ports,
                outputs,
                values: values.into_boxed_slice(),
                routes,
                followers,
                inhibited: false,
            },
            discovered,
        ))
    }

    pub(super) fn has_followers(&self) -> bool {
        !self.followers.is_empty()
    }

    /// The follower is ideal (Operation Enabled, actual = last target).
    /// An axis master has no encoder here and remains stationary.
    pub(super) fn tick(&mut self) {
        if self.inhibited {
            return;
        }
        for follower in &mut self.followers {
            let master = match follower.engine.master {
                gear::MasterSrc::Virtual => None,
                gear::MasterSrc::Axis { .. } => Some(0),
            };
            follower.last = follower.engine.tick(0x0027, follower.last, master, true);
            if let Some(slot) = follower.target {
                self.values[slot] = ChannelValue::I32(follower.last);
            }
        }
    }

    pub(super) fn inhibit(&mut self) {
        self.inhibited = true;
        for axis in &mut self.followers {
            axis.engine.inhibit_outputs();
        }
        self.apply(None);
    }

    pub(super) fn apply(&mut self, frame: Option<&Image>) {
        let frame = frame.filter(|_| !self.inhibited);
        for &(slot, zero) in &self.outputs {
            self.values[slot] = frame.map_or(zero, |image| image[slot]);
        }
    }

    pub(super) fn snapshot(&self) -> Image {
        self.values.clone()
    }

    fn port(&self, name: &str) -> Result<&Port, IoError> {
        self.ports
            .get(name)
            .ok_or_else(|| IoError::UnknownChannel(name.into()))
    }

    pub(super) fn read(&self, name: &str, staged: Option<&Image>) -> Result<ChannelValue, IoError> {
        if let Some(value) = self.routes.read(name) {
            return Ok(value);
        }
        Ok(staged.unwrap_or(&self.values)[self.port(name)?.slot])
    }

    pub(super) fn write(
        &mut self,
        name: &str,
        value: ChannelValue,
        staged: Option<&mut Image>,
    ) -> Result<(), IoError> {
        if self.inhibited {
            return Err(IoError::Transport(
                "ethercat ordinary outputs are inhibited".into(),
            ));
        }
        if let Some(result) = self.routes.write(name, &value) {
            return result;
        }
        let port = self.port(name)?;
        if !port.output {
            return Err(IoError::TypeMismatch {
                channel: name.into(),
                value,
            });
        }
        let slot = port.slot;
        let encoded = port.encode(value).map_err(|_| IoError::TypeMismatch {
            channel: name.into(),
            value,
        })?;
        staged.unwrap_or(&mut self.values)[slot] = encoded;
        Ok(())
    }
}

fn discover(config: &EthercatConfig) -> Vec<SlaveDiscovery> {
    let mut extents: HashMap<u16, (u16, u16)> = HashMap::new();
    for c in &config.channels {
        let (input, output) = extents.entry(c.slave_index).or_default();
        let size = match c.direction {
            EthercatPdoDirection::TxPdo => input,
            EthercatPdoDirection::RxPdo => output,
        };
        *size = (*size).max(
            c.pdi_byte_offset
                .saturating_add(u16::from(c.bit_length).div_ceil(8)),
        );
    }
    config
        .slaves
        .iter()
        .map(|s| {
            let (input_bytes, output_bytes) = extents.get(&s.index).copied().unwrap_or_default();
            SlaveDiscovery {
                index: s.index,
                name: s.name.clone(),
                input_bytes,
                output_bytes,
                vendor_id: s.vendor_id,
                product_id: s.product_id,
            }
        })
        .collect()
}
