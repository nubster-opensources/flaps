//! Runs admin mutations to completion even when the client disconnects.
//!
//! The HTTP server drops a request future as soon as its client goes away. An
//! admin mutation commits to the store, then updates the ruleset cache: dropped
//! between the two, it would leave the server evaluating flags against a ruleset
//! older than the committed state (issue #213).

use axum::{extract::Request, middleware::Next, response::IntoResponse, response::Response};

use crate::error::ApiError;

/// Middleware moving every state-changing request onto its own task.
///
/// Dropping the request future then only drops the wait for the response: the
/// handler keeps running, per-project lock included, until the cache reflects
/// the committed write. Safe methods (`GET`, `HEAD`) stay cancellable, since
/// abandoning a read has no consequence.
///
/// A client that disconnects therefore cannot assume its mutation was
/// abandoned: once received, it is processed as if the client were still there.
pub async fn complete_mutation(request: Request, next: Next) -> Response {
    if request.method().is_safe() {
        return next.run(request).await;
    }

    match tokio::spawn(next.run(request)).await {
        Ok(response) => response,
        // Keep a handler panic behaving exactly as it does without the task.
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        // Nothing aborts this task, so only a runtime shutdown leads here.
        Err(error) => {
            ApiError::Internal(format!("mutation task cancelled: {error}")).into_response()
        }
    }
}
