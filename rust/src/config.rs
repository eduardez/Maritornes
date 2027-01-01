//! Node configuration (`~/.config/maritornes/config.toml`).
//!
//! Holds the Ventero base URL, node name, local policy, state/identity paths
//! and the pinned ClearML Agent runtime settings. Missing mandatory values are
//! errors, never defaults that would silently weaken the node.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const CLEARML_AGENT_VERSION: &str = "4.0.19";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    /// Ventero node API base URL, e.g. `https://nodes.example/api/v1`.
    pub server_url: String,
    /// Human readable node name (hostname by default).
    pub node_name: String,
    /// Local policy; see [`crate::policy::LocalPolicy`].
    #[serde(default)]
    pub policy: serde_json::Value,
    /// State directory (SQLite db + identity). Defaults to XDG state.
    #[serde(default = "default_state_dir")]
    pub state_dir: PathBuf,
    /// Pinned ClearML Agent runtime and queue binding.
    #[serde(default)]
    pub clearml: ClearMlConfig,
}

/// ClearML Agent runtime configuration. Credentials are deliberately absent:
/// they only live in `clearml.conf` (mode 0600), never in this config or argv.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClearMlConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_venv_dir")]
    pub venv_dir: PathBuf,
    #[serde(default = "default_agent_version")]
    pub agent_version: String,
    #[serde(default = "default_state_dir")]
    pub config_dir: PathBuf,
    #[serde(default = "default_agent_config")]
    pub agent_config: PathBuf,
    #[serde(default = "default_queue")]
    pub queue: String,
    #[serde(default)]
    pub allowed_queues: Vec<String>,
    #[serde(default)]
    pub gpu_uuid: String,
    #[serde(default = "default_image_ref")]
    pub image_ref: String,
    #[serde(default = "default_python")]
    pub python: String,
    #[serde(default = "default_max_memory_mb")]
    pub max_memory_mb: u32,
    #[serde(default = "default_max_cpus")]
    pub max_cpus: u32,
    #[serde(default = "default_pids_limit")]
    pub pids_limit: u32,
    #[serde(default = "default_podman")]
    pub podman_bin: PathBuf,
    #[serde(default)]
    pub agent_bin: PathBuf,
    #[serde(default)]
    pub docker_shim: PathBuf,
    #[serde(default = "default_python3")]
    pub python3: PathBuf,
    /// Standalone execution: the pinned image already contains the code and a
    /// preinstalled clearml-agent; the daemon adds `--standalone-mode` and
    /// forces the code dir so nothing is cloned or installed at runtime.
    #[serde(default)]
    pub standalone: bool,
    /// Code directory inside the image (required when standalone is true).
    #[serde(default)]
    pub code_dir: String,
    /// Commit SHA the pinned image was built from (provenance for workloads).
    /// Optional; "unknown" is reported when absent.
    #[serde(default)]
    pub code_revision: String,
}

impl ClearMlConfig {
    /// Host directory backing the venvs cache the daemon creates; mapped into
    /// containers as /work/venvs via docker_internal_mounts.
    pub fn venvs_host_dir(&self) -> std::path::PathBuf {
        std::path::Path::new(&self.venv_dir).join("venvs-cache")
    }
}

impl Default for ClearMlConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            venv_dir: default_venv_dir(),
            agent_version: default_agent_version(),
            config_dir: default_state_dir(),
            agent_config: default_agent_config(),
            queue: default_queue(),
            allowed_queues: Vec::new(),
            gpu_uuid: String::new(),
            image_ref: default_image_ref(),
            python: default_python(),
            max_memory_mb: default_max_memory_mb(),
            max_cpus: default_max_cpus(),
            pids_limit: default_pids_limit(),
            podman_bin: default_podman(),
            agent_bin: PathBuf::new(),
            docker_shim: default_docker_shim(),
            python3: default_python3(),
            standalone: false,
            code_dir: String::new(),
            code_revision: String::new(),
        }
    }
}

impl ClearMlConfig {
    pub fn validate(&self) -> Result<()> {
        if self.agent_version != CLEARML_AGENT_VERSION {
            anyhow::bail!(
                "clearml.agent_version must be pinned to {CLEARML_AGENT_VERSION}, got {}",
                self.agent_version
            );
        }
        if !self.enabled {
            return Ok(());
        }
        if self.venv_dir.as_os_str().is_empty() {
            anyhow::bail!("clearml.venv_dir is required");
        }
        if self.config_dir.as_os_str().is_empty() {
            anyhow::bail!("clearml.config_dir is required");
        }
        if self.queue.trim().is_empty() {
            anyhow::bail!("clearml.queue is required when ClearML is enabled");
        }
        if !self.allowed_queues.is_empty() && !self.allowed_queues.iter().any(|q| q == &self.queue)
        {
            anyhow::bail!("clearml.queue is not in clearml.allowed_queues");
        }
        validate_gpu_uuid(&self.gpu_uuid)?;
        validate_image_ref(&self.image_ref)?;
        if !self.python.starts_with("python") {
            anyhow::bail!("clearml.python must name a Python interpreter");
        }
        if self.standalone && self.code_dir.trim().is_empty() {
            anyhow::bail!("clearml.code_dir is required when clearml.standalone is enabled");
        }
        if !self.standalone && !self.code_dir.trim().is_empty() {
            anyhow::bail!("clearml.code_dir is only valid with clearml.standalone enabled");
        }
        if self.max_memory_mb == 0 || self.pids_limit == 0 {
            anyhow::bail!("clearml memory and pids limits must be positive");
        }
        if self.max_cpus > 0 && !cgroup_cpu_available() {
            anyhow::bail!(
                "clearml.max_cpus={} cannot be enforced: no cpu controller in this user's cgroup; set clearml.max_cpus = 0 to run without a CPU quota",
                self.max_cpus
            );
        }
        if self.podman_bin.as_os_str().is_empty() {
            anyhow::bail!("clearml.podman_bin is required");
        }
        if self.python3.as_os_str().is_empty() {
            anyhow::bail!("clearml.python3 is required");
        }
        Ok(())
    }

