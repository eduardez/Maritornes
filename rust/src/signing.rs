//! RFC 9421 HTTP Message Signatures for CervantesLabs node authentication.
//!
//! Implements the canonical `rfc9421-p256-v1` profile (see the shared
//! `PROFILE.md`): ECDSA P-256/SHA-256 (`ecdsa-p256-sha256`) over raw R||S
//! signatures, RFC 9530 `sha-256` Content-Digest, exact ordered covered
//! components, a 5-minute `created`/`expires` window, a 16-byte base64url
//! nonce unique per request, and `keyid` = SHA-256 of the SPKI DER.
//! Request signing lives here; transport applies the headers per attempt.

use anyhow::{Context, Result};
use base64::Engine;
use chrono::Utc;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::DecodePublicKey;
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::identity::{fingerprint, Identity};

pub const ALG: &str = "ecdsa-p256-sha256";
pub const LABEL: &str = "sig1";
/// Max `expires - created` window, and the lifetime we sign for.
pub const WINDOW_SECS: i64 = 300;
/// Allowed future clock skew for `created`.
pub const MAX_SKEW_SECS: i64 = 60;

/// Headers produced for one signed request. Header names are lowercase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    pub content_digest: Option<String>,
    pub content_length: Option<String>,
    pub signature_input: String,
    pub signature: String,
}

impl SignedHeaders {
    /// Apply to a reqwest request builder.
    pub fn apply(
        &self,
        req: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        let mut req = req;
        if let Some(v) = &self.content_digest {
            req = req.header("content-digest", v);
        }
        if let Some(v) = &self.content_length {
            req = req.header("content-length", v);
        }
        req.header("signature-input", &self.signature_input)
            .header("signature", &self.signature)
    }
}

/// RFC 9530 `sha-256` content digest header value.
pub fn content_digest(body: &[u8]) -> String {
    let hash = Sha256::digest(body);
    format!(
        "sha-256=:{}:",
        base64::engine::general_purpose::STANDARD.encode(hash)
    )
}

fn random_nonce() -> String {
    let mut raw = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut raw);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

/// Value of the `@signature-params` component (also the sfv dictionary
/// member after `sig1=`): ordered component list followed by params.
#[allow(clippy::too_many_arguments)]
fn signature_params(
    components: &[&str],
    created: i64,
    expires: i64,
    nonce: &str,
    keyid: &str,
) -> String {
    let list = components
        .iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "({list});created={created};expires={expires};nonce=\"{nonce}\";keyid=\"{keyid}\";alg=\"{ALG}\""
    )
}

/// Build the signature base for a request whose covered headers are known.
/// `value` resolves a covered component name to its field value (`None` when
/// the header is absent, which makes the request unbuildable).
fn build_base(
    params_and_list: &str,
    components: &[String],
    value: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let mut lines = Vec::with_capacity(components.len() + 1);
    for name in components {
        let v = value(name)?;
        lines.push(format!("\"{name}\": {v}"));
    }
    lines.push(format!("\"@signature-params\": {params_and_list}"));
    Some(lines.join("\n"))
}

