mod common;

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use common::*;
use memtrace_core::types::ScopeName;

fn recall_revision_ids(out: &Value) -> Vec<String> {
    out["results"]
        .as_array()
        .map(|a| a.iter().filter_map(|i| i["revision_id"].as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

async fn add_alias(env: &TestEnv, sid: Uuid, eid: Uuid, alias: &str) {
    sqlx::query("INSERT INTO entity_aliases (tenant_id, space_id, entity_id, normalized_alias) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING")
        .bind(env.tenant_id)
        .bind(sid)
        .bind(eid)
        .bind(alias.to_lowercase())
        .execute(&env.store.admin_pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn server_graph_alias_bfs_reversible_merge_candidates_and_security() {
    let env = spawn_env(PG17_HOST).await;
    env.store.migrate().await.unwrap();
    let owner = env.owner_auth();
    let (sid, _mb) = env.create_space("project_context").await;
    env.grant(sid, &owner.principal_id, ScopeName::all()).await;

    let e1 = env.create_entity(sid, "林星桥", "Person").await;
    let e2 = env.create_entity(sid, "星桥实验室", "Organization").await;
    let ec = env.create_entity(sid, "外部协作者丙", "Person").await;
    let echild = env.create_entity(sid, "阿桥旧号", "Person").await;
    add_alias(&env, sid, e1, "阿桥").await;
    add_alias(&env, sid, echild, "桥仔旧号").await;

    let fa = env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "用户喜欢手冲咖啡", "source_kind": "user_direct",
        "fact": {"subject_entity_id": e1.to_string(), "predicate_id": "likes", "object_value": "手冲咖啡 PGLIKESAA1"}
    })).await;
    let fa_rev = fa["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();

    let fb = env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "星桥实验室关联人物", "source_kind": "user_direct",
        "fact": {"subject_entity_id": e2.to_string(), "object_entity_id": e1.to_string(), "predicate_id": "uses_language"}
    })).await;
    let fb_rev = fb["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();

    let fc = env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "外部协作者丙与星桥实验室合作", "source_kind": "user_direct",
        "fact": {"subject_entity_id": ec.to_string(), "object_entity_id": e2.to_string(), "predicate_id": "uses_language"}
    })).await;
    let fc_rev = fc["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();

    let fd = env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "阿桥旧号的独立记录", "source_kind": "user_direct",
        "fact": {"subject_entity_id": echild.to_string(), "predicate_id": "likes", "object_value": "旧号燕麦奶 PGOLDACC7"}
    })).await;
    let fd_rev = fd["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();

    let g = env.call(&owner, "memtrace_recall", json!({
        "query": "阿桥", "space_ids": [sid.to_string()], "channels": ["graph"], "top_k": 50
    })).await;
    let gids = recall_revision_ids(&g);
    assert!(gids.contains(&fa_rev), "alias seed matches canonical entity fact: {g}");
    assert!(gids.contains(&fb_rev), "1-hop object link expanded");
    assert!(gids.contains(&fc_rev), "2-hop object link expanded: {g}");

    // Merge echild into e1 -> facts of echild reachable from canonical e1 via graph; alias redirect works.
    env.call(&owner, "memtrace_correct", json!({
        "target_kind": "entity", "mode": "merge", "item_id": echild.to_string(), "target_entity_id": e1.to_string(),
        "reason": "同一人的旧号", "space_id": sid.to_string()
    })).await;

    let g_after = env.call(&owner, "memtrace_recall", json!({
        "query": "林星桥", "space_ids": [sid.to_string()], "channels": ["graph"], "top_k": 50
    })).await;
    assert!(recall_revision_ids(&g_after).contains(&fd_rev), "merged child fact reachable from canonical root");

    let g_old_alias = env.call(&owner, "memtrace_recall", json!({
        "query": "桥仔旧号", "space_ids": [sid.to_string()], "channels": ["graph"], "top_k": 50
    })).await;
    assert!(recall_revision_ids(&g_old_alias).contains(&fa_rev), "alias on merged entity resolves to root");

    let im = env.call(&owner, "memtrace_inspect", json!({
        "kind": "entity_merges", "space_id": sid.to_string(), "item_id": echild.to_string()
    })).await;
    assert!(im["records"].as_array().unwrap().iter().any(|r| r["status"] == json!("applied")));

    let del_err = sqlx::query("DELETE FROM entity_merges WHERE space_id=$1")
        .bind(sid).execute(&env.store.admin_pool).await;
    assert!(del_err.is_err(), "entity_merges DELETE blocked by trigger even for admin connection");
    let upd_err = sqlx::query("UPDATE entity_merges SET status='reverted' WHERE space_id=$1 AND status='reverted'")
        .bind(sid).execute(&env.store.admin_pool).await;
    let _ = upd_err;

    // Unmerge restores.
    env.call(&owner, "memtrace_correct", json!({
        "target_kind": "entity", "mode": "unmerge", "item_id": echild.to_string(), "reason": "撤销合并", "space_id": sid.to_string()
    })).await;
    let g_unmerge = env.call(&owner, "memtrace_recall", json!({
        "query": "林星桥", "space_ids": [sid.to_string()], "channels": ["graph"], "top_k": 50
    })).await;
    assert!(!recall_revision_ids(&g_unmerge).contains(&fd_rev), "unmerge removes graph merge propagation");

    // Scope & schema guards.
    let reader_p = "user:reader-c-policy";
    env.grant(sid, reader_p, &[ScopeName::Read]).await;
    let reader = env.auth_for(reader_p, &[ScopeName::Read]);
    let err = env.call_err(&reader, "memtrace_correct", json!({
        "target_kind": "entity", "mode": "merge", "item_id": echild.to_string(), "target_entity_id": e1.to_string(), "reason": "x", "space_id": sid.to_string()
    })).await;
    assert!(err.code.contains("SCOPE") || err.code.contains("GRANT"), "read-only principal cannot merge entities: {}", err.code);
    let err2 = env.call_err(&owner, "memtrace_correct", json!({
        "target_kind": "assertion", "mode": "merge", "item_id": fa_rev, "target_entity_id": e1.to_string(), "reason": "x"
    })).await;
    assert!(err2.is_protocol, "schema must reject merge mode on assertion target_kind");

    // RLS and table privileges for 0009 tables.
    let sec_rows = sqlx::query(
        "SELECT c.relname, c.relrowsecurity, c.relforcerowsecurity, \
         has_table_privilege('memtrace_app', c.oid, 'DELETE') AS app_can_del \
         FROM pg_class c WHERE c.relnamespace='public'::regnamespace AND c.relname IN ('entity_merges', 'memory_access_stats') ORDER BY c.relname",
    ).fetch_all(&env.store.admin_pool).await.unwrap();
    assert_eq!(sec_rows.len(), 2);
    for r in sec_rows {
        assert!(r.get::<bool, _>("relrowsecurity") && r.get::<bool, _>("relforcerowsecurity"));
        assert!(!r.get::<bool, _>("app_can_del"), "memtrace_app must not have DELETE on {} (RLS/immutability)", r.get::<String, _>("relname"));
    }

    // Merge candidates: dry_run vs propose vs apply, and jobs worker execution.
    let da = env.create_entity(sid, "重名候选甲", "Person").await;
    let db2 = env.create_entity(sid, "另一个名字", "Person").await;
    sqlx::query("UPDATE entities SET created_at=$1 WHERE space_id=$2 AND entity_id=$3")
        .bind(Utc::now() - Duration::hours(5)).bind(sid).bind(da).execute(&env.store.admin_pool).await.unwrap();
    sqlx::query("UPDATE entities SET created_at=$1 WHERE space_id=$2 AND entity_id=$3")
        .bind(Utc::now() - Duration::hours(1)).bind(sid).bind(db2).execute(&env.store.admin_pool).await.unwrap();
    add_alias(&env, sid, da, "重名候选共同别名").await;
    add_alias(&env, sid, db2, "重名候选共同别名").await;

    let dry = env.call(&owner, "memtrace_consolidate", json!({
        "target": "space", "mode": "dry_run", "space_id": sid.to_string(), "kinds": ["entity_merges"]
    })).await;
    assert!(dry["summary"]["entity_merge_candidates"].as_u64().unwrap_or(0) >= 1, "dry run counts candidates: {dry}");

    let prop = env.call(&owner, "memtrace_consolidate", json!({
        "target": "space", "mode": "propose", "space_id": sid.to_string(), "kinds": ["entity_merges"]
    })).await;
    assert!(prop["summary"]["entity_merge_candidates_proposed"].as_u64().unwrap_or(0) >= 1);

    let mi_db2: Option<Uuid> = sqlx::query_scalar("SELECT merged_into_entity_id FROM entities WHERE space_id=$1 AND entity_id=$2")
        .bind(sid).bind(db2).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(mi_db2.is_none(), "proposed merge never auto-applies");

    // Jobs worker path for entity_merge_candidates and retention_sweep.
    sqlx::query("INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) VALUES ($1, $2, $3, 'entity_merge_candidates', $4, $5, 3)")
        .bind(env.tenant_id).bind(sid).bind(Uuid::now_v7()).bind(format!("test-emc-{}", Uuid::now_v7().simple()))
        .bind(json!({"space_id": sid.to_string()})).execute(&env.store.admin_pool).await.unwrap();
    sqlx::query("INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) VALUES ($1, $2, $3, 'retention_sweep', $4, $5, 3)")
        .bind(env.tenant_id).bind(sid).bind(Uuid::now_v7()).bind(format!("test-rts-{}", Uuid::now_v7().simple()))
        .bind(json!({"space_id": sid.to_string()})).execute(&env.store.admin_pool).await.unwrap();
    env.run_worker().await;
    let failed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND kind IN ('entity_merge_candidates','retention_sweep') AND status <> 'succeeded'")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(failed, 0, "both background governance jobs succeed via worker");
}

