//! Cumulative limits apply even when each individual POU would fit.
//! Budgets belong to a parse group, a link pass or a run, never to a process.
use crate::{Diagnostic, Program, Span};
use std::{cell::Cell, fmt::Write};

const MAX_FILES: usize = 4096;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOKENS: usize = 1_000_000;

#[derive(Default)]
pub struct SourceBudget {
    files: usize,
    bytes: usize,
    tokens: usize,
}

impl SourceBudget {
    /// A prepared source group was already parsed within all per-file
    /// limits. Count it again alongside this revision's open documents.
    pub fn fits(&self, other: &Self) -> bool {
        self.files + other.files <= MAX_FILES
            && self.bytes.saturating_add(other.bytes) <= MAX_BYTES
            && self.tokens + other.tokens <= MAX_TOKENS
    }

    /// A group limit makes the entire namespace incomplete. A syntax
    /// error or an individual document limit only excludes that file.
    pub fn exceeded(&self) -> bool {
        !self.fits(&Self::default())
    }

    /// Reserve the file and return the remaining group token allowance.
    pub(crate) fn begin_file(&mut self, span: Span, bytes: usize) -> Result<usize, Diagnostic> {
        self.files += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        if self.files > MAX_FILES {
            return Err(Diagnostic::limit(span, "4,096 source files per build"));
        }
        if self.bytes > MAX_BYTES {
            return Err(Diagnostic::limit(span, "16 MiB of source per build"));
        }
        Ok(MAX_TOKENS.saturating_sub(self.tokens))
    }

    pub(crate) fn finish_file(&mut self, tokens: usize) {
        self.tokens += tokens;
    }
}

/// Includes scratch allocations and code for unused dependencies. This also
/// bounds work when many small routines expand the same large declaration.
#[derive(Default)]
pub(crate) struct Work {
    expansions: Cell<usize>,
    retained: Cell<usize>,
}
pub(crate) type Coordinates = std::rc::Rc<[(i64, i64)]>;

/// Postpone formatting array coordinates until we actually see RETAIN.
/// Coordinates use the source bounds. The last dimension varies fastest.
pub(crate) enum PathPart<'a> {
    Member(&'a str),
    Element { dims: Coordinates, index: usize },
}

const MAX_EXPANSIONS: usize = 4_000_000;

pub(crate) struct Cost {
    expansions: usize,
    retained: usize,
}

impl Cost {
    pub fn fits_with(&self, cost: &Cost) -> bool {
        self.expansions.saturating_add(cost.expansions) <= MAX_EXPANSIONS
            && self.retained.saturating_add(cost.retained) <= MAX_RETAIN_KEY_BYTES
    }

    pub fn since(self, previous: Self) -> Self {
        // The two counters only increase over the lifetime of a link pass.
        Self {
            expansions: self.expansions - previous.expansions,
            retained: self.retained - previous.retained,
        }
    }
}

impl Work {
    pub fn spent(&self) -> Cost {
        Cost {
            expansions: self.expansions.get(),
            retained: self.retained.get(),
        }
    }

    pub fn remaining_fits(&self, cost: &Cost) -> bool {
        self.spent().fits_with(cost)
    }

    pub fn retain_path(&self, at: Span, path: &[PathPart<'_>]) -> Result<String, Diagnostic> {
        let mut key = String::new();
        for part in path {
            match *part {
                PathPart::Member(name) => {
                    if !key.is_empty() {
                        key.push('.');
                    }
                    key.push_str(name);
                }
                PathPart::Element {
                    ref dims,
                    mut index,
                } => {
                    let mut coords = Vec::with_capacity(dims.len());
                    for &(low, high) in dims.iter().rev() {
                        // Array allocation validates the total extent before
                        // expanding even the first element.
                        let width = (high as i128 - low as i128 + 1) as usize;
                        coords.push(low + (index % width) as i64);
                        index /= width;
                    }
                    key.push('[');
                    for (i, n) in coords.into_iter().rev().enumerate() {
                        if i > 0 {
                            key.push(',');
                        }
                        write!(&mut key, "{n}").expect("writing to String");
                    }
                    key.push(']');
                }
            }
        }
        let used = self.retained.get().saturating_add(key.len() + 1);
        if used > MAX_RETAIN_KEY_BYTES {
            return Err(Diagnostic::limit(at, "16 MiB of expanded RETAIN paths"));
        }
        self.retained.set(used);
        Ok(key)
    }

    pub fn charge(&self, span: Span, amount: usize) -> Result<(), Diagnostic> {
        let used = self.expansions.get().saturating_add(amount);
        self.expansions.set(used);
        if used > MAX_EXPANSIONS {
            return Err(Diagnostic::limit(
                span,
                "total declaration and instruction expansion",
            ));
        }
        Ok(())
    }
}

/// Bound qualified names before allocating expanded copies for nested FBs.
pub const MAX_RETAIN_KEY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INSTANCES: usize = 256;
pub const MAX_PUBLIC_SYMBOLS: usize = 131_072;

#[derive(Default)]
pub(crate) struct ImageBudget {
    cells: usize,
    chars: usize,
    symbols: usize,
    code: usize,
}

impl ImageBudget {
    pub fn include(&mut self, p: &Program, shared_code: bool, at: Span) -> Result<(), Diagnostic> {
        self.cells += p.image.initial.len();
        self.chars += p.image.text.iter().map(|t| t.max).sum::<usize>();
        self.symbols += p.debug.variables.len();
        if !shared_code {
            self.code += p.image.code.len();
        }
        let limit = if self.cells > 1_048_576 {
            "1,048,576 cells per schedule"
        } else if self.chars > 16_000_000 {
            "16,000,000 text units per schedule"
        } else if self.symbols > MAX_PUBLIC_SYMBOLS {
            "131,072 public variables per schedule"
        } else if self.code > 2_000_000 {
            "2,000,000 instructions per schedule"
        } else {
            return Ok(());
        };
        Err(Diagnostic::limit(at, limit))
    }
}
