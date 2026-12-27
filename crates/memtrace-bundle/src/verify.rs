use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::Value;

use memtrace_core::domain::{
    cross_record_slot_and_history_codes, validate_record_domain_codes, valid_member_path, DomainContext,
};
use memtrace_core::hash::{sha256_hex, sha_tag};
use memtrace_core::policy::import_trust_gate;
use memtrace_core::schemas::SchemaRegistry;
use memtrace_core::signing::{key_id_from_public_pem, verify_manifest_signature};
use memtrace_core::embed::EmbeddingProfile;
use crate::{PackError, PResult};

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
    pub files: std::sync::Arc<BTreeMap<String, Vec<u8>>>,
}

fn verify_manifest_integrity_and_trust(files: &BTreeMap<String, Vec<u8>>, trust: &TrustPolicy) -> PResult<(Value, BTreeSet<String>)> {
    let manifest_raw = files.get("mtrace-manifest.json")
        .ok_or_else(|| PackError::invalid_params("package missing mtrace-manifest.json"))?;
    let manifest = memtrace_core::hash::parse_strict_json(
        std::str::from_utf8(manifest_raw).map_err(|_| PackError::invalid_params("manifest must be UTF-8"))?,
    ).map_err(|e| PackError::invalid_params(format!("manifest strict JSON parse failed: {e}")))?;

    let reg = SchemaRegistry::global();
    let m_errs = reg.validate_manifest(&manifest).map_err(PackError::from)?;
    if !m_errs.is_empty() {
        return Err(PackError::invalid_params(format!("manifest schema validation failed: {}", m_errs.join("; "))));
    }

    for feat in manifest.get("required_features").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if !SUPPORTED_REQUIRED_FEATURES.contains(&feat) {
            return Err(PackError::business("MTX-PKG-REQUIRED-FEATURE", format!("unsupported required feature '{feat}'")));
        }
    }

    // File list integrity.
    let mut manifest_paths = BTreeSet::new();
    for f in manifest["files"].as_array().into_iter().flatten() {
        let rel = f["path"].as_str().unwrap_or("");
        if !valid_member_path(rel) {
            return Err(PackError::business("MT-PKG-PATH-001", format!("manifest file path '{rel}' violates MT-PKG-PATH-001")));
        }
        if !manifest_paths.insert(rel.to_string()) {
            return Err(PackError::invalid_params(format!("duplicate manifest file path '{rel}'")));
        }
        let bytes = files.get(rel).ok_or_else(|| PackError::business("MTX-PKG-MISSING-FILE", format!("manifest file '{rel}' missing from package")))?;
        if bytes.len() as u64 != f["uncompressed_bytes"].as_u64().unwrap_or(u64::MAX) {
            return Err(PackError::invalid_params(format!("file size mismatch for '{rel}'")));
        }
        if sha_tag(bytes) != f["sha256"].as_str().unwrap_or("") {
            return Err(PackError::invalid_params(format!("SHA-256 mismatch for '{rel}'")));
        }
        if rel.starts_with("records/") && rel.ends_with(".jsonl") {
            let text = std::str::from_utf8(bytes).map_err(|_| PackError::invalid_params(format!("JSONL file '{rel}' is not UTF-8")))?;
            let cnt = text.lines().filter(|l| !l.trim().is_empty()).count() as u64;
            if Some(cnt) != f["row_count"].as_u64() {
                return Err(PackError::invalid_params(format!("row_count mismatch for '{rel}': expected {:?}, actual {cnt}", f["row_count"])));
            }
        }
    }

    // checksums.sha256 over actual manifest disk bytes and tracked files.
    let cs_bytes = files.get("checksums.sha256")
        .ok_or_else(|| PackError::invalid_params("package missing checksums.sha256"))?;
    let cs_text = std::str::from_utf8(cs_bytes).map_err(|_| PackError::invalid_params("checksums.sha256 must be UTF-8"))?;
    let mut cs_map = HashMap::new();
    for ln in cs_text.lines() {
        if ln.trim().is_empty() {
            continue;
        }
        let (h, rel) = ln.split_once("  ").ok_or_else(|| PackError::invalid_params("malformed checksums.sha256 line"))?;
        cs_map.insert(rel.to_string(), h.to_string());
    }
    let mut expected_cs: BTreeSet<String> = manifest_paths.iter().cloned().collect();
    expected_cs.insert("mtrace-manifest.json".into());
    let got_cs: BTreeSet<String> = cs_map.keys().cloned().collect();
    if expected_cs != got_cs {
        return Err(PackError::invalid_params("checksums.sha256 file list does not match manifest tracked files"));
    }
    for (rel, expected_hex) in &cs_map {
        let actual_hex = sha256_hex(&files[rel.as_str()]);
        if &actual_hex != expected_hex {
            return Err(PackError::invalid_params(format!("checksums.sha256 mismatch on '{rel}'")));
        }
    }

    // Signature and trust gate.
    let sig_info = &manifest["integrity"]["signature"];
    let sig_type = sig_info["type"].as_str().unwrap_or("none");
    match sig_type {
        "none" => {
            let (ok, code) = import_trust_gate("none", None, &trust.pinned_keys, trust.allow_unsigned);
            if !ok {
                return Err(PackError::business(code, "unsigned .mtrace package rejected by default trust policy"));
            }
        }
        "ed25519" => {
            let pub_pem = sig_info["public_key_pem"].as_str().unwrap_or("");
            let claimed_kid = sig_info["key_id"].as_str().unwrap_or("");
            let recomputed_kid = key_id_from_public_pem(pub_pem).map_err(|e| PackError::invalid_params(e.to_string()))?;
            if recomputed_kid != claimed_kid {
                return Err(PackError::business("MTX-KEY-ID-MISMATCH", "signature key_id does not match SPKI public key fingerprint"));
            }
            let (ok, code) = import_trust_gate("ed25519", Some(claimed_kid), &trust.pinned_keys, false);
            if !ok {
                return Err(PackError::business(code, "signer key_id is not in caller pinned trust keys"));
            }
            let sig_path = sig_info["detached_signature_path"].as_str().unwrap_or("signatures/manifest.sig");
            let sig_bytes = files.get(sig_path).ok_or_else(|| PackError::invalid_params("detached signature file missing"))?;
            if !verify_manifest_signature(pub_pem, &manifest, sig_bytes) {
                return Err(PackError::business("MTX-SIGNATURE-INVALID", "Ed25519 signature verification over JCS(manifest) failed"));
            }
        }
        other => {
            return Err(PackError::business("MTX-SIGNATURE-UNSUPPORTED", format!("signature type '{other}' not supported by native v1 verifier (use ed25519 or cosign at OCI layer)")));
        }
    }
    Ok((manifest, manifest_paths))
}

