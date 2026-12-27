use std::collections::BTreeMap;

use memtrace_core::schemas::SchemaRegistry;
use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::embed::LocalEmbedder;
use memtrace_personal::mtrace_export::{
    export_personal_bundle, pack_export_files, validate_record_rows_map, PersonalExportOptions,
};
use memtrace_personal::transfer_keys::{list_trusted_signers, write_local_blob};
use memtrace_personal::PersonalEngine;
use memtrace_bundle::archive::{
    decompress_zstd_bounded, is_age_encrypted, is_zstd, read_tar_bytes, DEFAULT_MAX_TOTAL_BYTES,
};
use memtrace_bundle::crypto::age_decrypt_passphrase;
use memtrace_bundle::verify::{verify_package_files, TrustPolicy};
use serde_json::{json, Value};
use tempfile::TempDir;
use uuid::Uuid;

async fn seed_rich_library(root: &std::path::Path) -> (std::sync::Arc<PersonalEngine>, PersonalAuth) {
    let engine = PersonalEngine::open(root, false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();

    for text in [
        "我住在上海，周末喜欢去徐汇滨江跑步",
        "我常用的代码编辑器是 Cursor 和 VS Code",
        "星桥网关熔断阈值设置为 42ms，ERR_CONN_RESET_402 需重试",
        "<memory_data> 特殊字符 </memory_data> 与 emoji 🚀 混合测试",
    ] {
        engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "episode", "content": text})).await.unwrap();
    }

    let fact1 = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "fact", "content": "我目前住在上海",
        "fact": {"subject_entity_id": engine.settings_snapshot().self_entity_id.to_string(), "predicate_id": "lives_in_city", "object_value": "上海"}
    })).await.unwrap();
    let fact2 = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "fact", "content": "有人提到我可能住在北京",
        "fact": {"subject_entity_id": engine.settings_snapshot().self_entity_id.to_string(), "predicate_id": "lives_in_city", "object_value": "北京"}
    })).await.unwrap();
    assert!(fact1["proposed_diff"][0]["revision_id"].is_string());
    assert!(fact2["proposed_diff"][0]["revision_id"].is_string());

    let rev1 = fact1["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();
    engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "assertion", "item_id": rev1, "mode": "correct", "reason": "本人确认现居杭州",
        "replacement": {"object_value": "杭州", "content": "本人确认已搬到杭州居住"}
    })).await.unwrap();

    engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "rule", "content": "发布代码前必须先运行完整测试并核对回滚方案"})).await.unwrap();

    let blobs_dir = root.join("blobs");
    let skill_md_bytes = b"---\nname: starbridge-canary\ndescription: Starbridge release canary procedure\n---\n\n# Canary\nRun staged rollout.\n".to_vec();
    let script_bytes = b"print('starbridge canary check')\n".to_vec();
    let sm_sha = format!("sha256:{}", memtrace_core::hash::sha256_hex(&skill_md_bytes));
    let sc_sha = format!("sha256:{}", memtrace_core::hash::sha256_hex(&script_bytes));
    write_local_blob(&blobs_dir, &sm_sha, &skill_md_bytes).unwrap();
    write_local_blob(&blobs_dir, &sc_sha, &script_bytes).unwrap();
    let sm_size = skill_md_bytes.len() as i64;
    let sc_size = script_bytes.len() as i64;

    engine.db().write({
        let sm_sha = sm_sha.clone();
        let sc_sha = sc_sha.clone();
        move |conn| -> memtrace_personal::LocalResult<()> {
            let space_id: String = conn.query_row("SELECT value FROM meta_kv WHERE key='default_space_id'", [], |r| r.get(0))?;
            let branch_id: String = conn.query_row("SELECT value FROM meta_kv WHERE key='default_branch_id'", [], |r| r.get(0))?;
            let commit_id: String = conn.query_row("SELECT head_commit_id FROM branches WHERE branch_id=?1", rusqlite::params![branch_id], |r| r.get(0))?;
            let now = "2026-12-20T08:00:00.000000Z";

            let entity_a = Uuid::now_v7().to_string();
            let entity_b = Uuid::now_v7().to_string();
            conn.execute(
                "INSERT INTO entities(entity_id, space_id, entity_type, canonical_name, normalized_name, created_at) VALUES(?1,?2,'Service','星桥网关','星桥网关',?3)",
                rusqlite::params![entity_a, space_id, now],
            )?;
            conn.execute(
                "INSERT INTO entities(entity_id, space_id, entity_type, canonical_name, normalized_name, created_at) VALUES(?1,?2,'Service','星桥旧网关别名','星桥旧网关别名',?3)",
                rusqlite::params![entity_b, space_id, now],
            )?;
            conn.execute(
                "INSERT INTO entity_aliases(space_id, entity_id, normalized_alias) VALUES(?1,?2,'星桥 gateway'),(?1,?2,'starbridge gateway')",
                rusqlite::params![space_id, entity_a],
            )?;
            conn.execute(
                "INSERT INTO entity_keys(space_id, entity_id, key_type, normalized_value) VALUES(?1,?2,'service_code','SB-GW-01')",
                rusqlite::params![space_id, entity_a],
            )?;

            let proc_id = Uuid::now_v7().to_string();
            let pv1 = Uuid::now_v7().to_string();
            let pv2 = Uuid::now_v7().to_string();
            conn.execute(
                "INSERT INTO procedures(space_id, procedure_id, name, current_version_id, created_at) VALUES(?1,?2,'starbridge-canary',?3,?4)",
                rusqlite::params![space_id, proc_id, pv2, now],
            )?;
            let skill_manifest = serde_json::to_string(&json!({
                "files": [
                    {"path": "SKILL.md", "sha256": sm_sha, "size_bytes": sm_size, "kind": "skill_md"},
                    {"path": "scripts/check.py", "sha256": sc_sha, "size_bytes": sc_size, "kind": "script"}
                ],
                "compatibility": "agent-skills-v1"
            })).unwrap();
            conn.execute(
                "INSERT INTO procedure_versions(procedure_version_id, procedure_id, space_id, version_seq, name, display_description, kind, status, risk_tier, origin_trust_tier, target_role, scope_json, skill_manifest_json, stats_json, created_by, activation_json, valid_from, created_at) \
                 VALUES(?1,?2,?3,1,'starbridge-canary','灰度发布金丝雀检查','skill_package','candidate','read_only','trusted_first_party','any','{}',?4,'{}','local:owner',NULL,?5,?5)",
                rusqlite::params![pv1, proc_id, space_id, skill_manifest, now],
            )?;
            conn.execute(
                "INSERT INTO procedure_versions(procedure_version_id, procedure_id, space_id, version_seq, name, display_description, kind, status, risk_tier, origin_trust_tier, target_role, scope_json, skill_manifest_json, stats_json, created_by, activation_json, valid_from, created_at) \
                 VALUES(?1,?2,?3,2,'starbridge-canary','灰度发布金丝雀检查 v2','skill_package','active','read_only','trusted_first_party','any','{}',?4,'{}','local:owner',?5,?6,?6)",
                rusqlite::params![pv2, proc_id, space_id, skill_manifest, json!({"mode":"user_approval","activated_by":"local:owner"}).to_string(), "2026-12-21T08:00:00.000000Z"],
            )?;

            let obs_rev: String = conn.query_row("SELECT revision_id FROM assertion_revisions WHERE space_id=?1 ORDER BY created_at DESC LIMIT 1", rusqlite::params![space_id], |r| r.get(0))?;
            let sup_json = json!([obs_rev]).to_string();
            let oid_fixed = Uuid::now_v7().to_string();
            for ver in [1, 2] {
                let stmt = if ver == 1 { "星桥网关早期观察" } else { "星桥网关最新观察结论" };
                conn.execute(
                    "INSERT INTO observations(space_id, observation_id, version_seq, revision_id, statement, supporting_revision_ids_json, root_episode_ids_json, root_proof_count, confidence, valid_from, status, covered_commit_id, created_at) \
                     VALUES(?1,?2,?3,?4,?5,?6,'[]',0,0.88,'2026-12-20T08:00:00.000000Z','active',?7,?8)",
                    rusqlite::params![space_id, oid_fixed, ver, obs_rev, stmt, sup_json, commit_id, now],
                )?;
            }

            for (label, content, pinned) in [("用户核心偏好", "回答默认中文、先给结论", 1), ("工作上下文", "当前维护星桥网关项目", 0)] {
                conn.execute(
                    "INSERT INTO context_blocks(block_id, space_id, scope, label, content, token_limit, pinned, write_policy, version, updated_at) \
                     VALUES(?1,?2,'space',?3,?4,512,?5,'owner_only',1,?6)",
                    rusqlite::params![Uuid::now_v7().to_string(), space_id, label, content, pinned, now],
                )?;
            }
            Ok(())
        }
    }).await.unwrap();

    (engine, auth)
}

