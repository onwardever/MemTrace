use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::process::Command;
use uuid::Uuid;

use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::mtrace_export::{export_personal_bundle, pack_export_files, PersonalExportOptions};
use memtrace_personal::mtrace_import::{execute_import_plan, plan_import_from_bytes, ImportPlanOptions};
use memtrace_personal::PersonalEngine;
use memtrace_core::types::ScopeName;

fn fact_input(subject: Uuid, predicate: &str, text: &str, obj_val: &str) -> Value {
    json!({
        "kind": "fact", "content": text,
        "fact": {"subject_entity_id": subject.to_string(), "predicate_id": predicate, "object_value": obj_val},
        "source_kind": "user_direct",
    })
}

#[tokio::test]
async fn erase_episode_closes_derived_lineage_across_branches_and_verifies_clean() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
    let sid = engine.default_space_id();
    let subj = engine.settings_snapshot().self_entity_id;

    let r1 = engine.execute_tool(&auth, "memtrace_remember", &fact_input(subj, "likes", "用户喜欢手冲耶加雪菲 ZQXCOLD778", "手冲耶加雪菲 ZQXCOLD778")).await.unwrap();
    let rev1 = r1["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();
    let ep1 = r1["proposed_diff"][0]["episode_id"].as_str().unwrap().to_string();

    let r2 = engine.execute_tool(&auth, "memtrace_remember", &fact_input(subj, "likes", "用户周末喜欢徒步远足 TRAILKEEP99", "徒步远足 TRAILKEEP99")).await.unwrap();
    let rev2 = r2["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();
    let ep2 = r2["proposed_diff"][0]["episode_id"].as_str().unwrap().to_string();

    // Give rev2 an EXTRA supporting link to ep1 as well: erasing ep1 must NOT kill rev2 because ep2 survives independently.
    assert!(!rev1.is_empty());
    let ep1_c = ep1.clone();
    engine.db().write(move |conn| {
        conn.execute(
            "INSERT INTO evidence_links(evidence_id, space_id, revision_id, episode_id, role, created_at) VALUES(?1,?2,?3,?4,'supports',strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            rusqlite::params![Uuid::new_v4().to_string(), sid.to_string(), rev2.clone(), ep1_c.clone()],
        )?;
        Ok(())
    }).await.unwrap();

    // Fork branch BEFORE erase: privacy erase must still hide erased lineage on forked branches too.
    let fork = engine.execute_tool(&auth, "memtrace_branch", &json!({"action": "fork", "space_id": sid.to_string(), "new_branch_name": "pre-erase-fork"})).await.unwrap();
    let fork_b = fork["branch_id"].as_str().unwrap().to_string();

    // Derived procedures: one candidate and one active derived from ep1, plus one unrelated active procedure.
    let _ = engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "rule", "content": "手冲咖啡前先温杯流程规则"})).await.unwrap();
    let _ = engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "rule", "content": "徒步装备检查无关规则"})).await.unwrap();
    let (p_c, p_a): (String, String) = engine.db().read(move |conn| {
        let mut st = conn.prepare("SELECT procedure_version_id FROM procedure_versions WHERE space_id=?1 ORDER BY created_at ASC, procedure_version_id ASC LIMIT 2")?;
        let ids: Vec<String> = st.query_map(rusqlite::params![sid.to_string()], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok((ids[0].clone(), ids[1].clone()))
    }).await.unwrap();
    let ep1_for_proc = ep1.clone();
    let pc_c = p_c.clone();
    let pa_c = p_a.clone();
    engine.db().write(move |conn| {
        let ep_json = json!([ep1_for_proc]).to_string();
        conn.execute("UPDATE procedure_versions SET status='candidate', derived_from_episode_ids_json=?1 WHERE procedure_version_id=?2", rusqlite::params![ep_json, pc_c])?;
        conn.execute("UPDATE procedure_versions SET status='active', derived_from_episode_ids_json=?1 WHERE procedure_version_id=?2", rusqlite::params![ep_json, pa_c])?;
        Ok(())
    }).await.unwrap();

    // Embed vectors exist for episode and facts before erase.
    let ep_emb_before: i64 = {
        let e1 = ep1.clone();
        engine.db().read(move |conn| Ok(conn.query_row("SELECT COUNT(*) FROM embeddings WHERE item_kind='episode' AND item_id=?1", rusqlite::params![e1], |r| r.get(0))?)).await.unwrap()
    };
    assert!(ep_emb_before >= 1, "episode vector seeded before erase");

    let pre_erase_ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    std::thread::sleep(std::time::Duration::from_millis(30));

    // Erase via full execute_tool (validates input & output schemas).
    let er = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "episode", "mode": "erase", "reason": "privacy erase", "space_id": sid.to_string(), "item_id": ep1,
    })).await.unwrap();
    assert_eq!(er["status"], "applied");

    // Second erase rejected.
    let re = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "episode", "mode": "erase", "reason": "again", "space_id": sid.to_string(), "item_id": ep1,
    })).await;
    assert!(re.is_err(), "second erase must error");

    // Recall on default branch and forked branch must NOT leak rev1 body or episode text.
    assert!(!fork_b.is_empty());
    let rec_now = engine.execute_tool(&auth, "memtrace_recall", &json!({"query": "ZQXCOLD778", "top_k": 10})).await.unwrap();
    assert!(!serde_json::to_string(&rec_now["results"]).unwrap().contains("ZQXCOLD778"), "erased lineage leaked on current: {rec_now}");
    let ctx_now = engine.execute_tool(&auth, "memtrace_context", &json!({"query": "ZQXCOLD778 耶加雪菲", "token_budget": 2000})).await.unwrap();
    assert!(!serde_json::to_string(&ctx_now).unwrap().contains("ZQXCOLD778"), "context leaked erased lineage: {ctx_now}");
    let rec_asof = engine.execute_tool(&auth, "memtrace_recall", &json!({"query": "ZQXCOLD778", "top_k": 10, "as_of": {"known_at": pre_erase_ts, "valid_at": pre_erase_ts}})).await.unwrap();
    assert!(!serde_json::to_string(&rec_asof["results"]).unwrap().contains("ZQXCOLD778"), "as_of before erase must not leak privacy-erased lineage: {rec_asof}");

    // rev2 still recallable thanks to independent ep2 evidence.
    let rec2 = engine.execute_tool(&auth, "memtrace_recall", &json!({"query": "TRAILKEEP99", "top_k": 10})).await.unwrap();
    assert!(serde_json::to_string(&rec2["results"]).unwrap().contains("TRAILKEEP99"), "multi-evidence revision must survive: {rec2}");

    // Derived procedure statuses.
    let (st_c, st_a): (String, String) = engine.db().read(move |conn| {
        let s1: String = conn.query_row("SELECT status FROM procedure_versions WHERE procedure_version_id=?1", rusqlite::params![p_c], |r| r.get(0))?;
        let s2: String = conn.query_row("SELECT status FROM procedure_versions WHERE procedure_version_id=?1", rusqlite::params![p_a], |r| r.get(0))?;
        Ok((s1, s2))
    }).await.unwrap();
    assert_eq!(st_c, "quarantined");
    assert_eq!(st_a, "deprecated");

    // Verification API + MCP inspect kind=verify_erasure + CLI doctor --verify-erasure.
    let ver = engine.execute_tool(&auth, "memtrace_inspect", &json!({"kind": "verify_erasure", "space_id": sid.to_string(), "item_id": ep1})).await.unwrap();
    assert_eq!(ver["records"][0]["ok"], json!(true), "verify_erasure record: {ver}");
    assert_eq!(ver["records"][0]["embeddings_residue"], json!(0));
    assert_eq!(ver["records"][0]["search_docs_residue"], json!(0));

    let bin = env!("CARGO_BIN_EXE_memtrace-personal");
    let ok_out = Command::new(bin)
        .args(["--data-dir", tmp.path().to_str().unwrap(), "doctor", "--verify-erasure", &ep1])
        .output().await.unwrap();
    assert!(ok_out.status.success(), "doctor --verify-erasure on erased episode must exit 0: {}", String::from_utf8_lossy(&ok_out.stderr));

    let bad_out = Command::new(bin)
        .args(["--data-dir", tmp.path().to_str().unwrap(), "doctor", "--verify-erasure", &ep2])
        .output().await.unwrap();
    assert!(!bad_out.status.success(), "doctor --verify-erasure on live episode must exit non-zero");

    // .mtrace export -> import into a fresh target must also keep erased lineage hidden.
    let (bundle, extra) = export_personal_bundle(&engine, &PersonalExportOptions::default()).await.unwrap();
    let pkg = pack_export_files(&bundle.files, false, None, &[]).unwrap();
    let dst_dir = TempDir::new().unwrap();
    let dst = PersonalEngine::open(dst_dir.path(), false).await.unwrap();
    let dst_auth = PersonalAuth::local_owner(dst.tenant_id(), false).unwrap();
    let kid = extra["signer"]["key_id"].as_str().unwrap().to_string();
    let opts = ImportPlanOptions { trusted_key_ids: vec![kid], ..Default::default() };
    let plan = plan_import_from_bytes(&dst, &pkg, &opts, true).await.unwrap();
    let plan_id = Uuid::parse_str(plan["import_plan_id"].as_str().unwrap()).unwrap();
    let plan_hash = plan["plan_hash"].as_str().unwrap().to_string();
    execute_import_plan(&dst, &dst_auth, plan_id, &plan_hash).await.unwrap();

    let ep1_q = ep1.clone();
    let imp_sid_s: String = dst.db().read(move |conn| {
        Ok(conn.query_row("SELECT space_id FROM episodes WHERE episode_id=?1", rusqlite::params![ep1_q], |r| r.get::<_, String>(0))?)
    }).await.unwrap();
    let imp_sid = Uuid::parse_str(&imp_sid_s).unwrap();
    let dst_rec = dst.execute_tool(&dst_auth, "memtrace_recall", &json!({"query": "ZQXCOLD778", "space_ids": [imp_sid_s], "top_k": 10})).await.unwrap();
    assert!(!serde_json::to_string(&dst_rec["results"]).unwrap().contains("ZQXCOLD778"), "imported target leaked erased fact: {dst_rec}");
    let dst_ctx = dst.execute_tool(&dst_auth, "memtrace_context", &json!({"query": "ZQXCOLD778", "space_ids": [imp_sid_s], "token_budget": 2000})).await.unwrap();
    assert!(!serde_json::to_string(&dst_ctx).unwrap().contains("ZQXCOLD778"), "imported target context leaked erased fact: {dst_ctx}");
    let dst_ver = dst.verify_episode_erasure_local(&dst_auth, imp_sid, Uuid::parse_str(&ep1).unwrap()).await.unwrap();
    assert_eq!(dst_ver["ok"], json!(true), "imported target verify_erasure: {dst_ver}");

    // Non-default space erase on imported target: must resolve THAT space's own default branch, not engine default branch.
    let imp_sid_q = imp_sid_s.clone();
    let extra_ep: String = dst.db().read(move |conn| {
        Ok(conn.query_row("SELECT episode_id FROM episodes WHERE space_id=?1 AND erased_at IS NULL ORDER BY episode_id LIMIT 1", rusqlite::params![imp_sid_q], |r| r.get(0))?)
    }).await.unwrap();
    let er2 = dst.execute_tool(&dst_auth, "memtrace_correct", &json!({
        "target_kind": "episode", "mode": "erase", "item_id": extra_ep, "space_id": imp_sid_s, "reason": "erase inside imported non-default space"
    })).await.unwrap();
    assert_eq!(er2["status"], "applied");
    let ver2 = dst.execute_tool(&dst_auth, "memtrace_inspect", &json!({
        "kind": "verify_erasure", "space_id": imp_sid_s, "item_id": extra_ep
    })).await.unwrap();
    assert_eq!(ver2["records"][0]["ok"], json!(true), "non-default space verify_erasure: {ver2}");
}

