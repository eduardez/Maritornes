//! Agent service orchestration: status, enroll, heartbeat, inventory.
//!
//! All network calls go through [`crate::transport::Transport`] against Ventero;
//! authenticated calls are RFC 9421 HTTP Message Signatures (`crate::signing`)
//! over the node's static ECDSA P-256 key. Enrollment bootstrap (`start`,
//! `poll`) is unauthenticated; `activate` is signed with the same key and
//! proves possession. Durable node flags go through [`crate::state::Store`]. Maritornes never
//! accepts offers, claims jobs or runs containers: ClearML owns scheduling and
//! ClearML Agent does the work under supervision. Local pause always prevails.

use anyhow::Result;
use chrono::Utc;
use serde_json::json;
use std::time::{Duration, Instant};

use crate::clearml_agent::{self, SupervisorStatus};
use crate::config::Config;
use crate::identity::Identity;
use crate::inventory::nvidia;
use crate::local;
use crate::policy::{LocalPolicy, Observation};
use crate::state::Store;
use crate::transport::{Transport, TransportConfig};

/// Extract a `LocalPolicy` from config json (missing fields use defaults).
pub fn local_policy(cfg: &Config) -> LocalPolicy {
    let mut policy = match serde_json::from_value::<LocalPolicy>(cfg.policy.clone()) {
        Ok(p) => p,
        Err(_) => LocalPolicy::invalid(),
    };
    if policy.gpu_uuid.is_empty() {
        policy.gpu_uuid = cfg.clearml.gpu_uuid.clone();
    }
    policy
}

