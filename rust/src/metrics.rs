//! Metrics capture: parse training stdout into v1 spool events.
//!
//! Two accepted encodings: explicit JSONL lines (what our runner emits) and
//! ClearML's `#METRIC#` marker lines. Everything else is log text.

use serde_json::{json, Value};

use crate::spool::validate_v1;

/// A parsed event ready to be spooled.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedEvent {
    pub seq: i64,
    pub body: Value,
}

/// Extract metric events from one stdout line. Returns None for plain log text.
pub fn parse_line(line: &str, next_seq: i64) -> Option<ParsedEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        let value: Value = serde_json::from_str(trimmed).ok()?;
        if validate_v1(&value).is_ok() {
            let seq = value.get("seq").and_then(Value::as_i64).unwrap_or(next_seq);
            return Some(ParsedEvent { seq, body: value });
        }
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("#METRIC# ") {
        // Format: <stream> <metric> <step> <value>
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() < 4 {
            return None;
        }
        let metric = parts[1];
        let step: i64 = parts[2].parse().ok()?;
        let value: f64 = parts[3].parse().ok()?;
        if !value.is_finite() {
            return None;
        }
        let body = json!({
            "v": 1,
            "seq": next_seq,
            "kind": "metric",
            "metric": metric,
            "step": step,
            "value": value,
        });
        if validate_v1(&body).is_err() {
            return None;
        }
        return Some(ParsedEvent {
            seq: next_seq,
            body,
        });
    }
    None
}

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