#[tokio::test]
async fn server_retention_sensitivity_and_access_reinforcement() {
    let env = spawn_env(PG17_HOST).await;
    env.store.migrate().await.unwrap();
    let owner = env.owner_auth();
    let (sid, _mb) = env.create_space("project_context").await;
    env.grant(sid, &owner.principal_id, ScopeName::all()).await;

    let past = (Utc::now() - Duration::hours(1)).to_rfc3339();
    let future = (Utc::now() + Duration::hours(1)).to_rfc3339();

    env.call(&owner, "memtrace_remember", json!({
        "kind": "episode", "space_id": sid.to_string(), "content": "有效保留记录 RETFUTUREAA11", "source_kind": "user_direct",
        "retention_until": future, "sensitivity": "public"
    })).await;
    env.call(&owner, "memtrace_remember", json!({
        "kind": "episode", "space_id": sid.to_string(), "content": "已到期保留记录 RETPASTBB22", "source_kind": "user_direct",
        "retention_until": past, "sensitivity": "public"
    })).await;
    env.call(&owner, "memtrace_remember", json!({
        "kind": "episode", "space_id": sid.to_string(), "content": "敏感隐私内容 SENSPIICC33", "source_kind": "user_direct",
        "sensitivity": "pii"
    })).await;

    let subj = env.create_entity(sid, "事实主体戊", "Person").await;
    env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "秘密事实 FACTPIIDD44", "source_kind": "user_direct",
        "sensitivity": "pii",
        "fact": {"subject_entity_id": subj.to_string(), "predicate_id": "likes", "object_value": "秘密事实 FACTPIIDD44"}
    })).await;
    env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": sid.to_string(), "content": "过期事实 FACTRETEE55", "source_kind": "user_direct",
        "sensitivity": "internal", "retention_until": past,
        "fact": {"subject_entity_id": subj.to_string(), "predicate_id": "likes", "object_value": "过期事实 FACTRETEE55"}
    })).await;

    let recall = |q: &str, extra: Value| {
        let mut b = json!({"query": q, "space_ids": [sid.to_string()], "channels": ["bm25"], "top_k": 20});
        b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        b
    };

    let r_def = env.call(&owner, "memtrace_recall", recall("RETPASTBB22", json!({"memory_types": ["episodic"]}))).await;
    assert!(r_def["results"].as_array().unwrap().is_empty(), "expired episode hidden by default: {r_def}");
    let r_inc = env.call(&owner, "memtrace_recall", recall("RETPASTBB22", json!({"memory_types": ["episodic"], "include_expired": true}))).await;
    assert!(serde_json::to_string(&r_inc["results"]).unwrap().contains("RETPASTBB22"));

    let p_def = env.call(&owner, "memtrace_context", json!({
        "query": "RETPASTBB22", "token_budget": 2000, "space_ids": [sid.to_string()], "memory_types": ["episodic"]
    })).await;
    assert!(!p_def["text"].as_str().unwrap().contains("RETPASTBB22"), "context pack hides expired by default");
    let p_inc = env.call(&owner, "memtrace_context", json!({
        "query": "RETPASTBB22", "token_budget": 2000, "space_ids": [sid.to_string()], "memory_types": ["episodic"], "include_expired": true
    })).await;
    assert!(p_inc["text"].as_str().unwrap().contains("RETPASTBB22"), "context pack includes expired when requested");

    let c_low = env.call(&owner, "memtrace_recall", recall("SENSPIICC33", json!({"memory_types": ["episodic"], "max_sensitivity": "internal"}))).await;
    assert!(c_low["results"].as_array().unwrap().is_empty(), "pii episode blocked at internal clearance");
    let c_high = env.call(&owner, "memtrace_recall", recall("SENSPIICC33", json!({"memory_types": ["episodic"], "max_sensitivity": "pii"}))).await;
    assert!(serde_json::to_string(&c_high["results"]).unwrap().contains("SENSPIICC33"));

    let f_low = env.call(&owner, "memtrace_recall", recall("FACTPIIDD44", json!({"memory_types": ["semantic"], "max_sensitivity": "confidential"}))).await;
    assert!(f_low["results"].as_array().unwrap().is_empty(), "pii-derived fact blocked at confidential clearance: {f_low}");
    let f_high = env.call(&owner, "memtrace_recall", recall("FACTPIIDD44", json!({"memory_types": ["semantic"], "max_sensitivity": "pii"}))).await;
    assert!(serde_json::to_string(&f_high["results"]).unwrap().contains("FACTPIIDD44"));

    let fr_def = env.call(&owner, "memtrace_recall", recall("FACTRETEE55", json!({"memory_types": ["semantic"]}))).await;
    assert!(fr_def["results"].as_array().unwrap().is_empty(), "fact whose only supports episode expired is hidden by default");
    let fr_inc = env.call(&owner, "memtrace_recall", recall("FACTRETEE55", json!({"memory_types": ["semantic"], "include_expired": true}))).await;
    assert!(serde_json::to_string(&fr_inc["results"]).unwrap().contains("FACTRETEE55"));

    env.call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": sid.to_string(), "content": "强化样本一 REINFORCE77 咖啡偏好", "source_kind": "user_direct"})).await;
    env.call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": sid.to_string(), "content": "强化样本二 REINFORCE77 茶偏好", "source_kind": "user_direct"})).await;

    let mut last_mult = 1.0f64;
    for _ in 0..6 {
        let out = env.call(&owner, "memtrace_recall", json!({
            "query": "REINFORCE77", "space_ids": [sid.to_string()], "channels": ["bm25"], "top_k": 1, "explain": true
        })).await;
        last_mult = out["results"][0]["access_multiplier"].as_f64().unwrap_or(0.0);
    }
    assert!(last_mult > 1.0 && last_mult <= 1.06 + 1e-9, "bounded access multiplier > 1.0 after repeated selection, got {last_mult}");

    let total_cnt: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(s.access_count),0)::bigint FROM memory_access_stats s JOIN episodes e ON e.episode_id=s.item_id AND e.space_id=s.space_id WHERE s.space_id=$1 AND s.item_kind='episodic' AND e.search_body LIKE '%REINFORCE77%'",
    ).bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(total_cnt, 6, "only top-1 selected item counted per recall (6 total, not 12)");

    let off = env.call(&owner, "memtrace_recall", json!({
        "query": "REINFORCE77", "space_ids": [sid.to_string()], "channels": ["bm25"], "top_k": 1, "explain": true, "access_reinforcement": false
    })).await;
    assert_eq!(off["results"][0]["access_multiplier"], json!(1.0));
}