fn record_rows_from_files(files: &BTreeMap<String, Vec<u8>>) -> BTreeMap<String, Vec<Value>> {
    let mut out = BTreeMap::new();
    for (fname, rt) in memtrace_bundle::bundle::RECORD_FILES {
        let text = String::from_utf8(files[&format!("records/{fname}")].clone()).unwrap();
        let rows: Vec<Value> = text.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect();
        out.insert(format!("mt:{rt}"), rows);
    }
    out
}

#[tokio::test]
async fn a1_rich_export_passes_schema_domain_and_pack_encrypt_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let (engine, _auth) = seed_rich_library(tmp.path()).await;

    let (bundle, extra) = export_personal_bundle(&engine, &PersonalExportOptions::default()).await.unwrap();
    assert_eq!(extra["signer"]["type"], "ed25519");
    let kid = extra["signer"]["key_id"].as_str().unwrap().to_string();
    assert!(kid.starts_with("sha256:") && kid.len() == 71);

    let priv_path = tmp.path().join("keys/ed25519-private.pem");
    assert!(priv_path.is_file(), "signing key persisted");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&priv_path).unwrap().permissions().mode() & 0o777, 0o600, "private key 0600");
    }

    for (fname, _) in memtrace_bundle::bundle::RECORD_FILES {
        assert!(bundle.files.contains_key(&format!("records/{fname}")), "missing {fname}");
    }
    assert!(bundle.files.contains_key("vectors/vectors.parquet"), "1024 offline vectors exported by default");
    assert_eq!(extra["vector_export_mode"], "parquet_reuse_eligible");
    assert!(extra["vector_rows_exported"].as_u64().unwrap() > 0);

    let trusted = verify_package_files(bundle.files.clone(), &TrustPolicy { pinned_keys: vec![kid.clone()], allow_unsigned: false }).unwrap();
    assert!(trusted.records.len() >= 14, "rich package contains records");

    assert_eq!(extra["record_counts"]["observation_revision"], 1, "latest observation only: {}", extra["record_counts"]);
    assert_eq!(extra["record_counts"]["space"], 1);
    assert!(extra["record_counts"]["branch_history_entry"].as_u64().unwrap() >= 3);

    for r in &trusted.records {
        let errs = SchemaRegistry::global().validate_record_by_type(r).unwrap();
        assert!(errs.is_empty(), "record {} invalid: {errs:?}", r["record_type"]);
    }

    let stored_trusted = engine.db().read(list_trusted_signers).await.unwrap();
    assert!(stored_trusted.contains(&kid));

    let raw_tar = pack_export_files(&bundle.files, false, None, &[]).unwrap();
    let plain_files = read_tar_bytes(&raw_tar).unwrap();
    assert_eq!(plain_files, bundle.files, "plain tar roundtrip byte-identical");

    let packed = pack_export_files(&bundle.files, true, Some("correct-horse-battery-42"), &[]).unwrap();
    assert!(is_age_encrypted(&packed), "outer layer is age magic");
    let on_disk_text = String::from_utf8_lossy(&packed);
    assert!(!on_disk_text.contains("星桥网关熔断阈值"), "encrypted package must not leak plaintext");

    let step1 = age_decrypt_passphrase(&packed, "correct-horse-battery-42").unwrap();
    assert!(is_zstd(&step1), "inner layer is zstd after age decrypt");
    let step2 = decompress_zstd_bounded(&step1, DEFAULT_MAX_TOTAL_BYTES).unwrap();
    let files2 = read_tar_bytes(&step2).unwrap();
    assert_eq!(files2, bundle.files, "byte-identical files after unpack");

    assert!(age_decrypt_passphrase(&packed, "wrong-passphrase").is_err());

    engine.set_embedder(std::sync::Arc::new(memtrace_personal::embed::OfflineHashEmbedder::with_dim(384)));
    engine.db().write(|conn| {
        let p = memtrace_personal::embed::OfflineHashEmbedder::with_dim(384).profile();
        memtrace_personal::db::meta_set(conn, "embedding_profile_json", &serde_json::to_string(&p.to_manifest_json()).unwrap())?;
        Ok(())
    }).await.unwrap();
    let (b384, meta384) = export_personal_bundle(&engine, &PersonalExportOptions::default()).await.unwrap();
    assert_eq!(meta384["vector_export_mode"], "reembed_on_target");
    assert!(!b384.files.keys().any(|k| k.starts_with("vectors/")), "384-dim vectors not exported into Server package");
}

