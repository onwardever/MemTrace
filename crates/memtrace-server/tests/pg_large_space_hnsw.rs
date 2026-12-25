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
    assert!(partial_children >= 1, "partial HNSW index attached and valid on partitions (parent {expected_idx}, children={partial_children}); chosen plan={}", plan_and_rows.0);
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