/// Sign one request per the profile. `target_uri` is the absolute URL dialed,
/// `host` must be exactly the `Host` header reqwest will send.
pub fn sign_request(
    identity: &Identity,
    method: &str,
    target_uri: &str,
    host: &str,
    body: Option<&[u8]>,
) -> Result<SignedHeaders> {
    let keyid = identity.key_fingerprint()?;
    let created = Utc::now().timestamp();
    let expires = created + WINDOW_SECS;
    let nonce = random_nonce();

    let (components, content_digest_h, content_length_h): (
        Vec<&str>,
        Option<String>,
        Option<String>,
    ) = match body {
        Some(bytes) => (
            vec![
                "@method",
                "@target-uri",
                "host",
                "content-digest",
                "content-length",
            ],
            Some(content_digest(bytes)),
            Some(bytes.len().to_string()),
        ),
        None => (vec!["@method", "@target-uri", "host"], None, None),
    };

    let params = signature_params(&components, created, expires, &nonce, &keyid);
    let component_strings: Vec<String> = components.iter().map(|s| s.to_string()).collect();
    let lookup = |name: &str| -> Option<String> {
        match name {
            "@method" => Some(method.to_string()),
            "@target-uri" => Some(target_uri.to_string()),
            "host" => Some(host.to_string()),
            "content-digest" => content_digest_h.clone(),
            "content-length" => content_length_h.clone(),
            _ => None,
        }
    };
    let base = build_base(&params, &component_strings, &lookup)
        .context("signature base: covered header missing")?;

    let raw = identity.sign(base.as_bytes())?;
    let signature = format!(
        "{LABEL}=:{}:",
        base64::engine::general_purpose::STANDARD.encode(raw)
    );
    Ok(SignedHeaders {
        content_digest: content_digest_h,
        content_length: content_length_h,
        signature_input: format!("{LABEL}={params}"),
        signature,
    })
}

/// Rejection categories of [`verify_request`]. Server-side the order is
/// fail-closed; we mirror the client-checkable profile rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    MalformedSfv(String),
    Profile(String),
    Temporal(String),
    DigestMismatch,
    KeyMismatch,
    SignatureInvalid,
    InvalidPublicKey,
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VerifyError::MalformedSfv(m) => write!(f, "malformed sfv: {m}"),
            VerifyError::Profile(m) => write!(f, "profile reject: {m}"),
            VerifyError::Temporal(m) => write!(f, "temporal reject: {m}"),
            VerifyError::DigestMismatch => write!(f, "content-digest mismatch"),
            VerifyError::KeyMismatch => write!(f, "keyid does not match public key"),
            VerifyError::SignatureInvalid => write!(f, "signature does not verify"),
            VerifyError::InvalidPublicKey => write!(f, "invalid public key PEM"),
        }
    }
}

/// Parsed `Signature-Input` entry for `sig1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSignatureInput {
    pub components: Vec<String>,
    pub created: i64,
    pub expires: i64,
    pub nonce: String,
    pub keyid: String,
    pub alg: String,
    /// Raw params+list text after `sig1=` (used in the base line).
    pub params_text: String,
}

fn parse_quoted(input: &str) -> Option<(String, &str)> {
    let rest = input.strip_prefix('"')?;
    let end = rest.find('"')?;
    let value = &rest[..end];
    if value.contains('\\') {
        return None;
    }
    Some((value.to_string(), &rest[end + 1..]))
}

