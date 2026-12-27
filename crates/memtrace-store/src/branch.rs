use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::policy::merge3;
use memtrace_core::types::ScopeName;

use crate::authz::AuthContext;
use crate::commits::{commit_batch, fork_branch_internal, load_branch_meta, BranchEventSpec};
use crate::engine::Engine;
use crate::error::{StoreError, SResult};

pub async fn branch_state_map(conn: &mut PgConnection, space_id: Uuid, branch_id: Uuid, local_seq: i64) -> SResult<BTreeMap<Uuid, (Option<Uuid>, String)>> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (e.assertion_id) e.assertion_id, e.revision_id, e.state
         FROM branch_lineage l
         JOIN branch_assertion_events e ON e.space_id=l.space_id AND e.branch_id=l.ancestor_branch_id
         WHERE l.space_id=$1 AND l.branch_id=$2
           AND e.event_seq <= CASE WHEN l.depth=0 THEN $3 ELSE l.ancestor_asof_local_seq END
         ORDER BY e.assertion_id, l.depth ASC, e.event_seq DESC",
    )
    .bind(space_id)
    .bind(branch_id)
    .bind(local_seq)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = BTreeMap::new();
    for r in rows {
        let aid: Uuid = r.try_get("assertion_id")?;
        let rid: Option<Uuid> = r.try_get("revision_id")?;
        let st: String = r.try_get("state")?;
        let effective = if st == "retracted" || rid.is_none() { (None, "retracted".to_string()) } else { (rid, st) };
        out.insert(aid, effective);
    }
    Ok(out)
}

