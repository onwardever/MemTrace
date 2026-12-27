use std::sync::Arc;

use memtrace_core::signing::key_id_from_public_pem;
use memtrace_mtrace::{TransferConfig, TransferService};
use memtrace_store::embed::{EmbeddingProvider, LocalFeatureHashEmbedder, OpenAiEmbeddingProvider};
use memtrace_store::llm::{LlmExtractor, OfflineHeuristicExtractor, OpenAiCompatibleExtractor};
use memtrace_store::{Engine, EngineConfig, Store, StoreConfig};

use crate::authn::AuthManager;
use crate::config::MemTraceConfig;
use crate::metrics::Metrics;

pub struct AppState {
    pub store: Arc<Store>,
    pub engine: Arc<Engine>,
    pub transfer: Arc<TransferService>,
    pub auth: Arc<AuthManager>,
    pub cfg: MemTraceConfig,
    pub metrics: Arc<Metrics>,
}

pub fn store_config_for(cfg: &MemTraceConfig) -> StoreConfig {
    let mut scfg = StoreConfig::from_url(&cfg.database_url);
    scfg.max_connections = cfg.max_connections.clamp(2, 64);
    scfg.statement_timeout_ms = cfg.statement_timeout_ms;
    scfg.app_database_url = cfg.app_database_url.clone();
    scfg.default_tenant_id = cfg.default_tenant_id;
    scfg
}

pub fn is_loopback_http_url(base: &str) -> bool {
    match reqwest::Url::parse(base) {
        Ok(u) => matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "::1" | "[::1]")),
        Err(_) => false,
    }
}

pub fn openai_profile_id_for_model(model: &str) -> String {
    let mut slug: String = model.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' }).collect();
    if slug.len() > 48 {
        slug = slug[slug.len() - 48..].to_string();
    }
    memtrace_store::embed::normalize_model_profile_id(&format!("emb_{}", slug.trim_matches('-').replace('-', "_")))
}

pub fn transfer_config_for(cfg: &MemTraceConfig) -> TransferConfig {
    let mut pinned = cfg.pinned_signer_key_ids.clone();
    for pem in &cfg.trusted_public_keys_pem {
        if let Ok(kid) = key_id_from_public_pem(pem) {
            if !pinned.contains(&kid) {
                pinned.push(kid);
            }
        }
    }
    TransferConfig {
        blob_dir: cfg.data_dir.join("blobs"),
        origin_namespace: cfg.origin_namespace.clone(),
        signing_private_key_pem: cfg.resolve_signing_pem(),
        pinned_signer_key_ids: pinned,
        allow_unsigned_import: cfg.allow_unsigned_import,
        age_passphrase: cfg.age_passphrase.clone(),
        s3: cfg.s3.clone(),
        transfer_allow_private_http: cfg.transfer_allow_private_http,
        transfer_allowed_http_hosts: cfg.transfer_allowed_http_hosts.clone(),
        ..TransferConfig::default()
    }
}

pub async fn build_runtime(mut cfg: MemTraceConfig, run_migrations: bool) -> anyhow::Result<Arc<AppState>> {
    cfg.apply_env_overrides();
    let store = Store::connect(store_config_for(&cfg)).await?;
    build_runtime_with_store(cfg, store, run_migrations).await
}

pub async fn build_runtime_with_store(cfg: MemTraceConfig, store: Arc<Store>, run_migrations: bool) -> anyhow::Result<Arc<AppState>> {
    cfg.validate_console()?;
    if cfg.listen_is_non_loopback_and_unauthenticated() {
        anyhow::bail!("non-loopback listen address requires token/JWT auth configured");
    }
    if run_migrations {
        store.migrate().await?;
        match store.ensure_shard_databases_migrated().await {
            Ok(n) if n > 0 => tracing::info!(shard_databases = n, "migrated registered shard databases"),
            Ok(_) => {}
            Err(e) => tracing::warn!(code = %e.code, error = %e.message, "shard database migration pass failed; spaces on unreachable shards will report errors until migrated"),
        }
    }

    let embedder: Arc<dyn EmbeddingProvider> = if let Some(base) = &cfg.embedding_base_url {
        if !cfg.data_residency_local_only || is_loopback_http_url(base) {
            let model = cfg.embedding_model.clone().unwrap_or_else(|| "text-embedding-3-large".into());
            let profile_id = cfg.embedding_profile_id.clone().unwrap_or_else(|| openai_profile_id_for_model(&model));
            Arc::new(OpenAiEmbeddingProvider::new(
                base.clone(),
                cfg.embedding_api_key.clone(),
                model.clone(),
                model,
                1024,
                &profile_id,
            ))
        } else {
            Arc::new(LocalFeatureHashEmbedder::default())
        }
    } else {
        Arc::new(LocalFeatureHashEmbedder::default())
    };

    let llm: Arc<dyn LlmExtractor> = match &cfg.llm_base_url {
        Some(base) if !cfg.data_residency_local_only || is_loopback_http_url(base) => {
            let model = cfg.llm_model.clone().unwrap_or_else(|| "local-model".into());
            Arc::new(OpenAiCompatibleExtractor::new(base.clone(), cfg.llm_api_key.clone(), model))
        }
        _ => Arc::new(OfflineHeuristicExtractor),
    };

    let ecfg = EngineConfig {
        public_base_url: cfg.public_base_url.clone(),
        extracted_wait_ms: cfg.extracted_wait_ms,
        job_lease_seconds: cfg.job_lease_seconds,
        data_residency_local_only: cfg.data_residency_local_only,
        default_tenant_id: cfg.default_tenant_id,
        hnsw_ef_search: cfg.hnsw_ef_search,
        max_partial_hnsw_indexes: cfg.max_partial_hnsw_indexes,
        s3: cfg.s3.clone(),
        consolidate_interval_seconds: cfg.consolidate_interval_seconds,
        consolidate_min_new_changes: cfg.consolidate_min_new_changes,
        consolidate_auto_mode: cfg.consolidate_auto_mode.clone(),
        recall_candidate_pool_limit: cfg.recall_candidate_pool_limit,
        ..EngineConfig::default()
    };
    let engine = Engine::new(store.clone(), embedder, llm, ecfg);
    let transfer = TransferService::new(engine.clone(), transfer_config_for(&cfg));
    engine.set_transfer_handler(transfer.clone());

    std::fs::create_dir_all(cfg.data_dir.join("exports"))?;
    std::fs::create_dir_all(cfg.data_dir.join("imports"))?;

    let auth = AuthManager::new(cfg.clone(), store.clone());
    let metrics = Arc::new(Metrics::new());

    Ok(Arc::new(AppState { store, engine, transfer, auth, cfg, metrics }))
}

impl MemTraceConfig {
    pub fn listen_is_non_loopback_and_unauthenticated(&self) -> bool {
        let host = if let Ok(sa) = self.listen.parse::<std::net::SocketAddr>() {
            sa.ip().to_string()
        } else if let Some(rest) = self.listen.strip_prefix('[') {
            rest.split(']').next().unwrap_or(rest).to_string()
        } else {
            self.listen.split(':').next().unwrap_or(&self.listen).to_string()
        };
        let non_loopback = if host.eq_ignore_ascii_case("localhost") {
            false
        } else if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            !ip.is_loopback()
        } else {
            true
        };
        if !non_loopback {
            return false;
        }
        let has_token = self.local_bearer_token.is_some() || !self.api_tokens.is_empty() || self.jwt.is_some();
        !has_token
    }
}
