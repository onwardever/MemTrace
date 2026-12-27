use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::jobs::run_jobs_until_idle;
use memtrace_personal::maintenance::rebuild_search_indexes;
use memtrace_personal::{LocalResult, PersonalEngine};
use serde_json::json;
use tempfile::TempDir;
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rebuild_search_indexes_restores_missing_and_removes_orphan_docs() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();

    let mut ep_texts = Vec::new();
    for i in 0..6 {
        let text = format!("维护测试独特词维护代号MNTOKEN{i}X 情景内容第 {i} 条");
        engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "episode", "content": text})).await.unwrap();
        ep_texts.push(text);
    }
    let self_eid = engine.settings_snapshot().self_entity_id.to_string();
    for i in 0..3 {
        engine.execute_tool(&auth, "memtrace_remember", &json!({
            "kind": "fact", "content": format!("维护测试事实偏好 PREFMAINT{i}"),
            "fact": {"subject_entity_id": self_eid, "predicate_id": "likes", "object_value": format!("PREFMAINT{i}")},
        })).await.unwrap();
    }
    engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "rule", "content": "维护测试规则发布窗口 rule-maint-window"})).await.unwrap();

    // Deliberately break search_docs / FTS: delete 2 docs, corrupt 1, add 1 orphan doc row.
    let orphan_id = Uuid::now_v7().to_string();
    engine.db().write(move |conn| -> LocalResult<()> {
        conn.execute("DELETE FROM search_docs WHERE rowid IN (SELECT rowid FROM search_docs LIMIT 2)", [])?;
        conn.execute("UPDATE search_docs SET body_terms='corruptedbrokenzz' WHERE rowid=(SELECT MIN(rowid) FROM search_docs)", [])?;
        conn.execute(
            "INSERT INTO search_docs(item_kind, item_id, title_terms, body_terms) VALUES('episode',?1,'orphan','orphan')",
            rusqlite::params![orphan_id],
        )?;
        Ok(())
    }).await.unwrap();

    let rep = rebuild_search_indexes(&engine).await.unwrap();
    assert_eq!(rep["fts_rebuilt"], true);
    assert_eq!(rep["quick_check"], "ok");
    assert!(rep["orphan_docs_removed"].as_u64().unwrap_or(0) >= 1, "orphan doc removed: {rep}");

    // All 6 original episode markers recallable via BM25 again.
    for text in &ep_texts {
        let token = text.split_whitespace().next().unwrap().to_string();
        let r = engine.execute_tool(&auth, "memtrace_recall", &json!({
            "query": token, "channels": ["bm25"], "memory_types": ["episodic"], "top_k": 10,
        })).await.unwrap();
        let found = r["results"].as_array().map(|a| a.iter().any(|it| it["text"].as_str().unwrap_or("").contains(&token))).unwrap_or(false);
        assert!(found, "episode token {token} must be searchable after rebuild: {r}");
    }

    let stats: (i64, i64) = engine.db().read(|conn| -> LocalResult<(i64, i64)> {
        let orphan_left: i64 = conn.query_row("SELECT COUNT(*) FROM search_docs WHERE item_id NOT IN (SELECT episode_id FROM episodes) AND item_kind='episode'", [], |r| r.get(0))?;
        let corrupt_left: i64 = conn.query_row("SELECT COUNT(*) FROM search_docs WHERE body_terms='corruptedbrokenzz'", [], |r| r.get(0))?;
        Ok((orphan_left, corrupt_left))
    }).await.unwrap();
    assert_eq!(stats, (0, 0));

    // Idempotent second run removes 0 orphans and stays ok.
    let rep2 = rebuild_search_indexes(&engine).await.unwrap();
    assert_eq!(rep2["orphan_docs_removed"], 0);
    assert_eq!(rep2["quick_check"], "ok");
    engine.db().barrier().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_reembed_via_papi_and_jobs_drains_without_leftover_jobs() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
    for i in 0..10 {
        engine.execute_tool(&auth, "memtrace_remember", &json!({
            "kind": "episode", "content": format!("重嵌测试记忆条目 {i} 星桥网关基线"),
        })).await.unwrap();
    }
    engine.db().write(|conn| -> LocalResult<()> {
        conn.execute("DELETE FROM embeddings", [])?;
        Ok(())
    }).await.unwrap();

    engine.papi_rebuild_embeddings(&auth, &json!({"use_offline_hash": true})).await.unwrap();
    run_jobs_until_idle(&engine, 5000).await.unwrap();

    let (missing, pending_jobs): (i64, i64) = engine.db().read(|conn| -> LocalResult<(i64, i64)> {
        let m: i64 = conn.query_row(
            "SELECT COUNT(*) FROM episodes e WHERE e.erased_at IS NULL AND NOT EXISTS (SELECT 1 FROM embeddings em WHERE em.item_kind='episode' AND em.item_id=e.episode_id)",
            [], |r| r.get(0))?;
        let j: i64 = conn.query_row("SELECT COUNT(*) FROM jobs WHERE status IN ('queued','running','retry_wait')", [], |r| r.get(0))?;
        Ok((m, j))
    }).await.unwrap();
    assert_eq!(missing, 0, "offline reembed must fill all missing episode vectors");
    assert_eq!(pending_jobs, 0, "no unfinished jobs should remain after drain");
    engine.db().barrier().await.unwrap();
}


