//! Identity- and type-checked RETAIN recovery, shared by server and edge.
//! Raw scalar slots are lossless decimal strings on disk and on the wire.
//! No filesystem operation occurs in a scan round.
mod codec;
mod storage;
#[cfg(test)]
mod tests;
mod worker;

use project::{ColdStartCondition, RetainPolicy};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use ts_rs::TS;

pub(crate) use worker::RetainWriter;
pub use worker::{
    CheckpointExport, CheckpointReceipt, FinalSave, PersistenceHealth, RetainControl, RetainStatus,
};
/// A run publishes its policy once and its recovery result once. Keep their
/// typed fields and the matching wire representation immutable together.
/// An SSH response is decoded into typed data, never trusted as cached JSON.
#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct Published<T> {
    data: T,
    #[serde(skip)]
    json: Option<Arc<serde_json::value::RawValue>>,
}

impl<T: Serialize> Published<T> {
    fn new(data: T) -> Arc<Self> {
        let json = serde_json::value::to_raw_value(&data).ok().map(Arc::from);
        Arc::new(Self { data, json })
    }
}

impl<T> std::ops::Deref for Published<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.data
    }
}

impl<T: Serialize> Serialize for Published<T> {
    fn serialize<S: serde::Serializer>(&self, encoder: S) -> Result<S::Ok, S::Error> {
        match &self.json {
            Some(raw) if encoder.is_human_readable() => raw.serialize(encoder),
            _ => self.data.serialize(encoder),
        }
    }
}

pub const SCHEMA: u32 = 3;