pub fn verify_package_files(files: BTreeMap<String, Vec<u8>>, trust: &TrustPolicy) -> PResult<VerifiedPackage> {
    verify_package_files_arc(std::sync::Arc::new(files), trust)
}

pub fn verify_package_files_arc(files: std::sync::Arc<BTreeMap<String, Vec<u8>>>, trust: &TrustPolicy) -> PResult<VerifiedPackage> {
    let (manifest, manifest_paths) = verify_manifest_integrity_and_trust(files.as_ref(), trust)?;
    let reg = SchemaRegistry::global();

    // Records schema + domain validation.
    let mut records = Vec::new();
    let mut paths_sorted: Vec<String> = manifest_paths.iter().cloned().collect();
    paths_sorted.sort();
    for rel in &paths_sorted {
        if rel.starts_with("records/") && rel.ends_with(".jsonl") {
            let text = std::str::from_utf8(files[rel.as_str()].as_slice()).unwrap_or("");
            for (line_idx, ln) in text.lines().enumerate() {
                if ln.trim().is_empty() {
                    continue;
                }
                let rec: Value = serde_json::from_str(ln)
                    .map_err(|e| PackError::invalid_params(format!("invalid JSON on {rel}:{line_idx}: {e}")))?;
                let se = reg.validate_record_by_type(&rec).map_err(PackError::from)?;
                if !se.is_empty() {
                    return Err(PackError::invalid_params(format!("record schema error in {rel} line {}: {}", line_idx + 1, se.join("; "))));
                }
                records.push(rec);
            }
        }
    }

    let mut blobs = HashMap::new();
    for (k, v) in files.iter() {
        if k.starts_with("blobs/sha256/") {
            blobs.insert(k.clone(), v.clone());
        }
    }
    let ctx = DomainContext { blobs, ..DomainContext::from_records(&records) };
    for rec in &records {
        let de = validate_record_domain_codes(rec, &ctx);
        if !de.is_empty() {
            return Err(PackError::business("MTX-DOMAIN-CHECK", format!("record domain errors {}: {}", rec.get("record_type").map(|v| v.to_string()).unwrap_or_default(), de.join(","))));
        }
    }
    let cross_codes = cross_record_slot_and_history_codes(&records);
    if !cross_codes.is_empty() {
        return Err(PackError::business("MTX-DOMAIN-CHECK", format!("cross-record domain errors: {}", cross_codes.join(","))));
    }

    // Embedding fingerprint self-consistency.
    for m in manifest["embedding_models"].as_array().into_iter().flatten() {
        let prof: EmbeddingProfile = serde_json::from_value(m.clone())
            .map_err(|e| PackError::invalid_params(format!("embedding model descriptor invalid: {e}")))?;
        if prof.computed_fingerprint().map_err(|e| PackError::invalid_params(e.to_string()))? != m["fingerprint_sha256"].as_str().unwrap_or("") {
            return Err(PackError::business("MTX-EMB-FINGERPRINT", "embedding model fingerprint_sha256 does not match descriptor fields"));
        }
    }

    Ok(VerifiedPackage {
        manifest,
        records,
        blobs: ctx.blobs,
        files,
    })
}


