//! Local resource metrics used by availability policy.
//!
//! ClearML Agent tracks and reports training metrics; Maritornes only reads
//! local battery state to decide whether the node may accept work.

/// Current resource sample (battery) for the policy observation.
pub fn battery_percent() -> Option<u8> {
    let root = "/sys/class/power_supply";
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("BAT") {
            continue;
        }
        let base = entry.path();
        let capacity = std::fs::read_to_string(base.join("capacity")).ok()?;
        if let Ok(p) = capacity.trim().parse::<u8>() {
            return Some(p.min(100));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_percent_does_not_panic_without_battery() {
        // Test host may or may not have a battery; value is either None or 0..=100.
        if let Some(p) = battery_percent() {
            assert!(p <= 100);
        }
    }
}
