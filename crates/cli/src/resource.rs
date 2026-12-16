//! The resource-path grammar behind `cs ls / get / set / rm`.
//!
//! One meta-primitive instead of a subcommand per noun: a project
//! resource is addressed by the same slash-path it has on disk and in
//! the HTTP API, and the four verbs map onto plain REST:
//!
//!   cs ls  pous                → enumerate a collection
//!   cs get devices/plc1        → GET  /api/devices/plc1
//!   cs set devices/plc1 --from → PUT  /api/devices/plc1  (create on 404)
//!   cs rm  hmi/overview        → DELETE /api/hmi/overview
//!
//! Adding a new resource family to the server extends this table by
//! one match arm (or zero, for `cs api`) — never a new subcommand.
//!
//! Grammar notes:
//!   * the first segment names the resource kind;
//!   * a trailing `/` names a FOLDER (pous/devices/edges support them);
//!   * a reserved last segment names a sub-read (`edges/pi/logs`);
//!   * POU paths may carry their on-disk extension (`motor.ld.json`) —
//!     the API's slug is extension-less, and on create the extension is
//!     what picks the language.

use anyhow::{bail, Result};

use crate::http::url_encode;

/// Resource kinds the quartet understands. Everything else is a typo —
/// or a job for `cs api`.
pub(crate) const KINDS: &[(&str, &str)] = &[
    ("projects", "open projects on the server (ls)"),
    ("project", "project tree · project/variables · project/pous"),
    (
        "pous",
        "POU source files (get prints source; set writes it)",
    ),
    (
        "devices",
        "field devices (JSON config docs; + devices/<n>/describe)",
    ),
    (
        "edges",
        "deploy targets (+ edges/<n>/probe|status|timing|history[/previous]|logs|scan|system|audit|engineering-state)",
    ),
    ("hmi", "operator screens (JSON docs; see also `cs hmi op`)"),
    ("iomap", "variable ↔ device.channel bindings (one doc)"),
    ("tasks", "task → program schedule (one doc)"),
    ("northbound", "MQTT northbound config (one doc)"),
    ("alarms", "alarm definitions (one doc; alarms.toml)"),
    ("library", "FB library registry (ls; rm library/<name>)"),
    ("device-catalog", "known-device templates (ls)"),
    (
        "runtime",
        "runtime/{operations,status,timing,snapshot,forces,history[/previous],alarms,alarms-journal,retain,engineering-state}",
    ),
    ("hmi-symbols", "HMI symbol palette contract (get)"),
];

/// Sub-reads: `<kind>/<name>/<reserved>` → GET on the corresponding
/// API sub-route. Names can't collide because these segments are
/// reserved within their kind (an edge literally named `logs` would
/// need `cs api`).
const EDGE_SUBREADS: &[&str] = &[
    "probe",
    "status",
    "timing",
    "history",
    "logs",
    "scan",
    "system",
    "audit",
    "engineering-state",
];

/// Sub-reads for devices — reserved segments like `EDGE_SUBREADS`.
/// `describe` is the deterministic per-device agent reference file
/// (ADR-0002); a device literally named `describe` would need `cs api`.
const DEVICE_SUBREADS: &[&str] = &["describe"];

