//! Node configuration (`~/.config/maritornes/config.toml`).
//!
//! Holds the Ventero base URL, the node name, the local policy and the paths
//! for state/identity. Missing mandatory values are an error, never a default
//! that would silently weaken the node.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    /// Ventero node API base URL, e.g. `https://nodes.example/api/v1`.
    pub server_url: String,
    /// Human readable node name (hostname by default).
    pub node_name: String,
    /// Local policy; see [`crate::policy::LocalPolicy`].
    #[serde(default)]
    pub policy: serde_json::Value,
    /// State directory (SQLite db + spool + identity). Defaults to XDG state.
    #[serde(default = "default_state_dir")]
    pub state_dir: PathBuf,
}

fn default_state_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        return PathBuf::from(xdg).join("maritornes");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".local/state/maritornes")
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
        Ok(())
    }

    pub fn state_db(&self) -> PathBuf {
        self.state_dir.join("state.db")
    }

    pub fn identity_dir(&self) -> PathBuf {
        self.state_dir.join("identity")
    }
}
