use crate::Span;

/// Names borrow the original spelling for diagnostics, the project tree and
/// completions. The linker folds case only when resolving an identifier.
#[derive(Clone, Copy, Debug)]
pub struct Name<'a> {
    pub text: &'a str,
    pub span: Span,
}

/// Only identifiers are folded. Lookups borrow the original spelling;
/// the hash table still uses Rust's randomized, collision-resistant state.
#[derive(Clone, Copy, Debug, Eq)]
pub(crate) struct Key<'a>(pub &'a str);
impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(other.0)
    }
}
impl std::hash::Hash for Key<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // In the identifier alphabet the case bit folds A-Z while digits
        // and '_' still have distinct codes. End every key with a padded
        // word, even at a multiple of eight, so no key prefixes another.
        const CASE: u64 = u64::from_ne_bytes([b'a' ^ b'A'; 8]);
        let (words, tail) = self.0.as_bytes().as_chunks::<8>();
        for &word in words {
            state.write_u64(u64::from_ne_bytes(word) | CASE);
        }
        let mut last = [0xff; 8];
        last[..tail.len()].copy_from_slice(tail);
        state.write_u64(u64::from_ne_bytes(last) | CASE);
    }
}
impl std::fmt::Display for Key<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl<'a> Name<'a> {
    pub(crate) fn key(self) -> Key<'a> {
        Key(self.text)
    }
}

#[derive(Debug)]
pub struct File<'a> {
    pub id: u32,
    pub path: &'a str,
    pub source: &'a str,
    pub pous: Vec<Pou<'a>>,
    pub globals: Vec<Variable<'a>>,
    pub(crate) types: Vec<TypeDecl<'a>>,
    pub(crate) config: Option<Config<'a>>,
}

#[derive(Debug)]
pub(crate) struct Config<'a> {
    pub program: Name<'a>,
    pub interval_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PouKind {
    Program,
    Function,
    FunctionBlock,
}

#[derive(Debug)]
pub struct Pou<'a> {
    pub(crate) start: u32,
    pub name: Name<'a>,
    pub kind: PouKind,
    pub variables: Vec<Variable<'a>>,
    pub end: u32,
    pub(crate) result: Option<Spec<'a>>,
    pub(crate) body: Vec<Statement<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Local,
    Input,
    Output,
    InOut,
    External,
    Global,
    Temp,
}
impl Section {
    pub fn direction(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Input => "input",
            Self::Output => "output",
            Self::InOut => "in_out",
            Self::External => "external",
            Self::Global => "global",
            Self::Temp => "temp",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Variable<'a> {
    pub name: Name<'a>,
    pub section: Section,
    pub retain: bool,
    pub constant: bool,
    pub(crate) spec: std::sync::Arc<Spec<'a>>,
    pub(crate) init: Option<std::sync::Arc<Expr<'a>>>,
}
impl<'a> Variable<'a> {
    pub fn type_name(&self) -> &'a str {
        self.spec.name.text
    }
}

#[derive(Debug)]
pub(crate) struct TypeDecl<'a> {
    pub name: Name<'a>,
    pub spec: Spec<'a>,
    pub init: Option<Expr<'a>>,
}

#[derive(Debug)]
pub(crate) struct Spec<'a> {
    pub name: Name<'a>,
    pub shape: Shape<'a>,
}
pub(crate) type Extent<'a> = (Expr<'a>, Expr<'a>);

#[derive(Debug)]
pub(crate) enum Shape<'a> {
    Named,
    Scalar(crate::Scalar),
    Text(crate::Scalar, Box<Expr<'a>>),
    Enum(Vec<(Name<'a>, Option<i64>)>),
    Struct(Vec<Variable<'a>>),
    Array(Vec<Extent<'a>>, Box<Spec<'a>>),
    OpenArray(usize, Box<Spec<'a>>),
    Range(Box<Extent<'a>>),
}

#[derive(Debug)]
pub(crate) struct Expr<'a> {
    pub span: Span,
    pub kind: ExprKind<'a>,
    pub depth: u16,
    pub may_call: bool,
}
#[derive(Debug)]
pub(crate) enum ExprKind<'a> {
    Literal(&'a str),
    // The root name has the expression's span, including a qualified path.
    Path(&'a str, Vec<Part<'a>>),
    Call(&'a str, Vec<Argument<'a>>),
    Unary(&'a str, Box<Expr<'a>>),
    Binary(&'a str, Box<(Expr<'a>, Expr<'a>)>),
    List(Vec<(usize, Expr<'a>)>),
    Record(Vec<Argument<'a>>),
}
#[derive(Debug)]
pub(crate) enum Part<'a> {
    Field(Name<'a>),
    Index(Expr<'a>),
}

#[derive(Debug)]
pub(crate) struct Argument<'a> {
    pub name: Option<Name<'a>>,
    pub output: bool,
    pub value: Expr<'a>,
}

#[derive(Debug)]
pub(crate) struct Statement<'a> {
    pub span: Span,
    pub kind: StatementKind<'a>,
}
#[derive(Debug)]
pub(crate) enum StatementKind<'a> {
    Assign(Expr<'a>, Expr<'a>),
    Call(Expr<'a>, Vec<Argument<'a>>),
    If(Vec<(Expr<'a>, Vec<Statement<'a>>)>, Vec<Statement<'a>>),
    Case(Expr<'a>, Vec<CaseArm<'a>>, Vec<Statement<'a>>),
    For(Box<For<'a>>),
    While(Expr<'a>, Vec<Statement<'a>>),
    Repeat(Vec<Statement<'a>>, Expr<'a>),
    Exit,
    Continue,
    Return,
}
#[derive(Debug)]
pub(crate) struct CaseArm<'a> {
    pub labels: Vec<(Expr<'a>, Option<Expr<'a>>)>,
    pub body: Vec<Statement<'a>>,
}
#[derive(Debug)]
pub(crate) struct For<'a> {
    pub variable: Name<'a>,
    pub start: Expr<'a>,
    pub end: Expr<'a>,
    pub step: Option<Expr<'a>>,
    pub body: Vec<Statement<'a>>,
}
