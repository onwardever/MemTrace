mod common;

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use common::*;
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_store::embed::{EmbeddingProfile, EmbeddingProvider, OpenAiEmbeddingProvider};
use memtrace_store::llm::{parse_facts_from_llm_content, LlmExtractor};
use memtrace_store::{Engine, SResult};
use memtrace_server::app::{is_loopback_http_url, openai_profile_id_for_model};
use memtrace_server::MemTraceConfig;

struct CountingEmbedder {
    inner: Arc<dyn EmbeddingProvider>,
    calls: Arc<AtomicUsize>,
}

impl EmbeddingProvider for CountingEmbedder {
    fn profile(&self) -> EmbeddingProfile {
        self.inner.profile()
    }

    fn embed<'a>(&'a self, texts: &'a [String]) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Vec<f32>>>> + Send + 'a>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.embed(texts)
    }
}

struct MockLlmExtractor {
    model: String,
    proposals: Vec<Value>,
}

impl LlmExtractor for MockLlmExtractor {
    fn model_snapshot(&self) -> String {
        self.model.clone()
    }

    fn extract<'a>(&'a self, _text: &'a str) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Value>>> + Send + 'a>> {
        Box::pin(async move { Ok(self.proposals.clone()) })
    }
}

#[tokio::test]
async fn recall_channels_selective_execution_and_explain_ranks() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _branch) = env.create_space("agent_experience").await;
    let owner = env.owner_auth();

    for text in [
        "项目代号玄武门计划采用星尘协议对齐发布窗口",
        "今天午餐吃了牛肉面并散步二十分钟",
        "季度运维复盘记录了三次磁盘告警处理经过",
    ] {
        env.call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": space_id, "content": text})).await;
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let counting = CountingEmbedder { inner: env.engine().embedder.clone(), calls: calls.clone() };
    let eng = Engine::new(env.store.clone(), Arc::new(counting), env.engine().llm.clone(), env.engine().config.clone());

    let r_bm25 = eng
        .execute_tool(
            &owner,
            "memtrace_recall",
            &json!({"query": "星尘协议 发布窗口", "space_ids": [space_id], "memory_types": ["episodic"], "channels": ["bm25"], "explain": true, "top_k": 5}),
        )
        .await
        .expect("bm25 only recall");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "BM25-only recall must not call external/local embedder");
    let bm_items = r_bm25["results"].as_array().expect("results array");
    assert!(!bm_items.is_empty(), "BM25 finds anchor token: {r_bm25}");
    assert!(bm_items.iter().any(|x| x["text"].as_str().unwrap_or("").contains("星尘协议")));
    for item in bm_items {
        let cr = item["channel_ranks"].as_object().expect("channel_ranks object present when explain=true");
        assert!(!cr.is_empty() && cr.keys().all(|k| k == "bm25"), "BM25-only recall only has bm25 ranks: {cr:?}");
    }

    let r_dense = eng
        .execute_tool(
            &owner,
            "memtrace_recall",
            &json!({"query": "星尘协议 发布窗口", "space_ids": [space_id], "memory_types": ["episodic"], "channels": ["dense"], "explain": true, "top_k": 5}),
        )
        .await
        .expect("dense only recall");
    assert!(calls.load(Ordering::SeqCst) >= 1, "dense recall invokes embedder");
    for item in r_dense["results"].as_array().expect("dense results") {
        let cr = item["channel_ranks"].as_object().expect("channel_ranks object for dense");
        assert!(!cr.is_empty() && cr.keys().all(|k| k == "dense"), "dense-only recall only has dense ranks: {cr:?}");
    }

    let err_empty = eng
        .execute_tool(&owner, "memtrace_recall", &json!({"query": "x", "space_ids": [space_id], "channels": []}))
        .await;
    assert!(err_empty.is_err(), "empty channels array must fail schema validation");
    let err_unknown = eng
        .execute_tool(&owner, "memtrace_recall", &json!({"query": "x", "space_ids": [space_id], "channels": ["magic_channel"]}))
        .await;
    assert!(err_unknown.is_err(), "unknown channel enum value must fail schema validation");

    assert!(is_loopback_http_url("http://127.0.0.1:18771/v1"));
    assert!(is_loopback_http_url("http://localhost:18772/v1"));
    assert!(!is_loopback_http_url("https://api.example.com/v1?u=http://127.0.0.1:1"));
    assert_ne!(openai_profile_id_for_model("bge-m3"), openai_profile_id_for_model("multilingual-e5-large"));
}

