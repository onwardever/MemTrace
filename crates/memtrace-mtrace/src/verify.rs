use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use memtrace_core::domain::{
    cross_record_slot_and_history_codes, validate_record_domain_codes, valid_member_path, DomainContext,
};
use memtrace_core::hash::{sha256_hex, sha_tag};
use memtrace_core::policy::import_trust_gate;
use memtrace_core::schemas::SchemaRegistry;
use memtrace_core::signing::{key_id_from_public_pem, verify_manifest_signature};
use memtrace_store::embed::EmbeddingProfile;
use memtrace_store::StoreError;

use crate::{MResult};

pub const SUPPORTED_REQUIRED_FEATURES: &[&str] = &[];

#[derive(Debug, Clone, Default)]
pub struct TrustPolicy {
    pub pinned_keys: Vec<String>,
    pub allow_unsigned: bool,
}

#[derive(Debug, Clone)]
pub struct VerifiedPackage {
    pub manifest: Value,
    pub records: Vec<Value>,
    pub blobs: HashMap<String, Vec<u8>>,
    pub files: BTreeMap<String, Vec<u8>>,
}

pub fn verify_package_files(files: BTreeMap<String, Vec<u8>>, trust: &TrustPolicy) -> MResult<VerifiedPackage> {
    let manifest_raw = files.get("mtrace-manifest.json")
        .ok_or_else(|| StoreError::invalid_params("package missing mtrace-manifest.json"))?;
    let manifest = memtrace_core::hash::parse_strict_json(
        std::str::from_utf8(manifest_raw).map_err(|_| StoreError::invalid_params("manifest must be UTF-8"))?,
    ).map_err(|e| StoreError::invalid_params(format!("manifest strict JSON parse failed: {e}")))?;

    let reg = SchemaRegistry::global();
    let m_errs = reg.validate_manifest(&manifest).map_err(StoreError::from)?;
    if !m_errs.is_empty() {
        return Err(StoreError::invalid_params(format!("manifest schema validation failed: {}", m_errs.join("; "))));
    }

    for feat in manifest.get("required_features").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if !SUPPORTED_REQUIRED_FEATURES.contains(&feat) {
            return Err(StoreError::business("MTX-PKG-REQUIRED-FEATURE", format!("unsupported required feature '{feat}'")));
        }
    }

    // File list integrity.
    let mut manifest_paths = BTreeSet::new();
    for f in manifest["files"].as_array().into_iter().flatten() {
        let rel = f["path"].as_str().unwrap_or("");
        if !valid_member_path(rel) {
            return Err(StoreError::business("MT-PKG-PATH-001", format!("manifest file path '{rel}' violates MT-PKG-PATH-001")));
        }
        if !manifest_paths.insert(rel.to_string()) {
            return Err(StoreError::invalid_params(format!("duplicate manifest file path '{rel}'")));
        }
        let bytes = files.get(rel).ok_or_else(|| StoreError::business("MTX-PKG-MISSING-FILE", format!("manifest file '{rel}' missing from package")))?;
        if bytes.len() as u64 != f["uncompressed_bytes"].as_u64().unwrap_or(u64::MAX) {
            return Err(StoreError::invalid_params(format!("file size mismatch for '{rel}'")));
        }
        if sha_tag(bytes) != f["sha256"].as_str().unwrap_or("") {
            return Err(StoreError::invalid_params(format!("SHA-256 mismatch for '{rel}'")));
        }
        if rel.starts_with("records/") && rel.ends_with(".jsonl") {
            let text = std::str::from_utf8(bytes).map_err(|_| StoreError::invalid_params(format!("JSONL file '{rel}' is not UTF-8")))?;
            let cnt = text.lines().filter(|l| !l.trim().is_empty()).count() as u64;
            if Some(cnt) != f["row_count"].as_u64() {
                return Err(StoreError::invalid_params(format!("row_count mismatch for '{rel}': expected {:?}, actual {cnt}", f["row_count"])));
            }
        }
    }

    // checksums.sha256 over actual manifest disk bytes and tracked files.
    let cs_bytes = files.get("checksums.sha256")
        .ok_or_else(|| StoreError::invalid_params("package missing checksums.sha256"))?;
    let cs_text = std::str::from_utf8(cs_bytes).map_err(|_| StoreError::invalid_params("checksums.sha256 must be UTF-8"))?;
    let mut cs_map = HashMap::new();
    for ln in cs_text.lines() {
        if ln.trim().is_empty() {
            continue;
        }
        let (h, rel) = ln.split_once("  ").ok_or_else(|| StoreError::invalid_params("malformed checksums.sha256 line"))?;
        cs_map.insert(rel.to_string(), h.to_string());
    }
    let mut expected_cs: BTreeSet<String> = manifest_paths.iter().cloned().collect();
    expected_cs.insert("mtrace-manifest.json".into());
    let got_cs: BTreeSet<String> = cs_map.keys().cloned().collect();
    if expected_cs != got_cs {
        return Err(StoreError::invalid_params("checksums.sha256 file list does not match manifest tracked files"));
    }
    for (rel, expected_hex) in &cs_map {
        let actual_hex = sha256_hex(&files[rel.as_str()]);
        if &actual_hex != expected_hex {
            return Err(StoreError::invalid_params(format!("checksums.sha256 mismatch on '{rel}'")));
        }
    }

    // Signature and trust gate.
    let sig_info = &manifest["integrity"]["signature"];
    let sig_type = sig_info["type"].as_str().unwrap_or("none");
    match sig_type {
        "none" => {
            let (ok, code) = import_trust_gate("none", None, &trust.pinned_keys, trust.allow_unsigned);
            if !ok {
                return Err(StoreError::business(code, "unsigned .mtrace package rejected by default trust policy"));
            }
        }
        "ed25519" => {
            let pub_pem = sig_info["public_key_pem"].as_str().unwrap_or("");
            let claimed_kid = sig_info["key_id"].as_str().unwrap_or("");
            let recomputed_kid = key_id_from_public_pem(pub_pem).map_err(|e| StoreError::invalid_params(e.to_string()))?;
            if recomputed_kid != claimed_kid {
                return Err(StoreError::business("MTX-KEY-ID-MISMATCH", "signature key_id does not match SPKI public key fingerprint"));
            }
            let (ok, code) = import_trust_gate("ed25519", Some(claimed_kid), &trust.pinned_keys, false);
            if !ok {
                return Err(StoreError::business(code, "signer key_id is not in caller pinned trust keys"));
            }
            let sig_path = sig_info["detached_signature_path"].as_str().unwrap_or("signatures/manifest.sig");
            let sig_bytes = files.get(sig_path).ok_or_else(|| StoreError::invalid_params("detached signature file missing"))?;
            if !verify_manifest_signature(pub_pem, &manifest, sig_bytes) {
                return Err(StoreError::business("MTX-SIGNATURE-INVALID", "Ed25519 signature verification over JCS(manifest) failed"));
            }
        }
        other => {
            return Err(StoreError::business("MTX-SIGNATURE-UNSUPPORTED", format!("signature type '{other}' not supported by native v1 verifier (use ed25519 or cosign at OCI layer)")));
        }
    }

    // Records schema + domain validation.
    let mut records = Vec::new();
    let mut paths_sorted: Vec<String> = manifest_paths.iter().cloned().collect();
    paths_sorted.sort();
    for rel in &paths_sorted {
        if rel.starts_with("records/") && rel.ends_with(".jsonl") {
            let text = std::str::from_utf8(&files[rel.as_str()]).unwrap_or("");
            for (line_idx, ln) in text.lines().enumerate() {
                if ln.trim().is_empty() {
                    continue;
                }
                let rec: Value = serde_json::from_str(ln)
                    .map_err(|e| StoreError::invalid_params(format!("invalid JSON on {rel}:{line_idx}: {e}")))?;
                let se = reg.validate_record_by_type(&rec).map_err(StoreError::from)?;
                if !se.is_empty() {
                    return Err(StoreError::invalid_params(format!("record schema error in {rel} line {}: {}", line_idx + 1, se.join("; "))));
                }
                records.push(rec);
            }
        }
    }

    let mut blobs = HashMap::new();
    for (k, v) in &files {
        if k.starts_with("blobs/sha256/") {
            blobs.insert(k.clone(), v.clone());
        }
    }
    let ctx = DomainContext { blobs, ..DomainContext::from_records(&records) };
    for rec in &records {
        let de = validate_record_domain_codes(rec, &ctx);
        if !de.is_empty() {
            return Err(StoreError::business("MTX-DOMAIN-CHECK", format!("record domain errors {}: {}", rec.get("record_type").map(|v| v.to_string()).unwrap_or_default(), de.join(","))));
        }
    }
    let cross_codes = cross_record_slot_and_history_codes(&records);
    if !cross_codes.is_empty() {
        return Err(StoreError::business("MTX-DOMAIN-CHECK", format!("cross-record domain errors: {}", cross_codes.join(","))));
    }

    // Embedding fingerprint self-consistency.
    for m in manifest["embedding_models"].as_array().into_iter().flatten() {
        let prof: EmbeddingProfile = serde_json::from_value(m.clone())
            .map_err(|e| StoreError::invalid_params(format!("embedding model descriptor invalid: {e}")))?;
        if prof.computed_fingerprint().map_err(|e| StoreError::invalid_params(e.to_string()))? != m["fingerprint_sha256"].as_str().unwrap_or("") {
            return Err(StoreError::business("MTX-EMB-FINGERPRINT", "embedding model fingerprint_sha256 does not match descriptor fields"));
        }
    }

    Ok(VerifiedPackage {
        manifest,
        records,
        blobs: ctx.blobs,
        files,
    })
}
