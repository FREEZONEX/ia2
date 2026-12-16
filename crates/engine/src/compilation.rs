use crate::{
    diagnostics::{lower_source, SourceMapKind},
    monitor, CheckDiagnostic, CompiledProgram, EngineError, ProgramUnit, DEFAULT_SCAN_INTERVAL_MS,
};
use ia2_st::{File, PouKind};
use project::{PouFileSource, ProjectStore, Tasks};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub fn compile(source: &str) -> Result<CompiledProgram, EngineError> {
    ia2_st::compile(source).map_err(|e| language_error(&e, "<buffer>", source))
}
fn language_error(e: &ia2_st::Diagnostic, path: &str, src: &str) -> EngineError {
    let msg = e.describe(path, src);
    match e.code {
        "P0001" | "P0002" => EngineError::Parse(msg),
        "P9001" | "P9999" => EngineError::Codegen(msg),
        _ => EngineError::Analyze(msg),
    }
}

/// Compile the schedule and bind operations without requiring a complete
/// field configuration. Only prepare_run can return a runnable plan.
pub fn compile_project(store: &ProjectStore) -> Result<Vec<ProgramUnit>, EngineError> {
    let inputs = store.build_inputs(project::InputScope::Compile)?;
    Ok(assemble(store.clone(), RunTarget::Scheduled, inputs, None)?
        .schedule
        .units)
}

pub enum RunTarget<'a> {
    Scheduled,
    Program {
        name: &'a str,
        file: Option<&'a str>,
    },
}

impl<'a> RunTarget<'a> {
    pub fn scenario(program: Option<&'a str>) -> Self {
        match program {
            Some(name) => Self::Program { name, file: None },
            None => Self::Scheduled,
        }
    }
}

/// Both hosts consume the exact sources and policies that were checked.
/// There is no filesystem read in the scheduler and no device connection
/// during validation or deployment preflight.
/// Host clients can inspect these inputs but cannot replace an admitted
/// task, mapping or policy behind the compiled bindings.
pub struct RunPlan {
    store: ProjectStore,
    tasks: Tasks,
    pub(crate) devices: Vec<project::Device>,
    pub(crate) iomap: project::IoMap,
    pub(crate) schedule: CompiledSchedule,
    pub(crate) governance: project::WriteGovernance,
    pub(crate) operations: Option<std::sync::Arc<monitor::operations::Operations>>,
    supervision: project::SupervisionConfig,
    pub(crate) alarms: Vec<project::AlarmDef>,
    pub(crate) retain_policy: project::RetainPolicy,
    retain_plan: crate::retain::Plan,
}

/// Both hosts publish the layout and alarm engine bound to the same program.
/// No checkpoint writer, thread or adapter has been opened at this point.
pub struct PreparedProject {
    pub store: ProjectStore,
    pub layout: project::RuntimeLayout,
    pub program: crate::PreparedProgram,
    pub alarms: monitor::AlarmEngine,
    pub supervision: project::SupervisionConfig,
}

impl RunPlan {
    pub fn store(&self) -> &ProjectStore {
        &self.store
    }

    pub fn tasks(&self) -> &Tasks {
        &self.tasks
    }

    pub fn devices(&self) -> &[project::Device] {
        &self.devices
    }

    pub fn mappings(&self) -> &[project::Mapping] {
        &self.iomap.mappings
    }

    pub fn supervision(&self) -> &project::SupervisionConfig {
        &self.supervision
    }

    pub fn retained_words(&self) -> usize {
        self.retain_plan.entries.len()
    }

    pub fn has_retain_identity(&self) -> bool {
        self.retain_policy.project_id.is_some()
    }

    /// The edge state directory survives a version switch, including a
    /// change of project or instance. Do not import another owner's tags.
    pub fn edge_historian(
        &self,
        directory: std::path::PathBuf,
    ) -> serde_json::Result<monitor::Historian> {
        let scope = project::ContentHash::json(&(
            self.store.name(),
            &self.retain_policy.project_id,
            &self.retain_policy.instance_id,
        ))?;
        Ok(monitor::Historian::for_edge(directory, scope.hex()))
    }

    pub fn resolve_stopped(
        &self,
        path: Option<&std::path::Path>,
        request: &crate::retain::ResolveRequest,
    ) -> Result<crate::retain::ResolveResult, String> {
        self.retain_plan.resolve(path, &self.retain_policy, request)
    }

    pub fn bind(self, path: Option<std::path::PathBuf>) -> PreparedProject {
        let layout = project::RuntimeLayout::from_config(&self.tasks, &self.devices);
        let config = crate::retain::RetainConfig {
            path,
            policy: self.retain_policy,
        };
        let retain = if config.path.is_some() {
            crate::retain::RetainControl::from_plan(config, Ok(self.retain_plan))
        } else {
            // An ephemeral IDE run needs no retained cells after preflight.
            crate::retain::RetainControl::new(config, &[])
        };
        let program = crate::PreparedProgram::new(
            self.schedule,
            self.devices,
            self.iomap.mappings,
            retain,
            self.governance,
            self.operations,
        );
        PreparedProject {
            store: self.store,
            layout,
            program,
            alarms: monitor::AlarmEngine::new(self.alarms),
            supervision: self.supervision,
        }
    }
}

/// An IDE keeps one immutable compilation. Only source lowering and linking
/// are reusable. Each request still reads the full project and binds its
/// own policies, devices, operations and private VMs.
#[derive(Default)]
pub struct ScheduleCache(arc_swap::ArcSwapOption<CachedSchedule>);

