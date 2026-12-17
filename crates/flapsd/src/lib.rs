//! Internal library for the `flapsd` daemon.
//!
//! Exposes the boot primitives (`config`, `bootstrap`) and the serving
//! primitives (`serve`, `termination`) as testable units.
//! The `main` binary wires them together and delegates all orchestration here.

pub mod bootstrap;
pub mod config;
pub mod serve;
pub mod termination;