/// Parse the single `sig1=` dictionary entry of `Signature-Input` / `Signature`.
pub fn parse_signature_input(
    header: &str,
) -> std::result::Result<ParsedSignatureInput, VerifyError> {
    let bad = |m: &str| VerifyError::MalformedSfv(m.to_string());
    let Some(entry) = header.trim().strip_prefix(&format!("{LABEL}=")) else {
        return Err(bad("missing sig1 label"));
    };
    if entry.contains(',') {
        return Err(bad("multiple signatures"));
    }
    let Some(rest) = entry.strip_prefix('(') else {
        return Err(bad("missing component list"));
    };
    let Some(close) = rest.find(')') else {
        return Err(bad("unterminated component list"));
    };
    let inner = &rest[..close];
    let after = &rest[close + 1..];
    let mut components = Vec::new();
    let mut cursor = inner.trim();
    while !cursor.is_empty() {
        let Some((comp, next)) = parse_quoted(cursor) else {
            return Err(bad("component identifier must be a quoted string"));
        };
        if !comp.starts_with('@') && !comp.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
            return Err(bad("invalid component identifier"));
        }
        components.push(comp);
        cursor = next.trim_start();
    }
    if components.is_empty() {
        return Err(bad("empty component list"));
    }
    let mut created = None;
    let mut expires = None;
    let mut nonce = None;
    let mut keyid = None;
    let mut alg = None;
    let mut cursor = after;
    while !cursor.is_empty() {
        let Some(rest) = cursor.strip_prefix(';') else {
            return Err(bad("expected parameter"));
        };
        let Some((name, value_rest)) = rest.split_once('=') else {
            return Err(bad("parameter without value"));
        };
        let name = name.trim();
        let (value, next): (String, &str) = if value_rest.starts_with('"') {
            let Some((v, n)) = parse_quoted(value_rest) else {
                return Err(bad("unterminated string parameter"));
            };
            (v, n)
        } else {
            let end = value_rest.find(';').unwrap_or(value_rest.len());
            (value_rest[..end].to_string(), &value_rest[end..])
        };
        let slot = match name {
            "created" => &mut created,
            "expires" => &mut expires,
            "nonce" => &mut nonce,
            "keyid" => &mut keyid,
            "alg" => &mut alg,
            _ => return Err(VerifyError::Profile(format!("unknown param {name}"))),
        };
        if slot.is_some() {
            return Err(bad("duplicate parameter"));
        }
        *slot = Some(value);
        cursor = next;
    }
    let int = |name: &str, v: Option<String>| -> std::result::Result<i64, VerifyError> {
        let v = v.ok_or_else(|| VerifyError::Profile(format!("missing param {name}")))?;
        v.parse::<i64>()
            .map_err(|_| VerifyError::Profile(format!("param {name} is not an integer")))
    };
    let created = int("created", created)?;
    let expires = int("expires", expires)?;
    let nonce = nonce.ok_or_else(|| VerifyError::Profile("missing param nonce".into()))?;
    let keyid = keyid.ok_or_else(|| VerifyError::Profile("missing param keyid".into()))?;
    let alg = alg.ok_or_else(|| VerifyError::Profile("missing param alg".into()))?;
    Ok(ParsedSignatureInput {
        components,
        created,
        expires,
        nonce,
        keyid,
        alg,
        params_text: entry.to_string(),
    })
}

/// Decode the byte-sequence of `Signature: sig1=:...:`.
pub fn parse_signature(header: &str) -> std::result::Result<Vec<u8>, VerifyError> {
    let bad = |m: &str| VerifyError::MalformedSfv(m.to_string());
    let Some(rest) = header.trim().strip_prefix(&format!("{LABEL}=:")) else {
        return Err(bad("signature must be sig1 byte-seq"));
    };
    let Some(b64) = rest.strip_suffix(':') else {
        return Err(bad("unterminated signature byte-seq"));
    };
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| bad("invalid signature base64"))
}