struct CachedSchedule {
    sources: ia2_st::SourceCache,
    signature: blake3::Hash,
    schedule: CompiledSchedule,
}

impl ScheduleCache {
    pub fn prepare_run(
        &self,
        store: ProjectStore,
        target: RunTarget<'_>,
    ) -> Result<RunPlan, EngineError> {
        prepare(store, target, Some(self))
    }

    pub fn validate_project(&self, store: &ProjectStore) -> Vec<CheckDiagnostic> {
        validate(store, Some(self))
    }
}

pub(crate) fn hash_source(
    h: &mut blake3::Hasher,
    path: &str,
    text: &str,
    language: project::PouLanguage,
) {
    h.update(&[language as u8]);
    for part in [path, text] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
}

pub fn prepare_run(store: ProjectStore, target: RunTarget<'_>) -> Result<RunPlan, EngineError> {
    prepare(store, target, None)
}

fn prepare(
    store: ProjectStore,
    target: RunTarget<'_>,
    cache: Option<&ScheduleCache>,
) -> Result<RunPlan, EngineError> {
    let mut findings = Vec::new();
    let plan = inspect(store, target, &mut findings, cache)?;
    if let Some(issue) = findings.into_iter().find(|i| i.severity == "error") {
        return Err(EngineError::Configuration(issue.message));
    }
    Ok(plan)
}

/// Validate the exact scheduled image that either host would admit. Keep
/// independent device diagnostics even if a source file fails to compile.
pub fn validate_project(store: &ProjectStore) -> Vec<CheckDiagnostic> {
    validate(store, None)
}

fn validate(store: &ProjectStore, cache: Option<&ScheduleCache>) -> Vec<CheckDiagnostic> {
    let mut findings = Vec::new();
    if let Err(error) = inspect(store.clone(), RunTarget::Scheduled, &mut findings, cache) {
        let code = match error {
            EngineError::SharedGlobals(_) => "project-validate-globals",
            _ => "project-validate",
        };
        findings.insert(0, CheckDiagnostic::project(code, error.to_string()));
    }
    findings
}

fn inspect(
    store: ProjectStore,
    target: RunTarget<'_>,
    findings: &mut Vec<CheckDiagnostic>,
    cache: Option<&ScheduleCache>,
) -> Result<RunPlan, EngineError> {
    let scope = match target {
        RunTarget::Scheduled => project::InputScope::Scheduled,
        RunTarget::Program { file, .. } => project::InputScope::Single(file),
    };
    let inputs = store.build_inputs(scope)?;
    for issue in project::validate_devices(&inputs.devices) {
        findings.push(CheckDiagnostic::project(
            "device-validate",
            format!("device '{}': {}", issue.device, issue.message),
        ));
    }
    let scheduled = matches!(target, RunTarget::Scheduled);
    if let RunTarget::Program { name, .. } = target {
        if inputs.devices.is_empty() && inputs.iomap.mappings.is_empty() {
            return assemble(store, target, inputs, cache);
        }
        // An ad-hoc VM has a single storage image. It must not merge
        // several instances' commands or stop writes onto the same slot.
        let instances = inputs
            .tasks
            .as_ref()
            .map_or(&[][..], |t| t.programs.as_slice());
        let mut owners = inputs
            .iomap
            .mappings
            .iter()
            .map(|m| &m.application)
            .filter(|app| !app.is_empty());
        let multiple_owners = owners.next().is_some_and(|first| {
            let first = first.to_lowercase();
            owners.any(|other| other.to_lowercase() != first)
        });
        if multiple_owners
            || instances.len() > 1
            || instances
                .first()
                .is_some_and(|pi| !pi.program.eq_ignore_ascii_case(name))
        {
            return Err(EngineError::Configuration(format!(
                "cannot isolate PROGRAM '{name}' with I/O assigned to another instance. Run the project schedule from Tasks or use a device-free copy"
            )));
        }
    }
    let mappings = project::validate_iomap(&inputs.iomap, &inputs.devices);
    let plan = assemble(store, target, inputs, cache);
    if let Ok(unit) = &plan {
        crate::runtime::validate_bindings(
            &unit.schedule.units,
            &unit.iomap.mappings,
            if scheduled { &unit.alarms } else { &[] },
            findings,
        );
    }
    for issue in mappings {
        let warning = issue.severity == project::IomapIssueSeverity::Warning;
        let code = if warning {
            "iomap-validate-warning"
        } else {
            "iomap-validate"
        };
        let mut d = CheckDiagnostic::project(
            code,
            format!("mapping #{}: {}", issue.mapping_index + 1, issue.message),
        );
        if warning {
            d.severity = "warning".into();
        }
        findings.push(d);
    }
    plan
}

