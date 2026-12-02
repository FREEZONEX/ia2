//! Project-owned configuration for the optional PLC operation handshake.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationDefinition {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
    pub lease_ms: u32,
    pub ack_ms: u32,
    pub run_ms: u32,
    pub plc: OperationPlc,
    pub fields: Vec<OperationField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<OperationLimit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationField {
    pub id: String,
    pub label: String,
    pub unit: String,
    pub counts_per_unit: u32,
    pub min_encoded: i32,
    pub max_encoded: i32,
    pub staging: String,
    pub accepted: String,
}

/// A project-defined inclusive linear constraint over encoded DINT parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationLimit {
    pub message: String,
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub terms: std::collections::BTreeMap<String, i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationPlc {
    pub commit_request: String,
    pub accepted_version: String,
    pub commit_seen: String,
    pub start_request: String,
    pub run_version: String,
    pub start_seen: String,
    pub run_state: String,
    pub stop_request: String,
    pub stop_seen: String,
    pub stop_feedback: String,
    pub commit_ready: String,
    pub start_ready: String,
}

pub fn operation_id_valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

impl OperationDefinition {
    pub fn validate(&self) -> Result<(), String> {
        if !operation_id_valid(&self.id) || self.label.trim().is_empty() {
            return Err("operation requires an id and label".into());
        }
        if !(100..=120_000).contains(&self.ack_ms)
            || !(self.ack_ms..=120_000).contains(&self.lease_ms)
            || !(self.ack_ms..=86_400_000).contains(&self.run_ms)
        {
            return Err("operation requires 100 <= ack_ms <= lease_ms <= 120000 and ack_ms <= run_ms <= 86400000".into());
        }
        if !(2..=32).contains(&self.fields.len()) || self.limits.len() > 32 {
            return Err("an operation requires 2–32 fields and at most 32 limits".into());
        }
        let mut ids = BTreeSet::new();
        for field in &self.fields {
            if !operation_id_valid(&field.id)
                || !ids.insert(&field.id)
                || field.label.trim().is_empty()
                || field.unit.trim().is_empty()
                || field.counts_per_unit == 0
                || field.counts_per_unit > 1_000_000
                || field.min_encoded > field.max_encoded
            {
                return Err(format!(
                    "invalid or duplicate operation field '{}'",
                    field.id
                ));
            }
        }
        for limit in &self.limits {
            if limit.message.trim().is_empty()
                || limit.terms.is_empty()
                || limit.min.is_none() && limit.max.is_none()
                || matches!((limit.min, limit.max), (Some(min), Some(max)) if min > max)
                || limit
                    .terms
                    .iter()
                    .any(|(id, factor)| !ids.contains(id) || *factor == 0)
            {
                return Err(format!("invalid operation limit '{}'", limit.message));
            }
        }
        Ok(())
    }
}
