use std::collections::{HashMap, HashSet};

use chrono::Utc;
use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::erasure::{payload_references_any, recompute_profile_content};
use memtrace_core::hash::sha_tag;

use crate::authz::AuthContext;
use crate::commits::{append_audit, commit_batch, BranchEventSpec};
use crate::engine::Engine;
use crate::error::{StoreError, SResult};
use crate::fact_view::query_visible_facts_by_ids;

#[derive(Debug, Clone)]
pub struct ClosureOutcome {
    pub commit_id: Uuid,
    pub report: Value,
}

pub async fn run_profile_cleanup_in_tx(
    conn: &mut PgConnection,
    space_id: Uuid,
    only_branch: Option<Uuid>,
    affected_rev_ids: &[Uuid],
) -> SResult<i64> {
    if affected_rev_ids.is_empty() {
        return Ok(0);
    }
    let pages = sqlx::query(
        "SELECT profile_id, branch_id, content_json, evidence_revision_ids FROM profile_pages \
         WHERE space_id=$1 AND ($2::uuid IS NULL OR branch_id=$2) AND evidence_revision_ids && $3::uuid[] \
         ORDER BY profile_id FOR UPDATE",
    )
    .bind(space_id)
    .bind(only_branch)
    .bind(affected_rev_ids)
    .fetch_all(&mut *conn)
    .await?;

    let mut changed_pages = 0i64;
    for page in pages {
        let pid: Uuid = page.get("profile_id");
        let page_branch: Uuid = page.get("branch_id");
        let content: Value = page.get("content_json");
        let old_ev: Vec<Uuid> = page.try_get("evidence_revision_ids").unwrap_or_default();
        if old_ev.is_empty() {
            continue;
        }
        let head_seq: i64 = sqlx::query_scalar("SELECT head_local_seq FROM branches WHERE space_id=$1 AND branch_id=$2")
            .bind(space_id)
            .bind(page_branch)
            .fetch_one(&mut *conn)
            .await?;
        let surviving_facts = query_visible_facts_by_ids(
            &mut *conn, space_id, page_branch, head_seq, Utc::now(), false, &[], &[], &old_ev,
        )
        .await?;
        let mut surv_ids: Vec<Uuid> = surviving_facts.iter().map(|f| f.revision_id).collect();
        surv_ids.sort();
        let pairs: Vec<(String, bool)> = surviving_facts
            .iter()
            .map(|f| (f.display_text(), f.epistemic_origin == "inferred"))
            .collect();
        let new_content = recompute_profile_content(&content, &pairs);

        let mut old_sorted = old_ev.clone();
        old_sorted.sort();
        let changed = new_content != content || old_sorted != surv_ids;
        if changed {
            sqlx::query(
                "UPDATE profile_pages SET content_json=$3, evidence_revision_ids=$4, version=version+1, updated_at=clock_timestamp() \
                 WHERE space_id=$1 AND profile_id=$2",
            )
            .bind(space_id)
            .bind(pid)
            .bind(&new_content)
            .bind(&surv_ids)
            .execute(&mut *conn)
            .await?;
            changed_pages += 1;
        }
    }
    Ok(changed_pages)
}

pub async fn reject_stale_proposals_in_tx(
    conn: &mut PgConnection,
    space_id: Uuid,
    target_ids: &HashSet<String>,
) -> SResult<i64> {
    if target_ids.is_empty() {
        return Ok(0);
    }
    let rows = sqlx::query("SELECT proposal_id, payload FROM proposals WHERE space_id=$1 AND status='pending'")
        .bind(space_id)
        .fetch_all(&mut *conn)
        .await?;
    let mut stale_ids: Vec<Uuid> = Vec::new();
    for r in rows {
        let payload: Value = r.get("payload");
        if payload_references_any(
            &payload,
            &["root_episode_ids", "episode_ids", "evidence_revision_ids", "supporting_revision_ids"],
            &["episode_id", "source_episode_id"],
            target_ids,
        ) {
            stale_ids.push(r.get::<Uuid, _>("proposal_id"));
        }
    }
    if stale_ids.is_empty() {
        return Ok(0);
    }
    let n = sqlx::query("UPDATE proposals SET status='rejected', resolved_at=clock_timestamp() WHERE space_id=$1 AND status='pending' AND proposal_id = ANY($2::uuid[])")
        .bind(space_id)
        .bind(&stale_ids)
        .execute(&mut *conn)
        .await?
        .rows_affected() as i64;
    Ok(n)
}

