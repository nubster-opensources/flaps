# Changelog

All notable changes to this project will be documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).
This project adheres to [Semantic Versioning](docs/SEMVER_POLICY.md).

## [Unreleased]

### Added

- `flaps-domain`: rich flag model covering projects, environments, flags, variants, segments,
  targeting rules, and SDK keys.
- `flaps-eval`: evaluation engine for compiled flagd rulesets with JsonLogic targeting,
  fractional rollouts, semver operators, and a public conformance corpus.
- `flaps-compiler`: compiles the domain model into one versioned, hashed flagd ruleset per
  environment; remote and in-process evaluation cannot diverge by construction.
- `flaps-store`: multi-backend persistence (SQLite, PostgreSQL) via SQLx with schema migrations
  and an append-only transactional audit log.
- `flaps-server`: admin REST API, OFREP endpoints, ruleset sync with server-sent events,
  token-bucket rate limiting, and SDK key management.
- `flapsd`: server daemon with TOML configuration, first-admin bootstrap, and structured logging.
- `flaps-client`: OpenFeature in-process provider for Rust with HTTP sync, SSE notifications,
  local evaluation, disk snapshot fallback, and staleness metrics.
- `xtask`: release automation (version bump and idempotent crates.io publish).
- Flag and flag-set metadata carried end to end through to OFREP evaluation responses.
- Admin read endpoints now require an authenticated admin session.
- HTTP API reference (OpenAPI plus guide) with a CI coverage guard.
- CI: fmt, clippy, tests (Ubuntu, macOS, Windows), PostgreSQL integration, MSRV check,
  supply-chain audit.
- Dual MIT OR Apache-2.0 licensing, `deny.toml` supply-chain policy.

### Changed

- Raise the MSRV from Rust 1.88 to 1.89 for the August 2026 fleet baseline and prefer MSRV-compatible dependency versions during Cargo updates.
- Raise the MSRV from Rust 1.89 to 1.94, required by `sqlx` 0.9.

### Fixed

- The client no longer drops its change notification stream every `request_timeout`, which
  caused a permanent reconnect and refetch loop (#215).
- The client retries a failed ruleset fetch with backoff instead of waiting for the next
  poll, so a kill switch is not delayed by a transient error (#215).
- Admin mutations now run to completion when the client disconnects, so a committed change
  (a kill switch in particular) always reaches the served ruleset (#213).
- `flapsd` now shuts down while event stream clients are connected: open streams end and
  in-flight requests get 8 seconds to finish (#216).
- `flapsd` now handles `SIGTERM` as a graceful shutdown, like Ctrl+C (#216).

### Security

- Upgrade `sqlx` to 0.9 and the bundled SQLite (`libsqlite3-sys` 0.40) to fix CVE-2026-119375
  (RUSTSEC-2026-0459), and `url` to 2.5.9 to fix RUSTSEC-2026-0592.
- Bound the length of login credentials and the size of the login request body.
- Add a layered pre-authentication budget keyed on the connection address and
  the submitted identity, closing the username-rotation path that bypassed the
  per-account throttle (#133).
- Run password verification off the async runtime, with its concurrency bounded
  independently of the database connection pool (#133).
- Evict rate limiter buckets by sampling instead of sorting the whole table, so
  the memory bound is no longer an amplifier of its own (#133).
- Refuse impossible SDK credentials before the database lookup, and budget the
  attempt on a failed lookup rather than on a prefix known only afterwards (#134).

## M0: Foundations

### Added

- Public Cargo workspace: seven library/binary crates plus xtask.
- CI pipeline: format, Clippy, tests (3-OS matrix), supply-chain check (cargo-deny), MSRV.
- Dual MIT OR Apache-2.0 licensing.
- Public documentation set: architecture, interoperability, ADR FLAPS-001.
- `deny.toml` supply-chain policy.

[Unreleased]: https://github.com/nubster-opensources/flaps/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/nubster-opensources/flaps/releases/tag/v0.1.0
