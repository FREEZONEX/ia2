//! Check a buffer or a project and query declarations across files.

use super::{access, language_job, owned_store, ProjectName};
use crate::error::ApiError;
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::Json;
use ia2_engine::CheckDiagnostic;
use project::{PouLanguage, PouType};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Query parameters for `POST /api/check`. `language` defaults to ST
/// for back-compat with callers that don't know about LD yet (they POST
/// a plain text/plain body and get ST-mode behaviour).
#[derive(Debug, Default, Deserialize)]
pub struct CheckQuery {
    #[serde(default)]
    pub language: Option<String>,
    /// Store slug the checked buffer was loaded from (e.g.
    /// `lib/process-control/fb_pid`). Lets the project-aware check
    /// exclude the buffer's own on-disk copy from the analysis context
    /// so it doesn't double-declare its POUs.
    #[serde(default)]
    pub path: Option<String>,
}

impl CheckQuery {
    fn language(&self) -> PouLanguage {
        match self
            .language
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("ld") => PouLanguage::Ld,
            Some("fbd") => PouLanguage::Fbd,
            Some("sfc") => PouLanguage::Sfc,
            _ => PouLanguage::St,
        }
    }
}

/// Symbol extraction for the editor's hover / completion providers
/// and the `cs symbols` CLI subcommand. Takes the raw source on the
/// wire (so unsaved edits work) + a `language` query param identical
/// to `/api/check`.
///
/// Returns `[]` on parse failure — the front-end falls back to its
/// hard-coded keyword / FB-type lists.
pub async fn symbols(
    Query(q): Query<CheckQuery>,
    body: super::source::Source,
) -> Json<Vec<ia2_engine::VariableInfo>> {
    let language = q.language();
    let syms = language_job(move || ia2_engine::extract_symbols(&body, language))
        .await
        .unwrap_or_default();
    Json(syms)
}

pub async fn check(
    State(state): State<AppState>,
    project: ProjectName,
    Query(q): Query<CheckQuery>,
    body: super::source::Source,
) -> Json<Vec<CheckDiagnostic>> {
    let language = q.language();
    let store = match owned_store(&state, &project) {
        Ok(store) => Some(store),
        Err(ApiError::NoProject) if project.as_deref().is_none() => None,
        Err(_) => {
            return Json(vec![CheckDiagnostic::project(
                "PROJECT-READ",
                "The selected project is not open. The source was NOT checked.".into(),
            )])
        }
    };
    let cache = state.checks.clone();
    let diags =
        run_check(move || cache.check(store.as_ref(), &body, language, q.path.as_deref())).await;
    Json(diags)
}

/// `code` of the diagnostic `POST /api/check` returns when the compiler
/// panicked during the check: on the buffer or, with a project open, on
/// one of the sibling files parsed as its context (an internal compiler
/// bug, not necessarily a mistake in the program being edited).
pub const CHECK_PANIC_CODE: &str = "compiler-panic";

/// `code` of the diagnostic `POST /api/check` returns when the check task
/// was cancelled before it finished (the runtime is shutting down).
pub const CHECK_ABORTED_CODE: &str = "check-aborted";

/// Run one editor check on the blocking pool.
///
/// A check that did not finish is never reported as a clean file: the
/// editor and agents read `[]` as "verified, nothing wrong", so a compiler
/// panic must not
/// collapse into it. The panic becomes one error diagnostic instead, so
/// the squiggle says the source was NOT checked, and the panic message
/// goes to the server log.
async fn run_check<F>(check: F) -> Vec<CheckDiagnostic>
where
    F: FnOnce() -> Vec<CheckDiagnostic> + Send + 'static,
{
    match language_job(check).await {
        Ok(diags) => diags,
        Err(ia2_engine::background::WorkError::Worker(e)) => vec![join_error_diagnostic(e)],
        Err(error) => vec![aborted_check(error)],
    }
}

/// The diagnostic that stands in for the result of a check that did not
/// finish.
fn join_error_diagnostic(e: tokio::task::JoinError) -> CheckDiagnostic {
    if e.is_panic() {
        let detail = panic_message(e.into_panic());
        tracing::error!(%detail, "POST /api/check: the compiler panicked during a check");
        // The project-aware check parses every sibling POU as context, so
        // the panic is not necessarily about the buffer that was posted.
        CheckDiagnostic::project(
            CHECK_PANIC_CODE,
            format!(
                "Internal compiler error: the compiler panicked during this check \
                 ({detail}). This is a bug in the compiler, not necessarily a mistake \
                 in this source: with a project open, the panic may come from another \
                 file in the project. The source was NOT checked."
            ),
        )
    } else {
        aborted_check(e)
    }
}

fn aborted_check(error: impl std::fmt::Display) -> CheckDiagnostic {
    tracing::warn!(%error, "POST /api/check: the check task did not finish");
    CheckDiagnostic::project(
        CHECK_ABORTED_CODE,
        format!("The check did not finish ({error}). The source was NOT checked."),
    )
}

/// The message of a caught panic (`panic!("literal")` carries a `&str`,
/// a formatted `panic!` or an `expect`/`unwrap` failure carries a `String`).
pub(crate) fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    match payload.downcast::<String>() {
        Ok(message) => *message,
        Err(payload) => match payload.downcast::<&'static str>() {
            Ok(message) => (*message).to_string(),
            Err(_) => "no panic message".to_string(),
        },
    }
}

