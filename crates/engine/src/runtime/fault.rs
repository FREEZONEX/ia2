//! Translate an interrupted invocation once. The VM's return addresses
//! are still intact. Its partial data image stays private and is retired.
use super::*;
use crate::{diagnostics::lookup_locations, FbdLocation, LdLocation, Origin, SfcLocation};
use ia2_st::{Budget, Trap};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct FaultTrace {
    pub kind: String,
    pub task: String,
    pub instance: String,
    /// One-based invocation of this instance, including the interrupted one.
    #[ts(type = "number")]
    pub invocation: u64,
    /// VM input time for the invocation, on this run's clock.
    #[ts(type = "number")]
    pub timestamp_us: u64,
    /// Evaluated operands at the trap, independent of the last published scan.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub range: Option<FaultRange>,
    /// Fault site, then the callers from innermost to outermost.
    pub frames: Vec<FaultFrame>,
}

/// Decimal strings also cover ULINT and the first unrepresentable counter.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct FaultRange {
    pub value: String,
    pub low: String,
    pub high: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct FaultFrame {
    pub path: String,
    pub pou: String,
    pub language: project::PouLanguage,
    /// Quoted ETag of the source used at admission. Absent for ad hoc
    /// embedders that did not provide a project document.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub version: Option<String>,
    /// One-based ST coordinates. For diagrams these refer to generated ST.
    pub line: u32,
    pub column: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub ld_location: Option<LdLocation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fbd_location: Option<FbdLocation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sfc_location: Option<SfcLocation>,
}

pub(super) enum VmFault {
    Trap(Trap),
    Budget(Budget),
}

impl VmFault {
    #[cold]
    pub(super) fn describe(
        self,
        unit: &ProgramUnit,
        vm: &Vm<'_>,
        origins: &[Origin],
        invocation: u64,
        timestamp_us: u64,
    ) -> (String, FaultTrace) {
        let instance = &unit.instance;
        let (kind, mut message) = match self {
            Self::Trap(trap) => (
                format!("{trap:?}"),
                format!("VM trap in {instance}: {trap:?}"),
            ),
            Self::Budget(limit) => {
                let kind = match limit {
                    Budget::Instructions(_) => "InstructionLimit",
                    Budget::Time(_) => "TimeLimit",
                };
                (
                    kind.into(),
                    format!(
                        "VM execution budget exceeded in {instance}: {}",
                        limit.describe()
                    ),
                )
            }
        };
        let frames: Vec<_> = vm
            .fault_frames()
            .map(|site| {
                let doc = origins.get(site.file as usize);
                let (ld_location, fbd_location, sfc_location) = doc
                    .map(|doc| lookup_locations(&doc.map, site.line as usize))
                    .unwrap_or_default();
                FaultFrame {
                    path: site.path.into(),
                    pou: site.pou.into(),
                    language: doc.map_or(project::PouLanguage::St, |d| d.language),
                    version: doc.map(|d| d.version.clone()),
                    line: site.line,
                    column: site.column,
                    ld_location,
                    fbd_location,
                    sfc_location,
                }
            })
            .collect();
        if let Some(top) = frames.first() {
            use std::fmt::Write;
            let _ = write!(message, " at {}:{}:{}", top.path, top.line, top.column);
        }
        (
            message,
            FaultTrace {
                kind,
                task: unit.task_name.clone(),
                instance: instance.clone(),
                invocation,
                timestamp_us,
                operation: vm.fault_operation(),
                range: vm.fault_range().map(|v| FaultRange {
                    value: v.value.to_string(),
                    low: v.low.to_string(),
                    high: v.high.to_string(),
                }),
                frames,
            },
        )
    }
}
