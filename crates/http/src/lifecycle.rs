//! Shared lifetime of the IDE and standalone edge HTTP hosts.
use axum::Router;
use std::future::{Future, IntoFuture};
use std::io;
use std::time::Duration;
use tokio::net::TcpListener;

/// Register synchronously, before announcing the listener to a supervisor.
#[cfg(unix)]
pub fn shutdown_signal() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

#[cfg(windows)]
pub fn shutdown_signal() -> io::Result<impl Future<Output = ()>> {
    let mut interrupt = tokio::signal::windows::ctrl_c()?;
    Ok(async move {
        let _ = interrupt.recv().await;
    })
}

/// Begin PLC teardown before waiting for clients. A stuck HTTP reader can
/// hold its own response open for at most one additional second. The PLC
/// host sets an independent timeout for its own adapters and workers.
pub async fn serve_until<T>(
    listener: TcpListener,
    app: Router,
    signal: impl Future<Output = ()>,
    teardown: impl Future<Output = T>,
) -> (T, io::Result<()>) {
    let (stop, closed) = tokio::sync::oneshot::channel::<()>();
    // On macOS simultaneous large snapshots can grow each socket's send
    // queue into megabytes. Exhausting the kernel packet pool then aborts
    // unrelated responses with ENOBUFS. Let slow readers apply backpressure
    // earlier without splitting or retrying HTTP messages.
    #[cfg(target_os = "macos")]
    let listener = {
        use axum::serve::ListenerExt;
        listener.tap_io(|tcp| {
            if let Err(error) = socket2::SockRef::from(&*tcp).set_send_buffer_size(256 * 1024) {
                tracing::warn!(%error, "could not limit the HTTP send buffer");
            }
        })
    };
    let http = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = closed.await;
        })
        .into_future();
    tokio::pin!(http);
    let finished = tokio::select! {
        result = &mut http => Some(result),
        _ = signal => None,
    };
    let _ = stop.send(());
    let drain_http = async {
        if let Some(result) = finished {
            return result;
        }
        match tokio::time::timeout(Duration::from_secs(1), http).await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!("ending shutdown with outstanding HTTP connections");
                Ok(())
            }
        }
    };
    tokio::join!(biased; teardown, drain_http)
}
