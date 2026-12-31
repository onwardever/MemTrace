use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use memtrace_core::signing::{hex_lower, verify_hmac_ticket};
use rand_core::{OsRng, RngCore};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::authz::AuthContext;
use crate::error::{StoreError, SResult};

pub const MIGRATION_0001: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0001_initial_draft.sql"));
pub const MIGRATION_0002: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0002_runtime_extensions.sql"));
pub const MIGRATION_0003: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0003_security_and_branch_episodes.sql"));
pub const MIGRATION_0004: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0004_reliability_and_sharding.sql"));
pub const MIGRATION_0005: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0005_consolidation_and_recall_indexes.sql"));
pub const MIGRATION_0006: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0006_non_superuser_connect_grants.sql"));
pub const MIGRATION_0007: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0007_memory_control.sql"));
pub const MIGRATION_0008: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0008_progressive_blocks.sql"));
pub const MIGRATION_0009: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0009_retention_sensitivity_access.sql"));
pub const MIGRATION_0010: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations/0010_adjudications.sql"));

#[derive(Clone)]
pub struct ShardPools {
    pub app_pool: PgPool,
    pub admin_pool: PgPool,
}

#[derive(Clone)]
pub struct SpacePoolCacheEntry {
    pub pools: ShardPools,
    pub is_local: bool,
    pub epoch: u64,
}

#[derive(Clone, Debug)]
pub struct StoreConfig {
    pub database_url: String,
    pub app_database_url: Option<String>,
    pub max_connections: u32,
    pub statement_timeout_ms: u64,
    pub hmac_key_hex: Option<String>,
    pub default_tenant_id: Uuid,
}

impl StoreConfig {
    pub fn from_url(url: &str) -> Self {
        Self {
            database_url: url.to_string(),
            app_database_url: None,
            max_connections: 16,
            statement_timeout_ms: 15_000,
            hmac_key_hex: None,
            default_tenant_id: Uuid::from_u128(1),
        }
    }
}

