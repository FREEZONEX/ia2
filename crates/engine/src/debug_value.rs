//! Lossless debug values. The wire can carry a legacy signed word or
//! an explicitly typed ST scalar. No textual parsing on the scan thread.
use ia2_st::Scalar;
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::{fmt, str::FromStr};
use ts_rs::TS;

/// A JSON integer carries the original signed 32-bit encoding.
/// A JSON string carries a typed IEC literal, e.g. "ULINT#9007199254740993".
#[derive(Debug, Clone, Copy, PartialEq, Eq, TS)]
#[ts(export)]
pub struct DebugValue(#[ts(type = "number | string")] pub(crate) Encoding);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Encoding {
    Word(i32),
    Typed(Scalar, u64),
}

impl From<i32> for DebugValue {
    fn from(value: i32) -> Self {
        Self(Encoding::Word(value))
    }
}

impl DebugValue {
    /// Human input in engineering units. The CLI and northbound transport
    /// agree on width and packing. A typed literal never changes type to fit.
    pub fn engineering(ty: Scalar, raw: &str) -> Result<Self, String> {
        let tag = ty.name();
        if raw.len() > 128 {
            return Err("scalar literal exceeds 128 bytes".into());
        }
        let typed =
            raw.contains('#') && raw.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
        if typed || (ty.width() == 64 && !ty.is_text()) {
            let source = if typed {
                raw.to_owned()
            } else {
                format!("{tag}#{raw}")
            };
            let value = source.parse::<Self>().map_err(|e| e.to_string())?;
            if value.scalar() != Some(ty) {
                return Err(format!("expected a {tag} literal, got {raw}"));
            }
            return Ok(value);
        }
        let word = match ty {
            Scalar::Bool if raw.eq_ignore_ascii_case("true") => 1,
            Scalar::Bool if raw.eq_ignore_ascii_case("false") => 0,
            Scalar::Bool => i32::from(
                raw.parse::<i32>()
                    .map_err(|_| format!("'{raw}' doesn't fit BOOL (expected TRUE/FALSE/1/0)"))?
                    != 0,
            ),
            Scalar::Real => {
                let f: f32 = raw
                    .parse()
                    .map_err(|_| format!("'{raw}' doesn't parse as REAL (32-bit float)"))?;
                if !f.is_finite() {
                    return Err(format!(
                        "'{raw}' is not a finite REAL (overflows finite f32 range)"
                    ));
                }
                f.to_bits() as i32
            }
            _ if ty.is_integer() || ty.is_bits() => {
                let n: i64 = raw
                    .parse()
                    .map_err(|_| format!("'{raw}' doesn't parse as integer for {tag}"))?;
                let (lo, hi) = ty.debug_range();
                if !(lo..=hi).contains(&n) {
                    return Err(format!("'{raw}' is outside {tag} ({lo}..={hi}), {}-bit range exceeded, write would be truncated", ty.width()));
                }
                n as i32
            }
            _ => return Err(format!("unsupported write type {tag}")),
        };
        Ok(word.into())
    }

    pub fn word(self) -> Option<i32> {
        match self.0 {
            Encoding::Word(n) => Some(n),
            Encoding::Typed(..) => None,
        }
    }

    pub fn scalar(self) -> Option<Scalar> {
        match self.0 {
            Encoding::Typed(ty, _) => Some(ty),
            Encoding::Word(_) => None,
        }
    }
}

impl FromStr for DebugValue {
    type Err = ia2_st::Diagnostic;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (ty, bits) = ia2_st::typed_literal(text)?;
        Ok(Self(Encoding::Typed(ty, bits)))
    }
}

impl fmt::Display for DebugValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Encoding::Word(n) => n.fmt(f),
            Encoding::Typed(ty, bits) => f.write_str(&ty.typed_text(bits).ok_or(fmt::Error)?),
        }
    }
}

impl Serialize for DebugValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.word() {
            Some(n) => serializer.serialize_i32(n),
            None => serializer.collect_str(self),
        }
    }
}

impl<'de> Deserialize<'de> for DebugValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Value;
        impl de::Visitor<'_> for Value {
            type Value = DebugValue;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a signed 32-bit word or an explicitly typed IEC scalar literal")
            }
            fn visit_i64<E: de::Error>(self, n: i64) -> Result<DebugValue, E> {
                i32::try_from(n).map(DebugValue::from).map_err(E::custom)
            }
            fn visit_u64<E: de::Error>(self, n: u64) -> Result<DebugValue, E> {
                i32::try_from(n).map(DebugValue::from).map_err(E::custom)
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<DebugValue, E> {
                s.parse().map_err(E::custom)
            }
        }
        deserializer.deserialize_any(Value)
    }
}
