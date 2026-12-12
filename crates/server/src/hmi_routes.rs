//! HMI screen endpoints — CRUD, incremental ops, validation, the symbol
//! catalog, and the deterministic generator. Design: docs/hmi-design.md.
//!
//! The ops endpoint is the agent's authoring surface: each batch applies
//! atomically, is persisted, and is broadcast as a `Mutation` whose detail
//! carries the touched node ids — that detail is what lets the canvas
//! animate exactly the elements an agent just placed, Pencil-style,
//! instead of re-rendering blind.

use crate::conditional::{self, Versioned};
use axum::http::HeaderMap;
#[cfg(test)]
use std::collections::BTreeMap;

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use project::{
    apply_hmi_ops, hmi_nav_targets, hmi_variables, hmi_write_variables, validate_hmi, HmiDoc,
    HmiIssue, HmiNode, HmiNodeKind, HmiOp, ProjectStore, StoreError,
};

#[cfg(test)]
use project::HmiAction;

#[path = "hmi_overview.rs"]
mod overview;
use overview::build_generated;

use crate::error::ApiError;
use crate::events::MutationDetail;
use crate::routes::{with_project, ProjectName};
use crate::state::AppState;

#[cfg(test)]
#[path = "hmi_conflict_tests.rs"]
mod conflict_tests;

// ============================================================
//  List / CRUD
// ============================================================

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct HmiListEntry {
    pub path: String,
    pub title: String,
    pub level: u8,
}

