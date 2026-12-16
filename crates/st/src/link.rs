//! Declaration collection and entry selection. No source concatenation
//! or generated CONFIGURATION is needed for a project build.
use crate::{ast::*, lower::Compiler, navigation::Links, Diagnostic, Program, Span};
use crate::{
    limits::{ImageBudget, Work},
    program::Source,
    MAX_INSTANCES,
};
use std::{
    cell::OnceCell,
    collections::{hash_map::Entry, HashMap, HashSet},
    sync::Arc,
};

mod buffer;
pub(crate) use buffer::Revision;
pub use buffer::{CheckedBuffer, SiblingNames};
mod sources;
pub use sources::SourceCache;
mod editor;
pub use editor::Library;

const MAX_ERRORS: usize = 64;

/// Preserve at least one real error per file. A large collection of
/// failures in one buffer must not imply success in another buffer.
#[derive(Default)]
pub(crate) struct Reports {
    only: Option<u32>,
    details: Vec<Diagnostic>,
    reported: HashSet<u32>,
    incomplete: HashSet<u32>,
}

impl Reports {
    pub(crate) fn admit(&mut self, file: u32) -> bool {
        let file = self.only.unwrap_or(file);
        if self.details.len() < MAX_ERRORS || !self.reported.contains(&file) {
            return true;
        }
        self.incomplete.insert(file);
        false
    }

    pub(crate) fn push(&mut self, d: Diagnostic) {
        if self.admit(d.span.file) {
            self.reported.insert(self.only.unwrap_or(d.span.file));
            self.details.push(d);
        }
    }

    fn finish(self) -> Vec<Diagnostic> {
        let mut out = self.details;
        for file in self.incomplete {
            out.push(Diagnostic::new(
                Span {
                    file,
                    ..Span::default()
                },
                "P9002",
                "Analysis incomplete. Fix the reported errors and check again.",
            ));
        }
        out
    }
}

// Types and POUs occupy one case-insensitive namespace. Keep a conflict
// at the binding instead of silently choosing the last file in the project.
#[derive(Clone, Copy)]
pub(crate) enum Definition<'a> {
    Pou(&'a Pou<'a>),
    Type(&'a TypeDecl<'a>),
}

impl<'a> Definition<'a> {
    fn name(self) -> Name<'a> {
        match self {
            Self::Pou(pou) => pou.name,
            Self::Type(ty) => ty.name,
        }
    }

    fn duplicate_code(self) -> &'static str {
        match self {
            Self::Pou(_) => "P4013",
            Self::Type(_) => "P2007",
        }
    }

    pub fn routine(self, kind: PouKind) -> Option<&'a Pou<'a>> {
        match self {
            Self::Pou(p) if p.kind == kind => Some(p),
            _ => None,
        }
    }
}

struct Binding<'a> {
    first: Definition<'a>,
    conflict: Option<Span>,
}

