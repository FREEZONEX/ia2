//! Serve both UI shells and their assets through the same regular-file
//! path. Keep streaming, range requests and conditional reads in Tower.
use axum::{
    extract::Request,
    http::{header, HeaderValue, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, get_service, MethodRouter},
};
use futures_util::future::BoxFuture;
use std::{
    fs::{self, Metadata, OpenOptions},
    future::{ready, Ready},
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
use tower::ServiceExt;
use tower_http::services::fs::{self as web, Backend, ServeDir};

#[derive(Clone)]
struct Regular(Arc<Path>);

impl Regular {
    fn check(&self, path: &Path) -> io::Result<Metadata> {
        // The configured root can itself be a release link. Ignore links
        // inside the bundle, including directories in the asset tree.
        let relative = path
            .strip_prefix(&self.0)
            .map_err(|_| io::ErrorKind::NotFound)?;
        let mut current = self.0.to_path_buf();
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            current.push(part);
            let meta = current.symlink_metadata()?;
            if !meta.is_file() && !meta.is_dir() {
                return Err(io::ErrorKind::NotFound.into());
            }
            if parts.peek().is_none() {
                return Ok(meta);
            }
        }
        fs::metadata(&self.0)
    }
}

impl Backend for Regular {
    type File = Asset;
    type Metadata = Metadata;
    type OpenFuture = BoxFuture<'static, io::Result<Asset>>;
    type MetadataFuture = BoxFuture<'static, io::Result<Metadata>>;

    fn metadata(&self, path: PathBuf) -> Self::MetadataFuture {
        let root = self.clone();
        Box::pin(async move {
            ia2_engine::background::run(move || root.check(&path))
                .await
                .map_err(io::Error::other)?
        })
    }

    fn open(&self, path: PathBuf) -> Self::OpenFuture {
        let root = self.clone();
        Box::pin(async move {
            ia2_engine::background::run(move || {
                root.check(&path)?;
                let file = project::open_regular(&path, OpenOptions::new().read(true))?;
                Ok(Asset {
                    metadata: file.metadata()?,
                    file: tokio::fs::File::from_std(file),
                })
            })
            .await
            .map_err(io::Error::other)?
        })
    }
}

struct Asset {
    file: tokio::fs::File,
    metadata: Metadata,
}

impl web::File for Asset {
    type Metadata = Metadata;
    type MetadataFuture<'a> = Ready<io::Result<Metadata>>;
    fn metadata(&self) -> Self::MetadataFuture<'_> {
        ready(Ok(self.metadata.clone()))
    }
}

impl AsyncRead for Asset {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.file).poll_read(cx, buf)
    }
}

impl AsyncSeek for Asset {
    fn start_seek(mut self: Pin<&mut Self>, pos: io::SeekFrom) -> io::Result<()> {
        Pin::new(&mut self.file).start_seek(pos)
    }

    fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Pin::new(&mut self.file).poll_complete(cx)
    }
}

fn directory(root: &Path) -> ServeDir<web::DefaultServeDirFallback, Regular> {
    // Only the explicit IDE and panel entries below can serve an index.
    // A directory replacing a file must not redirect to another document.
    ServeDir::with_backend(root, Regular(Path::new(".").join(root).into()))
        .append_index_html_on_directories(false)
}

// Page URLs survive an upgrade or rollback. Without an explicit policy a
// browser can reuse yesterday's HTML without asking the current host for
// its entry point. Vite gives files under /assets/ content-based names.
async fn revalidate_pages(req: Request, next: Next) -> Response {
    let asset = req.uri().path().starts_with("/assets/");
    let mut response = next.run(req).await;
    if !asset {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    response
}

pub fn files(root: &Path) -> MethodRouter {
    get_service(directory(root)).layer(middleware::from_fn(revalidate_pages))
}

async fn entry(
    service: ServeDir<web::DefaultServeDirFallback, Regular>,
    mut req: Request,
    path: &'static str,
) -> Response {
    *req.uri_mut() = Uri::from_static(path);
    service
        .oneshot(req)
        .await
        .unwrap_or_else(|never| match never {})
        .into_response()
}

pub fn panel(root: &Path) -> MethodRouter {
    let service = directory(root);
    get(move |req: Request| {
        let files = service.clone();
        async move {
            let response = entry(files, req, "/hmi.html").await;
            if response.status() == StatusCode::NOT_FOUND {
                return (
                    StatusCode::NOT_FOUND,
                    "hmi.html missing from --static-dir (build the web app first)",
                )
                    .into_response();
            }
            response
        }
    })
    .layer(middleware::from_fn(revalidate_pages))
}

/// Deep links can load the IDE. Unknown APIs and missing assets must
/// never turn into successful HTML responses.
pub fn editor(root: &Path) -> MethodRouter {
    let service = directory(root);
    let ui = service.clone().fallback(get(move |req: Request| {
        let files = service.clone();
        async move {
            let path = req.uri().path();
            if path == "/assets"
                || path.starts_with("/assets/")
                || Path::new(path).extension().is_some()
            {
                return StatusCode::NOT_FOUND.into_response();
            }
            let response = entry(files, req, "/index.html").await;
            if response.status() == StatusCode::NOT_FOUND {
                return (StatusCode::INTERNAL_SERVER_ERROR, "index.html not readable")
                    .into_response();
            }
            response
        }
    }));
    get(move |req: Request| {
        let ui = ui.clone();
        async move {
            let path = req.uri().path();
            if path == "/api" || path.starts_with("/api/") {
                return StatusCode::NOT_FOUND.into_response();
            }
            ui.oneshot(req)
                .await
                .unwrap_or_else(|never| match never {})
                .into_response()
        }
    })
    .layer(middleware::from_fn(revalidate_pages))
}