pub struct Store {
    pub admin_pool: PgPool,
    pub app_pool: PgPool,
    pub ticket_key: Vec<u8>,
    pub config: StoreConfig,
    pub space_pool_cache: moka::sync::Cache<String, SpacePoolCacheEntry>,
    pub shard_pools: std::sync::Arc<tokio::sync::RwLock<std::collections::HashMap<String, ShardPools>>>,
    pub shard_pool_init_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    pub space_pool_epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl Store {
    pub async fn connect(config: StoreConfig) -> SResult<Arc<Self>> {
        let timeout_str = config.statement_timeout_ms.to_string();
        let admin_opts = PgConnectOptions::from_str(&config.database_url)
            .map_err(|e| StoreError::internal(format!("invalid database url: {e}")))?
            .statement_cache_capacity(0);
        let admin_timeout = timeout_str.clone();
        let admin_pool = PgPoolOptions::new()
            .max_connections(config.max_connections.clamp(2, 64))
            .acquire_timeout(Duration::from_secs(15))
            .after_connect(move |conn: &mut PgConnection, _meta| {
                let s = admin_timeout.clone();
                Box::pin(async move {
                    sqlx::query("SELECT set_config('statement_timeout', $1, false)").bind(s).execute(&mut *conn).await?;
                    Ok(())
                })
            })
            .connect_with(admin_opts.clone())
            .await?;

        if !all_migrations_applied(&admin_pool).await? {
            ensure_roles_and_migrations(&admin_pool, &admin_opts).await?;
        }

        let hmac_key = match &config.hmac_key_hex {
            Some(h) => hex_decode(h)?,
            None => {
                let row = sqlx::query("SELECT hmac_key FROM memtrace_private.key_store WHERE id = 1")
                    .fetch_optional(&admin_pool)
                    .await?;
                match row {
                    Some(r) => r.try_get::<Vec<u8>, _>("hmac_key")?,
                    None => {
                        let mut key = vec![0u8; 32];
                        OsRng.fill_bytes(&mut key);
                        sqlx::query("INSERT INTO memtrace_private.key_store (id, hmac_key, key_version) VALUES (1, $1, 'v1') ON CONFLICT (id) DO NOTHING")
                            .bind(&key)
                            .execute(&admin_pool)
                            .await?;
                        let r = sqlx::query("SELECT hmac_key FROM memtrace_private.key_store WHERE id = 1")
                            .fetch_one(&admin_pool)
                            .await?;
                        r.try_get::<Vec<u8>, _>("hmac_key")?
                    }
                }
            }
        };

        let app_url = config.app_database_url.clone().unwrap_or_else(|| config.database_url.clone());
        let app_opts = PgConnectOptions::from_str(&app_url)
            .map_err(|e| StoreError::internal(format!("invalid app database url: {e}")))?
            .statement_cache_capacity(0);
        let app_timeout = timeout_str;
        let app_pool = PgPoolOptions::new()
            .max_connections(config.max_connections)
            .acquire_timeout(Duration::from_secs(15))
            .after_connect(move |conn: &mut PgConnection, _meta| {
                let s = app_timeout.clone();
                Box::pin(async move {
                    sqlx::query("SELECT set_config('statement_timeout', $1, false)").bind(s).execute(&mut *conn).await?;
                    sqlx::query("SET ROLE memtrace_app").execute(&mut *conn).await?;
                    Ok(())
                })
            })
            .connect_with(app_opts)
            .await?;

        let space_pool_cache = moka::sync::Cache::builder()
            .max_capacity(50_000)
            .time_to_live(Duration::from_secs(2))
            .build();

        Ok(Arc::new(Self {
            admin_pool,
            app_pool,
            ticket_key: hmac_key,
            config,
            space_pool_cache,
            shard_pools: std::sync::Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            shard_pool_init_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            space_pool_epoch: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1)),
        }))
    }

    pub async fn migrate(&self) -> SResult<Vec<String>> {
        if all_migrations_applied(&self.admin_pool).await? {
            return Ok(Vec::new());
        }
        run_migrations(&self.admin_pool).await
    }

    pub fn invalidate_space_pool_cache(&self, space_id: Uuid) {
        self.space_pool_cache.invalidate(&space_id.to_string());
    }

    pub fn invalidate_all_space_pool_caches(&self) {
        self.space_pool_epoch.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub async fn run_in_tenant_tx<T, F, Fut>(&self, auth: &AuthContext, make_fut: F) -> SResult<T>
    where
        F: FnOnce(sqlx::Transaction<'static, sqlx::Postgres>) -> Fut,
        Fut: std::future::Future<Output = (sqlx::Transaction<'static, sqlx::Postgres>, SResult<T>)> + Send,
    {
        let mut tx = self.app_pool.begin().await?;
        let ticket = auth.mint_ticket(&self.ticket_key, 120)?;
        sqlx::query("SELECT set_config('app.authz_ticket', $1, true)")
            .bind(&ticket)
            .execute(&mut *tx)
            .await?;
        let (tx_back, res) = make_fut(tx).await;
        match res {
            Ok(val) => {
                tx_back.commit().await?;
                Ok(val)
            }
            Err(e) => {
                let _ = tx_back.rollback().await;
                Err(e)
            }
        }
    }

    pub async fn run_space_tx<T, F, Fut>(&self, space_id: Uuid, auth: &AuthContext, make_fut: F) -> SResult<T>
    where
        F: FnOnce(sqlx::Transaction<'static, sqlx::Postgres>) -> Fut,
        Fut: std::future::Future<Output = (sqlx::Transaction<'static, sqlx::Postgres>, SResult<T>)> + Send,
    {
        let (pools, _) = self.resolve_space_pool_set(space_id).await?;
        let mut tx = pools.app_pool.begin().await?;
        let ticket = auth.mint_ticket(&self.ticket_key, 120)?;
        sqlx::query("SELECT set_config('app.authz_ticket', $1, true)")
            .bind(&ticket)
            .execute(&mut *tx)
            .await?;
        let (tx_back, res) = make_fut(tx).await;
        match res {
            Ok(val) => {
                tx_back.commit().await?;
                Ok(val)
            }
            Err(e) => {
                let _ = tx_back.rollback().await;
                Err(e)
            }
        }
    }

    pub async fn run_tx_on_pool<T, F, Fut>(&self, pool: &PgPool, auth: &AuthContext, make_fut: F) -> SResult<T>
    where
        F: FnOnce(sqlx::Transaction<'static, sqlx::Postgres>) -> Fut,
        Fut: std::future::Future<Output = (sqlx::Transaction<'static, sqlx::Postgres>, SResult<T>)> + Send,
    {
        let mut tx = pool.begin().await?;
        let ticket = auth.mint_ticket(&self.ticket_key, 120)?;
        sqlx::query("SELECT set_config('app.authz_ticket', $1, true)")
            .bind(&ticket)
            .execute(&mut *tx)
            .await?;
        let (tx_back, res) = make_fut(tx).await;
        match res {
            Ok(val) => {
                tx_back.commit().await?;
                Ok(val)
            }
            Err(e) => {
                let _ = tx_back.rollback().await;
                Err(e)
            }
        }
    }

    pub async fn verify_ticket_in_sql(&self, auth: &AuthContext) -> SResult<Option<(Uuid, String)>> {
        let ticket = auth.mint_ticket(&self.ticket_key, 120)?;
        let mut conn = self.app_pool.acquire().await?;
        sqlx::query("SELECT set_config('app.authz_ticket', $1, true)")
            .bind(&ticket)
            .execute(&mut *conn)
            .await?;
        let row = sqlx::query("SELECT memtrace_ticket_tenant() AS t, memtrace_ticket_principal() AS p")
            .fetch_one(&mut *conn)
            .await?;
        let t: Option<Uuid> = row.try_get("t")?;
        let p: Option<String> = row.try_get("p")?;
        Ok(t.zip(p))
    }

    pub fn decode_local_ticket(&self, ticket: &str) -> Option<(String, String)> {
        verify_hmac_ticket(&self.ticket_key, ticket).map(|(t, p, _)| (t, p))
    }

    pub fn hmac_key_hex(&self) -> String {
        hex_lower(&self.ticket_key)
    }
}

pub(crate) async fn ensure_roles_and_migrations(admin_pool: &PgPool, admin_opts: &PgConnectOptions) -> SResult<()> {
    // PG advisory lock tags include dbid: locks taken in different databases do not exclude each other.
    // Lock in the shared maintenance database `postgres` via a dedicated session-level lock so callers
    // connecting to distinct fresh databases on the same cluster mutually exclude during role creation and migrations.
    let maint_opts = admin_opts.clone().database("postgres");
    let mut last_err: Option<StoreError> = None;
    for attempt in 0..5u32 {
        let mut conn = match PgConnection::connect_with(&maint_opts).await {
            Ok(c) => c,
            Err(_) => match PgConnection::connect_with(admin_opts).await {
                Ok(c) => c,
                Err(e) => {
                    last_err = Some(StoreError::from(e));
                    tokio::time::sleep(Duration::from_millis(80 * (attempt as u64 + 1))).await;
                    continue;
                }
            },
        };
        let lock_setup = async {
            sqlx::query("SET lock_timeout = '120s'").execute(&mut conn).await?;
            sqlx::query("SET statement_timeout = '600s'").execute(&mut conn).await?;
            sqlx::query("SELECT pg_advisory_lock(1295986767)").execute(&mut conn).await?;
            Ok::<(), StoreError>(())
        }
        .await;
        if let Err(e) = lock_setup {
            let _ = conn.close().await;
            last_err = Some(e);
            tokio::time::sleep(Duration::from_millis(80 * (attempt as u64 + 1))).await;
            continue;
        }

        // CREATE ROLE is transactional: commit roles in autocommit on this dedicated connection BEFORE running
        // migrations on admin_pool so other sessions see the committed roles and skip CREATE ROLE in 0001.
        let role_res = sqlx::raw_sql("DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='memtrace_app') THEN CREATE ROLE memtrace_app NOLOGIN NOBYPASSRLS; END IF; IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='memtrace_migrator') THEN CREATE ROLE memtrace_migrator NOLOGIN BYPASSRLS; END IF; END $$;")
            .execute(&mut conn)
            .await;
        let mig_res = match role_res {
            Ok(_) => run_migrations(admin_pool).await.map(|_| ()),
            Err(e) => Err(StoreError::from(e)),
        };
        let _ = sqlx::query("SELECT pg_advisory_unlock(1295986767)").execute(&mut conn).await;
        let _ = conn.close().await;

        match mig_res {
            Ok(()) => return Ok(()),
            Err(e) => {
                let conflict_race = e.code == "MTX-ALREADY-EXISTS"
                    || e.message.contains("(23505)")
                    || e.message.contains("(40P01)")
                    || e.message.contains("(40001)");
                last_err = Some(e);
                if !conflict_race || attempt >= 4 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100 * (attempt as u64 + 1))).await;
            }
        }
    }
    Err(last_err.unwrap_or_else(|| StoreError::internal("failed to initialize roles/migrations")))
}

async fn all_migrations_applied(pool: &PgPool) -> SResult<bool> {
        let has_t: bool = sqlx::query_scalar("SELECT to_regclass('public._memtrace_migrations') IS NOT NULL")
            .fetch_one(pool).await?;
        if !has_t {
            return Ok(false);
        }
        let versions: Vec<String> = ALL_MIGRATIONS.iter().map(|(v, _)| (*v).to_string()).collect();
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public._memtrace_migrations WHERE version = ANY($1)")
            .bind(&versions).fetch_one(pool).await?;
        Ok(n >= ALL_MIGRATIONS.len() as i64)
    }

pub(crate) const ALL_MIGRATIONS: &[(&str, &str)] = &[
    ("0001_initial_draft", MIGRATION_0001),
    ("0002_runtime_extensions", MIGRATION_0002),
    ("0003_security_and_branch_episodes", MIGRATION_0003),
    ("0004_reliability_and_sharding", MIGRATION_0004),
    ("0005_consolidation_and_recall_indexes", MIGRATION_0005),
    ("0006_non_superuser_connect_grants", MIGRATION_0006),
    ("0007_memory_control", MIGRATION_0007),
    ("0008_progressive_blocks", MIGRATION_0008),
    ("0009_retention_sensitivity_access", MIGRATION_0009),
    ("0010_adjudications", MIGRATION_0010),
];

pub(crate) async fn run_migrations(admin_pool: &PgPool) -> SResult<Vec<String>> {
    let mut applied = Vec::new();
    let mut tx = admin_pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(772314001)").execute(&mut *tx).await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS public._memtrace_migrations (version text PRIMARY KEY, applied_at timestamptz NOT NULL DEFAULT clock_timestamp())")
        .execute(&mut *tx)
        .await?;

    for &(version, sql) in ALL_MIGRATIONS.iter() {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public._memtrace_migrations WHERE version = $1)")
            .bind(version)
            .fetch_one(&mut *tx)
            .await?;
        if exists {
            continue;
        }
        let cleaned = strip_outer_tx(sql);
        sqlx::raw_sql(&cleaned).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO public._memtrace_migrations (version) VALUES ($1)")
            .bind(version)
            .execute(&mut *tx)
            .await?;
        applied.push(version.to_string());
    }
    tx.commit().await?;
    Ok(applied)
}

fn hex_decode(s: &str) -> SResult<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return Err(StoreError::internal("hex key must have even length"));
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for i in (0..s.len()).step_by(2) {
        let hi = (bytes[i] as char).to_digit(16).ok_or_else(|| StoreError::internal("bad hex"))?;
        let lo = (bytes[i + 1] as char).to_digit(16).ok_or_else(|| StoreError::internal("bad hex"))?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

fn strip_outer_tx(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    for line in sql.lines() {
        let t = line.trim();
        if t.eq_ignore_ascii_case("BEGIN;") || t.eq_ignore_ascii_case("COMMIT;") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}