/// Low-memory equivalent verifier for large `.mtrace` packages.
///
/// Performs the exact same manifest schema, file sha256/size/row_count, checksums.sha256, signature and
/// trust gate checks as `verify_package_files`, then validates every record against the same
/// `SchemaRegistry::validate_record_by_type` and `domain.rs` functions in a streaming two-pass fashion:
/// - Pass 1 parses one JSONL row at a time for Schema validation and builds a compact DomainContext
///   projection containing ONLY the fields read by `validate_record_domain_codes` (verified by
///   differential tests), plus slot/history cross-record accumulators.
/// - Pass 2 re-reads rows one at a time for `validate_record_domain_codes` without retaining a full
///   `Vec<Value>` record tree in memory.
///
/// Returns the parsed `manifest` and releases all per-row Values on return.
pub fn verify_package_files_low_memory(files: &BTreeMap<String, Vec<u8>>, trust: &TrustPolicy) -> PResult<Value> {
    let (manifest, manifest_paths) = verify_manifest_integrity_and_trust(files, trust)?;

    let mut blobs = HashMap::new();
    for (k, v) in files {
        if k.starts_with("blobs/sha256/") {
            blobs.insert(k.clone(), v.clone());
        }
    }
    let mut ctx = DomainContext {
        preds: HashMap::new(),
        ents: HashMap::new(),
        revs: HashMap::new(),
        eps: HashMap::new(),
        branches: HashMap::new(),
        commits: HashMap::new(),
        blobs,
    };

    let mut paths_sorted: Vec<String> = manifest_paths.iter().cloned().collect();
    paths_sorted.sort();

    let reg = SchemaRegistry::global();
    let mut slot_meta: HashMap<String, HashSet<(String, String, String)>> = HashMap::new();
    let mut history_groups: HashMap<(String, String), Vec<(i64, i64)>> = HashMap::new();

    // Pass 1: per-row Schema validation + compact projection + cross accumulators.
    for rel in &paths_sorted {
        if !(rel.starts_with("records/") && rel.ends_with(".jsonl")) {
            continue;
        }
        let text = std::str::from_utf8(files[rel.as_str()].as_slice()).map_err(|_| PackError::invalid_params(format!("JSONL file '{rel}' is not UTF-8")))?;
        for (line_idx, ln) in text.lines().enumerate() {
            if ln.trim().is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(ln)
                .map_err(|e| PackError::invalid_params(format!("invalid JSON on {rel}:{}: {e}", line_idx + 1)))?;
            let se = reg.validate_record_by_type(&rec).map_err(PackError::from)?;
            if !se.is_empty() {
                return Err(PackError::invalid_params(format!("record schema error in {rel} line {}: {}", line_idx + 1, se.join("; "))));
            }

            let rt = rec.get("record_type").and_then(Value::as_str).unwrap_or("");
            match rt {
                "predicate_def" => {
                    let id = rec.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    ctx.preds.insert(id, serde_json::json!({
                        "cardinality": rec.get("cardinality").cloned().unwrap_or(Value::Null),
                        "value_type": rec.get("value_type").cloned().unwrap_or(Value::Null),
                    }));
                }
                "entity" => {
                    let id = rec.get("entity_id").and_then(Value::as_str).unwrap_or("").to_string();
                    ctx.ents.insert(id, Value::Bool(true));
                }
                "assertion_revision" => {
                    let id = rec.get("revision_id").and_then(Value::as_str).unwrap_or("").to_string();
                    ctx.revs.insert(id, serde_json::json!({"assertion_id": rec.get("assertion_id").cloned().unwrap_or(Value::Null)}));
                    if let Some(slot) = rec.get("slot_id").and_then(Value::as_str) {
                        let meta = (
                            rec.get("subject_entity_id").and_then(Value::as_str).unwrap_or("").to_string(),
                            rec.get("predicate_id").and_then(Value::as_str).unwrap_or("").to_string(),
                            rec.get("scope_hash").and_then(Value::as_str).unwrap_or("").to_string(),
                        );
                        slot_meta.entry(slot.to_string()).or_default().insert(meta);
                    }
                }
                "episode" => {
                    let id = rec.get("episode_id").and_then(Value::as_str).unwrap_or("").to_string();
                    ctx.eps.insert(id, serde_json::json!({
                        "erased_at": rec.get("erased_at").cloned().unwrap_or(Value::Null),
                        "content": rec.get("content").cloned().unwrap_or(Value::Null),
                    }));
                }
                "commit" => {
                    let id = rec.get("commit_id").and_then(Value::as_str).unwrap_or("").to_string();
                    ctx.commits.insert(id, serde_json::json!({
                        "branch_id": rec.get("branch_id").cloned().unwrap_or(Value::Null),
                        "local_seq": rec.get("local_seq").cloned().unwrap_or(Value::Null),
                    }));
                }
                "branch_history_entry" => {
                    let key = (
                        rec.get("branch_id").and_then(Value::as_str).unwrap_or("").to_string(),
                        rec.get("assertion_id").and_then(Value::as_str).unwrap_or("").to_string(),
                    );
                    let lf = rec.get("local_seq_from").and_then(Value::as_i64).unwrap_or(0);
                    let lt = rec.get("local_seq_to").and_then(Value::as_i64).unwrap_or(i64::MAX);
                    history_groups.entry(key).or_default().push((lf, lt));
                }
                _ => {}
            }
        }
    }

    // Cross-record slot & history checks (same formulas as domain::cross_record_slot_and_history_codes).
    let mut cross_codes: BTreeSet<String> = BTreeSet::new();
    if slot_meta.values().any(|s| s.len() != 1) {
        cross_codes.insert("MT-SLOT-CONSISTENCY-001".to_string());
    }
    for items in history_groups.values_mut() {
        items.sort_by_key(|x| x.0);
        for pair in items.windows(2) {
            if pair[0].1 > pair[1].0 {
                cross_codes.insert("MT-TX-INT-001".to_string());
            }
        }
    }
    drop(slot_meta);
    drop(history_groups);

    // Pass 2: streaming per-record domain validation against the compact context.
    for rel in &paths_sorted {
        if !(rel.starts_with("records/") && rel.ends_with(".jsonl")) {
            continue;
        }
        let text = std::str::from_utf8(files[rel.as_str()].as_slice()).map_err(|_| PackError::invalid_params(format!("JSONL file '{rel}' is not UTF-8")))?;
        for (line_idx, ln) in text.lines().enumerate() {
            if ln.trim().is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(ln)
                .map_err(|e| PackError::invalid_params(format!("invalid JSON on {rel}:{}: {e}", line_idx + 1)))?;
            let de = validate_record_domain_codes(&rec, &ctx);
            if !de.is_empty() {
                return Err(PackError::business("MTX-DOMAIN-CHECK", format!("record domain errors {}: {}", rec.get("record_type").map(|v| v.to_string()).unwrap_or_default(), de.join(","))));
            }
        }
    }
    drop(ctx);

    if !cross_codes.is_empty() {
        let codes: Vec<String> = cross_codes.into_iter().collect();
        return Err(PackError::business("MTX-DOMAIN-CHECK", format!("cross-record domain errors: {}", codes.join(","))));
    }

    // Embedding fingerprint self-consistency (identical to verify_package_files).
    for m in manifest["embedding_models"].as_array().into_iter().flatten() {
        let prof: EmbeddingProfile = serde_json::from_value(m.clone())
            .map_err(|e| PackError::invalid_params(format!("embedding model descriptor invalid: {e}")))?;
        if prof.computed_fingerprint().map_err(|e| PackError::invalid_params(e.to_string()))? != m["fingerprint_sha256"].as_str().unwrap_or("") {
            return Err(PackError::business("MTX-EMB-FINGERPRINT", "embedding model fingerprint_sha256 does not match descriptor fields"));
        }
    }

    Ok(manifest)
}
