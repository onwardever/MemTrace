use chrono::{Duration, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;
use uuid::Uuid;

use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::db::to_micros_str;
use memtrace_personal::jobs::{enqueue_simple_job, run_jobs_until_idle};
use memtrace_personal::memory_policy::{filter_allowed_items, PolicyItemKey};
use memtrace_personal::PersonalEngine;

async fn insert_entity_with_alias(engine_db: &memtrace_personal::db::DbHandle, sid: Uuid, eid: Uuid, name: &str, norm: &str, offset_secs: i64, alias: Option<&str>) {
    let created = to_micros_str(Utc::now() + Duration::seconds(offset_secs));
    let nm = name.to_string();
    let nr = norm.to_string();
    let al = alias.map(str::to_string);
    engine_db.write(move |conn| {
        conn.execute(
            "INSERT INTO entities(entity_id, space_id, entity_type, canonical_name, normalized_name, created_at) VALUES(?1,?2,'Person',?3,?4,?5)",
            rusqlite::params![eid.to_string(), sid.to_string(), nm, nr, created],
        )?;
        if let Some(a) = al {
            conn.execute(
                "INSERT INTO entity_aliases(space_id, entity_id, normalized_alias) VALUES(?1,?2,?3)",
                rusqlite::params![sid.to_string(), eid.to_string(), a.to_lowercase()],
            )?;
        }
        Ok(())
    })
    .await
    .unwrap();
}

fn check_ok(conn: &rusqlite::Connection, keys: &[PolicyItemKey]) -> (bool, bool) {
    let a = filter_allowed_items(conn, keys, false, None).unwrap();
    (a.contains(&keys[0]), a.contains(&keys[1]))
}

fn recall_ids(out: &Value) -> Vec<String> {
    out["results"]
        .as_array()
        .map(|a| a.iter().filter_map(|i| i["revision_id"].as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn personal_graph_alias_bfs_reversible_merge_and_proposed_candidates() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
    let sid = engine.default_space_id();

    let e1 = Uuid::now_v7();
    let e2 = Uuid::now_v7();
    let ec = Uuid::now_v7();
    let echild = Uuid::now_v7();
    insert_entity_with_alias(engine.db().as_ref(), sid, e1, "林星桥", "林星桥", -100, Some("阿桥")).await;
    insert_entity_with_alias(engine.db().as_ref(), sid, e2, "星桥实验室", "星桥实验室", -90, None).await;
    insert_entity_with_alias(engine.db().as_ref(), sid, ec, "外部协作者丙", "外部协作者丙", -80, None).await;
    insert_entity_with_alias(engine.db().as_ref(), sid, echild, "阿桥旧号", "阿桥旧号", -70, Some("桥仔旧号")).await;

    let fa = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "用户喜欢手冲咖啡",
        "source_kind": "user_direct",
        "fact": {"subject_entity_id": e1.to_string(), "predicate_id": "graph_like_test", "object_value": "手冲咖啡 GREENBEAN01"}
    })).await.unwrap();
    let fa_rev = fa["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();

    let fb = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "星桥实验室关联人物",
        "source_kind": "user_direct",
        "fact": {"subject_entity_id": e2.to_string(), "object_entity_id": e1.to_string(), "predicate_id": "graph_lab_link"}
    })).await.unwrap();
    let fb_rev = fb["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();

    let fc = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "外部协作者丙与星桥实验室合作",
        "source_kind": "user_direct",
        "fact": {"subject_entity_id": ec.to_string(), "object_entity_id": e2.to_string(), "predicate_id": "graph_partner_link"}
    })).await.unwrap();
    let fc_rev = fc["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();

    let fd = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "阿桥旧号的独立记录",
        "source_kind": "user_direct",
        "fact": {"subject_entity_id": echild.to_string(), "predicate_id": "graph_old_acc_note", "object_value": "旧号偏好燕麦奶 OATMILK99"}
    })).await.unwrap();
    let fd_rev = fd["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();

    // Alias query with graph-only channel: seed via entity_aliases -> 1-hop subject/object -> 2-hop object links.
    let g = engine.execute_tool(&auth, "memtrace_recall", &json!({
        "query": "阿桥", "space_ids": [sid.to_string()], "channels": ["graph"], "top_k": 50
    })).await.unwrap();
    let gids = recall_ids(&g);
    assert!(gids.contains(&fa_rev), "alias seed should match canonical entity fact: {g}");
    assert!(gids.contains(&fb_rev), "1-hop object_entity_id link must be expanded: {g}");
    assert!(gids.contains(&fc_rev), "2-hop object link must be expanded: {g}");
    assert!(!gids.contains(&fd_rev), "disconnected old-account fact not in neighborhood before merge");

    // Direct reversible merge via memtrace_correct target_kind=entity.
    let m = engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "entity", "mode": "merge", "item_id": echild.to_string(), "target_entity_id": e1.to_string(),
        "reason": "同一人的旧号", "space_id": sid.to_string()
    })).await.unwrap();
    assert_eq!(m["status"], json!("applied"));

    let g_after = engine.execute_tool(&auth, "memtrace_recall", &json!({
        "query": "林星桥", "space_ids": [sid.to_string()], "channels": ["graph"], "top_k": 50
    })).await.unwrap();
    assert!(recall_ids(&g_after).contains(&fd_rev), "merged child entity facts reachable from surviving canonical entity");

    let g_alias_old = engine.execute_tool(&auth, "memtrace_recall", &json!({
        "query": "桥仔旧号", "space_ids": [sid.to_string()], "channels": ["graph"], "top_k": 50
    })).await.unwrap();
    assert!(recall_ids(&g_alias_old).contains(&fa_rev), "merged entity's alias redirects to surviving root entity");

    let im = engine.execute_tool(&auth, "memtrace_inspect", &json!({
        "kind": "entity_merges", "space_id": sid.to_string(), "item_id": echild.to_string()
    })).await.unwrap();
    assert!(im["records"].as_array().unwrap().iter().any(|r| r["status"] == json!("applied") && r["target_entity_id"] == json!(e1.to_string())));

    // entity_merges immutable guard triggers reject DELETE and illegal UPDATE.
    let del_res = engine.db().write(move |conn| {
        conn.execute("DELETE FROM entity_merges WHERE space_id=?1", rusqlite::params![sid.to_string()])?;
        Ok(())
    }).await;
    assert!(del_res.is_err(), "entity_merges DELETE must be blocked by trigger");
    let bad_upd = engine.db().write(move |conn| {
        conn.execute("UPDATE entity_merges SET reason='mutated' WHERE space_id=?1", rusqlite::params![sid.to_string()])?;
        Ok(())
    }).await;
    assert!(bad_upd.is_err(), "immutable columns cannot be updated on entity_merges");

    // Unmerge restores graph visibility boundary.
    engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "entity", "mode": "unmerge", "item_id": echild.to_string(), "reason": "撤销合并", "space_id": sid.to_string()
    })).await.unwrap();
    let g_unmerge = engine.execute_tool(&auth, "memtrace_recall", &json!({
        "query": "林星桥", "space_ids": [sid.to_string()], "channels": ["graph"], "top_k": 50
    })).await.unwrap();
    assert!(!recall_ids(&g_unmerge).contains(&fd_rev), "after unmerge, former child facts no longer leak via canonical entity graph");

    // Schema negative cases: merge mode forbidden on non-entity target_kind; missing target_entity_id rejected.
    assert!(engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "assertion", "mode": "merge", "item_id": fa_rev, "reason": "x", "target_entity_id": e1.to_string()
    })).await.is_err());
    assert!(engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "entity", "mode": "merge", "item_id": echild.to_string(), "reason": "missing target", "space_id": sid.to_string()
    })).await.is_err());
    assert!(engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "entity", "mode": "merge", "item_id": e1.to_string(), "target_entity_id": e1.to_string(), "reason": "self", "space_id": sid.to_string()
    })).await.is_err());

    // Merge candidates: dry_run preview, propose -> status proposed (never auto-merge), apply -> applied.
    let da = Uuid::now_v7();
    let db2 = Uuid::now_v7();
    insert_entity_with_alias(engine.db().as_ref(), sid, da, "重名候选甲", "重名候选甲", -50, Some("重名候选共同别名")).await;
    insert_entity_with_alias(engine.db().as_ref(), sid, db2, "另一个名字", "另一个名字", -10, Some("重名候选共同别名")).await;

    let insp_c = engine.execute_tool(&auth, "memtrace_inspect", &json!({
        "kind": "entity_merge_candidates", "space_id": sid.to_string(), "limit": 50
    })).await.unwrap();
    assert!(insp_c["records"].as_array().unwrap().iter().any(|r| {
        r["source_entity_id"] == json!(db2.to_string()) && r["target_entity_id"] == json!(da.to_string()) && r["auto_merged"] == json!(false)
    }), "older entity da should be proposed target, newer db2 source: {insp_c}");

    let dry = engine.execute_tool(&auth, "memtrace_consolidate", &json!({
        "target": "space", "mode": "dry_run", "space_id": sid.to_string(), "kinds": ["entity_merges"]
    })).await.unwrap();
    assert!(dry["summary"]["entity_merge_candidates"].as_u64().unwrap_or(0) >= 1);
    let rows_after_dry = engine.execute_tool(&auth, "memtrace_inspect", &json!({
        "kind": "entity_merges", "space_id": sid.to_string(), "item_id": db2.to_string()
    })).await.unwrap();
    assert_eq!(rows_after_dry["records"].as_array().unwrap().len(), 0, "dry_run creates zero entity_merges rows");

    let prop = engine.execute_tool(&auth, "memtrace_consolidate", &json!({
        "target": "space", "mode": "propose", "space_id": sid.to_string(), "kinds": ["entity_merges"]
    })).await.unwrap();
    assert!(prop["summary"]["entity_merge_candidates_proposed"].as_u64().unwrap_or(0) >= 1, "propose summary: {prop}");
    let rows_prop = engine.execute_tool(&auth, "memtrace_inspect", &json!({
        "kind": "entity_merges", "space_id": sid.to_string(), "item_id": db2.to_string()
    })).await.unwrap();
    assert!(rows_prop["records"].as_array().unwrap().iter().any(|r| r["status"] == json!("proposed")));
    let mi_db2: Option<String> = engine.db().read(move |conn| {
        let r: rusqlite::Result<Option<String>> = conn.query_row("SELECT merged_into_entity_id FROM entities WHERE entity_id=?1", rusqlite::params![db2.to_string()], |r| r.get(0));
        Ok(r.unwrap_or(None))
    }).await.unwrap();
    assert!(mi_db2.is_none(), "proposed merge must NOT auto-apply to entities.merged_into_entity_id");

    engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "entity", "mode": "merge", "item_id": db2.to_string(), "target_entity_id": da.to_string(), "reason": "批准候选", "space_id": sid.to_string()
    })).await.unwrap();
    let rows_applied = engine.execute_tool(&auth, "memtrace_inspect", &json!({
        "kind": "entity_merges", "space_id": sid.to_string(), "item_id": db2.to_string()
    })).await.unwrap();
    let recs_a = rows_applied["records"].as_array().unwrap();
    assert_eq!(recs_a.iter().filter(|r| r["status"] == json!("applied")).count(), 1);
    assert_eq!(recs_a.iter().filter(|r| r["status"] == json!("proposed")).count(), 0, "proposed row transitioned to applied in place");

    // Background jobs kinds via jobs queue.
    engine.db().write(move |conn| {
        enqueue_simple_job(conn, sid, "entity_merge_candidates", "test-emc-job-1")?;
        enqueue_simple_job(conn, sid, "retention_sweep", "test-rts-job-1")?;
        Ok(())
    }).await.unwrap();
    let done = run_jobs_until_idle(&engine, 20).await.unwrap();
    assert!(done >= 2, "background jobs executed: {done}");
}

