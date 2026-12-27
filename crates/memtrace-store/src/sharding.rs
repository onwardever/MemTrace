use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, PgPool, Row};
use uuid::Uuid;

use crate::error::{StoreError, SResult};
use crate::pool::{ShardPools, SpacePoolCacheEntry, Store, StoreConfig};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShardRouteInfo {
    pub space_id: Uuid,
    pub placement_shard_group: i32,
    pub shard_group_id: Option<i32>,
    pub rw_host: Option<String>,
    pub rw_port: Option<i32>,
    pub ro_host: Option<String>,
    pub ro_port: Option<i32>,
    pub write_epoch: i64,
    pub region_epoch: i64,
    pub state: String,
    pub shard_state: Option<String>,
    pub shard_group_state: Option<String>,
    pub selected_endpoint: String,
    pub consistency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_name: Option<String>,
    #[serde(skip)]
    pub app_database_url: Option<String>,
}

#[derive(Clone)]
pub struct ShardPoolRouter {
    pub store: Arc<Store>,
}

impl ShardPoolRouter {
    pub fn new(store: Arc<Store>) -> Self {
        Self { store }
    }

    pub async fn route_info(&self, space_id: Uuid, consistency: &str) -> SResult<ShardRouteInfo> {
        self.store.resolve_space_routing(space_id, consistency).await
    }

    pub async fn route_pool(&self, space_id: Uuid, consistency: &str) -> SResult<(ShardRouteInfo, PgPool)> {
        let info = self.store.resolve_space_routing(space_id, consistency).await?;
        let pool = self.store.pool_for_route_info(&info).await?;
        Ok((info, pool))
    }

    pub async fn assert_leader_epoch(&self, space_id: Uuid, expected_epoch: i64) -> SResult<ShardRouteInfo> {
        let info = self.store.resolve_space_routing(space_id, "strict").await?;
        if info.state != "active" {
            return Err(StoreError {
                code: "MTX-EPOCH-FENCED".into(),
                message: format!("space routing state '{}' does not accept leader writes", info.state),
                retryable: false,
                is_protocol: false,
                latest: Some(serde_json::to_value(&info).unwrap_or(Value::Null)),
            });
        }
        if info.write_epoch != expected_epoch {
            return Err(StoreError {
                code: "MTX-EPOCH-FENCED".into(),
                message: format!("leader lease epoch {expected_epoch} fenced by current write_epoch {}", info.write_epoch),
                retryable: false,
                is_protocol: false,
                latest: Some(json!({"current_write_epoch": info.write_epoch, "expected_write_epoch": expected_epoch})),
            });
        }
        Ok(info)
    }

    pub async fn bump_write_epoch(&self, space_id: Uuid) -> SResult<i64> {
        let mut tx = self.store.admin_pool.begin().await?;
        let we: i64 = sqlx::query_scalar(
            "UPDATE space_routing SET write_epoch=write_epoch+1, updated_at=clock_timestamp() WHERE space_id=$1 RETURNING write_epoch",
        )
        .bind(space_id).fetch_one(&mut *tx).await?;
        sqlx::query("UPDATE spaces SET write_epoch=$2 WHERE space_id=$1").bind(space_id).bind(we).execute(&mut *tx).await?;
        tx.commit().await?;
        self.store.invalidate_space_pool_cache(space_id);
        Ok(we)
    }
}

impl Store {
    pub fn local_pool_set(&self) -> ShardPools {
        ShardPools { app_pool: self.app_pool.clone(), admin_pool: self.admin_pool.clone() }
    }

    pub async fn resolve_space_pool_set(&self, space_id: Uuid) -> SResult<(ShardPools, bool)> {
        let cache_key = space_id.to_string();
        let cur_epoch = self.space_pool_epoch.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(ent) = self.space_pool_cache.get(&cache_key) {
            if ent.epoch == cur_epoch {
                return Ok((ent.pools, ent.is_local));
            }
        }
        let info = self.resolve_space_routing(space_id, "pool").await?;
        let (pools, is_local) = self.pool_sets_for_route_info(&info).await?;
        let epoch_now = self.space_pool_epoch.load(std::sync::atomic::Ordering::Relaxed);
        self.space_pool_cache.insert(cache_key, SpacePoolCacheEntry { pools: pools.clone(), is_local, epoch: epoch_now });
        Ok((pools, is_local))
    }

