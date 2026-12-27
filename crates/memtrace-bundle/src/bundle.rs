use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::domain::valid_member_path;
use memtrace_core::hash::{sha256_hex, sha_tag};
use memtrace_core::signing::{key_id_from_public_pem, sign_manifest};

use crate::{PackError, PResult};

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

pub fn normalize_entity_type(raw: &str) -> String {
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

pub fn iv_json(from: DateTime<Utc>, to: Option<DateTime<Utc>>) -> Value {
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

#[derive(Debug, Clone)]
pub struct ExportedBundle {
    pub files: BTreeMap<String, Vec<u8>>,
    pub manifest: Value,
    pub report: Value,
}


pub fn encode_subject_refs(raw: Vec<String>) -> Vec<String> {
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
) -> PResult<ExportedBundle> {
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
            return Err(PackError::business("MT-PKG-PATH-001", format!("extra file path '{rel}' is not a manifest-valid member path")));
        }
        let sha = sha_tag(&bytes);
        manifest_files.push(json!({"path": rel, "sha256": sha, "uncompressed_bytes": bytes.len() as u64, "row_count": null}));
        files.insert(rel, bytes);
    }

    manifest_files.sort_by(|a, b| a["path"].as_str().unwrap_or("").cmp(b["path"].as_str().unwrap_or("")));

    let emb_models = if req.pinned_model_profiles.is_empty() {
        let d = memtrace_core::embed::EmbeddingProfile::local_default();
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
            .map_err(|e| PackError::invalid_params(format!("invalid signing key PEM: {e}")))?;
        let pub_pem = kp.public_key_pem.clone();
        let key_id = key_id_from_public_pem(&pub_pem).map_err(PackError::from)?;
        manifest["integrity"]["signature"] = json!({
            "type": "ed25519",
            "key_id": key_id,
            "public_key_pem": pub_pem,
            "detached_signature_path": "signatures/manifest.sig",
        });
        let sig_bytes = sign_manifest(priv_pem, &manifest).map_err(PackError::from)?;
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
        let data = files.get(p).ok_or_else(|| PackError::internal(format!("manifest-tracked file missing in bundle: {p}")))?;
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

#[derive(Debug, Clone)]
pub struct BranchEventInput {
    pub branch_id: Uuid,
    pub assertion_id: Uuid,
    pub event_seq: i64,
    pub revision_id: Option<Uuid>,
    pub state: String,
    pub tx_from: DateTime<Utc>,
}

/// Shared LEAD fold of `branch_assertion_events` into `branch_history_entry` records.
/// Returns `(records, referenced_revision_ids)`; pure equivalent of the PG exporter fold.
pub fn fold_branch_history(
    events: &[BranchEventInput],
    branch_id: Uuid,
    from_ls: i64,
    to_ls: i64,
    package_kind: &str,
) -> (Vec<Value>, BTreeSet<Uuid>) {
    let mut sorted: Vec<&BranchEventInput> = events.iter().collect();
    sorted.sort_by_key(|e| (e.branch_id, e.assertion_id, e.event_seq));
    type BranchEventGroups = BTreeMap<(Uuid, Uuid), Vec<(i64, Option<Uuid>, String, DateTime<Utc>)>>;
    let mut groups: BranchEventGroups = BTreeMap::new();
    for ev in sorted {
        groups.entry((ev.branch_id, ev.assertion_id)).or_default()
            .push((ev.event_seq, ev.revision_id, ev.state.clone(), ev.tx_from));
    }
    let mut out = Vec::new();
    let mut needed_rev_ids: BTreeSet<Uuid> = BTreeSet::new();
    let is_incr = package_kind == "incremental";
    for ((b_id, aid), list) in &groups {
        for (i, (seq, rid, st, txf)) in list.iter().enumerate() {
            let include = if is_incr {
                *b_id == branch_id && *seq > from_ls && *seq <= to_ls
            } else {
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
            out.push(json!({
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
    (out, needed_rev_ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subject_refs_and_entity_type_normalization() {
        let u = Uuid::now_v7();
        let out = encode_subject_refs(vec![u.to_string(), "usr:alice".into(), "用户 张三".into(), u.to_string()]);
        assert_eq!(out.len(), 3, "must dedupe while preserving order: {out:?}");
        assert_eq!(out[0], format!("entity:{u}"));
        assert_eq!(out[1], "usr:alice");
        assert!(out[2].starts_with("subj:"));
        assert_eq!(normalize_entity_type("person"), "Person");
        assert_eq!(normalize_entity_type("!!!"), "Entity");

        let iv = iv_json(Utc::now(), None);
        assert!(iv.get("from").and_then(Value::as_str).unwrap().ends_with('Z'));
        assert!(iv.get("to").unwrap().is_null());
        assert!(jsonl_bytes(&[]).is_empty());
    }

    #[test]
    fn fold_branch_history_snapshot_and_incremental_match_schema() {
        let b = Uuid::now_v7();
        let aid = Uuid::now_v7();
        let r1 = Uuid::now_v7();
        let r2 = Uuid::now_v7();
        let t0 = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap().with_timezone(&Utc);
        let evs = vec![
            BranchEventInput { branch_id: b, assertion_id: aid, event_seq: 2, revision_id: Some(r2), state: "active".into(), tx_from: t0 + chrono::Duration::seconds(10) },
            BranchEventInput { branch_id: b, assertion_id: aid, event_seq: 1, revision_id: Some(r1), state: "active".into(), tx_from: t0 },
        ];

        let (snap, needed) = fold_branch_history(&evs, b, 0, 10, "snapshot");
        assert_eq!(snap.len(), 2);
        assert_eq!(needed.len(), 2);
        assert_eq!(snap[0]["local_seq_from"], 1);
        assert_eq!(snap[0]["local_seq_to"], 2);
        assert_eq!(snap[1]["local_seq_to"], Value::Null);
        assert!(snap[1]["tx_to"].is_null());
        for r in &snap {
            assert!(memtrace_core::schemas::SchemaRegistry::global().validate_record_by_type(r).unwrap().is_empty());
        }

        let (inc, _) = fold_branch_history(&evs, b, 1, 2, "incremental");
        assert_eq!(inc.len(), 1);
        assert_eq!(inc[0]["local_seq_from"], 2);
        assert_eq!(inc[0]["local_seq_to"], 3, "capped at horizon to_ls+1");
        assert!(inc[0]["tx_to"].is_null());
        assert!(memtrace_core::schemas::SchemaRegistry::global().validate_record_by_type(&inc[0]).unwrap().is_empty());
    }
}
