//! Agent service orchestration: status, enroll, heartbeat, claim loop, spool flush.
//!
//! All network calls go through [`crate::transport::Transport`] against Ventero;
//! all durable decisions go through [`crate::state::Store`]. Local pause is
//! surfaced to the server but always prevails locally.

use anyhow::{Context, Result};
use chrono::Utc;
use serde_json::json;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::identity::Identity;
use crate::inventory::nvidia;
use crate::local;
use crate::policy::{LocalPolicy, Observation};
use crate::runtime::Runtime;
use crate::scheduler;
use crate::spool;
use crate::state::Store;
use crate::transport::{self, Transport, TransportConfig};

/// Extract a `LocalPolicy` from config json (missing fields use defaults).
pub fn local_policy(cfg: &Config) -> LocalPolicy {
    serde_json::from_value(cfg.policy.clone()).unwrap_or_default()
}

/// Current GPU observation for policy evaluation.
pub fn observe(policy: &LocalPolicy, timeout_secs: u64) -> Observation {
    let list = nvidia::list(Duration::from_secs(timeout_secs));
    let _ = policy;
    Observation {
        gpu_uuid: list.first().map(|a| a.uuid.clone()),
        observed_at: if list.is_empty() {
            None
        } else {
            Some(Utc::now())
        },
        battery_percent: crate::metrics::battery_percent(),
    }
}

/// Local status snapshot printed by `maritornes status`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Status {
    pub node_name: String,
    pub version: String,
    pub local_state: String,
    pub paused: bool,
    pub draining: bool,
    pub spool_bytes: i64,
    pub open_attempts: usize,
    pub key_fingerprint: String,
    pub certificate_fingerprint: Option<String>,
}

pub fn status(cfg: &Config, store: &Store, identity: &Identity) -> Result<Status> {
    let fp = identity
        .key_fingerprint()
        .unwrap_or_else(|_| "unknown".into());
    let cert_fp = std::fs::read_to_string(identity.cert_path())
        .ok()
        .and_then(|pem| Identity::cert_fingerprint(&pem).ok());
    Ok(Status {
        node_name: cfg.node_name.clone(),
        version: crate::VERSION.into(),
        local_state: store.local_state()?,
        paused: store.paused()?,
        draining: store.draining()?,
        spool_bytes: store.spool_used_bytes()?,
        open_attempts: store.open_attempts()?.len(),
        key_fingerprint: Identity::short_fp(&fp),
        certificate_fingerprint: cert_fp.map(|f| Identity::short_fp(&f)),
    })
}

/// Enrollment step 1: register the node key with Ventero and print the
/// verification URL + single-use code. No certificate exists yet.
pub fn enroll_start(
    transport: &Transport,
    cfg: &Config,
    identity: &Identity,
    hostname: &str,
    gpu_count: usize,
) -> Result<serde_json::Value> {
    let fp = identity.key_fingerprint()?;
    let body = json!({
        "key_fingerprint": fp,
        "hostname": hostname,
        "gpu_count": gpu_count,
        "node_name": cfg.node_name,
    });
    transport
        .post_json("/enroll/start", &body)
        .map_err(|e| anyhow::anyhow!("enroll start failed: {e}"))
}

/// Enrollment step 2: poll until an admin approves the code.
pub fn enroll_poll_status(transport: &Transport, code: &str) -> Result<serde_json::Value> {
    transport
        .post_json("/enroll/poll", &json!({ "enroll_code": code }))
        .map_err(|e| anyhow::anyhow!("enroll poll failed: {e}"))
}

