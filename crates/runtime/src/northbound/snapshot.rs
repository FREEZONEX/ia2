//! Serialize directly into one bounded frame. Avoid cloning the entire
//! symbol map before discovering that a message exceeds the packet limit.
use super::{VarSnapshot, MAX_SNAPSHOT_PAYLOAD_BYTES};
use ia2_engine::{monitor::typed_value, DeviceHealth, VarValue};
use serde::{ser::SerializeMap, Serialize, Serializer};
use std::io::{self, Write};
use std::sync::Arc;

#[derive(Serialize)]
struct Frame<'a> {
    ts_us: u64,
    scan: u64,
    run_id: Option<&'a str>,
    sequence: Option<u64>,
    values: Values<'a>,
    inputs: Inputs<'a>,
    device_health: Option<&'a [DeviceHealth]>,
}

struct Values<'a>(&'a [Arc<VarValue>]);
struct Inputs<'a>(&'a [Arc<VarValue>]);

impl Serialize for Values<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for v in self.0 {
            map.serialize_entry(&v.name, &typed_value(&v.type_name, v.bits, &v.value))?;
        }
        map.end()
    }
}

impl Serialize for Inputs<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        for v in self.0 {
            if let Some(input) = &v.input {
                map.serialize_entry(&v.name, input)?;
            }
        }
        map.end()
    }
}

struct Payload(Vec<u8>);
impl Write for Payload {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_SNAPSHOT_PAYLOAD_BYTES - self.0.len() {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "snapshot exceeds MQTT packet limit",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn snapshot_json(s: &VarSnapshot) -> serde_json::Result<Vec<u8>> {
    let mut out = Payload(Vec::with_capacity(
        (s.vars.len() * 24 + 256).min(MAX_SNAPSHOT_PAYLOAD_BYTES),
    ));
    serde_json::to_writer(
        &mut out,
        &Frame {
            ts_us: s.timestamp_us,
            scan: s.scan_count,
            run_id: s.run_id.as_deref(),
            sequence: s.sequence,
            values: Values(&s.vars),
            inputs: Inputs(&s.vars),
            device_health: s.device_health.as_deref(),
        },
    )?;
    Ok(out.0)
}