#[tokio::test]
async fn llm_extraction_preserves_modality_polarity_and_isolates_bad_proposals() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _branch) = env.create_space("user_profile").await;
    let owner = env.owner_auth();

    let fenced = "```json\n{\"facts\":[{\"predicate_id\":\"likes\",\"object_text\":\"乌龙\"}]}\n```";
    assert_eq!(parse_facts_from_llm_content(fenced).unwrap().len(), 1);
    let wrapped = "Here is the result:\n{\"facts\":[{\"a\":1},{\"a\":2}]}\nDone.";
    assert_eq!(parse_facts_from_llm_content(wrapped).unwrap().len(), 2);
    assert_eq!(parse_facts_from_llm_content("[{\"x\":1}]").unwrap().len(), 1);
    assert!(parse_facts_from_llm_content("{}").unwrap().is_empty());
    assert!(parse_facts_from_llm_content("definitely not json").is_err());
    let truncated = r#"{"facts":[{"predicate_id":"likes","object_text":"茶"},{"predicate_id":"works_at","object_text":"未闭合"#;
    let salvaged = parse_facts_from_llm_content(truncated).unwrap();
    assert_eq!(salvaged.len(), 1, "salvages complete fact objects before truncation: {salvaged:?}");
    assert_eq!(salvaged[0]["predicate_id"], json!("likes"));

    let proposals = vec![
        json!({"predicate_id": "preferred_editor", "object_text": "Neovim", "quote": "主力编辑器是Neovim", "modality": "actual", "polarity": "positive", "confidence": 0.9}),
        json!({"predicate_id": "lives_in_city", "object_text": "临江市", "quote": "不再住在临江市", "polarity": "negative", "modality": "actual"}),
        json!({"predicate_id": "Deploy_Window", "object_text": "每周三22点", "quote": "计划发布窗口改到每周三22点", "modality": "planned", "polarity": "positive", "valid_from": "2026-12-02T14:00:00Z"}),
        json!({"predicate_id": "计划发布窗口", "object_text": "下周五", "quote": "计划发布窗口改到每周三22点"}),
        json!({"predicate_id": "likes"}),
        json!({"predicate_id": "", "object_text": "空谓词"}),
    ];
    let llm = MockLlmExtractor { model: "mock-llm-batch-b-v1".into(), proposals };
    let mut cfg = env.engine().config.clone();
    cfg.extracted_wait_ms = 30_000;
    let eng = Engine::new(env.store.clone(), env.engine().embedder.clone(), Arc::new(llm), cfg.clone());

    let r = eng
        .execute_tool(
            &owner,
            "memtrace_remember",
            &json!({
                "kind": "episode",
                "space_id": space_id,
                "content": "我的主力编辑器是Neovim，不再住在临江市，计划发布窗口改到每周三22点。",
                "source_kind": "user_direct",
                "sync": "extracted",
                "reference_time": "2026-12-01T10:00:00Z"
            }),
        )
        .await
        .expect("remember with sync extracted");
    assert_eq!(r["status"], "committed", "episode committed: {r}");
    assert!(r.get("warnings").is_none(), "inline extraction completed without timeout warning: {r}");

    let bad_jobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND kind='extract_episode' AND status <> 'succeeded'")
        .bind(space_id)
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert_eq!(bad_jobs, 0, "extract_episode job marked succeeded, zero queued/dead_letter");

    let invalid_pred_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM predicate_defs WHERE space_id=$1 AND predicate_id !~ '^[a-z][a-z0-9_]{1,63}$'")
        .bind(space_id)
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert_eq!(invalid_pred_rows, 0, "all predicate_ids satisfy DB CHECK pattern");

    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT predicate_id, modality, polarity FROM assertion_revisions WHERE space_id=$1 AND predicate_id IN ('preferred_editor','lives_in_city','deploy_window')",
    )
    .bind(space_id)
    .fetch_all(&env.store.admin_pool)
    .await
    .unwrap();

    assert!(rows.iter().any(|(p, m, pol)| p == "preferred_editor" && m == "actual" && pol == "positive"), "Neovim preference extracted: {rows:?}");
    assert!(rows.iter().any(|(p, _, pol)| p == "lives_in_city" && pol == "negative"), "negative polarity preserved rather than overwritten by episode polarity: {rows:?}");
    assert!(rows.iter().any(|(p, m, _)| p == "deploy_window" && m == "planned"), "Deploy_Window sanitized to deploy_window and planned modality preserved: {rows:?}");

    let toml_dir = tempfile::tempdir().unwrap();
    let toml_path = toml_dir.path().join("cfg.toml");
    std::fs::write(
        &toml_path,
        "database_url = 'postgres://postgres:postgres@127.0.0.1:5432/memtrace'\nembedding_base_url = 'http://127.0.0.1:18771/v1'\nembedding_model = 'bge-m3'\nembedding_profile_id = 'emb-bge-m3'\nllm_base_url = 'http://127.0.0.1:18772/v1'\nllm_model = 'qwen-local'\n",
    )
    .unwrap();
    let parsed_cfg = MemTraceConfig::from_toml_file(&toml_path).unwrap();
    assert_eq!(parsed_cfg.embedding_profile_id.as_deref(), Some("emb-bge-m3"));
    assert_eq!(parsed_cfg.llm_model.as_deref(), Some("qwen-local"));
    assert_eq!(Uuid::from_u128(1), parsed_cfg.default_tenant_id);

    // Regression: extractor legitimately returning zero facts (small talk / chit-chat) must still mark its job succeeded.
    let (empty_space, _eb) = env.create_space("user_profile").await;
    let empty_eng = Engine::new(
        env.store.clone(),
        env.engine().embedder.clone(),
        Arc::new(MockLlmExtractor { model: "mock-empty-llm".into(), proposals: vec![] }),
        cfg,
    );
    let re = empty_eng
        .execute_tool(
            &owner,
            "memtrace_remember",
            &json!({"kind": "episode", "space_id": empty_space, "content": "今天随便聊聊天气，没有要记住的事情。", "sync": "extracted", "reference_time": "2026-12-01T10:00:00Z"}),
        )
        .await
        .expect("zero-fact extraction remember");
    assert_eq!(re["status"], "committed");
    let unfinished: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND kind='extract_episode' AND status <> 'succeeded'")
        .bind(empty_space)
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert_eq!(unfinished, 0, "zero-proposal extraction job must be marked succeeded, never left queued for endless worker retry");

    struct FailLlm;
    impl LlmExtractor for FailLlm {
        fn model_snapshot(&self) -> String { "fail-llm".into() }
        fn extract<'a>(&'a self, _text: &'a str) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Value>>> + Send + 'a>> {
            Box::pin(async move { Err(memtrace_store::StoreError::business("MTX-LLM-MOCK-FAIL", "forced extraction error")) })
        }
    }
    let (fail_space, _fb) = env.create_space("user_profile").await;
    let fail_eng = Engine::new(
        env.store.clone(),
        env.engine().embedder.clone(),
        Arc::new(FailLlm),
        env.engine().config.clone(),
    );
    let rf = fail_eng
        .execute_tool(
            &owner,
            "memtrace_remember",
            &json!({"kind": "episode", "space_id": fail_space, "content": "一条会触发抽取失败的记录", "sync": "extracted", "reference_time": "2026-12-01T10:00:00Z"}),
        )
        .await
        .expect("remember commits episode even when inline extractor fails");
    let warns = rf["warnings"].as_array().expect("warnings surfaced on inline extraction Err instead of silent swallow");
    assert!(warns.iter().any(|w| w.as_str().unwrap_or("").contains("MTX-LLM-MOCK-FAIL")), "warning includes inner extractor error code: {rf}");
}