impl<'a> File<'a> {
    fn definitions(&'a self) -> impl Iterator<Item = Definition<'a>> {
        self.pous
            .iter()
            .map(Definition::Pou)
            .chain(self.types.iter().map(Definition::Type))
    }

    /// A buffer with no path can replace declarations in one unambiguous
    /// sibling. Preserve other declarations in that file. If more than one
    /// file matches, leave the conflicts for the linker to diagnose.
    pub fn overlay(&self, siblings: &mut [File<'a>]) {
        if siblings.is_empty() {
            return;
        }
        let definitions: HashSet<_> = self.definitions().map(|d| d.name().key()).collect();
        let globals: HashSet<_> = self.globals.iter().map(|g| g.name.key()).collect();
        let mut matches = siblings.iter().enumerate().filter(|(_, f)| {
            f.definitions()
                .any(|d| definitions.contains(&d.name().key()))
                || f.globals.iter().any(|g| globals.contains(&g.name.key()))
        });
        if let (Some((i, _)), None) = (matches.next(), matches.next()) {
            let file = &mut siblings[i];
            file.pous.retain(|p| !definitions.contains(&p.name.key()));
            file.types.retain(|t| !definitions.contains(&t.name.key()));
            file.globals.retain(|g| !globals.contains(&g.name.key()));
        }
    }
}

pub(crate) struct Catalog<'a> {
    pub work: Work,
    links: Option<&'a Links>,
    pub globals: Vec<&'a Variable<'a>>,
    pub global_types: HashMap<Key<'a>, &'a Spec<'a>>,
    pub enums: crate::enumeration::Enumerations<'a>,
    sources: OnceCell<Arc<[Source]>>,
    bindings: HashMap<Key<'a>, Binding<'a>>,
    imports: Option<&'a editor::Imports<'a>>,
    has_types: bool,
    dependencies: Option<&'a buffer::Dependencies<'a>>,
}
impl<'a> Catalog<'a> {
    pub fn resolve(&self, name: Name<'_>) -> Result<Option<Definition<'a>>, Diagnostic> {
        let binding = self.bindings.get(&name.key());
        if let Some(deps) = self.dependencies {
            deps.observe(name.key(), binding.is_some());
        }
        let Some(binding) = binding else {
            return Ok(self.imports.and_then(|saved| saved.get(name.key())));
        };
        if let Some(imports) = self.imports {
            imports.used_open.set(true);
        }
        if let Some(other) = binding.conflict {
            return Err(Diagnostic::new(
                name.span,
                binding.first.duplicate_code(),
                format!("'{}' has multiple declarations", name.text),
            )
            .related(binding.first.name().span, "First declared here")
            .related(other, "Also declared here"));
        }
        Ok(Some(binding.first))
    }

    fn program(&self, name: Name<'_>) -> Result<&'a Pou<'a>, Diagnostic> {
        self.resolve(name)?
            .and_then(|d| d.routine(PouKind::Program))
            .ok_or_else(|| {
                Diagnostic::new(
                    name.span,
                    "P4106",
                    format!("PROGRAM '{}' is not declared in any POU file", name.text),
                )
            })
    }

    #[inline]
    pub fn reference(&self, site: Span, target: Span) {
        if let Some(links) = self.links {
            links.borrow_mut().insert(site, target);
        }
    }
    pub fn variant_reference(
        &self,
        mut site: Span,
        tag: Option<&str>,
        id: usize,
        target: Span,
    ) -> Result<(), Diagnostic> {
        let ty = match self.enums.name(id) {
            Some(key) => self.resolve(Name {
                text: key.0,
                span: site,
            })?,
            None => None,
        };
        // The lexer represents Type#Variant as one literal. Its two
        // identifiers navigate separately. The separator has no binding.
        if let (Some(tag), Some(Definition::Type(decl))) = (tag, ty) {
            let end = site.start + tag.len() as u32;
            self.reference(Span { end, ..site }, decl.name.span);
            site.start = end + 1;
        }
        self.reference(site, target);
        Ok(())
    }
    fn collect<'f: 'a>(
        files: impl Iterator<Item = &'f File<'f>> + Clone,
        only: Option<u32>,
        links: Option<&'a Links>,
    ) -> (Self, Reports) {
        let mut diagnostics = Reports {
            only,
            ..Reports::default()
        };
        let mut bindings: HashMap<Key, Binding> = HashMap::new();
        let mut has_types = false;
        let mut enums = crate::enumeration::Enumerations::default();
        let mut globals = Vec::new();
        let mut global_types = HashMap::new();
        for file in files.clone() {
            if let Err(d) = enums.collect(file) {
                if only.is_none_or(|id| id == file.id) {
                    diagnostics.push(d);
                }
            }
            has_types |= !file.types.is_empty();
            for decl in file.definitions() {
                let name = decl.name();
                let code = decl.duplicate_code();
                if crate::blocks::Block::named(name.text).is_some() {
                    if only.is_none_or(|id| id == file.id) {
                        diagnostics.push(Diagnostic::new(
                            name.span,
                            code,
                            format!("'{}' is a built-in function block", name.text),
                        ));
                    }
                    continue;
                }
                match bindings.entry(name.key()) {
                    Entry::Vacant(v) => {
                        v.insert(Binding {
                            first: decl,
                            conflict: None,
                        });
                    }
                    Entry::Occupied(mut occupied) => {
                        let binding = occupied.get_mut();
                        let first = binding.first.name();
                        if only.is_none_or(|id| id == file.id) {
                            diagnostics.push(duplicate(name, code, first.span));
                        }
                        // LSP only publishes diagnostics for open documents.
                        // Report the conflict at the first definition too, even
                        // when the second one came from the saved snapshot.
                        if first.span.file != name.span.file
                            && binding.conflict.is_none()
                            && (only == Some(first.span.file) || links.is_some())
                        {
                            diagnostics.push(
                                Diagnostic::new(
                                    first.span,
                                    binding.first.duplicate_code(),
                                    format!("'{}' has multiple declarations", first.text),
                                )
                                .related(name.span, "Also declared here"),
                            );
                        }
                        binding.conflict.get_or_insert(name.span);
                    }
                }
            }
            for global in &file.globals {
                globals.push(global);
                global_types.insert(global.name.key(), global.spec.as_ref());
            }
        }
        let catalog = Self {
            globals,
            global_types,
            enums,
            work: Work::default(),
            links,
            sources: OnceCell::new(),
            bindings,
            imports: None,
            has_types,
            dependencies: None,
        };
        for cfg in files
            .clone()
            .filter(|f| only.is_none_or(|id| id == f.id))
            .filter_map(|f| f.config.as_ref())
        {
            match catalog.program(cfg.program) {
                Ok(program) => catalog.reference(cfg.program.span, program.name.span),
                Err(error) => diagnostics.push(error),
            }
        }
        if catalog.has_types {
            if let Err(d) =
                Compiler::validate_types(&catalog, files.clone(), only, &mut diagnostics)
            {
                // A global initializer or a group-wide resource limit can
                // prevent even an unused declaration from being checked.
                diagnostics.push(d);
                for file in
                    files.filter(|f| !f.types.is_empty() && only.is_none_or(|id| id == f.id))
                {
                    if !diagnostics.reported.contains(&file.id) {
                        diagnostics.incomplete.insert(file.id);
                    }
                }
            }
        }
        (catalog, diagnostics)
    }
}
pub(crate) fn duplicate(name: Name<'_>, code: &'static str, first: Span) -> Diagnostic {
    Diagnostic::new(
        name.span,
        code,
        format!("'{}' is already declared", name.text),
    )
    .related(first, "First declared here")
}

pub fn compile(source: &str) -> Result<Program, Diagnostic> {
    let file = crate::parse(0, "", source)?;
    let (entry, interval) = if let Some(config) = &file.config {
        (config.program.text, config.interval_us)
    } else {
        let mut programs = file.pous.iter().filter(|p| p.kind == PouKind::Program);
        let first = programs
            .next()
            .ok_or_else(|| Diagnostic::new(Span::default(), "P4106", "Missing PROGRAM"))?;
        if let Some(other) = programs.next() {
            return Err(Diagnostic::new(
                other.name.span,
                "P4106",
                "Select one PROGRAM or use a project schedule",
            ));
        }
        (first.name.text, 0)
    };
    let mut program = build(&[file], &[entry])?.remove(0);
    program.schedule.interval_us = interval;
    Ok(program)
}

/// Compile each distinct scheduled PROGRAM once. Clones share immutable
/// code and metadata. Each start makes a new independent data image.
pub fn build(files: &[File<'_>], entries: &[&str]) -> Result<Vec<Program>, Diagnostic> {
    build_with_sources(files, entries, None)
}

fn build_with_sources(
    files: &[File<'_>],
    entries: &[&str],
    saved: Option<&mut SourceCache>,
) -> Result<Vec<Program>, Diagnostic> {
    if entries.len() > MAX_INSTANCES {
        return Err(Diagnostic::limit(
            Span::default(),
            "256 scheduled instances",
        ));
    }
    let mut image = ImageBudget::default();
    let (catalog, diagnostics) = Catalog::collect(files.iter(), None, None);
    if let Some(d) = diagnostics.details.into_iter().next() {
        return Err(d);
    }
    if let Some(saved) = saved {
        saved.refresh(&catalog, files);
    }
    let mut cache = HashMap::<Key, usize>::new();
    let mut programs: Vec<Program> = Vec::with_capacity(entries.len());
    let mut visited = HashSet::new();
    for entry in entries {
        let key = Key(entry);
        if let Some(&idx) = cache.get(&key) {
            image.include(&programs[idx], true, Span::default())?;
            programs.push(programs[idx].clone());
            continue;
        }
        let pou = catalog.program(Name {
            text: entry,
            span: Span::default(),
        })?;
        let program = Compiler::build(&catalog, pou, files, &mut visited)?;
        if entries.len() > 1 {
            cache.insert(key, programs.len());
        }
        image.include(&program, false, pou.name.span)?;
        programs.push(program);
    }
    // An unreferenced library block is still part of the build. Check its
    // body once, without leaking its cells into the scheduled instance.
    for file in files {
        for p in &file.pous {
            if !visited.contains(&p.name.span) {
                Compiler::for_check(&catalog)?.root(p, &mut visited)?;
            }
        }
    }
    Ok(programs)
}

/// Analyze one buffer with sibling declarations, or check all files at once.
/// A failure in a dependency blocks the caller. Preserve its true location
/// and report that the active buffer could not be verified.
pub fn check(files: &[File<'_>], only: Option<u32>) -> Vec<Diagnostic> {
    check_with_links(files.iter(), only, None)
}

fn check_roots<'a, 'f: 'a>(
    files: impl Iterator<Item = &'f File<'f>>,
    catalog: &'a Catalog<'a>,
    out: &mut Reports,
    visited: &mut HashSet<Span>,
) {
    let mut checked_globals = catalog.has_types;
    for file in files {
        if file.pous.is_empty() && !checked_globals && !catalog.globals.is_empty() {
            if let Err(d) = Compiler::for_check(catalog) {
                out.push(d);
            }
            checked_globals = true;
        }
        for p in &file.pous {
            if !visited.insert(p.name.span) {
                continue;
            }
            if !out.admit(file.id) {
                break;
            }
            checked_globals = true;
            if let Err(d) = Compiler::for_check(catalog).and_then(|mut c| c.root(p, visited)) {
                if catalog.links.is_some() && d.span.file != file.id {
                    // A bad saved callee is invisible to clients which have
                    // only opened its caller. Keep the original site too.
                    let mut caller = d.clone();
                    caller.at_caller(p.name.span, None);
                    out.push(caller);
                }
                out.push(d);
            }
        }
    }
}

pub(crate) fn check_with_links<'a>(
    files: impl Iterator<Item = &'a File<'a>> + Clone,
    only: Option<u32>,
    links: Option<&Links>,
) -> Vec<Diagnostic> {
    let (catalog, mut out) = Catalog::collect(files.clone(), only, links);
    check_roots(
        files.clone().filter(|f| only.is_none_or(|id| id == f.id)),
        &catalog,
        &mut out,
        &mut HashSet::new(),
    );
    finish(out, files, only)
}

fn finish<'a>(
    out: Reports,
    files: impl Iterator<Item = &'a File<'a>> + Clone,
    only: Option<u32>,
) -> Vec<Diagnostic> {
    let mut out = out.finish();
    if let Some(id) = only {
        for d in &mut out {
            if d.span.file != id {
                let at = d.span;
                let path = files
                    .clone()
                    .find(|f| f.id == at.file)
                    .map_or("", |f| f.path);
                d.at_caller(
                    Span {
                        file: id,
                        ..Span::default()
                    },
                    Some(path),
                );
            }
        }
    }
    // An incomplete-analysis marker has no source position. Keep the
    // actionable diagnosis first even when the error budget is exhausted.
    out.sort_by_key(|d| (d.span.file, d.code == "P9002", d.span.start));
    out.dedup_by(|a, b| a.span == b.span && a.code == b.code && a.message == b.message);
    out
}