    pub fn agent_bin(&self) -> PathBuf {
        if self.agent_bin.as_os_str().is_empty() {
            self.venv_dir.join("bin/clearml-agent")
        } else {
            self.agent_bin.clone()
        }
    }
}

fn validate_gpu_uuid(value: &str) -> Result<()> {
    if value.is_empty() || value == "all" {
        anyhow::bail!("clearml.gpu_uuid must identify exactly one GPU UUID");
    }
    if value.contains(',')
        || value.contains(char::is_whitespace)
        || value.contains(char::is_control)
        || value.starts_with('-')
    {
        anyhow::bail!("clearml.gpu_uuid is invalid");
    }
    Ok(())
}

fn validate_image_ref(value: &str) -> Result<()> {
    let Some((name, digest)) = value.rsplit_once("@sha256:") else {
        anyhow::bail!("clearml.image_ref must be pinned by @sha256:<digest>");
    };
    if name.trim().is_empty()
        || digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        anyhow::bail!("clearml.image_ref must be a single image pinned by a valid sha256 digest");
    }
    Ok(())
}

fn default_true() -> bool {
    true
}

pub(crate) fn cgroup_cpu_available() -> bool {
    let Ok(cgroup) = std::fs::read_to_string("/proc/self/cgroup") else {
        return false;
    };
    let Some(path) = cgroup.lines().find_map(|line| {
        let mut parts = line.splitn(3, ':');
        let (Some(_), Some(controllers), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        controllers.is_empty().then_some(path)
    }) else {
        return false;
    };
    let root = if path == "/" {
        "/sys/fs/cgroup".to_string()
    } else {
        format!("/sys/fs/cgroup{path}")
    };
    std::fs::read_to_string(format!("{root}/cgroup.controllers"))
        .map(|list| list.split_whitespace().any(|c| c == "cpu"))
        .unwrap_or(false)
}

fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        return PathBuf::from(xdg).join("maritornes");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".local/state/maritornes")
}

fn default_venv_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join("venvs/clearml-agent")
}

fn default_agent_version() -> String {
    CLEARML_AGENT_VERSION.into()
}

fn default_agent_config() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config/maritornes/clearml.conf")
}

fn default_docker_shim() -> PathBuf {
    default_state_dir().join("bin/docker")
}

fn default_queue() -> String {
    let host =
        std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_else(|_| "node".into());
    format!("gpu-{}", host.trim().to_lowercase())
}

fn default_image_ref() -> String {
    "nvidia/cuda:12.6.3-cudnn-runtime-ubuntu20.04@sha256:d725ef37f6fcdd569b652e7a6432f9b050ff71fa1f858946ea9b705704b1581a".into()
}

fn default_python() -> String {
    "python3".into()
}

fn default_python3() -> PathBuf {
    PathBuf::from("python3")
}

fn default_podman() -> PathBuf {
    PathBuf::from("podman")
}

fn default_max_memory_mb() -> u32 {
    8192
}

fn default_max_cpus() -> u32 {
    0
}

fn default_pids_limit() -> u32 {
    512
}

impl Config {
    pub fn default_path() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("maritornes/config.toml");
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join(".config/maritornes/config.toml")
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let cfg: Config = toml::from_str(&raw).context("parsing config.toml")?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.server_url.trim().is_empty() {
            anyhow::bail!("server_url is required");
        }
        if !(self.server_url.starts_with("https://") || self.server_url.starts_with("http://")) {
            anyhow::bail!("server_url must start with https:// (or http:// for local tests)");
        }
        if self.node_name.trim().is_empty() {
            anyhow::bail!("node_name is required");
        }
        self.clearml.validate()
    }

    pub fn state_db(&self) -> PathBuf {
        self.state_dir.join("state.db")
    }

    pub fn identity_dir(&self) -> PathBuf {
        self.state_dir.join("identity")
    }

    /// Test helper with a private temp state/config layout and ClearML disabled.
    pub fn for_tests(state_dir: &Path) -> Self {
        Self {
            server_url: "http://127.0.0.1:9".into(),
            node_name: "test-node".into(),
            policy: serde_json::json!({}),
            state_dir: state_dir.to_path_buf(),
            clearml: ClearMlConfig {
                enabled: false,
                config_dir: state_dir.join("config"),
                agent_config: state_dir.join("config/clearml.conf"),
                venv_dir: state_dir.join("venv"),
                docker_shim: state_dir.join("bin/docker"),
                ..ClearMlConfig::default()
            },
        }
    }
}
