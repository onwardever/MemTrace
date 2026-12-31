use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::progressive::{
    build_index_markdown, build_topic_markdown, compose_block_content, memory_uri_for_path,
    normalize_relative_label, to_block_context_item_json, topic_path_matches, BlockNavRecord,
};
use memtrace_core::search_text::estimate_tokens;
use memtrace_core::types::ScopeName;

use crate::authz::AuthContext;
use crate::commits::{append_audit, commit_batch};
use crate::engine::Engine;
use crate::error::{StoreError, SResult};

async fn load_blocks_tx(conn: &mut PgConnection, space_id: Uuid) -> SResult<Vec<BlockNavRecord>> {
    let rows = sqlx::query(
        "SELECT block_id, label, content, pinned, scope, session_id, token_limit, write_policy, version \
         FROM context_blocks WHERE space_id=$1 ORDER BY label ASC",
    )
    .bind(space_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let block_id: Uuid = r.try_get("block_id")?;
        let token_limit: i32 = r.try_get("token_limit")?;
        out.push(BlockNavRecord {
            block_id: block_id.to_string(),
            label: r.try_get("label")?,
            content: r.try_get("content")?,
            pinned: r.try_get("pinned")?,
            scope: r.try_get("scope")?,
            session_id: r.try_get::<Option<String>, _>("session_id")?,
            token_limit: token_limit as i64,
            write_policy: r.try_get("write_policy")?,
            version: r.try_get("version")?,
        });
    }
    Ok(out)
}

fn visible_for_caller(r: &BlockNavRecord, session_id: Option<&str>) -> bool {
    if r.scope != "session" {
        return true;
    }
    match (session_id, r.session_id.as_deref()) {
        (Some(want), Some(actual)) => want == actual,
        _ => false,
    }
}