pub fn digest(bytes: &[u8]) -> String {
    project::ContentHash::new(bytes).hex()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct RetainIdentity {
    pub project_id: String,
    pub instance_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct SlotLayout {
    pub type_name: String,
    pub width_bits: u8,
}
impl SlotLayout {
    pub fn scalar(name: &str) -> Result<Self, String> {
        let ty = ia2_st::Scalar::from_name(name)
            .filter(|s| s.is_persistent())
            .ok_or_else(|| format!("unsupported RETAIN shape/type {name}; only elementary numeric/BOOL scalar slots are supported"))?;
        Ok(Self {
            type_name: ty.name().into(),
            width_bits: ty.width() as u8,
        })
    }
    fn checked_type(&self) -> Result<ia2_st::Scalar, String> {
        ia2_st::Scalar::from_name(&self.type_name)
            .filter(|ty| {
                ty.is_persistent()
                    && ty.name() == self.type_name
                    && ty.width() == u32::from(self.width_bits)
            })
            .ok_or_else(|| "inconsistent RETAIN width/type".into())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct RetainedValue {
    pub layout: SlotLayout,
    pub bits: String,
}
impl RetainedValue {
    fn raw(&self) -> Result<u64, String> {
        let ty = self.layout.checked_type()?;
        let bits = self
            .bits
            .parse::<u64>()
            .map_err(|_| "invalid unsigned 64-bit RETAIN slot")?;
        ty.retained_bits(bits)
            .ok_or_else(|| format!("bits do not fit RETAIN type {}", self.layout.type_name))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ResolutionEvidence {
    pub action: ResolutionAction,
    pub source_sha256: String,
    #[serde(default)]
    pub replaced_source_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct RetainState {
    pub schema: u32,
    pub identity: RetainIdentity,
    /// Content provenance, not an admission identity. Logic-only edits are compatible.
    pub content_sha256: String,
    #[ts(type = "number")]
    pub saved_at_unix_ms: u64,
    #[ts(type = "number")]
    pub scan_count: u64,
    #[ts(type = "number")]
    pub data_generation: u64,
    #[serde(deserialize_with = "codec::unique_vars")]
    pub vars: BTreeMap<String, RetainedValue>,
    pub resolution: Option<ResolutionEvidence>,
}

#[derive(Debug, Clone)]
pub struct RetainConfig {
    pub path: Option<PathBuf>,
    pub policy: RetainPolicy,
}
impl RetainConfig {
    pub fn ephemeral() -> Self {
        Self {
            path: None,
            policy: RetainPolicy::default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Entry {
    pub unit: usize,
    pub slot: u16,
}
pub(crate) type Restored = Vec<(Entry, u64)>;

#[derive(Debug, Clone)]
pub(crate) struct Plan {
    pub entries: Vec<Entry>,
    pub initial: RetainState,
    capture: crate::capture::Capture,
    /// Slot offsets in the BTreeMap's lexical order.
    wire_order: Vec<usize>,
}
impl Plan {
    pub fn from_units(units: &[crate::ProgramUnit], policy: &RetainPolicy) -> Result<Self, String> {
        policy.validate()?;
        let mut entries = Vec::new();
        let mut key_bytes = 0usize;
        let mut leaves = Vec::new();
        let mut capture = crate::capture::Capture::default();
        let mut content = Vec::new();
        for (unit_index, unit) in units.iter().enumerate() {
            content.extend_from_slice(&unit.compiled.fingerprint());
            content.extend_from_slice(&(unit.instance.len() as u64).to_le_bytes());
            content.extend_from_slice(unit.instance.as_bytes());
            let instance = unit.instance.to_lowercase();
            for info in &unit.compiled.debug().retained {
                let name = &info.path;
                let Some(ty) = info.scalar.filter(|ty| ty.is_persistent()) else {
                    return Err(format!(
                        "unsupported RETAIN shape {} ({name})",
                        info.type_name
                    ));
                };
                let layout = SlotLayout {
                    type_name: ty.name().into(),
                    width_bits: ty.width() as u8,
                };
                let mut key = format!("{instance}.{name}");
                key.make_ascii_lowercase();
                key_bytes = key_bytes.saturating_add(key.len());
                if entries.len() >= ia2_st::MAX_PUBLIC_SYMBOLS
                    || key_bytes > ia2_st::MAX_RETAIN_KEY_BYTES
                {
                    return Err(
                        "RETAIN plan exceeds 131,072 cells or 16 MiB of qualified keys".into(),
                    );
                }
                let raw = unit
                    .compiled
                    .initial_value(info.slot)
                    .ok_or_else(|| format!("RETAIN initial state missing {name}"))?;
                let index = entries.len();
                capture.push(unit_index, info.slot, index);
                entries.push(Entry {
                    unit: unit_index,
                    slot: info.slot,
                });
                leaves.push((
                    key,
                    RetainedValue {
                        layout,
                        bits: raw.to_string(),
                    },
                    index,
                ));
            }
        }
        // The compiler emits each instance in ascending slot order. Sort
        // exactly one table of names for disk order and keep the permutation.
        if !entries.is_sorted_by_key(|e| (e.unit, e.slot)) {
            return Err("RETAIN slots out of order".into());
        }
        leaves.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        if let Some(pair) = leaves.windows(2).find(|p| p[0].0 == p[1].0) {
            return Err(format!("duplicate RETAIN key {}", pair[0].0));
        }
        let wire_order = leaves.iter().map(|r| r.2).collect();
        let vars: BTreeMap<_, _> = leaves.into_iter().map(|(k, v, _)| (k, v)).collect();
        for (required, key) in policy.required_keys() {
            if !vars.contains_key(&key) {
                return Err(format!("required RETAIN key {required} is not declared"));
            }
        }
        Ok(Self {
            entries,
            capture,
            wire_order,
            initial: RetainState {
                schema: SCHEMA,
                identity: RetainIdentity {
                    project_id: policy.project_id.clone().unwrap_or_default(),
                    instance_id: policy.instance_id.clone(),
                },
                content_sha256: digest(&content),
                saved_at_unix_ms: 0,
                scan_count: 0,
                data_generation: 0,
                vars,
                resolution: None,
            },
        })
    }
    /// The writer reuses a private map. A successful export is immutable
    /// as long as any reader holds it. Only decimal values change per scan.
    fn fill(&self, state: &mut RetainState, raw: &[u64]) {
        use std::fmt::Write;
        debug_assert_eq!(raw.len(), self.entries.len());
        debug_assert_eq!(state.vars.len(), self.wire_order.len());
        for (cell, &slot) in state.vars.values_mut().zip(&self.wire_order) {
            cell.bits.clear();
            write!(cell.bits, "{}", raw[slot]).expect("writing into a string");
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryKind {
    Disabled,
    Pending,
    FirstStart,
    Restored,
    Migrated,
    ColdStart,
    Corrupt,
    UnsupportedVersion,
    LegacyUnverified,
    IdentityMismatch,
    LayoutMismatch,
    ReadFailed,
    ProtectionFailed,
    WriterBusy,
    ConfigurationError,
}
impl RecoveryKind {
    fn cold_condition(self) -> Option<ColdStartCondition> {
        match self {
            Self::FirstStart => Some(ColdStartCondition::Missing),
            Self::Corrupt => Some(ColdStartCondition::Corrupt),
            Self::UnsupportedVersion => Some(ColdStartCondition::UnsupportedVersion),
            Self::LegacyUnverified => Some(ColdStartCondition::LegacyUnverified),
            Self::IdentityMismatch => Some(ColdStartCondition::IdentityMismatch),
            Self::LayoutMismatch => Some(ColdStartCondition::LayoutMismatch),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct RecoveryResult {
    pub kind: RecoveryKind,
    /// Original classification survives a policy-authorized cold start.
    pub source_kind: RecoveryKind,
    pub admitted: bool,
    pub writes_enabled: bool,
    pub reason: String,
    pub source_sha256: Option<String>,
    pub resolution: Option<ResolutionEvidence>,
    pub archive_path: Option<String>,
    pub restored: Vec<String>,
    pub initialized: Vec<String>,
    pub removed: Vec<String>,
}
impl RecoveryResult {
    pub(crate) fn new(kind: RecoveryKind, admitted: bool, reason: impl Into<String>) -> Self {
        Self {
            kind,
            source_kind: kind,
            admitted,
            writes_enabled: false,
            reason: reason.into(),
            source_sha256: None,
            resolution: None,
            archive_path: None,
            restored: vec![],
            initialized: vec![],
            removed: vec![],
        }
    }
}

/// Pure compatibility decision used by recovery and deployment consumers.
/// Rejected decisions return no values: no partial restore can reach a VM.
pub fn compatibility(
    state: &RetainState,
    expected: &RetainState,
    policy: &RetainPolicy,
) -> Result<BTreeMap<String, u64>, (RecoveryKind, String)> {
    let matches = compare_layouts(state, expected, policy)?;
    Ok(matches
        .restored
        .into_iter()
        .zip(matches.values.into_iter().map(|(_, bits)| bits))
        .collect())
}

#[derive(Default)]
struct LayoutMatch {
    restored: Vec<String>,
    initialized: Vec<String>,
    removed: Vec<String>,
    /// Pairs of destination wire index and validated bits, in key order.
    values: Vec<(usize, u64)>,
}

fn compare_layouts(
    state: &RetainState,
    expected: &RetainState,
    policy: &RetainPolicy,
) -> Result<LayoutMatch, (RecoveryKind, String)> {
    if state.schema != SCHEMA {
        return Err((
            RecoveryKind::UnsupportedVersion,
            format!("unsupported RETAIN schema {}", state.schema),
        ));
    }
    if state.identity != expected.identity {
        return Err((
            RecoveryKind::IdentityMismatch,
            "RETAIN project/instance identity mismatch".into(),
        ));
    }
    // Merge in key order. Even a removed value must pass validation
    // before a new writer may claim this file.
    let mut target = expected.vars.iter().enumerate().peekable();
    let mut matches = LayoutMatch::default();
    for (key, saved) in &state.vars {
        let raw = saved
            .raw()
            .map_err(|e| (RecoveryKind::Corrupt, format!("{key}: {e}")))?;
        while let Some((_, (name, _))) = target.next_if(|(_, (name, _))| *name < key) {
            matches.initialized.push(name.clone());
        }
        let Some((index, (_, current))) = target.next_if(|(_, (name, _))| *name == key) else {
            matches.removed.push(key.clone());
            continue;
        };
        if current.layout != saved.layout {
            return Err((
                RecoveryKind::LayoutMismatch,
                format!(
                    "RETAIN {key}: {:?} -> {:?} requires explicit migration",
                    saved.layout, current.layout
                ),
            ));
        }
        matches.restored.push(key.clone());
        matches.values.push((index, raw));
    }
    matches
        .initialized
        .extend(target.map(|(_, (name, _))| name.clone()));
    for (required, key) in policy.required_keys() {
        if matches.restored.binary_search(&key).is_err() {
            return Err((
                RecoveryKind::LayoutMismatch,
                format!("required RETAIN {required} missing"),
            ));
        }
    }
    Ok(matches)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionAction {
    ColdStart,
    Discard,
    Migrate,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum Conversion {
    Exact,
    DintToReal,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct MigrationRule {
    pub from: String,
    pub to: String,
    pub source_layout: SlotLayout,
    pub conversion: Conversion,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ResolveRequest {
    pub expected_source_sha256: String,
    /// Select an already preserved checkpoint for rollback; no filesystem paths.
    #[serde(default)]
    pub migration_source_sha256: Option<String>,
    pub action: ResolutionAction,
    #[serde(default)]
    pub initialize_required: bool,
    /// Required for legacy data, whose file cannot prove either identity or types.
    pub attested_source_identity: Option<RetainIdentity>,
    #[serde(default)]
    pub rules: Vec<MigrationRule>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ResolveResult {
    pub replaced_source_sha256: String,
    pub preserved_current_path: String,
    pub action: ResolutionAction,
    pub source_sha256: String,
    pub archive_path: String,
    pub checkpoint_sha256: String,
    pub receipt: project::AtomicWriteReceipt,
    pub restart_required: bool,
}

pub(crate) fn now_ms() -> u64 {
    crate::monitor::wall_now_us() / 1000
}

/// Offline maintenance entry. Acquires the same exclusive lease as a runtime;
/// never connects devices and never starts a scan.
pub fn resolve_stopped(
    config: &RetainConfig,
    units: &[crate::ProgramUnit],
    request: &ResolveRequest,
) -> Result<ResolveResult, String> {
    Plan::from_units(units, &config.policy)?.resolve(
        config.path.as_deref(),
        &config.policy,
        request,
    )
}

impl Plan {
    pub(crate) fn resolve(
        &self,
        path: Option<&std::path::Path>,
        policy: &RetainPolicy,
        request: &ResolveRequest,
    ) -> Result<ResolveResult, String> {
        storage::resolve(path, policy, self, request)
    }
}

/// Compile-time target descriptor for deployment/rollback compatibility checks.
/// Runs only VM initialization in memory, without I/O or scheduled scans.
pub fn declaration_state(
    units: &[crate::ProgramUnit],
    policy: &RetainPolicy,
) -> Result<RetainState, String> {
    Plan::from_units(units, policy).map(|plan| plan.initial)
}
