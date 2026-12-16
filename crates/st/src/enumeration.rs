//! Enumerations are indexed once for the whole compilation. A label in
//! an anonymous enum needs its declared context. Only named types supply
//! unqualified labels to unrelated expressions.
use crate::{ast::*, link::duplicate, Diagnostic, Span};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct Enumerations<'a> {
    by_span: HashMap<Span, usize>,
    by_name: HashMap<Key<'a>, usize>,
    by_label: HashMap<Key<'a>, Option<(usize, i64, Span)>>,
    items: Vec<Enumeration<'a>>,
}

struct Enumeration<'a> {
    name: Option<Key<'a>>,
    first: i64,
    labels: HashMap<Key<'a>, (Span, i64)>,
    display: OnceCell<Arc<[(String, i64)]>>,
}

impl<'a> Enumerations<'a> {
    pub fn collect(&mut self, file: &'a File<'a>) -> Result<(), Diagnostic> {
        for ty in &file.types {
            self.add(&ty.spec, Some(ty.name.key()))?;
        }
        self.fields(&file.globals)?;
        for p in &file.pous {
            if let Some(result) = &p.result {
                self.add(result, None)?;
            }
            self.fields(&p.variables)?;
        }
        Ok(())
    }

    fn fields(&mut self, fields: &'a [Variable<'a>]) -> Result<(), Diagnostic> {
        // Comma-separated variables share a spec, including all its children.
        let mut last = None;
        for field in fields {
            let span = field.spec.name.span;
            if last != Some(span) {
                self.add(&field.spec, None)?;
                last = Some(span);
            }
        }
        Ok(())
    }

    fn add(&mut self, spec: &'a Spec<'a>, name: Option<Key<'a>>) -> Result<(), Diagnostic> {
        let variants = match &spec.shape {
            Shape::Struct(fields) => return self.fields(fields),
            Shape::Array(_, elem) | Shape::OpenArray(_, elem) => return self.add(elem, None),
            Shape::Enum(variants) => variants,
            _ => return Ok(()),
        };
        let mut labels = HashMap::with_capacity(variants.len());
        let mut values = HashSet::with_capacity(variants.len());
        let mut next = Some(0i64);
        let first = variants[0].1.unwrap_or_default();
        for &(item, explicit) in variants {
            let n = explicit.or(next).ok_or_else(|| {
                Diagnostic::new(item.span, "P4102", "Enumeration value exceeds LINT")
            })?;
            if let Some((first, _)) = labels.insert(item.key(), (item.span, n)) {
                return Err(duplicate(item, "P4014", first));
            }
            if !values.insert(n) {
                return Err(Diagnostic::new(
                    item.span,
                    "P4100",
                    "Duplicate enumeration value",
                ));
            }
            next = n.checked_add(1);
        }
        let id = self.items.len();
        if let Some(name) = name {
            self.by_name.insert(name, id);
            for (&label, &(at, n)) in &labels {
                self.by_label
                    .entry(label)
                    .and_modify(|x| *x = None)
                    .or_insert(Some((id, n, at)));
            }
        }
        self.by_span.insert(spec.name.span, id);
        self.items.push(Enumeration {
            name,
            first,
            labels,
            display: OnceCell::new(),
        });
        Ok(())
    }

    pub fn id(&self, span: Span) -> Result<usize, Diagnostic> {
        self.by_span
            .get(&span)
            .copied()
            .ok_or_else(|| Diagnostic::new(span, "P4100", "Invalid enumeration declaration"))
    }

    pub fn first(&self, id: usize) -> i64 {
        self.items[id].first
    }

    pub fn name(&self, id: usize) -> Option<Key<'a>> {
        self.items[id].name
    }

    pub fn display(&self, id: usize) -> Arc<[(String, i64)]> {
        let item = &self.items[id];
        item.display
            .get_or_init(|| {
                let mut names: Vec<_> = item
                    .labels
                    .iter()
                    .map(|(label, &(_, n))| (label.to_string(), n))
                    .collect();
                names.sort_unstable_by_key(|(_, n)| *n);
                names.into()
            })
            .clone()
    }

    pub fn resolve(
        &self,
        tag: Option<&str>,
        label: &str,
        expected: Option<usize>,
        at: Span,
    ) -> Result<Option<(usize, i64, Span)>, Diagnostic> {
        let id = if let Some(tag) = tag {
            let Some(&id) = self.by_name.get(&Key(tag)) else {
                return Ok(None);
            };
            id
        } else if let Some(id) = expected {
            id
        } else {
            return match self.by_label.get(&Key(label)) {
                Some(None) => Err(Diagnostic::new(
                    at,
                    "P4100",
                    "Ambiguous enumeration label. Qualify it with its type.",
                )),
                x => Ok(x.copied().flatten()),
            };
        };
        Ok(self.items[id]
            .labels
            .get(&Key(label))
            .map(|&(at, n)| (id, n, at)))
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}