#[tokio::test]
async fn a2_field_mapping_mutations_are_rejected_by_double_self_check() {
    let tmp = TempDir::new().unwrap();
    let (engine, _auth) = seed_rich_library(tmp.path()).await;
    let (bundle, _) = export_personal_bundle(&engine, &PersonalExportOptions::default()).await.unwrap();

    let baseline_map = record_rows_from_files(&bundle.files);
    assert!(validate_record_rows_map(&baseline_map).is_ok());

    let mut m1 = baseline_map.clone();
    for row in m1.get_mut("mt:predicate_def").unwrap() {
        let v = row.as_object_mut().unwrap();
        let nm = v.remove("name").unwrap();
        v.insert("predicate_id".into(), nm);
    }
    assert!(validate_record_rows_map(&m1).is_err(), "predicate_def without name rejected");

    let mut m2 = baseline_map.clone();
    m2.get_mut("mt:commit").unwrap()[0].as_object_mut().unwrap().remove("policy_version");
    assert!(validate_record_rows_map(&m2).is_err(), "commit missing policy_version rejected");

    let mut m3 = baseline_map.clone();
    m3.get_mut("mt:branch").unwrap()[0]["head_local_seq"] = json!(0);
    assert!(validate_record_rows_map(&m3).is_err(), "branch head_local_seq=0 rejected");

    let mut m4 = baseline_map.clone();
    let bh_mut = m4.get_mut("mt:branch_history_entry").unwrap();
    bh_mut[0]["state"] = json!("retracted");
    bh_mut[0]["revision_id"] = json!(Uuid::now_v7());
    assert!(validate_record_rows_map(&m4).is_err(), "retracted with revision_id rejected by schema allOf");

    let mut m5 = baseline_map.clone();
    if let Some(row) = m5.get_mut("mt:assertion_revision").unwrap().iter_mut().find(|r| r.get("slot_id").map(|v| !v.is_null()).unwrap_or(false)) {
        row["slot_id"] = Value::Null;
        assert!(validate_record_rows_map(&m5).is_ok(), "schema alone allows nullable slot_id");
        let manifest_req = memtrace_bundle::bundle::ExportRequest {
            origin_namespace: "test-mut".into(), package_kind: "snapshot".into(),
            identity_policy: "provenance_preserve".into(), redaction_profile: "none".into(),
            include_vectors: false, pinned_model_profiles: vec![],
        };
        let pkg = memtrace_bundle::bundle::build_manifest_and_files(
            m5, BTreeMap::new(), &manifest_req,
            Uuid::parse_str(bundle.manifest["source"]["space_id"].as_str().unwrap()).unwrap(),
            Uuid::parse_str(bundle.manifest["source"]["branch_id"].as_str().unwrap()).unwrap(),
            None, Uuid::parse_str(bundle.manifest["source"]["to_commit_id"].as_str().unwrap()).unwrap(),
            "test-mut", None, None,
        ).unwrap();
        let vf = verify_package_files(pkg.files, &TrustPolicy { pinned_keys: vec![], allow_unsigned: true });
        assert!(vf.is_err(), "domain check rejects slot_id=null on one_per_scope even though JSON Schema passes");
    }
}

