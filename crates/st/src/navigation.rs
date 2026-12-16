//! Optional source navigation. Only the ordinary linker can introduce a
//! reference. The resulting index owns ranges, never source or VM storage.
use crate::ast::*;
use crate::{Diagnostic, Span};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};

pub(crate) type Links = RefCell<BTreeMap<Span, Span>>;

#[derive(Clone, Copy, Debug)]
pub enum DeclarationKind {
    Routine(PouKind),
    Variable { section: Section, constant: bool },
    Type,
    Field,
    Variant,
}

/// Only local variables have a POU scope. Fields and enum variants are
/// listed in their document, not as unqualified local variables.
#[derive(Clone, Copy, Debug)]
pub struct Declaration {
    pub kind: DeclarationKind,
    pub ty: Option<Span>,
    pub scope: Option<Span>,
}

#[derive(Default)]
pub struct Analysis {
    pub diagnostics: Vec<Diagnostic>,
    pub declarations: BTreeMap<Span, Declaration>,
    pub references: BTreeMap<Span, Span>,
}

impl Analysis {
    /// Return the exact use site and the declaration which bound it.
    /// A failed resolution cannot fall back to a same-spelled variable.
    pub fn lookup(&self, file: u32, offset: u32) -> Option<(Span, Span)> {
        lookup(std::iter::once(self), file, offset)
    }
}

fn lookup<'a>(
    indices: impl Iterator<Item = &'a Analysis>,
    file: u32,
    offset: u32,
) -> Option<(Span, Span)> {
    let upper = Span {
        file,
        start: offset,
        end: u32::MAX,
    };
    let (&site, &target) = indices
        .filter_map(|index| index.references.range(..=upper).next_back())
        .max_by_key(|(site, _)| *site)?;
    (site.file == file && offset < site.end).then_some((site, target))
}

/// Analyze one in-memory workspace. File IDs must be unique within it.
/// Normal builds and check-only requests do not allocate this index.
pub fn analyze(files: &[File<'_>]) -> Analysis {
    analyze_together(files, &[])
}

pub(crate) fn analyze_together(open: &[File<'_>], saved: &[&File<'_>]) -> Analysis {
    let files = open.iter().chain(saved.iter().copied());
    let links = Links::default();
    let diagnostics = crate::link::check_with_links(files.clone(), None, Some(&links));
    let mut index = declarations(files, links);
    index.diagnostics = diagnostics;
    index
}

pub(crate) fn declarations<'a>(
    files: impl Iterator<Item = &'a File<'a>>,
    links: Links,
) -> Analysis {
    let mut index = Analysis {
        references: links.into_inner(),
        ..Analysis::default()
    };
    let mut visited = HashSet::new();
    for file in files {
        for decl in &file.types {
            index.declare(decl.name, DeclarationKind::Type, None, None);
            index.members(&decl.spec, &mut visited);
        }
        for v in &file.globals {
            index.variable(v, None, &mut visited);
        }
        for pou in &file.pous {
            let scope = Some(Span {
                end: pou.end,
                ..pou.name.span
            });
            index.declare(
                pou.name,
                DeclarationKind::Routine(pou.kind),
                pou.result.as_ref().map(|s| s.name.span),
                None,
            );
            for v in &pou.variables {
                index.variable(v, scope, &mut visited);
            }
        }
    }
    index
}

impl Analysis {
    fn declare(
        &mut self,
        name: Name<'_>,
        kind: DeclarationKind,
        ty: Option<Span>,
        scope: Option<Span>,
    ) {
        self.declarations
            .insert(name.span, Declaration { kind, ty, scope });
        self.references.entry(name.span).or_insert(name.span);
    }

    fn variable(&mut self, var: &Variable<'_>, scope: Option<Span>, visited: &mut HashSet<Span>) {
        let kind = DeclarationKind::Variable {
            section: var.section,
            constant: var.constant,
        };
        self.declare(var.name, kind, Some(var.spec.name.span), scope);
        self.members(&var.spec, visited);
    }

    fn members(&mut self, spec: &Spec<'_>, visited: &mut HashSet<Span>) {
        // Comma-separated declarations share a single type expression.
        match &spec.shape {
            Shape::Array(_, elem) | Shape::OpenArray(_, elem) => self.members(elem, visited),
            Shape::Struct(fields) if visited.insert(spec.name.span) => {
                for field in fields {
                    self.declare(
                        field.name,
                        DeclarationKind::Field,
                        Some(field.spec.name.span),
                        None,
                    );
                    self.members(&field.spec, visited);
                }
            }
            Shape::Enum(items) if visited.insert(spec.name.span) => {
                for &(name, _) in items {
                    self.declare(name, DeclarationKind::Variant, None, None);
                }
            }
            _ => {}
        }
    }
}

