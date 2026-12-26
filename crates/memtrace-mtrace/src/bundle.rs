use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::domain::valid_member_path;
use memtrace_core::hash::{sha256_hex, sha_tag};
use memtrace_core::signing::{key_id_from_public_pem, sign_manifest};
use memtrace_store::authz::AuthContext;
use memtrace_store::Engine;
use memtrace_store::StoreError;

use crate::parquet_io::VectorRow;
use crate::{MResult};

pub const RECORD_FILES: &[(&str, &str)] = &[
    ("spaces.jsonl", "space"),
    ("branches.jsonl", "branch"),
    ("commits.jsonl", "commit"),
    ("predicates.jsonl", "predicate_def"),
    ("entities.jsonl", "entity"),
    ("episodes.jsonl", "episode"),
    ("assertions_revisions.jsonl", "assertion_revision"),
    ("evidence_links.jsonl", "evidence_link"),
    ("revision_links.jsonl", "revision_link"),
    ("branch_history.jsonl", "branch_history_entry"),
    ("observations.jsonl", "observation_revision"),
    ("procedures.jsonl", "procedure_version"),
    ("context_blocks.jsonl", "context_block"),
    ("origin_identity_map.jsonl", "origin_identity_map_entry"),
];

pub fn iso_micros(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

pub fn iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn iso_opt(dt: Option<DateTime<Utc>>) -> Value {
    match dt {
        Some(d) => json!(iso(d)),
        None => Value::Null,
    }
}

fn normalize_entity_type(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if cleaned.is_empty() {
        return "Entity".into();
    }
    let mut chs = cleaned.chars();
    let first = chs.next().unwrap().to_ascii_uppercase();
    let rest: String = chs.collect();
    let out = format!("{first}{rest}");
    out.chars().take(64).collect()
}

fn iv_json(from: DateTime<Utc>, to: Option<DateTime<Utc>>) -> Value {
    json!({"from": iso(from), "to": iso_opt(to)})
}

#[derive(Debug, Clone)]
pub struct ExportRequest {
    pub origin_namespace: String,
    pub package_kind: String, // snapshot | incremental | filtered_subset | redacted_skill_pack | dr_clone
    pub identity_policy: String,
    pub redaction_profile: String,
    pub include_vectors: bool,
    pub pinned_model_profiles: Vec<Value>,
}

pub struct ExportedBundle {
    pub files: BTreeMap<String, Vec<u8>>,
    pub manifest: Value,
    pub report: Value,
}


fn encode_subject_refs(raw: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for s in raw {
        let mapped = if uuid::Uuid::parse_str(&s).is_ok() {
            format!("entity:{s}")
        } else if !s.is_empty() && s.len() <= 120 && s.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-')) {
            s.clone()
        } else {
            let clean: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-') { c } else { '-' }).collect();
            format!("subj:{clean}").chars().take(128).collect()
        };
        if seen.insert(mapped.clone()) {
            out.push(mapped);
        }
    }
    out
}

pub fn jsonl_bytes(rows: &[Value]) -> Vec<u8> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut s = String::new();
    for r in rows {
        s.push_str(&serde_json::to_string(r).unwrap_or_else(|_| "{}".into()));
        s.push('\n');
    }
    s.into_bytes()
}

