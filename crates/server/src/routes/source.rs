//! All text POU inputs use the compiler's byte limit. Keep the reservation
//! attached to the text, including time in a background job after disconnect.
use crate::error::ApiError;
use axum::{
    body::HttpBody,
    extract::{FromRequest, Request},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use ia2_engine::MAX_SOURCE_BYTES;
use tokio::sync::{Semaphore, SemaphorePermit};

pub struct Source {
    text: String,
    _reservation: SemaphorePermit<'static>,
}

impl std::ops::Deref for Source {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl<S: Send + Sync> FromRequest<S> for Source {
    type Rejection = Response;

    async fn from_request(req: Request, _: &S) -> Result<Self, Self::Rejection> {
        match tokio::time::timeout(std::time::Duration::from_secs(30), read(req)).await {
            Ok(result) => result.map_err(IntoResponse::into_response),
            Err(_) => Err((StatusCode::REQUEST_TIMEOUT, "source upload timed out").into_response()),
        }
    }
}

async fn read(req: Request) -> Result<Source, ApiError> {
    // Unknown lengths reserve a whole source. Small bodies are charged at
    // least 256 KiB, bounding the number of requests as well as their bytes.
    static MEMORY: Semaphore = Semaphore::const_new(64 * 1024 * 1024);
    let body = req.into_body();
    let hint = body.size_hint().upper().unwrap_or(u64::MAX);
    let capacity = hint.clamp(256 * 1024, MAX_SOURCE_BYTES as u64) as usize;
    let reservation = MEMORY
        .try_acquire_many(capacity as u32)
        .map_err(|_| ApiError::TooManyRequests("source buffers busy".into()))?;
    let mut bytes = Vec::with_capacity(if hint <= capacity as u64 {
        hint as usize
    } else {
        0
    });
    let mut chunks = body.into_data_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|e| ApiError::BadRequest(e.to_string()))?;
        if chunk.len() > capacity - bytes.len() {
            return Err(ApiError::PayloadTooLarge("maximum 4 MiB per source".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(bytes).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok(Source {
        text,
        _reservation: reservation,
    })
}
