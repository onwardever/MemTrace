mod common;

use common::*;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use memtrace_core::hash::sha_tag;
use memtrace_store::embed::vec_to_literal;

#[tokio::test]
async fn large_space_dense_hnsw_relaxed_order_recall_and_scoping() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _branch) = env.create_space("agent_experience").await;
    let subj = env.create_entity(space_id, "冬青计划档案库", "Project").await;
    let owner = env.owner_auth();
    let target_text = "冬青计划信标更换口令为琥珀玄武岩七号";

    let r1 = env
        .call(
            &owner,
            "memtrace_remember",
            json!({
                "kind": "fact",
                "space_id": space_id,
                "content": target_text,
                "reference_time": "2026-12-01T08:00:00Z",
                "source_kind": "user_direct",
                "fact": {
                    "subject_entity_id": subj,
                    "predicate_id": "nickname",
                    "object_value": "琥珀玄武岩七号",
                    "valid_during": {"from": "2026-12-01T00:00:00Z", "to": null},
                    "confidence": 0.95
                }
            }),
        )
        .await;
    assert_eq!(r1["status"], "committed", "target fact committed: {r1}");
    let target_rev = Uuid::parse_str(r1["proposed_diff"][0]["revision_id"].as_str().unwrap()).unwrap();

    let emb_prof_id = env.engine().embedder.profile().model_profile_id;
    let mut sids = Vec::new();
    let mut shas = Vec::new();
    let mut embs = Vec::new();
    let mut item_ids = Vec::new();
    let mut seed: u64 = 0x9e3779b97f4a7c15;
    let mut next_u = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed as f64 / u64::MAX as f64) * 2.0 - 1.0
    };
    for i in 0..4_999usize {
        let mut v = vec![0.0f32; 1024];
        let mut norm = 0.0f64;
        for c in &mut v {
            let x = next_u();
            *c = x as f32;
            norm += x * x;
        }
        let n = norm.sqrt().max(1e-9) as f32;
        for c in &mut v {
            *c /= n;
        }
        sids.push(space_id);
        shas.push(sha_tag(format!("decoy-{i}").as_bytes()));
        embs.push(vec_to_literal(&v));
        item_ids.push(Uuid::now_v7());
    }
    for start in (0..sids.len()).step_by(500) {
        let end = (start + 500).min(sids.len());
        let mut tx = env.store.admin_pool.begin().await.unwrap();
        sqlx::query("SET LOCAL statement_timeout = '120s'").execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO embeddings_mp_default (tenant_id, space_id, model_profile_id, rep_kind, content_sha256, embedding, source_item_id, source_item_kind)
             SELECT $1, t.sid, $2, 'fact_text', t.sha, t.emb::vector, t.iid, 'assertion_revision'
             FROM UNNEST($3::uuid[], $4::text[], $5::text[], $6::uuid[]) AS t(sid, sha, emb, iid)",
        )
        .bind(env.tenant_id)
        .bind(&emb_prof_id)
        .bind(&sids[start..end])
        .bind(&shas[start..end])
        .bind(&embs[start..end])
        .bind(&item_ids[start..end])
        .execute(&mut *tx)
        .await
        .expect("insert decoy embedding chunk");
        tx.commit().await.unwrap();
    }

    let total_vecs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id=$2")
        .bind(space_id)
        .bind(&emb_prof_id)
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert!(total_vecs >= 4_999, "large-space path active (count={total_vecs})");

    let r = env
        .call(
            &owner,
            "memtrace_recall",
            json!({"query": target_text, "space_ids": [space_id], "memory_types": ["semantic"], "top_k": 10}),
        )
        .await;
    let results = r["results"].as_array().expect("results array");
    assert!(!results.is_empty(), "non-empty recall on >4096 vector space: {r}");
    let hit_target = results.iter().any(|x| {
        x["revision_id"].as_str() == Some(target_rev.to_string().as_str()) || x["text"].as_str().unwrap_or("").contains("琥珀玄武岩七号")
    });
    assert!(hit_target, "target fact retrieved through large-space dense channel: {r}");

    let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND kind='build_space_hnsw_partial'")
        .bind(space_id)
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert!(queued >= 1, "large-space recall enqueues partial HNSW index job idempotently");

    let processed = env.run_worker().await;
    assert!(processed >= 1, "worker processed partial index job");

    let expected_idx = memtrace_store::partial_hnsw_index_name(env.tenant_id, space_id);
    let indexdef: Option<String> = sqlx::query_scalar("SELECT indexdef FROM pg_indexes WHERE schemaname='public' AND indexname=$1")
        .bind(&expected_idx)
        .fetch_optional(&env.store.admin_pool)
        .await
        .unwrap();
    let indexdef = indexdef.expect("partial index created by worker");
    assert!(indexdef.contains("WHERE") && indexdef.contains(&space_id.to_string()), "partial index predicate on space_id: {indexdef}");

    let parent_valid: bool = sqlx::query_scalar(
        "SELECT ix.indisvalid FROM pg_class c JOIN pg_index ix ON ix.indexrelid = c.oid WHERE c.relname = $1",
    )
    .bind(&expected_idx)
    .fetch_one(&env.store.admin_pool)
    .await
    .unwrap();
    assert!(parent_valid, "parent partial HNSW index indisvalid=true after online attach");

    let job_row: Option<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT status, checkpoint FROM jobs WHERE space_id=$1 AND kind='build_space_hnsw_partial' LIMIT 1",
    )
    .bind(space_id)
    .fetch_optional(&env.store.admin_pool)
    .await
    .unwrap();
    let (job_status, checkpoint) = job_row.expect("partial hnsw job row");
    assert_eq!(job_status, "succeeded", "partial hnsw job succeeded: {checkpoint}");
    assert_eq!(checkpoint["result"]["online"], json!(true), "job used online build path: {checkpoint}");

    let qv_target = env.engine().embedder.embed(&[target_text.to_string()]).await.unwrap();
    let qlit = vec_to_literal(&qv_target[0]);
    let plan_and_rows = env
        .store
        .run_in_tenant_tx(&owner, |mut tx| {
            Box::pin(async move {
                let res = async {
                    sqlx::query("SELECT set_config('hnsw.iterative_scan', 'relaxed_order', true)").execute(&mut *tx).await?;
                    sqlx::query("SELECT set_config('hnsw.ef_search', $1, true)").bind("256").execute(&mut *tx).await?;
                    sqlx::query("SET LOCAL enable_bitmapscan = off").execute(&mut *tx).await?;
                    sqlx::query("SET LOCAL enable_seqscan = off").execute(&mut *tx).await?;
                    let ex = sqlx::query("EXPLAIN (COSTS OFF) SELECT source_item_kind, source_item_id FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id=$2 AND source_item_id IS NOT NULL ORDER BY embedding <=> CAST($3 AS vector) ASC LIMIT $4")
                        .bind(space_id).bind(&emb_prof_id).bind(&qlit).bind(60_i64)
                        .fetch_all(&mut *tx).await?;
                    let mut plan = String::new();
                    for r in ex {
                        plan.push_str(&r.try_get::<String, _>(0).unwrap_or_default());
                        plan.push('\n');
                    }
                    let rows = sqlx::query("SELECT source_item_kind, source_item_id FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id=$2 AND source_item_id IS NOT NULL ORDER BY embedding <=> CAST($3 AS vector) ASC LIMIT $4")
                        .bind(space_id).bind(&emb_prof_id).bind(&qlit).bind(60_i64)
                        .fetch_all(&mut *tx).await?;
                    let ids: Vec<Uuid> = rows.iter().filter_map(|r| r.try_get::<Option<Uuid>, _>("source_item_id").ok().flatten()).collect();
                    Ok::<_, memtrace_store::StoreError>((plan, ids))
                }
                .await;
                (tx, res)
            })
        })
        .await
        .unwrap();

    assert!(plan_and_rows.1.contains(&target_rev), "target revision found via parameterized dense query: plan={}", plan_and_rows.0);
    let partial_children: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_class c
         JOIN pg_inherits i ON i.inhrelid = c.oid
         JOIN pg_class p ON p.oid = i.inhparent
         JOIN pg_index ix ON ix.indexrelid = c.oid
         WHERE p.relname = $1 AND c.relkind = 'i' AND ix.indisvalid AND ix.indisready AND ix.indpred IS NOT NULL",
    )
    .bind(&expected_idx)
    .fetch_one(&env.store.admin_pool)
    .await
    .unwrap();
    assert_eq!(partial_children, 4, "all 4 partitions have attached valid partial child indexes (parent {expected_idx}, children={partial_children}); chosen plan={}", plan_and_rows.0);
    let plan_uses_hnsw_or_btree = plan_and_rows.0.contains("Index Scan") || plan_and_rows.0.contains("Bitmap");
    assert!(plan_uses_hnsw_or_btree, "planner used index access path: {}", plan_and_rows.0);

    let iter_inside: String = env
        .store
        .run_in_tenant_tx(&owner, |mut tx| {
            Box::pin(async move {
                let res = async {
                    sqlx::query("SELECT set_config('hnsw.iterative_scan', 'relaxed_order', true)").execute(&mut *tx).await?;
                    sqlx::query("SELECT set_config('hnsw.ef_search', $1, true)").bind("256").execute(&mut *tx).await?;
                    let mode: String = sqlx::query_scalar("SELECT current_setting('hnsw.iterative_scan')").fetch_one(&mut *tx).await?;
                    let ef: String = sqlx::query_scalar("SELECT current_setting('hnsw.ef_search')").fetch_one(&mut *tx).await?;
                    Ok::<(String, String), memtrace_store::StoreError>((mode, ef))
                }
                .await;
                (tx, res.map(|(m, e)| m + ":" + &e))
            })
        })
        .await
        .unwrap();
    assert_eq!(iter_inside, "relaxed_order:256", "relaxed_order and ef_search settable inside RLS tx as memtrace_app");

    let mode_after: String = env
        .store
        .run_in_tenant_tx(&owner, |mut tx| {
            Box::pin(async move {
                let res = sqlx::query_scalar::<_, Option<String>>("SELECT current_setting('hnsw.iterative_scan', true)")
                    .fetch_one(&mut *tx)
                    .await
                    .map(|v| v.unwrap_or_else(|| "strict_order".to_string()))
                    .map_err(memtrace_store::StoreError::from);
                (tx, res)
            })
        })
        .await
        .unwrap();
    assert_eq!(mode_after, "strict_order", "transaction-local HNSW GUCs do not leak to subsequent transactions");
}

