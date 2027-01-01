//! Node transport toward Ventero (mTLS with rustls).
//!
//! Presents the node certificate + key, trusts the internal CA, retries only
//! transient failures with exponential backoff + jitter honoring `Retry-After`,
//! and keeps idempotency keys tied to the operation in the local store.

use anyhow::{bail, Context, Result};
use base64::Engine;
use std::time::Duration;

use crate::identity::Identity;
use crate::state::Store;

#[derive(Debug, Clone)]
pub struct TransportConfig {
    pub base_url: String,
    pub max_retries: u32,
    pub base_backoff_ms: u64,
}

impl TransportConfig {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            max_retries: 4,
            base_backoff_ms: 500,
        }
    }
}

/// Transport error with enough structure to decide retries.
#[derive(Debug)]
pub enum TransportError {
    Retryable {
        status: Option<u16>,
        message: String,
        retry_after_ms: Option<u64>,
    },
    Fatal(String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::Retryable {
                status, message, ..
            } => {
                write!(f, "transient error ({status:?}): {message}")
            }
            TransportError::Fatal(m) => write!(f, "fatal error: {m}"),
        }
    }
}
impl std::error::Error for TransportError {}

pub struct Transport {
    cfg: TransportConfig,
    client: reqwest::blocking::Client,
}

impl Transport {
    /// Build a client armed with the node's mTLS identity.
    pub fn with_identity(cfg: TransportConfig, identity: &Identity) -> Result<Self> {
        let cert_pem = identity.cert_pem().ok();
        let key_pem = identity.key_pem().ok();
        let mut builder = reqwest::blocking::Client::builder().timeout(Duration::from_secs(30));
        if let (Some(cert), Some(key)) = (cert_pem, key_pem) {
            let combined = reqwest::Identity::from_pem(format!("{cert}\n{key}").as_bytes())
                .context("loading node client identity (cert+key PEM)")?;
            builder = builder.identity(combined);
        }
        let stored_ca = identity.ca_pem();
        if let Some(ca) = stored_ca.as_deref() {
            let cert = reqwest::Certificate::from_pem(ca.as_bytes())
                .context("loading internal CA certificate")?;
            builder = builder.add_root_certificate(cert);
        }
        builder = add_env_ca(builder, stored_ca.as_deref())?;
        let client = builder.build().context("building HTTP client")?;
        Ok(Self { cfg, client })
    }

    /// Client without identity (bootstrap enrollment: CSR is not yet signed).
    pub fn anonymous(cfg: TransportConfig) -> Result<Self> {
        let builder = reqwest::blocking::Client::builder().timeout(Duration::from_secs(30));
        let client = add_env_ca(builder, None)?
            .build()
            .context("building HTTP client")?;
        Ok(Self { cfg, client })
    }

