//! Only the presentation boundary translates diagnostics to Monaco.
use crate::{fbd_transpile, ld_transpile, lookup_problem_explanation, sfc_transpile, EngineError};
use ia2_st::{Diagnostic, LineIndex};
use project::{PouLanguage, ProjectStore};
use serde::Serialize;
use std::borrow::Cow;
use std::cell::OnceCell;
use std::sync::Arc;
use ts_rs::TS;

/// One-based lines and UTF-16 columns. Diagrams also carry element locations.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct CheckDiagnostic {
    pub severity: String,
    pub code: String,
    pub message: String,
    pub start_line: u32,
    pub start_column: u32,
    pub end_line: u32,
    pub end_column: u32,
    /// Extra context fragments (e.g. `"variable=ghost"`).
    #[serde(default)]
    pub context: Vec<String>,
    /// Secondary labels pointing at related source locations — the
    /// canonical "did you mean: counter?" / "first declared here"
    /// pattern. Empty for diagnostics without related info.
    #[serde(default)]
    pub related: Vec<DiagnosticRelated>,
    /// Language diagnostic explanation. Diagram errors are self-contained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    /// For LD POUs only: which LD element this diagnostic originated
    /// from. `None` for ST / FBD / SFC POUs and for diagnostics on
    /// boilerplate lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ld_location: Option<ld_transpile::LdLocation>,
    /// For FBD POUs only: which block / output binding / variable
    /// declaration this diagnostic originated from. `None` for other
    /// languages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fbd_location: Option<fbd_transpile::FbdLocation>,
    /// For SFC POUs only: which step / action / transition / variable
    /// the diagnostic originated from. `None` for other languages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sfc_location: Option<sfc_transpile::SfcLocation>,
}

/// One secondary label on a diagnostic. Both Monaco's
/// `relatedInformation` and our graphical-editor banners render these
/// as clickable jumps from the primary diagnostic to the related
/// source location — that's what makes "did you mean: foo?" useful
/// instead of just informative.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct DiagnosticRelated {
    pub message: String,
    pub start_line: u32,
    pub start_column: u32,
    pub end_line: u32,
    pub end_column: u32,
    /// Same dispatch as the parent diagnostic. The related label
    /// usually lives on the SAME source as the primary, but we still
    /// run it through the source map so jumps from the editor land in
    /// the right graphical element.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ld_location: Option<ld_transpile::LdLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fbd_location: Option<fbd_transpile::FbdLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sfc_location: Option<sfc_transpile::SfcLocation>,
}

pub(crate) enum SourceMapKind {
    None,
    Ld(ld_transpile::LdSourceMap),
    Fbd(fbd_transpile::FbdSourceMap),
    Sfc(sfc_transpile::SfcSourceMap),
}

struct Buffer<'a> {
    path: &'a str,
    source: Cow<'a, str>,
    map: SourceMapKind,
    lines: OnceCell<LineIndex>,
}

impl Buffer<'_> {
    fn position(&self, byte: u32) -> (u32, u32) {
        if byte == 0 {
            return (1, 1);
        }
        let lines = self.lines.get_or_init(|| LineIndex::new(&self.source));
        let (line, column) = lines.coordinate(byte);
        (line + 1, column + 1)
    }
}

