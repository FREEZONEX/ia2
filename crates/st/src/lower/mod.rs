//! Bind a name to a typed cell once, then emit direct register operations.
//! Static storage also gives nested FBs a distinct lifetime per instance.
mod aggregate;
mod bounds;
mod calls;
mod copies;
mod expressions;
mod functions;
mod graph;
mod retain;
mod scope;
mod selection;
mod statements;
mod storage;

use crate::{
    ast::*,
    blocks::Block,
    limits::{Coordinates, PathPart},
    link::{duplicate, Catalog, Definition},
    literal::{self, Literal},
    program::*,
    scalar::{Binary, Calculation, Scalar, Unary},
    Diagnostic, Span,
};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};
type Result<T> = std::result::Result<T, Diagnostic>;
use scope::Scope;
const MAX_DEPTH: usize = 24;
const MAX_CELLS: usize = u16::MAX as usize;
const MAX_CODE: usize = 500_000;
const MAX_FIELDS: usize = 500_000;
const MAX_CHARS: usize = 2_000_000;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Ty {
    Scalar(Scalar),
    Enum(usize),
    Range(Scalar, Reg),
    Record(usize),
    Array(usize),
}
impl Ty {
    fn repr(self) -> Option<Scalar> {
        match self {
            Self::Scalar(s) | Self::Range(s, _) => Some(s),
            Self::Enum(_) => Some(Scalar::Lint),
            _ => None,
        }
    }
    fn scalar(self, span: Span) -> Result<Scalar> {
        self.repr()
            .ok_or_else(|| mismatch(span, "Expected a scalar value"))
    }
}
#[derive(Debug, Clone, Copy)]
struct Value {
    slot: Reg,
    ty: Ty,
    constant: bool,
}
#[derive(Debug, Clone, Copy)]
struct Binding {
    at: Span,
    section: Section,
    value: Value,
    writable: bool,
    /// The template slot describes the type, bounds and text capacity.
    /// For indexed references the effective address lives in another slot.
    ptr: Option<Reg>,
}
impl Binding {
    fn address(self) -> Address {
        self.ptr
            .map_or(Address::Direct(self.value.slot), Address::Indirect)
    }
}
struct Place {
    binding: Binding,
    /// A shared block layout must be relocated to the selected instance.
    block_array: Option<usize>,
}
impl From<Binding> for Place {
    fn from(binding: Binding) -> Self {
        Self {
            binding,
            block_array: None,
        }
    }
}

#[derive(Clone, Copy)]
enum Body<'a> {
    Struct { declaration: Span, layout: Layout },
    Standard(Block, Reg),
    User(&'a Pou<'a>),
}
struct Record<'a> {
    fields: Rc<Scope<'a>>,
    owned: std::ops::Range<Reg>,
    body: Body<'a>,
    params: Vec<Key<'a>>,
    result: Option<Value>,
    entry: Option<Pc>,
}
/// A containing aggregate inherits the strictest member's copy policy.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layout {
    Plain,
    Text,
    Stateful,
}

struct Array {
    coordinates: Coordinates,
    open: bool,
    start: Reg,
    layout: Layout,
    words: Reg,
    elem: Ty,
    dims: Vec<Reg>,
    len: usize,
    /// Only user blocks need a separate call target per element.
    blocks: Option<BlockArray>,
}
#[derive(Clone)]
struct BlockArray {
    first: Reg,
    stride: Reg,
    ids: Rc<[usize]>,
}
#[derive(Default)]
struct Loop {
    exits: Vec<usize>,
    continues: Vec<usize>,
}

