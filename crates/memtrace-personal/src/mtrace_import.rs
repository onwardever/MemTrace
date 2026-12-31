use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::hash::{jcs_bytes, sha256_hex, sha_tag, scope_hash};
use memtrace_core::procedure::normalize_procedure_activation;
use memtrace_core::types::ScopeName;
use memtrace_core::signing::key_id_from_public_pem;

use memtrace_bundle::archive::{
    decompress_zstd_bounded, is_age_encrypted, is_zstd, read_dir_package, read_tar_bytes, write_dir_package,
    valid_package_member_path, DEFAULT_MAX_FILES, DEFAULT_MAX_LINE_BYTES, DEFAULT_MAX_SINGLE_BYTES, DEFAULT_MAX_TOTAL_BYTES,
};
use memtrace_bundle::crypto::{age_decrypt_identities, age_decrypt_passphrase};
use memtrace_bundle::parquet_io::{for_each_vector_row_in_file, VectorRow};
use memtrace_bundle::verify::{verify_package_files_low_memory, TrustPolicy};

use crate::auth::PersonalAuth;
use crate::db::{
    append_audit, append_branch_event, commit_on_branch, meta_get, meta_set, now_micros, parse_dt,
    remove_search_doc, to_micros_str, upsert_search_doc, DbPaths,
};
use crate::embed::floats_to_le_blob;
use crate::engine::{fact_text_repr, PersonalEngine};
use crate::error::{LocalResult, PersonalError};
use crate::mtrace_export::{
    active_profile_from_conn, clean_principal_ref, map_episode_sensitivity, normalize_rule_json,
    normalize_stats_json, write_file_atomic,
};
use crate::transfer_keys::{
    add_trusted_signer, canonical_package_sha, list_trusted_signers, normalize_blob_hex,
    verify_detached_signature_crypto, write_local_blob,
};

#[derive(Debug, Clone, Default)]
pub struct UnpackOptions {
    pub passphrase: Option<String>,
    pub identities: Vec<String>,
}

fn enforce_jsonl_line_limits(files: &BTreeMap<String, Vec<u8>>) -> LocalResult<()> {
    for (rel, bytes) in files {
        if rel.starts_with("records/") && rel.ends_with(".jsonl") {
            let text = std::str::from_utf8(bytes).map_err(|_| PersonalError::invalid_params(format!("JSONL file '{rel}' must be UTF-8")))?;
            for (i, line) in text.split('\n').enumerate() {
                let l = line.strip_suffix('\r').unwrap_or(line);
                if l.len() > DEFAULT_MAX_LINE_BYTES {
                    return Err(PersonalError::business("MTX-PKG-SIZE", format!("JSONL line too long ({len} bytes) on {rel}:{}", i + 1, len = l.len())));
                }
            }
        }
    }
    Ok(())
}

pub fn unpack_package_bytes(raw: &[u8], opts: &UnpackOptions) -> LocalResult<BTreeMap<String, Vec<u8>>> {
    let mut cur: std::borrow::Cow<'_, [u8]> = std::borrow::Cow::Borrowed(raw);
    for _ in 0..6 {
        if is_age_encrypted(&cur) {
            let plain = if let Some(p) = opts.passphrase.as_deref().filter(|p| !p.is_empty()) {
                age_decrypt_passphrase(&cur, p).map_err(PersonalError::from)?
            } else if !opts.identities.is_empty() {
                age_decrypt_identities(&cur, &opts.identities).map_err(PersonalError::from)?
            } else {
                return Err(PersonalError::business("MTX-DECRYPT-KEY-REQUIRED", "package is age-encrypted; provide age passphrase or identity"));
            };
            cur = std::borrow::Cow::Owned(plain);
            continue;
        }
        if is_zstd(&cur) {
            let plain = decompress_zstd_bounded(&cur, DEFAULT_MAX_TOTAL_BYTES).map_err(PersonalError::from)?;
            cur = std::borrow::Cow::Owned(plain);
            continue;
        }
        break;
    }
    let files = read_tar_bytes(&cur).map_err(PersonalError::from)?;
    enforce_jsonl_line_limits(&files)?;
    Ok(files)
}

pub fn load_package_files_from_path(path: &Path, opts: &UnpackOptions) -> LocalResult<BTreeMap<String, Vec<u8>>> {
    if path.is_dir() {
        let mpath = path.join("mtrace-manifest.json");
        let mbytes = std::fs::read(&mpath).map_err(|e| PersonalError::invalid_params(format!("cannot read manifest in directory {}: {e}", path.display())))?;
        let files = read_dir_package(path, &mbytes).map_err(PersonalError::from)?;
        enforce_jsonl_line_limits(&files)?;
        return Ok(files);
    }
    let meta = std::fs::metadata(path).map_err(|e| PersonalError::invalid_params(format!("cannot stat package {}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(PersonalError::invalid_params(format!("package path {} is not a regular file", path.display())));
    }
    if meta.len() > DEFAULT_MAX_SINGLE_BYTES {
        return Err(PersonalError::business("MTX-PKG-SIZE", format!("package file exceeds max single archive size ({DEFAULT_MAX_SINGLE_BYTES} bytes)")));
    }
    let raw = std::fs::read(path).map_err(|e| PersonalError::invalid_params(format!("cannot read package {}: {e}", path.display())))?;
    unpack_package_bytes(&raw, opts)
}

pub fn resolve_file_url_or_path(s: &str) -> LocalResult<PathBuf> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(PersonalError::invalid_params("empty package path / upload_url"));
    }
    if trimmed.starts_with("file://") {
        let url = reqwest::Url::parse(trimmed).map_err(|e| PersonalError::invalid_params(format!("invalid file:// URL '{trimmed}': {e}")))?;
        return url.to_file_path().map_err(|_| PersonalError::invalid_params(format!("cannot convert file URL to local path: {trimmed}")));
    }
    if trimmed.contains("://") {
        return Err(PersonalError::invalid_params(format!("only file:// URLs or local filesystem paths are supported by MemTrace Personal (got '{trimmed}')")));
    }
    Ok(PathBuf::from(trimmed))
}

pub fn staging_dir_for(paths: &DbPaths, plan_id: Uuid) -> PathBuf {
    paths.root.join("import_staging").join(plan_id.to_string())
}

fn staging_digest_of(files: &BTreeMap<String, Vec<u8>>) -> LocalResult<String> {
    let mut digests = BTreeMap::new();
    for (rel, bytes) in files {
        digests.insert(rel.clone(), sha256_hex(bytes));
    }
    let v = serde_json::to_value(digests).map_err(|e| PersonalError::internal(e.to_string()))?;
    let jcs = jcs_bytes(&v).map_err(PersonalError::from)?;
    Ok(sha_tag(&jcs))
}