async fn compute_unsupported_derived_revisions(
    conn: &mut PgConnection,
    space_id: Uuid,
    erased_ep_ids: &[Uuid],
) -> SResult<(Vec<Uuid>, Vec<(Uuid, Uuid)>)> {
    if erased_ep_ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let rev_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT el.revision_id FROM evidence_links el \
         WHERE el.space_id=$1 AND el.episode_id = ANY($2::uuid[]) AND el.role='supports' ORDER BY el.revision_id",
    )
    .bind(space_id)
    .bind(erased_ep_ids)
    .fetch_all(&mut *conn)
    .await?;
    if rev_ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let surviving_rows = sqlx::query(
        "SELECT el.revision_id, COUNT(DISTINCT e.episode_id) AS surviving FROM evidence_links el \
         JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id AND e.erased_at IS NULL \
         WHERE el.space_id=$1 AND el.revision_id = ANY($2::uuid[]) AND el.role='supports' \
         GROUP BY el.revision_id",
    )
    .bind(space_id)
    .bind(&rev_ids)
    .fetch_all(&mut *conn)
    .await?;
    let mut surviving: HashMap<Uuid, i64> = HashMap::new();
    for r in surviving_rows {
        surviving.insert(r.get::<Uuid, _>("revision_id"), r.get::<i64, _>("surviving"));
    }
    let zero_ids: Vec<Uuid> = rev_ids.iter().copied().filter(|r| surviving.get(r).copied().unwrap_or(0) == 0).collect();
    if zero_ids.is_empty() {
        return Ok((rev_ids, Vec::new()));
    }
    let pairs: Vec<(Uuid, Uuid)> = sqlx::query("SELECT revision_id, assertion_id FROM assertion_revisions WHERE space_id=$1 AND revision_id = ANY($2::uuid[]) ORDER BY revision_id")
        .bind(space_id)
        .bind(&zero_ids)
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .map(|r| (r.get::<Uuid, _>("revision_id"), r.get::<Uuid, _>("assertion_id")))
        .collect();
    Ok((rev_ids, pairs))
}

