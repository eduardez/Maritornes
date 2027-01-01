//! Rootless Podman runtime with per-UUID CDI device and strict isolation.
//!
//! Arguments are passed separately to `podman` (never through a shell). The
//! container runs with `--network=none`, read-only rootfs, capped tmpfs,
//! `--cap-drop=ALL`, `no-new-privileges`, an unprivileged user and exactly the
//! CDI device `nvidia.com/gpu=<uuid>` granted by the offer.

use anyhow::{bail, Context, Result};
use std::process::Command;

use super::{container_name, ContainerStatus, PreparedRun, RunSpec, Runtime};

pub struct PodmanRuntime {
    pub binary: String,
}

impl Default for PodmanRuntime {
    fn default() -> Self {
        Self {
            binary: "podman".into(),
        }
    }
}

impl PodmanRuntime {
    /// Build the full argument list for `podman create`. Pure: unit-testable.
    pub fn create_args(spec: &RunSpec) -> Vec<String> {
        let name = container_name(&spec.attempt_id, spec.generation);
        let mut args: Vec<String> = vec![
            "create".into(),
            "--name".into(),
            name,
            "--rm".into(),
            "--network=none".into(),
            "--read-only".into(),
            "--tmpfs".into(),
            format!("/tmp:rw,size={}m,nosuid,nodev", spec.tmpfs_mb),
            "--user".into(),
            "65534:65534".into(),
            "--cpus".into(),
            spec.cpus.to_string(),
            "--memory".into(),
            format!("{}m", spec.memory_mb),
            "--pids-limit".into(),
            spec.pids_limit.to_string(),
            "--cap-drop=ALL".into(),
            "--security-opt".into(),
            "no-new-privileges".into(),
            "--device".into(),
            format!("nvidia.com/gpu={}", spec.gpu_uuid),
            "--mount".into(),
            format!("type=bind,source={},target=/work,rw", spec.workdir),
            "--label".into(),
            format!("maritornes.attempt={}", spec.attempt_id),
            "--label".into(),
            format!("maritornes.generation={}", spec.generation),
            spec.image_ref.clone(),
        ];
        args.extend(spec.command.iter().cloned());
        args
    }

    fn run(&self, args: &[&str]) -> Result<std::process::Output> {
        Command::new(&self.binary)
            .args(args)
            .output()
            .with_context(|| format!("running {} {:?}", self.binary, args))
    }
}

impl Runtime for PodmanRuntime {
    fn prepare(&self, spec: &RunSpec) -> Result<PreparedRun> {
        let name = container_name(&spec.attempt_id, spec.generation);
        // Idempotent: if the container already exists, reuse it.
        if self.inspect(&name)?.is_some() {
            return Ok(PreparedRun { name });
        }
        let owned = Self::create_args(spec);
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        let out = self.run(&refs)?;
        if !out.status.success() {
            bail!(
                "podman create failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(PreparedRun { name })
    }

    fn start(&self, name: &str) -> Result<()> {
        let out = self.run(&["start", name])?;
        if !out.status.success() {
            bail!(
                "podman start failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    fn inspect(&self, name: &str) -> Result<Option<ContainerStatus>> {
        let out = self.run(&["inspect", "--type", "container", name])?;
        if !out.status.success() {
            // Podman returns non-zero when the container does not exist.
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let parsed: serde_json::Value = serde_json::from_str(&text)
            .with_context(|| format!("parsing podman inspect output for {name}"))?;
        let entry = parsed.get(0).cloned().unwrap_or(serde_json::Value::Null);
        let running = entry
            .pointer("/State/Running")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let exit_code = entry
            .pointer("/State/ExitCode")
            .and_then(serde_json::Value::as_i64)
            .map(|c| c as i32);
        let gpu_devices = entry
            .pointer("/HostConfig/Devices")
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|d| {
                        let path = d.pointer("/PathOnHost").and_then(|v| v.as_str())?;
                        if path.contains("nvidia.com/gpu=") {
                            Some(path.to_string())
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Some(ContainerStatus {
            name: name.into(),
            running,
            exit_code,
            gpu_devices,
        }))
    }

    fn stop(&self, name: &str) -> Result<()> {
        // `kill` then `rm`; both may fail if the container is already gone.
        let _ = self.run(&["kill", name]);
        let _ = self.run(&["rm", "--force", name]);
        Ok(())
    }
}
