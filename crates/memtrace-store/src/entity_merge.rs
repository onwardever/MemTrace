use std::collections::{HashMap, HashSet};

use chrono::Utc;
use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::memory_policy::{
    find_entity_merge_candidates, validate_entity_merge_pair, EntitySummary,
};
use memtrace_core::types::ScopeName;

use crate::authz::AuthContext;
use crate::commits::{append_audit, commit_batch};
use crate::engine::Engine;
use crate::error::{StoreError, SResult};

async fn entity_merged_into(conn: &mut PgConnection, space_id: Uuid, eid: Uuid) -> SResult<Option<Option<Uuid>>> {
    let row = sqlx::query("SELECT merged_into_entity_id FROM entities WHERE space_id=$1 AND entity_id=$2")
        .bind(space_id)
        .bind(eid)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(|r| r.get::<Option<Uuid>, _>("merged_into_entity_id")))
}

async fn resolve_root_entity(conn: &mut PgConnection, space_id: Uuid, start: Uuid) -> SResult<Option<Uuid>> {
    let mut cur = start;
    let mut visited = HashSet::new();
    visited.insert(cur);
    for _ in 0..8 {
        match entity_merged_into(conn, space_id, cur).await? {
            None => return Ok(None),
            Some(None) => return Ok(Some(cur)),
            Some(Some(next)) => {
                if !visited.insert(next) {
                    return Err(StoreError::business("MTX-ENTITY-MERGE-CYCLE", "entity merge cycle detected"));
                }
                cur = next;
            }
        }
    }
    Err(StoreError::business("MTX-ENTITY-MERGE-CHAIN", "entity merge chain exceeds maximum depth 8"))
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub async fn correct_entity_merge_mcp(
        &self,
        auth: &AuthContext,
        space_id: Uuid,
        branch_id: Uuid,
        item_id: Uuid,
        target_entity_id: Option<Uuid>,
        mode: &str,
        reason: &str,
    ) -> SResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        self.ensure_space_access(auth, space_id, ScopeName::Write).await?;
        self.ensure_branch_write_access(auth, space_id, branch_id).await?;
        let mode_s = mode.to_string();
        if mode_s != "merge" && mode_s != "unmerge" {
            return Err(StoreError::invalid_params("entity target_kind only supports mode='merge' or 'unmerge'"));
        }
        let reason_s = reason.chars().take(500).collect::<String>();
        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();

        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let res = async {
                    let conn: &mut PgConnection = &mut tx;
                    if mode_s == "merge" {
                        let target_u = target_entity_id.ok_or_else(|| StoreError::invalid_params("target_entity_id required for entity merge"))?;
                        validate_entity_merge_pair(&item_id.to_string(), &target_u.to_string()).map_err(StoreError::invalid_params)?;
                        let src_mi = entity_merged_into(conn, space_id, item_id).await?
                            .ok_or_else(|| StoreError::not_found("source entity not found"))?;
                        let target_root = resolve_root_entity(conn, space_id, target_u).await?
                            .ok_or_else(|| StoreError::not_found("target entity not found"))?;
                        validate_entity_merge_pair(&item_id.to_string(), &target_root.to_string()).map_err(StoreError::invalid_params)?;

                        if let Some(cur_target) = src_mi {
                            if cur_target == target_root {
                                let prev_cid: Option<Uuid> = sqlx::query_scalar(
                                    "SELECT commit_id FROM entity_merges WHERE space_id=$1 AND source_entity_id=$2 AND status='applied' ORDER BY updated_at DESC LIMIT 1",
                                )
                                .bind(space_id).bind(item_id).fetch_optional(&mut *conn).await?;
                                if let Some(cid) = prev_cid {
                                    return Ok(json!({"status": "applied", "commit_id": cid}));
                                }
                            } else {
                                return Err(StoreError::version_conflict("source entity is already merged into a different target; unmerge first"));
                            }
                        }

                        sqlx::query("UPDATE entities SET merged_into_entity_id=$1 WHERE space_id=$2 AND entity_id=$3")
                            .bind(target_root).bind(space_id).bind(item_id)
                            .execute(&mut *conn).await?;

                        let payload_ref = json!({"source_entity_id": item_id, "target_entity_id": target_root, "mode": "merge"});
                        let commit = commit_batch(
                            conn, space_id, branch_id, &principal, &agent_id,
                            &format!("merge entity {item_id} into {target_root}"),
                            &format!("entity-merge:{item_id}:{target_root}"), None, "entity.merge", &payload_ref, &[],
                        ).await?;

                        let existing_proposed: Option<Uuid> = sqlx::query_scalar(
                            "SELECT merge_id FROM entity_merges WHERE space_id=$1 AND source_entity_id=$2 AND target_entity_id=$3 AND status='proposed' ORDER BY created_at DESC LIMIT 1",
                        )
                        .bind(space_id).bind(item_id).bind(target_root)
                        .fetch_optional(&mut *conn).await?;

                        if let Some(mid) = existing_proposed {
                            sqlx::query(
                                "UPDATE entity_merges SET status='applied', actor_principal_id=$2, commit_id=$3, updated_at=clock_timestamp() WHERE merge_id=$1",
                            )
                            .bind(mid).bind(&principal).bind(commit.commit_id)
                            .execute(&mut *conn).await?;
                        } else {
                            sqlx::query(
                                "INSERT INTO entity_merges (tenant_id, merge_id, space_id, source_entity_id, target_entity_id, status, reason, match_basis, actor_principal_id, commit_id) \
                                 VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, 'applied', $5, 'direct', $6, $7)",
                            )
                            .bind(Uuid::now_v7()).bind(space_id).bind(item_id).bind(target_root)
                            .bind(&reason_s).bind(&principal).bind(commit.commit_id)
                            .execute(&mut *conn).await?;
                        }
                        append_audit(conn, "entity.merge", Some(space_id), "entity", &item_id.to_string(), "applied", &payload_ref).await?;
                        Ok(json!({"status": "applied", "commit_id": commit.commit_id}))
                    } else {
                        let active: Option<(Uuid, Uuid)> = sqlx::query_as(
                            "SELECT merge_id, source_entity_id FROM entity_merges WHERE space_id=$1 AND status='applied' AND (source_entity_id=$2 OR merge_id=$2) ORDER BY updated_at DESC LIMIT 1 FOR UPDATE",
                        )
                        .bind(space_id).bind(item_id).fetch_optional(&mut *conn).await?;

                        if let Some((mid, src_id)) = active {
                            sqlx::query("UPDATE entities SET merged_into_entity_id=NULL WHERE space_id=$1 AND entity_id=$2")
                                .bind(space_id).bind(src_id).execute(&mut *conn).await?;
                            let payload_ref = json!({"source_entity_id": src_id, "merge_id": mid, "mode": "unmerge"});
                            let commit = commit_batch(
                                conn, space_id, branch_id, &principal, &agent_id,
                                &format!("unmerge entity {src_id} (merge {mid})"),
                                &format!("entity-unmerge:{mid}"), None, "entity.unmerge", &payload_ref, &[],
                            ).await?;
                            sqlx::query("UPDATE entity_merges SET status='reverted', revert_commit_id=$2, updated_at=clock_timestamp() WHERE merge_id=$1")
                                .bind(mid).bind(commit.commit_id).execute(&mut *conn).await?;
                            append_audit(conn, "entity.unmerge", Some(space_id), "entity", &src_id.to_string(), "applied", &payload_ref).await?;
                            return Ok(json!({"status": "applied", "commit_id": commit.commit_id}));
                        }

                        if let Some(Some(cur_target)) = entity_merged_into(conn, space_id, item_id).await? {
                            sqlx::query("UPDATE entities SET merged_into_entity_id=NULL WHERE space_id=$1 AND entity_id=$2")
                                .bind(space_id).bind(item_id).execute(&mut *conn).await?;
                            let payload_ref = json!({"source_entity_id": item_id, "previous_target": cur_target, "mode": "unmerge"});
                            let commit = commit_batch(
                                conn, space_id, branch_id, &principal, &agent_id,
                                &format!("unmerge entity {item_id} (untracked legacy merge)"),
                                &format!("entity-unmerge-legacy:{item_id}"), None, "entity.unmerge", &payload_ref, &[],
                            ).await?;
                            return Ok(json!({"status": "applied", "commit_id": commit.commit_id}));
                        }
                        Err(StoreError::not_found("no active entity merge found for item_id"))
                    }
                }.await;
                (tx, res)
            })
        }).await
    }
}

