use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{json, Value};

use memtrace_core::hash::{sha256_hex, sha_tag};
use memtrace_core::signing::{
    generate_ed25519_keypair, key_id_from_public_pem, keypair_from_private_pem, verify_manifest_signature,
};

use crate::db::{meta_get, meta_set, DbPaths};
use crate::error::{LocalResult, PersonalError};

pub const SELF_SIGNER_TRUST_META_KEY: &str = "trusted_signer_key_ids";
pub const SELF_SIGNER_PEMS_META_KEY: &str = "trusted_signer_pems";

#[derive(Debug, Clone)]
pub struct SigningIdentity {
    pub private_pem: String,
    pub public_pem: String,
    pub key_id: String,
}

fn set_private_file_permissions(path: &Path) -> LocalResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    let _ = path;
    Ok(())
}

pub fn load_or_create_signing_identity(paths: &DbPaths) -> LocalResult<SigningIdentity> {
    std::fs::create_dir_all(&paths.keys_dir)?;
    let priv_path = paths.keys_dir.join("ed25519-private.pem");
    let pub_path = paths.keys_dir.join("ed25519-public.pem");

    if priv_path.is_file() {
        let pem = std::fs::read_to_string(&priv_path)?;
        let kp = keypair_from_private_pem(&pem)
            .map_err(|e| PersonalError::business("MTX-KEY-INVALID", format!("invalid existing signing key PEM: {e}")))?;
        set_private_file_permissions(&priv_path)?;
        if !pub_path.is_file() {
            std::fs::write(&pub_path, &kp.public_key_pem)?;
        }
        return Ok(SigningIdentity {
            private_pem: kp.private_key_pkcs8_pem,
            public_pem: kp.public_key_pem,
            key_id: kp.key_id,
        });
    }

    let kp = generate_ed25519_keypair();
    let tmp_priv = paths.keys_dir.join(format!("ed25519-private.pem.tmp-{}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp_priv, &kp.private_key_pkcs8_pem)?;
    set_private_file_permissions(&tmp_priv)?;
    std::fs::rename(&tmp_priv, &priv_path)?;
    set_private_file_permissions(&priv_path)?;
    std::fs::write(&pub_path, &kp.public_key_pem)?;

    Ok(SigningIdentity {
        private_pem: kp.private_key_pkcs8_pem,
        public_pem: kp.public_key_pem,
        key_id: kp.key_id,
    })
}

pub fn list_trusted_signers(conn: &Connection) -> LocalResult<Vec<String>> {
    let raw = meta_get(conn, SELF_SIGNER_TRUST_META_KEY)?;
    let mut keys: Vec<String> = raw
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|k| !k.trim().is_empty())
        .collect();
    keys.sort();
    keys.dedup();
    Ok(keys)
}

pub fn list_trusted_signer_pems(conn: &Connection) -> LocalResult<BTreeMap<String, String>> {
    let raw = meta_get(conn, SELF_SIGNER_PEMS_META_KEY)?;
    let mut map: BTreeMap<String, String> = raw
        .and_then(|s| serde_json::from_str::<BTreeMap<String, String>>(&s).ok())
        .unwrap_or_default();
    map.retain(|k, v| !k.is_empty() && v.contains("BEGIN PUBLIC KEY"));
    Ok(map)
}

pub fn add_trusted_signer(conn: &Connection, key_id: &str, public_pem: Option<&str>) -> LocalResult<()> {
    if !is_valid_key_id(key_id) {
        return Err(PersonalError::invalid_params(format!("invalid signer key_id '{key_id}' (expected sha256:<64 hex>)")));
    }
    if let Some(pem) = public_pem.filter(|p| !p.trim().is_empty()) {
        let computed = key_id_from_public_pem(pem).map_err(|e| PersonalError::invalid_params(format!("invalid signer public key PEM: {e}")))?;
        if computed != key_id {
            return Err(PersonalError::invalid_params(format!("public PEM fingerprint {computed} does not match key_id {key_id}")));
        }
        let mut pems = list_trusted_signer_pems(conn)?;
        pems.insert(key_id.to_string(), pem.to_string());
        meta_set(conn, SELF_SIGNER_PEMS_META_KEY, &serde_json::to_string(&pems).unwrap_or_else(|_| "{}".into()))?;
    }
    let mut keys = list_trusted_signers(conn)?;
    if !keys.iter().any(|k| k == key_id) {
        keys.push(key_id.to_string());
        keys.sort();
        keys.dedup();
        meta_set(conn, SELF_SIGNER_TRUST_META_KEY, &serde_json::to_string(&keys).unwrap_or_else(|_| "[]".into()))?;
    }
    Ok(())
}

pub fn remove_trusted_signer(conn: &Connection, key_id: &str) -> LocalResult<bool> {
    let mut keys = list_trusted_signers(conn)?;
    let before = keys.len();
    keys.retain(|k| k != key_id);
    if keys.len() != before {
        meta_set(conn, SELF_SIGNER_TRUST_META_KEY, &serde_json::to_string(&keys).unwrap_or_else(|_| "[]".into()))?;
    }
    let mut pems = list_trusted_signer_pems(conn)?;
    if pems.remove(key_id).is_some() {
        meta_set(conn, SELF_SIGNER_PEMS_META_KEY, &serde_json::to_string(&pems).unwrap_or_else(|_| "{}".into()))?;
    }
    Ok(keys.len() != before)
}

pub fn is_valid_key_id(key_id: &str) -> bool {
    let Some(hex) = key_id.strip_prefix("sha256:") else { return false };
    hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub fn normalize_blob_hex(sha_or_hex: &str) -> LocalResult<String> {
    let hex = sha_or_hex.trim().strip_prefix("sha256:").unwrap_or(sha_or_hex.trim());
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
        return Err(PersonalError::invalid_params(format!("invalid sha256 blob hex '{sha_or_hex}'")));
    }
    Ok(hex.to_string())
}

pub fn local_blob_path(blobs_dir: &Path, sha_or_hex: &str) -> LocalResult<PathBuf> {
    let hex = normalize_blob_hex(sha_or_hex)?;
    Ok(blobs_dir.join("sha256").join(hex))
}

/// Writes a content-addressed blob under `<blobs_dir>/sha256/<hex>` after verifying its SHA-256.
pub fn write_local_blob(blobs_dir: &Path, sha_or_hex: &str, bytes: &[u8]) -> LocalResult<PathBuf> {
    let hex = normalize_blob_hex(sha_or_hex)?;
    if sha256_hex(bytes) != hex {
        return Err(PersonalError::business("MTX-BLOB-HASH-MISMATCH", format!("blob content hash does not match sha256:{hex}")));
    }
    let dest = blobs_dir.join("sha256").join(&hex);
    if dest.is_file() {
        return Ok(dest);
    }
    let parent = dest.parent().ok_or_else(|| PersonalError::internal("blob path missing parent"))?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".{hex}.tmp-{}", uuid::Uuid::new_v4().simple()));
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    match std::fs::rename(&tmp, &dest) {
        Ok(()) => Ok(dest),
        Err(_) if dest.is_file() => {
            let _ = std::fs::remove_file(&tmp);
            Ok(dest)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(PersonalError::from(e))
        }
    }
}

