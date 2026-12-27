mod common;

use std::pin::Pin;
use std::sync::Arc;

use common::*;
use memtrace_store::embed::{EmbeddingProfile, EmbeddingProvider, LocalFeatureHashEmbedder};
use memtrace_store::error::SResult;
use memtrace_store::llm::LlmExtractor;
use memtrace_store::{Engine, StoreError};
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

struct AltEmbedder {
    inner: LocalFeatureHashEmbedder,
    prof: EmbeddingProfile,
}

impl AltEmbedder {
    fn new(tag: &str) -> Self {
        let mut prof = LocalFeatureHashEmbedder::default().profile();
        prof.model_profile_id = tag.to_string();
        prof.model_revision_digest = format!("rev-{tag}");
        prof = prof.with_computed_fingerprint().expect("fingerprint");
        Self { inner: LocalFeatureHashEmbedder::default(), prof }
    }
}

impl EmbeddingProvider for AltEmbedder {
    fn profile(&self) -> EmbeddingProfile {
        self.prof.clone()
    }

    fn embed<'a>(&'a self, texts: &'a [String]) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Vec<f32>>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.inner.embed_batch_sync(texts)) })
    }
}

#[allow(clippy::too_many_arguments)]
async fn write_fact(engine: &Engine, auth: &memtrace_store::AuthContext, space_id: Uuid, subject: Uuid, pred: &str, content: &str, object_value: Option<&str>, object_entity: Option<Uuid>, reference_time: &str) -> Uuid {
    let mut fact = json!({
        "subject_entity_id": subject.to_string(),
        "predicate_id": pred,
    });
    if let Some(ov) = object_value {
        fact["object_value"] = json!(ov);
    }
    if let Some(oe) = object_entity {
        fact["object_entity_id"] = json!(oe.to_string());
    }
    let out = engine.execute_tool(auth, "memtrace_remember", &json!({
        "kind": "fact",
        "space_id": space_id,
        "content": content,
        "fact": fact,
        "reference_time": reference_time,
        "idempotency_key": format!("ifk-{}", Uuid::now_v7().simple()),
    })).await.expect("write fact");
    let rv = out["proposed_diff"][0]["revision_id"].as_str().expect("revision_id in proposed_diff");
    Uuid::parse_str(rv).expect("valid revision uuid")
}

