use std::collections::BTreeMap;

use memtrace_bundle::bundle::{build_manifest_and_files, ExportRequest};
use memtrace_bundle::verify::{verify_package_files, verify_package_files_low_memory, TrustPolicy};
use memtrace_core::schemas::SchemaRegistry;
use serde_json::{json, Value};
use uuid::Uuid;

fn signing_key() -> String {
    let kp = memtrace_core::signing::generate_ed25519_keypair();
    kp.private_key_pkcs8_pem
}

fn sample_records() -> BTreeMap<String, Vec<Value>> {
    let space = Uuid::from_u128(11);
    let branch = Uuid::from_u128(12);
    let commit = Uuid::from_u128(13);
    let entity = Uuid::from_u128(14);
    let ep = Uuid::from_u128(15);
    let aid = Uuid::from_u128(16);
    let rid = Uuid::from_u128(17);

    let mut m: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    m.insert("mt:space".into(), vec![json!({
        "record_type": "space", "record_version": 1, "space_id": space, "space_kind": "agent_experience",
        "ontology_version": "1", "policy_template": {}, "created_at": "2026-01-01T00:00:00Z",
    })]);
    m.insert("mt:branch".into(), vec![json!({
        "record_type": "branch", "record_version": 1, "branch_id": branch, "space_id": space, "name": "main",
        "parent_branch_id": null, "fork_parent_local_seq": null, "head_local_seq": 1, "head_commit_id": commit, "status": "active",
    })]);
    m.insert("mt:commit".into(), vec![json!({
        "record_type": "commit", "record_version": 1, "commit_id": commit, "branch_id": branch, "local_seq": 1,
        "parent_commit_id": null, "committed_at": "2026-01-01T00:00:00Z", "author_principal_id": "local:owner",
        "reason": "init", "policy_version": "1", "batch_hash": "sha256:".to_string() + &"0".repeat(64), "prev_hash": null,
    })]);
    m.insert("mt:entity".into(), vec![json!({
        "record_type": "entity", "record_version": 1, "entity_id": entity, "entity_type": "Person",
        "canonical_name": "林星桥", "aliases": [], "entity_keys": [], "merged_into_entity_id": null,
    })]);
    m.insert("mt:episode".into(), vec![json!({
        "record_type": "episode", "record_version": 1, "episode_id": ep, "actor_id": "local:owner", "experiencer_id": "local:owner",
        "subject_ids": [], "source_kind": "user_direct", "trust_tier": "owner_verified", "modality": "actual", "polarity": "positive",
        "reference_time": "2026-01-01T00:00:00Z", "occurred_during": {"from": "2026-01-01T00:00:00Z", "to": null},
        "time_precision": "instant", "sensitivity": "internal", "legal_hold": false, "erased_at": null,
        "created_at": "2026-01-01T00:00:00Z", "content": {"inline_text": "星桥网关熔断阈值设为42ms"}, "content_sha256": memtrace_core::hash::sha_tag("星桥网关熔断阈值设为42ms".as_bytes()),
    })]);
    m.insert("mt:assertion_revision".into(), vec![json!({
        "record_type": "assertion_revision", "record_version": 1, "revision_id": rid, "assertion_id": aid, "slot_id": null,
        "subject_entity_id": entity, "predicate_id": "likes", "object": {"kind": "value", "value": "手冲咖啡"},
        "scope": {}, "scope_hash": memtrace_core::hash::scope_hash(&json!({})).unwrap(), "valid_during": {"from": "2026-01-01T00:00:00Z", "to": null},
        "time_precision": "instant", "modality": "actual", "polarity": "positive", "confidence": 0.9, "status": "active",
        "epistemic_origin": "stated", "created_at": "2026-01-01T00:00:00Z",
    })]);
    m.insert("mt:branch_history_entry".into(), vec![json!({
        "record_type": "branch_history_entry", "record_version": 1, "branch_id": branch, "assertion_id": aid, "revision_id": rid,
        "state": "active", "local_seq_from": 1, "local_seq_to": null, "tx_from": "2026-01-01T00:00:00Z",
    })]);
    for (_, rt) in memtrace_bundle::bundle::RECORD_FILES {
        m.entry(format!("mt:{rt}")).or_default();
    }
    m
}

