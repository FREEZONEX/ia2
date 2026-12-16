//! Content versions, deliberately without a per-client or in-memory cache.
//! Keep the version with the bytes that were read, encoded or committed.
use std::path::{Path, PathBuf};

use axum::{
    http::{header, HeaderMap, HeaderName, HeaderValue},
    response::{IntoResponse, Response},
    Json,
};
use project::{Document, DocumentFile, DocumentVersion, ProjectStore};
use serde::Serialize;

use crate::error::ApiError;

pub struct Versioned<T>(pub HeaderMap, pub Json<T>);

impl<T: Serialize> IntoResponse for Versioned<T> {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

/// Resolve an editor window once. Expensive filesystem work, digesting,
/// parsing and JSON serialization cannot block unrelated project lookups.
pub async fn get<T: Serialize>(
    state: &crate::state::AppState,
    project: &crate::routes::ProjectName,
    read: impl FnOnce(&ProjectStore) -> Result<Versioned<T>, ApiError> + Send + 'static,
) -> Result<Response, ApiError> {
    let session = state.projects.lock().select(project.as_deref())?;
    let store = session.store;
    let pinned = store.clone();
    let projects = state.projects.clone();
    let response = ia2_http::json::document(Some(session.documents), move || {
        projects.lock().check_open(&store)?;
        let Versioned(headers, Json(body)) = read(&store)?;
        Ok::<_, ApiError>((headers, body))
    })
    .await;
    state.projects.lock().check_open(&pinned)?;
    Ok(response)
}

/// Paths are validated before they can participate in even a conditional read.
pub fn file(store: &ProjectStore, kind: &str, name: &str) -> Result<PathBuf, ApiError> {
    store.document_path(kind, name).map_err(Into::into)
}

fn tag(version: &DocumentVersion) -> String {
    format!("\"{}\"", version.hex())
}

fn response<T>(key: HeaderName, version: &DocumentVersion, value: T) -> Versioned<T> {
    let mut headers = HeaderMap::new();
    headers.insert(key, HeaderValue::from_str(&tag(version)).expect("hex ETag"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Versioned(headers, Json(value))
}

pub fn reply<T>(version: &DocumentVersion, value: T) -> Versioned<T> {
    response(header::ETAG, version, value)
}

/// PUT may normalize JSON to TOML. Supply the saved version separately
/// per RFC 9110 section 9.3.4. Never re-read a file to label an earlier write.
pub fn written<T>(version: &DocumentVersion, value: T) -> Versioned<T> {
    response(HeaderName::from_static("x-ia2-version"), version, value)
}

pub fn read<T>(
    path: &Path,
    decode: impl FnOnce(DocumentFile) -> Result<T, ApiError>,
) -> Result<Versioned<T>, ApiError> {
    let doc = DocumentFile::read(path)?;
    let version = doc.version();
    Ok(reply(&version, decode(doc)?))
}

/// Check the version of the input used by a read/modify/write operation.
/// The store verifies it again on the destination at publication.
pub fn checked_read(
    path: &Path,
    headers: &HeaderMap,
) -> Result<(DocumentFile, DocumentVersion), ApiError> {
    let doc = DocumentFile::read(path)?;
    let version = doc.version();
    check(&version, headers)?;
    Ok((doc, version))
}

pub fn save(
    store: &ProjectStore,
    doc: Document<'_>,
    headers: &HeaderMap,
) -> Result<DocumentVersion, ApiError> {
    let expected =
        if headers.contains_key(header::IF_MATCH) || headers.contains_key(header::IF_NONE_MATCH) {
            Some(checked_read(&doc.path(store)?, headers)?.1)
        } else {
            None
        };
    Ok(store.save_document(doc, expected.as_ref())?)
}

/// An edit batch has one original document version. A wildcard explicitly
/// falls back to existence, while PUT keeps its existing optional conditions.
pub fn require_match(
    path: &Path,
    headers: &HeaderMap,
) -> Result<(DocumentFile, DocumentVersion), ApiError> {
    let invalid = || ApiError::BadRequest("If-Match must contain one ETag or '*'".into());
    let mut values = headers.get_all(header::IF_MATCH).iter();
    let text = values
        .next()
        .ok_or(ApiError::PreconditionRequired)?
        .to_str()
        .map_err(|_| invalid())?
        .trim();
    let tag = text.strip_prefix("W/").unwrap_or(text);
    let quoted_tag = tag
        .strip_prefix('"')
        .and_then(|tag| tag.strip_suffix('"'))
        .is_some_and(|tag| tag.bytes().all(|b| matches!(b, b'!' | b'#'..=b'~')));
    if values.next().is_some() || (text != "*" && !quoted_tag) {
        return Err(invalid());
    }
    checked_read(path, headers)
}

fn check(version: &DocumentVersion, headers: &HeaderMap) -> Result<(), ApiError> {
    let current = tag(version);
    let exists = version.exists;
    let if_match_values: Vec<&str> = headers
        .get_all(header::IF_MATCH)
        .iter()
        .map(|v| {
            v.to_str()
                .map_err(|_| ApiError::BadRequest("invalid If-Match".into()))
        })
        .collect::<Result<_, _>>()?;
    if !if_match_values.is_empty() {
        // Strong comparison only: weak validators must never authorize writes.
        let matches = if_match_values.iter().any(|text| {
            if text.trim() == "*" {
                exists
            } else {
                text.split(',').any(|v| v.trim() == current)
            }
        });
        if !matches {
            return Err(ApiError::PreconditionFailed);
        }
    }
    let if_none_match_values: Vec<&str> = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .map(|v| {
            v.to_str()
                .map_err(|_| ApiError::BadRequest("invalid If-None-Match".into()))
        })
        .collect::<Result<_, _>>()?;
    if !if_none_match_values.is_empty() {
        let matches = if_none_match_values.iter().any(|text| {
            if text.trim() == "*" {
                exists
            } else {
                text.split(',')
                    .any(|v| v.trim().strip_prefix("W/").unwrap_or(v.trim()) == current)
            }
        });
        if matches {
            return Err(ApiError::PreconditionFailed);
        }
    }
    Ok(())
}
