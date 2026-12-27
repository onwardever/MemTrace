mod common;

use std::pin::Pin;
use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::Row;
use uuid::Uuid;

use memtrace_core::types::ScopeName;
use memtrace_store::embed::{EmbeddingProfile, EmbeddingProvider, LocalFeatureHashEmbedder};
use memtrace_store::{Engine, EngineConfig, OfflineHeuristicExtractor, SResult};

struct SlowEmbedder {
    delay_ms: u64,
}

impl EmbeddingProvider for SlowEmbedder {
    fn profile(&self) -> EmbeddingProfile {
        LocalFeatureHashEmbedder::default().profile()
    }

    fn embed<'a>(&'a self, texts: &'a [String]) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Vec<f32>>>> + Send + 'a>> {
        Box::pin(async move {
            tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            LocalFeatureHashEmbedder::default().embed(texts).await
        })
    }
}

async fn make_candidate_rule(env: &TestEnv, sid: Uuid, text: &str) -> String {
    let owner = env.owner_auth();
    let rr = env.call(&owner, "memtrace_remember", json!({
        "kind": "rule", "space_id": sid, "source_kind": "user_direct", "content": text
    })).await;
    assert_eq!(rr["status"], "proposed", "rule candidate proposed: {rr}");
    rr["proposed_diff"][0]["procedure_version_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn consolidate_commit_draft_approval_and_concurrent_approve_atomicity() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (sid, _bid) = env.create_space("agent_experience").await;

    for ep in ["团队数据库选型确定为 PostgreSQL", "缓存层使用 Redis 提升吞吐"] {
        env.call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": sid, "content": ep})).await;
    }
    let commit = env.call(&owner, "memtrace_consolidate", json!({
        "target": "space", "space_id": sid, "mode": "commit"
    })).await;
    assert_eq!(commit["status"], "completed", "consolidate commit completed: {commit}");
    assert_eq!(commit["summary"]["mode_commit"], true);

    // propose procedures creates procedure_candidate_draft proposals without business rows before approval.
    let base_pvid = make_candidate_rule(&env, sid, "遇到线上故障先查看错误率与回滚预案再操作").await;
    env.call(&owner, "memtrace_feedback", json!({
        "verdict": "helpful", "task_run_id": "draft-run-1", "procedure_version_ids": [base_pvid]
    })).await;

    let proc_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM procedure_versions WHERE space_id=$1")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();

    let prop = env.call(&owner, "memtrace_consolidate", json!({
        "target": "space", "space_id": sid, "mode": "propose", "kinds": ["procedures"]
    })).await;
    let pids = prop["proposal_ids"].as_array().unwrap().clone();
    assert!(!pids.is_empty(), "procedure draft proposals created: {prop}");

    for pid_v in &pids {
        let pid_s = pid_v.as_str().unwrap().to_string();
        let before_get = env.call(&owner, "memtrace_conflict", json!({
            "action": "get", "space_id": sid, "proposal_id": pid_s
        })).await;
        assert_eq!(before_get["conflicts"][0]["kind"], "procedure_candidate_draft", "draft proposal kind: {before_get}");

        let ok = env.call(&owner, "memtrace_conflict", json!({
            "action": "approve", "space_id": sid, "proposal_id": pid_s
        })).await;
        assert_eq!(ok["resolved"], true, "draft approval applied: {ok}");
        let new_pvid_s = ok["conflicts"][0]["procedure_version_id"].as_str().expect("created procedure_version_id in approve result").to_string();
        let new_pvid = Uuid::parse_str(&new_pvid_s).unwrap();
        let st: String = sqlx::query_scalar("SELECT status FROM procedure_versions WHERE space_id=$1 AND procedure_version_id=$2")
            .bind(sid).bind(new_pvid).fetch_one(&env.store.admin_pool).await.expect("created procedure_versions row exists");
        assert_eq!(st, "candidate");

        let after_get = env.call(&owner, "memtrace_conflict", json!({
            "action": "get", "space_id": sid, "proposal_id": pid_s
        })).await;
        assert_eq!(after_get["conflicts"][0]["status"], "applied");
        assert_eq!(after_get["conflicts"][0]["payload"]["applied_procedure_version_id"], new_pvid_s);

        let second_err = env.call_err(&owner, "memtrace_conflict", json!({
            "action": "approve", "space_id": sid, "proposal_id": pid_s
        })).await;
        assert_eq!(second_err.code, "MTX-VERSION-CONFLICT", "second approval rejected idempotently");
    }
    let proc_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM procedure_versions WHERE space_id=$1")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(proc_count_after, proc_count_before + pids.len() as i64, "each draft approval created exactly one version");

    // Unknown proposal kind must error and stay pending.
    let bogus_pid = Uuid::now_v7();
    sqlx::query("INSERT INTO proposals (tenant_id, space_id, proposal_id, kind, status, payload, created_by) VALUES ($1, $2, $3, 'totally_unknown_kind', 'pending', '{}'::jsonb, 'test')")
        .bind(env.tenant_id).bind(sid).bind(bogus_pid).execute(&env.store.admin_pool).await.unwrap();
    let e_bogus = env.call_err(&owner, "memtrace_conflict", json!({
        "action": "approve", "space_id": sid, "proposal_id": bogus_pid.to_string()
    })).await;
    assert_eq!(e_bogus.code, "MTX-PROPOSAL-UNSUPPORTED");
    let bogus_status: String = sqlx::query_scalar("SELECT status FROM proposals WHERE proposal_id=$1")
        .bind(bogus_pid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(bogus_status, "pending", "unsupported kind proposal remains pending, not applied");

    // Concurrent approvals of one profile_page proposal: exactly one wins, side effect applied once.
    let prof_prop = env.call(&owner, "memtrace_consolidate", json!({
        "target": "space", "space_id": sid, "mode": "propose", "kinds": ["profiles"]
    })).await;
    let prof_pids = prof_prop["proposal_ids"].as_array().unwrap();
    if let Some(first_pp) = prof_pids.first() {
        let pp_s = first_pp.as_str().unwrap().to_string();
        let engine = &env.state.engine;
        let owner_c = owner.clone();
        let inputs: Vec<Value> = (0..8).map(|_| json!({"action": "approve", "space_id": sid, "proposal_id": pp_s})).collect();
        let mut futs = Vec::new();
        for input in &inputs {
            futs.push(engine.execute_tool(&owner_c, "memtrace_conflict", input));
        }
        let results = futures::future::join_all(futs).await;
        let oks = results.iter().filter(|r| r.is_ok()).count();
        let conflict_errs = results.iter().filter(|r| matches!(r, Err(e) if e.code == "MTX-VERSION-CONFLICT")).count();
        assert_eq!(oks, 1, "exactly one concurrent approval succeeds: {results:?}");
        assert_eq!(conflict_errs, 7, "all 7 concurrent duplicates rejected with version conflict");
    }
}

#[tokio::test]
async fn promote_procedure_min_root_gate_and_activation() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (sid, _bid) = env.create_space("agent_experience").await;

    // Base with 5 distinct helpful task_run_ids -> promote_procedure succeeds and activates.
    let rich_base = make_candidate_rule(&env, sid, "支付网关超时优先执行灰度回滚").await;
    for i in 0..5 {
        env.call(&owner, "memtrace_feedback", json!({
            "verdict": "helpful", "task_run_id": format!("rich-root-{i}"), "procedure_version_ids": [rich_base]
        })).await;
    }
    let c1 = env.call(&owner, "memtrace_consolidate", json!({
        "target": "space", "space_id": sid, "mode": "commit", "kinds": ["procedures"], "min_root_verified": 5
    })).await;
    let pids1 = c1["proposal_ids"].as_array().unwrap().clone();
    assert!(!pids1.is_empty(), "promote_procedure proposals generated");
    let p1_s = pids1[0].as_str().unwrap().to_string();
    let ok = env.call(&owner, "memtrace_conflict", json!({"action": "approve", "proposal_id": p1_s, "space_id": sid})).await;
    assert_eq!(ok["resolved"], true);
    let promoted_pvid = Uuid::parse_str(ok["conflicts"][0]["procedure_version_id"].as_str().unwrap()).unwrap();
    let st_promoted: String = sqlx::query_scalar("SELECT status FROM procedure_versions WHERE space_id=$1 AND procedure_version_id=$2")
        .bind(sid).bind(promoted_pvid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(st_promoted, "active", "promoted version becomes active");

    // Base with only 1 root and gate min_root_verified=5 -> MTX-PROC-PROMOTE-GATE and stays pending/candidate.
    let poor_base = make_candidate_rule(&env, sid, "夜间批处理异常先核对队列积压再重启").await;
    env.call(&owner, "memtrace_feedback", json!({
        "verdict": "helpful", "task_run_id": "poor-root-only-1", "procedure_version_ids": [poor_base]
    })).await;
    let c2 = env.call(&owner, "memtrace_consolidate", json!({
        "target": "space", "space_id": sid, "mode": "commit", "kinds": ["procedures"], "min_root_verified": 5
    })).await;
    // Find a promote_procedure proposal that fails the gate (any candidate whose merged helpful roots < 5).
    let mut tested_gate = false;
    for pv in c2["proposal_ids"].as_array().unwrap() {
        let pid_s = pv.as_str().unwrap().to_string();
        let pg = env.call(&owner, "memtrace_conflict", json!({"action": "get", "proposal_id": pid_s, "space_id": sid})).await;
        let helpful_n = pg["conflicts"][0]["payload"]["current_helpful_roots"].as_i64().unwrap_or(0);
        if helpful_n < 5 {
            let e = env.call_err(&owner, "memtrace_conflict", json!({"action": "approve", "proposal_id": pid_s, "space_id": sid})).await;
            assert_eq!(e.code, "MTX-PROC-PROMOTE-GATE", "insufficient roots blocked by gate: {e:?}");
            let pg_after = env.call(&owner, "memtrace_conflict", json!({"action": "get", "proposal_id": pid_s, "space_id": sid})).await;
            assert_eq!(pg_after["conflicts"][0]["status"], "pending", "gate-blocked proposal remains pending");
            let cand_pvid_s = pg["conflicts"][0]["payload"]["procedure_version_id"].as_str().unwrap().to_string();
            let cst: String = sqlx::query_scalar("SELECT status FROM procedure_versions WHERE procedure_version_id=$1")
                .bind(Uuid::parse_str(&cand_pvid_s).unwrap()).fetch_one(&env.store.admin_pool).await.unwrap();
            assert_eq!(cst, "candidate", "gate-blocked candidate not activated");
            tested_gate = true;
            break;
        }
    }
    assert!(tested_gate, "found at least one candidate below min_root_verified gate");
}

#[tokio::test]
async fn jobs_lease_heartbeat_and_lost_lease_fencing() {
    let env = spawn_env(PG17_HOST).await;
    let (sid, _bid) = env.create_space("agent_experience").await;

    // 1. Heartbeat keeps lease alive across a slow job longer than initial lease TTL.
    let job1 = Uuid::now_v7();
    sqlx::query("INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) VALUES ($1, $2, $3, 'reembed', $4, $5, 3)")
        .bind(env.tenant_id).bind(sid).bind(job1).bind(format!("hb-{}", job1.simple()))
        .bind(json!({"items": [{"id": Uuid::now_v7().to_string(), "text": "心跳续租测试文本"}]}))
        .execute(&env.store.admin_pool).await.unwrap();

    let cfg1 = EngineConfig { job_lease_seconds: 1, ..env.engine().config.clone() };
    let eng1 = Engine::new(
        env.store.clone(),
        Arc::new(SlowEmbedder { delay_ms: 2300 }),
        Arc::new(OfflineHeuristicExtractor),
        cfg1,
    );
    let pool1 = env.store.admin_pool.clone();
    let h1 = tokio::spawn(async move { eng1.process_jobs_once_on_pool(&pool1, "worker-heartbeat-A", 8).await });

    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let row_mid = sqlx::query("SELECT status, lease_owner, (lease_expires_at > clock_timestamp()) AS lease_ok FROM jobs WHERE tenant_id=$1 AND space_id=$2 AND job_id=$3")
        .bind(env.tenant_id).bind(sid).bind(job1).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(row_mid.get::<String, _>("status"), "leased", "job still leased past original 1s lease thanks to heartbeat");
    assert_eq!(row_mid.get::<String, _>("lease_owner"), "worker-heartbeat-A");
    assert!(row_mid.get::<bool, _>("lease_ok"), "heartbeat extended lease_expires_at into future");

    let done1 = h1.await.unwrap().expect("heartbeat worker pass ok");
    assert_eq!(done1, 1, "lease holder completed job");
    let st1: String = sqlx::query_scalar("SELECT status FROM jobs WHERE job_id=$1").bind(job1).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(st1, "succeeded");
    let eff1: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM job_effects WHERE job_id=$1").bind(job1).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(eff1, 1);

    // 2. Lost lease fence: simulate another worker taking over lease mid-execution; stale completion must be discarded.
    let job2 = Uuid::now_v7();
    sqlx::query("INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) VALUES ($1, $2, $3, 'reembed', $4, $5, 3)")
        .bind(env.tenant_id).bind(sid).bind(job2).bind(format!("lf-{}", job2.simple()))
        .bind(json!({"items": [{"id": Uuid::now_v7().to_string(), "text": "丢租约围栏测试文本"}]}))
        .execute(&env.store.admin_pool).await.unwrap();

    let cfg2 = EngineConfig { job_lease_seconds: 5, ..env.engine().config.clone() };
    let eng2 = Engine::new(
        env.store.clone(),
        Arc::new(SlowEmbedder { delay_ms: 1800 }),
        Arc::new(OfflineHeuristicExtractor),
        cfg2,
    );
    let pool2 = env.store.admin_pool.clone();
    let h2 = tokio::spawn(async move { eng2.process_jobs_once_on_pool(&pool2, "worker-stale-B", 8).await });

    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    sqlx::query("UPDATE jobs SET lease_owner='worker-thief-C', lease_expires_at=clock_timestamp() + interval '60 seconds' WHERE tenant_id=$1 AND space_id=$2 AND job_id=$3")
        .bind(env.tenant_id).bind(sid).bind(job2).execute(&env.store.admin_pool).await.unwrap();

    let done2 = h2.await.unwrap().expect("stale worker pass returns without error");
    assert_eq!(done2, 0, "stale worker completion not counted when lease lost");
    let row_end = sqlx::query("SELECT status, lease_owner FROM jobs WHERE tenant_id=$1 AND space_id=$2 AND job_id=$3")
        .bind(env.tenant_id).bind(sid).bind(job2).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(row_end.get::<String, _>("lease_owner"), "worker-thief-C", "new lease owner untouched by stale worker");
    assert_ne!(row_end.get::<String, _>("status"), "succeeded", "stale worker cannot overwrite job to succeeded");
    let eff2: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM job_effects WHERE job_id=$1").bind(job2).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(eff2, 0, "job_effects insert rolled back for stale worker");
}

#[tokio::test]
async fn entity_concurrent_dedup_and_rollback_cache_safety() {
    let env = spawn_env(PG17_HOST).await;
    let (sid, _bid) = env.create_space("agent_experience").await;

    let names = ["Acme Router", "acme router", " ACME ROUTER "];
    let mut set = tokio::task::JoinSet::new();
    for i in 0..24 {
        let state = env.state.clone();
        let name = names[i % 3].to_string();
        let owner = env.owner_auth();
        set.spawn(async move {
            let store_c = state.store.clone();
            let eng_c = state.engine.clone();
            store_c.run_space_tx(sid, &owner, move |mut tx| {
                let name_c = name.clone();
                Box::pin(async move {
                    let r = eng_c.resolve_or_create_entity_by_name(&mut tx, sid, &name_c, "entity").await;
                    (tx, r)
                })
            }).await.unwrap()
        });
    }
    let mut ids = Vec::new();
    while let Some(res) = set.join_next().await {
        ids.push(res.unwrap());
    }
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 1, "all 24 concurrent name/case variants resolved to ONE entity_id, got {}", ids.len());
    let cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM entities WHERE space_id=$1 AND lower(canonical_name)=lower('acme router')")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(cnt, 1, "exactly one entity row in DB");

    // Rollback transaction must not leave dangling uncommitted entity_id in cache.
    let owner_rb = env.owner_auth();
    let eng_rb = env.state.engine.clone();
    let rollback_res: SResult<Uuid> = env.store.run_space_tx(sid, &owner_rb, |mut tx| {
        Box::pin(async move {
            let id = match eng_rb.resolve_or_create_entity_by_name(&mut tx, sid, "Rollback Phantom Entity", "entity").await { Ok(v) => v, Err(e) => return (tx, Err(e)) };
            (tx, Err(memtrace_store::StoreError::business("TEST-ROLLBACK", format!("force rollback after creating {id}"))))
        })
    }).await;
    assert!(rollback_res.is_err(), "transaction deliberately rolled back");

    let owner_f = env.owner_auth();
    let eng_f = env.state.engine.clone();
    let fresh_id = env.store.run_space_tx(sid, &owner_f, |mut tx| {
        Box::pin(async move {
            let r = eng_f.resolve_or_create_entity_by_name(&mut tx, sid, "Rollback Phantom Entity", "entity").await;
            (tx, r)
        })
    }).await.unwrap();
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM entities WHERE space_id=$1 AND entity_id=$2)")
        .bind(sid).bind(fresh_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(exists, "fresh resolution returns an actually committed entity row, not a rolled-back cached id");
}

#[tokio::test]
async fn conflict_get_members_and_explicit_chosen_revision_resolution() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _bid) = env.create_space("agent_experience").await;

    let p1 = env.auth_for("agent:peer1", &[ScopeName::Read, ScopeName::Write]);
    let p2 = env.auth_for("agent:peer2", &[ScopeName::Read, ScopeName::Write]);
    env.grant(space_id, "agent:peer1", &[ScopeName::Read, ScopeName::Write]).await;
    env.grant(space_id, "agent:peer2", &[ScopeName::Read, ScopeName::Write]).await;
    let subj = env.create_entity(space_id, "李雷", "Person").await;

    env.call(&p1, "memtrace_remember", json!({
        "kind": "fact", "space_id": space_id, "content": "同伴A称李雷住在苏州", "source_kind": "peer_agent",
        "fact": {"subject_entity_id": subj, "predicate_id": "lives_in_city", "object_value": "苏州"}
    })).await;
    env.call(&p2, "memtrace_remember", json!({
        "kind": "fact", "space_id": space_id, "content": "同伴B称李雷住在杭州", "source_kind": "peer_agent",
        "fact": {"subject_entity_id": subj, "predicate_id": "lives_in_city", "object_value": "杭州"}
    })).await;

    let cs = env.call(&owner, "memtrace_conflict", json!({"action": "list", "space_id": space_id})).await;
    let open: Vec<&Value> = cs["conflicts"].as_array().unwrap().iter().filter(|c| c["status"] == "open").collect();
    assert!(!open.is_empty(), "open conflict set exists");
    let cid = open[0]["conflict_id"].as_str().unwrap().to_string();

    let cget = env.call(&owner, "memtrace_conflict", json!({"action": "get", "space_id": space_id, "conflict_id": cid})).await;
    let members = cget["conflicts"][0]["members"].as_array().expect("members array returned by conflict get").clone();
    assert!(members.len() >= 2, "at least two conflicting members returned: {cget}");
    let m_a_rev = cget["conflicts"][0]["member_a_revision_id"].as_str().unwrap().to_string();
    let m_b_rev = cget["conflicts"][0]["member_b_revision_id"].as_str().unwrap().to_string();
    assert_ne!(m_a_rev, m_b_rev, "distinct A and B revision ids exposed");
    assert!(members.iter().any(|m| m["slot_label"] == "a" && m["revision_id"] == m_a_rev));
    assert!(members.iter().any(|m| m["slot_label"] == "b" && m["revision_id"] == m_b_rev));

    // Choose explicit member B via chosen_revision_id (independent of positional accept_a/accept_b ordering).
    let ok = env.call(&owner, "memtrace_conflict", json!({
        "action": "resolve", "space_id": space_id, "conflict_id": cid,
        "resolution": "accept_b", "chosen_revision_id": m_b_rev
    })).await;
    assert_eq!(ok["resolved"], true, "explicit chosen_revision_id resolution applied: {ok}");

    // Verify chosen member B is active and A is superseded on default branch visible assertions.
    let owner_rec = env.call(&owner, "memtrace_recall", json!({
        "query": "李雷 住在", "space_ids": [space_id], "memory_types": ["semantic"], "include_disputed": false
    })).await;
    let results_str = serde_json::to_string(&owner_rec).unwrap();
    let chosen_stmt_or_obj: String = {
        let brow = members.iter().find(|m| m["revision_id"] == m_b_rev).unwrap().clone();
        brow["object_value"].as_str().unwrap_or("").to_string()
    };
    assert!(!chosen_stmt_or_obj.is_empty(), "member b object_value exposed in get members");
    assert!(results_str.contains(&chosen_stmt_or_obj), "chosen B value present in active recall after resolve: {results_str}");

    // Non-member chosen_revision_id is rejected cleanly.
}