impl Engine {
    pub async fn tool_branch(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("").to_string();
        let space_id = Uuid::parse_str(input.get("space_id").and_then(Value::as_str).unwrap_or(""))
            .map_err(|_| StoreError::invalid_params("space_id must be valid uuid"))?;

        match action.as_str() {
            "fork" => {
                self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
                let src_branch = match input.get("branch_id").and_then(Value::as_str) {
                    Some(b) => Uuid::parse_str(b).map_err(|_| StoreError::invalid_params("branch_id invalid uuid"))?,
                    None => self.default_branch_of(space_id).await?,
                };
                let new_name = input.get("new_branch_name").and_then(Value::as_str).map(str::to_string)
                    .unwrap_or_else(|| format!("fork-{}", &Uuid::now_v7().simple().to_string()[..8]));
                let at_seq = if let Some(c) = input.get("commit_id").and_then(Value::as_str) {
                    let cid = Uuid::parse_str(c).map_err(|_| StoreError::invalid_params("commit_id invalid"))?;
                    let admin_pool = self.store.resolve_space_admin_pool(space_id).await?;
                    sqlx::query_scalar::<_, i64>("SELECT local_seq FROM space_commits WHERE space_id=$1 AND commit_id=$2")
                        .bind(space_id).bind(cid).fetch_optional(&admin_pool).await?
                } else {
                    input.get("local_seq").and_then(Value::as_i64)
                };
                let author = auth.principal_id.clone();
                let agent = auth.agent_id.clone();
                let nn = new_name.clone();
                let (new_branch, commit) = self.store.run_space_tx(space_id, auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;
 fork_branch_internal(&mut *conn, space_id, src_branch, at_seq, &nn, &author, &agent).await 
    }).await;
    (tx, res)
})
}).await?;
                Ok(json!({"action": "fork", "status": "completed", "branch_id": new_branch, "commit_id": commit.commit_id}))
            }
            "tag" => {
                self.ensure_space_access(auth, space_id, ScopeName::Write).await?;
                let tag_name = input.get("tag_name").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("tag_name required for tag"))?;
                let branch_id = match input.get("branch_id").and_then(Value::as_str) {
                    Some(b) => Uuid::parse_str(b).map_err(|_| StoreError::invalid_params("branch_id invalid"))?,
                    None => self.default_branch_of(space_id).await?,
                };
                let commit_id = match input.get("commit_id").and_then(Value::as_str) {
                    Some(c) => Uuid::parse_str(c).map_err(|_| StoreError::invalid_params("commit_id invalid"))?,
                    None => self.store.run_space_tx(space_id, auth, |mut tx| {

                        
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;
 Ok(load_branch_meta(&mut *conn, space_id, branch_id).await?.head_commit_id) 
    }).await;
    (tx, res)
})
}).await?,
                };
                let created_by = auth.principal_id.clone();
                self.store.run_space_tx(space_id, auth, |mut tx| {

                    let tn = tag_name.to_string();
                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        let existing: Option<Uuid> = sqlx::query_scalar("SELECT commit_id FROM tags WHERE space_id=$1 AND tag_name=$2")
                            .bind(space_id).bind(&tn).fetch_optional(&mut *conn).await?;
                        if let Some(ec) = existing {
                            if ec != commit_id {
                                return Err(StoreError::business("MTX-TAG-IMMUTABLE", format!("tag '{tn}' already points to another immutable commit")));
                            }
                            return Ok(());
                        }
                        sqlx::query("INSERT INTO tags (tenant_id, space_id, tag_name, commit_id, created_by) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4)")
                            .bind(space_id).bind(&tn).bind(commit_id).bind(&created_by).execute(&mut *conn).await?;
                        Ok(())
                    
    }).await;
    (tx, res)
})
}).await?;
                Ok(json!({"action": "tag", "status": "completed", "commit_id": commit_id, "branch_id": branch_id}))
            }
            "diff" => {
                self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
                let left_b = match input.get("branch_id").and_then(Value::as_str) {
                    Some(b) => Uuid::parse_str(b).map_err(|_| StoreError::invalid_params("branch_id invalid"))?,
                    None => self.default_branch_of(space_id).await?,
                };
                let right_b = match input.get("target_branch_id").and_then(Value::as_str) {
                    Some(b) => Uuid::parse_str(b).map_err(|_| StoreError::invalid_params("target_branch_id invalid"))?,
                    None => self.default_branch_of(space_id).await?,
                };
                let (diff, conflicts) = self.compute_branch_diff(auth, space_id, right_b, left_b, None).await?;
                Ok(json!({"action": "diff", "status": "completed", "branch_id": left_b, "diff": diff, "conflicts": conflicts}))
            }
            "merge" => {
                self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
                let src_branch = match input.get("branch_id").and_then(Value::as_str) {
                    Some(b) => Uuid::parse_str(b).map_err(|_| StoreError::invalid_params("branch_id invalid"))?,
                    None => self.default_branch_of(space_id).await?,
                };
                let target_branch = match input.get("target_branch_id").and_then(Value::as_str) {
                    Some(b) => Uuid::parse_str(b).map_err(|_| StoreError::invalid_params("target_branch_id invalid"))?,
                    None => self.default_branch_of(space_id).await?,
                };
                self.ensure_branch_write_access(auth, space_id, target_branch).await?;

                let (events, diff, conflicts, src_head) = self.plan_three_way_merge(auth, space_id, src_branch, target_branch).await?;
                let dry_run = input.get("dry_run").and_then(Value::as_bool).unwrap_or(true);
                if dry_run {
                    return Ok(json!({
                        "action": "merge", "status": "dry_run", "branch_id": src_branch, "target_branch_id": target_branch,
                        "commit_id": src_head, "diff": diff, "conflicts": conflicts,
                    }));
                }

                if let Some(exp) = input.get("expected_target_commit_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) {
                    let admin_pool = self.store.resolve_space_admin_pool(space_id).await?;
                    let cur_head: Option<Uuid> = sqlx::query_scalar("SELECT head_commit_id FROM branches WHERE space_id=$1 AND branch_id=$2")
                        .bind(space_id).bind(target_branch).fetch_optional(&admin_pool).await?.flatten();
                    if cur_head != Some(exp) {
                        return Ok(json!({"action": "merge", "status": "conflict", "branch_id": target_branch, "target_branch_id": target_branch, "diff": diff, "conflicts": conflicts}));
                    }
                }

                if !conflicts.is_empty() {
                    let payload = json!({"source_branch_id": src_branch, "target_branch_id": target_branch, "events": serde_json::to_value(&events).unwrap_or(Value::Null), "diff": diff});
                    let proposal_id = Uuid::now_v7();
                    let tc = target_branch;
                    self.store.run_space_tx(space_id, auth, |mut tx| {

                        
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                            sqlx::query("INSERT INTO proposals (tenant_id, space_id, proposal_id, kind, status, target_branch_id, payload, diff, created_by) VALUES (memtrace_ticket_tenant(), $1, $2, 'branch_merge', 'pending', $3, $4, $5, $6)")
                                .bind(space_id).bind(proposal_id).bind(tc).bind(&payload).bind(&payload["diff"]).bind(&auth.principal_id)
                                .execute(&mut *conn).await?;
                            Ok(())
                        
    }).await;
    (tx, res)
})
}).await?;
                    return Ok(json!({
                        "action": "merge", "status": "approval_required", "branch_id": src_branch, "target_branch_id": target_branch,
                        "proposal_id": proposal_id, "diff": diff, "conflicts": conflicts,
                    }));
                }

                let msg = input.get("message").and_then(Value::as_str).unwrap_or("three-way merge").to_string();
                let ev_count = events.len();
                let commit = self.store.run_space_tx(space_id, auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        commit_batch(&mut *conn, space_id, target_branch, &auth.principal_id, &auth.agent_id, &msg, &format!("merge:{src_branch}:{}", Uuid::now_v7()), None, "branch.merge", &json!({"event_count": ev_count, "source_branch_id": src_branch}), &events).await
                    
    }).await;
    (tx, res)
})
}).await?;
                Ok(json!({
                    "action": "merge", "status": "completed", "branch_id": src_branch, "target_branch_id": target_branch, "commit_id": commit.commit_id,
                    "diff": diff, "conflicts": [],
                }))
            }
            "revert" => {
                self.ensure_space_access(auth, space_id, ScopeName::Write).await?;
                let branch_id = match input.get("branch_id").and_then(Value::as_str) {
                    Some(b) => Uuid::parse_str(b).map_err(|_| StoreError::invalid_params("branch_id invalid"))?,
                    None => self.default_branch_of(space_id).await?,
                };
                let cid = input.get("commit_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("commit_id required for revert"))?;
                let target_cid = Uuid::parse_str(cid).map_err(|_| StoreError::invalid_params("commit_id invalid"))?;
                let commit = self.store.run_space_tx(space_id, auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        let row = sqlx::query("SELECT local_seq FROM space_commits WHERE space_id=$1 AND commit_id=$2 AND branch_id=$3")
                            .bind(space_id).bind(target_cid).bind(branch_id).fetch_optional(&mut *conn).await?
                            .ok_or_else(|| StoreError::not_found("commit to revert not found on target branch"))?;
                        let cseq: i64 = row.try_get("local_seq")?;
                        let before = branch_state_map(&mut *conn, space_id, branch_id, cseq - 1).await?;
                        let after = branch_state_map(&mut *conn, space_id, branch_id, i64::MAX / 2).await?;
                        let mut keys: HashSet<Uuid> = before.keys().copied().collect();
                        keys.extend(after.keys().copied());
                        let mut events = Vec::new();
                        for aid in keys {
                            let b = before.get(&aid).cloned().unwrap_or((None, "retracted".into()));
                            let a = after.get(&aid).cloned().unwrap_or((None, "retracted".into()));
                            if b != a {
                                events.push(BranchEventSpec { assertion_id: aid, revision_id: b.0, state: b.1 });
                            }
                        }
                        commit_batch(&mut *conn, space_id, branch_id, &auth.principal_id, &auth.agent_id, &format!("revert commit {target_cid}"), &format!("revert:{target_cid}"), None, "branch.revert", &json!({"reverted_commit_id": target_cid}), &events).await
                    
    }).await;
    (tx, res)
})
}).await?;
                Ok(json!({"action": "revert", "status": "completed", "branch_id": branch_id, "commit_id": commit.commit_id}))
            }
            "rebase" => {
                self.ensure_space_access(auth, space_id, ScopeName::Write).await?;
                let branch_id = Uuid::parse_str(input.get("branch_id").and_then(Value::as_str).unwrap_or(""))
                    .map_err(|_| StoreError::invalid_params("branch_id required for rebase"))?;
                self.rebase_branch(auth.tenant_id, auth, space_id, branch_id, input.get("target_branch_id").and_then(Value::as_str)).await
            }
            _ => Err(StoreError::invalid_params(format!("unsupported branch action '{action}'"))),
        }
    }

    pub async fn compute_branch_diff(&self, auth: &AuthContext, space_id: Uuid, a_branch: Uuid, b_branch: Uuid, at_seq: Option<i64>) -> SResult<(Value, Vec<Value>)> {
        self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let ma = load_branch_meta(&mut *conn, space_id, a_branch).await?;
                let mb = load_branch_meta(&mut *conn, space_id, b_branch).await?;
                let sa = at_seq.unwrap_or(ma.head_local_seq).min(ma.head_local_seq);
                let sb = at_seq.unwrap_or(mb.head_local_seq).min(mb.head_local_seq);
                let map_a = branch_state_map(&mut *conn, space_id, a_branch, sa).await?;
                let map_b = branch_state_map(&mut *conn, space_id, b_branch, sb).await?;
                let mut keys: BTreeSet<Uuid> = map_a.keys().copied().collect();
                for k in map_b.keys() {
                    keys.insert(*k);
                }
                let mut added = 0i64;
                let mut modified = 0i64;
                let mut removed = 0i64;
                for k in keys {
                    let va = map_a.get(&k).filter(|v| v.1 != "retracted");
                    let vb = map_b.get(&k).filter(|v| v.1 != "retracted");
                    match (va, vb) {
                        (None, Some(_)) => added += 1,
                        (Some(_), None) => removed += 1,
                        (Some(x), Some(y)) if x != y => modified += 1,
                        _ => {}
                    }
                }
                Ok((json!({"added": added, "modified": modified, "removed": removed, "conflict_count": 0}), Vec::new()))
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn plan_three_way_merge(&self, auth: &AuthContext, space_id: Uuid, src_branch: Uuid, target_branch: Uuid) -> SResult<(Vec<BranchEventSpec>, Value, Vec<Value>, Uuid)> {
        self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let src = load_branch_meta(&mut *conn, space_id, src_branch).await?;
                let tgt = load_branch_meta(&mut *conn, space_id, target_branch).await?;
                let base_branch = src.parent_branch_id.unwrap_or(target_branch);
                let base_seq = src.fork_parent_local_seq.unwrap_or(tgt.head_local_seq);
                let base_map = branch_state_map(&mut *conn, space_id, base_branch, base_seq).await?;
                let ours_map = branch_state_map(&mut *conn, space_id, target_branch, tgt.head_local_seq).await?;
                let theirs_map = branch_state_map(&mut *conn, space_id, src_branch, src.head_local_seq).await?;

                let mut keys: BTreeSet<Uuid> = base_map.keys().copied().collect();
                for k in ours_map.keys().chain(theirs_map.keys()) {
                    keys.insert(*k);
                }

                let mut events = Vec::new();
                let mut added = 0i64;
                let mut modified = 0i64;
                let mut removed = 0i64;
                let mut conflicts = Vec::new();

                for aid in keys {
                    let b = val_for_merge(base_map.get(&aid));
                    let o = val_for_merge(ours_map.get(&aid));
                    let t = val_for_merge(theirs_map.get(&aid));
                    let dec = merge3(&b, &o, &t);
                    if dec == "merge_conflict_proposal" {
                        conflicts.push(json!({"assertion_id": aid, "base": b, "ours": o, "theirs": t}));
                        continue;
                    }
                    let chosen = if dec == "take_theirs" { t } else { o };
                    let cur_target = ours_map.get(&aid).cloned().unwrap_or((None, "retracted".into()));
                    let target_current_v = val_for_merge(Some(&cur_target));
                    if chosen != target_current_v {
                        let target_has_val = after_merge_view(&chosen);
                        if cur_target.1 == "retracted" && target_has_val {
                            added += 1;
                        } else if !target_has_val && cur_target.1 != "retracted" {
                            removed += 1;
                        } else {
                            modified += 1;
                        }
                        let (rev_opt, st) = chosen_state_tuple(&chosen);
                        events.push(BranchEventSpec { assertion_id: aid, revision_id: rev_opt, state: st });
                    }
                }
                let diff = json!({"added": added, "modified": modified, "removed": removed, "conflict_count": conflicts.len()});
                Ok((events, diff, conflicts, src.head_commit_id))
            
    }).await;
    (tx, res)
})
}).await
    }

    async fn rebase_branch(&self, tenant_id: Uuid, auth: &AuthContext, space_id: Uuid, branch_id: Uuid, target_branch_str: Option<&str>) -> SResult<Value> {
        let admin_pool = self.store.resolve_space_admin_pool(space_id).await?;
        let mut tx = admin_pool.begin().await?;
        let ticket = auth.mint_ticket(&self.store.ticket_key, 120)?;
        sqlx::query("SELECT set_config('app.authz_ticket', $1, true)").bind(&ticket).execute(&mut *tx).await?;
        let brow = sqlx::query("SELECT parent_branch_id, head_local_seq, head_commit_id FROM branches WHERE tenant_id=$1 AND space_id=$2 AND branch_id=$3 FOR UPDATE")
            .bind(tenant_id).bind(space_id).bind(branch_id).fetch_optional(&mut *tx).await?
            .ok_or_else(|| StoreError::not_found("branch to rebase not found"))?;
        let parent_id: Uuid = brow.try_get::<Option<Uuid>, _>("parent_branch_id")?
            .ok_or_else(|| StoreError::business("MTX-REBASE-ROOT", "root branch has no parent to rebase onto"))?;
        let target_parent = if let Some(ts) = target_branch_str {
            Uuid::parse_str(ts).map_err(|_| StoreError::invalid_params("target_branch_id invalid"))?
        } else {
            parent_id
        };
        let prow = sqlx::query("SELECT head_local_seq FROM branches WHERE tenant_id=$1 AND space_id=$2 AND branch_id=$3")
            .bind(tenant_id).bind(space_id).bind(target_parent).fetch_one(&mut *tx).await?;
        let new_fork_seq: i64 = prow.try_get("head_local_seq")?;
        let old_head_local: i64 = brow.try_get("head_local_seq")?;
        let old_head_commit: Uuid = brow.try_get("head_commit_id")?;

        sqlx::query("DELETE FROM branch_lineage WHERE tenant_id=$1 AND space_id=$2 AND branch_id=$3 AND depth > 0")
            .bind(tenant_id).bind(space_id).bind(branch_id).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO branch_lineage (tenant_id, space_id, branch_id, ancestor_branch_id, ancestor_asof_local_seq, depth)
             SELECT l.tenant_id, l.space_id, $3, l.ancestor_branch_id,
                    CASE WHEN l.depth = 0 THEN $4 ELSE l.ancestor_asof_local_seq END, (l.depth + 1)::int
             FROM branch_lineage l WHERE l.tenant_id=$1 AND l.space_id=$2 AND l.branch_id=$5",
        )
        .bind(tenant_id).bind(space_id).bind(branch_id).bind(new_fork_seq).bind(target_parent).execute(&mut *tx).await?;
        sqlx::query("UPDATE branches SET parent_branch_id=$3, fork_parent_local_seq=$4 WHERE tenant_id=$1 AND space_id=$2 AND branch_id=$5")
            .bind(tenant_id).bind(space_id).bind(target_parent).bind(new_fork_seq).bind(branch_id).execute(&mut *tx).await?;

        let seq_row = sqlx::query("SELECT out_space_seq, out_committed_at FROM memtrace_next_space_seq($1)")
            .bind(space_id).fetch_one(&mut *tx).await?;
        let space_seq: i64 = seq_row.try_get("out_space_seq")?;
        let committed_at: chrono::DateTime<chrono::Utc> = seq_row.try_get("out_committed_at")?;
        let new_local = old_head_local + 1;
        let commit_id = Uuid::now_v7();
        let batch_hash = memtrace_core::hash::sha_tag(format!("rebase:{branch_id}:{new_local}:{space_seq}").as_bytes());
        sqlx::query(
            "INSERT INTO space_commits (tenant_id, space_id, commit_id, branch_id, local_seq, space_seq, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version, prev_hash, batch_hash)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, '1', NULL, $12)",
        )
        .bind(tenant_id).bind(space_id).bind(commit_id).bind(branch_id).bind(new_local).bind(space_seq)
        .bind(old_head_commit).bind(committed_at).bind(&auth.principal_id).bind(&auth.agent_id)
        .bind(format!("rebase onto branch {target_parent}@{new_fork_seq}")).bind(&batch_hash).execute(&mut *tx).await?;
        sqlx::query("UPDATE branches SET head_local_seq=$3, head_commit_id=$4, last_commit_at=$5 WHERE tenant_id=$1 AND space_id=$2 AND branch_id=$6")
            .bind(tenant_id).bind(space_id).bind(new_local).bind(commit_id).bind(committed_at).bind(branch_id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO change_log (tenant_id, space_id, space_seq, branch_id, commit_id, op_kind, payload_ref) VALUES ($1, $2, $3, $4, $5, 'branch.rebase', $6)")
            .bind(tenant_id).bind(space_id).bind(space_seq).bind(branch_id).bind(commit_id).bind(json!({"new_fork_parent_local_seq": new_fork_seq})).execute(&mut *tx).await?;
        tx.commit().await?;

        Ok(json!({"action": "rebase", "status": "completed", "branch_id": branch_id, "commit_id": commit_id}))
    }

    pub async fn resolve_branch_meta_for_read(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid) -> SResult<crate::commits::BranchMeta> {
        self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;
 load_branch_meta(&mut *conn, space_id, branch_id).await 
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn effective_local_seq_for_branch(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid, commit_pin: Option<Uuid>, known_at: Option<chrono::DateTime<chrono::Utc>>) -> SResult<(i64, Uuid)> {
        self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                if let Some(cid) = commit_pin {
                    let row = sqlx::query("SELECT local_seq FROM space_commits WHERE space_id=$1 AND commit_id=$2 AND branch_id=$3")
                        .bind(space_id).bind(cid).bind(branch_id).fetch_optional(&mut *conn).await?;
                    if let Some(r) = row {
                        let ls: i64 = r.try_get("local_seq")?;
                        return Ok((ls, cid));
                    }
                }
                if let Some(ka) = known_at {
                    let row = sqlx::query("SELECT local_seq, commit_id FROM space_commits WHERE space_id=$1 AND branch_id=$2 AND committed_at <= $3 ORDER BY local_seq DESC LIMIT 1")
                        .bind(space_id).bind(branch_id).bind(ka).fetch_optional(&mut *conn).await?;
                    if let Some(r) = row {
                        return Ok((r.try_get("local_seq")?, r.try_get("commit_id")?));
                    }
                    return Err(StoreError::business("MTX-NOT-AT-TIME", "branch did not exist at known_at watermark"));
                }
                let bm = load_branch_meta(&mut *conn, space_id, branch_id).await?;
                Ok((bm.head_local_seq, bm.head_commit_id))
            
    }).await;
    (tx, res)
})
}).await
    }
}

fn val_for_merge(v: Option<&(Option<Uuid>, String)>) -> Value {
    match v {
        None => Value::Null,
        Some((rid, st)) => json!({"revision_id": rid, "state": st}),
    }
}

fn after_merge_view(v: &Value) -> bool {
    v.get("state").and_then(Value::as_str).map(|s| s != "retracted" && !v.is_null()).unwrap_or(false)
}

fn chosen_state_tuple(v: &Value) -> (Option<Uuid>, String) {
    if v.is_null() {
        return (None, "retracted".into());
    }
    let rid = v.get("revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
    let st = v.get("state").and_then(Value::as_str).unwrap_or("active").to_string();
    if rid.is_none() { (None, "retracted".into()) } else { (rid, st) }
}
