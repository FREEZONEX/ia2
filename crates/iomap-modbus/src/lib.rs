//! Modbus TCP / RTU IoDevice adapter, live probe helper, and an in-memory
//! demo slave so users can wire closed-loop control end-to-end without hardware.

mod client;
mod slave;

pub use client::{
    probe_modbus, ModbusDevice, ModbusProbeChannelResult, ModbusProbeDecodings, ModbusProbeRequest,
    ModbusProbeResult,
};
pub use slave::{run_demo_slave, serve_demo_slave, DemoSlave};
