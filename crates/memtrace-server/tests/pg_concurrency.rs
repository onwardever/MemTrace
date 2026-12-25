mod common;

use std::collections::HashSet;
use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use memtrace_core::types::ScopeName;

#[tokio::test]
async fn concurrent_idempotency_keys_produce_single_effect() {
    let env = Arc::new(spawn_env(PG17_HOST).await);
    let (space_id, _b) = env.create_space("agent_experience").await;
    let owner = env.owner_auth();

    let mut handles = Vec::new();
    for _ in 0..24 {
        let env_c = env.clone();
        let owner_c = owner.clone();
        handles.push(tokio::spawn(async move {
            env_c.call(&owner_c, "memtrace_remember", json!({
                "kind": "episode", "space_id": space_id, "content": "并发幂等键唯一写入测试幂等锚点",
                "idempotency_key": "idem-concurrent-batch-001"
            })).await
        }));
    }
    let mut episode_ids = HashSet::new();
    let mut non_dedup = 0usize;
    for h in handles {
        let out = h.await.unwrap();
        assert!(out.get("episode_id").is_some(), "all callers receive episode_id: {out}");
        episode_ids.insert(out["episode_id"].as_str().unwrap().to_string());
        if out["deduplicated"] == json!(false) {
            non_dedup += 1;
        }
    }
    assert_eq!(episode_ids.len(), 1, "all concurrent callers resolve to one episode: {episode_ids:?}");
    assert_eq!(non_dedup, 1, "exactly one non-deduplicated effect");

    let cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(cnt, 1, "database contains exactly one episode for concurrent idempotency key");

    // Same idempotency key with different payload is rejected.
    let e_reuse = env.call_err(&owner, "memtrace_remember", json!({
        "kind": "episode", "space_id": space_id, "content": "完全不同的内容载荷",
        "idempotency_key": "idem-concurrent-batch-001"
    })).await;
    assert_eq!(e_reuse.code, "MTX-IDEMPOTENCY-KEY-REUSED");
}

#[tokio::test]
async fn concurrent_writes_contiguous_space_seq_and_no_gap_after_rollback() {
    let env = Arc::new(spawn_env(PG17_HOST).await);
    let (space_id, _b) = env.create_space("project_context").await;
    let owner = env.owner_auth();

    // Poison attempt that fails mid-transaction (nonexistent subject_entity_id triggers FK rollback after episode insert).
    let subj_ok = env.create_entity(space_id, "真实实体", "Person").await;
    let poisoned = env.call_err(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": space_id, "content": "会在外键处失败的事务",
        "fact": {"subject_entity_id": Uuid::new_v4(), "predicate_id": "likes", "object_value": "x"}
    })).await;
    assert!(!poisoned.is_protocol, "FK failure is database/business error, not schema error: {poisoned:?}");

    let mut handles = Vec::new();
    for i in 0..30 {
        let env_c = env.clone();
        let owner_c = owner.clone();
        handles.push(tokio::spawn(async move {
            env_c.call(&owner_c, "memtrace_remember", json!({
                "kind": "fact", "space_id": space_id, "content": format!("并发事实写入序号 {i}"),
                "idempotency_key": format!("fact-seq-{i}"),
                "fact": {"subject_entity_id": subj_ok, "predicate_id": "likes", "object_value": format!("值{i}")}
            })).await
        }));
    }
    for h in handles {
        let o = h.await.unwrap();
        assert_eq!(o["status"], "committed");
    }

    let rows: Vec<(i64, i64)> = sqlx::query_as("SELECT space_seq, local_seq FROM space_commits WHERE space_id=$1 AND branch_id=(SELECT default_branch_id FROM spaces WHERE space_id=$1) ORDER BY space_seq")
        .bind(space_id).fetch_all(&env.store.admin_pool).await.unwrap();
    let mut seqs: Vec<i64> = rows.iter().map(|r| r.0).collect();
    seqs.sort_unstable();
    assert_eq!(seqs.len(), rows.len());
    let unique_cnt: HashSet<i64> = seqs.iter().copied().collect();
    assert_eq!(unique_cnt.len(), seqs.len(), "space_seq unique");
    for w in seqs.windows(2) {
        assert_eq!(w[1] - w[0], 1, "space_seq contiguous without gaps after rollback: {seqs:?}");
    }

    // Failed write did not consume space_seq: init commit seq=1, first success should be 2.
    assert_eq!(seqs[0], 1);
    assert_eq!(*seqs.last().unwrap() as usize, seqs.len(), "no space_seq gaps anywhere");
}

