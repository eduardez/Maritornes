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
    let args = [
        "--query-gpu=index,uuid,name,memory.total,driver_version",
        "--format=csv,noheader,nounits",
    ];
    let mut child = match std::process::Command::new("nvidia-smi")
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Vec::new();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return Vec::new(),
        }
    }
    let output = match child.wait_with_output() {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_csv(&String::from_utf8_lossy(&output.stdout))
}

fn parse_csv(text: &str) -> Vec<Accelerator> {
    let mut list = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 5 {
            continue;
        }
        let index = match cols[0].parse() {
            Ok(i) => i,
            Err(_) => continue,
        };
        let vram_mb = cols[3].parse().unwrap_or(0);
        list.push(Accelerator {
            uuid: cols[1].to_string(),
            index,
            model: cols[2].to_string(),
            vram_mb,
            driver_version: cols[4].to_string(),
        });
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nvidia_smi_csv() {
        let text = "0, GPU-1111, NVIDIA GeForce GTX 1050, 4096, 570.10\n1, GPU-2222, RTX 4090, 24564, 570.10\n";
        let list = parse_csv(text);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].uuid, "GPU-1111");
        assert_eq!(list[0].vram_mb, 4096);
        assert_eq!(list[1].index, 1);
    }

    #[test]
    fn ignores_malformed_lines() {
        assert!(parse_csv("garbage\n").is_empty());
    }
}