async fn seed_decoy_vectors(env: &TestEnv, space_id: Uuid, count: usize, seed_init: u64) {
    let emb_prof_id = env.engine().embedder.profile().model_profile_id;
    let mut sids = Vec::with_capacity(count);
    let mut shas = Vec::with_capacity(count);
    let mut embs = Vec::with_capacity(count);
    let mut item_ids = Vec::with_capacity(count);
    let mut kinds = Vec::with_capacity(count);
    let mut seed = seed_init;
    let mut next_u = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed as f64 / u64::MAX as f64) * 2.0 - 1.0
    };
    for i in 0..count {
        let mut v = vec![0.0f32; 1024];
        let mut norm = 0.0f64;
        for c in &mut v {
            let x = next_u();
            *c = x as f32;
            norm += x * x;
        }
        let n = norm.sqrt().max(1e-9) as f32;
        for c in &mut v {
            *c /= n;
        }
        sids.push(space_id);
        shas.push(sha_tag(format!("seed-{seed_init}-{i}").as_bytes()));
        embs.push(vec_to_literal(&v));
        item_ids.push(Uuid::now_v7());
        kinds.push("seed_decoy".to_string());
    }
    for start in (0..sids.len()).step_by(500) {
        let end = (start + 500).min(sids.len());
        sqlx::query(
            "INSERT INTO embeddings_mp_default (tenant_id, space_id, model_profile_id, rep_kind, content_sha256, embedding, source_item_id, source_item_kind)
             SELECT $1, t.sid, $2, 'fact_text', t.sha, t.emb::vector, t.iid, t.knd
             FROM UNNEST($3::uuid[], $4::text[], $5::text[], $6::uuid[], $7::text[]) AS t(sid, sha, emb, iid, knd)",
        )
        .bind(env.tenant_id)
        .bind(&emb_prof_id)
        .bind(&sids[start..end])
        .bind(&shas[start..end])
        .bind(&embs[start..end])
        .bind(&item_ids[start..end])
        .bind(&kinds[start..end])
        .execute(&env.store.admin_pool)
        .await
        .expect("seed decoy vectors");
    }
}