pub fn read_local_blob(blobs_dir: &Path, sha_or_hex: &str) -> LocalResult<Vec<u8>> {
    let path = local_blob_path(blobs_dir, sha_or_hex)?;
    std::fs::read(&path).map_err(|e| PersonalError::business("MTX-BLOB-MISSING", format!("local blob {} unreadable: {e}", path.display())))
}

pub fn extract_signer_from_manifest_files(files: &BTreeMap<String, Vec<u8>>) -> (String, String, String) {
    let manifest: Value = files
        .get("mtrace-manifest.json")
        .and_then(|b| serde_json::from_slice(b).ok())
        .unwrap_or_else(|| json!({}));
    let sig = &manifest["integrity"]["signature"];
    let sig_type = sig["type"].as_str().unwrap_or("none").to_string();
    let kid = sig["key_id"].as_str().unwrap_or("").to_string();
    let pem = sig["public_key_pem"].as_str().unwrap_or("").to_string();
    (sig_type, kid, pem)
}

/// Verifies the detached manifest signature cryptographically WITHOUT applying the trust-pin gate.
/// Used only to distinguish "genuine signature from an unknown key" (offers trust prompt) from
/// "forged/tampered signature" (hard rejection, never offers trust prompt).
pub fn verify_detached_signature_crypto(files: &BTreeMap<String, Vec<u8>>) -> LocalResult<(String, String)> {
    let manifest_raw = files.get("mtrace-manifest.json").ok_or_else(|| PersonalError::invalid_params("package missing mtrace-manifest.json"))?;
    let manifest: Value = serde_json::from_slice(manifest_raw).map_err(|e| PersonalError::invalid_params(format!("manifest parse failed: {e}")))?;
    let sig_info = &manifest["integrity"]["signature"];
    if sig_info["type"].as_str() != Some("ed25519") {
        return Err(PersonalError::business("POLICY_UNSIGNED_REJECTED", "package is not Ed25519 signed"));
    }
    let pub_pem = sig_info["public_key_pem"].as_str().unwrap_or("");
    let claimed_kid = sig_info["key_id"].as_str().unwrap_or("");
    let recomputed = key_id_from_public_pem(pub_pem).map_err(|e| PersonalError::business("MTX-KEY-ID-MISMATCH", format!("invalid signer public key PEM: {e}")))?;
    if recomputed != claimed_kid {
        return Err(PersonalError::business("MTX-KEY-ID-MISMATCH", "signature key_id does not match public key fingerprint"));
    }
    let sig_path = sig_info["detached_signature_path"].as_str().unwrap_or("signatures/manifest.sig");
    let sig_bytes = files.get(sig_path).ok_or_else(|| PersonalError::business("MTX-SIGNATURE-INVALID", "detached signature file missing"))?;
    if !verify_manifest_signature(pub_pem, &manifest, sig_bytes) {
        return Err(PersonalError::business("MTX-SIGNATURE-INVALID", "Ed25519 signature verification over JCS(manifest) failed"));
    }
    Ok((claimed_kid.to_string(), pub_pem.to_string()))
}

pub fn canonical_package_sha(files: &BTreeMap<String, Vec<u8>>) -> LocalResult<String> {
    let manifest: Value = files
        .get("mtrace-manifest.json")
        .ok_or_else(|| PersonalError::invalid_params("package missing mtrace-manifest.json"))
        .and_then(|b| serde_json::from_slice(b).map_err(|e| PersonalError::invalid_params(format!("manifest parse failed: {e}"))))?;
    let digest_input = json!({"package_id": manifest["package_id"], "files": manifest["files"]});
    let jcs = memtrace_core::hash::jcs_bytes(&digest_input).map_err(PersonalError::from)?;
    Ok(sha_tag(&jcs))
}