    pub fn post_json(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> std::result::Result<serde_json::Value, TransportError> {
        self.request(reqwest::Method::POST, path, Some(body))
    }

    pub fn put_json(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> std::result::Result<serde_json::Value, TransportError> {
        self.request(reqwest::Method::PUT, path, Some(body))
    }

    pub fn get_json(&self, path: &str) -> std::result::Result<serde_json::Value, TransportError> {
        self.request(reqwest::Method::GET, path, None)
    }

    pub fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> std::result::Result<serde_json::Value, TransportError> {
        let url = format!("{}{}", self.cfg.base_url, path);
        let mut attempt = 0u32;
        loop {
            let mut req = self.client.request(method.clone(), &url);
            if let Some(b) = body {
                req = req.json(b);
            }
            let outcome = match req.send() {
                Ok(resp) => {
                    let status = resp.status();
                    let retry_after = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok())
                        .map(|s| s * 1000);
                    let text = resp.text().unwrap_or_default();
                    if status.is_success() {
                        return if text.is_empty() {
                            Ok(serde_json::Value::Null)
                        } else {
                            serde_json::from_str(&text).map_err(|e| {
                                TransportError::Fatal(format!("invalid JSON response: {e}"))
                            })
                        };
                    }
                    // Retry only 429 and 5xx (transient). 4xx (incl. 401/403/409) is fatal.
                    if status.as_u16() == 429 || status.is_server_error() {
                        Err(TransportError::Retryable {
                            status: Some(status.as_u16()),
                            message: text,
                            retry_after_ms: retry_after,
                        })
                    } else {
                        Err(TransportError::Fatal(format!(
                            "HTTP {}: {}",
                            status.as_u16(),
                            text
                        )))
                    }
                }
                Err(e) if e.is_timeout() || e.is_connect() || e.is_request() => {
                    Err(TransportError::Retryable {
                        status: None,
                        message: e.to_string(),
                        retry_after_ms: None,
                    })
                }
                Err(e) => Err(TransportError::Fatal(e.to_string())),
            };
            match outcome {
                Err(TransportError::Retryable {
                    status,
                    message,
                    retry_after_ms,
                }) if attempt < self.cfg.max_retries => {
                    let base = self
                        .cfg
                        .base_backoff_ms
                        .saturating_mul(1u64 << attempt.min(10));
                    let jitter = rand_jitter_ms(base / 2);
                    let wait = retry_after_ms.unwrap_or(base + jitter).max(1);
                    tracing::warn!(attempt, status = ?status, wait_ms = wait, "retrying transient node transport error: {message}");
                    std::thread::sleep(Duration::from_millis(wait));
                    attempt += 1;
                }
                other => return other,
            }
        }
    }
}

fn add_env_ca(
    builder: reqwest::blocking::ClientBuilder,
    stored_ca: Option<&str>,
) -> Result<reqwest::blocking::ClientBuilder> {
    let Ok(ca) = std::env::var("MARITORNES_CA_CERT") else {
        return Ok(builder);
    };
    if ca.trim().is_empty() || stored_ca.is_some_and(|stored| stored.trim() == ca.trim()) {
        return Ok(builder);
    }
    let cert = reqwest::Certificate::from_pem(ca.as_bytes())
        .context("loading MARITORNES_CA_CERT certificate")?;
    Ok(builder.add_root_certificate(cert))
}

fn rand_jitter_ms(max: u64) -> u64 {
    if max == 0 {
        return 0;
    }
    use rand::Rng;
    rand::thread_rng().gen_range(0..=max)
}

/// Idempotency key for an operation, persisted in the local store so a retry
/// after a crash reuses the same key. `op` names the operation family.
pub fn persisted_idempotency_key(store: &Store, op: &str, target: &str) -> Result<String> {
    let meta_key = format!("idem:{op}:{target}");
    if let Some(existing) = store.get_meta(&meta_key)? {
        return Ok(existing);
    }
    let raw: [u8; 16] = rand::random();
    let key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    store.set_meta(&meta_key, &key)?;
    Ok(key)
}

/// Forget a persisted idempotency key once the operation reached a terminal state.
pub fn clear_idempotency_key(store: &Store, op: &str, target: &str) -> Result<()> {
    let meta_key = format!("idem:{op}:{target}");
    if store.get_meta(&meta_key)?.is_some() {
        store.set_meta(&meta_key, "")?;
    }
    Ok(())
}

/// Validate a server-supplied URL for enrollment verification (`verify_url`).
pub fn is_safe_verify_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://localhost")
}

/// Parse a hex / base64 sha256 fingerprint given by the server into a normalized lowercase hex.
pub fn normalize_fingerprint(value: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.len() == 64 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Ok(trimmed.to_ascii_lowercase());
    }
    // base64(sha256) => 44 chars with '='
    if trimmed.len() == 44 {
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(trimmed) {
            if bytes.len() == 32 {
                return Ok(hex::encode(bytes));
            }
        }
    }
    bail!("invalid certificate fingerprint format")
}
