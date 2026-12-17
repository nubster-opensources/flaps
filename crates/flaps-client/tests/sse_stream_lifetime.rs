//! Regression tests for issue #215: `request_timeout` bounds requests, not the
//! lifetime of the SSE stream, and a failed ruleset fetch is retried without
//! waiting for the polling fallback.
//!
//! The server is scripted rather than real, because these tests need responses
//! a healthy server never gives. The poll interval is always far longer than a
//! test, so the polling fallback can never explain a success.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use flaps_client::{FlapsProvider, FlapsProviderConfig};
use futures_util::StreamExt as _;
use open_feature::EvaluationContext;
use open_feature::provider::FeatureProvider;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

/// Upper bound on any awaited outcome; only ever elapses on failure.
const DEADLINE: Duration = Duration::from_secs(5);

/// How the scripted server answers.
#[derive(Clone)]
struct Script {
    /// Current ruleset version, also announced on the event stream.
    version: watch::Sender<u64>,
    /// Ruleset requests still to be answered with a 500.
    failing_fetches: Arc<AtomicUsize>,
    /// Whether the next ruleset request hangs instead of being answered.
    hang_next_fetch: Arc<AtomicBool>,
    /// Whether the next event stream request hangs before its headers.
    hang_next_stream: Arc<AtomicBool>,
    /// Event stream requests received.
    stream_requests: Arc<AtomicUsize>,
}

impl Script {
    fn new() -> Self {
        Self {
            version: watch::Sender::new(1),
            failing_fetches: Arc::default(),
            hang_next_fetch: Arc::default(),
            hang_next_stream: Arc::default(),
            stream_requests: Arc::default(),
        }
    }
}

async fn serve_ruleset(State(script): State<Script>) -> Response {
    if script.hang_next_fetch.swap(false, Ordering::SeqCst) {
        std::future::pending::<()>().await;
    }
    if script
        .failing_fetches
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
            left.checked_sub(1)
        })
        .is_ok()
    {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let version = *script.version.borrow();
    (
        [("X-Flaps-Version", version.to_string())],
        r#"{"flags":{}}"#,
    )
        .into_response()
}

/// Streams one event per version change, and nothing at all in between.
async fn serve_events(State(script): State<Script>) -> Response {
    script.stream_requests.fetch_add(1, Ordering::SeqCst);
    if script.hang_next_stream.swap(false, Ordering::SeqCst) {
        std::future::pending::<()>().await;
    }
    let changes = futures_util::stream::unfold(script.version.subscribe(), |mut changes| async {
        changes.changed().await.ok()?;
        let version = *changes.borrow_and_update();
        let frame = format!("data:{{\"environment\":\"prod\",\"version\":{version}}}\n\n");
        Some((frame, changes))
    });
    Response::new(Body::from_stream(
        changes.map(|frame| Ok::<_, Infallible>(Bytes::from(frame))),
    ))
}

async fn spawn_server(script: Script) -> SocketAddr {
    let app = Router::new()
        .route("/sync/v1/ruleset", get(serve_ruleset))
        .route("/sync/v1/events", get(serve_events))
        .with_state(script);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

async fn start_provider(addr: SocketAddr, request_timeout: Duration) -> FlapsProvider {
    let mut provider = FlapsProvider::new(FlapsProviderConfig {
        request_timeout,
        poll_interval: Duration::from_secs(3600),
        backoff_base: Duration::from_millis(10),
        backoff_max: Duration::from_millis(50),
        ..FlapsProviderConfig::new(format!("http://{addr}"), "test-key")
    });
    provider.initialize(&EvaluationContext::default()).await;
    provider
}

async fn wait_until(what: &str, condition: impl Fn() -> bool) {
    timeout(DEADLINE, async {
        while !condition() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
}

#[tokio::test]
async fn idle_stream_outlives_the_request_timeout() {
    let script = Script::new();
    let request_timeout = Duration::from_millis(300);
    let _provider = start_provider(spawn_server(script.clone()).await, request_timeout).await;
    wait_until("the stream is open", || {
        script.version.receiver_count() == 1
    })
    .await;

    sleep(request_timeout * 5).await;

    assert_eq!(
        script.stream_requests.load(Ordering::SeqCst),
        1,
        "an idle stream must not be reopened"
    );
}

#[tokio::test]
async fn fetch_failing_after_a_notification_is_retried() {
    let script = Script::new();
    // Long enough that no reconnection can hide a missing retry.
    let provider =
        start_provider(spawn_server(script.clone()).await, Duration::from_secs(60)).await;
    wait_until("the stream is open and version 1 is loaded", || {
        script.version.receiver_count() == 1 && provider.sync_status().version == Some(1)
    })
    .await;
    // Let the fetch that follows the stream opening finish, so that the
    // failures below hit the fetch triggered by the notification.
    sleep(Duration::from_millis(200)).await;

    script.failing_fetches.store(2, Ordering::SeqCst);
    script.version.send_replace(2);

    wait_until("version 2 is loaded", || {
        provider.sync_status().version == Some(2)
    })
    .await;
    assert_eq!(script.failing_fetches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn hung_fetch_is_abandoned_after_the_request_timeout() {
    let script = Script::new();
    script.hang_next_fetch.store(true, Ordering::SeqCst);
    let provider = start_provider(spawn_server(script).await, Duration::from_millis(200)).await;

    wait_until("version 1 is loaded", || {
        provider.sync_status().version == Some(1)
    })
    .await;
}

#[tokio::test]
async fn hung_stream_opening_is_abandoned_after_the_request_timeout() {
    let script = Script::new();
    script.hang_next_stream.store(true, Ordering::SeqCst);
    let _provider = start_provider(
        spawn_server(script.clone()).await,
        Duration::from_millis(200),
    )
    .await;

    wait_until("the stream is open", || {
        script.version.receiver_count() == 1
    })
    .await;
}
