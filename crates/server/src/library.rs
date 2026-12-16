//! Importable FB-library registry.
//!
//! A registry is a directory (`--library-dir`, dev default `./library`)
//! with one subdirectory per library:
//!
//! ```text
//! library/
//! └── process-control/
//!     ├── library.toml      # name / version / description
//!     ├── README.md
//!     └── pous/
//!         ├── fb_pid.st     # one FUNCTION_BLOCK per file
//!         └── ...
//! ```
//!
//! Importing copies block files into the project's `pous/lib/<name>/`
//! (vendored — an edge deploy stays a self-contained project) and
//! records `name = version` in the project.toml `[libraries]` table.
//! Files whose declarations include a PROGRAM (demo mains) are listed
//! nowhere and never imported: the registry deals in blocks.

use project::{SourceReader, StoreError};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// `library.toml` at a registry library's root. Optional — a bare
/// directory of `pous/*.st` is still importable under its dir name.
#[derive(Debug, Default, Deserialize)]
struct LibraryManifest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

/// One importable block file, as served to the IDE / agents.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct LibraryBlock {
    /// IEC declaration name(s) inside the file, e.g. `FB_PID`. Joined
    /// with `, ` in the (rare) multi-declaration case.
    pub name: String,
    /// Bare file name (`fb_pid.st`) — the unit of import.
    pub file: String,
    /// First comment line of the source, as a one-line summary. Empty
    /// when the file doesn't open with a comment.
    pub summary: String,
}

/// Wire shape of `GET /api/library`: one registry library plus its
/// imported state in the addressed project.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct LibrarySummary {
    pub name: String,
    pub version: String,
    pub description: String,
    pub blocks: Vec<LibraryBlock>,
    /// Version recorded in the project's `[libraries]` table, when the
    /// library has been imported into the addressed project.
    pub imported_version: Option<String>,
    /// Slug stems present under the project's `pous/lib/<name>/`
    /// (e.g. `fb_pid` — compare against `blocks[].file` minus `.st`).
    pub imported_files: Vec<String>,
}

/// Parse and import one image of each registry file. Reopening by path
/// could import a different program than the one we just inspected.
pub struct RegistryLibrary {
    pub name: String,
    pub version: String,
    pub description: String,
    pub blocks: Vec<RegistryBlockFile>,
}

pub struct RegistryBlockFile {
    pub file: String,
    pub source: String,
    pub decl_names: Vec<String>,
    pub summary: String,
}

impl RegistryLibrary {
    fn into_summary(self) -> LibrarySummary {
        LibrarySummary {
            name: self.name,
            version: self.version,
            description: self.description,
            blocks: self
                .blocks
                .into_iter()
                .map(|b| LibraryBlock {
                    name: b.decl_names.join(", "),
                    file: b.file,
                    summary: b.summary,
                })
                .collect(),
            imported_version: None,
            imported_files: Vec::new(),
        }
    }
}

/// Drop source bytes after each summary. An import need only parse the
/// selected library. Two manifests claiming one name make it ambiguous.
pub fn summaries(root: Option<&Path>) -> Result<Vec<LibrarySummary>, StoreError> {
    let mut summaries = Vec::new();
    visit(root, None, |library| summaries.push(library.into_summary()))?;
    summaries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(summaries)
}

pub fn find(root: Option<&Path>, name: &str) -> Result<Option<RegistryLibrary>, StoreError> {
    let mut selected = None;
    visit(root, Some(name), |library| selected = Some(library))?;
    Ok(selected)
}

fn visit(
    root: Option<&Path>,
    only: Option<&str>,
    mut accept: impl FnMut(RegistryLibrary),
) -> Result<(), StoreError> {
    let Some(entries) = root.and_then(|path| fs::read_dir(path).ok()) else {
        return Ok(());
    };
    let mut seen = std::collections::HashSet::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Some(dir_name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let pous = dir.join("pous");
        if dir_name.starts_with('.') || !pous.is_dir() {
            continue;
        }
        let manifest: LibraryManifest = SourceReader::default()
            .read(&dir.join("library.toml"))
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default();
        let name = manifest.name.unwrap_or_else(|| dir_name.to_string());
        if only.is_some_and(|filter| filter != name) {
            continue;
        }
        let blocks = scan_blocks(&pous)?;
        if blocks.is_empty() {
            continue;
        }
        if !seen.insert(name.clone()) {
            return Err(StoreError::ProjectConflict(format!(
                "multiple registry libraries named '{name}'"
            )));
        }
        accept(RegistryLibrary {
            name,
            version: manifest.version.unwrap_or_else(|| "0.0.0".into()),
            description: manifest.description.unwrap_or_default(),
            blocks,
        });
    }
    Ok(())
}

fn scan_blocks(pous: &Path) -> Result<Vec<RegistryBlockFile>, StoreError> {
    let Ok(entries) = fs::read_dir(pous) else {
        return Ok(Vec::new());
    };
    let mut reader = SourceReader::default();
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !file.ends_with(".st") || file.starts_with('.') || !path.is_file() {
            continue;
        }
        let source = match reader.read(&path) {
            Ok(source) => source,
            Err(error @ StoreError::SourceLimit(_)) => return Err(error),
            Err(_) => continue,
        };
        let decls = ia2_engine::extract_pou_declarations(&source, project::PouLanguage::St);
        // Blocks only: a file declaring a PROGRAM (a demo main, say) is
        // not importable and not listed.
        if decls.is_empty()
            || decls
                .iter()
                .any(|d| matches!(d.type_, project::PouType::Program))
        {
            continue;
        }
        out.push(RegistryBlockFile {
            file: file.to_string(),
            decl_names: decls.into_iter().map(|d| d.name).collect(),
            summary: first_comment_line(&source),
            source,
        });
    }
    out.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(out)
}

/// The first content line of a leading `(* ... *)` comment becomes the
/// block summary. The library convention puts `(*` on its own line and
/// the `FB_X — what it is` line right after, so scan a handful of
/// lines for the first one with real text. No leading comment → empty.
fn first_comment_line(source: &str) -> String {
    let mut lines = source.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(first) = lines.next() else {
        return String::new();
    };
    let Some(rest) = first.strip_prefix("(*") else {
        return String::new();
    };
    let clean = |s: &str| s.trim_end_matches("*)").trim().to_string();
    if !clean(rest).is_empty() {
        return clean(rest);
    }
    for line in lines.take(5) {
        if line.starts_with("*)") {
            break;
        }
        if !clean(line).is_empty() {
            return clean(line);
        }
    }
    String::new()
}
