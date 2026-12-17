//! Regression tests for issue #213: an admin mutation must run to completion
//! even when its client disconnects after the store commit.
//!
//! The HTTP server drops the request future when the client goes away, which
//! [`tokio::task::JoinHandle::abort`] reproduces. Each test parks the mutation
//! at an exact point instead of guessing with a delay: it holds a read guard on
//! the ruleset cache, so the request validates and commits, then blocks on the
//! cache write lock. That queued writer is observable, and the request is
//! dropped right there.

use std::time::Duration;

use axum::{
    body::Body,
    http::{Method, Request},
};
use flaps_domain::{
    Environment, EnvironmentKey, Flag, FlagEnvConfig, FlagKey, FlagType, ManagedBy, MatchOperator,
    Metadata, Predicate, Project, ProjectKey, Segment, SegmentKey, SegmentMatch, ServeTarget,
    TargetingRule, ValueType, VariantKey, VariantValue, Variants,
};
use flaps_server::{
    bootstrap_admin, build_router, recompile::recompile_environment, state::AppState,
};
use flaps_store::{
    hash::KeyHasher,
    repository::{
        AccountRepository as _, EnvironmentRepository as _, FlagEnvConfigRepository as _,
        FlagRepository as _, ProjectRepository as _, SegmentRepository as _,
        SessionRepository as _,
    },
    sqlite::SqliteStore,
};
use tokio::time::{sleep, timeout};
use tower::ServiceExt as _;

const ADMIN_USER: &str = "test-admin";

const PROJECT_URI: &str = "/projects/proj";
const ENVIRONMENT_URI: &str = "/projects/proj/environments/prod";
const FLAG_URI: &str = "/projects/proj/flags/checkout";
const SEGMENT_URI: &str = "/projects/proj/segments/beta";
const CONFIG_URI: &str = "/projects/proj/flags/checkout/environments/prod/config";

/// Upper bound on any awaited outcome; only ever elapses on failure.
const DEADLINE: Duration = Duration::from_secs(5);

/// Generates a throwaway admin password, so that none is hard-coded.
fn random_password() -> String {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).expect("test RNG must be available");
    hex::encode(bytes)
}

struct Harness {
    app: axum::Router,
    state: AppState<SqliteStore>,
    token: String,
}

fn project_key() -> ProjectKey {
    ProjectKey::new("proj").unwrap()
}

fn environment_key() -> EnvironmentKey {
    EnvironmentKey::new("prod").unwrap()
}

fn project(name: &str) -> Project {
    Project {
        key: project_key(),
        name: name.to_owned(),
        description: None,
        external_ref: None,
        managed_by: ManagedBy::Local,
    }
}

fn environment(name: &str) -> Environment {
    Environment {
        key: environment_key(),
        name: name.to_owned(),
        external_ref: None,
        managed_by: ManagedBy::Local,
        metadata: Metadata::new(),
    }
}

fn flag(name: &str) -> Flag {
    Flag {
        key: FlagKey::new("checkout").unwrap(),
        name: name.to_owned(),
        description: None,
        flag_type: FlagType::Ops,
        value_type: ValueType::Boolean,
        variants: Variants::new(
            ValueType::Boolean,
            [
                (VariantKey::new("on").unwrap(), VariantValue::Bool(true)),
                (VariantKey::new("off").unwrap(), VariantValue::Bool(false)),
            ],
        )
        .unwrap(),
        metadata: Metadata::new(),
    }
}

fn segment(tier: &str) -> Segment {
    Segment {
        key: SegmentKey::new("beta").unwrap(),
        name: "Beta".to_owned(),
        match_expr: SegmentMatch::Predicate(Predicate {
            attribute: "tier".to_owned(),
            operator: MatchOperator::Equals,
            values: vec![serde_json::json!(tier)],
        }),
    }
}

fn config(enabled: bool) -> FlagEnvConfig {
    FlagEnvConfig {
        enabled,
        rules: vec![TargetingRule {
            segments: vec![SegmentKey::new("beta").unwrap()],
            serve: ServeTarget::Fixed(VariantKey::new("off").unwrap()),
        }],
        default_rule: ServeTarget::Fixed(VariantKey::new("on").unwrap()),
    }
}

/// Builds an app whose `prod` environment serves one enabled flag that
/// references one segment, with the ruleset already cached.
async fn make_harness() -> Harness {
    let store = SqliteStore::in_memory(KeyHasher::new(b"cancelled-mutation-test-pepper-32"))
        .await
        .expect("in-memory store");
    let password = random_password();
    bootstrap_admin(&store, ADMIN_USER, &password)
        .await
        .expect("bootstrap admin");
    let account = store
        .verify_credentials(ADMIN_USER, &password)
        .await
        .unwrap()
        .expect("admin account");
    let token = store
        .create_session(&account.id, Duration::from_secs(3600))
        .await
        .unwrap()
        .token;

    let project_key = project_key();
    let environment_key = environment_key();
    let flag = flag("Checkout");
    store
        .upsert_project("test", &project("Project"))
        .await
        .unwrap();
    store
        .upsert_environment("test", &project_key, &environment("Production"))
        .await
        .unwrap();
    store
        .upsert_segment("test", &project_key, &segment("beta"))
        .await
        .unwrap();
    store
        .upsert_flag("test", &project_key, &flag)
        .await
        .unwrap();
    store
        .upsert_flag_env_config(
            "test",
            &project_key,
            &flag.key,
            &environment_key,
            &config(true),
        )
        .await
        .unwrap();

    let state = AppState::new(store).expect("test RNG must be available");
    recompile_environment(&state, &project_key, &environment_key)
        .await
        .expect("initial compile");

    Harness {
        app: build_router(state.clone()),
        state,
        token,
    }
}