#[tokio::test]
async fn personal_retention_sensitivity_and_gentle_access_reinforcement() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
    let sid = engine.default_space_id();

    let past = (Utc::now() - Duration::hours(1)).to_rfc3339();
    let future = (Utc::now() + Duration::hours(1)).to_rfc3339();

    engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "episode", "space_id": sid.to_string(), "content": "有效保留记录 RETFUTUREAA11", "source_kind": "user_direct",
        "retention_until": future, "sensitivity": "public"
    })).await.unwrap();
    engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "episode", "space_id": sid.to_string(), "content": "已到期保留记录 RETPASTBB22", "source_kind": "user_direct",
        "retention_until": past, "sensitivity": "public"
    })).await.unwrap();
    let pii_ep = engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "episode", "space_id": sid.to_string(), "content": "敏感隐私内容 SENSPIICC33", "source_kind": "user_direct",
        "sensitivity": "pii"
    })).await.unwrap();
    let pii_ep_id = Uuid::parse_str(pii_ep["episode_id"].as_str().unwrap()).unwrap();

    let subj = Uuid::now_v7();
    insert_entity_with_alias(engine.db().as_ref(), sid, subj, "事实主体丁", "事实主体丁", -10, None).await;
    engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "秘密事实 FACTPIIDD44", "source_kind": "user_direct",
        "sensitivity": "pii",
        "fact": {"subject_entity_id": subj.to_string(), "predicate_id": "policy_secret_pred", "object_value": "秘密事实 FACTPIIDD44"}
    })).await.unwrap();
    engine.execute_tool(&auth, "memtrace_remember", &json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "过期事实 FACTRETEE55", "source_kind": "user_direct",
        "sensitivity": "internal", "retention_until": past,
        "fact": {"subject_entity_id": subj.to_string(), "predicate_id": "policy_ret_pred", "object_value": "过期事实 FACTRETEE55"}
    })).await.unwrap();

    let rec = |q: &str, extra: Value| {
        let mut body = json!({"query": q, "space_ids": [sid.to_string()], "channels": ["bm25"], "top_k": 20});
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        (q.to_string(), body)
    };

    let (_, b1) = rec("RETPASTBB22", json!({"memory_types": ["episodic"]}));
    let r = engine.execute_tool(&auth, "memtrace_recall", &b1).await.unwrap();
    assert!(r["results"].as_array().unwrap().is_empty(), "expired episode hidden by default: {r}");

    let (_, b2) = rec("RETPASTBB22", json!({"memory_types": ["episodic"], "include_expired": true}));
    let r2 = engine.execute_tool(&auth, "memtrace_recall", &b2).await.unwrap();
    assert!(serde_json::to_string(&r2["results"]).unwrap().contains("RETPASTBB22"), "include_expired=true returns expired: {r2}");

    let pack_def = engine.execute_tool(&auth, "memtrace_context", &json!({
        "query": "RETPASTBB22", "token_budget": 2000, "space_ids": [sid.to_string()], "memory_types": ["episodic"]
    })).await.unwrap();
    assert!(!pack_def["text"].as_str().unwrap().contains("RETPASTBB22"), "context pack also hides expired by default");
    let pack_inc = engine.execute_tool(&auth, "memtrace_context", &json!({
        "query": "RETPASTBB22", "token_budget": 2000, "space_ids": [sid.to_string()], "memory_types": ["episodic"], "include_expired": true
    })).await.unwrap();
    assert!(pack_inc["text"].as_str().unwrap().contains("RETPASTBB22"), "context pack includes expired when requested");

    let (_, c_low) = rec("SENSPIICC33", json!({"memory_types": ["episodic"], "max_sensitivity": "internal"}));
    let rc_low = engine.execute_tool(&auth, "memtrace_recall", &c_low).await.unwrap();
    assert!(rc_low["results"].as_array().unwrap().is_empty(), "pii episode blocked at internal clearance");
    let (_, c_high) = rec("SENSPIICC33", json!({"memory_types": ["episodic"], "max_sensitivity": "pii"}));
    let rc_high = engine.execute_tool(&auth, "memtrace_recall", &c_high).await.unwrap();
    assert!(serde_json::to_string(&rc_high["results"]).unwrap().contains("SENSPIICC33"));

    // Fact inherits sensitivity and retention from its supporting episode.
    let (_, f_low) = rec("FACTPIIDD44", json!({"memory_types": ["semantic"], "max_sensitivity": "confidential"}));
    let rf_low = engine.execute_tool(&auth, "memtrace_recall", &f_low).await.unwrap();
    assert!(rf_low["results"].as_array().unwrap().is_empty(), "pii-derived fact blocked at confidential clearance: {rf_low}");
    let (_, f_high) = rec("FACTPIIDD44", json!({"memory_types": ["semantic"], "max_sensitivity": "pii"}));
    let rf_high = engine.execute_tool(&auth, "memtrace_recall", &f_high).await.unwrap();
    assert!(serde_json::to_string(&rf_high["results"]).unwrap().contains("FACTPIIDD44"));

    let (_, fr_def) = rec("FACTRETEE55", json!({"memory_types": ["semantic"]}));
    let rfr_def = engine.execute_tool(&auth, "memtrace_recall", &fr_def).await.unwrap();
    assert!(rfr_def["results"].as_array().unwrap().is_empty(), "fact whose only supports episode expired is hidden by default");
    let (_, fr_inc) = rec("FACTRETEE55", json!({"memory_types": ["semantic"], "include_expired": true}));
    let rfr_inc = engine.execute_tool(&auth, "memtrace_recall", &fr_inc).await.unwrap();
    assert!(serde_json::to_string(&rfr_inc["results"]).unwrap().contains("FACTRETEE55"));

    // legal_hold=1 exempts expired retention hiding (tested directly on policy filter over a legal_hold row).
    let held_id = Uuid::now_v7();
    let past_micros = to_micros_str(Utc::now() - Duration::hours(2));
    engine.db().write(move |conn| {
        conn.execute(
            "INSERT INTO episodes(episode_id, space_id, actor_id, experiencer_id, subject_ids_json, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, time_precision, content_json, content_sha256, sensitivity, retention_until, legal_hold, local_seq, created_at) \
             VALUES(?1,?2,'local:owner','local:owner','[]','user_direct','owner_verified','actual','positive',?3,?3,'instant','{\"inline_text\":\"legal hold row\"}','sha256:held','public',?4,1,1,?3)",
            rusqlite::params![held_id.to_string(), sid.to_string(), to_micros_str(Utc::now()), past_micros],
        )?;
        Ok(())
    }).await.unwrap();
    let keys: Vec<PolicyItemKey> = vec![
        (sid, "episodic".into(), held_id),
        (sid, "episodic".into(), pii_ep_id),
    ];
    let keys2 = keys.clone();
    let (h_ok, pii_at_none) = engine.db().read(move |conn| Ok(check_ok(conn, &keys2))).await.unwrap();
    assert!(h_ok, "legal_hold=1 exempts from retention hiding");
    assert!(pii_at_none, "pii allowed when max_rank is None");
    let (_, pii_blocked) = engine.db().read(move |conn| {
        let a = filter_allowed_items(conn, &keys, true, Some(1))?;
        Ok((false, a.contains(&keys[1])))
    }).await.unwrap();
    assert!(!pii_blocked, "pii item blocked by max_rank=1 in policy filter");

    // Gentle access reinforcement: selected-only counting, bounded [1.0,1.06], explain, disable toggle.
    engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "episode", "space_id": sid.to_string(), "content": "强化样本一 REINFORCE77 咖啡偏好", "source_kind": "user_direct"})).await.unwrap();
    engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "episode", "space_id": sid.to_string(), "content": "强化样本二 REINFORCE77 茶偏好", "source_kind": "user_direct"})).await.unwrap();

    let mut last_mult = 1.0f64;
    for _ in 0..6 {
        let out = engine.execute_tool(&auth, "memtrace_recall", &json!({
            "query": "REINFORCE77", "space_ids": [sid.to_string()], "channels": ["bm25"], "top_k": 1, "explain": true
        })).await.unwrap();
        assert_eq!(out["results"].as_array().unwrap().len(), 1);
        last_mult = out["results"][0]["access_multiplier"].as_f64().unwrap_or(0.0);
    }
    assert!(last_mult > 1.0 && last_mult <= 1.06 + 1e-9, "multiplier gently reinforces within bound, got {last_mult}");

    let total_cnt_6: i64 = engine.db().read(move |conn| {
        let n: i64 = conn.query_row(
            "SELECT COALESCE(SUM(access_count),0) FROM memory_access_stats WHERE space_id=?1 AND item_kind='episodic' AND item_id IN (SELECT episode_id FROM episodes WHERE content_json LIKE '%REINFORCE77%')",
            rusqlite::params![sid.to_string()], |r| r.get(0),
        )?;
        Ok(n)
    }).await.unwrap();
    assert_eq!(total_cnt_6, 6, "only 1 selected item per recall counted across 6 top_k=1 calls (not both candidates)");

    let off_out = engine.execute_tool(&auth, "memtrace_recall", &json!({
        "query": "REINFORCE77", "space_ids": [sid.to_string()], "channels": ["bm25"], "top_k": 1, "explain": true, "access_reinforcement": false
    })).await.unwrap();
    assert_eq!(off_out["results"][0]["access_multiplier"], json!(1.0));
    let total_cnt_off: i64 = engine.db().read(move |conn| {
        let n: i64 = conn.query_row(
            "SELECT COALESCE(SUM(access_count),0) FROM memory_access_stats WHERE space_id=?1 AND item_kind='episodic' AND item_id IN (SELECT episode_id FROM episodes WHERE content_json LIKE '%REINFORCE77%')",
            rusqlite::params![sid.to_string()], |r| r.get(0),
        )?;
        Ok(n)
    }).await.unwrap();
    assert_eq!(total_cnt_off, 6, "access_reinforcement=false neither boosts nor increments counters");
}

