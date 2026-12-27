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
pub struct ConsoleConfig {
    pub enabled: bool,
    pub static_dir: Option<PathBuf>,
    pub cors_allowed_origins: Vec<String>,
    pub oidc_public_client_id: Option<String>,
    pub oidc_scopes: String,
}

impl Default for ConsoleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            static_dir: None,
            cors_allowed_origins: Vec::new(),
            oidc_public_client_id: None,
            oidc_scopes: "openid profile".to_string(),
        }
    }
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
    pub s3: Option<memtrace_core::s3::S3Config>,
    pub transfer_allow_private_http: bool,
    pub transfer_allowed_http_hosts: Vec<String>,
    pub consolidate_interval_seconds: i64,
    pub consolidate_min_new_changes: i64,
    pub consolidate_auto_mode: String,
    pub recall_candidate_pool_limit: i64,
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
    pub console: ConsoleConfig,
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
            s3: None,
            transfer_allow_private_http: false,
            transfer_allowed_http_hosts: Vec::new(),
            consolidate_interval_seconds: 3600,
            consolidate_min_new_changes: 10,
            consolidate_auto_mode: "propose".into(),
            recall_candidate_pool_limit: 5000,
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
            console: ConsoleConfig::default(),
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
        if let Ok(v) = std::env::var("MEMTRACE_SIGNING_KEY_PEM") {
            if v.contains("PRIVATE KEY") {
                self.signing_private_key_pem = Some(v);
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_AGE_PASSPHRASE") {
            if !v.is_empty() {
                self.age_passphrase = Some(v);
            }
        }

        fn read_secret_file(var: &str) -> Option<String> {
            if let Ok(p) = std::env::var(var) {
                if !p.trim().is_empty() {
                    match std::fs::read_to_string(&p) {
                        Ok(s) => {
                            let t = s.trim().to_string();
                            if !t.is_empty() { return Some(t); }
                        }
                        Err(e) => tracing::warn!(var = %var, error = %e, "secret _FILE read failed"),
                    }
                }
            }
            None
        }
        if let Some(v) = read_secret_file("DATABASE_URL_FILE") {
            self.database_url = v;
        }
        if let Some(v) = read_secret_file("MEMTRACE_APP_DATABASE_URL_FILE") {
            self.app_database_url = Some(v);
        }
        if let Some(v) = read_secret_file("MEMTRACE_BEARER_TOKEN_FILE") {
            self.local_bearer_token = Some(v);
        }
        if let Some(v) = read_secret_file("MEMTRACE_AGE_PASSPHRASE_FILE") {
            self.age_passphrase = Some(v);
        }
        if let Ok(v) = std::env::var("MEMTRACE_CONSOLIDATE_INTERVAL_SECONDS") {
            if let Ok(n) = v.trim().parse::<i64>() { self.consolidate_interval_seconds = n.clamp(0, 86_400 * 30); }
        }
        if let Ok(v) = std::env::var("MEMTRACE_CONSOLIDATE_MIN_NEW_CHANGES") {
            if let Ok(n) = v.trim().parse::<i64>() { self.consolidate_min_new_changes = n.clamp(1, 1_000_000); }
        }
        if let Ok(v) = std::env::var("MEMTRACE_CONSOLIDATE_AUTO_MODE") {
            let m = v.trim().to_lowercase();
            if m == "propose" || m == "commit" { self.consolidate_auto_mode = m; }
        }
        if let Ok(v) = std::env::var("MEMTRACE_RECALL_CANDIDATE_POOL_LIMIT") {
            if let Ok(n) = v.trim().parse::<i64>() { self.recall_candidate_pool_limit = n.clamp(1, 200_000); }
        }
        if let Ok(v) = std::env::var("MEMTRACE_TRANSFER_ALLOW_PRIVATE_HTTP") {
            self.transfer_allow_private_http = matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "on");
        }
        if let Ok(v) = std::env::var("MEMTRACE_TRANSFER_ALLOWED_HTTP_HOSTS") {
            let hosts: Vec<String> = v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
            if !hosts.is_empty() {
                self.transfer_allowed_http_hosts = hosts;
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_ALLOW_UNSIGNED_IMPORT") {
            self.allow_unsigned_import = matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "on");
        }
        if let Ok(v) = std::env::var("MEMTRACE_PINNED_SIGNER_KEY_IDS") {
            let ids: Vec<String> = v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
            if !ids.is_empty() {
                self.pinned_signer_key_ids = ids;
            }
        }
        for pem_source in [
            std::env::var("MEMTRACE_TRUSTED_PUBLIC_KEYS_PEM").ok(),
            std::env::var("MEMTRACE_TRUSTED_PUBLIC_KEYS_FILE").ok().and_then(|p| std::fs::read_to_string(p).ok()),
        ].into_iter().flatten() {
            for block in extract_public_key_pem_blocks(&pem_source) {
                if !self.trusted_public_keys_pem.contains(&block) {
                    self.trusted_public_keys_pem.push(block);
                }
            }
        }
        let s3_endpoint = std::env::var("MEMTRACE_S3_ENDPOINT").ok().filter(|s| !s.trim().is_empty()).or_else(|| self.s3.as_ref().map(|s| s.endpoint.clone()).filter(|s| !s.is_empty()));
        if let Some(ep) = s3_endpoint {
            let bucket = std::env::var("MEMTRACE_S3_BUCKET").ok().filter(|s| !s.trim().is_empty()).or_else(|| self.s3.as_ref().map(|s| s.bucket.clone())).unwrap_or_default();
            let access_key = std::env::var("MEMTRACE_S3_ACCESS_KEY").ok().filter(|s| !s.trim().is_empty()).or_else(|| self.s3.as_ref().map(|s| s.access_key.clone())).unwrap_or_default();
            let secret_key = std::env::var("MEMTRACE_S3_SECRET_KEY").ok().filter(|s| !s.trim().is_empty()).or_else(|| self.s3.as_ref().map(|s| s.secret_key.clone())).unwrap_or_default();
            if !bucket.is_empty() && !access_key.is_empty() && !secret_key.is_empty() {
                let region = std::env::var("MEMTRACE_S3_REGION").ok().filter(|s| !s.trim().is_empty()).or_else(|| self.s3.as_ref().map(|s| s.region.clone()).filter(|s| !s.is_empty())).unwrap_or_else(|| "us-east-1".into());
                let prefix = std::env::var("MEMTRACE_S3_PREFIX").ok().filter(|s| !s.trim().is_empty()).or_else(|| self.s3.as_ref().map(|s| s.prefix.clone()).filter(|s| !s.is_empty())).unwrap_or_else(|| "memtrace".into());
                self.s3 = Some(memtrace_core::s3::S3Config { endpoint: ep, bucket, region, access_key, secret_key, prefix });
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
        if let Ok(v) = std::env::var("MEMTRACE_CONSOLE_ENABLED") {
            if matches!(v.as_str(), "0" | "false" | "FALSE" | "no") {
                self.console.enabled = false;
            } else if matches!(v.as_str(), "1" | "true" | "TRUE" | "yes") {
                self.console.enabled = true;
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_CONSOLE_STATIC_DIR") {
            if !v.trim().is_empty() {
                self.console.static_dir = Some(PathBuf::from(v.trim()));
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_CONSOLE_CORS_ORIGINS") {
            self.console.cors_allowed_origins = v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
        if let Ok(v) = std::env::var("MEMTRACE_CONSOLE_OIDC_CLIENT_ID") {
            if !v.trim().is_empty() {
                self.console.oidc_public_client_id = Some(v.trim().to_string());
            }
        }
        if let Ok(v) = std::env::var("MEMTRACE_CONSOLE_OIDC_SCOPES") {
            if !v.trim().is_empty() {
                self.console.oidc_scopes = v.trim().to_string();
            }
        }
    }

    pub fn validate_console(&self) -> anyhow::Result<()> {
        for origin in &self.console.cors_allowed_origins {
            if origin.is_empty() || origin.contains('*') || origin.chars().any(char::is_whitespace) {
                anyhow::bail!("console.cors_allowed_origins must contain exact origins without wildcards or whitespace");
            }
            http::HeaderValue::from_str(origin).map_err(|_| anyhow::anyhow!("invalid CORS origin header value"))?;
        }
        Ok(())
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

fn extract_public_key_pem_blocks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let begin = "-----BEGIN PUBLIC KEY-----";
    let end = "-----END PUBLIC KEY-----";
    let mut rest = text;
    while let Some(b) = rest.find(begin) {
        let after = &rest[b..];
        if let Some(e) = after.find(end) {
            out.push(after[..e + end.len()].to_string());
            rest = &after[e + end.len()..];
        } else {
            break;
        }
    }
    out
}
