use std::collections::{HashMap, HashSet};

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::memory_policy::{
    find_entity_merge_candidates, validate_entity_merge_pair, EntitySummary,
};
use memtrace_core::types::ScopeName;

use crate::auth::PersonalAuth;
use crate::db::{append_audit, commit_on_branch, now_micros, space_branch_meta};
use crate::engine::PersonalEngine;
use crate::error::{LocalResult, PersonalError};

fn entity_merged_into_local(conn: &Connection, space_id: Uuid, eid: Uuid) -> LocalResult<Option<Option<String>>> {
    let r: rusqlite::Result<Option<String>> = conn.query_row(
        "SELECT merged_into_entity_id FROM entities WHERE space_id=?1 AND entity_id=?2",
        params![space_id.to_string(), eid.to_string()],
        |r| r.get(0),
    );
    match r {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn resolve_root_entity_local(conn: &Connection, space_id: Uuid, start: Uuid) -> LocalResult<Option<Uuid>> {
    let mut cur = start;
    let mut visited = HashSet::new();
    visited.insert(cur);
    for _ in 0..8 {
        match entity_merged_into_local(conn, space_id, cur)? {
            None => return Ok(None),
            Some(None) => return Ok(Some(cur)),
            Some(Some(next_s)) => {
                let next = Uuid::parse_str(&next_s).map_err(|_| PersonalError::internal("bad merged_into_entity_id uuid"))?;
                if !visited.insert(next) {
                    return Err(PersonalError::business("MTX-ENTITY-MERGE-CYCLE", "entity merge cycle detected"));
                }
                cur = next;
            }
        }
    }
    Err(PersonalError::business("MTX-ENTITY-MERGE-CHAIN", "entity merge chain exceeds maximum depth 8"))
}

impl PersonalEngine {
    pub async fn correct_entity_merge_mcp(
        &self,
        auth: &PersonalAuth,
        space_id: Uuid,
        item_id: Uuid,
        target_entity_id: Option<Uuid>,
        mode: &str,
        reason: &str,
    ) -> LocalResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        if mode != "merge" && mode != "unmerge" {
            return Err(PersonalError::invalid_params("entity target_kind only supports mode='merge' or 'unmerge'"));
        }
        let mode_s = mode.to_string();
        let reason_s = reason.chars().take(500).collect::<String>();
        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();
        let tenant_id = self.tenant_id();

        self.db().write(move |conn| {
            let (branch_id, _, _) = space_branch_meta(conn, space_id)?;
            if mode_s == "merge" {
                let target_u = target_entity_id.ok_or_else(|| PersonalError::invalid_params("target_entity_id required for entity merge"))?;
                validate_entity_merge_pair(&item_id.to_string(), &target_u.to_string()).map_err(PersonalError::invalid_params)?;
                let src_mi = entity_merged_into_local(conn, space_id, item_id)?
                    .ok_or_else(|| PersonalError::not_found("source entity not found"))?;
                let target_root = resolve_root_entity_local(conn, space_id, target_u)?
                    .ok_or_else(|| PersonalError::not_found("target entity not found"))?;
                validate_entity_merge_pair(&item_id.to_string(), &target_root.to_string()).map_err(PersonalError::invalid_params)?;
                let sid_s = space_id.to_string();
                let src_s = item_id.to_string();

                if let Some(cur_target_s) = src_mi {
                    if cur_target_s == target_root.to_string() {
                        let prev_cid: Option<String> = conn.query_row(
                            "SELECT commit_id FROM entity_merges WHERE space_id=?1 AND source_entity_id=?2 AND status='applied' ORDER BY updated_at DESC LIMIT 1",
                            params![sid_s, src_s], |r| r.get(0),
                        ).ok();
                        if let Some(cid_s) = prev_cid {
                            if let Ok(cid) = Uuid::parse_str(&cid_s) {
                                return Ok(json!({"status": "applied", "commit_id": cid.to_string()}));
                            }
                        }
                    } else {
                        return Err(PersonalError::business("MTX-ENTITY-MERGE-CONFLICT", "source entity is already merged into a different target; unmerge first"));
                    }
                }

                conn.execute(
                    "UPDATE entities SET merged_into_entity_id=?1 WHERE space_id=?2 AND entity_id=?3",
                    params![target_root.to_string(), sid_s, src_s],
                )?;
                let now = now_micros();
                let seed = memtrace_core::hash::sha_tag(format!("entity-merge:{src_s}:{target_root}").as_bytes());
                let receipt = commit_on_branch(conn, space_id, branch_id, &principal, &agent_id, &format!("merge entity {src_s} into {target_root}"), &seed, None)?;

                let existing_proposed: Option<String> = conn.query_row(
                    "SELECT merge_id FROM entity_merges WHERE space_id=?1 AND source_entity_id=?2 AND target_entity_id=?3 AND status='proposed' ORDER BY created_at DESC LIMIT 1",
                    params![sid_s, src_s, target_root.to_string()], |r| r.get(0),
                ).ok();

                if let Some(mid) = existing_proposed {
                    conn.execute(
                        "UPDATE entity_merges SET status='applied', actor_principal_id=?1, commit_id=?2, updated_at=?3 WHERE merge_id=?4",
                        params![principal, receipt.commit_id.to_string(), now, mid],
                    )?;
                } else {
                    conn.execute(
                        "INSERT INTO entity_merges(merge_id, space_id, source_entity_id, target_entity_id, status, reason, match_basis, actor_principal_id, commit_id, created_at, updated_at) \
                         VALUES(?1,?2,?3,?4,'applied',?5,'direct',?6,?7,?8,?8)",
                        params![Uuid::now_v7().to_string(), sid_s, src_s, target_root.to_string(), reason_s, principal, receipt.commit_id.to_string(), now],
                    )?;
                }
                append_audit(conn, tenant_id, &principal, "entity.merge", Some(space_id), Some("entity"), Some(&src_s), "allow")?;
                Ok(json!({"status": "applied", "commit_id": receipt.commit_id.to_string()}))
            } else {
                let sid_s = space_id.to_string();
                let item_s = item_id.to_string();
                let active: Option<(String, String)> = conn.query_row(
                    "SELECT merge_id, source_entity_id FROM entity_merges WHERE space_id=?1 AND status='applied' AND (source_entity_id=?2 OR merge_id=?2) ORDER BY updated_at DESC LIMIT 1",
                    params![sid_s, item_s], |r| Ok((r.get(0)?, r.get(1)?)),
                ).ok();

                if let Some((mid, src_s)) = active {
                    conn.execute("UPDATE entities SET merged_into_entity_id=NULL WHERE space_id=?1 AND entity_id=?2", params![sid_s, src_s])?;
                    let now = now_micros();
                    let seed = memtrace_core::hash::sha_tag(format!("entity-unmerge:{mid}").as_bytes());
                    let receipt = commit_on_branch(conn, space_id, branch_id, &principal, &agent_id, &format!("unmerge entity {src_s} (merge {mid})"), &seed, None)?;
                    conn.execute(
                        "UPDATE entity_merges SET status='reverted', revert_commit_id=?1, updated_at=?2 WHERE merge_id=?3",
                        params![receipt.commit_id.to_string(), now, mid],
                    )?;
                    append_audit(conn, tenant_id, &principal, "entity.unmerge", Some(space_id), Some("entity"), Some(&src_s), "allow")?;
                    return Ok(json!({"status": "applied", "commit_id": receipt.commit_id.to_string()}));
                }

                if let Some(Some(cur_target_s)) = entity_merged_into_local(conn, space_id, item_id)? {
                    conn.execute("UPDATE entities SET merged_into_entity_id=NULL WHERE space_id=?1 AND entity_id=?2", params![sid_s, item_s])?;
                    let seed = memtrace_core::hash::sha_tag(format!("entity-unmerge-legacy:{item_s}").as_bytes());
                    let receipt = commit_on_branch(conn, space_id, branch_id, &principal, &agent_id, &format!("unmerge entity {item_s} (legacy merge -> {cur_target_s})"), &seed, None)?;
                    return Ok(json!({"status": "applied", "commit_id": receipt.commit_id.to_string()}));
                }
                Err(PersonalError::not_found("no active entity merge found for item_id"))
            }
        }).await
    }
}

fn load_entity_summaries_local(conn: &Connection, space_id: Uuid) -> LocalResult<Vec<EntitySummary>> {
    let sid_s = space_id.to_string();
    let mut st = conn.prepare(
        "SELECT entity_id, canonical_name, normalized_name, created_at FROM entities WHERE space_id=?1 AND merged_into_entity_id IS NULL ORDER BY created_at ASC, entity_id ASC LIMIT 5000",
    )?;
    let rows = st.query_map(params![sid_s], |r| Ok((
        r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
    )))?;
    let mut list = Vec::new();
    let mut idx_map = HashMap::new();
    for r in rows.flatten() {
        idx_map.insert(r.0.clone(), list.len());
        let norm = if r.2.trim().is_empty() { r.1.trim().to_lowercase() } else { r.2.trim().to_lowercase() };
        list.push(EntitySummary { entity_id: r.0, normalized_name: norm, aliases: Vec::new(), keys: Vec::new(), created_at: r.3 });
    }
    drop(st);
    if list.is_empty() {
        return Ok(list);
    }
    let mut ast = conn.prepare("SELECT entity_id, normalized_alias FROM entity_aliases WHERE space_id=?1 LIMIT 20000")?;
    let arows = ast.query_map(params![sid_s], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for r in arows.flatten() {
        if let Some(&i) = idx_map.get(&r.0) {
            list[i].aliases.push(r.1);
        }
    }
    drop(ast);
    let mut kst = conn.prepare("SELECT entity_id, key_type, normalized_value FROM entity_keys WHERE space_id=?1 LIMIT 20000")?;
    let krows = kst.query_map(params![sid_s], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    for r in krows.flatten() {
        if let Some(&i) = idx_map.get(&r.0) {
            list[i].keys.push((r.1, r.2));
        }
    }
    Ok(list)
}

fn excluded_merge_sources_local(conn: &Connection, space_id: Uuid) -> LocalResult<HashSet<String>> {
    let mut st = conn.prepare("SELECT DISTINCT source_entity_id FROM entity_merges WHERE space_id=?1 AND status IN ('proposed', 'applied')")?;
    let rows = st.query_map(params![space_id.to_string()], |r| r.get::<_, String>(0))?;
    Ok(rows.flatten().collect())
}

pub fn compute_entity_merge_candidates_local(conn: &Connection, space_id: Uuid, limit: i64) -> LocalResult<Vec<Value>> {
    let summaries = load_entity_summaries_local(conn, space_id)?;
    let ex = excluded_merge_sources_local(conn, space_id)?;
    let cands = find_entity_merge_candidates(&summaries, &ex, limit.clamp(1, 500) as usize);
    Ok(cands.into_iter().map(|c| json!({
        "source_entity_id": c.source_entity_id,
        "target_entity_id": c.target_entity_id,
        "basis": c.basis,
        "detail": c.detail,
        "auto_merged": false,
    })).collect())
}

pub fn propose_entity_merge_candidates_local(conn: &Connection, space_id: Uuid, actor: &str, limit: i64) -> LocalResult<usize> {
    let summaries = load_entity_summaries_local(conn, space_id)?;
    let ex = excluded_merge_sources_local(conn, space_id)?;
    let cands = find_entity_merge_candidates(&summaries, &ex, limit.clamp(1, 500) as usize);
    let sid_s = space_id.to_string();
    let now = now_micros();
    let mut n = 0usize;
    for c in cands {
        conn.execute(
            "INSERT INTO entity_merges(merge_id, space_id, source_entity_id, target_entity_id, status, reason, match_basis, actor_principal_id, created_at, updated_at) \
             VALUES(?1,?2,?3,?4,'proposed',?5,?6,?7,?8,?8)",
            params![
                Uuid::now_v7().to_string(), sid_s, c.source_entity_id, c.target_entity_id,
                format!("proposed by merge-candidate matcher ({}, {})", c.basis, c.detail.chars().take(80).collect::<String>()),
                c.basis, actor, now,
            ],
        )?;
        n += 1;
    }
    Ok(n)
}

pub fn list_entity_merges_local(conn: &Connection, space_id: Uuid, item_filter: Option<&str>, limit: i64) -> LocalResult<Vec<Value>> {
    let mut sql = String::from(
        "SELECT merge_id, source_entity_id, target_entity_id, status, reason, match_basis, actor_principal_id, commit_id, revert_commit_id, created_at, updated_at \
         FROM entity_merges WHERE space_id=?1",
    );
    let mut ps: Vec<rusqlite::types::Value> = vec![space_id.to_string().into()];
    if let Some(f) = item_filter {
        sql.push_str(" AND (source_entity_id=?2 OR target_entity_id=?2 OR merge_id=?2)");
        ps.push(f.to_string().into());
    }
    sql.push_str(" ORDER BY created_at DESC LIMIT ?");
    sql.push_str(&(ps.len() + 1).to_string());
    ps.push(limit.clamp(1, 500).into());
    let mut st = conn.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(ps), |r| {
        Ok(json!({
            "merge_id": r.get::<_, String>(0)?,
            "source_entity_id": r.get::<_, String>(1)?,
            "target_entity_id": r.get::<_, String>(2)?,
            "status": r.get::<_, String>(3)?,
            "reason": r.get::<_, String>(4)?,
            "match_basis": r.get::<_, String>(5)?,
            "actor_principal_id": r.get::<_, String>(6)?,
            "commit_id": r.get::<_, Option<String>>(7)?,
            "revert_commit_id": r.get::<_, Option<String>>(8)?,
            "created_at": r.get::<_, String>(9)?,
            "updated_at": r.get::<_, String>(10)?,
        }))
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn count_expired_retention_local(conn: &Connection, space_id: Uuid) -> LocalResult<usize> {
    let now = now_micros();
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM episodes WHERE space_id=?1 AND erased_at IS NULL AND retention_until IS NOT NULL AND retention_until <= ?2 AND legal_hold=0",
        params![space_id.to_string(), now], |r| r.get(0),
    )?;
    Ok(n.max(0) as usize)
}

pub fn run_retention_sweep_local(conn: &Connection, space_id: Uuid, actor: &str) -> LocalResult<usize> {
    let now = now_micros();
    let mut st = conn.prepare(
        "SELECT episode_id FROM episodes WHERE space_id=?1 AND erased_at IS NULL AND retention_until IS NOT NULL AND retention_until <= ?2 AND legal_hold=0 LIMIT 5000",
    )?;
    let ids: Vec<String> = st.query_map(params![space_id.to_string(), now], |r| r.get(0))?.flatten().collect();
    drop(st);
    let tenant_id: Uuid = conn.query_row("SELECT value FROM meta_kv WHERE key='tenant_id'", [], |r| r.get::<_, String>(0))
        .ok().and_then(|s| Uuid::parse_str(&s).ok()).unwrap_or_else(Uuid::nil);
    if !ids.is_empty() {
        append_audit(conn, tenant_id, actor, "retention.soft_retire", Some(space_id), Some("retention_sweep"), Some(&format!("expired={}", ids.len())), "allow")?;
    }
    Ok(ids.len())
}