fn assemble(
    store: ProjectStore,
    target: RunTarget<'_>,
    inputs: project::RuntimeInputs,
    cache: Option<&ScheduleCache>,
) -> Result<RunPlan, EngineError> {
    let project::RuntimeInputs {
        manifest,
        tasks,
        primary,
        pous,
        devices,
        iomap,
        alarms,
    } = inputs;
    let tasks = match target {
        RunTarget::Scheduled => tasks.ok_or_else(|| {
            EngineError::Configuration(
                "tasks.toml missing from project — migrate the project or bind a PROGRAM to a task"
                    .into(),
            )
        })?,
        RunTarget::Program { name, .. } => Tasks {
            tasks: vec![project::Task {
                name: "plc_task".into(),
                interval_ms: DEFAULT_SCAN_INTERVAL_MS as u32,
                priority: 1,
            }],
            programs: vec![project::ProgramInstance {
                instance: format!("{name}_inst"),
                program: name.into(),
                task: "plc_task".into(),
            }],
        },
    };
    let schedule = compile_inputs(primary, pous, &tasks, cache)?;
    let operations = manifest
        .operation
        .map(|definition| {
            monitor::operations::bind(
                definition,
                manifest.name,
                &schedule.units,
                &iomap.mappings,
                &manifest.governance,
            )
        })
        .transpose()
        .map_err(EngineError::Configuration)?;
    let retain_plan = crate::retain::Plan::from_units(&schedule.units, &manifest.retain)
        .map_err(EngineError::Configuration)?;
    Ok(RunPlan {
        store,
        tasks,
        devices,
        iomap,
        schedule,
        governance: manifest.governance,
        operations,
        supervision: alarms.supervision.unwrap_or_default(),
        alarms: alarms.alarms,
        retain_policy: manifest.retain,
        retain_plan,
    })
}

pub fn load_edge_project(project_dir: &std::path::Path) -> Result<RunPlan, String> {
    let store = ProjectStore::open(project_dir.to_path_buf())
        .map_err(|e| format!("opening project at {}: {e}", project_dir.display()))?;
    prepare_run(store, RunTarget::Scheduled).map_err(|e| match e {
        EngineError::SharedGlobals(msg) => format!("{msg} Then redeploy."),
        EngineError::Input(_) | EngineError::Configuration(_) => e.to_string(),
        _ => format!("compiling project: {e}"),
    })
}

/// Keep file indices and their code together through either host.
#[derive(Clone)]
pub(crate) struct CompiledSchedule {
    pub units: Vec<ProgramUnit>,
    pub origins: Arc<[Origin]>,
}

/// One origin per admitted file, indexed by parser file id. The version
/// belongs to the authored document, even when the VM executes generated ST.
pub(crate) struct Origin {
    pub version: String,
    pub language: project::PouLanguage,
    pub map: SourceMapKind,
}

fn link(
    files: &[File<'_>],
    entries: &[&str],
    cache: Option<&mut ia2_st::SourceCache>,
) -> Result<Vec<CompiledProgram>, EngineError> {
    match cache {
        Some(cache) => cache.build(files, entries),
        None => ia2_st::build(files, entries),
    }
    .map_err(|e| {
        if let Some(file) = files.get(e.span.file as usize) {
            language_error(&e, file.path, file.source)
        } else {
            EngineError::Analyze(e.to_string())
        }
    })
}

pub fn compile_project_units(
    store: &project::ProjectStore,
    tasks: &project::Tasks,
) -> Result<Vec<ProgramUnit>, EngineError> {
    let pous = store
        .read_pous()
        .map_err(|e| EngineError::Parse(format!("reading project POU snapshot: {e}")))?;
    Ok(compile_inputs(None, pous, tasks, None)?.units)
}

/// Validate the entire schedule before allocating any runtime state. A
/// dangling task must never change a program's cycle to an implicit 100 ms.
fn bind_tasks(tasks: &Tasks) -> Result<Vec<&project::Task>, EngineError> {
    if tasks.programs.len() > ia2_st::MAX_INSTANCES {
        return Err(EngineError::Configuration(format!(
            "At most {} scheduled instances",
            ia2_st::MAX_INSTANCES
        )));
    }
    if tasks.programs.is_empty() {
        return Err(EngineError::Configuration(
            "no PROGRAM instances to run — bind a PROGRAM to a task or run one PROGRAM from its editor".into()));
    }
    let mut by_name = HashMap::with_capacity(tasks.tasks.len());
    for t in &tasks.tasks {
        if t.name.trim().is_empty() || t.interval_ms == 0 {
            return Err(EngineError::Configuration(format!(
                "Task '{}' needs a name and a positive interval_ms",
                t.name
            )));
        }
        if by_name.insert(t.name.to_ascii_lowercase(), t).is_some() {
            return Err(EngineError::Configuration(format!(
                "Duplicate task '{}'",
                t.name
            )));
        }
    }
    let mut seen = HashSet::with_capacity(tasks.programs.len());
    tasks
        .programs
        .iter()
        .map(|p| {
            // Instances form both the external tag prefix and the durable
            // recovery identity. Never silently strip a path or a separator.
            let instance = &p.instance;
            if instance.len() > 260 || instance.contains(['.', '/', ',', '\\'])
                || instance.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(EngineError::Configuration(
                    "Invalid PROGRAM instance: use a single name up to 260 bytes without whitespace, dots, commas or path separators".into()
                ));
            }
            if instance.is_empty() || !seen.insert(instance.to_lowercase()) {
                return Err(EngineError::Configuration(format!(
                    "Empty or duplicate PROGRAM instance '{}'",
                    p.instance
                )));
            }
            by_name
                .get(&p.task.to_ascii_lowercase())
                .copied()
                .ok_or_else(|| {
                    EngineError::Configuration(format!(
                        "PROGRAM instance '{}' references missing task '{}'",
                        p.instance, p.task
                    ))
                })
        })
        .collect()
}

