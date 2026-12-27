use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::authz::AuthContext;
use crate::engine::Engine;
use crate::error::{StoreError, SResult};
use crate::facts::upsert_embedding_row;

struct SpaceSeqRow {
    space_id: Uuid,
    tenant_id: Uuid,
    change_seq: i64,
}

async fn list_spaces_with_seq(pool: &PgPool) -> SResult<Vec<SpaceSeqRow>> {
    let mut tx = pool.begin().await?;
    let rows = sqlx::query(
        "SELECT s.space_id, s.tenant_id, s.change_seq FROM spaces s \
         JOIN space_routing r ON r.tenant_id=s.tenant_id AND r.space_id=s.space_id \
         WHERE r.state='active' ORDER BY s.space_id",
    )
    .fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(rows.into_iter().map(|r| SpaceSeqRow {
        space_id: r.get("space_id"),
        tenant_id: r.get("tenant_id"),
        change_seq: r.get("change_seq"),
    }).collect())
}

async fn consolidation_due(pool: &PgPool, space_id: Uuid, tenant_id: Uuid, interval_secs: i64, min_new_changes: i64, current_change_seq: i64) -> SResult<bool> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "SELECT (last_consolidated_at IS NULL OR EXTRACT(EPOCH FROM (clock_timestamp() - last_consolidated_at)) >= $3) AS interval_ok, \
         last_space_seq FROM consolidation_state WHERE tenant_id=$1 AND space_id=$2",
    )
    .bind(tenant_id).bind(space_id).bind(interval_secs).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    match row {
        None => Ok(current_change_seq >= min_new_changes.max(1)),
        Some(r) => {
            let interval_ok: bool = r.get("interval_ok");
            let last_seq: i64 = r.get("last_space_seq");
            Ok(interval_ok && current_change_seq - last_seq >= min_new_changes.max(1))
        }
    }
}

impl Engine {
    pub async fn enqueue_periodic_consolidation(&self) -> SResult<usize> {
        let interval_secs = self.config.consolidate_interval_seconds;
        if interval_secs <= 0 {
            return Ok(0);
        }
        let min_changes = self.config.consolidate_min_new_changes.max(1);
        let mode = match self.config.consolidate_auto_mode.as_str() {
            "commit" => "commit",
            _ => "propose",
        };
        let epoch_bucket = chrono::Utc::now().timestamp().div_euclid(interval_secs);
        let pools = self.store.list_all_shard_admin_pools().await?;
        let mut enqueued = 0usize;

        for (label, pool) in pools {
            let is_meta_pool = label.starts_with("local:");
            let spaces = list_spaces_with_seq(&pool).await?;
            for sp in spaces {
                if is_meta_pool {
                    let (_p, is_local) = self.store.resolve_space_app_pool(sp.space_id).await?;
                    if !is_local {
                        continue;
                    }
                }
                let due = consolidation_due(&pool, sp.space_id, sp.tenant_id, interval_secs, min_changes, sp.change_seq).await?;
                if !due {
                    continue;
                }
                let dedupe_key = format!("auto-consolidate:{epoch_bucket}");
                let jid = Uuid::now_v7();
                let input = json!({
                    "mode": mode,
                    "kinds": ["observations", "profiles", "dedupe", "hierarchy"],
                    "min_root_verified": 5,
                    "auto": true,
                    "max_change_seq": sp.change_seq,
                });
                let mut tx = pool.begin().await?;
                let res = sqlx::query(
                    "INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) \
                     VALUES ($1, $2, $3, 'consolidate', $4, $5, 3) ON CONFLICT DO NOTHING",
                )
                .bind(sp.tenant_id).bind(sp.space_id).bind(jid).bind(&dedupe_key).bind(&input)
                .execute(&mut *tx).await?;
                tx.commit().await?;
                enqueued += res.rows_affected() as usize;
            }
        }
        Ok(enqueued)
    }