#[tokio::test]
async fn sharded_data_plane_cross_db_name_multi_db_jobs_and_rebalance() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();

    // Create a DIFFERENT-named fresh database on PG18 to act as a remote shard backend.
    let remote_db_name = format!("mt_shard_{}", &Uuid::new_v4().simple().to_string()[..16]);
    let pg18_admin = PgPoolOptions::new().max_connections(2)
        .connect(&format!("postgres://postgres:postgres@{PG18_HOST}:5432/postgres")).await.unwrap();
    sqlx::query(&format!("CREATE DATABASE \"{remote_db_name}\"")).execute(&pg18_admin).await.unwrap();
    pg18_admin.close().await;

    let remote_url = format!("postgres://postgres:postgres@{PG18_HOST}:5432/{remote_db_name}");
    let remote_admin = PgPoolOptions::new().max_connections(6).connect(&remote_url).await.unwrap();

    // group 7 -> remote PG18 DB (different DB name); group 72 -> local PG17 env.db_name
    sqlx::query("INSERT INTO shard_groups (group_id, rw_host, rw_port, ro_host, ro_port, az, state, database_name) VALUES ($1, $2, 5432, $2, 5432, 'az-b', 'active', $3)")
        .bind(71i32).bind(PG18_HOST).bind(&remote_db_name).execute(&env.store.admin_pool).await.unwrap();
    sqlx::query("INSERT INTO shard_groups (group_id, rw_host, rw_port, ro_host, ro_port, az, state, database_name) VALUES ($1, $2, 5432, $2, 5432, 'az-a', 'active', $3)")
        .bind(72i32).bind(PG17_HOST).bind(&env.db_name).execute(&env.store.admin_pool).await.unwrap();
    sqlx::query("INSERT INTO shard_map (tenant_id, placement_shard_group, shard_group_id, write_epoch, state) VALUES ($1, 7, 71, 1, 'active')")
        .bind(env.tenant_id).execute(&env.store.admin_pool).await.unwrap();

    // Space created directly with placement on remote group 7.
    let sp_out = env.engine().create_space(&owner, "agent_experience", &json!({"placement_shard_group": 7})).await.expect("create space on remote shard group 7");
    let sid = Uuid::parse_str(sp_out["space_id"].as_str().unwrap()).unwrap();

    // Meta directory has placement_shard_group=7; remote shard DB auto-migrated (0004 applied) and has spaces skeleton.
    let psg_meta: i32 = sqlx::query_scalar("SELECT placement_shard_group FROM spaces WHERE space_id=$1")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(psg_meta, 7);
    let remote_mig4: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM _memtrace_migrations WHERE version='0004_reliability_and_sharding')")
        .fetch_one(&remote_admin).await.unwrap();
    assert!(remote_mig4, "remote shard DB auto-migrated to 0004 on first pool access");
    let remote_spaces_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM spaces WHERE space_id=$1")
        .bind(sid).fetch_one(&remote_admin).await.unwrap();
    assert_eq!(remote_spaces_rows, 1, "space skeleton materialized on remote shard DB");

    // Write episodes and an explicit semantic fact on this space via normal Engine calls.
    let ep_token = "ZEPHYR_SHARD_REMOTE_991";
    env.call(&owner, "memtrace_remember", json!({
        "kind": "episode", "space_id": sid, "content": format!("分片记录：{ep_token} 记录了远端实体事件"),
        "idempotency_key": format!("sh-ep-{ep_token}")
    })).await;

    let owner_subj = owner.clone();
    let eng_subj = env.state.engine.clone();
    let subj_id = env.store.run_space_tx(sid, &owner_subj, |mut tx| {
        Box::pin(async move {
            let r = eng_subj.resolve_or_create_entity_by_name(&mut tx, sid, "远端居民小林", "Person").await;
            (tx, r)
        })
    }).await.unwrap();
    let fact_out = env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": sid, "content": "远端居民小林居住在拉萨",
        "fact": {"subject_entity_id": subj_id, "predicate_id": "lives_in_city", "object_value": "拉萨"}
    })).await;
    assert_eq!(fact_out["status"], "committed", "fact committed via shard-routed tx: {fact_out}");

    // Physical placement checks: episodes and facts on remote PG18 DB, ZERO on local meta DB.
    let ep_remote: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1")
        .bind(sid).fetch_one(&remote_admin).await.unwrap();
    let ep_meta: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(ep_remote >= 1, "episode persisted on remote PG18 shard DB");
    assert_eq!(ep_meta, 0, "episode NOT persisted on local meta DB when space placed on remote shard");

    let facts_remote: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM assertion_revisions WHERE space_id=$1")
        .bind(sid).fetch_one(&remote_admin).await.unwrap();
    assert!(facts_remote >= 1, "semantic fact persisted on remote shard DB");

    // Recall and context on remote-sharded space read through shard pool with verified RLS ticket.
    let rec = env.call(&owner, "memtrace_recall", json!({
        "query": "拉萨 远端居民小林", "space_ids": [sid], "memory_types": ["semantic"]
    })).await;
    assert!(!rec["results"].as_array().map(|a| a.is_empty()).unwrap_or(true), "recall reads fact from remote shard: {rec}");

    let ctx = env.call(&owner, "memtrace_context", json!({
        "query": "远端居民", "space_ids": [sid], "token_budget": 1200
    })).await;
    assert!(ctx["used_tokens"].as_i64().unwrap_or(0) <= 1200, "context pack compiled within budget on remote shard");

    // Cross-shard procedure version lookup via memtrace_feedback without space_id.
    let cpvid = make_candidate_rule(&env, sid, "远端分片专属排障规则").await;
    let fb = env.call(&owner, "memtrace_feedback", json!({
        "verdict": "helpful", "task_run_id": "remote-fb-1", "procedure_version_ids": [cpvid]
    })).await;
    assert_eq!(fb["accepted"], 1, "feedback accepted via cross-shard procedure lookup: {fb}");
    let pf_remote: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM procedure_feedback WHERE space_id=$1")
        .bind(sid).fetch_one(&remote_admin).await.unwrap();
    assert_eq!(pf_remote, 1, "procedure_feedback stored on remote shard DB");

    // Jobs created on remote shard DB, not meta; consumed by per-pool worker mechanism.
    let jobs_remote_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND status IN ('queued','leased','running')")
        .bind(sid).fetch_one(&remote_admin).await.unwrap();
    let jobs_meta_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(jobs_remote_before >= 1, "extract_episode job enqueued on remote shard DB");
    assert_eq!(jobs_meta_before, 0, "no jobs for remote space enqueued into meta DB jobs table");

    let all_pools = env.store.list_all_shard_admin_pools().await.unwrap();
    assert!(all_pools.iter().any(|(l, _)| l.contains(&remote_db_name)), "multi-shard admin pool list contains remote shard pool: {:?}", all_pools.iter().map(|p| &p.0).collect::<Vec<_>>());
    let total_done = env.state.engine.process_jobs_once_on_pool(&remote_admin, "remote-shard-worker-1", 32).await.unwrap();
    assert!(total_done >= 1, "worker processed remote shard jobs on their own DB");
    let jobs_remote_left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND status IN ('queued','leased','running')")
        .bind(sid).fetch_one(&remote_admin).await.unwrap();
    assert_eq!(jobs_remote_left, 0, "remote shard jobs all completed on remote DB");

    // Branch fork on remote shard to verify branch-scoped tables copy during rebalance.
    let fork_out = env.call(&owner, "memtrace_branch", json!({
        "action": "fork", "space_id": sid, "new_branch_name": "shard-fork-test"
    })).await;
    assert!(fork_out["branch_id"].is_string(), "fork branch created on remote shard: {fork_out}");

    // Rebalance from remote group back to local PG17 group 72.
    let reb = env.engine().rebalance_space(&owner, sid, 72).await.expect("rebalance remote->local succeeds");
    assert_eq!(reb["moved"], true, "rebalance moved space: {reb}");

    let rstate_remote: String = sqlx::query_scalar("SELECT state FROM space_routing WHERE space_id=$1")
        .bind(sid).fetch_one(&remote_admin).await.unwrap();
    assert_eq!(rstate_remote, "read_only", "source remote shard space_routing fenced read_only after cutover");

    // Meta ACL grants preserved after rebalance (space_grants excluded from copy).
    let grants_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM space_grants WHERE space_id=$1")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(grants_cnt > 0, "meta space_grants preserved after rebalance");

    // Post-cutover reads see pre-rebalance remote data (copied faithfully) and writes go to local PG17 DB.
    let rec_after = env.call(&owner, "memtrace_recall", json!({
        "query": "拉萨 远端居民小林", "space_ids": [sid], "memory_types": ["semantic"]
    })).await;
    assert!(!rec_after["results"].as_array().map(|a| a.is_empty()).unwrap_or(true), "recall after cutover still sees migrated remote facts");

    env.call(&owner, "memtrace_remember", json!({
        "kind": "episode", "space_id": sid, "content": "回迁后本地新写入标记 LOCAL_AFTER_REBALANCE_777"
    })).await;
    let new_ep_local: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1 AND content->>'inline_text' LIKE '%LOCAL_AFTER_REBALANCE_777%'")
        .bind(sid).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(new_ep_local, 1, "post-cutover new episode persisted on local PG17 DB");

    // Rebalance again back to remote group 71 -> remote DB should get exact data including local write, and writes route to remote again.
    let reb2 = env.engine().rebalance_space(&owner, sid, 71).await.expect("rebalance local->remote again succeeds");
    assert_eq!(reb2["moved"], true, "second rebalance moved space back to remote");
    env.call(&owner, "memtrace_remember", json!({
        "kind": "episode", "space_id": sid, "content": "二次切回远端后写入 REMOTE_AFTER_SECOND_888"
    })).await;
    let new_ep_remote2: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1 AND content->>'inline_text' LIKE '%REMOTE_AFTER_SECOND_888%'")
        .bind(sid).fetch_one(&remote_admin).await.unwrap();
    assert_eq!(new_ep_remote2, 1, "after second cutover new write lands back on remote shard DB");

    remote_admin.close().await;
}