/// Client-side verifier mirroring the profile's server rules (fails closed).
#[allow(clippy::too_many_arguments)]
pub fn verify_request(
    method: &str,
    target_uri: &str,
    host: &str,
    body: Option<&[u8]>,
    content_digest_header: Option<&str>,
    content_length_header: Option<&str>,
    signature_input: &str,
    signature_header: &str,
    public_key_pem: &str,
    now: i64,
) -> std::result::Result<(), VerifyError> {
    let parsed = parse_signature_input(signature_input)?;
    let sig_bytes = parse_signature(signature_header)?;

    if parsed.alg != ALG {
        return Err(VerifyError::Profile(format!(
            "unsupported alg {}",
            parsed.alg
        )));
    }
    if parsed.nonce.len() != 22
        || base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(&parsed.nonce)
            .map(|b| b.len() != 16)
            .unwrap_or(true)
    {
        return Err(VerifyError::MalformedSfv(
            "nonce must be 16-byte base64url".into(),
        ));
    }

    let expected: &[&str] = match body {
        Some(_) => &[
            "@method",
            "@target-uri",
            "host",
            "content-digest",
            "content-length",
        ],
        None => &["@method", "@target-uri", "host"],
    };
    let actual: Vec<&str> = parsed.components.iter().map(|s| s.as_str()).collect();
    if actual != expected {
        return Err(VerifyError::Profile(
            "covered components do not match profile list".into(),
        ));
    }

    if parsed.created > now + MAX_SKEW_SECS {
        return Err(VerifyError::Temporal(
            "created too far in the future".into(),
        ));
    }
    if parsed.expires - parsed.created > WINDOW_SECS {
        return Err(VerifyError::Temporal("window exceeds 300s".into()));
    }
    if parsed.expires < now {
        return Err(VerifyError::Temporal("expired".into()));
    }

    if let Some(bytes) = body {
        let digest = content_digest_header
            .ok_or_else(|| VerifyError::Profile("missing content-digest header".into()))?;
        if digest != content_digest(bytes) {
            return Err(VerifyError::DigestMismatch);
        }
        let len = content_length_header
            .ok_or_else(|| VerifyError::Profile("missing content-length header".into()))?;
        if len != bytes.len().to_string() {
            return Err(VerifyError::DigestMismatch);
        }
    }

    let lookup = |name: &str| -> Option<String> {
        match name {
            "@method" => Some(method.to_string()),
            "@target-uri" => Some(target_uri.to_string()),
            "host" => Some(host.to_string()),
            "content-digest" => content_digest_header.map(str::to_string),
            "content-length" => content_length_header.map(str::to_string),
            _ => None,
        }
    };
    let base = build_base(&parsed.params_text, &parsed.components, &lookup)
        .ok_or_else(|| VerifyError::Profile("covered header missing".into()))?;

    let key = VerifyingKey::from_public_key_pem(public_key_pem)
        .map_err(|_| VerifyError::InvalidPublicKey)?;
    let spki = {
        use p256::pkcs8::EncodePublicKey;
        key.to_public_key_der()
            .map_err(|_| VerifyError::InvalidPublicKey)?
            .as_bytes()
            .to_vec()
    };
    if fingerprint(&spki) != parsed.keyid {
        return Err(VerifyError::KeyMismatch);
    }
    let sig = Signature::from_slice(&sig_bytes).map_err(|_| VerifyError::SignatureInvalid)?;
    key.verify(base.as_bytes(), &sig)
        .map_err(|_| VerifyError::SignatureInvalid)
}

/// Build the signature base from its parts, exposed for vector tests.
/// Returns `None` if a covered header is absent.
pub fn signature_base_for(
    method: &str,
    target_uri: &str,
    host: &str,
    content_digest_header: Option<&str>,
    content_length_header: Option<&str>,
    signature_input: &str,
) -> std::result::Result<Option<String>, VerifyError> {
    let parsed = parse_signature_input(signature_input)?;
    let lookup = |name: &str| -> Option<String> {
        match name {
            "@method" => Some(method.to_string()),
            "@target-uri" => Some(target_uri.to_string()),
            "host" => Some(host.to_string()),
            "content-digest" => content_digest_header.map(str::to_string),
            "content-length" => content_length_header.map(str::to_string),
            _ => None,
        }
    };
    Ok(build_base(&parsed.params_text, &parsed.components, &lookup))
}

/// Verify raw R||S signature bytes over `base` under a SPKI PEM public key.
pub fn verify_raw(base: &[u8], sig_bytes: &[u8], public_key_pem: &str) -> Result<()> {
    let key = VerifyingKey::from_public_key_pem(public_key_pem)
        .map_err(|_| anyhow::anyhow!(VerifyError::InvalidPublicKey))?;
    let sig = Signature::from_slice(sig_bytes)
        .map_err(|_| anyhow::anyhow!(VerifyError::SignatureInvalid))?;
    key.verify(base, &sig)
        .map_err(|_| anyhow::anyhow!(VerifyError::SignatureInvalid))?;
    Ok(())
}
