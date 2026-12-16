//! Checkpoints are evidence. Decode the exact bytes, including duplicate
//! member checks, before automatic recovery or an explicit migration.
use super::*;
use serde::de::{Error, MapAccess, Visitor};
use std::io::{self, Write};
use std::marker::PhantomData;

/// One readable line per variable, including its layout and lossless bits.
/// Let serde_json own the complete schema, quoting and number syntax.
#[derive(Default)]
struct Lines(usize);

impl serde_json::ser::Formatter for Lines {
    fn begin_object<W: ?Sized + Write>(&mut self, out: &mut W) -> io::Result<()> {
        self.0 += 1;
        out.write_all(b"{")
    }

    fn begin_object_key<W: ?Sized + Write>(&mut self, out: &mut W, first: bool) -> io::Result<()> {
        if !first {
            out.write_all(b",")?;
        }
        match self.0 {
            1 => out.write_all(b"\n  "),
            2 => out.write_all(b"\n    "),
            _ => Ok(()),
        }
    }

    fn end_object<W: ?Sized + Write>(&mut self, out: &mut W) -> io::Result<()> {
        self.0 -= 1;
        out.write_all(match self.0 {
            0 => b"\n}",
            1 => b"\n  }",
            _ => b"}",
        })
    }
}

pub(super) fn encode(state: &RetainState, mut bytes: Vec<u8>) -> Result<String, String> {
    bytes.clear();
    state
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut bytes,
            Lines::default(),
        ))
        .map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

/// A regular map deserializer silently replaces the first occurrence.
/// Bound memory while reading, before an unknown or repeated name can
/// be treated as an optional, removed variable.
pub(super) fn unique_vars<'de, D, V>(decoder: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct Vars<V>(PhantomData<V>);
    impl<'de, V: Deserialize<'de>> Visitor<'de> for Vars<V> {
        type Value = BTreeMap<String, V>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a map of distinct RETAIN variable names")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut vars = BTreeMap::new();
            let mut bytes = 0usize;
            while let Some(key) = map.next_key::<String>()? {
                bytes = bytes.saturating_add(key.len());
                if vars.len() >= ia2_st::MAX_PUBLIC_SYMBOLS || bytes > ia2_st::MAX_RETAIN_KEY_BYTES
                {
                    return Err(A::Error::custom(
                        "RETAIN input exceeds 131,072 cells or 16 MiB of keys",
                    ));
                }
                match vars.entry(key) {
                    std::collections::btree_map::Entry::Occupied(_) => {
                        return Err(A::Error::custom("duplicate RETAIN variable key"));
                    }
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(map.next_value()?);
                    }
                }
            }
            Ok(vars)
        }
    }
    decoder.deserialize_map(Vars(PhantomData))
}

pub(super) fn decode(bytes: &[u8]) -> Result<RetainState, (RecoveryKind, String)> {
    // Current checkpoints use one typed pass. On failure, inspect only
    // the header to distinguish legacy data from a malformed current file.
    let error = match serde_json::from_slice::<RetainState>(bytes) {
        Ok(state) if state.schema == SCHEMA => {
            if state.vars.keys().any(|name| {
                name.is_empty()
                    || name.bytes().any(|b| b.is_ascii_uppercase())
                    || (!name.is_ascii() && name.to_lowercase() != *name)
            }) {
                return Err((
                    RecoveryKind::Corrupt,
                    "noncanonical RETAIN variable key".into(),
                ));
            }
            return Ok(state);
        }
        Ok(state) => format!("unsupported RETAIN schema {}", state.schema),
        Err(e) => e.to_string(),
    };
    #[derive(Deserialize)]
    struct Header {
        schema: u64,
    }
    match serde_json::from_slice::<Header>(bytes).map(|h| h.schema) {
        Ok(1 | 2) => Err((
            RecoveryKind::LegacyUnverified,
            "legacy RETAIN needs explicit migration with identity and type evidence or a cold start".into(),
        )),
        Ok(n) if n != u64::from(SCHEMA) => Err((
            RecoveryKind::UnsupportedVersion,
            format!("schema {n} has no migration decoder"),
        )),
        _ => Err((RecoveryKind::Corrupt, error)),
    }
}

pub(super) fn migrate(
    bytes: &[u8],
    request: &ResolveRequest,
    plan: &Plan,
    policy: &RetainPolicy,
) -> Result<RetainState, String> {
    let mut target = plan.initial.clone();
    let sources = match decode(bytes) {
        Ok(old) => {
            if old.identity != target.identity {
                return Err(
                    "migration cannot transfer state across project/instance identities".into(),
                );
            }
            old.vars
        }
        Err((RecoveryKind::LegacyUnverified, _)) => {
            if request.attested_source_identity.as_ref() != Some(&target.identity) {
                return Err("legacy migration needs attested_source_identity matching the destination; verify it from external evidence".into());
            }
            #[derive(Deserialize)]
            struct Legacy {
                schema: u64,
                #[serde(deserialize_with = "unique_vars")]
                vars: BTreeMap<String, serde_json::Number>,
            }
            let Legacy { schema, vars } =
                serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
            let mut sources = BTreeMap::new();
            for rule in &request.rules {
                let value = vars
                    .get(&rule.from)
                    .ok_or_else(|| format!("missing source {}", rule.from))?;
                let raw = if schema == 1 {
                    let i = value.as_i64().ok_or("schema 1 needs i32")?;
                    i32::try_from(i).map_err(|_| "schema 1 outside i32")? as i64 as u64
                } else {
                    value.as_u64().ok_or("schema 2 needs u64")?
                };
                sources.insert(
                    rule.from.clone(),
                    RetainedValue {
                        layout: rule.source_layout.clone(),
                        bits: raw.to_string(),
                    },
                );
            }
            sources
        }
        Err((_, reason)) => return Err(reason),
    };
    let mut assigned = std::collections::HashSet::new();
    for rule in &request.rules {
        if !assigned.insert(rule.to.as_str()) {
            return Err("duplicate migration target".into());
        }
        let old = sources
            .get(&rule.from)
            .ok_or_else(|| format!("missing source {}", rule.from))?;
        if old.layout != rule.source_layout {
            return Err(format!("source layout mismatch: {}", rule.from));
        }
        let new = target
            .vars
            .get_mut(&rule.to)
            .ok_or_else(|| format!("unknown target {}", rule.to))?;
        let raw = old.raw()?;
        new.bits = match rule.conversion {
            Conversion::Exact if old.layout == new.layout => raw.to_string(),
            Conversion::DintToReal
                if old.layout.type_name == "DINT" && new.layout.type_name == "REAL" =>
            {
                let value = raw as i32;
                let converted = value as f32;
                if converted as f64 != value as f64 {
                    return Err("DINT -> REAL would lose integer precision".into());
                }
                u64::from(converted.to_bits()).to_string()
            }
            _ => return Err("migration type/conversion mismatch".into()),
        };
    }
    // Explicit defaults during migration apply only to optional cells.
    // Check each required key once, even for large, sparsely mapped plans.
    if request.initialize_required {
        for (_, key) in policy.required_keys() {
            if !assigned.contains(key.as_str()) {
                return Err(format!("migration needs an explicit rule for {key}"));
            }
        }
    } else if let Some(key) = target
        .vars
        .keys()
        .find(|key| !assigned.contains(key.as_str()))
    {
        return Err(format!("migration needs an explicit rule for {key}"));
    }
    Ok(target)
}