/// Check the same source, configuration and scheduled slot bindings the
/// server and edge would execute, then validate HMI documents separately.
pub async fn validate_project(
    State(state): State<AppState>,
    project: ProjectName,
    _body: axum::body::Bytes,
) -> Result<Json<Vec<CheckDiagnostic>>, ApiError> {
    let schedules = state.schedules.clone();
    let store = owned_store(&state, &project)?;
    language_job(move || -> Result<Vec<CheckDiagnostic>, ApiError> {
        let store = &store;
        let mut out = schedules.validate_project(store);
        // HMI screens fold into the same diagnostics story (the
        // docs/hmi-design.md contract): structural issues, unknown
        // variables, read-only write targets, dangling nav targets. A
        // screen that no longer parses is itself a finding — screens are
        // plain files a human can break by hand.
        // Compute the project variable index & screen set ONCE across all HMI
        // screens instead of reparsing every POU per screen.
        let hmi_slugs = store.list_hmis()?;
        if !hmi_slugs.is_empty() {
            let known_vars = crate::hmi_routes::project_variable_directions(store)?;
            let screen_set: std::collections::HashSet<String> = hmi_slugs.iter().cloned().collect();
            store.visit_hmis(hmi_slugs, |slug, file| {
                match file.and_then(|file| file.hmi(&slug)) {
                    Ok(doc) => {
                        for issue in crate::hmi_routes::check_hmi_doc_with_index(
                            &doc,
                            &known_vars,
                            &screen_set,
                        ) {
                            let code = if issue.severity == "error" {
                                "hmi-validate"
                            } else {
                                "hmi-validate-warning"
                            };
                            let message = match issue.node_id.as_deref() {
                                Some(n) => format!("hmi '{slug}' [{n}]: {}", issue.message),
                                None => format!("hmi '{slug}': {}", issue.message),
                            };
                            let mut d = CheckDiagnostic::project(code, message);
                            d.severity = issue.severity;
                            out.push(d);
                        }
                    }
                    Err(e) => out.push(CheckDiagnostic::project("hmi-validate", e.to_string())),
                }
            })?;
        }
        Ok(out)
    })
    .await
    .map_err(ApiError::from)?
    .map(Json)
}

// Cross-POU declaration index (real schedulable POU names)

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct PouInProject {
    /// File the declaration lives in — project-relative POU path
    /// (e.g. `pid_loops/temperature_pid`).
    pub file_path: String,
    /// IEC POU identifier — what `PROGRAM <inst> WITH <task> : <name>`
    /// references in a CONFIGURATION block.
    pub name: String,
    #[serde(rename = "type")]
    pub type_: PouType,
    pub language: PouLanguage,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ProjectPous {
    pub pous: Vec<PouInProject>,
}

/// Every IEC POU declared anywhere in the project, parser-driven so it
/// reflects what's actually schedulable. A single `.st` file may declare
/// multiple POUs (FB + PROGRAM + FUNCTION side by side); each appears
/// as its own entry here. Agents and the Tasks pane both use this to
/// populate the "PROGRAM to schedule" dropdown.
pub async fn project_pous(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<ProjectPous>, ApiError> {
    access::inspect_map(
        state,
        project,
        |store| Ok(store.read_pous()?),
        |files| {
            let mut out = Vec::new();
            for project::PouFileSource {
                path,
                source,
                language,
            } in files
            {
                for d in ia2_engine::extract_pou_declarations(&source, language) {
                    out.push(PouInProject {
                        file_path: path.clone(),
                        name: d.name,
                        type_: d.type_,
                        language: d.language,
                    });
                }
            }
            ProjectPous { pous: out }
        },
    )
    .await
    .map(Json)
}

// Cross-POU variable index

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ProjectVariable {
    /// POU file the variable was declared in (`pous/<file_path>.st`).
    pub file_path: String,
    /// Declaring PROGRAM type, absent for private block state.
    /// Join to tasks.programs[].program to find the actual instances.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub program: Option<String>,
    pub name: String,
    pub type_name: String,
    pub direction: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ProjectVariables {
    pub variables: Vec<ProjectVariable>,
}

/// All variables declared anywhere in the project, qualified by their
/// owning POU. Used by debug agents to answer "which POU declares
/// `counter`?" / "list every BOOL variable" without round-tripping
/// per-POU.
pub async fn project_variables(
    State(state): State<AppState>,
    project: ProjectName,
) -> Result<Json<ProjectVariables>, ApiError> {
    access::inspect_map(
        state,
        project,
        |store| Ok(store.read_pous()?),
        |files| {
            let mut out = Vec::new();
            for project::PouFileSource {
                path,
                source,
                language,
            } in files
            {
                for group in ia2_engine::extract_symbol_groups(&source, language) {
                    out.extend(group.variables.into_iter().map(|v| ProjectVariable {
                        file_path: path.clone(),
                        program: group.program.clone(),
                        name: v.name,
                        type_name: v.type_name,
                        direction: v.direction,
                    }));
                }
            }
            ProjectVariables { variables: out }
        },
    )
    .await
    .map(Json)
}

#[cfg(test)]
mod run_check_tests;