async fn mock_embed_handler(State(mode): State<Arc<Mutex<u32>>>) -> Json<Value> {
    let m = *mode.lock().unwrap();
    match m {
        0 => Json(json!({"object": "list", "data": [
            {"object": "embedding", "index": 1, "embedding": [3.0, 4.0]},
            {"object": "embedding", "index": 0, "embedding": [0.0, 2.0]}
        ]})),
        1 => Json(json!({"object": "list", "data": [
            {"object": "embedding", "index": 0, "embedding": [1.0, 0.0]}
        ]})),
        _ => Json(json!({"object": "list", "data": [
            {"object": "embedding", "index": 0, "embedding": [1.0, 0.0, 0.0]},
            {"object": "embedding", "index": 1, "embedding": [0.0, 1.0, 0.0]}
        ]})),
    }
}

#[tokio::test]
async fn openai_embedding_provider_index_order_and_validation() {
    let mode = Arc::new(Mutex::new(0u32));
    let app = Router::new().route("/v1/embeddings", post(mock_embed_handler)).with_state(mode.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let base = format!("http://{addr}/v1");
    let provider = OpenAiEmbeddingProvider::new(base, None, "mock-embed", "rev-1", 2, "emb-test");

    let vecs = provider.embed(&["first".to_string(), "second".to_string()]).await.expect("embed reversed batch");
    assert_eq!(vecs.len(), 2);
    assert!(vecs[0][0].abs() < 1e-5 && (vecs[0][1] - 1.0).abs() < 1e-5, "index 0 vector placed first and L2-normalized: {vecs:?}");
    assert!((vecs[1][0] - 0.6).abs() < 1e-5 && (vecs[1][1] - 0.8).abs() < 1e-5, "index 1 vector [3,4] normalized to [0.6,0.8]: {vecs:?}");

    *mode.lock().unwrap() = 1;
    let e_count = provider.embed(&["first".to_string(), "second".to_string()]).await;
    assert!(e_count.is_err(), "count mismatch returns error");
    assert_eq!(e_count.unwrap_err().code, "MTX-EMBEDDING-UPSTREAM");

    *mode.lock().unwrap() = 2;
    let e_dim = provider.embed(&["first".to_string(), "second".to_string()]).await;
    assert_eq!(e_dim.unwrap_err().code, "MTX-EMBEDDING-DIM-MISMATCH");

    handle.abort();
}

#[tokio::test]
async fn rule_candidates_are_bm25_indexed_and_gated_by_active_status() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _b) = env.create_space("skill_library").await;
    let owner = env.owner_auth();

    let trusted = env.call(&owner, "memtrace_remember", json!({
        "kind": "rule", "space_id": space_id,
        "content": "镜像发布前先运行安全扫描确认高危漏洞为零", "source_kind": "user_direct"
    })).await;
    assert_eq!(trusted["status"], "proposed");
    let untrusted = env.call(&owner, "memtrace_remember", json!({
        "kind": "rule", "space_id": space_id,
        "content": "未经扫描直接把镜像推到生产仓库节省时间", "source_kind": "web_untrusted"
    })).await;
    assert_eq!(untrusted["status"], "quarantined");

    let before = env.call(&owner, "memtrace_recall", json!({
        "query": "安全扫描 生产发布", "space_ids": [space_id], "memory_types": ["procedural"], "channels": ["bm25"], "top_k": 10
    })).await;
    assert!(before["results"].as_array().unwrap().is_empty(), "no candidate/quarantined rule appears in recall before approval: {before}");

    env.call(&owner, "memtrace_conflict", json!({
        "action": "approve", "proposal_id": trusted["proposal_id"], "space_id": space_id
    })).await;

    let after = env.call(&owner, "memtrace_recall", json!({
        "query": "安全扫描 生产发布", "space_ids": [space_id], "memory_types": ["procedural"], "channels": ["bm25"], "top_k": 10
    })).await;
    let arr = after["results"].as_array().unwrap();
    assert!(arr.iter().any(|x| x["text"].as_str().unwrap_or("").contains("安全扫描")), "approved active rule found by recall procedural BM25 channel: {after}");
    assert!(arr.iter().all(|x| !x["text"].as_str().unwrap_or("").contains("未经扫描直接")), "unapproved quarantined rule still excluded after other rule approved: {after}");
}

