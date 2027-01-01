//! NVIDIA accelerator inventory.
//!
//! NVML is tried first; if it is unavailable, `nvidia-smi` is invoked with
//! separate arguments and a hard timeout. A missing tool returns an empty list
//! (the doctor explains why), never a fabricated GPU.

use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Accelerator {
    pub uuid: String,
    pub index: u32,
    pub model: String,
    pub vram_mb: u64,
    pub driver_version: String,
}

/// Query the visible accelerators. `timeout` bounds the nvidia-smi fallback.
pub fn list(timeout: Duration) -> Vec<Accelerator> {
    if let Some(list) = via_nvml() {
        if !list.is_empty() {
            return list;
        }
    }
    via_nvidia_smi(timeout)
}

fn via_nvml() -> Option<Vec<Accelerator>> {
    let nvml = nvml_wrapper::Nvml::init().ok()?;
    let count = nvml.device_count().ok()?;
    let driver = nvml.sys_driver_version().unwrap_or_default();
    let mut list = Vec::new();
    for index in 0..count {
        let device = nvml.device_by_index(index).ok()?;
        let uuid = device.uuid().ok()?;
        let model = device.name().unwrap_or_else(|_| "nvidia".into());
        let vram_mb = device
            .memory_info()
            .map(|m| m.total / (1024 * 1024))
            .unwrap_or(0);
        list.push(Accelerator {
            uuid,
            index,
            model,
            vram_mb,
            driver_version: driver.clone(),
        });
    }
    Some(list)
}

fn via_nvidia_smi(timeout: Duration) -> Vec<Accelerator> {
    let out = match std::process::Command::new("timeout")
        .arg(format!("{}s", timeout.as_secs().max(1)))
        .args([
            "nvidia-smi",
            "--query-gpu=index,uuid,name,memory.total,driver_version",
            "--format=csv,noheader,nounits",
        ])
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };
    parse_csv(&String::from_utf8_lossy(&out.stdout))
}

fn parse_csv(text: &str) -> Vec<Accelerator> {
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split(',').map(str::trim).collect();
        if parts.len() < 5 {
            continue;
        }
        let (Ok(index), Ok(vram_mb)) = (parts[0].parse::<u32>(), parts[3].parse::<u64>()) else {
            continue;
        };
        out.push(Accelerator {
            index,
            uuid: parts[1].to_string(),
            model: parts[2].to_string(),
            vram_mb,
            driver_version: parts[4].to_string(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str =
        "0, GPU-abc, Quadro RTX 4000, 8192, 550.54\n1, GPU-def, RTX 4090, 24564, 550.54\n";

    #[test]
    fn parses_nvidia_smi_csv() {
        let gpus = parse_csv(SAMPLE);
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].uuid, "GPU-abc");
        assert_eq!(gpus[0].index, 0);
        assert_eq!(gpus[0].model, "Quadro RTX 4000");
        assert_eq!(gpus[0].vram_mb, 8192);
        assert_eq!(gpus[0].driver_version, "550.54");
    }

    #[test]
    fn ignores_malformed_lines() {
        let gpus = parse_csv("garbage\n0, GPU-a, Name, 100\n");
        assert!(gpus.is_empty());
    }
}