fn prepare<'a>(
    path: &'a str,
    source: &'a str,
    language: PouLanguage,
) -> Result<Buffer<'a>, Box<CheckDiagnostic>> {
    let (st, map) = match language {
        PouLanguage::St => {
            return Ok(Buffer {
                path,
                source: Cow::Borrowed(source),
                map: SourceMapKind::None,
                lines: OnceCell::new(),
            })
        }
        PouLanguage::Ld => {
            let p = serde_json::from_str(source)
                .map_err(|e| Box::new(synthetic_parse_diag("LD-PARSE", "LD", &e)))?;
            if let Some(clash) = ld_transpile::instance_name_clash(&p) {
                return Err(Box::new(CheckDiagnostic {
                    ld_location: Some(clash.location.clone()),
                    ..synthetic_transpile_diag("LD-TRANSPILE", &clash.into())
                }));
            }
            let (st, map) = ld_transpile::transpile_to_st_with_map(&p)
                .map_err(|e| Box::new(synthetic_transpile_diag("LD-TRANSPILE", &e)))?;
            (st, SourceMapKind::Ld(map))
        }
        PouLanguage::Fbd => {
            let p = serde_json::from_str(source)
                .map_err(|e| Box::new(synthetic_parse_diag("FBD-PARSE", "FBD", &e)))?;
            if let Some(clash) = fbd_transpile::instance_name_clash(&p) {
                return Err(Box::new(CheckDiagnostic {
                    fbd_location: Some(clash.location.clone()),
                    ..synthetic_transpile_diag("FBD-TRANSPILE", &clash.into())
                }));
            }
            let (st, map) = fbd_transpile::transpile_to_st_with_map(&p)
                .map_err(|e| Box::new(synthetic_transpile_diag("FBD-TRANSPILE", &e)))?;
            (st, SourceMapKind::Fbd(map))
        }
        PouLanguage::Sfc => {
            let p = serde_json::from_str(source)
                .map_err(|e| Box::new(synthetic_parse_diag("SFC-PARSE", "SFC", &e)))?;
            let (st, map) = sfc_transpile::transpile_to_st_with_map(&p)
                .map_err(|e| Box::new(synthetic_transpile_diag("SFC-TRANSPILE", &e)))?;
            (st, SourceMapKind::Sfc(map))
        }
    };
    Ok(Buffer {
        path,
        source: Cow::Owned(st),
        lines: OnceCell::new(),
        map,
    })
}

/// Project builds use the same emitter and diagram coordinates as Check.
/// Move ST out of the project snapshot without copying its source.
pub(crate) fn lower_source(
    source: String,
    language: PouLanguage,
) -> Result<(String, SourceMapKind), EngineError> {
    if language == PouLanguage::St {
        return Ok((source, SourceMapKind::None));
    }
    let lowered = prepare("", &source, language).map_err(|d| EngineError::Parse(d.message))?;
    Ok((lowered.source.into_owned(), lowered.map))
}

pub fn check(source: &str) -> Vec<CheckDiagnostic> {
    check_pou_source(source, PouLanguage::St)
}
pub fn check_pou_source(source: &str, language: PouLanguage) -> Vec<CheckDiagnostic> {
    let buffer = match prepare("", source, language) {
        Ok(b) => b,
        Err(d) => return vec![*d],
    };
    let buffers = [buffer];
    let diagnostics = match ia2_st::parse(0, "", &buffers[0].source) {
        Ok(f) => ia2_st::check(&[f], None),
        Err(e) => vec![e],
    };
    diagnostics.into_iter().map(|d| dto(d, &buffers)).collect()
}

/// Successful checks store only digests, lengths and resource charges.
#[derive(Default)]
pub struct CheckCache(parking_lot::Mutex<Recent>);

#[derive(Default)]
struct Recent {
    clean: std::collections::VecDeque<blake3::Hash>,
    previous: Option<(blake3::Hash, Arc<Reusable>)>,
}

enum Reusable {
    Buffer(ia2_st::CheckedBuffer),
    Siblings(ia2_st::SiblingNames),
}

