//! Shutdown signal for long-lived response streams.
//!
//! A graceful shutdown waits for every open response to complete. A
//! `GET /sync/v1/events` stream never completes on its own, so without an
//! explicit signal a single connected subscriber blocks the shutdown.

use std::future::Future;

use tokio::sync::watch;

/// Tells every open event stream that the server is shutting down.
///
/// Cheap to clone: all clones share the same signal. The signal is sticky, so a
/// stream opened after [`Self::begin`] ends immediately.
#[derive(Clone, Debug, Default)]
pub struct StreamShutdown {
    begun: watch::Sender<bool>,
}

impl StreamShutdown {
    /// Ends every open event stream, and every stream opened from now on.
    pub fn begin(&self) {
        self.begun.send_replace(true);
    }

    /// Completes once [`Self::begin`] has been called.
    pub fn wait(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut begun = self.begun.subscribe();
        async move {
            // An error means that every sender is gone: no stream can be
            // signalled any more, so ending it is the safe outcome.
            let _ = begun.wait_for(|begun| *begun).await;
        }
    }
}
