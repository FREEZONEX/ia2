//! Device descriptions, configuration and protocol discovery.

use super::{access, CreateFolderRequest, ProjectName, RunResponse};
use crate::conditional::{self, Versioned};
use crate::error::ApiError;
use crate::events::{topic, MutationDetail};
use crate::state::AppState;
use axum::extract::{Path as AxumPath, State};
use axum::http::HeaderMap;
use axum::Json;
use project::{Device, Document, EthercatBringup, ProjectStore, Protocol, ProtocolConfig};
use serde::{Deserialize, Serialize};
use std::path::Path;
use ts_rs::TS;

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct CreateDeviceRequest {
    pub name: String,
    pub protocol: Protocol,
}

/// One bound variable in the device manifest: the iomap row plus the
/// optional engineering metadata declared on it.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct DescribedBinding {
    pub application: String,
    pub variable: String,
    pub direction: project::Direction,
    pub channel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub description: Option<String>,
}

/// The deterministic per-device manifest — IA2's scheme-agnostic answer
/// to "auto-generated agent reference file" (ADR-0002 Decision 2).
/// Derived from project truth only; no timestamps, so identical project
/// state produces byte-identical output.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct DeviceDescription {
    pub device: String,
    pub protocol: String,
    /// Device config as JSON with every credential-pattern key (see
    /// `SECRET_KEY_PATTERNS`) redacted.
    #[ts(type = "Record<string, unknown>")]
    pub config: serde_json::Value,
    /// Iomap bindings onto this device, sorted by variable.
    pub bindings: Vec<DescribedBinding>,
    /// Alarm definitions reading this device's bound variables (bare or
    /// instance-qualified, matching the snapshot names the alarm engine
    /// sees), by id.
    pub alarms: Vec<project::AlarmDef>,
    /// The project's write mode plus the governance rules that name any
    /// of this device's bound variables (bare or instance-qualified).
    pub write_mode: project::WriteMode,
    pub write_rules: Vec<project::WriteRule>,
}

/// Credential key patterns for `redact_secrets`: an object key that
/// case-insensitively CONTAINS one of these has its value replaced.
/// New protocol configs MUST keep their credential keys inside this
/// pattern set (`password`, `mqtt_token`, `client_secret`, …) — a
/// credential field whose name matches none of these leaks through
/// `/describe` into agent context.
const SECRET_KEY_PATTERNS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "credential",
    "api_key",
    "apikey",
    "private_key",
];

/// Redact secrets recursively: any object key matching
/// `SECRET_KEY_PATTERNS` has its value replaced with a visible
/// placeholder — never silent omission. The manifest is meant to be
/// pasted into agent context — credentials never leave the box.
fn redact_secrets(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                let key = k.to_ascii_lowercase();
                if SECRET_KEY_PATTERNS.iter().any(|p| key.contains(p)) {
                    *val = serde_json::Value::String("***".into());
                } else {
                    redact_secrets(val);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(redact_secrets),
        _ => {}
    }
}

/// Describe the policy currently on disk. Each run loads its own copy.
/// The registry's store caches the manifest at project-open, so using
/// `store.governance()` here would make a `[governance]` edit invisible
/// until the project is re-opened — failing OPEN when an agent tightens
/// open → allowlist between runs (ADR-0002).
fn fresh_governance(store: &ProjectStore) -> Result<project::WriteGovernance, ApiError> {
    store.read_governance().map_err(|e| match e {
        // An invalid [governance] table is the caller's project.toml to
        // fix — 400, not a 500 the CLI would report as infrastructure.
        e @ project::StoreError::TomlDe(..) => ApiError::BadRequest(e.to_string()),
        e => e.into(),
    })
}