impl CheckCache {
    pub fn check(
        &self,
        store: Option<&ProjectStore>,
        source: &str,
        language: PouLanguage,
        path: Option<&str>,
    ) -> Vec<CheckDiagnostic> {
        let siblings = match store.map(|s| s.read_pou_context(None)).transpose() {
            Ok(Some((_, files))) => files,
            Ok(None) => vec![],
            Err(e) => {
                return vec![synthetic_transpile_diag(
                    "PROJECT-READ",
                    &EngineError::Parse(e.to_string()),
                )]
            }
        };
        let mut h = blake3::Hasher::new();
        h.update(&[u8::from(store.is_some()), u8::from(path.is_some())]);
        h.update(&(siblings.len() as u64).to_le_bytes());
        crate::hash_source(&mut h, path.unwrap_or_default(), "", language);
        for file in &siblings {
            crate::hash_source(&mut h, &file.path, &file.source, file.language);
        }
        let context = h.finalize();
        h.update(&(source.len() as u64).to_le_bytes());
        let id = h.update(source.as_bytes()).finalize();
        let previous = {
            let recent = self.0.lock();
            if recent.clean.contains(&id) {
                return vec![];
            }
            recent
                .previous
                .as_ref()
                .filter(|(key, _)| *key == context)
                .map(|(_, item)| Arc::clone(item))
        };
        let mut next = None;
        let result = check_in_context(
            &siblings,
            source,
            language,
            path,
            previous.as_deref(),
            &mut next,
        );
        if result.is_empty() {
            let mut recent = self.0.lock();
            if recent.clean.len() == 64 {
                recent.clean.pop_front();
            }
            recent.clean.push_back(id);
            if let Some(item) = next {
                recent.previous = Some((context, Arc::new(item)));
            }
        }
        result
    }
}

fn check_in_context(
    siblings: &[project::PouFileSource],
    source: &str,
    language: PouLanguage,
    buffer_path: Option<&str>,
    previous: Option<&Reusable>,
    next: &mut Option<Reusable>,
) -> Vec<CheckDiagnostic> {
    let named = buffer_path.is_some();
    // Without a path an exact disk copy still identifies one source.
    // Excluding only that copy keeps real cross-file conflicts visible.
    let buffer_path = buffer_path.or_else(|| {
        siblings
            .iter()
            .find(|f| f.language == language && f.source == source)
            .map(|f| f.path.as_str())
    });
    let primary = match prepare(buffer_path.unwrap_or(""), source, language) {
        Ok(b) => b,
        Err(d) => return vec![*d],
    };
    if matches!(previous, Some(Reusable::Siblings(s)) if s.accepts(source)) {
        return vec![];
    }
    // Without a pinned path, editing the text can also change which
    // saved POU is overlaid. Keep that resolution on the complete path.
    if language == PouLanguage::St
        && (siblings.is_empty() || (named && siblings.iter().all(|f| buffer_path == Some(&f.path))))
    {
        let prior = match previous {
            Some(Reusable::Buffer(saved)) => Some(saved),
            _ => None,
        };
        let (reports, checked) = ia2_st::CheckedBuffer::check(source, prior);
        *next = checked.map(Reusable::Buffer);
        return reports
            .into_iter()
            .map(|d| dto(d, std::slice::from_ref(&primary)))
            .collect();
    }
    let mut buffers: Vec<_> = siblings
        .iter()
        .filter(|f| buffer_path != Some(&f.path))
        .filter_map(|f| prepare(&f.path, &f.source, f.language).ok())
        .collect();
    let target = buffers.len() as u32;
    buffers.push(primary);
    let own = &buffers[target as usize];
    let mut budget = ia2_st::SourceBudget::default();
    let file = match budget.parse(target, own.path, &own.source) {
        Ok(f) => f,
        Err(e) => return vec![dto(e, &buffers)],
    };
    let mut files = vec![];
    for (i, b) in buffers[..target as usize].iter().enumerate() {
        let f = match budget.parse(i as u32, b.path, &b.source) {
            Ok(f) => f,
            Err(mut e) if e.code == "P9001" => {
                e.span = ia2_st::Span {
                    file: target,
                    ..Default::default()
                };
                return vec![dto(e, &buffers)];
            }
            Err(_) => continue,
        };
        files.push(f);
    }
    if language == PouLanguage::St && named && files.len() == target as usize {
        *next = ia2_st::SiblingNames::new(&files, budget).map(Reusable::Siblings);
    }
    if buffer_path.is_none() {
        file.overlay(&mut files);
    }
    files.push(file);
    ia2_st::check(&files, Some(target))
        .into_iter()
        .map(|d| dto(d, &buffers))
        .collect()
}

