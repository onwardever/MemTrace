use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::embed::EmbeddingProfile;
use memtrace_core::hash::{sha256_hex, sha_tag, scope_hash};
use memtrace_core::procedure::normalize_procedure_activation;
use memtrace_core::schemas::SchemaRegistry;
use memtrace_core::types::is_valid_principal_ref;

use memtrace_bundle::bundle::{
    encode_subject_refs, iso, iso_micros, normalize_entity_type, ExportRequest, ExportedBundle, RECORD_FILES,
};
use memtrace_bundle::parquet_io::{ParquetVectorBatchWriter, VectorRow};
use memtrace_bundle::verify::{verify_package_files_low_memory, TrustPolicy};

use crate::db::{meta_get, parse_dt, DbPaths};
use crate::engine::PersonalEngine;
use crate::error::{LocalResult, PersonalError};
use crate::transfer_keys::{
    extract_signer_from_manifest_files, load_or_create_signing_identity, local_blob_path, normalize_blob_hex,
    read_local_blob,
};

#[derive(Debug, Clone)]
pub struct PersonalExportOptions {
    pub space_id: Option<Uuid>,
    pub branch_id: Option<Uuid>,
    pub collection_id: Option<Uuid>,
    pub include_vectors: bool,
    pub package_kind: String,
    pub redaction_profile: String,
    pub sign: bool,
    pub origin_namespace: Option<String>,
}

impl Default for PersonalExportOptions {
    fn default() -> Self {
        Self {
            space_id: None,
            branch_id: None,
            collection_id: None,
            include_vectors: true,
            package_kind: "snapshot".to_string(),
            redaction_profile: "none".to_string(),
            sign: true,
            origin_namespace: None,
        }
    }
}

pub fn deterministic_uuid(tag: &str, s: &str) -> Uuid {
    let hex = memtrace_core::hash::sha256_hex(format!("{tag}\u{1}{s}").as_bytes());
    let mut b = [0u8; 16];
    for i in 0..16 {
        b[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap_or(0);
    }
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    Uuid::from_bytes(b)
}

pub fn deterministic_slot_id(subject: Uuid, predicate_id: &str, scope_h: &str) -> String {
    deterministic_uuid("mt-slot-v1", &format!("{subject}|{predicate_id}|{scope_h}")).to_string()
}

pub fn map_epistemic_origin(raw: &str) -> &'static str {
    match raw {
        "observed" => "observed",
        "stated" | "asserted" => "stated",
        "inferred" => "inferred",
        "imported" => "imported",
        "corrected" => "corrected",
        _ => "stated",
    }
}

pub fn map_episode_sensitivity(raw: &str) -> &'static str {
    match raw {
        "public" => "public",
        "internal" | "none" | "" => "internal",
        "confidential" | "low" | "moderate" => "confidential",
        "pii" | "high" | "restricted" => "pii",
        _ => "internal",
    }
}

pub fn clean_principal_ref(s: &str, fallback: &str) -> String {
    if is_valid_principal_ref(s) {
        s.to_string()
    } else {
        fallback.to_string()
    }
}

fn clean_entity_type(raw: &str) -> String {
    let n = normalize_entity_type(raw);
    let mut out = if n.chars().next().map(|c| c.is_ascii_uppercase()).unwrap_or(false) { n } else { format!("E{n}") };
    if out.is_empty() {
        out = "Entity".into();
    }
    out.chars().take(64).collect()
}

fn dt_from_str(s: &str) -> LocalResult<DateTime<Utc>> {
    parse_dt(s)
}

fn iso_s(s: &str) -> LocalResult<String> {
    Ok(iso(dt_from_str(s)?))
}

fn iso_micros_s(s: &str) -> LocalResult<String> {
    Ok(iso_micros(dt_from_str(s)?))
}

fn iso_opt_s(s: Option<&str>) -> LocalResult<Value> {
    match s {
        Some(v) if !v.trim().is_empty() => Ok(json!(iso(dt_from_str(v)?))),
        _ => Ok(Value::Null),
    }
}

fn valid_interval_json(from_s: &str, to_s: Option<&str>) -> LocalResult<Value> {
    let from_iso = iso(dt_from_str(from_s)?);
    let mut to_val = Value::Null;
    if let Some(t) = to_s.filter(|s| !s.trim().is_empty()) {
        if let Ok(t_dt) = dt_from_str(t) {
            let t_iso = iso(t_dt);
            if t_iso > from_iso {
                to_val = json!(t_iso);
            }
        }
    }
    Ok(json!({"from": from_iso, "to": to_val}))
}

fn parse_json_or(s: Option<&str>, default: Value) -> Value {
    s.and_then(|v| serde_json::from_str::<Value>(v).ok()).unwrap_or(default)
}

fn string_array_from_json(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default().into_iter().filter(|s| !s.is_empty()).collect()
}

fn uuid_strings(arr: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for s in arr {
        if let Ok(u) = Uuid::parse_str(s) {
            let k = u.to_string();
            if seen.insert(k.clone()) {
                out.push(k);
            }
        }
    }
    out
}

fn uuid_set_from_strings(arr: &[String]) -> Vec<String> {
    uuid_strings(arr)
}