async fn insert_probe_batch(env: &TestEnv, space_id: Uuid, round: usize) {
    let emb_prof_id = env.engine().embedder.profile().model_profile_id;
    let mut sids = Vec::new();
    let mut shas = Vec::new();
    let mut embs = Vec::new();
    let mut item_ids = Vec::new();
    let mut kinds = Vec::new();
    for i in 0..20 {
        let mut v = vec![0.0f32; 1024];
        for (c_idx, c) in v.iter_mut().enumerate() {
            *c = (((round * 31 + i * 7 + c_idx) % 97) as f32 / 97.0) - 0.5;
        }
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
        for c in &mut v {
            *c /= norm;
        }
        sids.push(space_id);
        shas.push(sha_tag(format!("probe-{round}-{i}").as_bytes()));
        embs.push(vec_to_literal(&v));
        item_ids.push(Uuid::now_v7());
        kinds.push("online_probe".to_string());
    }
    sqlx::query(
        "INSERT INTO embeddings_mp_default (tenant_id, space_id, model_profile_id, rep_kind, content_sha256, embedding, source_item_id, source_item_kind)
         SELECT $1, t.sid, $2, 'fact_text', t.sha, t.emb::vector, t.iid, t.knd
         FROM UNNEST($3::uuid[], $4::text[], $5::text[], $6::uuid[], $7::text[]) AS t(sid, sha, emb, iid, knd)",
    )
    .bind(env.tenant_id)
    .bind(&emb_prof_id)
    .bind(&sids)
    .bind(&shas)
    .bind(&embs)
    .bind(&item_ids)
    .bind(&kinds)
    .execute(&env.store.admin_pool)
    .await
    .expect("concurrent probe insert");
}

