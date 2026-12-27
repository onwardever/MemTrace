use std::pin::Pin;
use std::sync::{Arc, RwLock};

use moka::sync::Cache;
use serde_json::Value;

use memtrace_core::schemas::SchemaRegistry;

use crate::authz::AuthContext;
use crate::embed::EmbeddingProvider;
use crate::error::{StoreError, SResult};
use crate::llm::LlmExtractor;
use crate::pool::Store;

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub public_base_url: String,
    pub extracted_wait_ms: u64,
    pub job_lease_seconds: i64,
    pub max_branch_depth: i64,
    pub data_residency_local_only: bool,
    pub default_tenant_id: uuid::Uuid,
    pub small_space_exact_threshold: i64,
    pub hnsw_ef_search: i32,
    pub partial_hnsw_build_enabled: bool,
    pub max_partial_hnsw_indexes: i64,
    pub s3: Option<memtrace_core::s3::S3Config>,
    pub consolidate_interval_seconds: i64,
    pub consolidate_min_new_changes: i64,
    pub consolidate_auto_mode: String,
    pub recall_candidate_pool_limit: i64,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            public_base_url: "http://127.0.0.1:8765".into(),
            extracted_wait_ms: 1500,
            job_lease_seconds: 180,
            max_branch_depth: 8,
            data_residency_local_only: true,
            default_tenant_id: uuid::Uuid::from_u128(1),
            small_space_exact_threshold: 4096,
            hnsw_ef_search: 256,
            partial_hnsw_build_enabled: true,
            max_partial_hnsw_indexes: 256,
            s3: None,
            consolidate_interval_seconds: 3600,
            consolidate_min_new_changes: 10,
            consolidate_auto_mode: "propose".into(),
            recall_candidate_pool_limit: 5000,
        }
    }
}

pub fn partial_hnsw_index_name(tenant_id: uuid::Uuid, space_id: uuid::Uuid) -> String {
    let tag = memtrace_core::hash::sha_tag(format!("{tenant_id}:{space_id}").as_bytes());
    let hex = tag.strip_prefix("sha256:").unwrap_or(&tag);
    format!("idx_emb_hnsw_{}", &hex[..24])
}

pub trait TransferHandler: Send + Sync {
    fn handle_transfer<'a>(&'a self, auth: &'a AuthContext, input: &'a Value) -> Pin<Box<dyn std::future::Future<Output = SResult<Value>> + Send + 'a>>;
}

pub struct Engine {
    pub store: Arc<Store>,
    pub embedder: Arc<dyn EmbeddingProvider>,
    pub llm: Arc<dyn LlmExtractor>,
    pub config: EngineConfig,
    pub entity_cache: Cache<String, Value>,
    pub predicate_cache: Cache<String, Value>,
    pub vector_count_cache: Cache<String, i64>,
    pub partial_hnsw_enqueue_cache: Cache<String, bool>,
    pub transfer_handler: RwLock<Option<Arc<dyn TransferHandler>>>,
}

impl Engine {
    pub fn new(
        store: Arc<Store>,
        embedder: Arc<dyn EmbeddingProvider>,
        llm: Arc<dyn LlmExtractor>,
        config: EngineConfig,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            embedder,
            llm,
            config,
            entity_cache: Cache::builder().max_capacity(50_000).build(),
            predicate_cache: Cache::builder().max_capacity(20_000).build(),
            vector_count_cache: Cache::builder().max_capacity(20_000).time_to_live(std::time::Duration::from_secs(2)).build(),
            partial_hnsw_enqueue_cache: Cache::builder().max_capacity(20_000).time_to_live(std::time::Duration::from_secs(60)).build(),
            transfer_handler: RwLock::new(None),
        })
    }

    pub fn set_transfer_handler(&self, handler: Arc<dyn TransferHandler>) {
        if let Ok(mut w) = self.transfer_handler.write() {
            *w = Some(handler);
        }
    }

    pub async fn execute_tool(&self, auth: &AuthContext, tool: &str, input: &Value) -> SResult<Value> {
        let reg = SchemaRegistry::global();
        let input_errors = reg.validate_tool_input(tool, input).map_err(StoreError::from)?;
        if !input_errors.is_empty() {
            return Err(StoreError::invalid_params(format!("tool input schema violations: {}", input_errors.join("; "))));
        }

        let mut attempt = 0u32;
        let out = loop {
            attempt += 1;
            match self.dispatch_tool(auth, tool, input).await {
                Err(e) if attempt < 12 && (e.retryable
                    || (e.code == "MTX-WRITE-FENCED" && e.latest.as_ref().and_then(|v| v.get("state")).and_then(Value::as_str) == Some("read_only"))) => {
                    if e.code == "MTX-WRITE-FENCED" {
                        self.store.invalidate_all_space_pool_caches();
                    }
                    tokio::time::sleep(std::time::Duration::from_millis((2u64 << attempt.min(6)).min(200))).await;
                    continue;
                }
                r => break r,
            }
        }?;
        self.finish_validate(tool, input, out)
    }

    async fn dispatch_tool(&self, auth: &AuthContext, tool: &str, input: &Value) -> SResult<Value> {
        match tool {
            "memtrace_context" => self.tool_context(auth, input).await,
            "memtrace_recall" => self.tool_recall(auth, input).await,
            "memtrace_remember" => self.tool_remember(auth, input).await,
            "memtrace_correct" => self.tool_correct(auth, input).await,
            "memtrace_feedback" => self.tool_feedback(auth, input).await,
            "memtrace_procedure" => self.tool_procedure(auth, input).await,
            "memtrace_mount" => self.tool_mount(auth, input).await,
            "memtrace_branch" => self.tool_branch(auth, input).await,
            "memtrace_consolidate" => self.tool_consolidate(auth, input).await,
            "memtrace_conflict" => self.tool_conflict(auth, input).await,
            "memtrace_inspect" => self.tool_inspect(auth, input).await,
            "memtrace_transfer" => {
                let handler = self.transfer_handler.read().ok().and_then(|h| h.clone());
                match handler {
                    Some(h) => h.handle_transfer(auth, input).await,
                    None => Err(StoreError::business("MTX-NOT-CONFIGURED", "transfer service not registered")),
                }
            }
            _ => Err(StoreError::invalid_params(format!("unknown tool '{tool}'"))),
        }
    }

    fn finish_validate(&self, tool: &str, _input: &Value, out: Value) -> SResult<Value> {
        let output_errors = SchemaRegistry::global().validate_tool_output(tool, &out).map_err(StoreError::from)?;
        if !output_errors.is_empty() {
            return Err(StoreError::internal(format!("internal output schema violation for {tool}: {}", output_errors.join("; "))));
        }
        Ok(out)
    }
}
