//! Successful checks of a single ST buffer. Only fingerprints, declaration
//! lengths and resource charges outlive the request.
use super::*;
use crate::limits::Cost;
use blake3::Hash;
use std::cell::Cell;

struct Part {
    length: usize,
    digest: Hash,
    name: Hash,
}

pub struct CheckedBuffer(History);

enum History {
    Verified(Declarations),
    // A changing callee requires a full link. A probe can only direct a
    // subsequent edit to another full check. It cannot establish success.
    Editing {
        index: usize,
        range: std::ops::Range<usize>,
        digest: Hash,
    },
}

struct Declarations {
    parts: Vec<Part>,
    names: HashSet<Hash>,
    independent: Option<Cost>,
}

fn fingerprint(key: Key<'_>) -> Hash {
    blake3::hash(key.0.to_ascii_uppercase().as_bytes())
}

pub(crate) struct Revision<'a> {
    pending: &'a [Part],
    previous: &'a Declarations,
    valid: bool,
    pub(crate) skipped: bool,
    changed: bool,
}

impl Revision<'_> {
    pub(crate) fn restart(&self) -> bool {
        self.skipped && !self.valid
    }

    /// The parser calls this only at a declaration boundary. A longer
    /// identifier or typed literal must not absorb a cached END_* token.
    pub(crate) fn unchanged(&mut self, source: &str, start: u32, name: &str) -> Option<usize> {
        if !self.valid {
            return None;
        }
        let Some((part, rest)) = self.pending.split_first() else {
            self.valid = false;
            return None;
        };
        self.pending = rest;
        let start = start as usize;
        let end = start + part.length;
        if let Some(bytes) = source.as_bytes().get(start..end) {
            let boundary = source
                .as_bytes()
                .get(end)
                .is_none_or(|b| b.is_ascii_whitespace() || *b == b';');
            if boundary && blake3::hash(bytes) == part.digest {
                self.skipped = true;
                return Some(end);
            }
        }
        // Two leading misses often mean a paste over the entire buffer.
        // Keep parsing normally before making the first skip.
        self.valid = self.previous.independent.is_some()
            && (self.skipped || !self.changed)
            && part.name == fingerprint(Key(name));
        self.changed = true;
        None
    }

    fn diagnostics(&self, file: &File<'_>) -> Option<Vec<Diagnostic>> {
        if !self.valid || !self.pending.is_empty() || !editor::routines_only(file) {
            return None;
        }
        if file.pous.is_empty() {
            return Some(vec![]);
        }
        // Count the old file in full. Near a work limit a full recheck
        // determines exact charges, including those for RETAIN paths.
        let previous = self.previous.independent.as_ref()?;
        let (diagnostics, cost) = analyze(file, Some(&self.previous.names));
        previous.fits_with(&cost?).then_some(diagnostics)
    }
}

impl CheckedBuffer {
    /// Check the current source. Keep the previous receipt if no new one
    /// is returned. It can only match identical declarations in the future.
    pub fn check(source: &str, previous: Option<&Self>) -> (Vec<Diagnostic>, Option<Self>) {
        // Even counting skipped tokens, each token needs at least one byte.
        let history = previous
            .filter(|_| source.len() <= crate::lex::MAX_TOKENS)
            .map(|item| &item.0);
        let mut editing = None;
        let mut revision = match history {
            Some(History::Verified(previous)) => Some(Revision {
                previous,
                pending: &previous.parts,
                valid: true,
                skipped: false,
                changed: false,
            }),
            Some(History::Editing {
                index,
                range,
                digest,
            }) => {
                if source
                    .as_bytes()
                    .get(range.clone())
                    .is_none_or(|bytes| blake3::hash(bytes) != *digest)
                {
                    editing = Some(*index);
                }
                None
            }
            None => None,
        };
        let mut file =
            match crate::SourceBudget::default().parse_file(0, "", source, revision.as_mut()) {
                Ok(file) => file,
                Err(d) => return (vec![d], None),
            };
        if let Some(revision) = revision {
            if revision.skipped {
                if let Some(diagnostics) = revision.diagnostics(&file) {
                    return (diagnostics, None);
                }
                if revision.previous.independent.is_none() && revision.changed {
                    editing = Some(revision.previous.parts.len() - revision.pending.len() - 1);
                }
                // Bindings, declaration order or the budget changed.
                // No partial diagnostic escapes to the editor.
                drop(file);
                file = match crate::parse(0, "", source) {
                    Ok(file) => file,
                    Err(d) => return (vec![d], None),
                };
            } else if file.pous.len() == revision.previous.parts.len()
                && fingerprint(file.pous[0].name.key()) == revision.previous.parts[0].name
            {
                // No skip and the same leading name and size. Avoid
                // fingerprinting every declaration on repeated bulk edits.
                return (check(&[file], None), None);
            }
        }
        if !(2..=1024).contains(&file.pous.len())
            || file.source.len() > crate::lex::MAX_TOKENS
            || !editor::routines_only(&file)
        {
            return (check(&[file], None), None);
        }
        if let Some((index, part)) = editing.and_then(|i| file.pous.get(i).map(|p| (i, p))) {
            let diagnostics = check(std::slice::from_ref(&file), None);
            let next = diagnostics.is_empty().then(|| {
                let range = part.start as usize..part.end as usize;
                let digest = blake3::hash(&source.as_bytes()[range.clone()]);
                Self(History::Editing {
                    index,
                    range,
                    digest,
                })
            });
            return (diagnostics, next);
        }
        let (diagnostics, independent) = analyze(&file, None);
        if !diagnostics.is_empty() {
            return (diagnostics, None);
        }
        let parts: Vec<_> = file
            .pous
            .iter()
            .map(|p| {
                let bytes = &file.source.as_bytes()[p.start as usize..p.end as usize];
                Part {
                    length: bytes.len(),
                    digest: blake3::hash(bytes),
                    name: fingerprint(p.name.key()),
                }
            })
            .collect();
        let names = parts.iter().map(|p| p.name).collect();
        let verified = Some(Self(History::Verified(Declarations {
            parts,
            names,
            independent,
        })));
        (diagnostics, verified)
    }
}

