//! Exact integer limits and readings for project policy and alarms.
//! Preserve all signed and unsigned 64-bit counts, including when comparing
//! one of them with a real threshold or recording it for a JSON client.
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::{cmp::Ordering, fmt};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, TS)]
#[ts(export)]
pub struct NumericValue(#[ts(type = "number | string")] Number);

#[derive(Debug, Clone, Copy)]
enum Number {
    Integer(i128),
    Real(f64),
}
use Number::*;

impl NumericValue {
    pub const ZERO: Self = Self(Integer(0));

    /// Compare against limit ± deadband. A real with an integral value
    /// (e.g. a TOML 2.0) can also participate in exact integer arithmetic.
    /// Any intermediate sum of these whole operands fits in i128.
    pub fn cmp_offset(self, limit: Self, band: Self, subtract: bool) -> Option<Ordering> {
        fn whole(v: Number) -> Number {
            match v {
                Real(x) if x.abs() <= u64::MAX as f64 && x.fract() == 0.0 => Integer(x as i128),
                _ => v,
            }
        }
        let delta = match (whole(band.0), subtract) {
            (Integer(n), true) => Integer(-n),
            (Real(x), true) => Real(-x),
            (n, false) => n,
        };
        match (whole(limit.0), delta) {
            (Integer(a), Integer(b)) => self.partial_cmp(&Self(Integer(a + b))),
            (Real(a), Real(b)) => self.partial_cmp(&Self(Real(a + b))),
            (Integer(a), Real(b)) | (Real(b), Integer(a)) => match whole(self.0) {
                // A fractional band must not disappear beside a high count.
                Integer(n) => Self(Integer(n - a)).partial_cmp(&Self(Real(b))),
                Real(x) => x.partial_cmp(&(a as f64 + b)),
            },
        }
    }

    pub fn is_finite(self) -> bool {
        !matches!(self.0, Real(v) if !v.is_finite())
    }

    pub fn ceil_integer(self) -> i128 {
        match self.0 {
            Integer(n) => n,
            Real(x) => x.ceil() as i128,
        }
    }

    pub fn floor_integer(self) -> i128 {
        match self.0 {
            Integer(n) => n,
            Real(x) => x.floor() as i128,
        }
    }

    /// For floating-point targets round an exact integer bound inward.
    pub fn ceil_float(self) -> f64 {
        match self.0 {
            Real(x) => x,
            Integer(n) => {
                let x = n as f64;
                if (x as i128) < n {
                    x.next_up()
                } else {
                    x
                }
            }
        }
    }

    pub fn floor_float(self) -> f64 {
        match self.0 {
            Real(x) => x,
            Integer(n) => {
                let x = n as f64;
                if (x as i128) > n {
                    x.next_down()
                } else {
                    x
                }
            }
        }
    }
}

impl Default for NumericValue {
    fn default() -> Self {
        Self::ZERO
    }
}

impl From<i64> for NumericValue {
    fn from(n: i64) -> Self {
        Self(Integer(n.into()))
    }
}

impl From<u64> for NumericValue {
    fn from(n: u64) -> Self {
        Self(Integer(n.into()))
    }
}

impl From<f64> for NumericValue {
    fn from(x: f64) -> Self {
        Self(Real(x))
    }
}

impl PartialEq for NumericValue {
    fn eq(&self, other: &Self) -> bool {
        self.partial_cmp(other) == Some(Ordering::Equal)
    }
}

impl PartialOrd for NumericValue {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        // Only a tie after rounding can hide an adjacent integer. In
        // that case the float is integral and fits comfortably in i128.
        fn compare(n: i128, x: f64) -> Option<Ordering> {
            Some(
                (n as f64)
                    .partial_cmp(&x)?
                    .then_with(|| n.cmp(&(x as i128))),
            )
        }
        match (self.0, other.0) {
            (Integer(a), Integer(b)) => a.partial_cmp(&b),
            (Real(a), Real(b)) => a.partial_cmp(&b),
            (Integer(a), Real(b)) => compare(a, b),
            (Real(a), Integer(b)) => compare(b, a).map(Ordering::reverse),
        }
    }
}

impl fmt::Display for NumericValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Integer(n) => n.fmt(f),
            Real(x) => x.fmt(f),
        }
    }
}

impl Serialize for NumericValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Real(x) => serializer.serialize_f64(x),
            Integer(n) if n.abs() < 1 << 53 => serializer.serialize_i64(n as i64),
            Integer(n) => serializer.collect_str(&n),
        }
    }
}

impl<'de> Deserialize<'de> for NumericValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Limit;
        impl de::Visitor<'_> for Limit {
            type Value = NumericValue;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a number or quoted decimal 64-bit integer")
            }
            fn visit_i64<E: de::Error>(self, n: i64) -> Result<Self::Value, E> {
                Ok(NumericValue(Integer(n.into())))
            }
            fn visit_u64<E: de::Error>(self, n: u64) -> Result<Self::Value, E> {
                Ok(NumericValue(Integer(n.into())))
            }
            fn visit_f64<E: de::Error>(self, x: f64) -> Result<Self::Value, E> {
                Ok(NumericValue(Real(x)))
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                let n = s.parse::<i128>().map_err(E::custom)?;
                if !(i128::from(i64::MIN)..=i128::from(u64::MAX)).contains(&n) {
                    return Err(E::custom("integer outside LINT and ULINT range"));
                }
                Ok(NumericValue(Integer(n)))
            }
        }
        deserializer.deserialize_any(Limit)
    }
}