fn compile_inputs(
    primary: Option<PouFileSource>,
    pous: Vec<PouFileSource>,
    tasks: &Tasks,
    cache: Option<&ScheduleCache>,
) -> Result<CompiledSchedule, EngineError> {
    let bound = bind_tasks(tasks)?;
    let isolated = primary.is_some();
    // A document's public revision also identifies the exact authored
    // bytes for compilation. Hash once, before translating diagrams.
    let sources: Vec<_> = primary
        .into_iter()
        .chain(pous)
        .map(|file| {
            let version = project::DocumentVersion::content_etag(file.source.as_bytes());
            (file, version)
        })
        .collect();
    let Some(cache) = cache else {
        return link_sources(tasks, bound, isolated, sources, None);
    };
    // File order assigns source IDs. Even ignored siblings can become
    // part of the next isolated run after an edit.
    let mut h = blake3::Hasher::new();
    h.update(&[u8::from(isolated)]);
    h.update(&(sources.len() as u64).to_le_bytes());
    for (file, version) in &sources {
        hash_source(&mut h, &file.path, version, file.language);
    }
    serde_json::to_writer(&mut h, tasks).map_err(|e| EngineError::Configuration(e.to_string()))?;
    let signature = h.finalize();
    let previous = cache.0.load();
    if let Some(found) = previous
        .as_deref()
        .filter(|item| item.signature == signature)
    {
        return Ok(found.schedule.clone());
    }
    let mut cached = previous
        .as_deref()
        .map(|s| s.sources.clone())
        .unwrap_or_default();
    drop(previous);
    let schedule = link_sources(tasks, bound, isolated, sources, Some(&mut cached))?;
    cache.0.store(Some(Arc::new(CachedSchedule {
        sources: cached,
        signature,
        schedule: schedule.clone(),
    })));
    Ok(schedule)
}

fn link_sources(
    tasks: &Tasks,
    bound: Vec<&project::Task>,
    isolated: bool,
    sources: Vec<(PouFileSource, String)>,
    cache: Option<&mut ia2_st::SourceCache>,
) -> Result<CompiledSchedule, EngineError> {
    let mut inputs = Vec::with_capacity(sources.len());
    let mut documents = Vec::with_capacity(sources.len());
    for (i, (file, version)) in sources.into_iter().enumerate() {
        let (st, map) = match lower_source(file.source, file.language) {
            Ok(input) => input,
            Err(_) if isolated && i != 0 => continue,
            Err(e) => return Err(e),
        };
        inputs.push((file.path, st));
        documents.push(Origin {
            version,
            language: file.language,
            map,
        });
    }
    let mut budget = ia2_st::SourceBudget::default();
    let mut files = Vec::with_capacity(inputs.len());
    let mut origins = Vec::with_capacity(inputs.len());
    for (i, ((path, text), origin)) in inputs.iter().zip(documents).enumerate() {
        match budget.parse(files.len() as u32, path, text) {
            Ok(f) if isolated && i != 0 && f.pous.iter().any(|p| p.kind == PouKind::Program) => {
                continue
            }
            Ok(f) => {
                files.push(f);
                origins.push(origin);
            }
            Err(e) if isolated && i != 0 && e.code != "P9001" => continue,
            Err(e) => return Err(language_error(&e, path, text)),
        }
    }
    if tasks.programs.len() > 1 {
        // Constants fold into each image. Only mutable state could diverge.
        reject_globals(tasks, &globals(&files, |v| !v.constant))
            .map_err(EngineError::SharedGlobals)?;
    }
    let entries: Vec<_> = tasks
        .programs
        .iter()
        .map(|p| p.program.rsplit('/').next().unwrap_or(&p.program))
        .collect();
    let programs = link(&files, &entries, cache)?;
    let units = tasks
        .programs
        .iter()
        .zip(bound)
        .zip(programs)
        .map(|((p, task), mut compiled)| {
            let interval_ms = u64::from(task.interval_ms);
            compiled.schedule.interval_us = interval_ms * 1000;
            ProgramUnit {
                instance: p.instance.clone(),
                task_name: task.name.clone(),
                interval_ms,
                priority: task.priority,
                compiled,
            }
        })
        .collect();
    Ok(CompiledSchedule {
        units,
        origins: origins.into(),
    })
}

fn reject_globals(tasks: &project::Tasks, globals: &[(String, String)]) -> Result<(), String> {
    if globals.is_empty() {
        return Ok(());
    }
    let list = globals
        .iter()
        .map(|(file, var)| format!("'{var}' in {file}"))
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "tasks.toml schedules {} PROGRAMs but the project declares VAR_GLOBAL \
         ({list}). Each PROGRAM instance runs in its own data image, so \
         globals are NOT shared across PROGRAMs — every instance would get a \
         private copy that silently diverges. Move the shared state behind I/O \
         mappings or FUNCTION_BLOCK parameters, or schedule a single PROGRAM.",
        tasks.programs.len(),
    ))
}