fn build_device_description(
    store: &project::ProjectStore,
    name: &str,
) -> Result<DeviceDescription, ApiError> {
    let device = store.read_device(name)?;
    let mut config = serde_json::to_value(&device.config)
        .map_err(|e| ApiError::Internal(format!("device config serializes: {e}")))?;
    redact_secrets(&mut config);

    let iomap = store.read_iomap()?;
    let mut bindings: Vec<DescribedBinding> = iomap
        .mappings
        .iter()
        .filter(|m| m.device == name)
        .map(|m| DescribedBinding {
            application: m.application.clone(),
            variable: m.variable.clone(),
            direction: m.direction,
            channel: m.channel.clone(),
            unit: m.unit.clone(),
            min: m.min,
            max: m.max,
            description: m.description.clone(),
        })
        .collect();
    bindings.sort_by(|a, b| {
        a.variable
            .cmp(&b.variable)
            .then(a.application.cmp(&b.application))
            .then(a.channel.cmp(&b.channel))
    });

    // Alarm defs read SNAPSHOT names, which are instance-qualified
    // (`main.level`) when a variable name is shared across program
    // units — accept both forms, like the write_rules filter below.
    // Matching stays exact-case to mirror the alarm engine's exact
    // snapshot-name matching.
    let bound: std::collections::HashSet<&str> =
        bindings.iter().map(|b| b.variable.as_str()).collect();
    let bound_qualified: std::collections::HashSet<String> = bindings
        .iter()
        .map(|b| format!("{}.{}", b.application, b.variable))
        .collect();
    let mut alarms: Vec<project::AlarmDef> = store
        .read_alarms()?
        .alarms
        .into_iter()
        .filter(|a| bound.contains(a.variable.as_str()) || bound_qualified.contains(&a.variable))
        .collect();
    alarms.sort_by(|a, b| a.id.cmp(&b.id));

    // Invalid configuration must not look like an empty or stale policy.
    // Describe and the next run use the same on-disk governance.
    let governance = fresh_governance(store)?;
    let mut governed = std::collections::HashSet::new();
    for binding in &bindings {
        governed.insert(project::tag_key(&binding.variable).into_owned());
        if !binding.application.is_empty() {
            governed.insert(project::qualified_tag_key(
                &binding.application,
                &binding.variable,
            ));
        }
    }
    let mut write_rules: Vec<project::WriteRule> = governance
        .rules
        .iter()
        .filter(|r| governed.contains(project::tag_key(&r.variable).as_ref()))
        .cloned()
        .collect();
    write_rules.sort_by(|a, b| a.variable.cmp(&b.variable));

    Ok(DeviceDescription {
        device: device.name.clone(),
        protocol: format!("{:?}", device.config.protocol()).to_lowercase(),
        config,
        bindings,
        alarms,
        write_mode: governance.write_mode,
        write_rules,
    })
}