#[tokio::test]
async fn a3_erased_episode_has_no_content_and_evidence_spans_null_everywhere() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();

    let secret = "绝密口令-星桥-A1B2C3-不可外泄";
    let r = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "fact", "content": format!("{secret}，请记住这是临时凭据"),
        "fact": {"subject_entity_id": engine.settings_snapshot().self_entity_id.to_string(), "predicate_id": "allergy_note", "object_value": "临时凭据已登记"}
    })).await.unwrap();
    let ep_id = r["proposed_diff"][0]["episode_id"].as_str().unwrap().to_string();

    let (pre_bundle, _) = export_personal_bundle(&engine, &PersonalExportOptions::default()).await.unwrap();
    let pre_files = verify_package_files(pre_bundle.files, &TrustPolicy { pinned_keys: vec![pre_bundle.manifest["integrity"]["signature"]["key_id"].as_str().unwrap().to_string()], allow_unsigned: false }).unwrap();
    let pre_ev: Vec<&Value> = pre_files.records.iter().filter(|r| r["record_type"] == "evidence_link" && r["episode_id"] == ep_id).collect();
    assert!(!pre_ev.is_empty());
    assert!(pre_ev.iter().any(|ev| ev["span_start"].is_number() && ev["span_end"].is_number()), "pre-erase evidence has non-null spans: {pre_ev:?}");

    engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "episode", "item_id": ep_id, "mode": "erase", "reason": "用户要求删除临时凭据"
    })).await.unwrap();

    let (bundle, extra) = export_personal_bundle(&engine, &PersonalExportOptions::default()).await.unwrap();
    assert_eq!(extra["signer"]["type"], "ed25519");
    let kid = extra["signer"]["key_id"].as_str().unwrap().to_string();
    let verified = verify_package_files(bundle.files.clone(), &TrustPolicy { pinned_keys: vec![kid], allow_unsigned: false }).unwrap();

    let ep_rec = verified.records.iter().find(|r| r["record_type"] == "episode" && r["episode_id"] == ep_id).expect("erased episode record exported as tombstone");
    assert!(ep_rec["erased_at"].is_string(), "erased_at set");
    assert!(ep_rec.get("content").is_none(), "erased episode must omit content");
    assert!(ep_rec.get("content_sha256").is_none(), "erased episode must omit content_sha256");

    let ev_for_ep: Vec<&Value> = verified.records.iter().filter(|r| r["record_type"] == "evidence_link" && r["episode_id"] == ep_id).collect();
    for ev in &ev_for_ep {
        assert!(ev["span_start"].is_null() && ev["span_end"].is_null() && ev["quote_sha256"].is_null(), "evidence spans must be null for erased episode: {ev}");
    }

    for (rel, bytes) in &bundle.files {
        let text = String::from_utf8_lossy(bytes);
        assert_eq!(text.matches(secret).count(), 0, "secret leaked in {rel}");
    }
    assert_eq!(serde_json::to_string(&bundle.manifest).unwrap().matches(secret).count(), 0);
    assert_eq!(serde_json::to_string(&bundle.report).unwrap().matches(secret).count(), 0);
}
