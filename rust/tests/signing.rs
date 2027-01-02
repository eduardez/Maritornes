//! RFC 9421 profile tests against the shared `vectors.json` plus local
//! sign→verify roundtrip and key persistence across restart.

use maritornes::identity::Identity;
use maritornes::signing::{
    content_digest, parse_signature, parse_signature_input, sign_request, signature_base_for,
    verify_raw, verify_request, VerifyError, WINDOW_SECS,
};
use serde_json::Value;

const VECTORS: &str = include_str!("fixtures/vectors.json");

fn b64(input: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(input)
        .unwrap()
}

struct Case {
    id: String,
    expect: String,
    method: String,
    uri: String,
    host: String,
    body: Option<Vec<u8>>,
    headers: std::collections::BTreeMap<String, String>,
    signature_input: Option<String>,
    signature_base: Option<String>,
    public_key_pem: String,
    key_fingerprint: String,
}

fn load_cases() -> (i64, Vec<Case>) {
    let doc: Value = serde_json::from_str(VECTORS).unwrap();
    let now = doc["now_reference"].as_i64().unwrap();
    let cases = doc["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| Case {
            id: c["id"].as_str().unwrap().to_string(),
            expect: c["expect"].as_str().unwrap().to_string(),
            method: c["method"].as_str().unwrap().to_string(),
            uri: c["uri"].as_str().unwrap().to_string(),
            host: c["host"].as_str().unwrap().to_string(),
            body: c["body_b64"].as_str().map(b64),
            headers: c["headers"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect(),
            signature_input: c["signature_input"].as_str().map(str::to_string),
            signature_base: c["signature_base"].as_str().map(str::to_string),
            public_key_pem: c["public_key_pem"].as_str().unwrap().to_string(),
            key_fingerprint: c["key_fingerprint"].as_str().unwrap().to_string(),
        })
        .collect();
    (now, cases)
}

fn header<'a>(c: &'a Case, name: &str) -> Option<&'a str> {
    c.headers.get(name).map(String::as_str)
}