fn globals(
    files: &[File<'_>],
    include: impl Fn(&ia2_st::Variable<'_>) -> bool,
) -> Vec<(String, String)> {
    files
        .iter()
        .flat_map(|f| {
            f.globals
                .iter()
                .filter(|v| include(v))
                .map(|v| (f.path.to_string(), v.name.text.to_string()))
        })
        .collect()
}

pub fn extract_project_global_vars(store: &ProjectStore) -> Vec<(String, String)> {
    let Ok((_, pous)) = store.read_pou_context(None) else {
        return vec![];
    };
    let inputs: Vec<_> = pous
        .into_iter()
        .filter_map(|p| {
            let (st, _) = lower_source(p.source, p.language).ok()?;
            Some((p.path, st))
        })
        .collect();
    let mut budget = ia2_st::SourceBudget::default();
    let files: Vec<_> = inputs
        .iter()
        .enumerate()
        .filter_map(|(i, f)| budget.parse(i as u32, &f.0, &f.1).ok())
        .collect();
    globals(&files, |_| true)
}

/// Isolated runs accept declarations from PROGRAM-less siblings. A broken
/// unrelated PROGRAM does not prevent a single file from running.
pub fn compile_isolated(
    store: &ProjectStore,
    pou_path: &str,
    tasks: &Tasks,
) -> Result<CompiledProgram, EngineError> {
    if tasks.programs.len() != 1 {
        return Err(EngineError::Configuration(
            "Expected one PROGRAM instance for isolated run".into(),
        ));
    }
    let (primary, siblings) = store
        .read_pou_context(Some(pou_path))
        .map_err(|e| EngineError::Parse(format!("reading POU context for '{pou_path}': {e}")))?;
    let unit = compile_inputs(primary, siblings, tasks, None)?
        .units
        .remove(0);
    Ok(unit.compiled)
}

#[cfg(test)]
mod project_units_tests {
    use super::{compile_isolated, compile_project_units, extract_project_global_vars};
    use project::{PouLanguage, PouType, ProgramInstance, ProjectStore, Task, Tasks};

    /// Tempdir-backed project: a cross-file FUNCTION_BLOCK, two
    /// schedulable PROGRAMs in separate files, and one file declaring
    /// two PROGRAMs to verify selection by name.
    fn fixture_store(dir: &std::path::Path) -> ProjectStore {
        let store = ProjectStore::create(dir.to_path_buf(), "fixture").expect("create project");
        let write = |path: &str, source: &str| {
            store
                .create_pou_file(path, PouType::Program, PouLanguage::St)
                .expect("create pou");
            store.write_pou_source(path, source).expect("write pou");
        };
        write(
            "fb_util",
            "FUNCTION_BLOCK fb_double\n\
                VAR_INPUT inv : INT; END_VAR\n\
                VAR_OUTPUT outv : INT; END_VAR\n\
                outv := inv * 2;\n\
            END_FUNCTION_BLOCK",
        );
        write(
            "alpha",
            "PROGRAM alpha\n\
                VAR d : fb_double; a_only : INT; END_VAR\n\
                d(inv := 2);\n\
                a_only := d.outv;\n\
            END_PROGRAM",
        );
        write(
            "beta",
            "PROGRAM beta\n\
                VAR b_only : INT; END_VAR\n\
                b_only := b_only + 1;\n\
            END_PROGRAM",
        );
        write(
            "pair",
            "PROGRAM p_first\n\
                VAR first_var : INT; END_VAR\n\
                first_var := 1;\n\
            END_PROGRAM\n\
            PROGRAM p_second\n\
                VAR second_var : INT; END_VAR\n\
                second_var := 2;\n\
            END_PROGRAM",
        );
        store
    }

    fn two_program_tasks() -> Tasks {
        Tasks {
            tasks: vec![
                Task {
                    name: "fast".into(),
                    interval_ms: 10,
                    priority: 1,
                },
                Task {
                    name: "slow".into(),
                    interval_ms: 50,
                    priority: 2,
                },
            ],
            programs: vec![
                ProgramInstance {
                    instance: "a_inst".into(),
                    program: "alpha".into(),
                    task: "fast".into(),
                },
                ProgramInstance {
                    instance: "b_inst".into(),
                    program: "beta".into(),
                    task: "slow".into(),
                },
            ],
        }
    }

    fn debug_names(compiled: &super::CompiledProgram) -> Vec<String> {
        compiled
            .debug()
            .variables
            .iter()
            .map(|i| i.name.clone())
            .collect()
    }

    #[test]
    fn one_unit_per_instance_with_isolated_images_and_cross_file_fbs() {
        let dir = tempfile::tempdir().unwrap();
        let store = fixture_store(dir.path());

        let units = compile_project_units(&store, &two_program_tasks()).expect("units compile");
        assert_eq!(units.len(), 2);

        // Scheduling facts come from each instance's bound task.
        assert_eq!(units[0].instance, "a_inst");
        assert_eq!(units[0].interval_ms, 10);
        assert_eq!(units[0].priority, 1);
        assert_eq!(units[1].instance, "b_inst");
        assert_eq!(units[1].interval_ms, 50);
        assert_eq!(units[1].priority, 2);

        // alpha resolves fb_double from a sibling file (cross-file FB)
        // and its compiled program knows its own vars but NOT beta's — other
        // PROGRAM declarations are excluded per unit.
        let a_names = debug_names(&units[0].compiled);
        assert!(a_names.iter().any(|n| n == "a_only"), "{a_names:?}");
        assert!(!a_names.iter().any(|n| n == "b_only"), "{a_names:?}");

        let b_names = debug_names(&units[1].compiled);
        assert!(b_names.iter().any(|n| n == "b_only"), "{b_names:?}");
        assert!(!b_names.iter().any(|n| n == "a_only"), "{b_names:?}");
    }

    /// The regression behind the ProgramPane Run button: an isolated run
    /// of one file must resolve FUNCTION_BLOCKs declared in sibling
    /// PROGRAM-less files (imported library blocks), while keeping other
    /// PROGRAMs' variables out of the debug section — "isolated" scopes
    /// the Monitor, not the type system.
    #[test]
    fn isolated_run_resolves_sibling_fbs_without_debug_bleed() {
        let dir = tempfile::tempdir().unwrap();
        let store = fixture_store(dir.path());

        let tasks = Tasks {
            tasks: vec![Task {
                name: "adhoc".into(),
                interval_ms: 10,
                priority: 1,
            }],
            programs: vec![ProgramInstance {
                instance: "alpha_inst".into(),
                program: "alpha".into(),
                task: "adhoc".into(),
            }],
        };
        let compiled = compile_isolated(&store, "alpha", &tasks)
            .expect("isolated run compiles with sibling FB context");

        let names = debug_names(&compiled);
        assert!(names.iter().any(|n| n == "a_only"), "{names:?}");
        assert!(
            !names.iter().any(|n| n == "b_only"),
            "sibling PROGRAM vars must not bleed into the isolated debug \
             section: {names:?}"
        );
    }

    /// A types-only sibling can declare `Config` without colliding
    /// with any generated name on either project build path.
    fn store_with_a_type_named_config(dir: &std::path::Path) -> (ProjectStore, Tasks) {
        let store = fixture_store(dir);
        let write = |path: &str, source: &str| {
            store
                .create_pou_file(path, PouType::Program, PouLanguage::St)
                .unwrap();
            store.write_pou_source(path, source).unwrap();
        };
        write(
            "config_types",
            "TYPE Config : STRUCT gain : INT; END_STRUCT; END_TYPE",
        );
        write(
            "configured",
            "PROGRAM configured\n\
                 VAR c : Config; y : INT; END_VAR\n\
                 c.gain := 3;\n\
                 y := c.gain;\n\
             END_PROGRAM",
        );
        let tasks = Tasks {
            tasks: vec![Task {
                name: "t".into(),
                interval_ms: 20,
                priority: 1,
            }],
            programs: vec![ProgramInstance {
                instance: "configured_inst".into(),
                program: "configured".into(),
                task: "t".into(),
            }],
        };
        (store, tasks)
    }

    #[test]
    fn a_scheduled_program_may_declare_a_type_named_config() {
        let dir = tempfile::tempdir().unwrap();
        let (store, tasks) = store_with_a_type_named_config(dir.path());
        compile_project_units(&store, &tasks).expect("scheduled units compile");
    }

    #[test]
    fn an_isolated_run_may_declare_a_type_named_config() {
        let dir = tempfile::tempdir().unwrap();
        let (store, tasks) = store_with_a_type_named_config(dir.path());
        compile_isolated(&store, "configured", &tasks).expect("isolated run compiles");
    }

    /// Scheduling the second declaration in a file selects it by name.
    #[test]
    fn scheduling_the_second_program_in_a_file_compiles_that_program() {
        let dir = tempfile::tempdir().unwrap();
        let store = fixture_store(dir.path());

        let tasks = Tasks {
            tasks: vec![Task {
                name: "t".into(),
                interval_ms: 20,
                priority: 1,
            }],
            programs: vec![ProgramInstance {
                instance: "second_inst".into(),
                program: "p_second".into(),
                task: "t".into(),
            }],
        };
        let units = compile_project_units(&store, &tasks).expect("unit compiles");
        assert_eq!(units.len(), 1);
        let names = debug_names(&units[0].compiled);
        assert!(names.iter().any(|n| n == "second_var"), "{names:?}");
        assert!(!names.iter().any(|n| n == "first_var"), "{names:?}");
    }

    #[test]
    fn unknown_scheduled_program_errors_loudly() {
        let dir = tempfile::tempdir().unwrap();
        let store = fixture_store(dir.path());

        let tasks = Tasks {
            tasks: vec![Task {
                name: "t".into(),
                interval_ms: 20,
                priority: 1,
            }],
            programs: vec![ProgramInstance {
                instance: "ghost_inst".into(),
                program: "ghost".into(),
                task: "t".into(),
            }],
        };
        let err = compile_project_units(&store, &tasks).unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("ghost"), "{msg}");
    }

    #[test]
    fn top_level_var_global_is_detected_per_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = fixture_store(dir.path());
        store
            .create_pou_file("globals", PouType::Program, PouLanguage::St)
            .unwrap();
        store
            .write_pou_source(
                "globals",
                "VAR_GLOBAL\n shared_flag : BOOL;\nEND_VAR\n\
                 PROGRAM gprog\n VAR x : INT; END_VAR\n x := 1;\nEND_PROGRAM",
            )
            .unwrap();

        let globals = extract_project_global_vars(&store);
        assert_eq!(globals.len(), 1, "{globals:?}");
        assert_eq!(globals[0].0, "globals");
        assert_eq!(globals[0].1.to_lowercase(), "shared_flag");
    }

    fn single_program_tasks(program: &str) -> Tasks {
        Tasks {
            tasks: vec![Task {
                name: "adhoc".into(),
                interval_ms: 10,
                priority: 1,
            }],
            programs: vec![ProgramInstance {
                instance: format!("{program}_inst"),
                program: program.into(),
                task: "adhoc".into(),
            }],
        }
    }

    /// A file holding only `TYPE ... END_TYPE` declares no POU at all. The
    /// isolated run used to classify siblings by their POU declarations
    /// and skip any file with none, so a PROGRAM whose type lives in
    /// `types` compiled project-wide but failed from the Run button.
    #[test]
    fn isolated_run_resolves_types_from_a_types_only_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let store = fixture_store(dir.path());
        let write = |path: &str, source: &str| {
            store
                .create_pou_file(path, PouType::Program, PouLanguage::St)
                .unwrap();
            store.write_pou_source(path, source).unwrap();
        };
        write(
            "types",
            "TYPE Recipe : STRUCT gain : INT; END_STRUCT; END_TYPE\n\
             TYPE Mode : (idle, running); END_TYPE",
        );
        write(
            "mixer",
            "PROGRAM mixer\n\
                 VAR r : Recipe; m : Mode; y : INT; END_VAR\n\
                 r.gain := 3;\n\
                 m := running;\n\
                 y := r.gain;\n\
             END_PROGRAM",
        );
        let tasks = single_program_tasks("mixer");

        let units = compile_project_units(&store, &tasks).expect("scheduled unit compiles");
        let compiled = compile_isolated(&store, "mixer", &tasks)
            .expect("isolated run resolves types from a types-only sibling");

        let names = debug_names(&compiled);
        assert!(names.iter().any(|n| n == "y"), "{names:?}");
        assert_eq!(names, debug_names(&units[0].compiled));
    }

    /// Same gap for a file holding only a top-level `VAR_GLOBAL`. An
    /// isolated run schedules exactly one PROGRAM, so the globals get one
    /// copy in one data image — the ADR-0001 multi-PROGRAM rule does not
    /// apply, exactly as for a single-instance scheduled run.
    #[test]
    fn isolated_run_resolves_globals_from_a_globals_only_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let store = fixture_store(dir.path());
        let write = |path: &str, source: &str| {
            store
                .create_pou_file(path, PouType::Program, PouLanguage::St)
                .unwrap();
            store.write_pou_source(path, source).unwrap();
        };
        write("globals", "VAR_GLOBAL shared_count : INT; END_VAR");
        write(
            "counter",
            "PROGRAM counter\n\
                 VAR_EXTERNAL shared_count : INT; END_VAR\n\
                 VAR seen : INT; END_VAR\n\
                 shared_count := shared_count + 1;\n\
                 seen := shared_count;\n\
             END_PROGRAM",
        );
        let tasks = single_program_tasks("counter");

        let units = compile_project_units(&store, &tasks).expect("scheduled unit compiles");
        let compiled = compile_isolated(&store, "counter", &tasks)
            .expect("isolated run resolves globals from a globals-only sibling");

        let names = debug_names(&compiled);
        assert!(names.iter().any(|n| n == "shared_count"), "{names:?}");
        assert!(names.iter().any(|n| n == "seen"), "{names:?}");
        assert_eq!(names, debug_names(&units[0].compiled));
    }
}