#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_reembed_covers_over_2000_items_and_reenqueue_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
    let total = 2300usize;
    for i in 0..total {
        engine.execute_tool(&auth, "memtrace_remember", &json!({
            "kind": "episode", "content": format!("超两千条重嵌分页回归记录 {i} 唯一编码 ZQRE_{i}"),
        })).await.unwrap();
    }
    // Wipe vectors so every item must be computed by reembed_all (tests >2000 batch pagination directly).
    engine.db().write(|conn| -> LocalResult<()> {
        conn.execute("DELETE FROM embeddings", [])?;
        Ok(())
    }).await.unwrap();

    for round in 1..=2 {
        engine.papi_rebuild_embeddings(&auth, &json!({"use_offline_hash": true})).await.unwrap();
        run_jobs_until_idle(&engine, 50_000).await.unwrap();
        let prof_pid = engine.current_embedder().profile().model_profile_id;
        let (vec_count, missing, pending, failed): (i64, i64, i64, i64) = engine.db().read(move |conn| -> LocalResult<_> {
            let vc: i64 = conn.query_row("SELECT COUNT(*) FROM embeddings WHERE item_kind='episode' AND model_profile_id=?1", rusqlite::params![prof_pid], |r| r.get(0))?;
            let m: i64 = conn.query_row(
                "SELECT COUNT(*) FROM episodes e WHERE e.erased_at IS NULL AND NOT EXISTS (SELECT 1 FROM embeddings em WHERE em.item_kind='episode' AND em.item_id=e.episode_id AND em.model_profile_id=?1)",
                rusqlite::params![prof_pid], |r| r.get(0),
            )?;
            let p: i64 = conn.query_row("SELECT COUNT(*) FROM jobs WHERE status IN ('queued','running','retry_wait')", [], |r| r.get(0))?;
            let f: i64 = conn.query_row("SELECT COUNT(*) FROM jobs WHERE status='failed'", [], |r| r.get(0))?;
            Ok((vc, m, p, f))
        }).await.unwrap();
        assert_eq!(missing, 0, "round {round}: all {total} episodes must have active-profile vectors (not just first 2000)");
        assert_eq!(vec_count, total as i64, "round {round}: vector count must equal seeded episode count");
        assert_eq!(pending, 0, "round {round}: no unfinished jobs");
        assert_eq!(failed, 0, "round {round}: no failed jobs");
    }
    engine.db().barrier().await.unwrap();
}