pub(crate) struct Compiler<'a> {
    catalog: &'a Catalog<'a>,
    executable: bool,
    globals: Scope<'a>,
    records: Vec<Record<'a>>,
    arrays: Vec<Array>,
    functions: HashMap<Key<'a>, usize>,
    expanding: Vec<Span>,
    folding: bool,
    literals: HashMap<u64, Reg>,
    pending: Vec<graph::Routine<'a>>,
    specializations: HashMap<graph::Signature, Pc>,
    reference_cells: HashMap<Reg, Reg>,
    expanded_fields: usize,
    max_depth: usize,
    loops: Vec<Loop>,
    code: Vec<Op>,
    sweeps: Vec<crate::sweep::Sweep>,
    initial: crate::initial::Initial,
    text: Vec<Text>,
    text_size: usize,
    bounds: Vec<Bounds>,
    cases: Vec<crate::case::CaseTable>,
    variables: Vec<Symbol>,
    path: Vec<PathPart<'a>>,
    retained: Vec<RetainSlot>,
    line_map: Vec<(Pc, Span)>,
    current: Span,
}
fn mismatch(span: Span, msg: impl Into<String>) -> Diagnostic {
    Diagnostic::new(span, "P4100", msg)
}
fn unsupported(span: Span, msg: impl Into<String>) -> Diagnostic {
    Diagnostic::new(span, "P9999", msg)
}
fn argument(span: Span, msg: impl Into<String>) -> Diagnostic {
    Diagnostic::new(span, "P4101", msg)
}
fn recursive(span: Span) -> Diagnostic {
    Diagnostic::new(span, "P4104", "Recursive type or call cycle")
}
fn constant_error(span: Span) -> Diagnostic {
    Diagnostic::new(
        span,
        "P4102",
        "Expected a compile-time constant of the declared type",
    )
}
fn unknown(name: Name<'_>, scope: &Scope<'_>) -> Diagnostic {
    let mut d = Diagnostic::new(
        name.span,
        "P4007",
        format!("Variable not defined: '{}'", name.text),
    );
    d.context.push(format!("variable={}", name.text));
    let key = name.text;
    if key.len() > 1 {
        let mut candidates = scope.iter().filter(|(s, _)| {
            s.0.len() == key.len()
                && s.0
                    .bytes()
                    .zip(key.bytes())
                    .filter(|(x, y)| !x.eq_ignore_ascii_case(y))
                    .take(2)
                    .count()
                    == 1
        });
        if let (Some((s, b)), None) = (candidates.next(), candidates.next()) {
            d = d.related(b.at, format!("Did you mean '{s}'?"));
        }
    }
    d
}

impl<'a> Compiler<'a> {
    pub fn for_check(catalog: &'a Catalog<'a>) -> Result<Self> {
        Self::new(catalog, false)
    }