    pub async fn resolve_space_app_pool(&self, space_id: Uuid) -> SResult<(PgPool, bool)> {
        let (pools, is_local) = self.resolve_space_pool_set(space_id).await?;
        Ok((pools.app_pool, is_local))
    }

    pub async fn resolve_space_admin_pool(&self, space_id: Uuid) -> SResult<PgPool> {
        let (pools, _) = self.resolve_space_pool_set(space_id).await?;
        Ok(pools.admin_pool)
    }

    pub async fn pool_for_route_info(&self, info: &ShardRouteInfo) -> SResult<PgPool> {
        let (pools, _) = self.pool_sets_for_route_info(info).await?;
        Ok(pools.app_pool)
    }

    pub async fn pool_sets_for_route_info(&self, info: &ShardRouteInfo) -> SResult<(ShardPools, bool)> {
        let (host, port): (String, u16) = match info.selected_endpoint.as_str() {
            "ro" => match (&info.ro_host, info.ro_port) {
                (Some(h), Some(p)) => (h.clone(), p as u16),
                _ => match (&info.rw_host, info.rw_port) {
                    (Some(h), Some(p)) => (h.clone(), p as u16),
                    _ => return Ok((self.local_pool_set(), true)),
                },
            },
            _ => match (&info.rw_host, info.rw_port) {
                (Some(h), Some(p)) => (h.clone(), p as u16),
                _ => return Ok((self.local_pool_set(), true)),
            },
        };

        let base_app_url = self.config.app_database_url.as_deref().unwrap_or(&self.config.database_url);
        let base_app_opts = PgConnectOptions::from_str(base_app_url)
            .map_err(|e| StoreError::internal(format!("bad base app database url: {e}")))?;

        let explicit_dsn_opts = match info.app_database_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(u) => Some(PgConnectOptions::from_str(u).map_err(|e| StoreError::internal(format!("bad shard app_database_url: {e}")))?),
            None => None,
        };

        let local_db = base_app_opts.get_database().unwrap_or("memtrace").to_string();
        let target_db = info.database_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
            .or_else(|| explicit_dsn_opts.as_ref().and_then(|o| o.get_database().map(str::to_string)))
            .unwrap_or_else(|| local_db.clone());

        let is_local_target = host == base_app_opts.get_host()
            && port == base_app_opts.get_port()
            && target_db == local_db
            && explicit_dsn_opts.is_none();

        if is_local_target {
            return Ok((self.local_pool_set(), true));
        }

        let app_opts = match explicit_dsn_opts {
            Some(o) => o.host(&host).port(port).database(&target_db),
            None => base_app_opts.clone().host(&host).port(port).database(&target_db),
        }
        .statement_cache_capacity(0);

        let key = memtrace_core::hash::sha256_hex(app_opts.to_url_lossy().as_str().as_bytes());
        let existing_opt = { self.shard_pools.read().await.get(&key).cloned() };
        if let Some(pools) = existing_opt {
            return Ok((pools, false));
        }

        let owned_lock = self.shard_pool_init_lock.clone().lock_owned().await;
        let existing_opt2 = { self.shard_pools.read().await.get(&key).cloned() };
        if let Some(pools) = existing_opt2 {
            drop(owned_lock);
            return Ok((pools, false));
        }

        let admin_base = PgConnectOptions::from_str(&self.config.database_url)
            .map_err(|e| StoreError::internal(format!("bad local database url: {e}")))?;
        let admin_opts = admin_base.host(&host).port(port).database(&target_db).statement_cache_capacity(0);
        let admin_dsn_url = admin_opts.to_url_lossy().to_string();
        let app_dsn_url = app_opts.to_url_lossy().to_string();
        let hmac_hex = memtrace_core::signing::hex_lower(&self.ticket_key);
        let max_conn = self.config.max_connections;
        let stmt_timeout_ms = self.config.statement_timeout_ms;

