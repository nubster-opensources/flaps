//! Termination signals received by the real `flapsd` process (issue #216).
#![cfg(unix)]

use std::{
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// Kills the daemon if a test fails before it has stopped.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn poll_until<T>(what: &str, mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + STEP_TIMEOUT;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn assert_signal_stops_the_daemon(signal: &str) {
    let directory = tempfile::tempdir().expect("temporary directory");
    let address = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("free port");
    let config = directory.path().join("flapsd.toml");
    let database = directory.path().join("flaps.db");
    std::fs::write(
        &config,
        format!(
            "database_url = \"sqlite://{}?mode=rwc\"\nbind_addr = \"{address}\"\n",
            database.display()
        ),
    )
    .expect("write configuration");
    let mut pepper = [0_u8; 32];
    getrandom::fill(&mut pepper).expect("test RNG must be available");

    let mut daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_flapsd"))
            .arg("--config")
            .arg(&config)
            .env("FLAPS_HMAC_PEPPER", format!("{pepper:02x?}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start flapsd"),
    );
    poll_until("flapsd to listen", || TcpStream::connect(address).ok());

    let sent = Command::new("kill")
        .args(["-s", signal, &daemon.0.id().to_string()])
        .status()
        .expect("run kill");
    assert!(sent.success(), "the signal must be delivered");

    let status = poll_until("flapsd to stop", || {
        daemon.0.try_wait().expect("daemon status")
    });
    assert!(
        status.success(),
        "{signal} must end in a graceful shutdown, got: {status}"
    );
}

#[test]
fn sigterm_stops_the_daemon_gracefully() {
    assert_signal_stops_the_daemon("TERM");
}

#[test]
fn sigint_stops_the_daemon_gracefully() {
    assert_signal_stops_the_daemon("INT");
}
