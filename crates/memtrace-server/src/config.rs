use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiTokenEntry {
    pub token: String,
    pub principal: String,
    #[serde(default)]
    pub tenant_id: Option<Uuid>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub persona_transfer: bool,
    #[serde(default)]
    pub space_ids: Option<Vec<Uuid>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JwtAuthConfig {
    #[serde(default)]
    pub issuer: Option<String>,
    #[serde(default)]
    pub audience: Option<String>,
    #[serde(default)]
    pub jwks_json: Option<Value>,
    #[serde(default)]
    pub jwks_url: Option<String>,
    #[serde(default)]
    pub default_scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MemTraceConfig {
    pub database_url: String,
    pub app_database_url: Option<String>,
    pub listen: String,
    pub public_base_url: String,
    pub default_tenant_id: Uuid,
    pub local_bearer_token: Option<String>,
    pub allow_loopback_anonymous: bool,
    pub api_tokens: Vec<ApiTokenEntry>,
    pub jwt: Option<JwtAuthConfig>,
    pub data_dir: PathBuf,
    pub signing_private_key_pem: Option<String>,
    pub signing_private_key_file: Option<PathBuf>,
    pub pinned_signer_key_ids: Vec<String>,
    pub trusted_public_keys_pem: Vec<String>,
    pub allow_unsigned_import: bool,
    pub age_passphrase: Option<String>,
    pub embedding_base_url: Option<String>,
    pub embedding_api_key: Option<String>,
    pub embedding_model: Option<String>,
    pub embedding_profile_id: Option<String>,
    pub llm_base_url: Option<String>,
    pub llm_api_key: Option<String>,
    pub llm_model: Option<String>,
    pub data_residency_local_only: bool,
    pub max_connections: u32,
    pub statement_timeout_ms: u64,
    pub extracted_wait_ms: u64,
    pub job_lease_seconds: i64,
    pub enable_worker: bool,
    pub worker_poll_ms: u64,
    pub origin_namespace: String,
    pub allowed_hosts_extra: Vec<String>,
    pub hnsw_ef_search: i32,
    pub max_partial_hnsw_indexes: i64,
}

impl Default for MemTraceConfig {
    fn default() -> Self {
        Self {
            database_url: "postgres://postgres:postgres@127.0.0.1:5432/memtrace".into(),
            app_database_url: None,
            listen: "127.0.0.1:8765".into(),
            public_base_url: "http://127.0.0.1:8765".into(),
            default_tenant_id: Uuid::from_u128(1),
            local_bearer_token: None,
            allow_loopback_anonymous: false,
            api_tokens: Vec::new(),
            jwt: None,
            data_dir: PathBuf::from("./data"),
            signing_private_key_pem: None,
            signing_private_key_file: None,
            pinned_signer_key_ids: Vec::new(),
            trusted_public_keys_pem: Vec::new(),
            allow_unsigned_import: false,
            age_passphrase: None,
            embedding_base_url: None,
            embedding_api_key: None,
            embedding_model: None,
            embedding_profile_id: None,
            llm_base_url: None,
            llm_api_key: None,
            llm_model: None,
            data_residency_local_only: true,
            max_connections: 16,
            statement_timeout_ms: 15_000,
            extracted_wait_ms: 1500,
            job_lease_seconds: 180,
            enable_worker: true,
            worker_poll_ms: 400,
            origin_namespace: "memtrace-local-default".into(),
            allowed_hosts_extra: Vec::new(),
            hnsw_ef_search: 256,
            max_partial_hnsw_indexes: 256,
        }
    }
}

impl MemTraceConfig {
    pub fn from_toml_file(path: &std::path::Path) -> anyhow::Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        let mut cfg: Self = toml::from_str(&raw)?;
        cfg.apply_env_overrides();
        Ok(cfg)
    }

    pub fn apply_env_overrides(&mut self) {
        if let Ok(v) = std::env::var("DATABASE_URL") {
            if !v.is_empty() {
                self.database_url = v;
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_APP_DATABASE_URL") {
            if !v.is_empty() {
                self.app_database_url = Some(v);
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_LISTEN") {
            if !v.is_empty() {
                self.listen = v;
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_PUBLIC_BASE_URL") {
            if !v.is_empty() {
                self.public_base_url = v;
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_BEARER_TOKEN") {
            if !v.is_empty() {
                self.local_bearer_token = Some(v);
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_ALLOW_ANONYMOUS") {
            self.allow_loopback_anonymous = matches!(v.as_str(), "1" | "true" | "TRUE" | "yes");
        }
        if let Ok(v) = std::env::var("MEMTRACE_HNSW_EF_SEARCH") {
            if let Ok(n) = v.trim().parse::<i32>() {
                if n >= 32 {
                    self.hnsw_ef_search = n.clamp(32, 2000);
                }
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_MAX_PARTIAL_HNSW_INDEXES") {
            if let Ok(n) = v.trim().parse::<i64>() {
                if n >= 0 {
                    self.max_partial_hnsw_indexes = n.clamp(0, 100_000);
                }
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_DATA_DIR") {
            if !v.is_empty() {
                self.data_dir = PathBuf::from(v);
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_SIGNING_KEY_FILE") {
            if !v.is_empty() {
                self.signing_private_key_file = Some(PathBuf::from(v));
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_AGE_PASSPHRASE") {
            if !v.is_empty() {
                self.age_passphrase = Some(v);
            }
        }
        if let Ok(v) = std::env::var("OPENAI_BASE_URL") {
            if !v.is_empty() && self.embedding_base_url.is_none() {
                self.embedding_base_url = Some(v);
            }
        }
        if let Ok(v) = std::env::var("OPENAI_API_KEY") {
            if !v.is_empty() {
                if self.embedding_api_key.is_none() {
                    self.embedding_api_key = Some(v.clone());
                }
                if self.llm_api_key.is_none() {
                    self.llm_api_key = Some(v);
                }
            }
        }
        for (env_key, slot) in [
            ("MEMTRACE_EMBEDDING_BASE_URL", &mut self.embedding_base_url),
            ("MEMTRACE_EMBEDDING_API_KEY", &mut self.embedding_api_key),
            ("MEMTRACE_EMBEDDING_MODEL", &mut self.embedding_model),
            ("MEMTRACE_EMBEDDING_PROFILE_ID", &mut self.embedding_profile_id),
            ("MEMTRACE_LLM_BASE_URL", &mut self.llm_base_url),
            ("MEMTRACE_LLM_API_KEY", &mut self.llm_api_key),
            ("MEMTRACE_LLM_MODEL", &mut self.llm_model),
        ] {
            if let Ok(v) = std::env::var(env_key) {
                if !v.is_empty() {
                    *slot = Some(v);
                }
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_JOB_LEASE_SECONDS") {
            if let Ok(n) = v.trim().parse::<i64>() {
                if n >= 5 {
                    self.job_lease_seconds = n.clamp(5, 86400);
                }
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_EXTRACTED_WAIT_MS") {
            if let Ok(n) = v.trim().parse::<u64>() {
                if n >= 100 {
                    self.extracted_wait_ms = n.clamp(100, 3_600_000);
                }
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_DATA_RESIDENCY_LOCAL_ONLY") {
            if matches!(v.as_str(), "0" | "false" | "FALSE" | "no") {
                self.data_residency_local_only = false;
            } else if matches!(v.as_str(), "1" | "true" | "TRUE" | "yes") {
                self.data_residency_local_only = true;
            }
        }
    }

    pub fn resolve_signing_pem(&self) -> Option<String> {
        if let Some(pem) = &self.signing_private_key_pem {
            return Some(pem.clone());
        }
        if let Some(p) = &self.signing_private_key_file {
            if let Ok(s) = std::fs::read_to_string(p) {
                return Some(s);
            }
        }
        None
    }
}
