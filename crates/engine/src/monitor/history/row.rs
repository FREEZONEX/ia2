//! The newest sample can reuse numeric data from its predecessor. Each
//! row owns its references, so dropping old frames never affects a query.
use super::{Cell, VarValue};
use indexmap::IndexSet;
use std::sync::Arc;

const PAGE: usize = 256;
const GROUP: usize = 64;

#[derive(Default)]
pub(super) struct RowValues {
    // Exactly one representation is populated. Try the contiguous
    // span first so dense trend reads only pay one bounds check.
    flat: Vec<Cell>,
    pages: Vec<Arc<[Cell]>>,
}

impl RowValues {
    pub(super) fn from_values(flat: Vec<Cell>) -> Self {
        Self {
            flat,
            ..Self::default()
        }
    }

    pub(super) fn get(&self, i: usize) -> Option<&Cell> {
        self.flat
            .get(i)
            .or_else(|| self.pages.get(i / PAGE)?.get(i % PAGE))
    }

    fn len(&self) -> usize {
        self.pages.last().map_or(self.flat.len(), |tail| {
            (self.pages.len() - 1) * PAGE + tail.len()
        })
    }

    pub(super) fn bytes(&self) -> usize {
        // Charge each complete page even when an earlier frame shares it.
        size_of::<Self>()
            + self.flat.capacity().max(self.len()) * size_of::<Cell>()
            + self.pages.capacity() * size_of::<Arc<[Cell]>>()
            + self.pages.len() * 2 * size_of::<usize>()
    }

    fn editable_pages(&self) -> Vec<Arc<[Cell]>> {
        if self.pages.is_empty() {
            self.flat.chunks(PAGE).map(Arc::from).collect()
        } else {
            self.pages.clone()
        }
    }
}

#[derive(Default)]
pub(super) struct Sources {
    last: Vec<Arc<VarValue>>,
    edit_limit: usize,
}

impl Sources {
    pub(super) fn clear(&mut self) {
        self.last.clear();
        self.edit_limit = 0;
    }

    /// Remember at most one input image. A repeated row is reusable
    /// in any layout. Edits need a direct mapping to stable columns.
    pub(super) fn observe(
        &mut self,
        vars: &[Arc<VarValue>],
        names: &IndexSet<Arc<str>>,
        previous: &RowValues,
        cells: &[Cell],
    ) -> bool {
        if previous.len() != cells.len() {
            return false;
        }
        // Limit paging to wide, slowly changing records. Smaller rows
        // can be transposed into groups for long time series.
        let limit = if vars.len() >= PAGE * 8 {
            vars.len() / GROUP
        } else {
            0
        };
        // Stop early on busy samples. Creating a page table only
        // amortizes its cost if most pages can stay shared.
        let mut differences = 0;
        for (i, cell) in cells.iter().enumerate() {
            if previous.get(i) != Some(cell) {
                differences += 1;
                if differences > limit {
                    return false;
                }
            }
        }
        if limit > 0
            && cells.len() == vars.len()
            && names.len() == vars.len()
            && names
                .iter()
                .zip(vars)
                .all(|(name, var)| name.as_ref() == var.name)
        {
            self.edit_limit = limit;
        }
        if differences == 0 || self.edit_limit != 0 {
            self.last.extend_from_slice(vars);
        }
        differences == 0
    }

    /// A publication's change list can refer to a skipped snapshot.
    /// Check every pointer against the sample actually retained. On a
    /// mismatch outside the plan the caller rebuilds the full row by name.
    pub(super) fn reuse(
        &mut self,
        vars: &[Arc<VarValue>],
        previous: &Arc<RowValues>,
    ) -> Option<Arc<RowValues>> {
        if self.last.is_empty() || self.last.len() != vars.len() {
            return None;
        }
        let mut edits = self.edit_limit;
        let mut pages = None;
        for (chunk, (old, new)) in self
            .last
            .chunks_mut(GROUP)
            .zip(vars.chunks(GROUP))
            .enumerate()
        {
            if old
                .iter()
                .zip(new)
                .fold(true, |same, (a, b)| same & Arc::ptr_eq(a, b))
            {
                continue;
            }
            for (i, (before, after)) in old.iter_mut().zip(new).enumerate() {
                if Arc::ptr_eq(before, after) {
                    continue;
                }
                edits = edits.checked_sub(1)?;
                if before.name != after.name {
                    return None;
                }
                let value = Cell::read(after)?;
                let index = chunk * GROUP + i;
                if *previous.get(index)? != value {
                    let pages = pages.get_or_insert_with(|| previous.editable_pages());
                    let page = Arc::make_mut(&mut pages[index / PAGE]);
                    page[index % PAGE] = value;
                }
                *before = after.clone();
            }
        }
        Some(match pages {
            None => previous.clone(),
            Some(pages) => Arc::new(RowValues {
                pages,
                ..RowValues::default()
            }),
        })
    }
}
