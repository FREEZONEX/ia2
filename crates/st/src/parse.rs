use crate::{
    ast::*,
    lex::{Kind, Lexer, Token},
    Diagnostic,
};
use std::sync::Arc;

type Result<T> = std::result::Result<T, Diagnostic>;
const MAX_DEPTH: u16 = 64;

pub fn parse<'a>(id: u32, path: &'a str, source: &'a str) -> Result<File<'a>> {
    crate::SourceBudget::default().parse(id, path, source)
}

impl crate::SourceBudget {
    pub fn parse<'a>(&mut self, id: u32, path: &'a str, source: &'a str) -> Result<File<'a>> {
        self.parse_file(id, path, source, None)
    }

    pub(crate) fn parse_file<'a>(
        &mut self,
        id: u32,
        path: &'a str,
        source: &'a str,
        previous: Option<&mut crate::link::Revision<'_>>,
    ) -> Result<File<'a>> {
        let mut lexer = Lexer::new(id, source, self)?;
        let mut p = Parser {
            current: lexer.read(),
            next: lexer.read(),
            lexer,
            depth: 0,
        };
        let result = p.file(id, path, source, previous);
        p.lexer.finish(self)?;
        result
    }
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    current: Token<'a>,
    next: Token<'a>,
    depth: u16,
}
impl<'a> Parser<'a> {
    fn file(
        &mut self,
        id: u32,
        path: &'a str,
        source: &'a str,
        mut previous: Option<&mut crate::link::Revision<'_>>,
    ) -> Result<File<'a>> {
        let mut file = File {
            id,
            path,
            source,
            pous: vec![],
            globals: vec![],
            types: vec![],
            config: None,
        };
        while self.current().kind != Kind::Eof {
            if self.take(";") {
                continue;
            }
            if self.take("TYPE") {
                while !self.take("END_TYPE") {
                    let name = self.ident()?;
                    self.require(":")?;
                    let spec = self.spec()?;
                    let init = self.initializer()?;
                    self.require(";")?;
                    file.types.push(TypeDecl { name, spec, init });
                }
            } else if self.take("VAR_GLOBAL") {
                self.variables(Section::Global, &mut file.globals)?;
            } else if self.take("CONFIGURATION") {
                if file.config.is_some() {
                    return Err(self.error("Only one CONFIGURATION is allowed"));
                }
                file.config = Some(self.config()?);
            } else {
                let start = self.current.span.start;
                if let Some(end) = previous
                    .as_deref_mut()
                    .and_then(|v| v.unchanged(source, start, self.next.text))
                {
                    self.lexer.resume(end);
                    self.current = self.lexer.read();
                    self.next = self.lexer.read();
                    continue;
                }
                if previous.as_ref().is_some_and(|v| v.restart()) {
                    break;
                }
                let (kind, end) = if self.take("PROGRAM") {
                    (PouKind::Program, "END_PROGRAM")
                } else if self.take("FUNCTION_BLOCK") {
                    (PouKind::FunctionBlock, "END_FUNCTION_BLOCK")
                } else if self.take("FUNCTION") {
                    (PouKind::Function, "END_FUNCTION")
                } else {
                    return Err(self.error(
                        "Expected a PROGRAM, FUNCTION_BLOCK, FUNCTION, TYPE or VAR_GLOBAL",
                    ));
                };
                let name = self.ident()?;
                let result = if kind == PouKind::Function {
                    self.require(":")?;
                    Some(self.spec()?)
                } else {
                    None
                };
                let mut variables = vec![];
                while let Some(section) = self.section() {
                    self.variables(section, &mut variables)?;
                }
                let body = self.block(&[end], false)?;
                let end = self.require(end)?.span.end;
                file.pous.push(Pou {
                    start,
                    name,
                    kind,
                    variables,
                    result,
                    body,
                    end,
                });
            }
        }
        if previous.is_none_or(|v| !v.skipped)
            && file.pous.is_empty()
            && file.types.is_empty()
            && file.globals.is_empty()
            && file.config.is_none()
        {
            return Err(self.error("No declarations in this source"));
        }
        Ok(file)
    }
    fn current(&self) -> Token<'a> {
        self.current
    }
    fn next(&self) -> Token<'a> {
        self.next
    }
    fn advance(&mut self) -> Token<'a> {
        let tok = self.current;
        self.current = self.next;
        self.next = self.lexer.read();
        tok
    }
    fn take(&mut self, word: &str) -> bool {
        if self.current().is(word) {
            self.advance();
            true
        } else {
            false
        }
    }
    fn require(&mut self, word: &str) -> Result<Token<'a>> {
        if self.current().is(word) {
            Ok(self.advance())
        } else {
            Err(self.error(&format!("Expected '{word}'")))
        }
    }
    fn error(&self, msg: &str) -> Diagnostic {
        let tok = self.current();
        let found = if tok.kind == Kind::Eof {
            "end of input"
        } else {
            tok.text
        };
        Diagnostic::syntax(
            tok.span,
            format!("{msg}, found '{}'", &found[..found.floor_char_boundary(64)]),
        )
    }
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_DEPTH {
            return Err(Diagnostic::limit(self.current().span, "syntax nesting"));
        }
        self.depth += 1;
        let result = f(self);
        self.depth -= 1;
        result
    }
    fn ident(&mut self) -> Result<Name<'a>> {
        let tok = self.current();
        if tok.kind != Kind::Word || reserved(tok.text) {
            return Err(self.error("Expected an identifier"));
        }
        self.advance();
        Ok(Name {
            text: tok.text,
            span: tok.span,
        })
    }
    fn section(&mut self) -> Option<Section> {
        for (name, sec) in [
            ("VAR", Section::Local),
            ("VAR_INPUT", Section::Input),
            ("VAR_OUTPUT", Section::Output),
            ("VAR_IN_OUT", Section::InOut),
            ("VAR_TEMP", Section::Temp),
            ("VAR_EXTERNAL", Section::External),
        ] {
            if self.take(name) {
                return Some(sec);
            }
        }
        None
    }
    fn variables(&mut self, section: Section, out: &mut Vec<Variable<'a>>) -> Result<()> {
        let retain = self.take("RETAIN");
        let constant = !retain && self.take("CONSTANT");
        if !retain && !constant {
            self.take("NON_RETAIN");
        }
        while !self.take("END_VAR") {
            self.declaration(section, retain, constant, out)?;
        }
        Ok(())
    }
    fn declaration(
        &mut self,
        section: Section,
        retain: bool,
        constant: bool,
        out: &mut Vec<Variable<'a>>,
    ) -> Result<()> {
        // Most declarations bind just one name. Keep the last name on
        // the stack and move the shared spec into it without a refcount bump.
        let mut name = self.ident()?;
        let mut names = Vec::new();
        while self.take(",") {
            names.push(name);
            name = self.ident()?;
        }
        if self.take("AT") {
            return Err(Diagnostic::new(
                self.current().span,
                "P9999",
                "Located variables are not mapped. Bind a plain variable in iomap.toml.",
            ));
        }
        self.require(":")?;
        let spec = Arc::new(self.spec()?);
        let init = self.initializer()?.map(Arc::new);
        self.require(";")?;
        let var = Variable {
            name,
            section,
            retain,
            constant,
            spec,
            init,
        };
        out.extend(names.into_iter().map(|name| Variable {
            name,
            ..var.clone()
        }));
        out.push(var);
        Ok(())
    }
    fn initializer(&mut self) -> Result<Option<Expr<'a>>> {
        if self.take(":=") {
            Ok(Some(self.expr(0)?))
        } else {
            Ok(None)
        }
    }
    fn integer(&mut self) -> Result<i64> {
        let neg = self.take("-");
        if !neg {
            self.take("+");
        }
        let tok = self.advance();
        let text = tok.text.replace('_', "");
        let signed = if neg { format!("-{text}") } else { text };
        signed
            .parse()
            .map_err(|_| Diagnostic::syntax(tok.span, "Expected an integer bound"))
    }
    fn range(&mut self) -> Result<Extent<'a>> {
        let lo = self.expr(0)?;
        self.require("..")?;
        let hi = self.expr(0)?;
        Ok((lo, hi))
    }
    fn spec(&mut self) -> Result<Spec<'a>> {
        let tok = self.current();
        if tok.kind != Kind::Word && !tok.is("(") {
            return Err(self.error("Expected a type"));
        }
        let name = Name {
            text: if tok.is("(") { "ENUM" } else { tok.text },
            span: tok.span,
        };
        self.advance();
        let shape = if tok.is("ARRAY") {
            self.require("[")?;
            let open = self.current().is("*");
            let mut dims = Vec::new();
            let mut rank = 0;
            loop {
                rank += 1;
                if rank > usize::from(MAX_DEPTH) {
                    return Err(Diagnostic::limit(tok.span, "array dimensions"));
                }
                if open {
                    self.require("*")?;
                } else {
                    dims.push(self.range()?);
                }
                if !self.take(",") {
                    break;
                }
            }
            self.require("]")?;
            self.require("OF")?;
            let element = Box::new(self.nested(Self::spec)?);
            if open {
                Shape::OpenArray(rank, element)
            } else {
                Shape::Array(dims, element)
            }
        } else if tok.is("STRUCT") {
            let mut fields = vec![];
            self.nested(|p| {
                while !p.take("END_STRUCT") {
                    p.declaration(Section::Local, false, false, &mut fields)?;
                }
                Ok(())
            })?;
            Shape::Struct(fields)
        } else if tok.is("(") {
            let mut variants = vec![];
            loop {
                let id = self.ident()?;
                let val = if self.take(":=") {
                    Some(self.integer()?)
                } else {
                    None
                };
                variants.push((id, val));
                if !self.take(",") {
                    break;
                }
            }
            self.require(")")?;
            Shape::Enum(variants)
        } else if (tok.is("STRING") || tok.is("WSTRING")) && self.take("[") {
            let len = self.expr(0)?;
            self.require("]")?;
            let ty = if tok.is("STRING") {
                crate::Scalar::Str
            } else {
                crate::Scalar::Wstr
            };
            Shape::Text(ty, Box::new(len))
        } else if self.take("(") {
            let range = self.range()?;
            self.require(")")?;
            Shape::Range(Box::new(range))
        } else {
            crate::Scalar::from_name(tok.text).map_or(Shape::Named, Shape::Scalar)
        };
        Ok(Spec { name, shape })
    }
    /// Read an explicit single-resource configuration for loose ST. Project
    /// builds take their schedule directly from tasks.toml.
    fn config(&mut self) -> Result<Config<'a>> {
        self.ident()?;
        let mut tasks = std::collections::HashMap::new();
        let resource = self.take("RESOURCE");
        if resource {
            self.ident()?;
            self.require("ON")?;
            self.ident()?;
        }
        while self.take("TASK") {
            let name = self.ident()?;
            self.require("(")?;
            let mut interval = None;
            let mut priority = None;
            loop {
                if self.take("INTERVAL") {
                    if interval.is_some() {
                        return Err(self.error("Duplicate task interval"));
                    }
                    self.require(":=")?;
                    let raw = self.advance();
                    let us = raw
                        .text
                        .split_once('#')
                        .filter(|(tag, _)| {
                            tag.eq_ignore_ascii_case("T") || tag.eq_ignore_ascii_case("TIME")
                        })
                        .and_then(|(_, s)| crate::literal::duration(s, false))
                        .filter(|ms| *ms > 0)
                        .and_then(|ms| (ms as u64).checked_mul(1000))
                        .ok_or_else(|| {
                            Diagnostic::new(raw.span, "P4102", "Expected a positive TIME interval")
                        })?;
                    interval = Some(us);
                } else if self.take("PRIORITY") {
                    if priority.is_some() {
                        return Err(self.error("Duplicate task priority"));
                    }
                    self.require(":=")?;
                    let value = self.integer()?;
                    if value < 0 {
                        return Err(self.error("Expected a nonnegative priority"));
                    }
                    priority = Some(value);
                } else {
                    return Err(self.error("Expected INTERVAL or PRIORITY"));
                }
                if !self.take(",") {
                    break;
                }
            }
            self.require(")")?;
            self.require(";")?;
            if tasks
                .insert(name.text.to_ascii_uppercase(), interval.unwrap_or_default())
                .is_some()
            {
                return Err(Diagnostic::new(name.span, "P4013", "Duplicate task name"));
            }
        }
        if !self.take("PROGRAM") {
            return Err(Diagnostic::new(
                self.current().span,
                "P4106",
                "Expected one PROGRAM binding in CONFIGURATION",
            ));
        }
        self.ident()?;
        let interval_us = if self.take("WITH") {
            let task = self.ident()?;
            *tasks
                .get(&task.text.to_ascii_uppercase())
                .ok_or_else(|| Diagnostic::new(task.span, "P4106", "Unknown task"))?
        } else {
            0
        };
        self.require(":")?;
        let program = self.ident()?;
        self.require(";")?;
        if self.current().is("PROGRAM") {
            return Err(Diagnostic::new(
                self.current().span,
                "P4106",
                "Use tasks.toml to schedule multiple PROGRAMs",
            ));
        }
        if resource {
            self.require("END_RESOURCE")?;
        }
        self.require("END_CONFIGURATION")?;
        Ok(Config {
            program,
            interval_us,
        })
    }
    fn block(&mut self, until: &[&str], case: bool) -> Result<Vec<Statement<'a>>> {
        self.nested(|p| {
            // Many CASE arms have one label and one assignment. Avoid
            // allocating four of each before seeing another one.
            let mut out = Vec::with_capacity(usize::from(case));
            loop {
                if p.take(";") {
                    continue;
                }
                let tok = p.current();
                if until.iter().any(|word| tok.is(word)) {
                    break;
                }
                if case
                    && (tok.kind == Kind::Literal
                        || tok.is("-")
                        || tok.is("+")
                        || (tok.kind == Kind::Word
                            && [":", ",", ".."].iter().any(|s| p.next().is(s))))
                {
                    break;
                }
                let kind = p.statement()?;
                p.require(";")?;
                out.push(Statement {
                    span: tok.span,
                    kind,
                });
            }
            Ok(out)
        })
    }
    fn statement(&mut self) -> Result<StatementKind<'a>> {
        use StatementKind::*;
        if self.take("EXIT") {
            return Ok(Exit);
        }
        if self.take("CONTINUE") {
            return Ok(Continue);
        }
        if self.take("RETURN") {
            return Ok(Return);
        }
        if self.take("IF") {
            let mut arms = vec![];
            loop {
                let test = self.expr(0)?;
                self.require("THEN")?;
                arms.push((test, self.block(&["ELSIF", "ELSE", "END_IF"], false)?));
                if !self.take("ELSIF") {
                    break;
                }
            }
            let fallback = if self.take("ELSE") {
                self.block(&["END_IF"], false)?
            } else {
                vec![]
            };
            self.require("END_IF")?;
            return Ok(If(arms, fallback));
        }
        if self.take("CASE") {
            let selector = self.expr(0)?;
            self.require("OF")?;
            let mut arms = vec![];
            while !self.current().is("ELSE") && !self.current().is("END_CASE") {
                let mut labels = Vec::with_capacity(1);
                loop {
                    let start = self.expr(0)?;
                    let end = if self.take("..") {
                        Some(self.expr(0)?)
                    } else {
                        None
                    };
                    labels.push((start, end));
                    if !self.take(",") {
                        break;
                    }
                }
                self.require(":")?;
                let body = self.block(&["ELSE", "END_CASE"], true)?;
                arms.push(CaseArm { labels, body });
            }
            let fallback = if self.take("ELSE") {
                self.block(&["END_CASE"], false)?
            } else {
                vec![]
            };
            self.require("END_CASE")?;
            return Ok(Case(selector, arms, fallback));
        }
        if self.take("FOR") {
            let variable = self.ident()?;
            self.require(":=")?;
            let start = self.expr(0)?;
            self.require("TO")?;
            let end = self.expr(0)?;
            let step = if self.take("BY") {
                Some(self.expr(0)?)
            } else {
                None
            };
            self.require("DO")?;
            let body = self.block(&["END_FOR"], false)?;
            self.require("END_FOR")?;
            return Ok(For(Box::new(crate::ast::For {
                variable,
                start,
                end,
                step,
                body,
            })));
        }
        if self.take("WHILE") {
            let test = self.expr(0)?;
            self.require("DO")?;
            let body = self.block(&["END_WHILE"], false)?;
            self.require("END_WHILE")?;
            return Ok(While(test, body));
        }
        if self.take("REPEAT") {
            let body = self.block(&["UNTIL"], false)?;
            self.require("UNTIL")?;
            let cond = self.expr(0)?;
            self.require("END_REPEAT")?;
            return Ok(Repeat(body, cond));
        }
        let name = self.ident()?;
        let target = self.path(name)?;
        if self.take("(") {
            return Ok(Call(target, self.args()?));
        }
        self.require(":=")?;
        Ok(Assign(target, self.expr(0)?))
    }
    fn path(&mut self, root: Name<'a>) -> Result<Expr<'a>> {
        let mut parts = Vec::new();
        loop {
            if self.take(".") {
                parts.push(Part::Field(self.ident()?));
            } else if self.take("[") {
                loop {
                    parts.push(Part::Index(self.expr(0)?));
                    if !self.take(",") {
                        break;
                    }
                }
                self.require("]")?;
            } else {
                break;
            }
        }
        Expr::new(root.span, ExprKind::Path(root.text, parts))
    }
    fn args(&mut self) -> Result<Vec<Argument<'a>>> {
        let mut args = Vec::new();
        if self.take(")") {
            return Ok(args);
        }
        loop {
            let (name, output) = if self.next().is(":=") || self.next().is("=>") {
                let name = self.ident()?;
                (Some(name), self.advance().is("=>"))
            } else {
                (None, false)
            };
            args.push(Argument {
                name,
                output,
                value: self.expr(0)?,
            });
            if !self.take(",") {
                break;
            }
        }
        self.require(")")?;
        Ok(args)
    }
    fn expr(&mut self, min: u8) -> Result<Expr<'a>> {
        self.nested(|p| {
            let tok = p.current();
            let span = tok.span;
            let mut lhs = if tok.is("-") || tok.is("+") || tok.is("NOT") {
                p.advance();
                let rhs = p.expr(8)?;
                Expr::new(span, ExprKind::Unary(tok.text, Box::new(rhs)))?
            } else if p.take("(") {
                if p.next().is(":=") {
                    Expr::new(span, ExprKind::Record(p.args()?))?
                } else {
                    let inner = p.expr(0)?;
                    p.require(")")?;
                    inner
                }
            } else if p.take("[") {
                let mut list = vec![];
                loop {
                    let repeat = p.current().kind == Kind::Literal && p.next().is("(");
                    let count = if repeat {
                        let at = p.current().span;
                        let count = p.integer()?;
                        if !(1..=65535).contains(&count) {
                            return Err(Diagnostic::limit(
                                at,
                                "array repeat count must be 1..65535",
                            ));
                        }
                        p.require("(")?;
                        count as usize
                    } else {
                        1
                    };
                    list.push((count, p.expr(0)?));
                    if repeat {
                        p.require(")")?;
                    }
                    if !p.take(",") {
                        break;
                    }
                }
                p.require("]")?;
                Expr::new(span, ExprKind::List(list))?
            } else if tok.kind == Kind::Literal || tok.is("TRUE") || tok.is("FALSE") {
                p.advance();
                Expr::new(span, ExprKind::Literal(tok.text))?
            } else if tok.kind == Kind::Word && p.next().is("(") {
                p.advance();
                p.advance();
                Expr::new(span, ExprKind::Call(tok.text, p.args()?))?
            } else {
                let root = p.ident()?;
                p.path(root)?
            };
            loop {
                let op = p.current();
                let Some(power) = binding(op) else {
                    break;
                };
                if power < min {
                    break;
                }
                p.advance();
                let rhs = p.expr(power + 1)?;
                lhs = Expr::new(op.span, ExprKind::Binary(op.text, Box::new((lhs, rhs))))?;
            }
            Ok(lhs)
        })
    }
}

