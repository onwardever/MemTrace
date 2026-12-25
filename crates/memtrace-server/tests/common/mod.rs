#![allow(dead_code)]

use std::sync::Arc;

use serde_json::{json, Value};
use tempfile::TempDir;
use uuid::Uuid;

use memtrace_core::types::ScopeName;
use memtrace_server::app::{build_runtime_with_store, store_config_for};
use memtrace_server::{AppState, MemTraceConfig};
use memtrace_store::spaces::default_predicates;
use memtrace_store::{AuthContext, Store, StoreError};
use sqlx::postgres::PgPoolOptions;

pub const PG17_HOST: &str = "memtrace-pg17";
pub const PG18_HOST: &str = "memtrace-pg18";
pub const OWNER_TOKEN: &str = "mt-test-owner-token-9f8e7d6c5b4a3210";

pub struct TestEnv {
    pub state: Arc<AppState>,
    pub store: Arc<Store>,
    pub tenant_id: Uuid,
    pub db_name: String,
    pub pg_host: String,
    pub tmp: TempDir,
}

impl TestEnv {
    pub fn engine(&self) -> &memtrace_store::Engine {
        &self.state.engine
    }

    pub fn owner_auth(&self) -> AuthContext {
        let mut a = AuthContext::new(self.tenant_id, "local:owner", ScopeName::all().iter().copied()).expect("owner auth");
        a.persona_transfer_authorized = true;
        a
    }

    pub fn auth_for(&self, principal: &str, scopes: &[ScopeName]) -> AuthContext {
        AuthContext::new(self.tenant_id, principal, scopes.to_vec()).expect("valid principal")
    }

    pub async fn create_space(&self, kind: &str) -> (Uuid, Uuid) {
        let out = self.state.engine.create_space(&self.owner_auth(), kind, &json!({})).await.expect("create space");
        (
            Uuid::parse_str(out["space_id"].as_str().unwrap()).unwrap(),
            Uuid::parse_str(out["branch_id"].as_str().unwrap()).unwrap(),
        )
    }

    pub async fn grant(&self, space_id: Uuid, principal: &str, scopes: &[ScopeName]) {
        self.state
            .engine
            .grant_space_scope_admin(space_id, self.tenant_id, principal, scopes)
            .await
            .expect("grant space scope");
    }

    pub async fn create_entity(&self, space_id: Uuid, name: &str, entity_type: &str) -> Uuid {
        let eid = Uuid::now_v7();
        let nm = name.to_string();
        let et = entity_type.to_string();
        self.store
            .run_in_tenant_tx(&self.owner_auth(), |mut tx| {
                Box::pin(async move {
                    let res = memtrace_store::Engine::ensure_entity(&mut tx, space_id, eid, &et, &nm).await;
                    (tx, res)
                })
            })
            .await
            .expect("ensure entity")
    }

    pub async fn call(&self, auth: &AuthContext, tool: &str, input: Value) -> Value {
        self.state.engine.execute_tool(auth, tool, &input).await.unwrap_or_else(|e| {
            panic!("tool {tool} failed: {} (code={}, is_protocol={}) input={input}", e.public_message(), e.code, e.is_protocol)
        })
    }

    pub async fn call_err(&self, auth: &AuthContext, tool: &str, input: Value) -> StoreError {
        match self.state.engine.execute_tool(auth, tool, &input).await {
            Ok(v) => panic!("expected {tool} to fail, got {v}"),
            Err(e) => e,
        }
    }

    pub async fn run_worker(&self) -> usize {
        self.state.engine.process_jobs_once("test-worker", 128).await.expect("process jobs")
    }

    pub async fn issue_token(&self, principal: &str, scopes: &[ScopeName], persona_transfer: bool, space_ids: Option<Vec<Uuid>>) -> String {
        let raw = format!("mtk_test_{}", Uuid::now_v7().simple());
        let hash = memtrace_store::authz::sha256_hex_tag(&raw);
        let scope_strs: Vec<String> = scopes.iter().map(|s| s.as_str().to_string()).collect();
        if persona_transfer {
            // Persona transfer for API keys is granted through config tokens in tests; DB keys stay non-persona by default.
        }
        sqlx::query(
            "INSERT INTO api_keys (tenant_id, key_id, key_hash, principal_id, scopes, space_ids, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, clock_timestamp() + interval '2 hours')",
        )
        .bind(self.tenant_id)
        .bind(Uuid::now_v7())
        .bind(&hash)
        .bind(principal)
        .bind(&scope_strs)
        .bind(&space_ids)
        .execute(&self.store.admin_pool)
        .await
        .expect("insert api key");
        raw
    }

    pub async fn start_http(&self) -> HttpHandle {
        start_http_for(self.state.clone()).await
    }
}

pub struct HttpHandle {
    pub base_url: String,
    pub join: tokio::task::JoinHandle<()>,
}

impl Drop for HttpHandle {
    fn drop(&mut self) {
        self.join.abort();
    }
}

pub async fn start_http_for(state: Arc<AppState>) -> HttpHandle {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    let base_url = format!("http://{addr}");
    let mut cfg = state.cfg.clone();
    cfg.public_base_url = base_url.clone();
    let state = Arc::new(AppState {
        store: state.store.clone(),
        engine: state.engine.clone(),
        transfer: state.transfer.clone(),
        auth: state.auth.clone(),
        cfg,
        metrics: state.metrics.clone(),
    });
    let app = memtrace_server::http::build_router(state);
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    HttpHandle { base_url: format!("http://{addr}"), join }
}

pub async fn spawn_env(pg_host: &str) -> TestEnv {
    let admin_url = format!("postgres://postgres:postgres@{pg_host}:5432/postgres");
    let admin_pool = PgPoolOptions::new().max_connections(2).connect(&admin_url).await.expect("connect cluster admin");
    let db_name = format!("mt_it_{}", &Uuid::new_v4().simple().to_string()[..18]);
    sqlx::query(&format!("CREATE DATABASE \"{db_name}\"")).execute(&admin_pool).await.expect("create test database");

    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = MemTraceConfig {
        database_url: format!("postgres://postgres:postgres@{pg_host}:5432/{db_name}"),
        local_bearer_token: Some(OWNER_TOKEN.to_string()),
        enable_worker: false,
        allow_loopback_anonymous: false,
        extracted_wait_ms: 2500,
        data_residency_local_only: true,
        data_dir: tmp.path().join("data"),
        ..MemTraceConfig::default()
    };

    let store = Store::connect(store_config_for(&cfg)).await.expect("store connect");
    store.migrate().await.expect("migrate");
    let state = build_runtime_with_store(cfg, store.clone(), false).await.expect("build runtime");
    let tenant_id = state.cfg.default_tenant_id;

    TestEnv { state, store, tenant_id, db_name, pg_host: pg_host.to_string(), tmp }
}

pub async fn seed_predicates(env: &TestEnv, space_id: Uuid) {
    // create_space already seeds default predicates via RLS; helper asserts they exist.
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM predicate_defs WHERE space_id=$1")
        .bind(space_id).fetch_one(&env.store.admin_pool).await.unwrap_or(0);
    assert_eq!(count as usize, default_predicates().len(), "default predicates seeded");
}