pub async fn describe_device(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<DeviceDescription>, ApiError> {
    access::inspect(state, project, move |store| {
        build_device_description(store, &name)
    })
    .await
    .map(Json)
}

pub async fn get_device(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
) -> Result<axum::response::Response, ApiError> {
    conditional::get(&state, &project, move |store| {
        let file = conditional::file(store, "devices", &name)?;
        conditional::read(&file, |doc| Ok(doc.device(&name)?))
    })
    .await
}

pub async fn create_device(
    State(state): State<AppState>,
    project: ProjectName,
    Json(req): Json<CreateDeviceRequest>,
) -> Result<Versioned<Device>, ApiError> {
    access::edit(state, project, move |state, store| {
        let (value, version) = store.create_device(&req.name, req.protocol)?;
        let device = conditional::reply(&version, value);
        state.emit_mutation(
            store.name(),
            topic::DEVICES,
            MutationDetail::DeviceUpserted {
                name: device.1.name.clone(),
            },
        );
        Ok(device)
    })
    .await
}

pub async fn update_device(
    State(state): State<AppState>,
    project: ProjectName,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
    Json(device): Json<Device>,
) -> Result<Versioned<RunResponse>, ApiError> {
    if device.name != name {
        return Err(ApiError::BadRequest(format!(
            "path name '{name}' does not match body name '{}'",
            device.name
        )));
    }
    access::edit(state, project, move |state, store| {
        let version = conditional::save(store, Document::Device(&device), &headers)?;
        let response = conditional::written(&version, RunResponse { ok: true });
        state.emit_mutation(
            store.name(),
            topic::DEVICES,
            MutationDetail::DeviceUpserted { name: name.clone() },
        );
        state.emit_mutation(
            store.name(),
            topic::device(&name),
            MutationDetail::DeviceUpserted { name },
        );
        Ok(response)
    })
    .await
}

/// Body for `POST /api/devices/{name}/esi-assemble`: the module idents the
/// coupler reports (object `0xF050`), in slot order. Hex or decimal on the
/// CLI side; plain `u32` here.
#[derive(Debug, Deserialize)]
pub struct EsiAssembleRequest {
    pub detected: Vec<u32>,
}

/// Assemble a modular EtherCAT coupler's channels from its ESI file +
/// detected modules, and write them onto the device.
///
/// The device must be EtherCAT with `bringup = esi_modular`; its `esi_path`
/// is read from the project directory, the process image is assembled (see
/// the `esi` crate), and the resulting channels REPLACE the device's
/// channel list — the ESI is authoritative for a modular coupler, so the
/// channels are derived, not hand-entered. Returns the updated device.
pub async fn esi_assemble_device(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    Json(req): Json<EsiAssembleRequest>,
) -> Result<Json<Device>, ApiError> {
    access::edit(state, project, move |state, store| {
        let source = project::DocumentFile::read(&store.document_path("devices", &name)?)?;
        let version = source.version();
        let mut device = source.device(&name)?;

        let cfg = match &device.config {
            ProtocolConfig::Ethercat(c) => c,
            _ => {
                return Err(ApiError::BadRequest(format!(
                    "device '{name}' is not an EtherCAT device"
                )))
            }
        };
        let esi_path = match &cfg.bringup {
            EthercatBringup::EsiModular { esi_path } => esi_path.clone(),
            EthercatBringup::Auto => {
                return Err(ApiError::BadRequest(format!(
                    "device '{name}' bring-up is `auto`; set it to `esi_modular` first"
                )))
            }
        };
        if esi_path.trim().is_empty() {
            return Err(ApiError::BadRequest(format!(
                "device '{name}' has no ESI file path set"
            )));
        }

        // Resolve the project-relative ESI path under the project root,
        // rejecting absolute paths, dot-dot segments, symlinks, and escapes.
        let rel = Path::new(&esi_path);
        if rel.is_absolute()
            || esi_path.contains('\\')
            || rel.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            return Err(ApiError::BadRequest(format!(
                "ESI path '{esi_path}' escapes the project directory"
            )));
        }
        let full = store.root().join(rel);
        let canon_root = std::fs::canonicalize(store.root())
            .map_err(|e| ApiError::Internal(format!("cannot canonicalize project root: {e}")))?;
        let canon_full = std::fs::canonicalize(&full)
            .map_err(|e| ApiError::BadRequest(format!("cannot read ESI file '{esi_path}': {e}")))?;
        if !canon_full.starts_with(&canon_root) {
            return Err(ApiError::BadRequest(format!(
                "ESI path '{esi_path}' escapes the project directory"
            )));
        }
        const MAX_ESI_FILE_BYTES: u64 = 16 * 1024 * 1024;
        let meta = std::fs::metadata(&canon_full)
            .map_err(|e| ApiError::BadRequest(format!("cannot stat ESI file '{esi_path}': {e}")))?;
        if !meta.is_file() {
            return Err(ApiError::BadRequest(format!(
                "ESI path '{esi_path}' is not a regular file"
            )));
        }
        if meta.len() > MAX_ESI_FILE_BYTES {
            return Err(ApiError::PayloadTooLarge(format!(
                "ESI file '{esi_path}' exceeds {MAX_ESI_FILE_BYTES} bytes"
            )));
        }
        let xml = project::SourceReader::default()
            .read(&canon_full)
            .map_err(|e| ApiError::BadRequest(format!("cannot read ESI file '{esi_path}': {e}")))?;

        let channels = iomap_ethercat::assemble_channels(&xml, &req.detected)
            .map_err(|e| ApiError::BadRequest(format!("ESI assembly failed: {e}")))?;

        if let ProtocolConfig::Ethercat(c) = &mut device.config {
            c.channels = channels;
        }
        store.save_document(Document::Device(&device), Some(&version))?;
        let updated = device;

        state.emit_mutation(
            store.name(),
            topic::DEVICES,
            MutationDetail::DeviceUpserted { name: name.clone() },
        );
        state.emit_mutation(
            store.name(),
            topic::device(&name),
            MutationDetail::DeviceUpserted { name },
        );
        Ok(Json(updated))
    })
    .await
}

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct OpcuaBrowseRequest {
    /// NodeId to browse under; omitted/empty = ObjectsFolder.
    #[serde(default)]
    pub node_id: Option<String>,
}

