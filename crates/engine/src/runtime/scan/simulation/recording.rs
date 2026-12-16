//! Opt-in logical samples. Resolve names once, then record only after
//! every invocation due at one timestamp has completed successfully.
use super::*;
use crate::monitor::typed_reading;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_COLUMNS: usize = 32;
const MAX_VALUES: usize = 65_536;
const MAX_TEXT: usize = 4 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub struct SimulationTrace {
    pub columns: Vec<TraceColumn>,
    pub rows: Vec<TraceRow>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TraceColumn {
    pub name: String,
    pub instance: String,
    pub type_name: String,
    pub interval_us: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TraceRow {
    pub step: usize,
    pub timestamp_us: u64,
    /// A null cell means the owning instance was not due at this time.
    pub values: Vec<Value>,
}

struct Channel<'a> {
    unit: usize,
    symbol: &'a ia2_st::Symbol,
}

pub(super) struct Recorder<'a> {
    pub trace: SimulationTrace,
    channels: Vec<Channel<'a>>,
    text_left: usize,
}

impl<'a> Recorder<'a> {
    pub fn bind(
        units: &'a [ProgramUnit],
        bindings: &Bindings,
        watch: &[String],
    ) -> Result<Option<Self>, String> {
        if watch.is_empty() {
            return Ok(None);
        }
        if watch.len() > MAX_COLUMNS {
            return Err(format!(
                "watch at most {MAX_COLUMNS} variables per simulation"
            ));
        }
        let mut seen = std::collections::HashSet::new();
        let mut columns = Vec::with_capacity(watch.len());
        let mut channels = Vec::with_capacity(watch.len());
        for name in watch {
            let (unit, slot) = resolve(bindings, name)?;
            if !seen.insert((unit, slot)) {
                return Err(format!("duplicate watch variable '{name}'"));
            }
            let owner = &units[unit];
            let symbol = owner
                .compiled
                .debug()
                .var(slot)
                .filter(|s| s.scalar.is_some() || s.is_enumeration())
                .ok_or_else(|| format!("'{name}' has no scalar value to record"))?;
            columns.push(TraceColumn {
                name: name.clone(),
                instance: owner.instance.clone(),
                type_name: symbol.type_name.to_string(),
                interval_us: owner.interval().as_micros() as u64,
            });
            channels.push(Channel { unit, symbol });
        }
        Ok(Some(Self {
            trace: SimulationTrace {
                columns,
                rows: vec![],
            },
            channels,
            text_left: MAX_TEXT,
        }))
    }

    pub fn record(&mut self, vms: &[Vm<'_>], step: usize, timestamp_us: u64) -> Result<(), String> {
        // All virtual clocks start at zero and never skip a period.
        let due = |col: &TraceColumn| timestamp_us.is_multiple_of(col.interval_us);
        if !self.trace.columns.iter().any(due) {
            return Ok(());
        }
        if self.trace.rows.len() >= MAX_VALUES / self.channels.len() {
            return Err(format!("virtual trace exceeds {MAX_VALUES} cells"));
        }
        let mut values = Vec::with_capacity(self.channels.len());
        for (channel, col) in self.channels.iter().zip(&self.trace.columns) {
            if !due(col) {
                values.push(Value::Null);
                continue;
            }
            let vm = &vms[channel.unit];
            let s = channel.symbol;
            let bits = vm
                .read_variable_raw(s.slot)
                .map_err(|e| format!("trace read failed: {e:?}"))?;
            let value = typed_reading(s.scalar, bits, || s.render(bits, vm.string(s.slot)));
            if let Value::String(text) = &value {
                self.text_left = self
                    .text_left
                    .checked_sub(text.len())
                    .ok_or("virtual trace exceeds 4 MiB of text")?;
            }
            values.push(value);
        }
        self.trace.rows.push(TraceRow {
            step,
            timestamp_us,
            values,
        });
        Ok(())
    }
}