impl Engine {
    pub async fn erase_episodes_with_closure(
        &self,
        auth: &AuthContext,
        space_id: Uuid,
        branch_id: Uuid,
        ep_ids: &[Uuid],
    ) -> SResult<ClosureOutcome> {
        let mut sorted_ids = ep_ids.to_vec();
        sorted_ids.sort();
        sorted_ids.dedup();
        if sorted_ids.is_empty() {
            return Err(StoreError::invalid_params("episode erase requires at least one episode_id"));
        }

        let outcome = self.store.run_space_tx(space_id, auth, |mut tx| {
            let ids = sorted_ids.clone();
            Box::pin(async move {
                let res = async {
                    let conn: &mut PgConnection = &mut tx;
                    let ep_rows = sqlx::query("SELECT episode_id, erased_at IS NOT NULL AS already, legal_hold FROM episodes WHERE space_id=$1 AND episode_id = ANY($2::uuid[])")
                        .bind(space_id)
                        .bind(&ids)
                        .fetch_all(&mut *conn)
                        .await?;
                    let mut already_map: HashMap<Uuid, bool> = HashMap::new();
                    let mut hold_map: HashMap<Uuid, bool> = HashMap::new();
                    for r in &ep_rows {
                        let eid: Uuid = r.get("episode_id");
                        already_map.insert(eid, r.get("already"));
                        hold_map.insert(eid, r.get("legal_hold"));
                    }
                    for id in &ids {
                        if !already_map.contains_key(id) {
                            return Err(StoreError::not_found(format!("episode {id} not found in space")));
                        }
                    }
                    let to_erase: Vec<Uuid> = ids.iter().copied().filter(|i| !already_map.get(i).copied().unwrap_or(true)).collect();
                    if to_erase.is_empty() {
                        return Err(StoreError::not_found("episode not found or already erased"));
                    }
                    for id in &to_erase {
                        if hold_map.get(id).copied().unwrap_or(false) {
                            return Err(StoreError::business("MTX-LEGAL-HOLD", format!("episode {id} is under legal_hold and cannot be erased")));
                        }
                    }
                    for id in &to_erase {
                        let _: bool = sqlx::query_scalar("SELECT memtrace_erase_episode($1, $2)")
                            .bind(space_id)
                            .bind(id)
                            .fetch_one(&mut *conn)
                            .await?;
                    }

                    let (affected_rev_ids, zero_ev_pairs) = compute_unsupported_derived_revisions(conn, space_id, &ids).await?;
                    let zero_rev_ids: Vec<Uuid> = zero_ev_pairs.iter().map(|(r, _)| *r).collect();
                    let events: Vec<BranchEventSpec> = zero_ev_pairs
                        .iter()
                        .map(|(_rid, aid)| BranchEventSpec { assertion_id: *aid, revision_id: None, state: "retracted".into() })
                        .collect();

                    let payload_ref = json!({
                        "erased_episode_ids": to_erase.iter().map(ToString::to_string).collect::<Vec<_>>(),
                        "retracted_derived_revision_ids": zero_rev_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
                    });
                    let payload_seed = sha_tag(serde_json::to_string(&payload_ref).unwrap_or_default().as_bytes());
                    let commit = commit_batch(
                        conn, space_id, branch_id, &auth.principal_id, &auth.agent_id,
                        "erase episodes and retract unsupported derived assertions",
                        &payload_seed, None, "episode.erase", &payload_ref, &events,
                    ).await?;

                    let proc_ids: Vec<Uuid> = sqlx::query_scalar(
                        "UPDATE procedure_versions SET status = CASE WHEN status='active' THEN 'deprecated' ELSE 'quarantined' END \
                         WHERE space_id=$1 AND (derived_from_episode_ids && $2::uuid[]) AND status IN ('candidate','validating','shadow','active') \
                         RETURNING procedure_version_id",
                    )
                    .bind(space_id)
                    .bind(&ids)
                    .fetch_all(&mut *conn)
                    .await?;

                    let recomputed_profiles = run_profile_cleanup_in_tx(conn, space_id, None, &affected_rev_ids).await?;

                    let mut target_strings: HashSet<String> = ids.iter().map(ToString::to_string).collect();
                    for r in &zero_rev_ids {
                        target_strings.insert(r.to_string());
                    }
                    let rejected_proposals = reject_stale_proposals_in_tx(conn, space_id, &target_strings).await?;

                    let purge_res: Value = if zero_rev_ids.is_empty() {
                        json!({"search_deleted": 0, "embeddings_deleted": 0})
                    } else {
                        sqlx::query_scalar("SELECT public.memtrace_purge_revision_index($1, $2::uuid[])")
                            .bind(space_id)
                            .bind(&zero_rev_ids)
                            .fetch_one(&mut *conn)
                            .await?
                    };

                    let report = json!({
                        "status": "applied",
                        "commit_id": commit.commit_id,
                        "erased_episode_ids": to_erase.iter().map(ToString::to_string).collect::<Vec<_>>(),
                        "affected_evidence_revision_count": affected_rev_ids.len(),
                        "retracted_derived_revision_ids": zero_rev_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
                        "retired_procedure_version_ids": proc_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
                        "recomputed_profile_pages": recomputed_profiles,
                        "rejected_pending_proposals": rejected_proposals,
                        "purged_search_rows": purge_res.get("search_deleted").and_then(Value::as_i64).unwrap_or(0),
                        "purged_embedding_rows": purge_res.get("embeddings_deleted").and_then(Value::as_i64).unwrap_or(0),
                    });
                    append_audit(conn, "correct.erase_episode", Some(space_id), "episode_set", &to_erase[0].to_string(), "applied", &report).await?;
                    Ok(ClosureOutcome { commit_id: commit.commit_id, report })
                }.await;
                (tx, res)
            })
        }).await?;

        sqlx::query("UPDATE spaces SET acl_epoch=acl_epoch+1 WHERE tenant_id=$1 AND space_id=$2")
            .bind(auth.tenant_id)
            .bind(space_id)
            .execute(&self.store.admin_pool)
            .await?;

        Ok(outcome)
    }

