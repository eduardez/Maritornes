//! Container runtime abstraction.
//!
//! `Runtime` is implemented by [`podman::PodmanRuntime`] for the real node and
//! by [`MockRuntime`] for tests. No implementation ever uses a shell: all
//! process arguments are passed separately.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

pub mod podman;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunSpec {
    pub attempt_id: String,
    pub generation: i64,
    pub image_ref: String,
    pub gpu_uuid: String,
    /// Command arguments executed inside the container.
    pub command: Vec<String>,
    /// Directory mounted read-write for the attempt (results dir).
    pub workdir: String,
    /// tmpfs size limit for /tmp, MiB.
    pub tmpfs_mb: u32,
    /// Hard CPU quota (CPUs).
    #[serde(default = "default_cpus")]
    pub cpus: u32,
    /// Hard RAM limit, MiB.
    #[serde(default = "default_memory_mb")]
    pub memory_mb: u32,
    /// Max PIDs (fork bomb guard).
    #[serde(default = "default_pids")]
    pub pids_limit: u32,
}

fn default_cpus() -> u32 {
    2
}
fn default_memory_mb() -> u32 {
    4096
}
fn default_pids() -> u32 {
    256
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContainerStatus {
    pub name: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub gpu_devices: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PreparedRun {
    pub name: String,
}

/// Deterministic container name for an attempt + generation.
pub fn container_name(attempt_id: &str, generation: i64) -> String {
    // attempt ids are uuids (hex + dashes); sanitize defensively to [a-z0-9-].
    let safe: String = attempt_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!("maritornes-{}-g{}", safe.trim_matches('-'), generation)
}

pub trait Runtime {
    /// Create (but do not start) the container.
    fn prepare(&self, spec: &RunSpec) -> Result<PreparedRun>;
    /// Start a previously prepared container.
    fn start(&self, name: &str) -> Result<()>;
    /// Inspect a container by name (None when it does not exist).
    fn inspect(&self, name: &str) -> Result<Option<ContainerStatus>>;
    /// Stop (and remove) a container. Never touches the network.
    fn stop(&self, name: &str) -> Result<()>;
}

/// Test runtime recording prepared/started/stopped containers.
#[derive(Default)]
pub struct MockRuntime {
    specs: Mutex<Vec<(String, RunSpec)>>,
    started: Mutex<Vec<String>>,
    stopped: Mutex<Vec<String>>,
}

impl MockRuntime {
    pub fn created(&self) -> Vec<String> {
        self.specs
            .lock()
            .unwrap()
            .iter()
            .map(|(n, _)| n.clone())
            .collect()
    }
    pub fn specs(&self) -> Vec<RunSpec> {
        self.specs
            .lock()
            .unwrap()
            .iter()
            .map(|(_, s)| s.clone())
            .collect()
    }
    pub fn started(&self) -> Vec<String> {
        self.started.lock().unwrap().clone()
    }
    pub fn stopped(&self) -> Vec<String> {
        self.stopped.lock().unwrap().clone()
    }
}

impl Runtime for MockRuntime {
    fn prepare(&self, spec: &RunSpec) -> Result<PreparedRun> {
        let name = container_name(&spec.attempt_id, spec.generation);
        self.specs
            .lock()
            .unwrap()
            .push((name.clone(), spec.clone()));
        Ok(PreparedRun { name })
    }

    fn start(&self, name: &str) -> Result<()> {
        self.started.lock().unwrap().push(name.to_string());
        Ok(())
    }

    fn inspect(&self, name: &str) -> Result<Option<ContainerStatus>> {
        let known = self.specs.lock().unwrap().iter().any(|(n, _)| n == name);
        if !known {
            return Ok(None);
        }
        Ok(Some(ContainerStatus {
            name: name.to_string(),
            running: self.started.lock().unwrap().iter().any(|n| n == name),
            exit_code: None,
            gpu_devices: self
                .specs
                .lock()
                .unwrap()
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, s)| vec![format!("nvidia.com/gpu={}", s.gpu_uuid)])
                .unwrap_or_default(),
        }))
    }

    fn stop(&self, name: &str) -> Result<()> {
        self.stopped.lock().unwrap().push(name.to_string());
        Ok(())
    }
}
