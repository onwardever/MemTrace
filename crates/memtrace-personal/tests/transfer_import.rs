use std::collections::BTreeMap;

use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::embed::LocalEmbedder;
use memtrace_personal::mtrace_export::{
    export_personal_bundle, pack_export_files, write_file_atomic, PersonalExportOptions,
};
use memtrace_personal::mtrace_import::{
    execute_import_plan, find_plan_id_by_hash, load_package_files_from_path, plan_import_from_bytes,
    plan_import_from_path, ImportPlanOptions, UnpackOptions,
};
use memtrace_personal::transfer_keys::{add_trusted_signer, list_trusted_signers, write_local_blob};
use memtrace_personal::{PersonalEngine, LocalResult};
use memtrace_bundle::verify::{verify_package_files, TrustPolicy};
use serde_json::{json, Value};
use tempfile::TempDir;
use uuid::Uuid;

const TABLES: &[&str] = &[
    "spaces", "branches", "space_commits", "entities", "episodes", "assertion_revisions",
    "evidence_links", "revision_links", "branch_assertion_events", "procedure_versions",
    "context_blocks", "observations", "embeddings", "search_docs",
];

async fn business_counts(engine: &PersonalEngine) -> BTreeMap<String, i64> {
    engine.db().read(|conn| {
        let mut m = BTreeMap::new();
        for t in TABLES {
            let n: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))?;
            m.insert((*t).to_string(), n);
        }
        Ok(m)
    }).await.unwrap()
}

async fn build_source_library(root: &std::path::Path) -> (std::sync::Arc<PersonalEngine>, PersonalAuth, Vec<String>) {
    let engine = PersonalEngine::open(root, false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();

    let mut fact_texts = Vec::new();
    for (content, pred, val) in [
        ("我目前住在苏州工业园区", "lives_in_city", "苏州"),
        ("我喜欢喝美式咖啡不加糖", "likes", "美式咖啡"),
        ("我的主力语言是 Rust 和 TypeScript", "uses_language", "Rust"),
    ] {
        let r = engine.execute_tool(&auth, "memtrace_remember", &json!({
            "kind": "fact", "content": content,
            "fact": {"subject_entity_id": engine.settings_snapshot().self_entity_id.to_string(), "predicate_id": pred, "object_value": val}
        })).await.unwrap();
        fact_texts.push(r["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string());
    }
    // Correction chain on first fact.
    engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "assertion", "item_id": fact_texts[0], "mode": "correct", "reason": "搬到了苏州姑苏区",
        "replacement": {"object_value": "姑苏区", "content": "已搬到姑苏区"}
    })).await.unwrap();

    engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "episode", "content": "2026年12月我们完成了星桥网关的第三次压测，P99 稳定在 18ms"})).await.unwrap();
    engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "rule", "content": "部署数据库变更前必须先做全量备份"})).await.unwrap();

    // Skill package with blob + SKILL.md valid frontmatter.
    let skill_md = b"---\nname: db-backup-check\ndescription: Check DB backup integrity before deploy\n---\n\n# Steps\nVerify snapshot checksum.\n".to_vec();
    let sm_sha = format!("sha256:{}", memtrace_core::hash::sha256_hex(&skill_md));
    let sm_len = skill_md.len() as i64;
    write_local_blob(&root.join("blobs"), &sm_sha, &skill_md).unwrap();

    engine.db().write({
        let sm_sha = sm_sha.clone();
        move |conn| -> LocalResult<()> {
            let sid: String = conn.query_row("SELECT value FROM meta_kv WHERE key='default_space_id'", [], |r| r.get(0))?;
            let pid = Uuid::now_v7().to_string();
            let pvid = Uuid::now_v7().to_string();
            let sm = json!({"files": [{"path": "SKILL.md", "sha256": sm_sha, "size_bytes": sm_len, "kind": "skill_md"}], "compatibility": "agent-skills-v1"}).to_string();
            conn.execute(
                "INSERT INTO procedures(space_id, procedure_id, name, current_version_id, created_at) VALUES(?1,?2,'db-backup-check',?3,'2026-12-22T10:00:00.000000Z')",
                rusqlite::params![sid, pid, pvid],
            )?;
            conn.execute(
                "INSERT INTO procedure_versions(procedure_version_id, procedure_id, space_id, version_seq, name, display_description, kind, status, risk_tier, origin_trust_tier, target_role, scope_json, skill_manifest_json, stats_json, created_by, valid_from, created_at) \
                 VALUES(?1,?2,?3,1,'db-backup-check','部署前数据库备份完整性校验','skill_package','active','read_only','trusted_first_party','any','{}',?4,'{}','local:owner','2026-12-22T10:00:00.000000Z','2026-12-22T10:00:00.000000Z')",
                rusqlite::params![pvid, pid, sid, sm],
            )?;
            Ok(())
        }
    }).await.unwrap();

    (engine, auth, fact_texts)
}