#[cfg(test)]
mod retain_tests {
    use super::compile;
    fn retained(source: &str) -> Vec<String> {
        let program = compile(source).unwrap();
        let mut paths = program
            .debug()
            .retained
            .iter()
            .map(|s| s.path.clone())
            .collect::<Vec<_>>();
        paths.sort();
        paths
    }

    /// Exercise the single-source CONFIGURATION compatibility path.
    fn wrap(program: &str) -> String {
        format!(
            "{program}\n\
            CONFIGURATION cfg\n\
                RESOURCE res ON PLC\n\
                    TASK t1(INTERVAL := T#100ms, PRIORITY := 1);\n\
                    PROGRAM p1 WITH t1 : main;\n\
                END_RESOURCE\n\
            END_CONFIGURATION\n"
        )
    }

    #[test]
    fn retain_vars_are_extracted_from_program_var_retain_block() {
        let src = wrap(
            "PROGRAM main\n\
                VAR speed : INT := 0; END_VAR\n\
                VAR RETAIN setpoint : INT := 42; counter : DINT := 0; END_VAR\n\
                speed := setpoint;\n\
            END_PROGRAM",
        );
        let paths = retained(&src);
        assert_eq!(paths, vec!["counter", "setpoint"]);
    }

    /// Private state is qualified by instance; the PROGRAM variable
    /// with the same spelling must keep its ordinary startup behavior.
    #[test]
    fn a_function_blocks_retain_var_never_captures_the_programs_variable() {
        let src = wrap(
            "FUNCTION_BLOCK counterfb\n\
                VAR RETAIN count : DINT := 0; END_VAR\n\
                count := count + 1;\n\
            END_FUNCTION_BLOCK\n\
            PROGRAM main\n\
                VAR c1 : counterfb; count : INT := 7; END_VAR\n\
                c1();\n\
            END_PROGRAM",
        );
        let paths = retained(&src);
        assert_eq!(paths, vec!["c1.count"]);
    }