/// One row of an address-space browse — `OpcuaDeviceEditor`'s picker and
/// `cs device opcua-browse` both consume this.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct OpcuaBrowseNode {
    pub node_id: String,
    pub display_name: String,
    /// `Object` / `Variable` / `Method` / …
    pub node_class: String,
    /// UA scalar type name for Variables (`Int32`, `Double`, …) when
    /// the server reports a standard one.
    pub data_type: Option<String>,
    /// The channel `data_type` that fits — one-click adoption into an
    /// `OpcuaChannel`.
    pub suggested_type: Option<project::OpcuaDataType>,
}

/// Live-browse the device's OPC UA server so users pick NodeIds from
/// the actual address space instead of retyping them from UaExpert.
/// Connects with the device's own endpoint/auth config, browses one
/// level, disconnects.
pub async fn opcua_browse_device(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    Json(req): Json<OpcuaBrowseRequest>,
) -> Result<Json<Vec<OpcuaBrowseNode>>, ApiError> {
    let config = access::inspect(state, project, move |store| {
        let device = store.read_device(&name)?;
        match device.config {
            ProtocolConfig::Opcua(c) => Ok(c),
            _ => Err(ApiError::BadRequest(format!(
                "device '{name}' is not an OPC UA device"
            ))),
        }
    })
    .await?;
    let from = req.node_id.as_deref().filter(|s| !s.trim().is_empty());
    let nodes = iomap_opcua::browse_endpoint(&config, from)
        .await
        .map_err(|e| ApiError::BadRequest(format!("browse failed: {e}")))?;
    Ok(Json(
        nodes
            .into_iter()
            .map(|n| OpcuaBrowseNode {
                node_id: n.node_id,
                display_name: n.display_name,
                node_class: n.node_class,
                data_type: n.data_type,
                suggested_type: n.suggested_channel_type,
            })
            .collect(),
    ))
}

// An omitted field has a default. Null must not turn a mistyped
// ad-hoc range into a scan of every channel on the saved station.
fn probe_field<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