async fn drain_jobs(engine: &Engine, worker_id: &str, max_rounds: usize) -> usize {
    let mut total = 0usize;
    for _ in 0..max_rounds {
        let n = engine.process_jobs_once(worker_id, 32).await.expect("process jobs");
        total += n;
        if n == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    total
}

#[tokio::test]
async fn periodic_consolidation_enqueue_dedupe_watermark_and_modes() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _branch_id) = env.create_space("user_profile").await;
    let subj = env.create_entity(space_id, "林晓", "person").await;

    let mut cfg_p = env.engine().config.clone();
    cfg_p.consolidate_interval_seconds = 1;
    cfg_p.consolidate_min_new_changes = 1;
    cfg_p.consolidate_auto_mode = "propose".into();
    let eng_p = Engine::new(env.store.clone(), env.engine().embedder.clone(), env.engine().llm.clone(), cfg_p);

    write_fact(&eng_p, &owner, space_id, subj, "likes", "林晓喜欢手冲咖啡", Some("手冲咖啡"), None, "2026-12-01T00:00:01Z").await;
    write_fact(&eng_p, &owner, space_id, subj, "uses_language", "林晓使用Rust开发", Some("Rust"), None, "2026-12-01T00:00:02Z").await;

    let n1 = eng_p.enqueue_periodic_consolidation().await.expect("enqueue periodic consolidation");
    assert_eq!(n1, 1, "one due local space enqueued");
    let n2 = eng_p.enqueue_periodic_consolidation().await.expect("re-enqueue same bucket");
    assert_eq!(n2, 0, "same epoch bucket deduped while job active/queued");

    let done = drain_jobs(&eng_p, "consol-propose-w", 10).await;
    assert!(done >= 1, "worker processed consolidate job");
    let st_ok: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND kind='consolidate' AND status='succeeded'")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(st_ok, 1, "consolidate job succeeded");
    let dead: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND status IN ('queued','leased','running','dead_letter')")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(dead, 0, "no leftover/dead jobs: {dead}");

    let pending_props: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM proposals WHERE space_id=$1 AND status='pending' AND kind IN ('observation','profile_page')")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(pending_props >= 1, "propose mode created pending observation/profile proposals, got {pending_props}");
    let obs_direct: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM observations WHERE space_id=$1")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(obs_direct, 0, "propose mode must not silently write active observations");

    let last_seq: i64 = sqlx::query_scalar("SELECT last_space_seq FROM consolidation_state WHERE space_id=$1")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    let chg_seq: i64 = sqlx::query_scalar("SELECT change_seq FROM spaces WHERE space_id=$1")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(last_seq >= chg_seq && last_seq > 0, "watermark advanced to change_seq {chg_seq}, got {last_seq}");

    tokio::time::sleep(std::time::Duration::from_millis(1250)).await;
    let n_no_new = eng_p.enqueue_periodic_consolidation().await.expect("enqueue after interval with no new changes");
    assert_eq!(n_no_new, 0, "interval elapsed but zero new changes must not enqueue again");

    let (space_c, _) = env.create_space("user_profile").await;
    let subj_c = env.create_entity(space_c, "陈舟", "person").await;
    let mut cfg_c = env.engine().config.clone();
    cfg_c.consolidate_interval_seconds = 3600;
    cfg_c.consolidate_min_new_changes = 1;
    cfg_c.consolidate_auto_mode = "commit".into();
    let eng_c = Engine::new(env.store.clone(), env.engine().embedder.clone(), env.engine().llm.clone(), cfg_c);
    write_fact(&eng_c, &owner, space_c, subj_c, "likes", "陈舟喜欢龙井茶", Some("龙井茶"), None, "2026-12-01T00:00:03Z").await;
    assert_eq!(eng_c.enqueue_periodic_consolidation().await.unwrap(), 1, "commit mode space enqueued");
    drain_jobs(&eng_c, "consol-commit-w", 10).await;
    let obs_commit: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM observations WHERE space_id=$1 AND status='active'")
        .bind(space_c).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(obs_commit >= 1, "commit mode wrote active observations directly: {obs_commit}");
    let prof_commit: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM profile_pages WHERE space_id=$1")
        .bind(space_c).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(prof_commit >= 1, "commit mode wrote profile pages: {prof_commit}");
}