    /// Global, PROGRAM and private retained cells have distinct paths.
    #[test]
    fn global_and_program_retain_vars_survive_alongside_an_fb_retain_var() {
        let src = wrap(
            "VAR_GLOBAL RETAIN g_total : DINT := 0; END_VAR\n\
            FUNCTION_BLOCK counterfb\n\
                VAR RETAIN fb_only : DINT := 0; END_VAR\n\
                fb_only := fb_only + 1;\n\
            END_FUNCTION_BLOCK\n\
            PROGRAM main\n\
                VAR c1 : counterfb; END_VAR\n\
                VAR RETAIN setpoint : INT := 42; END_VAR\n\
                c1();\n\
            END_PROGRAM",
        );
        let paths = retained(&src);
        assert_eq!(paths, vec!["c1.fb_only", "g_total", "setpoint"]);
    }

    #[test]
    fn programs_without_retain_blocks_produce_empty_metadata() {
        let src = wrap(
            "PROGRAM main\n\
                VAR x : INT := 1; END_VAR\n\
                x := x + 1;\n\
            END_PROGRAM",
        );
        let paths = retained(&src);
        assert!(paths.is_empty());
    }

    #[test]
    fn configuration_skips_comments_strings_and_preserves_multiline_source() {
        let src = "\
(* CONFIGURATION fake inside comment END_CONFIGURATION *)
// CONFIGURATION line_comment
PROGRAM main
VAR s : STRING := 'CONFIGURATION in string'; END_VAR
END_PROGRAM
CONFIGURATION
    cfg
    RESOURCE res ON PLC
        TASK t(INTERVAL := T#25ms, PRIORITY := 1);
        PROGRAM p WITH t : main;
    END_RESOURCE
END_CONFIGURATION
";
        let program = super::compile(src).unwrap();
        assert_eq!(program.schedule.interval_us, 25_000);
        assert_eq!(
            program.debug().source_files[0].content_hash,
            *blake3::hash(src.as_bytes()).as_bytes()
        );
        let vm = program.start().unwrap();
        let s = &program.debug().variables[0];
        assert_eq!(s.render(0, vm.string(s.slot)), "'CONFIGURATION in string'");
    }
}

#[cfg(test)]
mod edge_project_tests {
    use super::load_edge_project;
    use project::{PouLanguage, PouType, ProgramInstance, ProjectStore, Task, Tasks};