// Syntax nesting alone does not bound a left-associative expression.
// Include calls, indexing and initializers in the tree height as well.
impl<'a> Expr<'a> {
    fn new(span: crate::Span, kind: ExprKind<'a>) -> Result<Self> {
        use ExprKind::*;
        let mut depth = 1;
        let mut may_call = matches!(kind, Call(..));
        let mut child = |e: &Expr<'a>| {
            depth = depth.max(e.depth + 1);
            may_call |= e.may_call;
        };
        match &kind {
            Literal(_) => {}
            Path(_, parts) => {
                for part in parts {
                    if let Part::Index(i) = part {
                        child(i)
                    }
                }
            }
            Call(_, args) | Record(args) => {
                for a in args {
                    child(&a.value)
                }
            }
            Unary(_, e) => child(e),
            Binary(_, pair) => {
                child(&pair.0);
                child(&pair.1);
            }
            List(items) => {
                for (_, e) in items {
                    child(e)
                }
            }
        }
        if depth > MAX_DEPTH {
            return Err(Diagnostic::limit(span, "expression tree depth"));
        }
        Ok(Self {
            kind,
            span,
            depth,
            may_call,
        })
    }
}

fn binding(t: Token<'_>) -> Option<u8> {
    Some(match t.text {
        "=" | "<>" => 4,
        "<" | "<=" | ">" | ">=" => 5,
        "+" | "-" => 6,
        "*" | "/" => 7,
        "**" => 9,
        "&" => 3,
        _ if t.is("OR") || t.is("OR_ELSE") => 1,
        _ if t.is("XOR") => 2,
        _ if t.is("AND") || t.is("AND_THEN") => 3,
        _ if t.is("MOD") => 7,
        _ => return None,
    })
}