    pub async fn resolve_source_selector_episodes(&self, auth: &AuthContext, space_id: Uuid, selector: &Value) -> SResult<Vec<Uuid>> {
        let ep_sel: Option<Uuid> = selector
            .get("source_episode_id")
            .or_else(|| selector.get("episode_id"))
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok());
        let sess_sel: Option<String> = selector.get("session_id").and_then(Value::as_str).map(str::to_string);
        let ids = self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let res = sqlx::query_scalar::<_, Uuid>(
                    "SELECT episode_id FROM episodes WHERE space_id=$1 AND ($2::uuid IS NULL OR episode_id=$2) AND ($3::text IS NULL OR session_id=$3) ORDER BY episode_id",
                )
                .bind(space_id).bind(ep_sel).bind(&sess_sel)
                .fetch_all(&mut *tx).await.map_err(StoreError::from);
                (tx, res)
            })
        }).await?;
        if ids.is_empty() {
            return Err(StoreError::not_found("no episodes matched source selector"));
        }
        Ok(ids)
    }

    pub async fn list_recent_erased_episode_ids(&self, auth: &AuthContext, space_id: Uuid, limit: i64) -> SResult<Vec<Uuid>> {
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let res = sqlx::query_scalar::<_, Uuid>(
                    "SELECT episode_id FROM episodes WHERE space_id=$1 AND erased_at IS NOT NULL ORDER BY erased_at DESC LIMIT $2",
                )
                .bind(space_id)
                .bind(limit.clamp(1, 100))
                .fetch_all(&mut *tx)
                .await
                .map_err(StoreError::from);
                (tx, res)
            })
        }).await
    }

    pub async fn verify_episode_erasure(&self, auth: &AuthContext, space_id: Uuid, ep_id: Uuid) -> SResult<Value> {
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let res = async {
                    let conn: &mut PgConnection = &mut tx;
                    let ep_row = sqlx::query(
                        "SELECT (erased_at IS NOT NULL) AS erased, (content IS NULL AND content_sha256 IS NULL AND blob_sha256 IS NULL AND blob_bytes IS NULL) AS cleared, COALESCE(search_body, '') AS sb \
                         FROM episodes WHERE space_id=$1 AND episode_id=$2",
                    )
                    .bind(space_id)
                    .bind(ep_id)
                    .fetch_optional(&mut *conn)
                    .await?;
                    let Some(erow) = ep_row else {
                        return Err(StoreError::not_found(format!("episode {ep_id} not found in space")));
                    };
                    let erased: bool = erow.get("erased");
                    let tombstone_clean: bool = erow.get::<bool, _>("cleared") && erow.get::<String, _>("sb").is_empty();

                    let search_residue: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM search_documents WHERE space_id=$1 AND item_kind='episode' AND item_id=$2",
                    )
                    .bind(space_id).bind(ep_id).fetch_one(&mut *conn).await?;
                    let emb_residue: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM embeddings_mp_default WHERE space_id=$1 AND source_item_id=$2",
                    )
                    .bind(space_id).bind(ep_id).fetch_one(&mut *conn).await?;

                    let (affected_rev_ids, zero_pairs) = compute_unsupported_derived_revisions(conn, space_id, &[ep_id]).await?;
                    let zero_rev_set: HashSet<Uuid> = zero_pairs.iter().map(|(r, _)| *r).collect();

                    let default_branch: Uuid = sqlx::query_scalar("SELECT default_branch_id FROM spaces WHERE space_id=$1")
                        .bind(space_id).fetch_one(&mut *conn).await?;
                    let visible_at_head = query_visible_facts_by_ids(
                        conn, space_id, default_branch, i64::MAX / 2, Utc::now(), true, &[], &[], &affected_rev_ids,
                    ).await?;
                    let leaking_derived: Vec<Uuid> = visible_at_head.iter().map(|f| f.revision_id).filter(|r| zero_rev_set.contains(r)).collect();

                    let active_derived_procs: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM procedure_versions WHERE space_id=$1 AND (derived_from_episode_ids && ARRAY[$2]::uuid[]) AND status IN ('active','candidate','validating','shadow')",
                    )
                    .bind(space_id).bind(ep_id).fetch_one(&mut *conn).await?;

                    let zero_vec: Vec<Uuid> = zero_rev_set.iter().copied().collect();
                    let stale_profiles: i64 = if zero_vec.is_empty() {
                        0
                    } else {
                        sqlx::query_scalar("SELECT COUNT(*) FROM profile_pages WHERE space_id=$1 AND evidence_revision_ids && $2::uuid[]")
                            .bind(space_id).bind(&zero_vec).fetch_one(&mut *conn).await?
                    };

                    let ok = erased
                        && tombstone_clean
                        && search_residue == 0
                        && emb_residue == 0
                        && leaking_derived.is_empty()
                        && active_derived_procs == 0
                        && stale_profiles == 0;

                    Ok(json!({
                        "episode_id": ep_id,
                        "erased": erased,
                        "tombstone_clean": tombstone_clean,
                        "search_docs_residue": search_residue,
                        "embeddings_residue": emb_residue,
                        "unsupported_derived_revisions_total": zero_rev_set.len(),
                        "leaking_derived_revisions": leaking_derived.iter().map(ToString::to_string).collect::<Vec<_>>(),
                        "active_derived_procedure_residue": active_derived_procs,
                        "stale_profile_page_references": stale_profiles,
                        "ok": ok,
                    }))
                }.await;
                (tx, res)
            })
        }).await
    }
}