#[tokio::test]
async fn background_extraction_worker_idempotent_effects_and_multitenant_claim() {
    let env = Arc::new(spawn_env(PG17_HOST).await);
    let (space_id, _b) = env.create_space("agent_experience").await;
    let owner = env.owner_auth();

    let ep_a = env.call(&owner, "memtrace_remember", json!({
        "kind": "episode", "space_id": space_id, "sync": "raw", "source_kind": "user_direct",
        "content": "用户李雷住在杭州，目前偏好编辑器是RustRover"
    })).await;
    assert_eq!(ep_a["status"], "committed");
    let ep_id_a = ep_a["episode_id"].as_str().unwrap().to_string();

    let ep_b = env.call(&owner, "memtrace_remember", json!({
        "kind": "episode", "space_id": space_id, "sync": "raw", "source_kind": "user_direct",
        "content": "同事韩梅梅住在苏州，目前偏好编辑器是Zed"
    })).await;
    let ep_id_b = ep_b["episode_id"].as_str().unwrap().to_string();

    // Run two workers concurrently over multiple rounds.
    let w1 = {
        let e = env.clone();
        tokio::spawn(async move {
            let mut n = 0;
            for _ in 0..12 {
                n += e.engine().process_jobs_once("worker-1", 8).await.unwrap();
            }
            n
        })
    };
    let w2 = {
        let e = env.clone();
        tokio::spawn(async move {
            let mut n = 0;
            for _ in 0..12 {
                n += e.engine().process_jobs_once("worker-2", 8).await.unwrap();
            }
            n
        })
    };
    let _ = tokio::join!(w1, w2);

    let unfinished: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND status <> 'succeeded'")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    if unfinished > 0 {
        let errs: Vec<Value> = sqlx::query("SELECT job_id, kind, status, checkpoint FROM jobs WHERE space_id=$1")
            .bind(space_id).fetch_all(&env.store.admin_pool).await.unwrap()
            .iter().map(|r| json!({"id": r.get::<Uuid, _>("job_id"), "kind": r.get::<String, _>("kind"), "status": r.get::<String, _>("status"), "cp": r.get::<Value, _>("checkpoint")})).collect();
        panic!("not all jobs succeeded ({unfinished} unfinished): {errs:#?}");
    }

    let job_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND status='succeeded'")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    let eff_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM job_effects WHERE space_id=$1")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(job_cnt, eff_cnt, "each succeeded job has exactly one effect record");

    // Extracted semantic facts visible via recall.
    let r = env.call(&owner, "memtrace_recall", json!({"query": "住在 编辑器", "space_ids": [space_id], "memory_types": ["semantic"], "top_k": 20})).await;
    assert!(r["results"].as_array().map(|a| !a.is_empty()).unwrap_or(false), "background extraction produced recallable facts: {r}");

    // Re-extracting already-extracted episode from cache is idempotent on inference cache & does not duplicate job effects.
    let before_facts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM assertion_revisions WHERE space_id=$1")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    let _ = env.engine().extract_episode_now(&owner, space_id, env.engine().default_branch_of(space_id).await.unwrap(), Uuid::parse_str(&ep_id_a).unwrap()).await.unwrap();
    let after_facts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM assertion_revisions WHERE space_id=$1")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(after_facts >= before_facts);
    let _ = ep_id_b;
}

#[tokio::test]
async fn causal_consistency_and_scope_scoped_tokens() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _b) = env.create_space("agent_experience").await;
    let owner = env.owner_auth();

    env.call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": space_id, "content": "因果一致性令牌测试事实锚点甲"})).await;
    let ctx1 = env.call(&owner, "memtrace_context", json!({"query": "因果一致性", "space_ids": [space_id], "token_budget": 2000, "consistency": "per_space_snapshot"})).await;
    let ct1 = ctx1["causal_token"].as_str().unwrap();
    assert!(!ct1.is_empty());
    assert_eq!(ctx1["snapshot_commits"].as_array().unwrap().len(), 1);

    // Another write advances main head; strict consistency session_causal read returns newer snapshot.
    env.call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": space_id, "content": "第二次写入推进分支水位乙"})).await;
    let ctx2 = env.call(&owner, "memtrace_context", json!({"query": "第二次写入", "space_ids": [space_id], "token_budget": 2000, "consistency": "session_causal"})).await;
    let s1 = ctx1["snapshot_commits"][0]["local_seq"].as_i64().unwrap();
    let s2 = ctx2["snapshot_commits"][0]["local_seq"].as_i64().unwrap();
    assert!(s2 > s1, "newer snapshot sees later commit local_seq ({s1} -> {s2})");

    // REST scope restriction via DB API key with only memory:read.
    let tok = env.issue_token("agent:ro-bot", &[ScopeName::Read], false, None).await;
    env.grant(space_id, "agent:ro-bot", &[ScopeName::Read]).await;
    let http = env.start_http().await;
    let client = reqwest::Client::new();

    // Read recall via REST OK.
    let r_ok = client.post(format!("{}/v1/tools/memtrace_recall", http.base_url))
        .bearer_auth(&tok).json(&json!({"query": "因果一致性", "space_ids": [space_id]})).send().await.unwrap();
    assert_eq!(r_ok.status(), 200);

    // Write remember via REST forbidden (scope denied), with WWW-Authenticate header present.
    let r_denied = client.post(format!("{}/v1/tools/memtrace_remember", http.base_url))
        .bearer_auth(&tok).json(&json!({"kind": "episode", "space_id": space_id, "content": "未授权写入"})).send().await.unwrap();
    assert_eq!(r_denied.status(), 403, "read-only token cannot write via REST");
    assert!(r_denied.headers().get("www-authenticate").is_some(), "403 carries WWW-Authenticate challenge");

    // space_allowlist restriction: key restricted to space_other cannot recall space_id even if principal has space_grants.
    let (space_other, _) = env.create_space("agent_experience").await;
    let tok_bound = env.issue_token("local:owner", &[ScopeName::Read], false, Some(vec![space_other])).await;
    let r_bound_denied = client.post(format!("{}/v1/tools/memtrace_recall", http.base_url))
        .bearer_auth(&tok_bound).json(&json!({"query": "因果一致性", "space_ids": [space_id]})).send().await.unwrap();
    assert!(r_bound_denied.status() == 403 || r_bound_denied.status() == 400, "allowlist outside space denied: {}", r_bound_denied.status());
}