const RESERVED: &[&str] = &[
    "PROGRAM",
    "END_PROGRAM",
    "FUNCTION",
    "END_FUNCTION",
    "FUNCTION_BLOCK",
    "END_FUNCTION_BLOCK",
    "VAR",
    "VAR_INPUT",
    "VAR_OUTPUT",
    "VAR_IN_OUT",
    "VAR_TEMP",
    "VAR_EXTERNAL",
    "VAR_GLOBAL",
    "END_VAR",
    "IF",
    "THEN",
    "ELSE",
    "ELSIF",
    "END_IF",
    "CASE",
    "OF",
    "END_CASE",
    "WHILE",
    "DO",
    "END_WHILE",
    "FOR",
    "TO",
    "BY",
    "END_FOR",
    "REPEAT",
    "UNTIL",
    "END_REPEAT",
    "EXIT",
    "RETURN",
    "CONTINUE",
    "TYPE",
    "END_TYPE",
    "STRUCT",
    "END_STRUCT",
    "ARRAY",
    "RETAIN",
    "CONSTANT",
    "TRUE",
    "FALSE",
    "AND",
    "OR",
    "XOR",
    "MOD",
    "NOT",
    "AND_THEN",
    "OR_ELSE",
    "AT",
    "NON_RETAIN",
    "CONFIGURATION",
    "END_CONFIGURATION",
    "END_RESOURCE",
];

/// Most identifier references cannot be keywords. Index the possible last
/// letters for each (length, first letter) at compile time. ASCII case
/// differs in bit 5. Collisions with digits or '_' still require a full match.
fn reserved(s: &str) -> bool {
    type Endings = [[u32; 32]; 25];
    const fn index(mut endings: Endings, mut words: &[&str]) -> Endings {
        while let [word, rest @ ..] = words {
            let b = word.as_bytes();
            assert!(b.len() >= 2 && word.is_ascii());
            endings[b.len()][(b[0] & 31) as usize] |= 1 << (b[b.len() - 1] & 31);
            words = rest;
        }
        endings
    }
    const KEYWORDS: Endings = index([[0; 32]; 25], RESERVED);
    const ENDINGS: Endings = index(KEYWORDS, crate::Scalar::SPELLINGS);

    let [first, .., last] = s.as_bytes() else {
        return false;
    };
    if s.len() >= ENDINGS.len() || ENDINGS[s.len()][(first & 31) as usize] & (1 << (last & 31)) == 0
    {
        return false;
    }
    let matches = |name: &&str| name.eq_ignore_ascii_case(s);
    RESERVED.iter().any(matches) || crate::Scalar::SPELLINGS.iter().any(matches)
}
