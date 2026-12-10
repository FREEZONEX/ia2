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
use std::collections::BTreeMap;

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use project::{
    apply_hmi_ops, hmi_nav_targets, hmi_variables, hmi_write_variables, validate_hmi, HmiAction,
    HmiBinding, HmiDoc, HmiIssue, HmiNode, HmiNodeKind, HmiOp, HmiSeries, ProjectStore, StoreError,
};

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
        for v in pou_gen_vars_from_source(&pou.source, pou.language) {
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
            "Vertical vessel with dished heads; 0-100 product level in the muted process tone, quarter ticks, alarm outline + badge on `alarm`.",
            &["value", "alarm", "color"],
            &["label: string", "unit: string (default %)", "color: string (product color/token)"],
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
            &["label: string"],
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
            "Moving analog indicator — vertical scale with the normal band, a live pointer and a hollow setpoint marker; outside the band the pointer turns alarm-coloured with a badge (ISA-101's preferred analog display).",
            &["value", "sp"],
            &[
                "min: number (default 0)",
                "max: number (default 100)",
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

/// Build a first-pass screen from project truth: alarmbar on top, one
/// section per POU file, BOOLs as indicators, numerics as value readouts,
/// `*_sp`-named numerics as setpoint inputs, plus one trend over the first
/// two numerics. Deterministic on purpose — same project, same screen —
/// so it is a baseline the creative pass edits via /ops, not a competitor
/// to it.
pub async fn generate_hmi(
    State(state): State<AppState>,
    project: ProjectName,
    AxumPath(path): AxumPath<String>,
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

fn is_alarmish(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with("_hh")
        || n.ends_with("_ll")
        || n.ends_with("_alm")
        || n.ends_with("_trip")
        || n.contains("fault")
        || n.contains("alarm")
}

fn is_setpointish(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with("_sp") || n.contains("setpoint")
}

fn numericish(type_name: &str) -> bool {
    matches!(
        type_name.to_ascii_uppercase().as_str(),
        "INT"
            | "DINT"
            | "SINT"
            | "LINT"
            | "UINT"
            | "UDINT"
            | "USINT"
            | "ULINT"
            | "REAL"
            | "LREAL"
            | "WORD"
            | "DWORD"
            | "TIME"
    )
}

/// A variable fact for generation, normalised across languages.
struct GenVar {
    name: String,
    type_name: String,
    direction: String,
}

/// Variables of one POU file regardless of language: ST goes through the
/// bridge's AST extraction; graphical POUs carry their variable table in
/// the JSON document itself.
fn pou_gen_vars(store: &ProjectStore, pou_path: &str) -> Vec<GenVar> {
    let Ok(source) = store.read_pou_source(pou_path) else {
        return Vec::new();
    };
    let lang = store
        .pou_file_language(pou_path)
        .unwrap_or(project::PouLanguage::St);
    pou_gen_vars_from_source(&source, lang)
}

fn pou_gen_vars_from_source(source: &str, lang: project::PouLanguage) -> Vec<GenVar> {
    let from_ld = |vars: &[project::LdVariable]| {
        vars.iter()
            .map(|v| GenVar {
                name: v.name.clone(),
                type_name: v.type_name.clone(),
                direction: match v.section {
                    project::LdVarSection::Input => "input".into(),
                    project::LdVarSection::Output => "output".into(),
                    project::LdVarSection::Internal => "local".into(),
                },
            })
            .collect()
    };
    match lang {
        project::PouLanguage::St => ironplc_bridge::extract_variables(source)
            .into_iter()
            .map(|v| GenVar {
                name: v.name,
                type_name: v.type_name,
                direction: v.direction,
            })
            .collect(),
        project::PouLanguage::Ld => serde_json::from_str::<project::LdProgram>(source)
            .map(|p| from_ld(&p.variables))
            .unwrap_or_default(),
        project::PouLanguage::Fbd => serde_json::from_str::<project::FbdProgram>(source)
            .map(|p| from_ld(&p.variables))
            .unwrap_or_default(),
        project::PouLanguage::Sfc => serde_json::from_str::<project::SfcProgram>(source)
            .map(|p| from_ld(&p.variables))
            .unwrap_or_default(),
    }
}

/// The applications one POU file answers to, lowercased: the PROGRAM
/// names it declares plus every tasks.toml instance of those PROGRAMs.
/// `Mapping.application` names a PROGRAM instance (case-insensitive —
/// the same routing the runtime applies), and instance == PROGRAM name
/// in the common single-instance layout, so both spellings resolve.
fn pou_applications(store: &ProjectStore, pou_path: &str, tasks: &project::Tasks) -> Vec<String> {
    let Ok(source) = store.read_pou_source(pou_path) else {
        return Vec::new();
    };
    let lang = store
        .pou_file_language(pou_path)
        .unwrap_or(project::PouLanguage::St);
    let programs: Vec<String> = ironplc_bridge::extract_pou_declarations(&source, lang)
        .into_iter()
        .filter(|d| d.type_ == project::PouType::Program)
        .map(|d| d.name.to_ascii_lowercase())
        .collect();
    let mut apps = programs.clone();
    for pi in &tasks.programs {
        if programs.iter().any(|p| p.eq_ignore_ascii_case(&pi.program)) {
            apps.push(pi.instance.to_ascii_lowercase());
        }
    }
    apps.sort();
    apps.dedup();
    apps
}

fn is_commandish_bool(name: &str, direction: &str) -> bool {
    if direction == "input" || is_alarmish(name) {
        return false;
    }
    let n = name.to_ascii_lowercase();
    n.ends_with("_cmd")
        || n.ends_with("_en")
        || n.ends_with("_enable")
        || n.starts_with("cmd_")
        || n.starts_with("start")
        || n.starts_with("stop")
        || n.starts_with("auto")
        || n.starts_with("manual")
        || n.starts_with("reset")
}

#[derive(Clone)]
struct EquipCandidate {
    /// Bound variable name (qualified `app.var` when shared across POUs, bare otherwise).
    bind_var: String,
    raw_name: String,
    label: String,
    unit: Option<String>,
    symbol: &'static str,
    /// 0 = supply/inlet, 1 = vessel/core process, 2 = discharge/outlet
    stage: usize,
    bind_key: &'static str,
    alarm_var: Option<String>,
    /// True if this node drives flow (pump/valve/motor) so downstream pipes can bind to it.
    drives_flow: bool,
}

#[derive(Clone)]
struct AnalogKpiCandidate {
    bind_var: String,
    sp_var: Option<String>,
    label: String,
    unit: Option<String>,
    min: f64,
    max: f64,
}

fn classify_equipment(
    raw_name: &str,
    type_name: &str,
    direction: &str,
) -> Option<(&'static str, usize, &'static str, bool)> {
    let n = raw_name.to_ascii_lowercase();
    let upper = type_name.to_ascii_uppercase();
    let is_bool = upper.starts_with("BOOL");
    let is_num = numericish(type_name);

    if is_alarmish(raw_name) || is_setpointish(raw_name) || direction == "fb_instance" {
        return None;
    }
    // Skip PID tuning constants & internal timers.
    if n.ends_with("_kp")
        || n.ends_with("_ki")
        || n.ends_with("_kd")
        || n.ends_with("_min")
        || n.ends_with("_max")
        || n.starts_with("__")
    {
        return None;
    }

    let is_inlet = n.contains("inlet")
        || n.contains("feed")
        || n.contains("supply")
        || n.contains("fill")
        || n.contains("intake")
        || n.contains("charge")
        || n.contains("raw")
        || n.contains("in_");
    let is_outlet = n.contains("outlet")
        || n.contains("drain")
        || n.contains("discharge")
        || n.contains("exhaust")
        || n.contains("return")
        || n.contains("out_")
        || n.ends_with("_out");

    // Numeric vessel / tank level -> center stage tank symbol
    if is_num
        && (n.contains("level")
            || n.contains("tank")
            || n.contains("vessel")
            || n.contains("sump")
            || n.contains("drum")
            || n.contains("silo"))
        && !n.contains("valve")
        && !n.contains("pump")
        && !n.contains("cmd")
        && !n.contains("mv")
    {
        return Some(("tank", 1, "value", false));
    }

    if is_bool {
        if n.contains("pump") || n.starts_with("p_") || n.starts_with("pmp") {
            let stage = if is_outlet { 2 } else { 0 };
            return Some(("pump", stage, "running", true));
        }
        if n.contains("valve")
            || n.starts_with("yv")
            || n.starts_with("xv")
            || n.contains("solenoid")
        {
            let stage = if is_outlet && !is_inlet {
                2
            } else if is_inlet {
                0
            } else {
                2
            };
            return Some(("valve", stage, "open", true));
        }
        if n.contains("fan") || n.contains("blower") {
            let stage = if is_inlet { 0 } else { 2 };
            return Some(("fan", stage, "running", true));
        }
        if n.contains("conveyor") || n.contains("belt") {
            return Some(("conveyor", 2, "running", true));
        }
        if n.contains("motor")
            || n.contains("mixer")
            || n.contains("agitator")
            || n.contains("drive")
        {
            let stage = if n.contains("mixer") || n.contains("agitator") {
                1
            } else if is_inlet {
                0
            } else {
                2
            };
            return Some(("motor", stage, "running", true));
        }
    }
    None
}

fn find_paired_setpoint(raw_name: &str, all_vars: &[(String, String)]) -> Option<String> {
    let lower = raw_name.to_ascii_lowercase();
    let direct = format!("{lower}_sp");
    if let Some((bind, _)) = all_vars
        .iter()
        .find(|(_, raw)| raw.to_ascii_lowercase() == direct)
    {
        return Some(bind.clone());
    }
    // Strip common PV and engineering-unit suffixes (e.g. `temp_c` -> `temp_sp`, `level_pct` -> `level_sp`).
    for suffix in [
        "_pv", "_fb", "_act", "_meas", "_val", "_pct", "_c", "_f", "_k", "_bar", "_psi", "_rpm",
        "_hz", "_mm", "_lpm", "_m3h", "_deg",
    ] {
        if let Some(stem) = lower.strip_suffix(suffix) {
            let candidate = format!("{stem}_sp");
            if let Some((bind, _)) = all_vars
                .iter()
                .find(|(_, raw)| raw.to_ascii_lowercase() == candidate)
            {
                return Some(bind.clone());
            }
        }
    }
    None
}

fn equipment_stem(raw_name: &str) -> String {
    let lower = raw_name.to_ascii_lowercase();
    for suffix in [
        "_running", "_closed", "_enable", "_cmd", "_fb", "_run", "_open", "_on", "_en", "_out",
    ] {
        if let Some(stem) = lower.strip_suffix(suffix) {
            if !stem.is_empty() {
                return stem.to_string();
            }
        }
    }
    lower
}

fn build_generated(store: &ProjectStore, title: &str) -> Result<HmiDoc, ApiError> {
    const GRID_W: i32 = 1280;
    const PAD: i32 = 24;
    const INNER_W: i32 = GRID_W - 2 * PAD; // 1232
    const COLS: usize = 3;
    const COL_GAP: i32 = 22;
    // 24 + 3*396 + 2*22 + 24 = 1280 exact — zero right-edge overflow.
    const COL_W: i32 = (INNER_W - (COLS as i32 - 1) * COL_GAP) / COLS as i32; // 396
    const CARD_PAD: i32 = 16;
    const ROW_W: i32 = COL_W - 2 * CARD_PAD; // 364
    const ROW_H: i32 = 34;
    const SECTION_HEAD: i32 = 30;

    let mut doc = project::hmi::empty_hmi(title);
    let mut children: Vec<HmiNode> = Vec::new();

    let mk = |id: String, kind: HmiNodeKind, x: i32, y: i32, w: i32, h: i32| HmiNode {
        id,
        kind,
        x,
        y,
        w,
        h,
        bind: BTreeMap::new(),
        action: BTreeMap::new(),
    };

    let card_props = || {
        BTreeMap::from([
            (
                "fill".to_string(),
                serde_json::Value::String("var(--hmi-surface)".into()),
            ),
            (
                "stroke".to_string(),
                serde_json::Value::String("var(--hmi-faint)".into()),
            ),
            ("stroke_width".to_string(), serde_json::json!(1)),
            ("rx".to_string(), serde_json::json!(10)),
        ])
    };

    let mut used_ids = std::collections::HashSet::new();
    let mut unique_id = move |base: String| -> String {
        if used_ids.insert(base.clone()) {
            return base;
        }
        let mut n = 2;
        loop {
            let candidate = format!("{base}_{n}");
            if used_ids.insert(candidate.clone()) {
                return candidate;
            }
            n += 1;
        }
    };

    // ---- Zone 1: Top Alarm Bar ---------------------------------------
    children.push(mk(
        unique_id("alarms".into()),
        HmiNodeKind::Alarmbar {},
        PAD,
        16,
        INNER_W,
        32,
    ));

    // Read iomap + schedule once up front.
    let iomap = store.read_iomap().unwrap_or_default();
    let mut var_meta: std::collections::HashMap<(String, String), &project::Mapping> =
        std::collections::HashMap::new();
    for m in &iomap.mappings {
        var_meta
            .entry((m.application.to_ascii_lowercase(), m.variable.clone()))
            .or_insert(m);
    }
    let gen_tasks = store.read_tasks().ok().flatten().unwrap_or_default();
    let lookup_meta = |apps: &[String], name: &str| -> Option<&project::Mapping> {
        apps.iter()
            .find_map(|app| var_meta.get(&(app.clone(), name.to_string())).copied())
            .or_else(|| var_meta.get(&(String::new(), name.to_string())).copied())
    };

    // Collect non-lib POUs first so we can synthesize a true Process Flow Mimic
    // before laying out the POU/device operator cards below it.
    struct PouSnapshot {
        pou_path: String,
        apps: Vec<String>,
        vars: Vec<GenVar>,
    }
    let mut pous = Vec::new();
    let mut var_types: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut var_pou_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for pou_path in store.list_pou_paths()? {
        if pou_path.starts_with("lib/") {
            continue;
        }
        let vars = pou_gen_vars(store, &pou_path);
        if vars.is_empty() {
            continue;
        }
        let apps = pou_applications(store, &pou_path, &gen_tasks);
        for v in &vars {
            var_types.insert(v.name.clone(), v.type_name.clone());
            *var_pou_counts.entry(v.name.clone()).or_insert(0) += 1;
        }
        pous.push(PouSnapshot {
            pou_path,
            apps,
            vars,
        });
    }

    // Helper: pick a bind spelling that never trips ambiguous bare-name warnings.
    let bind_spelling = |apps: &[String], var_name: &str| -> String {
        let shared = var_pou_counts.get(var_name).copied().unwrap_or(0) > 1;
        if shared {
            if let Some(app) = apps.first() {
                return format!("{app}.{var_name}");
            }
        }
        var_name.to_string()
    };

    // ---- Zone 2: Process Flow Mimic Card -----------------------------
    let mut equip_candidates: Vec<EquipCandidate> = Vec::new();
    let mut analog_kpis: Vec<AnalogKpiCandidate> = Vec::new();
    let mut all_bool_alarms: Vec<(String, String)> = Vec::new();
    let mut all_var_pairs: Vec<(String, String)> = Vec::new();

    for p in &pous {
        for v in &p.vars {
            if v.direction == "fb_instance" {
                continue;
            }
            let b = bind_spelling(&p.apps, &v.name);
            all_var_pairs.push((b.clone(), v.name.clone()));
            if v.type_name.to_ascii_uppercase().starts_with("BOOL") && is_alarmish(&v.name) {
                all_bool_alarms.push((b, v.name.clone()));
            }
        }
    }

    let mut seen_equip: std::collections::HashMap<(usize, &'static str, String), usize> =
        std::collections::HashMap::new();
    let mut seen_kpi = std::collections::HashSet::new();
    for p in &pous {
        for v in &p.vars {
            if v.direction == "fb_instance" {
                continue;
            }
            let bind_var = bind_spelling(&p.apps, &v.name);
            let meta = lookup_meta(&p.apps, &v.name);
            let label = meta
                .and_then(|m| m.description.clone())
                .unwrap_or_else(|| v.name.clone());
            let unit = meta.and_then(|m| m.unit.clone());

            if let Some((symbol, stage, bind_key, drives_flow)) =
                classify_equipment(&v.name, &v.type_name, &v.direction)
            {
                let stem = equipment_stem(&v.name);
                let dedup_key = (stage, symbol, stem.clone());
                let is_feedback = v.name.to_ascii_lowercase().ends_with("_fb")
                    || v.name.to_ascii_lowercase().ends_with("_run")
                    || v.name.to_ascii_lowercase().ends_with("_running")
                    || v.name.to_ascii_lowercase().ends_with("_open");
                if let Some(&existing_idx) = seen_equip.get(&dedup_key) {
                    // Collapse paired `*_cmd` + `*_fb` variables onto a single physical
                    // equipment icon, preferring feedback for displayed state while keeping
                    // any richer iomap description.
                    if is_feedback {
                        equip_candidates[existing_idx].bind_var = bind_var.clone();
                        equip_candidates[existing_idx].raw_name = v.name.clone();
                    }
                    if meta.and_then(|m| m.description.as_ref()).is_some() {
                        equip_candidates[existing_idx].label = label.clone();
                    }
                } else {
                    // Pair a vessel/equipment with a matching alarm boolean if present.
                    let alarm_stem = v
                        .name
                        .to_ascii_lowercase()
                        .replace("_level", "")
                        .replace("_pct", "")
                        .replace("_cmd", "")
                        .replace("_run", "");
                    let alarm_var = all_bool_alarms
                        .iter()
                        .find(|(_, raw)| {
                            let r = raw.to_ascii_lowercase();
                            (!alarm_stem.is_empty() && r.contains(&alarm_stem))
                                || (symbol == "tank" && (r.contains("level") || r.ends_with("_hh")))
                        })
                        .map(|(b, _)| b.clone());
                    let idx = equip_candidates.len();
                    seen_equip.insert(dedup_key, idx);
                    equip_candidates.push(EquipCandidate {
                        bind_var: bind_var.clone(),
                        raw_name: v.name.clone(),
                        label: label.clone(),
                        unit: unit.clone(),
                        symbol,
                        stage,
                        bind_key,
                        alarm_var,
                        drives_flow,
                    });
                }
            }

            // Detect closed-loop / bounded analog KPI variables for ISA-101 moving indicators.
            if numericish(&v.type_name) && !is_setpointish(&v.name) && !is_alarmish(&v.name) {
                let sp_var = find_paired_setpoint(&v.name, &all_var_pairs);
                let has_bounds =
                    meta.and_then(|m| m.min).is_some() && meta.and_then(|m| m.max).is_some();
                if (sp_var.is_some() || has_bounds) && seen_kpi.insert(bind_var.clone()) {
                    let min = meta.and_then(|m| m.min).unwrap_or(0.0);
                    let max = meta
                        .and_then(|m| m.max)
                        .filter(|&mx| mx > min)
                        .unwrap_or(min + 100.0);
                    analog_kpis.push(AnalogKpiCandidate {
                        bind_var,
                        sp_var,
                        label,
                        unit,
                        min,
                        max,
                    });
                }
            }
        }
    }

    let mut content_top = 64;
    if !equip_candidates.is_empty() || !analog_kpis.is_empty() {
        let flow_y = content_top;
        // Partition equipment into up to 3 left-to-right flow stages (cap 2 per stage).
        let mut stages: [Vec<&EquipCandidate>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for eq in &equip_candidates {
            if stages[eq.stage].len() < 2 {
                stages[eq.stage].push(eq);
            }
        }
        let active_stages: Vec<(usize, &Vec<&EquipCandidate>)> = stages
            .iter()
            .enumerate()
            .filter(|(_, list)| !list.is_empty())
            .collect();

        let equip_dims = |symbol: &str, stacked: bool| -> (i32, i32) {
            match symbol {
                "tank" => (124, if stacked { 142 } else { 168 }),
                "conveyor" => (160, 48),
                "valve" => (92, 66),
                _ => (96, 72),
            }
        };
        const STAGE_V_GAP: i32 = 16;
        let max_stage_h = active_stages
            .iter()
            .map(|(_, items)| {
                let stacked = items.len() > 1;
                let sum_h: i32 = items
                    .iter()
                    .map(|eq| equip_dims(eq.symbol, stacked).1)
                    .sum();
                sum_h + STAGE_V_GAP * (items.len().saturating_sub(1) as i32)
            })
            .max()
            .unwrap_or(0);
        // Header (44px) + vertical padding (20px top/bottom) around the tallest stage or KPI row.
        let flow_h: i32 = (max_stage_h.max(196) + 64).max(256);

        // Card frame behind the Process Flow mimic
        children.push(mk(
            unique_id("card_process_flow".into()),
            HmiNodeKind::Shape {
                shape: project::HmiShapeKind::Rect,
                points: vec![],
                props: card_props(),
            },
            PAD,
            flow_y,
            INNER_W,
            flow_h,
        ));
        children.push(mk(
            unique_id("hdr_process_flow".into()),
            HmiNodeKind::Text {
                text: if equip_candidates.is_empty() {
                    "PROCESS OVERVIEW".into()
                } else {
                    "PROCESS FLOW".into()
                },
                style: project::HmiTextStyle::Section,
                props: BTreeMap::new(),
            },
            PAD + CARD_PAD,
            flow_y + 14,
            320,
            20,
        ));

        let kpis_to_show: Vec<&AnalogKpiCandidate> = analog_kpis.iter().take(3).collect();
        let has_kpis = !kpis_to_show.is_empty();
        let kpi_zone_w = if has_kpis {
            (kpis_to_show.len() as i32) * 116 + 24
        } else {
            0
        };
        let mimic_left = PAD + 28;
        let mimic_right = PAD + INNER_W - kpi_zone_w - 28;
        let mimic_w = (mimic_right - mimic_left).max(200);
        let body_top = flow_y + 44;
        let body_h = flow_h - 60;
        let mimic_cy = body_top + body_h / 2;

        // Track rendered anchors (cy, left_x, right_x, flow_var) per stage so orthogonal
        // animated pipes connect equipment cleanly left-to-right!
        struct PlacedEquip {
            cy: i32,
            left_x: i32,
            right_x: i32,
            flow_var: Option<String>,
        }
        let mut placed_stages: Vec<Vec<PlacedEquip>> = Vec::new();
        let mut pipe_nodes: Vec<HmiNode> = Vec::new();
        let mut equip_nodes: Vec<HmiNode> = Vec::new();

        let stage_count = active_stages.len().max(1) as i32;
        for (s_idx, (_, items)) in active_stages.iter().enumerate() {
            let stage_cx = if stage_count == 1 {
                mimic_left + mimic_w / 2
            } else {
                mimic_left + 76 + (s_idx as i32) * (mimic_w - 152) / (stage_count - 1)
            };
            let stacked = items.len() > 1;
            let dims: Vec<(i32, i32)> = items
                .iter()
                .map(|eq| equip_dims(eq.symbol, stacked))
                .collect();
            let total_h: i32 = dims.iter().map(|(_, h)| *h).sum::<i32>()
                + STAGE_V_GAP * (items.len().saturating_sub(1) as i32);
            let mut cursor_y = mimic_cy - total_h / 2;
            let mut placed_in_stage = Vec::new();
            for (i_idx, eq) in items.iter().enumerate() {
                let (ew, eh) = dims[i_idx];
                let ey = cursor_y;
                let cy = ey + eh / 2;
                cursor_y += eh + STAGE_V_GAP;
                let ex = stage_cx - ew / 2;

                let mut props = BTreeMap::new();
                props.insert(
                    "label".to_string(),
                    serde_json::Value::String(eq.label.clone()),
                );
                if let Some(u) = &eq.unit {
                    props.insert("unit".to_string(), serde_json::Value::String(u.clone()));
                }
                let mut node = mk(
                    unique_id(format!(
                        "flow_{}_{}",
                        eq.symbol,
                        eq.raw_name.to_ascii_lowercase()
                    )),
                    HmiNodeKind::Symbol {
                        symbol: eq.symbol.into(),
                        props,
                    },
                    ex,
                    ey,
                    ew,
                    eh,
                );
                node.bind
                    .insert(eq.bind_key.into(), HmiBinding::Var(eq.bind_var.clone()));
                if let Some(alm) = &eq.alarm_var {
                    let alm_key = if eq.symbol == "tank" {
                        "alarm"
                    } else {
                        "fault"
                    };
                    node.bind
                        .insert(alm_key.into(), HmiBinding::Var(alm.clone()));
                }
                equip_nodes.push(node);
                placed_in_stage.push(PlacedEquip {
                    cy,
                    left_x: ex,
                    right_x: ex + ew,
                    flow_var: eq.drives_flow.then(|| eq.bind_var.clone()),
                });
            }
            placed_stages.push(placed_in_stage);
        }

        // Connect adjacent stages with crisp rounded orthogonal animated pipes!
        for pair in placed_stages.windows(2) {
            let left_stage = &pair[0];
            let right_stage = &pair[1];
            for (li, src) in left_stage.iter().enumerate() {
                for (ri, dst) in right_stage.iter().enumerate() {
                    // Connect 1:1 when counts match, or fan-in/fan-out cleanly.
                    if left_stage.len() == right_stage.len() && li != ri {
                        continue;
                    }
                    let x0 = src.right_x + 4;
                    let y0 = src.cy;
                    let x1 = dst.left_x - 4;
                    let y1 = dst.cy;
                    if x1 <= x0 + 8 {
                        continue;
                    }
                    const PIPE_PAD_Y: i32 = 8;
                    let bx = x0.min(x1);
                    let by = y0.min(y1) - PIPE_PAD_Y;
                    let bw = (x1 - x0).abs().max(8);
                    let bh = (y1 - y0).abs() + 2 * PIPE_PAD_Y;
                    let mid = (x1 - x0) / 2;
                    let pts = if (y1 - y0).abs() <= 2 {
                        vec![[0, bh / 2], [bw, bh / 2]]
                    } else {
                        vec![[0, y0 - by], [mid, y0 - by], [mid, y1 - by], [bw, y1 - by]]
                    };
                    let mut p_props = BTreeMap::new();
                    p_props.insert(
                        "stroke".to_string(),
                        serde_json::Value::String("var(--hmi-line)".into()),
                    );
                    p_props.insert("stroke_width".to_string(), serde_json::json!(4));
                    p_props.insert("radius".to_string(), serde_json::json!(8));
                    p_props.insert("arrow".to_string(), serde_json::json!(true));
                    p_props.insert("casing".to_string(), serde_json::json!(true));

                    let mut pipe = mk(
                        unique_id(format!("pipe_{li}_{ri}")),
                        HmiNodeKind::Shape {
                            shape: project::HmiShapeKind::Polyline,
                            points: pts,
                            props: p_props,
                        },
                        bx,
                        by,
                        bw,
                        bh,
                    );
                    if let Some(fv) = src.flow_var.as_ref().or(dst.flow_var.as_ref()) {
                        pipe.bind.insert("flow".into(), HmiBinding::Var(fv.clone()));
                    }
                    pipe_nodes.push(pipe);
                }
            }
        }

        // Draw pipes before equipment symbols so equipment cleanly caps pipe endpoints.
        children.extend(pipe_nodes);
        children.extend(equip_nodes);

        // Right-hand ISA-101 moving analog indicators (PV + SP) inside the overview card.
        if has_kpis {
            let kpi_start_x = if equip_candidates.is_empty() {
                PAD + 36
            } else {
                mimic_right + 12
            };
            if !equip_candidates.is_empty() {
                // Quiet vertical divider between flow mimic and KPI meters.
                children.push(mk(
                    unique_id("div_flow_kpi".into()),
                    HmiNodeKind::Shape {
                        shape: project::HmiShapeKind::Line,
                        points: vec![[0, 0], [0, flow_h - 44]],
                        props: BTreeMap::from([
                            (
                                "stroke".to_string(),
                                serde_json::Value::String("var(--hmi-faint)".into()),
                            ),
                            ("stroke_width".to_string(), serde_json::json!(1)),
                        ]),
                    },
                    mimic_right,
                    flow_y + 24,
                    4,
                    flow_h - 44,
                ));
            }
            let kpi_y = mimic_cy - 98;
            for (ki, kpi) in kpis_to_show.iter().enumerate() {
                let kx = kpi_start_x + (ki as i32) * 114;
                let span = kpi.max - kpi.min;
                let mut props = BTreeMap::new();
                props.insert("label".into(), serde_json::Value::String(kpi.label.clone()));
                if let Some(u) = &kpi.unit {
                    props.insert("unit".into(), serde_json::Value::String(u.clone()));
                }
                props.insert("min".into(), serde_json::json!(kpi.min));
                props.insert("max".into(), serde_json::json!(kpi.max));
                props.insert("lo".into(), serde_json::json!(kpi.min + span * 0.15));
                props.insert("hi".into(), serde_json::json!(kpi.min + span * 0.85));
                let mut node = mk(
                    unique_id(format!(
                        "kpi_{}",
                        kpi.bind_var.replace('.', "_").to_ascii_lowercase()
                    )),
                    HmiNodeKind::Symbol {
                        symbol: "analog".into(),
                        props,
                    },
                    kx,
                    kpi_y,
                    104,
                    196,
                );
                node.bind
                    .insert("value".into(), HmiBinding::Var(kpi.bind_var.clone()));
                if let Some(sp) = &kpi.sp_var {
                    node.bind.insert("sp".into(), HmiBinding::Var(sp.clone()));
                }
                children.push(node);
            }
        }

        content_top = flow_y + flow_h + 20;
    }

    // ---- Zone 3: Framed 3-Column POU & Device Control Cards ----------
    let mut col_bottom = [content_top; COLS];
    let mut trend_candidates: Vec<(String, Option<String>)> = Vec::new();
    let mut seen_trend = std::collections::HashSet::new();

    for p in &pous {
        let col = (0..COLS).min_by_key(|&c| col_bottom[c]).unwrap_or(0);
        let card_x = PAD + (col as i32) * (COL_W + COL_GAP);
        let card_y = col_bottom[col];
        let row_x = card_x + CARD_PAD;
        let slug = p.pou_path.replace('/', "_");

        let mut card_rows: Vec<HmiNode> = Vec::new();
        let mut y = card_y + CARD_PAD + SECTION_HEAD;

        for v in p.vars.iter().take(14) {
            if v.direction == "fb_instance" {
                continue;
            }
            let meta = lookup_meta(&p.apps, &v.name);
            let id = unique_id(format!("{}_{}", slug, v.name.to_ascii_lowercase()));
            let bind_var = bind_spelling(&p.apps, &v.name);
            let upper = v.type_name.to_ascii_uppercase();
            let node = if upper.starts_with("BOOL") {
                if is_commandish_bool(&v.name, &v.direction) {
                    let mut n = mk(
                        id,
                        HmiNodeKind::Symbol {
                            symbol: "switch".into(),
                            props: BTreeMap::from([(
                                "label".to_string(),
                                serde_json::Value::String(
                                    meta.and_then(|m| m.description.clone())
                                        .unwrap_or_else(|| v.name.clone()),
                                ),
                            )]),
                        },
                        row_x,
                        y,
                        ROW_W,
                        28,
                    );
                    n.bind
                        .insert("on".into(), HmiBinding::Var(bind_var.clone()));
                    n.action.insert(
                        "tap".into(),
                        HmiAction::Toggle {
                            variable: bind_var,
                            confirm: true,
                        },
                    );
                    n
                } else {
                    let mut n = mk(
                        id,
                        HmiNodeKind::Symbol {
                            symbol: "indicator".into(),
                            props: BTreeMap::from([(
                                "label".to_string(),
                                serde_json::Value::String(
                                    meta.and_then(|m| m.description.clone())
                                        .unwrap_or_else(|| v.name.clone()),
                                ),
                            )]),
                        },
                        row_x,
                        y,
                        ROW_W,
                        24,
                    );
                    let key = if is_alarmish(&v.name) { "alarm" } else { "on" };
                    n.bind.insert(key.into(), HmiBinding::Var(bind_var));
                    n
                }
            } else if numericish(&v.type_name) && is_setpointish(&v.name) {
                let mut n = mk(
                    id,
                    HmiNodeKind::Input {
                        label: Some(
                            meta.and_then(|m| m.description.clone())
                                .unwrap_or_else(|| v.name.clone()),
                        ),
                        unit: meta.and_then(|m| m.unit.clone()),
                    },
                    row_x,
                    y,
                    ROW_W,
                    28,
                );
                n.bind
                    .insert("value".into(), HmiBinding::Var(bind_var.clone()));
                n.action.insert(
                    "commit".into(),
                    HmiAction::SetValue {
                        variable: bind_var,
                        min: meta.and_then(|m| m.min),
                        max: meta.and_then(|m| m.max),
                        confirm: true,
                    },
                );
                n
            } else if numericish(&v.type_name) {
                if seen_trend.insert(bind_var.clone()) {
                    trend_candidates
                        .push((bind_var.clone(), meta.and_then(|m| m.description.clone())));
                }
                let mut n = mk(
                    id,
                    HmiNodeKind::Value {
                        label: Some(
                            meta.and_then(|m| m.description.clone())
                                .unwrap_or_else(|| v.name.clone()),
                        ),
                        unit: meta.and_then(|m| m.unit.clone()),
                    },
                    row_x,
                    y,
                    ROW_W,
                    24,
                );
                n.bind.insert("value".into(), HmiBinding::Var(bind_var));
                n
            } else {
                continue;
            };
            card_rows.push(node);
            y += ROW_H;
        }

        if card_rows.is_empty() {
            continue;
        }
        let card_h = (y - card_y) + 8;
        children.push(mk(
            unique_id(format!("card_{slug}")),
            HmiNodeKind::Shape {
                shape: project::HmiShapeKind::Rect,
                points: vec![],
                props: card_props(),
            },
            card_x,
            card_y,
            COL_W,
            card_h,
        ));
        children.push(mk(
            unique_id(format!("sec_{slug}")),
            HmiNodeKind::Text {
                text: p.pou_path.clone(),
                style: project::HmiTextStyle::Section,
                props: BTreeMap::new(),
            },
            row_x,
            card_y + CARD_PAD,
            ROW_W,
            20,
        ));
        children.extend(card_rows);
        col_bottom[col] = card_y + card_h + 20;
    }

    // Device I/O cards (iomap-backed) in the same 3-column framed grid.
    if !iomap.mappings.is_empty() {
        for dev in store.list_devices()? {
            let mapped: Vec<&project::Mapping> = iomap
                .mappings
                .iter()
                .filter(|m| m.device == dev.name)
                .collect();
            if mapped.is_empty() {
                continue;
            }
            let col = (0..COLS).min_by_key(|&c| col_bottom[c]).unwrap_or(0);
            let card_x = PAD + (col as i32) * (COL_W + COL_GAP);
            let card_y = col_bottom[col];
            let row_x = card_x + CARD_PAD;
            let proto = format!("{:?}", dev.config.protocol()).to_lowercase();

            let mut dev_rows: Vec<HmiNode> = Vec::new();
            let mut y = card_y + CARD_PAD + SECTION_HEAD;
            for m in mapped.iter().take(14) {
                let id = unique_id(format!(
                    "dev_{}_{}",
                    dev.name,
                    m.variable.to_ascii_lowercase()
                ));
                let bind_name = format!("{}.{}", m.application, m.variable);
                let is_bool = var_types
                    .get(&m.variable)
                    .map(|t| t.to_ascii_uppercase().starts_with("BOOL"))
                    .unwrap_or(false);
                let node = if is_bool {
                    let mut n = mk(
                        id,
                        HmiNodeKind::Symbol {
                            symbol: "indicator".into(),
                            props: BTreeMap::from([(
                                "label".to_string(),
                                serde_json::Value::String(
                                    m.description.clone().unwrap_or_else(|| m.variable.clone()),
                                ),
                            )]),
                        },
                        row_x,
                        y,
                        ROW_W,
                        24,
                    );
                    let key = if is_alarmish(&m.variable) {
                        "alarm"
                    } else {
                        "on"
                    };
                    n.bind.insert(key.into(), HmiBinding::Var(bind_name));
                    n
                } else {
                    let mut n = mk(
                        id,
                        HmiNodeKind::Value {
                            label: Some(
                                m.description.clone().unwrap_or_else(|| m.variable.clone()),
                            ),
                            unit: m.unit.clone(),
                        },
                        row_x,
                        y,
                        ROW_W,
                        24,
                    );
                    n.bind.insert("value".into(), HmiBinding::Var(bind_name));
                    n
                };
                dev_rows.push(node);
                y += ROW_H;
            }
            let card_h = (y - card_y) + 8;
            children.push(mk(
                unique_id(format!("card_dev_{}", dev.name)),
                HmiNodeKind::Shape {
                    shape: project::HmiShapeKind::Rect,
                    points: vec![],
                    props: card_props(),
                },
                card_x,
                card_y,
                COL_W,
                card_h,
            ));
            children.push(mk(
                unique_id(format!("sec_dev_{}", dev.name)),
                HmiNodeKind::Text {
                    text: format!("{} · {proto}", dev.name),
                    style: project::HmiTextStyle::Section,
                    props: BTreeMap::new(),
                },
                row_x,
                card_y + CARD_PAD,
                ROW_W,
                20,
            ));
            children.extend(dev_rows);
            col_bottom[col] = card_y + card_h + 20;
        }
    }

    // ---- Zone 4: Bottom Telemetry & Alarm Dock (guaranteed non-overlapping) ---
    let mut dock_y = col_bottom.into_iter().max().unwrap_or(content_top);
    let has_alarms = store
        .read_alarms()
        .map(|cfg| !cfg.alarms.is_empty())
        .unwrap_or(false);
    let has_trend = !trend_candidates.is_empty();

    if has_trend && has_alarms {
        let trend_w = 760;
        let alm_w = INNER_W - trend_w - COL_GAP; // 450
        let series: Vec<HmiSeries> = trend_candidates
            .iter()
            .take(3)
            .map(|(v, lbl)| HmiSeries {
                variable: v.clone(),
                label: lbl.clone(),
            })
            .collect();
        children.push(mk(
            unique_id("trend_main".into()),
            HmiNodeKind::Trend {
                series,
                window_s: 300,
            },
            PAD,
            dock_y,
            trend_w,
            220,
        ));
        children.push(mk(
            unique_id("alarm_list".into()),
            HmiNodeKind::Alarmlist { max_rows: 8 },
            PAD + trend_w + COL_GAP,
            dock_y,
            alm_w,
            220,
        ));
        dock_y += 220 + 20;
    } else if has_trend {
        let series: Vec<HmiSeries> = trend_candidates
            .iter()
            .take(3)
            .map(|(v, lbl)| HmiSeries {
                variable: v.clone(),
                label: lbl.clone(),
            })
            .collect();
        children.push(mk(
            unique_id("trend_main".into()),
            HmiNodeKind::Trend {
                series,
                window_s: 300,
            },
            PAD,
            dock_y,
            INNER_W,
            220,
        ));
        dock_y += 220 + 20;
    } else if has_alarms {
        children.push(mk(
            unique_id("alarm_list".into()),
            HmiNodeKind::Alarmlist { max_rows: 8 },
            PAD,
            dock_y,
            INNER_W,
            200,
        ));
        dock_y += 200 + 20;
    }

    if let Ok((Some(op), _)) = store.read_operation_policy() {
        children.push(mk(
            unique_id(format!("op_{}", op.id)),
            HmiNodeKind::Operation { group: op.id },
            PAD,
            dock_y,
            INNER_W,
            260,
        ));
        dock_y += 260 + 20;
    }

    // Dynamically expand canvas height so nothing ever clips or overlaps.
    doc.grid.h = (dock_y + 4).max(800) as u32;
    if let HmiNodeKind::Group {
        children: root_children,
        ..
    } = &mut doc.root.kind
    {
        *root_children = children;
    }
    Ok(doc)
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