    fn project(dir: &std::path::Path) -> ProjectStore {
        ProjectStore::create(dir.to_path_buf(), "edge").expect("create project")
    }

    #[test]
    fn a_fresh_project_loads_with_one_unit() {
        let dir = tempfile::tempdir().unwrap();
        project(dir.path());
        let loaded = load_edge_project(dir.path()).expect("the seeded project loads");
        assert_eq!(loaded.schedule.units.len(), 1);
        assert_eq!(loaded.tasks.programs[0].instance, "main_inst");
    }

    /// The policy is declared by the project and read before anything runs. A
    /// project that does not say gets the one that stops nothing.
    #[test]
    fn the_supervision_policy_is_read_from_alarms_toml() {
        let dir = tempfile::tempdir().unwrap();
        project(dir.path());
        let loaded = load_edge_project(dir.path()).unwrap();
        assert_eq!(loaded.supervision, project::SupervisionConfig::default());
        assert_eq!(
            loaded.supervision.on_loss,
            project::SupervisionAction::Report
        );

        std::fs::write(
            dir.path().join("alarms.toml"),
            "[supervision]\non_loss = \"safe_state\"\ngrace_secs = 45\n",
        )
        .unwrap();
        let loaded = load_edge_project(dir.path()).unwrap();
        assert_eq!(
            loaded.supervision.on_loss,
            project::SupervisionAction::SafeState
        );
        assert_eq!(loaded.supervision.grace_secs, 45);
    }

    /// A protective setting that does not parse must fail the deploy; it must
    /// not deploy, log a warning on the edge, and protect nothing.
    #[test]
    fn an_alarms_file_the_runtime_could_not_read_is_refused() {
        for bad in [
            "[supervision]\non_los = \"safe_state\"\n",
            "[supervision]\non_loss = \"safe-state\"\n",
            "[supervision]\non_loss = \"safe_state\"\ngrace_secs = 0\n",
            "this is not toml [",
        ] {
            let dir = tempfile::tempdir().unwrap();
            project(dir.path());
            std::fs::write(dir.path().join("alarms.toml"), bad).unwrap();
            let err = load_edge_project(dir.path()).err().expect("refused");
            assert!(err.starts_with("reading alarms.toml:"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn a_program_that_does_not_compile_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = project(dir.path());
        store
            .write_pou_source(
                "main",
                "PROGRAM main\n VAR x : INT; END_VAR\n x := ghost;\nEND_PROGRAM",
            )
            .unwrap();
        let err = load_edge_project(dir.path()).err().expect("refused");
        assert!(
            err.starts_with("compiling project:") && err.contains("ghost"),
            "{err}"
        );
    }

    #[test]
    fn a_project_without_tasks_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        project(dir.path());
        std::fs::remove_file(dir.path().join("tasks.toml")).unwrap();
        let err = load_edge_project(dir.path()).err().expect("refused");
        assert!(err.contains("tasks.toml missing"), "{err}");
    }

    /// Two scheduled PROGRAMs cannot share a VAR_GLOBAL.
    #[test]
    fn shared_globals_across_programs_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = project(dir.path());
        store
            .create_pou_file("second", PouType::Program, PouLanguage::St)
            .unwrap();
        store
            .write_pou_source(
                "second",
                "VAR_GLOBAL shared : INT; END_VAR\n\
                 PROGRAM second\n VAR y : INT; END_VAR\n y := 1;\nEND_PROGRAM",
            )
            .unwrap();
        store
            .write_tasks(&Tasks {
                tasks: vec![Task {
                    name: "plc_task".into(),
                    interval_ms: 100,
                    priority: 1,
                }],
                programs: vec![
                    ProgramInstance {
                        instance: "main_inst".into(),
                        program: "main".into(),
                        task: "plc_task".into(),
                    },
                    ProgramInstance {
                        instance: "second_inst".into(),
                        program: "second".into(),
                        task: "plc_task".into(),
                    },
                ],
            })
            .unwrap();
        let err = load_edge_project(dir.path()).err().expect("refused");
        assert!(
            err.contains("VAR_GLOBAL") && err.ends_with("Then redeploy."),
            "{err}"
        );
    }

    /// Opening validates `[governance]`, as the runtime's start does.
    #[test]
    fn an_invalid_governance_table_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        project(dir.path());
        let manifest = dir.path().join("project.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(
            &manifest,
            format!("{text}\n[[governance.rules]]\nvariable = \"x\"\nmin = 5.0\nmax = 1.0\n"),
        )
        .unwrap();
        let err = load_edge_project(dir.path()).err().expect("refused");
        assert!(
            err.starts_with("opening project at") && err.contains("greater than max"),
            "{err}"
        );
    }
}