pub fn clean_lower_snake(s: &str, min_len: usize) -> bool {
    let n = s.chars().count();
    if n < min_len || n > 64 || !s.chars().next().map(|c| c.is_ascii_lowercase()).unwrap_or(false) {
        return false;
    }
    s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub fn normalize_stats_json(v: &Value) -> Value {
    let g = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    json!({
        "helpful_root_count": g("helpful_root_count"),
        "harmful_root_count": g("harmful_root_count"),
        "exposure_count": g("exposure_count"),
        "verified_runs": g("verified_runs"),
    })
}

pub fn normalize_rule_json(raw: Option<&Value>, fallback_desc: &str) -> Value {
    let obj = raw.and_then(Value::as_object);
    let s_field = |k: &str| obj.and_then(|m| m.get(k)).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let desc_field = obj.and_then(|m| m.get("description")).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let cond_raw = s_field("condition");
    let cond: String = if cond_raw.is_empty() { "当上下文中出现与规则相关的任务或约束时".into() } else { cond_raw.chars().take(1024).collect() };
    let b_raw = s_field("boundary");
    let boundary: String = if b_raw.is_empty() { "仅在适用范围内作为行为约束参考，须服从系统安全策略与工具绑定限制".into() } else { b_raw.chars().take(1024).collect() };
    let inst_raw = s_field("instruction");
    let avoid_raw = s_field("avoid");
    let desc_text = if desc_field.is_empty() { fallback_desc.trim().to_string() } else { desc_field };

    let mut out = json!({"condition": cond, "boundary": boundary});
    if !inst_raw.is_empty() {
        out["instruction"] = json!(inst_raw.chars().take(2048).collect::<String>());
    } else if !avoid_raw.is_empty() {
        out["avoid"] = json!(avoid_raw.chars().take(2048).collect::<String>());
    } else {
        let body = if desc_text.is_empty() { "遵循已记录的行为规则".to_string() } else { desc_text.chars().take(2048).collect::<String>() };
        out["instruction"] = json!(body);
    }
    let rat = s_field("rationale");
    if !rat.is_empty() {
        out["rationale"] = json!(rat.chars().take(2048).collect::<String>());
    }
    out
}

fn sanitize_skill_files(raw_files: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for f in raw_files {
        let path = f.get("path").and_then(Value::as_str).unwrap_or("");
        let sha = f.get("sha256").and_then(Value::as_str).unwrap_or("");
        let size = f.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
        let kind = f.get("kind").and_then(Value::as_str).unwrap_or("");
        if path.is_empty() || sha.is_empty() || kind.is_empty() {
            continue;
        }
        out.push(json!({"path": path, "sha256": sha, "size_bytes": size, "kind": kind}));
    }
    out
}

fn push_entity_stub(
    entity_recs: &mut BTreeMap<Uuid, Value>,
    entity_names: &mut HashMap<Uuid, String>,
    eid: Uuid,
    fallback_name: &str,
) {
    if entity_recs.contains_key(&eid) {
        return;
    }
    let clean_name = if fallback_name.trim().is_empty() { eid.to_string() } else { fallback_name.chars().take(512).collect::<String>() };
    entity_names.insert(eid, clean_name.clone());
    entity_recs.insert(eid, json!({
        "record_type": "entity", "record_version": 1, "entity_id": eid,
        "entity_type": "Entity", "canonical_name": clean_name,
        "aliases": [], "external_keys": [], "created_at": iso(Utc::now()),
    }));
}

/// Streams JSONL bytes per record_type while accumulating export rows, avoiding a full
/// in-memory `Vec<serde_json::Value>` tree (which multiplies heap usage by 10x+ on large libraries).
#[derive(Default)]
pub struct JsonlSink {
    buf: Vec<u8>,
    count: usize,
}

impl JsonlSink {
    pub fn push(&mut self, v: Value) {
        let start = self.buf.len();
        if serde_json::to_writer(&mut self.buf, &v).is_ok() {
            self.buf.push(b'\n');
            self.count += 1;
        } else {
            self.buf.truncate(start);
        }
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn transform_rows<F: FnMut(&mut Value)>(&mut self, mut f: F) {
        let mut parsed: Vec<Value> = self.buf.split(|b| *b == b'\n')
            .filter(|l| !l.iter().all(|c| c.is_ascii_whitespace()))
            .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
            .collect();
        for v in &mut parsed {
            f(v);
        }
        self.buf.clear();
        self.count = 0;
        for v in parsed {
            self.push(v);
        }
    }
}

/// Streaming per-line schema validation over JSONL sink buffers (only one row Value in memory at a time).
pub fn validate_jsonl_sinks(map: &BTreeMap<String, JsonlSink>) -> LocalResult<()> {
    let reg = SchemaRegistry::global();
    for (key, sink) in map {
        let mut idx = 0usize;
        for line in sink.buf.split(|b| *b == b'\n') {
            if line.iter().all(|c| c.is_ascii_whitespace()) {
                continue;
            }
            let rec: Value = serde_json::from_slice(line).map_err(|e| {
                PersonalError::business("MTX-EXPORT-SCHEMA", format!("{key} row #{idx} JSON parse failed: {e}"))
            })?;
            let errs = reg.validate_record_by_type(&rec).map_err(PersonalError::from)?;
            if !errs.is_empty() {
                let take: Vec<String> = errs.into_iter().take(6).collect();
                return Err(PersonalError::business(
                    "MTX-EXPORT-SCHEMA",
                    format!("{key} row #{idx} schema validation failed: {}", take.join(" | ")),
                ));
            }
            idx += 1;
        }
    }
    Ok(())
}

/// Builds the exact same manifest/files/checksums/signature layout as
/// `memtrace_bundle::bundle::build_manifest_and_files`, consuming JSONL byte sinks directly.
#[allow(clippy::too_many_arguments)]
fn build_bundle_from_jsonl_sinks(
    mut sinks: BTreeMap<String, JsonlSink>,
    extra_files: BTreeMap<String, Vec<u8>>,
    req: &ExportRequest,
    space_id: Uuid,
    branch_id: Uuid,
    from_commit_id: Option<Uuid>,
    to_commit_id: Uuid,
    origin_namespace: &str,
    signing_private_pem: Option<&str>,
    redaction_loss_report: Option<Value>,
) -> LocalResult<ExportedBundle> {
    let mut files = BTreeMap::new();
    let mut manifest_files = Vec::new();

    for (fname, rtype) in RECORD_FILES {
        let rel = format!("records/{fname}");
        let key = format!("mt:{rtype}");
        let sink = sinks.remove(&key).unwrap_or_default();
        let bytes = sink.buf;
        let row_count = sink.count;
        let sha = sha_tag(&bytes);
        manifest_files.push(json!({
            "path": rel,
            "sha256": sha,
            "uncompressed_bytes": bytes.len() as u64,
            "row_count": row_count,
        }));
        files.insert(rel, bytes);
    }
    drop(sinks);

    if let Some(loss) = redaction_loss_report {
        let rel = "records/redaction_loss_report.json".to_string();
        let bytes = serde_json::to_vec_pretty(&loss).unwrap_or_default();
        let sha = sha_tag(&bytes);
        manifest_files.push(json!({"path": rel, "sha256": sha, "uncompressed_bytes": bytes.len() as u64, "row_count": null}));
        files.insert(rel, bytes);
    }

    for (rel, bytes) in extra_files {
        if !memtrace_core::domain::valid_member_path(&rel) {
            return Err(PersonalError::business("MT-PKG-PATH-001", format!("extra file path '{rel}' is not a manifest-valid member path")));
        }
        let sha = sha_tag(&bytes);
        manifest_files.push(json!({"path": rel, "sha256": sha, "uncompressed_bytes": bytes.len() as u64, "row_count": null}));
        files.insert(rel, bytes);
    }

    manifest_files.sort_by(|a, b| a["path"].as_str().unwrap_or("").cmp(b["path"].as_str().unwrap_or("")));

    let emb_models = if req.pinned_model_profiles.is_empty() {
        let d = EmbeddingProfile::local_default();
        vec![d.to_manifest_json()]
    } else {
        req.pinned_model_profiles.clone()
    };

    let mut manifest = json!({
        "format": {"major": 1, "minor": 0, "min_reader": "1.0.0"},
        "package_id": Uuid::now_v7(),
        "package_kind": req.package_kind,
        "created_at": iso(Utc::now()),
        "producer": {"name": "memtrace", "version": env!("CARGO_PKG_VERSION")},
        "source": {
            "origin_namespace": origin_namespace,
            "space_id": space_id,
            "branch_id": branch_id,
            "from_commit_id": from_commit_id,
            "to_commit_id": to_commit_id,
            "exported_at": iso(Utc::now()),
        },
        "identity_policy": req.identity_policy,
        "schema_version": 1,
        "ontology_version": "1",
        "embedding_models": emb_models,
        "files": manifest_files,
        "integrity": {
            "canonicalization": "RFC8785-JCS",
            "hash_algorithm": "SHA-256",
            "signature": {"type": "none"},
        },
        "dependency_closure": {
            "mode": if req.package_kind == "incremental" { "commit_delta" } else if req.package_kind == "filtered_subset" || req.package_kind == "redacted_skill_pack" { "root_closure_with_stubs" } else { "full_snapshot" },
            "includes_raw_episodes": !files.contains_key("records/redaction_loss_report.json"),
            "omitted_evidence_count": 0,
        },
        "policy": {
            "redaction_profile": req.redaction_profile,
            "contains_scripts": false,
            "contains_raw_episodes": true,
            "pii_redacted": false,
        },
        "required_features": [],
    });

    if req.redaction_profile != "none" {
        manifest["policy"]["pii_redacted"] = json!(true);
        manifest["policy"]["contains_raw_episodes"] = json!(req.redaction_profile == "none");
        if let Some(lb) = files.get("records/redaction_loss_report.json") {
            if let Ok(v) = serde_json::from_slice::<Value>(lb) {
                if let Some(c) = v.get("omitted_evidence_count").and_then(Value::as_i64) {
                    manifest["dependency_closure"]["omitted_evidence_count"] = json!(c);
                }
            }
        }
    }

    if let Some(priv_pem) = signing_private_pem {
        let kp = memtrace_core::signing::keypair_from_private_pem(priv_pem)
            .map_err(|e| PersonalError::invalid_params(format!("invalid signing key PEM: {e}")))?;
        let pub_pem = kp.public_key_pem.clone();
        let key_id = memtrace_core::signing::key_id_from_public_pem(&pub_pem).map_err(PersonalError::from)?;
        manifest["integrity"]["signature"] = json!({
            "type": "ed25519",
            "key_id": key_id,
            "public_key_pem": pub_pem,
            "detached_signature_path": "signatures/manifest.sig",
        });
        let sig_bytes = memtrace_core::signing::sign_manifest(priv_pem, &manifest).map_err(PersonalError::from)?;
        files.insert("signatures/manifest.sig".to_string(), sig_bytes);
    }

    let manifest_bytes = {
        let mut b = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
        b.push(b'\n');
        b
    };
    files.insert("mtrace-manifest.json".to_string(), manifest_bytes);

    let mut paths_to_hash: Vec<String> = vec!["mtrace-manifest.json".to_string()];
    for mf in manifest["files"].as_array().into_iter().flatten() {
        paths_to_hash.push(mf["path"].as_str().unwrap_or("").to_string());
    }
    paths_to_hash.sort();
    let mut checksum_lines = String::new();
    for p in &paths_to_hash {
        let data = files.get(p).ok_or_else(|| PersonalError::internal(format!("manifest-tracked file missing in bundle: {p}")))?;
        checksum_lines.push_str(&format!("{}  {}\n", sha256_hex(data), p));
    }
    files.insert("checksums.sha256".to_string(), checksum_lines.into_bytes());

    let files_count = manifest["files"].as_array().map(|a| a.len()).unwrap_or(0);
    let signed_flag = files.contains_key("signatures/manifest.sig");
    Ok(ExportedBundle {
        files,
        manifest,
        report: json!({
            "package_kind": req.package_kind,
            "files_count": files_count,
            "signed": signed_flag,
        }),
    })
}

pub fn validate_record_rows_map(map: &BTreeMap<String, Vec<Value>>) -> LocalResult<()> {
    let reg = SchemaRegistry::global();
    for (key, rows) in map {
        for (idx, rec) in rows.iter().enumerate() {
            let errs = reg.validate_record_by_type(rec).map_err(PersonalError::from)?;
            if !errs.is_empty() {
                let take: Vec<String> = errs.into_iter().take(6).collect();
                return Err(PersonalError::business(
                    "MTX-EXPORT-SCHEMA",
                    format!("{key} row #{idx} schema validation failed: {}", take.join(" | ")),
                ));
            }
        }
    }
    Ok(())
}

struct ExportRowsResult {
    map: BTreeMap<String, JsonlSink>,
    extra_files: BTreeMap<String, Vec<u8>>,
    loss_report: Option<Value>,
    to_commit_id: Uuid,
    manifest_branch_id: Uuid,
    stats: Value,
}

#[allow(clippy::too_many_arguments)]
fn build_export_rows(
    conn: &Connection,
    space_id: Uuid,
    opts: &PersonalExportOptions,
    blobs_dir: &Path,
    prof: &EmbeddingProfile,
    origin_ns: &str,
) -> LocalResult<ExportRowsResult> {
    let _ = origin_ns;
    let pkg_kind = if opts.package_kind == "filtered_subset" { "filtered_subset" } else { "snapshot" };
    let redact = opts.redaction_profile != "none";
    let redact_profile = opts.redaction_profile.clone();
    let sid_s = space_id.to_string();

    let mut map: BTreeMap<String, JsonlSink> = BTreeMap::new();
    for (_, rt) in RECORD_FILES {
        map.insert(format!("mt:{rt}"), JsonlSink::default());
    }
    let mut extra_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut warnings: Vec<String> = Vec::new();

    let space_row = conn.query_row(
        "SELECT owner_principal_id, space_kind, ontology_version, policy_config_json, created_at FROM spaces WHERE space_id=?1",
        params![sid_s],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)),
    ).map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => PersonalError::not_found(format!("space {space_id} not found")),
        other => other.into(),
    })?;
    let space_kind = match space_row.1.as_str() {
        "user_profile" | "agent_experience" | "domain_knowledge" | "project_context" | "skill_library" | "shared_brain" => space_row.1.clone(),
        _ => "agent_experience".to_string(),
    };
    let policy_template = {
        let v = parse_json_or(Some(&space_row.3), json!({}));
        if v.is_object() { v } else { json!({}) }
    };
    map.get_mut("mt:space").unwrap().push(json!({
        "record_type": "space", "record_version": 1,
        "space_id": space_id,
        "owner_principal_id": clean_principal_ref(&space_row.0, "local:owner"),
        "space_kind": space_kind,
        "ontology_version": if space_row.2.is_empty() { "1".into() } else { space_row.2.chars().take(64).collect::<String>() },
        "policy_template": policy_template,
        "created_at": iso_s(&space_row.4)?,
    }));

    struct CommitLite {
        commit_id: Uuid,
        branch_id: Uuid,
        local_seq: i64,
        parent_commit_id: Option<Uuid>,
        committed_at_iso: String,
        author: String,
        actor_agent: Option<String>,
        reason: String,
        policy_version: String,
        prev_hash: Option<String>,
        batch_hash: String,
    }
    let mut commits_all: Vec<CommitLite> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT commit_id, branch_id, local_seq, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version, prev_hash, batch_hash, space_seq \
             FROM space_commits WHERE space_id=?1 ORDER BY space_seq ASC, local_seq ASC",
        )?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let cid_s: String = r.get(0)?;
            let bid_s: String = r.get(1)?;
            let (Ok(cid), Ok(bid)) = (Uuid::parse_str(&cid_s), Uuid::parse_str(&bid_s)) else { continue };
            commits_all.push(CommitLite {
                commit_id: cid,
                branch_id: bid,
                local_seq: r.get(2)?,
                parent_commit_id: r.get::<_, Option<String>>(3)?.and_then(|s| Uuid::parse_str(&s).ok()),
                committed_at_iso: iso_s(&r.get::<_, String>(4)?)?,
                author: clean_principal_ref(&r.get::<_, String>(5)?, "local:owner"),
                actor_agent: r.get::<_, Option<String>>(6)?.filter(|s| is_valid_principal_ref(s)),
                reason: r.get::<_, String>(7)?.chars().take(1024).collect(),
                policy_version: {
                    let pv: String = r.get(8)?;
                    if pv.is_empty() { "1".into() } else { pv.chars().take(64).collect() }
                },
                prev_hash: r.get(9)?,
                batch_hash: r.get(10)?,
            });
        }
    }
    let commit_ids_set: BTreeSet<Uuid> = commits_all.iter().map(|c| c.commit_id).collect();
    for c in &commits_all {
        let mut o = json!({
            "record_type": "commit", "record_version": 1,
            "commit_id": c.commit_id, "branch_id": c.branch_id,
            "local_seq": c.local_seq, "parent_commit_id": c.parent_commit_id,
            "committed_at": c.committed_at_iso,
            "author_principal_id": c.author, "reason": c.reason,
            "policy_version": c.policy_version, "batch_hash": c.batch_hash, "prev_hash": c.prev_hash,
        });
        if let Some(aa) = &c.actor_agent {
            o["actor_agent_id"] = json!(aa);
        }
        map.get_mut("mt:commit").unwrap().push(o);
    }

    let mut exported_branch_ids: BTreeSet<Uuid> = BTreeSet::new();
    let mut branch_head_seq: HashMap<Uuid, i64> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT branch_id, name, parent_branch_id, fork_parent_local_seq, head_commit_id, status \
             FROM branches WHERE space_id=?1 ORDER BY created_at, branch_id",
        )?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let bid_s: String = r.get(0)?;
            let Ok(bid) = Uuid::parse_str(&bid_s) else { continue };
            let bc: Vec<&CommitLite> = commits_all.iter().filter(|c| c.branch_id == bid).collect();
            if bc.is_empty() {
                continue;
            }
            let head_cid_opt: Option<String> = r.get(4)?;
            let head_cid = head_cid_opt
                .and_then(|s| Uuid::parse_str(&s).ok())
                .filter(|u| bc.iter().any(|c| c.commit_id == *u))
                .unwrap_or_else(|| bc.last().unwrap().commit_id);
            let head_ls = bc.iter().find(|c| c.commit_id == head_cid).map(|c| c.local_seq).unwrap_or(1).max(1);
            let parent_bid: Option<Uuid> = r.get::<_, Option<String>>(2)?.and_then(|s| Uuid::parse_str(&s).ok());
            let parent_valid = parent_bid.filter(|p| *p != bid && exported_branch_ids.contains(p));
            let fork_seq: Option<i64> = if parent_valid.is_some() { r.get::<_, Option<i64>>(3)?.or(Some(1)).map(|v| v.max(1)) } else { None };
            let name: String = {
                let raw: String = r.get(1)?;
                let t: String = raw.chars().take(128).collect();
                if t.is_empty() { format!("branch-{}", &bid.simple().to_string()[..6]) } else { t }
            };
            exported_branch_ids.insert(bid);
            branch_head_seq.insert(bid, head_ls);
            map.get_mut("mt:branch").unwrap().push(json!({
                "record_type": "branch", "record_version": 1,
                "branch_id": bid, "space_id": space_id, "name": name,
                "parent_branch_id": parent_valid, "fork_parent_local_seq": fork_seq,
                "head_local_seq": head_ls, "head_commit_id": head_cid,
                "status": r.get::<_, String>(5)?,
            }));
        }
    }
    // Second pass for parent references that appeared later in created_at order.
    {
        let known: BTreeSet<Uuid> = exported_branch_ids.iter().copied().collect();
        map.get_mut("mt:branch").unwrap().transform_rows(|b| {
            let pb = b.get("parent_branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            if let Some(p) = pb {
                if !known.contains(&p) {
                    b["parent_branch_id"] = Value::Null;
                    b["fork_parent_local_seq"] = Value::Null;
                }
            }
        });
    }
    if exported_branch_ids.is_empty() {
        return Err(PersonalError::business("MTX-EXPORT-EMPTY-BRANCH", format!("space {space_id} has no exportable branches")));
    }

    let default_bid_row: Option<String> = conn.query_row(
        "SELECT default_branch_id FROM spaces WHERE space_id=?1",
        params![sid_s],
        |r| r.get::<_, Option<String>>(0),
    ).ok().flatten();
    let target_branch_id = opts.branch_id
        .filter(|b| exported_branch_ids.contains(b))
        .or_else(|| default_bid_row.as_deref().and_then(|s| Uuid::parse_str(s).ok()).filter(|b| exported_branch_ids.contains(b)))
        .unwrap_or_else(|| *exported_branch_ids.iter().next().unwrap());
    let to_ls = branch_head_seq.get(&target_branch_id).copied().unwrap_or(1).max(1);
    let to_commit_id = commits_all
        .iter()
        .find(|c| c.branch_id == target_branch_id && c.local_seq == to_ls)
        .map(|c| c.commit_id)
        .or_else(|| commits_all.last().map(|c| c.commit_id))
        .unwrap_or_else(Uuid::now_v7);
    drop(commits_all);
    trim_process_heap_free_pages();

    let mut pred_value_type: HashMap<String, String> = HashMap::new();
    let mut pred_cardinality: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT predicate_id, value_type, cardinality, temporal_kind, conflict_scope_dims_json, authority_policy, mutually_exclusive_with_json, pii_class, ontology_version \
             FROM predicate_defs WHERE space_id=?1 ORDER BY predicate_id",
        )?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let pid: String = r.get(0)?;
            let vt: String = r.get(1)?;
            let card: String = r.get(2)?;
            pred_value_type.insert(pid.clone(), vt.clone());
            pred_cardinality.insert(pid.clone(), card.clone());
            let dims: Vec<String> = string_array_from_json(&r.get::<_, String>(4)?).into_iter().filter(|d| clean_lower_snake(d, 1)).collect();
            let mutex_with: Vec<String> = string_array_from_json(&r.get::<_, String>(6)?).into_iter().filter(|d| clean_lower_snake(d, 2)).collect();
            map.get_mut("mt:predicate_def").unwrap().push(json!({
                "record_type": "predicate_def", "record_version": 1,
                "name": pid, "value_type": vt, "cardinality": card, "temporal_kind": r.get::<_, String>(3)?,
                "conflict_scope_dims": dims, "authority_policy": r.get::<_, String>(5)?,
                "mutually_exclusive_with": mutex_with, "pii_class": r.get::<_, String>(7)?,
                "ontology_version": r.get::<_, String>(8)?,
            }));
        }
    }

    let mut entity_names: HashMap<Uuid, String> = HashMap::new();
    let mut entity_recs_by_id: BTreeMap<Uuid, Value> = BTreeMap::new();
    let mut aliases_map: HashMap<Uuid, Vec<String>> = HashMap::new();
    let mut keys_map: HashMap<Uuid, Vec<Value>> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT entity_id, normalized_alias FROM entity_aliases WHERE space_id=?1 ORDER BY entity_id, normalized_alias")?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            if let Ok(eid) = Uuid::parse_str(&r.get::<_, String>(0)?) {
                let a: String = r.get(1)?;
                let a: String = a.chars().take(512).collect();
                if !a.is_empty() {
                    aliases_map.entry(eid).or_default().push(a);
                }
            }
        }
    }
    {
        let mut stmt = conn.prepare("SELECT entity_id, key_type, normalized_value FROM entity_keys WHERE space_id=?1 ORDER BY entity_id, key_type, normalized_value")?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            if let Ok(eid) = Uuid::parse_str(&r.get::<_, String>(0)?) {
                let mut kt: String = r.get(1)?;
                if !clean_lower_snake(&kt, 1) {
                    kt = "external".into();
                }
                let nv: String = r.get(2)?;
                let nv: String = nv.chars().take(512).collect();
                if !nv.is_empty() {
                    keys_map.entry(eid).or_default().push(json!({"key_type": kt, "normalized_value": nv}));
                }
            }
        }
    }
    {
        let mut stmt = conn.prepare(
            "SELECT entity_id, entity_type, canonical_name, profile_revision_id, merged_into_entity_id, created_at FROM entities WHERE space_id=?1 ORDER BY created_at, entity_id",
        )?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let eid_s: String = r.get(0)?;
            let Ok(eid) = Uuid::parse_str(&eid_s) else { continue };
            let cname: String = r.get(2)?;
            let clean_cname: String = {
                let t: String = cname.chars().take(512).collect();
                if t.is_empty() { eid.to_string() } else { t }
            };
            entity_names.insert(eid, clean_cname.clone());
            let mut o = json!({
                "record_type": "entity", "record_version": 1, "entity_id": eid,
                "entity_type": clean_entity_type(&r.get::<_, String>(1)?),
                "canonical_name": clean_cname,
                "aliases": aliases_map.get(&eid).cloned().unwrap_or_default(),
                "external_keys": keys_map.get(&eid).cloned().unwrap_or_default(),
                "created_at": iso_s(&r.get::<_, String>(5)?)?,
            });
            if let Some(pr) = r.get::<_, Option<String>>(3)?.and_then(|s| Uuid::parse_str(&s).ok()) {
                o["profile_revision_id"] = json!(pr);
            }
            if let Some(mg) = r.get::<_, Option<String>>(4)?.and_then(|s| Uuid::parse_str(&s).ok()) {
                o["merged_into_entity_id"] = json!(mg);
            }
            entity_recs_by_id.insert(eid, o);
        }
    }

    let mut selected_ep: Option<HashSet<Uuid>> = None;
    let mut selected_rev: Option<HashSet<Uuid>> = None;
    if let Some(cid) = opts.collection_id {
        let mut eps = HashSet::new();
        let mut revs = HashSet::new();
        let mut stmt = conn.prepare("SELECT item_kind, item_id FROM item_collections WHERE space_id=?1 AND collection_id=?2")?;
        let mut rows = stmt.query(params![sid_s, cid.to_string()])?;
        while let Some(r) = rows.next()? {
            let kind: String = r.get(0)?;
            let id_s: String = r.get(1)?;
            if let Ok(u) = Uuid::parse_str(&id_s) {
                match kind.as_str() {
                    "episode" | "episodic" => { eps.insert(u); }
                    "fact" | "semantic" | "assertion" | "assertion_revision" => { revs.insert(u); }
                    _ => { eps.insert(u); revs.insert(u); }
                }
            }
        }
        selected_ep = Some(eps);
        selected_rev = Some(revs);
    }

    let mut exported_ep_ids: BTreeSet<Uuid> = BTreeSet::new();
    let mut erased_or_redacted_ep_ids: BTreeSet<Uuid> = BTreeSet::new();
    let mut ep_inline_texts: HashMap<Uuid, String> = HashMap::new();
    let mut loss_items = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT episode_id, session_id, actor_id, experiencer_id, subject_ids_json, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, occurred_to, time_precision, time_zone, time_text, content_json, blob_sha256, blob_bytes, content_sha256, sensitivity, retention_until, legal_hold, erased_at, created_at \
             FROM episodes WHERE space_id=?1 ORDER BY created_at, episode_id",
        )?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let eid_s: String = r.get(0)?;
            let Ok(eid) = Uuid::parse_str(&eid_s) else { continue };
            if let Some(sel) = &selected_ep {
                if !sel.contains(&eid) {
                    continue;
                }
            }
            exported_ep_ids.insert(eid);
            let erased_at_raw: Option<String> = r.get(22)?;
            let erased = erased_at_raw.is_some();
            if erased {
                erased_or_redacted_ep_ids.insert(eid);
            }
            let content_raw = r.get::<_, Option<String>>(15)?;
            let content_val: Option<Value> = content_raw.as_deref().and_then(|s| serde_json::from_str(s).ok());
            let mut content_opt: Option<Value> = None;
            let mut csha_opt: Option<String> = r.get::<_, Option<String>>(18)?;

            if !erased {
                if let Some(cv) = &content_val {
                    if let Some(text) = cv.get("inline_text").and_then(Value::as_str) {
                        if !text.is_empty() {
                            content_opt = Some(json!({"inline_text": text}));
                            csha_opt = Some(sha_tag(text.as_bytes()));
                            ep_inline_texts.insert(eid, text.to_string());
                        }
                    } else if cv.get("inline_json").is_some() {
                        content_opt = Some(json!({"inline_json": cv.get("inline_json").cloned().unwrap_or(Value::Null)}));
                        csha_opt = Some(sha_tag(cv.to_string().as_bytes()));
                    }
                }
                if content_opt.is_none() {
                    if let Some(bs) = r.get::<_, Option<String>>(16)? {
                        let hex = bs.trim_start_matches("sha256:");
                        if normalize_blob_hex(hex).is_ok() {
                            let blob_bytes_disk = std::fs::read(local_blob_path(blobs_dir, hex)?).map_err(|_| {
                                PersonalError::business("MTX-BLOB-MISSING", format!("episode {eid} references missing blob {bs}"))
                            })?;
                            let bb_len = blob_bytes_disk.len() as i64;
                            let bb_decl = r.get::<_, Option<i64>>(17)?.unwrap_or(bb_len);
                            let bsha = format!("sha256:{hex}");
                            content_opt = Some(json!({"blob_sha256": bsha, "byte_size": if bb_decl >= 0 { bb_decl } else { bb_len }}));
                            csha_opt = Some(bsha);
                            extra_files.insert(format!("blobs/sha256/{hex}"), blob_bytes_disk);
                        }
                    }
                }
                if content_opt.is_none() {
                    return Err(PersonalError::business("MTX-EXPORT-EPISODE-CONTENT", format!("non-erased episode {eid} has no exportable content")));
                }
            }

            if redact && !erased {
                if let Some(text) = content_val.as_ref().and_then(|c| c.get("inline_text")).and_then(Value::as_str) {
                    let before_len = text.len();
                    let placeholder = "[REDACTED]";
                    content_opt = Some(json!({"inline_text": placeholder}));
                    csha_opt = Some(sha_tag(placeholder.as_bytes()));
                    ep_inline_texts.insert(eid, placeholder.to_string());
                    erased_or_redacted_ep_ids.insert(eid);
                    loss_items.push(json!({"episode_id": eid, "reason": "redaction_profile content replaced", "original_inline_bytes": before_len}));
                } else {
                    erased_or_redacted_ep_ids.insert(eid);
                }
            }

            let subject_raw = string_array_from_json(&r.get::<_, String>(4)?);
            let mut o = json!({
                "record_type": "episode", "record_version": 1, "episode_id": eid,
                "actor_id": clean_principal_ref(&r.get::<_, String>(2)?, "local:owner"),
                "experiencer_id": clean_principal_ref(&r.get::<_, String>(3)?, "local:owner"),
                "subject_ids": encode_subject_refs(subject_raw),
                "source_kind": r.get::<_, String>(5)?, "trust_tier": r.get::<_, String>(6)?,
                "modality": r.get::<_, String>(7)?, "polarity": r.get::<_, String>(8)?,
                "reference_time": iso_s(&r.get::<_, String>(9)?)?,
                "occurred_during": valid_interval_json(&r.get::<_, String>(10)?, r.get::<_, Option<String>>(11)?.as_deref())?,
                "time_precision": r.get::<_, String>(12)?,
                "sensitivity": map_episode_sensitivity(&r.get::<_, String>(19)?),
                "legal_hold": r.get::<_, i64>(21)? != 0,
                "erased_at": iso_opt_s(erased_at_raw.as_deref())?,
                "created_at": iso_s(&r.get::<_, String>(23)?)?,
            });
            if let Some(sid) = r.get::<_, Option<String>>(1)?.filter(|s| !s.is_empty()) {
                o["session_id"] = json!(sid.chars().take(128).collect::<String>());
            }
            if let Some(tz) = r.get::<_, Option<String>>(13)?.filter(|s| !s.is_empty()) {
                o["time_zone"] = json!(tz.chars().take(64).collect::<String>());
            }
            if let Some(tt) = r.get::<_, Option<String>>(14)?.filter(|s| !s.is_empty()) {
                o["time_text"] = json!(tt.chars().take(256).collect::<String>());
            }
            if let Some(ru) = r.get::<_, Option<String>>(20)?.filter(|s| !s.is_empty()) {
                o["retention_until"] = json!(iso_s(&ru)?);
            }
            if !erased {
                if let Some(c) = content_opt {
                    o["content"] = c;
                }
                o["content_sha256"] = json!(csha_opt.unwrap_or_else(|| sha_tag(b"")));
            }
            map.get_mut("mt:episode").unwrap().push(o);
        }
    }

    struct RevLite {
        revision_id: Uuid,
        assertion_id: Uuid,
        rec: Value,
    }
    let mut revs_all: Vec<RevLite> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT revision_id, assertion_id, subject_entity_id, predicate_id, object_entity_id, object_value_json, scope_json, scope_hash, valid_from, valid_to, time_precision, time_text, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, created_at \
             FROM assertion_revisions WHERE space_id=?1 ORDER BY created_at, revision_id",
        )?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let rid_s: String = r.get(0)?;
            let aid_s: String = r.get(1)?;
            let subj_s: String = r.get(2)?;
            let (Ok(rid), Ok(aid), Ok(subj)) = (Uuid::parse_str(&rid_s), Uuid::parse_str(&aid_s), Uuid::parse_str(&subj_s)) else { continue };
            let pred: String = r.get(3)?;
            if !pred_value_type.contains_key(&pred) {
                let vt_guess = if r.get::<_, Option<String>>(4)?.is_some() { "entity" } else { "string" };
                pred_value_type.insert(pred.clone(), vt_guess.to_string());
                pred_cardinality.insert(pred.clone(), "many".to_string());
                map.get_mut("mt:predicate_def").unwrap().push(json!({
                    "record_type": "predicate_def", "record_version": 1,
                    "name": pred, "value_type": vt_guess, "cardinality": "many", "temporal_kind": "state",
                    "conflict_scope_dims": [], "authority_policy": "latest_verified_same_tier",
                    "mutually_exclusive_with": [], "pii_class": "none", "ontology_version": "1",
                }));
            }
            let vt = pred_value_type.get(&pred).cloned().unwrap_or_else(|| "string".to_string());
            let card = pred_cardinality.get(&pred).cloned().unwrap_or_else(|| "many".to_string());
            let oe_opt: Option<Uuid> = r.get::<_, Option<String>>(4)?.and_then(|s| Uuid::parse_str(&s).ok());
            let ov_opt: Option<Value> = r.get::<_, Option<String>>(5).ok().flatten().and_then(|s| serde_json::from_str::<Value>(&s).ok());

            let object = if vt == "entity" {
                if let Some(oe) = oe_opt {
                    let nm = entity_names.get(&oe).cloned().unwrap_or_else(|| oe.to_string());
                    push_entity_stub(&mut entity_recs_by_id, &mut entity_names, oe, &nm);
                    json!({"kind": "entity", "entity_id": oe})
                } else {
                    let txt = ov_opt.as_ref().map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_default();
                    let det_eid = deterministic_uuid("mt-val-as-entity", &format!("{space_id}|{txt}"));
                    push_entity_stub(&mut entity_recs_by_id, &mut entity_names, det_eid, &txt);
                    json!({"kind": "entity", "entity_id": det_eid})
                }
            } else {
                let val_raw = if let Some(oe) = oe_opt {
                    entity_names.get(&oe).cloned().map(Value::String).unwrap_or_else(|| ov_opt.clone().unwrap_or(Value::String(String::new())))
                } else {
                    ov_opt.clone().unwrap_or(Value::String(String::new()))
                };
                let val = match vt.as_str() {
                    "string" => Value::String(val_raw.as_str().map(str::to_string).unwrap_or_else(|| val_raw.to_string())),
                    "boolean" => Value::Bool(val_raw.as_bool().unwrap_or(false)),
                    "number" => {
                        let f = val_raw.as_f64().or_else(|| val_raw.as_str().and_then(|s| s.parse::<f64>().ok())).unwrap_or(0.0);
                        json!(f)
                    }
                    _ => val_raw,
                };
                json!({"kind": "value", "value": val})
            };

            let scope = parse_json_or(Some(&r.get::<_, String>(6)?), json!({}));
            let scope = if scope.is_object() { scope } else { json!({}) };
            let scope_h = scope_hash(&scope).unwrap_or_default();
            let slot_val = if card == "one_per_scope" { Value::String(deterministic_slot_id(subj, &pred, &scope_h)) } else { Value::Null };
            let created_raw: String = r.get(18)?;
            let created_iso = iso_s(&created_raw)?;
            let tx_from_s = iso_micros_s(&created_raw)?;
            let status_raw: String = r.get(16)?;
            let status = match status_raw.as_str() {
                "active" | "corroborated" | "contested" | "disputed" | "superseded" | "retracted" | "candidate" => status_raw,
                _ => "active".to_string(),
            };
            let mut rec = json!({
                "record_type": "assertion_revision", "record_version": 1,
                "revision_id": rid, "assertion_id": aid, "slot_id": slot_val,
                "subject_entity_id": subj, "predicate_id": pred, "object": object,
                "scope": scope, "scope_hash": scope_h,
                "valid_during": valid_interval_json(&r.get::<_, String>(8)?, r.get::<_, Option<String>>(9)?.as_deref())?,
                "time_precision": r.get::<_, String>(10)?,
                "reference_time": iso_s(&r.get::<_, String>(12)?)?,
                "modality": r.get::<_, String>(13)?, "polarity": r.get::<_, String>(14)?,
                "confidence": r.get::<_, f64>(15)?.clamp(0.0, 1.0), "status": status,
                "epistemic_origin": map_epistemic_origin(&r.get::<_, String>(17)?),
                "created_at": created_iso, "tx_from": tx_from_s,
            });
            if let Some(tt) = r.get::<_, Option<String>>(11)?.filter(|s| !s.is_empty()) {
                rec["time_text"] = json!(tt.chars().take(256).collect::<String>());
            }
            revs_all.push(RevLite { revision_id: rid, assertion_id: aid, rec });
        }
    }

    // Flush all entity records (original + any reference stubs) after revisions so all object entities are present.
    for rec in entity_recs_by_id.values() {
        map.get_mut("mt:entity").unwrap().push(rec.clone());
    }
    drop(entity_recs_by_id);

    let mut bh_events: Vec<memtrace_bundle::bundle::BranchEventInput> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT branch_id, assertion_id, event_seq, revision_id, state, tx_from FROM branch_assertion_events WHERE space_id=?1 ORDER BY branch_id, assertion_id, event_seq",
        )?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let bid_s: String = r.get(0)?;
            let aid_s: String = r.get(1)?;
            let (Ok(bid), Ok(aid)) = (Uuid::parse_str(&bid_s), Uuid::parse_str(&aid_s)) else { continue };
            if !exported_branch_ids.contains(&bid) {
                continue;
            }
            bh_events.push(memtrace_bundle::bundle::BranchEventInput {
                branch_id: bid, assertion_id: aid, event_seq: r.get(2)?,
                revision_id: r.get::<_, Option<String>>(3)?.and_then(|s| Uuid::parse_str(&s).ok()),
                state: r.get(4)?, tx_from: dt_from_str(&r.get::<_, String>(5)?)?,
            });
        }
    }
    let (raw_bh_rows, needed_unused) = memtrace_bundle::bundle::fold_branch_history(&bh_events, target_branch_id, 0, to_ls, pkg_kind);
    drop(needed_unused);
    drop(bh_events);

    let mut exported_rev_ids: BTreeSet<Uuid> = BTreeSet::new();
    if selected_rev.is_some() || selected_ep.is_some() {
        let sel_revs = selected_rev.unwrap_or_default();
        let wanted_aids: HashSet<Uuid> = revs_all.iter().filter(|rv| sel_revs.contains(&rv.revision_id)).map(|rv| rv.assertion_id).collect();
        for rv in &revs_all {
            if sel_revs.contains(&rv.revision_id) || wanted_aids.contains(&rv.assertion_id) {
                exported_rev_ids.insert(rv.revision_id);
            }
        }
        for bh in &raw_bh_rows {
            let aid = bh.get("assertion_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).unwrap_or_else(Uuid::nil);
            if wanted_aids.contains(&aid) {
                if let Some(rs) = bh.get("revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) {
                    exported_rev_ids.insert(rs);
                }
            }
        }
    } else {
        for rv in &revs_all {
            exported_rev_ids.insert(rv.revision_id);
        }
    }
    revs_all.sort_by_key(|rv| rv.revision_id);
    for rv in &revs_all {
        if exported_rev_ids.contains(&rv.revision_id) {
            map.get_mut("mt:assertion_revision").unwrap().push(rv.rec.clone());
        }
    }
    drop(revs_all);
    trim_process_heap_free_pages();

    for mut bh in raw_bh_rows {
        let bid_ok = bh.get("branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).map(|u| exported_branch_ids.contains(&u)).unwrap_or(false);
        if !bid_ok {
            continue;
        }
        let st = bh.get("state").and_then(Value::as_str).unwrap_or("active").to_string();
        let rid_opt = bh.get("revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        if st == "retracted" {
            bh["revision_id"] = Value::Null;
        } else if let Some(rid) = rid_opt {
            if !exported_rev_ids.contains(&rid) {
                continue;
            }
            bh["revision_id"] = json!(rid);
        } else {
            continue;
        }
        map.get_mut("mt:branch_history_entry").unwrap().push(bh);
    }

    let mut omitted_ev = 0i64;
    {
        let mut stmt = conn.prepare("SELECT evidence_id, revision_id, episode_id, role, span_start, span_end, quote_sha256 FROM evidence_links WHERE space_id=?1 ORDER BY evidence_id")?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let (Ok(ev_id), Ok(rid), Ok(eid)) = (
                Uuid::parse_str(&r.get::<_, String>(0)?),
                Uuid::parse_str(&r.get::<_, String>(1)?),
                Uuid::parse_str(&r.get::<_, String>(2)?),
            ) else { continue };
            if !exported_rev_ids.contains(&rid) || !exported_ep_ids.contains(&eid) {
                if exported_rev_ids.contains(&rid) {
                    omitted_ev += 1;
                }
                continue;
            }
            let mut spans: (Option<i64>, Option<i64>, Option<String>) = (
                r.get::<_, Option<i64>>(4)?, r.get::<_, Option<i64>>(5)?, r.get::<_, Option<String>>(6)?,
            );
            let valid_span = match (spans.0, spans.1, spans.2.as_deref(), ep_inline_texts.get(&eid)) {
                (Some(s), Some(e), Some(q), Some(text)) if s >= 0 && e > s => {
                    let (su, eu) = (s as usize, e as usize);
                    let raw = text.as_bytes();
                    if eu <= raw.len() && text.is_char_boundary(su) && text.is_char_boundary(eu) {
                        sha_tag(&raw[su..eu]) == q
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if erased_or_redacted_ep_ids.contains(&eid) || !valid_span {
                spans = (None, None, None);
                omitted_ev += 1;
            }
            map.get_mut("mt:evidence_link").unwrap().push(json!({
                "record_type": "evidence_link", "record_version": 1,
                "evidence_id": ev_id, "revision_id": rid, "episode_id": eid,
                "role": r.get::<_, String>(3)?, "span_start": spans.0, "span_end": spans.1, "quote_sha256": spans.2,
            }));
        }
    }
    drop(ep_inline_texts);
    trim_process_heap_free_pages();

    {
        let mut stmt = conn.prepare("SELECT from_revision_id, to_revision_id, link_type, created_by, created_at FROM revision_links WHERE space_id=?1 ORDER BY created_at, from_revision_id")?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let (Ok(fr), Ok(to)) = (Uuid::parse_str(&r.get::<_, String>(0)?), Uuid::parse_str(&r.get::<_, String>(1)?)) else { continue };
            if fr == to || !exported_rev_ids.contains(&fr) || !exported_rev_ids.contains(&to) {
                continue;
            }
            map.get_mut("mt:revision_link").unwrap().push(json!({
                "record_type": "revision_link", "record_version": 1,
                "from_revision_id": fr, "to_revision_id": to, "link_type": r.get::<_, String>(2)?,
                "created_by": clean_principal_ref(&r.get::<_, String>(3)?, "local:owner"),
                "created_at": iso_s(&r.get::<_, String>(4)?)?,
            }));
        }
    }

    {
        let mut stmt = conn.prepare(
            "SELECT observation_id, revision_id, statement, supporting_revision_ids_json, contradicting_revision_ids_json, root_episode_ids_json, confidence, valid_from, valid_to, status, covered_commit_id, created_at \
             FROM (SELECT o.*, ROW_NUMBER() OVER (PARTITION BY observation_id ORDER BY version_seq DESC) AS rn FROM observations o WHERE o.space_id=?1) sub WHERE sub.rn=1 AND (json_array_length(sub.root_episode_ids_json)=0 OR EXISTS (SELECT 1 FROM json_each(sub.root_episode_ids_json) j WHERE EXISTS (SELECT 1 FROM episodes e WHERE e.space_id=?1 AND e.episode_id=j.value AND e.erased_at IS NULL))) ORDER BY sub.observation_id",
        )?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let (Ok(oid), Ok(brid_rev)) = (Uuid::parse_str(&r.get::<_, String>(0)?), Uuid::parse_str(&r.get::<_, String>(1)?)) else { continue };
            if !exported_rev_ids.contains(&brid_rev) {
                continue;
            }
            let sup: Vec<String> = uuid_set_from_strings(&string_array_from_json(&r.get::<_, String>(3)?)).into_iter()
                .filter(|s| Uuid::parse_str(s).map(|u| exported_rev_ids.contains(&u)).unwrap_or(false)).collect();
            let con: Vec<String> = uuid_set_from_strings(&string_array_from_json(&r.get::<_, String>(4)?)).into_iter()
                .filter(|s| Uuid::parse_str(s).map(|u| exported_rev_ids.contains(&u)).unwrap_or(false)).collect();
            let roots = uuid_strings(&string_array_from_json(&r.get::<_, String>(5)?));
            let root_count = roots.len() as i64;
            let statement: String = {
                let raw: String = r.get(2)?;
                let t: String = raw.chars().take(8192).collect();
                if t.is_empty() { "observation".into() } else { t }
            };
            let cov_cid: String = r.get(10)?;
            let cov_uuid = Uuid::parse_str(&cov_cid).ok().filter(|u| commit_ids_set.contains(u)).unwrap_or(to_commit_id);
            let st: String = r.get(9)?;
            let status = match st.as_str() { "active" | "weakened" | "disputed" | "superseded" => st, _ => "active".into() };
            map.get_mut("mt:observation_revision").unwrap().push(json!({
                "record_type": "observation_revision", "record_version": 1,
                "observation_id": oid, "revision_id": brid_rev, "statement": statement,
                "supporting_revision_ids": sup, "contradicting_revision_ids": con,
                "root_episode_ids": roots, "root_proof_count": root_count,
                "confidence": r.get::<_, f64>(6)?.clamp(0.0, 1.0),
                "valid_during": valid_interval_json(&r.get::<_, String>(7)?, r.get::<_, Option<String>>(8)?.as_deref())?,
                "status": status, "covered_commit_id": cov_uuid,
                "created_at": iso_s(&r.get::<_, String>(11)?)?,
            }));
        }
    }

    {
        let mut stmt = conn.prepare(
            "SELECT procedure_id, procedure_version_id, version_seq, name, display_description, kind, status, risk_tier, origin_trust_tier, target_role, scope_json, rule_json, workflow_json, skill_manifest_json, stats_json, derived_from_revision_ids_json, derived_from_episode_ids_json, created_by, activation_json, valid_from, valid_to, created_at \
             FROM procedure_versions WHERE space_id=?1 ORDER BY procedure_id, version_seq",
        )?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let (Ok(pid), Ok(pvid)) = (Uuid::parse_str(&r.get::<_, String>(0)?), Uuid::parse_str(&r.get::<_, String>(1)?)) else { continue };
            let name: String = r.get(3)?;
            let desc_raw: String = r.get(4)?;
            let desc: String = {
                let t: String = desc_raw.chars().take(1024).collect();
                if t.is_empty() { name.clone() } else { t }
            };
            let kind: String = r.get(5)?;
            let st: String = r.get(6)?;
            let rk: String = r.get(7)?;
            let tr: String = r.get(8)?;
            let created_raw: String = r.get(21)?;
            let cb = clean_principal_ref(&r.get::<_, String>(17)?, "local:owner");
            let mut o = json!({
                "record_type": "procedure_version", "record_version": 1,
                "procedure_id": pid, "procedure_version_id": pvid,
                "version_seq": r.get::<_, i64>(2)?.max(1), "name": name, "display_description": desc, "kind": kind,
                "status": st, "risk_tier": rk, "origin_trust_tier": tr, "target_role": r.get::<_, String>(9)?,
                "scope": parse_json_or(Some(&r.get::<_, String>(10)?), json!({})),
                "stats": normalize_stats_json(&parse_json_or(Some(&r.get::<_, String>(14)?), json!({}))),
                "derived_from_revision_ids": uuid_strings(&string_array_from_json(&r.get::<_, String>(15)?)),
                "derived_from_episode_ids": uuid_strings(&string_array_from_json(&r.get::<_, String>(16)?)),
                "created_by": cb,
                "valid_during": valid_interval_json(&r.get::<_, String>(19)?, r.get::<_, Option<String>>(20)?.as_deref())?,
                "created_at": iso_s(&created_raw)?,
            });
            if kind == "rule" || r.get::<_, Option<String>>(11).ok().flatten().is_some() {
                let raw_r: Option<Value> = r.get::<_, Option<String>>(11).ok().flatten().and_then(|s| serde_json::from_str::<Value>(&s).ok());
                o["rule"] = normalize_rule_json(raw_r.as_ref(), &desc);
            }
            if let Some(wf) = r.get::<_, Option<String>>(12)?.and_then(|s| serde_json::from_str::<Value>(&s).ok()).filter(|v| v.is_object()) {
                o["workflow"] = wf;
            }
            let sm_val: Option<Value> = r.get::<_, Option<String>>(13)?.and_then(|s| serde_json::from_str::<Value>(&s).ok());
            let mut skill_files_clean = Vec::new();
            if let Some(sm) = &sm_val {
                if let Some(files_arr) = sm.get("files").and_then(Value::as_array) {
                    skill_files_clean = sanitize_skill_files(files_arr);
                }
            }
            for sf in &skill_files_clean {
                let sha = sf.get("sha256").and_then(Value::as_str).unwrap_or("");
                let hex = sha.trim_start_matches("sha256:");
                let bytes = read_local_blob(blobs_dir, hex).map_err(|_| {
                    PersonalError::business("MTX-BLOB-MISSING", format!("skill '{}' file '{}' references missing blob {sha}", name, sf.get("path").and_then(Value::as_str).unwrap_or("")))
                })?;
                if sha_tag(&bytes) != sha {
                    return Err(PersonalError::business("MTX-BLOB-HASH-MISMATCH", format!("skill '{}' file blob {sha} content hash mismatch", name)));
                }
                let size = sf.get("size_bytes").and_then(Value::as_u64).unwrap_or(0) as usize;
                if bytes.len() != size {
                    return Err(PersonalError::business("MTX-BLOB-HASH-MISMATCH", format!("skill '{}' file '{}' byte size mismatch", name, sf.get("path").and_then(Value::as_str).unwrap_or(""))));
                }
                extra_files.insert(format!("blobs/sha256/{hex}"), bytes);
            }
            if sm_val.is_some() || kind == "skill_package" {
                o["skill_files"] = json!(skill_files_clean);
                if let Some(comp) = sm_val.as_ref().and_then(|m| m.get("compatibility")).and_then(Value::as_str) {
                    o["compatibility"] = json!(comp.chars().take(500).collect::<String>());
                }
            }
            let raw_act: Option<Value> = r.get::<_, Option<String>>(18)?.and_then(|s| serde_json::from_str::<Value>(&s).ok());
            if st == "active" || raw_act.as_ref().map(|v| v.is_object()).unwrap_or(false) {
                let cb_s = o["created_by"].as_str().unwrap_or("local:owner").to_string();
                let ca_iso = iso_s(&created_raw)?;
                o["activation"] = normalize_procedure_activation(raw_act.as_ref(), &rk, &tr, &st, &cb_s, &ca_iso);
            }
            map.get_mut("mt:procedure_version").unwrap().push(o);
        }
    }

    {
        let mut stmt = conn.prepare("SELECT block_id, scope, session_id, label, content, token_limit, pinned, write_policy, version, updated_at FROM context_blocks WHERE space_id=?1 ORDER BY block_id")?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let Ok(bid) = Uuid::parse_str(&r.get::<_, String>(0)?) else { continue };
            let label: String = {
                let t: String = r.get::<_, String>(3)?.chars().take(64).collect();
                if t.is_empty() { "block".into() } else { t }
            };
            let wp: String = r.get(7)?;
            let write_policy = match wp.as_str() { "owner_only" | "agents_with_grant" | "consolidator_read_only" => wp, _ => "owner_only".into() };
            let mut o = json!({
                "record_type": "context_block", "record_version": 1,
                "block_id": bid, "scope": r.get::<_, String>(1)?, "label": label,
                "content": r.get::<_, String>(4)?.chars().take(32768).collect::<String>(),
                "token_limit": r.get::<_, i64>(5)?.clamp(1, 32768),
                "pinned": r.get::<_, i64>(6)? != 0, "write_policy": write_policy,
                "version": r.get::<_, i64>(8)?.max(1), "updated_at": iso_s(&r.get::<_, String>(9)?)?,
            });
            if let Some(sid) = r.get::<_, Option<String>>(2)?.filter(|s| !s.is_empty()) {
                o["session_id"] = json!(sid.chars().take(128).collect::<String>());
            }
            map.get_mut("mt:context_block").unwrap().push(o);
        }
    }

    {
        let mut stmt = conn.prepare("SELECT origin_namespace, source_space_id, source_id, target_id, item_kind, mapped_at FROM origin_identity_map WHERE space_id=?1 ORDER BY mapped_at, source_id")?;
        let mut rows = stmt.query(params![sid_s])?;
        while let Some(r) = rows.next()? {
            let (Ok(src_sp), Ok(src_id), Ok(tgt_id)) = (
                Uuid::parse_str(&r.get::<_, String>(1)?),
                Uuid::parse_str(&r.get::<_, String>(2)?),
                Uuid::parse_str(&r.get::<_, String>(3)?),
            ) else { continue };
            let item_kind: String = r.get(4)?;
            if !item_kind.chars().next().map(|c| c.is_ascii_lowercase()).unwrap_or(false)
                || !item_kind.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                || item_kind.len() > 64
            {
                continue;
            }
            let ons: String = r.get(0)?;
            map.get_mut("mt:origin_identity_map_entry").unwrap().push(json!({
                "record_type": "origin_identity_map_entry", "record_version": 1,
                "origin_namespace": ons.chars().take(256).collect::<String>(),
                "source_space_id": src_sp, "source_id": src_id, "target_id": tgt_id,
                "item_kind": item_kind, "mapped_at": iso_s(&r.get::<_, String>(5)?)?,
            }));
        }
    }

    let mut vector_rows_exported = 0usize;
    let mut vector_export_mode = "omitted_include_vectors_false".to_string();
    let mut vector_note = "未导出向量（include_vectors=false）".to_string();
    if opts.include_vectors {
        if prof.dim != 1024 {
            vector_export_mode = "reembed_on_target".into();
            vector_note = format!("当前模型维度 {} 非 Server 固定 1024 维，导出包不携带向量行，目标端按重嵌恢复向量", prof.dim);
        } else {
            const VECTOR_SHARD_VALUE_BYTES: usize = 128 * 1024 * 1024;
            let mut extra_shards: Vec<(usize, Vec<u8>)> = Vec::new();
            let mut shard_idx = 0usize;
            let mut shard_value_bytes = 0usize;
            let mut writer = ParquetVectorBatchWriter::new().map_err(PersonalError::from)?;
            let mut stmt = conn.prepare(
                "SELECT item_kind, item_id, vector_le_f32 FROM embeddings \
                 WHERE model_profile_id=?1 AND model_fingerprint=?2 AND dim=?3 ORDER BY item_kind, item_id",
            )?;
            let mut rows = stmt.query(params![prof.model_profile_id, prof.fingerprint_sha256, prof.dim as i64])?;
            while let Some(r) = rows.next()? {
                let kind: String = r.get(0)?;
                let item_id_s: String = r.get(1)?;
                let blob: Vec<u8> = r.get(2)?;
                if !blob.len().is_multiple_of(4) || blob.is_empty() {
                    continue;
                }
                let values: Vec<f32> = blob.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
                if values.len() != prof.dim as usize {
                    continue;
                }
                let Ok(iid) = Uuid::parse_str(&item_id_s) else { continue };
                let (src_kind, rep_kind) = match kind.as_str() {
                    "fact" => {
                        if !exported_rev_ids.contains(&iid) { continue; }
                        ("assertion_revision", "fact_text")
                    }
                    "episode" => {
                        if !exported_ep_ids.contains(&iid) || erased_or_redacted_ep_ids.contains(&iid) { continue; }
                        ("episode", "episode_summary")
                    }
                    _ => continue,
                };
                shard_value_bytes += values.len() * 4 + 256;
                writer.push(VectorRow {
                    source_item_id: iid, rep_kind: rep_kind.into(), source_item_kind: src_kind.into(),
                    model_fingerprint: prof.fingerprint_sha256.clone(), dim: prof.dim as i32, values,
                }).map_err(PersonalError::from)?;
                vector_rows_exported += 1;
                if shard_value_bytes >= VECTOR_SHARD_VALUE_BYTES {
                    let finished = std::mem::replace(&mut writer, ParquetVectorBatchWriter::new().map_err(PersonalError::from)?)
                        .finish().map_err(PersonalError::from)?;
                    if finished.1 > 0 {
                        extra_shards.push((shard_idx, finished.0));
                        shard_idx += 1;
                    }
                    shard_value_bytes = 0;
                }
            }
            drop(rows);
            drop(stmt);
            let tail = writer.finish().map_err(PersonalError::from)?;
            if tail.1 > 0 {
                extra_shards.push((shard_idx, tail.0));
            }
            let shard_count = extra_shards.len();
            for (idx, (_, pq)) in extra_shards.into_iter().enumerate() {
                let rel = if idx == 0 {
                    "vectors/vectors.parquet".to_string()
                } else {
                    format!("vectors/vectors-{idx:05}.parquet")
                };
                extra_files.insert(rel, pq);
            }
            if vector_rows_exported > 0 {
                vector_export_mode = "parquet_reuse_eligible".into();
                vector_note = format!("已写入 {} 条 1024 维当前 profile 向量，目标端指纹一致时可直接复用", vector_rows_exported);
                if shard_count > 1 {
                    vector_note.push_str(&format!("（按大小分 {shard_count} 个 parquet 分片存放于 vectors/ 下）"));
                }
            } else {
                vector_export_mode = "reembed_on_target".into();
                vector_note = "当前库无可随包复用的 1024 维当前 profile 向量，目标端将按需重嵌".into();
            }
        }
    }

    let loss_json = if redact || omitted_ev > 0 || !loss_items.is_empty() {
        Some(json!({
            "redaction_profile": redact_profile,
            "redacted_episode_count": erased_or_redacted_ep_ids.len(),
            "omitted_evidence_count": omitted_ev.max(loss_items.len() as i64),
            "items": loss_items,
        }))
    } else {
        None
    };

    let mut record_counts = serde_json::Map::new();
    for (_, rt) in memtrace_bundle::bundle::RECORD_FILES {
        let k = format!("mt:{rt}");
        record_counts.insert(rt.to_string(), json!(map.get(&k).map(|v| v.len()).unwrap_or(0)));
    }

    warnings.push("tags/collections 属于个人本地组织维度，不属于 .mtrace 14 类契约记录，未写入记录流".to_string());

    Ok(ExportRowsResult {
        map, extra_files, loss_report: loss_json, to_commit_id, manifest_branch_id: target_branch_id,
        stats: json!({
            "vector_export_mode": vector_export_mode,
            "vector_rows_exported": vector_rows_exported,
            "vector_note": vector_note,
            "record_counts": Value::Object(record_counts),
            "warnings": warnings,
        }),
    })
}

