//! Node transport toward Ventero (HTTPS, RFC 9421 signed requests).
//!
//! Every authenticated request carries fresh `Signing-Input`/`Signature`
//! headers (`crate::signing`) over the node's static P-256 key. Because each
//! signature binds a single-use nonce, signing happens **per attempt** inside
//! the retry loop: a retry after 429/5xx/timeout gets a fresh nonce (the
//! previous nonce may already be consumed server-side). Business idempotency
//! keys stay separate, persisted in the local store per operation so a retry
//! replays the same logical request.
//!
//! TLS server certificate validation stays on (rustls webpki roots). The
//! unauthenticated client is used only for enrollment bootstrap
//! (`enroll/start`, `enroll/poll`).

use anyhow::{bail, Context, Result};
use base64::Engine;
use std::time::Duration;

use crate::identity::Identity;
use crate::signing;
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
    identity: Option<Identity>,
}

impl Transport {
    /// Build a client armed with the node signing identity (no mTLS; the
    /// static P-256 key signs each request via RFC 9421).
    pub fn with_identity(cfg: TransportConfig, identity: &Identity) -> Result<Self> {
        Self::build(cfg, Some(identity.clone()))
    }

    /// Client without identity, only for enrollment bootstrap (`enroll/start`,
    /// `enroll/poll`). Authenticated endpoints require [`Self::with_identity`].
    pub fn anonymous(cfg: TransportConfig) -> Result<Self> {
        Self::build(cfg, None)
    }

    fn build(cfg: TransportConfig, identity: Option<Identity>) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .context("building HTTP client")?;
        Ok(Self {
            cfg,
            client,
            identity,
        })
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
        let host = host_from_url(&url)
            .map_err(|e| TransportError::Fatal(format!("invalid server_url: {e}")))?;
        let body_bytes: Option<Vec<u8>> = match body {
            Some(b) => Some(
                serde_json::to_vec(b)
                    .map_err(|e| TransportError::Fatal(format!("encoding request body: {e}")))?,
            ),
            None => None,
        };
        let mut attempt = 0u32;
        loop {
            let mut req = self.client.request(method.clone(), &url);
            if let Some(bytes) = &body_bytes {
                req = req
                    .header("content-type", "application/json")
                    .body(bytes.clone());
            }
            // Fresh nonce + timestamp per attempt: a retried request never
            // resends a consumed nonce.
            if let Some(identity) = &self.identity {
                let signed = signing::sign_request(
                    identity,
                    method.as_str(),
                    &url,
                    &host,
                    body_bytes.as_deref(),
                )
                .map_err(|e| TransportError::Fatal(format!("signing request: {e}")))?;
                req = signed.apply(req);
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

/// Host header value reqwest derives from the request URL: authority without
/// userinfo and with the scheme's default port omitted.
pub fn host_from_url(url: &str) -> Result<String> {
    let Some((scheme, rest)) = url.split_once("://") else {
        bail!("URL has no scheme");
    };
    let authority = rest.split('/').next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if authority.is_empty() {
        bail!("URL has no host");
    }
    let default_port = match scheme {
        "https" => Some("443"),
        "http" => Some("80"),
        _ => None,
    };
    // IPv6 literal: [::1]:8443
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((addr, tail)) = rest.split_once(']') else {
            bail!("unterminated IPv6 host");
        };
        return Ok(match tail.strip_prefix(':') {
            Some(port) if Some(port) != default_port => format!("[{addr}]:{port}"),
            _ => format!("[{addr}]"),
        });
    }
    Ok(match authority.rsplit_once(':') {
        Some((h, port)) if Some(port) != default_port => format!("{h}:{port}"),
        Some((h, _)) => h.to_string(),
        None => authority.to_string(),
    })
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

#[cfg(test)]
mod tests {
    use super::host_from_url;

    #[test]
    fn host_matches_reqwest_default_port_handling() {
        assert_eq!(
            host_from_url("https://nodes.example.com/api/v1/node/heartbeat").unwrap(),
            "nodes.example.com"
        );
        assert_eq!(
            host_from_url("https://nodes.example.com:443/x").unwrap(),
            "nodes.example.com"
        );
        assert_eq!(
            host_from_url("https://nodes.example.com:8443/x").unwrap(),
            "nodes.example.com:8443"
        );
        assert_eq!(
            host_from_url("http://localhost:8080/x").unwrap(),
            "localhost:8080"
        );
        assert_eq!(host_from_url("http://localhost:80/x").unwrap(), "localhost");
        assert_eq!(host_from_url("https://[::1]:8443/x").unwrap(), "[::1]:8443");
    }
}