async fn enqueue_partial_job(env: &TestEnv, space_id: Uuid) -> Uuid {
    let jid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts)
         VALUES ($1, $2, $3, 'build_space_hnsw_partial', $4, $5, 3)",
    )
    .bind(env.tenant_id)
    .bind(space_id)
    .bind(jid)
    .bind(format!("partial_hnsw:{space_id}"))
    .bind(serde_json::json!({"space_id": space_id}))
    .execute(&env.store.admin_pool)
    .await
    .expect("enqueue partial hnsw job");
    jid
}

async fn assert_partial_valid_and_children(env: &TestEnv, space_id: Uuid, expected_children: i64) {
    let idx = memtrace_store::partial_hnsw_index_name(env.tenant_id, space_id);
    let valid: Option<bool> = sqlx::query_scalar(
        "SELECT ix.indisvalid FROM pg_class c JOIN pg_index ix ON ix.indexrelid = c.oid WHERE c.relname = $1 AND c.relkind = 'I'",
    )
    .bind(&idx)
    .fetch_optional(&env.store.admin_pool)
    .await
    .unwrap();
    assert_eq!(valid, Some(true), "parent partial index {idx} exists and indisvalid=true");
    let children: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_class c
         JOIN pg_inherits i ON i.inhrelid = c.oid
         JOIN pg_class p ON p.oid = i.inhparent
         JOIN pg_index ix ON ix.indexrelid = c.oid
         WHERE p.relname = $1 AND c.relkind = 'i' AND ix.indisvalid AND ix.indisready AND ix.indpred IS NOT NULL",
    )
    .bind(&idx)
    .fetch_one(&env.store.admin_pool)
    .await
    .unwrap();
    assert_eq!(children, expected_children, "attached valid children count for {idx}");
}

