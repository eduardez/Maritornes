//! Maritornes — community GPU node agent.
//!
//! ClearML is the only scheduler, queue and job assigner. Maritornes installs,
//! configures and supervises the ClearML Agent subprocess on the contributor
//! node, enforces local consent/availability/limits, keeps node identity,
//! inventory and heartbeat with Ventero, and serves local control. Local state
//! lives in SQLite under the user state dir; configuration in `config.toml`.
//! Local pause always prevails and a missing mandatory observation blocks.

pub mod clearml_agent;
pub mod cli;
pub mod config;
pub mod doctor;
pub mod identity;
pub mod inventory;
pub mod local;
pub mod metrics;
pub mod policy;
pub mod service;
pub mod signing;
pub mod state;
pub mod transport;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