/// What a quartet verb resolved to. The caller (cmd/quartet.rs) turns
/// this into HTTP + rendering.
pub(crate) enum Plan {
    /// Plain JSON GET → print (with an optional human renderer key).
    Get { path: String, render: Render },
    /// GET a POU: print `.source` raw by default.
    GetPou { slug: String },
    /// Enumerate a collection.
    Ls { kind: &'static str, prefix: String },
    /// DELETE a resource or folder.
    Rm { path: String, label: String },
}

/// How `cs set` reaches its target.
pub(crate) enum SetPlan {
    /// PUT text source to /api/pous/{slug}; on 404 create first
    /// (language from the extension) then PUT.
    Pou {
        slug: String,
        /// `st` / `ld` / `fbd` / `sfc` — known only when the caller
        /// wrote an extension; needed for create-on-miss.
        language: Option<String>,
    },
    /// PUT JSON to /api/{kind}/{name}; on 404 POST /api/{kind} with a
    /// create body derived from the config (+ convenience flags).
    Doc { kind: &'static str, name: String },
    /// Single-document config: PUT /api/{kind} (iomap / tasks /
    /// northbound). Create never applies.
    Config { kind: &'static str },
    /// POST /api/{kind}/folders {path}
    Folder { kind: &'static str, path: String },
}

/// Which pretty-printer `cs get` should use in human mode. JSON mode
/// always passes the payload through untouched.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Render {
    Json,
    EdgeLogs,
    EdgeScan,
    EdgeSystem,
}

fn split(path: &str) -> (String, Vec<String>) {
    let trimmed = path.trim_matches('/');
    let mut parts = trimmed.split('/').map(str::to_string);
    let kind = parts.next().unwrap_or_default();
    (kind, parts.collect())
}

fn kind_static(kind: &str) -> Option<&'static str> {
    KINDS.iter().map(|(k, _)| *k).find(|k| *k == kind)
}

pub(crate) fn known_kinds_hint() -> String {
    let names: Vec<&str> = KINDS.iter().map(|(k, _)| *k).collect();
    format!("known resource kinds: {}", names.join(", "))
}

/// Strip a known POU extension, returning (slug, language).
fn pou_slug(path: &str) -> (String, Option<String>) {
    for (ext, lang) in [
        (".ld.json", "ld"),
        (".fbd.json", "fbd"),
        (".sfc.json", "sfc"),
        (".st", "st"),
    ] {
        if let Some(stripped) = path.strip_suffix(ext) {
            return (stripped.to_string(), Some(lang.to_string()));
        }
    }
    (path.to_string(), None)
}

/// Resolve `cs ls [path]`.
pub(crate) fn resolve_ls(path: Option<&str>) -> Result<Option<Plan>> {
    let Some(path) = path else {
        return Ok(None); // root overview, handled by the caller
    };
    let (kind, rest) = split(path);
    let Some(kind) = kind_static(&kind) else {
        bail!(
            "`cs ls {path}`: unknown resource kind — {}",
            known_kinds_hint()
        );
    };
    if kind == "runtime" && rest == ["operations"] {
        return Ok(Some(Plan::Get {
            path: "/api/runtime/operations".into(),
            render: Render::Json,
        }));
    }
    match kind {
        "projects" | "pous" | "devices" | "edges" | "hmi" | "library" | "device-catalog" => {
            Ok(Some(Plan::Ls {
                kind,
                prefix: rest.join("/"),
            }))
        }
        "iomap" | "tasks" | "northbound" | "alarms" | "project" | "runtime" | "hmi-symbols" => {
            bail!("`{kind}` is a single document — use `cs get {kind}`")
        }
        _ => unreachable!(),
    }
}

/// Recognize numeric address spelling without validating its range. The server
/// owns range errors; the CLI only distinguishes SDO from ordinary edge names.
fn sdo_address_suffix(parts: &[String]) -> bool {
    fn decimal(part: &str) -> bool {
        let digits = part
            .strip_prefix('+')
            .or_else(|| part.strip_prefix('-'))
            .unwrap_or(part);
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
    }
    let [slave, index, subindex] = parts else {
        return false;
    };
    decimal(slave)
        && decimal(subindex)
        && index.strip_prefix("0x").map_or_else(
            || decimal(index),
            |hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        )
}

/// Resolve `cs get <path>`.
pub(crate) fn resolve_get(path: &str) -> Result<Plan> {
    let (kind, rest) = split(path);
    let Some(kind) = kind_static(&kind) else {
        bail!(
            "`cs get {path}`: unknown resource kind — {}",
            known_kinds_hint()
        );
    };
    let joined = rest.join("/");
    // The final three segments are the address; device and edge names may
    // both contain folders. Keep encoded name segments intact until the
    // literal resource delimiter has been resolved.
    let address_at = rest.len().saturating_sub(3);
    let sdo_at = match kind {
        "runtime" if rest.first().map(String::as_str) == Some("sdo") => Some(0),
        // A folder called `sdo` alone must not capture ordinary configuration
        // reads or reserved subreads such as /status, /logs and /audit.
        "edges" if sdo_address_suffix(&rest[address_at..]) => {
            let mut markers = rest.iter().enumerate().filter_map(|(i, part)| {
                (i > 0 && i + 1 < address_at && part == "sdo").then_some(i)
            });
            let marker = markers.next();
            if markers.next().is_some() {
                bail!("ambiguous SDO path: percent-encode slashes in the edge/device names (e.g. plant%2Fsdo%2Fbus)");
            }
            marker
        }
        _ => None,
    };
    if let Some(i) = sdo_at {
        if address_at <= i + 1 || rest[i + 1..address_at].iter().any(String::is_empty) {
            bail!("expected {kind}/.../sdo/<device>/<slave>/<index>/<subindex>");
        }
        let decode_name = |name: String| -> Result<String> {
            Ok(percent_encoding::percent_decode_str(&name)
                .decode_utf8()
                .map_err(|_| anyhow::anyhow!("SDO names must decode to valid UTF-8"))?
                .into_owned())
        };
        let device = decode_name(rest[i + 1..address_at].join("/"))?;
        let base = if kind == "runtime" {
            "/api/runtime/sdo".to_string()
        } else {
            let edge = decode_name(rest[..i].join("/"))?;
            format!("/api/edges/{}/sdo", url_encode(&edge))
        };
        return Ok(Plan::Get {
            path: format!(
                "{base}?device={}&slave={}&index={}&subindex={}",
                url_encode(&device),
                url_encode(&rest[address_at]),
                url_encode(&rest[address_at + 1]),
                url_encode(&rest[address_at + 2])
            ),
            render: Render::Json,
        });
    }
    let plan = match kind {
        "iomap" | "tasks" | "northbound" | "alarms" | "hmi-symbols" => {
            if !rest.is_empty() {
                bail!("`{kind}` is a single document — `cs get {kind}`");
            }
            Plan::Get {
                path: format!("/api/{kind}"),
                render: Render::Json,
            }
        }
        "project" => match joined.as_str() {
            "" => Plan::Get {
                path: "/api/project".into(),
                render: Render::Json,
            },
            "variables" | "pous" => Plan::Get {
                path: format!("/api/project/{joined}"),
                render: Render::Json,
            },
            other => bail!("`cs get project/{other}`: expected project, project/variables or project/pous"),
        },
        "runtime" if rest.first().is_some_and(|part| part == "operations") => {
            let valid_id = |part: &str| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            };
            match rest.as_slice() {
                [_] => (),
                [_, group] if valid_id(group) => (),
                [_, group, receipts, id] if valid_id(group) && receipts == "receipts" && valid_id(id) => (),
                _ => bail!("expected runtime/operations[/<group>[/receipts/<id>]]"),
            }
            Plan::Get { path: format!("/api/runtime/{joined}"), render: Render::Json }
        }
        "runtime" => match joined.as_str() {
            "status" | "timing" | "snapshot" | "forces" | "history" | "history/previous" | "alarms" | "alarms-journal"
            | "retain" | "retain/checkpoint" | "engineering-state" => {
                Plan::Get {
                    path: format!("/api/runtime/{joined}"),
                    render: Render::Json,
                }
            }
            other => bail!(
                "`cs get runtime/{other}`: expected runtime/status, timing, snapshot, forces, history[/previous], alarms, alarms-journal, retain, retain/checkpoint or engineering-state"
            ),
        },
        "pous" => {
            if rest.is_empty() {
                bail!("`cs get pous` lists nothing — use `cs ls pous`, or name one: `cs get pous/<path>`");
            }
            if rest.last().map(String::as_str) == Some("variables") && rest.len() > 1 {
                let name = rest[..rest.len() - 1].join("/");
                let (slug, _) = pou_slug(&name);
                Plan::Get {
                    path: format!("/api/pous/{}/variables", url_encode(&slug)),
                    render: Render::Json,
                }
            } else {
                let (slug, _) = pou_slug(&joined);
                Plan::GetPou { slug }
            }
        }
        "devices" => {
            if rest.is_empty() {
                bail!("name a device: `cs get devices/<name>` (list with `cs ls devices`)");
            }
            let last = rest.last().map(String::as_str).unwrap_or_default();
            if rest.len() > 1 && DEVICE_SUBREADS.contains(&last) {
                let name = rest[..rest.len() - 1].join("/");
                Plan::Get {
                    path: format!("/api/devices/{}/{last}", url_encode(&name)),
                    render: Render::Json,
                }
            } else {
                Plan::Get {
                    path: format!("/api/devices/{}", url_encode(&joined)),
                    render: Render::Json,
                }
            }
        }
        "edges" => {
            if rest.is_empty() {
                bail!("name an edge: `cs get edges/<name>` (list with `cs ls edges`)");
            }
            let subread = match rest.as_slice() {
                [prefix @ .., history, previous] if !prefix.is_empty() && history == "history" && previous == "previous" =>
                    Some((prefix, "history/previous")),
                [prefix @ .., last] if !prefix.is_empty() && EDGE_SUBREADS.contains(&last.as_str()) =>
                    Some((prefix, last.as_str())),
                _ => None,
            };
            if let Some((prefix, last)) = subread {
                let name = prefix.join("/");
                // `scan` reads the discovery endpoint.
                let (route, render) = match last {
                    "scan" => ("discover".to_string(), Render::EdgeScan),
                    "logs" => ("logs".to_string(), Render::EdgeLogs),
                    "system" => ("system".to_string(), Render::EdgeSystem),
                    other => (other.to_string(), Render::Json),
                };
                Plan::Get {
                    path: format!("/api/edges/{}/{route}", url_encode(&name)),
                    render,
                }
            } else {
                Plan::Get {
                    path: format!("/api/edges/{}", url_encode(&joined)),
                    render: Render::Json,
                }
            }
        }
        "hmi" => {
            if rest.is_empty() {
                bail!("name a screen: `cs get hmi/<slug>` (list with `cs ls hmi`)");
            }
            Plan::Get {
                path: format!("/api/hmi/{}", url_encode(&joined)),
                render: Render::Json,
            }
        }
        "library" | "device-catalog" | "projects" => {
            bail!("`cs get {path}`: use `cs ls {kind}` to enumerate; `cs rm library/<name>` to remove an import")
        }
        _ => unreachable!(),
    };
    Ok(plan)
}

/// Resolve `cs set <path>`.
pub(crate) fn resolve_set(path: &str) -> Result<SetPlan> {
    let (kind, rest) = split(path);
    let folder = path.ends_with('/');
    let Some(kind) = kind_static(&kind) else {
        bail!(
            "`cs set {path}`: unknown resource kind — {}",
            known_kinds_hint()
        );
    };
    let joined = rest.join("/");
    let plan = match kind {
        "iomap" | "tasks" | "northbound" | "alarms" => {
            if !rest.is_empty() {
                bail!("`{kind}` is a single document — `cs set {kind} --from <file>`");
            }
            SetPlan::Config { kind }
        }
        "pous" => {
            if joined.is_empty() {
                bail!("name a POU: `cs set pous/<path>.st --from <file>`");
            }
            if folder {
                SetPlan::Folder { kind, path: joined }
            } else {
                let (slug, language) = pou_slug(&joined);
                SetPlan::Pou { slug, language }
            }
        }
        "devices" | "edges" | "hmi" => {
            if joined.is_empty() {
                bail!("name the resource: `cs set {kind}/<name> …`");
            }
            if folder {
                if kind == "hmi" {
                    bail!("HMI screens don't have folders — slugs may contain slashes directly");
                }
                SetPlan::Folder { kind, path: joined }
            } else {
                SetPlan::Doc { kind, name: joined }
            }
        }
        other => bail!(
            "`cs set {other}/...` isn't writable — {}",
            known_kinds_hint()
        ),
    };
    Ok(plan)
}

/// Resolve `cs rm <path>` to a DELETE URL + a human label.
pub(crate) fn resolve_rm(path: &str) -> Result<Plan> {
    let (kind, rest) = split(path);
    let folder = path.ends_with('/');
    let Some(kind) = kind_static(&kind) else {
        bail!(
            "`cs rm {path}`: unknown resource kind — {}",
            known_kinds_hint()
        );
    };
    let joined = rest.join("/");
    if joined.is_empty() {
        bail!("name what to remove: `cs rm {kind}/<name>`");
    }
    let url = match kind {
        "pous" if folder => format!("/api/pous/folders/{}", url_encode(&joined)),
        "devices" if folder => format!("/api/devices/folders/{}", url_encode(&joined)),
        "edges" if folder => format!("/api/edges/folders/{}", url_encode(&joined)),
        "pous" => {
            let (slug, _) = pou_slug(&joined);
            format!("/api/pous/{}", url_encode(&slug))
        }
        "devices" => format!("/api/devices/{}", url_encode(&joined)),
        "edges" => format!("/api/edges/{}", url_encode(&joined)),
        "hmi" => format!("/api/hmi/{}", url_encode(&joined)),
        "library" => format!("/api/library/{}", url_encode(&joined)),
        other => bail!(
            "`cs rm {other}/...` isn't removable — {}",
            known_kinds_hint()
        ),
    };
    Ok(Plan::Rm {
        path: url,
        label: format!("{kind}/{joined}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get_url(p: &str) -> String {
        match resolve_get(p).unwrap() {
            Plan::Get { path, .. } => path,
            Plan::GetPou { slug } => format!("pou:{slug}"),
            _ => panic!("unexpected plan"),
        }
    }

    #[test]
    fn get_maps_single_docs_and_subreads() {
        assert_eq!(get_url("iomap"), "/api/iomap");
        assert_eq!(get_url("tasks"), "/api/tasks");
        assert_eq!(get_url("project/variables"), "/api/project/variables");
        assert_eq!(get_url("runtime/snapshot"), "/api/runtime/snapshot");
        assert_eq!(get_url("edges/pi/logs"), "/api/edges/pi/logs");
        assert_eq!(get_url("edges/pi/scan"), "/api/edges/pi/discover");
        // The write-audit ring reads through the quartet too (ADR-0002).
        assert_eq!(get_url("edges/pi/audit"), "/api/edges/pi/audit");
        assert_eq!(get_url("devices/plc1"), "/api/devices/plc1");
        assert_eq!(
            get_url("devices/plc1/describe"),
            "/api/devices/plc1/describe"
        );
        // Nested device names keep their slashes through the subread.
        assert_eq!(
            get_url("devices/plant a/plc1/describe"),
            "/api/devices/plant%20a%2Fplc1/describe"
        );
        assert_eq!(get_url("hmi/overview"), "/api/hmi/overview");
    }

    #[test]
    fn engineering_state_uses_read_only_meta_resources() {
        assert_eq!(
            get_url("runtime/engineering-state"),
            "/api/runtime/engineering-state"
        );
        assert_eq!(
            get_url("edges/plant/edge-a/engineering-state"),
            "/api/edges/plant%2Fedge-a/engineering-state"
        );
        assert!(resolve_set("runtime/engineering-state").is_err());
        // Existing set/rm grammar addresses a literal edge configuration name,
        // never the runtime observation resource. Preserve those names.
        assert!(
            matches!(resolve_set("edges/edge-a/engineering-state").unwrap(), SetPlan::Doc { name, .. } if name == "edge-a/engineering-state")
        );
        assert!(
            matches!(resolve_rm("edges/edge-a/engineering-state").unwrap(), Plan::Rm { path, .. } if path == "/api/edges/edge-a%2Fengineering-state")
        );
    }

    #[test]
    fn sdo_paths_preserve_nested_edge_and_device_names() {
        for (path, expected) in [
            ("runtime/sdo/motion/bus/1/0x2008/1", "/api/runtime/sdo?device=motion%2Fbus&slave=1&index=0x2008&subindex=1"),
            ("runtime/sdo/sdo/1/0x2008/1", "/api/runtime/sdo?device=sdo&slave=1&index=0x2008&subindex=1"),
            ("edges/plant/edge-a/sdo/motion/bus/1/0x2008/1", "/api/edges/plant%2Fedge-a/sdo?device=motion%2Fbus&slave=1&index=0x2008&subindex=1"),
            ("edges/edge-a/sdo/sdo/1/0x2008/1", "/api/edges/edge-a/sdo?device=sdo&slave=1&index=0x2008&subindex=1"),
            ("edges/sdo/sdo/sdo/1/0x2008/1", "/api/edges/sdo/sdo?device=sdo&slave=1&index=0x2008&subindex=1"),
            ("runtime/sdo/车间/总线/0/8192/0", "/api/runtime/sdo?device=%E8%BD%A6%E9%97%B4%2F%E6%80%BB%E7%BA%BF&slave=0&index=8192&subindex=0"),
        ] {
            assert_eq!(get_url(path), expected, "{path}");
        }
    }

    #[test]
    fn sdo_directories_do_not_capture_edge_configuration_reads() {
        for name in [
            "plant/sdo/area/line/cell/rack/edge",
            "plant/sdo/area/line/sdo/rack/edge",
            "plant/sdo/bus/1/axis/0",
            "plant/sdo/bus/1/0x2008/name",
            "plant/sdo/bus/name/0x2008/1",
            "plant/sdo/bus/1/0xnothex/1",
            "plant/%73do/area/line/cell/rack/edge",
        ] {
            assert_eq!(
                get_url(&format!("edges/{name}")),
                format!("/api/edges/{}", url_encode(name)),
                "{name}"
            );
        }
    }

    #[test]
    fn sdo_directories_do_not_capture_edge_subreads() {
        for name in [
            "plant/sdo/area/line/cell/rack/edge",
            "plant/sdo/area/line/sdo/rack/edge",
            "plant/sdo/bus/1/0x2008/1",
        ] {
            for &subread in EDGE_SUBREADS {
                let route = if subread == "scan" {
                    "discover"
                } else {
                    subread
                };
                assert_eq!(
                    get_url(&format!("edges/{name}/{subread}")),
                    format!("/api/edges/{}/{route}", url_encode(name)),
                    "{name}/{subread}"
                );
            }
        }
    }

    #[test]
    fn edge_sdo_numeric_ranges_are_validated_by_the_server() {
        for address in [
            "65536/0x2008/1",
            "1/0x10000/1",
            "1/0x2008/256",
            "-1/0x2008/1",
            "1/-1/1",
            "+1/+8192/+1",
            "999999999999/0xFFFFFFFFFFFF/999999999999",
        ] {
            let parts: Vec<_> = address.split('/').collect();
            assert_eq!(
                get_url(&format!("edges/edge-a/sdo/motion/bus/{address}")),
                format!(
                    "/api/edges/edge-a/sdo?device=motion%2Fbus&slave={}&index={}&subindex={}",
                    url_encode(parts[0]),
                    url_encode(parts[1]),
                    url_encode(parts[2])
                )
            );
        }
    }

    #[test]
    fn ambiguous_sdo_paths_require_encoded_names() {
        for path in [
            "edges/plant/sdo/edge-a/sdo/motion/bus/1/0x2008/1",
            "edges/edge-a/sdo/motion/sdo/bus/1/0x2008/1",
        ] {
            let error = resolve_get(path).err().expect("ambiguous resource path");
            assert!(error.to_string().contains("ambiguous SDO path"));
        }
        assert_eq!(
            get_url("edges/plant%2Fsdo%2Fedge-a/sdo/motion%2Fsdo%2Fbus/1/0x2008/1"),
            "/api/edges/plant%2Fsdo%2Fedge-a/sdo?device=motion%2Fsdo%2Fbus&slave=1&index=0x2008&subindex=1"
        );
    }

    #[test]
    fn sdo_name_escapes_decode_once_and_reject_invalid_utf8() {
        assert_eq!(
            get_url("runtime/sdo/motion%2Fbus/1/0x2008/1"),
            get_url("runtime/sdo/motion/bus/1/0x2008/1")
        );
        assert_eq!(
            get_url("runtime/sdo/literal%252Fbus/1/0x2008/1"),
            "/api/runtime/sdo?device=literal%252Fbus&slave=1&index=0x2008&subindex=1"
        );
        for path in [
            "runtime/sdo",
            "runtime/sdo/bus/1/0x2008",
            "runtime/sdo//1/0x2008/1",
            "runtime/sdo/%FF/1/0x2008/1",
            "edges/%FF/sdo/bus/1/0x2008/1",
        ] {
            assert!(resolve_get(path).is_err(), "{path}");
        }
    }

    #[test]
    fn pou_paths_strip_extensions() {
        assert_eq!(get_url("pous/motor.ld.json"), "pou:motor");
        assert_eq!(get_url("pous/main.st"), "pou:main");
        assert_eq!(get_url("pous/lib/pid/fb_pid.st"), "pou:lib/pid/fb_pid");
        match resolve_set("pous/motor.ld.json").unwrap() {
            SetPlan::Pou { slug, language } => {
                assert_eq!(slug, "motor");
                assert_eq!(language.as_deref(), Some("ld"));
            }
            _ => panic!(),
        }
    }

    #[test]
    fn nested_names_percent_encode() {
        assert_eq!(
            get_url("devices/plant a/plc1"),
            "/api/devices/plant%20a%2Fplc1"
        );
    }

    #[test]
    fn rm_maps_folders_and_library() {
        match resolve_rm("pous/old/").unwrap() {
            Plan::Rm { path, .. } => assert_eq!(path, "/api/pous/folders/old"),
            _ => panic!(),
        }
        match resolve_rm("library/process-control").unwrap() {
            Plan::Rm { path, .. } => assert_eq!(path, "/api/library/process-control"),
            _ => panic!(),
        }
        match resolve_rm("pous/motor.st").unwrap() {
            Plan::Rm { path, .. } => assert_eq!(path, "/api/pous/motor"),
            _ => panic!(),
        }
    }

    #[test]
    fn unknown_kind_is_a_usage_error() {
        assert!(resolve_get("gadgets/x").is_err());
        assert!(resolve_set("runtime/status").is_err());
        assert!(resolve_ls(Some("iomap")).is_err());
    }
}
