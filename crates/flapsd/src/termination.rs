//! Termination signals of the daemon process.

use std::{future::Future, io};

/// Starts listening for a request to stop the process.
///
/// The returned future completes on `SIGINT` (Ctrl+C) or `SIGTERM`, the signal
/// sent by service managers and container runtimes. The handlers are installed
/// by this call, not by the first poll, so a signal received in between is not
/// lost.
///
/// # Errors
/// Returns an error if a signal handler cannot be installed.
#[cfg(unix)]
pub fn termination_signal() -> io::Result<impl Future<Output = ()> + Send + 'static> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    })
}

/// Starts listening for a request to stop the process.
///
/// The returned future completes on Ctrl+C. The handler is installed by this
/// call, not by the first poll, so a signal received in between is not lost.
///
/// # Errors
/// Returns an error if the signal handler cannot be installed.
#[cfg(windows)]
pub fn termination_signal() -> io::Result<impl Future<Output = ()> + Send + 'static> {
    let mut interrupt = tokio::signal::windows::ctrl_c()?;
    Ok(async move {
        let _ = interrupt.recv().await;
    })
}