#[tokio::test]
async fn reembed_model_switch_pagination_continuation_and_cleanup() {
    let env = spawn_env(PG18_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _) = env.create_space("agent_experience").await;
    let subj = env.create_entity(space_id, "测试体A", "agent").await;

    for i in 0..7 {
        write_fact(env.engine(), &owner, space_id, subj, "likes", &format!("蓝色狐狸偏好第{i}号咖啡豆"), Some(&format!("豆{i}")), None, &format!("2026-12-02T00:00:{:02}Z", i + 1)).await;
    }
    let raw_ep = env.engine().execute_tool(&owner, "memtrace_remember", &json!({
        "kind": "episode", "space_id": space_id, "content": "蓝色狐狸在雨夜完成了一次迁移演练", "sync": "raw",
    })).await.expect("raw episode");
    assert_eq!(raw_ep["status"], "committed");

    let expected_items: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM assertion_revisions WHERE space_id=$1 AND COALESCE(assertion_statement,'') <> '') \
              + (SELECT COUNT(*) FROM episodes WHERE space_id=$1 AND erased_at IS NULL AND COALESCE(content->>'inline_text','') <> '')",
    ).bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(expected_items >= 8, "expected facts + episodes to embed, got {expected_items}");

    let old_prof = env.engine().embedder.profile().model_profile_id;
    let old_cnt_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id=$2")
        .bind(space_id).bind(&old_prof).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(old_cnt_before >= 7, "initial fact embeddings written for default profile: {old_cnt_before}");

    let new_prof = "mp_reembed_v2_test";
    let mut cfg2 = env.engine().config.clone();
    cfg2.recall_candidate_pool_limit = 5000;
    let eng2 = Engine::new(env.store.clone(), Arc::new(AltEmbedder::new(new_prof)), env.engine().llm.clone(), cfg2);

    let enq1 = eng2.enqueue_profile_reembed_jobs().await.expect("enqueue profile reembed");
    assert_eq!(enq1, 1, "one reembed_space job enqueued for space with missing profile vectors");
    let enq2 = eng2.enqueue_profile_reembed_jobs().await.expect("re-enqueue profile reembed");
    assert_eq!(enq2, 0, "dedupe_key prevents duplicate active reembed job");

    drain_jobs(&eng2, "reembed-w1", 25).await;

    let new_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id=$2 AND source_item_id IS NOT NULL")
        .bind(space_id).bind(new_prof).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(new_cnt, expected_items, "every fact revision and episode embedded exactly once under new profile");
    let old_cnt_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id=$2")
        .bind(space_id).bind(&old_prof).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(old_cnt_after, 0, "stale old-profile vectors cleaned after full completion");

    let r_dense = eng2.execute_tool(&owner, "memtrace_recall", &json!({
        "query": "蓝色狐狸偏好第3号咖啡豆", "space_ids": [space_id], "memory_types": ["semantic"],
        "channels": ["dense"], "explain": true, "top_k": 5,
    })).await.expect("dense recall under switched profile");
    let items = r_dense["results"].as_array().expect("dense results array");
    assert!(!items.is_empty(), "dense recall works with reembedded profile: {r_dense}");
    assert!(items.iter().all(|x| x["channel_ranks"]["dense"].is_number()), "dense hits only come from current profile vectors");

    // Now exercise explicit small-slice pagination with continuation jobs and deferred cleanup.
    let page_prof = "mp_reembed_v3_paged";
    let eng3 = Engine::new(env.store.clone(), Arc::new(AltEmbedder::new(page_prof)), env.engine().llm.clone(), env.engine().config.clone());
    sqlx::query("INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) VALUES ($1, $2, $3, 'reembed_space', $4, $5, 8)")
        .bind(env.tenant_id).bind(space_id).bind(Uuid::now_v7()).bind("manual-page-test-1")
        .bind(json!({"batch_size": 2, "max_items_per_job": 3, "cleanup_stale_profiles": false}))
        .execute(&env.store.admin_pool).await.unwrap();
    let drained = drain_jobs(&eng3, "reembed-page-w", 40).await;
    assert!(drained >= 2, "small max_items_per_job must chain continuation jobs, processed {drained}");

    let page_missing: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM assertion_revisions r WHERE r.space_id=$1 AND COALESCE(r.assertion_statement, '') <> '' AND NOT EXISTS ( \
           SELECT 1 FROM embeddings_mp_default e WHERE e.space_id=r.space_id AND e.model_profile_id=$2 \
             AND e.source_item_kind='assertion_revision' AND e.source_item_id=r.revision_id)",
    ).bind(space_id).bind(page_prof).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(page_missing, 0, "paginated continuation embedded all remaining facts");
    let v2_kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id=$2")
        .bind(space_id).bind(new_prof).fetch_one(&env.store.admin_pool).await.unwrap();
    assert!(v2_kept > 0, "cleanup_stale_profiles=false preserves previous profile vectors");

    eng3.run_reembed_space(&owner, space_id, 4, 1000, true).await.expect("final cleanup run");
    let v2_cleaned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id <> $2")
        .bind(space_id).bind(page_prof).fetch_one(&env.store.admin_pool).await.unwrap();
    assert_eq!(v2_cleaned, 0, "explicit cleanup pass removes non-current profile rows");
}

