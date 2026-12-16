use std::fmt;

mod lines;
pub use lines::LineIndex;

/// Byte ranges stay attached to the original parser input. Only the editor
/// boundary converts them to line and UTF-16 offsets.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Span {
    pub file: u32,
    pub start: u32,
    pub end: u32,
}

/// One-based line and UTF-16 column for a single diagnostic. For repeated
/// lookups in the same revision build a [LineIndex] instead.
pub fn position(text: &str, offset: u32) -> (u32, u32) {
    let byte = text.floor_char_boundary(offset as usize);
    let bytes = text.as_bytes();
    let (mut line, mut start) = (1, 0);
    for i in memchr::memchr2_iter(b'\n', b'\r', &bytes[..byte]) {
        // Look ahead in the complete source. A prefix ending inside a CRLF
        // pair still belongs to the preceding line, as in LineIndex.
        if bytes[i] == b'\n' || bytes.get(i + 1) != Some(&b'\n') {
            line += 1;
            start = i + 1;
        }
    }
    (line, text[start..byte].encode_utf16().count() as u32 + 1)
}

/// The successful path of the parser and compiler passes hundreds of
/// Results through nested expressions. Allocate diagnostic text and
/// related locations together only on the exceptional path.
#[derive(Debug, Clone)]
pub struct Diagnostic(Box<DiagnosticData>);

#[derive(Debug, Clone)]
pub struct DiagnosticData {
    pub code: &'static str,
    pub message: String,
    pub span: Span,
    pub context: Vec<String>,
    pub related: Vec<(Span, String)>,
}

impl std::ops::Deref for Diagnostic {
    type Target = DiagnosticData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Diagnostic {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Diagnostic {
    pub fn into_data(self) -> DiagnosticData {
        *self.0
    }

    #[cold]
    pub(crate) fn new(span: Span, code: &'static str, msg: impl Into<String>) -> Self {
        Self(Box::new(DiagnosticData {
            span,
            code,
            message: msg.into(),
            context: vec![],
            related: vec![],
        }))
    }
    #[cold]
    pub(crate) fn syntax(span: Span, msg: impl Into<String>) -> Self {
        Self::new(span, "P0002", msg)
    }
    #[cold]
    pub(crate) fn limit(span: Span, what: &str) -> Self {
        Self::new(span, "P9001", format!("Compiler limit exceeded: {what}"))
    }
    pub(crate) fn related(mut self, at: Span, message: impl Into<String>) -> Self {
        self.related.push((at, message.into()));
        self
    }
    /// Report a dependency failure in the edited buffer while keeping
    /// the original source location for navigation.
    pub fn at_caller(&mut self, caller: Span, path: Option<&str>) {
        let origin = std::mem::replace(&mut self.span, caller);
        self.message = match path {
            Some(path) => format!("Cannot verify this buffer: {path}: {}", self.message),
            None => format!("Cannot verify this routine: {}", self.message),
        };
        self.related.push((origin, "Dependency error".into()));
    }

    pub fn describe(&self, path: &str, text: &str) -> String {
        let (line, col) = position(text, self.span.start);
        format!("{path}:{line}:{col}: {self}")
    }
}
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.code, self.message)
    }
}
impl std::error::Error for Diagnostic {}

/// Stable wire codes. Text is authored here and shared by CLI, LSP and HTTP.
pub fn problem(code: &str) -> Option<(&'static str, &'static str)> {
    let (title, body) = match code {
        "P0001" => ("Invalid token", "Check comments, string delimiters, escapes and the character at the marked position."),
        "P0002" => ("Syntax error", "Check the marked token, the preceding semicolon, and matching END_VAR and END_PROGRAM keywords."),
        "P2007" => ("Duplicate type", "Give each type a unique name. Names are case insensitive, including declarations in other files."),
        "P2008" => ("Unknown type", "Declare the type or add the file containing its FUNCTION_BLOCK or TYPE declaration to the project."),
        "P4007" => ("Variable not defined", "Declare the variable in this scope or correct its spelling. Example: VAR count : DINT; END_VAR count := count + 1;"),
        "P4012" => ("Unknown call", "Use a declared FUNCTION or call an instance of a FUNCTION_BLOCK, not its type name."),
        "P4013" => ("Duplicate declaration", "Two files may declare the same POU. Keep one declaration or rename the other and its callers."),
        "P4014" => ("Duplicate variable", "A variable name must be unique in its scope, including names in other VAR sections. Letter case does not distinguish names."),
        "P4051" => ("Invalid interval", "The lower bound must be at most the upper bound. CASE ranges must not overlap."),
        "P4052" => ("Invalid string literal", "Use a double-quoted WSTRING for characters outside Latin-1. WSTRING accepts Basic Multilingual Plane characters except surrogates."),
        "P4053" => ("Invalid CASE selector", "Use an integer or an enumeration. Convert a bit string explicitly before selecting a case."),
        "P4054" => ("State in a function", "A FUNCTION has no persistent state. Place the instance in a PROGRAM or FUNCTION_BLOCK."),
        "P4100" => ("Type mismatch", "Use compatible operand types and check the assignment target. Use an explicit conversion for a change of representation."),
        "P4101" => ("Invalid argument", "Check parameter names, directions and types. Inputs use := and outputs use =>. Supply each input at most once."),
        "P4102" => ("Invalid constant", "Use a literal or a constant expression representable by the declared type. Check widths, radix, units and range."),
        "P4103" => ("Invalid assignment", "Assign to a writable variable in the current scope. A literal, a constant and an instance output are read-only."),
        "P4104" => ("Recursive declaration", "Remove cycles from type declarations, function calls and nested block instances. Each instance needs finite storage."),
        "P4105" => ("Invalid control flow", "EXIT and CONTINUE require an enclosing loop. A FOR step cannot be zero."),
        "P4106" => ("Missing entry point", "Select exactly one declared PROGRAM for each scheduled instance."),
        "P9001" => ("Compiler limit exceeded", "Split very large expressions, declarations or programs. The compiler bounds nesting, expansion and instance storage."),
        "P9002" => ("Analysis incomplete", "An earlier error or compiler limit prevented a full check. Fix the reported errors and run the check again."),
        "P9999" => ("Unsupported language construct", "This construct has no execution semantics in IA2. Rewrite it using supported Structured Text constructs."),
        _ => return None,
    };
    Some((body, title))
}