async fn load_entity_summaries_tx(conn: &mut PgConnection, space_id: Uuid) -> SResult<Vec<EntitySummary>> {
    let erows = sqlx::query("SELECT entity_id, canonical_name, created_at FROM entities WHERE space_id=$1 AND merged_into_entity_id IS NULL ORDER BY created_at ASC, entity_id ASC LIMIT 5000")
        .bind(space_id).fetch_all(&mut *conn).await?;
    let mut list: Vec<EntitySummary> = Vec::new();
    let mut idx_map: HashMap<Uuid, usize> = HashMap::new();
    for r in erows {
        let eid: Uuid = r.try_get("entity_id")?;
        let cname: String = r.try_get("canonical_name")?;
        let created: chrono::DateTime<Utc> = r.try_get("created_at")?;
        idx_map.insert(eid, list.len());
        list.push(EntitySummary {
            entity_id: eid.to_string(),
            normalized_name: cname.trim().to_lowercase(),
            aliases: Vec::new(),
            keys: Vec::new(),
            created_at: created.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        });
    }
    if list.is_empty() {
        return Ok(list);
    }
    let arows = sqlx::query("SELECT entity_id, normalized_alias FROM entity_aliases WHERE space_id=$1 LIMIT 20000")
        .bind(space_id).fetch_all(&mut *conn).await?;
    for r in arows {
        let eid: Uuid = r.try_get("entity_id")?;
        let al: String = r.try_get("normalized_alias")?;
        if let Some(&i) = idx_map.get(&eid) {
            list[i].aliases.push(al);
        }
    }
    let krows = sqlx::query("SELECT entity_id, key_type, normalized_value FROM entity_keys WHERE space_id=$1 LIMIT 20000")
        .bind(space_id).fetch_all(&mut *conn).await?;
    for r in krows {
        let eid: Uuid = r.try_get("entity_id")?;
        let kt: String = r.try_get("key_type")?;
        let kv: String = r.try_get("normalized_value")?;
        if let Some(&i) = idx_map.get(&eid) {
            list[i].keys.push((kt, kv));
        }
    }
    Ok(list)
}