pub fn origin_namespace_for_local_db(conn: &Connection) -> String {
    let tid = meta_get(conn, "tenant_id").ok().flatten().unwrap_or_else(|| Uuid::new_v4().to_string());
    format!("memtrace-personal:{tid}")
}

pub(crate) fn active_profile_from_conn(conn: &Connection) -> EmbeddingProfile {
    meta_get(conn, "embedding_profile_json").ok().flatten()
        .and_then(|s| serde_json::from_str::<EmbeddingProfile>(&s).ok())
        .unwrap_or_else(EmbeddingProfile::local_default)
}


pub(crate) fn current_process_anon_mb() -> f64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(txt) = std::fs::read_to_string("/proc/self/smaps_rollup") {
            for ln in txt.lines() {
                if let Some(rest) = ln.strip_prefix("Anonymous:") {
                    if let Some(kb) = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) {
                        return (kb / 1024.0 * 10.0).round() / 10.0;
                    }
                }
            }
        }
    }
    -1.0
}

pub(crate) fn trim_process_heap_free_pages() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::os::raw::c_int;
        }
        let _ = malloc_trim(0);
    }
}

pub async fn export_personal_bundle(
    engine: &PersonalEngine,
    opts: &PersonalExportOptions,
) -> LocalResult<(ExportedBundle, Value)> {
    engine.db().barrier().await?;
    let paths = DbPaths::from_root(engine.root_dir());
    let space_id = opts.space_id.unwrap_or_else(|| engine.default_space_id());
    let signer = if opts.sign {
        Some(load_or_create_signing_identity(&paths)?)
    } else {
        None
    };

    if let Some(s) = signer.as_ref().filter(|_| !engine.db().read_only) {
        let kid = s.key_id.clone();
        let pem = s.public_pem.clone();
        engine.db().write(move |conn| {
            crate::transfer_keys::add_trusted_signer(conn, &kid, Some(&pem))?;
            Ok(())
        }).await?;
    }

    let origin_ns_effective = opts.origin_namespace.clone().unwrap_or_else(|| format!("memtrace-personal:{}", engine.tenant_id()));
    let blobs_dir = paths.blobs_dir.clone();
    let opts_c = opts.clone();
    let origin_ns_c = origin_ns_effective.clone();
    let signer_c = signer.clone();

    let (built, prof) = engine.db().read(move |conn| {
        conn.execute_batch("BEGIN DEFERRED")?;
        let inner = (|| -> LocalResult<(ExportRowsResult, EmbeddingProfile)> {
            let prof = active_profile_from_conn(conn);
            let rows = build_export_rows(conn, space_id, &opts_c, &blobs_dir, &prof, &origin_ns_c)?;
            Ok((rows, prof))
        })();
        match &inner {
            Ok(_) => { conn.execute_batch("COMMIT")?; }
            Err(_) => { let _ = conn.execute_batch("ROLLBACK"); }
        }
        inner
    }).await?;

    let anon_after_build_rows = current_process_anon_mb();
    trim_process_heap_free_pages();
    let anon_after_rows_trim = current_process_anon_mb();

    let req = ExportRequest {
        origin_namespace: origin_ns_effective.clone(),
        package_kind: if opts.package_kind == "filtered_subset" { "filtered_subset".into() } else { "snapshot".into() },
        identity_policy: "provenance_preserve".into(),
        redaction_profile: opts.redaction_profile.clone(),
        include_vectors: opts.include_vectors,
        pinned_model_profiles: vec![prof.to_manifest_json()],
    };

    let bundle = build_bundle_from_jsonl_sinks(
        built.map, built.extra_files, &req, space_id, built.manifest_branch_id, None, built.to_commit_id,
        &origin_ns_effective, signer_c.as_ref().map(|s| s.private_pem.as_str()), built.loss_report,
    )?;

    let trust = TrustPolicy {
        pinned_keys: signer_c.as_ref().map(|s| vec![s.key_id.clone()]).unwrap_or_default(),
        allow_unsigned: signer_c.is_none(),
    };
    // Full streaming self-verification (schema + domain + closure + hash + signature) without materializing records.
    let anon_after_build_bundle = current_process_anon_mb();
    verify_package_files_low_memory(&bundle.files, &trust).map_err(|e| {
        PersonalError::business("MTX-EXPORT-SELF-VERIFY", format!("export package failed self-verification ({}): {}", e.code, e.message))
    })?;
    let anon_after_self_verify = current_process_anon_mb();
    trim_process_heap_free_pages();

    let (s_type, kid_extracted, _) = extract_signer_from_manifest_files(&bundle.files);
    let mut extra = built.stats;
    extra["signer"] = json!({
        "type": s_type,
        "key_id": signer_c.as_ref().map(|s| s.key_id.clone()).unwrap_or(kid_extracted),
        "public_key_pem": signer_c.as_ref().map(|s| s.public_pem.clone()).unwrap_or_default(),
    });
    extra["package_id"] = bundle.manifest["package_id"].clone();
    extra["origin_namespace"] = json!(origin_ns_effective);
    extra["target_space_id"] = json!(space_id);
    extra["stage_anon_mb"] = json!({
        "after_build_rows": anon_after_build_rows,
        "after_build_rows_trim": anon_after_rows_trim,
        "after_build_bundle": anon_after_build_bundle,
        "after_self_verify": anon_after_self_verify,
        "after_final_trim": current_process_anon_mb(),
    });

    Ok((bundle, extra))
}

pub fn pack_export_files(
    files: &BTreeMap<String, Vec<u8>>,
    use_zstd: bool,
    age_passphrase: Option<&str>,
    age_recipient_public_keys: &[String],
) -> LocalResult<Vec<u8>> {
    let mut raw = memtrace_bundle::archive::write_tar_bytes(files).map_err(PersonalError::from)?;
    if use_zstd {
        raw = memtrace_bundle::archive::compress_zstd(&raw).map_err(PersonalError::from)?;
    }
    if let Some(pass) = age_passphrase.filter(|p| !p.is_empty()) {
        raw = memtrace_bundle::crypto::age_encrypt_passphrase(&raw, pass).map_err(PersonalError::from)?;
    } else if !age_recipient_public_keys.is_empty() {
        raw = memtrace_bundle::crypto::age_encrypt_recipients(&raw, age_recipient_public_keys).map_err(PersonalError::from)?;
    }
    Ok(raw)
}

pub fn write_file_atomic(dest: &Path, bytes: &[u8]) -> LocalResult<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_file_name(format!(".{}.tmp-{}", dest.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "pkg".into()), std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

pub fn set_restrictive_file_perms(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    let _ = path;
}
