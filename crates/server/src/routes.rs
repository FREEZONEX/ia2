//! The HTTP surface used by the IDE, CLI and unattended clients.
//! Extract the window selector once, then let each resource use its own
//! session, I/O and response policy. The route table lives in main.rs.

use crate::error::ApiError;
use axum::{extract::FromRequestParts, http::request::Parts};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub(crate) mod access;
use access::language_job;
pub(crate) use access::{owned_store, resolve_project_name};

mod library_catalog;
pub use library_catalog::{
    import_library, list_device_catalog, list_libraries, match_device_catalog, remove_library,
};

mod lsp;
pub use lsp::lsp;

mod system;
pub use system::{
    agent_heartbeat, api_health, demo_slave, end_agent_session, events, health, poke_demo_slave,
    start_agent_session,
};

mod projects;
pub use projects::{
    close_project, create_project, fs_browse, list_open_projects, list_projects,
    load_open_projects, open_project, project_tree,
};

mod pous;
pub use pous::{
    create_pou, create_pou_folder, delete_pou, delete_pou_folder, get_pou, pou_variables, save_pou,
};

mod devices;
pub use devices::{
    create_device, create_device_folder, delete_device, delete_device_folder, describe_device,
    esi_assemble_device, get_device, modbus_probe_device, opcua_browse_device, update_device,
};

mod edge;
pub use edge::{
    attach_edge_route, attachment_status, create_edge, create_edge_folder, delete_edge,
    delete_edge_folder, deploy_edge_route, detach_edge_route, discover_edge_route, get_edge,
    logs_edge_route, probe_edge_route, status_edge_route, system_edge_route, update_edge,
};

mod configuration;
pub use configuration::{
    get_alarms, get_iomap, get_northbound, get_tasks, migrate_tasks, put_alarms, put_iomap,
    put_northbound, put_tasks,
};

mod language;
mod source;
pub use language::{check, project_pous, project_variables, symbols, validate_project};

mod programs;
mod simulation;
pub use programs::{run, stop};
pub use simulation::simulate;

/// HTTP header name used by every multi-project-aware client. The web
/// app sets it from the `?project=` URL search param; CLI sets it
/// when `--project` is passed; both fall back to "header absent" =
/// "use the server's active project" for single-window workflows.
pub const PROJECT_HEADER: &str = "x-ia2-project";

/// Axum extractor that pulls the `X-IA2-Project` header off a
/// request. `None` means "header absent / empty"; the route handler
/// then falls back to the active project. Encoded headers carry an
/// explicit marker so legacy literal percent sequences remain literal.
/// Invalid selectors fail rather than silently targeting the active project.
#[derive(Debug, Clone, Default)]
pub struct ProjectName(pub Option<String>);

impl ProjectName {
    pub fn as_deref(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

impl<S> FromRequestParts<S> for ProjectName
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parse_project_header(&parts.headers)
    }
}

pub(crate) fn parse_project_header(
    headers: &axum::http::HeaderMap,
) -> Result<ProjectName, ApiError> {
    let invalid = || ApiError::BadRequest("invalid X-IA2-Project selector or encoding".into());
    let value = headers
        .get(PROJECT_HEADER)
        .map(|v| v.to_str().map(str::trim).map_err(|_| invalid()))
        .transpose()?;
    match headers.get("x-ia2-project-encoding") {
        None => Ok(ProjectName(
            value.filter(|v| !v.is_empty()).map(str::to_owned),
        )),
        Some(encoding) => {
            if encoding.to_str().map_err(|_| invalid())? != "percent" {
                return Err(invalid());
            }
            let value = value.filter(|v| !v.is_empty()).ok_or_else(invalid)?;
            let bytes = value.as_bytes();
            for (i, byte) in bytes.iter().enumerate() {
                if *byte == b'%'
                    && !bytes
                        .get(i + 1..i + 3)
                        .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
                {
                    return Err(invalid());
                }
            }
            let decoded = percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .map_err(|_| invalid())?;
            Ok(ProjectName(Some(decoded.into_owned())))
        }
    }
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct RunResponse {
    pub ok: bool,
}

#[derive(Debug, Deserialize, TS)]
#[ts(export)]
pub struct CreateFolderRequest {
    /// Forward-slash relative path under `pous/`, `devices/` or `edges/`,
    /// e.g. `"pid_loops"` or `"actuators/valves"`. Each segment must be
    /// non-empty, not start with '.', and contain no backslashes/colons.
    pub path: String,
}

#[cfg(test)]
mod project_header_tests;

#[cfg(test)]
mod library_catalog_tests;