    pub async fn run_reembed_space(&self, auth: &AuthContext, space_id: Uuid, batch_size: i64, max_items: i64, cleanup_stale: bool) -> SResult<Value> {
        let batch_size = batch_size.clamp(1, 1024);
        let max_items = max_items.max(1);
        let prof = self.embedder.profile().model_profile_id;
        let mut total_processed = 0i64;

        while total_processed < max_items {
            let remaining_cap = max_items - total_processed;
            let fetch_lim = batch_size.min(remaining_cap);
            let prof_q = prof.clone();
            let items: Vec<(String, Uuid, String)> = self.store.run_space_tx(space_id, auth, |mut tx| {
                Box::pin(async move {
                    let prof = prof_q;
                    let res = (async {
                        let rows = sqlx::query(
                            "SELECT 'assertion_revision' AS kind, r.revision_id AS id, r.assertion_statement AS txt \
                             FROM assertion_revisions r WHERE r.space_id=$1 AND COALESCE(r.assertion_statement, '') <> '' AND NOT EXISTS ( \
                               SELECT 1 FROM embeddings_mp_default e WHERE e.space_id=r.space_id AND e.model_profile_id=$2 \
                                 AND e.source_item_kind='assertion_revision' AND e.source_item_id=r.revision_id) \
                             UNION ALL \
                             SELECT 'episode' AS kind, ep.episode_id AS id, (ep.content->>'inline_text') AS txt \
                             FROM episodes ep WHERE ep.space_id=$1 AND ep.erased_at IS NULL AND COALESCE(ep.content->>'inline_text', '') <> '' AND NOT EXISTS ( \
                               SELECT 1 FROM embeddings_mp_default e WHERE e.space_id=ep.space_id AND e.model_profile_id=$2 \
                                 AND e.source_item_kind='episode' AND e.source_item_id=ep.episode_id) \
                             LIMIT $3",
                        )
                        .bind(space_id).bind(&prof).bind(fetch_lim)
                        .fetch_all(&mut *tx).await?;
                        let mut v = Vec::new();
                        for r in rows {
                            v.push((r.get::<String, _>("kind"), r.get::<Uuid, _>("id"), r.get::<String, _>("txt")));
                        }
                        Ok(v)
                    }).await;
                    (tx, res)
                })
            }).await?;

            if items.is_empty() {
                break;
            }
            let texts: Vec<String> = items.iter().map(|(_, _, t)| t.clone()).collect();
            let vecs = self.embedder.embed(&texts).await?;
            if vecs.len() != items.len() {
                return Err(StoreError::internal(format!("embedder returned {} vectors for {} texts", vecs.len(), items.len())));
            }

            self.store.run_space_tx(space_id, auth, |mut tx| {
                let prof_c = prof.clone();
                let items_c: Vec<(String, Uuid, String)> = items.clone();
                Box::pin(async move {
                    let res = (async {
                        // Remove stale-content vectors for these exact source items under current profile first, then upsert fresh rows.
                        for ((kind, id, _txt), vec) in items_c.iter().zip(vecs.iter()) {
                            let (rep_kind, source_kind) = match kind.as_str() {
                                "episode" => ("episode_summary", "episode"),
                                _ => ("fact_text", "assertion_revision"),
                            };
                            sqlx::query(
                                "DELETE FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id=$2 AND source_item_kind=$3 AND source_item_id=$4",
                            )
                            .bind(space_id).bind(&prof_c).bind(source_kind).bind(*id).execute(&mut *tx).await?;
                            upsert_embedding_row(&mut tx, space_id, &prof_c, rep_kind, *id, _txt, vec, source_kind).await?;
                        }
                        Ok(())
                    }).await;
                    (tx, res)
                })
            }).await?;

            total_processed += items.len() as i64;
            if (items.len() as i64) < fetch_lim {
                break;
            }
        }

        // Check whether more missing items remain after this slice.
        let prof_more = prof.clone();
        let has_more: bool = self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let prof = prof_more;
                let r = sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS( \
                       SELECT 1 FROM assertion_revisions r WHERE r.space_id=$1 AND COALESCE(r.assertion_statement, '') <> '' AND NOT EXISTS ( \
                         SELECT 1 FROM embeddings_mp_default e WHERE e.space_id=r.space_id AND e.model_profile_id=$2 \
                           AND e.source_item_kind='assertion_revision' AND e.source_item_id=r.revision_id) \
                       UNION ALL \
                       SELECT 1 FROM episodes ep WHERE ep.space_id=$1 AND ep.erased_at IS NULL AND COALESCE(ep.content->>'inline_text', '') <> '' AND NOT EXISTS ( \
                         SELECT 1 FROM embeddings_mp_default e WHERE e.space_id=ep.space_id AND e.model_profile_id=$2 \
                           AND e.source_item_kind='episode' AND e.source_item_id=ep.episode_id) LIMIT 1)"
                )
                .bind(space_id).bind(&prof).fetch_one(&mut *tx).await;
                (tx, r.map_err(StoreError::from))
            })
        }).await?;

        if has_more {
            let target_pool = self.store.resolve_space_admin_pool(space_id).await?;
            let mut tx = target_pool.begin().await?;
            let jid = Uuid::now_v7();
            let dedupe = format!("reembed-space:cont:{}", Uuid::now_v7().simple());
            let input = json!({
                "batch_size": batch_size, "max_items_per_job": max_items,
                "cleanup_stale_profiles": cleanup_stale,
            });
            let tid = auth.tenant_id;
            sqlx::query(
                "INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) \
                 VALUES ($1, $2, $3, 'reembed_space', $4, $5, 8)",
            )
            .bind(tid).bind(space_id).bind(jid).bind(&dedupe).bind(&input)
            .execute(&mut *tx).await
            .map_err(StoreError::from)?;
            tx.commit().await?;
        } else if cleanup_stale {
            // All items embedded under current profile: safely drop stale model_profile rows for this space.
            self.store.run_space_tx(space_id, auth, |mut tx| {
                let prof_c = prof.clone();
                Box::pin(async move {
                    let r = sqlx::query("DELETE FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id <> $2")
                        .bind(space_id).bind(&prof_c).execute(&mut *tx).await.map(|_| ());
                    (tx, r.map_err(StoreError::from))
                })
            }).await?;
        }

        Ok(json!({
            "reembedded": total_processed,
            "model_profile_id": prof,
            "has_more_remaining": has_more,
            "cleanup_stale_done": cleanup_stale && !has_more,
        }))
    }

    pub async fn enqueue_profile_reembed_jobs(&self) -> SResult<usize> {
        let prof = self.embedder.profile().model_profile_id;
        let pools = self.store.list_all_shard_admin_pools().await?;
        let mut enqueued = 0usize;

        for (label, pool) in pools {
            let is_meta_pool = label.starts_with("local:");
            let spaces = list_spaces_with_seq(&pool).await?;
            for sp in spaces {
                if is_meta_pool {
                    let (_p, is_local) = self.store.resolve_space_app_pool(sp.space_id).await?;
                    if !is_local {
                        continue;
                    }
                }
                let missing: bool = self.store.run_space_tx(sp.space_id, &AuthContext::system_worker(sp.tenant_id), |mut tx| {
                    let p = prof.clone();
                    Box::pin(async move {
                        let r = sqlx::query_scalar::<_, bool>(
                            "SELECT EXISTS( \
                               SELECT 1 FROM assertion_revisions r WHERE r.space_id=$1 AND COALESCE(r.assertion_statement, '') <> '' AND NOT EXISTS ( \
                                 SELECT 1 FROM embeddings_mp_default e WHERE e.space_id=r.space_id AND e.model_profile_id=$2 \
                                   AND e.source_item_kind='assertion_revision' AND e.source_item_id=r.revision_id) \
                               UNION ALL \
                               SELECT 1 FROM episodes ep WHERE ep.space_id=$1 AND ep.erased_at IS NULL AND COALESCE(ep.content->>'inline_text', '') <> '' AND NOT EXISTS ( \
                                 SELECT 1 FROM embeddings_mp_default e WHERE e.space_id=ep.space_id AND e.model_profile_id=$2 \
                                   AND e.source_item_kind='episode' AND e.source_item_id=ep.episode_id) LIMIT 1)"
                        )
                        .bind(sp.space_id).bind(&p).fetch_one(&mut *tx).await;
                        (tx, r.map_err(StoreError::from))
                    })
                }).await?;
                if !missing {
                    continue;
                }
                let mut tx = pool.begin().await?;
                let jid = Uuid::now_v7();
                let dedupe = format!("profile-reembed:{prof}");
                let input = json!({"batch_size": 128, "max_items_per_job": 10000, "cleanup_stale_profiles": true});
                let r = sqlx::query(
                    "INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) \
                     VALUES ($1, $2, $3, 'reembed_space', $4, $5, 8) ON CONFLICT DO NOTHING",
                )
                .bind(sp.tenant_id).bind(sp.space_id).bind(jid).bind(&dedupe).bind(&input)
                .execute(&mut *tx).await?;
                tx.commit().await?;
                enqueued += r.rows_affected() as usize;
            }
        }
        Ok(enqueued)
    }
}