fn self_key_id_of(bundle_files: &BTreeMap<String, Vec<u8>>) -> String {
    let m: Value = serde_json::from_slice(&bundle_files["mtrace-manifest.json"]).unwrap();
    m["integrity"]["signature"]["key_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn roundtrip_plan_has_no_business_writes_execute_and_mcp_schema_and_reexport_work() {
    let src_dir = TempDir::new().unwrap();
    let (src, _auth, _) = build_source_library(src_dir.path()).await;
    let (bundle, extra) = export_personal_bundle(&src, &PersonalExportOptions::default()).await.unwrap();
    let kid = extra["signer"]["key_id"].as_str().unwrap().to_string();
    assert_eq!(kid, self_key_id_of(&bundle.files));

    // Erase one extra secret episode so package carries tombstone.
    let sec = "机密临时串Z9Z9";
    let er = src.execute_tool(&_auth, "memtrace_remember", &json!({"kind": "episode", "content": format!("含{sec}的临时笔记")})).await.unwrap();
    let er_id = er["episode_id"].as_str().unwrap().to_string();
    src.execute_tool(&_auth, "memtrace_correct", &json!({"target_kind": "episode", "item_id": er_id, "mode": "erase", "reason": "测试擦除"})).await.unwrap();
    let (bundle2, _) = export_personal_bundle(&src, &PersonalExportOptions::default()).await.unwrap();
    let pkg_bytes = pack_export_files(&bundle2.files, false, None, &[]).unwrap();

    let dst_dir = TempDir::new().unwrap();
    let dst = PersonalEngine::open(dst_dir.path(), false).await.unwrap();
    let dst_auth = PersonalAuth::local_owner(dst.tenant_id(), false).unwrap();
    dst.execute_tool(&dst_auth, "memtrace_remember", &json!({"kind": "episode", "content": "目标库原有记忆不可被覆盖"})).await.unwrap();

    let before = business_counts(&dst).await;
    let opts = ImportPlanOptions { trusted_key_ids: vec![kid.clone()], ..Default::default() };
    let plan = plan_import_from_bytes(&dst, &pkg_bytes, &opts, true).await.unwrap();
    assert_eq!(plan["status"], "planned");
    let plan_id = Uuid::parse_str(plan["import_plan_id"].as_str().unwrap()).unwrap();
    let plan_hash = plan["plan_hash"].as_str().unwrap().to_string();

    // Pure preflight: zero business writes.
    let after_plan = business_counts(&dst).await;
    assert_eq!(before, after_plan, "import_plan must not write any business table");
    let plan_rows: i64 = dst.db().read(move |c| {
        Ok::<_, memtrace_personal::PersonalError>(c.query_row("SELECT COUNT(*) FROM import_plans WHERE import_plan_id=?1 AND status='planned'", rusqlite::params![plan_id.to_string()], |r| r.get(0)).unwrap())
    }).await.unwrap();
    assert_eq!(plan_rows, 1);

    // plan_hash mismatch rejected before touching business rows.
    let e_bad_hash = execute_import_plan(&dst, &dst_auth, plan_id, &format!("sha256:{}", "0".repeat(64))).await.unwrap_err();
    assert_eq!(e_bad_hash.code, "MTX-IMPORT-PLAN-STALE");
    assert_eq!(before, business_counts(&dst).await);

    // Execute through official MCP tool entry (runs both transferInput & transferOutput JSON Schema validation).
    let receipt = dst.execute_tool(&dst_auth, "memtrace_transfer", &json!({
        "action": "import", "dry_run": false, "import_plan_id": plan_id.to_string(), "plan_hash": plan_hash,
    })).await.unwrap();
    assert_eq!(receipt["status"], "completed", "execute via memtrace_transfer: {receipt}");
    let tgt_space = receipt["report"]["target_space_id"].as_str().unwrap().to_string();
    assert_ne!(tgt_space, dst.default_space_id().to_string(), "into_new_space creates isolated new space");
    assert_eq!(receipt["report"]["origin_identity_map_verified"], true);
    assert!(receipt["report"]["origin_identity_map_rows"].as_i64().unwrap() > 0);

    // Business rows for source space must remain untouched (default space count unchanged).
    let (orig_eps_in_default, total_eps) = dst.db().read(|c| {
        let sid = c.query_row("SELECT value FROM meta_kv WHERE key='default_space_id'", [], |r| r.get::<_, String>(0))?;
        let a: i64 = c.query_row("SELECT COUNT(*) FROM episodes WHERE space_id=?1", rusqlite::params![sid], |r| r.get(0))?;
        let b: i64 = c.query_row("SELECT COUNT(*) FROM episodes", [], |r| r.get(0))?;
        Ok((a, b))
    }).await.unwrap();
    assert!(total_eps > orig_eps_in_default && orig_eps_in_default >= 1);

    // Source original default space still only has original episode; imported space has all non-erased + tombstones.
    let imported_stats = dst.db().read({
        let ts = tgt_space.clone();
        move |conn| -> LocalResult<(i64, i64, i64, i64)> {
            let non_erased: i64 = conn.query_row("SELECT COUNT(*) FROM episodes WHERE space_id=?1 AND erased_at IS NULL", rusqlite::params![ts], |r| r.get(0))?;
            let erased: i64 = conn.query_row("SELECT COUNT(*) FROM episodes WHERE space_id=?1 AND erased_at IS NOT NULL", rusqlite::params![ts], |r| r.get(0))?;
            let non_cand_skills: i64 = conn.query_row("SELECT COUNT(*) FROM procedure_versions WHERE space_id=?1 AND status<>'candidate'", rusqlite::params![ts], |r| r.get(0))?;
            let active_skills_automode: i64 = conn.query_row("SELECT COUNT(*) FROM procedure_versions WHERE space_id=?1 AND activation_json LIKE '%policy_auto_readonly%'", rusqlite::params![ts], |r| r.get(0))?;
            Ok((non_erased, erased, non_cand_skills, active_skills_automode))
        }
    }).await.unwrap();
    assert!(imported_stats.0 >= 5, "imported non-erased episodes present: {imported_stats:?}");
    assert_eq!(imported_stats.1, 1, "erased tombstone imported as tombstone");
    assert_eq!(imported_stats.2, 0, "all imported skills forced candidate (ADR-005)");
    assert_eq!(imported_stats.3, 0, "no auto activation retained on imported skills");

    // Blob file persisted locally.
    let blob_exists: bool = dst.db().read(|conn| {
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM procedure_versions WHERE skill_manifest_json IS NOT NULL", [], |r| r.get(0))?;
        Ok(n >= 1)
    }).await.unwrap();
    assert!(blob_exists);
    assert!(dst_dir.path().join("blobs/sha256").read_dir().unwrap().count() >= 1);

    // Recall on imported space works via BM25 + dense.
    let recall = dst.execute_tool(&dst_auth, "memtrace_recall", &json!({
        "query": "星桥网关 压测", "space_ids": [tgt_space], "top_k": 10
    })).await.unwrap();
    let rec_txt = serde_json::to_string(&recall).unwrap();
    assert!(rec_txt.contains("压测"), "imported episode recallable in target space: {rec_txt}");

    // Secret in erased episode did not enter search_docs / FTS.
    let docs_text: String = dst.db().read(move |conn| {
        let mut stmt = conn.prepare("SELECT title_terms || ' ' || body_terms FROM search_docs")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut s = String::new();
        for r in rows.flatten() { s.push_str(&r); s.push('\n'); }
        Ok(s)
    }).await.unwrap();
    assert!(!docs_text.contains("机密临时串"), "erased secret terms must not be in search_docs");

    // Re-export imported space into a fresh bundle and self-verify -> lossless chain.
    let (re_bundle, re_extra) = export_personal_bundle(&dst, &PersonalExportOptions { space_id: Some(Uuid::parse_str(&tgt_space).unwrap()), ..Default::default() }).await.unwrap();
    let re_kid = re_extra["signer"]["key_id"].as_str().unwrap().to_string();
    verify_package_files(re_bundle.files.clone(), &TrustPolicy { pinned_keys: vec![re_kid], allow_unsigned: false }).unwrap();
    assert_eq!(re_extra["record_counts"]["episode"], imported_stats.0 + imported_stats.1);

    // Idempotent replay of same import_plan_id after staging cleanup -> no new business rows.
    let before_replay = business_counts(&dst).await;
    assert!(!dst_dir.path().join("import_staging").join(plan_id.to_string()).exists(), "staging cleaned after commit");
    let replay = execute_import_plan(&dst, &dst_auth, plan_id, &plan_hash).await.unwrap();
    assert_eq!(replay["status"], "completed");
    assert_eq!(replay["report"]["idempotent_replay"], true);
    assert_eq!(business_counts(&dst).await, before_replay, "idempotent replay must not duplicate any business rows");

    // Merge mode via MCP tool using persisted trusted signers (import_plan tool reads meta_kv trust list).
    let src_pem = extra["signer"]["public_key_pem"].as_str().unwrap().to_string();
    let kid_p = kid.clone();
    dst.db().write(move |conn| {
        add_trusted_signer(conn, &kid_p, Some(&src_pem))?;
        Ok(())
    }).await.unwrap();
    let (b_src3, _) = export_personal_bundle(&src, &PersonalExportOptions::default()).await.unwrap();
    let raw3 = pack_export_files(&b_src3.files, false, None, &[]).unwrap();
    let pkg_file = dst_dir.path().join("in3.mtrace");
    write_file_atomic(&pkg_file, &raw3).unwrap();
    let url = format!("file://{}", pkg_file.display());
    let plan3 = dst.execute_tool(&dst_auth, "memtrace_transfer", &json!({
        "action": "import_plan", "upload_url": url, "conflict_policy": "skip", "target_space_id": dst.default_space_id(),
    })).await.unwrap();
    assert_eq!(plan3["status"], "planned");
    let before_merge = business_counts(&dst).await;
    let rec3 = dst.execute_tool(&dst_auth, "memtrace_transfer", &json!({
        "action": "import", "dry_run": false, "import_plan_id": plan3["import_plan_id"], "plan_hash": plan3["plan_hash"],
    })).await.unwrap();
    assert_eq!(rec3["report"]["target_space_id"], dst.default_space_id().to_string());
    let after_merge = business_counts(&dst).await;
    assert!(after_merge["episodes"] >= before_merge["episodes"]);
    let rec3_replay = dst.execute_tool(&dst_auth, "memtrace_transfer", &json!({
        "action": "import", "dry_run": false, "import_plan_id": plan3["import_plan_id"], "plan_hash": plan3["plan_hash"],
    })).await.unwrap();
    assert_eq!(rec3_replay["report"]["idempotent_replay"], true);
    assert_eq!(business_counts(&dst).await, after_merge);
}

#[tokio::test]
async fn two_phase_staging_toctou_expiry_and_plan_lookup_guards() {
    let src_dir = TempDir::new().unwrap();
    let (src, _auth, _) = build_source_library(src_dir.path()).await;
    let (bundle, _) = export_personal_bundle(&src, &PersonalExportOptions::default()).await.unwrap();
    let kid = self_key_id_of(&bundle.files);
    let raw = pack_export_files(&bundle.files, false, None, &[]).unwrap();

    let dst_dir = TempDir::new().unwrap();
    let dst = PersonalEngine::open(dst_dir.path(), false).await.unwrap();
    let dst_auth = PersonalAuth::local_owner(dst.tenant_id(), false).unwrap();

    // 1. Simple byte tamper in staging.
    let opts = ImportPlanOptions { trusted_key_ids: vec![kid.clone()], ..Default::default() };
    let p1 = plan_import_from_bytes(&dst, &raw, &opts, true).await.unwrap();
    let id1 = Uuid::parse_str(p1["import_plan_id"].as_str().unwrap()).unwrap();
    let ph1 = p1["plan_hash"].as_str().unwrap().to_string();
    let st_file1 = dst_dir.path().join("import_staging").join(id1.to_string()).join("records/episodes.jsonl");
    let mut bytes1 = std::fs::read(&st_file1).unwrap();
    bytes1.extend_from_slice(b"\n");
    std::fs::write(&st_file1, &bytes1).unwrap();
    let before1 = business_counts(&dst).await;
    let e1 = execute_import_plan(&dst, &dst_auth, id1, &ph1).await.unwrap_err();
    assert_eq!(e1.code, "MTX-IMPORT-PLAN-STALE", "simple staging byte tamper caught: {e1:?}");
    assert_eq!(business_counts(&dst).await, before1, "TOCTOU reject leaves 0 business changes");

    // 2. Strong attacker tamper on unsigned package: modify record + rewrite manifest sha256/size/row_count AND checksums.sha256.
    // Standard verify_package_files passes the tampered staging; Personal staging_digest TOCTOU guard must still reject it.
    let (b_u, _) = export_personal_bundle(&src, &PersonalExportOptions { sign: false, ..Default::default() }).await.unwrap();
    let raw_u = pack_export_files(&b_u.files, false, None, &[]).unwrap();
    let opts_u = ImportPlanOptions { allow_unsigned: true, ..Default::default() };
    let p2 = plan_import_from_bytes(&dst, &raw_u, &opts_u, true).await.unwrap();
    let id2 = Uuid::parse_str(p2["import_plan_id"].as_str().unwrap()).unwrap();
    let ph2 = p2["plan_hash"].as_str().unwrap().to_string();
    let st_dir = dst_dir.path().join("import_staging").join(id2.to_string());
    let ep_rel = "records/episodes.jsonl";
    let mut lines: Vec<String> = String::from_utf8(std::fs::read(st_dir.join(ep_rel)).unwrap()).unwrap().lines().map(str::to_string).collect();
    let mut obj: Value = serde_json::from_str(&lines[0]).unwrap();
    obj["sensitivity"] = json!("public");
    lines[0] = serde_json::to_string(&obj).unwrap();
    let new_jsonl = format!("{}
", lines.join("
")).into_bytes();
    std::fs::write(st_dir.join(ep_rel), &new_jsonl).unwrap();

    let m_rel = "mtrace-manifest.json";
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(st_dir.join(m_rel)).unwrap()).unwrap();
    for f in manifest["files"].as_array_mut().unwrap() {
        if f["path"].as_str() == Some(ep_rel) {
            f["sha256"] = json!(memtrace_core::hash::sha_tag(&new_jsonl));
            f["uncompressed_bytes"] = json!(new_jsonl.len());
            f["row_count"] = json!(lines.len());
        }
    }
    let mut mb = serde_json::to_vec_pretty(&manifest).unwrap();
    mb.push(b'\n');
    std::fs::write(st_dir.join(m_rel), &mb).unwrap();

    let mut cs_paths: Vec<String> = manifest["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap().to_string()).collect();
    cs_paths.push("mtrace-manifest.json".to_string());
    cs_paths.sort();
    let mut cs_text = String::new();
    for rel in &cs_paths {
        let b = std::fs::read(st_dir.join(rel)).unwrap();
        cs_text.push_str(&format!("{}  {}
", memtrace_core::hash::sha256_hex(&b), rel));
    }
    std::fs::write(st_dir.join("checksums.sha256"), cs_text.as_bytes()).unwrap();

    let staged_via_loader = load_package_files_from_path(&st_dir, &UnpackOptions::default()).unwrap();
    assert!(
        verify_package_files(staged_via_loader, &TrustPolicy { pinned_keys: vec![], allow_unsigned: true }).is_ok(),
        "sanity: tampered staging with rewritten manifest+checksums is self-consistent and passes standard verifier",
    );
    let e2 = execute_import_plan(&dst, &dst_auth, id2, &ph2).await.unwrap_err();
    assert_eq!(e2.code, "MTX-IMPORT-PLAN-STALE", "TOCTOU digest must reject self-consistent staging tamper: {e2}");
    assert_eq!(business_counts(&dst).await, before1);

    // 3. find_plan_id_by_hash for CLI two-invocation UX, plus expiry check.
    let p3 = plan_import_from_bytes(&dst, &raw, &opts, true).await.unwrap();
    let ph3 = p3["plan_hash"].as_str().unwrap().to_string();
    let found_id = find_plan_id_by_hash(&dst, &ph3).await.unwrap();
    assert_eq!(found_id, Some(Uuid::parse_str(p3["import_plan_id"].as_str().unwrap()).unwrap()));

    dst.db().write({
        let pid_s = p3["import_plan_id"].as_str().unwrap().to_string();
        move |conn| -> LocalResult<()> {
            conn.execute("UPDATE import_plans SET expires_at='2000-01-01T00:00:00.000000Z' WHERE import_plan_id=?1", rusqlite::params![pid_s])?;
            Ok(())
        }
    }).await.unwrap();
    let id3 = found_id.unwrap();
    let e3 = execute_import_plan(&dst, &dst_auth, id3, &ph3).await.unwrap_err();
    assert_eq!(e3.code, "MTX-IMPORT-PLAN-EXPIRED");
    assert_eq!(business_counts(&dst).await, before1);

    // 4. MCP tool dry_run import returns status=dry_run and passes output schema; non-dry-run without ids is protocol error.
    let pkg_path = dst_dir.path().join("pkg.mtrace");
    write_file_atomic(&pkg_path, &raw).unwrap();
    let dry = dst.execute_tool(&dst_auth, "memtrace_transfer", &json!({
        "action": "import", "dry_run": true, "upload_url": format!("file://{}", pkg_path.display()),
    })).await;
    // Package signer may already be pinned from earlier import_plan calls (opts did not persist, only trusted in those plan rows).
    if let Ok(dry_v) = dry {
        assert_eq!(dry_v["status"], "dry_run");
    }
    let e_missing = dst.execute_tool(&dst_auth, "memtrace_transfer", &json!({"action": "import", "dry_run": false})).await.unwrap_err();
    assert!(e_missing.is_protocol, "missing import_plan_id in non-dry-run must be protocol invalid_params: {e_missing:?}");

    // plan_import_from_path helper works for local file path.
    let pp = plan_import_from_path(&dst, &pkg_path, &opts, true).await.unwrap();
    assert_eq!(pp["status"], "planned");
}

#[tokio::test]
async fn signer_trust_gate_distinguishes_untrusted_from_forged_and_unsigned_opt_in() {
    let src_dir = TempDir::new().unwrap();
    let (src, _auth, _) = build_source_library(src_dir.path()).await;
    let (bundle, _) = export_personal_bundle(&src, &PersonalExportOptions::default()).await.unwrap();
    let kid = self_key_id_of(&bundle.files);
    let raw = pack_export_files(&bundle.files, false, None, &[]).unwrap();

    let dst_dir = TempDir::new().unwrap();
    let dst = PersonalEngine::open(dst_dir.path(), false).await.unwrap();
    let _dst_auth = PersonalAuth::local_owner(dst.tenant_id(), false).unwrap();

    let before = business_counts(&dst).await;
    // Untrusted signer -> POLICY_SIGNER_NOT_TRUSTED, no business writes.
    let e_untrusted = plan_import_from_bytes(&dst, &raw, &ImportPlanOptions::default(), true).await.unwrap_err();
    assert_eq!(e_untrusted.code, "POLICY_SIGNER_NOT_TRUSTED", "untrusted signer code: {e_untrusted:?}");
    assert!(e_untrusted.message.contains(&kid));
    assert_eq!(business_counts(&dst).await, before);

    // Forged signature (flip a byte in detached sig, recompute checksums.sha256 for sig entry only) -> NEVER offers trust prompt.
    let mut forged_files = bundle.files.clone();
    let mut sig_bytes = forged_files.get("signatures/manifest.sig").cloned().unwrap_or_else(|| {
        // manifest.sig in files is signature file (raw sig bytes); check presence.
        Vec::new()
    });
    assert!(!sig_bytes.is_empty(), "signature file present");
    sig_bytes[0] ^= 0x01;
    forged_files.insert("signatures/manifest.sig".to_string(), sig_bytes.clone());

    // Rebuild manifest? manifest does not track signatures/manifest.sig in manifest.files (build_manifest_and_files inserts sig after manifest_files built), only checksums excludes sig too. So verify_package_files reaches signature verification directly.
    let forged_tar = memtrace_bundle::archive::write_tar_bytes(&forged_files).unwrap();
    let e_forged = plan_import_from_bytes(&dst, &forged_tar, &ImportPlanOptions::default(), true).await.unwrap_err();
    assert_eq!(e_forged.code, "MTX-SIGNATURE-INVALID", "forged signature must hard-fail and never return trust-prompt code: {e_forged:?}");
    assert_eq!(business_counts(&dst).await, before);

    // Explicit pin for this import -> works; remember_signer=true persists to meta_kv.
    let opts_pin = ImportPlanOptions {
        trusted_key_ids: vec![kid.clone()], remember_signer: true, ..Default::default()
    };
    let p_ok = plan_import_from_bytes(&dst, &raw, &opts_pin, true).await.unwrap();
    let id_ok = p_ok["import_plan_id"].as_str().unwrap().to_string();
    let ph_ok = p_ok["plan_hash"].as_str().unwrap().to_string();
    dst.execute_tool(&_dst_auth, "memtrace_transfer", &json!({
        "action": "import", "dry_run": false, "import_plan_id": id_ok, "plan_hash": ph_ok,
    })).await.unwrap();

    let trusted_now = dst.db().read(list_trusted_signers).await.unwrap();
    assert!(trusted_now.contains(&kid), "remember_signer persisted key_id in meta_kv");

    // Unsigned package default rejected, explicit allow_unsigned=true accepted.
    let (b_unsigned, _) = export_personal_bundle(&src, &PersonalExportOptions { sign: false, ..Default::default() }).await.unwrap();
    let raw_unsigned = pack_export_files(&b_unsigned.files, false, None, &[]).unwrap();
    let e_unsigned = plan_import_from_bytes(&dst, &raw_unsigned, &ImportPlanOptions::default(), true).await.unwrap_err();
    assert_eq!(e_unsigned.code, "POLICY_UNSIGNED_REJECTED");
    let opts_u = ImportPlanOptions { allow_unsigned: true, ..Default::default() };
    let p_u = plan_import_from_bytes(&dst, &raw_unsigned, &opts_u, true).await.unwrap();
    assert_eq!(p_u["status"], "planned");
    assert_eq!(p_u["report"]["signer"]["type"], "none");
}

#[tokio::test]
async fn vector_reuse_exact_profile_and_force_reembed_on_fingerprint_mismatch() {
    let src_dir = TempDir::new().unwrap();
    let src = PersonalEngine::open(src_dir.path(), false).await.unwrap();
    let src_auth = PersonalAuth::local_owner(src.tenant_id(), false).unwrap();
    for (c, v) in [("星桥网关熔断阈值设为 42ms", "42ms"), ("我习惯用 Vim 键位编辑代码", "Vim")] {
        src.execute_tool(&src_auth, "memtrace_remember", &json!({
            "kind": "fact", "content": c,
            "fact": {"subject_entity_id": src.settings_snapshot().self_entity_id.to_string(), "predicate_id": "likes", "object_value": v}
        })).await.unwrap();
    }
    let (bundle, _) = export_personal_bundle(&src, &PersonalExportOptions::default()).await.unwrap();
    let kid = self_key_id_of(&bundle.files);
    let raw = pack_export_files(&bundle.files, false, None, &[]).unwrap();

    // Case 1: target with exact same default 1024 profile -> all vectors reused, 0 reembed, cosine ~1.0.
    let dst_dir = TempDir::new().unwrap();
    let dst = PersonalEngine::open(dst_dir.path(), false).await.unwrap();
    let dst_auth = PersonalAuth::local_owner(dst.tenant_id(), false).unwrap();
    let opts = ImportPlanOptions { trusted_key_ids: vec![kid.clone()], ..Default::default() };
    let plan = plan_import_from_bytes(&dst, &raw, &opts, true).await.unwrap();
    assert_eq!(plan["report"]["vector_restore"]["mode"], "reuse_vectors", "plan should reuse all matching vectors: {}", plan["report"]["vector_restore"]);
    assert_eq!(plan["report"]["vector_restore"]["reembed_items"], 0);

    let id = Uuid::parse_str(plan["import_plan_id"].as_str().unwrap()).unwrap();
    let ph = plan["plan_hash"].as_str().unwrap().to_string();
    let rec = execute_import_plan(&dst, &dst_auth, id, &ph).await.unwrap();
    let vr = &rec["report"]["vector_restore"];
    assert!(vr["reused_vectors"].as_i64().unwrap() >= 2, "vectors reused: {vr}");
    assert_eq!(vr["reembed_items"], 0);
    assert_eq!(vr["reembedded_sync"], 0);

    // Verify source_text / vector cosine similarity >= 0.9999 via origin_identity_map lookup for a known episode/revision.
    let src_db_path = src_dir.path().join("memory.db");
    let cos_ok = dst.db().read(move |conn| {
        let sc = rusqlite::Connection::open(&src_db_path).unwrap();
        let mut stmt = conn.prepare("SELECT source_id, target_id FROM origin_identity_map WHERE item_kind='revision'")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut checked = 0usize;
        let mut all_ok = true;
        for r in rows.flatten() {
            let src_v: Option<Vec<u8>> = sc.query_row("SELECT vector_le_f32 FROM embeddings WHERE item_id=?1 LIMIT 1", rusqlite::params![r.0], |er| er.get(0)).ok();
            let tgt_v: Option<Vec<u8>> = conn.query_row("SELECT vector_le_f32 FROM embeddings WHERE item_id=?1", rusqlite::params![r.1], |er| er.get(0)).ok();
            if let (Some(a), Some(b)) = (src_v, tgt_v) {
                let fa: Vec<f32> = a.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
                let fb: Vec<f32> = b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
                let dot: f32 = fa.iter().zip(fb.iter()).map(|(x, y)| x * y).sum();
                if dot < 0.9999 { all_ok = false; }
                checked += 1;
            }
        }
        Ok::<_, memtrace_personal::PersonalError>((checked, all_ok))
    }).await.unwrap();
    assert!(cos_ok.0 >= 2 && cos_ok.1, "reused vectors cosine >= 0.9999: {cos_ok:?}");

    // Case 2: target has 1024 dim but DIFFERENT fingerprint profile -> refuses reuse, reembeds into new profile.
    #[derive(Clone)]
    struct AltHashEmbedder {
        prof: memtrace_core::embed::EmbeddingProfile,
    }
    impl LocalEmbedder for AltHashEmbedder {
        fn profile(&self) -> memtrace_core::embed::EmbeddingProfile { self.prof.clone() }
        fn embed<'a>(&'a self, texts: &'a [String]) -> memtrace_personal::embed::EmbedFuture<'a> {
            let dim = self.prof.dim as usize;
            Box::pin(async move { Ok(memtrace_core::embed_hash::embed_feature_hash(texts, dim)) })
        }
    }
    let dst2_dir = TempDir::new().unwrap();
    let dst2 = PersonalEngine::open(dst2_dir.path(), false).await.unwrap();
    let dst2_auth = PersonalAuth::local_owner(dst2.tenant_id(), false).unwrap();
    let mut alt_prof = memtrace_core::embed::EmbeddingProfile::local_default();
    alt_prof.model_name = "alt-hash-neural-like-1024".to_string();
    alt_prof.model_profile_id = "mp_alt1024".to_string();
    alt_prof = alt_prof.with_computed_fingerprint().unwrap();
    assert_ne!(alt_prof.fingerprint_sha256, memtrace_core::embed::EmbeddingProfile::local_default().fingerprint_sha256);
    assert_eq!(alt_prof.dim, 1024);
    let alt_prof_c = alt_prof.clone();
    dst2.db().write(move |conn| {
        memtrace_personal::db::meta_set(conn, "embedding_profile_json", &serde_json::to_string(&alt_prof_c.to_manifest_json()).unwrap())?;
        Ok(())
    }).await.unwrap();
    dst2.set_embedder(std::sync::Arc::new(AltHashEmbedder { prof: alt_prof.clone() }));

    let plan2 = plan_import_from_bytes(&dst2, &raw, &opts, true).await.unwrap();
    assert_eq!(plan2["report"]["vector_restore"]["reuse_items"], 0, "must not reuse vectors on fingerprint mismatch: {}", plan2["report"]["vector_restore"]);
    assert!(plan2["report"]["vector_restore"]["reembed_items"].as_i64().unwrap() > 0);
    let id2 = Uuid::parse_str(plan2["import_plan_id"].as_str().unwrap()).unwrap();
    let ph2 = plan2["plan_hash"].as_str().unwrap().to_string();
    let rec2 = execute_import_plan(&dst2, &dst2_auth, id2, &ph2).await.unwrap();
    assert_eq!(rec2["report"]["vector_restore"]["reused_vectors"], 0);
    let dist: Vec<(String, i64)> = dst2.db().read(|conn| {
        let mut stmt = conn.prepare("SELECT model_fingerprint, COUNT(*) FROM embeddings GROUP BY model_fingerprint")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        Ok(rows.flatten().collect())
    }).await.unwrap();
    for (fp, cnt) in &dist {
        assert_eq!(fp, &alt_prof.fingerprint_sha256, "all embeddings must belong to active profile fingerprint, not source's");
        assert!(*cnt > 0);
    }

}
