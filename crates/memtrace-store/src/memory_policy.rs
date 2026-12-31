use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::memory_policy::access_multiplier;

use crate::error::SResult;

const SENS_CASE_SQL: &str = "CASE sensitivity WHEN 'pii' THEN 3 WHEN 'confidential' THEN 2 WHEN 'internal' THEN 1 ELSE 0 END";
const FACT_SENS_CASE_SQL: &str = "CASE e.sensitivity WHEN 'pii' THEN 3 WHEN 'confidential' THEN 2 WHEN 'internal' THEN 1 ELSE 0 END";

fn dedup_pairs(pairs: &[(String, Uuid)]) -> Vec<(String, Uuid)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in pairs {
        if seen.insert(p.clone()) {
            out.push(p.clone());
        }
    }
    out
}

/// Policy filter over candidate (item_kind, id) pairs at finalization time.
/// Episodes check own retention_until (legal_hold exempt) and sensitivity; semantic facts
/// inherit from `supports` evidence episodes (hidden when all non-erased supports expired,
/// or when any non-erased support exceeds max sensitivity rank).
pub async fn filter_allowed_pairs_tx(
    conn: &mut PgConnection,
    space_id: Uuid,
    pairs: &[(String, Uuid)],
    include_expired: bool,
    max_rank: Option<i32>,
    now: DateTime<Utc>,
) -> SResult<HashSet<(String, Uuid)>> {
    let mut allowed: HashSet<(String, Uuid)> = HashSet::new();
    let mut epi_ids: Vec<Uuid> = Vec::new();
    let mut fact_ids: Vec<Uuid> = Vec::new();
    for (k, id) in pairs {
        match k.as_str() {
            "episodic" => epi_ids.push(*id),
            "semantic" => fact_ids.push(*id),
            _ => {
                allowed.insert((k.clone(), *id));
            }
        }
    }

    if !epi_ids.is_empty() {
        let sql = format!(
            "SELECT episode_id FROM episodes WHERE space_id=$1 AND episode_id = ANY($2::uuid[]) \
             AND ($3 OR retention_until IS NULL OR retention_until > $5 OR legal_hold = true) \
             AND ($4::int IS NULL OR {SENS_CASE_SQL} <= $4)"
        );
        let rows = sqlx::query(&sql)
            .bind(space_id)
            .bind(&epi_ids)
            .bind(include_expired)
            .bind(max_rank)
            .bind(now)
            .fetch_all(&mut *conn)
            .await?;
        for r in rows {
            let id: Uuid = r.try_get("episode_id")?;
            allowed.insert(("episodic".to_string(), id));
        }
    }

    if !fact_ids.is_empty() {
        if include_expired && max_rank.is_none() {
            for id in &fact_ids {
                allowed.insert(("semantic".to_string(), *id));
            }
        } else {
            let sql = format!(
                "SELECT ar.revision_id FROM assertion_revisions ar WHERE ar.space_id=$1 AND ar.revision_id = ANY($2::uuid[]) \
                 AND ($3 OR NOT ( \
                     EXISTS (SELECT 1 FROM evidence_links el JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id WHERE el.space_id=ar.space_id AND el.revision_id=ar.revision_id AND el.role='supports' AND e.erased_at IS NULL) \
                     AND NOT EXISTS (SELECT 1 FROM evidence_links el JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id WHERE el.space_id=ar.space_id AND el.revision_id=ar.revision_id AND el.role='supports' AND e.erased_at IS NULL AND (e.retention_until IS NULL OR e.retention_until > $5 OR e.legal_hold = true)) \
                 )) \
                 AND ($4::int IS NULL OR NOT EXISTS ( \
                     SELECT 1 FROM evidence_links el JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id \
                     WHERE el.space_id=ar.space_id AND el.revision_id=ar.revision_id AND el.role='supports' AND e.erased_at IS NULL \
                       AND {FACT_SENS_CASE_SQL} > $4 \
                 ))"
            );
            let rows = sqlx::query(&sql)
                .bind(space_id)
                .bind(&fact_ids)
                .bind(include_expired)
                .bind(max_rank)
                .bind(now)
                .fetch_all(&mut *conn)
                .await?;
            for r in rows {
                let id: Uuid = r.try_get("revision_id")?;
                allowed.insert(("semantic".to_string(), id));
            }
        }
    }

    Ok(allowed)
}

