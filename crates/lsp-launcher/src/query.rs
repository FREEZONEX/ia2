use crate::document::{range, Location, Range, Workspace};
use ia2_st::{Declaration, DeclarationKind, PouKind, Span};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;

// Serialize query results directly from the immutable revision. A location
// list can repeat the same URI thousands of times.
#[derive(Serialize)]
#[serde(untagged)]
pub enum Answer<'a> {
    Empty,
    Definition(Location<'a>),
    Hover {
        contents: Value,
        range: Range,
    },
    Sites(Vec<Site<'a>>),
    Completion {
        #[serde(rename = "isIncomplete")]
        incomplete: bool,
        items: Vec<Completion<'a>>,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum Site<'a> {
    Highlight {
        range: Range,
    },
    Symbol {
        kind: u8,
        location: Location<'a>,
        name: &'a str,
    },
    Reference(Location<'a>),
}

#[derive(Serialize)]
pub struct Completion<'a> {
    detail: String,
    kind: u8,
    label: &'a str,
}

pub enum QueryError {
    Invalid(&'static str),
    TooManyLocations,
}

impl Workspace<'_> {
    pub fn query(&self, method: &str, params: &Value) -> Result<Answer<'_>, QueryError> {
        let uri = params["textDocument"]["uri"]
            .as_str()
            .ok_or(QueryError::Invalid("Missing document URI"))?;
        let id = self
            .file(uri)
            .ok_or(QueryError::Invalid("Document is not open"))?;
        let b = &self.buffers[id];
        if method == "textDocument/documentSymbol" {
            return sites(self.index.declarations_in(id as u32).map(|(&at, decl)| {
                let kind = match decl.kind {
                    DeclarationKind::Routine(PouKind::Function) => 12,
                    DeclarationKind::Routine(PouKind::FunctionBlock) => 5,
                    DeclarationKind::Routine(PouKind::Program) => 2,
                    DeclarationKind::Variable { constant: true, .. } => 14,
                    DeclarationKind::Variable { .. } => 13,
                    DeclarationKind::Type => 26,
                    DeclarationKind::Field => 8,
                    DeclarationKind::Variant => 22,
                };
                Site::Symbol {
                    name: self.spelling(at),
                    kind,
                    location: self.location(at),
                }
            }));
        }
        let pos = &params["position"];
        let to_u32 = |v: &Value| u32::try_from(v.as_u64()?).ok();
        let Some(byte) = to_u32(&pos["line"])
            .zip(to_u32(&pos["character"]))
            .and_then(|(line, column)| b.lines.byte(&b.text, line, column))
        else {
            return Ok(Answer::Empty);
        };
        if method == "textDocument/completion" {
            return Ok(self.complete(id as u32, byte));
        }
        let Some((site, target)) = self.index.lookup(id as u32, byte) else {
            return Ok(Answer::Empty);
        };
        match method {
            "textDocument/definition" => Ok(Answer::Definition(self.location(target))),
            "textDocument/documentHighlight" => sites(
                self.index
                    .references_in(site.file)
                    .filter(|&(_, &def)| def == target)
                    .map(|(&at, _)| Site::Highlight {
                        range: range(&b.lines, at),
                    }),
            ),
            "textDocument/references" => {
                let include = params["context"]["includeDeclaration"] == true;
                sites(
                    self.index
                        .uses(target)
                        .filter(|&at| include || at != target)
                        .map(|at| Site::Reference(self.location(at))),
                )
            }
            _ => {
                let Some(decl) = self.index.declaration(&target) else {
                    return Ok(Answer::Empty);
                };
                let detail = format!("{} — {}", self.spelling(target), self.detail(decl));
                Ok(Answer::Hover {
                    range: range(&b.lines, site),
                    contents: json!({"kind":"plaintext","value":detail}),
                })
            }
        }
    }

    fn spelling(&self, at: Span) -> &str {
        &self.buffers[at.file as usize].text[at.start as usize..at.end as usize]
    }

    fn detail(&self, decl: &Declaration) -> String {
        let kind = match decl.kind {
            DeclarationKind::Routine(PouKind::Function) => "FUNCTION",
            DeclarationKind::Routine(PouKind::FunctionBlock) => "FUNCTION_BLOCK",
            DeclarationKind::Routine(PouKind::Program) => "PROGRAM",
            DeclarationKind::Variable { section, .. } => section.direction(),
            DeclarationKind::Type => "TYPE",
            DeclarationKind::Field => "field",
            DeclarationKind::Variant => "enum member",
        };
        match decl.ty {
            Some(at) => format!("{kind} {}", self.spelling(at)),
            None => kind.to_owned(),
        }
    }

    fn complete(&self, file: u32, byte: u32) -> Answer<'_> {
        let mut seen = HashSet::new();
        let mut items = vec![];
        // Local bindings shadow globals regardless of the file open order.
        let locals = self
            .index
            .declarations_in(file)
            .filter(|(_, decl)| decl.scope.is_some_and(|s| s.start <= byte && byte < s.end));
        let globals = self
            .index
            .declarations()
            .filter(|(_, decl)| decl.scope.is_none());
        for (&at, decl) in locals.chain(globals) {
            let kind = match decl.kind {
                DeclarationKind::Routine(PouKind::Function) => 3,
                DeclarationKind::Routine(PouKind::FunctionBlock) => 7,
                DeclarationKind::Routine(PouKind::Program) => 9,
                DeclarationKind::Variable { constant: true, .. } => 21,
                DeclarationKind::Variable { .. } => 6,
                DeclarationKind::Type => 22,
                DeclarationKind::Field | DeclarationKind::Variant => continue,
            };
            let name = self.spelling(at);
            if seen.insert(name.to_ascii_uppercase()) {
                if items.len() == 1024 {
                    return Answer::Completion {
                        incomplete: true,
                        items,
                    };
                }
                items.push(Completion {
                    label: name,
                    kind,
                    detail: self.detail(decl),
                });
            }
        }
        Answer::Completion {
            incomplete: false,
            items,
        }
    }
}

// Fail the request rather than silently dropping locations.
fn sites<'a>(values: impl Iterator<Item = Site<'a>>) -> Result<Answer<'a>, QueryError> {
    let mut items = Vec::new();
    let mut uri_bytes = 0;
    for site in values {
        if let Site::Symbol { location, .. } | Site::Reference(location) = &site {
            uri_bytes += location.uri.len();
        }
        if items.len() == 4096 || uri_bytes > 4 * 1024 * 1024 {
            return Err(QueryError::TooManyLocations);
        }
        items.push(site);
    }
    Ok(Answer::Sites(items))
}