struct MockSubjectLlm;

impl LlmExtractor for MockSubjectLlm {
    fn model_snapshot(&self) -> String { "mock-subject-v1".into() }
    fn extract<'a>(&'a self, _text: &'a str) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Value>>> + Send + 'a>> {
        Box::pin(async move {
            Ok(vec![
                json!({"predicate_id": "uses_language", "object_text": "Rust", "subject_text": "系统B", "modality": "actual", "polarity": "positive", "confidence": 0.92}),
                json!({"predicate_id": "likes", "object_text": "攀岩", "subject_text": "   ", "modality": "actual", "polarity": "positive", "confidence": 0.9}),
                json!({"predicate_id": "likes", "object_text": "滑雪", "modality": "actual", "polarity": "positive", "confidence": 0.88}),
                json!({"predicate_id": "works_at", "object_text": "星河实验室", "subject": "林工", "modality": "actual", "polarity": "positive", "confidence": 0.85}),
            ])
        })
    }
}

#[tokio::test]
async fn llm_extraction_uses_explicit_subject_text_with_experiencer_fallback() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _) = env.create_space("user_profile").await;
    let mut cfg = env.engine().config.clone();
    cfg.extracted_wait_ms = 30_000;
    let eng = Engine::new(env.store.clone(), env.engine().embedder.clone(), Arc::new(MockSubjectLlm), cfg);

    let out = eng.execute_tool(&owner, "memtrace_remember", &json!({
        "kind": "episode", "space_id": space_id,
        "content": "系统B使用Rust编写核心服务，林工在星河实验室工作，其余爱好攀岩和滑雪。",
        "source_kind": "user_direct", "sync": "extracted", "reference_time": "2026-12-03T10:00:00Z",
    })).await.expect("remember episode with subject_text");
    assert_eq!(out["status"], "committed", "{out}");
    let ep_id = Uuid::parse_str(out["episode_id"].as_str().expect("episode_id")).expect("uuid episode_id");

    let rows = sqlx::query(
        "SELECT r.predicate_id, COALESCE(r.object_value #>> '{}', eo.canonical_name, '') AS obj, r.subject_entity_id, e.canonical_name AS subj_name, r.assertion_statement \
         FROM assertion_revisions r JOIN entities e ON e.space_id=r.space_id AND e.entity_id=r.subject_entity_id \
         LEFT JOIN entities eo ON eo.space_id=r.space_id AND eo.entity_id=r.object_entity_id \
         WHERE r.space_id=$1",
    ).bind(space_id).fetch_all(&env.store.admin_pool).await.unwrap();
    assert_eq!(rows.len(), 4, "all four mock proposals persisted: {rows:?}");

    let exp_str: String = sqlx::query_scalar("SELECT experiencer_id FROM episodes WHERE space_id=$1 AND episode_id=$2")
        .bind(space_id).bind(ep_id).fetch_one(&env.store.admin_pool).await.unwrap();

    let mut saw_sys_b = false;
    let mut fallback_count = 0;
    for r in &rows {
        let pred: String = r.get("predicate_id");
        let obj: String = r.get("obj");
        let subj_name: String = r.get("subj_name");
        let stmt: String = r.get("assertion_statement");
        if pred == "uses_language" && obj == "Rust" {
            assert_eq!(subj_name, "系统B", "explicit subject_text resolves subject entity: {subj_name}");
            assert!(stmt.starts_with("系统B "), "statement uses resolved subject: {stmt}");
            saw_sys_b = true;
        } else if pred == "works_at" {
            assert_eq!(subj_name, "林工", "alias field 'subject' also honored: {subj_name}");
        } else {
            assert_eq!(subj_name, exp_str, "blank/missing subject_text falls back to experiencer_id");
            fallback_count += 1;
        }
    }
    assert!(saw_sys_b, "subject_text proposal persisted");
    assert_eq!(fallback_count, 2, "two proposals fell back to experiencer subject");
}