#[tokio::test]
async fn partial_hnsw_online_build_allows_concurrent_writes() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _branch) = env.create_space("agent_experience").await;
    seed_decoy_vectors(&env, space_id, 6_000, 0x1234_5678_9abc_def0).await;
    enqueue_partial_job(&env, space_id).await;

    let eng = env.state.engine.clone();
    let build_handle = tokio::spawn(async move { eng.process_jobs_once("online-hnsw-builder", 32).await });

    for round in 0..12usize {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            insert_probe_batch(&env, space_id, round),
        )
        .await
        .unwrap_or_else(|_| panic!("concurrent INSERT round {round} blocked >10s during online HNSW build"));
    }

    let done = build_handle.await.expect("builder task join").expect("process_jobs_once ok");
    assert!(done >= 1, "builder processed the partial HNSW job");

    let probe_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM embeddings_mp_default WHERE space_id=$1 AND source_item_kind='online_probe'",
    )
    .bind(space_id)
    .fetch_one(&env.store.admin_pool)
    .await
    .unwrap();
    assert_eq!(probe_rows, 240, "all concurrent probe rows committed during online build");

    let job_status: String = sqlx::query_scalar("SELECT status FROM jobs WHERE space_id=$1 AND kind='build_space_hnsw_partial'")
        .bind(space_id)
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert_eq!(job_status, "succeeded");
    assert_partial_valid_and_children(&env, space_id, 4).await;
}

#[tokio::test]
async fn partial_hnsw_quota_cap_keeps_recall_working() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();

    let (space_a, _) = env.create_space("agent_experience").await;
    let subj_a = env.create_entity(space_a, "配额空间甲", "Project").await;
    let ra = env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": space_a, "content": "配额甲密令为青松一号", "reference_time": "2026-12-01T08:00:00Z",
        "source_kind": "user_direct", "fact": {"subject_entity_id": subj_a, "predicate_id": "nickname", "object_value": "青松一号", "valid_during": {"from": "2026-12-01T00:00:00Z", "to": null}, "confidence": 0.9}
    })).await;
    assert_eq!(ra["status"], "committed");

    let (space_b, _) = env.create_space("agent_experience").await;
    let subj_b = env.create_entity(space_b, "配额空间乙", "Project").await;
    let rb = env.call(&owner, "memtrace_remember", json!({
        "kind": "fact", "space_id": space_b, "content": "配额乙密令为银杏二号", "reference_time": "2026-12-01T08:00:00Z",
        "source_kind": "user_direct", "fact": {"subject_entity_id": subj_b, "predicate_id": "nickname", "object_value": "银杏二号", "valid_during": {"from": "2026-12-01T00:00:00Z", "to": null}, "confidence": 0.9}
    })).await;
    assert_eq!(rb["status"], "committed");

    seed_decoy_vectors(&env, space_a, 4_300, 0xaaaa_0001).await;
    seed_decoy_vectors(&env, space_b, 4_300, 0xbbbb_0002).await;

    enqueue_partial_job(&env, space_a).await;
    assert!(env.run_worker().await >= 1);
    assert_partial_valid_and_children(&env, space_a, 4).await;

    let mut capped_cfg = env.engine().config.clone();
    capped_cfg.max_partial_hnsw_indexes = 1;
    let capped_engine = memtrace_store::Engine::new(
        env.store.clone(),
        env.engine().embedder.clone(),
        env.engine().llm.clone(),
        capped_cfg,
    );

    enqueue_partial_job(&env, space_b).await;
    let processed_b = capped_engine.process_jobs_once("capped-worker", 16).await.unwrap();
    assert_eq!(processed_b, 1, "quota-capped job completes successfully instead of failing/dead-lettering");

    let (status_b, checkpoint_b): (String, serde_json::Value) = sqlx::query_as(
        "SELECT status, checkpoint FROM jobs WHERE space_id=$1 AND kind='build_space_hnsw_partial'",
    )
    .bind(space_b)
    .fetch_one(&env.store.admin_pool)
    .await
    .unwrap();
    assert_eq!(status_b, "succeeded");
    assert_eq!(checkpoint_b["result"]["skipped"], json!("quota_exceeded"), "quota skip recorded: {checkpoint_b}");

    let idx_b = memtrace_store::partial_hnsw_index_name(env.tenant_id, space_b);
    let idx_b_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_class WHERE relname=$1)")
        .bind(&idx_b)
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert!(!idx_b_exists, "quota-capped space B did not get a partial index shell");
    assert_partial_valid_and_children(&env, space_a, 4).await;

    let r = env.call(&owner, "memtrace_recall", json!({
        "query": "配额乙密令银杏", "space_ids": [space_b], "memory_types": ["semantic"], "top_k": 5
    })).await;
    let results = r["results"].as_array().expect("results array");
    assert!(!results.is_empty(), "recall still returns results on capped space B via shared index: {r}");
}