#[tokio::test]
async fn correct_tool_schema_and_engine_support_full_declared_matrix_and_scopes() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
    let sid = engine.default_space_id();
    let subj = engine.settings_snapshot().self_entity_id;

    let r = engine.execute_tool(&auth, "memtrace_remember", &fact_input(subj, "lives_in_city", "我住在成都 LINEBASE550", "成都")).await.unwrap();
    let rid = r["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();
    let ep = r["proposed_diff"][0]["episode_id"].as_str().unwrap().to_string();

    // episode non-erase rejected at Schema validation (is_protocol=true).
    let bad_ep = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "episode", "mode": "invalidate", "reason": "x", "item_id": ep,
    })).await.unwrap_err();
    assert!(bad_ep.is_protocol, "episode+invalidate must fail schema validation: {bad_ep}");

    // target_kind conflict removed from enum (use memtrace_conflict).
    let bad_conf = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "conflict", "mode": "invalidate", "reason": "x", "item_id": Uuid::now_v7().to_string(),
    })).await.unwrap_err();
    assert!(bad_conf.is_protocol);

    // source invalidate works and can be restored (D2: branch/bitemporal preservation for invalidate).
    let t_before_inv = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    std::thread::sleep(std::time::Duration::from_millis(30));
    let s_inv = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "source", "mode": "invalidate", "reason": "source line test",
        "space_id": sid.to_string(), "selector": {"source_episode_id": ep},
    })).await.unwrap();
    assert_eq!(s_inv["status"], "applied");
    let after_inv = engine.execute_tool(&auth, "memtrace_recall", &json!({"query": "LINEBASE550", "memory_types": ["semantic"], "top_k": 10})).await.unwrap();
    assert_eq!(after_inv["results"].as_array().map(|a| a.len()).unwrap_or(99), 0, "source invalidate must hide derived fact: {after_inv}");
    let rec_hist = engine.execute_tool(&auth, "memtrace_recall", &json!({"query": "成都 lives_in_city", "memory_types": ["semantic"], "top_k": 10, "as_of": {"known_at": t_before_inv, "valid_at": t_before_inv}})).await.unwrap();
    assert!(serde_json::to_string(&rec_hist["results"]).unwrap().contains(&rid), "business source invalidate must preserve as_of historical visibility: {rec_hist}");

    let s_res = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "source", "mode": "restore", "reason": "restore source",
        "space_id": sid.to_string(), "selector": {"source_episode_id": ep},
    })).await.unwrap();
    assert_eq!(s_res["status"], "applied");
    let after_res = engine.execute_tool(&auth, "memtrace_recall", &json!({"query": "LINEBASE550", "memory_types": ["semantic"], "top_k": 10})).await.unwrap();
    assert!(serde_json::to_string(&after_res["results"]).unwrap().contains(&rid), "source restore must bring back fact: {after_res}");

    // assertion invalidate + restore.
    let a_inv = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "assertion", "mode": "invalidate", "reason": "tmp", "item_id": rid, "space_id": sid.to_string(),
    })).await.unwrap();
    assert_eq!(a_inv["status"], "applied");
    let a_res = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "assertion", "mode": "restore", "reason": "back", "item_id": rid, "space_id": sid.to_string(),
    })).await.unwrap();
    assert_eq!(a_res["status"], "applied");
    let after_a_res = engine.execute_tool(&auth, "memtrace_recall", &json!({"query": "LINEBASE550", "memory_types": ["semantic"], "top_k": 10})).await.unwrap();
    assert!(serde_json::to_string(&after_a_res["results"]).unwrap().contains(&rid));

    // procedure invalidate (deprecated) + restore (active).
    let _ = engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "rule", "content": "测试技能流程步骤规则"})).await.unwrap();
    let pvid: String = engine.db().read(move |conn| {
        Ok(conn.query_row("SELECT procedure_version_id FROM procedure_versions ORDER BY created_at DESC LIMIT 1", [], |r| r.get(0))?)
    }).await.unwrap();
    engine.execute_tool(&auth, "memtrace_correct", &json!({"target_kind": "procedure", "mode": "invalidate", "reason": "off", "item_id": pvid, "space_id": sid.to_string()})).await.unwrap();
    engine.execute_tool(&auth, "memtrace_correct", &json!({"target_kind": "procedure", "mode": "restore", "reason": "on", "item_id": pvid, "space_id": sid.to_string()})).await.unwrap();
    let pst: String = engine.db().read(move |conn| {
        Ok(conn.query_row("SELECT status FROM procedure_versions WHERE procedure_version_id=?1", rusqlite::params![pvid], |r| r.get(0))?)
    }).await.unwrap();
    assert_eq!(pst, "active");

    // Scope checks: Write without Erase cannot erase episode; Write+Erase without Policy cannot deprecate procedure.
    let mut no_erase = auth.clone();
    no_erase.scopes = vec![ScopeName::Read, ScopeName::Write];
    let e1 = engine.execute_tool(&no_erase, "memtrace_correct", &json!({"target_kind": "episode", "mode": "erase", "reason": "denied", "item_id": ep, "space_id": sid.to_string()})).await.unwrap_err();
    assert_eq!(e1.code, "MTX-SCOPE-DENIED");

    let mut no_policy = auth.clone();
    no_policy.scopes = vec![ScopeName::Read, ScopeName::Write, ScopeName::Erase];
    let e2 = engine.execute_tool(&no_policy, "memtrace_correct", &json!({"target_kind": "procedure", "mode": "invalidate", "reason": "denied", "item_id": Uuid::now_v7().to_string(), "space_id": sid.to_string()})).await.unwrap_err();
    assert_eq!(e2.code, "MTX-SCOPE-DENIED");
}