#[tokio::test]
async fn graph_channel_matches_entity_aliases_and_expands_two_hops_outside_prefetch() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, _) = env.create_space("domain_knowledge").await;

    let sys_a = env.create_entity(space_id, "星环调度器", "system").await;
    let sys_b = env.create_entity(space_id, "天枢网关", "system").await;
    let sys_c = env.create_entity(space_id, "海王星存储", "system").await;

    // Direct entity-entity edges via lives_in (entity-valued default predicate).
    let r1 = write_fact(env.engine(), &owner, space_id, sys_a, "lives_in", "星环调度器运行在节点甲", None, Some(sys_b), "2026-12-04T00:00:01Z").await;
    let r2 = write_fact(env.engine(), &owner, space_id, sys_b, "lives_in", "天枢网关依赖底层资源池", None, Some(sys_c), "2026-12-04T00:00:02Z").await;

    // Insert alias for sys_a via space RLS transaction.
    let tid = env.tenant_id;
    env.store.run_space_tx(space_id, &owner, |mut tx| {
        Box::pin(async move {
            let res = sqlx::query("INSERT INTO entity_aliases (tenant_id, space_id, entity_id, normalized_alias) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING")
                .bind(tid).bind(space_id).bind(sys_a).bind("北辰引擎")
                .execute(&mut *tx).await.map(|_| ());
            (tx, res.map_err(StoreError::from))
        })
    }).await.expect("insert entity alias");

    let mut cfg = env.engine().config.clone();
    cfg.recall_candidate_pool_limit = 1; // Force graph hits to live outside the prefetch pool.
    let eng = Engine::new(env.store.clone(), env.engine().embedder.clone(), env.engine().llm.clone(), cfg);

    // Query mentions ONLY the alias ("北辰引擎"), never the canonical name ("星环调度器").
    let res = eng.execute_tool(&owner, "memtrace_recall", &json!({
        "query": "北辰引擎 拓扑", "space_ids": [space_id], "memory_types": ["semantic"],
        "channels": ["graph"], "explain": true, "top_k": 20,
    })).await.expect("graph recall via alias");

    let items = res["results"].as_array().expect("results array");
    let ids: Vec<Uuid> = items.iter().filter_map(|x| x["revision_id"].as_str()).filter_map(|s| Uuid::parse_str(s).ok()).collect();
    assert!(ids.contains(&r1), "alias match must recall 1-hop fact r1 outside prefetch pool: {res}");
    assert!(ids.contains(&r2), "2-hop expansion via alias-matched entity must recall r2: {res}");
    for it in items {
        if let Some(rvid) = it["revision_id"].as_str() {
            if rvid == r1.to_string() || rvid == r2.to_string() {
                let cr = it["channel_ranks"].as_object().expect("channel_ranks");
                assert!(cr.contains_key("graph") && cr.keys().all(|k| k == "graph"), "graph channel rank recorded: {cr:?}");
            }
        }
    }
}