pub async fn load_access_multipliers_tx(
    conn: &mut PgConnection,
    space_id: Uuid,
    pairs: &[(String, Uuid)],
    enabled: bool,
    now: DateTime<Utc>,
) -> SResult<HashMap<(String, Uuid), f64>> {
    let mut out = HashMap::new();
    if !enabled {
        return Ok(out);
    }
    let uniq: Vec<(String, Uuid)> = dedup_pairs(pairs)
        .into_iter()
        .filter(|(k, _)| matches!(k.as_str(), "episodic" | "semantic" | "procedural"))
        .collect();
    if uniq.is_empty() {
        return Ok(out);
    }
    let kinds: Vec<String> = uniq.iter().map(|p| p.0.clone()).collect();
    let ids: Vec<Uuid> = uniq.iter().map(|p| p.1).collect();
    let rows = sqlx::query(
        "SELECT s.item_kind, s.item_id, s.access_count, s.last_selected_at \
         FROM memory_access_stats s \
         JOIN UNNEST($2::text[], $3::uuid[]) AS u(k, i) ON s.item_kind = u.k AND s.item_id = u.i \
         WHERE s.space_id = $1",
    )
    .bind(space_id)
    .bind(&kinds)
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    for r in rows {
        let k: String = r.try_get("item_kind")?;
        let id: Uuid = r.try_get("item_id")?;
        let cnt: i64 = r.try_get("access_count")?;
        let last: DateTime<Utc> = r.try_get("last_selected_at")?;
        let secs = (now - last).num_milliseconds() as f64 / 1000.0;
        out.insert((k, id), access_multiplier(cnt, Some(secs)));
    }
    Ok(out)
}

pub async fn record_selected_access_tx(
    conn: &mut PgConnection,
    space_id: Uuid,
    selected: &[(String, Uuid)],
) -> SResult<u64> {
    let uniq: Vec<(String, Uuid)> = dedup_pairs(selected)
        .into_iter()
        .filter(|(k, _)| matches!(k.as_str(), "episodic" | "semantic" | "procedural"))
        .collect();
    if uniq.is_empty() {
        return Ok(0);
    }
    let kinds: Vec<String> = uniq.iter().map(|p| p.0.clone()).collect();
    let ids: Vec<Uuid> = uniq.iter().map(|p| p.1).collect();
    let res = sqlx::query(
        "INSERT INTO memory_access_stats (tenant_id, space_id, item_kind, item_id, access_count, last_selected_at) \
         SELECT memtrace_ticket_tenant(), $1, u.k, u.i, 1, clock_timestamp() \
         FROM UNNEST($2::text[], $3::uuid[]) AS u(k, i) \
         ON CONFLICT (tenant_id, space_id, item_kind, item_id) DO UPDATE \
         SET access_count = memory_access_stats.access_count + 1, last_selected_at = EXCLUDED.last_selected_at",
    )
    .bind(space_id)
    .bind(&kinds)
    .bind(&ids)
    .execute(&mut *conn)
    .await?;
    Ok(res.rows_affected())
}

pub type SpacePolicyMaps = (HashSet<(String, Uuid)>, HashMap<(String, Uuid), f64>);

pub fn policy_input_params(input: &serde_json::Value) -> Result<(bool, Option<i32>, bool), String> {
    let include_expired = input.get("include_expired").and_then(serde_json::Value::as_bool).unwrap_or(false);
    let max_rank = memtrace_core::memory_policy::max_sensitivity_rank_from_input(input)?;
    let reinforcement = input.get("access_reinforcement").and_then(serde_json::Value::as_bool).unwrap_or(true);
    Ok((include_expired, max_rank, reinforcement))
}

impl crate::engine::Engine {
    pub async fn record_access_selected(&self, auth: &crate::authz::AuthContext, selected: &[(Uuid, String, Uuid)]) -> SResult<usize> {
        let mut by_space: HashMap<Uuid, Vec<(String, Uuid)>> = HashMap::new();
        for (sid, k, id) in selected {
            by_space.entry(*sid).or_default().push((k.clone(), *id));
        }
        let mut total = 0usize;
        for (sid, pairs) in by_space {
            let n: u64 = self.store.run_space_tx(sid, auth, |mut tx| {
                Box::pin(async move {
                    let res = record_selected_access_tx(&mut tx, sid, &pairs).await;
                    (tx, res)
                })
            }).await?;
            total += n as usize;
        }
        Ok(total)
    }

    pub async fn run_retention_sweep_job(&self, auth: &crate::authz::AuthContext, space_id: Uuid) -> SResult<serde_json::Value> {
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let res = async {
                    let conn: &mut PgConnection = &mut tx;
                    let ids: Vec<Uuid> = sqlx::query_scalar(
                        "SELECT episode_id FROM episodes WHERE space_id=$1 AND erased_at IS NULL AND retention_until IS NOT NULL AND retention_until <= clock_timestamp() AND legal_hold=false ORDER BY retention_until ASC LIMIT 5000",
                    ).bind(space_id).fetch_all(&mut *conn).await?;
                    if !ids.is_empty() {
                        let sample: Vec<String> = ids.iter().take(20).map(|u| u.to_string()).collect();
                        crate::commits::append_audit(
                            conn, "retention.soft_retire", Some(space_id), "retention_sweep", &format!("expired={}", ids.len()),
                            "applied", &serde_json::json!({"expired_episode_count": ids.len(), "sample_episode_ids": sample, "legal_hold_exempt": true, "mode": "soft_visibility_retirement"}),
                        ).await?;
                    }
                    Ok(serde_json::json!({"expired_soft_retired": ids.len(), "llm_calls": 0}))
                }.await;
                (tx, res)
            })
        }).await
    }
}
