//! Node identity: one static ECDSA P-256 signing key persisted node-side.
//!
//! The private key is PKCS#8 PEM stored at `identity_dir/key.pem` (mode 600)
//! and never leaves the node. Authentication to Ventero is RFC 9421 HTTP
//! Message Signatures (`crate::signing`) over that key; the `keyid` is the
//! lowercase hex SHA-256 of the DER SubjectPublicKeyInfo. Logs redact secrets
//! and identity material; only short fingerprints are ever printed.

use anyhow::{Context, Result};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::SigningKey;
use p256::elliptic_curve::rand_core::OsRng;
use p256::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey, LineEnding};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Length of the visible fingerprint prefix we print in logs/CLI.
const FP_PREFIX: usize = 16;

#[derive(Clone, Debug)]
pub struct Identity {
    pub dir: PathBuf,
}

/// Result of generating the next key alongside the active one.
pub struct RotatedKey {
    pub old_fingerprint: String,
    pub new_fingerprint: String,
    pub new_public_key_pem: String,
}

impl Identity {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    fn key_path(&self) -> PathBuf {
        self.dir.join("key.pem")
    }

    fn next_key_path(&self) -> PathBuf {
        self.dir.join("key.next.pem")
    }

    /// Legacy CA bundle location (optional; kept for backward-compatible trust).
    pub fn ca_path(&self) -> PathBuf {
        self.dir.join("ca.crt")
    }

    pub fn ca_pem(&self) -> Option<String> {
        std::fs::read_to_string(self.ca_path()).ok()
    }

    /// Load the signing key, generating and persisting one on first use (mode 600).
    pub fn ensure_key(&self) -> Result<SigningKey> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating identity dir {}", self.dir.display()))?;
        let path = self.key_path();
        if path.exists() {
            let pem = std::fs::read_to_string(&path)
                .context("reading node private key (identity/key.pem)")?;
            return SigningKey::from_pkcs8_pem(&pem).map_err(|_| {
                anyhow::anyhow!("node key is not a PKCS#8 P-256 key; re-enroll the node")
            });
        }
        let key = SigningKey::random(&mut OsRng);
        let pem = key.to_pkcs8_pem(LineEnding::LF)?;
        write_private(&path, pem.as_bytes())?;
        Ok(key)
    }

    /// DER-encoded SPKI of the node public key.
    fn spki_der(key: &SigningKey) -> Result<Vec<u8>> {
        Ok(key.verifying_key().to_public_key_der()?.as_bytes().to_vec())
    }

    /// Public key as SPKI PEM (`-----BEGIN PUBLIC KEY-----`).
    pub fn public_key_pem(&self) -> Result<String> {
        let key = self.ensure_key()?;
        Ok(key.verifying_key().to_public_key_pem(LineEnding::LF)?)
    }

    /// SHA-256 fingerprint (lowercase hex) of the DER SubjectPublicKeyInfo.
    pub fn key_fingerprint(&self) -> Result<String> {
        let key = self.ensure_key()?;
        Ok(fingerprint(&Self::spki_der(&key)?))
    }

    /// Sign bytes with ECDSA P-256/SHA-256, returning raw R||S (64 bytes).
    pub fn sign(&self, bytes: &[u8]) -> Result<[u8; 64]> {
        let key = self.ensure_key()?;
        let sig: p256::ecdsa::Signature = key.sign(bytes);
        let bytes: [u8; 64] = sig
            .to_bytes()
            .as_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("unexpected ECDSA signature length"))?;
        Ok(bytes)
    }

    /// Generate a fresh key alongside the active one (`key.next.pem`, mode 600)
    /// for the supersede flow. `key.pem` remains active until [`Self::promote_rotated`].
    pub fn rotate(&self) -> Result<RotatedKey> {
        let old_key = self.ensure_key()?;
        let old_fingerprint = fingerprint(&Self::spki_der(&old_key)?);
        let new_key = SigningKey::random(&mut OsRng);
        let new_fingerprint = fingerprint(&Self::spki_der(&new_key)?);
        let new_public_key_pem = new_key.verifying_key().to_public_key_pem(LineEnding::LF)?;
        let pem = new_key.to_pkcs8_pem(LineEnding::LF)?;
        write_private(&self.next_key_path(), pem.as_bytes())?;
        Ok(RotatedKey {
            old_fingerprint,
            new_fingerprint,
            new_public_key_pem,
        })
    }

    /// Promote `key.next.pem` to `key.pem` after Ventero accepted the rotation.
    /// Returns the new fingerprint.
    pub fn promote_rotated(&self) -> Result<String> {
        let next = self.next_key_path();
        let pem = std::fs::read_to_string(&next)
            .context("no pending rotated key (identity/key.next.pem)")?;
        let key = SigningKey::from_pkcs8_pem(&pem)
            .map_err(|_| anyhow::anyhow!("pending rotated key is not PKCS#8 P-256"))?;
        let fp = fingerprint(&Self::spki_der(&key)?);
        std::fs::rename(&next, self.key_path()).context("promoting rotated node key")?;
        Ok(fp)
    }

    /// Short, log-safe fingerprint representation.
    pub fn short_fp(fp: &str) -> String {
        fp.chars().take(FP_PREFIX).collect()
    }
}

/// Hex SHA-256 of a DER-encoded public key (or any DER bytes).
pub fn fingerprint(der: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(der);
    hex::encode(hasher.finalize())
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(data)?;
    Ok(())
}

/// Redact a secret for logs: keep nothing but the length.
pub fn redact(secret: &str) -> String {
    format!("<redacted {} chars>", secret.len())
}
