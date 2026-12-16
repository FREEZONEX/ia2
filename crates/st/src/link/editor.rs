//! An editor can reuse the tail of a successful link when no saved
//! routine in that tail could observe a change in the open buffers.
use super::*;
use crate::limits::Cost;
use crate::navigation::{analyze_together, declarations, Navigation, Revision};
use std::cell::Cell;

pub struct Library<'a> {
    files: Vec<&'a File<'a>>,
    imports: Option<Imports<'a>>,
    previous: Option<Tail>,
}

pub(super) struct Imports<'a> {
    bindings: HashMap<Key<'a>, Binding<'a>>,
    pub(super) used_open: Cell<bool>,
}

impl<'a> Imports<'a> {
    pub(super) fn get(&self, key: Key<'_>) -> Option<Definition<'a>> {
        self.bindings.get(&key).map(|b| b.first)
    }
}

struct Tail {
    names: Vec<String>,
    visited: HashSet<Span>,
    cost: Cost,
    index: Arc<Revision>,
}

pub(super) fn routines_only(file: &File<'_>) -> bool {
    file.types.is_empty() && file.globals.is_empty() && file.config.is_none()
}

impl<'a> Library<'a> {
    pub fn new(files: Vec<&'a File<'a>>) -> Self {
        // Global initializers, type declarations and configurations can
        // change bindings without any routine being invoked.
        let imports = if files.is_empty() || !files.iter().all(|f| routines_only(f)) {
            None
        } else {
            let (saved, errors) = Catalog::collect(files.iter().copied(), None, None);
            (errors.details.is_empty() && saved.enums.is_empty()).then_some(Imports {
                bindings: saved.bindings,
                used_open: Cell::new(false),
            })
        };
        Self {
            files,
            imports,
            previous: None,
        }
    }

    pub fn analyze(&mut self, open: &[File<'_>]) -> Navigation {
        let Some(imports) = self.imports.as_ref().filter(|imports| {
            open.iter().all(|f| {
                routines_only(f) && f.pous.iter().all(|p| imports.get(p.name.key()).is_none())
            })
        }) else {
            return analyze_together(open, &self.files).into();
        };
        let current = Links::default();
        let (mut catalog, mut reports) = Catalog::collect(open.iter(), None, Some(&current));
        if !catalog.enums.is_empty() {
            return analyze_together(open, &self.files).into();
        }
        catalog.imports = Some(imports);
        let mut visited = HashSet::new();
        check_roots(open.iter(), &catalog, &mut reports, &mut visited);
        let names = open.iter().flat_map(|f| f.pous.iter().map(|p| p.name.text));
        let saved = self.files.iter().copied();
        // The set of visited bodies determines exactly which roots are
        // checked next. Compare names too, including potential shadows of
        // standard functions and names which previously had no binding.
        let reusable = reports.details.len() < MAX_ERRORS;
        let index = if let Some(tail) = self.previous.as_ref().filter(|t| {
            reusable
                && visited == t.visited
                && names.clone().eq(t.names.iter())
                && catalog.work.remaining_fits(&t.cost)
        }) {
            Arc::clone(&tail.index)
        } else {
            self.previous = None;
            let frozen = Links::default();
            let tail = Catalog {
                links: Some(&frozen),
                ..catalog
            };
            let before = tail.work.spent();
            let errors = reports.details.len();
            let mut examined = visited.clone();
            // Lookups by a saved caller into an editable definition make
            // even a successful result revision-specific.
            imports.used_open.set(false);
            check_roots(saved.clone(), &tail, &mut reports, &mut examined);
            let cost = tail.work.spent().since(before);
            let index = Arc::new(Revision::from(declarations(saved.clone(), frozen)));
            if reusable
                && !imports.used_open.get()
                && reports.details.len() == errors
                && reports.incomplete.is_empty()
            {
                self.previous = Some(Tail {
                    names: names.map(ToOwned::to_owned).collect(),
                    visited,
                    cost,
                    index: Arc::clone(&index),
                });
            }
            index
        };
        let mut current = declarations(open.iter(), current);
        current.diagnostics = finish(reports, open.iter().chain(saved), None);
        Navigation {
            current: current.into(),
            saved: Some(index),
        }
    }
}
