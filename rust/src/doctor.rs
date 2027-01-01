//! Doctor: explains whether this node can run work and how to fix blockers.
//!
//! Degraded state is informational only. It never flips the runtime to
//! privileged Docker; it reports what to fix.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::inventory::nvidia::Accelerator;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub fix: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DoctorReport {
    pub healthy: bool,
    pub checks: Vec<Check>,
}

/// Run all local checks. `granted_uuids` are the GPUs the policy grants.
pub fn run(granted_uuids: &[String], accelerators: &[Accelerator]) -> DoctorReport {
    let mut checks = Vec::new();

    // podman present and rootless.
    let podman = Command::new("podman").arg("--version").output();
    match podman {
        Ok(out) if out.status.success() => {
            checks.push(ok(
                "podman",
                String::from_utf8_lossy(&out.stdout).trim().to_string(),
            ));
        }
        _ => checks.push(fail(
            "podman",
            "podman not found",
            "install rootless podman (dnf install podman) and re-run doctor",
        )),
    }
    let rootless = Command::new("podman")
        .args(["info", "--format", "{{.Host.Security.Rootless}}"])
        .output();
    match rootless {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if text == "true" {
                checks.push(ok("podman-rootless", "rootless mode enabled".into()));
            } else {
                checks.push(fail(
                    "podman-rootless",
                    "podman is running as root",
                    "run maritornes as the unprivileged user; never as root",
                ));
            }
        }
        _ => checks.push(fail(
            "podman-rootless",
            "cannot query podman info",
            "verify the podman socket/permissions for this user",
        )),
    }

    // CDI: device list includes each granted uuid.
    let cdi = Command::new("nvidia-ctk").args(["cdi", "list"]).output();
    match cdi {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            let missing: Vec<&String> = granted_uuids
                .iter()
                .filter(|u| !text.contains(u.as_str()))
                .collect();
            if missing.is_empty() {
                checks.push(ok(
                    "cdi",
                    format!("{} granted GPU(s) present in CDI", granted_uuids.len()),
                ));
            } else {
                checks.push(fail(
                    "cdi",
                    format!("CDI missing uuid(s): {:?}", missing),
                    "run nvidia-ctk cdi generate --output=/etc/cdi/nvidia.yaml",
                ));
            }
        }
        _ => checks.push(fail(
            "cdi",
            "nvidia-ctk cdi list failed",
            "install nvidia-container-toolkit-base and generate the CDI spec",
        )),
    }

    // Driver / GPUs.
    if accelerators.is_empty() {
        checks.push(fail(
            "driver",
            "no NVIDIA GPU reported by NVML/nvidia-smi",
            "install the NVIDIA driver and verify `nvidia-smi -L`",
        ));
    } else {
        let missing: Vec<&String> = granted_uuids
            .iter()
            .filter(|u| !accelerators.iter().any(|a| &a.uuid == *u))
            .collect();
        if missing.is_empty() {
            checks.push(ok(
                "driver",
                format!(
                    "{} GPU(s), driver {}",
                    accelerators.len(),
                    accelerators[0].driver_version
                ),
            ));
        } else {
            checks.push(fail(
                "driver",
                format!("granted GPUs not present: {:?}", missing),
                "fix GPU_IDS/CDI selection in the node policy",
            ));
        }
    }

    // SELinux.
    let selinux = std::fs::read_to_string("/sys/fs/selinux/enforce").unwrap_or_default();
    if selinux.trim() == "1" {
        let bools = Command::new("getsebool")
            .arg("container_use_devices")
            .output();
        let enabled = bools
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("--> on"))
            .unwrap_or(false);
        if enabled {
            checks.push(ok("selinux", "Enforcing, container_use_devices=on".into()));
        } else {
            checks.push(fail(
                "selinux",
                "Enforcing but container_use_devices is off",
                "sudo setsebool -P container_use_devices on",
            ));
        }
    } else {
        checks.push(ok("selinux", "not enforcing (informational)".into()));
    }

    // Disk space on the state dir (needs >= 1 GiB free).
    let dir = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    checks.push(disk_check(Path::new(&dir)));

    // Socket permissions in /run/user/<uid>/podman.
    let uid = unsafe { libc_getuid() };
    let sock = format!("/run/user/{uid}/podman/podman.sock");
    if Path::new(&sock).exists() {
        checks.push(ok("podman-socket", format!("{sock} present")));
    } else {
        checks.push(ok(
            "podman-socket",
            "no persistent podman socket (not required for CLI invocations)".into(),
        ));
    }

    let healthy = checks.iter().all(|c| c.ok);
    DoctorReport { healthy, checks }
}

extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

fn ok(name: &str, detail: String) -> Check {
    Check {
        name: name.into(),
        ok: true,
        detail,
        fix: String::new(),
    }
}

fn fail(name: &str, detail: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        ok: false,
        detail: detail.into(),
        fix: fix.into(),
    }
}

fn disk_check(dir: &Path) -> Check {
    let out = Command::new("df")
        .args(["-Pk", dir.to_string_lossy().as_ref()])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            let line = text.lines().nth(1).unwrap_or("");
            let avail_kb: u64 = line
                .split_whitespace()
                .nth(3)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            if avail_kb >= 1024 * 1024 {
                ok("disk", format!("{} MiB free", avail_kb / 1024))
            } else {
                fail(
                    "disk",
                    format!("only {} MiB free", avail_kb / 1024),
                    "free at least 1 GiB in the state directory",
                )
            }
        }
        _ => fail(
            "disk",
            "cannot stat state directory",
            "verify the state directory exists",
        ),
    }
}

/// Convenience wrapper with the nvidia-smi timeout.
pub fn inventory(timeout_secs: u64) -> Vec<Accelerator> {
    crate::inventory::nvidia::list(Duration::from_secs(timeout_secs))
}
