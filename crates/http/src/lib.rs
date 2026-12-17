//! Shared transport for the IDE and standalone runtime. The scan
//! engine has no dependency on HTTP or on either host.
#![forbid(unsafe_code)]
pub mod assets;
mod buffer;
pub mod console;
mod guard;
mod gzip;
pub mod json;
mod lifecycle;
mod remainder;
pub mod status;
pub mod telemetry;

pub use guard::*;
pub use gzip::Coding;
pub use lifecycle::{bind, serve_until, shutdown_signal};

/// Only named projections cross the SSH proxy. Older clients and
/// invocations without an explicit view keep the complete debug status.
#[derive(serde::Deserialize)]
pub struct StatusQuery {
    #[serde(default)]
    pub view: StatusView,
}

#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusView {
    #[default]
    Full,
    Panel,
}

impl StatusView {
    pub fn edge_path(self) -> &'static str {
        match self {
            Self::Full => "status",
            Self::Panel => "status?view=panel",
        }
    }
}