async fn excluded_merge_sources_tx(conn: &mut PgConnection, space_id: Uuid) -> SResult<HashSet<String>> {
    let rows = sqlx::query("SELECT DISTINCT source_entity_id FROM entity_merges WHERE space_id=$1 AND status IN ('proposed', 'applied')")
        .bind(space_id).fetch_all(&mut *conn).await?;
    let mut s = HashSet::new();
    for r in rows {
        let u: Uuid = r.try_get("source_entity_id")?;
        s.insert(u.to_string());
    }
    Ok(s)
}

pub async fn compute_entity_merge_candidates_tx(conn: &mut PgConnection, space_id: Uuid, limit: i64) -> SResult<Vec<Value>> {
    let summaries = load_entity_summaries_tx(conn, space_id).await?;
    let ex = excluded_merge_sources_tx(conn, space_id).await?;
    let cands = find_entity_merge_candidates(&summaries, &ex, limit.clamp(1, 500) as usize);
    Ok(cands.into_iter().map(|c| json!({
        "source_entity_id": c.source_entity_id,
        "target_entity_id": c.target_entity_id,
        "basis": c.basis,
        "detail": c.detail,
        "auto_merged": false,
    })).collect())
}

pub async fn propose_entity_merge_candidates_tx(conn: &mut PgConnection, space_id: Uuid, actor: &str, limit: i64) -> SResult<usize> {
    let summaries = load_entity_summaries_tx(conn, space_id).await?;
    let ex = excluded_merge_sources_tx(conn, space_id).await?;
    let cands = find_entity_merge_candidates(&summaries, &ex, limit.clamp(1, 500) as usize);
    let mut inserted = 0usize;
    for c in cands {
        let Ok(src_u) = Uuid::parse_str(&c.source_entity_id) else { continue };
        let Ok(tgt_u) = Uuid::parse_str(&c.target_entity_id) else { continue };
        sqlx::query(
            "INSERT INTO entity_merges (tenant_id, merge_id, space_id, source_entity_id, target_entity_id, status, reason, match_basis, actor_principal_id) \
             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, 'proposed', $5, $6, $7) \
             ON CONFLICT (tenant_id, merge_id) DO NOTHING",
        )
        .bind(Uuid::now_v7()).bind(space_id).bind(src_u).bind(tgt_u)
        .bind(format!("proposed by merge-candidate matcher ({}, {})", c.basis, c.detail.chars().take(80).collect::<String>()))
        .bind(&c.basis).bind(actor)
        .execute(&mut *conn).await?;
        inserted += 1;
    }
    Ok(inserted)
}