#[derive(Debug, Default, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ModbusProbeApiRequest {
    /// Optional ad-hoc register/coil probe. When omitted, probes all channels
    /// declared on the device (or a benign 1-register read at 0 if empty).
    #[serde(default, deserialize_with = "probe_field")]
    #[ts(optional)]
    pub kind: Option<project::ModbusChannelKind>,
    #[serde(default, deserialize_with = "probe_field")]
    #[ts(optional)]
    pub address: Option<u16>,
    #[serde(default, deserialize_with = "probe_field")]
    #[ts(optional)]
    pub count: Option<u16>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ModbusProbeApiDecodings {
    pub u16: u16,
    pub i16: i16,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub u32_hi_lo: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub u32_lo_hi: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub f32_hi_lo: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub f32_lo_hi: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub f32_byte_swap_hi_lo: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub f32_byte_swap_lo_hi: Option<f32>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ModbusProbeApiChannel {
    pub name: String,
    pub kind: project::ModbusChannelKind,
    pub address: u16,
    pub raw_hex: String,
    pub decoded: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub decodings: Option<ModbusProbeApiDecodings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ModbusProbeApiResponse {
    pub ok: bool,
    pub rtt_ms: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
    pub channels: Vec<ModbusProbeApiChannel>,
}

/// Live-probe a Modbus TCP or RTU device: connects with the device's own
/// transport/slave_id/timeout config, measures RTT, and reads either an
/// ad-hoc register range or all configured channels (returning raw hex plus
/// decoded values across all 4 word/byte orders).
pub async fn modbus_probe_device(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<ModbusProbeApiResponse>, ApiError> {
    let req = if body.is_empty() {
        ModbusProbeApiRequest::default()
    } else {
        Json::<ModbusProbeApiRequest>::from_bytes(&body)
            .map_err(|e| ApiError::Unprocessable(e.body_text()))?
            .0
    };
    let req = iomap_modbus::ModbusProbeRequest {
        kind: req.kind,
        address: req.address,
        count: req.count,
    };
    req.checked_range().map_err(ApiError::BadRequest)?;
    let config = access::inspect(state.clone(), project, move |store| {
        let file = conditional::file(store, "devices", &name)?;
        // A concurrent IDE save must not redirect a test to a different
        // endpoint. Pin the configuration before opening the connection.
        let (doc, _) = conditional::checked_read(&file, &headers)?;
        let device = doc.device(&name)?;
        match device.config {
            ProtocolConfig::Modbus(c) => Ok(c),
            _ => Err(ApiError::BadRequest(format!(
                "device '{name}' is not a Modbus device"
            ))),
        }
    })
    .await?;
    // Serial ports have a single master. Keep a run from claiming the
    // port between checking the slot and dropping the probe connection.
    // Stop does not need this gate. TCP probes never contend for it.
    let _serial = if matches!(config.transport, project::ModbusTransport::Rtu(_)) {
        let gate = state.run_gate.try_lock().map_err(|_| {
            ApiError::Conflict("RTU probe busy during another probe or run handover".into())
        })?;
        if state.program.lock().is_some() || !state.draining.lock().is_empty() {
            return Err(ApiError::Conflict(
                "Stop the local program and wait for device shutdown before probing RTU".into(),
            ));
        }
        Some(gate)
    } else {
        None
    };
    let res = iomap_modbus::probe_modbus(&config, &req).await;
    Ok(Json(ModbusProbeApiResponse {
        ok: res.ok,
        rtt_ms: res.rtt_ms,
        error: res.error,
        channels: res
            .channels
            .into_iter()
            .map(|c| ModbusProbeApiChannel {
                name: c.name,
                kind: c.kind,
                address: c.address,
                raw_hex: c.raw_hex,
                decoded: c.decoded,
                decodings: c.decodings.map(|d| ModbusProbeApiDecodings {
                    u16: d.u16,
                    i16: d.i16,
                    u32_hi_lo: d.u32_hi_lo,
                    u32_lo_hi: d.u32_lo_hi,
                    f32_hi_lo: d.f32_hi_lo,
                    f32_lo_hi: d.f32_lo_hi,
                    f32_byte_swap_hi_lo: d.f32_byte_swap_hi_lo,
                    f32_byte_swap_lo_hi: d.f32_byte_swap_lo_hi,
                }),
                error: c.error,
            })
            .collect(),
    }))
}

pub async fn delete_device(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(name): AxumPath<String>,
    _body: axum::body::Bytes,
) -> Result<Json<RunResponse>, ApiError> {
    access::edit(state, project, move |state, store| {
        store.delete_device(&name)?;
        state.emit_mutation(
            store.name(),
            topic::DEVICES,
            MutationDetail::DeviceDeleted { name },
        );
        Ok(Json(RunResponse { ok: true }))
    })
    .await
}

pub async fn create_device_folder(
    State(state): State<AppState>,
    project: ProjectName,
    Json(req): Json<CreateFolderRequest>,
) -> Result<Json<RunResponse>, ApiError> {
    access::edit(state, project, move |state, store| {
        store.create_device_folder(&req.path)?;
        state.emit_mutation(
            store.name(),
            topic::DEVICES,
            MutationDetail::DeviceFolderCreated { path: req.path },
        );
        Ok(Json(RunResponse { ok: true }))
    })
    .await
}

pub async fn delete_device_folder(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
    _body: axum::body::Bytes,
) -> Result<Json<RunResponse>, ApiError> {
    access::edit(state, project, move |state, store| {
        store.delete_device_folder(&path)?;
        state.emit_mutation(
            store.name(),
            topic::DEVICES,
            MutationDetail::DeviceFolderDeleted { path },
        );
        Ok(Json(RunResponse { ok: true }))
    })
    .await
}

#[cfg(test)]
mod device_describe_tests;

#[cfg(test)]
mod governance_freshness_tests;