    pub fn build(
        catalog: &'a Catalog<'a>,
        pou: &'a Pou<'a>,
        files: &[File<'_>],
        visited: &mut HashSet<Span>,
    ) -> Result<Program> {
        let mut compiler = Self::new(catalog, true)?;
        compiler.variables.reserve(pou.variables.len());
        compiler.root(pou, visited)?;
        Ok(compiler.finish(pou.name.text, files))
    }

    // Checking resolves and lowers the same operations under the same
    // budgets, but has no consumer for debug symbols or a line table.
    fn new(catalog: &'a Catalog<'a>, executable: bool) -> Result<Self> {
        let mut c = Self {
            catalog,
            executable,
            globals: Scope::new(),
            records: Vec::with_capacity(1),
            arrays: vec![],
            functions: HashMap::new(),
            expanding: vec![],
            folding: false,
            literals: HashMap::new(),
            pending: Vec::with_capacity(1),
            specializations: HashMap::new(),
            reference_cells: HashMap::new(),
            expanded_fields: 0,
            max_depth: 1,
            loops: vec![],
            code: vec![],
            sweeps: vec![],
            initial: Default::default(),
            text: vec![],
            text_size: 0,
            bounds: vec![],
            cases: vec![],
            variables: vec![],
            path: vec![],
            retained: vec![],
            line_map: vec![],
            current: Span::default(),
        };
        let empty = Scope::new();
        for v in &catalog.globals {
            let binding = c.binding(v, &empty, true, None)?;
            c.globals.insert(v.name.key(), binding);
        }
        Ok(c)
    }
    fn finish(mut self, name: &str, files: &[File<'_>]) -> Program {
        let copies = self.plan_copies();
        self.pack_instructions();
        let source_files = self.catalog.sources(files);
        self.retained.sort_unstable_by_key(|v| v.slot);
        Program {
            schedule: Schedule {
                entries: vec![name.to_owned()],
                interval_us: 0,
                watchdog_us: 0,
                stop_grace: crate::budget::STOP_GRACE,
                enabled: true,
            },
            max_call_depth: self.max_depth as u16,
            debug: Arc::new(DebugInfo {
                variables: self.variables,
                retained: self.retained,
                source_files,
                line_map: self.line_map,
            }),
            image: Arc::new(Image {
                code: self.code.into_boxed_slice(),
                copies,
                sweeps: self.sweeps.into_boxed_slice(),
                initial: self.initial,
                text: self.text.into_boxed_slice(),
                bounds: self.bounds.into_boxed_slice(),
                cases: self.cases.into_boxed_slice(),
            }),
        }
    }
    fn emit(&mut self, op: Op) -> Result<usize> {
        self.emit_at(self.current, op)
    }
    fn emit_at(&mut self, span: Span, op: Op) -> Result<usize> {
        self.catalog.work.charge(span, 1)?;
        let pc = self.code.len();
        if pc >= MAX_CODE {
            return Err(Diagnostic::limit(span, "500,000 instructions"));
        }
        if self.executable && self.line_map.last().is_none_or(|(_, at)| *at != span) {
            self.line_map.push((pc as Pc, span));
        }
        self.code.push(op);
        Ok(pc)
    }
    fn pc(&self) -> Pc {
        self.code.len() as Pc
    }
    /// An external reference consumes a scope entry but no storage cell.
    /// Admit the whole scope before reserving its hash table or cloning it
    /// for a distinct set of reference arguments.
    fn reserve_fields(&mut self, at: Span, count: usize) -> Result<()> {
        self.catalog.work.charge(at, count)?;
        self.expanded_fields += count;
        if self.expanded_fields > MAX_FIELDS {
            return Err(Diagnostic::limit(at, "500,000 expanded routine fields"));
        }
        Ok(())
    }
    fn patch(&mut self, at: usize) {
        let pc = self.pc();
        match &mut self.code[at] {
            Op::Jump(t) | Op::Branch { target: t, .. } | Op::BinaryBranch { target: t, .. } => {
                *t = pc
            }
            _ => unreachable!("only forward jumps are patched"),
        }
    }
    fn slot(&mut self, ty: Ty, init: u64, constant: bool) -> Result<Value> {
        self.catalog.work.charge(self.current, 1)?;
        if self.initial.len() >= MAX_CELLS {
            return Err(Diagnostic::limit(self.current, "65,535 cells per instance"));
        }
        let slot = self.initial.len() as Reg;
        self.initial.push(init);
        Ok(Value { slot, ty, constant })
    }
    fn temp(&mut self, ty: Ty) -> Result<Value> {
        self.slot(ty, 0, false)
    }
    fn literal(&mut self, ty: Scalar, n: u64) -> Result<Value> {
        let ty = Ty::Scalar(ty);
        // Only literal payloads can share a cell. Declared constants own
        // their storage and folding rewinds the scratch cells it creates.
        if self.folding {
            return self.slot(ty, n, true);
        }
        if let Some(&slot) = self.literals.get(&n) {
            self.catalog.work.charge(self.current, 1)?;
            return Ok(Value {
                slot,
                ty,
                constant: true,
            });
        }
        let value = self.slot(ty, n, true)?;
        self.literals.insert(n, value.slot);
        Ok(value)
    }
    fn bits(&self, v: Value) -> u64 {
        self.initial[v.slot as usize]
    }
    fn text_cell(
        &mut self,
        ty: Scalar,
        max: usize,
        initial: Vec<u16>,
        constant: bool,
    ) -> Result<Value> {
        let value = self.slot(Ty::Scalar(ty), 0, constant)?;
        self.put_text(value.slot, max, initial)?;
        Ok(value)
    }
    fn put_text(&mut self, slot: Reg, max: usize, initial: Vec<u16>) -> Result<()> {
        debug_assert!(self.text.last().is_none_or(|t| t.slot < slot));
        self.text_size += max;
        if self.text_size > MAX_CHARS {
            return Err(Diagnostic::limit(
                self.current,
                "2,000,000 text units per instance",
            ));
        }
        self.initial[slot as usize] = self.text.len() as u64;
        self.text.push(Text { slot, max, initial });
        Ok(())
    }
    /// Bounds indexes locate instance metadata. Two declarations of the
    /// same subrange get different indexes but share one value domain.
    fn same_domain(&self, a: Ty, b: Ty) -> bool {
        match (a, b) {
            (Ty::Range(x, i), Ty::Range(y, j)) => {
                x == y && self.bounds[i as usize] == self.bounds[j as usize]
            }
            (Ty::Record(x), Ty::Record(y)) => {
                let (left, right) = (&self.records[x], &self.records[y]);
                matches!((left.body, right.body),
                    (Body::Struct { declaration: a, .. }, Body::Struct { declaration: b, .. })
                    if a == b && left.owned.len() == right.owned.len())
            }
            (Ty::Array(x), Ty::Array(y)) => {
                let (left, right) = (&self.arrays[x], &self.arrays[y]);
                left.words == right.words
                    && left.dims.len() == right.dims.len()
                    && left
                        .dims
                        .iter()
                        .zip(&right.dims)
                        .all(|(&l, &r)| self.bounds[l as usize] == self.bounds[r as usize])
                    && self.same_element(left, right)
            }
            _ => a == b,
        }
    }
    fn bound(&mut self, low: i64, high: i64, stride: Reg, element: Option<Scalar>) -> Result<Reg> {
        if self.bounds.len() >= MAX_CELLS {
            return Err(Diagnostic::limit(self.current, "bounds table"));
        }
        let idx = self.bounds.len() as Reg;
        self.bounds.push(Bounds {
            low,
            high,
            stride,
            element,
        });
        Ok(idx)
    }
}
