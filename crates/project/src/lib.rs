//! Disk-backed project store.
//!
//! A project lives in a single directory:
//!
//! ```text
//! my_project/
//! ├── project.toml          # manifest
//! ├── pous/                 # one file per POU (.st / .ld.json / .fbd.json / .sfc.json)
//! │   └── main.st           #   (older projects' applications/ is renamed on open)
//! ├── devices/              # one .toml per device (protocol inside)
//! │   └── tank.toml
//! ├── edges/                # deploy targets
//! ├── hmi/                  # screens (.hmi.json)
//! ├── iomap.toml            # variable ↔ channel bindings
//! ├── tasks.toml            # schedule
//! ├── alarms.toml           # alarm definitions
//! └── northbound.toml       # MQTT publication
//! ```
//!
//! Single-file edits use [`write_atomic`]. Library import journals coordinate multiple replacements.

mod alarm_check;
mod device_check;
mod errors;
mod fbd;
mod fsutil;
mod gear_channels;
pub mod hmi;
mod iomap_check;
mod ld;
mod library_permissions;
mod library_transaction;
mod numeric;
pub mod operation;
mod paths;
pub mod scenario;
mod sfc;
mod store;
mod tag;
mod types;
pub use numeric::NumericValue;
pub use tag::{qualified_tag_key, same_tag, tag_key};

pub use alarm_check::{
    validate_alarm_definitions, validate_alarms, AlarmIssue, DEVICE_ALARM_PREFIX,
    SUPERVISION_ALARM_ID, SUPERVISION_ALARM_PREFIX,
};
pub use device_check::{
    duplicate_channel_names, modbus_channel_issues, modbus_connection_issues,
    pdi_bit_offset_problem, validate_devices, DeviceIssue, MAX_PDI_BIT_OFFSET,
};
pub use errors::StoreError;
pub use fbd::{
    FbdBlock, FbdInputBinding, FbdInputSource, FbdOutputBinding, FbdPosition, FbdProgram,
};
pub use fsutil::{
    create_stream, discard_interrupted_writes, open_regular, read_regular, same_file,
    sync_directory, write_atomic, write_versioned, ContentHash,
};
pub use gear_channels::{validate_gear_channel_names, GearParam, GearReadback, GEAR_TARGET_BYTES};
pub use hmi::{
    apply_hmi_ops, hmi_nav_targets, hmi_variables, hmi_write_variables, validate_hmi, HmiAction,
    HmiBinding, HmiBindingSpec, HmiDoc, HmiGrid, HmiIssue, HmiLayout, HmiMapEntry, HmiNode,
    HmiNodeKind, HmiOp, HmiSeries, HmiShapeKind, HmiTextStyle, HMI_SYMBOLS,
};
pub use iomap_check::{validate_iomap, IomapIssue, IomapIssueSeverity};
pub use ld::{
    LdCoil, LdCoilKind, LdComparator, LdFbInput, LdNode, LdOperand, LdPouType, LdProgram, LdRung,
    LdVarSection, LdVariable,
};
pub use library_transaction::is_library_transaction_artifact;
pub use paths::{
    default_projects_dir, default_state_path, display_path, home_dir, load_last_opened,
    migrate_legacy_dirs, save_last_opened, WorkspacePaths,
};
pub use sfc::{SfcAction, SfcProgram, SfcQualifier, SfcStep, SfcTransition};
pub use store::{
    is_library_slug, Document, DocumentFile, DocumentVersion, HmiListEntry, InputError, InputScope,
    MigrationReport, ProjectStore, RuntimeInputs, RuntimeLayout, ScreenList, SourceReader,
    LIBRARY_SLUG_PREFIX,
};
pub use types::{
    is_ethercat_sim_nic, AlarmCondition, AlarmConfig, AlarmDef, AlarmSeverity, CanopenAccess,
    CanopenChannel, CanopenConfig, CanopenDataType, CanopenTransport, Device, Direction, Edge,
    EthercatBringup, EthercatChannel, EthercatConfig, EthercatDataType, EthercatDcSync,
    EthercatGear, EthercatPdoDirection, EthercatSdoInit, EthercatSlave, GearMaster, IoMap, Mapping,
    ModbusAccess, ModbusChannel, ModbusChannelKind, ModbusConfig, ModbusDataBits, ModbusDataType,
    ModbusDiagnostic, ModbusFailsafe, ModbusParity, ModbusRs485, ModbusRtuParams, ModbusScaling,
    ModbusStopBits, ModbusTcpParams, ModbusTransport, ModbusWordOrder, MqttNorthbound,
    NorthboundConfig, OpcuaAccess, OpcuaAuth, OpcuaChannel, OpcuaConfig, OpcuaDataType, Pou,
    PouDecl, PouFile, PouFileSource, PouLanguage, PouType, ProgramInstance, ProjectListing,
    ProjectManifest, ProjectTree, ProjectTreeSkeleton, Protocol, ProtocolConfig, Task, Tasks,
    WriteGovernance, WriteMode, WriteRule, ETHERCAT_SIM_NIC,
};
pub use types::{SupervisionAction, SupervisionConfig};

pub mod retain;
pub use retain::{ColdStartCondition, LossAction, RetainPolicy};

pub use fsutil::{write_atomic_checked, write_atomic_receipt, AtomicGuard, AtomicWriteReceipt};
