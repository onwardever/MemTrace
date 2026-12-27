use std::sync::Arc;
use std::time::Instant;

use rusqlite::params;
use serde_json::{json, Value};

use memtrace_core::procedure::normalize_procedure_activation;
use memtrace_core::search_text::to_index_terms;
use memtrace_core::types::ScopeName;

use crate::auth::PersonalAuth;
use crate::db::{meta_get, meta_set, now_micros};
use crate::embed::{LocalEmbedder, OfflineHashEmbedder, OpenAiHttpEmbedder};
use crate::engine::PersonalEngine;
use crate::error::{LocalResult, PersonalError};
use crate::jobs::enqueue_reembed_all;

/// Highlights query terms on text by pre-splitting into UTF-8-safe Rust string segments.
/// Frontend renders `seg.text` inside React text nodes / <mark> elements (never innerHTML).
pub fn build_highlight_segments(text: &str, query: &str) -> Vec<Value> {
    let terms = to_index_terms(query);
    let mut needles: Vec<String> = Vec::new();
    for t in terms.split_whitespace() {
        let t = t.trim();
        if t.chars().count() >= 2 && !needles.iter().any(|n| n.eq_ignore_ascii_case(t)) {
            needles.push(t.to_lowercase());
        }
    }
    if needles.is_empty() || text.is_empty() {
        return vec![json!({"text": text, "highlight": false})];
    }
    let lower_text = text.to_lowercase();
    let tchars: Vec<char> = lower_text.chars().collect();
    let orig_chars: Vec<(usize, char)> = text.char_indices().collect();
    let n_chars = orig_chars.len();
    let mut mark = vec![false; n_chars];

    for needle in &needles {
        let nc: Vec<char> = needle.chars().collect();
        if nc.is_empty() || nc.len() > n_chars {
            continue;
        }
        for start in 0..=(tchars.len() - nc.len()) {
            if tchars[start..start + nc.len()] == nc[..] {
                for m in &mut mark[start..start + nc.len()] {
                    *m = true;
                }
            }
        }
    }

    let mut segments: Vec<Value> = Vec::new();
    let mut cur_buf = String::new();
    let mut cur_flag: Option<bool> = None;
    for (i, (_, ch)) in orig_chars.iter().enumerate() {
        let flag = mark[i];
        if let Some(cf) = cur_flag {
            if cf != flag {
                segments.push(json!({"text": cur_buf, "highlight": cf}));
                cur_buf = String::new();
            }
        }
        cur_flag = Some(flag);
        cur_buf.push(*ch);
    }
    if !cur_buf.is_empty() {
        if let Some(cf) = cur_flag {
            segments.push(json!({"text": cur_buf, "highlight": cf}));
        }
    }
    if segments.is_empty() {
        segments.push(json!({"text": text, "highlight": false}));
    }
    segments
}

impl PersonalEngine {
    pub async fn papi_status(&self) -> LocalResult<Value> {
        let db_path = self.db().read(|conn| meta_get(conn, "default_space_id")).await?;
        let space_id = db_path.unwrap_or_else(|| self.default_space_id().to_string());
        let redact_on = self.settings_snapshot().redact_secrets;
        let is_ro = self.db().read_only;
        let v = self.db().read(move |conn| {
            let episodes: i64 = conn.query_row("SELECT COUNT(*) FROM episodes WHERE space_id=?1 AND erased_at IS NULL", params![space_id], |r| r.get(0))?;
            let erased: i64 = conn.query_row("SELECT COUNT(*) FROM episodes WHERE space_id=?1 AND erased_at IS NOT NULL", params![space_id], |r| r.get(0))?;
            let revisions: i64 = conn.query_row("SELECT COUNT(*) FROM assertion_revisions WHERE space_id=?1", params![space_id], |r| r.get(0))?;
            let skills: i64 = conn.query_row("SELECT COUNT(*) FROM procedure_versions WHERE space_id=?1", params![space_id], |r| r.get(0))?;
            let open_conflicts: i64 = conn.query_row("SELECT COUNT(*) FROM conflict_sets WHERE space_id=?1 AND status='open'", params![space_id], |r| r.get(0))?;
            let pending_proposals: i64 = conn.query_row("SELECT COUNT(*) FROM proposals WHERE space_id=?1 AND status='pending'", params![space_id], |r| r.get(0))?;
            let active_jobs: i64 = conn.query_row("SELECT COUNT(*) FROM jobs WHERE status IN ('queued','running','retry_wait')", [], |r| r.get(0))?;
            let prof_json = meta_get(conn, "embedding_profile_json")?.unwrap_or_default();
            let prof: Value = serde_json::from_str(&prof_json).unwrap_or_else(|_| json!({}));
            let vector_count: i64 = conn.query_row("SELECT COUNT(*) FROM embeddings", [], |r| r.get(0))?;
            let total_items = episodes + revisions;
            let missing_vectors: i64 = (total_items - vector_count).max(0);
            let sqlite_ver: String = conn.query_row("SELECT sqlite_version()", [], |r| r.get(0))?;
            Ok(json!({
                "space_id": space_id,
                "episodes": episodes,
                "erased_episodes": erased,
                "revisions": revisions,
                "skills": skills,
                "open_conflicts": open_conflicts,
                "pending_proposals": pending_proposals,
                "suggestions_badge": open_conflicts + pending_proposals,
                "active_jobs": active_jobs,
                "vector_count": vector_count,
                "missing_vectors_estimate": missing_vectors,
                "embedding_profile": {
                    "model_profile_id": prof.get("model_profile_id").cloned().unwrap_or(Value::Null),
                    "provider": prof.get("provider").cloned().unwrap_or(Value::Null),
                    "model_name": prof.get("model_name").cloned().unwrap_or(Value::Null),
                    "dim": prof.get("dim").cloned().unwrap_or(Value::Null),
                    "fingerprint_sha256": prof.get("fingerprint_sha256").and_then(Value::as_str).unwrap_or("").chars().take(20).collect::<String>(),
                },
                "redact_secrets": redact_on,
                "sqlite_version": sqlite_ver,
                "read_only": is_ro,
            }))
        }).await?;
        Ok(v)
    }