#[tokio::test]
async fn small_recall_prefetch_pool_hydrates_bm25_dense_hits_and_keeps_filters() {
    let env = spawn_env(PG17_HOST).await;
    let owner = env.owner_auth();
    let (space_id, branch_id) = env.create_space("user_profile").await;
    let subj = env.create_entity(space_id, "测试主体", "person").await;
    let other_subj = env.create_entity(space_id, "无关主体", "person").await;

    let target = write_fact(env.engine(), &owner, space_id, subj, "likes", "量子罗盘ZXQ987号手冲配方", Some("手冲配方"), None, "2026-12-05T00:00:00Z").await;
    for i in 1..=24u32 {
        write_fact(env.engine(), &owner, space_id, subj, "likes", &format!("普通咖啡豆填充记录第{i}号"), Some(&format!("填充豆{i}")), None, &format!("2026-12-05T00:01:{i:02}Z")).await;
    }

    let mut cfg = env.engine().config.clone();
    cfg.recall_candidate_pool_limit = 3;
    let eng = Engine::new(env.store.clone(), env.engine().embedder.clone(), env.engine().llm.clone(), cfg);

    // Sanity: target really lies outside the bounded prefetch window.
    let head_seq: i64 = sqlx::query_scalar("SELECT head_local_seq FROM branches WHERE space_id=$1 AND branch_id=$2")
        .bind(space_id).bind(branch_id).fetch_one(&env.store.admin_pool).await.unwrap();
    let prefetch_rows: Vec<memtrace_store::fact_view::FactView> = env.store.run_space_tx(space_id, &owner, |mut tx| {
        let limit = 3i64;
        Box::pin(async move {
            let res = memtrace_store::fact_view::query_visible_facts_limited(&mut tx, space_id, branch_id, head_seq, chrono::Utc::now(), false, &[], &[], limit).await;
            (tx, res)
        })
    }).await.expect("prefetch sample");
    assert_eq!(prefetch_rows.len(), 3, "prefetch limit respected");
    assert!(prefetch_rows.iter().all(|f| f.revision_id != target), "target fact must be outside top-3 prefetch rows");

    let r_bm = eng.execute_tool(&owner, "memtrace_recall", &json!({
        "query": "ZXQ987", "space_ids": [space_id], "memory_types": ["semantic"],
        "channels": ["bm25"], "explain": true, "top_k": 5,
    })).await.expect("bm25 recall small pool");
    let bm_ids: Vec<String> = r_bm["results"].as_array().unwrap().iter().filter_map(|x| x["revision_id"].as_str().map(str::to_string)).collect();
    assert!(bm_ids.contains(&target.to_string()), "BM25 hit outside prefetch pool must be hydrated into results: {r_bm}");

    let r_dense = eng.execute_tool(&owner, "memtrace_recall", &json!({
        "query": "量子罗盘ZXQ987号手冲配方", "space_ids": [space_id], "memory_types": ["semantic"],
        "channels": ["dense"], "explain": true, "top_k": 5,
    })).await.expect("dense recall small pool");
    let d_ids: Vec<String> = r_dense["results"].as_array().unwrap().iter().filter_map(|x| x["revision_id"].as_str().map(str::to_string)).collect();
    assert!(d_ids.contains(&target.to_string()), "dense hit outside prefetch pool must be hydrated into results: {r_dense}");

    let r_filtered = eng.execute_tool(&owner, "memtrace_recall", &json!({
        "query": "ZXQ987", "space_ids": [space_id], "memory_types": ["semantic"],
        "channels": ["bm25"], "predicates": ["lives_in"], "explain": true, "top_k": 10,
    })).await.expect("filtered recall");
    let f_ids: Vec<String> = r_filtered["results"].as_array().unwrap().iter().filter_map(|x| x["revision_id"].as_str().map(str::to_string)).collect();
    assert!(!f_ids.contains(&target.to_string()), "hydrated channel hits must still obey predicates filter: {r_filtered}");

    let r_subj_filtered = eng.execute_tool(&owner, "memtrace_recall", &json!({
        "query": "ZXQ987", "space_ids": [space_id], "memory_types": ["semantic"],
        "channels": ["bm25"], "subject_entity_ids": [other_subj.to_string()], "explain": true, "top_k": 10,
    })).await.expect("subject filtered recall");
    let s_ids: Vec<String> = r_subj_filtered["results"].as_array().unwrap().iter().filter_map(|x| x["revision_id"].as_str().map(str::to_string)).collect();
    assert!(!s_ids.contains(&target.to_string()), "hydrated channel hits must still obey subject_entity_ids filter: {r_subj_filtered}");
}
