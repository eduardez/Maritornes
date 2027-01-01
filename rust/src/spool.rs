//! Local bounded telemetry spool (v1 JSONL validation + dedup).
//!
//! Events are validated before being stored: strict v1 schema, applied size
//! limits (64 KiB batch, 100 samples, 1 KiB per event body), dedup by
//! `(stream, seq)` and priority eviction of operational samples. Terminal states
//! are reserved (`state`-kind samples cannot be replaced by `metric`).

use anyhow::{bail, Result};
use serde_json::Value;

use crate::state::Store;

pub const MAX_BATCH_BYTES: usize = 64 * 1024;
pub const MAX_BATCH_SAMPLES: usize = 100;
/// Size of one spooled event body.
pub const MAX_EVENT_BYTES: usize = 1024;

/// Result of ingesting a JSONL buffer.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct IngestReport {
    pub accepted: usize,
    pub duplicates: usize,
    pub rejected: usize,
}

fn is_finite_number(v: &Value) -> bool {
    v.as_f64().map(f64::is_finite).unwrap_or(false)
}

/// Validate one event object. Returns `Ok(())` when valid v1.
pub fn validate_v1(event: &Value) -> std::result::Result<(), String> {
    let Some(obj) = event.as_object() else {
        return Err("event must be an object".into());
    };
    let allowed = [
        "v", "seq", "kind", "step", "metric", "split", "value", "state",
    ];
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unexpected field: {key}"));
        }
    }
    if obj.get("v").and_then(Value::as_i64) != Some(1) {
        return Err("v must be 1".into());
    }
    if obj.get("seq").and_then(Value::as_i64).is_none() {
        return Err("seq must be an integer".into());
    }
    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("");
    if !["metric", "event", "state", "artifact", "checkpoint"].contains(&kind) {
        return Err(format!("unknown kind: {kind}"));
    }
    if let Some(value) = obj.get("value") {
        if !is_finite_number(value) {
            return Err("value must be a finite number".into());
        }
    }
    if let Some(step) = obj.get("step") {
        if step.as_i64().is_none() {
            return Err("step must be an integer".into());
        }
    }
    if kind == "metric"
        && (obj.get("metric").and_then(Value::as_str).is_none() || obj.get("value").is_none())
    {
        return Err("metric samples require metric and value".into());
    }
    Ok(())
}

/// Validate a whole JSONL buffer against the batch limits and push each line
/// into the spool. Returns counts; the first fatal error (limit exceeded)
/// rejects the entire buffer without storing anything.
pub fn ingest_jsonl(
    store: &Store,
    attempt_id: &str,
    stream: &str,
    body: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<IngestReport> {
    if body.len() > MAX_BATCH_BYTES {
        bail!("batch too large: {} > {}", body.len(), MAX_BATCH_BYTES);
    }
    let mut lines = Vec::new();
    for (idx, raw) in body.lines().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        if raw.len() > MAX_EVENT_BYTES {
            bail!(
                "event {} too large: {} > {}",
                idx + 1,
                raw.len(),
                MAX_EVENT_BYTES
            );
        }
        lines.push(raw);
    }
    if lines.len() > MAX_BATCH_SAMPLES {
        bail!("batch has {} samples > {}", lines.len(), MAX_BATCH_SAMPLES);
    }
    let mut report = IngestReport::default();
    for raw in lines {
        let parsed: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(_) => {
                report.rejected += 1;
                continue;
            }
        };
        if validate_v1(&parsed).is_err() {
            report.rejected += 1;
            continue;
        }
        let seq = parsed.get("seq").and_then(Value::as_i64).unwrap_or(0);
        let inserted = store.spool_push(attempt_id, stream, seq, raw, now)?;
        if inserted {
            report.accepted += 1;
        } else {
            report.duplicates += 1;
        }
    }
    store.spool_evict_oldest()?;
    Ok(report)
}