#[test]
fn vectors_parse_base_and_verify_per_expectation() {
    let (now, cases) = load_cases();
    assert_eq!(cases.len(), 9, "fixture should carry all vector cases");
    let ids: Vec<&str> = cases.iter().map(|c| c.id.as_str()).collect();
    for required in [
        "valid-post-body",
        "valid-get-bodyless",
        "tampered-body",
        "tampered-signature",
        "wrong-key",
        "expired-window",
        "missing-content-digest",
        "missing-signature",
        "malformed-sfv",
    ] {
        assert!(ids.contains(&required), "missing vector case {required}");
    }

    for c in &cases {
        match c.expect.as_str() {
            "verify-ok" => {
                let si = c.signature_input.as_ref().expect("signature_input");
                let base = signature_base_for(
                    &c.method,
                    &c.uri,
                    &c.host,
                    header(c, "content-digest"),
                    header(c, "content-length"),
                    si,
                )
                .unwrap()
                .expect("base");
                assert_eq!(
                    &base,
                    c.signature_base.as_ref().unwrap(),
                    "case {} signature_base mismatch",
                    c.id
                );

                let parsed = parse_signature_input(si).unwrap();
                assert_eq!(parsed.keyid, c.key_fingerprint, "case {}", c.id);
                let body = c.body.as_deref();
                if let Some(bytes) = body {
                    assert_eq!(
                        header(c, "content-digest").unwrap(),
                        content_digest(bytes),
                        "case {} digest",
                        c.id
                    );
                }
                let sig = parse_signature(header(c, "signature").unwrap()).unwrap();
                assert_eq!(sig.len(), 64, "raw R||S 64 bytes");
                verify_raw(base.as_bytes(), &sig, &c.public_key_pem)
                    .unwrap_or_else(|e| panic!("case {} should verify: {e}", c.id));
                // verify-ok vectors are valid at creation; now_reference is the
                // clock for the expired-window case only.
                let created = parse_signature_input(si).unwrap().created;
                verify_request(
                    &c.method,
                    &c.uri,
                    &c.host,
                    body,
                    header(c, "content-digest"),
                    header(c, "content-length"),
                    si,
                    header(c, "signature").unwrap(),
                    &c.public_key_pem,
                    created,
                )
                .unwrap_or_else(|e| panic!("case {} verify_request failed: {e}", c.id));
            }
            "digest-mismatch" => {
                // Recompute digest over the tampered body: differs from header.
                let bytes = c.body.as_deref().unwrap();
                assert_ne!(header(c, "content-digest").unwrap(), content_digest(bytes));
                let clock = parse_signature_input(c.signature_input.as_deref().unwrap())
                    .unwrap()
                    .created;
                let err = verify_request(
                    &c.method,
                    &c.uri,
                    &c.host,
                    Some(bytes),
                    header(c, "content-digest"),
                    header(c, "content-length"),
                    c.signature_input.as_deref().unwrap(),
                    header(c, "signature").unwrap(),
                    &c.public_key_pem,
                    clock,
                )
                .unwrap_err();
                assert_eq!(err, VerifyError::DigestMismatch, "case {}", c.id);
            }
            "verify-fail" => {
                let si = c.signature_input.as_deref().unwrap();
                let clock = parse_signature_input(si).unwrap().created;
                let err = verify_request(
                    &c.method,
                    &c.uri,
                    &c.host,
                    c.body.as_deref(),
                    header(c, "content-digest"),
                    header(c, "content-length"),
                    si,
                    header(c, "signature").unwrap(),
                    &c.public_key_pem,
                    clock,
                )
                .unwrap_err();
                assert!(
                    matches!(
                        err,
                        VerifyError::SignatureInvalid | VerifyError::KeyMismatch
                    ),
                    "case {} expected verify failure, got {err:?}",
                    c.id
                );
            }
            "temporal-reject" => {
                let err = verify_request(
                    &c.method,
                    &c.uri,
                    &c.host,
                    c.body.as_deref(),
                    header(c, "content-digest"),
                    header(c, "content-length"),
                    c.signature_input.as_deref().unwrap(),
                    header(c, "signature").unwrap(),
                    &c.public_key_pem,
                    now,
                )
                .unwrap_err();
                assert_eq!(
                    err,
                    VerifyError::Temporal("expired".into()),
                    "case {}",
                    c.id
                );
            }
            "profile-reject" => {
                // missing-content-digest: profile requires it for bodies.
                assert!(header(c, "content-digest").is_none());
                let clock = parse_signature_input(c.signature_input.as_deref().unwrap())
                    .unwrap()
                    .created;
                let err = verify_request(
                    &c.method,
                    &c.uri,
                    &c.host,
                    c.body.as_deref(),
                    None,
                    header(c, "content-length"),
                    c.signature_input.as_deref().unwrap(),
                    header(c, "signature").unwrap(),
                    &c.public_key_pem,
                    clock,
                )
                .unwrap_err();
                assert!(
                    matches!(err, VerifyError::Profile(_) | VerifyError::DigestMismatch),
                    "case {} expected profile/digest reject, got {err:?}",
                    c.id
                );
            }
            "reject" => {
                if c.id == "malformed-sfv" {
                    assert!(c.signature_input.is_none());
                    assert!(parse_signature_input("sig1=(broken").is_err());
                } else {
                    // missing-signature: no signature header.
                    assert!(header(c, "signature").is_none());
                }
            }
            other => panic!("unhandled expectation {other} in case {}", c.id),
        }
    }
}

#[test]
fn wrong_key_case_does_not_verify_under_other_key() {
    let (now, cases) = load_cases();
    let c = cases.iter().find(|c| c.id == "wrong-key").unwrap();
    let base = c.signature_base.as_ref().unwrap();
    let sig = parse_signature(header(c, "signature").unwrap()).unwrap();
    assert!(verify_raw(base.as_bytes(), &sig, &c.public_key_pem).is_err());
    let _ = now;
}

