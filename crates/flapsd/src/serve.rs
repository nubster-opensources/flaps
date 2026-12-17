//! Serves the HTTP API until the process is asked to stop.
//!
//! # Graceful shutdown
//!
//! Once the termination future completes:
//!
//! 1. The server stops accepting connections.
//! 2. Every open `GET /sync/v1/events` stream ends. These streams never complete
//!    on their own, so a single subscriber would otherwise block the shutdown.
//! 3. In-flight requests get a bounded drain period to finish. Requests still
//!    running after it are abandoned.

use std::{
    future::{Future, IntoFuture as _},
    io,
    net::SocketAddr,
    time::Duration,
};

use flaps_server::{
    build_router,
    state::{AppState, Store},
};
use tokio::{net::TcpListener, sync::oneshot};

/// Longest time in-flight requests get to finish once a shutdown starts.
///
/// Kept below the 10 seconds that common container runtimes allow between
/// `SIGTERM` and a forced kill, so the process always exits on its own.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(8);

/// Serves the API on `listener` until `termination` completes, then shuts down
/// gracefully within `drain_timeout` (see the [module documentation](self)).
///
/// # Errors
/// Returns an error if the HTTP server fails.
pub async fn serve<S: Store>(
    listener: TcpListener,
    state: AppState<S>,
    termination: impl Future<Output = ()> + Send + 'static,
    drain_timeout: Duration,
) -> io::Result<()> {
    let stream_shutdown = state.stream_shutdown.clone();
    let (drain_started, drain_start) = oneshot::channel::<()>();

    // `into_make_service_with_connect_info` is what makes the connection
    // address reachable by the per-address budget layer. Without it every
    // request degrades to `ClientAddress::Unknown` and shares one bucket.
    let server = axum::serve(
        listener,
        build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        termination.await;
        tracing::info!("received shutdown signal; draining connections");
        stream_shutdown.begin();
        let _ = drain_started.send(());
    });

    let drain_expired = async {
        let _ = drain_start.await;
        tokio::time::sleep(drain_timeout).await;
    };

    tokio::select! {
        result = server.into_future() => result,
        () = drain_expired => {
            tracing::warn!(
                drain_timeout_secs = drain_timeout.as_secs(),
                "drain period expired; abandoning in-flight requests"
            );
            Ok(())
        }
    }
}