fn resolve_space_ids(input: &Value, default_sid: Option<Uuid>) -> Vec<Uuid> {
    let ids: Vec<Uuid> = input.get("space_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|s| Uuid::parse_str(s).ok())
        .collect();
    if !ids.is_empty() {
        return ids;
    }
    default_sid.into_iter().collect()
}

impl Engine {
    async fn context_snapshots_for_spaces(&self, auth: &AuthContext, space_ids: &[Uuid]) -> SResult<Vec<Value>> {
        let mut snaps = Vec::new();
        for sid in space_ids {
            let r = self.store.run_space_tx(*sid, auth, |mut tx| {
                let sid_c = *sid;
                Box::pin(async move {
                    let res = sqlx::query(
                        "SELECT s.default_branch_id AS bid, b.head_local_seq AS hseq, b.head_commit_id AS hcid \
                         FROM spaces s JOIN branches b ON b.space_id=s.space_id AND b.branch_id=s.default_branch_id WHERE s.space_id=$1",
                    )
                    .bind(sid_c)
                    .fetch_one(&mut *tx)
                    .await
                    .map(|row| (row.get::<Uuid, _>("bid"), row.get::<i64, _>("hseq"), row.get::<Uuid, _>("hcid")))
                    .map_err(StoreError::from);
                    (tx, res)
                })
            }).await?;
            let (bid, hseq, hcid): (Uuid, i64, Uuid) = r;
            snaps.push(json!({
                "space_id": sid.to_string(),
                "branch_id": bid.to_string(),
                "commit_id": hcid.to_string(),
                "local_seq": hseq.max(0),
            }));
        }
        Ok(snaps)
    }

    pub async fn tool_context_progressive_view(&self, auth: &AuthContext, input: &Value, view: &str) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let default_sid = self.resolve_optional_single_space(auth).await?;
        let space_ids = resolve_space_ids(input, default_sid);
        if space_ids.is_empty() {
            return Err(StoreError::invalid_params("space_ids required for context directory view"));
        }
        let session_id = input.get("session_id").and_then(Value::as_str).map(str::to_string);
        let mut all_records: Vec<(Uuid, BlockNavRecord)> = Vec::new();

        for sid in &space_ids {
            self.ensure_space_access(auth, *sid, ScopeName::Read).await?;
            let sid_c = *sid;
            let blocks = self.store.run_space_tx(sid_c, auth, |mut tx| {
                Box::pin(async move {
                    let res = load_blocks_tx(&mut tx, sid_c).await;
                    (tx, res)
                })
            }).await?;
            for b in blocks {
                if visible_for_caller(&b, session_id.as_deref()) {
                    all_records.push((sid_c, b));
                }
            }
        }
        let snapshots = self.context_snapshots_for_spaces(auth, &space_ids).await?;

        match view {
            "index" => {
                let budget = input.get("token_budget").and_then(Value::as_u64).unwrap_or(1800).clamp(128, 1_000_000) as usize;
                let max_chars = budget.saturating_mul(2).min(60_000);
                let flat: Vec<BlockNavRecord> = all_records.iter().map(|(_, b)| b.clone()).collect();
                let (text, partial) = build_index_markdown(&flat, max_chars);
                let items: Vec<Value> = all_records.iter().map(|(sid, b)| to_block_context_item_json(*sid, b)).collect();
                let sections = if items.is_empty() { json!([]) } else { json!([{"section": "core_blocks", "items": items}]) };
                let used = estimate_tokens(&text);
                Ok(json!({
                    "pack_id": Uuid::now_v7(),
                    "text": text,
                    "sections": sections,
                    "snapshot_commits": snapshots,
                    "causal_token": "",
                    "budget_tokens": budget as i64,
                    "used_tokens": used as i64,
                    "partial": partial,
                    "warnings": if partial { json!(["directory index truncated by budget"]) } else { json!([]) },
                }))
            }
            "topic" => {
                let raw_tp = input.get("topic_path").and_then(Value::as_str).unwrap_or("");
                let rel = normalize_relative_label(raw_tp, true).map_err(StoreError::invalid_params)?;
                let budget = input.get("token_budget").and_then(Value::as_u64).unwrap_or(2000).clamp(128, 1_000_000) as usize;
                let matched: Vec<(Uuid, BlockNavRecord)> = all_records
                    .into_iter()
                    .filter(|(_, b)| topic_path_matches(&b.label, &rel))
                    .collect();
                let flat: Vec<BlockNavRecord> = matched.iter().map(|(_, b)| b.clone()).collect();
                let (text, partial) = build_topic_markdown(&flat, &rel, budget);
                let items: Vec<Value> = matched.iter().map(|(sid, b)| to_block_context_item_json(*sid, b)).collect();
                let sections = if items.is_empty() { json!([]) } else { json!([{"section": "core_blocks", "items": items}]) };
                let used = estimate_tokens(&text).min(budget);
                Ok(json!({
                    "pack_id": Uuid::now_v7(),
                    "text": text,
                    "sections": sections,
                    "snapshot_commits": snapshots,
                    "causal_token": "",
                    "budget_tokens": budget as i64,
                    "used_tokens": used as i64,
                    "partial": partial,
                    "warnings": if partial { json!(["topic view truncated by token_budget; narrow topic_path"]) } else { json!([]) },
                }))
            }
            other => Err(StoreError::invalid_params(format!("unknown context view '{other}'"))),
        }
    }

    async fn resolve_optional_single_space(&self, auth: &AuthContext) -> SResult<Option<Uuid>> {
        let mut ids = self.get_allowed_space_ids(auth).await?;
        if ids.is_empty() {
            return Ok(None);
        }
        ids.sort();
        Ok(ids.into_iter().next())
    }

    pub async fn compact_memory_index_for_pack(&self, auth: &AuthContext, space_ids: &[Uuid], session_id: Option<&str>) -> SResult<String> {
        let mut blocks: Vec<BlockNavRecord> = Vec::new();
        for sid in space_ids {
            let sid_c = *sid;
            let rows = self.store.run_space_tx(sid_c, auth, |mut tx| {
                Box::pin(async move {
                    let res = load_blocks_tx(&mut tx, sid_c).await;
                    (tx, res)
                })
            }).await?;
            for b in rows {
                if visible_for_caller(&b, session_id) {
                    blocks.push(b);
                }
            }
        }
        if blocks.is_empty() {
            return Ok(String::new());
        }
        let (md, _) = build_index_markdown(&blocks, 1400);
        Ok(md)
    }

    pub async fn remember_context_block_mcp(
        &self,
        auth: &AuthContext,
        space_id: Uuid,
        branch_id: Uuid,
        input: &Value,
        clean_content: &str,
    ) -> SResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        self.ensure_space_access(auth, space_id, ScopeName::Write).await?;
        self.ensure_branch_write_access(auth, space_id, branch_id).await?;

        let raw_label = input.get("label").and_then(Value::as_str)
            .or_else(|| input.get("topic_path").and_then(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| format!("inbox/note-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let label = normalize_relative_label(&raw_label, false).map_err(StoreError::invalid_params)?;
        let description = input.get("description").and_then(Value::as_str).map(str::to_string);
        let content = compose_block_content(description.as_deref(), clean_content);
        let pinned = input.get("pinned").and_then(Value::as_bool).unwrap_or(false);
        let token_limit_i64 = input.get("token_limit").and_then(Value::as_i64).unwrap_or(2000).clamp(64, 100_000);
        let token_limit = i32::try_from(token_limit_i64).unwrap_or(2000);
        let write_policy_opt = input.get("write_policy").and_then(Value::as_str).map(str::to_string);
        if let Some(wp) = write_policy_opt.as_deref() {
            if !matches!(wp, "owner_only" | "agents_with_grant" | "consolidator_read_only") {
                return Err(StoreError::invalid_params(format!("invalid block write_policy '{wp}'")));
            }
        }
        let session_id = input.get("session_id").and_then(Value::as_str).map(str::to_string);
        let scope_str = if session_id.is_some() { "session" } else { "space" };
        let expected_version = input.get("expected_version").and_then(Value::as_i64);
        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();
        let idem_key = input.get("idempotency_key").and_then(Value::as_str).map(str::to_string);
        let scope_key = format!("space:{space_id}:block_remember");
        let req_hash = memtrace_core::hash::sha_tag(&serde_json::to_vec(input).unwrap_or_default());

        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let res = async {
                    let conn: &mut PgConnection = &mut tx;
                    if let Some(ik) = idem_key.as_deref() {
                        if let Some(prev) = Self::claim_idem_in_conn(conn, &scope_key, ik, &req_hash).await? {
                            return Ok(prev);
                        }
                    }
                    let lock_key = format!("{space_id}|{label}|{scope_str}|{}", session_id.as_deref().unwrap_or(""));
                    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                        .bind(&lock_key).execute(&mut *conn).await?;
                    let owner: String = sqlx::query_scalar("SELECT owner_principal_id FROM spaces WHERE space_id=$1")
                        .bind(space_id).fetch_one(&mut *conn).await?;
                    let write_policy = match write_policy_opt.as_deref() {
                        Some("owner_only") if owner != principal => {
                            return Err(StoreError::invalid_params("non-owner cannot create owner_only block; use write_policy='agents_with_grant'"));
                        }
                        Some(wp) => wp.to_string(),
                        None if owner == principal => "owner_only".to_string(),
                        None => "agents_with_grant".to_string(),
                    };
                    let existing = sqlx::query(
                        "SELECT block_id, version, write_policy FROM context_blocks \
                         WHERE space_id=$1 AND label=$2 AND scope=$3 AND (($4::text IS NULL AND session_id IS NULL) OR session_id=$4) \
                         ORDER BY version DESC, updated_at DESC LIMIT 1 FOR UPDATE",
                    )
                    .bind(space_id).bind(&label).bind(scope_str).bind(&session_id)
                    .fetch_optional(&mut *conn).await?;

                    let (bid, new_ver, action) = if let Some(er) = existing {
                        let bid: Uuid = er.get("block_id");
                        let ver: i64 = er.get("version");
                        let wp: String = er.get("write_policy");
                        if let Some(ev) = expected_version {
                            if ev != ver {
                                return Err(StoreError::version_conflict(format!("context block version mismatch: expected {ev}, actual {ver}; re-read before editing")));
                            }
                        }
                        if wp == "owner_only" && owner != principal {
                            return Err(StoreError::scope_denied("context block write_policy is owner_only"));
                        }
                        if wp == "consolidator_read_only" && principal != owner {
                            return Err(StoreError::scope_denied("context block write_policy is consolidator_read_only"));
                        }
                        sqlx::query(
                            "UPDATE context_blocks SET content=$1, token_limit=$2, pinned=$3, write_policy=$4, version=$5, updated_at=clock_timestamp() \
                             WHERE space_id=$6 AND block_id=$7",
                        )
                        .bind(&content).bind(token_limit).bind(pinned).bind(&write_policy).bind(ver + 1)
                        .bind(space_id).bind(bid)
                        .execute(&mut *conn).await?;
                        (bid, ver + 1, "updated")
                    } else {
                        if expected_version.is_some() {
                            return Err(StoreError::version_conflict("context block does not exist yet; cannot satisfy expected_version"));
                        }
                        let bid = Uuid::now_v7();
                        sqlx::query(
                            "INSERT INTO context_blocks (tenant_id, space_id, block_id, scope, session_id, label, content, token_limit, pinned, write_policy, version) \
                             VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, 1)",
                        )
                        .bind(space_id).bind(bid).bind(scope_str).bind(&session_id).bind(&label)
                        .bind(&content).bind(token_limit).bind(pinned).bind(&write_policy)
                        .execute(&mut *conn).await?;
                        (bid, 1, "created")
                    };

                    let payload_ref = json!({"block_id": bid, "label": label, "version": new_ver, "action": action});
                    let commit = commit_batch(
                        conn, space_id, branch_id, &principal, &agent_id,
                        &format!("context_block {action}: {label}"),
                        &format!("block:{bid}:{new_ver}"), None, "context_block.upsert", &payload_ref, &[],
                    ).await?;
                    append_audit(conn, &format!("context_block.{action}"), Some(space_id), "context_block", &bid.to_string(), "applied", &payload_ref).await?;

                    let out = json!({
                        "status": "committed",
                        "deduplicated": false,
                        "commit_id": commit.commit_id,
                        "space_seq": commit.space_seq.max(1),
                        "proposed_diff": [{
                            "block_id": bid, "label": label, "path": memory_uri_for_path(&label),
                            "version": new_ver, "pinned": pinned, "action": action,
                        }],
                    });
                    Self::finish_idem_in_conn(conn, &scope_key, idem_key.as_deref(), &out).await?;
                    Ok(out)
                }.await;
                (tx, res)
            })
        }).await
    }

    pub async fn erase_context_block_mcp(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid, block_id: Uuid, idempotency_key: Option<String>) -> SResult<Value> {
        auth.require_scope(ScopeName::Erase)?;
        self.ensure_space_access(auth, space_id, ScopeName::Erase).await?;
        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();
        let scope_key = format!("space:{space_id}:block_erase");
        let req_hash = memtrace_core::hash::sha_tag(format!("context_block:{space_id}:{block_id}").as_bytes());

        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let res = async {
                    let conn: &mut PgConnection = &mut tx;
                    if let Some(ik) = idempotency_key.as_deref() {
                        let ins = sqlx::query("INSERT INTO idempotency_keys (tenant_id, scope_key, idempotency_key, request_hash, result, expires_at) VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, clock_timestamp() + interval '24 hours') ON CONFLICT (tenant_id, scope_key, idempotency_key) DO NOTHING")
                            .bind(&scope_key).bind(ik).bind(&req_hash).bind(json!({"_in_progress": true}))
                            .execute(&mut *conn).await?;
                        if ins.rows_affected() == 0 {
                            let row = sqlx::query("SELECT request_hash, result FROM idempotency_keys WHERE scope_key=$1 AND idempotency_key=$2")
                                .bind(&scope_key).bind(ik).fetch_optional(&mut *conn).await?;
                            if let Some(r) = row {
                                let stored_hash: String = r.try_get("request_hash")?;
                                if stored_hash != req_hash {
                                    return Err(StoreError::business("MTX-IDEMPOTENCY-KEY-REUSED", "idempotency_key reused with different request payload"));
                                }
                                let prev: Value = r.try_get("result")?;
                                if prev.get("_in_progress").is_none() {
                                    return Ok(prev);
                                }
                            }
                        }
                    }
                    let deleted: bool = sqlx::query_scalar("SELECT public.memtrace_delete_context_block($1, $2)")
                        .bind(space_id).bind(block_id).fetch_one(&mut *conn).await?;
                    if !deleted {
                        return Err(StoreError::not_found("context block not found"));
                    }
                    let payload_ref = json!({"block_id": block_id});
                    let commit = commit_batch(
                        conn, space_id, branch_id, &principal, &agent_id,
                        &format!("erase context_block {block_id}"),
                        &format!("block-erase:{block_id}"), None, "context_block.erase", &payload_ref, &[],
                    ).await?;
                    append_audit(conn, "context_block.erase", Some(space_id), "context_block", &block_id.to_string(), "applied", &payload_ref).await?;
                    let out = json!({"status": "applied", "commit_id": commit.commit_id});
                    Self::finish_idem_in_conn(conn, &scope_key, idempotency_key.as_deref(), &out).await?;
                    Ok(out)
                }.await;
                (tx, res)
            })
        }).await
    }
}
