//! Resolve allowlist entries once, then bound values in their native type.
//! Forces are debug overrides (ADR-0002). Pulse resets are internal writes.
use super::*;
use crate::debug_value::Encoding;
use project::NumericValue;

/// The first matching rule wins, whether bare or instance-qualified.
/// Map the chosen rule to a numeric target before the first scan.
pub(super) enum WritePolicy {
    Open,
    Allowlist(HashMap<VarSlot, Bounds>),
}

pub(super) struct Bounds {
    ty: Scalar,
    min: Option<NumericValue>,
    max: Option<NumericValue>,
}

impl WritePolicy {
    pub(super) fn bind(governance: &WriteGovernance, units: &[ProgramUnit]) -> Self {
        if governance.write_mode == WriteMode::Open {
            return Self::Open;
        }
        let mut rules = HashMap::with_capacity(governance.rules.len());
        for (index, rule) in governance.rules.iter().enumerate() {
            rules
                .entry(project::tag_key(&rule.variable))
                .or_insert((index, rule));
        }
        let mut targets = HashMap::new();
        for (u, unit) in units.iter().enumerate() {
            let instance = unit.instance.to_lowercase();
            for var in &unit.compiled.debug().variables {
                let name = project::tag_key(&var.name);
                let qualified = format!("{instance}.{name}");
                if let Some((_, rule)) = [rules.get(&name), rules.get(qualified.as_str())]
                    .into_iter()
                    .flatten()
                    .min_by_key(|(i, _)| *i)
                {
                    // The subsequent encoder rejects opaque / read-only slots.
                    targets.insert(
                        (u, var.slot),
                        Bounds {
                            ty: var.scalar.unwrap_or(Scalar::Dint),
                            min: rule.min,
                            max: rule.max,
                        },
                    );
                }
            }
        }
        Self::Allowlist(targets)
    }

    pub(super) fn access(
        &self,
        unit: usize,
        symbol: &ia2_st::Symbol,
        operations: Option<&Operations>,
    ) -> VarAccess {
        if !symbol.writable || operations.is_some_and(|op| op.plc.reserves(unit, symbol.slot)) {
            return VarAccess::ReadOnly;
        }
        match self {
            Self::Allowlist(rules) if !rules.contains_key(&(unit, symbol.slot)) => {
                VarAccess::ForceOnly
            }
            _ => VarAccess::Write,
        }
    }

    pub(super) fn apply(
        &self,
        name: &str,
        target: VarSlot,
        value: DebugValue,
    ) -> Result<DebugValue, RuntimeWriteError> {
        let Self::Allowlist(rules) = self else {
            return Ok(value);
        };
        let rule = rules.get(&target);
        let Some(rule) = rule else {
            return Err(RuntimeWriteError::GovernanceDenied(format!(
                "{name} (write_mode = allowlist, no rule allows it)"
            )));
        };
        if rule.min.is_none() && rule.max.is_none() {
            return Ok(value);
        }
        let lo = rule.min.unwrap_or(f64::NEG_INFINITY.into());
        let hi = rule.max.unwrap_or(f64::INFINITY.into());
        // Degenerate bounds should be rejected at project load; if a bad
        // rule slips through anyway, deny rather than guess a range the
        // author never declared.
        if lo > hi
            || rule.min.is_some_and(|v| !v.is_finite())
            || rule.max.is_some_and(|v| !v.is_finite())
        {
            return Err(RuntimeWriteError::GovernanceDenied(format!(
                "{name} (rule bounds min {lo} / max {hi} do not form a valid range — fix project.toml)"
            )));
        }
        let ty = rule.ty;
        if let Some(source) = value.scalar() {
            if ty != source {
                return Err(RuntimeWriteError::InvalidTarget(format!(
                    "'{name}' is {}, not {}",
                    ty.name(),
                    source.name()
                )));
            }
        }
        let denied = || {
            RuntimeWriteError::GovernanceDenied(format!(
                "{name} (rule range [{lo}, {hi}] contains no writable {} value for {})",
                if ty == Scalar::Lreal && value.scalar().is_some() {
                    "floating-point"
                } else {
                    "integer"
                },
                ty.name()
            ))
        };
        let applied = match value.0 {
            Encoding::Word(word) if ty == Scalar::Real => {
                clamp_real(word as u32, lo, hi, name)?.cast_signed().into()
            }
            Encoding::Typed(Scalar::Real, bits) => DebugValue(Encoding::Typed(
                ty,
                clamp_real(bits as u32, lo, hi, name)?.into(),
            )),
            Encoding::Typed(Scalar::Lreal, bits) => {
                let current = f64::from_bits(bits);
                let (low, high) = (lo.ceil_float(), hi.floor_float());
                if low > high {
                    return Err(denied());
                }
                let clamped = current.clamp(low, high);
                if !clamped.is_finite() {
                    return Err(denied());
                }
                DebugValue(Encoding::Typed(ty, clamped.to_bits()))
            }
            // A legacy LREAL word is an integer by value. Typed integers
            // never pass through f64, including when a bound is present.
            encoding => {
                let (current, min, max) = match encoding {
                    Encoding::Word(word) => {
                        let (min, max) = ty.debug_range();
                        (
                            i128::from(ty.debug_integer(word)),
                            i128::from(min),
                            i128::from(max),
                        )
                    }
                    Encoding::Typed(_, bits) => {
                        let (min, max) = ty.integer_range();
                        let n = if ty.is_signed() {
                            i128::from(bits as i64)
                        } else {
                            i128::from(bits)
                        };
                        (n, min, max)
                    }
                };
                // The saturating conversion also maps the open ends ±∞
                // outside every representable PLC integer.
                let mut low = min.max(lo.ceil_integer());
                let mut high = max.min(hi.floor_integer());
                if low > high {
                    return Err(denied());
                }
                if ty == Scalar::Date {
                    const DAY: i128 = 86_400_000;
                    low += (-low).rem_euclid(DAY);
                    high -= high.rem_euclid(DAY);
                    if low > high {
                        return Err(denied());
                    }
                }
                let n = current.clamp(low, high);
                match encoding {
                    Encoding::Word(_) => DebugValue::from(n as i32),
                    Encoding::Typed(..) => DebugValue(Encoding::Typed(ty, n as u64)),
                }
            }
        };
        if applied != value {
            tracing::warn!(variable=%name, requested=%value, written=%applied, "write clamped to the governance rule's range");
        }
        Ok(applied)
    }
}

fn clamp_real(
    bits: u32,
    lo: NumericValue,
    hi: NumericValue,
    name: &str,
) -> Result<u32, RuntimeWriteError> {
    let current = f32::from_bits(bits);
    if !current.is_finite() {
        return Err(RuntimeWriteError::GovernanceDenied(format!(
            "{name} (value {current} cannot be checked against the rule's min/max)"
        )));
    }
    // Round the f64 rule INWARD at each end before comparing f32 values.
    let (lo, hi) = (lo.ceil_float(), hi.floor_float());
    let mut low = lo as f32;
    if f64::from(low) < lo {
        low = low.next_up();
    }
    let mut high = hi as f32;
    if f64::from(high) > hi {
        high = high.next_down();
    }
    if low == f32::INFINITY || high == f32::NEG_INFINITY || low > high {
        return Err(RuntimeWriteError::GovernanceDenied(format!(
            "{name} (rule range [{lo}, {hi}] contains no representable REAL value)"
        )));
    }
    Ok(current.clamp(low, high).to_bits())
}