#[tokio::test]
async fn partial_hnsw_orphan_cleanup_removes_deleted_space_indexes_only() {
    let env = spawn_env(PG17_HOST).await;
    let (real_sid, _) = env.create_space("agent_experience").await;
    let orphan_sid = Uuid::now_v7();
    let orphan_in_spaces: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM spaces WHERE space_id=$1)")
        .bind(orphan_sid)
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert!(!orphan_in_spaces);

    let r_orphan = env.engine().build_space_hnsw_partial_online(env.tenant_id, orphan_sid).await.unwrap();
    assert_eq!(r_orphan["indisvalid"], json!(true), "online builder works directly for orphan fixture: {r_orphan}");
    let r_real = env.engine().build_space_hnsw_partial_online(env.tenant_id, real_sid).await.unwrap();
    assert_eq!(r_real["indisvalid"], json!(true));

    let orphan_idx = memtrace_store::partial_hnsw_index_name(env.tenant_id, orphan_sid);
    let real_idx = memtrace_store::partial_hnsw_index_name(env.tenant_id, real_sid);
    let leftover_child = format!("{orphan_idx}_leftover");
    sqlx::query(&format!(
        "CREATE INDEX \"{leftover_child}\" ON public.embeddings_mp_default_p0 USING hnsw (embedding vector_cosine_ops) WHERE space_id = '{orphan_sid}'::uuid"
    ))
    .execute(&env.store.admin_pool)
    .await
    .expect("create unattached leftover child fixture");

    let removed = env.engine().cleanup_orphan_partial_hnsw_indexes().await.unwrap();
    assert!(removed.contains(&orphan_idx), "orphan parent index removed: {removed:?}");
    assert!(!removed.contains(&real_idx), "live space index must not be removed: {removed:?}");

    let remaining_orphan_objects: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pg_class WHERE relname=$1 OR relname=$2")
        .bind(&orphan_idx)
        .bind(&leftover_child)
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert_eq!(remaining_orphan_objects, 0, "orphan parent and unattached leftover child both dropped");
    assert_partial_valid_and_children(&env, real_sid, 4).await;

    let removed_again = env.engine().cleanup_orphan_partial_hnsw_indexes().await.unwrap();
    assert!(removed_again.is_empty(), "second orphan cleanup pass is a no-op");
}