/// Enrollment step 3: submit the CSR for an approved code, store the issued
/// certificate + CA chain. Returns the certificate fingerprint (short).
pub fn enroll_issue(
    transport: &Transport,
    identity: &Identity,
    code: &str,
    hostname: &str,
) -> Result<String> {
    let csr = identity.make_csr(hostname)?;
    let resp = transport
        .post_json(
            "/enroll/csr",
            &json!({ "enroll_code": code, "csr_pem": csr }),
        )
        .map_err(|e| anyhow::anyhow!("enroll csr failed: {e}"))?;
    let cert = resp
        .get("cert_pem")
        .and_then(|v| v.as_str())
        .context("approved enrollment without cert_pem")?;
    let ca = resp.get("ca_pem").and_then(|v| v.as_str());
    identity.store_cert(cert, ca)?;
    let fp = Identity::cert_fingerprint(cert)?;
    Ok(Identity::short_fp(&fp))
}

/// Full enrollment with polling: waits until approved, then submits the CSR.
/// The node stays locally paused until `resume` after `doctor` (consent).
pub fn enroll_wait_and_issue(
    base_url: &str,
    identity: &Identity,
    code: &str,
    hostname: &str,
    timeout_secs: u64,
) -> Result<String> {
    let transport = Transport::anonymous(TransportConfig::new(base_url.to_string()))?;
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        match enroll_poll_status(&transport, code) {
            Ok(resp) => {
                let status = resp
                    .get("status")
                    .and_then(|s| s.as_str())
                    .unwrap_or("pending");
                match status {
                    "approved" => return enroll_issue(&transport, identity, code, hostname),
                    "consumed" => anyhow::bail!("enrollment already consumed"),
                    "expired" => anyhow::bail!("enrollment expired"),
                    _ => {}
                }
            }
            // 202 is returned as a successful body by Transport; a 4xx surfaces as Fatal.
            Err(e) => return Err(e),
        }
        if Instant::now() >= deadline {
            anyhow::bail!("enrollment not approved before timeout ({timeout_secs}s)");
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Emit node heartbeat to Ventero (inventory + local state + policy).
pub fn heartbeat(
    transport: &Transport,
    store: &Store,
    cfg: &Config,
    gpu_timeout_secs: u64,
) -> Result<()> {
    let accelerators = nvidia::list(Duration::from_secs(gpu_timeout_secs));
    let body = json!({
        "node_name": cfg.node_name,
        "local_state": store.local_state()?,
        "capacity": {
            "paused": store.paused()?,
            "draining": store.draining()?,
            "accelerators": accelerators.iter().map(|a| json!({
                "uuid": a.uuid, "index": a.index, "model": a.model,
                "vram_mb": a.vram_mb, "driver_version": a.driver_version
            })).collect::<Vec<_>>(),
        },
    });
    transport
        .post_json("/node/heartbeat", &body)
        .map_err(|e| anyhow::anyhow!("heartbeat failed: {e}"))?;
    Ok(())
}

/// Flush pending spool events for one attempt. Two-phase: PULL-safe POST then
/// mark sent, so a crash before marking re-sends and a crash after marking
/// never drops. Returns (sent, remaining).
pub fn flush_events(
    transport: &Transport,
    store: &Store,
    attempt_id: &str,
    batch_limit: usize,
) -> Result<(usize, usize)> {
    let pending = store.spool_pending(batch_limit)?;
    if pending.is_empty() {
        return Ok((0, 0));
    }
    let batch: Vec<_> = pending
        .iter()
        .filter(|(_, a, _, _, _)| a == attempt_id)
        .collect();
    if batch.is_empty() {
        return Ok((0, pending.len()));
    }
    let events: Vec<serde_json::Value> = batch
        .iter()
        .map(|(_, _, stream, seq, body)| {
            let sample: serde_json::Value = serde_json::from_str(body).unwrap_or(json!({}));
            let metric = sample
                .get("metric")
                .and_then(|v| v.as_str())
                .unwrap_or("event")
                .to_string();
            let value = sample.get("value").and_then(|v| v.as_f64()).unwrap_or(0.0);
            json!({
                "stream": stream,
                "seq": seq,
                "step": sample.get("step").and_then(|v| v.as_i64()),
                "metric": metric,
                "split": sample.get("split").and_then(|v| v.as_str()),
                "value": value,
            })
        })
        .collect();
    let payload = json!({ "events": events });
    transport
        .put_json(&format!("/attempts/{attempt_id}/events"), &payload)
        .map_err(|e| anyhow::anyhow!("event upload failed: {e}"))?;
    let ids: Vec<i64> = batch.iter().map(|(id, _, _, _, _)| *id).collect();
    store.spool_mark_sent(&ids, Utc::now())?;
    let remaining = store.spool_pending(batch_limit)?.len();
    Ok((ids.len(), remaining))
}

/// One cycle of the claim loop: heartbeat, claim next offer, evaluate, start.
pub fn claim_once(
    transport: &Transport,
    store: &Store,
    runtime: &dyn Runtime,
    cfg: &Config,
    offer_from_server: Option<serde_json::Value>,
) -> Result<String> {
    if store.paused()? {
        return Ok("local_pause".into());
    }
    let offer_json = match offer_from_server {
        Some(v) => v,
        None => {
            let key = transport::persisted_idempotency_key(store, "claim", &cfg.node_name)?;
            transport
                .post_json(
                    "/node/claim",
                    &json!({
                        "node_name": cfg.node_name,
                        "local_state": store.local_state()?,
                        "request_key": key,
                    }),
                )
                .map_err(|e| anyhow::anyhow!("claim failed: {e}"))?
        }
    };
    if offer_json.is_null() || offer_json.get("attempt_id").is_none() {
        return Ok("no_offer".into());
    }
    let offer: crate::policy::Offer = serde_json::from_value(offer_json)
        .context("server offer did not match the expected schema")?;
    let policy = local_policy(cfg);
    let obs = observe(&policy, 5);
    let decision = scheduler::accept_offer(store, &policy, &offer, &obs, Utc::now())?;
    if !decision.allowed {
        return Ok(format!("denied:{:?}", decision.reason));
    }
    // Re-verify the server obligation before touching the runtime.
    if let Some(accel) = &offer.accelerator {
        let obligation = crate::policy::Obligation {
            attempt_id: offer.attempt_id.clone(),
            generation: offer.generation,
            image_digest: offer.image_digest.clone(),
            digest_ref: offer.image_ref.clone(),
            trust_profile: offer.trust_profile.clone(),
            gpu_uuid: offer.gpu_uuid.clone(),
            accelerator: accel.clone(),
            vram_gb_required: offer.vram_gb_required,
            expires_at: offer.expires_at,
        };
        let node_profile = cfg
            .policy
            .get("trust_profile")
            .and_then(|v| v.as_str())
            .unwrap_or("TRUSTED_SMOKE");
        let check = crate::policy::validate_obligation(&policy, &obligation, node_profile);
        if !check.allowed {
            return Ok(format!("obligation_denied:{:?}", check.reason));
        }
    }
    let image_ref = if offer.image_ref.is_empty() {
        format!(
            "{}@{}",
            offer_image_repository(&offer.image_digest),
            offer.image_digest
        )
    } else {
        offer.image_ref.clone()
    };
    let spec = crate::runtime::RunSpec {
        attempt_id: offer.attempt_id.clone(),
        generation: offer.generation,
        image_ref,
        gpu_uuid: offer.gpu_uuid.clone(),
        command: offer.command.clone(),
        workdir: cfg
            .state_dir
            .join("work")
            .join(&offer.attempt_id)
            .display()
            .to_string(),
        tmpfs_mb: 512,
        cpus: 2,
        memory_mb: 4096,
        pids_limit: 256,
    };
    // Confirm the offer (generation-fenced) before creating the container.
    transport
        .post_json(
            &format!("/attempts/{}/start", offer.attempt_id),
            &json!({ "generation": offer.generation }),
        )
        .map_err(|e| anyhow::anyhow!("attempt start failed: {e}"))?;
    let name = scheduler::start_attempt(store, runtime, &offer, &spec, Utc::now())?;
    transport::clear_idempotency_key(store, "claim", &cfg.node_name).ok();
    tracing::info!(attempt = %offer.attempt_id, generation = offer.generation, %name, "started attempt");
    Ok(format!("started:{name}"))
}

/// Renew the lease for a running attempt (fenced by generation). Returns the
/// server lease expiry on success, or a descriptive error on 409/404.
pub fn renew_lease(
    transport: &Transport,
    attempt_id: &str,
    generation: i64,
) -> Result<serde_json::Value> {
    transport
        .post_json(
            &format!("/attempts/{attempt_id}/lease"),
            &json!({ "generation": generation }),
        )
        .map_err(|e| anyhow::anyhow!("lease renew failed: {e}"))
}

/// Startup reconciliation: ask Ventero what this node still owes, then recover
/// local containers before accepting new work.
pub fn reconcile(
    transport: &Transport,
    store: &Store,
    runtime: &dyn Runtime,
) -> Result<serde_json::Value> {
    let server = transport
        .get_json("/node/reconcile")
        .map_err(|e| anyhow::anyhow!("reconcile failed: {e}"))?;
    let local = scheduler::recover(store, runtime, Utc::now())?;
    Ok(json!({
        "server": server,
        "local_containers": local.iter().map(|(a, n, running)| json!({
            "attempt_id": a, "container": n, "running": running
        })).collect::<Vec<_>>(),
    }))
}

/// Push the node's poka-yoke inventory with a strictly increasing revision.
pub fn push_inventory(
    transport: &Transport,
    store: &Store,
    gpu_timeout_secs: u64,
) -> Result<serde_json::Value> {
    let accelerators = nvidia::list(Duration::from_secs(gpu_timeout_secs));
    let prev: u64 = store
        .get_meta("inventory_revision")?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let revision = prev + 1;
    let body = json!({
        "revision": revision,
        "accelerators": accelerators.iter().map(|a| json!({
            "uuid": a.uuid, "model": a.model, "vram_mb": a.vram_mb,
            "driver_version": a.driver_version
        })).collect::<Vec<_>>(),
    });
    let resp = transport
        .put_json("/node/inventory", &body)
        .map_err(|e| anyhow::anyhow!("inventory push failed: {e}"))?;
    store.set_meta("inventory_revision", &revision.to_string())?;
    Ok(resp)
}

/// Report a terminal attempt state to Ventero. Local state is finalized first
/// when the server rejects (404/409): a dead attempt must not be reported as
/// running forever. Returns the server response or the local finish note.
pub fn report_finish(
    transport: &Transport,
    store: &Store,
    attempt_id: &str,
    generation: i64,
    outcome: &str,
    exit_code: Option<i32>,
    workdir: &std::path::Path,
) -> Result<serde_json::Value> {
    let checkpoint = load_checkpoint(store, attempt_id).ok().flatten();
    let hashes = if outcome == "FINISHED" {
        collect_hashes(workdir)?
    } else {
        serde_json::json!({})
    };
    let body = json!({
        "generation": generation,
        "outcome": outcome,
        "exit_code": exit_code,
        "summary": checkpoint,
        "hashes": hashes,
    });
    match transport.post_json(&format!("/attempts/{attempt_id}/finish"), &body) {
        Ok(v) => {
            store.finish_attempt(attempt_id, generation, exit_code.unwrap_or(0), Utc::now())?;
            Ok(v)
        }
        Err(transport::TransportError::Fatal(msg)) => {
            tracing::warn!(attempt = %attempt_id, "server rejected finish ({msg}); finalizing locally");
            store.finish_attempt(attempt_id, generation, exit_code.unwrap_or(1), Utc::now())?;
            Ok(json!({ "local_only": true, "reason": msg }))
        }
        Err(e) => Err(anyhow::anyhow!("finish failed: {e}")),
    }
}

/// SHA-256 of every regular file in the attempt results dir, keyed by name.
/// Symlinks and special files are rejected (spec §5 isolation).
pub fn collect_hashes(dir: &std::path::Path) -> Result<serde_json::Value> {
    use sha2::{Digest, Sha256};
    let mut out = serde_json::Map::new();
    if !dir.exists() {
        return Ok(serde_json::Value::Object(out));
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current)? {
            let entry = entry?;
            let meta = std::fs::symlink_metadata(entry.path())?;
            if meta.file_type().is_symlink() {
                anyhow::bail!("refusing symlink in results: {}", entry.path().display());
            }
            if meta.is_dir() {
                stack.push(entry.path());
                continue;
            }
            if !meta.is_file() {
                anyhow::bail!(
                    "refusing special file in results: {}",
                    entry.path().display()
                );
            }
            let rel = entry
                .path()
                .strip_prefix(dir)
                .unwrap_or(&entry.path())
                .to_string_lossy()
                .to_string();
            let bytes = std::fs::read(entry.path())?;
            let digest = hex::encode(Sha256::digest(&bytes));
            out.insert(rel, serde_json::Value::String(digest));
        }
    }
    Ok(serde_json::Value::Object(out))
}

/// Flush every spooled event for an attempt to Ventero. A transport failure is
/// non-fatal for the caller: events stay in the local spool until next flush.
pub fn flush_attempt_events(
    transport: &Transport,
    store: &Store,
    attempt_id: &str,
) -> Result<(usize, usize)> {
    match flush_events(transport, store, attempt_id, 200) {
        Ok(n) => Ok(n),
        Err(e) => {
            tracing::warn!(attempt = %attempt_id, "event flush deferred (offline): {e}");
            Ok((0, store.spool_pending(200)?.len()))
        }
    }
}

/// Save/read a small JSON checkpoint locally (used after successful flush).
pub fn save_checkpoint(
    store: &Store,
    attempt_id: &str,
    checkpoint: &serde_json::Value,
) -> Result<()> {
    store.set_meta(&format!("checkpoint:{attempt_id}"), &checkpoint.to_string())
}

pub fn load_checkpoint(store: &Store, attempt_id: &str) -> Result<Option<serde_json::Value>> {
    Ok(store
        .get_meta(&format!("checkpoint:{attempt_id}"))?
        .and_then(|s| serde_json::from_str(&s).ok()))
}

/// The offer's `image_digest` has the form `registry/repo@sha256:...` already
/// or just `sha256:...`; the server sends the full digest reference.
fn offer_image_repository(image_digest: &str) -> String {
    if image_digest.contains('@') {
        image_digest
            .split('@')
            .next()
            .unwrap_or(image_digest)
            .to_string()
    } else {
        image_digest.to_string()
    }
}

/// Ensure a transport exists; errors are explicit when not enrolled.
pub fn node_transport(cfg: &Config, identity: &Identity) -> Result<Transport> {
    Transport::with_identity(TransportConfig::new(cfg.server_url.clone()), identity)
}

/// CLI entry for `doctor` with the run inventory.
pub fn doctor_with_inventory(
    granted_uuids: &[String],
    gpu_timeout_secs: u64,
) -> crate::doctor::DoctorReport {
    let accelerators = nvidia::list(Duration::from_secs(gpu_timeout_secs));
    crate::doctor::run(granted_uuids, &accelerators)
}

/// Convenience: local control result for CLI.
pub fn control_json(res: &local::ControlResult) -> serde_json::Value {
    json!({
        "state": res.state,
        "paused": res.paused,
        "draining": res.draining,
        "stopped_containers": res.stopped_containers,
    })
}

/// Validate a spool payload batch through the bounded spool (used by CLI/tests).
pub fn ingest_events(
    store: &Store,
    attempt_id: &str,
    stream: &str,
    body: &str,
) -> Result<spool::IngestReport> {
    spool::ingest_jsonl(store, attempt_id, stream, body, Utc::now())
}
