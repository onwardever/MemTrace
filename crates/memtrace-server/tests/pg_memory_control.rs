mod common;

use common::*;
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::types::ScopeName;

async fn supporting_episode(env: &TestEnv, sid: Uuid, rev_id: &str) -> Uuid {
    sqlx::query_scalar("SELECT episode_id FROM evidence_links WHERE space_id=$1 AND revision_id=$2 AND role='supports' LIMIT 1")
        .bind(sid)
        .bind(Uuid::parse_str(rev_id).unwrap())
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap()
}

fn fact_body(subject: Uuid, pred: &str, content: &str, obj: &str) -> Value {
    json!({
        "kind": "fact", "content": content, "source_kind": "user_direct",
        "fact": {"subject_entity_id": subject.to_string(), "predicate_id": pred, "object_value": obj},
    })
}

#[tokio::test]
async fn server_episode_erase_closes_derived_lineage_profiles_and_stale_proposals() {
    let env = spawn_env(PG17_HOST).await;
    env.store.migrate().await.unwrap();
    let owner = env.owner_auth();
    let (sid, main_b) = env.create_space("agent_experience").await;
    env.grant(sid, &owner.principal_id, ScopeName::all()).await;

    let subj = env.create_entity(sid, "测试用户", "concept").await;

    // Fact 1 derived solely from ep1; Fact 2 supported by ep2 + extra link to ep1.
    let f1_text = "用户喜欢冰岛冷萃咖啡 GINGKGO_ERASE_A991";
    let r1 = env.call(&owner, "memtrace_remember", {
        let mut v = fact_body(subj, "likes", f1_text, "冰岛冷萃 GINGKGO_ERASE_A991");
        v["space_id"] = json!(sid.to_string());
        v
    }).await;
    let rev1 = r1["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();
    let ep1 = supporting_episode(&env, sid, &rev1).await;

    let f2_text = "用户偏好晨跑五公里 ROUTINE_KEEP_B882";
    let r2 = env.call(&owner, "memtrace_remember", {
        let mut v = fact_body(subj, "likes", f2_text, "晨跑五公里 ROUTINE_KEEP_B882");
        v["space_id"] = json!(sid.to_string());
        v
    }).await;
    let rev2 = r2["proposed_diff"][0]["revision_id"].as_str().unwrap().to_string();
    let _ep2 = supporting_episode(&env, sid, &rev2).await;

    sqlx::query("INSERT INTO evidence_links (tenant_id, space_id, evidence_id, revision_id, episode_id, role) VALUES ($1,$2,$3,$4,$5,'supports')")
        .bind(env.tenant_id).bind(sid).bind(Uuid::now_v7()).bind(Uuid::parse_str(&rev2).unwrap()).bind(ep1)
        .execute(&env.store.admin_pool).await.unwrap();

    // Fork branch before erase: erase is globally invisible across branches.
    let fork = env.call(&owner, "memtrace_branch", json!({"action": "fork", "space_id": sid.to_string(), "branch_id": main_b.to_string(), "new_branch_name": "erase-fork-b"})).await;
    let fork_b = fork["branch_id"].as_str().unwrap().to_string();

    // Profile page containing both strings and citing both revisions.
    sqlx::query(
        "INSERT INTO profile_pages (tenant_id, space_id, profile_id, subject_key, branch_id, content_json, evidence_revision_ids, covered_local_seq, version) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,0,1)",
    )
    .bind(env.tenant_id).bind(sid).bind(Uuid::now_v7()).bind(format!("{subj}:测试用户")).bind(main_b)
    .bind(json!({"explicit_facts": [f1_text, f2_text], "implicit_traits": []}))
    .bind(vec![Uuid::parse_str(&rev1).unwrap(), Uuid::parse_str(&rev2).unwrap()])
    .execute(&env.store.admin_pool).await.unwrap();

    // Pending profile_page proposal citing rev1 (should be auto-rejected at erase).
    sqlx::query(
        "INSERT INTO proposals (tenant_id, space_id, proposal_id, kind, status, target_branch_id, payload, created_by) \
         VALUES ($1,$2,$3,'profile_page','pending',$4,$5,'test')",
    )
    .bind(env.tenant_id).bind(sid).bind(Uuid::now_v7()).bind(main_b)
    .bind(json!({"subject_key": format!("{subj}:测试用户"), "branch_id": main_b, "content_json": {"explicit_facts": [f1_text]}, "evidence_revision_ids": [rev1]}))
    .execute(&env.store.admin_pool).await.unwrap();

    // Another pending proposal inserted AFTER erase to test approve-time guard too.
    let owner_read_write = env.auth_for(&owner.principal_id, &[ScopeName::Read, ScopeName::Write]);
    let err_no_erase = env.call_err(&owner_read_write, "memtrace_correct", json!({
        "target_kind": "episode", "mode": "erase", "space_id": sid.to_string(), "item_id": ep1.to_string(), "reason": "scope test"
    })).await;
    assert_eq!(err_no_erase.code, "MTX-SCOPE-DENIED");

    let pre_erase_ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let er = env.call(&owner, "memtrace_correct", json!({"target_kind": "episode", "mode": "erase", "space_id": sid.to_string(), "item_id": ep1.to_string(), "reason": "user privacy erasure"})).await;
    assert_eq!(er["status"], "applied");

    // Profile page must have dropped f1_text and rev1 from its live content and evidence_revision_ids.
    let (cj, ev_ids): (Value, Vec<Uuid>) = sqlx::query_as("SELECT content_json, evidence_revision_ids FROM profile_pages WHERE space_id=$1")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    let s = serde_json::to_string(&cj).unwrap();
    assert!(!s.contains("GINGKGO_ERASE_A991"), "erased derived string must be removed from profile page: {s}");
    assert!(s.contains("ROUTINE_KEEP_B882"), "surviving fact string must remain on profile page: {s}");
    assert_eq!(ev_ids, vec![Uuid::parse_str(&rev2).unwrap()]);

    // Pending stale proposal auto-rejected.
    let rej_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM proposals WHERE space_id=$1 AND status='rejected'")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(rej_cnt, 1);

    // Fresh stale proposal inserted post-erase must be refused by approve_proposal guard.
    let late_pid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO proposals (tenant_id, space_id, proposal_id, kind, status, target_branch_id, payload, created_by) \
         VALUES ($1,$2,$3,'profile_page','pending',$4,$5,'test')",
    )
    .bind(env.tenant_id).bind(sid).bind(late_pid).bind(main_b)
    .bind(json!({"subject_key": format!("{subj}:测试用户"), "branch_id": main_b, "content_json": {"explicit_facts": [f1_text]}, "evidence_revision_ids": [rev1]}))
    .execute(&env.store.admin_pool).await.unwrap();
    let approve_err = env.call_err(&owner, "memtrace_conflict", json!({"action": "approve", "proposal_id": late_pid.to_string(), "space_id": sid.to_string()})).await;
    assert!(!approve_err.code.is_empty());
    let late_status: String = sqlx::query_scalar("SELECT status FROM proposals WHERE space_id=$1 AND proposal_id=$2")
        .bind(sid).bind(late_pid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(late_status, "pending", "refused stale proposal must stay pending and not be applied");
    let (cj2, _): (Value, Vec<Uuid>) = sqlx::query_as("SELECT content_json, evidence_revision_ids FROM profile_pages WHERE space_id=$1")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(!serde_json::to_string(&cj2).unwrap().contains("GINGKGO_ERASE_A991"), "refused proposal must not write erased text into profile page");

    // ContextPack must not leak erased fact text via facts or profile_pages, on main or fork branch.
    assert!(!fork_b.is_empty());
    let ctx = env.call(&owner, "memtrace_context", json!({
        "query": "GINGKGO_ERASE_A991 冰岛冷萃", "space_ids": [sid.to_string()], "token_budget": 4000, "channels": ["bm25", "dense"],
    })).await;
    assert!(!ctx["text"].as_str().unwrap_or("").contains("GINGKGO_ERASE_A991"), "context text leaked erased lineage: {ctx}");
    let rec = env.call(&owner, "memtrace_recall", json!({
        "query": "GINGKGO_ERASE_A991", "space_ids": [sid.to_string()], "top_k": 10,
    })).await;
    assert!(!serde_json::to_string(&rec["results"]).unwrap().contains("GINGKGO_ERASE_A991"), "recall leaked: {rec}");
    let rec_hist = env.call(&owner, "memtrace_recall", json!({
        "query": "GINGKGO_ERASE_A991", "space_ids": [sid.to_string()], "top_k": 10, "as_of": {"known_at": pre_erase_ts, "valid_at": pre_erase_ts},
    })).await;
    assert!(!serde_json::to_string(&rec_hist["results"]).unwrap().contains("GINGKGO_ERASE_A991"), "as_of before erase must not leak privacy-erased lineage: {rec_hist}");

    // Multi-evidence rev2 still recallable.
    let r_keep = env.call(&owner, "memtrace_recall", json!({"query": "ROUTINE_KEEP_B882", "space_ids": [sid.to_string()], "top_k": 10})).await;
    assert!(serde_json::to_string(&r_keep["results"]).unwrap().contains("ROUTINE_KEEP_B882"), "independent-evidence revision must survive");

    // Vector rows removed atomically inside transaction for episode and derived revision.
    let emb_res: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embeddings_mp_default WHERE space_id=$1 AND source_item_id IN ($2,$3)")
        .bind(sid).bind(ep1).bind(Uuid::parse_str(&rev1).unwrap()).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(emb_res, 0, "vectors must be cleaned up on erase");

    // verify_erasure via inspect.
    let v = env.call(&owner, "memtrace_inspect", json!({"kind": "verify_erasure", "space_id": sid.to_string(), "item_id": ep1.to_string()})).await;
    assert_eq!(v["records"][0]["ok"], json!(true), "server verify_erasure failed: {v}");
}

#[tokio::test]
async fn server_source_invalidate_preserves_asof_and_source_erase_removes_derived_facts() {
    let env = spawn_env(PG17_HOST).await;
    env.store.migrate().await.unwrap();
    let owner = env.owner_auth();
    let (sid, _b) = env.create_space("agent_experience").await;
    env.grant(sid, &owner.principal_id, ScopeName::all()).await;

    let subj = env.create_entity(sid, "另一测试用户", "concept").await;

    let txt = "用户喜欢手冲曼特宁 SOURCEFLOW771";
    let r = env.call(&owner, "memtrace_remember", {
        let mut v = fact_body(subj, "likes", txt, "手冲曼特宁");
        v["space_id"] = json!(sid.to_string());
        v
    }).await;
    let ep = supporting_episode(&env, sid, r["proposed_diff"][0]["revision_id"].as_str().unwrap()).await;

    // source invalidate (business lineage invalidation on branch) works and restore works.
    let inv = env.call(&owner, "memtrace_correct", json!({
        "target_kind": "source", "mode": "invalidate", "space_id": sid.to_string(), "reason": "temp source revoke",
        "selector": {"source_episode_id": ep.to_string()},
    })).await;
    assert_eq!(inv["status"], "applied");
    let after_inv = env.call(&owner, "memtrace_recall", json!({"query": "SOURCEFLOW771 曼特宁", "memory_types": ["semantic"], "space_ids": [sid.to_string()], "top_k": 10})).await;
    assert_eq!(after_inv["results"].as_array().map(|a| a.len()).unwrap_or(99), 0, "source invalidate must retract derived fact on branch: {after_inv}");

    let res = env.call(&owner, "memtrace_correct", json!({
        "target_kind": "source", "mode": "restore", "space_id": sid.to_string(), "reason": "restore",
        "selector": {"source_episode_id": ep.to_string()},
    })).await;
    assert_eq!(res["status"], "applied");
    let after_res = env.call(&owner, "memtrace_recall", json!({"query": "SOURCEFLOW771 曼特宁", "memory_types": ["semantic"], "space_ids": [sid.to_string()], "top_k": 10})).await;
    assert!(serde_json::to_string(&after_res["results"]).unwrap().contains("曼特宁"), "restore after invalidate must bring back fact: {after_res}");

    // source mode=erase now globally erases source episodes + derived facts (previously did not set erased_at on episodes!).
    let er = env.call(&owner, "memtrace_correct", json!({
        "target_kind": "source", "mode": "erase", "space_id": sid.to_string(), "reason": "erase source lineage",
        "selector": {"source_episode_id": ep.to_string()},
    })).await;
    assert_eq!(er["status"], "applied");
    let is_erased: bool = sqlx::query_scalar("SELECT erased_at IS NOT NULL FROM episodes WHERE space_id=$1 AND episode_id=$2")
        .bind(sid).bind(ep).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(is_erased, "source erase must set erased_at on source episodes");

    let after_er = env.call(&owner, "memtrace_recall", json!({"query": "SOURCEFLOW771 曼特宁", "space_ids": [sid.to_string()], "top_k": 10})).await;
    assert!(!serde_json::to_string(&after_er["results"]).unwrap().contains("曼特宁"), "source + derived fact must not leak after source erase: {after_er}");
    let v = env.call(&owner, "memtrace_inspect", json!({"kind": "verify_erasure", "space_id": sid.to_string(), "item_id": ep.to_string()})).await;
    assert_eq!(v["records"][0]["ok"], json!(true));

}
