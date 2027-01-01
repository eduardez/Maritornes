//! Node identity: local ed25519 key, CSR, certificate storage, server trust.
//!
//! The private key never leaves `identity_dir` (mode 600). Logs redact secrets
//! and identity material; only fingerprints are ever printed.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Length of the visible fingerprint prefix we print in logs/CLI.
const FP_PREFIX: usize = 16;

pub struct Identity {
    pub dir: PathBuf,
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
    fn csr_path(&self) -> PathBuf {
        self.dir.join("node.csr")
    }
    pub fn cert_path(&self) -> PathBuf {
        self.dir.join("node.crt")
    }
    pub fn ca_path(&self) -> PathBuf {
        self.dir.join("ca.crt")
    }

    /// Load the existing keypair or generate a new one (mode 600).
    pub fn ensure_keypair(&self) -> Result<rcgen::KeyPair> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating identity dir {}", self.dir.display()))?;
        if self.key_path().exists() {
            let pem = std::fs::read_to_string(self.key_path())?;
            return Ok(rcgen::KeyPair::from_pem(&pem)?);
        }
        let keypair = rcgen::KeyPair::generate()?;
        write_private(&self.key_path(), keypair.serialize_pem().as_bytes())?;
        Ok(keypair)
    }

    /// SHA-256 fingerprint (hex) of the DER-encoded SubjectPublicKeyInfo.
    pub fn key_fingerprint(&self) -> Result<String> {
        let keypair = self.ensure_keypair()?;
        Ok(fingerprint(keypair.public_key_der().as_ref()))
    }

    /// Generate and persist a CSR for this keypair. `hostname` becomes CN.
    pub fn make_csr(&self, hostname: &str) -> Result<String> {
        let keypair = self.ensure_keypair()?;
        let mut params = rcgen::CertificateParams::new(vec![hostname.to_string()])?;
        params.distinguished_name.push(
            rcgen::DnType::CommonName,
            rcgen::DnValue::Utf8String(hostname.to_string()),
        );
        let csr = params.serialize_request(&keypair)?;
        let pem = csr.pem()?;
        let _ = std::fs::write(self.csr_path(), &pem);
        Ok(pem)
    }

    /// Store the issued certificate + CA chain (mode 600).
    pub fn store_cert(&self, cert_pem: &str, ca_pem: Option<&str>) -> Result<()> {
        write_private(&self.cert_path(), cert_pem.as_bytes())?;
        if let Some(ca) = ca_pem {
            std::fs::write(self.ca_path(), ca)?;
        }
        Ok(())
    }

    pub fn cert_pem(&self) -> Result<String> {
        std::fs::read_to_string(self.cert_path())
            .context("node certificate missing; run `maritornes enroll`")
    }

    pub fn key_pem(&self) -> Result<String> {
        std::fs::read_to_string(self.key_path()).context("node private key missing")
    }

    pub fn ca_pem(&self) -> Option<String> {
        std::fs::read_to_string(self.ca_path()).ok()
    }

    /// SHA-256 fingerprint of a PEM certificate (DER bytes).
    pub fn cert_fingerprint(pem: &str) -> Result<String> {
        let der = pem_to_der(pem)?;
        Ok(fingerprint(&der))
    }

    /// Short, log-safe fingerprint representation.
    pub fn short_fp(fp: &str) -> String {
        fp.chars().take(FP_PREFIX).collect()
    }
}

/// Hex SHA-256 of a DER certificate (or DER key bytes).
pub fn fingerprint(der: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(der);
    hex::encode(hasher.finalize())
}

fn pem_to_der(pem: &str) -> Result<Vec<u8>> {
    let body: String = pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect::<Vec<_>>()
        .join("");
    if body.is_empty() {
        bail!("empty PEM certificate");
    }
    use base64::Engine;
    Ok(base64::engine::general_purpose::STANDARD.decode(body)?)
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
