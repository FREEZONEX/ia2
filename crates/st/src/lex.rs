use crate::{Diagnostic, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Word,
    Literal,
    Punctuation,
    Eof,
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct Token<'a> {
    pub kind: Kind,
    pub text: &'a str,
    pub span: Span,
}
impl Token<'_> {
    pub fn is(&self, spelling: &str) -> bool {
        self.text.eq_ignore_ascii_case(spelling)
    }
}

pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_TOKENS: usize = 500_000;

/// A parser needs only the current token and one token of lookahead.
/// The lexer owns no source text and never retains a full token vector.
pub(crate) struct Lexer<'a> {
    source: &'a str,
    file: u32,
    limit: usize,
    cursor: usize,
    count: usize,
    error: Option<Diagnostic>,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(
        file: u32,
        source: &'a str,
        budget: &mut crate::SourceBudget,
    ) -> Result<Self, Diagnostic> {
        let at = Span {
            file,
            start: 0,
            end: 0,
        };
        let allowance = budget.begin_file(at, source.len())?;
        if source.len() > MAX_SOURCE_BYTES {
            return Err(Diagnostic::limit(at, "4 MiB per source"));
        }
        Ok(Self {
            source,
            file,
            limit: allowance.min(MAX_TOKENS),
            cursor: if source.starts_with('\u{feff}') { 3 } else { 0 },
            count: 0,
            error: None,
        })
    }

    /// Charge the tokens actually scanned, including lookahead on a
    /// failed parse. A lexical error takes precedence over a parser error
    /// caused by an early end of input.
    pub(crate) fn finish(self, budget: &mut crate::SourceBudget) -> Result<(), Diagnostic> {
        budget.finish_file(self.count);
        self.error.map_or(Ok(()), Err)
    }

    /// On the first lexical error, stop feeding tokens.
    pub(crate) fn read(&mut self) -> Token<'a> {
        match self.scan() {
            Ok(tok) => tok,
            Err(error) => {
                let span = error.span;
                self.error = Some(error);
                self.cursor = self.source.len();
                Token {
                    kind: Kind::Eof,
                    span,
                    text: "",
                }
            }
        }
    }

    /// Resume immediately after an unchanged declaration. The caller
    /// guarantees that the final keyword ends on a token boundary.
    pub(crate) fn resume(&mut self, end: usize) {
        debug_assert!(end >= self.cursor && self.source.is_char_boundary(end));
        self.cursor = end;
    }

    fn scan(&mut self) -> Result<Token<'a>, Diagnostic> {
        let source = self.source;
        let file = self.file;
        let span = |start: usize, end: usize| Span {
            file,
            start: start as u32,
            end: end as u32,
        };
        let b = source.as_bytes();
        let mut i = self.cursor;
        while i < b.len() {
            let start = i;
            let kind = match b[i] {
                c if c.is_ascii_whitespace() => {
                    i += 1;
                    continue;
                }
                b'/' if b.get(i + 1) == Some(&b'/') => {
                    i += 2;
                    i = memchr::memchr2(b'\r', b'\n', &b[i..]).map_or(b.len(), |n| i + n);
                    continue;
                }
                b'(' if b.get(i + 1) == Some(&b'*') => {
                    i += 2;
                    let mut level = 1;
                    while let Some(skip) = memchr::memchr2(b'(', b'*', &b[i..]) {
                        i += skip;
                        match (b[i], b.get(i + 1)) {
                            (b'(', Some(b'*')) => {
                                level += 1;
                                i += 2;
                            }
                            (b'*', Some(b')')) => {
                                level -= 1;
                                i += 2;
                                if level == 0 {
                                    break;
                                }
                            }
                            _ => i += 1,
                        }
                    }
                    if level != 0 {
                        return Err(Diagnostic::new(
                            span(start, start + 2),
                            "P0001",
                            "Unterminated block comment",
                        ));
                    }
                    continue;
                }
                b'\'' | b'"' => {
                    i = quoted(b, i).ok_or_else(|| {
                        Diagnostic::new(
                            span(start, start + 1),
                            "P0001",
                            "Unterminated string literal",
                        )
                    })?;
                    Kind::Literal
                }
                b'0'..=b'9' => {
                    i = number(b, i);
                    Kind::Literal
                }
                b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                    i = word(b, i);
                    if i - start > 255 {
                        return Err(Diagnostic::limit(
                            span(start, i),
                            "identifier longer than 255 bytes",
                        ));
                    }
                    if b.get(i) == Some(&b'#') {
                        let prefix = &source[start..i];
                        i += 1;
                        if matches!(b.get(i), Some(b'\'' | b'"')) {
                            i = quoted(b, i).ok_or_else(|| {
                                Diagnostic::new(
                                    span(start, i),
                                    "P0001",
                                    "Unterminated typed string",
                                )
                            })?;
                        } else if ["D", "DATE", "DT", "DATE_AND_TIME", "TOD", "TIME_OF_DAY"]
                            .iter()
                            .any(|p| prefix.eq_ignore_ascii_case(p))
                        {
                            // A minus following the last component is a subtraction
                            // operator even without spaces. Do not consume a range's "..".
                            let mut hyphens = match keyword(prefix, &mut [0; 24]) {
                                "DT" | "DATE_AND_TIME" => 3,
                                "D" | "DATE" => 2,
                                _ => 0,
                            };
                            while i < b.len() {
                                match b[i] {
                                    b'0'..=b'9' | b':' | b'_' => {}
                                    b'.' if b.get(i + 1) != Some(&b'.') => {}
                                    b'-' if hyphens > 0 => hyphens -= 1,
                                    _ => break,
                                }
                                i += 1;
                            }
                        } else {
                            if matches!(b.get(i), Some(b'+' | b'-')) {
                                i += 1;
                            }
                            if ["T", "TIME", "LT", "LTIME"]
                                .iter()
                                .any(|p| prefix.eq_ignore_ascii_case(p))
                            {
                                while i < b.len()
                                    && (b[i].is_ascii_alphanumeric()
                                        || b[i] == b'_'
                                        || (b[i] == b'.' && b.get(i + 1) != Some(&b'.')))
                                {
                                    i += 1;
                                }
                            } else if b.get(i).is_some_and(u8::is_ascii_digit) {
                                i = number(b, i);
                            } else {
                                i = word(b, i);
                            }
                        }
                        Kind::Literal
                    } else {
                        Kind::Word
                    }
                }
                b':' | b'=' | b'<' | b'>' | b'*' | b'.' => {
                    i += 1;
                    if matches!(
                        (b[start], b.get(i)),
                        (b':', Some(b'='))
                            | (b'=', Some(b'>'))
                            | (b'<', Some(b'>' | b'='))
                            | (b'>', Some(b'='))
                            | (b'*', Some(b'*'))
                            | (b'.', Some(b'.'))
                    ) {
                        i += 1;
                    }
                    Kind::Punctuation
                }
                b';' | b',' | b'(' | b')' | b'[' | b']' | b'+' | b'-' | b'/' | b'&' | b'%' => {
                    i += 1;
                    Kind::Punctuation
                }
                _ => {
                    let c = source[i..].chars().next().expect("nonempty suffix");
                    return Err(Diagnostic::new(
                        span(i, i + c.len_utf8()),
                        "P0001",
                        format!("Unexpected character {c:?}"),
                    ));
                }
            };
            if self.count >= self.limit {
                if self.limit == MAX_TOKENS {
                    return Err(Diagnostic::limit(
                        span(start, i),
                        "500,000 tokens per source",
                    ));
                }
                // The first token past the build limit invalidates the entire
                // group. A per-file failure above only excludes this file.
                self.count += 1;
                return Err(Diagnostic::limit(
                    span(start, i),
                    "1,000,000 tokens per build",
                ));
            }
            self.count += 1;
            self.cursor = i;
            return Ok(Token {
                kind,
                text: &source[start..i],
                span: span(start, i),
            });
        }
        self.cursor = i;
        Ok(Token {
            kind: Kind::Eof,
            text: "",
            span: span(i, i),
        })
    }
}
fn quoted(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < b.len() {
        if b[i] == b[start] {
            return Some(i + 1);
        }
        if b[i] == b'$' {
            i += 1;
        }
        i += 1;
    }
    None
}
fn word(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
        i += 1;
    }
    i
}
fn digits(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'_') {
        i += 1;
    }
    i
}
fn number(b: &[u8], mut i: usize) -> usize {
    i = digits(b, i);
    if b.get(i) == Some(&b'#') {
        return word(b, i + 1);
    }
    if b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i = digits(b, i + 1);
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        i = digits(b, i);
    }
    i
}

/// All keywords and elementary types are short ASCII words. The empty
/// sentinel for a longer spelling cannot be a keyword.
pub(crate) fn keyword<'a>(text: &str, buffer: &'a mut [u8; 24]) -> &'a str {
    let Some(b) = buffer.get_mut(..text.len()) else {
        return "";
    };
    b.copy_from_slice(text.as_bytes());
    b.make_ascii_uppercase();
    std::str::from_utf8(b).expect("ASCII case folding preserves UTF-8")
}