pub async fn list_entity_merges_tx(conn: &mut PgConnection, space_id: Uuid, item_filter: Option<String>, limit: i64) -> SResult<Vec<Value>> {
    let filt_u: Option<Uuid> = item_filter.as_deref().and_then(|s| Uuid::parse_str(s).ok());
    let rows = sqlx::query(
        "SELECT merge_id, source_entity_id, target_entity_id, status, reason, match_basis, actor_principal_id, commit_id, revert_commit_id, created_at, updated_at \
         FROM entity_merges WHERE space_id=$1 \
         AND ($2::uuid IS NULL OR source_entity_id=$2 OR target_entity_id=$2 OR merge_id=$2) \
         ORDER BY created_at DESC LIMIT $3",
    )
    .bind(space_id).bind(filt_u).bind(limit.clamp(1, 500))
    .fetch_all(&mut *conn).await?;
    let mut out = Vec::new();
    for r in rows {
        let created: chrono::DateTime<Utc> = r.try_get("created_at")?;
        let updated: chrono::DateTime<Utc> = r.try_get("updated_at")?;
        out.push(json!({
            "merge_id": r.try_get::<Uuid, _>("merge_id")?.to_string(),
            "source_entity_id": r.try_get::<Uuid, _>("source_entity_id")?.to_string(),
            "target_entity_id": r.try_get::<Uuid, _>("target_entity_id")?.to_string(),
            "status": r.try_get::<String, _>("status")?,
            "reason": r.try_get::<String, _>("reason")?,
            "match_basis": r.try_get::<String, _>("match_basis")?,
            "actor_principal_id": r.try_get::<String, _>("actor_principal_id")?,
            "commit_id": r.try_get::<Option<Uuid>, _>("commit_id")?.map(|u| u.to_string()),
            "revert_commit_id": r.try_get::<Option<Uuid>, _>("revert_commit_id")?.map(|u| u.to_string()),
            "created_at": created.to_rfc3339(),
            "updated_at": updated.to_rfc3339(),
        }));
    }
    Ok(out)
}

impl Engine {
    pub async fn run_entity_merge_candidates_job(&self, auth: &AuthContext, space_id: Uuid) -> SResult<Value> {
        let actor = auth.principal_id.clone();
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let res = async {
                    let n = propose_entity_merge_candidates_tx(&mut tx, space_id, &actor, 200).await?;
                    if n > 0 {
                        append_audit(&mut tx, "entity_merge.propose_candidates", Some(space_id), "entity_merge", "batch", "proposed", &json!({"proposed_count": n, "auto_merged": 0})).await?;
                    }
                    Ok(json!({"proposed_merges": n, "auto_merged": 0, "llm_calls": 0}))
                }.await;
                (tx, res)
            })
        }).await
    }

    pub async fn run_governance_consolidate_kinds(&self, auth: &AuthContext, space_id: Uuid, kinds: &[String], dry_run: bool) -> SResult<Value> {
        let mut obj = serde_json::Map::new();
        let run_ent = kinds.iter().any(|k| k == "entity_merges");
        let run_ret = kinds.iter().any(|k| k == "retention");
        if run_ent {
            if dry_run {
                let list = self.store.run_space_tx(space_id, auth, |mut tx| {
                    Box::pin(async move {
                        let res = compute_entity_merge_candidates_tx(&mut tx, space_id, 200).await;
                        (tx, res)
                    })
                }).await?;
                obj.insert("entity_merge_candidates".into(), json!(list.len()));
            } else {
                let v = self.run_entity_merge_candidates_job(auth, space_id).await?;
                obj.insert("entity_merge_candidates_proposed".into(), v["proposed_merges"].clone());
            }
        }
        if run_ret {
            if dry_run {
                let n: i64 = self.store.run_space_tx(space_id, auth, |mut tx| {
                    Box::pin(async move {
                        let res = sqlx::query_scalar::<_, i64>(
                            "SELECT COUNT(*) FROM episodes WHERE space_id=$1 AND erased_at IS NULL AND retention_until IS NOT NULL AND retention_until <= clock_timestamp() AND legal_hold=false",
                        ).bind(space_id).fetch_one(&mut *tx).await.map_err(StoreError::from);
                        (tx, res)
                    })
                }).await?;
                obj.insert("retention_expired_episodes".into(), json!(n));
            } else {
                let v = self.run_retention_sweep_job(auth, space_id).await?;
                obj.insert("retention_expired_episodes".into(), v["expired_soft_retired"].clone());
            }
        }
        Ok(Value::Object(obj))
    }
}