fn collect_staging_dir_files(dir: &Path, base: &Path, out: &mut BTreeMap<String, Vec<u8>>, total: &mut u64) -> LocalResult<()> {
    let entries = std::fs::read_dir(dir).map_err(|e| PersonalError::business("MTX-IMPORT-PLAN-EXPIRED", format!("staging dir unreadable {}: {e}", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| PersonalError::internal(e.to_string()))?;
        let ft = entry.file_type().map_err(|e| PersonalError::internal(e.to_string()))?;
        let p = entry.path();
        if ft.is_symlink() {
            return Err(PersonalError::business("MTX-PKG-TAR-UNSAFE", format!("symlink in staging rejected: {}", p.display())));
        }
        if ft.is_dir() {
            collect_staging_dir_files(&p, base, out, total)?;
        } else if ft.is_file() {
            let rel = p.strip_prefix(base).map_err(|e| PersonalError::internal(e.to_string()))?.to_string_lossy().replace('\\', "/");
            if !valid_package_member_path(&rel) {
                return Err(PersonalError::business("MT-PKG-PATH-001", format!("unsafe staging file path '{rel}'")));
            }
            if out.contains_key(&rel) {
                return Err(PersonalError::invalid_params(format!("duplicate staging path '{rel}'")));
            }
            let meta = std::fs::metadata(&p).map_err(|e| PersonalError::internal(e.to_string()))?;
            if meta.len() > DEFAULT_MAX_SINGLE_BYTES {
                return Err(PersonalError::business("MTX-PKG-SIZE", format!("staging file {rel} exceeds single file cap")));
            }
            *total += meta.len();
            if *total > DEFAULT_MAX_TOTAL_BYTES {
                return Err(PersonalError::business("MTX-PKG-SIZE", "staging total bytes exceed budget"));
            }
            let bytes = std::fs::read(&p).map_err(|e| PersonalError::internal(e.to_string()))?;
            out.insert(rel, bytes);
            if out.len() > DEFAULT_MAX_FILES {
                return Err(PersonalError::business("MTX-PKG-SIZE", "too many staging files"));
            }
        }
    }
    Ok(())
}

fn read_staging_files(dir: &Path) -> LocalResult<BTreeMap<String, Vec<u8>>> {
    if !dir.is_dir() {
        return Err(PersonalError::business("MTX-IMPORT-PLAN-EXPIRED", format!("staging directory {} no longer exists; rerun import_plan", dir.display())));
    }
    let mut out = BTreeMap::new();
    let mut total = 0u64;
    collect_staging_dir_files(dir, dir, &mut out, &mut total)?;
    enforce_jsonl_line_limits(&out)?;
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct ImportPlanOptions {
    pub conflict_policy: String,
    pub target_space_id: Option<Uuid>,
    pub target_branch_id: Option<Uuid>,
    pub passphrase: Option<String>,
    pub identities: Vec<String>,
    pub trusted_key_ids: Vec<String>,
    pub trusted_public_keys_pem: Vec<String>,
    pub allow_unsigned: bool,
    pub remember_signer: bool,
    pub fail_on_conflict: bool,
}

impl Default for ImportPlanOptions {
    fn default() -> Self {
        Self {
            conflict_policy: "into_new_space".into(),
            target_space_id: None,
            target_branch_id: None,
            passphrase: None,
            identities: Vec::new(),
            trusted_key_ids: Vec::new(),
            trusted_public_keys_pem: Vec::new(),
            allow_unsigned: false,
            remember_signer: false,
            fail_on_conflict: false,
        }
    }
}

fn build_trust_policy_from_opts(conn: &Connection, root: &Path, opts: &ImportPlanOptions) -> LocalResult<TrustPolicy> {
    let mut pinned = list_trusted_signers(conn)?;
    let self_pub = root.join("keys/ed25519-public.pem");
    if self_pub.is_file() {
        if let Ok(pem) = std::fs::read_to_string(&self_pub) {
            if let Ok(kid) = key_id_from_public_pem(&pem) {
                if !pinned.contains(&kid) {
                    pinned.push(kid);
                }
            }
        }
    }
    for k in &opts.trusted_key_ids {
        let t = k.trim();
        if !t.is_empty() && !pinned.contains(&t.to_string()) {
            pinned.push(t.to_string());
        }
    }
    for pem in &opts.trusted_public_keys_pem {
        let kid = key_id_from_public_pem(pem).map_err(|e| PersonalError::invalid_params(format!("invalid trusted_public_keys_pem: {e}")))?;
        if !pinned.contains(&kid) {
            pinned.push(kid);
        }
    }
    pinned.sort();
    pinned.dedup();
    Ok(TrustPolicy { pinned_keys: pinned, allow_unsigned: opts.allow_unsigned })
}

fn map_u(id_map: &BTreeMap<String, String>, s: &str) -> String {
    id_map.get(s).cloned().unwrap_or_else(|| s.to_string())
}

fn micros_of(s: &str) -> LocalResult<String> {
    Ok(to_micros_str(parse_dt(s)?))
}

fn micros_opt_val(v: &Value) -> LocalResult<Option<String>> {
    match v.as_str().filter(|s| !s.is_empty()) {
        Some(s) => Ok(Some(micros_of(s)?)),
        None => Ok(None),
    }
}

pub async fn plan_import_from_bytes(
    engine: &PersonalEngine,
    raw_bytes: &[u8],
    opts: &ImportPlanOptions,
    persona_transfer_authorized: bool,
) -> LocalResult<Value> {
    let unpack_opts = UnpackOptions { passphrase: opts.passphrase.clone(), identities: opts.identities.clone() };
    let files = unpack_package_bytes(raw_bytes, &unpack_opts)?;
    let pkg_bytes_sha = sha_tag(raw_bytes);
    plan_import_files_inner(engine, files, pkg_bytes_sha, opts, persona_transfer_authorized).await
}

pub async fn plan_import_from_path(
    engine: &PersonalEngine,
    path: &Path,
    opts: &ImportPlanOptions,
    persona_transfer_authorized: bool,
) -> LocalResult<Value> {
    let unpack_opts = UnpackOptions { passphrase: opts.passphrase.clone(), identities: opts.identities.clone() };
    let files = load_package_files_from_path(path, &unpack_opts)?;
    plan_import_files_inner(engine, files, String::new(), opts, persona_transfer_authorized).await
}

async fn plan_import_files_inner(
    engine: &PersonalEngine,
    files: BTreeMap<String, Vec<u8>>,
    package_bytes_sha: String,
    opts: &ImportPlanOptions,
    persona_transfer_authorized: bool,
) -> LocalResult<Value> {
    enforce_jsonl_line_limits(&files)?;
    let root = engine.root_dir().to_path_buf();
    let paths = DbPaths::from_root(&root);

    // Opportunistic cleanup of expired unexecuted plans and their staging dirs.
    let now = now_micros();
    let expired_ids: Vec<String> = engine.db().read(move |conn| {
        let mut stmt = conn.prepare("SELECT import_plan_id FROM import_plans WHERE status='planned' AND expires_at < ?1")?;
        let rows = stmt.query_map(params![now], |r| r.get::<_, String>(0))?;
        Ok(rows.flatten().collect())
    }).await.unwrap_or_default();
    if !expired_ids.is_empty() {
        let staging_root_c = paths.root.join("import_staging");
        engine.db().write(move |conn| {
            for id in &expired_ids {
                let _ = std::fs::remove_dir_all(staging_root_c.join(id));
                conn.execute("DELETE FROM import_plans WHERE import_plan_id=?1", params![id])?;
            }
            Ok(())
        }).await?;
    }

    let root_for_trust = root.clone();
    let opts_c = opts.clone();
    let trust = engine.db().read(move |conn| build_trust_policy_from_opts(conn, &root_for_trust, &opts_c)).await?;

    // Full streaming verification over package bytes (schema + domain closure + hashes + signature) without a Vec<Value> tree.
    let manifest = match verify_package_files_low_memory(&files, &trust) {
        Ok(m) => m,
        Err(e) => {
            if e.code == "POLICY_SIGNER_NOT_TRUSTED" {
                // Distinguish genuine signature from unknown key vs forged/tampered signature.
                verify_detached_signature_crypto(&files)?;
                let (kid, pem) = verify_detached_signature_crypto(&files)?;
                return Err(PersonalError {
                    code: "POLICY_SIGNER_NOT_TRUSTED".into(),
                    message: format!(
                        "package signature is valid, but signer key_id {kid} is not trusted on this device. Confirm the fingerprint out-of-band and trust this signer to import (key_id={kid}, public_key_pem_sha={}; detail: {})",
                        pem.len(), e.message
                    ),
                    retryable: false,
                    is_protocol: false,
                });
            }
            if e.code == "POLICY_UNSIGNED_REJECTED" {
                return Err(PersonalError::business(
                    "POLICY_UNSIGNED_REJECTED",
                    "unsigned .mtrace package rejected by default policy; pass allow_unsigned=true explicitly only if you trust this source",
                ));
            }
            return Err(PersonalError::from(e));
        }
    };

    let identity_policy = manifest["identity_policy"].as_str().unwrap_or("provenance_preserve");
    if identity_policy == "persona_transfer" && !persona_transfer_authorized {
        return Err(PersonalError::business("POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED", "manifest requests persona_transfer without runtime authorization"));
    }

    for (rel, bytes) in &files {
        if !rel.starts_with("blobs/sha256/") { continue; }
        let hex = rel.strip_prefix("blobs/sha256/").unwrap_or("");
        if normalize_blob_hex(hex).is_err() || sha256_hex(bytes) != hex {
            return Err(PersonalError::business("MTX-PKG-HASH-001", format!("blob path '{rel}' hex filename does not match content SHA-256")));
        }
    }

    let source_space_id = Uuid::parse_str(manifest["source"]["space_id"].as_str().unwrap_or(""))
        .map_err(|_| PersonalError::invalid_params("manifest source.space_id invalid uuid"))?;
    let source_branch_id = Uuid::parse_str(manifest["source"]["branch_id"].as_str().unwrap_or(""))
        .map_err(|_| PersonalError::invalid_params("manifest source.branch_id invalid uuid"))?;
    let origin_ns = manifest["source"]["origin_namespace"].as_str().unwrap_or("memtrace-import").chars().take(256).collect::<String>();
    let origin_ns = if origin_ns.is_empty() { "memtrace-import".to_string() } else { origin_ns };

    let raw_cp = opts.conflict_policy.as_str();
    let is_new_space = raw_cp == "into_new_space" || raw_cp.is_empty();
    let conflict_policy_norm = if is_new_space { "into_new_space" } else { "merge_into_space" };
    let fail_on_conflict = opts.fail_on_conflict || raw_cp == "fail_on_conflict";

    let (target_space_id, target_branch_id_opt, expected_base_local_seq) = if is_new_space {
        let tsid = opts.target_space_id.unwrap_or_else(Uuid::now_v7);
        let exists_flag: i64 = engine.db().read(move |conn| {
            let exists: i64 = conn.query_row("SELECT COUNT(*) FROM spaces WHERE space_id=?1", params![tsid.to_string()], |r| r.get(0))?;
            Ok(exists)
        }).await?;
        if exists_flag > 0 {
            return Err(PersonalError::business("MTX-ALREADY-EXISTS", format!("target_space_id {tsid} already exists; omit target_space_id for into_new_space or use merge_into_space")));
        }
        (tsid, opts.target_branch_id, -1i64)
    } else {
        let tsid = opts.target_space_id.unwrap_or_else(|| engine.default_space_id());
        let tbid_opt = opts.target_branch_id;
        engine.db().read(move |conn| {
            let def_bid: String = conn.query_row("SELECT default_branch_id FROM spaces WHERE space_id=?1", params![tsid.to_string()], |r| r.get(0))
                .map_err(|_| PersonalError::not_found(format!("target space {tsid} not found for merge_into_space")))?;
            let chosen_bid = tbid_opt.map(|u| u.to_string()).unwrap_or(def_bid);
            let (actual_bid, head_ls): (String, i64) = conn.query_row(
                "SELECT branch_id, head_local_seq FROM branches WHERE space_id=?1 AND branch_id=?2",
                params![tsid.to_string(), chosen_bid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ).map_err(|_| PersonalError::not_found(format!("target branch {chosen_bid} not found in space {tsid}")))?;
            if fail_on_conflict {
                let facts: i64 = conn.query_row("SELECT COUNT(*) FROM assertion_revisions WHERE space_id=?1", params![tsid.to_string()], |r| r.get(0))?;
                if facts > 0 {
                    return Err(PersonalError::business("MTX-IMPORT-CONFLICT", "fail_on_conflict policy aborted: target space already contains assertions"));
                }
            }
            Ok::<_, PersonalError>((tsid, Some(Uuid::parse_str(&actual_bid).unwrap_or_else(|_| Uuid::now_v7())), head_ls))
        }).await?
    };

    let package_sha = canonical_package_sha(&files)?;
    let manifest_file_sha = sha_tag(&files["mtrace-manifest.json"]);
    let staging_digest = staging_digest_of(&files)?;
    let package_bytes_sha_final = if package_bytes_sha.is_empty() { sha_tag(&serde_json::to_vec(&files).unwrap_or_default()) } else { package_bytes_sha };


    // Write staging directory atomically (.tmp-<id> -> <id>) and release unpacked package buffers immediately.
    let staging_root = paths.root.join("import_staging");
    std::fs::create_dir_all(&staging_root)?;
    let preflight_id = Uuid::now_v7();
    let import_plan_id = preflight_id;
    let tmp_staging = staging_root.join(format!(".tmp-{import_plan_id}"));
    if tmp_staging.exists() {
        let _ = std::fs::remove_dir_all(&tmp_staging);
    }
    write_dir_package(&files, &tmp_staging).map_err(PersonalError::from)?;
    let final_staging = staging_dir_for(&paths, import_plan_id);
    if final_staging.exists() {
        let _ = std::fs::remove_dir_all(&final_staging);
    }
    std::fs::rename(&tmp_staging, &final_staging)?;
    drop(files); // release remaining JSONL byte map before mapping / stats / DB work

    let body_res: LocalResult<(Value, String)> = async {
        let src_ids_for_map = collect_source_ids_from_dir(&final_staging);
        let origin_ns_for_map = origin_ns.clone();
        let id_map = engine.db().read(move |conn| compute_id_map(conn, src_ids_for_map, &origin_ns_for_map, source_space_id, target_space_id, is_new_space)).await?;

        let target_branch_id_resolved = if is_new_space {
            id_map.get(&source_branch_id.to_string()).and_then(|s| Uuid::parse_str(s).ok()).unwrap_or_else(Uuid::now_v7)
        } else {
            target_branch_id_opt.unwrap_or_else(|| engine.default_branch_id())
        };

        // Vector restore preflight (dim + fingerprint double match), streamed one vector at a time.
        let prof_local = engine.db().read(|conn| Ok(active_profile_from_conn(conn))).await?;
        let src_fp = manifest["embedding_models"].as_array().and_then(|a| a.first())
            .and_then(|m| m.get("fingerprint_sha256")).and_then(Value::as_str).unwrap_or("").to_string();

        let mut erased_src_eps: HashSet<String> = HashSet::new();
        let mut non_erased_ep_count = 0usize;
        let mut rev_count = 0usize;
        let mut skills_count = 0usize;
        let mut record_counts = serde_json::Map::new();
        for (_, rt) in memtrace_bundle::bundle::RECORD_FILES {
            record_counts.insert((*rt).to_string(), json!(0));
        }
        let mut space_kind = "agent_experience".to_string();
        let mut policy_template = json!({});
        for row in iter_all_package_records(&final_staging) {
            let r = row?;
            let rt = r["record_type"].as_str().unwrap_or("").to_string();
            if let Some(cur) = record_counts.get(&rt).and_then(Value::as_u64) {
                record_counts.insert(rt.clone(), json!(cur + 1));
            }
            match rt.as_str() {
                "episode" => {
                    if r.get("erased_at").map(|v| !v.is_null()).unwrap_or(false) {
                        if let Some(id) = r["episode_id"].as_str() { erased_src_eps.insert(id.to_string()); }
                    } else {
                        non_erased_ep_count += 1;
                    }
                }
                "assertion_revision" => { rev_count += 1; }
                "procedure_version" => { skills_count += 1; }
                "space" => {
                    space_kind = r.get("space_kind").and_then(Value::as_str).unwrap_or("agent_experience").to_string();
                    policy_template = r.get("policy_template").cloned().filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
                }
                _ => {}
            }
        }

        let mut reused_keys: HashSet<(String, String)> = HashSet::new();
        let pq_total = for_each_staging_vector_row(&final_staging, |vr| {
            let kind_local = match vr.source_item_kind.as_str() {
                "assertion_revision" => "fact",
                "episode" => "episode",
                _ => return Ok(()),
            };
            let src_id_s = vr.source_item_id.to_string();
            let tgt_id = map_u(&id_map, &src_id_s);
            let dim_ok = vr.dim > 0 && vr.dim as usize == prof_local.dim as usize && vr.values.len() == vr.dim as usize;
            let fp_ok = !src_fp.is_empty() && src_fp == prof_local.fingerprint_sha256 && vr.model_fingerprint == prof_local.fingerprint_sha256;
            if dim_ok && fp_ok {
                if kind_local == "episode" && erased_src_eps.contains(&src_id_s) {
                    return Ok(());
                }
                reused_keys.insert((kind_local.to_string(), tgt_id));
            }
            Ok(())
        })?;
        let reuse_items = reused_keys.len();
        let had_pq_rows = pq_total > 0;
        drop(reused_keys);
        drop(erased_src_eps);

        let reembed_planned = non_erased_ep_count + rev_count - reuse_items.min(non_erased_ep_count + rev_count);

        let mut warnings: Vec<String> = Vec::new();
        if skills_count > 0 {
            warnings.push(format!("按 ADR-005 安全策略，外部导入的 {skills_count} 个技能版本将一律落为 candidate，需审批后才会进入 active 执行集"));
        }
        if reembed_planned > 0 && had_pq_rows {
            warnings.push(format!("部分向量因维度或模型指纹与当前模型不一致（或条目缺向量）不可直接复用，{reembed_planned} 项将走本地重嵌"));
        } else if !had_pq_rows && reembed_planned > 0 {
            warnings.push(format!("包内未携带向量或向量不可用，{reembed_planned} 个记忆条目将由本地嵌入模型计算向量（重嵌期间关键词/图通道正常可用）"));
        }
        let sig_type = manifest.pointer("/integrity/signature/type").and_then(Value::as_str).unwrap_or("none").to_string();
        let signer_kid = manifest.pointer("/integrity/signature/key_id").and_then(Value::as_str).unwrap_or("").to_string();
        let signer_pem = manifest.pointer("/integrity/signature/public_key_pem").and_then(Value::as_str).unwrap_or("").to_string();
        if sig_type == "none" {
            warnings.push("本次导入了用户显式允许的无签名包（已在预检与导入审计中记录）".to_string());
        }

        if opts.remember_signer {
            let kids = opts.trusted_key_ids.clone();
            let pems = opts.trusted_public_keys_pem.clone();
            engine.db().write(move |conn| {
                for k in kids {
                    add_trusted_signer(conn, &k, None)?;
                }
                for pem in pems {
                    let kid = key_id_from_public_pem(&pem).map_err(|e| PersonalError::invalid_params(format!("invalid pem: {e}")))?;
                    add_trusted_signer(conn, &kid, Some(&pem))?;
                }
                Ok(())
            }).await?;
        }

        let created_at = now_micros();
        let expires_at = to_micros_str(chrono::Utc::now() + chrono::Duration::minutes(30));
        let mut plan_doc = json!({
            "import_plan_id": import_plan_id,
            "package_id": manifest["package_id"],
            "package_kind": manifest["package_kind"],
            "source_package_sha256": package_sha,
            "package_bytes_sha256": package_bytes_sha_final,
            "source_manifest_file_sha256": manifest_file_sha,
            "staging_digest": staging_digest,
            "origin_namespace": origin_ns,
            "source_space_id": source_space_id,
            "source_branch_id": source_branch_id,
            "space_kind": space_kind,
            "policy_template": policy_template,
            "conflict_policy": conflict_policy_norm,
            "target_space_id": target_space_id,
            "target_branch_id": target_branch_id_resolved,
            "expected_base_local_seq": expected_base_local_seq,
            "identity_policy": identity_policy,
            "redaction_profile": manifest["policy"]["redaction_profile"],
            "target_profile_fingerprint": prof_local.fingerprint_sha256,
            "target_profile_id": prof_local.model_profile_id,
            "target_dim": prof_local.dim,
            "vector_restore": {
                "mode": if reembed_planned == 0 && reuse_items > 0 { "reuse_vectors" } else { "reembed_only" },
                "reuse_items": reuse_items,
                "reembed_items": reembed_planned,
                "llm_extract_calls": 0,
            },
            "skills_to_candidate": skills_count,
            "cross_trust_skills_default_status": "candidate",
            "record_counts": Value::Object(record_counts),
            "id_map": id_map,
            "trust_snapshot": {"pinned_keys": trust.pinned_keys, "allow_unsigned": trust.allow_unsigned},
            "warnings": warnings,
            "signer": {"type": sig_type, "key_id": signer_kid, "public_key_pem": signer_pem},
            "created_at": created_at,
            "expires_at": expires_at,
        });
        let plan_hash = sha_tag(&jcs_bytes(&plan_doc).map_err(PersonalError::from)?);
        plan_doc["plan_hash"] = json!(plan_hash);
        Ok((plan_doc, plan_hash))
    }.await;

    let (plan_doc, plan_hash) = match body_res {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&final_staging);
            return Err(e);
        }
    };

    let plan_json_s = serde_json::to_string(&plan_doc).map_err(|e| PersonalError::internal(e.to_string()))?;
    let import_plan_id_s = import_plan_id.to_string();
    let plan_hash_c = plan_hash.clone();
    let package_sha_c = package_sha.clone();
    let created_c = plan_doc["created_at"].as_str().unwrap_or("").to_string();
    let expires_c = plan_doc["expires_at"].as_str().unwrap_or("").to_string();
    if let Err(e) = engine.db().write(move |conn| {
        conn.execute(
            "INSERT INTO import_plans(import_plan_id, plan_hash, package_sha256, status, plan_json, expires_at, created_at) \
             VALUES(?1,?2,?3,'planned',?4,?5,?6)",
            params![import_plan_id_s, plan_hash_c, package_sha_c, plan_json_s, expires_c, created_c],
        )?;
        Ok(())
    }).await {
        let _ = std::fs::remove_dir_all(&final_staging);
        return Err(e);
    }

    crate::mtrace_export::trim_process_heap_free_pages();
    let public_report = public_plan_report(&plan_doc);
    Ok(json!({
        "status": "planned",
        "import_plan_id": import_plan_id,
        "plan_hash": plan_hash,
        "report": public_report,
    }))
}

fn public_plan_report(plan_doc: &Value) -> Value {
    json!({
        "package_id": plan_doc["package_id"],
        "package_kind": plan_doc["package_kind"],
        "source_package_sha256": plan_doc["source_package_sha256"],
        "package_bytes_sha256": plan_doc["package_bytes_sha256"],
        "origin_namespace": plan_doc["origin_namespace"],
        "source_space_id": plan_doc["source_space_id"],
        "source_branch_id": plan_doc["source_branch_id"],
        "conflict_policy": plan_doc["conflict_policy"],
        "target_space_id": plan_doc["target_space_id"],
        "target_branch_id": plan_doc["target_branch_id"],
        "expected_base_local_seq": plan_doc["expected_base_local_seq"],
        "target_profile": {
            "model_profile_id": plan_doc["target_profile_id"],
            "fingerprint_sha256": plan_doc["target_profile_fingerprint"],
            "dim": plan_doc["target_dim"],
        },
        "vector_restore": plan_doc["vector_restore"],
        "skills_to_candidate": plan_doc["skills_to_candidate"],
        "skills_imported_default_status": "candidate",
        "record_counts": plan_doc["record_counts"],
        "signer": plan_doc["signer"],
        "warnings": plan_doc["warnings"],
        "created_at": plan_doc["created_at"],
        "expires_at": plan_doc["expires_at"],
        "staging_verified": true,
    })
}

fn compute_id_map(
    conn: &Connection,
    mut src_ids: BTreeSet<String>,
    origin_ns: &str,
    source_space_id: Uuid,
    _target_space_id: Uuid,
    is_new_space: bool,
) -> LocalResult<BTreeMap<String, String>> {


    // Load previously persisted mappings for merge-mode deduplication.
    let mut prev_map: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT source_id, target_id FROM origin_identity_map WHERE origin_namespace=?1 AND source_space_id=?2")?;
        let rows = stmt.query_map(params![origin_ns, source_space_id.to_string()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for r in rows.flatten() {
            prev_map.insert(r.0, r.1);
        }
    }

    // Preload existing primary-key UUIDs to avoid global PK collisions across Personal tables.
    let mut existing: HashSet<String> = HashSet::new();
    for (tbl, col) in [
        ("spaces", "space_id"), ("branches", "branch_id"), ("space_commits", "commit_id"),
        ("entities", "entity_id"), ("episodes", "episode_id"), ("assertion_revisions", "revision_id"),
        ("evidence_links", "evidence_id"), ("procedure_versions", "procedure_version_id"),
        ("context_blocks", "block_id"), ("observations", "observation_id"),
    ] {
        let mut stmt = conn.prepare(&format!("SELECT {col} FROM {tbl}"))?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for s in rows.flatten() {
            if let Ok(u) = Uuid::parse_str(&s) {
                existing.insert(u.to_string());
            }
        }
    }

    src_ids.remove(&source_space_id.to_string());

    let mut id_map: BTreeMap<String, String> = BTreeMap::new();
    let mut used_targets: HashSet<String> = HashSet::new();

    for u in src_ids {
        let mut chosen: Option<String> = None;
        if !is_new_space {
            if let Some(t) = prev_map.get(&u) {
                if let Ok(tu) = Uuid::parse_str(t) {
                    let ts = tu.to_string();
                    if !used_targets.contains(&ts) {
                        chosen = Some(ts);
                    }
                }
            }
        }
        if chosen.is_none() && !existing.contains(&u) && !used_targets.contains(&u) {
            chosen = Some(u.clone());
        }
        if chosen.is_none() {
            loop {
                let cand = Uuid::now_v7().to_string();
                if !existing.contains(&cand) && !used_targets.contains(&cand) {
                    chosen = Some(cand);
                    break;
                }
            }
        }
        let final_t = chosen.unwrap();
        used_targets.insert(final_t.clone());
        id_map.insert(u, final_t);
    }

    Ok(id_map)
}

pub async fn find_plan_id_by_hash(engine: &PersonalEngine, plan_hash: &str) -> LocalResult<Option<Uuid>> {
    let ph = plan_hash.to_string();
    engine.db().read(move |conn| {
        let r: Option<String> = conn.query_row(
            "SELECT import_plan_id FROM import_plans WHERE plan_hash=?1 AND status IN ('planned','completed') ORDER BY created_at DESC LIMIT 1",
            params![ph], |r| r.get(0),
        ).ok();
        Ok(r.and_then(|s| Uuid::parse_str(&s).ok()))
    }).await
}

pub async fn peek_import_plan(engine: &PersonalEngine, plan_id: Uuid, input_plan_hash: &str) -> LocalResult<Value> {
    let row = load_plan_row(engine, plan_id).await?;
    if row.0 != input_plan_hash {
        return Err(PersonalError::business("MTX-IMPORT-PLAN-STALE", "plan_hash does not match stored import plan"));
    }
    let plan_doc: Value = serde_json::from_str(&row.2).map_err(|e| PersonalError::internal(format!("corrupt plan_json: {e}")))?;
    if row.1 == "completed" {
        if let Some(r) = plan_doc.get("receipt") {
            let mut rec = r.clone();
            rec["report"]["idempotent_replay"] = json!(true);
            return Ok(rec);
        }
    }
    Ok(json!({"status": "planned", "import_plan_id": plan_id, "plan_hash": input_plan_hash, "report": public_plan_report(&plan_doc)}))
}

async fn load_plan_row(engine: &PersonalEngine, plan_id: Uuid) -> LocalResult<(String, String, String, String)> {
    engine.db().read(move |conn| {
        conn.query_row(
            "SELECT plan_hash, status, plan_json, expires_at FROM import_plans WHERE import_plan_id=?1",
            params![plan_id.to_string()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
        ).map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => PersonalError::business("MTX-IMPORT-PLAN-NOT-FOUND", format!("import_plan {plan_id} not found; run import_plan first")),
            other => other.into(),
        })
    }).await
}

pub async fn execute_import_plan(
    engine: &PersonalEngine,
    auth: &PersonalAuth,
    import_plan_id: Uuid,
    input_plan_hash: &str,
) -> LocalResult<Value> {
    auth.require_scope(ScopeName::Write)?;

    let (stored_hash, status, plan_json_s, expires_at) = load_plan_row(engine, import_plan_id).await?;
    if stored_hash != input_plan_hash {
        return Err(PersonalError::business("MTX-IMPORT-PLAN-STALE", "plan_hash does not match stored import plan"));
    }

    let paths = DbPaths::from_root(engine.root_dir());
    if status == "completed" {
        let plan_doc: Value = serde_json::from_str(&plan_json_s).map_err(|e| PersonalError::internal(e.to_string()))?;
        if let Some(r) = plan_doc.get("receipt") {
            let mut rec = r.clone();
            rec["report"]["idempotent_replay"] = json!(true);
            return Ok(rec);
        }
        return Err(PersonalError::internal("completed import plan missing stored receipt"));
    }

    let now = now_micros();
    if expires_at <= now {
        let _ = std::fs::remove_dir_all(staging_dir_for(&paths, import_plan_id));
        let pid_s = import_plan_id.to_string();
        let _ = engine.db().write(move |conn| {
            conn.execute("UPDATE import_plans SET status='expired' WHERE import_plan_id=?1", params![pid_s])?;
            Ok(())
        }).await;
        return Err(PersonalError::business("MTX-IMPORT-PLAN-EXPIRED", "import_plan expired (30 min TTL); run import_plan again"));
    }

    let mut plan_doc: Value = serde_json::from_str(&plan_json_s).map_err(|e| PersonalError::internal(format!("corrupt stored plan_json: {e}")))?;
    drop(plan_json_s);
    if plan_doc["import_plan_id"].as_str() != Some(import_plan_id.to_string().as_str()) {
        return Err(PersonalError::business("MTX-IMPORT-PLAN-STALE", "stored plan import_plan_id mismatch"));
    }

    // Re-read staging from disk and verify TOCTOU digest over every byte of every staging file.
    let staging_dir = staging_dir_for(&paths, import_plan_id);
    let staging_files = read_staging_files(&staging_dir)?;
    let current_staging_digest = staging_digest_of(&staging_files)?;
    if plan_doc["staging_digest"].as_str().unwrap_or("") != current_staging_digest {
        return Err(PersonalError::business("MTX-IMPORT-PLAN-STALE", "staging files were modified, added or removed after import_plan (TOCTOU digest mismatch)"));
    }

    let trust_snap = &plan_doc["trust_snapshot"];
    let trust = TrustPolicy {
        pinned_keys: trust_snap["pinned_keys"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
        allow_unsigned: trust_snap["allow_unsigned"].as_bool().unwrap_or(false),
    };
    let manifest = verify_package_files_low_memory(&staging_files, &trust).map_err(PersonalError::from)?;
    let computed_pkg_sha = canonical_package_sha(&staging_files)?;
    if plan_doc["source_package_sha256"].as_str().unwrap_or("") != computed_pkg_sha {
        return Err(PersonalError::business("MTX-IMPORT-PLAN-STALE", "package content digest differs from ImportPlan"));
    }

    // Verify and persist content-addressed blobs to local disk before DB tx, then release all package file buffers.
    for (rel, bytes) in staging_files.iter().filter(|(k, _)| k.starts_with("blobs/sha256/")) {
        let hex = rel.strip_prefix("blobs/sha256/").unwrap_or("");
        write_local_blob(&paths.blobs_dir, hex, bytes)?;
    }
    drop(staging_files);

    // All records and vectors are streamed from staging files on disk inside the write transaction.
    let tenant_id = engine.tenant_id();
    let principal = auth.principal_id.clone();
    let agent_id = auth.agent_id.clone();

    let staging_dir_c = staging_dir.clone();
    let receipt = engine.db().write(move |conn| {
        import_apply_in_tx(conn, tenant_id, &principal, &agent_id, &mut plan_doc, &manifest, &staging_dir_c)
    }).await?;

    // Transaction committed: mark staging cleanup best-effort; idempotent replays use stored receipt.
    let _ = std::fs::remove_dir_all(&staging_dir);
    crate::mtrace_export::trim_process_heap_free_pages();
    Ok(receipt)
}

fn record_jsonl_rel_path(rtype: &str) -> String {
    for (fname, rt) in memtrace_bundle::bundle::RECORD_FILES {
        if *rt == rtype {
            return format!("records/{fname}");
        }
    }
    String::new()
}

/// Streams JSONL rows of a single record_type from a staging directory on disk one line at a time.
/// The iterator owns its BufReader and reuses one String line buffer; only one row Value is alive per step.
fn iter_package_records(staging_dir: &Path, rtype: &str) -> Box<dyn Iterator<Item = LocalResult<Value>>> {
    let rel = record_jsonl_rel_path(rtype);
    let path = staging_dir.join(rel);
    let rtype_label = rtype.to_string();
    let opened = std::fs::File::open(&path);
    match opened {
        Ok(file) => {
            let reader = std::io::BufReader::new(file);
            Box::new(LineJsonlIter { reader, line: String::with_capacity(8192), rtype_label, done: false })
        }
        Err(_) => Box::new(std::iter::empty()),
    }
}

struct LineJsonlIter {
    reader: std::io::BufReader<std::fs::File>,
    line: String,
    rtype_label: String,
    done: bool,
}

impl Iterator for LineJsonlIter {
    type Item = LocalResult<Value>;
    fn next(&mut self) -> Option<Self::Item> {
        use std::io::BufRead;
        if self.done {
            return None;
        }
        loop {
            self.line.clear();
            match self.reader.read_line(&mut self.line) {
                Ok(0) => {
                    self.done = true;
                    return None;
                }
                Ok(_) => {
                    if self.line.trim().is_empty() {
                        continue;
                    }
                    let parsed = serde_json::from_str::<Value>(&self.line).map_err(|e| {
                        PersonalError::business("MTX-PKG-JSON", format!("record JSONL parse failed ({}): {e}", self.rtype_label))
                    });
                    return Some(parsed);
                }
                Err(e) => {
                    self.done = true;
                    return Some(Err(PersonalError::internal(format!("staging JSONL read error: {e}"))));
                }
            }
        }
    }
}

fn iter_all_package_records(staging_dir: &Path) -> Box<dyn Iterator<Item = LocalResult<Value>>> {
    let mut all: Vec<Box<dyn Iterator<Item = LocalResult<Value>>>> = Vec::new();
    for (fname, rt) in memtrace_bundle::bundle::RECORD_FILES {
        let _ = fname;
        all.push(iter_package_records(staging_dir, rt));
    }
    Box::new(all.into_iter().flatten())
}

fn collect_source_ids_from_dir(staging_dir: &Path) -> BTreeSet<String> {
    let mut src_ids: BTreeSet<String> = BTreeSet::new();
    for row in iter_all_package_records(staging_dir) {
        let Ok(r) = row else { continue };
        let rt = r.get("record_type").and_then(Value::as_str).unwrap_or("");
        let keys: &[&str] = match rt {
            "branch" => &["branch_id", "parent_branch_id"],
            "commit" => &["commit_id", "parent_commit_id"],
            "entity" => &["entity_id", "profile_revision_id", "merged_into_entity_id"],
            "episode" => &["episode_id"],
            "assertion_revision" => &["revision_id", "assertion_id", "subject_entity_id"],
            "evidence_link" => &["evidence_id"],
            "procedure_version" => &["procedure_id", "procedure_version_id"],
            "observation_revision" => &["observation_id"],
            "context_block" => &["block_id"],
            _ => &[],
        };
        for k in keys {
            if let Some(s) = r.get(*k).and_then(Value::as_str) {
                if let Ok(u) = Uuid::parse_str(s) {
                    src_ids.insert(u.to_string());
                }
            }
        }
        if rt == "episode" {
            for s in r["subject_ids"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let bare = s.strip_prefix("entity:").unwrap_or(s);
                if let Ok(u) = Uuid::parse_str(bare) {
                    src_ids.insert(u.to_string());
                }
            }
        }
    }
    src_ids
}

fn find_first_package_record<F: Fn(&Value) -> bool>(staging_dir: &Path, rtype: &str, pred: F) -> LocalResult<Option<Value>> {
    for row in iter_package_records(staging_dir, rtype) {
        let v = row?;
        if pred(&v) {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

fn for_each_staging_vector_row<F>(staging_dir: &Path, mut f: F) -> LocalResult<usize>
where
    F: FnMut(VectorRow) -> LocalResult<()>,
{
    let vdir = staging_dir.join("vectors");
    let mut paths: Vec<PathBuf> = Vec::new();
    if vdir.is_dir() {
        for entry in std::fs::read_dir(&vdir)? {
            let p = entry?.path();
            if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("parquet") {
                paths.push(p);
            }
        }
    }
    paths.sort();
    let mut total = 0usize;
    for p in paths {
        total += for_each_vector_row_in_file::<PersonalError, _>(&p, &mut f)?;
    }
    Ok(total)
}

fn bump_count(map: &mut BTreeMap<String, i64>, key: &str) {
    *map.entry(key.to_string()).or_insert(0i64) += 1;
}

#[allow(clippy::too_many_arguments)]
fn import_apply_in_tx(
    conn: &Connection,
    tenant_id: Uuid,
    principal: &str,
    agent_id: &str,
    plan_doc: &mut Value,
    manifest: &Value,
    staging_dir: &Path,
) -> LocalResult<Value> {
    let plan_id = Uuid::parse_str(plan_doc["import_plan_id"].as_str().unwrap_or(""))
        .map_err(|_| PersonalError::internal("plan import_plan_id invalid uuid"))?;
    let plan_id_s = plan_id.to_string();

    // Re-check status inside transaction to serialize concurrent confirmations of the same plan.
    let cur_status: Option<String> = conn.query_row("SELECT status FROM import_plans WHERE import_plan_id=?1", params![plan_id_s], |r| r.get(0)).ok();
    if cur_status.as_deref() == Some("completed") {
        let pj: String = conn.query_row("SELECT plan_json FROM import_plans WHERE import_plan_id=?1", params![plan_id_s], |r| r.get(0))?;
        let pd: Value = serde_json::from_str(&pj).unwrap_or_else(|_| json!({}));
        let mut rec = pd.get("receipt").cloned().unwrap_or_else(|| json!({"status": "completed"}));
        rec["report"]["idempotent_replay"] = json!(true);
        return Ok(rec);
    }

    let prof_local = active_profile_from_conn(conn);
    if plan_doc["target_profile_fingerprint"].as_str().unwrap_or("") != prof_local.fingerprint_sha256 {
        return Err(PersonalError::business("MTX-IMPORT-PLAN-STALE", "local embedding profile changed after import_plan; rerun import_plan"));
    }

    // Remove the large `id_map` JSON Value tree from `plan_doc` so it is dropped here once and for all
    // (and never cloned into `stored_plan` at completion). All mappings remain persisted relationally
    // in `origin_identity_map`; completed replays only read `receipt` from stored `plan_json`.
    let id_map: BTreeMap<String, String> = {
        let raw_im = plan_doc.as_object_mut().and_then(|o| o.remove("id_map")).unwrap_or(Value::Null);
        let m = raw_im.as_object().map(|m| {
            m.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect()
        }).unwrap_or_default();
        m
    };
    crate::mtrace_export::trim_process_heap_free_pages();

    let source_space_id = Uuid::parse_str(plan_doc["source_space_id"].as_str().unwrap_or(""))
        .map_err(|_| PersonalError::internal("bad plan source_space_id"))?;
    let source_branch_id = Uuid::parse_str(plan_doc["source_branch_id"].as_str().unwrap_or(""))
        .map_err(|_| PersonalError::internal("bad plan source_branch_id"))?;
    let origin_ns = plan_doc["origin_namespace"].as_str().unwrap_or("memtrace-import").to_string();
    let conflict_policy = plan_doc["conflict_policy"].as_str().unwrap_or("into_new_space");
    let is_new_space = conflict_policy == "into_new_space";
    let target_space_id = Uuid::parse_str(plan_doc["target_space_id"].as_str().unwrap_or(""))
        .map_err(|_| PersonalError::internal("bad plan target_space_id"))?;
    let target_branch_id = Uuid::parse_str(plan_doc["target_branch_id"].as_str().unwrap_or(""))
        .map_err(|_| PersonalError::internal("bad plan target_branch_id"))?;
    let now = now_micros();

    // 1. Space & branch skeleton + historical commits (for into_new_space) and target import commit.
    let src_space_rec: Option<Value> = find_first_package_record(staging_dir, "space", |_| true)?;
    let space_kind = plan_doc["space_kind"].as_str().unwrap_or("agent_experience").to_string();
    let ontology_ver = src_space_rec.as_ref().and_then(|r| r.get("ontology_version")).and_then(Value::as_str).unwrap_or("1").to_string();
    let policy_json = plan_doc["policy_template"].to_string();

    let mut imported_branch_src_ids: Vec<Uuid> = Vec::new();
    let mut branch_name_by_id: HashMap<Uuid, String> = HashMap::new();
    for r in iter_package_records(staging_dir, "branch") {
        let r = r?;
        if r.get("space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).map(|u| u != source_space_id).unwrap_or(false) {
            continue;
        }
        let Ok(src_bid) = Uuid::parse_str(r["branch_id"].as_str().unwrap_or("")) else { continue };
        imported_branch_src_ids.push(src_bid);
        let raw_name = r["name"].as_str().unwrap_or("main");
        let base_name: String = raw_name.chars().take(110).collect();
        let mut name = if base_name.is_empty() { "imported".into() } else { base_name };
        if !is_new_space {
            let exists: i64 = conn.query_row(
                "SELECT COUNT(*) FROM branches WHERE space_id=?1 AND name=?2",
                params![target_space_id.to_string(), name],
                |r| r.get(0),
            ).unwrap_or(0);
            if exists > 0 {
                name = format!("{name}-imp-{}", &plan_id.simple().to_string()[..6]).chars().take(128).collect();
            }
        }
        branch_name_by_id.insert(src_bid, name);
    }
    if !branch_name_by_id.contains_key(&source_branch_id) && imported_branch_src_ids.is_empty() {
        return Err(PersonalError::business("MTX-DOMAIN-CHECK", "package contains no importable branches for source space"));
    }
    imported_branch_src_ids.sort_by_key(|u| if *u == source_branch_id { (0, u.to_string()) } else { (1, u.to_string()) });

    let actual_default_branch = if is_new_space {
        let t = target_branch_id;
        // Resolve mapped source default branch; fallback to first mapped branch if not in set.
        let mapped_default_s = map_u(&id_map, &source_branch_id.to_string());
        if let Ok(mb) = Uuid::parse_str(&mapped_default_s) {
            if imported_branch_src_ids.iter().any(|b| id_map.get(&b.to_string()) == Some(&mb.to_string())) {
                mb
            } else {
                Uuid::parse_str(&map_u(&id_map, &imported_branch_src_ids[0].to_string())).unwrap_or(t)
            }
        } else {
            Uuid::parse_str(&map_u(&id_map, &imported_branch_src_ids[0].to_string())).unwrap_or(t)
        }
    } else {
        target_branch_id
    };

    if is_new_space {
        conn.execute(
            "INSERT INTO spaces(space_id, name, owner_principal_id, space_kind, ontology_version, policy_config_json, default_branch_id, created_at) \
             VALUES(?1,?2,'local:owner',?3,?4,?5,?6,?7)",
            params![
                target_space_id.to_string(), format!("导入空间-{}", &source_space_id.simple().to_string()[..8]),
                space_kind, ontology_ver, policy_json, actual_default_branch.to_string(), now,
            ],
        )?;
    }

    // Map source commits per branch (for new space full history; for merge mode skip historical space_commits).
    let mut seq_map: HashMap<(String, i64), i64> = HashMap::new(); // (src_branch_id_str, src_local_seq) -> target_local_seq
    let mut commit_by_branch_seq: HashMap<(String, i64), String> = HashMap::new(); // (target_branch_id_str, target_local_seq) -> commit_id
    let mut branch_max_ls: HashMap<Uuid, i64> = HashMap::new();
    let mut branch_last_commit: HashMap<Uuid, Uuid> = HashMap::new();

    if is_new_space {
        struct CommitInRow {
            ls: Option<i64>,
            cid: String,
            parent: Option<String>,
            at: String,
            author: String,
            actor: Option<String>,
            reason: String,
            pv: String,
            prev_h: Option<String>,
            batch_h: String,
        }
        let mut next_ssq: i64 = meta_get(conn, "next_space_seq")?.and_then(|s| s.parse::<i64>().ok()).unwrap_or(1).max(1);
        for src_bid in &imported_branch_src_ids {
            let src_bid_s = src_bid.to_string();
            let mut src_commits: Vec<CommitInRow> = Vec::new();
            for row in iter_package_records(staging_dir, "commit") {
                let r = row?;
                if r["branch_id"].as_str() != Some(src_bid_s.as_str()) {
                    continue;
                }
                src_commits.push(CommitInRow {
                    ls: r["local_seq"].as_i64(),
                    cid: r["commit_id"].as_str().unwrap_or("").to_string(),
                    parent: r.get("parent_commit_id").and_then(Value::as_str).map(str::to_string),
                    at: r["committed_at"].as_str().unwrap_or(&now).to_string(),
                    author: r["author_principal_id"].as_str().unwrap_or("local:owner").to_string(),
                    actor: r.get("actor_agent_id").and_then(Value::as_str).map(str::to_string),
                    reason: r["reason"].as_str().unwrap_or("imported commit").to_string(),
                    pv: r["policy_version"].as_str().unwrap_or("1").to_string(),
                    prev_h: r.get("prev_hash").and_then(Value::as_str).map(str::to_string),
                    batch_h: r["batch_hash"].as_str().unwrap_or("").to_string(),
                });
            }
            src_commits.sort_by_key(|c| c.ls.unwrap_or(0));
            let mapped_bid_str = map_u(&id_map, &src_bid_s);
            let Ok(mapped_bid) = Uuid::parse_str(&mapped_bid_str) else { continue };
            for (idx, c) in src_commits.iter().enumerate() {
                let src_ls = c.ls.unwrap_or(idx as i64 + 1);
                let tgt_ls = (idx + 1) as i64;
                seq_map.insert((src_bid_s.clone(), src_ls), tgt_ls);
                let tgt_cid_s = map_u(&id_map, &c.cid);
                let Ok(tgt_cid) = Uuid::parse_str(&tgt_cid_s) else { continue };
                commit_by_branch_seq.insert((mapped_bid_str.clone(), tgt_ls), tgt_cid.to_string());

                let parent_cid: Option<String> = if tgt_ls == 1 {
                    None
                } else {
                    c.parent.as_deref()
                        .map(|s| map_u(&id_map, s))
                        .or_else(|| branch_last_commit.get(src_bid).map(|u| u.to_string()))
                };
                let committed_at = micros_of(&c.at).unwrap_or_else(|_| now.clone());
                let author = clean_principal_ref(&c.author, "local:owner");
                let actor_agent = c.actor.as_deref().filter(|s| memtrace_core::types::is_valid_principal_ref(s)).map(str::to_string);
                let reason: String = c.reason.chars().take(1024).collect();
                let reason = if reason.is_empty() { "imported commit".to_string() } else { reason };
                let pv: String = c.pv.chars().take(64).collect();
                let pv = if pv.is_empty() { "1".to_string() } else { pv };
                let prev_h = c.prev_h.clone();
                let batch_h = c.batch_h.clone();
                let space_seq = next_ssq;
                next_ssq += 1;
                conn.execute(
                    "INSERT INTO space_commits(commit_id, space_id, branch_id, local_seq, space_seq, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version, prev_hash, batch_hash) \
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13) ON CONFLICT(commit_id) DO NOTHING",
                    params![
                        tgt_cid.to_string(), target_space_id.to_string(), mapped_bid.to_string(), tgt_ls, space_seq,
                        parent_cid, committed_at, author, actor_agent, reason, pv, prev_h, batch_h,
                    ],
                )?;
                branch_max_ls.insert(*src_bid, tgt_ls);
                branch_last_commit.insert(*src_bid, tgt_cid);
            }
            drop(src_commits);
            crate::mtrace_export::trim_process_heap_free_pages();
        }
        meta_set(conn, "next_space_seq", &next_ssq.to_string())?;
    }

    // Insert branches (for new space after commits so head_local_seq/head_commit_id exist).
    if is_new_space {
        for src_bid in &imported_branch_src_ids {
            let Some(name) = branch_name_by_id.get(src_bid) else { continue };
            let mapped_bid = Uuid::parse_str(&map_u(&id_map, &src_bid.to_string())).unwrap_or_else(|_| Uuid::now_v7());
            let head_ls = branch_max_ls.get(src_bid).copied().unwrap_or(1).max(1);
            let head_cid = branch_last_commit.get(src_bid).copied().unwrap_or_else(Uuid::now_v7);
            let src_brec: Option<Value> = find_first_package_record(staging_dir, "branch", |r| r["branch_id"].as_str() == Some(src_bid.to_string().as_str()))?;
            let parent_info = src_brec.as_ref().and_then(|r| {
                let pb_s = r.get("parent_branch_id")?.as_str()?;
                let pb = Uuid::parse_str(pb_s).ok()?;
                if !imported_branch_src_ids.contains(&pb) || pb == *src_bid {
                    return None;
                }
                let mp = map_u(&id_map, &pb.to_string());
                Some((mp, r.get("fork_parent_local_seq").and_then(Value::as_i64).unwrap_or(1).max(1)))
            });
            let (parent_bid_s, fork_ls): (Option<String>, Option<i64>) = match parent_info {
                Some((p, f)) => (Some(p), Some(f)),
                None => (None, None),
            };
            let st_raw_owned: String = src_brec.as_ref().and_then(|r| r.get("status")).and_then(Value::as_str).unwrap_or("active").to_string();
            let status: &str = if mapped_bid == actual_default_branch { "active" } else {
                match st_raw_owned.as_str() { "archived" => "archived", "merged" => "merged", _ => "active" }
            };
            conn.execute(
                "INSERT INTO branches(branch_id, space_id, name, parent_branch_id, fork_parent_local_seq, head_local_seq, head_commit_id, status, created_at) \
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(branch_id) DO NOTHING",
                params![mapped_bid.to_string(), target_space_id.to_string(), name, parent_bid_s, fork_ls, head_ls, head_cid.to_string(), status, now],
            )?;
            if mapped_bid == actual_default_branch {
                conn.execute(
                    "UPDATE spaces SET default_branch_id=?1 WHERE space_id=?2",
                    params![actual_default_branch.to_string(), target_space_id.to_string()],
                )?;
            }
        }
    }

    // Predicate defs (map name directly as Personal predicate_id).
    for r in iter_package_records(staging_dir, "predicate_def") {
        let r = r?;
        let pid = r["name"].as_str().unwrap_or("");
        if pid.is_empty() {
            continue;
        }
        let dims: Vec<String> = r["conflict_scope_dims"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        let mutex: Vec<String> = r["mutually_exclusive_with"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        let pii = match r["pii_class"].as_str().unwrap_or("none") {
            "none" | "low" | "moderate" | "high" | "restricted" => r["pii_class"].as_str().unwrap_or("none"),
            _ => "none",
        };
        conn.execute(
            "INSERT INTO predicate_defs(space_id, predicate_id, value_type, cardinality, temporal_kind, conflict_scope_dims_json, authority_policy, mutually_exclusive_with_json, pii_class, ontology_version) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(space_id, predicate_id) DO NOTHING",
            params![
                target_space_id.to_string(), pid, r["value_type"].as_str().unwrap_or("string"),
                r["cardinality"].as_str().unwrap_or("many"), r["temporal_kind"].as_str().unwrap_or("state"),
                serde_json::to_string(&dims).unwrap_or_else(|_| "[]".into()),
                r["authority_policy"].as_str().unwrap_or("latest_verified_same_tier"),
                serde_json::to_string(&mutex).unwrap_or_else(|_| "[]".into()),
                pii, r["ontology_version"].as_str().unwrap_or("1"),
            ],
        )?;
    }

    // Entities + aliases + keys.
    let mut inserted_counts = BTreeMap::new();
    for r in iter_package_records(staging_dir, "entity") {
        let r = r?;
        let src_eid = r["entity_id"].as_str().unwrap_or("");
        let tgt_eid = map_u(&id_map, src_eid);
        let cname: String = r["canonical_name"].as_str().unwrap_or("entity").chars().take(512).collect();
        let cname = if cname.is_empty() { tgt_eid.clone() } else { cname };
        let etype: String = r["entity_type"].as_str().unwrap_or("Entity").chars().take(64).collect();
        // Avoid UNIQUE(space_id, entity_type, normalized_name) collisions in merge mode.
        let mut norm_name = cname.clone();
        let conflict: i64 = conn.query_row(
            "SELECT COUNT(*) FROM entities WHERE space_id=?1 AND entity_type=?2 AND normalized_name=?3 AND entity_id!=?4",
            params![target_space_id.to_string(), etype, norm_name, tgt_eid],
            |r| r.get(0),
        ).unwrap_or(0);
        if conflict > 0 {
            norm_name = format!("{norm_name}#{}", &tgt_eid[..6.min(tgt_eid.len())]);
        }
        let pr_id = r.get("profile_revision_id").and_then(Value::as_str).map(|s| map_u(&id_map, s));
        let merged_into = r.get("merged_into_entity_id").and_then(Value::as_str).map(|s| map_u(&id_map, s));
        let created_at = micros_of(r["created_at"].as_str().unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        let n = conn.execute(
            "INSERT INTO entities(entity_id, space_id, entity_type, canonical_name, normalized_name, profile_revision_id, merged_into_entity_id, created_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(entity_id) DO NOTHING",
            params![tgt_eid, target_space_id.to_string(), etype, cname, norm_name, pr_id, merged_into, created_at],
        )?;
        if n > 0 {
            bump_count(&mut inserted_counts, "entities");
        }
        for al in r["aliases"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let a: String = al.chars().take(512).collect();
            if !a.is_empty() {
                conn.execute("INSERT INTO entity_aliases(space_id, entity_id, normalized_alias) VALUES(?1,?2,?3) ON CONFLICT DO NOTHING", params![target_space_id.to_string(), tgt_eid, a])?;
            }
        }
        for ek in r["external_keys"].as_array().into_iter().flatten() {
            let mut kt = ek["key_type"].as_str().unwrap_or("external").to_string();
            if !crate::mtrace_export::clean_lower_snake(&kt, 1) {
                kt = "external".into();
            }
            let nv: String = ek["normalized_value"].as_str().unwrap_or("").chars().take(512).collect();
            if !nv.is_empty() {
                conn.execute("INSERT INTO entity_keys(space_id, entity_id, key_type, normalized_value) VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING", params![target_space_id.to_string(), tgt_eid, kt, nv])?;
            }
        }
    }

    // Local import commit on target branch: anchors episodes/import batch and new-space head commit.
    let import_receipt = commit_on_branch(
        conn, target_space_id, actual_default_branch, principal, agent_id,
        &format!("import applied plan={plan_id_s} plan_hash={}", plan_doc["plan_hash"].as_str().unwrap_or("")),
        &plan_id_s, None,
    )?;
    let import_cid_str = import_receipt.commit_id.to_string();
    let import_ls = import_receipt.local_seq;

    // Episodes (direct insert with final erased tombstone or content; erased never indexed in FTS).
    for r in iter_package_records(staging_dir, "episode") {
        let r = r?;
        let src_eid = r["episode_id"].as_str().unwrap_or("");
        let tgt_eid = map_u(&id_map, src_eid);
        if tgt_eid.is_empty() {
            continue;
        }
        let erased_at = micros_opt_val(&r["erased_at"])?;
        let erased = erased_at.is_some();
        let mut content_json: Option<String> = None;
        let mut content_sha: Option<String> = None;
        let mut blob_sha: Option<String> = None;
        let mut blob_bytes: Option<i64> = None;
        let mut body_text_for_index = String::new();

        if !erased {
            if let Some(c) = r.get("content").filter(|c| c.is_object()) {
                if let Some(text) = c.get("inline_text").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                    content_json = Some(json!({"inline_text": text}).to_string());
                    content_sha = Some(sha_tag(text.as_bytes()));
                    body_text_for_index = text.to_string();
                } else if c.get("inline_json").is_some() {
                    let ij = c.get("inline_json").cloned().unwrap_or(Value::Null);
                    content_json = Some(json!({"inline_json": ij}).to_string());
                    content_sha = r.get("content_sha256").and_then(Value::as_str).map(str::to_string).or_else(|| Some(sha_tag(ij.to_string().as_bytes())));
                    body_text_for_index = ij.to_string();
                } else if let Some(bs) = c.get("blob_sha256").and_then(Value::as_str) {
                    blob_sha = Some(bs.to_string());
                    blob_bytes = c.get("byte_size").and_then(Value::as_u64).map(|v| v as i64);
                }
            }
        }
        let eff_erased = erased || (content_json.is_none() && blob_sha.is_none());
        let eff_erased_at = if eff_erased { Some(erased_at.unwrap_or_else(|| now.clone())) } else { None };
        let occurred_from = micros_of(r.pointer("/occurred_during/from").and_then(Value::as_str).unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        let occurred_to = micros_opt_val(r.pointer("/occurred_during/to").unwrap_or(&Value::Null))?;
        let reference_time = micros_of(r["reference_time"].as_str().unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        let retention_until = micros_opt_val(r.get("retention_until").unwrap_or(&Value::Null))?;
        let created_at = micros_of(r["created_at"].as_str().unwrap_or(&now)).unwrap_or_else(|_| now.clone());

        let subj_mapped: Vec<String> = r["subject_ids"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|s| {
            let bare = s.strip_prefix("entity:").unwrap_or(s);
            if Uuid::parse_str(bare).is_ok() { map_u(&id_map, bare) } else { s.to_string() }
        }).collect();

        let sens = map_episode_sensitivity(r["sensitivity"].as_str().unwrap_or("internal")).to_string();
        let sens = if r["sensitivity"].as_str() == Some("public") || r["sensitivity"].as_str() == Some("internal") || r["sensitivity"].as_str() == Some("confidential") || r["sensitivity"].as_str() == Some("pii") {
            r["sensitivity"].as_str().unwrap().to_string()
        } else { sens };

        let n = conn.execute(
            "INSERT INTO episodes(episode_id, space_id, session_id, actor_id, experiencer_id, subject_ids_json, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, occurred_to, time_precision, time_zone, time_text, content_json, content_sha256, blob_sha256, blob_bytes, sensitivity, retention_until, legal_hold, erased_at, import_batch_id, commit_id, local_seq, created_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28) ON CONFLICT(episode_id) DO NOTHING",
            params![
                tgt_eid, target_space_id.to_string(),
                r.get("session_id").and_then(Value::as_str),
                clean_principal_ref(r["actor_id"].as_str().unwrap_or("local:owner"), "local:owner"),
                clean_principal_ref(r["experiencer_id"].as_str().unwrap_or("local:owner"), "local:owner"),
                serde_json::to_string(&subj_mapped).unwrap_or_else(|_| "[]".into()),
                r["source_kind"].as_str().unwrap_or("user_direct"),
                r["trust_tier"].as_str().unwrap_or("trusted_first_party"),
                r["modality"].as_str().unwrap_or("actual"),
                r["polarity"].as_str().unwrap_or("positive"),
                reference_time, occurred_from, occurred_to,
                r["time_precision"].as_str().unwrap_or("instant"),
                r.get("time_zone").and_then(Value::as_str),
                r.get("time_text").and_then(Value::as_str),
                content_json, content_sha, blob_sha, blob_bytes, sens, retention_until,
                if r["legal_hold"].as_bool().unwrap_or(false) { 1 } else { 0 },
                eff_erased_at, plan_id_s, import_cid_str, import_ls, created_at,
            ],
        )?;
        if n > 0 {
            bump_count(&mut inserted_counts, "episodes");
            if !eff_erased {
                let title: String = body_text_for_index.chars().take(64).collect();
                upsert_search_doc(conn, "episode", &tgt_eid, &title, &body_text_for_index)?;
            } else {
                remove_search_doc(conn, "episode", &tgt_eid)?;
            }
        }
    }

    // Assertion revisions (immutable).
    let mut all_target_rev_ids: HashSet<String> = HashSet::new();
    for r in iter_package_records(staging_dir, "assertion_revision") {
        let r = r?;
        let src_rid = r["revision_id"].as_str().unwrap_or("");
        let tgt_rid = map_u(&id_map, src_rid);
        if tgt_rid.is_empty() {
            continue;
        }
        let tgt_aid = map_u(&id_map, r["assertion_id"].as_str().unwrap_or(""));
        let subj_src = r["subject_entity_id"].as_str().unwrap_or("");
        let tgt_subj = map_u(&id_map, subj_src);
        // Ensure subject entity row exists for display/joins.
        let ename: String = conn.query_row("SELECT canonical_name FROM entities WHERE entity_id=?1", params![tgt_subj], |er| er.get(0)).unwrap_or_else(|_| tgt_subj.clone());
        let subj_exists: i64 = conn.query_row("SELECT COUNT(*) FROM entities WHERE entity_id=?1", params![tgt_subj], |er| er.get(0)).unwrap_or(0);
        if subj_exists == 0 {
            conn.execute(
                "INSERT INTO entities(entity_id, space_id, entity_type, canonical_name, normalized_name, created_at) VALUES(?1,?2,'Entity',?3,?4,?5) ON CONFLICT(entity_id) DO NOTHING",
                params![tgt_subj, target_space_id.to_string(), ename.chars().take(512).collect::<String>(), format!("{}{}", ename.chars().take(120).collect::<String>(), &tgt_subj[..6.min(tgt_subj.len())]), now],
            )?;
        }

        let (tgt_oe, ov_json_str) = if r.pointer("/object/kind").and_then(Value::as_str) == Some("entity") {
            if let Some(oe_s) = r.pointer("/object/entity_id").and_then(Value::as_str) {
                let m_oe = map_u(&id_map, oe_s);
                let oe_exists: i64 = conn.query_row("SELECT COUNT(*) FROM entities WHERE entity_id=?1", params![m_oe], |er| er.get(0)).unwrap_or(0);
                if oe_exists == 0 {
                    conn.execute(
                        "INSERT INTO entities(entity_id, space_id, entity_type, canonical_name, normalized_name, created_at) VALUES(?1,?2,'Entity',?3,?4,?5) ON CONFLICT(entity_id) DO NOTHING",
                        params![m_oe, target_space_id.to_string(), m_oe, m_oe, now],
                    )?;
                }
                (Some(m_oe), None)
            } else {
                (None, Some(Value::String(String::new()).to_string()))
            }
        } else {
            let v = r.pointer("/object/value").cloned().unwrap_or(Value::String(String::new()));
            (None, Some(v.to_string()))
        };

        let scope = r.get("scope").cloned().filter(|s| s.is_object()).unwrap_or_else(|| json!({}));
        let scope_h = scope_hash(&scope).unwrap_or_else(|_| r["scope_hash"].as_str().unwrap_or("").to_string());
        let vf = micros_of(r.pointer("/valid_during/from").and_then(Value::as_str).unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        let vt_raw = micros_opt_val(r.pointer("/valid_during/to").unwrap_or(&Value::Null))?;
        let vt = vt_raw.filter(|t| t.as_str() > vf.as_str());
        let ref_t = micros_of(r["reference_time"].as_str().unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        let created_at = micros_of(r["created_at"].as_str().unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        let slot_id = r.get("slot_id").and_then(Value::as_str).map(str::to_string);
        let pred = r["predicate_id"].as_str().unwrap_or("fact").to_string();

        let n = conn.execute(
            "INSERT INTO assertion_revisions(revision_id, assertion_id, space_id, slot_id, subject_entity_id, predicate_id, object_entity_id, object_value_json, scope_json, scope_hash, valid_from, valid_to, time_precision, time_text, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, source_committed_at, import_batch_id, created_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23) ON CONFLICT(revision_id) DO NOTHING",
            params![
                tgt_rid, tgt_aid, target_space_id.to_string(), slot_id, tgt_subj, pred, tgt_oe, ov_json_str,
                scope.to_string(), scope_h, vf, vt, r["time_precision"].as_str().unwrap_or("instant"),
                r.get("time_text").and_then(Value::as_str), ref_t,
                r["modality"].as_str().unwrap_or("actual"), r["polarity"].as_str().unwrap_or("positive"),
                r["confidence"].as_f64().unwrap_or(0.8).clamp(0.0, 1.0),
                r["status"].as_str().unwrap_or("active"), r["epistemic_origin"].as_str().unwrap_or("imported"),
                created_at, plan_id_s, created_at,
            ],
        )?;
        all_target_rev_ids.insert(tgt_rid.clone());
        if n > 0 {
            bump_count(&mut inserted_counts, "assertion_revisions");
            let ov_parsed: Option<Value> = ov_json_str.as_deref().and_then(|s| serde_json::from_str(s).ok());
            let ft = fact_text_repr(&pred, tgt_oe.and_then(|s| Uuid::parse_str(&s).ok()), &ov_parsed, conn, target_space_id);
            upsert_search_doc(conn, "fact", &tgt_rid, &pred, &ft)?;
        }
    }

    // Branch events: full historical fold for new space; latest-state replay on import commit for merge.
    let mut bae_inserted = 0usize;
    if is_new_space {
        let mut seen_pk: HashSet<(String, String, i64)> = HashSet::new();
        for r in iter_package_records(staging_dir, "branch_history_entry") {
        let r = r?;
            let src_bid_s = r["branch_id"].as_str().unwrap_or("").to_string();
            let Ok(src_bid) = Uuid::parse_str(&src_bid_s) else { continue };
            if !imported_branch_src_ids.contains(&src_bid) {
                continue;
            }
            let tgt_bid_s = map_u(&id_map, &src_bid_s);
            let tgt_aid_s = map_u(&id_map, r["assertion_id"].as_str().unwrap_or(""));
            let lf_src = r["local_seq_from"].as_i64().unwrap_or(1);
            let tgt_ls = seq_map.get(&(src_bid_s.clone(), lf_src)).copied().unwrap_or(lf_src).max(1);
            if !seen_pk.insert((tgt_bid_s.clone(), tgt_aid_s.clone(), tgt_ls)) {
                continue;
            }
            let st_raw = r["state"].as_str().unwrap_or("active").to_string();
            let rid_mapped = r.get("revision_id").and_then(Value::as_str).map(|s| map_u(&id_map, s));
            let (eff_rid, eff_state): (Option<String>, String) = if st_raw == "retracted" || rid_mapped.is_none() {
                (None, "retracted".into())
            } else if let Some(rid) = rid_mapped {
                if all_target_rev_ids.contains(&rid) { (Some(rid), st_raw) } else { (None, "retracted".into()) }
            } else {
                (None, "retracted".into())
            };
            let commit_for_ev = commit_by_branch_seq.get(&(tgt_bid_s.clone(), tgt_ls)).cloned().unwrap_or_else(|| import_cid_str.clone());
            let tx_from = micros_of(r["tx_from"].as_str().unwrap_or(&now)).unwrap_or_else(|_| now.clone());
            if let (Ok(tbid_u), Ok(aid_u)) = (Uuid::parse_str(&tgt_bid_s), Uuid::parse_str(&tgt_aid_s)) {
                append_branch_event(
                    conn, target_space_id, tbid_u, aid_u, tgt_ls,
                    eff_rid.as_deref().and_then(|s| Uuid::parse_str(s).ok()), &eff_state,
                    Uuid::parse_str(&commit_for_ev).unwrap_or(import_receipt.commit_id), &tx_from,
                )?;
                bae_inserted += 1;
                *inserted_counts.entry("branch_assertion_events".to_string()).or_insert(0i64) += 1;
            }
        }
    } else {
        let mut latest_map: HashMap<String, (Option<String>, String)> = HashMap::new();
        let mut best_lf: HashMap<String, i64> = HashMap::new();
        for row in iter_package_records(staging_dir, "branch_history_entry") {
            let r = row?;
            let aid_t = map_u(&id_map, r["assertion_id"].as_str().unwrap_or(""));
            let lf = r["local_seq_from"].as_i64().unwrap_or(0);
            let replace = best_lf.get(&aid_t).map(|prev| lf >= *prev).unwrap_or(true);
            if replace {
                best_lf.insert(aid_t.clone(), lf);
                let st = r["state"].as_str().unwrap_or("active").to_string();
                let rid = r.get("revision_id").and_then(Value::as_str).map(|s| map_u(&id_map, s));
                latest_map.insert(aid_t, (rid, st));
            }
        }
        if latest_map.is_empty() {
            for r in iter_package_records(staging_dir, "assertion_revision") {
                let r = r?;
                if r["status"].as_str() != Some("candidate") {
                    if let (Some(aid_s), Some(rid_s)) = (r["assertion_id"].as_str(), r["revision_id"].as_str()) {
                        latest_map.insert(map_u(&id_map, aid_s), (Some(map_u(&id_map, rid_s)), r["status"].as_str().unwrap_or("active").to_string()));
                    }
                }
            }
        }
        for (aid_t, (rid_o, st)) in latest_map {
            let (er, es) = if st == "retracted" || st == "superseded" || rid_o.is_none() {
                (None, "retracted".to_string())
            } else {
                (rid_o.filter(|r| all_target_rev_ids.contains(r)), if st == "disputed" { "contested".to_string() } else { st })
            };
            let es_final = if er.is_none() { "retracted".to_string() } else { es };
            if let Ok(aid_u) = Uuid::parse_str(&aid_t) {
                let rid_u = er.as_deref().and_then(|s| Uuid::parse_str(s).ok());
                append_branch_event(conn, target_space_id, actual_default_branch, aid_u, import_ls, rid_u, &es_final, import_receipt.commit_id, &now)?;
                bae_inserted += 1;
                *inserted_counts.entry("branch_assertion_events".to_string()).or_insert(0i64) += 1;
            }
        }
    }

    // Evidence links & revision links.
    for r in iter_package_records(staging_dir, "evidence_link") {
        let r = r?;
        let rev_t = map_u(&id_map, r["revision_id"].as_str().unwrap_or(""));
        let ep_t = map_u(&id_map, r["episode_id"].as_str().unwrap_or(""));
        if !all_target_rev_ids.contains(&rev_t) {
            continue;
        }
        let ev_exists: i64 = conn.query_row("SELECT COUNT(*) FROM episodes WHERE episode_id=?1", params![ep_t], |er| er.get(0)).unwrap_or(0);
        if ev_exists == 0 {
            continue;
        }
        let ev_id_src = r["evidence_id"].as_str().unwrap_or("");
        let ev_id_t = map_u(&id_map, ev_id_src);
        let ev_id_final = Uuid::parse_str(&ev_id_t).map(|u| u.to_string()).unwrap_or_else(|_| Uuid::now_v7().to_string());
        let n = conn.execute(
            "INSERT INTO evidence_links(evidence_id, space_id, revision_id, episode_id, role, span_start, span_end, quote_sha256, created_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(evidence_id) DO NOTHING",
            params![
                ev_id_final, target_space_id.to_string(), rev_t, ep_t, r["role"].as_str().unwrap_or("supports"),
                r.get("span_start").and_then(Value::as_i64), r.get("span_end").and_then(Value::as_i64),
                r.get("quote_sha256").and_then(Value::as_str), now,
            ],
        )?;
        if n > 0 {
            bump_count(&mut inserted_counts, "evidence_links");
        }
    }
    for r in iter_package_records(staging_dir, "revision_link") {
        let r = r?;
        let fr = map_u(&id_map, r["from_revision_id"].as_str().unwrap_or(""));
        let to = map_u(&id_map, r["to_revision_id"].as_str().unwrap_or(""));
        if fr == to || !all_target_rev_ids.contains(&fr) || !all_target_rev_ids.contains(&to) {
            continue;
        }
        let n = conn.execute(
            "INSERT INTO revision_links(from_revision_id, to_revision_id, link_type, created_by, created_at, space_id) \
             VALUES(?1,?2,?3,'local:owner',?4,?5) ON CONFLICT(from_revision_id, to_revision_id, link_type) DO NOTHING",
            params![fr, to, r["link_type"].as_str().unwrap_or("SUPERSEDES"), micros_of(r["created_at"].as_str().unwrap_or(&now)).unwrap_or_else(|_| now.clone()), target_space_id.to_string()],
        )?;
        if n > 0 {
            bump_count(&mut inserted_counts, "revision_links");
        }
    }

    // Procedures (ADR-005: all imported skills forced candidate + user_approval pending activation).
    let mut proc_parent_seen: HashMap<String, (String, i64, String)> = HashMap::new(); // pid -> (best_name, best_ver, pvid)
    let mut skills_candidate_count = 0i64;
    for r in iter_package_records(staging_dir, "procedure_version") {
        let r = r?;
        let pid_t = map_u(&id_map, r["procedure_id"].as_str().unwrap_or(""));
        let pvid_t = map_u(&id_map, r["procedure_version_id"].as_str().unwrap_or(""));
        let name_raw = r["name"].as_str().unwrap_or("imported-skill").to_string();
        let mut name = name_raw;
        if !name.chars().next().map(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).unwrap_or(false) {
            name = format!("skill-{name}");
        }
        let desc_raw = r["display_description"].as_str().unwrap_or("Imported skill").to_string();
        let desc: String = {
            let t: String = desc_raw.chars().take(1024).collect();
            if t.is_empty() { name.clone() } else { t }
        };
        let skill_files = r.get("skill_files").and_then(Value::as_array).cloned();
        let sm_json: Option<String> = if skill_files.is_some() || r["kind"].as_str() == Some("skill_package") {
            Some(json!({
                "files": skill_files.unwrap_or_default(),
                "compatibility": r.get("compatibility").and_then(Value::as_str).unwrap_or("agent-skills-v1"),
            }).to_string())
        } else { None };
        let created_at = micros_of(r["created_at"].as_str().unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        let fallback_iso = chrono::DateTime::parse_from_rfc3339(&created_at).map(|d| d.with_timezone(&chrono::Utc).to_rfc3339()).unwrap_or_else(|_| chrono::Utc::now().to_rfc3339());
        let act = normalize_procedure_activation(None, r["risk_tier"].as_str().unwrap_or("read_only"), r["origin_trust_tier"].as_str().unwrap_or("external_untrusted"), "candidate", "local:owner", &fallback_iso);
        let valid_from = micros_of(r.pointer("/valid_during/from").and_then(Value::as_str).unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        let valid_to = micros_opt_val(r.pointer("/valid_during/to").unwrap_or(&Value::Null))?.filter(|t| t.as_str() > valid_from.as_str());
        let drv_rev: Vec<String> = r["derived_from_revision_ids"].as_array().into_iter().flatten().filter_map(Value::as_str)
            .map(|s| map_u(&id_map, s)).filter(|s| all_target_rev_ids.contains(s)).collect();
        let drv_ep: Vec<String> = r["derived_from_episode_ids"].as_array().into_iter().flatten().filter_map(Value::as_str)
            .map(|s| map_u(&id_map, s)).collect();
        let vseq = r["version_seq"].as_i64().unwrap_or(1).max(1);

        let live_drv_ep: i64 = if drv_ep.is_empty() {
            0
        } else {
            let drv_json = serde_json::to_string(&drv_ep).unwrap_or_else(|_| "[]".into());
            conn.query_row(
                "SELECT COUNT(*) FROM episodes WHERE space_id=?1 AND erased_at IS NULL AND episode_id IN (SELECT value FROM json_each(?2))",
                params![target_space_id.to_string(), drv_json], |r| r.get(0),
            )?
        };
        let import_status = memtrace_core::erasure::imported_procedure_status(
            r["status"].as_str().unwrap_or("candidate"),
            !drv_ep.is_empty() && live_drv_ep < drv_ep.len() as i64,
        );
        let act_opt: Option<String> = if import_status == "candidate" { Some(act.to_string()) } else { None };
        let n = conn.execute(
            "INSERT INTO procedure_versions(procedure_version_id, procedure_id, space_id, version_seq, name, display_description, kind, status, risk_tier, origin_trust_tier, target_role, scope_json, rule_json, workflow_json, skill_manifest_json, stats_json, derived_from_revision_ids_json, derived_from_episode_ids_json, created_by, activation_json, valid_from, valid_to, created_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?22,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,'local:owner',?18,?19,?20,?21) ON CONFLICT(procedure_version_id) DO NOTHING",
            params![
                pvid_t, pid_t, target_space_id.to_string(), vseq, name, desc, r["kind"].as_str().unwrap_or("rule"),
                r["risk_tier"].as_str().unwrap_or("read_only"), r["origin_trust_tier"].as_str().unwrap_or("external_untrusted"),
                r["target_role"].as_str().unwrap_or("any"), r.get("scope").cloned().unwrap_or_else(|| json!({})).to_string(),
                r.get("rule").filter(|v| v.is_object()).map(|v| normalize_rule_json(Some(v), &desc).to_string()),
                r.get("workflow").filter(|v| v.is_object()).map(|v| v.to_string()),
                sm_json, normalize_stats_json(&r["stats"]).to_string(),
                serde_json::to_string(&drv_rev).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&drv_ep).unwrap_or_else(|_| "[]".into()),
                act_opt, valid_from, valid_to, created_at, import_status,
            ],
        )?;
        if n > 0 {
            bump_count(&mut inserted_counts, "procedure_versions");
            if import_status == "candidate" {
                skills_candidate_count += 1;
            }
            upsert_search_doc(conn, "procedure", &pvid_t, &name, &desc)?;
            let entry = proc_parent_seen.entry(pid_t.clone()).or_insert((name.clone(), 0, pvid_t.clone()));
            if vseq >= entry.1 {
                entry.1 = vseq;
                entry.2 = pvid_t.clone();
            }
            if entry.0.is_empty() {
                entry.0 = name.clone();
            }
        }
    }
    for (pid_t, (name, _ver, pvid_best)) in &proc_parent_seen {
        // Ensure parent procedures row with unique (space_id, name).
        let mut pname = name.clone();
        let mut suffix = 0usize;
        loop {
            let exists_same: i64 = conn.query_row(
                "SELECT COUNT(*) FROM procedures WHERE space_id=?1 AND name=?2 AND procedure_id=?3",
                params![target_space_id.to_string(), pname, pid_t],
                |r| r.get(0),
            ).unwrap_or(0);
            if exists_same > 0 {
                break;
            }
            let used_other: i64 = conn.query_row(
                "SELECT COUNT(*) FROM procedures WHERE space_id=?1 AND name=?2",
                params![target_space_id.to_string(), pname],
                |r| r.get(0),
            ).unwrap_or(0);
            if used_other == 0 {
                break;
            }
            suffix += 1;
            pname = format!("{}-{}", name.chars().take(50).collect::<String>(), suffix);
        }
        let n = conn.execute(
            "INSERT INTO procedures(space_id, procedure_id, name, current_version_id, created_at) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(space_id, procedure_id) DO NOTHING",
            params![target_space_id.to_string(), pid_t, pname, pvid_best, now],
        )?;
        if n > 0 {
            bump_count(&mut inserted_counts, "procedures");
        }
        // Also insert any procedure parents that had 0 inserted versions? parent loop covers all with n>0.
    }

    // Context blocks.
    for r in iter_package_records(staging_dir, "context_block") {
        let r = r?;
        let bid_t = map_u(&id_map, r["block_id"].as_str().unwrap_or(""));
        let updated = micros_of(r["updated_at"].as_str().unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        let label: String = {
            let t: String = r["label"].as_str().unwrap_or("block").chars().take(64).collect();
            if t.is_empty() { "block".into() } else { t }
        };
        let n = conn.execute(
            "INSERT INTO context_blocks(block_id, space_id, scope, session_id, label, content, token_limit, pinned, write_policy, version, updated_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'owner_only',?9,?10) ON CONFLICT(block_id) DO NOTHING",
            params![
                bid_t, target_space_id.to_string(), r["scope"].as_str().unwrap_or("space"),
                r.get("session_id").and_then(Value::as_str), label,
                r["content"].as_str().unwrap_or("").chars().take(32768).collect::<String>(),
                r["token_limit"].as_i64().unwrap_or(512).clamp(1, 32768),
                if r["pinned"].as_bool().unwrap_or(false) { 1 } else { 0 },
                r["version"].as_i64().unwrap_or(1).max(1), updated,
            ],
        )?;
        if n > 0 {
            bump_count(&mut inserted_counts, "context_blocks");
        }
    }

    // Observations (latest per observation_id per package semantics -> version_seq assigned in target space).
    for r in iter_package_records(staging_dir, "observation_revision") {
        let r = r?;
        let oid_t = map_u(&id_map, r["observation_id"].as_str().unwrap_or(""));
        let rev_t = map_u(&id_map, r["revision_id"].as_str().unwrap_or(""));
        let sup: Vec<String> = r["supporting_revision_ids"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|s| map_u(&id_map, s)).filter(|s| all_target_rev_ids.contains(s)).collect();
        let con: Vec<String> = r["contradicting_revision_ids"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|s| map_u(&id_map, s)).filter(|s| all_target_rev_ids.contains(s)).collect();
        let roots: Vec<String> = r["root_episode_ids"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|s| map_u(&id_map, s)).collect();
        let root_count = roots.len() as i64;
        let ver: i64 = conn.query_row("SELECT COALESCE(MAX(version_seq),0)+1 FROM observations WHERE space_id=?1 AND observation_id=?2", params![target_space_id.to_string(), oid_t], |r| r.get(0))?;
        let rev_for_col = if !rev_t.is_empty() { rev_t } else { import_cid_str.clone() };
        let valid_from = micros_of(r.pointer("/valid_during/from").and_then(Value::as_str).unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        let valid_to = micros_opt_val(r.pointer("/valid_during/to").unwrap_or(&Value::Null))?.filter(|t| t.as_str() > valid_from.as_str());
        let n = conn.execute(
            "INSERT INTO observations(space_id, observation_id, version_seq, revision_id, statement, supporting_revision_ids_json, contradicting_revision_ids_json, root_episode_ids_json, root_proof_count, confidence, valid_from, valid_to, status, covered_commit_id, created_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15) ON CONFLICT(space_id, observation_id, version_seq) DO NOTHING",
            params![
                target_space_id.to_string(), oid_t, ver, rev_for_col, r["statement"].as_str().unwrap_or("observation"),
                serde_json::to_string(&sup).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&con).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&roots).unwrap_or_else(|_| "[]".into()),
                root_count, r["confidence"].as_f64().unwrap_or(0.5).clamp(0.0, 1.0), valid_from, valid_to,
                r["status"].as_str().unwrap_or("active"), import_cid_str, now,
            ],
        )?;
        if n > 0 {
            bump_count(&mut inserted_counts, "observations");
        }
    }

    // Vectors: reuse only exact dim + fingerprint matches; reembed remainder via sync hash or async jobs.
    let src_fp = manifest["embedding_models"].as_array().and_then(|a| a.first())
        .and_then(|m| m.get("fingerprint_sha256")).and_then(Value::as_str).unwrap_or("");
    let mut reused_local: HashSet<(String, String)> = HashSet::new();
    for_each_staging_vector_row(staging_dir, |vr| {
        if vr.dim as usize != prof_local.dim as usize || vr.values.len() != vr.dim as usize || vr.values.is_empty() {
            return Ok(());
        }
        if src_fp != prof_local.fingerprint_sha256 || vr.model_fingerprint != prof_local.fingerprint_sha256 {
            return Ok(());
        }
        let kind_local = match vr.source_item_kind.as_str() {
            "assertion_revision" => "fact",
            "episode" => "episode",
            _ => return Ok(()),
        };
        let tgt_id = map_u(&id_map, &vr.source_item_id.to_string());
        if kind_local == "episode" {
            let alive: i64 = conn.query_row("SELECT COUNT(*) FROM episodes WHERE episode_id=?1 AND erased_at IS NULL", params![tgt_id], |r| r.get(0)).unwrap_or(0);
            if alive == 0 { return Ok(()); }
        } else if !all_target_rev_ids.contains(&tgt_id) {
            return Ok(());
        }
        let blob = floats_to_le_blob(&vr.values);
        let key_str = format!("{}:{}", kind_local, tgt_id);
        conn.execute(
            "INSERT INTO embeddings(item_kind, item_id, model_profile_id, model_fingerprint, dim, vector_le_f32, source_text_sha256, updated_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(item_kind, item_id, model_profile_id) DO UPDATE SET vector_le_f32=excluded.vector_le_f32, model_fingerprint=excluded.model_fingerprint, dim=excluded.dim, updated_at=excluded.updated_at",
            params![kind_local, tgt_id, prof_local.model_profile_id, prof_local.fingerprint_sha256, prof_local.dim as i64, blob, sha_tag(key_str.as_bytes()), now],
        )?;
        reused_local.insert((kind_local.to_string(), tgt_id));
        Ok(())
    })?;
    drop(all_target_rev_ids);
    let reused_count = reused_local.len() as i64;

    // Collect items needing reembed (not in reused_local).
    let mut to_embed: Vec<(String, String, String)> = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT episode_id, COALESCE(json_extract(content_json,'$.inline_text'),'') FROM episodes WHERE space_id=?1 AND import_batch_id=?2 AND erased_at IS NULL")?;
        let rows = stmt.query_map(params![target_space_id.to_string(), plan_id_s], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for r in rows.flatten() {
            if !reused_local.contains(&("episode".to_string(), r.0.clone())) {
                to_embed.push(("episode".to_string(), r.0, r.1));
            }
        }
    }
    {
        let mut stmt = conn.prepare("SELECT revision_id, predicate_id, object_entity_id, object_value_json FROM assertion_revisions WHERE space_id=?1 AND import_batch_id=?2")?;
        let rows = stmt.query_map(params![target_space_id.to_string(), plan_id_s], |r| Ok((
            r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?,
        )))?;
        for r in rows.flatten() {
            if !reused_local.contains(&("fact".to_string(), r.0.clone())) {
                let oe_u = r.2.as_deref().and_then(|s| Uuid::parse_str(s).ok());
                let ov: Option<Value> = r.3.as_deref().and_then(|s| serde_json::from_str(s).ok());
                let ft = fact_text_repr(&r.1, oe_u, &ov, conn, target_space_id);
                to_embed.push(("fact".to_string(), r.0, ft));
            }
        }
    }
    drop(reused_local);
    let reembed_target_total = to_embed.len() as i64;
    let mut sync_embedded = 0i64;
    let mut enqueued_jobs = 0i64;
    if prof_local.provider == "local-deterministic" {
        for chunk in to_embed.chunks(128) {
            let texts: Vec<String> = chunk.iter().map(|x| x.2.clone()).collect();
            let vecs = memtrace_core::embed_hash::embed_feature_hash(&texts, prof_local.dim as usize);
            for ((ik, iid, txt), v) in chunk.iter().zip(vecs) {
                if v.len() != prof_local.dim as usize { continue; }
                let blob = floats_to_le_blob(&v);
                conn.execute(
                    "INSERT INTO embeddings(item_kind, item_id, model_profile_id, model_fingerprint, dim, vector_le_f32, source_text_sha256, updated_at) \
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(item_kind, item_id, model_profile_id) DO UPDATE SET vector_le_f32=excluded.vector_le_f32, model_fingerprint=excluded.model_fingerprint, dim=excluded.dim, source_text_sha256=excluded.source_text_sha256, updated_at=excluded.updated_at",
                    params![ik, iid, prof_local.model_profile_id, prof_local.fingerprint_sha256, prof_local.dim as i64, blob, sha_tag(txt.as_bytes()), now],
                )?;
                sync_embedded += 1;
            }
        }
    } else {
        for (ik, iid, txt) in &to_embed {
            if txt.is_empty() { continue; }
            if crate::jobs::enqueue_embed_job(conn, target_space_id, ik, iid, &prof_local.model_profile_id, txt)?.is_some() {
                enqueued_jobs += 1;
            }
        }
    }
    let reembed_pending = if prof_local.provider == "local-deterministic" { (reembed_target_total - sync_embedded).max(0) } else { reembed_target_total };
    let vector_mode = if reembed_pending == 0 && reused_count > 0 { "reuse_vectors" } else { "reembed_only" };

    // Origin identity map rows (our live mapping set + incoming package origin entries for this source).
    let mut source_kind_labels: HashMap<String, String> = HashMap::new();
    let kind_field_pairs: &[(&str, &[(&str, &str)])] = &[
        ("branch", &[("branch_id", "branch")]),
        ("commit", &[("commit_id", "commit")]),
        ("entity", &[("entity_id", "entity")]),
        ("episode", &[("episode_id", "episode")]),
        ("assertion_revision", &[("revision_id", "revision"), ("assertion_id", "assertion")]),
        ("evidence_link", &[("evidence_id", "evidence")]),
        ("procedure_version", &[("procedure_id", "procedure"), ("procedure_version_id", "procedure_version")]),
        ("observation_revision", &[("observation_id", "observation")]),
        ("context_block", &[("block_id", "block")]),
    ];
    for (rt, pairs) in kind_field_pairs {
        for row in iter_package_records(staging_dir, rt) {
            let r = row?;
            for (k, lbl) in pairs.iter() {
                if let Some(s) = r.get(*k).and_then(Value::as_str) {
                    if Uuid::parse_str(s).is_ok() {
                        source_kind_labels.entry(s.to_string()).or_insert_with(|| (*lbl).to_string());
                    }
                }
            }
        }
    }

    let mut expected_src_keys: BTreeSet<String> = BTreeSet::new();
    expected_src_keys.insert(source_space_id.to_string());
    // Space mapping row.
    conn.execute(
        "INSERT INTO origin_identity_map(space_id, origin_namespace, source_space_id, source_id, target_id, item_kind, mapped_at) \
         VALUES(?1,?2,?3,?4,?5,'space',?6) ON CONFLICT(space_id, origin_namespace, source_space_id, source_id) DO NOTHING",
        params![target_space_id.to_string(), origin_ns, source_space_id.to_string(), source_space_id.to_string(), target_space_id.to_string(), now],
    )?;

    for (src, tgt) in &id_map {
        let (Ok(su), Ok(tu)) = (Uuid::parse_str(src), Uuid::parse_str(tgt)) else { continue };
        let lbl = source_kind_labels.get(&su.to_string()).cloned().unwrap_or_else(|| "entity".to_string());
        conn.execute(
            "INSERT INTO origin_identity_map(space_id, origin_namespace, source_space_id, source_id, target_id, item_kind, mapped_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(space_id, origin_namespace, source_space_id, source_id) DO NOTHING",
            params![target_space_id.to_string(), origin_ns, source_space_id.to_string(), su.to_string(), tu.to_string(), lbl, now],
        )?;
        expected_src_keys.insert(su.to_string());
    }
    drop(source_kind_labels);

    // Preserve incoming origin_identity_map_entry rows under their own origin namespaces (same origin deduped by PK).
    for r in iter_package_records(staging_dir, "origin_identity_map_entry") {
        let r = r?;
        let r_on = r["origin_namespace"].as_str().unwrap_or("").chars().take(256).collect::<String>();
        let (Ok(r_sp), Ok(r_src), Ok(r_tgt)) = (
            Uuid::parse_str(r["source_space_id"].as_str().unwrap_or("")),
            Uuid::parse_str(r["source_id"].as_str().unwrap_or("")),
            Uuid::parse_str(r["target_id"].as_str().unwrap_or("")),
        ) else { continue };
        if r_on.is_empty() { continue; }
        let item_kind = {
            let ik = r["item_kind"].as_str().unwrap_or("entity").to_string();
            if crate::mtrace_export::clean_lower_snake(&ik, 1) { ik } else { "entity".to_string() }
        };
        let mapped_at = micros_of(r["mapped_at"].as_str().unwrap_or(&now)).unwrap_or_else(|_| now.clone());
        if r_on == origin_ns && r_sp == source_space_id {
            // Same origin key: target mapping is ours (id_map authoritative); count only if source_id in our set or insert new source_id into expected set.
            let src_s = r_src.to_string();
            let tgt_for_insert = map_u(&id_map, &src_s);
            let is_new_key = !expected_src_keys.contains(&src_s);
            conn.execute(
                "INSERT INTO origin_identity_map(space_id, origin_namespace, source_space_id, source_id, target_id, item_kind, mapped_at) \
                 VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(space_id, origin_namespace, source_space_id, source_id) DO NOTHING",
                params![target_space_id.to_string(), origin_ns, source_space_id.to_string(), src_s, tgt_for_insert, item_kind, mapped_at],
            )?;
            if is_new_key {
                expected_src_keys.insert(src_s);
            }
        } else {
            conn.execute(
                "INSERT INTO origin_identity_map(space_id, origin_namespace, source_space_id, source_id, target_id, item_kind, mapped_at) \
                 VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(space_id, origin_namespace, source_space_id, source_id) DO NOTHING",
                params![target_space_id.to_string(), r_on, r_sp.to_string(), r_src.to_string(), r_tgt.to_string(), item_kind, mapped_at],
            )?;
        }
    }

    let actual_origin_rows_for_origin: i64 = conn.query_row(
        "SELECT COUNT(*) FROM origin_identity_map WHERE space_id=?1 AND origin_namespace=?2 AND source_space_id=?3",
        params![target_space_id.to_string(), origin_ns, source_space_id.to_string()],
        |r| r.get(0),
    )?;
    if actual_origin_rows_for_origin != expected_src_keys.len() as i64 {
        return Err(PersonalError::internal(format!(
            "origin_identity_map consistency check failed: expected {} mapping rows for this import, found {actual_origin_rows_for_origin}",
            expected_src_keys.len()
        )));
    }
    let expected_src_keys_len = expected_src_keys.len();
    drop(expected_src_keys);
    // Verify every id_map mapping persisted exactly as planned: one aggregate SQL pass via json_each
    // (PK uniqueness on (space_id, origin_namespace, source_space_id, source_id) makes matched-count
    // equality with id_map.len() equivalent to every mapping matching). On mismatch, fall back to the
    // per-entry scan to produce the exact detailed error message.
    let map_pairs_json = serde_json::to_string(&id_map).map_err(|e| PersonalError::internal(e.to_string()))?;
    let matched_pairs: i64 = conn.query_row(
        "SELECT COUNT(*) FROM json_each(?1) j CROSS JOIN origin_identity_map o WHERE o.space_id=?2 AND o.origin_namespace=?3 AND o.source_space_id=?4 AND o.source_id=j.key AND o.target_id=j.value",
        params![map_pairs_json, target_space_id.to_string(), origin_ns, source_space_id.to_string()],
        |r| r.get(0),
    )?;
    drop(map_pairs_json);
    if matched_pairs as usize != id_map.len() {
        for (src, tgt) in &id_map {
            let stored_t: Option<String> = conn.query_row(
                "SELECT target_id FROM origin_identity_map WHERE space_id=?1 AND origin_namespace=?2 AND source_space_id=?3 AND source_id=?4",
                params![target_space_id.to_string(), origin_ns, source_space_id.to_string(), src],
                |r| r.get(0),
            ).ok();
            if stored_t.as_deref() != Some(tgt.as_str()) {
                return Err(PersonalError::internal(format!("origin_identity_map target mismatch for source {src}: stored {stored_t:?}, expected {tgt}")));
            }
        }
        return Err(PersonalError::internal("origin_identity_map verification count mismatch"));
    }

    append_audit(conn, tenant_id, principal, "import.apply", Some(target_space_id), Some("import_plan"), Some(&plan_id_s), "allow")?;

    let mut counts_obj = serde_json::Map::new();
    for (k, v) in &inserted_counts {
        counts_obj.insert(k.clone(), json!(v));
    }
    counts_obj.insert("branch_assertion_events".into(), json!(bae_inserted));

    let skills_count_report = skills_candidate_count;
    let receipt = json!({
        "status": "completed",
        "import_plan_id": plan_id,
        "plan_hash": plan_doc["plan_hash"],
        "report": {
            "target_space_id": target_space_id,
            "target_branch_id": actual_default_branch,
            "target_commit_id": import_receipt.commit_id,
            "import_commit_id": import_receipt.commit_id,
            "space_seq": import_receipt.space_seq,
            "local_seq": import_ls,
            "inserted": Value::Object(counts_obj),
            "published_assertion_events": bae_inserted,
            "origin_identity_map_rows": actual_origin_rows_for_origin,
            "origin_identity_map_expected": expected_src_keys_len,
            "origin_identity_map_verified": true,
            "vector_restore": {
                "mode": vector_mode,
                "reuse_items": reused_count,
                "reused_vectors": reused_count,
                "reembed_items": reembed_pending,
                "reembed_planned_total": reembed_target_total,
                "reembedded_sync": sync_embedded,
                "enqueued_jobs": enqueued_jobs,
                "llm_extract_calls": 0,
            },
            "skills_imported_status": "candidate",
            "skills_imported_candidate_count": skills_count_report,
            "signer_key_id": plan_doc["signer"]["key_id"],
            "origin_namespace": origin_ns,
            "source_space_id": source_space_id,
            "import_plan_id": plan_id_s,
            "idempotent_replay": false,
        }
    });

    let mut stored_plan = plan_doc.clone();
    stored_plan["receipt"] = receipt.clone();
    conn.execute(
        "UPDATE import_plans SET status='completed', completed_at=?1, plan_json=?2 WHERE import_plan_id=?3",
        params![now, serde_json::to_string(&stored_plan).map_err(|e| PersonalError::internal(e.to_string()))?, plan_id_s],
    )?;

    Ok(receipt)
}

impl PersonalEngine {
    pub async fn tool_transfer(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("");
        match action {
            "export_plan" => {
                auth.require_scope(ScopeName::Export)?;
                let opts = crate::mtrace_export::PersonalExportOptions {
                    space_id: input.get("space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()),
                    branch_id: input.get("branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()),
                    include_vectors: input.get("include_vectors").and_then(Value::as_bool).unwrap_or(true),
                    package_kind: input.get("package_kind").and_then(Value::as_str).unwrap_or("snapshot").to_string(),
                    redaction_profile: input.get("redaction_profile").and_then(Value::as_str).unwrap_or("none").to_string(),
                    sign: true,
                    ..Default::default()
                };
                let (bundle, extra) = crate::mtrace_export::export_personal_bundle(self, &opts).await?;
                let mut report = bundle.report.clone();
                if let (Some(r), Some(e)) = (report.as_object_mut(), extra.as_object()) {
                    for (k, v) in e {
                        r.insert(k.clone(), v.clone());
                    }
                }
                Ok(json!({"status": "planned", "manifest": bundle.manifest, "report": report}))
            }
            "export" => {
                auth.require_scope(ScopeName::Export)?;
                let opts = crate::mtrace_export::PersonalExportOptions {
                    space_id: input.get("space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()),
                    branch_id: input.get("branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()),
                    include_vectors: input.get("include_vectors").and_then(Value::as_bool).unwrap_or(true),
                    package_kind: input.get("package_kind").and_then(Value::as_str).unwrap_or("snapshot").to_string(),
                    redaction_profile: input.get("redaction_profile").and_then(Value::as_str).unwrap_or("none").to_string(),
                    sign: true,
                    ..Default::default()
                };
                let (bundle, extra) = crate::mtrace_export::export_personal_bundle(self, &opts).await?;
                let raw = crate::mtrace_export::pack_export_files(&bundle.files, false, None, &[])?;
                let dest = if let Some(u) = input.get("upload_url").and_then(Value::as_str) {
                    resolve_file_url_or_path(u)?
                } else {
                    DbPaths::from_root(self.root_dir()).root.join("exports").join(format!("{}.mtrace", bundle.manifest["package_id"].as_str().unwrap_or("package")))
                };
                write_file_atomic(&dest, &raw)?;
                crate::mtrace_export::set_restrictive_file_perms(&dest);
                let abs = if dest.is_absolute() { dest.clone() } else { std::env::current_dir()?.join(&dest) };
                let download_url = reqwest::Url::from_file_path(&abs).map(|u| u.to_string()).unwrap_or_else(|_| format!("file://{}", abs.to_string_lossy().replace('\\', "/")));

                let mut report = bundle.report.clone();
                if let (Some(r), Some(e)) = (report.as_object_mut(), extra.as_object()) {
                    for (k, v) in e {
                        r.insert(k.clone(), v.clone());
                    }
                }
                report["local_path"] = json!(abs.to_string_lossy());
                report["package_sha256"] = json!(sha_tag(&raw));
                report["size_bytes"] = json!(raw.len() as u64);
                Ok(json!({
                    "status": "completed",
                    "download_url": download_url,
                    "manifest": bundle.manifest,
                    "report": report,
                }))
            }
            "import_plan" => {
                auth.require_scope(ScopeName::Write)?;
                let u = input.get("upload_url").and_then(Value::as_str)
                    .ok_or_else(|| PersonalError::invalid_params("upload_url required for import_plan via memtrace_transfer"))?;
                let path = resolve_file_url_or_path(u)?;
                let cp_raw = input.get("conflict_policy").and_then(Value::as_str).unwrap_or("into_new_space");
                let opts = ImportPlanOptions {
                    conflict_policy: cp_raw.to_string(),
                    target_space_id: input.get("target_space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()),
                    target_branch_id: input.get("target_branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()),
                    fail_on_conflict: cp_raw == "fail_on_conflict",
                    ..Default::default()
                };
                plan_import_from_path(self, &path, &opts, auth.persona_transfer_authorized).await
            }
            "import" => {
                auth.require_scope(ScopeName::Write)?;
                let dry_run = input.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
                if dry_run {
                    if let (Some(pid_s), Some(ph)) = (input.get("import_plan_id").and_then(Value::as_str), input.get("plan_hash").and_then(Value::as_str)) {
                        let pid = Uuid::parse_str(pid_s).map_err(|_| PersonalError::invalid_params("import_plan_id must be UUID"))?;
                        let mut out = peek_import_plan(self, pid, ph).await?;
                        out["status"] = json!("dry_run");
                        return Ok(out);
                    }
                    let u = input.get("upload_url").and_then(Value::as_str)
                        .ok_or_else(|| PersonalError::invalid_params("upload_url required for dry_run import via upload_url"))?;
                    let path = resolve_file_url_or_path(u)?;
                    let mut opts = ImportPlanOptions::default();
                    if let Some(cp) = input.get("conflict_policy").and_then(Value::as_str) {
                        opts.conflict_policy = cp.to_string();
                    }
                    opts.target_space_id = input.get("target_space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                    let mut out = plan_import_from_path(self, &path, &opts, auth.persona_transfer_authorized).await?;
                    out["status"] = json!("dry_run");
                    return Ok(out);
                }
                let pid_s = input.get("import_plan_id").and_then(Value::as_str)
                    .ok_or_else(|| PersonalError::invalid_params("import_plan_id required for non-dry-run import"))?;
                let plan_id = Uuid::parse_str(pid_s).map_err(|_| PersonalError::invalid_params("import_plan_id must be UUID"))?;
                let ph = input.get("plan_hash").and_then(Value::as_str)
                    .ok_or_else(|| PersonalError::invalid_params("plan_hash required for non-dry-run import"))?;
                execute_import_plan(self, auth, plan_id, ph).await
            }
            other => Err(PersonalError::invalid_params(format!("unknown memtrace_transfer action '{other}'"))),
        }
    }
}