fn build_pkg(rows: BTreeMap<String, Vec<Value>>, pem: &str) -> BTreeMap<String, Vec<u8>> {
    let req = ExportRequest {
        origin_namespace: "test-lowmem".into(), package_kind: "snapshot".into(), identity_policy: "provenance_preserve".into(),
        redaction_profile: "none".into(), include_vectors: false, pinned_model_profiles: vec![],
    };
    build_manifest_and_files(rows, BTreeMap::new(), &req, Uuid::from_u128(11), Uuid::from_u128(12), None, Uuid::from_u128(13), "test-lowmem", Some(pem), None).unwrap().files
}

fn compare_both(label: &str, files: BTreeMap<String, Vec<u8>>, trust: &TrustPolicy) {
    let r1 = verify_package_files(files.clone(), trust);
    let r2 = verify_package_files_low_memory(&files, trust);
    match (r1, r2) {
        (Ok(_), Ok(_)) => {}
        (Err(e1), Err(e2)) => {
            assert_eq!(e1.code, e2.code, "[{label}] error code must match: full={} lowmem={} (msg: {})", e1.code, e2.code, e2.message);
        }
        (Ok(_), Err(e2)) => panic!("[{label}] full verify passed but low-memory rejected: {e2}"),
        (Err(e1), Ok(_)) => panic!("[{label}] full verify rejected ({}) but low-memory passed", e1.code),
    }
}

#[test]
fn low_memory_verifier_matches_full_verifier_on_valid_and_corrupt_packages() {
    let pem = signing_key();
    let kp = memtrace_core::signing::keypair_from_private_pem(&pem).unwrap();
    let kid = memtrace_core::signing::key_id_from_public_pem(&kp.public_key_pem).unwrap();
    let trust = TrustPolicy { pinned_keys: vec![kid], allow_unsigned: false };

    let base = sample_records();
    let pkg = build_pkg(base.clone(), &pem);
    compare_both("valid baseline", pkg.clone(), &trust);

    // Tampered record bytes -> hash mismatch.
    let mut tampered = pkg.clone();
    tampered.get_mut("records/episodes.jsonl").unwrap().push(b' ');
    compare_both("byte tamper", tampered, &trust);

    // Untrusted signer.
    let other_pem = signing_key();
    compare_both("untrusted signer", build_pkg(base.clone(), &other_pem), &trust);

    // Valid signature with dangling revision_link -> MT-LINK-REF-001 domain check.
    let mut rows = base.clone();
    rows.get_mut("mt:revision_link").unwrap().push(json!({
        "record_type": "revision_link", "record_version": 1, "from_revision_id": Uuid::now_v7().to_string(),
        "to_revision_id": Uuid::from_u128(17).to_string(), "link_type": "SUPERSEDES", "created_by": "local:owner", "created_at": "2026-01-01T00:00:00Z",
    }));
    assert!(SchemaRegistry::global().validate_record_by_type(&rows["mt:revision_link"][0]).unwrap().is_empty());
    compare_both("dangling revision link", build_pkg(rows, &pem), &trust);

    // Valid signature with dangling evidence episode -> MT-EVID-001.
    let mut rows2 = base.clone();
    rows2.get_mut("mt:evidence_link").unwrap().push(json!({
        "record_type": "evidence_link", "record_version": 1, "evidence_id": Uuid::now_v7().to_string(),
        "revision_id": Uuid::from_u128(17).to_string(), "episode_id": Uuid::now_v7().to_string(), "role": "supports",
        "span_start": 0, "span_end": 4, "quote_sha256": memtrace_core::hash::sha_tag("星桥".as_bytes()),
    }));
    compare_both("dangling evidence link", build_pkg(rows2, &pem), &trust);

    // Untrusted package path checks full policy gate too.
    compare_both("untrusted against default trust", pkg.clone(), &TrustPolicy { pinned_keys: vec![], allow_unsigned: false });
}