pub async fn list_hmis(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<Vec<HmiListEntry>>, ApiError> {
    with_project(&state, &project, |store| {
        let mut out = Vec::new();
        for path in store.list_hmis()? {
            // A corrupt file still lists (title falls back to the slug) so
            // the tree shows it and the user can open + fix or delete it.
            let (title, level) = match store.read_hmi(&path) {
                Ok(doc) => (doc.title, doc.level),
                Err(_) => (path.clone(), 0),
            };
            out.push(HmiListEntry { path, title, level });
        }
        Ok(out)
    })
    .map(Json)
}

#[derive(Debug, Deserialize)]
pub struct CreateHmiRequest {
    pub path: String,
    #[serde(default)]
    pub title: Option<String>,
}

pub async fn create_hmi(
    State(state): State<AppState>,
    project: ProjectName,
    Json(req): Json<CreateHmiRequest>,
) -> Result<Versioned<HmiDoc>, ApiError> {
    let (doc, project_name) = with_project(&state, &project, |store| {
        let title = req.title.clone().unwrap_or_else(|| req.path.clone());
        let doc = store.create_hmi(&req.path, &title)?;
        Ok((
            conditional::reply(&conditional::file(store, "hmi", &req.path)?, doc)?,
            store.name().to_string(),
        ))
    })?;
    state.emit_mutation(
        &project_name,
        "hmi",
        MutationDetail::HmiUpserted {
            path: req.path.clone(),
            touched: vec![],
        },
    );
    Ok(doc)
}

pub async fn get_hmi(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
) -> Result<Versioned<HmiDoc>, ApiError> {
    with_project(&state, &project, |store| {
        let file = conditional::file(store, "hmi", &path)?;
        conditional::read(&file, || Ok(store.read_hmi(&path)?))
    })
}

/// The one persistence gate: error-severity findings block a write.
/// Every path that stores a document (PUT, /ops, generate) must agree,
/// or one path persists screens another then refuses to save.
fn structural_errors(issues: &[HmiIssue]) -> Option<String> {
    let errors: Vec<&str> = issues
        .iter()
        .filter(|i| i.severity == "error")
        .map(|i| i.message.as_str())
        .collect();
    (!errors.is_empty()).then(|| format!("screen has structural errors: {}", errors.join("; ")))
}

pub async fn put_hmi(
    State(state): State<AppState>,
    project: ProjectName,
    headers: HeaderMap,
    AxumPath(path): AxumPath<String>,
    Json(doc): Json<HmiDoc>,
) -> Result<Versioned<Vec<HmiIssue>>, ApiError> {
    let issues = validate_hmi(&doc);
    if let Some(msg) = structural_errors(&issues) {
        return Err(ApiError::BadRequest(msg));
    }
    let (project_name, response) = with_project(&state, &project, |store| {
        let file = conditional::file(store, "hmi", &path)?;
        conditional::check(&file, &headers)?;
        store.write_hmi(&path, &doc)?;
        Ok((
            store.name().to_string(),
            conditional::written(&file, issues)?,
        ))
    })?;
    // Whole-document save: no per-node touched list (the canvas refreshes
    // without spawn animation — saves are edits, not generation).
    state.emit_mutation(
        &project_name,
        "hmi",
        MutationDetail::HmiUpserted {
            path,
            touched: vec![],
        },
    );
    Ok(response)
}

pub async fn delete_hmi(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let project_name = with_project(&state, &project, |store| {
        store.delete_hmi(&path)?;
        Ok(store.name().to_string())
    })?;
    state.emit_mutation(&project_name, "hmi", MutationDetail::HmiDeleted { path });
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ============================================================
//  Incremental ops — the agent authoring path
// ============================================================

#[derive(Debug, Deserialize)]
pub struct HmiOpsRequest {
    pub ops: Vec<HmiOp>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct HmiOpsResponse {
    /// Node ids created or modified by this batch — also broadcast over
    /// SSE so every open canvas animates exactly these elements.
    pub touched: Vec<String>,
    /// Structural findings on the document AFTER the batch. Warnings
    /// don't block; a batch whose result carries error-severity issues
    /// is rejected (422) without persisting — same gate as PUT.
    pub issues: Vec<HmiIssue>,
}

pub async fn hmi_ops(
    State(state): State<AppState>,
    project: ProjectName,
    headers: HeaderMap,
    AxumPath(path): AxumPath<String>,
    Json(req): Json<HmiOpsRequest>,
) -> Result<Versioned<HmiOpsResponse>, ApiError> {
    if req.ops.is_empty() {
        return Err(ApiError::BadRequest("ops must not be empty".into()));
    }
    with_project(&state, &project, |store| {
        let file = conditional::file(store, "hmi", &path)?;
        conditional::require_match(&file, &headers)?;
        let mut doc = store.read_hmi(&path)?;
        let touched = apply_hmi_ops(&mut doc, &req.ops).map_err(ApiError::BadRequest)?;
        let issues = validate_hmi(&doc);
        if let Some(msg) = structural_errors(&issues) {
            return Err(ApiError::Unprocessable(msg));
        }
        store.write_hmi(&path, &doc)?;
        let detail = MutationDetail::HmiUpserted {
            path,
            touched: touched.clone(),
        };
        let response = conditional::written(&file, HmiOpsResponse { touched, issues })?;
        state.emit_mutation(store.name(), "hmi", detail);
        Ok(response)
    })
}

// ============================================================
//  Check — structure + variable existence
// ============================================================

pub async fn check_hmi(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
) -> Result<Json<Vec<HmiIssue>>, ApiError> {
    with_project(&state, &project, |store| {
        let doc = store.read_hmi(&path)?;
        check_hmi_doc(store, &doc)
    })
    .map(Json)
}

fn hmi_warn(node_id: String, message: String) -> HmiIssue {
    HmiIssue {
        severity: "warning".into(),
        node_id: Some(node_id),
        message,
    }
}

/// Structure + project context: variable existence, writes to
/// input-direction (read-only) variables, dangling nav targets. Shared
/// by /check and /api/project/validate so both surface the same findings
/// (the docs/hmi-design.md diagnostics contract).
pub(crate) fn check_hmi_doc(store: &ProjectStore, doc: &HmiDoc) -> Result<Vec<HmiIssue>, ApiError> {
    let known = project_variable_directions(store)?;
    let screens: std::collections::HashSet<String> = store.list_hmis()?.into_iter().collect();
    Ok(check_hmi_doc_with_index(doc, &known, &screens))
}

pub(crate) fn check_hmi_doc_with_index(
    doc: &HmiDoc,
    known: &std::collections::HashMap<String, Vec<String>>,
    screens: &std::collections::HashSet<String>,
) -> Vec<HmiIssue> {
    let mut issues = validate_hmi(doc);
    // Multi-PROGRAM `instance.variable` names resolve at runtime; check
    // the bare tail so both spellings pass.
    let tail_of = |var: &str| var.rsplit('.').next().unwrap_or(var).to_string();
    for (node_id, var) in hmi_variables(doc) {
        match known.get(&tail_of(&var)) {
            None => issues.push(hmi_warn(
                node_id,
                format!("variable '{var}' not found in any POU"),
            )),
            // A bare name declared in more than one POU is a trap: the
            // renderer refuses ambiguous tail matches, so the element
            // would show "—". Say so at check time. (One declaration
            // per POU, so the direction list's length IS the POU count.)
            Some(dirs) if dirs.len() > 1 && !var.contains('.') => issues.push(hmi_warn(
                node_id,
                format!(
                    "variable '{var}' exists in {} POUs — qualify it as instance.variable",
                    dirs.len()
                ),
            )),
            _ => {}
        }
    }
    for (node_id, var) in hmi_write_variables(doc) {
        // A bare tail can match declarations in several POUs; flag only
        // when every one is an input — those are fed by the scan, so an
        // HMI write is overwritten (read-only by contract). Warning, not
        // error: same weight as the existence check above.
        if let Some(dirs) = known.get(&tail_of(&var)) {
            if dirs.iter().all(|d| d == "input") {
                issues.push(hmi_warn(
                    node_id,
                    format!("action writes '{var}' but it is declared as an input (read-only)"),
                ));
            }
        }
    }
    for (node_id, target) in hmi_nav_targets(doc) {
        // Empty targets are validate_hmi's finding already.
        if !target.trim().is_empty() && !screens.contains(&target) {
            issues.push(hmi_warn(
                node_id,
                format!("nav target '{target}' is not a screen in this project"),
            ));
        }
    }
    issues
}

/// Bare variable name → every declaration direction it appears with
/// across the project's POUs (a name can repeat between programs).
pub(crate) fn project_variable_directions(
    store: &ProjectStore,
) -> Result<std::collections::HashMap<String, Vec<String>>, ApiError> {
    // Language-aware on purpose: graphical POUs carry their variables in
    // the JSON document, not in ST the bridge can parse — same extraction
    // the generator uses, so check and generate can never disagree.
    let mut out: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for pou in store.read_pous()? {
        for v in ironplc_bridge::extract_symbols(&pou.source, pou.language) {
            if v.direction == "fb_instance" {
                continue;
            }
            out.entry(v.name).or_default().push(v.direction);
        }
    }
    Ok(out)
}

// ============================================================
//  Symbol catalog — the agent's palette reference
// ============================================================

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct HmiSymbolInfo {
    pub name: String,
    pub description: String,
    /// Bindable live inputs (`bind` keys the renderer understands).
    pub binds: Vec<String>,
    /// Static props (`props` keys) with a one-line meaning each.
    pub props: Vec<String>,
    /// Sensible default w×h on the grid.
    pub default_size: [u32; 2],
}

fn sym(
    name: &str,
    description: &str,
    binds: &[&str],
    props: &[&str],
    default_size: [u32; 2],
) -> HmiSymbolInfo {
    HmiSymbolInfo {
        name: name.into(),
        description: description.into(),
        binds: binds.iter().map(|s| s.to_string()).collect(),
        props: props.iter().map(|s| s.to_string()).collect(),
        default_size,
    }
}

/// The palette, as data. Kept next to the handlers (not in `project`)
/// because the CONTRACT (which binds/props each symbol honours) is a
/// renderer fact; `project` only knows the legal names for validation.
pub fn symbol_catalog() -> Vec<HmiSymbolInfo> {
    vec![
        sym(
            "tank",
            "Vertical vessel with dished heads, engineering range, quarter ticks and alarm badge. Set scaled=false for a numeric reading without a fill level.",
            &["value", "alarm", "color"],
            &["label: string", "unit: string (default %)", "color: string (product color/token)", "min: number (default 0)", "max: number (default 100)", "scaled: boolean (default true)"],
            [120, 180],
        ),
        sym(
            "valve",
            "Actuated block valve (ISA-5.1 bowtie, stem, diaphragm actuator); ink-filled when open, hollow when closed, alarm outline + badge on fault; `orientation: v` turns the body for vertical lines.",
            &["open", "fault"],
            &["label: string", "orientation: h|v (default h)"],
            [48, 48],
        ),
        sym(
            "pump",
            "Centrifugal pump (ISA-5.1 casing, tangential discharge, foot); ink-filled when running, hollow when stopped, alarm outline + badge on fault.",
            &["running", "fault"],
            &["label: string"],
            [56, 56],
        ),
        sym(
            "motor",
            "Motor (ISA-5.1 circle with M); ink-filled when running, hollow when stopped, alarm outline + badge on fault.",
            &["running", "fault"],
            &["label: string"],
            [56, 56],
        ),
        sym(
            "pipe_h",
            "Horizontal process line; `pipe` fixed to orientation h (bind `flow` to show travel).",
            &["flow", "color"],
            &["color: string"],
            [120, 8],
        ),
        sym(
            "pipe_v",
            "Vertical process line; `pipe` fixed to orientation v (bind `flow` to show travel).",
            &["flow", "color"],
            &["color: string"],
            [8, 120],
        ),
        sym(
            "gauge",
            "Radial gauge for a 0-100 value: gray track, ink value arc, centred reading (use sparingly; ISA-101 prefers `analog`).",
            &["value"],
            &["label: string", "unit: string"],
            [96, 96],
        ),
        sym(
            "indicator",
            "Status lamp + label: hollow ring when off, ink dot when on, alarm badge (shape + colour) on alarm.",
            &["on", "alarm"],
            &["label: string", "state_text: boolean (also show ON/OFF)", "geometry: boolean (diagram-only copy, hidden in Controls)"],
            [140, 24],
        ),
        sym(
            "setpoint",
            "Read-only setpoint chip with an SP tag (pair with an input for entry).",
            &["value"],
            &["label: string", "unit: string"],
            [140, 32],
        ),
        sym(
            "analog",
            "Moving analog indicator with optional normal band and setpoint. Horizontal mode shows PV and SP side by side, with a scale only when min and max are provided.",
            &["value", "sp"],
            &[
                "orientation: v|h (default v)",
                "min: number (vertical default 0)",
                "max: number (vertical default 100)",
                "lo: number (normal band low)",
                "hi: number (normal band high)",
                "label: string",
                "unit: string",
            ],
            [72, 180],
        ),
        sym(
            "bar",
            "Linear fill bar for a scaled value, horizontal or vertical; fills in the process tone unless `color` is given.",
            &["value", "color"],
            &[
                "min: number (default 0)",
                "max: number (default 100)",
                "orientation: h|v (default h)",
                "label: string",
                "unit: string",
                "color: string (fill color/token, default process tone)",
            ],
            [180, 44],
        ),
        sym(
            "led",
            "Large numeric readout on a quiet plate for headline process values; bind `color` (with a map) for state coloring.",
            &["value", "color"],
            &["label: string", "unit: string", "color: string"],
            [180, 72],
        ),
        sym(
            "sparkline",
            "Inline mini-trend of one variable, no axes — recent history at a glance.",
            &["value"],
            &["label: string"],
            [160, 48],
        ),
        sym(
            "pipe",
            "Process line in neutral gray (or `color`); bind `flow` and nonzero values send travel streaks along it (negative reverses).",
            &["flow", "color"],
            &["orientation: h|v (default h)", "color: string"],
            [160, 10],
        ),
        sym(
            "fan",
            "Fan / blower — ink blades turn slowly while running, hollow when stopped, alarm outline + badge on fault.",
            &["running", "fault"],
            &["label: string"],
            [56, 56],
        ),
        sym(
            "conveyor",
            "Belt conveyor — ink pulleys and travelling cleats while running, alarm outline + badge on fault.",
            &["running", "fault"],
            &["label: string", "reverse: bool"],
            [200, 36],
        ),
        sym(
            "switch",
            "Maintained switch — a STATE toggle (ink track when on), visually distinct from a momentary button; pair with an action.tap toggle.",
            &["on"],
            &["label: string", "on_text: string (default ON)", "off_text: string (default OFF)"],
            [160, 28],
        ),
    ]
}

pub async fn hmi_symbols() -> Json<Vec<HmiSymbolInfo>> {
    Json(symbol_catalog())
}

// ============================================================
//  Deterministic generate — the boring-but-correct baseline
// ============================================================

#[derive(Debug, Default, Deserialize)]
pub struct GenerateHmiRequest {
    /// Overwrite an existing screen at `path`. Off by default so an agent
    /// can't clobber a curated screen by accident.
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub title: Option<String>,
}

/// Generate an editable overview from PROGRAM instances, I/O metadata
/// and alarms. User-authored screens require explicit replacement.
pub async fn generate_hmi(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
    headers: HeaderMap,
    body: Option<Json<GenerateHmiRequest>>,
) -> Result<Json<HmiDoc>, ApiError> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let (doc, project_name) = with_project(&state, &project, |store| {
        if !req.force {
            match store.read_hmi(&path) {
                Ok(_) => {
                    return Err(ApiError::Conflict(format!(
                        "hmi '{path}' already exists — pass {{\"force\":true}} to regenerate"
                    )))
                }
                // Absent is the green light. Present-but-unparseable is
                // still a curated screen (often one typo from valid) —
                // overwriting it must stay an explicit force.
                Err(StoreError::HmiNotFound(_)) => {}
                Err(StoreError::HmiCorrupt(..)) => {
                    return Err(ApiError::Conflict(format!(
                        "hmi '{path}' exists but is not readable as JSON — fix it or pass \
                         {{\"force\":true}} to regenerate"
                    )))
                }
                Err(e) => return Err(e.into()),
            }
        }
        let title = req
            .title
            .clone()
            .unwrap_or_else(|| format!("{} — Overview", store.name()));
        let doc = build_generated(store, &title)?;
        // Same gate as PUT — the generator must never persist a document
        // the editor would then refuse to save.
        if let Some(msg) = structural_errors(&validate_hmi(&doc)) {
            return Err(ApiError::Internal(format!("generated {msg}")));
        }
        // Check the version the operator reviewed immediately before
        // replacement, including changes made during generation.
        conditional::check(&conditional::file(store, "hmi", &path)?, &headers)?;
        store.write_hmi(&path, &doc)?;
        Ok((doc, store.name().to_string()))
    })?;
    let touched: Vec<String> = collect_touched(&doc);
    state.emit_mutation(
        &project_name,
        "hmi",
        MutationDetail::HmiUpserted { path, touched },
    );
    Ok(Json(doc))
}

fn collect_touched(doc: &HmiDoc) -> Vec<String> {
    fn walk(n: &HmiNode, out: &mut Vec<String>) {
        out.push(n.id.clone());
        if let HmiNodeKind::Group { children, .. } = &n.kind {
            for c in children {
                walk(c, out);
            }
        }
    }
    let mut out = Vec::new();
    if let HmiNodeKind::Group { children, .. } = &doc.root.kind {
        for c in children {
            walk(c, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_in(dir: &std::path::Path) -> ProjectStore {
        ProjectStore::create(dir.join("p"), "p").unwrap()
    }

    fn all_ids(doc: &HmiDoc) -> Vec<String> {
        fn walk(n: &HmiNode, out: &mut Vec<String>) {
            out.push(n.id.clone());
            if let HmiNodeKind::Group { children, .. } = &n.kind {
                for c in children {
                    walk(c, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&doc.root, &mut out);
        out
    }

    #[test]
    fn structural_errors_blocks_only_error_severity() {
        let warn = HmiIssue {
            severity: "warning".into(),
            node_id: None,
            message: "screen has no title".into(),
        };
        let err = HmiIssue {
            severity: "error".into(),
            node_id: Some("x".into()),
            message: "duplicate id 'x'".into(),
        };
        assert_eq!(structural_errors(std::slice::from_ref(&warn)), None);
        assert_eq!(
            structural_errors(&[warn, err]).as_deref(),
            Some("screen has structural errors: duplicate id 'x'")
        );
    }

    #[test]
    fn generate_survives_slug_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        // pous/a/b and pous/a_b both flatten to slug `a_b`; the shared
        // variable name makes the per-variable ids collide too.
        std::fs::create_dir_all(dir.path().join("p/pous/a")).unwrap();
        std::fs::write(
            dir.path().join("p/pous/a/b.st"),
            "PROGRAM ab_nested\nVAR\n  x : BOOL;\nEND_VAR\nx := x;\nEND_PROGRAM\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("p/pous/a_b.st"),
            "PROGRAM ab_flat\nVAR\n  x : BOOL;\nEND_VAR\nx := x;\nEND_PROGRAM\n",
        )
        .unwrap();

        let doc = build_generated(&store, "t").unwrap();
        let ids = all_ids(&doc);
        let unique: std::collections::HashSet<&String> = ids.iter().collect();
        assert_eq!(ids.len(), unique.len(), "duplicate node ids in {ids:?}");
        // The generated doc must pass the same gate PUT enforces.
        assert_eq!(structural_errors(&validate_hmi(&doc)), None);
    }

    /// iomap metadata (unit / range / NL description) flows into the
    /// generated screen: setpoint inputs inherit min/max/unit, value
    /// nodes inherit unit, and descriptions become operator labels.
    #[test]
    fn generate_inherits_iomap_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        std::fs::write(
            dir.path().join("p/pous/main.st"),
            "PROGRAM main\nVAR\n  level_sp : REAL;\n  level : REAL;\nEND_VAR\nlevel := level_sp;\nEND_PROGRAM\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("p/devices/plc1.toml"),
            "name = \"plc1\"\nprotocol = \"modbus\"\nslave_id = 1\npoll_interval_ms = 100\n\n[transport]\nkind = \"tcp\"\nhost = \"127.0.0.1\"\nport = 502\n\n[[channels]]\nname = \"ch0\"\nkind = \"holding_register\"\naddress = 0\ndata_type = \"u16\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("p/iomap.toml"),
            "[[mappings]]\napplication = \"main\"\nvariable = \"level_sp\"\ndirection = \"output\"\ndevice = \"plc1\"\nchannel = \"ch0\"\nunit = \"%\"\nmin = 0.0\nmax = 100.0\ndescription = \"Tank level setpoint\"\n\n[[mappings]]\napplication = \"main\"\nvariable = \"level\"\ndirection = \"input\"\ndevice = \"plc1\"\nchannel = \"ch0\"\nunit = \"%\"\ndescription = \"Tank level\"\n",
        )
        .unwrap();

        let doc = build_generated(&store, "t").unwrap();
        let mut nodes = Vec::new();
        fn walk(n: &HmiNode, out: &mut Vec<HmiNode>) {
            out.push(n.clone());
            if let HmiNodeKind::Group { children, .. } = &n.kind {
                for c in children {
                    walk(c, out);
                }
            }
        }
        walk(&doc.root, &mut nodes);

        // The *_sp variable became an Input whose commit action carries
        // the declared range and whose label is the NL description.
        let input = nodes
            .iter()
            .find(|n| matches!(&n.kind, HmiNodeKind::Input { .. }))
            .expect("a setpoint input node");
        match &input.kind {
            HmiNodeKind::Input { label, unit } => {
                assert_eq!(label.as_deref(), Some("Tank level setpoint"));
                assert_eq!(unit.as_deref(), Some("%"));
            }
            _ => unreachable!(),
        }
        match input.action.get("commit") {
            Some(HmiAction::SetValue { min, max, .. }) => {
                assert_eq!(*min, Some(0.0));
                assert_eq!(*max, Some(100.0));
            }
            other => panic!("expected SetValue commit action, got {other:?}"),
        }

        // The plain numeric variable inherits its unit AND its NL
        // description as label everywhere it is shown (per-POU section
        // and equipment section alike).
        let values: Vec<(Option<String>, Option<String>)> = nodes
            .iter()
            .filter_map(|n| match &n.kind {
                HmiNodeKind::Value { label, unit } => Some((label.clone(), unit.clone())),
                _ => None,
            })
            .collect();
        assert!(
            values.iter().all(|(_, u)| u.as_deref() == Some("%")),
            "every value node inherits the declared unit: {values:?}"
        );
        // Value nodes appear for `level` (POU + equipment section) and
        // for `level_sp` (equipment section echoes the commanded state);
        // each one carries its own mapping's description — never the
        // bare tag name.
        assert!(
            values.iter().all(|(l, _)| matches!(
                l.as_deref(),
                Some("Tank level") | Some("Tank level setpoint")
            )),
            "every value node promotes the description to its label: {values:?}"
        );
        assert_eq!(structural_errors(&validate_hmi(&doc)), None);
    }

    /// Two PROGRAMs sharing a setpoint name with conflicting iomap
    /// metadata: each POU section inherits ITS OWN application's
    /// engineering range — metadata is keyed by (application, variable),
    /// so nothing bleeds across POUs.
    #[test]
    fn generate_metadata_does_not_bleed_across_pous() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        std::fs::write(
            dir.path().join("p/pous/main.st"),
            "PROGRAM main\nVAR\n  level_sp : REAL;\nEND_VAR\nlevel_sp := level_sp;\nEND_PROGRAM\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("p/pous/aux_unit.st"),
            "PROGRAM aux_unit\nVAR\n  level_sp : REAL;\nEND_VAR\nlevel_sp := level_sp;\nEND_PROGRAM\n",
        )
        .unwrap();
        // main's setpoint runs 0–100 %; aux_unit's runs 0–10 bar. The
        // mappings deliberately share the bare variable name.
        std::fs::write(
            dir.path().join("p/iomap.toml"),
            "[[mappings]]\napplication = \"main\"\nvariable = \"level_sp\"\ndirection = \"output\"\ndevice = \"plc1\"\nchannel = \"ch0\"\nunit = \"%\"\nmin = 0.0\nmax = 100.0\ndescription = \"Main tank level setpoint\"\n\n[[mappings]]\napplication = \"aux_unit\"\nvariable = \"level_sp\"\ndirection = \"output\"\ndevice = \"plc1\"\nchannel = \"ch1\"\nunit = \"bar\"\nmin = 0.0\nmax = 10.0\ndescription = \"Aux tank level setpoint\"\n",
        )
        .unwrap();

        let doc = build_generated(&store, "t").unwrap();
        let mut nodes = Vec::new();
        fn walk(n: &HmiNode, out: &mut Vec<HmiNode>) {
            out.push(n.clone());
            if let HmiNodeKind::Group { children, .. } = &n.kind {
                for c in children {
                    walk(c, out);
                }
            }
        }
        walk(&doc.root, &mut nodes);

        // One Input per POU section (no device file on disk, so no
        // equipment sections); identify them by their section-slugged id.
        let range_of = |id_prefix: &str| -> (Option<f64>, Option<f64>, Option<String>) {
            let n = nodes
                .iter()
                .find(|n| {
                    n.id.starts_with(id_prefix) && matches!(&n.kind, HmiNodeKind::Input { .. })
                })
                .unwrap_or_else(|| panic!("no input node with id prefix {id_prefix}"));
            let unit = match &n.kind {
                HmiNodeKind::Input { unit, .. } => unit.clone(),
                _ => unreachable!(),
            };
            match n.action.get("commit") {
                Some(HmiAction::SetValue { min, max, .. }) => (*min, *max, unit),
                other => panic!("expected SetValue commit action, got {other:?}"),
            }
        };
        let (main_min, main_max, main_unit) = range_of("main");
        let (aux_min, aux_max, aux_unit) = range_of("aux_unit");
        assert_eq!((main_min, main_max), (Some(0.0), Some(100.0)));
        assert_eq!(main_unit.as_deref(), Some("%"));
        // The regression this pins: aux_unit's operator input must NOT
        // inherit main's 0–100 range (10x too wide for a 0–10 bar loop).
        assert_eq!((aux_min, aux_max), (Some(0.0), Some(10.0)));
        assert_eq!(aux_unit.as_deref(), Some("bar"));
        assert_eq!(structural_errors(&validate_hmi(&doc)), None);
    }

    #[test]
    fn check_flags_input_writes_and_dangling_navs() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        std::fs::write(
            dir.path().join("p/pous/plant.st"),
            "PROGRAM plant\nVAR_INPUT\n  sensor_in : REAL;\nEND_VAR\nVAR\n  valve_cmd : BOOL;\nEND_VAR\nvalve_cmd := valve_cmd;\nEND_PROGRAM\n",
        )
        .unwrap();
        store.create_hmi("detail", "Detail").unwrap();

        let mut doc = project::hmi::empty_hmi("t");
        let mk_button = |id: &str, var: &str| {
            let mut n = HmiNode {
                id: id.into(),
                kind: HmiNodeKind::Button { label: id.into() },
                x: 0,
                y: 0,
                w: 0,
                h: 0,
                bind: BTreeMap::new(),
                action: BTreeMap::new(),
            };
            n.action.insert(
                "tap".into(),
                HmiAction::Write {
                    variable: var.into(),
                    value: 1.0,
                    confirm: true,
                },
            );
            n
        };
        let nav = |id: &str, target: &str| HmiNode {
            id: id.into(),
            kind: HmiNodeKind::Nav {
                label: id.into(),
                target: target.into(),
            },
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            bind: BTreeMap::new(),
            action: BTreeMap::new(),
        };
        if let HmiNodeKind::Group { children, .. } = &mut doc.root.kind {
            children.push(mk_button("w_input", "sensor_in"));
            children.push(mk_button("w_local", "valve_cmd"));
            children.push(nav("n_ok", "detail"));
            children.push(nav("n_dangling", "no_such_screen"));
        }

        let issues = check_hmi_doc(&store, &doc).unwrap();
        let hits = |frag: &str| -> Vec<&str> {
            issues
                .iter()
                .filter(|i| i.message.contains(frag))
                .map(|i| i.node_id.as_deref().unwrap_or(""))
                .collect()
        };
        // Only the input-direction write and the dangling target warn.
        assert_eq!(hits("declared as an input"), vec!["w_input"]);
        assert_eq!(hits("is not a screen"), vec!["n_dangling"]);
        assert!(issues.iter().all(|i| i.severity == "warning"), "{issues:?}");
    }

    #[test]
    fn generate_synthesizes_process_flow_with_pipes_and_dynamic_height() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        std::fs::write(
            dir.path().join("p/pous/tank_ctrl.st"),
            "PROGRAM tank_ctrl\nVAR\n  inlet_pump_cmd : BOOL;\n  inlet_pump_fb : BOOL;\n  agitator_on : BOOL;\n  tank_level : REAL;\n  tank_level_sp : REAL;\n  temp_c : REAL;\n  temp_sp : REAL;\n  outlet_valve : BOOL;\n  level_hh : BOOL;\n  auto_cmd : BOOL;\nEND_VAR\ntank_level := tank_level_sp;\nEND_PROGRAM\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("p/alarms.toml"),
            "[[alarms]]\nid = \"level_high\"\nvariable = \"tank_level\"\ncondition = \"gt\"\nlimit = 90.0\nseverity = \"critical\"\nmessage = \"Tank level high\"\n",
        )
        .unwrap();

        let doc = build_generated(&store, "Tank Overview").unwrap();
        assert_eq!(structural_errors(&validate_hmi(&doc)), None);
        let HmiNodeKind::Group { children, .. } = &doc.root.kind else {
            panic!("root must be group");
        };

        // Process flow mimic synthesized: pump -> tank -> valve connected by polyline pipes!
        assert!(
            children
                .iter()
                .any(|n| matches!(&n.kind, HmiNodeKind::Symbol { symbol, .. } if symbol == "pump")),
            "expected pump symbol in process flow"
        );
        assert!(
            children
                .iter()
                .any(|n| matches!(&n.kind, HmiNodeKind::Symbol { symbol, .. } if symbol == "tank")),
            "expected tank symbol in process flow"
        );
        assert!(
            children.iter().any(
                |n| matches!(&n.kind, HmiNodeKind::Symbol { symbol, .. } if symbol == "valve")
            ),
            "expected valve symbol in process flow"
        );
        assert!(
            children.iter().any(|n| matches!(
                &n.kind,
                HmiNodeKind::Shape {
                    shape: project::HmiShapeKind::Polyline,
                    ..
                }
            ) && n.bind.contains_key("flow")),
            "expected animated flow-bound polyline pipe connecting stages"
        );
        assert!(
            children.iter().any(
                |n| matches!(&n.kind, HmiNodeKind::Symbol { symbol, .. } if symbol == "analog")
                    && n.bind.contains_key("sp")
            ),
            "expected ISA-101 moving analog indicator with paired setpoint"
        );
        assert!(
            children
                .iter()
                .any(|n| matches!(&n.kind, HmiNodeKind::Alarmlist { .. })),
            "expected alarmlist when alarms.toml has definitions"
        );

        // Paired `inlet_pump_cmd` + `inlet_pump_fb` collapse to ONE pump symbol.
        let pump_count = children
            .iter()
            .filter(|n| matches!(&n.kind, HmiNodeKind::Symbol { symbol, .. } if symbol == "pump"))
            .count();
        assert_eq!(
            pump_count, 1,
            "expected cmd+fb pair to deduplicate to 1 pump"
        );

        // All flow equipment stays inside `card_process_flow` and never overlaps siblings.
        let card = children
            .iter()
            .find(|n| n.id == "card_process_flow")
            .expect("card_process_flow");
        let flow_items: Vec<&HmiNode> = children
            .iter()
            .filter(|n| n.id.starts_with("flow_"))
            .collect();
        for a in &flow_items {
            assert!(
                a.x >= card.x
                    && a.y >= card.y
                    && a.x + a.w <= card.x + card.w
                    && a.y + a.h <= card.y + card.h,
                "flow node {} ({},{},{}x{}) escapes card ({},{},{}x{})",
                a.id,
                a.x,
                a.y,
                a.w,
                a.h,
                card.x,
                card.y,
                card.w,
                card.h
            );
        }
        for i in 0..flow_items.len() {
            for j in (i + 1)..flow_items.len() {
                let (a, b) = (flow_items[i], flow_items[j]);
                let overlaps =
                    a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y;
                assert!(!overlaps, "flow nodes {} and {} overlap!", a.id, b.id);
            }
        }

        // Every node stays strictly within the declared grid bounds (zero overflow!).
        for n in children {
            assert!(
                n.x >= 0 && n.x + n.w <= doc.grid.w as i32,
                "node {} overflows width: x={}, w={}, grid.w={}",
                n.id,
                n.x,
                n.w,
                doc.grid.w
            );
            assert!(
                n.y >= 0 && n.y + n.h <= doc.grid.h as i32,
                "node {} overflows height: y={}, h={}, grid.h={}",
                n.id,
                n.y,
                n.h,
                doc.grid.h
            );
        }
    }
}
