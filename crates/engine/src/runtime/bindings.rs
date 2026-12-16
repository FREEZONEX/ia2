//! Case-insensitive names are bound at activation. Every subsequent operation
//! uses the same (unit, slot) identity, including aliases, pulses and reconnects.
use super::{ChannelValue, Direction, Mapping, Operations, ProgramUnit, RuntimeWriteError, Scalar};
use ia2_st::{DebugInfo, Symbol, Trap};
use project::tag_key;
use std::collections::{HashMap, HashSet};

use super::VarSlot as Target;
use crate::{debug_value::Encoding, DebugValue};

pub(super) struct Bindings {
    instances: HashMap<String, usize>,
    slots: Vec<HashMap<String, u16>>,
    bare: HashMap<String, Option<Target>>,
}

impl Bindings {
    pub(super) fn new(units: &[ProgramUnit]) -> Self {
        let mut instances = HashMap::with_capacity(units.len());
        let mut slots = Vec::with_capacity(units.len());
        let mut bare = HashMap::new();
        for (unit, u) in units.iter().enumerate() {
            instances.insert(u.instance.to_lowercase(), unit);
            let vars = &u.compiled.debug().variables;
            let mut names = HashMap::with_capacity(vars.len());
            for v in vars {
                let key = v.name.to_ascii_lowercase();
                if units.len() > 1 {
                    bare.entry(key.clone())
                        .and_modify(|old| *old = None)
                        .or_insert(Some((unit, v.slot)));
                }
                names.insert(key, v.slot);
            }
            slots.push(names);
        }
        Self {
            instances,
            slots,
            bare,
        }
    }

    /// Snapshot and alarm names preserve declaration spelling. Qualify
    /// only the names that occur in more than one scheduled instance.
    pub(super) fn snapshot_name(&self, instance: &str, variable: &str) -> String {
        if !self.bare.is_empty() && self.bare.get(tag_key(variable).as_ref()) == Some(&None) {
            format!("{instance}.{variable}")
        } else {
            variable.to_owned()
        }
    }

    fn qualified(&self, unit: usize, variable: &str) -> Option<Target> {
        self.slots[unit].get(variable).map(|&slot| (unit, slot))
    }

    pub(super) fn lookup(&self, name: &str) -> Result<Option<Target>, RuntimeWriteError> {
        let key = tag_key(name);
        if let Some((instance, variable)) = key.split_once('.') {
            return Ok(self
                .instances
                .get(instance)
                .and_then(|&i| self.qualified(i, variable)));
        }
        if self.slots.len() == 1 {
            return Ok(self.qualified(0, &key));
        }
        match self.bare.get(key.as_ref()) {
            Some(None) => Err(RuntimeWriteError::InvalidTarget(format!(
                "ambiguous variable '{name}', use instance.variable"
            ))),
            target => Ok(target.copied().flatten()),
        }
    }

    pub(super) fn writable(
        &self,
        name: &str,
        operations: Option<&Operations>,
    ) -> Result<Target, RuntimeWriteError> {
        let (u, slot) = self
            .lookup(name)?
            .ok_or_else(|| RuntimeWriteError::UnknownVariable(name.into()))?;
        if operations.is_some_and(|op| op.plc.reserves(u, slot)) {
            return Err(RuntimeWriteError::GovernanceDenied(format!(
                "{name} (reserved by the operation contract)"
            )));
        }
        Ok((u, slot))
    }

    fn route(&self, m: &Mapping) -> Result<Target, String> {
        // Single-instance projects predate tasks.toml and can carry a
        // legacy application label. Never guess a unit in a multi-task run.
        let target = if self.slots.len() == 1 {
            self.qualified(0, &tag_key(&m.variable))
        } else if m.application.is_empty() {
            self.lookup(&m.variable).map_err(|e| e.to_string())?
        } else {
            self.instances
                .get(&m.application.to_lowercase())
                .and_then(|&i| self.qualified(i, &tag_key(&m.variable)))
        };
        target.ok_or_else(|| {
            format!(
                "no declared PROGRAM variable '{}.{}'",
                m.application, m.variable
            )
        })
    }