// Observe every attempted binding, including a lookup of a routine omitted
// during a partial parse. A name can shadow a standard operation.
pub(super) struct Dependencies<'a> {
    omitted: Option<&'a HashSet<Hash>>,
    linked: Cell<bool>,
}

impl Dependencies<'_> {
    pub(super) fn observe(&self, key: Key<'_>, bound: bool) {
        // With a complete file, the lookup itself proves whether a name
        // belongs to the file. Fingerprint only on a partial namespace.
        if !self.linked.get()
            && self
                .omitted
                .map_or(bound, |names| names.contains(&fingerprint(key)))
        {
            self.linked.set(true);
        }
    }
}

fn analyze(file: &File<'_>, omitted: Option<&HashSet<Hash>>) -> (Vec<Diagnostic>, Option<Cost>) {
    let dependencies = Dependencies {
        omitted,
        linked: Cell::new(false),
    };
    let files = std::iter::once(file);
    let (mut catalog, mut reports) = Catalog::collect(files.clone(), None, None);
    catalog.dependencies = Some(&dependencies);
    check_roots(files.clone(), &catalog, &mut reports, &mut HashSet::new());
    // With a full error list, even an omitted *clean* root may cause a
    // P9002 (analysis incomplete) in the complete check.
    let independent = reports.details.len() < MAX_ERRORS
        && !dependencies.linked.get()
        && catalog.enums.is_empty();
    let diagnostics = finish(reports, files, None);
    (diagnostics, independent.then(|| catalog.work.spent()))
}

/// Names exported by a group of ST files. Only useful while the caller
/// can certify byte-identical dependencies and the same buffer path.
pub struct SiblingNames {
    names: HashSet<Hash>,
    budget: crate::SourceBudget,
}

impl SiblingNames {
    pub fn new(siblings: &[File<'_>], budget: crate::SourceBudget) -> Option<Self> {
        // Globals, types, inline enumerations and configurations can
        // affect unrelated routines without a lookup.
        if siblings.is_empty() || siblings.iter().map(|f| f.pous.len()).sum::<usize>() > 4096 {
            return None;
        }
        let mut enums = crate::enumeration::Enumerations::default();
        let mut names = HashSet::new();
        for file in siblings {
            if !editor::routines_only(file) {
                return None;
            }
            enums.collect(file).ok()?;
            if !enums.is_empty() {
                return None;
            }
            names.extend(file.pous.iter().map(|p| fingerprint(p.name.key())));
        }
        Some(Self { names, budget })
    }

    pub fn accepts(&self, source: &str) -> bool {
        let mut budget = crate::SourceBudget::default();
        let Ok(file) = budget.parse(0, "", source) else {
            return false;
        };
        // Charge both the old and new buffers conservatively. Neither a
        // new collision nor a lookup of an external name can use a local
        // check, even if a standard operation of the same name exists.
        self.budget.fits(&budget)
            && editor::routines_only(&file)
            && file
                .pous
                .iter()
                .all(|p| !self.names.contains(&fingerprint(p.name.key())))
            && {
                let (errors, cost) = analyze(&file, Some(&self.names));
                errors.is_empty() && cost.is_some()
            }
    }
}
