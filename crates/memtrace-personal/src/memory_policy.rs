use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rusqlite::{params, Connection};
use uuid::Uuid;

use memtrace_core::memory_policy::access_multiplier;

use crate::db::{now_micros, to_micros_str};
use crate::error::LocalResult;

const SENS_CASE_SQL: &str = "CASE e.sensitivity WHEN 'pii' THEN 3 WHEN 'confidential' THEN 2 WHEN 'internal' THEN 1 ELSE 0 END";

/// Item tuple used for cross-space candidate filtering / access stats: (space_id, item_kind, item_id).
pub type PolicyItemKey = (Uuid, String, Uuid);

fn dedup_items(items: &[PolicyItemKey]) -> Vec<PolicyItemKey> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for it in items {
        if seen.insert(it.clone()) {
            out.push(it.clone());
        }
    }
    out
}

/// Candidate-level policy filter for episodes and semantic facts (inherited from supports episodes).
/// retention_until / now_micros are fixed-width ISO-8601 micros UTC strings, so lexical compare is chronological.
pub fn filter_allowed_items(
    conn: &Connection,
    items: &[PolicyItemKey],
    include_expired: bool,
    max_rank: Option<i32>,
) -> LocalResult<HashSet<PolicyItemKey>> {
    let mut allowed: HashSet<PolicyItemKey> = HashSet::new();
    let mut by_space: HashMap<Uuid, Vec<PolicyItemKey>> = HashMap::new();
    for it in items {
        by_space.entry(it.0).or_default().push(it.clone());
    }
    let now_s = now_micros();
    let include_exp_i = if include_expired { 1i64 } else { 0i64 };

    for (sid, sitems) in by_space {
        let mut epi_ids: Vec<String> = Vec::new();
        let mut fact_ids: Vec<String> = Vec::new();
        for (s, k, id) in &sitems {
            match k.as_str() {
                "episodic" => epi_ids.push(id.to_string()),
                "semantic" => fact_ids.push(id.to_string()),
                _ => {
                    allowed.insert((*s, k.clone(), *id));
                }
            }
        }
        let sid_s = sid.to_string();
        if !epi_ids.is_empty() {
            let ids_json = serde_json::to_string(&epi_ids).unwrap_or_else(|_| "[]".into());
            let sql = format!(
                "SELECT e.episode_id FROM json_each(?1) j CROSS JOIN episodes e \
                 WHERE e.episode_id = j.value AND e.space_id = ?2 \
                 AND (?3 = 1 OR e.retention_until IS NULL OR e.retention_until > ?4 OR e.legal_hold = 1) \
                 AND (?5 IS NULL OR {SENS_CASE_SQL} <= ?5)"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![ids_json, sid_s, include_exp_i, now_s, max_rank], |r| r.get::<_, String>(0))?;
            for r in rows.flatten() {
                if let Ok(u) = Uuid::parse_str(&r) {
                    allowed.insert((sid, "episodic".to_string(), u));
                }
            }
        }

        if !fact_ids.is_empty() {
            if include_expired && max_rank.is_none() {
                for s in &fact_ids {
                    if let Ok(u) = Uuid::parse_str(s) {
                        allowed.insert((sid, "semantic".to_string(), u));
                    }
                }
            } else {
                let ids_json = serde_json::to_string(&fact_ids).unwrap_or_else(|_| "[]".into());
                let sql = format!(
                    "SELECT ar.revision_id FROM json_each(?1) j CROSS JOIN assertion_revisions ar \
                     WHERE ar.revision_id = j.value AND ar.space_id = ?2 \
                     AND (?3 = 1 OR NOT ( \
                         EXISTS (SELECT 1 FROM evidence_links el JOIN episodes e ON e.episode_id=el.episode_id WHERE el.space_id=ar.space_id AND el.revision_id=ar.revision_id AND el.role='supports' AND e.erased_at IS NULL) \
                         AND NOT EXISTS (SELECT 1 FROM evidence_links el JOIN episodes e ON e.episode_id=el.episode_id WHERE el.space_id=ar.space_id AND el.revision_id=ar.revision_id AND el.role='supports' AND e.erased_at IS NULL AND (e.retention_until IS NULL OR e.retention_until > ?4 OR e.legal_hold = 1)) \
                     )) \
                     AND (?5 IS NULL OR NOT EXISTS ( \
                         SELECT 1 FROM evidence_links el JOIN episodes e ON e.episode_id=el.episode_id \
                         WHERE el.space_id=ar.space_id AND el.revision_id=ar.revision_id AND el.role='supports' AND e.erased_at IS NULL \
                           AND {SENS_CASE_SQL} > ?5 \
                     ))"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![ids_json, sid_s, include_exp_i, now_s, max_rank], |r| r.get::<_, String>(0))?;
                for r in rows.flatten() {
                    if let Ok(u) = Uuid::parse_str(&r) {
                        allowed.insert((sid, "semantic".to_string(), u));
                    }
                }
            }
        }
    }

    Ok(allowed)
}

pub fn load_access_multipliers(
    conn: &Connection,
    items: &[PolicyItemKey],
    enabled: bool,
) -> LocalResult<HashMap<PolicyItemKey, f64>> {
    let mut out = HashMap::new();
    if !enabled {
        return Ok(out);
    }
    let uniq: Vec<PolicyItemKey> = dedup_items(items)
        .into_iter()
        .filter(|(_, k, _)| matches!(k.as_str(), "episodic" | "semantic" | "procedural"))
        .collect();
    for (sid, k, id) in uniq {
        let row: Option<(i64, String)> = conn.query_row(
            "SELECT access_count, last_selected_at FROM memory_access_stats WHERE space_id=?1 AND item_kind=?2 AND item_id=?3",
            params![sid.to_string(), k, id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).ok();
        if let Some((cnt, last_s)) = row {
            let secs = chrono::DateTime::parse_from_rfc3339(&last_s)
                .ok()
                .map(|dt| ((Utc::now() - dt.with_timezone(&Utc)).num_milliseconds().max(0) as f64) / 1000.0);
            out.insert((sid, k, id), access_multiplier(cnt, secs));
        }
    }
    Ok(out)
}

pub fn record_selected_access(conn: &Connection, selected: &[PolicyItemKey]) -> LocalResult<usize> {
    let uniq: Vec<PolicyItemKey> = dedup_items(selected)
        .into_iter()
        .filter(|(_, k, _)| matches!(k.as_str(), "episodic" | "semantic" | "procedural"))
        .collect();
    let now_s = now_micros();
    let mut stmt = conn.prepare(
        "INSERT INTO memory_access_stats(space_id, item_kind, item_id, access_count, last_selected_at) \
         VALUES(?1,?2,?3,1,?4) ON CONFLICT(space_id, item_kind, item_id) DO UPDATE SET access_count=memory_access_stats.access_count+1, last_selected_at=excluded.last_selected_at",
    )?;
    let mut n = 0usize;
    for (sid, k, id) in uniq {
        stmt.execute(params![sid.to_string(), k, id.to_string(), now_s])?;
        n += 1;
    }
    Ok(n)
}

pub fn retention_until_str(dt: chrono::DateTime<Utc>) -> String {
    to_micros_str(dt)
}