/// Current GPU observation for policy evaluation.
pub fn observe(policy: &LocalPolicy, timeout_secs: u64) -> Observation {
    let list = nvidia::list(Duration::from_secs(timeout_secs));
    // Select the observed GPU strictly by the configured UUID, never by index.
    let selected = if policy.gpu_uuid.is_empty() {
        None
    } else {
        list.iter().find(|a| a.uuid == policy.gpu_uuid)
    };
    Observation {
        gpu_uuid: selected.map(|a| a.uuid.clone()),
        observed_at: selected.map(|_| Utc::now()),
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
    pub key_fingerprint: String,
    pub public_key_pem: String,
    pub supervisor: SupervisorStatus,
}

pub fn status(cfg: &Config, store: &Store, identity: &Identity) -> Result<Status> {
    let fp = identity
        .key_fingerprint()
        .unwrap_or_else(|_| "unknown".into());
    Ok(Status {
        node_name: cfg.node_name.clone(),
        version: crate::VERSION.into(),
        local_state: store.local_state()?,
        paused: store.paused()?,
        draining: store.draining()?,
        key_fingerprint: Identity::short_fp(&fp),
        public_key_pem: identity.public_key_pem()?,
        supervisor: clearml_agent::status(cfg)?,
    })
}

/// Enrollment step 1: register the node key fingerprint with Ventero and
/// print the verification URL + single-use code. Unauthenticated; the key
/// exists locally before this call.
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

/// Enrollment step 3: activate the approved code by signing an authenticated
/// `/enroll/activate` request with the node key and sending its SPKI PEM.
/// Proof of possession is the signature itself; no certificate is issued.
/// Returns the short key fingerprint.
pub fn enroll_activate(transport: &Transport, identity: &Identity, code: &str) -> Result<String> {
    let public_key_pem = identity.public_key_pem()?;
    transport
        .post_json(
            "/enroll/activate",
            &json!({ "enroll_code": code, "public_key_pem": public_key_pem }),
        )
        .map_err(|e| anyhow::anyhow!("enroll activate failed: {e}"))?;
    let fp = identity.key_fingerprint()?;
    Ok(Identity::short_fp(&fp))
}

/// Full enrollment with polling: waits until approved, then activates the key
/// with a signed request. The node stays locally paused until `resume` after
/// `doctor` (consent).
pub fn enroll_wait_and_activate(
    base_url: &str,
    identity: &Identity,
    code: &str,
    timeout_secs: u64,
) -> Result<String> {
    let bootstrap = Transport::anonymous(TransportConfig::new(base_url.to_string()))?;
    let signed = Transport::with_identity(TransportConfig::new(base_url.to_string()), identity)?;
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        match enroll_poll_status(&bootstrap, code) {
            Ok(resp) => {
                let status = resp
                    .get("status")
                    .and_then(|s| s.as_str())
                    .unwrap_or("pending");
                match status {
                    "approved" => return enroll_activate(&signed, identity, code),
                    "consumed" => anyhow::bail!("enrollment already consumed"),
                    "expired" => anyhow::bail!("enrollment expired"),
                    _ => {}
                }
            }
            Err(e) => return Err(e),
        }
        if Instant::now() >= deadline {
            anyhow::bail!("enrollment not approved before timeout ({timeout_secs}s)");
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Emit node heartbeat to Ventero (inventory + local state + policy + agent).
pub fn heartbeat(
    transport: &Transport,
    store: &Store,
    cfg: &Config,
    gpu_timeout_secs: u64,
) -> Result<()> {
    let accelerators = nvidia::list(Duration::from_secs(gpu_timeout_secs));
    let supervisor = clearml_agent::status(cfg).ok();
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
            "clearml_agent": supervisor.as_ref().map(|s| json!({
                "state": s.state, "pid": s.pid, "exit_code": s.exit_code,
                "queue": s.queue, "gpu_uuid": s.gpu_uuid,
            })),
        },
    });
    transport
        .post_json("/node/heartbeat", &body)
        .map_err(|e| anyhow::anyhow!("heartbeat failed: {e}"))?;
    Ok(())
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

/// Signed transport for authenticated node calls (RFC 9421 per request).
pub fn node_transport(cfg: &Config, identity: &Identity) -> Result<Transport> {
    Transport::with_identity(TransportConfig::new(cfg.server_url.clone()), identity)
}

/// Rotate the node key: generate a fresh P-256 key alongside the active one,
/// announce its SPKI PEM to Ventero signed with the **old** key, then promote
/// it locally. Old credential stays valid server-side for the 7-day overlap.
pub fn rotate_key(
    transport: &Transport,
    identity: &Identity,
) -> Result<crate::identity::RotatedKey> {
    let rotated = identity.rotate()?;
    transport
        .post_json(
            "/node/rotate-key",
            &json!({ "new_public_key_pem": rotated.new_public_key_pem }),
        )
        .map_err(|e| anyhow::anyhow!("rotate-key failed: {e}"))?;
    identity.promote_rotated()?;
    Ok(rotated)
}

/// CLI entry for `doctor` with the selected GPU UUID and live inventory.
pub fn doctor_with_inventory(
    selected_gpu_uuid: Option<&str>,
    gpu_timeout_secs: u64,
) -> crate::doctor::DoctorReport {
    let accelerators = nvidia::list(Duration::from_secs(gpu_timeout_secs));
    let mut report = match selected_gpu_uuid {
        Some(uuid) if !uuid.trim().is_empty() => {
            crate::doctor::run(&[uuid.to_string()], &accelerators)
        }
        _ => crate::doctor::run(&[], &accelerators),
    };
    let present = selected_gpu_uuid
        .filter(|u| !u.trim().is_empty())
        .map(|u| accelerators.iter().any(|a| a.uuid == u))
        .unwrap_or(false);
    let check = if present {
        crate::doctor::Check {
            name: "selected-gpu".into(),
            ok: true,
            detail: format!("selected GPU {} present", selected_gpu_uuid.unwrap_or("")),
            fix: String::new(),
        }
    } else {
        crate::doctor::Check {
            name: "selected-gpu".into(),
            ok: false,
            detail: match selected_gpu_uuid.filter(|u| !u.trim().is_empty()) {
                Some(u) => format!("selected GPU {u} not found in inventory"),
                None => "no clearml.gpu_uuid selected".into(),
            },
            fix: "set [clearml] gpu_uuid to the UUID of the granted GPU".into(),
        }
    };
    report.healthy = report.healthy && check.ok;
    report.checks.push(check);
    report
}

/// Whether a heartbeat failure means Ventero revoked node eligibility (HTTP 403).
pub fn is_revoked(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}");
    text.contains("HTTP 403") || text.contains("revoked") || text.contains("forbidden")
}

/// Convenience: local control result for CLI.
pub fn control_json(res: &local::ControlResult) -> serde_json::Value {
    json!({
        "state": res.state,
        "paused": res.paused,
        "draining": res.draining,
        "supervisor": res.supervisor,
    })
}