// Most bindings stay in one file. Seek that file in the use-site map and
// store only cross-file links a second time, ordered by (definition, use).
#[derive(Default)]
pub(crate) struct Revision {
    graph: Analysis,
    external: Box<[(Span, Span)]>,
}

impl From<Analysis> for Revision {
    fn from(graph: Analysis) -> Self {
        let mut external: Vec<_> = graph
            .references
            .iter()
            .filter_map(|(&at, &target)| (at.file != target.file).then_some((target, at)))
            .collect();
        external.sort_unstable();
        Self {
            graph,
            external: external.into_boxed_slice(),
        }
    }
}

impl Revision {
    fn uses(&self, target: Span) -> impl Iterator<Item = (&Span, &Span)> {
        let first = self.external.partition_point(|&(def, _)| def < target);
        let remote = self.external[first..]
            .iter()
            .take_while(move |(def, _)| *def == target)
            .map(|(def, at)| (at, def));
        let local = self
            .graph
            .references
            .range(document(target.file))
            .filter(move |&(_, &def)| def == target);
        ordered(local, remote)
    }
}

/// A fresh set of open documents plus the unchanged tail of the same link
/// pass. Later links override earlier ones, just as in the single index.
#[derive(Default)]
pub struct Navigation {
    pub(crate) current: Revision,
    pub(crate) saved: Option<std::sync::Arc<Revision>>,
}

impl From<Analysis> for Navigation {
    fn from(current: Analysis) -> Self {
        Self {
            current: current.into(),
            saved: None,
        }
    }
}

impl Navigation {
    pub fn take_diagnostics(&mut self) -> Vec<Diagnostic> {
        std::mem::take(&mut self.current.graph.diagnostics)
    }

    pub fn declaration(&self, at: &Span) -> Option<&Declaration> {
        self.current
            .graph
            .declarations
            .get(at)
            .or_else(|| self.saved.as_ref()?.graph.declarations.get(at))
    }

    pub fn declarations(&self) -> impl Iterator<Item = (&Span, &Declaration)> {
        ordered(
            self.current.graph.declarations.iter(),
            self.saved.iter().flat_map(|s| &s.graph.declarations),
        )
    }

    /// Seek directly to this document in both ordered revisions.
    pub fn declarations_in(&self, file: u32) -> impl Iterator<Item = (&Span, &Declaration)> {
        ordered(
            self.current.graph.declarations.range(document(file)),
            self.saved
                .iter()
                .flat_map(move |s| s.graph.declarations.range(document(file))),
        )
    }

    /// The declaration and its use sites, in exactly the order returned
    /// by references(). The saved tail links last. If it changed a target
    /// at an existing site we must discard the previous binding even when
    /// only one target matches this query.
    pub fn uses(&self, target: Span) -> impl Iterator<Item = Span> + '_ {
        let current = self.current.uses(target).filter(move |(at, _)| {
            !self
                .saved
                .as_ref()
                .is_some_and(|s| s.graph.references.contains_key(*at))
        });
        let saved = self.saved.iter().flat_map(move |s| s.uses(target));
        ordered(current, saved).map(|(&at, _)| at)
    }

    pub fn references(&self) -> impl Iterator<Item = (&Span, &Span)> {
        ordered(
            self.current.graph.references.iter(),
            self.saved.iter().flat_map(|s| &s.graph.references),
        )
    }

    /// Restrict only the use sites. A definition can be in another file.
    pub fn references_in(&self, file: u32) -> impl Iterator<Item = (&Span, &Span)> {
        ordered(
            self.current.graph.references.range(document(file)),
            self.saved
                .iter()
                .flat_map(move |s| s.graph.references.range(document(file))),
        )
    }

    pub fn lookup(&self, file: u32, offset: u32) -> Option<(Span, Span)> {
        lookup(
            std::iter::once(&self.current.graph).chain(self.saved.as_ref().map(|r| &r.graph)),
            file,
            offset,
        )
    }
}

fn document(file: u32) -> std::ops::RangeInclusive<Span> {
    let lo = Span {
        file,
        ..Span::default()
    };
    let hi = Span {
        file,
        start: u32::MAX,
        end: u32::MAX,
    };
    lo..=hi
}

fn ordered<'a, V: 'a>(
    first: impl Iterator<Item = (&'a Span, &'a V)>,
    second: impl Iterator<Item = (&'a Span, &'a V)>,
) -> impl Iterator<Item = (&'a Span, &'a V)> {
    let mut left = first.peekable();
    let mut right = second.peekable();
    std::iter::from_fn(move || match (left.peek(), right.peek()) {
        (Some((a, _)), Some((b, _))) if a == b => {
            left.next();
            right.next()
        }
        (Some((a, _)), Some((b, _))) if a < b => left.next(),
        (_, Some(_)) => right.next(),
        _ => left.next(),
    })
}
