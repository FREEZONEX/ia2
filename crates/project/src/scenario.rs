//! Scenario files have the same type and comparison rules on both clocks.
use crate::NumericValue as Number;
use serde::{de::Error, Deserialize, Deserializer};

/// A quoted decimal can represent all ULINT values, even beyond
/// TOML's signed integer range. Never round integer thresholds to REAL.
fn threshold<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Number>, D::Error> {
    Ok(Some(match toml::Value::deserialize(de)? {
        toml::Value::Integer(v) => v.into(),
        toml::Value::Float(v) if v.is_finite() => v.into(),
        toml::Value::String(s) => s
            .parse::<u64>()
            .map(Number::from)
            .map_err(|_| D::Error::custom("expected a quoted unsigned decimal integer"))?,
        _ => return Err(D::Error::custom("expected a finite number or quoted ULINT")),
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub steps: Vec<Step>,
}

/// Exactly one of the fields must be present per step.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub wait_ms: Option<u64>,
    pub set: Option<SetStep>,
    pub expect: Option<ExpectStep>,
    pub expect_never: Option<NeverStep>,
    pub expect_alarm: Option<AlarmStep>,
    pub inject: Option<InjectStep>,
    pub expect_watchdog: Option<WatchdogStep>,
    pub expect_fault: Option<FaultStep>,
}

/// An expected terminal runtime fault, read from status rather than a stale
/// variable snapshot. Both the stopped state and its reason must match.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultStep {
    pub contains: String,
    #[serde(default = "default_within")]
    pub within_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetStep {
    pub var: String,
    /// Encoded in the target variable’s engineering units.
    pub value: toml::Value,
    pub pulse_ms: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectStep {
    pub var: String,
    pub op: CmpOp,
    #[serde(default, deserialize_with = "threshold")]
    pub value: Option<Number>,
    #[serde(default = "default_within")]
    pub within_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NeverStep {
    pub var: String,
    pub op: CmpOp,
    #[serde(default, deserialize_with = "threshold")]
    pub value: Option<Number>,
    #[serde(default = "default_within")]
    pub during_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlarmStep {
    pub id: String,
    #[serde(default = "default_true")]
    pub active: bool,
    #[serde(default = "default_within")]
    pub within_ms: u64,
}

/// Wall-clock stall request, meaningful only on the live runtime.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InjectStep {
    pub scan_stall_ms: u64,
    /// Defaults server-side to one more than the watchdog threshold.
    #[serde(default)]
    pub scans: Option<u32>,
}

/// A watchdog assertion either waits for a state or requires it
/// to hold throughout the observation window.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchdogStep {
    #[serde(default = "default_true")]
    pub tripped: bool,
    pub within_ms: Option<u64>,
    pub during_ms: Option<u64>,
}

pub fn default_within() -> u64 {
    5000
}
fn default_true() -> bool {
    true
}

impl SetStep {
    pub fn engineering(&self) -> String {
        match &self.value {
            toml::Value::Boolean(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
            toml::Value::Integer(i) => i.to_string(),
            toml::Value::Float(f) => f.to_string(),
            toml::Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CmpOp {
    Gt,
    Ge,
    Lt,
    Le,
    Eq,
    Ne,
    IsTrue,
    IsFalse,
}

impl CmpOp {
    fn validate(self, expected: Option<Number>) -> Result<(), String> {
        match (self, expected) {
            (Self::IsTrue | Self::IsFalse, None) => Ok(()),
            (Self::IsTrue | Self::IsFalse, Some(_)) => Err(format!("{self:?} takes no value")),
            (_, None) => Err(format!("{self:?} requires a comparison value")),
            _ => Ok(()),
        }
    }

    pub fn eval(self, actual: Number, expected: Option<Number>) -> bool {
        let Some(order) = actual.partial_cmp(&expected.unwrap_or(Number::ZERO)) else {
            return false;
        };
        match self {
            Self::Gt => order.is_gt(),
            Self::Ge => order.is_ge(),
            Self::Lt => order.is_lt(),
            Self::Le => order.is_le(),
            Self::Eq | Self::IsFalse => order.is_eq(),
            Self::Ne | Self::IsTrue => !order.is_eq(),
        }
    }

    pub fn describe(self, expected: Option<Number>) -> String {
        let expected = expected.unwrap_or(Number::ZERO);
        match self {
            CmpOp::IsTrue => "is TRUE".into(),
            CmpOp::IsFalse => "is FALSE".into(),
            CmpOp::Gt => format!("> {expected}"),
            CmpOp::Ge => format!(">= {expected}"),
            CmpOp::Lt => format!("< {expected}"),
            CmpOp::Le => format!("<= {expected}"),
            CmpOp::Eq => format!("== {expected}"),
            CmpOp::Ne => format!("!= {expected}"),
        }
    }
}

pub fn validate(s: &Scenario) -> Result<(), String> {
    if s.steps.is_empty() {
        return Err("scenario has no [[steps]]".into());
    }
    for (i, step) in s.steps.iter().enumerate() {
        let set_fields = [
            step.wait_ms.is_some(),
            step.set.is_some(),
            step.expect.is_some(),
            step.expect_never.is_some(),
            step.expect_alarm.is_some(),
            step.inject.is_some(),
            step.expect_watchdog.is_some(),
            step.expect_fault.is_some(),
        ]
        .iter()
        .filter(|b| **b)
        .count();
        if set_fields != 1 {
            return Err(format!(
                "step {}: exactly one of wait_ms / set / expect / expect_never / expect_alarm / inject / expect_watchdog / expect_fault (found {set_fields})",
                i + 1
            ));
        }
        if let Some(e) = &step.expect {
            e.op.validate(e.value)
                .map_err(|err| format!("step {} expect: {err}", i + 1))?;
        }
        if let Some(e) = &step.expect_never {
            e.op.validate(e.value)
                .map_err(|err| format!("step {} expect_never: {err}", i + 1))?;
        }
        if let Some(w) = &step.expect_watchdog {
            if w.within_ms.is_some() && w.during_ms.is_some() {
                return Err(format!(
                    "step {}: expect_watchdog takes within_ms (reached by deadline) OR during_ms (holds for the window), not both",
                    i + 1
                ));
            }
        }
        if let Some(fault) = &step.expect_fault {
            if fault.contains.trim().is_empty() {
                return Err(format!(
                    "step {}: expect_fault.contains must not be empty",
                    i + 1
                ));
            }
        }
    }
    Ok(())
}
