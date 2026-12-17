//! Shutdown of the served API over real sockets (issue #216).

use std::{fmt::Write as _, net::SocketAddr, time::Duration};

use flaps_domain::{
    Environment, EnvironmentKey, ManagedBy, Metadata, Project, ProjectKey, SdkKeyKind,
};
use flaps_server::state::AppState;
use flaps_store::{
    KeyHasher, NewSdkKey, SdkKeyScope,
    repository::{EnvironmentRepository as _, ProjectRepository as _, SdkKeyRepository as _},
    sqlite::SqliteStore,
};
use flapsd_lib::serve::serve;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

/// Generous bound on steps that are expected to be immediate.
const STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// Drain period that no passing test can reach.
const LONG_DRAIN: Duration = Duration::from_secs(120);

const LOGIN_BODY: &str = r#"{"username":"nobody","password":"wrong"}"#;

struct RunningServer {
    address: SocketAddr,
    sdk_key: String,
    terminate: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<()>>,
}

fn random_hex(length: usize) -> String {
    let mut bytes = vec![0_u8; length];
    getrandom::fill(&mut bytes).expect("test RNG must be available");
    bytes.iter().fold(String::new(), |mut hex, byte| {
        write!(hex, "{byte:02x}").expect("writing to a string");
        hex
    })
}

async fn seed_sdk_key(store: &SqliteStore) -> String {
    let project_key = ProjectKey::new("proj").expect("project key");
    let environment_key = EnvironmentKey::new("env").expect("environment key");
    store
        .upsert_project(
            "system",
            &Project {
                key: project_key.clone(),
                name: "Project".into(),
                description: None,
                external_ref: None,
                managed_by: ManagedBy::Local,
            },
        )
        .await
        .expect("seed project");
    store
        .upsert_environment(
            "system",
            &project_key,
            &Environment {
                key: environment_key.clone(),
                name: "Environment".into(),
                external_ref: None,
                managed_by: ManagedBy::Local,
                metadata: Metadata::new(),
            },
        )
        .await
        .expect("seed environment");

    let sdk_key = format!("sv_{}", random_hex(24));
    store
        .create_sdk_key(
            "system",
            &sdk_key,
            &NewSdkKey {
                scope: SdkKeyScope {
                    project_key,
                    environment_key,
                },
                kind: SdkKeyKind::Server,
            },
        )
        .await
        .expect("seed SDK key");
    sdk_key
}

async fn start_server(drain_timeout: Duration) -> RunningServer {
    let store = SqliteStore::in_memory(KeyHasher::new(random_hex(32).into_bytes()))
        .await
        .expect("in-memory store");
    let sdk_key = seed_sdk_key(&store).await;
    let state = AppState::new(store).expect("test RNG must be available");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let address = listener.local_addr().expect("listener address");
    let (terminate, terminated) = oneshot::channel::<()>();
    let task = tokio::spawn(serve(
        listener,
        state,
        async move {
            let _ = terminated.await;
        },
        drain_timeout,
    ));
    RunningServer {
        address,
        sdk_key,
        terminate,
        task,
    }
}

/// Sends a login request without its body, and returns once the handler waits
/// for that body: the request is then in flight for certain.
async fn start_login(address: SocketAddr) -> TcpStream {
    let mut connection = TcpStream::connect(address).await.expect("connect");
    let head = format!(
        "POST /login HTTP/1.1\r\nHost: flaps\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nExpect: 100-continue\r\n\r\n",
        LOGIN_BODY.len()
    );
    connection
        .write_all(head.as_bytes())
        .await
        .expect("send request head");

    let mut interim = [0_u8; 25];
    timeout(STEP_TIMEOUT, connection.read_exact(&mut interim))
        .await
        .expect("the handler must ask for the body")
        .expect("read interim response");
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    connection
}

#[tokio::test]
async fn an_open_event_stream_does_not_block_the_shutdown() {
    let server = start_server(LONG_DRAIN).await;
    let mut stream = reqwest::Client::new()
        .get(format!("http://{}/sync/v1/events", server.address))
        .bearer_auth(&server.sdk_key)
        .send()
        .await
        .expect("open event stream");
    assert_eq!(stream.status().as_u16(), 200);

    server.terminate.send(()).expect("server is running");

    timeout(STEP_TIMEOUT, server.task)
        .await
        .expect("the server must stop while an event stream is open")
        .expect("server task")
        .expect("server result");
    let end = timeout(STEP_TIMEOUT, stream.chunk())
        .await
        .expect("the event stream must end")
        .expect("the event stream must end cleanly");
    assert!(end.is_none(), "no event was published, got: {end:?}");
}

#[tokio::test]
async fn an_in_flight_request_finishes_during_the_drain() {
    let server = start_server(LONG_DRAIN).await;
    let mut login = start_login(server.address).await;

    server.terminate.send(()).expect("server is running");
    timeout(STEP_TIMEOUT, async {
        while TcpStream::connect(server.address).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the server must refuse new connections once the drain starts");

    login
        .write_all(LOGIN_BODY.as_bytes())
        .await
        .expect("send request body");
    let mut response = String::new();
    timeout(STEP_TIMEOUT, login.read_to_string(&mut response))
        .await
        .expect("the in-flight request must be answered")
        .expect("read response");
    assert!(
        response.starts_with("HTTP/1.1 401 "),
        "unexpected response: {response}"
    );

    timeout(STEP_TIMEOUT, server.task)
        .await
        .expect("the server must stop after the last request")
        .expect("server task")
        .expect("server result");
}

#[tokio::test]
async fn a_request_that_never_finishes_is_abandoned_after_the_drain_period() {
    let server = start_server(Duration::from_millis(300)).await;
    let _stalled_login = start_login(server.address).await;

    server.terminate.send(()).expect("server is running");

    timeout(STEP_TIMEOUT, server.task)
        .await
        .expect("the drain must be bounded")
        .expect("server task")
        .expect("server result");
}

#[tokio::test]
async fn the_drain_period_only_starts_with_the_shutdown() {
    let server = start_server(Duration::from_millis(50)).await;

    tokio::time::sleep(Duration::from_millis(500)).await;

    assert!(
        !server.task.is_finished(),
        "nothing asked the server to stop"
    );
    server.terminate.send(()).expect("server is running");
    timeout(STEP_TIMEOUT, server.task)
        .await
        .expect("an idle server must stop")
        .expect("server task")
        .expect("server result");
}