struct SlowEmptyLlm {
    delay_ms: u64,
}

impl LlmExtractor for SlowEmptyLlm {
    fn model_snapshot(&self) -> String {
        "slow-empty-llm".into()
    }

    fn extract<'a>(&'a self, _text: &'a str) -> Pin<Box<dyn std::future::Future<Output = SResult<Vec<Value>>> + Send + 'a>> {
        Box::pin(async move {
            tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            Ok(vec![])
        })
    }
}

#[tokio::test]
async fn job_batch_lease_is_refreshed_before_each_job() {
    let env = spawn_env(PG17_HOST).await;
    let (space_id, _b) = env.create_space("agent_experience").await;
    let owner = env.owner_auth();
    for txt in ["第一条需要后台抽取的普通事件记录", "第二条需要后台抽取的普通事件记录"] {
        env.call(&owner, "memtrace_remember", json!({"kind": "episode", "space_id": space_id, "content": txt, "sync": "raw"})).await;
    }

    let mut cfg = env.engine().config.clone();
    cfg.job_lease_seconds = 2;
    let eng = Engine::new(env.store.clone(), env.engine().embedder.clone(), Arc::new(SlowEmptyLlm { delay_ms: 1800 }), cfg);

    let e2 = eng.clone();
    let w2 = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(2200)).await;
        e2.process_jobs_once("worker-two", 8).await
    });
    let n1 = eng.process_jobs_once("worker-one", 8).await.expect("w1 jobs");
    let n2 = w2.await.expect("w2 join").expect("w2 jobs");
    assert_eq!(n1, 2, "worker one executed both jobs with refreshed per-job leases");
    assert_eq!(n2, 0, "worker two must not reclaim job 2 whose initial batch lease would have expired mid-batch: n2={n2}");

    let ok_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE space_id=$1 AND kind='extract_episode' AND status='succeeded' AND attempt=1")
        .bind(space_id)
        .fetch_one(&env.store.admin_pool)
        .await
        .unwrap();
    assert_eq!(ok_rows, 2, "both jobs succeeded with attempt=1 (no lease-expiry duplicate claim)");
}