    pub(super) fn bind(
        &self,
        m: &Mapping,
        units: &[ProgramUnit],
    ) -> Result<(usize, u16, Scalar), String> {
        let (u, slot) = self.route(m)?;
        let info = units[u]
            .compiled
            .debug()
            .var(slot)
            .ok_or_else(|| format!("missing declaration for '{}'", m.variable))?;
        if m.direction == Direction::Input && !info.writable {
            return Err(format!("input target '{}' is read-only", m.variable));
        }
        let ty = info.scalar.filter(|s| !s.is_text()).ok_or_else(|| {
            format!(
                "unsupported channel type '{}' on '{}'",
                info.type_name, m.variable
            )
        })?;
        Ok((u, slot, ty))
    }
}

pub(crate) fn validate_bindings(
    units: &[ProgramUnit],
    mappings: &[Mapping],
    alarms: &[project::AlarmDef],
    issues: &mut Vec<crate::CheckDiagnostic>,
) {
    if mappings.is_empty() && alarms.is_empty() {
        return;
    }
    let index = Bindings::new(units);
    let mut bound = HashSet::new();
    for (i, m) in mappings.iter().enumerate() {
        let message = match index.bind(m, units) {
            // Exactly one input source per slot. An output can fan out
            // to distinct channels, as reported by validate_iomap.
            Ok((u, slot, _))
                if bound.insert((
                    u,
                    slot,
                    (m.direction == Direction::Output).then_some((&m.device, &m.channel)),
                )) =>
            {
                continue
            }
            Ok((u, _, _)) => format!(
                "duplicate {:?} mapping for '{}.{}'",
                m.direction, units[u].instance, m.variable
            ),
            Err(e) => e,
        };
        issues.push(crate::CheckDiagnostic::project(
            "iomap-validate",
            format!("iomap row {}: {message}", i + 1),
        ));
    }
    if alarms.is_empty() {
        return;
    }
    let mut observable = HashSet::new();
    for u in units {
        for v in &u.compiled.debug().variables {
            if v.scalar.is_some_and(|ty| ty.decode(0).is_some()) {
                observable.insert(index.snapshot_name(&u.instance, &v.name));
            }
        }
    }
    for issue in project::validate_alarms(alarms, &observable) {
        issues.push(crate::CheckDiagnostic::project(
            "alarms-validate",
            format!("alarm #{}: {}", issue.alarm_index + 1, issue.message),
        ));
    }
}

pub(super) fn encode_write(
    map: &DebugInfo,
    slot: u16,
    name: &str,
    value: DebugValue,
) -> Result<u64, RuntimeWriteError> {
    let symbol: &Symbol = map
        .var(slot)
        .ok_or_else(|| RuntimeWriteError::UnknownVariable(name.into()))?;
    let encoded = match value.0 {
        Encoding::Word(word) => symbol.encode_write(word),
        Encoding::Typed(_, _) if !symbol.writable => Err(Trap::ReadOnly),
        Encoding::Typed(ty, bits) if Some(ty) == symbol.scalar => Ok(bits),
        Encoding::Typed(ty, _) => {
            return Err(RuntimeWriteError::InvalidTarget(format!(
                "'{name}' is {}, not {}",
                symbol.type_name,
                ty.name()
            )))
        }
    };
    encoded.map_err(|trap| match trap {
        Trap::ReadOnly => RuntimeWriteError::InvalidTarget(format!(
            "'{name}' ({}) is read-only",
            symbol.type_name
        )),
        Trap::OutOfRange => RuntimeWriteError::InvalidTarget(format!(
            "value {value} is outside the writable range of '{name}' ({})",
            symbol.type_name
        )),
        _ => RuntimeWriteError::Vm(format!("{trap:?}")),
    })
}

/// Channel data is a typed wire representation. Preserve wide unsigned
/// readings and signed extension independently of the HTTP i32 write format.
pub(super) fn channel_bits(ty: Scalar, value: ChannelValue) -> u64 {
    match ty {
        Scalar::Lreal => value.to_f64().to_bits(),
        Scalar::Real => value.to_f32().to_bits().into(),
        // Scaled readings are floating point. Avoid the legacy signed
        // debug lane when a wide destination can hold the numeric value.
        Scalar::Udint | Scalar::Dword | Scalar::Ulint | Scalar::Lword
            if matches!(value, ChannelValue::Real(_) | ChannelValue::F64(_)) =>
        {
            if ty.width() == 32 {
                u64::from(value.to_f64() as u32)
            } else {
                value.to_f64() as u64
            }
        }
        _ if ty.width() == 64 && matches!(value, ChannelValue::Real(_) | ChannelValue::F64(_)) => {
            value.to_f64() as i64 as u64
        }
        _ => match value {
            ChannelValue::U32(n) => u64::from(n),
            _ => value.to_i32() as u64,
        },
    }
}