        let join_handle = tokio::task::spawn_blocking(move || -> SResult<ShardPools> {
            tokio::runtime::Handle::current().block_on(async move {
                let mut scfg = StoreConfig::from_url(&admin_dsn_url);
                scfg.app_database_url = Some(app_dsn_url);
                scfg.hmac_key_hex = Some(hmac_hex);
                scfg.max_connections = max_conn.clamp(2, 32);
                scfg.statement_timeout_ms = stmt_timeout_ms;
                let st = Store::connect(scfg).await?;
                {
                    let mut tx = st.admin_pool.begin().await?;
                    sqlx::query(
                        "INSERT INTO memtrace_private.key_store (id, hmac_key, key_version) VALUES (1, $1, 'v1')                          ON CONFLICT (id) DO UPDATE SET hmac_key=EXCLUDED.hmac_key",
                    )
                    .bind(&st.ticket_key)
                    .execute(&mut *tx)
                    .await?;
                    tx.commit().await?;
                }
                Ok(ShardPools { app_pool: st.app_pool.clone(), admin_pool: st.admin_pool.clone() })
            })
        });

        let pools = join_handle.await
            .map_err(|e| StoreError::internal(format!("shard pool init task join failed: {e}")))??;
        self.shard_pools.write().await.insert(key, pools.clone());
        drop(owned_lock);
        Ok((pools, false))
    }

    pub async fn resolve_space_routing(&self, space_id: Uuid, consistency: &str) -> SResult<ShardRouteInfo> {
        let srow = sqlx::query("SELECT tenant_id, placement_shard_group FROM spaces WHERE space_id=$1")
            .bind(space_id).fetch_optional(&self.admin_pool).await?
            .ok_or_else(|| StoreError::not_found(format!("space {space_id} not found for routing")))?;
        let tenant_id: Uuid = srow.try_get("tenant_id")?;
        let psg: i32 = srow.try_get("placement_shard_group")?;

        let rrow = sqlx::query("SELECT write_epoch, region_epoch, state FROM space_routing WHERE space_id=$1 AND tenant_id=$2")
            .bind(space_id).bind(tenant_id).fetch_optional(&self.admin_pool).await?;
        let (write_epoch, region_epoch, state) = match rrow {
            Some(r) => (r.try_get::<i64, _>("write_epoch")?, r.try_get::<i64, _>("region_epoch")?, r.try_get::<String, _>("state")?),
            None => (1i64, 1i64, "active".to_string()),
        };

        let mrow = sqlx::query(
            "SELECT m.shard_group_id, m.write_epoch AS map_epoch, m.state AS map_state, \
                    g.rw_host, g.rw_port, g.ro_host, g.ro_port, g.state AS group_state, g.az, g.database_name, g.app_database_url \
             FROM shard_map m JOIN shard_groups g ON g.group_id=m.shard_group_id \
             WHERE m.tenant_id=$1 AND m.placement_shard_group=$2",
        )
        .bind(tenant_id).bind(psg).fetch_optional(&self.admin_pool).await?;

        let (sgid, sstate, rw_h, rw_p, ro_h, ro_p, gstate, db_name, app_dsn) = match mrow {
            Some(r) => (
                Some(r.try_get::<i32, _>("shard_group_id")?),
                Some(r.try_get::<String, _>("map_state")?),
                Some(r.try_get::<String, _>("rw_host")?),
                Some(r.try_get::<i32, _>("rw_port")?),
                Some(r.try_get::<String, _>("ro_host")?),
                Some(r.try_get::<i32, _>("ro_port")?),
                Some(r.try_get::<String, _>("group_state")?),
                r.try_get::<Option<String>, _>("database_name")?,
                r.try_get::<Option<String>, _>("app_database_url")?,
            ),
            None => (None, None, None, None, None, None, None, None, None),
        };

        if (consistency == "strict" || consistency == "session_causal")
            && (sstate.as_deref() == Some("offline") || gstate.as_deref() == Some("offline"))
        {
            return Err(StoreError {
                code: "MTX-CONSISTENCY-UNAVAILABLE".into(),
                message: "target shard is offline; strict/causal read fails closed".into(),
                retryable: false,
                is_protocol: false,
                latest: None,
            });
        }

        let want_ro = consistency == "eventual" && ro_h.is_some();
        if consistency == "strict" && state != "active" {
            return Err(StoreError {
                code: "MTX-CONSISTENCY-UNAVAILABLE".into(),
                message: format!("strict read rejected on space routing state '{state}'"),
                retryable: true,
                is_protocol: false,
                latest: Some(json!({"state": state, "write_epoch": write_epoch})),
            });
        }

        Ok(ShardRouteInfo {
            space_id,
            placement_shard_group: psg,
            shard_group_id: sgid,
            rw_host: rw_h,
            rw_port: rw_p,
            ro_host: ro_h,
            ro_port: ro_p,
            write_epoch,
            region_epoch,
            state,
            shard_state: sstate,
            shard_group_state: gstate,
            selected_endpoint: if want_ro { "ro".into() } else { "rw".into() },
            consistency: consistency.to_string(),
            database_name: db_name,
            app_database_url: app_dsn,
        })
    }

    pub async fn ensure_shard_databases_migrated(&self) -> SResult<usize> {
        let rows = sqlx::query(
            "SELECT DISTINCT g.group_id, g.rw_host, g.rw_port, g.database_name, g.app_database_url              FROM shard_groups g JOIN shard_map m ON m.shard_group_id = g.group_id              WHERE g.state <> 'offline' ORDER BY g.group_id",
        )
        .fetch_all(&self.admin_pool)
        .await?;
        let mut count = 0usize;
        for r in rows {
            let rw_h: String = r.try_get("rw_host")?;
            let rw_p: i32 = r.try_get("rw_port")?;
            let db_name: Option<String> = r.try_get("database_name")?;
            let app_dsn: Option<String> = r.try_get("app_database_url")?;
            let info = ShardRouteInfo {
                space_id: Uuid::nil(), placement_shard_group: 0, shard_group_id: r.try_get::<i32, _>("group_id").ok(),
                rw_host: Some(rw_h), rw_port: Some(rw_p), ro_host: None, ro_port: None,
                write_epoch: 1, region_epoch: 1, state: "active".into(), shard_state: None, shard_group_state: None,
                selected_endpoint: "rw".into(), consistency: "pool".into(),
                database_name: db_name, app_database_url: app_dsn,
            };
            let (_pools, is_local) = self.pool_sets_for_route_info(&info).await?;
            if !is_local {
                count += 1;
            }
        }
        Ok(count)
    }

    pub async fn list_all_shard_admin_pools(&self) -> SResult<Vec<(String, PgPool)>> {
        let local_opts = PgConnectOptions::from_str(&self.config.database_url)
            .map_err(|e| StoreError::internal(format!("bad database_url: {e}")))?;
        let local_db = local_opts.get_database().unwrap_or("memtrace").to_string();
        let mut out: Vec<(String, PgPool)> = vec![(format!("local:{local_db}"), self.admin_pool.clone())];
        let mut seen = std::collections::HashSet::new();
        seen.insert(format!("{}:{}:{local_db}", local_opts.get_host(), local_opts.get_port()));

        let rows = sqlx::query(
            "SELECT DISTINCT g.group_id, g.rw_host, g.rw_port, g.database_name, g.app_database_url \
             FROM shard_groups g JOIN shard_map m ON m.shard_group_id = g.group_id \
             WHERE g.state <> 'offline' ORDER BY g.group_id",
        )
        .fetch_all(&self.admin_pool)
        .await?;
        for r in rows {
            let rw_h: String = r.try_get("rw_host")?;
            let rw_p: i32 = r.try_get("rw_port")?;
            let db_name: Option<String> = r.try_get("database_name")?;
            let app_dsn: Option<String> = r.try_get("app_database_url")?;
            let target_db = db_name.filter(|s| !s.is_empty())
                .or_else(|| app_dsn.as_deref().and_then(|u| PgConnectOptions::from_str(u).ok()).and_then(|o| o.get_database().map(str::to_string)))
                .unwrap_or_else(|| local_db.clone());
            let dedup = format!("{rw_h}:{rw_p}:{target_db}");
            if !seen.insert(dedup) {
                continue;
            }
            if rw_h == local_opts.get_host() && rw_p as u16 == local_opts.get_port() && target_db == local_db {
                continue;
            }
            let info = ShardRouteInfo {
                space_id: Uuid::nil(),
                placement_shard_group: 0,
                shard_group_id: r.try_get::<i32, _>("group_id").ok(),
                rw_host: Some(rw_h.clone()),
                rw_port: Some(rw_p),
                ro_host: None,
                ro_port: None,
                write_epoch: 1,
                region_epoch: 1,
                state: "active".into(),
                shard_state: None,
                shard_group_state: None,
                selected_endpoint: "rw".into(),
                consistency: "pool".into(),
                database_name: Some(target_db.clone()),
                app_database_url: app_dsn,
            };
            let (pools, is_local) = self.pool_sets_for_route_info(&info).await?;
            if !is_local {
                out.push((format!("shard:{rw_h}:{rw_p}/{target_db}"), pools.admin_pool));
            }
        }
        Ok(out)
    }
}
