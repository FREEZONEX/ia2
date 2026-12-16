//! A project snapshot with client-owned overlays. Each compiler index belongs
//! to exactly one revision. A document URI is always an opaque key.
use ia2_st::{Diagnostic, LineIndex, Navigation, SourceBudget, Span};
use serde::Serialize;
use serde_json::{json, Value};
use std::{borrow::Cow, collections::HashMap};

const MAX_DOCUMENTS: usize = 64;
const MAX_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;

pub struct Source {
    pub uri: String,
    pub tag: String,
    pub text: String,
}

pub struct Snapshot<'a> {
    budget: SourceBudget,
    files: Vec<ia2_st::File<'a>>,
}

impl<'a> Snapshot<'a> {
    // Saved syntax errors have no tree, but the source and tokens they
    // consumed still count. A full group is reparsed in open-first order.
    pub fn parse(sources: &'a [Source]) -> Option<Self> {
        if sources.is_empty() {
            return None;
        }
        let mut budget = SourceBudget::default();
        let mut files = Vec::with_capacity(sources.len());
        for (id, source) in sources.iter().enumerate() {
            match budget.parse(id as u32, &source.uri, &source.text) {
                Ok(file) => files.push(file),
                Err(_) if budget.exceeded() => return None,
                Err(_) => {}
            }
        }
        Some(Self { budget, files })
    }
}

#[derive(Default)]
pub struct Workspace<'a> {
    pub(super) buffers: Vec<Buffer<'a>>,
    parsed: Option<&'a Snapshot<'a>>,
    library: Option<ia2_st::Library<'a>>,
    pub(super) index: Navigation,
    // Move the saved buffer aside on didOpen. didClose restores both its
    // text and its revision, without filesystem access or a second copy.
    shadowed: HashMap<String, Buffer<'a>>,
}

enum Revision {
    Saved(String),
    Open(i64),
    Rejected(i64),
    // A refused 65th document can hide a saved file, but must never take
    // an editing slot away from a document which already has one.
    Waiting(i64),
}

impl Revision {
    fn version(&self) -> Option<i64> {
        match self {
            Self::Saved(_) => None,
            Self::Open(v) | Self::Rejected(v) | Self::Waiting(v) => Some(*v),
        }
    }
}

pub(super) struct Buffer<'a> {
    pub uri: String,
    pub text: Cow<'a, str>,
    pub lines: LineIndex,
    revision: Revision,
    diagnostics: Vec<Value>,
}

impl<'a> Buffer<'a> {
    fn new(uri: String, text: Cow<'a, str>, revision: Revision) -> Self {
        Self {
            uri,
            lines: LineIndex::new(&text),
            text,
            revision,
            diagnostics: vec![],
        }
    }
}

#[derive(Serialize)]
struct Position {
    character: u32,
    line: u32,
}

#[derive(Serialize)]
pub(super) struct Range {
    end: Position,
    start: Position,
}

#[derive(Serialize)]
pub(super) struct Location<'a> {
    #[serde(rename = "ia2Version", skip_serializing_if = "Option::is_none")]
    version: Option<&'a str>,
    range: Range,
    pub(super) uri: &'a str,
}

pub(super) fn range(index: &LineIndex, span: Span) -> Range {
    let at = |b| {
        let (line, character) = index.coordinate(b);
        Position { line, character }
    };
    Range {
        start: at(span.start),
        end: at(span.end),
    }
}

fn publish(uri: &str, version: Option<i64>, diagnostics: &[Value]) -> Value {
    let mut params = json!({"uri":uri,"diagnostics":diagnostics});
    if let Some(version) = version {
        params["version"] = version.into();
    }
    json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":params})
}

impl<'a> Workspace<'a> {
    pub fn new(sources: &'a [Source], parsed: Option<&'a Snapshot<'a>>) -> Self {
        let buffers = sources
            .iter()
            .map(|s| {
                Buffer::new(
                    s.uri.clone(),
                    Cow::Borrowed(&s.text),
                    Revision::Saved(s.tag.clone()),
                )
            })
            .collect();
        Self {
            buffers,
            parsed,
            ..Self::default()
        }
    }

