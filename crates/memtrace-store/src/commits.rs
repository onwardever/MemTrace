use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::hash::sha_tag;

use crate::error::{StoreError, SResult};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchEventSpec {
    pub assertion_id: Uuid,
    pub revision_id: Option<Uuid>,
    pub state: String,
}

#[derive(Debug, Clone)]
pub struct CommitOutcome {
    pub commit_id: Uuid,
    pub branch_id: Uuid,
    pub local_seq: i64,
    pub space_seq: i64,
    pub committed_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct BranchMeta {
    pub branch_id: Uuid,
    pub name: String,
    pub parent_branch_id: Option<Uuid>,
    pub fork_parent_local_seq: Option<i64>,
    pub head_local_seq: i64,
    pub head_commit_id: Uuid,
    pub max_depth: i64,
}

pub async fn load_branch_meta(conn: &mut PgConnection, space_id: Uuid, branch_id: Uuid) -> SResult<BranchMeta> {
    let row = sqlx::query(
        "SELECT b.branch_id, b.name, b.parent_branch_id, b.fork_parent_local_seq, b.head_local_seq, b.head_commit_id,
                COALESCE(MAX(l.depth), 0)::bigint AS max_depth
         FROM branches b
         LEFT JOIN branch_lineage l ON l.tenant_id=b.tenant_id AND l.space_id=b.space_id AND l.branch_id=b.branch_id
         WHERE b.space_id=$1 AND b.branch_id=$2
         GROUP BY b.tenant_id, b.space_id, b.branch_id",
    )
    .bind(space_id)
    .bind(branch_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| StoreError::not_found(format!("branch {branch_id} not found in space {space_id}")))?;
    Ok(BranchMeta {
        branch_id: row.try_get("branch_id")?,
        name: row.try_get("name")?,
        parent_branch_id: row.try_get("parent_branch_id")?,
        fork_parent_local_seq: row.try_get("fork_parent_local_seq")?,
        head_local_seq: row.try_get("head_local_seq")?,
        head_commit_id: row.try_get::<Option<Uuid>, _>("head_commit_id")?.unwrap_or_else(Uuid::nil),
        max_depth: row.try_get::<i64, _>("max_depth")?,
    })
}

pub async fn resolve_branch_ref(conn: &mut PgConnection, space_id: Uuid, ref_name: Option<&str>, branch_id: Option<Uuid>, commit_id: Option<Uuid>) -> SResult<BranchMeta> {
    if let Some(cid) = commit_id {
        let r = sqlx::query("SELECT branch_id, local_seq FROM space_commits WHERE space_id=$1 AND commit_id=$2")
            .bind(space_id)
            .bind(cid)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or_else(|| StoreError::not_found(format!("commit {cid} not found")))?;
        let bid: Uuid = r.try_get("branch_id")?;
        return load_branch_meta(&mut *conn, space_id, bid).await;
    }
    if let Some(bid) = branch_id {
        return load_branch_meta(&mut *conn, space_id, bid).await;
    }
    if let Some(name) = ref_name {
        if let Some(row) = sqlx::query("SELECT tag_name, commit_id FROM tags WHERE space_id=$1 AND tag_name=$2")
            .bind(space_id)
            .bind(name)
            .fetch_optional(&mut *conn)
            .await?
        {
            let cid: Uuid = row.try_get("commit_id")?;
            let r = sqlx::query("SELECT branch_id FROM space_commits WHERE space_id=$1 AND commit_id=$2").bind(space_id).bind(cid).fetch_one(&mut *conn).await?;
            let bid: Uuid = r.try_get("branch_id")?;
            return load_branch_meta(&mut *conn, space_id, bid).await;
        }
        let bid: Option<Uuid> = sqlx::query_scalar("SELECT branch_id FROM branches WHERE space_id=$1 AND name=$2")
            .bind(space_id)
            .bind(name)
            .fetch_optional(&mut *conn)
            .await?;
        if let Some(id) = bid {
            return load_branch_meta(&mut *conn, space_id, id).await;
        }
        return Err(StoreError::not_found(format!("branch or tag '{name}' not found in space {space_id}")));
    }
    let default_id: Option<Uuid> = sqlx::query_scalar("SELECT default_branch_id FROM spaces WHERE space_id=$1")
        .bind(space_id)
        .fetch_optional(&mut *conn)
        .await?
        .flatten();
    let bid = default_id.ok_or_else(|| StoreError::not_found(format!("space {space_id} has no default branch")))?;
    load_branch_meta(&mut *conn, space_id, bid).await
}

#[allow(clippy::too_many_arguments)]
pub async fn commit_batch(
    conn: &mut PgConnection,
    space_id: Uuid,
    branch_id: Uuid,
    author_principal: &str,
    actor_agent: &str,
    reason: &str,
    payload_seed: &str,
    expected_head_local_seq: Option<i64>,
    op_kind: &str,
    payload_ref: &Value,
    events: &[BranchEventSpec],
) -> SResult<CommitOutcome> {
    let brow = sqlx::query(
        "SELECT b.head_local_seq, b.head_commit_id, p.batch_hash AS prev_hash
         FROM branches b
         LEFT JOIN space_commits p ON p.space_id=b.space_id AND p.commit_id=b.head_commit_id
         WHERE b.space_id=$1 AND b.branch_id=$2
         FOR UPDATE OF b",
    )
    .bind(space_id)
    .bind(branch_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| StoreError::not_found(format!("branch {branch_id} not found")))?;

    let head_local_seq: i64 = brow.try_get("head_local_seq")?;
    if let Some(expected) = expected_head_local_seq {
        if expected != head_local_seq {
            return Err(StoreError {
                code: "MTX-BRANCH-HEAD-CONFLICT".into(),
                message: format!("concurrent branch head advanced: expected {expected}, actual {head_local_seq}"),
                retryable: true,
                is_protocol: false,
                latest: None,
            }
            .with_latest(json!({"head_local_seq": head_local_seq, "head_commit_id": brow.try_get::<Option<Uuid>, _>("head_commit_id")?})));
        }
    }

    let rstate: Option<String> = sqlx::query_scalar("SELECT state FROM space_routing WHERE space_id=$1 FOR UPDATE")
        .bind(space_id)
        .fetch_optional(&mut *conn)
        .await?;
    if let Some(st) = rstate {
        if st != "active" {
            return Err(StoreError {
                code: "MTX-WRITE-FENCED".into(),
                message: format!("space {space_id} routing state '{st}' fences off new writes"),
                retryable: false,
                is_protocol: false,
                latest: Some(json!({"state": st, "space_id": space_id})),
            });
        }
    }

    let seq_row = sqlx::query("SELECT out_space_seq, out_committed_at FROM memtrace_next_space_seq($1)")
        .bind(space_id)
        .fetch_one(&mut *conn)
        .await?;
    let space_seq: i64 = seq_row.try_get("out_space_seq")?;
    let committed_at: DateTime<Utc> = seq_row.try_get("out_committed_at")?;

    let new_local_seq = head_local_seq + 1;
    let commit_id = Uuid::now_v7();
    let parent_commit_id: Option<Uuid> = brow.try_get("head_commit_id")?;
    let prev_hash: Option<String> = brow.try_get("prev_hash")?;
    let batch_hash = sha_tag(format!("{payload_seed}|{space_id}|{branch_id}|{new_local_seq}|{space_seq}").as_bytes());

    sqlx::query(
        "INSERT INTO space_commits (tenant_id, space_id, commit_id, branch_id, local_seq, space_seq, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version, prev_hash, batch_hash)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, '1', $11, $12)",
    )
    .bind(space_id)
    .bind(commit_id)
    .bind(branch_id)
    .bind(new_local_seq)
    .bind(space_seq)
    .bind(parent_commit_id)
    .bind(committed_at)
    .bind(author_principal)
    .bind(actor_agent)
    .bind(reason)
    .bind(&prev_hash)
    .bind(&batch_hash)
    .execute(&mut *conn)
    .await?;

    let mut dedup: std::collections::HashMap<Uuid, &BranchEventSpec> = std::collections::HashMap::new();
    for e in events {
        dedup.insert(e.assertion_id, e);
    }
    let mut ordered: Vec<&&BranchEventSpec> = dedup.values().collect();
    ordered.sort_by_key(|e| e.assertion_id);
    for e in ordered {
        sqlx::query(
            "INSERT INTO branch_assertion_events (tenant_id, space_id, branch_id, assertion_id, event_seq, revision_id, state, commit_id, tx_from)
             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(space_id)
        .bind(branch_id)
        .bind(e.assertion_id)
        .bind(new_local_seq)
        .bind(e.revision_id)
        .bind(&e.state)
        .bind(commit_id)
        .bind(committed_at)
        .execute(&mut *conn)
        .await?;
    }

    sqlx::query(
        "INSERT INTO change_log (tenant_id, space_id, space_seq, branch_id, commit_id, op_kind, payload_ref)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6)",
    )
    .bind(space_id)
    .bind(space_seq)
    .bind(branch_id)
    .bind(commit_id)
    .bind(op_kind)
    .bind(payload_ref)
    .execute(&mut *conn)
    .await?;

    sqlx::query("UPDATE branches SET head_local_seq=$3, head_commit_id=$4, last_commit_at=$5 WHERE space_id=$1 AND branch_id=$2")
        .bind(space_id)
        .bind(branch_id)
        .bind(new_local_seq)
        .bind(commit_id)
        .bind(committed_at)
        .execute(&mut *conn)
        .await?;

    Ok(CommitOutcome { commit_id, branch_id, local_seq: new_local_seq, space_seq, committed_at })
}

pub async fn append_audit(
    conn: &mut PgConnection,
    action: &str,
    space_id: Option<Uuid>,
    target_type: &str,
    target_id: &str,
    decision: &str,
    request_payload: &Value,
) -> SResult<()> {
    let req_bytes = serde_json::to_vec(request_payload).unwrap_or_default();
    let req_hash = sha_tag(&req_bytes);
    sqlx::query("SELECT memtrace_append_audit($1, $2, $3, $4, $5, $6)")
        .bind(action)
        .bind(space_id)
        .bind(target_type)
        .bind(target_id)
        .bind(decision)
        .bind(req_hash)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn fork_branch_internal(
    conn: &mut PgConnection,
    space_id: Uuid,
    source_branch_id: Uuid,
    at_local_seq: Option<i64>,
    new_branch_name: &str,
    actor_principal: &str,
    actor_agent: &str,
) -> SResult<(Uuid, CommitOutcome)> {
    let src = load_branch_meta(&mut *conn, space_id, source_branch_id).await?;
    if src.max_depth >= 8 {
        return Err(StoreError::business("MTX-BRANCH-DEPTH", "branch lineage depth limit (8) exceeded; flatten to a new snapshot branch first"));
    }
    let fork_seq = at_local_seq.unwrap_or(src.head_local_seq).min(src.head_local_seq);

    let parent_commit_at_fork: Uuid = sqlx::query_scalar(
        "SELECT commit_id FROM space_commits WHERE space_id=$1 AND branch_id=$2 AND local_seq <= $3 ORDER BY local_seq DESC LIMIT 1",
    )
    .bind(space_id)
    .bind(source_branch_id)
    .bind(fork_seq)
    .fetch_one(&mut *conn)
    .await?;

    let new_branch_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO branches (tenant_id, space_id, branch_id, name, parent_branch_id, fork_parent_local_seq, fork_parent_tx_at, head_local_seq, status)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, clock_timestamp(), 0, 'active')",
    )
    .bind(space_id)
    .bind(new_branch_id)
    .bind(new_branch_name)
    .bind(source_branch_id)
    .bind(fork_seq)
    .execute(&mut *conn)
    .await?;

    sqlx::query("INSERT INTO branch_lineage (tenant_id, space_id, branch_id, ancestor_branch_id, ancestor_asof_local_seq, depth) VALUES (memtrace_ticket_tenant(), $1, $2, $2, NULL, 0)")
        .bind(space_id)
        .bind(new_branch_id)
        .execute(&mut *conn)
        .await?;

    sqlx::query(
        "INSERT INTO branch_lineage (tenant_id, space_id, branch_id, ancestor_branch_id, ancestor_asof_local_seq, depth)
         SELECT memtrace_ticket_tenant(), $1, $2, l.ancestor_branch_id,
                CASE WHEN l.depth = 0 THEN $3 ELSE l.ancestor_asof_local_seq END,
                (l.depth + 1)::int
         FROM branch_lineage l
         WHERE l.space_id=$1 AND l.branch_id=$4",
    )
    .bind(space_id)
    .bind(new_branch_id)
    .bind(fork_seq)
    .bind(source_branch_id)
    .execute(&mut *conn)
    .await?;

    let init_commit_id = Uuid::now_v7();
    let seq_row = sqlx::query("SELECT out_space_seq, out_committed_at FROM memtrace_next_space_seq($1)")
        .bind(space_id)
        .fetch_one(&mut *conn)
        .await?;
    let new_space_seq: i64 = seq_row.try_get("out_space_seq")?;
    let committed_at: DateTime<Utc> = seq_row.try_get("out_committed_at")?;
    sqlx::query("UPDATE branches SET head_local_seq=1, head_commit_id=$3, last_commit_at=$4 WHERE space_id=$1 AND branch_id=$2")
        .bind(space_id)
        .bind(new_branch_id)
        .bind(init_commit_id)
        .bind(committed_at)
        .execute(&mut *conn)
        .await?;
    let batch_hash = sha_tag(format!("fork:{new_branch_id}:1:{new_space_seq}").as_bytes());
    sqlx::query(
        "INSERT INTO space_commits (tenant_id, space_id, commit_id, branch_id, local_seq, space_seq, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version, prev_hash, batch_hash)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, 1, $4, $5, $6, $7, $8, $9, '1', NULL, $10)",
    )
    .bind(space_id)
    .bind(init_commit_id)
    .bind(new_branch_id)
    .bind(new_space_seq)
    .bind(parent_commit_at_fork)
    .bind(committed_at)
    .bind(actor_principal)
    .bind(actor_agent)
    .bind(format!("fork from branch {source_branch_id}@{fork_seq}"))
    .bind(&batch_hash)
    .execute(&mut *conn)
    .await?;

    sqlx::query("UPDATE branches SET last_commit_at=$3 WHERE space_id=$1 AND branch_id=$2")
        .bind(space_id)
        .bind(new_branch_id)
        .bind(committed_at)
        .execute(&mut *conn)
        .await?;

    sqlx::query(
        "INSERT INTO change_log (tenant_id, space_id, space_seq, branch_id, commit_id, op_kind, payload_ref)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, 'branch.fork', $5)",
    )
    .bind(space_id)
    .bind(new_space_seq)
    .bind(new_branch_id)
    .bind(init_commit_id)
    .bind(json!({"source_branch_id": source_branch_id, "fork_parent_local_seq": fork_seq, "new_branch_name": new_branch_name}))
    .execute(&mut *conn)
    .await?;

    Ok((new_branch_id, CommitOutcome { commit_id: init_commit_id, branch_id: new_branch_id, local_seq: 1, space_seq: new_space_seq, committed_at }))
}