    pub async fn papi_timeline(&self, kind_filter: Option<String>, cursor: Option<String>, limit: i64, space_id: Option<String>) -> LocalResult<Value> {
        let limit = limit.clamp(1, 100);
        self.db().read(move |conn| {
            let mut items: Vec<Value> = Vec::new();
            let want_ep = kind_filter.as_deref().map(|k| k == "all" || k == "episode" || k.is_empty()).unwrap_or(true);
            let want_fact = kind_filter.as_deref().map(|k| k == "all" || k == "fact" || k.is_empty()).unwrap_or(true);
            let want_rule = kind_filter.as_deref().map(|k| k == "all" || k == "rule" || k == "procedure").unwrap_or(false);

            if want_ep {
                let mut stmt = conn.prepare(
                    "SELECT episode_id, content_json, actor_id, source_kind, trust_tier, modality, occurred_from, created_at, session_id, space_id \
                     FROM episodes WHERE erased_at IS NULL AND (?1 IS NULL OR created_at < ?1) AND (?3 IS NULL OR space_id = ?3) ORDER BY created_at DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![cursor, limit, space_id], |r| {
                    let cj: Option<String> = r.get(1)?;
                    Ok((
                        r.get::<_, String>(0)?, cj, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?, r.get::<_, Option<String>>(8)?, r.get::<_, String>(9)?,
                    ))
                })?;
                for r in rows.flatten() {
                    let text = r.1.as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .and_then(|v| v.get("inline_text").and_then(Value::as_str).map(str::to_string))
                        .unwrap_or_default();
                    items.push(json!({
                        "id": r.0, "item_kind": "episode", "kind_label": "情景",
                        "text": text, "actor_id": r.2, "source_kind": r.3, "trust_tier": r.4,
                        "modality": r.5, "occurred_at": r.6, "created_at": r.7, "session_id": r.8,
                        "status": "recorded", "space_id": r.9,
                    }));
                }
            }
            if want_fact {
                let mut stmt = conn.prepare(
                    "SELECT revision_id, assertion_id, predicate_id, object_value_json, confidence, initial_status, valid_from, created_at, epistemic_origin, space_id \
                     FROM assertion_revisions WHERE (?1 IS NULL OR created_at < ?1) AND (?3 IS NULL OR space_id = ?3) ORDER BY created_at DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![cursor, limit, space_id], |r| Ok((
                    r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?,
                    r.get::<_, f64>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, String>(7)?, r.get::<_, String>(8)?, r.get::<_, String>(9)?,
                )))?;
                for r in rows.flatten() {
                    let val_txt = r.3.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).map(|v| match v {
                        Value::String(s) => s,
                        other => other.to_string(),
                    }).unwrap_or_default();
                    let label = if r.5 == "contested" { "有争议事实" } else { "事实" };
                    items.push(json!({
                        "id": r.0, "assertion_id": r.1, "item_kind": "semantic", "kind_label": label,
                        "text": format!("{} = {}", r.2, val_txt), "predicate_id": r.2,
                        "confidence": r.4, "status": r.5, "created_at": r.7, "valid_from": r.6,
                        "epistemic_origin": r.8, "modality": "actual", "source_kind": "assertion", "space_id": r.9,
                    }));
                }
            }
            if want_rule {
                let mut stmt = conn.prepare(
                    "SELECT procedure_version_id, name, display_description, status, kind, created_at, space_id FROM procedure_versions WHERE (?2 IS NULL OR space_id = ?2) ORDER BY created_at DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit, space_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?)))?;
                for r in rows.flatten() {
                    items.push(json!({
                        "id": r.0, "item_kind": "procedural", "kind_label": format!("程序·{}", r.4),
                        "text": format!("[{}] {}", r.1, r.2), "status": r.3, "created_at": r.5, "modality": "rule", "space_id": r.6,
                    }));
                }
            }

            items.sort_by(|a, b| b["created_at"].as_str().unwrap_or("").cmp(a["created_at"].as_str().unwrap_or("")));
            if items.len() > limit as usize {
                items.truncate(limit as usize);
            }
            let next_cursor = if items.len() as i64 >= limit {
                items.last().and_then(|i| i["created_at"].as_str()).map(str::to_string)
            } else {
                None
            };
            Ok(json!({"items": items, "next_cursor": next_cursor}))
        }).await
    }

    pub async fn papi_search(&self, auth: &PersonalAuth, body: &Value) -> LocalResult<Value> {
        let t0 = Instant::now();
        let query = body.get("query").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if query.is_empty() {
            return Ok(json!({"results": [], "elapsed_ms": 0}));
        }
        let mut recall_in = json!({
            "query": query,
            "top_k": body.get("top_k").and_then(Value::as_u64).unwrap_or(20).clamp(1, 100),
            "explain": true,
            "include_disputed": body.get("include_disputed").and_then(Value::as_bool).unwrap_or(false),
        });
        if let Some(sids) = body.get("space_ids").and_then(Value::as_array).filter(|a| !a.is_empty()) {
            recall_in["space_ids"] = json!(sids);
        } else if let Some(sid) = body.get("space_id").and_then(Value::as_str) {
            recall_in["space_ids"] = json!([sid]);
        }
        if let Some(types) = body.get("types").and_then(Value::as_array) {
            let mapped: Vec<&str> = types.iter().filter_map(|v| v.as_str()).map(|t| match t {
                "fact" => "semantic",
                "episode" => "episodic",
                "skill" | "rule" => "procedural",
                other => other,
            }).collect();
            if !mapped.is_empty() {
                recall_in["memory_types"] = json!(mapped);
            }
        }
        let mut out = self.execute_tool(auth, "memtrace_recall", &recall_in).await?;
        if let Some(arr) = out.get_mut("results").and_then(Value::as_array_mut) {
            for item in arr.iter_mut() {
                let txt = item.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                item["segments"] = Value::Array(build_highlight_segments(&txt, &query));
                let item_kind = item.get("item_kind").and_then(Value::as_str).unwrap_or("").to_string();
                let label = match item_kind.as_str() {
                    "semantic" => "事实",
                    "episodic" => "情景",
                    "procedural" => "技能",
                    "context_block" => "核心设定",
                    _ => "记忆",
                };
                item["kind_label"] = json!(label);
                // Attach source episode info for semantic facts so cards show human provenance.
                if item_kind == "semantic" {
                    if let Some(rid) = item.get("revision_id").and_then(Value::as_str).map(str::to_string) {
                        let ev: Option<(String, String, Option<String>)> = self.db().read(move |conn| {
                            let r = conn.query_row(
                                "SELECT e.episode_id, e.created_at, e.actor_id FROM evidence_links el JOIN episodes e ON e.episode_id=el.episode_id WHERE el.revision_id=?1 LIMIT 1",
                                params![rid],
                                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                            ).ok();
                            Ok(r)
                        }).await?;
                        if let Some((eid, cat, actor)) = ev {
                            item["source_episode_id"] = json!(eid);
                            item["source_created_at"] = json!(cat);
                            item["source_actor"] = json!(actor);
                        }
                    }
                }
            }
        }
        let elapsed_ms = t0.elapsed().as_millis() as u64;
        Ok(json!({
            "results": out.get("results").cloned().unwrap_or(Value::Array(vec![])),
            "elapsed_ms": elapsed_ms,
            "total": out.get("results").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0),
        }))
    }

    pub async fn papi_probe(&self, auth: &PersonalAuth, body: &Value) -> LocalResult<Value> {
        let query = body.get("query").and_then(Value::as_str).unwrap_or("").to_string();
        let terms = to_index_terms(&query);
        let channels = ["bm25", "dense", "graph", "time"];
        let mut channel_breakdown = Vec::new();
        for ch in channels {
            let r = self.execute_tool(auth, "memtrace_recall", &json!({
                "query": query, "top_k": 5, "channels": [ch], "explain": true,
            })).await?;
            let items: Vec<Value> = r["results"].as_array().into_iter().flatten().map(|it| json!({
                "uri": it.get("uri").cloned().unwrap_or(Value::Null),
                "text": it.get("text").and_then(Value::as_str).unwrap_or("").chars().take(120).collect::<String>(),
                "score": it.get("score").cloned().unwrap_or(Value::Null),
                "channel_ranks": it.get("channel_ranks").cloned().unwrap_or(Value::Null),
            })).collect();
            channel_breakdown.push(json!({"channel": ch, "hits": items.len(), "top": items}));
        }
        let budget = body.get("token_budget").and_then(Value::as_u64).unwrap_or(2000).max(128);
        let pack = self.execute_tool(auth, "memtrace_context", &json!({"query": query, "token_budget": budget})).await?;
        let pack_id = pack.get("pack_id").and_then(Value::as_str).unwrap_or("").to_string();
        let trace_rows = self.db().read(move |conn| {
            let tj: Option<String> = conn.query_row("SELECT trace_json FROM retrieval_traces WHERE pack_id=?1 LIMIT 1", params![pack_id], |r| r.get(0)).ok();
            Ok(tj)
        }).await?;
        let trace: Value = trace_rows.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| json!({"items": []}));
        Ok(json!({
            "query": query,
            "tokens": terms,
            "channels": channel_breakdown,
            "pack": {
                "pack_id": pack.get("pack_id").cloned().unwrap_or(Value::Null),
                "used_tokens": pack.get("used_tokens").cloned().unwrap_or(Value::Null),
                "budget_tokens": pack.get("budget_tokens").cloned().unwrap_or(Value::Null),
                "partial": pack.get("partial").cloned().unwrap_or(Value::Null),
                "warnings": pack.get("warnings").cloned().unwrap_or(Value::Array(vec![])),
                "text": pack.get("text").cloned().unwrap_or(Value::String(String::new())),
                "trace_items": trace.get("items").cloned().unwrap_or(Value::Array(vec![])),
            }
        }))
    }

    pub async fn papi_item_detail(&self, item_kind: &str, id: &str) -> LocalResult<Value> {
        match item_kind {
            "episode" | "episodic" => {
                let id_c = id.to_string();
                self.db().read(move |conn| {
                    type EpDetailRow = (Option<String>, Option<String>, String, String, String, String, String, String, String);
                    let row: Option<EpDetailRow> = conn.query_row(
                        "SELECT content_json, erased_at, actor_id, source_kind, trust_tier, modality, reference_time, occurred_from, created_at FROM episodes WHERE episode_id=?1",
                        params![id_c],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
                    ).ok();
                    let Some((cj, erased_at, actor, skind, ttier, moda, rt, occ, cat)) = row else {
                        return Err(PersonalError::not_found("episode not found"));
                    };
                    let text = if erased_at.is_some() { None } else {
                        cj.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).and_then(|v| v.get("inline_text").and_then(Value::as_str).map(str::to_string))
                    };
                    Ok(json!({
                        "kind": "episode", "id": id_c, "text": text, "erased": erased_at.is_some(),
                        "actor_id": actor, "source_kind": skind, "trust_tier": ttier, "modality": moda,
                        "reference_time": rt, "occurred_from": occ, "created_at": cat,
                    }))
                }).await
            }
            "semantic" | "fact" => {
                let rid_or_aid = id.to_string();
                self.db().read(move |conn| {
                    let head: (String, String, String, Option<String>, String) = conn.query_row(
                        "SELECT assertion_id, subject_entity_id, predicate_id, scope_json, object_value_json FROM assertion_revisions WHERE revision_id=?1 OR assertion_id=?1 ORDER BY created_at DESC LIMIT 1",
                        params![rid_or_aid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, Option<String>>(4)?.unwrap_or_default())),
                    ).map_err(|_| PersonalError::not_found("fact revision not found"))?;
                    let aid_s = head.0.clone();
                    let pred = head.2.clone();
                    let subj_s = head.1.clone();
                    let subj_name: String = conn.query_row("SELECT canonical_name FROM entities WHERE entity_id=?1", params![subj_s], |r| r.get(0)).unwrap_or(subj_s.clone());

                    let mut stmt = conn.prepare(
                        "SELECT revision_id, object_value_json, object_entity_id, valid_from, valid_to, confidence, initial_status, created_at, epistemic_origin FROM assertion_revisions WHERE assertion_id=?1 ORDER BY created_at DESC",
                    )?;
                    let rev_rows = stmt.query_map(params![aid_s], |r| Ok((
                        r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, f64>(5)?,
                        r.get::<_, String>(6)?, r.get::<_, String>(7)?, r.get::<_, String>(8)?,
                    )))?;
                    let mut revisions = Vec::new();
                    for r in rev_rows.flatten() {
                        let vtxt = r.1.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).map(|v| match v {
                            Value::String(s) => s,
                            other => other.to_string(),
                        }).unwrap_or_else(|| r.2.clone().unwrap_or_default());
                        revisions.push(json!({
                            "revision_id": r.0, "text": vtxt, "object_value": r.1.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()),
                            "valid_from": r.3, "valid_to": r.4, "confidence": r.5, "status": r.6,
                            "created_at": r.7, "epistemic_origin": r.8,
                        }));
                    }

                    let mut ev_stmt = conn.prepare(
                        "SELECT e.episode_id, e.content_json, e.erased_at, e.created_at, el.span_start, el.span_end, el.quote_sha256 \
                         FROM evidence_links el JOIN episodes e ON e.episode_id=el.episode_id WHERE el.revision_id=?1",
                    )?;
                    let mut ev_list = Vec::new();
                    for rev in &revisions {
                        if let Some(rv) = rev["revision_id"].as_str() {
                            let rows = ev_stmt.query_map(params![rv], |r| Ok((
                                r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?,
                                r.get::<_, String>(3)?, r.get::<_, Option<i64>>(4)?, r.get::<_, Option<i64>>(5)?, r.get::<_, Option<String>>(6)?,
                            )))?;
                            for r in rows.flatten() {
                                let erased = r.2.is_some();
                                let full_text = if erased { None } else {
                                    r.1.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).and_then(|v| v.get("inline_text").and_then(Value::as_str).map(str::to_string))
                                };
                                ev_list.push(json!({
                                    "episode_id": r.0, "erased": erased, "created_at": r.3,
                                    "span_start": r.4, "span_end": r.5, "quote_sha256": r.6,
                                    "text": full_text, "revision_id": rv,
                                }));
                            }
                        }
                    }

                    let mut lstmt = conn.prepare("SELECT from_revision_id, to_revision_id, link_type, created_at FROM revision_links WHERE from_revision_id=?1 OR to_revision_id=?1 LIMIT 20")?;
                    let links: Vec<Value> = lstmt.query_map(params![rid_or_aid], |r| Ok(json!({
                        "from_revision_id": r.get::<_, String>(0)?, "to_revision_id": r.get::<_, String>(1)?,
                        "link_type": r.get::<_, String>(2)?, "created_at": r.get::<_, String>(3)?,
                    })))?.flatten().collect();

                    Ok(json!({
                        "kind": "fact", "id": rid_or_aid, "assertion_id": aid_s,
                        "subject_entity_id": subj_s, "subject_name": subj_name, "predicate_id": pred,
                        "revisions": revisions, "evidence": ev_list, "links": links,
                    }))
                }).await
            }
            "procedural" => {
                let id_c = id.to_string();
                self.db().read(move |conn| {
                    type ProcDetailRow = (String, String, String, String, String, Option<String>, Option<String>, Option<String>, String);
                    let row: Option<ProcDetailRow> = conn.query_row(
                        "SELECT procedure_version_id, name, display_description, kind, status, rule_json, workflow_json, skill_manifest_json, created_at FROM procedure_versions WHERE procedure_version_id=?1 ORDER BY version_seq DESC LIMIT 1",
                        params![id_c],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
                    ).ok();
                    let Some((pvid, name, desc, kind, st, rule_j, wf_j, sm_j, cat)) = row else {
                        return Err(PersonalError::not_found("procedure not found"));
                    };
                    Ok(json!({
                        "kind": "procedural", "id": pvid, "name": name, "display_description": desc,
                        "procedure_kind": kind, "status": st, "created_at": cat,
                        "rule": rule_j.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()),
                        "workflow": wf_j.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()),
                        "skill_manifest": sm_j.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()),
                    }))
                }).await
            }
            other => Err(PersonalError::invalid_params(format!("unsupported detail kind '{other}'"))),
        }
    }

    pub async fn papi_suggestions(&self) -> LocalResult<Value> {
        let space_id = self.default_space_id().to_string();
        self.db().read(move |conn| {
            let mut items = Vec::new();
            let mut cstmt = conn.prepare("SELECT conflict_id, status, policy_reason_code, predicate_id, subject_entity_id, created_at FROM conflict_sets WHERE space_id=?1 AND status='open' ORDER BY created_at DESC LIMIT 50")?;
            let crows = cstmt.query_map(params![space_id], |r| Ok((
                r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, String>(5)?,
            )))?;
            for r in crows.flatten() {
                let mut mstmt = conn.prepare(
                    "SELECT cm.stance, ar.object_value_json FROM conflict_members cm JOIN assertion_revisions ar ON ar.revision_id=cm.revision_id WHERE cm.conflict_id=?1",
                )?;
                let mrows: Vec<(String, String)> = mstmt.query_map(params![r.0], |r| {
                    let ov: Option<String> = r.get(1)?;
                    let s = ov.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).map(|v| match v {
                        Value::String(s) => s,
                        other => other.to_string(),
                    }).unwrap_or_default();
                    Ok((r.get::<_, String>(0)?, s))
                })?.flatten().collect();
                let proposed = mrows.iter().find(|m| m.0 == "proposed_value").map(|m| m.1.clone()).unwrap_or_default();
                let incumbent = mrows.iter().find(|m| m.0 == "incumbent_value").map(|m| m.1.clone()).unwrap_or_default();
                items.push(json!({
                    "kind": "conflict", "id": r.0, "title": format!("记忆冲突：{}", r.3.clone().unwrap_or_else(|| "属性".into())),
                    "subtitle": format!("原因 {}", r.2), "left_text": proposed, "right_text": incumbent,
                    "left_label": "新提出的说法", "right_label": "库中现有说法", "created_at": r.5,
                }));
            }
            let mut pstmt = conn.prepare("SELECT proposal_id, kind, payload_json, created_at FROM proposals WHERE space_id=?1 AND status='pending' ORDER BY created_at DESC LIMIT 50")?;
            let prows = pstmt.query_map(params![space_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?;
            for r in prows.flatten() {
                let pv: Value = serde_json::from_str(&r.2).unwrap_or_else(|_| json!({}));
                let title = match r.1.as_str() {
                    "activate_rule" => "候选规则激活建议".to_string(),
                    "dedupe_revision" => "重复记忆合并建议".to_string(),
                    other => format!("整理建议：{other}"),
                };
                items.push(json!({
                    "kind": "proposal", "id": r.0, "proposal_kind": r.1, "title": title,
                    "text": pv.get("content").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| pv.to_string()),
                    "payload": pv, "created_at": r.3,
                }));
            }
            Ok(json!({"items": items}))
        }).await
    }

    pub async fn papi_decide_suggestion(&self, auth: &PersonalAuth, body: &Value) -> LocalResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        let kind = body.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
        let id = body.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let action = body.get("action").and_then(Value::as_str).unwrap_or("").to_string();
        if kind == "conflict" {
            let resolution = match action.as_str() {
                "accept_left" | "accept_a" => "accept_a",
                "accept_right" | "accept_b" => "accept_b",
                "merge" | "accept_edit" => "accept_edit",
                "keep_both" | "keep_scoped_both" => "keep_scoped_both",
                "defer" => "defer",
                other => return Err(PersonalError::invalid_params(format!("unknown conflict decision '{other}'"))),
            };
            let mut input = json!({
                "action": "resolve", "conflict_id": id, "resolution": resolution,
                "rationale": body.get("reason").and_then(Value::as_str).unwrap_or("在网页整理建议中裁决"),
            });
            if resolution == "accept_edit" {
                let ec = body.get("edited_content").and_then(Value::as_str).unwrap_or("");
                input["edited_content"] = json!(ec);
            }
            return self.execute_tool(auth, "memtrace_conflict", &input).await;
        }
        if kind == "proposal" {
            if !matches!(action.as_str(), "approve" | "reject") {
                return Err(PersonalError::invalid_params("proposal action must be approve or reject"));
            }
            let space_id = self.default_space_id();
            let principal = auth.principal_id.clone();
            return self.db().write(move |conn| {
                let row: Option<(String, String, String)> = conn.query_row(
                    "SELECT kind, status, payload_json FROM proposals WHERE space_id=?1 AND proposal_id=?2",
                    params![space_id.to_string(), id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                ).ok();
                let Some((pkind, cur_st, payload_s)) = row else {
                    return Err(PersonalError::not_found("proposal not found"));
                };
                if cur_st != "pending" {
                    return Ok(json!({"status": cur_st, "applied": false}));
                }
                let now = now_micros();
                let pv: Value = serde_json::from_str(&payload_s).unwrap_or_else(|_| json!({}));
                if action == "reject" {
                    conn.execute("UPDATE proposals SET status='rejected', resolved_at=?1 WHERE proposal_id=?2", params![now, id])?;
                    return Ok(json!({"status": "rejected", "applied": false}));
                }
                match pkind.as_str() {
                    "activate_rule" => {
                        if let Some(pvid_s) = pv.get("procedure_version_id").and_then(Value::as_str) {
                            let fallback_actor = principal.as_str();
                            let activation = normalize_procedure_activation(None, "read_only", "trusted_first_party", "active", fallback_actor, &now);
                            let changed = conn.execute(
                                "UPDATE procedure_versions SET status='active', activation_json=?1 WHERE procedure_version_id=?2 AND status='candidate'",
                                params![activation.to_string(), pvid_s],
                            )?;
                            if changed > 0 {
                                let pid_s: String = conn.query_row("SELECT procedure_id FROM procedure_versions WHERE procedure_version_id=?1", params![pvid_s], |r| r.get(0))?;
                                conn.execute("UPDATE procedures SET current_version_id=?1 WHERE procedure_id=?2", params![pvid_s, pid_s])?;
                            }
                            conn.execute("UPDATE proposals SET status='applied', resolved_at=?1 WHERE proposal_id=?2", params![now, id])?;
                            return Ok(json!({"status": "applied", "applied": true}));
                        }
                        Err(PersonalError::business("MTX-DOMAIN-CHECK", "rule proposal missing procedure_version_id"))
                    }
                    "dedupe_revision" => {
                        if let (Some(keep), Some(dup)) = (pv.get("keep_revision_id").and_then(Value::as_str), pv.get("duplicate_revision_id").and_then(Value::as_str)) {
                            conn.execute(
                                "INSERT INTO revision_links(from_revision_id, to_revision_id, link_type, created_by, created_at, space_id) VALUES(?1,?2,'DUPLICATE_OF',?3,?4,?5) ON CONFLICT DO NOTHING",
                                params![dup, keep, principal, now, space_id.to_string()],
                            )?;
                        }
                        conn.execute("UPDATE proposals SET status='applied', resolved_at=?1 WHERE proposal_id=?2", params![now, id])?;
                        Ok(json!({"status": "applied", "applied": true}))
                    }
                    other => Err(PersonalError::business("MTX-INVALID-PROPOSAL", format!("unsupported proposal kind '{other}'"))),
                }
            }).await;
        }
        Err(PersonalError::invalid_params("suggestion kind must be conflict or proposal"))
    }

    pub async fn papi_get_settings(&self) -> LocalResult<Value> {
        let redact = self.settings_snapshot().redact_secrets;
        let is_ro = self.db().read_only;
        self.db().read(move |conn| {
            let budget = meta_get(conn, "ui_default_budget")?.and_then(|s| s.parse::<i64>().ok()).unwrap_or(2000);
            let backup_keep = crate::backup::backup_keep_count_from_conn(conn);
            Ok(json!({
                "redact_secrets": redact, "default_budget": budget, "backup_keep_count": backup_keep,
                "data_dir_info": "local SQLite WAL database", "read_only": is_ro,
            }))
        }).await
    }

    pub async fn papi_update_settings(&self, body: &Value) -> LocalResult<Value> {
        if let Some(b) = body.get("redact_secrets").and_then(Value::as_bool) {
            self.set_redact_secrets(b);
            let s = if b { "true" } else { "false" };
            self.db().write(move |conn| {
                meta_set(conn, "redact_secrets", s)?;
                Ok(())
            }).await?;
        }
        if let Some(b) = body.get("default_budget").and_then(Value::as_u64) {
            let b = b.clamp(128, 128_000).to_string();
            self.db().write(move |conn| {
                meta_set(conn, "ui_default_budget", &b)?;
                Ok(())
            }).await?;
        }
        if let Some(k) = body.get("backup_keep_count").and_then(Value::as_u64) {
            if !(1..=50).contains(&k) {
                return Err(PersonalError::invalid_params("backup_keep_count must be between 1 and 50"));
            }
            let ks = k.to_string();
            self.db().write(move |conn| {
                meta_set(conn, "backup_keep_count", &ks)?;
                Ok(())
            }).await?;
        }
        self.papi_get_settings().await
    }

    pub async fn papi_embeddings_info(&self) -> LocalResult<Value> {
        let st = self.papi_status().await?;
        Ok(json!({"embedding_profile": st["embedding_profile"], "vector_count": st["vector_count"], "missing_vectors_estimate": st["missing_vectors_estimate"], "active_jobs": st["active_jobs"]}))
    }

    pub async fn papi_probe_local_models(&self) -> LocalResult<Value> {
        let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(2)).build().map_err(|e| PersonalError::internal(e.to_string()))?;
        let candidates = [
            ("Ollama", "http://127.0.0.1:11434/v1"),
            ("LM Studio", "http://127.0.0.1:1234/v1"),
        ];
        let mut providers = Vec::new();
        for (name, base) in candidates {
            let url = format!("{base}/models");
            match client.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                    let models: Vec<String> = body.get("data").and_then(Value::as_array).into_iter().flatten()
                        .filter_map(|m| m.get("id").and_then(Value::as_str)).map(str::to_string).collect();
                    providers.push(json!({"name": name, "base_url": base, "reachable": true, "models": models}));
                }
                _ => {
                    providers.push(json!({"name": name, "base_url": base, "reachable": false, "models": []}));
                }
            }
        }
        Ok(json!({"providers": providers}))
    }

    pub async fn papi_rebuild_embeddings(&self, auth: &PersonalAuth, body: &Value) -> LocalResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        let use_offline = body.get("use_offline_hash").and_then(Value::as_bool).unwrap_or(false);
        let space_id = self.default_space_id();

        if use_offline {
            let emb = Arc::new(OfflineHashEmbedder::default());
            let prof = emb.profile();
            let prof_s = serde_json::to_string(&prof.to_manifest_json()).unwrap_or_else(|_| "{}".into());
            self.db().write(move |conn| {
                meta_set(conn, "embedding_profile_json", &prof_s)?;
                meta_set(conn, "vector_dim", &prof.dim.to_string())?;
                Ok(())
            }).await?;
            self.set_embedder(emb);
            let job_id = self.db().write(move |conn| enqueue_reembed_all(conn, space_id, &prof.model_profile_id)).await?;
            return Ok(json!({"status": "queued", "job_id": job_id, "model_name": prof.model_name, "dim": prof.dim}));
        }

        let base_url = body.get("base_url").and_then(Value::as_str).unwrap_or("http://127.0.0.1:11434/v1").to_string();
        let model = body.get("model").and_then(Value::as_str).unwrap_or("").to_string();
        if model.trim().is_empty() {
            return Err(PersonalError::invalid_params("model is required for OpenAI-compatible embedding provider"));
        }
        let dim = body.get("dim").and_then(Value::as_u64).unwrap_or(1024) as u32;
        let api_key = body.get("api_key").and_then(Value::as_str).map(str::to_string);
        let profile_id = body.get("profile_id").and_then(Value::as_str).unwrap_or("mp_local_openai").to_string();
        let emb = Arc::new(OpenAiHttpEmbedder::new(&base_url, api_key.clone(), &model, &model, dim, &profile_id)?);

        // Verify connectivity and dimension before switching stored config.
        let probe_out = emb.embed(&["MemTrace 嵌入模型自检".to_string()]).await?;
        if probe_out.first().map(|v| v.len() != dim as usize).unwrap_or(true) {
            return Err(PersonalError::business("MTX-EMBEDDING-DIM-MISMATCH", "test embedding returned unexpected dimension; config not changed"));
        }

        let prof = emb.profile();
        let prof_s = serde_json::to_string(&prof.to_manifest_json()).unwrap_or_else(|_| "{}".into());
        let base_norm = crate::embed::normalize_embed_base_url(&base_url);
        let pid_for_job = prof.model_profile_id.clone();
        let job_id = self.db().write(move |conn| {
            meta_set(conn, "embedding_profile_json", &prof_s)?;
            meta_set(conn, "vector_dim", &prof.dim.to_string())?;
            meta_set(conn, "embedding_base_url", &base_norm)?;
            if let Some(k) = api_key {
                if !k.is_empty() {
                    meta_set(conn, "embedding_api_key", &k)?;
                }
            }
            enqueue_reembed_all(conn, space_id, &pid_for_job)
        }).await?;
        self.set_embedder(emb);

        Ok(json!({
            "status": "queued", "job_id": job_id, "model_name": prof.model_name, "dim": prof.dim,
            "message": "配置已验证并切换；后台重嵌任务已入队，重嵌期间自动回退关键词/图通道检索",
        }))
    }

    pub async fn papi_doctor_checks(&self) -> LocalResult<Value> {
        let is_ro = self.db().read_only;
        self.db().read(move |conn| {
            let mut checks = Vec::new();
            let quick: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
            checks.push(json!({"name": "数据库完整性 (quick_check)", "status": if quick == "ok" { "ok" } else { "error" }, "detail": quick}));
            let fk_rows: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check LIMIT 100", [], |r| r.get(0)).unwrap_or(0);
            checks.push(json!({"name": "外键一致性检查", "status": if fk_rows == 0 { "ok" } else { "warn" }, "detail": format!("违规行数 {fk_rows}")}));
            let trigs: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name LIKE 'trg_%'", [], |r| r.get(0))?;
            checks.push(json!({"name": "不可变与擦除保护触发器", "status": if trigs >= 12 { "ok" } else { "error" }, "detail": format!("已安装 {trigs} 个保护触发器")}));
            let fts5_on: i64 = conn.query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| r.get(0))?;
            checks.push(json!({"name": "FTS5 全文检索支持", "status": if fts5_on == 1 { "ok" } else { "error" }, "detail": if fts5_on == 1 { "bundled SQLite 已启用 FTS5" } else { "未启用 FTS5" }}));
            let docs: i64 = conn.query_row("SELECT COUNT(*) FROM search_docs", [], |r| r.get(0))?;
            let eps: i64 = conn.query_row("SELECT COUNT(*) FROM episodes WHERE erased_at IS NULL", [], |r| r.get(0))?;
            checks.push(json!({"name": "搜索索引条目统计", "status": if docs >= eps { "ok" } else { "warn" }, "detail": format!("已索引 {docs} 条文档，未擦除情景 {eps} 条")}));
            let dim_str = meta_get(conn, "vector_dim")?.unwrap_or_else(|| "1024".into());
            let bad_vec: i64 = conn.query_row("SELECT COUNT(*) FROM embeddings WHERE CAST(dim AS TEXT) != ?1 AND dim != CAST(?1 AS INTEGER)", params![dim_str], |r| r.get(0)).unwrap_or(0);
            checks.push(json!({"name": "向量维度一致性", "status": if bad_vec == 0 { "ok" } else { "warn" }, "detail": format!("当前基准维度 {dim_str}，其他维度向量行数 {bad_vec}（重嵌期间可能出现属正常）")}));
            let journal: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
            checks.push(json!({"name": "本地运行模式与日志", "status": if journal.to_lowercase() == "wal" { "ok" } else { "warn" }, "detail": format!("journal_mode={}，{}", journal, if is_ro { "只读模式" } else { "读写模式（单写队列保护）" })}));
            Ok(json!({"checks": checks}))
        }).await
    }
}