pub fn check_sources_together(
    files: &[(String, String, PouLanguage)],
) -> Vec<Vec<CheckDiagnostic>> {
    let mut results = vec![vec![]; files.len()];
    let mut indices = vec![];
    let mut buffers = vec![];
    for (i, (id, src, lang)) in files.iter().enumerate() {
        match prepare(id, src, *lang) {
            Ok(b) => {
                indices.push(i);
                buffers.push(b);
            }
            Err(d) => results[i].push(*d),
        }
    }
    let mut budget = ia2_st::SourceBudget::default();
    let mut parsed = vec![];
    for (i, b) in buffers.iter().enumerate() {
        match budget.parse(i as u32, b.path, &b.source) {
            Ok(f) => parsed.push(f),
            Err(e) => results[indices[i]].push(dto(e, &buffers)),
        }
    }
    for d in ia2_st::check(&parsed, None) {
        results[indices[d.span.file as usize]].push(dto(d, &buffers));
    }
    results
}

fn dto(d: Diagnostic, buffers: &[Buffer<'_>]) -> CheckDiagnostic {
    let d = d.into_data();
    let b = &buffers[d.span.file as usize];
    let (start_line, start_column) = b.position(d.span.start);
    let (end_line, end_column) = b.position(d.span.end);
    let (ld_location, fbd_location, sfc_location) = lookup_locations(&b.map, start_line as usize);
    let mut context = d.context;
    let mut related = vec![];
    for (span, message) in d.related {
        if span.file != d.span.file {
            let related = &buffers[span.file as usize];
            let (line, col) = related.position(span.start);
            context.push(format!("see {}:{line}:{col}: {message}", related.path));
            continue;
        }
        let (start_line, start_column) = b.position(span.start);
        let (end_line, end_column) = b.position(span.end);
        let (ld_location, fbd_location, sfc_location) =
            lookup_locations(&b.map, start_line as usize);
        related.push(DiagnosticRelated {
            message,
            start_line,
            start_column,
            end_line,
            end_column,
            ld_location,
            fbd_location,
            sfc_location,
        });
    }
    CheckDiagnostic {
        severity: "error".into(),
        code: d.code.into(),
        message: d.message,
        start_line,
        start_column,
        end_line,
        end_column,
        context,
        related,
        explanation: lookup_problem_explanation(d.code),
        ld_location,
        fbd_location,
        sfc_location,
    }
}
fn synthetic_parse_diag(code: &str, language_name: &str, e: &serde_json::Error) -> CheckDiagnostic {
    CheckDiagnostic {
        severity: "error".into(),
        code: code.into(),
        message: format!("Invalid {language_name} JSON: {e}"),
        start_line: e.line() as u32,
        start_column: e.column() as u32,
        end_line: e.line() as u32,
        end_column: (e.column() as u32).saturating_add(1),
        context: vec![],
        related: vec![],
        explanation: None,
        ld_location: None,
        fbd_location: None,
        sfc_location: None,
    }
}

fn synthetic_transpile_diag(code: &str, e: &EngineError) -> CheckDiagnostic {
    CheckDiagnostic::project(code, format!("{e:?}"))
}

impl CheckDiagnostic {
    /// Project findings have no line in an individual POU buffer.
    pub fn project(code: &str, message: String) -> Self {
        Self {
            severity: "error".into(),
            code: code.into(),
            message,
            start_line: 1,
            start_column: 1,
            end_line: 1,
            end_column: 1,
            context: vec![],
            related: vec![],
            explanation: None,
            ld_location: None,
            fbd_location: None,
            sfc_location: None,
        }
    }
}

pub(crate) fn lookup_locations(
    map: &SourceMapKind,
    line: usize,
) -> (
    Option<ld_transpile::LdLocation>,
    Option<fbd_transpile::FbdLocation>,
    Option<sfc_transpile::SfcLocation>,
) {
    match map {
        SourceMapKind::None => (None, None, None),
        SourceMapKind::Ld(m) => (m.lookup(line).cloned(), None, None),
        SourceMapKind::Fbd(m) => (None, m.lookup(line).cloned(), None),
        SourceMapKind::Sfc(m) => (None, None, m.lookup(line).cloned()),
    }
}
