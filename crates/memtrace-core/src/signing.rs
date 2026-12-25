use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hmac::{Hmac, Mac};
use rand_core::OsRng;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::error::CoreError;
use crate::hash::{jcs_bytes, sha_tag};

/// DER prefix of an Ed25519 SubjectPublicKeyInfo (RFC 8410):
/// SEQUENCE { SEQUENCE { OID 1.3.101.112 }, BIT STRING { 0x00 || raw_pubkey[32] } }.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ed25519KeyPairPem {
    pub private_key_pkcs8_pem: String,
    pub public_key_pem: String,
    pub key_id: String,
}

const PKCS8_ED25519_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

pub fn pem_wrap(label: &str, der: &[u8]) -> String {
    let b64 = B64.encode(der);
    let mut body = String::new();
    for chunk in b64.as_bytes().chunks(64) {
        body.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        body.push('\n');
    }
    format!("-----BEGIN {label}-----\n{body}-----END {label}-----\n")
}

pub fn pem_decode_der(pem: &str, expected_label: &str) -> Result<Vec<u8>, CoreError> {
    let header = format!("-----BEGIN {expected_label}-----");
    let footer = format!("-----END {expected_label}-----");
    let mut lines = pem.lines().map(str::trim);
    let first = lines.next().unwrap_or("");
    if first != header {
        return Err(CoreError::Crypto(format!("expected PEM header {header}")));
    }
    let mut b64 = String::new();
    let mut found_footer = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if line == footer {
            found_footer = true;
            break;
        }
        b64.push_str(line);
    }
    if !found_footer {
        return Err(CoreError::Crypto("PEM footer not found".into()));
    }
    B64.decode(b64.as_bytes()).map_err(|e| CoreError::Crypto(format!("invalid PEM base64: {e}")))
}

pub fn generate_ed25519_keypair() -> Ed25519KeyPairPem {
    let sk = SigningKey::generate(&mut OsRng);
    keypair_from_signing_key(&sk)
}

pub fn keypair_from_signing_key(sk: &SigningKey) -> Ed25519KeyPairPem {
    let mut sk_der = PKCS8_ED25519_PREFIX.to_vec();
    sk_der.extend_from_slice(&sk.to_bytes());
    let mut pub_der = ED25519_SPKI_PREFIX.to_vec();
    pub_der.extend_from_slice(sk.verifying_key().as_bytes());
    Ed25519KeyPairPem {
        private_key_pkcs8_pem: pem_wrap("PRIVATE KEY", &sk_der),
        public_key_pem: pem_wrap("PUBLIC KEY", &pub_der),
        key_id: key_id_from_spki_der(&pub_der),
    }
}

pub fn keypair_from_private_pem(pem: &str) -> Result<Ed25519KeyPairPem, CoreError> {
    let der = pem_decode_der(pem, "PRIVATE KEY")?;
    if der.len() != PKCS8_ED25519_PREFIX.len() + 32 || der[..PKCS8_ED25519_PREFIX.len()] != PKCS8_ED25519_PREFIX {
        return Err(CoreError::Crypto("unsupported Ed25519 PKCS8 structure".into()));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&der[PKCS8_ED25519_PREFIX.len()..]);
    let sk = SigningKey::from_bytes(&arr);
    Ok(keypair_from_signing_key(&sk))
}

pub fn spki_der_from_public_pem(pem: &str) -> Result<Vec<u8>, CoreError> {
    let der = pem_decode_der(pem, "PUBLIC KEY")?;
    if der.len() != ED25519_SPKI_PREFIX.len() + 32 || der[..ED25519_SPKI_PREFIX.len()] != ED25519_SPKI_PREFIX {
        return Err(CoreError::Crypto("unsupported Ed25519 SPKI structure".into()));
    }
    Ok(der)
}

pub fn key_id_from_spki_der(spki_der: &[u8]) -> String {
    sha_tag(spki_der)
}

pub fn key_id_from_public_pem(pem: &str) -> Result<String, CoreError> {
    Ok(key_id_from_spki_der(&spki_der_from_public_pem(pem)?))
}

pub fn sign_bytes(sk_pem: &str, message: &[u8]) -> Result<Vec<u8>, CoreError> {
    let kp = keypair_from_private_pem(sk_pem)?;
    let sk_der = pem_decode_der(&kp.private_key_pkcs8_pem, "PRIVATE KEY")?;
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&sk_der[PKCS8_ED25519_PREFIX.len()..]);
    let sk = SigningKey::from_bytes(&arr);
    Ok(sk.sign(message).to_bytes().to_vec())
}

pub fn verify_bytes(public_pem: &str, message: &[u8], sig: &[u8]) -> Result<bool, CoreError> {
    let der = spki_der_from_public_pem(public_pem)?;
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&der[ED25519_SPKI_PREFIX.len()..]);
    let vk = VerifyingKey::from_bytes(&arr).map_err(|e| CoreError::Crypto(e.to_string()))?;
    if sig.len() != 64 {
        return Ok(false);
    }
    let mut sig_arr = [0u8; 64];
    sig_arr.copy_from_slice(sig);
    let signature = Signature::from_bytes(&sig_arr);
    Ok(vk.verify(message, &signature).is_ok())
}

type HmacSha256 = Hmac<Sha256>;

/// Compact tenant ticket compatible with DDL memtrace_private.ticket_claims():
/// `v1.<tenant_uuid>.<principal>.<exp_epoch>.<hex_hmac_sha256>` where principal
/// never contains '.' (enforced by principalRef pattern).
pub fn mint_hmac_ticket(key: &[u8], tenant_uuid: &str, principal: &str, exp_epoch: i64) -> Result<String, CoreError> {
    let head = format!("v1.{tenant_uuid}.{principal}.{exp_epoch}");
    let mut mac = HmacSha256::new_from_slice(key).map_err(|e| CoreError::Crypto(format!("invalid HMAC key: {e}")))?;
    mac.update(head.as_bytes());
    let tag = hex_lower(&mac.finalize().into_bytes());
    Ok(format!("{head}.{tag}"))
}

pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn verify_hmac_ticket(key: &[u8], ticket: &str) -> Option<(String, String, i64)> {
    let parts: Vec<&str> = ticket.split('.').collect();
    if parts.len() != 5 || parts[0] != "v1" {
        return None;
    }
    let exp: i64 = parts[3].parse().ok()?;
    let now = chrono::Utc::now().timestamp();
    if exp <= now || !crate::types::is_valid_principal_ref(parts[2]) || !crate::types::is_canonical_uuid_lower(parts[1]) {
        return None;
    }
    let head = format!("v1.{}.{}.{}", parts[1], parts[2], parts[3]);
    let mut mac = HmacSha256::new_from_slice(key).ok()?;
    mac.update(head.as_bytes());
    let expected = hex_lower(&mac.finalize().into_bytes());
    use subtle::ConstantTimeEq as _;
    if expected.as_bytes().ct_eq(parts[4].as_bytes()).into() {
        Some((parts[1].to_string(), parts[2].to_string(), exp))
    } else {
        None
    }
}

pub fn sign_manifest(private_key_pem: &str, manifest: &serde_json::Value) -> Result<Vec<u8>, CoreError> {
    let bytes = jcs_bytes(manifest)?;
    sign_bytes(private_key_pem, &bytes)
}

pub fn verify_manifest_signature(
    public_key_pem: &str,
    manifest: &serde_json::Value,
    signature: &[u8],
) -> bool {
    match jcs_bytes(manifest) {
        Ok(bytes) => verify_bytes(public_key_pem, &bytes, signature).unwrap_or(false),
        Err(_) => false,
    }
}