#[allow(clippy::too_many_arguments)]
pub fn build_manifest_and_files(
    mut record_rows: BTreeMap<String, Vec<Value>>,
    extra_files: BTreeMap<String, Vec<u8>>,
    req: &ExportRequest,
    space_id: Uuid,
    branch_id: Uuid,
    from_commit_id: Option<Uuid>,
    to_commit_id: Uuid,
    origin_namespace: &str,
    signing_private_pem: Option<&str>,
    redaction_loss_report: Option<Value>,
) -> MResult<ExportedBundle> {
    let mut files = BTreeMap::new();
    let mut manifest_files = Vec::new();

    for (fname, rtype) in RECORD_FILES {
        let rel = format!("records/{fname}");
        let key = format!("mt:{rtype}");
        let rows = record_rows.remove(&key).unwrap_or_default();
        let bytes = jsonl_bytes(&rows);
        let row_count = rows.len();
        let sha = sha_tag(&bytes);
        manifest_files.push(json!({
            "path": rel,
            "sha256": sha,
            "uncompressed_bytes": bytes.len() as u64,
            "row_count": row_count,
        }));
        files.insert(rel, bytes);
    }

    if let Some(loss) = redaction_loss_report {
        let rel = "records/redaction_loss_report.json".to_string();
        let bytes = serde_json::to_vec_pretty(&loss).unwrap_or_default();
        let sha = sha_tag(&bytes);
        manifest_files.push(json!({"path": rel, "sha256": sha, "uncompressed_bytes": bytes.len() as u64, "row_count": null}));
        files.insert(rel, bytes);
    }

    for (rel, bytes) in extra_files {
        if !valid_member_path(&rel) {
            return Err(StoreError::business("MT-PKG-PATH-001", format!("extra file path '{rel}' is not a manifest-valid member path")));
        }
        let sha = sha_tag(&bytes);
        manifest_files.push(json!({"path": rel, "sha256": sha, "uncompressed_bytes": bytes.len() as u64, "row_count": null}));
        files.insert(rel, bytes);
    }

    manifest_files.sort_by(|a, b| a["path"].as_str().unwrap_or("").cmp(b["path"].as_str().unwrap_or("")));

    let emb_models = if req.pinned_model_profiles.is_empty() {
        let d = memtrace_store::embed::EmbeddingProfile::local_default();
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
            "includes_raw_episodes": !redacted_present(&record_rows, &files),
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
        if let Some(extra_loss) = loss_summary_from_files(&files) {
            manifest["dependency_closure"]["omitted_evidence_count"] = json!(extra_loss);
        }
    }

    if let Some(priv_pem) = signing_private_pem {
        // Reconstruct public PEM from private PEM deterministically.
        let kp = memtrace_core::signing::keypair_from_private_pem(priv_pem)
            .map_err(|e| StoreError::invalid_params(format!("invalid signing key PEM: {e}")))?;
        let pub_pem = kp.public_key_pem.clone();
        let key_id = key_id_from_public_pem(&pub_pem).map_err(StoreError::from)?;
        manifest["integrity"]["signature"] = json!({
            "type": "ed25519",
            "key_id": key_id,
            "public_key_pem": pub_pem,
            "detached_signature_path": "signatures/manifest.sig",
        });
        let sig_bytes = sign_manifest(priv_pem, &manifest).map_err(StoreError::from)?;
        files.insert("signatures/manifest.sig".to_string(), sig_bytes);
    }

    let manifest_bytes = {
        let mut b = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
        b.push(b'\n');
        b
    };
    files.insert("mtrace-manifest.json".to_string(), manifest_bytes.clone());

    let mut paths_to_hash: Vec<String> = vec!["mtrace-manifest.json".to_string()];
    for mf in manifest["files"].as_array().into_iter().flatten() {
        paths_to_hash.push(mf["path"].as_str().unwrap_or("").to_string());
    }
    paths_to_hash.sort();
    let mut checksum_lines = String::new();
    for p in &paths_to_hash {
        let data = files.get(p).ok_or_else(|| StoreError::internal(format!("manifest-tracked file missing in bundle: {p}")))?;
        checksum_lines.push_str(&format!("{}  {}\n", sha256_hex(data), p));
    }
    files.insert("checksums.sha256".to_string(), checksum_lines.into_bytes());

    let files_count = manifest["files"].as_array().map(|a| a.len()).unwrap_or(0);
    let signed_flag = signing_private_pem_present(&files);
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

fn redacted_present(_records: &BTreeMap<String, Vec<Value>>, files: &BTreeMap<String, Vec<u8>>) -> bool {
    files.contains_key("records/redaction_loss_report.json")
}

fn loss_summary_from_files(files: &BTreeMap<String, Vec<u8>>) -> Option<i64> {
    let b = files.get("records/redaction_loss_report.json")?;
    let v: Value = serde_json::from_slice(b).ok()?;
    Some(v.get("omitted_evidence_count").and_then(Value::as_i64).unwrap_or(0))
}

fn signing_private_pem_present(files: &BTreeMap<String, Vec<u8>>) -> bool {
    files.contains_key("signatures/manifest.sig")
}


#[allow(clippy::too_many_arguments)]
pub async fn export_space_to_bundle(
engine: &Engine,
    auth: &AuthContext,
    space_id: Uuid,
    branch_id: Option<Uuid>,
    from_commit_id: Option<Uuid>,
    to_commit_id: Option<Uuid>,
    req: &ExportRequest,
    origin_namespace: &str,
    signing_private_pem: Option<&str>,
    blob_dir: &Path,
) -> MResult<ExportedBundle> {
    engine.ensure_space_access(auth, space_id, memtrace_core::types::ScopeName::Export)
        .await
        .map_err(|_| StoreError::space_forbidden("memory:export scope or space read access required"))?;

    let branch_id = match branch_id {
        Some(b) => b,
        None => engine.default_branch_of(space_id).await?,
    };
    let origin_ns = origin_namespace.to_string();
    let pkg_kind = req.package_kind.clone();
    let redact = req.redaction_profile != "none";
    let redact_profile = req.redaction_profile.clone();
    let include_vectors = req.include_vectors;

    let (record_rows, extra_files, loss_report, to_cid_final, from_cid_final) =
        engine.store.run_in_tenant_tx(auth, |mut tx| {
            Box::pin(async move {
                let res: memtrace_store::SResult<_> = (async {
                    let conn: &mut PgConnection = &mut tx;

                
                let bmeta = memtrace_store::commits::load_branch_meta(&mut *conn, space_id, branch_id).await?;

                let (to_ls, to_cid) = match to_commit_id {
                    Some(c) => {
                        let ls: Option<i64> = sqlx::query_scalar("SELECT local_seq FROM space_commits WHERE space_id=$1 AND commit_id=$2")
                            .bind(space_id).bind(c).fetch_optional(&mut *conn).await?;
                        (ls.unwrap_or(bmeta.head_local_seq).min(bmeta.head_local_seq), c)
                    }
                    None => (bmeta.head_local_seq, bmeta.head_commit_id),
                };
                let from_ls: i64 = match from_commit_id {
                    Some(fc) => {
                        let ls: Option<i64> = sqlx::query_scalar("SELECT local_seq FROM space_commits WHERE space_id=$1 AND commit_id=$2")
                            .bind(space_id).bind(fc).fetch_optional(&mut *conn).await?;
                        ls.unwrap_or(0)
                    }
                    None => 0,
                };

                let mut map: BTreeMap<String, Vec<Value>> = BTreeMap::new();
                for (_, rt) in RECORD_FILES {
                    map.insert(format!("mt:{rt}"), Vec::new());
                }
                let mut extra_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();

                // spaces
                let srow = sqlx::query("SELECT space_id, owner_principal_id, space_kind, ontology_version, policy_config, created_at FROM spaces WHERE space_id=$1")
                    .bind(space_id).fetch_one(&mut *conn).await?;
                map.get_mut("mt:space").unwrap().push(json!({
                    "record_type": "space", "record_version": 1,
                    "space_id": space_id, "owner_principal_id": srow.get::<String, _>("owner_principal_id"),
                    "space_kind": srow.get::<String, _>("space_kind"), "ontology_version": srow.get::<String, _>("ontology_version"),
                    "policy_template": srow.get::<Value, _>("policy_config"),
                    "created_at": iso(srow.get::<DateTime<Utc>, _>("created_at")),
                }));

                // branches
                let brows = sqlx::query(
                    "SELECT b.branch_id, b.space_id, b.name, b.parent_branch_id, b.fork_parent_local_seq, b.head_local_seq,
                            COALESCE(b.head_commit_id, (SELECT c.commit_id FROM space_commits c WHERE c.space_id=b.space_id AND c.branch_id=b.branch_id ORDER BY local_seq ASC LIMIT 1)) AS head_commit_id,
                            b.status
                     FROM branches b WHERE b.space_id=$1 ORDER BY b.created_at, b.branch_id",
                ).bind(space_id).fetch_all(&mut *conn).await?;
                for b in &brows {
                    map.get_mut("mt:branch").unwrap().push(json!({
                        "record_type": "branch", "record_version": 1,
                        "branch_id": b.get::<Uuid, _>("branch_id"), "space_id": space_id, "name": b.get::<String, _>("name"),
                        "parent_branch_id": b.get::<Option<Uuid>, _>("parent_branch_id"),
                        "fork_parent_local_seq": b.get::<Option<i64>, _>("fork_parent_local_seq"),
                        "head_local_seq": b.get::<i64, _>("head_local_seq"),
                        "head_commit_id": b.get::<Uuid, _>("head_commit_id"),
                        "status": b.get::<String, _>("status"),
                    }));
                }

                // commits
                let crows = sqlx::query("SELECT commit_id, branch_id, local_seq, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version, prev_hash, batch_hash FROM space_commits WHERE space_id=$1 ORDER BY space_seq")
                    .bind(space_id).fetch_all(&mut *conn).await?;
                for c in &crows {
                    let mut o = json!({
                        "record_type": "commit", "record_version": 1,
                        "commit_id": c.get::<Uuid, _>("commit_id"), "branch_id": c.get::<Uuid, _>("branch_id"),
                        "local_seq": c.get::<i64, _>("local_seq"), "parent_commit_id": c.get::<Option<Uuid>, _>("parent_commit_id"),
                        "committed_at": iso(c.get::<DateTime<Utc>, _>("committed_at")),
                        "author_principal_id": c.get::<String, _>("author_principal_id"),
                        "reason": c.get::<String, _>("reason"), "policy_version": c.get::<String, _>("policy_version"),
                        "batch_hash": c.get::<String, _>("batch_hash"), "prev_hash": c.get::<Option<String>, _>("prev_hash"),
                    });
                    if let Some(aa) = c.try_get::<Option<String>, _>("actor_agent_id")? {
                        o["actor_agent_id"] = json!(aa);
                    }
                    map.get_mut("mt:commit").unwrap().push(o);
                }

                // predicates
                let prows = sqlx::query("SELECT predicate_id, value_type, cardinality, temporal_kind, conflict_scope_dims, authority_policy, mutually_exclusive_with, pii_class, ontology_version FROM predicate_defs WHERE space_id=$1 ORDER BY predicate_id")
                    .bind(space_id).fetch_all(&mut *conn).await?;
                for p in &prows {
                    map.get_mut("mt:predicate_def").unwrap().push(json!({
                        "record_type": "predicate_def", "record_version": 1,
                        "name": p.get::<String, _>("predicate_id"), "value_type": p.get::<String, _>("value_type"),
                        "cardinality": p.get::<String, _>("cardinality"), "temporal_kind": p.get::<String, _>("temporal_kind"),
                        "conflict_scope_dims": p.get::<Vec<String>, _>("conflict_scope_dims"),
                        "authority_policy": p.get::<String, _>("authority_policy"),
                        "mutually_exclusive_with": p.get::<Vec<String>, _>("mutually_exclusive_with"),
                        "pii_class": p.get::<String, _>("pii_class"), "ontology_version": p.get::<String, _>("ontology_version"),
                    }));
                }

                // entities with aliases and external keys
                    let erows = sqlx::query("SELECT entity_id, entity_type, canonical_name, profile_revision_id, merged_into_entity_id, created_at FROM entities WHERE space_id=$1 ORDER BY created_at")
                        .bind(space_id).fetch_all(&mut *conn).await?;
                    let mut alias_map: HashMap<Uuid, Vec<String>> = HashMap::new();
                    let arows = sqlx::query("SELECT entity_id, normalized_alias FROM entity_aliases WHERE space_id=$1")
                        .bind(space_id).fetch_all(&mut *conn).await?;
                    for a in &arows {
                        alias_map.entry(a.get("entity_id")).or_default().push(a.get("normalized_alias"));
                    }
                    let mut key_map: HashMap<Uuid, Vec<Value>> = HashMap::new();
                    let krows = sqlx::query("SELECT entity_id, key_type, normalized_value FROM entity_keys WHERE space_id=$1")
                        .bind(space_id).fetch_all(&mut *conn).await?;
                    for k in &krows {
                        key_map.entry(k.get("entity_id")).or_default().push(json!({"key_type": k.get::<String, _>("key_type"), "normalized_value": k.get::<String, _>("normalized_value")}));
                    }
                    for e in &erows {
                        let eid: Uuid = e.get("entity_id");
                        let mut o = json!({
                            "record_type": "entity", "record_version": 1, "entity_id": eid,
                            "entity_type": normalize_entity_type(&e.get::<String, _>("entity_type")),
                            "canonical_name": e.get::<String, _>("canonical_name"),
                            "aliases": alias_map.get(&eid).cloned().unwrap_or_default(),
                            "external_keys": key_map.get(&eid).cloned().unwrap_or_default(),
                            "created_at": iso(e.get::<DateTime<Utc>, _>("created_at")),
                        });
                        if let Some(pr) = e.try_get::<Option<Uuid>, _>("profile_revision_id")? {
                            o["profile_revision_id"] = json!(pr);
                        }
                        if let Some(mg) = e.try_get::<Option<Uuid>, _>("merged_into_entity_id")? {
                            o["merged_into_entity_id"] = json!(mg);
                        }
                        map.get_mut("mt:entity").unwrap().push(o);
                    }

                    // episodes
                    let eprows = sqlx::query(
                        "SELECT episode_id, session_id, actor_id, experiencer_id, subject_ids, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, occurred_to, time_precision, time_zone, time_text, content, blob_sha256, blob_bytes, content_sha256, sensitivity, retention_until, legal_hold, erased_at, created_at
                         FROM episodes WHERE space_id=$1 ORDER BY created_at, episode_id",
                    ).bind(space_id).fetch_all(&mut *conn).await?;
                    let mut exported_ep_ids: BTreeSet<Uuid> = BTreeSet::new();
                    let mut erased_or_redacted_ep_ids: BTreeSet<Uuid> = BTreeSet::new();
                    let mut loss_items = Vec::new();
                    for ep in &eprows {
                        let eid: Uuid = ep.get("episode_id");
                        exported_ep_ids.insert(eid);
                        let erased = ep.try_get::<Option<DateTime<Utc>>, _>("erased_at")?.is_some();
                        let mut content = ep.try_get::<Option<Value>, _>("content")?;
                        let mut csha = ep.try_get::<Option<String>, _>("content_sha256")?;
                        if redact && !erased {
                            let before_len = content.as_ref().and_then(|c| c.get("inline_text")).and_then(Value::as_str).map(|s| s.len()).unwrap_or(0);
                            let placeholder = "[REDACTED]";
                            content = Some(json!({"inline_text": placeholder}));
                            csha = Some(sha_tag(placeholder.as_bytes()));
                            erased_or_redacted_ep_ids.insert(eid);
                            loss_items.push(json!({"episode_id": eid, "reason": "redaction_profile content replaced", "original_inline_bytes": before_len}));
                        }
                        let mut o = json!({
                            "record_type": "episode", "record_version": 1, "episode_id": eid,
                            "actor_id": ep.get::<String, _>("actor_id"), "experiencer_id": ep.get::<String, _>("experiencer_id"),
                            "subject_ids": encode_subject_refs(ep.get::<Vec<String>, _>("subject_ids")),
                            "source_kind": ep.get::<String, _>("source_kind"), "trust_tier": ep.get::<String, _>("trust_tier"),
                            "modality": ep.get::<String, _>("modality"), "polarity": ep.get::<String, _>("polarity"),
                            "reference_time": iso(ep.get::<DateTime<Utc>, _>("reference_time")),
                            "occurred_during": iv_json(ep.get::<DateTime<Utc>, _>("occurred_from"), ep.get::<Option<DateTime<Utc>>, _>("occurred_to")),
                            "time_precision": ep.get::<String, _>("time_precision"), "sensitivity": ep.get::<String, _>("sensitivity"),
                            "legal_hold": ep.get::<bool, _>("legal_hold"), "erased_at": iso_opt(ep.try_get::<Option<DateTime<Utc>>, _>("erased_at")?),
                            "created_at": iso(ep.get::<DateTime<Utc>, _>("created_at")),
                        });
                        if let Some(sid) = ep.try_get::<Option<String>, _>("session_id")? {
                            o["session_id"] = json!(sid);
                        }
                        if let Some(tz) = ep.try_get::<Option<String>, _>("time_zone")? {
                            o["time_zone"] = json!(tz);
                        }
                        if let Some(tt) = ep.try_get::<Option<String>, _>("time_text")? {
                            o["time_text"] = json!(tt);
                        }
                        if let Some(ru) = ep.try_get::<Option<DateTime<Utc>>, _>("retention_until")? {
                            o["retention_until"] = json!(iso(ru));
                        }
                        if !erased {
                            if let Some(c) = content {
                                o["content"] = c;
                            } else if let Some(bs) = ep.try_get::<Option<String>, _>("blob_sha256")? {
                                let bb = ep.try_get::<Option<i64>, _>("blob_bytes")?.unwrap_or(0);
                                o["content"] = json!({"blob_sha256": bs, "byte_size": bb});
                                // Load external blob into package if present on disk.
                                let hex_p = bs.trim_start_matches("sha256:");
                                let disk_p = blob_dir.join("blobs/sha256").join(hex_p);
                                if let Ok(bytes) = std::fs::read(&disk_p) {
                                    extra_files.insert(format!("blobs/sha256/{hex_p}"), bytes);
                                } else {
                                    return Err(StoreError::business("MTX-BLOB-MISSING", format!("referenced blob {bs} not found on storage")));
                                }
                            }
                            o["content_sha256"] = json!(csha);
                        }
                        map.get_mut("mt:episode").unwrap().push(o);
                    }

                    // Collect all revisions; filter to those referenced by branch history subset when incremental.
                    let mut all_revs = Vec::new();
                    let ar_rows = sqlx::query(
                        "SELECT revision_id, assertion_id, slot_id, subject_entity_id, predicate_id, object_entity_id, object_value, scope, scope_hash, valid_from, valid_to, time_precision, time_text, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, created_at FROM assertion_revisions WHERE space_id=$1 ORDER BY created_at",
                    ).bind(space_id).fetch_all(&mut *conn).await?;
                    let mut rev_set_all = BTreeSet::new();
                    let mut rev_by_id: HashMap<Uuid, Value> = HashMap::new();
                    for r in &ar_rows {
                        let rid: Uuid = r.get("revision_id");
                        let object = if let Some(oe) = r.get::<Option<Uuid>, _>("object_entity_id") {
                            json!({"kind": "entity", "entity_id": oe})
                        } else {
                            json!({"kind": "value", "value": r.get::<Option<Value>, _>("object_value")})
                        };
                        let mut o = json!({
                            "record_type": "assertion_revision", "record_version": 1,
                            "revision_id": rid, "assertion_id": r.get::<Uuid, _>("assertion_id"), "slot_id": r.get::<Option<Uuid>, _>("slot_id"),
                            "subject_entity_id": r.get::<Uuid, _>("subject_entity_id"), "predicate_id": r.get::<String, _>("predicate_id"),
                            "object": object, "scope": r.get::<Value, _>("scope"), "scope_hash": r.get::<String, _>("scope_hash"),
                            "valid_during": iv_json(r.get::<DateTime<Utc>, _>("valid_from"), r.get::<Option<DateTime<Utc>>, _>("valid_to")),
                            "time_precision": r.get::<String, _>("time_precision"),
                            "reference_time": iso(r.get::<DateTime<Utc>, _>("reference_time")),
                            "modality": r.get::<String, _>("modality"), "polarity": r.get::<String, _>("polarity"),
                            "confidence": r.get::<f64, _>("confidence"), "status": r.get::<String, _>("initial_status"),
                            "epistemic_origin": r.get::<String, _>("epistemic_origin"), "created_at": iso(r.get::<DateTime<Utc>, _>("created_at")),
                            "tx_from": iso_micros(r.get::<DateTime<Utc>, _>("created_at")),
                        });
                        if let Some(tt) = r.try_get::<Option<String>, _>("time_text")? {
                            o["time_text"] = json!(tt);
                        }
                        rev_set_all.insert(rid);
                        rev_by_id.insert(rid, o.clone());
                        all_revs.push(rid);
                    }
                    let _ = all_revs;

                    // Branch history from append-only events via LEAD fold per (branch, assertion).
                    let ev_rows = sqlx::query(
                        "SELECT branch_id, assertion_id, event_seq, revision_id, state, tx_from FROM branch_assertion_events WHERE space_id=$1 ORDER BY branch_id, assertion_id, event_seq",
                    ).bind(space_id).fetch_all(&mut *conn).await?;
                    #[allow(clippy::type_complexity)]
                    let mut groups: BTreeMap<(Uuid, Uuid), Vec<(i64, Option<Uuid>, String, DateTime<Utc>)>> = BTreeMap::new();
                    for ev in &ev_rows {
                        groups.entry((ev.get("branch_id"), ev.get("assertion_id"))).or_default()
                            .push((ev.get("event_seq"), ev.get("revision_id"), ev.get("state"), ev.get("tx_from")));
                    }
                    let mut needed_rev_ids: BTreeSet<Uuid> = BTreeSet::new();
                    let is_incr = pkg_kind == "incremental";
                    for ((b_id, aid), list) in &groups {
                        for (i, (seq, rid, st, txf)) in list.iter().enumerate() {
                            let include = if is_incr {
                                *b_id == branch_id && *seq > from_ls && *seq <= to_ls
                            } else {
                                // Snapshot: export intervals on branches up to selected head; for other branches keep up to their head.
                                *b_id != branch_id || *seq <= to_ls
                            };
                            if !include {
                                continue;
                            }
                            let (next_seq, tx_to_final) = if is_incr {
                                let horizon_next = to_ls + 1;
                                let raw_next = list.get(i + 1).map(|x| x.0);
                                let ns = raw_next.map(|n| n.min(horizon_next)).unwrap_or(horizon_next);
                                let tto = if raw_next.map(|n| n > to_ls).unwrap_or(true) {
                                    None
                                } else {
                                    list.get(i + 1).map(|x| x.3).filter(|nt| *nt > *txf)
                                };
                                (Some(ns.max(seq + 1)), tto)
                            } else {
                                (list.get(i + 1).map(|x| x.0), list.get(i + 1).map(|x| x.3).filter(|nt| *nt > *txf))
                            };
                            map.get_mut("mt:branch_history_entry").unwrap().push(json!({
                                "record_type": "branch_history_entry", "record_version": 1,
                                "branch_id": b_id, "assertion_id": aid, "revision_id": rid, "state": st,
                                "local_seq_from": seq, "local_seq_to": next_seq,
                                "tx_from": iso_micros(*txf), "tx_to": tx_to_final.map(iso_micros),
                            }));
                            if let Some(r) = rid {
                                needed_rev_ids.insert(*r);
                            }
                        }
                    }

                    if is_incr {
                        for rid in &needed_rev_ids {
                            if let Some(r) = rev_by_id.get(rid) {
                                map.get_mut("mt:assertion_revision").unwrap().push(r.clone());
                            }
                        }
                    } else {
                        for r in &all_revs {
                            if let Some(rv) = rev_by_id.get(r) {
                                map.get_mut("mt:assertion_revision").unwrap().push(rv.clone());
                            }
                        }
                    }
                    let exported_rev_ids: BTreeSet<Uuid> = map.get("mt:assertion_revision").unwrap().iter()
                        .map(|r| Uuid::parse_str(r["revision_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::nil())).collect();
                    let mut omitted_ev = 0i64;

                    // Evidence links closed over exported revisions & episodes.
                    let evl_rows = sqlx::query("SELECT evidence_id, revision_id, episode_id, role, span_start, span_end, quote_sha256 FROM evidence_links WHERE space_id=$1")
                        .bind(space_id).fetch_all(&mut *conn).await?;
                    for el in &evl_rows {
                        let rid: Uuid = el.get("revision_id");
                        let eid: Uuid = el.get("episode_id");
                        if !exported_rev_ids.contains(&rid) || !exported_ep_ids.contains(&eid) {
                            if exported_rev_ids.contains(&rid) {
                                omitted_ev += 1;
                            }
                            continue;
                        }
                        let mut spans: (Option<i64>, Option<i64>, Option<String>) = (
                            el.get("span_start"), el.get("span_end"), el.get("quote_sha256"),
                        );
                        if erased_or_redacted_ep_ids.contains(&eid) {
                            spans = (None, None, None);
                            omitted_ev += 1;
                        }
                        map.get_mut("mt:evidence_link").unwrap().push(json!({
                            "record_type": "evidence_link", "record_version": 1,
                            "evidence_id": el.get::<Uuid, _>("evidence_id"), "revision_id": rid, "episode_id": eid,
                            "role": el.get::<String, _>("role"), "span_start": spans.0, "span_end": spans.1, "quote_sha256": spans.2,
                        }));
                    }

                    // Revision links closed over exported revisions.
                    let rl_rows = sqlx::query("SELECT from_revision_id, to_revision_id, link_type, created_by, created_at FROM revision_links WHERE space_id=$1")
                        .bind(space_id).fetch_all(&mut *conn).await?;
                    for rl in &rl_rows {
                        let fr: Uuid = rl.get("from_revision_id");
                        let tr: Uuid = rl.get("to_revision_id");
                        if !exported_rev_ids.contains(&fr) || !exported_rev_ids.contains(&tr) {
                            continue;
                        }
                        map.get_mut("mt:revision_link").unwrap().push(json!({
                            "record_type": "revision_link", "record_version": 1,
                            "from_revision_id": fr, "to_revision_id": tr, "link_type": rl.get::<String, _>("link_type"),
                            "created_by": rl.get::<String, _>("created_by"), "created_at": iso(rl.get::<DateTime<Utc>, _>("created_at")),
                        }));
                    }

                    // Observations latest version per observation_id.
                    let obs_rows = sqlx::query(
                        "SELECT DISTINCT ON (observation_id) observation_id, revision_id, statement, supporting_revision_ids, contradicting_revision_ids, root_episode_ids, root_proof_count, confidence, valid_from, valid_to, status, covered_commit_id, created_at FROM observations WHERE space_id=$1 ORDER BY observation_id, version_seq DESC",
                    ).bind(space_id).fetch_all(&mut *conn).await?;
                    for ob in &obs_rows {
                        let sup: Vec<Uuid> = ob.get::<Vec<Uuid>, _>("supporting_revision_ids").into_iter().filter(|r| exported_rev_ids.contains(r)).collect();
                        let con: Vec<Uuid> = ob.get::<Vec<Uuid>, _>("contradicting_revision_ids").into_iter().filter(|r| exported_rev_ids.contains(r)).collect();
                        let roots: Vec<Uuid> = ob.get::<Vec<Uuid>, _>("root_episode_ids").into_iter().collect();
                        map.get_mut("mt:observation_revision").unwrap().push(json!({
                            "record_type": "observation_revision", "record_version": 1,
                            "observation_id": ob.get::<Uuid, _>("observation_id"), "revision_id": ob.get::<Uuid, _>("revision_id"),
                            "statement": ob.get::<String, _>("statement"), "supporting_revision_ids": sup, "contradicting_revision_ids": con,
                            "root_episode_ids": roots, "root_proof_count": roots.len() as i64,
                            "confidence": ob.get::<f64, _>("confidence"),
                            "valid_during": iv_json(ob.get::<DateTime<Utc>, _>("valid_from"), ob.get::<Option<DateTime<Utc>>, _>("valid_to")),
                            "status": ob.get::<String, _>("status"), "covered_commit_id": ob.get::<Uuid, _>("covered_commit_id"),
                            "created_at": iso(ob.get::<DateTime<Utc>, _>("created_at")),
                        }));
                    }

                    // Procedures all versions + skill blobs from blob_dir.
                    let pvr = sqlx::query(
                        "SELECT procedure_id, procedure_version_id, version_seq, name, display_description, kind, status, risk_tier, origin_trust_tier, target_role, scope, rule, workflow, skill_manifest, stats, derived_from_revision_ids, derived_from_episode_ids, created_by, activation, valid_from, valid_to, created_at FROM procedure_versions WHERE space_id=$1 ORDER BY procedure_id, version_seq",
                    ).bind(space_id).fetch_all(&mut *conn).await?;
                    let mut contains_scripts = false;
                    for pv in &pvr {
                        let mut o = json!({
                            "record_type": "procedure_version", "record_version": 1,
                            "procedure_id": pv.get::<Uuid, _>("procedure_id"), "procedure_version_id": pv.get::<Uuid, _>("procedure_version_id"),
                            "version_seq": pv.get::<i32, _>("version_seq"), "name": pv.get::<String, _>("name"),
                            "display_description": pv.get::<String, _>("display_description"), "kind": pv.get::<String, _>("kind"),
                            "status": pv.get::<String, _>("status"), "risk_tier": pv.get::<String, _>("risk_tier"),
                            "origin_trust_tier": pv.get::<String, _>("origin_trust_tier"), "target_role": pv.get::<String, _>("target_role"),
                            "scope": pv.get::<Value, _>("scope"), "stats": pv.get::<Value, _>("stats"),
                            "derived_from_revision_ids": pv.get::<Vec<Uuid>, _>("derived_from_revision_ids"),
                            "derived_from_episode_ids": pv.get::<Vec<Uuid>, _>("derived_from_episode_ids"),
                            "created_by": pv.get::<String, _>("created_by"),
                            "valid_during": iv_json(pv.get::<DateTime<Utc>, _>("valid_from"), pv.get::<Option<DateTime<Utc>>, _>("valid_to")),
                            "created_at": iso(pv.get::<DateTime<Utc>, _>("created_at")),
                        });
                        if let Some(r) = pv.try_get::<Option<Value>, _>("rule")? {
                            o["rule"] = r;
                        }
                        if let Some(w) = pv.try_get::<Option<Value>, _>("workflow")? {
                            o["workflow"] = w;
                        }
                        if let Some(sm) = pv.try_get::<Option<Value>, _>("skill_manifest")? {
                            if let Some(files_arr) = sm.get("files").and_then(Value::as_array) {
                                o["skill_files"] = json!(files_arr);
                                for sf in files_arr {
                                    if let Some(pth) = sf.get("path").and_then(Value::as_str) {
                                        if pth.starts_with("scripts/") {
                                            contains_scripts = true;
                                        }
                                    }
                                    if let Some(sha) = sf.get("sha256").and_then(Value::as_str) {
                                        let hp = sha.trim_start_matches("sha256:");
                                        let disk_p = blob_dir.join("blobs/sha256").join(hp);
                                        if let Ok(bytes) = std::fs::read(&disk_p) {
                                            extra_files.insert(format!("blobs/sha256/{hp}"), bytes);
                                        }
                                    }
                                }
                            } else {
                                o["skill_files"] = json!([]);
                            }
                            if let Some(comp) = sm.get("compatibility").and_then(Value::as_str) {
                                o["compatibility"] = json!(comp);
                            }
                        }
                        let raw_act = pv.try_get::<Option<Value>, _>("activation")?;
                        let st_s = pv.get::<String, _>("status");
                        if st_s == "active" || raw_act.as_ref().map(|v| v.is_object()).unwrap_or(false) {
                            let rk_s = pv.get::<String, _>("risk_tier");
                            let tr_s = pv.get::<String, _>("origin_trust_tier");
                            let cb_s = pv.get::<String, _>("created_by");
                            let ca_s = iso(pv.get::<DateTime<Utc>, _>("created_at"));
                            o["activation"] = memtrace_store::proc::normalize_procedure_activation(raw_act.as_ref(), &rk_s, &tr_s, &st_s, &cb_s, &ca_s);
                        }
                        map.get_mut("mt:procedure_version").unwrap().push(o);
                    }
                    let _ = contains_scripts;

                    // Context blocks.
                    let cbrows = sqlx::query("SELECT block_id, scope, session_id, label, content, token_limit, pinned, write_policy, version, updated_at FROM context_blocks WHERE space_id=$1")
                        .bind(space_id).fetch_all(&mut *conn).await?;
                    for cb in &cbrows {
                        let mut o = json!({
                            "record_type": "context_block", "record_version": 1,
                            "block_id": cb.get::<Uuid, _>("block_id"), "scope": cb.get::<String, _>("scope"),
                            "label": cb.get::<String, _>("label"), "content": cb.get::<String, _>("content"),
                            "token_limit": cb.get::<i32, _>("token_limit"), "pinned": cb.get::<bool, _>("pinned"),
                            "write_policy": cb.get::<String, _>("write_policy"), "version": cb.get::<i64, _>("version"),
                            "updated_at": iso(cb.get::<DateTime<Utc>, _>("updated_at")),
                        });
                        if let Some(sid) = cb.try_get::<Option<String>, _>("session_id")? {
                            o["session_id"] = json!(sid);
                        }
                        map.get_mut("mt:context_block").unwrap().push(o);
                    }

                    // Origin identity map entries for this space.
                    let omrows = sqlx::query("SELECT origin_namespace, source_space_id, source_id, target_id, item_kind, mapped_at FROM origin_identity_map WHERE space_id=$1")
                        .bind(space_id).fetch_all(&mut *conn).await?;
                    for om in &omrows {
                        map.get_mut("mt:origin_identity_map_entry").unwrap().push(json!({
                            "record_type": "origin_identity_map_entry", "record_version": 1,
                            "origin_namespace": om.get::<String, _>("origin_namespace"), "source_space_id": om.get::<Uuid, _>("source_space_id"),
                            "source_id": om.get::<Uuid, _>("source_id"), "target_id": om.get::<Uuid, _>("target_id"),
                            "item_kind": om.get::<String, _>("item_kind"), "mapped_at": iso(om.get::<DateTime<Utc>, _>("mapped_at")),
                        }));
                    }

                    // Vectors export (only if include_vectors).
                    if include_vectors {
                        let vrows = sqlx::query(
                            "SELECT source_item_id, rep_kind, source_item_kind, embedding::text AS vext FROM embeddings_mp_default WHERE space_id=$1 AND source_item_id IS NOT NULL",
                        ).bind(space_id).fetch_all(&mut *conn).await?;
                        if !vrows.is_empty() {
                            let mut vout = Vec::new();
                            
                            for vr in &vrows {
                                let vt: String = vr.get("vext");
                                let floats: Vec<f32> = vt.trim_matches(|c| c == '[' || c == ']').split(',').filter_map(|s| s.trim().parse::<f32>().ok()).collect();
                                if floats.is_empty() { continue; }
                                let kind: String = vr.get("source_item_kind");
                                vout.push(VectorRow {
                                    source_item_id: vr.get("source_item_id"),
                                    rep_kind: vr.get("rep_kind"),
                                    source_item_kind: kind,
                                    model_fingerprint: engine.embedder.profile().fingerprint_sha256.clone(),
                                    dim: floats.len() as i32,
                                    values: floats,
                                });
                            }
                            if !vout.is_empty() {
                                let pq = crate::parquet_io::write_vectors_parquet(&vout)
                                    .map_err(|e| StoreError::internal(e.to_string()))?;
                                extra_files.insert("vectors/vectors.parquet".into(), pq);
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

                    Ok((map, extra_files, loss_json, to_cid, from_commit_id))
                
                }).await;
                (tx, res)
            })
        }).await?;

    let req2 = ExportRequest {
        origin_namespace: req.origin_namespace.clone(),
        package_kind: req.package_kind.clone(),
        identity_policy: req.identity_policy.clone(),
        redaction_profile: req.redaction_profile.clone(),
        include_vectors: req.include_vectors,
        pinned_model_profiles: req.pinned_model_profiles.clone(),
    };
    build_manifest_and_files(
        record_rows, extra_files, &req2, space_id, branch_id, from_cid_final, to_cid_final,
        &origin_ns, signing_private_pem, loss_report,
    )
}