impl Harness {
    fn request(&self, method: Method, uri: &str, body: Option<serde_json::Value>) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", self.token))
            .body(body.map_or_else(Body::empty, |json| Body::from(json.to_string())))
            .unwrap()
    }

    /// Sends `request` and drops it once it has committed and is waiting to
    /// update the cache. `while_parked` then runs before the cache is released.
    async fn disconnect_before_cache_update(
        &self,
        request: Request<Body>,
        while_parked: impl AsyncFnOnce(),
    ) {
        let cache_guard = self.state.cache.read().await;
        let in_flight = tokio::spawn(self.app.clone().oneshot(request));

        // A queued writer makes `try_read` fail: the mutation got that far.
        timeout(DEADLINE, async {
            while self.state.cache.try_read().is_ok() {
                assert!(
                    !in_flight.is_finished(),
                    "the mutation must reach the cache update"
                );
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the mutation must reach the cache update");

        in_flight.abort();
        assert!(
            in_flight
                .await
                .expect_err("request must be dropped")
                .is_cancelled()
        );

        while_parked().await;
        drop(cache_guard);
    }

    /// Asserts that a disconnected mutation still recompiles the environment
    /// and notifies subscribers. Returns the ruleset document then served.
    async fn assert_recompiled_after_disconnect(
        &self,
        method: Method,
        uri: &str,
        body: Option<serde_json::Value>,
    ) -> String {
        let label = format!("{method} {uri}");
        let mut events = self.state.events.subscribe();
        self.disconnect_before_cache_update(self.request(method, uri, body), async || {})
            .await;

        let event = timeout(DEADLINE, events.recv())
            .await
            .unwrap_or_else(|_| panic!("{label}: no sync event after the client disconnected"))
            .expect("event channel open");
        assert_eq!(event.project, project_key(), "{label}");
        assert_eq!(event.environment, environment_key(), "{label}");

        let cache = self.state.cache.read().await;
        cache[&(project_key(), environment_key())].document.clone()
    }

    /// Asserts that a disconnected deletion still evicts the environment.
    async fn assert_evicted_after_disconnect(&self, uri: &str) {
        self.disconnect_before_cache_update(self.request(Method::DELETE, uri, None), async || {})
            .await;

        let cache_key = (project_key(), environment_key());
        timeout(DEADLINE, async {
            while self.state.cache.read().await.contains_key(&cache_key) {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("DELETE {uri}: deleted environment is still served"));
    }
}

fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap()
}

#[tokio::test]
async fn kill_switch_is_applied_when_the_client_disconnects() {
    let harness = make_harness().await;
    let document = harness
        .assert_recompiled_after_disconnect(Method::PUT, CONFIG_URI, Some(json(&config(false))))
        .await;
    assert!(
        document.contains("DISABLED"),
        "the served ruleset must carry the committed kill switch, got {document}"
    );
}

#[tokio::test]
async fn config_deletion_is_applied_when_the_client_disconnects() {
    let harness = make_harness().await;
    let document = harness
        .assert_recompiled_after_disconnect(Method::DELETE, CONFIG_URI, None)
        .await;
    assert!(!document.contains("checkout"), "got {document}");
}

#[tokio::test]
async fn flag_update_is_applied_when_the_client_disconnects() {
    let harness = make_harness().await;
    harness
        .assert_recompiled_after_disconnect(Method::PUT, FLAG_URI, Some(json(&flag("Renamed"))))
        .await;
}

#[tokio::test]
async fn flag_deletion_is_applied_when_the_client_disconnects() {
    let harness = make_harness().await;
    let document = harness
        .assert_recompiled_after_disconnect(Method::DELETE, FLAG_URI, None)
        .await;
    assert!(!document.contains("checkout"), "got {document}");
}

#[tokio::test]
async fn segment_update_is_applied_when_the_client_disconnects() {
    let harness = make_harness().await;
    let document = harness
        .assert_recompiled_after_disconnect(Method::PUT, SEGMENT_URI, Some(json(&segment("gold"))))
        .await;
    assert!(document.contains("gold"), "got {document}");
}

#[tokio::test]
async fn environment_update_is_applied_when_the_client_disconnects() {
    let harness = make_harness().await;
    harness
        .assert_recompiled_after_disconnect(
            Method::PUT,
            ENVIRONMENT_URI,
            Some(json(&environment("Renamed"))),
        )
        .await;
}

#[tokio::test]
async fn project_update_is_applied_when_the_client_disconnects() {
    let harness = make_harness().await;
    harness
        .assert_recompiled_after_disconnect(
            Method::PUT,
            PROJECT_URI,
            Some(json(&project("Renamed"))),
        )
        .await;
}

#[tokio::test]
async fn environment_deletion_is_applied_when_the_client_disconnects() {
    make_harness()
        .await
        .assert_evicted_after_disconnect(ENVIRONMENT_URI)
        .await;
}

#[tokio::test]
async fn project_deletion_is_applied_when_the_client_disconnects() {
    make_harness()
        .await
        .assert_evicted_after_disconnect(PROJECT_URI)
        .await;
}

#[tokio::test]
async fn project_lock_is_held_until_the_cache_is_updated() {
    let harness = make_harness().await;
    let request = harness.request(Method::PUT, CONFIG_URI, Some(json(&config(false))));
    harness
        .disconnect_before_cache_update(request, async || {
            let lock = timeout(
                Duration::from_millis(200),
                harness.state.lock_project(&project_key()),
            )
            .await;
            assert!(
                lock.is_err(),
                "another mutation must not start before the cache reflects this one"
            );
        })
        .await;

    timeout(DEADLINE, harness.state.lock_project(&project_key()))
        .await
        .expect("the lock must be released once the mutation completes");
}
