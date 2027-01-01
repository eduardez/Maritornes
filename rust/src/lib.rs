//! Maritornes — community GPU node agent.
//!
//! Ventero assigns (offers, generations, leases); this agent executes locally
//! in rootless Podman and reports telemetry. Local state lives in SQLite under
//! the user state dir; configuration lives in `config.toml`. Local pause always
//! prevails and a missing mandatory observation blocks execution.

pub mod cli;
pub mod config;
pub mod doctor;
pub mod identity;
pub mod inventory;
pub mod local;
pub mod metrics;
pub mod policy;
pub mod runtime;
pub mod scheduler;
pub mod service;
pub mod spool;
pub mod state;
pub mod transport;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