    pub(super) fn file(&self, uri: &str) -> Option<usize> {
        self.buffers.iter().position(|v| v.uri == uri)
    }

    pub(super) fn location(&self, at: Span) -> Location<'_> {
        let buffer = &self.buffers[at.file as usize];
        Location {
            range: range(&buffer.lines, at),
            uri: &buffer.uri,
            version: match &buffer.revision {
                Revision::Saved(tag) => Some(tag),
                _ => None,
            },
        }
    }

    fn diagnostic(&self, d: Diagnostic) -> Value {
        let d = d.into_data();
        let related: Vec<_> = d
            .related
            .into_iter()
            .map(|(at, message)| {
                json!({
                    "location":self.location(at),"message":message
                })
            })
            .collect();
        json!({
            "range":range(&self.buffers[d.span.file as usize].lines,d.span),
            "severity":1,"source":"ia2-st","message":d.message,"code":d.code,
            "relatedInformation":related,
            "data":{"context":d.context,"explanation":ia2_st::problem(d.code).map(|p|p.0)}
        })
    }

    pub fn notify(&mut self, method: &str, mut params: Value) -> Option<Vec<Value>> {
        // Transfer a full edit directly from the JSON frame to this revision.
        let mut doc = params.get_mut("textDocument")?.take();
        let opened = doc.get_mut("text").map(Value::take);
        let uri = doc["uri"]
            .as_str()
            .filter(|u| !u.is_empty() && u.len() <= 8192 && !u.chars().any(char::is_control))?;
        let file = self.file(uri);
        let previous = file.and_then(|id| self.buffers[id].revision.version());
        if method == "textDocument/didClose" {
            previous?;
            if let Some(original) = self.shadowed.remove(uri) {
                self.library = None;
                self.buffers[file?] = original;
            } else {
                self.buffers.remove(file?);
            }
            let mut messages = vec![publish(uri, None, &[])];
            self.recheck(None, &mut messages);
            return Some(messages);
        }
        let version = doc["version"].as_i64()?;
        let text = match method {
            "textDocument/didOpen" if previous.is_none() => opened?,
            "textDocument/didChange" if previous? < version => {
                let change = params
                    .get_mut("contentChanges")?
                    .as_array_mut()?
                    .last_mut()?;
                if !change["range"].is_null() {
                    return None;
                }
                change.get_mut("text")?.take()
            }
            _ => return None,
        };

        let Value::String(text) = text else {
            return None;
        };
        let mut messages = Vec::new();
        let others = self.buffers.iter().filter(|b| {
            matches!(b.revision, Revision::Open(_) | Revision::Rejected(_)) && b.uri != uri
        });
        let count = others.clone().count();
        let bytes: usize = others.map(|b| b.text.len()).sum();
        let rejected = count >= MAX_DOCUMENTS || bytes + text.len() > MAX_DOCUMENT_BYTES;
        let buffer = if rejected {
            let limit = json!({"code":"P9001","severity":1,"source":"ia2-st",
                "range":range(&LineIndex::new(""),Span::default()),
                "message":"Too many open buffers or too much source text. Close documents or reduce the edit size."});
            messages.push(publish(uri, Some(version), &[limit]));
            if file.is_none() && count >= MAX_DOCUMENTS {
                return Some(messages);
            }
            // Never fall back to old client text or a saved revision on a
            // rejected edit. Keep the version to allow a smaller full update.
            Buffer::new(
                uri.to_owned(),
                Cow::Borrowed(""),
                if count >= MAX_DOCUMENTS {
                    Revision::Waiting(version)
                } else {
                    Revision::Rejected(version)
                },
            )
        } else {
            Buffer::new(uri.to_owned(), Cow::Owned(text), Revision::Open(version))
        };
        let changed = file.unwrap_or(self.buffers.len());
        if let Some(i) = file {
            let old = std::mem::replace(&mut self.buffers[i], buffer);
            if matches!(old.revision, Revision::Saved(_)) {
                self.library = None;
                self.shadowed.insert(uri.to_owned(), old);
            }
        } else {
            self.buffers.push(buffer);
        }
        self.recheck(Some(changed), &mut messages);
        Some(messages)
    }

    fn analyze(&mut self, errors: &mut Vec<Diagnostic>) -> Result<Navigation, Diagnostic> {
        let mut budget = SourceBudget::default();
        let mut files = Vec::new();
        // Open files have priority. A refused edit has no syntax tree.
        let buffers = self.buffers.iter().enumerate();
        for (id, b) in buffers
            .clone()
            .filter(|(_, b)| matches!(b.revision, Revision::Open(_)))
        {
            match budget.parse(id as u32, &b.uri, &b.text) {
                Ok(f) => files.push(f),
                Err(e) if budget.exceeded() => return Err(e),
                Err(e) => errors.push(e),
            }
        }
        let saved = |id: usize| matches!(self.buffers[id].revision, Revision::Saved(_));
        if let Some(snapshot) = self.parsed.filter(|s| budget.fits(&s.budget)) {
            let library = self.library.get_or_insert_with(|| {
                ia2_st::Library::new(
                    snapshot
                        .files
                        .iter()
                        .filter(|f| saved(f.id as usize))
                        .collect(),
                )
            });
            return Ok(library.analyze(&files));
        }
        // The upper bound includes shadowed sources. A fresh pass may
        // still fit and, on failure, locates the precise limit.
        self.library = None;
        for (id, b) in buffers.filter(|(id, _)| saved(*id)) {
            match budget.parse(id as u32, &b.uri, &b.text) {
                Ok(f) => files.push(f),
                Err(e) if budget.exceeded() => return Err(e),
                Err(_) => {}
            }
        }
        Ok(ia2_st::analyze(&files).into())
    }

    fn recheck(&mut self, changed: Option<usize>, messages: &mut Vec<Value>) {
        self.index = Navigation::default();
        let mut errors = Vec::new();
        match self.analyze(&mut errors) {
            Ok(mut index) => {
                errors.extend(index.take_diagnostics());
                self.index = index;
            }
            Err(limit) => {
                // A partial namespace could bind a name to the wrong POU.
                // Keep navigation empty until the whole group fits again.
                self.library = None;
                for (id, buffer) in self.buffers.iter().enumerate() {
                    if matches!(buffer.revision, Revision::Open(_)) {
                        let mut error = limit.clone();
                        if id != error.span.file as usize {
                            error.at_caller(
                                Span {
                                    file: id as u32,
                                    ..Span::default()
                                },
                                Some(&self.buffers[limit.span.file as usize].uri),
                            );
                        }
                        errors.push(error);
                    }
                }
            }
        }
        let mut by_file: HashMap<usize, Vec<Value>> = HashMap::new();
        for error in errors {
            let id = error.span.file as usize;
            if matches!(self.buffers[id].revision, Revision::Open(_)) {
                by_file.entry(id).or_default().push(self.diagnostic(error));
            }
        }
        // Acknowledge the edited revision first. Publish changed diagnostics
        // for dependents too, including empty lists when an error was fixed.
        for i in changed
            .into_iter()
            .chain((0..self.buffers.len()).filter(|&i| Some(i) != changed))
        {
            let b = &mut self.buffers[i];
            let Revision::Open(version) = b.revision else {
                continue;
            };
            let diagnostics = by_file.remove(&i).unwrap_or_default();
            if Some(i) == changed || b.diagnostics != diagnostics {
                b.diagnostics = diagnostics;
                messages.push(publish(&b.uri, Some(version), &b.diagnostics));
            }
        }
    }
}
