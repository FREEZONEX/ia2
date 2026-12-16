//! Reuse an HTTP/1.1 connection after rejecting a small request from
//! its headers. An extractor can drop the body before the first byte
//! arrives. Closing then may give the sender EPIPE instead of the 4xx.
use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::{header, HeaderValue, Version},
    middleware::Next,
    response::Response,
};
use futures_util::StreamExt;
use http_body::{Body as HttpBody, Frame, SizeHint};
use parking_lot::Mutex;
use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

// Keep the original stream available until the handler has either read
// or discarded it. No second buffer and no change to extractor limits,
// trailers or the order in which a request is authorized.
struct Incoming(Arc<Mutex<Body>>);

impl HttpBody for Incoming {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Pin::new(&mut *self.0.lock()).poll_frame(cx)
    }

    fn size_hint(&self) -> SizeHint {
        self.0.lock().size_hint()
    }

    fn is_end_stream(&self) -> bool {
        self.0.lock().is_end_stream()
    }
}

pub(super) async fn forward(request: Request, next: Next) -> Response {
    if request.version() != Version::HTTP_11 || request.body().is_end_stream() {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let expect = parts.headers.contains_key(header::EXPECT);
    let owner = Arc::new(Mutex::new(body));
    let body = Body::new(Incoming(owner.clone()));
    let mut response = next.run(Request::from_parts(parts, body)).await;
    // A streaming response can still own the body. Never race its reader.
    let Ok(owner) = Arc::try_unwrap(owner) else {
        return response;
    };
    let body = owner.into_inner();
    if body.is_end_stream() {
        return response;
    }
    // RFC 9112 §9.3. Don't send 100 Continue for an already rejected
    // request, or wait indefinitely for bytes the client may never send.
    if expect
        || !matches!(
            tokio::time::timeout(Duration::from_millis(500), discard(body)).await,
            Ok(true)
        )
    {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

async fn discard(body: Body) -> bool {
    let mut left = 64 * 1024;
    if body.size_hint().lower() > left as u64 {
        return false;
    }
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else { return false };
        if chunk.len() > left {
            return false;
        }
        left -= chunk.len();
    }
    true
}
