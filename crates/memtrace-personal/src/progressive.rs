use rusqlite::{params, Connection};
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::progressive::{
    build_index_markdown, build_topic_markdown, compose_block_content, memory_uri_for_path,
    normalize_relative_label, to_block_context_item_json, topic_path_matches, BlockNavRecord,
};
use memtrace_core::search_text::estimate_tokens;

use crate::auth::PersonalAuth;
use crate::db::{append_audit, commit_on_branch, now_micros};
use crate::engine::PersonalEngine;
use crate::error::{LocalResult, PersonalError};

fn load_blocks_tx(conn: &Connection, space_id: Uuid) -> LocalResult<Vec<BlockNavRecord>> {
    let mut st = conn.prepare(
        "SELECT block_id, label, content, pinned, scope, session_id, token_limit, write_policy, version FROM context_blocks WHERE space_id=?1 ORDER BY label ASC",
    )?;
    let rows = st.query_map(params![space_id.to_string()], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)? != 0,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, i64>(8)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (block_id, label, content, pinned, scope, session_id, token_limit, write_policy, version) = row?;
        out.push(BlockNavRecord { block_id, label, content, pinned, scope, session_id, token_limit, write_policy, version });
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

fn resolve_space_ids(input: &Value, default_sid: Uuid) -> LocalResult<Vec<Uuid>> {
    let ids: Vec<Uuid> = input.get("space_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|s| Uuid::parse_str(s).ok())
        .collect();
    Ok(if ids.is_empty() { vec![default_sid] } else { ids })
}

impl PersonalEngine {
    pub async fn tool_context_progressive_view(&self, auth: &PersonalAuth, input: &Value, view: &str) -> LocalResult<Value> {
        auth.require_scope(memtrace_core::types::ScopeName::Read)?;
        let session_id = input.get("session_id").and_then(Value::as_str).map(str::to_string);
        let space_ids = resolve_space_ids(input, self.default_space_id())?;
        let mut all_records: Vec<(Uuid, BlockNavRecord)> = Vec::new();
        let mut snapshots: Vec<Value> = Vec::new();

        for sid in space_ids {
            let (blocks, snap) = self.db().read(move |conn| {
                let blocks = load_blocks_tx(conn, sid)?;
                let (bid, hseq, hcid) = crate::db::space_branch_meta(conn, sid)?;
                let snap = json!({
                    "space_id": sid.to_string(),
                    "branch_id": bid.to_string(),
                    "commit_id": hcid.to_string(),
                    "local_seq": hseq.max(0),
                });
                Ok((blocks, snap))
            }).await?;
            snapshots.push(snap);
            for b in blocks {
                if visible_for_caller(&b, session_id.as_deref()) {
                    all_records.push((sid, b));
                }
            }
        }

        match view {
            "index" => {
                let budget = input.get("token_budget").and_then(Value::as_u64).unwrap_or(1800).clamp(128, 1_000_000) as usize;
                let max_chars = (budget.saturating_mul(2)).min(60_000);
                let flat: Vec<BlockNavRecord> = all_records.iter().map(|(_, b)| b.clone()).collect();
                let (text, partial) = build_index_markdown(&flat, max_chars);
                let items: Vec<Value> = all_records.iter().map(|(sid, b)| to_block_context_item_json(*sid, b)).collect();
                let sections = if items.is_empty() { json!([]) } else { json!([{"section": "core_blocks", "items": items}]) };
                let used = estimate_tokens(&text);
                Ok(json!({
                    "pack_id": Uuid::now_v7().to_string(),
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
                let rel = normalize_relative_label(raw_tp, true).map_err(PersonalError::invalid_params)?;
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
                    "pack_id": Uuid::now_v7().to_string(),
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
            other => Err(PersonalError::invalid_params(format!("unknown context view '{other}'"))),
        }
    }

    pub async fn compact_memory_index_for_pack(&self, input: &Value) -> LocalResult<String> {
        let space_ids = resolve_space_ids(input, self.default_space_id())?;
        let session_id = input.get("session_id").and_then(Value::as_str).map(str::to_string);
        let mut blocks: Vec<BlockNavRecord> = Vec::new();
        for sid in space_ids {
            let rows = self.db().read(move |conn| load_blocks_tx(conn, sid)).await?;
            for b in rows {
                if visible_for_caller(&b, session_id.as_deref()) {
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
        auth: &PersonalAuth,
        space_id: Uuid,
        input: &Value,
        clean_content: &str,
    ) -> LocalResult<Value> {
        auth.require_scope(memtrace_core::types::ScopeName::Write)?;
        let raw_label = input.get("label").and_then(Value::as_str)
            .or_else(|| input.get("topic_path").and_then(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| format!("inbox/note-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let label = normalize_relative_label(&raw_label, false).map_err(PersonalError::invalid_params)?;
        let description = input.get("description").and_then(Value::as_str).map(str::to_string);
        let content = compose_block_content(description.as_deref(), clean_content);
        let pinned = input.get("pinned").and_then(Value::as_bool).unwrap_or(false);
        let token_limit = input.get("token_limit").and_then(Value::as_i64).unwrap_or(2000).clamp(64, 100_000);
        let write_policy_opt = input.get("write_policy").and_then(Value::as_str).map(str::to_string);
        if let Some(wp) = write_policy_opt.as_deref() {
            if !matches!(wp, "owner_only" | "agents_with_grant" | "consolidator_read_only") {
                return Err(PersonalError::invalid_params(format!("invalid block write_policy '{wp}'")));
            }
        }
        let session_id = input.get("session_id").and_then(Value::as_str).map(str::to_string);
        let scope_str = if session_id.is_some() { "session" } else { "space" };
        let expected_version = input.get("expected_version").and_then(Value::as_i64);
        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();
        let tenant_id = self.tenant_id();
        let idem_key = input.get("idempotency_key").and_then(Value::as_str).map(|k| format!("block_remember:{k}"));

        self.db().write(move |conn| {
            let sid_s = space_id.to_string();
            if let Some(ik) = &idem_key {
                let prev: Option<String> = conn.query_row(
                    "SELECT response_json FROM idempotency_keys WHERE space_id=?1 AND idem_key=?2",
                    params![sid_s, ik],
                    |r| r.get(0),
                ).ok();
                if let Some(resp_s) = prev {
                    let mut v: Value = serde_json::from_str(&resp_s).unwrap_or_else(|_| json!({}));
                    v["status"] = json!("committed");
                    v["deduplicated"] = json!(true);
                    return Ok(v);
                }
            }
            let owner: String = conn.query_row("SELECT owner_principal_id FROM spaces WHERE space_id=?1", params![sid_s], |r| r.get(0))?;
            let write_policy = match write_policy_opt.as_deref() {
                Some("owner_only") if owner != principal => {
                    return Err(PersonalError::invalid_params("non-owner cannot create owner_only block; use write_policy='agents_with_grant'"));
                }
                Some(wp) => wp.to_string(),
                None if owner == principal => "owner_only".to_string(),
                None => "agents_with_grant".to_string(),
            };
            let existing: Option<(String, i64, String)> = conn.query_row(
                "SELECT block_id, version, write_policy FROM context_blocks WHERE space_id=?1 AND label=?2 AND scope=?3 AND ((?4 IS NULL AND session_id IS NULL) OR session_id=?4) ORDER BY version DESC, updated_at DESC LIMIT 1",
                params![sid_s, label, scope_str, session_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).ok();

            let (block_id, new_ver, action) = if let Some((bid, ver, wp)) = existing {
                if let Some(ev) = expected_version {
                    if ev != ver {
                        return Err(PersonalError::business("MTX-VERSION-CONFLICT", format!("block version mismatch: expected {ev}, actual {ver}; re-read via view='topic' first")));
                    }
                }
                if wp == "owner_only" && owner != principal {
                    return Err(PersonalError::scope_denied("context block write_policy is owner_only"));
                }
                if wp == "consolidator_read_only" && principal != owner && principal != "local:owner" {
                    return Err(PersonalError::scope_denied("context block write_policy is consolidator_read_only"));
                }
                conn.execute(
                    "UPDATE context_blocks SET content=?1, token_limit=?2, pinned=?3, write_policy=?4, version=?5, updated_at=?6 WHERE space_id=?7 AND block_id=?8",
                    params![content, token_limit, pinned as i64, write_policy, ver + 1, now_micros(), sid_s, bid],
                )?;
                (bid, ver + 1, "updated")
            } else {
                if expected_version.is_some() {
                    return Err(PersonalError::business("MTX-VERSION-CONFLICT", "context block does not exist yet; cannot satisfy expected_version"));
                }
                let bid = Uuid::now_v7().to_string();
                conn.execute(
                    "INSERT INTO context_blocks(block_id, space_id, scope, session_id, label, content, token_limit, pinned, write_policy, version, updated_at) \
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,1,?10)",
                    params![bid, sid_s, scope_str, session_id, label, content, token_limit, pinned as i64, write_policy, now_micros()],
                )?;
                (bid, 1, "created")
            };

            let seed = memtrace_core::hash::sha_tag(content.as_bytes());
            let target_branch = crate::db::space_branch_meta(conn, space_id)?.0;
            let receipt = commit_on_branch(conn, space_id, target_branch, &principal, &agent_id, &format!("context_block {action}: {label}"), &seed, None)?;
            append_audit(conn, tenant_id, &principal, &format!("context_block.{action}"), Some(space_id), Some("context_block"), Some(&block_id), "allow")?;

            let out = json!({
                "status": "committed",
                "deduplicated": false,
                "commit_id": receipt.commit_id.to_string(),
                "space_seq": receipt.space_seq.max(1),
                "proposed_diff": [{
                    "block_id": block_id, "label": label, "path": memory_uri_for_path(&label),
                    "version": new_ver, "pinned": pinned, "action": action,
                }],
            });
            if let Some(ik) = &idem_key {
                conn.execute(
                    "INSERT INTO idempotency_keys(space_id, idem_key, response_json, created_at) VALUES(?1,?2,?3,?4)",
                    params![sid_s, ik, out.to_string(), now_micros()],
                )?;
            }
            Ok(out)
        }).await
    }

    pub async fn erase_context_block_mcp(&self, auth: &PersonalAuth, space_id: Uuid, block_id: Uuid, idempotency_key: Option<String>) -> LocalResult<Value> {
        auth.require_scope(memtrace_core::types::ScopeName::Erase)?;
        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();
        let tenant_id = self.tenant_id();
        let idem_key = idempotency_key.map(|k| format!("block_erase:{k}"));

        self.db().write(move |conn| {
            let sid_s = space_id.to_string();
            if let Some(ik) = &idem_key {
                let prev: Option<String> = conn.query_row(
                    "SELECT response_json FROM idempotency_keys WHERE space_id=?1 AND idem_key=?2",
                    params![sid_s, ik],
                    |r| r.get(0),
                ).ok();
                if let Some(resp_s) = prev {
                    let v: Value = serde_json::from_str(&resp_s).unwrap_or_else(|_| json!({}));
                    return Ok(v);
                }
            }
            let bid_s = block_id.to_string();
            let exists: i64 = conn.query_row("SELECT COUNT(*) FROM context_blocks WHERE space_id=?1 AND block_id=?2", params![sid_s, bid_s], |r| r.get(0))?;
            if exists == 0 {
                return Err(PersonalError::not_found("context block not found"));
            }
            conn.execute("DELETE FROM item_collections WHERE space_id=?1 AND item_id=?2", params![sid_s, bid_s])?;
            conn.execute("DELETE FROM context_blocks WHERE space_id=?1 AND block_id=?2", params![sid_s, bid_s])?;
            let branch_id = crate::db::space_branch_meta(conn, space_id)?.0;
            let receipt = commit_on_branch(conn, space_id, branch_id, &principal, &agent_id, &format!("erase context_block {bid_s}"), &bid_s, None)?;
            append_audit(conn, tenant_id, &principal, "context_block.erase", Some(space_id), Some("context_block"), Some(&bid_s), "allow")?;
            let out = json!({"status": "applied", "commit_id": receipt.commit_id.to_string()});
            if let Some(ik) = &idem_key {
                conn.execute(
                    "INSERT INTO idempotency_keys(space_id, idem_key, response_json, created_at) VALUES(?1,?2,?3,?4)",
                    params![sid_s, ik, out.to_string(), now_micros()],
                )?;
            }
            Ok(out)
        }).await
    }
}

