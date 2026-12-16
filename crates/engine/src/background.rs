//! Hand blocking host work to Tokio without giving its queue ownership of a
//! pending mutation. A worker may be unavailable even with an empty queue,
//! for example when the OS refuses another thread. A later unrelated request
//! must not revive a timed-out save or project switch.

use parking_lot::Mutex;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum WorkError {
    #[error("no blocking worker available")]
    Unavailable,
    #[error(transparent)]
    Worker(#[from] tokio::task::JoinError),
}

/// The deadline covers dispatch only. Once work starts it owns all its
/// permits until completion, even if the HTTP client goes away. Never use
/// this for mandatory teardown: it deliberately drops work before dispatch.
pub async fn run<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, WorkError> {
    let pending = Arc::new(Mutex::new(Some(work)));
    let ticket = Arc::downgrade(&pending);
    // The task may already be queued when spawning an OS thread fails.
    // Only a live caller can authorize taking the closure from its slot.
    let mut task = catch_unwind(AssertUnwindSafe(|| {
        tokio::task::spawn_blocking(move || {
            let work = ticket.upgrade()?.lock().take()?;
            Some(work())
        })
    }))
    .map_err(|_| WorkError::Unavailable)?;

    let result = match tokio::time::timeout(Duration::from_secs(1), &mut task).await {
        Ok(done) => done,
        Err(_) => {
            let unclaimed = pending.lock().take();
            if unclaimed.is_some() {
                task.abort();
                return Err(WorkError::Unavailable);
            }
            // The worker won the race. A slow commit must get its real receipt.
            task.await
        }
    };
    result?.ok_or(WorkError::Unavailable)
}