#[test]
fn signer_roundtrip_self_verifies_and_tampering_fails() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new(dir.path());
    let body = br#"{"local_state":"available"}"#;
    let uri = "https://nodes.example.com/api/v1/node/heartbeat";
    let signed = sign_request(&identity, "POST", uri, "nodes.example.com", Some(body)).unwrap();
    assert!(signed.signature_input.starts_with("sig1=("));
    assert_eq!(
        signed.content_digest.as_deref().unwrap(),
        content_digest(body)
    );
    let pem = identity.public_key_pem().unwrap();
    let fp = identity.key_fingerprint().unwrap();
    assert!(signed.signature_input.contains(&format!("keyid=\"{fp}\"")));
    assert!(signed.signature_input.contains("alg=\"ecdsa-p256-sha256\""));
    assert!(signed.signature_input.contains("expires="));
    assert!(signed.signature_input.contains("created="));
    let now = chrono::Utc::now().timestamp();
    verify_request(
        "POST",
        uri,
        "nodes.example.com",
        Some(body),
        signed.content_digest.as_deref(),
        signed.content_length.as_deref(),
        &signed.signature_input,
        &signed.signature,
        &pem,
        now,
    )
    .unwrap();

    // Tampered body is rejected.
    let err = verify_request(
        "POST",
        uri,
        "nodes.example.com",
        Some(br#"{"local_state":"evil"}"#),
        signed.content_digest.as_deref(),
        signed.content_length.as_deref(),
        &signed.signature_input,
        &signed.signature,
        &pem,
        now,
    )
    .unwrap_err();
    assert_eq!(err, VerifyError::DigestMismatch);

    // Nonce is fresh per signature: two signatures differ in nonce.
    let again = sign_request(&identity, "POST", uri, "nodes.example.com", Some(body)).unwrap();
    let nonce = |si: &str| {
        si.split("nonce=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .to_string()
    };
    assert_ne!(
        nonce(&signed.signature_input),
        nonce(&again.signature_input)
    );
    let parsed = parse_signature_input(&signed.signature_input).unwrap();
    assert_eq!(parsed.expires - parsed.created, WINDOW_SECS);
}

#[test]
fn bodyless_get_signs_without_content_digest() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new(dir.path());
    let uri = "https://nodes.example.com/api/v1/node/reconcile";
    let signed = sign_request(&identity, "GET", uri, "nodes.example.com", None).unwrap();
    assert!(signed.content_digest.is_none());
    assert!(signed.content_length.is_none());
    assert!(signed
        .signature_input
        .starts_with("sig1=(\"@method\" \"@target-uri\" \"host\")"));
    let pem = identity.public_key_pem().unwrap();
    verify_request(
        "GET",
        uri,
        "nodes.example.com",
        None,
        None,
        None,
        &signed.signature_input,
        &signed.signature,
        &pem,
        chrono::Utc::now().timestamp(),
    )
    .unwrap();
}

#[test]
fn identity_persists_across_restart_and_rotation_promotes() {
    let dir = tempfile::tempdir().unwrap();
    let first = Identity::new(dir.path());
    let fp = first.key_fingerprint().unwrap();
    let pem = first.public_key_pem().unwrap();
    assert!(pem.starts_with("-----BEGIN PUBLIC KEY-----"));
    assert_eq!(fp.len(), 64);
    assert!(fp
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

    // Drop and reload from disk: same key, same fingerprint.
    drop(first);
    let loaded = Identity::new(dir.path());
    assert_eq!(loaded.key_fingerprint().unwrap(), fp);
    assert_eq!(loaded.public_key_pem().unwrap(), pem);

    // Key file is mode 600.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(dir.path().join("key.pem"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    // Rotation writes key.next.pem, leaves active key; promote swaps it.
    let rotated = loaded.rotate().unwrap();
    assert_eq!(rotated.old_fingerprint, fp);
    assert_ne!(rotated.new_fingerprint, fp);
    assert_eq!(loaded.key_fingerprint().unwrap(), fp);
    assert_eq!(loaded.public_key_pem().unwrap(), pem);
    let promoted = loaded.promote_rotated().unwrap();
    assert_eq!(promoted, rotated.new_fingerprint);
    assert_ne!(loaded.key_fingerprint().unwrap(), fp);
}
