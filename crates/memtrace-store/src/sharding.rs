use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgConnection, PgPool, Row};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::error::{StoreError, SResult};
use crate::pool::Store;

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
}

#[derive(Clone)]
pub struct ShardPoolRouter {
    pub store: Arc<Store>,
    pools: Arc<RwLock<HashMap<String, PgPool>>>,
}

impl ShardPoolRouter {
    pub fn new(store: Arc<Store>) -> Self {
        Self { store, pools: Arc::new(RwLock::new(HashMap::new())) }
    }

    pub async fn route_info(&self, space_id: Uuid, consistency: &str) -> SResult<ShardRouteInfo> {
        self.store.resolve_space_routing(space_id, consistency).await
    }

    pub async fn route_pool(&self, space_id: Uuid, consistency: &str) -> SResult<(ShardRouteInfo, PgPool)> {
        let info = self.store.resolve_space_routing(space_id, consistency).await?;
        let (host, port): (String, u16) = match info.selected_endpoint.as_str() {
            "ro" => match (&info.ro_host, info.ro_port) {
                (Some(h), Some(p)) => (h.clone(), p as u16),
                _ => match (&info.rw_host, info.rw_port) {
                    (Some(h), Some(p)) => (h.clone(), p as u16),
                    _ => return Ok((info, self.store.app_pool.clone())),
                },
            },
            _ => match (&info.rw_host, info.rw_port) {
                (Some(h), Some(p)) => (h.clone(), p as u16),
                _ => return Ok((info, self.store.app_pool.clone())),
            },
        };

        let local_opts = PgConnectOptions::from_str(&self.store.config.database_url)
            .map_err(|e| StoreError::internal(format!("bad local database url: {e}")))?;
        let local_host = local_opts.get_host().to_string();
        let local_port = local_opts.get_port();

        if host == local_host && port == local_port {
            return Ok((info, self.store.app_pool.clone()));
        }

        let user = local_opts.get_username().to_string();
        let db = local_opts.get_database().map(str::to_string).unwrap_or_else(|| "memtrace".into());
        let key = format!("{user}@{host}:{port}/{db}");

        if let Some(p) = self.pools.read().await.get(&key) {
            return Ok((info, p.clone()));
        }

        let opts = local_opts.clone().host(&host).port(port).statement_cache_capacity(0);
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .after_connect(|conn: &mut PgConnection, _meta| {
                Box::pin(async move {
                    sqlx::query("SET ROLE memtrace_app").execute(&mut *conn).await?;
                    Ok(())
                })
            })
            .connect_with(opts)
            .await?;

        self.pools.write().await.insert(key, pool.clone());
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
        Ok(we)
    }
}

impl Store {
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
            "SELECT m.shard_group_id, m.write_epoch AS map_epoch, m.state AS map_state,
                    g.rw_host, g.rw_port, g.ro_host, g.ro_port, g.state AS group_state, g.az
             FROM shard_map m JOIN shard_groups g ON g.group_id=m.shard_group_id
             WHERE m.tenant_id=$1 AND m.placement_shard_group=$2",
        )
        .bind(tenant_id).bind(psg).fetch_optional(&self.admin_pool).await?;

        let (sgid, sstate, rw_h, rw_p, ro_h, ro_p, gstate) = match mrow {
            Some(r) => (
                Some(r.try_get::<i32, _>("shard_group_id")?),
                Some(r.try_get::<String, _>("map_state")?),
                Some(r.try_get::<String, _>("rw_host")?),
                Some(r.try_get::<i32, _>("rw_port")?),
                Some(r.try_get::<String, _>("ro_host")?),
                Some(r.try_get::<i32, _>("ro_port")?),
                Some(r.try_get::<String, _>("group_state")?),
            ),
            None => (None, None, None, None, None, None, None),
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
        })
    }
}
