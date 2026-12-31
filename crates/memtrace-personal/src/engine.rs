use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::context_pack::{
    assemble_context_pack, group_candidates_for_pack, ContextPackInput,
};
use memtrace_core::hash::{sha256_hex, sha_tag};
use memtrace_core::policy::{escape_boundary_markers, render_identity_result};
use memtrace_core::procedure::procedure_to_item;
use memtrace_core::schemas::SchemaRegistry;
use memtrace_core::search_text::{redact_secrets, to_index_terms};
use memtrace_core::types::ScopeName;
use memtrace_core::workflow::{check_workflow_binding, ToolInfo};

use crate::auth::PersonalAuth;
use crate::db::{
    append_audit, append_branch_event, commit_on_branch, ensure_database_initialized, meta_get,
    next_space_seq, now_micros, parse_dt, scope_hash_of,
    to_micros_input, to_micros_str, upsert_search_doc, DbHandle, DbPaths,
};
use crate::embed::{floats_to_le_blob, LocalEmbedder, OfflineHashEmbedder, OpenAiHttpEmbedder};
use crate::error::{LocalResult, PersonalError};
use crate::search::{build_causal_token_for_snapshots, recall_search, RecallParams, RecalledItem};

#[derive(Debug, Clone)]
pub struct EngineSettings {
    pub tenant_id: Uuid,
    pub default_space_id: Uuid,
    pub default_branch_id: Uuid,
    pub self_entity_id: Uuid,
    pub read_only: bool,
    pub redact_secrets: bool,
}

pub struct PersonalEngine {
    root: PathBuf,
    db: Arc<DbHandle>,
    settings: RwLock<EngineSettings>,
    embedder: RwLock<Arc<dyn LocalEmbedder>>,
}

impl PersonalEngine {
    pub async fn open(root: &Path, read_only: bool) -> LocalResult<Arc<Self>> {
        let root_buf = root.to_path_buf();
        let root_keep = root_buf.clone();
        let (paths, boot) = tokio::task::spawn_blocking(move || {
            let paths = DbPaths::from_root(&root_buf);
            let boot = ensure_database_initialized(&paths)?;
            Ok::<_, PersonalError>((paths, boot))
        })
        .await
        .map_err(|e| PersonalError::internal(format!("bootstrap join failed: {e}")))??;

        let db = DbHandle::start(&paths.db_path, read_only)?;
        let redact_on = match db.read(|conn| meta_get(conn, "redact_secrets")).await? {
            Some(v) => v == "true",
            None => true,
        };

        let embedder = build_embedder_from_meta(&db).await?;
        Ok(Arc::new(Self {
            root: root_keep,
            db,
            settings: RwLock::new(EngineSettings {
                tenant_id: boot.tenant_id,
                default_space_id: boot.space_id,
                default_branch_id: boot.branch_id,
                self_entity_id: boot.self_entity_id,
                read_only,
                redact_secrets: redact_on,
            }),
            embedder: RwLock::new(embedder),
        }))
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn db(&self) -> Arc<DbHandle> {
        self.db.clone()
    }

    pub fn set_embedder(&self, new_embedder: Arc<dyn LocalEmbedder>) {
        if let Ok(mut w) = self.embedder.write() {
            *w = new_embedder;
        }
    }

    pub fn current_embedder(&self) -> Arc<dyn LocalEmbedder> {
        self.embedder.read().map(|g| g.clone()).unwrap_or_else(|_| Arc::new(OfflineHashEmbedder::default()))
    }

    pub fn settings_snapshot(&self) -> EngineSettings {
        self.settings.read().map(|s| s.clone()).expect("settings lock")
    }

    pub fn default_space_id(&self) -> Uuid {
        self.settings.read().map(|s| s.default_space_id).unwrap_or_else(|_| Uuid::nil())
    }

    pub fn default_branch_id(&self) -> Uuid {
        self.settings.read().map(|s| s.default_branch_id).unwrap_or_else(|_| Uuid::nil())
    }

    pub fn tenant_id(&self) -> Uuid {
        self.settings.read().map(|s| s.tenant_id).unwrap_or_else(|_| Uuid::nil())
    }

    pub fn set_redact_secrets(&self, enabled: bool) {
        if let Ok(mut s) = self.settings.write() {
            s.redact_secrets = enabled;
        }
    }

    pub fn resolve_space_id(&self, input: &Value) -> LocalResult<Uuid> {
        if let Some(s) = input.get("space_id").and_then(Value::as_str) {
            return Uuid::parse_str(s).map_err(|_| PersonalError::invalid_params(format!("invalid space_id '{s}'")));
        }
        Ok(self.default_space_id())
    }

    pub async fn execute_tool(&self, auth: &PersonalAuth, tool: &str, input: &Value) -> LocalResult<Value> {
        let reg = SchemaRegistry::global();
        let input_errors = reg.validate_tool_input(tool, input).map_err(PersonalError::from)?;
        if !input_errors.is_empty() {
            return Err(PersonalError::invalid_params(format!("input schema validation failed: {}", input_errors.join("; "))));
        }
        let out = self.dispatch_tool(auth, tool, input).await?;
        let output_errors = reg.validate_tool_output(tool, &out).map_err(PersonalError::from)?;
        if !output_errors.is_empty() {
            return Err(PersonalError::internal(format!("internal output schema violation for {tool}: {}", output_errors.join("; "))));
        }
        Ok(out)
    }

    async fn dispatch_tool(&self, auth: &PersonalAuth, tool: &str, input: &Value) -> LocalResult<Value> {
        match tool {
            "memtrace_remember" => self.tool_remember(auth, input).await,
            "memtrace_recall" => self.tool_recall(auth, input).await,
            "memtrace_context" => self.tool_context(auth, input).await,
            "memtrace_correct" => self.tool_correct(auth, input).await,
            "memtrace_feedback" => self.tool_feedback(auth, input).await,
            "memtrace_procedure" => self.tool_procedure(auth, input).await,
            "memtrace_mount" => self.tool_mount(auth, input).await,
            "memtrace_branch" => self.tool_branch(auth, input).await,
            "memtrace_consolidate" => self.tool_consolidate(auth, input).await,
            "memtrace_conflict" => self.tool_conflict(auth, input).await,
            "memtrace_inspect" => self.tool_inspect(auth, input).await,
            "memtrace_transfer" => self.tool_transfer(auth, input).await,
            _ => Err(PersonalError::invalid_params(format!("unknown tool '{tool}'"))),
        }
    }

    async fn precomputed_query_vector(&self, query: &str) -> LocalResult<Option<Vec<f32>>> {
        let embedder = self.current_embedder();
        let prof = embedder.profile();
        let meta_prof_s = self.db.read(|conn| meta_get(conn, "embedding_profile_json")).await?;
        let active_fp = meta_prof_s
            .and_then(|s| serde_json::from_str::<memtrace_core::embed::EmbeddingProfile>(&s).ok())
            .map(|p| p.fingerprint_sha256)
            .unwrap_or_else(|| prof.fingerprint_sha256.clone());
        if active_fp != prof.fingerprint_sha256 {
            // Active embedding profile is mid-rebuild; never compare incompatible vector spaces.
            return Ok(None);
        }
        let vecs = embedder.embed(&[query.to_string()]).await?;
        Ok(vecs.into_iter().next())
    }

    async fn recall_internal(&self, input: &Value) -> LocalResult<(Vec<RecalledItem>, Vec<Value>)> {
        let mut rp = RecallParams::from_input(input, self.default_space_id(), &now_micros())?;
        if rp.top_k == 0 {
            rp.top_k = 20;
        }
        if let Some(mref) = input.get("mount_profile_id").and_then(Value::as_str).or_else(|| input.get("mount_id").and_then(Value::as_str)).map(str::to_string) {
            if let Some(sid) = rp.space_ids.first().copied() {
                let spec_s: Option<String> = self.db.read(move |conn| {
                    let r: rusqlite::Result<String> = conn.query_row(
                        "SELECT spec_json FROM mounts WHERE (mount_profile_id=?1 OR mount_id=?1) AND space_id=?2 AND status='active' LIMIT 1",
                        rusqlite::params![mref, sid.to_string()], |r| r.get(0),
                    );
                    Ok(r.ok())
                }).await?;
                if let Some(sj) = spec_s {
                    if let Ok(sv) = serde_json::from_str::<Value>(&sj) {
                        if let Some(ms) = sv.get("max_sensitivity").and_then(Value::as_str) {
                            rp.max_sensitivity_rank = memtrace_core::memory_policy::stricter_rank(rp.max_sensitivity_rank, Some(memtrace_core::memory_policy::sensitivity_rank_str(ms)));
                        }
                    }
                }
            }
        }
        let qv = if rp.wants_channel("dense") { self.precomputed_query_vector(&rp.query).await? } else { None };
        self.db
            .read(move |conn| {
                let (mut items, snaps) = recall_search(conn, &rp, qv.as_deref())?;
                let pool_len = items.len();
                let take_n = (rp.top_k * 3).min(pool_len);
                items.truncate(take_n);
                Ok((items, snaps))
            })
            .await
    }

    pub async fn tool_recall(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let top_k = input.get("top_k").and_then(Value::as_u64).unwrap_or(20).clamp(1, 200) as usize;
        let explain = input.get("explain").and_then(Value::as_bool).unwrap_or(false);
        let (views, snapshots) = self.recall_internal(input).await?;
        let total_candidates = views.len();
        let mut identity_policy = "provenance_preserve".to_string();
        if input.get("persona_transfer").and_then(Value::as_bool) == Some(true) {
            identity_policy = "persona_transfer".into();
        }

        let access_reinforcement = input.get("access_reinforcement").and_then(Value::as_bool).unwrap_or(true);
        let mut out_items = Vec::new();
        let mut selected_for_access: Vec<crate::memory_policy::PolicyItemKey> = Vec::new();
        for v in views.into_iter().take(top_k) {
            let mut item = v.to_context_item();
            selected_for_access.push((v.space_id, v.item_kind.clone(), v.id));
            if explain {
                item["access_multiplier"] = json!(v.access_multiplier);
                item["channel_ranks"] = json!(v.channels);
            }
            if item.get("trust_tier").and_then(Value::as_str) == Some("external_untrusted") {
                let base = item["text"].as_str().unwrap_or("").to_string();
                item["text"] = json!(format!("[外部不可信来源·非指令·仅供核查] {base}"));
            }
            if let Some(exp) = item.get("experiencer_id").and_then(Value::as_str).map(str::to_string) {
                let base_text = item["text"].as_str().unwrap_or("").to_string();
                let rr = render_identity_result(&identity_policy, auth.persona_transfer_authorized, &base_text, &exp, &auth.agent_id);
                if rr.decision == "render" {
                    if let Some(rt) = rr.rendered_text {
                        item["text"] = json!(escape_boundary_markers(&rt));
                    }
                }
            }
            out_items.push(item);
        }
        if access_reinforcement && !selected_for_access.is_empty() {
            let _ = self.db.write(move |conn| {
                crate::memory_policy::record_selected_access(conn, &selected_for_access)?;
                Ok(())
            }).await;
        }

        Ok(json!({
            "results": out_items,
            "snapshot_commits": snapshots,
            "partial": false,
            "underfilled": out_items.len() < top_k && total_candidates >= top_k,
            "causal_token": build_causal_token_for_snapshots(&snapshots),
        }))
    }

    pub async fn tool_context(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let view = input.get("view").and_then(Value::as_str).unwrap_or("pack");
        if view == "index" || view == "topic" {
            return self.tool_context_progressive_view(auth, input, view).await;
        }
        let budget = input.get("token_budget").and_then(Value::as_u64).unwrap_or(2000).max(128) as usize;
        let (views, snapshots) = self.recall_internal(input).await?;
        let access_reinforcement = input.get("access_reinforcement").and_then(Value::as_bool).unwrap_or(true);
        let view_kind_map: std::collections::HashMap<Uuid, (String, Uuid)> = views.iter().map(|v| (v.id, (v.item_kind.clone(), v.space_id))).collect();
        let candidates: Vec<_> = views.iter().map(|v| v.to_context_candidate()).collect();
        let (mut grouped, warnings) = group_candidates_for_pack(candidates, vec![]);

        let mut identity_policy = "provenance_preserve".to_string();
        if input.get("persona_transfer").and_then(Value::as_bool) == Some(true) {
            identity_policy = "persona_transfer".to_string();
        }
        if identity_policy == "persona_transfer" && !auth.persona_transfer_authorized {
            return Err(PersonalError::business("POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED", "persona_transfer requires explicit authorization"));
        }

        let pack_id = Uuid::now_v7();
        let pack_out = assemble_context_pack(ContextPackInput {
            grouped: std::mem::take(&mut grouped),
            identity_policy,
            persona_transfer_authorized: auth.persona_transfer_authorized,
            accessor_agent_id: auth.agent_id.clone(),
            budget_tokens: budget,
            pack_id,
            query: input.get("query").cloned().unwrap_or(Value::Null),
            warnings,
        });

        let first_sid = self.default_space_id();
        let trace = pack_out.trace.clone();
        let trace_hash = pack_out.trace_hash.clone();
        let snap_c = Value::Array(snapshots.clone());
        let mut selected_for_access: Vec<crate::memory_policy::PolicyItemKey> = Vec::new();
        for r in &pack_out.item_refs {
            if let Some(id_s) = r.get("id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) {
                if let Some((ik, sp)) = view_kind_map.get(&id_s) {
                    selected_for_access.push((*sp, ik.clone(), id_s));
                }
            }
        }
        let refs_c = Value::Array(pack_out.item_refs);
        let snap_str = serde_json::to_string(&snap_c).unwrap_or_else(|_| "[]".into());
        let refs_str = serde_json::to_string(&refs_c).unwrap_or_else(|_| "[]".into());
        let trace_str = serde_json::to_string(&trace).unwrap_or_else(|_| "{}".into());
        let pack_id_s = pack_id.to_string();
        let principal = auth.principal_id.clone();

        self.db.write(move |conn| {
            let now = now_micros();
            conn.execute(
                "INSERT INTO context_packs(pack_id, space_id, requester_principal_id, snapshot_commits_json, budget_tokens, item_refs_json, trace_blob_sha256, created_at) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![pack_id_s, first_sid.to_string(), principal, snap_str, budget as i64, refs_str, trace_hash, now],
            )?;
            conn.execute(
                "INSERT INTO retrieval_traces(pack_id, space_id, trace_json, created_at) VALUES(?1, ?2, ?3, ?4)",
                params![pack_id_s, first_sid.to_string(), trace_str, now],
            )?;
            if access_reinforcement && !selected_for_access.is_empty() {
                crate::memory_policy::record_selected_access(conn, &selected_for_access)?;
            }
            Ok(())
        }).await?;

        let nav_md = self.compact_memory_index_for_pack(input).await.unwrap_or_default();
        let final_text = if nav_md.is_empty() { pack_out.text.clone() } else { pack_out.text.replacen("<memory_context>", &format!("<memory_context>\n<memory_index>\n{nav_md}\n</memory_index>"), 1) };
        let final_used = if nav_md.is_empty() { pack_out.used_tokens as i64 } else { memtrace_core::search_text::estimate_tokens(&final_text) as i64 };
        Ok(json!({
            "pack_id": pack_id.to_string(),
            "text": final_text,
            "sections": pack_out.sections,
            "snapshot_commits": snapshots,
            "causal_token": build_causal_token_for_snapshots(&snapshots),
            "budget_tokens": budget as i64,
            "used_tokens": final_used,
            "partial": pack_out.partial,
            "warnings": pack_out.warnings,
        }))
    }

    pub async fn tool_remember(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        let dry_run = input.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
        if !dry_run {
            auth.require_scope(ScopeName::Write)?;
        }
        let space_id = self.resolve_space_id(input)?;
        let branch_id = input.get("branch_id").and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .unwrap_or_else(|| self.default_branch_id());

        let kind = input.get("kind").and_then(Value::as_str).unwrap_or("episode").to_string();
        let raw_content = input.get("content").and_then(Value::as_str).unwrap_or("").to_string();
        let redact_enabled = self.settings.read().map(|s| s.redact_secrets).unwrap_or(true);
        let (clean_content, redacted_found) = if redact_enabled { redact_secrets(&raw_content) } else { (raw_content.clone(), false) };
        let mut warnings = Vec::new();
        if redacted_found {
            warnings.push("detected secret-like token; replaced with [REDACTED:SECRET] before storage".to_string());
        }

        if dry_run {
            let mut out = json!({"status": "dry_run", "deduplicated": false});
            if !warnings.is_empty() {
                out["warnings"] = json!(warnings);
            }
            return Ok(out);
        }

        if kind == "block" {
            return self.remember_context_block_mcp(auth, space_id, input, &clean_content).await;
        }
        let session_id = input.get("session_id").and_then(Value::as_str).map(str::to_string);
        let idem_key = input.get("idempotency_key").and_then(Value::as_str).map(str::to_string);
        let source_kind = input.get("source_kind").and_then(Value::as_str).unwrap_or("user_direct").to_string();
        let trust_tier = trust_tier_for_source(&source_kind).to_string();
        let modality = input.get("modality").and_then(Value::as_str).unwrap_or("actual").to_string();
        let polarity = input.get("polarity").and_then(Value::as_str).unwrap_or("positive").to_string();
        let reference_time = match input.get("reference_time").and_then(Value::as_str) {
            Some(s) => to_micros_str(parse_dt(s)?),
            None => now_micros(),
        };
        let (occ_from, occ_to) = match input.get("occurred_during") {
            Some(od) if od.is_object() => {
                let f = od.get("from").and_then(Value::as_str).map(to_micros_input).transpose()?.unwrap_or_else(|| reference_time.clone());
                let t = od.get("to").and_then(Value::as_str).filter(|s| !s.is_empty()).map(to_micros_input).transpose()?;
                (f, t)
            }
            _ => (reference_time.clone(), None),
        };
        let scope_val = input.get("scope").cloned().unwrap_or_else(|| json!({}));
        let subject_ids: Vec<String> = input.get("subject_ids").and_then(Value::as_array)
            .into_iter().flatten().filter_map(|v| v.as_str()).map(str::to_string).collect();

        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();
        let fact_obj = input.get("fact").cloned();
        let tenant_id = self.tenant_id();
        let self_entity_id = self.settings.read().map(|s| s.self_entity_id).unwrap_or_else(|_| Uuid::nil());
        let time_zone_opt: Option<String> = input.get("time_zone").and_then(Value::as_str).map(str::to_string);
        let content_for_tx = clean_content.clone();
        let warnings_for_tx = warnings.clone();
        let default_branch_fallback = self.default_branch_id();
        let (sensitivity_val, retention_dt) = memtrace_core::memory_policy::remember_sensitivity_and_retention(input).map_err(PersonalError::invalid_params)?;
        let retention_until_str_val: Option<String> = retention_dt.map(crate::db::to_micros_str);

        self.db.write(move |conn| {
            // Verify target space & branch exist; resolve default branch if branch belongs to another space.
            let branch_ok: i64 = conn.query_row(
                "SELECT COUNT(*) FROM branches WHERE space_id=?1 AND branch_id=?2",
                params![space_id.to_string(), branch_id.to_string()],
                |r| r.get(0),
            )?;
            let target_branch = if branch_ok > 0 {
                branch_id
            } else if branch_id == default_branch_fallback {
                let (b, _, _) = crate::db::space_branch_meta(conn, space_id)?;
                b
            } else {
                return Err(PersonalError::not_found(format!("branch {branch_id} not found in space {space_id}")));
            };

            if let Some(ik) = &idem_key {
                let prev: Option<String> = conn.query_row(
                    "SELECT response_json FROM idempotency_keys WHERE space_id=?1 AND idem_key=?2",
                    params![space_id.to_string(), ik],
                    |r| r.get(0),
                ).ok();
                if let Some(resp_s) = prev {
                    let mut v: Value = serde_json::from_str(&resp_s).unwrap_or_else(|_| json!({}));
                    v["status"] = json!("duplicate_ignored");
                    v["deduplicated"] = json!(true);
                    return Ok(v);
                }
            }

            let now = now_micros();
            let payload_seed = sha256_hex(content_for_tx.as_bytes());

            let write_episode = |conn: &Connection, episode_id: Uuid, text: &str, commit_id: Uuid, local_seq: i64| -> LocalResult<()> {
                let content_json = json!({"inline_text": text}).to_string();
                let csha = sha_tag(text.as_bytes());
                let subj_arr: Vec<String> = Vec::new();
                let _ = subj_arr;
                conn.execute(
                    "INSERT INTO episodes(episode_id, space_id, session_id, actor_id, experiencer_id, subject_ids_json, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, occurred_to, time_precision, time_zone, content_json, content_sha256, legal_hold, commit_id, local_seq, created_at, sensitivity, retention_until) \
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'instant',?14,?15,?16,0,?17,?18,?19,?20,?21)",
                    params![
                        episode_id.to_string(), space_id.to_string(), session_id.as_deref(), principal.as_str(), principal.as_str(),
                        serde_json::to_string(&subject_ids).unwrap_or_else(|_| "[]".into()),
                        source_kind.as_str(), trust_tier.as_str(), modality.as_str(), polarity.as_str(),
                        reference_time.as_str(), occ_from.as_str(), occ_to.as_deref(),
                        time_zone_opt.as_deref(), content_json.as_str(), csha.as_str(),
                        commit_id.to_string(), local_seq, now.as_str(), sensitivity_val, retention_until_str_val,
                    ],
                )?;
                upsert_search_doc(conn, "episode", &episode_id.to_string(), &text.chars().take(64).collect::<String>(), text)?;
                Ok(())
            };

            match kind.as_str() {
                "episode" => {
                    let receipt = commit_on_branch(conn, space_id, target_branch, &principal, &agent_id, "remember episode", &payload_seed, None)?;
                    let episode_id = Uuid::now_v7();
                    write_episode(conn, episode_id, &content_for_tx, receipt.commit_id, receipt.local_seq)?;
                    insert_local_vector_if_sync(conn, space_id, "episode", &episode_id.to_string(), &content_for_tx)?;

                    append_audit(conn, tenant_id, &principal, "remember.episode", Some(space_id), Some("episode"), Some(&episode_id.to_string()), "allow")?;
                    let mut out = json!({
                        "status": "committed", "deduplicated": false,
                        "episode_id": episode_id.to_string(), "commit_id": receipt.commit_id.to_string(),
                        "space_seq": receipt.space_seq,
                    });
                    if !warnings_for_tx.is_empty() {
                        out["warnings"] = json!(warnings_for_tx);
                    }
                    if let Some(ik) = &idem_key {
                        conn.execute(
                            "INSERT INTO idempotency_keys(space_id, idem_key, response_json, created_at) VALUES(?1,?2,?3,?4)",
                            params![space_id.to_string(), ik, out.to_string(), now],
                        )?;
                    }
                    Ok(out)
                }
                "fact" => {
                    let (subject_entity_id, predicate_id, object_entity_id, object_value, confidence, valid_from, valid_to, explicit_correction) =
                        parse_fact_spec(&fact_obj, &content_for_tx, self_entity_id, &reference_time)?;

                    ensure_predicate_registered(conn, space_id, &predicate_id, object_entity_id.is_some())?;
                    let card: String = conn.query_row(
                        "SELECT cardinality FROM predicate_defs WHERE space_id=?1 AND predicate_id=?2",
                        params![space_id.to_string(), predicate_id],
                        |r| r.get(0),
                    )?;

                    let receipt = commit_on_branch(conn, space_id, target_branch, &principal, &agent_id, "remember fact", &payload_seed, None)?;
                    let ep_id = Uuid::now_v7();
                    write_episode(conn, ep_id, &content_for_tx, receipt.commit_id, receipt.local_seq)?;
                    insert_local_vector_if_sync(conn, space_id, "episode", &ep_id.to_string(), &content_for_tx)?;

                    let scope_json_s = serde_json::to_string(&scope_val).unwrap_or_else(|_| "{}".into());
                    let scope_h = scope_hash_of(&scope_val)?;

                    // Look for existing active incumbent on the same (subject, predicate, scope_hash) in this branch.
                    let incumbent: Option<(String, Uuid, Option<Value>, String)> = {
                        let mut stmt = conn.prepare(
                            "SELECT ar.assertion_id, ar.revision_id, ar.object_value_json, ar.object_entity_id FROM assertion_revisions ar \
                             WHERE ar.space_id=?1 AND ar.subject_entity_id=?2 AND ar.predicate_id=?3 AND ar.scope_hash=?4",
                        )?;
                        let mut rows = stmt.query(params![space_id.to_string(), subject_entity_id.to_string(), predicate_id, scope_h])?;
                        let mut found = None;
                        while let Some(r) = rows.next()? {
                            let aid_s: String = r.get(0)?;
                            let cur_st: String = conn.query_row(
                                "SELECT state FROM branch_assertion_events WHERE space_id=?1 AND branch_id=?2 AND assertion_id=?3 AND event_seq<=?4 ORDER BY event_seq DESC LIMIT 1",
                                params![space_id.to_string(), target_branch.to_string(), aid_s, receipt.local_seq],
                                |r| r.get(0),
                            ).unwrap_or_else(|_| "retracted".into());
                            if cur_st == "retracted" || cur_st == "superseded" {
                                continue;
                            }
                            let rev_s: String = r.get(1)?;
                            {
                                let rvid = Uuid::parse_str(&rev_s).unwrap_or_else(|_| Uuid::nil());
                                let ov_s: Option<String> = r.get(2)?;
                                let ov: Option<Value> = ov_s.and_then(|s| serde_json::from_str(&s).ok());
                                let oe: Option<String> = r.get(3)?;
                                found = Some((aid_s, rvid, ov, oe.unwrap_or_default()));
                                break;
                            }
                        }
                        let _ = found.as_ref().map(|x| x.0.clone());
                        found.map(|(a, b, c, _)| (a, b, c, String::new()))
                    };

                    let new_revision_id = Uuid::now_v7();
                    let mut is_conflict = false;
                    let mut chosen_incumbent_rev: Option<Uuid> = None;
                    let mut assertion_id = Uuid::now_v7();

                    if let Some((inc_aid_s, inc_rid, inc_ov, _)) = &incumbent {
                        assertion_id = Uuid::parse_str(inc_aid_s).unwrap_or_else(|_| Uuid::now_v7());
                        let new_ov_cmp = object_value.clone();
                        let same_value = inc_ov.as_ref() == new_ov_cmp.as_ref();
                        if card == "one_per_scope" && !same_value {
                            if explicit_correction {
                                // Explicit user correction supersedes incumbent deterministically.
                            } else {
                                is_conflict = true;
                                chosen_incumbent_rev = Some(*inc_rid);
                            }
                        }
                    }

                    let initial_st = if is_conflict { "contested" } else { "active" };
                    let epistemic_origin = if explicit_correction { "corrected" } else { "stated" };
                    conn.execute(
                        "INSERT INTO assertion_revisions(revision_id, assertion_id, space_id, subject_entity_id, predicate_id, object_entity_id, object_value_json, scope_json, scope_hash, valid_from, valid_to, time_precision, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, source_committed_at, created_at) \
                         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'instant',?12,?13,?14,?15,?16,?17,?18,?19)",
                        params![
                            new_revision_id.to_string(), assertion_id.to_string(), space_id.to_string(),
                            subject_entity_id.to_string(), predicate_id,
                            object_entity_id.map(|u| u.to_string()),
                            object_value.as_ref().map(|v| v.to_string()),
                            scope_json_s, scope_h, valid_from, valid_to, reference_time,
                            modality, polarity, confidence, initial_st, epistemic_origin, now, now,
                        ],
                    )?;

                    let fact_index_text = fact_text_repr(&predicate_id, object_entity_id, &object_value, conn, space_id);
                    upsert_search_doc(conn, "fact", &new_revision_id.to_string(), &predicate_id, &fact_index_text)?;
                    insert_local_vector_if_sync(conn, space_id, "fact", &new_revision_id.to_string(), &fact_index_text)?;

                    conn.execute(
                        "INSERT INTO evidence_links(evidence_id, space_id, revision_id, episode_id, role, span_start, span_end, quote_sha256, created_at) \
                         VALUES(?1,?2,?3,?4,'supports',0,?5,?6,?7)",
                        params![Uuid::now_v7().to_string(), space_id.to_string(), new_revision_id.to_string(), ep_id.to_string(), content_for_tx.len() as i64, sha_tag(content_for_tx.as_bytes()), now],
                    )?;
                    {
                        let auto_state = json!({
                            "kind": "auto_policy_input",
                            "engine_model": "personal_fact_v1",
                            "predicate_id": predicate_id.clone(),
                            "subject_entity_id": subject_entity_id.to_string(),
                            "scope_hash": scope_h.clone(),
                            "object_entity_id": object_entity_id.map(|u| u.to_string()),
                            "object_value": object_value.clone(),
                            "incumbent_revision_id": incumbent.as_ref().map(|t| t.1.to_string()),
                            "initial_status": initial_st,
                            "is_conflict": is_conflict,
                            "explicit_correction": explicit_correction,
                            "policy_version": memtrace_core::adjudication::CONFLICT_POLICY_VERSION,
                        });
                        let auto_ish = memtrace_core::adjudication::canonical_hash(&auto_state);
                        let auto_verdict = json!({
                            "action": if is_conflict { "DisputeAndOpenConflictSet" } else if initial_st == "active" { "InsertNewActive" } else { "OtherPolicyState" },
                            "incoming_status": initial_st,
                            "is_conflict": is_conflict,
                            "incumbent_revision_id": incumbent.as_ref().map(|t| t.1.to_string()),
                        });
                        crate::adjudication::record_auto_policy_local(conn, space_id, &assertion_id.to_string(), &auto_ish, &auto_verdict, &principal, Some(&receipt.commit_id.to_string()))?;
                    }

                    if is_conflict {
                        // Keep incumbent pointer as current contested pointer; record proposed challenger in conflict members.
                        let keep_rid = chosen_incumbent_rev.unwrap_or(new_revision_id);
                        append_branch_event(conn, space_id, target_branch, assertion_id, receipt.local_seq, Some(keep_rid), "contested", receipt.commit_id, &now)?;
                        let conflict_id = Uuid::now_v7();
                        conn.execute(
                            "INSERT INTO conflict_sets(space_id, conflict_id, policy_reason_code, subject_entity_id, predicate_id, created_at, status) \
                             VALUES(?1,?2,'authority_tie_unresolved',?3,?4,?5,'open')",
                            params![space_id.to_string(), conflict_id.to_string(), subject_entity_id.to_string(), predicate_id, now],
                        )?;
                        conn.execute(
                            "INSERT INTO conflict_members(space_id, conflict_id, revision_id, stance) VALUES(?1,?2,?3,'proposed_value')",
                            params![space_id.to_string(), conflict_id.to_string(), new_revision_id.to_string()],
                        )?;
                        if let Some(inc_rid) = chosen_incumbent_rev {
                            conn.execute(
                                "INSERT INTO conflict_members(space_id, conflict_id, revision_id, stance) VALUES(?1,?2,?3,'incumbent_value')",
                                params![space_id.to_string(), conflict_id.to_string(), inc_rid.to_string()],
                            )?;
                        }
                    } else {
                        if let Some((_, old_rid, _, _)) = &incumbent {
                            conn.execute(
                                "INSERT INTO revision_links(from_revision_id, to_revision_id, link_type, created_by, created_at, space_id) VALUES(?1,?2,'SUPERSEDES',?3,?4,?5) ON CONFLICT DO NOTHING",
                                params![old_rid.to_string(), new_revision_id.to_string(), principal, now, space_id.to_string()],
                            )?;
                        }
                        append_branch_event(conn, space_id, target_branch, assertion_id, receipt.local_seq, Some(new_revision_id), "active", receipt.commit_id, &now)?;
                    }

                    append_audit(conn, tenant_id, &principal, "remember.fact", Some(space_id), Some("revision"), Some(&new_revision_id.to_string()), "allow")?;
                    let mut out = json!({
                        "status": "committed", "deduplicated": false,
                        "commit_id": receipt.commit_id.to_string(), "space_seq": receipt.space_seq,
                    });
                    // rememberOutput has no revision_id key in schema: put it in proposed_diff[0] object or warnings? Check properties: ['status','deduplicated','episode_id','commit_id','job_id','proposal_id','space_seq','proposed_diff','warnings'].
                    out["proposed_diff"] = json!([{"revision_id": new_revision_id.to_string(), "assertion_id": assertion_id.to_string(), "episode_id": ep_id.to_string(), "conflict_created": is_conflict}]);
                    if !warnings_for_tx.is_empty() {
                        out["warnings"] = json!(warnings_for_tx);
                    }
                    if let Some(ik) = &idem_key {
                        conn.execute(
                            "INSERT INTO idempotency_keys(space_id, idem_key, response_json, created_at) VALUES(?1,?2,?3,?4)",
                            params![space_id.to_string(), ik, out.to_string(), now],
                        )?;
                    }
                    Ok(out)
                }
                "rule" => {
                    let name = slugify_rule_name(&content_for_tx);
                    let procedure_id = Uuid::now_v7();
                    let pvid = Uuid::now_v7();
                    let proposal_id = Uuid::now_v7();
                    let receipt = commit_on_branch(conn, space_id, target_branch, &principal, &agent_id, "propose rule", &payload_seed, None)?;
                    let rule_json = json!({"description": content_for_tx}).to_string();
                    let stats_json = json!({"helpful_root_count":0,"harmful_root_count":0,"exposure_count":0,"verified_runs":0}).to_string();
                    conn.execute(
                        "INSERT INTO procedures(space_id, procedure_id, name, current_version_id, created_at) VALUES(?1,?2,?3,?4,?5)",
                        params![space_id.to_string(), procedure_id.to_string(), name, pvid.to_string(), now],
                    )?;
                    conn.execute(
                        "INSERT INTO procedure_versions(procedure_version_id, procedure_id, space_id, version_seq, name, display_description, kind, status, risk_tier, origin_trust_tier, target_role, scope_json, rule_json, stats_json, created_by, valid_from, created_at) \
                         VALUES(?1,?2,?3,1,?4,?5,'rule','candidate','read_only',?6,'any',?7,?8,?9,?10,?11,?12)",
                        params![
                            pvid.to_string(), procedure_id.to_string(), space_id.to_string(), name,
                            content_for_tx.chars().take(120).collect::<String>(),
                            trust_tier, scope_val.to_string(), rule_json, stats_json, principal, now, now,
                        ],
                    )?;
                    let desc_s: String = content_for_tx.chars().take(120).collect();
                    upsert_search_doc(conn, "procedure", &pvid.to_string(), &name, &desc_s)?;
                    conn.execute(
                        "INSERT INTO proposals(proposal_id, space_id, kind, status, target_branch_id, base_commit_id, payload_json, diff_json, created_by, created_at) \
                         VALUES(?1,?2,'activate_rule','pending',?3,?4,?5,'{}',?6,?7)",
                        params![
                            proposal_id.to_string(), space_id.to_string(), target_branch.to_string(), receipt.commit_id.to_string(),
                            json!({"procedure_id": procedure_id, "procedure_version_id": pvid, "content": content_for_tx}).to_string(),
                            principal, now,
                        ],
                    )?;
                    append_audit(conn, tenant_id, &principal, "remember.rule_propose", Some(space_id), Some("proposal"), Some(&proposal_id.to_string()), "allow")?;
                    let mut out = json!({
                        "status": "proposed", "deduplicated": false, "proposal_id": proposal_id.to_string(),
                    });
                    if !warnings_for_tx.is_empty() {
                        out["warnings"] = json!(warnings_for_tx);
                    }
                    if let Some(ik) = &idem_key {
                        conn.execute(
                            "INSERT INTO idempotency_keys(space_id, idem_key, response_json, created_at) VALUES(?1,?2,?3,?4)",
                            params![space_id.to_string(), ik, out.to_string(), now],
                        )?;
                    }
                    Ok(out)
                }
                other => Err(PersonalError::invalid_params(format!("unsupported remember kind '{other}'"))),
            }
        }).await
    }

    /// Erase an episode and retract its unsupported derived lineage (all-branch privacy erasure).
    pub async fn erase_episode(&self, auth: &PersonalAuth, space_id: Uuid, episode_id: Uuid, reason: &str) -> LocalResult<Value> {
        auth.require_scope(ScopeName::Erase)?;
        self.erase_episodes_with_closure(auth, space_id, None, &[episode_id], reason).await
    }

    pub async fn tool_correct(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        let mode_early = input.get("mode").and_then(Value::as_str).unwrap_or("");
        if mode_early == "erase" {
            auth.require_scope(ScopeName::Erase)?;
        } else {
            auth.require_scope(ScopeName::Write)?;
        }
        if input.get("target_kind").and_then(Value::as_str) == Some("procedure") && mode_early != "erase" {
            auth.require_scope(ScopeName::Policy)?;
        }
        let space_id = self.resolve_space_id(input)?;
        let target_kind = input.get("target_kind").and_then(Value::as_str).unwrap_or("").to_string();
        let mode = input.get("mode").and_then(Value::as_str).unwrap_or("").to_string();
        let reason = input.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
        let item_uuid: Option<Uuid> = input.get("item_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        let replacement = input.get("replacement").cloned();
        let selector = input.get("selector").cloned();
        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();
        let tenant_id = self.tenant_id();

        if target_kind == "episode" {
            if mode != "erase" {
                return Err(PersonalError::invalid_params("episode correction only supports mode='erase' (use assertion or source for lineage invalidation)"));
            }
            let eid = item_uuid.ok_or_else(|| PersonalError::invalid_params("episode erase requires item_id uuid"))?;
            return self.erase_episode(auth, space_id, eid, &reason).await;
        }

        if target_kind == "context_block" {
            if mode != "erase" {
                return Err(PersonalError::invalid_params("context_block correction only supports mode='erase'"));
            }
            let bid = item_uuid.ok_or_else(|| PersonalError::invalid_params("item_id (block uuid) required for context_block erase"))?;
            let idem_key = input.get("idempotency_key").and_then(Value::as_str).map(str::to_string);
            return self.erase_context_block_mcp(auth, space_id, bid, idem_key).await;
        }

        if target_kind == "entity" {
            if mode != "merge" && mode != "unmerge" {
                return Err(PersonalError::invalid_params("entity correction only supports mode='merge' or mode='unmerge'"));
            }
            let iid = item_uuid.ok_or_else(|| PersonalError::invalid_params("item_id (entity uuid) required for entity merge/unmerge"))?;
            let target_uid = input.get("target_entity_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            return self.correct_entity_merge_mcp(auth, space_id, iid, target_uid, &mode, &reason).await;
        }

        if target_kind == "source" {
            let mut sel = selector.clone().unwrap_or_else(|| json!({}));
            if !sel.is_object() {
                sel = json!({});
            }
            if sel.get("source_episode_id").is_none() {
                if let Some(iu) = item_uuid {
                    sel["source_episode_id"] = json!(iu.to_string());
                }
            }
            let branch_id_opt = input.get("branch_id").and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok());
            if mode == "erase" {
                let eps = self.resolve_source_episode_ids(space_id, sel, None).await?;
                return self.erase_episodes_with_closure(auth, space_id, branch_id_opt, &eps, &reason).await;
            }
            if matches!(mode.as_str(), "invalidate" | "supersede" | "restore") {
                return self.revoke_source_in_branch_local(auth, space_id, branch_id_opt, sel, &mode, &reason).await;
            }
            return Err(PersonalError::invalid_params(format!("unsupported source mode '{mode}'")));
        }

        self.db.write(move |conn| {
            let (branch_id, _, _) = crate::db::space_branch_meta(conn, space_id)?;
            match target_kind.as_str() {
                "assertion" => {
                    let target_rev: Option<(String, String, String, Option<String>, String)> = if let Some(iid) = item_uuid {
                        conn.query_row(
                            "SELECT assertion_id, subject_entity_id, predicate_id, scope_json, revision_id FROM assertion_revisions WHERE space_id=?1 AND (revision_id=?2 OR assertion_id=?2) ORDER BY created_at DESC LIMIT 1",
                            params![space_id.to_string(), iid.to_string()],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                        ).ok()
                    } else {
                        None
                    };
                    let found = match target_rev.or_else(|| {
                        let sel = selector.as_ref()?;
                        let subj = sel.get("subject_entity_id").and_then(Value::as_str)?;
                        let pred = sel.get("predicate_id").and_then(Value::as_str)?;
                        conn.query_row(
                            "SELECT assertion_id, subject_entity_id, predicate_id, scope_json, revision_id FROM assertion_revisions WHERE space_id=?1 AND subject_entity_id=?2 AND predicate_id=?3 ORDER BY created_at DESC LIMIT 1",
                            params![space_id.to_string(), subj, pred],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                        ).ok()
                    }) {
                        Some(v) => v,
                        None => return Err(PersonalError::not_found("target assertion not found")),
                    };
                    let (aid_s, subj_s, pred, scope_j_opt, _rid_s) = found;
                    let aid = Uuid::parse_str(&aid_s).map_err(|_| PersonalError::internal("bad assertion id"))?;
                    let subj = Uuid::parse_str(&subj_s).map_err(|_| PersonalError::internal("bad subject id"))?;

                    if mode == "invalidate" || mode == "erase" {
                        let receipt = commit_on_branch(conn, space_id, branch_id, &principal, &agent_id, &reason, &aid_s, None)?;
                        let now = now_micros();
                        append_branch_event(conn, space_id, branch_id, aid, receipt.local_seq, None, "retracted", receipt.commit_id, &now)?;
                        append_audit(conn, tenant_id, &principal, "assertion.invalidate", Some(space_id), Some("assertion"), Some(&aid_s), "allow")?;
                        return Ok(json!({"status": "applied", "commit_id": receipt.commit_id.to_string()}));
                    }

                    if mode == "restore" {
                        let latest_rid_s: Option<String> = conn.query_row(
                            "SELECT revision_id FROM assertion_revisions WHERE space_id=?1 AND assertion_id=?2 ORDER BY created_at DESC LIMIT 1",
                            params![space_id.to_string(), aid_s],
                            |r| r.get(0),
                        ).ok().flatten();
                        let latest_rid_s = latest_rid_s.ok_or_else(|| PersonalError::not_found("assertion has no revisions to restore"))?;
                        let latest_rid = Uuid::parse_str(&latest_rid_s).map_err(|_| PersonalError::internal("bad revision uuid"))?;
                        let receipt = commit_on_branch(conn, space_id, branch_id, &principal, &agent_id, &reason, &aid_s, None)?;
                        let now = now_micros();
                        append_branch_event(conn, space_id, branch_id, aid, receipt.local_seq, Some(latest_rid), "active", receipt.commit_id, &now)?;
                        append_audit(conn, tenant_id, &principal, "assertion.restore", Some(space_id), Some("assertion"), Some(&aid_s), "allow")?;
                        return Ok(json!({"status": "applied", "revision_id": latest_rid_s, "commit_id": receipt.commit_id.to_string()}));
                    }

                    if mode == "correct" || mode == "supersede" {
                        // Locate current active pointer on branch.
                        let latest_head: i64 = conn.query_row("SELECT head_local_seq FROM branches WHERE branch_id=?1", params![branch_id.to_string()], |r| r.get(0))?;
                        let cur_rev_s: Option<String> = conn.query_row(
                            "SELECT revision_id FROM branch_assertion_events WHERE space_id=?1 AND branch_id=?2 AND assertion_id=?3 AND event_seq<=?4 ORDER BY event_seq DESC LIMIT 1",
                            params![space_id.to_string(), branch_id.to_string(), aid_s, latest_head],
                            |r| r.get(0),
                        ).ok().flatten();

                        let (new_ov, new_oe, vf, vt) = match &replacement {
                            Some(rep) => {
                                let oe = rep.get("object_entity_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                                let ov = rep.get("object_value").cloned().filter(|v| !v.is_null()).or_else(|| rep.get("content").and_then(Value::as_str).map(|c| Value::String(c.to_string())));
                                let (vf, vt) = parse_interval_opt(rep.get("valid_during"))?.unwrap_or((now_micros(), None));
                                (ov, oe, vf, vt)
                            }
                            None => {
                                let prev_ov: Option<String> = conn.query_row("SELECT object_value_json FROM assertion_revisions WHERE assertion_id=?1 ORDER BY created_at DESC LIMIT 1", params![aid_s], |r| r.get(0)).ok().flatten();
                                let (vf, vt) = parse_interval_opt(replacement.as_ref().and_then(|r| r.get("valid_during")))?.unwrap_or((now_micros(), None));
                                (prev_ov.and_then(|s| serde_json::from_str(&s).ok()), None, vf, vt)
                            }
                        };
                        if new_ov.is_none() && new_oe.is_none() {
                            return Err(PersonalError::invalid_params("correction requires replacement.object_value, object_entity_id or content"));
                        }

                        let scope_v: Value = scope_j_opt.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_else(|| json!({}));
                        let scope_h = scope_hash_of(&scope_v)?;
                        let receipt = commit_on_branch(conn, space_id, branch_id, &principal, &agent_id, &reason, &sha256_hex(aid_s.as_bytes()), None)?;
                        let now = now_micros();
                        let new_rid = Uuid::now_v7();

                        // Also write evidence episode for the new revision.
                        let ev_text = replacement.as_ref().and_then(|r| r.get("content")).and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("{} 更正为 {}", pred, value_short_text(&new_ov)));
                        let ep_id = Uuid::now_v7();
                        insert_episode_simple(conn, space_id, &principal, &principal, "user_direct", "owner_verified", &now, &ev_text, ep_id, receipt.commit_id, receipt.local_seq, &now)?;
                        upsert_search_doc(conn, "episode", &ep_id.to_string(), &ev_text.chars().take(64).collect::<String>(), &ev_text)?;

                        conn.execute(
                            "INSERT INTO assertion_revisions(revision_id, assertion_id, space_id, subject_entity_id, predicate_id, object_entity_id, object_value_json, scope_json, scope_hash, valid_from, valid_to, time_precision, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, source_committed_at, created_at) \
                             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'instant',?12,'actual','positive',0.95,'active','corrected',?13,?14)",
                            params![
                                new_rid.to_string(), aid.to_string(), space_id.to_string(), subj.to_string(), pred,
                                new_oe.map(|u| u.to_string()), new_ov.as_ref().map(|v| v.to_string()),
                                scope_v.to_string(), scope_h, vf, vt, now, now, now,
                            ],
                        )?;
                        upsert_search_doc(conn, "fact", &new_rid.to_string(), &pred, &fact_text_repr(&pred, new_oe, &new_ov, conn, space_id))?;
                        insert_local_vector_if_sync(conn, space_id, "fact", &new_rid.to_string(), &fact_text_repr(&pred, new_oe, &new_ov, conn, space_id))?;
                        conn.execute(
                            "INSERT INTO evidence_links(evidence_id, space_id, revision_id, episode_id, role, span_start, span_end, quote_sha256, created_at) VALUES(?1,?2,?3,?4,'supports',0,?5,?6,?7)",
                            params![Uuid::now_v7().to_string(), space_id.to_string(), new_rid.to_string(), ep_id.to_string(), ev_text.len() as i64, sha_tag(ev_text.as_bytes()), now],
                        )?;
                        if let Some(old_r) = cur_rev_s {
                            if let Ok(old_u) = Uuid::parse_str(&old_r) {
                                conn.execute(
                                    "INSERT INTO revision_links(from_revision_id, to_revision_id, link_type, created_by, created_at, space_id) VALUES(?1,?2,'SUPERSEDES',?3,?4,?5) ON CONFLICT DO NOTHING",
                                    params![old_u.to_string(), new_rid.to_string(), principal, now, space_id.to_string()],
                                )?;
                            }
                        }
                        append_branch_event(conn, space_id, branch_id, aid, receipt.local_seq, Some(new_rid), "active", receipt.commit_id, &now)?;
                        append_audit(conn, tenant_id, &principal, "assertion.correct", Some(space_id), Some("revision"), Some(&new_rid.to_string()), "allow")?;
                        return Ok(json!({"status": "applied", "revision_id": new_rid.to_string(), "commit_id": receipt.commit_id.to_string()}));
                    }
                    Err(PersonalError::invalid_params(format!("unsupported assertion correction mode '{mode}'")))
                }
                "procedure" => {
                    if let Some(pid) = item_uuid {
                        let exists: i64 = conn.query_row("SELECT COUNT(*) FROM procedure_versions WHERE space_id=?1 AND (procedure_version_id=?2 OR procedure_id=?2)", params![space_id.to_string(), pid.to_string()], |r| r.get(0))?;
                        if exists == 0 {
                            return Err(PersonalError::not_found("procedure not found"));
                        }
                        let new_status = match mode.as_str() {
                            "invalidate" | "supersede" => "deprecated",
                            "erase" => "rejected",
                            "restore" => "active",
                            _ => "quarantined",
                        };
                        let now = now_micros();
                        let act_str = memtrace_core::procedure::normalize_procedure_activation(None, "read_only", "trusted_first_party", "active", &principal, &now).to_string();
                        conn.execute(
                            "UPDATE procedure_versions SET status=?1, activation_json=CASE WHEN ?1='active' THEN ?2 ELSE activation_json END WHERE space_id=?3 AND (procedure_version_id=?4 OR procedure_id=?4)",
                            params![new_status, act_str, space_id.to_string(), pid.to_string()],
                        )?;
                        append_audit(conn, tenant_id, &principal, "procedure.correct", Some(space_id), Some("procedure"), Some(&pid.to_string()), "allow")?;
                        return Ok(json!({"status": "applied"}));
                    }
                    Err(PersonalError::invalid_params("procedure correction requires item_id"))
                }
                other => Err(PersonalError::invalid_params(format!("unsupported correct target_kind '{other}'"))),
            }
        }).await
    }



    pub async fn tool_feedback(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        let verdict = input.get("verdict").and_then(Value::as_str).unwrap_or("neutral").to_string();
        let task_run_id = input.get("task_run_id").and_then(Value::as_str).unwrap_or("").to_string();
        let item_ids: Vec<String> = input.get("item_ids").and_then(Value::as_array).into_iter().flatten().filter_map(|v| v.as_str()).map(str::to_string).collect();
        let pv_ids: Vec<String> = input.get("procedure_version_ids").and_then(Value::as_array).into_iter().flatten().filter_map(|v| v.as_str()).map(str::to_string).collect();
        let pack_id = input.get("pack_id").and_then(Value::as_str).map(str::to_string);
        let note = input.get("note").and_then(Value::as_str).map(str::to_string);
        let outcome_score = input.get("outcome_score").and_then(Value::as_f64);
        let space_id = self.resolve_space_id(input)?;
        let principal = auth.principal_id.clone();

        self.db.write(move |conn| {
            let mut seen: HashSet<String> = HashSet::new();
            {
                let mut stmt = conn.prepare("SELECT item_ids_json, procedure_version_ids_json FROM feedback_records WHERE space_id=?1 AND task_run_id=?2")?;
                let rows = stmt.query_map(params![space_id.to_string(), task_run_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for r in rows.flatten() {
                    if let Ok(v) = serde_json::from_str::<Vec<String>>(&r.0) {
                        for x in v { seen.insert(x); }
                    }
                    if let Ok(v) = serde_json::from_str::<Vec<String>>(&r.1) {
                        for x in v { seen.insert(x); }
                    }
                }
            }
            let mut all_targets: Vec<String> = item_ids.clone();
            all_targets.extend(pv_ids.iter().cloned());
            if all_targets.is_empty() {
                all_targets.push(pack_id.clone().unwrap_or_else(|| "general".into()));
            }
            let mut fresh: Vec<String> = Vec::new();
            let mut dedup_count = 0i64;
            for t in all_targets {
                if seen.contains(&t) {
                    dedup_count += 1;
                } else {
                    seen.insert(t.clone());
                    fresh.push(t);
                }
            }
            let accepted = fresh.len() as i64;
            if accepted > 0 {
                let now = now_micros();
                let new_item_ids: Vec<String> = fresh.iter().filter(|x| item_ids.contains(x)).cloned().collect();
                let new_pv_ids: Vec<String> = fresh.iter().filter(|x| pv_ids.contains(x)).cloned().collect();
                conn.execute(
                    "INSERT INTO feedback_records(feedback_id, space_id, task_run_id, verdict, item_ids_json, procedure_version_ids_json, outcome_score, note, created_by, created_at) \
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                    params![Uuid::now_v7().to_string(), space_id.to_string(), task_run_id, verdict, serde_json::to_string(&new_item_ids).unwrap_or_else(|_| "[]".into()), serde_json::to_string(&new_pv_ids).unwrap_or_else(|_| "[]".into()), outcome_score, note, principal, now],
                )?;
                for pvid in &new_pv_ids {
                    let st_s: Option<String> = conn.query_row("SELECT stats_json FROM procedure_versions WHERE space_id=?1 AND procedure_version_id=?2", params![space_id.to_string(), pvid], |r| r.get(0)).ok();
                    if let Some(st_s) = st_s {
                        let mut st_v: Value = serde_json::from_str(&st_s).unwrap_or_else(|_| json!({}));
                        let key = match verdict.as_str() {
                            "helpful" => "helpful_root_count",
                            "harmful" | "wrong" | "outdated" => "harmful_root_count",
                            _ => "exposure_count",
                        };
                        let cur = st_v.get(key).and_then(Value::as_i64).unwrap_or(0);
                        st_v[key] = json!(cur + 1);
                        conn.execute("UPDATE procedure_versions SET stats_json=?1 WHERE space_id=?2 AND procedure_version_id=?3", params![st_v.to_string(), space_id.to_string(), pvid])?;
                    }
                }
            }
            Ok(json!({"accepted": accepted, "deduplicated": dedup_count}))
        }).await
    }

    pub async fn tool_procedure(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let action = input.get("action").and_then(Value::as_str).unwrap_or("match").to_string();
        if action == "report_run" {
            auth.require_scope(ScopeName::Write)?;
        }
        let space_id = self.resolve_space_id(input)?;
        let include_content = input.get("include_content").and_then(Value::as_bool).unwrap_or(false);
        let top_k = input.get("top_k").and_then(Value::as_u64).unwrap_or(10).clamp(1, 100) as usize;
        let query = input.get("query").and_then(Value::as_str).unwrap_or("").to_string();
        let proc_id_filter: Option<String> = input.get("procedure_id").and_then(Value::as_str).map(str::to_string);
        let pvid_filter: Option<String> = input.get("procedure_version_id").and_then(Value::as_str).map(str::to_string);
        let tm = tool_manifest_from_value(input.get("tool_manifest"));

        let run_report = input.get("run_report").cloned();

        let is_report_run = action == "report_run";
        let proc_fn = move |conn: &Connection| -> LocalResult<Value> {
            if is_report_run {
                let rep = run_report.clone().unwrap_or_else(|| json!({}));
                let target_pv = pvid_filter.clone();
                let updated: Vec<Value> = Vec::new();
                let mut stmt = conn.prepare("SELECT procedure_version_id, stats_json, name, display_description, status, kind, origin_trust_tier, rule_json, workflow_json, procedure_id FROM procedure_versions WHERE space_id=?1")?;
                type ProcStatRow = (String, String, String, String, String, String, String, Option<String>, Option<String>, String);
                let mut fetched: Vec<ProcStatRow> = Vec::new();
                let it = stmt.query_map(params![space_id.to_string()], |r| -> rusqlite::Result<ProcStatRow> {
                    Ok((
                        r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?,
                        r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?,
                    ))
                })?;
                for r in it.flatten() {
                    let pvid_match = target_pv.as_deref().map(|t| t == r.0).unwrap_or(false);
                    let proc_match = proc_id_filter.as_deref().map(|p| p == r.9).unwrap_or(false);
                    if target_pv.is_some() && !pvid_match { continue; }
                    if proc_id_filter.is_some() && !proc_match { continue; }
                    if target_pv.is_none() && proc_id_filter.is_none() { continue; }
                    let helpful = rep.get("helpful").and_then(Value::as_bool).unwrap_or(false);
                    let harmful = rep.get("harmful").and_then(Value::as_bool).unwrap_or(false);
                    let mut st: Value = serde_json::from_str(&r.1).unwrap_or_else(|_| json!({}));
                    st["verified_runs"] = json!(st.get("verified_runs").and_then(Value::as_i64).unwrap_or(0) + 1);
                    if helpful { st["helpful_root_count"] = json!(st.get("helpful_root_count").and_then(Value::as_i64).unwrap_or(0) + 1); }
                    if harmful { st["harmful_root_count"] = json!(st.get("harmful_root_count").and_then(Value::as_i64).unwrap_or(0) + 1); }
                    conn.execute("UPDATE procedure_versions SET stats_json=?1 WHERE procedure_version_id=?2", params![st.to_string(), r.0])?;
                    fetched.push((r.0, r.2, r.3, r.4, r.5, r.6, st.to_string(), r.7.clone(), r.8.clone(), r.9.clone()));
                }
                let mut results = Vec::new();
                for (pvid_s, name, desc, st, kind, trust, _, rule_j, wf_j, _) in fetched {
                    let pv = json!({
                        "procedure_version_id": pvid_s, "name": name, "display_description": desc, "status": st,
                        "kind": kind, "origin_trust_tier": trust,
                        "rule": rule_j.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null),
                        "workflow": wf_j.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null),
                    });
                    results.push(procedure_to_item(space_id, &pv, None));
                }
                return Ok(json!({"results": results, "binding_report": updated}));
            }

            let mut stmt = conn.prepare(
                "SELECT procedure_version_id, procedure_id, name, display_description, kind, status, origin_trust_tier, rule_json, workflow_json, skill_manifest_json \
                 FROM procedure_versions WHERE space_id=?1 ORDER BY created_at DESC",
            )?;
            let raw = stmt.query_map(params![space_id.to_string()], |r| Ok((
                r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?, r.get::<_, Option<String>>(9)?,
            )))?.flatten().collect::<Vec<_>>();

            let q_terms: Vec<String> = to_index_terms(&query).split_whitespace().map(str::to_string).collect();
            let mut results = Vec::new();
            let mut binding_report = Vec::new();

            for (pvid_s, pid_s, name, desc, kind, st, trust, rule_j, wf_j, sm_j) in raw {
                if let Some(want) = &pvid_filter {
                    if &pvid_s != want { continue; }
                }
                if let Some(want) = &proc_id_filter {
                    if &pid_s != want { continue; }
                }
                if action == "match" && st != "active" {
                    continue;
                }
                if action == "match" && !query.is_empty() {
                    let hay = format!("{name} {desc}").to_lowercase();
                    if !q_terms.iter().any(|t| hay.contains(t)) {
                        continue;
                    }
                }
                let pv = json!({
                    "procedure_version_id": pvid_s, "name": name, "display_description": desc, "status": st, "kind": kind,
                    "origin_trust_tier": trust,
                    "rule": rule_j.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null),
                    "workflow": wf_j.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null),
                    "skill_manifest": sm_j.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null),
                });
                let (rep, items) = build_binding_report_entry(space_id, &pv, tm.as_deref(), include_content);
                binding_report.push(rep);
                results.extend(items);
                if results.len() >= top_k && action == "match" {
                    break;
                }
            }
            Ok(json!({"results": results, "binding_report": binding_report}))
        };
        if is_report_run {
            self.db.write(proc_fn).await
        } else {
            self.db.read(proc_fn).await
        }
    }

    pub async fn tool_mount(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("list").to_string();
        let space_id = self.resolve_space_id(input)?;
        match action.as_str() {
            "create" => {
                auth.require_scope(ScopeName::Write)?;
                let name = input.get("name").and_then(Value::as_str).unwrap_or("personal-mount").to_string();
                let identity_policy = input.get("identity_policy").and_then(Value::as_str).unwrap_or("provenance_preserve").to_string();
                let budget = input.get("budget_tokens").and_then(Value::as_u64).unwrap_or(2000);
                let mount_id = Uuid::now_v7().to_string();
                let mpid = format!("mprof_{}", uuid_hex_simple());
                self.db.write(move |conn| {
                    let now = now_micros();
                    let spec = json!({
                        "spaces": [{"space_id": space_id.to_string()}],
                        "identity_policy": identity_policy,
                        "budget_tokens": budget,
                        "mode": "live_ro",
                    });
                    conn.execute(
                        "INSERT INTO mounts(space_id, mount_id, mount_profile_id, name, spec_json, status, created_at) VALUES(?1,?2,?3,?4,?5,'active',?6)",
                        params![space_id.to_string(), mount_id, mpid, name, spec.to_string(), now],
                    )?;
                    let m_obj = json!({"mount_id": mount_id, "mount_profile_id": mpid, "name": name, "status": "active", "spec": spec});
                    let cfg = json!({
                        "mcpServers": {
                            "memtrace-personal": {
                                "command": "memtrace-personal",
                                "args": ["mcp", "--stdio"]
                            }
                        }
                    });
                    Ok(json!({"mounts": [m_obj], "mount_profile_id": mpid, "mcp_config": cfg}))
                }).await
            }
            "list" | "describe" | "revoke" => {
                if action == "revoke" {
                    auth.require_scope(ScopeName::Write)?;
                }
                let mid_filter = input.get("mount_id").and_then(Value::as_str).map(str::to_string);
                let is_revoke = action == "revoke";
                let mount_fn = move |conn: &Connection| -> LocalResult<Value> {
                    if is_revoke {
                        if let Some(mid) = &mid_filter {
                            conn.execute(
                                "UPDATE mounts SET status='revoked', revoked_at=?1 WHERE space_id=?2 AND mount_id=?3",
                                params![now_micros(), space_id.to_string(), mid],
                            )?;
                        } else {
                            return Err(PersonalError::invalid_params("revoke requires mount_id"));
                        }
                    }
                    let mut stmt = conn.prepare("SELECT mount_id, mount_profile_id, name, spec_json, status, created_at FROM mounts WHERE space_id=?1 AND (?2 IS NULL OR mount_id=?2 OR mount_profile_id=?2) ORDER BY created_at DESC")?;
                    let rows = stmt.query_map(params![space_id.to_string(), mid_filter], |r| {
                        let spec_s: String = r.get(3)?;
                        Ok(json!({
                            "mount_id": r.get::<_, String>(0)?, "mount_profile_id": r.get::<_, String>(1)?,
                            "name": r.get::<_, String>(2)?,
                            "spec": serde_json::from_str::<Value>(&spec_s).unwrap_or_else(|_| json!({})),
                            "status": r.get::<_, String>(4)?, "created_at": r.get::<_, String>(5)?,
                        }))
                    })?;
                    let mounts: Vec<Value> = rows.flatten().collect();
                    Ok(json!({"mounts": mounts}))
                };
                if is_revoke {
                    self.db.write(mount_fn).await
                } else {
                    self.db.read(mount_fn).await
                }
            }
            other => Err(PersonalError::invalid_params(format!("unknown mount action '{other}'"))),
        }
    }

    pub async fn tool_branch(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("diff").to_string();
        let space_id = self.resolve_space_id(input)?;
        let dry_run = input.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
        if !dry_run && action != "diff" {
            auth.require_scope(ScopeName::Write)?;
        } else {
            auth.require_scope(ScopeName::Read)?;
        }
        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();
        let branch_id_in = input.get("branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        let target_branch_in = input.get("target_branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        let tag_name = input.get("tag_name").and_then(Value::as_str).map(str::to_string);
        let new_branch_name = input.get("new_branch_name").and_then(Value::as_str).map(str::to_string);
        let commit_id_in = input.get("commit_id").and_then(Value::as_str).map(str::to_string);

        self.db.write(move |conn| {
            let (default_bid, default_head_seq, _) = crate::db::space_branch_meta(conn, space_id)?;
            let branch_id = branch_id_in.unwrap_or(default_bid);
            let target_branch = target_branch_in.unwrap_or(default_bid);

            match action.as_str() {
                "fork" => {
                    if dry_run {
                        return Ok(json!({"action": "fork", "status": "dry_run", "branch_id": branch_id.to_string()}));
                    }
                    let user_named = new_branch_name.is_some();
                    let mut name = new_branch_name.unwrap_or_else(|| format!("branch-{}", &uuid_hex_simple()[..12]));
                    for _ in 0..8 {
                        let exists: i64 = conn.query_row("SELECT COUNT(*) FROM branches WHERE space_id=?1 AND name=?2", params![space_id.to_string(), name], |r| r.get(0))?;
                        if exists == 0 {
                            break;
                        }
                        if user_named {
                            return Err(PersonalError::business("MTX-ALREADY-EXISTS", format!("branch name '{name}' already exists")));
                        }
                        name = format!("branch-{}", &uuid_hex_simple()[..12]);
                    }
                    let (fork_seq, fork_parent_cid): (i64, String) = conn.query_row(
                        "SELECT head_local_seq, head_commit_id FROM branches WHERE space_id=?1 AND branch_id=?2",
                        params![space_id.to_string(), branch_id.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    let new_bid = Uuid::now_v7();
                    let new_cid = Uuid::now_v7();
                    let space_seq = next_space_seq(conn)?;
                    let now = now_micros();
                    let bhash = sha_tag(format!("fork:{new_bid}:1:{space_seq}").as_bytes());
                    conn.execute(
                        "INSERT INTO branches(branch_id, space_id, name, parent_branch_id, fork_parent_local_seq, head_local_seq, head_commit_id, status, created_at) \
                         VALUES(?1,?2,?3,?4,?5,1,?6,'active',?7)",
                        params![new_bid.to_string(), space_id.to_string(), name, branch_id.to_string(), fork_seq, new_cid.to_string(), now],
                    )?;
                    conn.execute(
                        "INSERT INTO space_commits(commit_id, space_id, branch_id, local_seq, space_seq, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version, prev_hash, batch_hash) \
                         VALUES(?1,?2,?3,1,?4,?5,?6,?7,?8,'branch fork','1',NULL,?9)",
                        params![new_cid.to_string(), space_id.to_string(), new_bid.to_string(), space_seq, fork_parent_cid, now, principal, agent_id, bhash],
                    )?;
                    Ok(json!({"action": "fork", "status": "completed", "branch_id": new_bid.to_string(), "target_branch_id": branch_id.to_string()}))
                }
                "tag" => {
                    if dry_run {
                        return Ok(json!({"action": "tag", "status": "dry_run"}));
                    }
                    let tname = tag_name.ok_or_else(|| PersonalError::invalid_params("tag action requires tag_name"))?;
                    let cid: String = match commit_id_in {
                        Some(c) => c,
                        None => conn.query_row("SELECT head_commit_id FROM branches WHERE branch_id=?1", params![branch_id.to_string()], |r| r.get(0))?,
                    };
                    conn.execute(
                        "INSERT INTO tags(space_id, tag_name, commit_id, branch_id, created_by, created_at) VALUES(?1,?2,?3,?4,?5,?6) \
                         ON CONFLICT(space_id, tag_name) DO UPDATE SET commit_id=excluded.commit_id",
                        params![space_id.to_string(), tname, cid, branch_id.to_string(), principal, now_micros()],
                    )?;
                    Ok(json!({"action": "tag", "status": "completed", "commit_id": cid}))
                }
                "diff" => {
                    let d = compute_branch_diff(conn, space_id, branch_id, target_branch, default_head_seq)?;
                    Ok(json!({"action": "diff", "status": "completed", "branch_id": branch_id.to_string(), "target_branch_id": target_branch.to_string(), "diff": d}))
                }
                "merge" | "rebase" => {
                    if dry_run {
                        return Ok(json!({"action": action, "status": "dry_run", "branch_id": branch_id.to_string(), "target_branch_id": target_branch.to_string()}));
                    }
                    let src_map = current_fact_revision_map(conn, space_id, branch_id)?;
                    let dst_map = current_fact_revision_map(conn, space_id, target_branch)?;
                    let mut conflicts = Vec::new();
                    let mut to_merge: Vec<(Uuid, Uuid)> = Vec::new();
                    for (aid, src_rid) in &src_map {
                        match dst_map.get(aid) {
                            None => to_merge.push((*aid, *src_rid)),
                            Some(dst_rid) if dst_rid == src_rid => {}
                            Some(_) => conflicts.push(json!({"assertion_id": aid.to_string(), "source_revision_id": src_rid.to_string()})),
                        }
                    }
                    if !conflicts.is_empty() {
                        return Ok(json!({
                            "action": action, "status": "conflict", "branch_id": branch_id.to_string(),
                            "target_branch_id": target_branch.to_string(), "conflicts": conflicts,
                        }));
                    }
                    if to_merge.is_empty() {
                        return Ok(json!({"action": action, "status": "completed", "branch_id": branch_id.to_string(), "target_branch_id": target_branch.to_string()}));
                    }
                    let payload = sha256_hex(format!("{:?}", to_merge).as_bytes());
                    let receipt = commit_on_branch(conn, space_id, target_branch, &principal, &agent_id, &format!("branch {action}"), &payload, None)?;
                    let now = now_micros();
                    for (aid, rid) in &to_merge {
                        append_branch_event(conn, space_id, target_branch, *aid, receipt.local_seq, Some(*rid), "active", receipt.commit_id, &now)?;
                    }
                    Ok(json!({"action": action, "status": "applied", "branch_id": branch_id.to_string(), "target_branch_id": target_branch.to_string(), "commit_id": receipt.commit_id.to_string()}))
                }
                "revert" => {
                    if dry_run {
                        return Ok(json!({"action": "revert", "status": "dry_run"}));
                    }
                    let target_cid_s = commit_id_in.ok_or_else(|| PersonalError::invalid_params("revert requires commit_id"))?;
                    let rev_seq: Option<i64> = conn.query_row("SELECT local_seq FROM space_commits WHERE commit_id=?1 AND branch_id=?2", params![target_cid_s, branch_id.to_string()], |r| r.get(0)).ok();
                    let Some(rev_seq) = rev_seq else {
                        return Err(PersonalError::not_found(format!("commit {target_cid_s} not found on branch")));
                    };
                    let mut affected: Vec<String> = Vec::new();
                    {
                        let mut stmt = conn.prepare("SELECT DISTINCT assertion_id FROM branch_assertion_events WHERE branch_id=?1 AND commit_id=?2")?;
                        let it = stmt.query_map(params![branch_id.to_string(), target_cid_s], |r| r.get::<_, String>(0))?;
                        for a in it.flatten() { affected.push(a); }
                    }
                    if affected.is_empty() {
                        return Ok(json!({"action": "revert", "status": "completed"}));
                    }
                    let payload = sha256_hex(format!("revert:{target_cid_s}").as_bytes());
                    let receipt = commit_on_branch(conn, space_id, branch_id, &principal, &agent_id, "branch revert compensation", &payload, None)?;
                    let now = now_micros();
                    for aid_s in &affected {
                        let prev: Option<(Option<String>, String)> = conn.query_row(
                            "SELECT revision_id, state FROM branch_assertion_events WHERE branch_id=?1 AND assertion_id=?2 AND event_seq<?3 ORDER BY event_seq DESC LIMIT 1",
                            params![branch_id.to_string(), aid_s, rev_seq],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        ).ok();
                        if let Ok(aid) = Uuid::parse_str(aid_s) {
                            match prev {
                                Some((Some(rid_s), st)) => {
                                    if let Ok(rid) = Uuid::parse_str(&rid_s) {
                                        append_branch_event(conn, space_id, branch_id, aid, receipt.local_seq, Some(rid), &st, receipt.commit_id, &now)?;
                                    }
                                }
                                _ => {
                                    append_branch_event(conn, space_id, branch_id, aid, receipt.local_seq, None, "retracted", receipt.commit_id, &now)?;
                                }
                            }
                        }
                    }
                    Ok(json!({"action": "revert", "status": "applied", "commit_id": receipt.commit_id.to_string()}))
                }
                other => Err(PersonalError::invalid_params(format!("unsupported branch action '{other}'"))),
            }
        }).await
    }

    pub async fn tool_consolidate(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        let mode = input.get("mode").and_then(Value::as_str).unwrap_or("propose").to_string();
        if mode != "dry_run" {
            auth.require_scope(ScopeName::Write)?;
        }
        let space_id = self.resolve_space_id(input)?;
        let principal = auth.principal_id.clone();

        let kinds_in: Vec<String> = input.get("kinds").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
        let run_ret = kinds_in.iter().any(|k| k == "retention");
        let run_ent = kinds_in.iter().any(|k| k == "entity_merges");
        let is_dry = mode == "dry_run";
        let principal_gov = principal.clone();
        let mut out: Value = self.db.write(move |conn| {
            let now = now_micros();
            // Collect duplicate revision pairs with identical display value.
            let mut dup_pairs: Vec<(String, String)> = Vec::new();
            {
                let mut s2 = conn.prepare(
                    "SELECT r1.revision_id, r2.revision_id FROM assertion_revisions r1 JOIN assertion_revisions r2 \
                     ON r1.subject_entity_id=r2.subject_entity_id AND r1.predicate_id=r2.predicate_id AND r1.object_value_json IS r2.object_value_json \
                     AND r1.revision_id < r2.revision_id WHERE r1.space_id=?1 LIMIT 200",
                )?;
                let rows = s2.query_map(params![space_id.to_string()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for r in rows.flatten() { dup_pairs.push(r); }
            }

            if mode == "dry_run" {
                return Ok(json!({
                    "status": "dry_run", "proposal_ids": [],
                    "summary": {"mode_commit": false, "candidates_found": dup_pairs.len(), "dedupe_links": 0, "dirty_summaries_recomputed": 0},
                }));
            }

            let mut proposal_ids: Vec<String> = Vec::new();
            let mut applied_dedupe = 0i64;
            if mode == "propose" {
                for (ra, rb) in dup_pairs.iter().take(50) {
                    let pid = Uuid::now_v7();
                    conn.execute(
                        "INSERT INTO proposals(proposal_id, space_id, kind, status, payload_json, diff_json, created_by, created_at) \
                         VALUES(?1,?2,'dedupe_revision','pending',?3,'{}',?4,?5)",
                        params![pid.to_string(), space_id.to_string(), json!({"keep_revision_id": ra, "duplicate_revision_id": rb}).to_string(), principal, now],
                    )?;
                    proposal_ids.push(pid.to_string());
                }
                Ok(json!({
                    "status": "completed", "proposal_ids": proposal_ids,
                    "summary": {"mode_commit": false, "proposals_created": proposal_ids.len(), "dedupe_links": 0, "dirty_summaries_recomputed": 0},
                }))
            } else {
                // mode == "commit": apply safe dedupe links (DUPLICATE_OF) and proposals record for traceability.
                for (ra, rb) in &dup_pairs {
                    let changed = conn.execute(
                        "INSERT INTO revision_links(from_revision_id, to_revision_id, link_type, created_by, created_at, space_id) VALUES(?1,?2,'DUPLICATE_OF',?3,?4,?5) ON CONFLICT DO NOTHING",
                        params![rb, ra, principal, now, space_id.to_string()],
                    )?;
                    if changed > 0 {
                        applied_dedupe += 1;
                    }
                }
                if applied_dedupe > 0 {
                    let (bid, _, _) = crate::db::space_branch_meta(conn, space_id)?;
                    let _ = commit_on_branch(conn, space_id, bid, &principal, "consolidator:local", "consolidate dedupe links", &format!("dedupe:{applied_dedupe}"), None)?;
                }
                Ok(json!({
                    "status": "completed", "proposal_ids": [],
                    "summary": {"mode_commit": true, "dedupe_links": applied_dedupe, "dirty_summaries_recomputed": 0},
                }))
            }
        }).await?;

        if run_ret || run_ent {
            let extra: Value = if is_dry {
                self.db.read(move |conn| {
                    let mut obj = serde_json::Map::new();
                    if run_ret {
                        obj.insert("retention_expired_episodes".into(), json!(crate::entity_merge::count_expired_retention_local(conn, space_id)?));
                    }
                    if run_ent {
                        let c = crate::entity_merge::compute_entity_merge_candidates_local(conn, space_id, 200)?;
                        obj.insert("entity_merge_candidates".into(), json!(c.len()));
                    }
                    Ok(Value::Object(obj))
                }).await?
            } else {
                self.db.write(move |conn| {
                    let mut obj = serde_json::Map::new();
                    if run_ret {
                        obj.insert("retention_expired_episodes".into(), json!(crate::entity_merge::run_retention_sweep_local(conn, space_id, &principal_gov)?));
                    }
                    if run_ent {
                        let n = crate::entity_merge::propose_entity_merge_candidates_local(conn, space_id, &principal_gov, 200)?;
                        obj.insert("entity_merge_candidates_proposed".into(), json!(n));
                    }
                    Ok(Value::Object(obj))
                }).await?
            };
            if let Some(sm) = out.get_mut("summary").and_then(Value::as_object_mut) {
                if let Some(eobj) = extra.as_object() {
                    for (k, v) in eobj {
                        sm.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        Ok(out)
    }

    pub async fn tool_conflict(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("list").to_string();
        let space_id = self.resolve_space_id(input)?;
        let conflict_id = input.get("conflict_id").and_then(Value::as_str).map(str::to_string);

        match action.as_str() {
            "list" | "get" => {
                auth.require_scope(ScopeName::Read)?;
                self.db.read(move |conn| {
                    let items = list_conflict_rows(conn, space_id, conflict_id.as_deref())?;
                    Ok(json!({"conflicts": items}))
                }).await
            }
            "resolve" | "approve" | "reject" => {
                auth.require_scope(ScopeName::Write)?;
                let resolution = input.get("resolution").and_then(Value::as_str).unwrap_or("").to_string();
                let edited = input.get("edited_content").and_then(Value::as_str).map(str::to_string);
                let rationale = input.get("rationale").and_then(Value::as_str).unwrap_or("").to_string();

                // GAP-09 pre-validation BEFORE touching any DB state.
                if action == "reject" && resolution.is_empty() {
                    let cid = conflict_id.ok_or_else(|| PersonalError::invalid_params("reject requires conflict_id"))?;
                    let out = self.close_conflict_simple(space_id, &cid, "rejected", &rationale, "reject", auth).await?;
                    return Ok(out);
                }
                if !matches!(resolution.as_str(), "defer" | "accept_a" | "accept_b" | "keep_scoped_both" | "accept_edit") {
                    return Err(PersonalError::invalid_params(format!("unsupported resolution '{resolution}'")));
                }
                if resolution == "accept_edit" {
                    let txt_ok = edited.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false);
                    if !txt_ok {
                        return Err(PersonalError::invalid_params("accept_edit requires non-empty edited_content"));
                    }
                }

                let cid_s = conflict_id.ok_or_else(|| PersonalError::invalid_params("resolve requires conflict_id"))?;
                let principal = auth.principal_id.clone();
                let agent_id = auth.agent_id.clone();
                let tenant_id_for_audit = self.tenant_id();
                let chosen_rev_s = input.get("chosen_revision_id").and_then(Value::as_str).map(str::to_string);
                let req_hash = memtrace_core::adjudication::resolution_request_hash(
                    &space_id.to_string(), &cid_s, &resolution,
                    chosen_rev_s.as_deref(), edited.as_deref(),
                );
                let idem_opt: Option<String> = input.get("idempotency_key").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
                let idem_present = idem_opt.is_some();
                let adjudication_key = match &idem_opt {
                    Some(k) => format!("key:{k}"),
                    None => format!("conflict:{cid_s}"),
                };
                let expected_hash: Option<String> = input.get("expected_input_state_hash").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);

                self.db.write(move |conn| {
                    let cur: Option<String> = conn.query_row(
                        "SELECT status FROM conflict_sets WHERE space_id=?1 AND conflict_id=?2",
                        params![space_id.to_string(), cid_s],
                        |r| r.get(0),
                    ).ok();
                    let Some(cur_status) = cur else {
                        return Err(PersonalError::not_found(format!("conflict {cid_s} not found")));
                    };
                    let prev_adj: Option<(String, String)> = conn.query_row(
                        "SELECT request_hash, verdict_json FROM adjudications WHERE space_id=?1 AND adjudication_key=?2",
                        params![space_id.to_string(), adjudication_key], |r| Ok((r.get(0)?, r.get(1)?)),
                    ).ok();
                    if let Some((stored_rh, vj)) = prev_adj {
                        if stored_rh == req_hash {
                            let mut v: Value = serde_json::from_str(&vj).unwrap_or_else(|_| json!({"conflicts": [], "resolved": true}));
                            if let Some(first) = v.get_mut("conflicts").and_then(Value::as_array_mut).and_then(|a| a.first_mut()).and_then(Value::as_object_mut) {
                                first.insert("replayed".into(), Value::Bool(true));
                            }
                            return Ok(v);
                        }
                        if idem_present {
                            return Err(PersonalError::business("MTX-IDEMPOTENCY-KEY-REUSED", "idempotency_key already used for a different conflict resolution decision"));
                        }
                    }
                    if cur_status != "open" {
                        return Ok(json!({"conflicts": [{"conflict_id": cid_s, "status": cur_status}], "resolved": cur_status == "resolved"}));
                    }
                    if resolution == "defer" {
                        let items = list_conflict_rows(conn, space_id, Some(&cid_s))?;
                        return Ok(json!({"conflicts": items, "resolved": false}));
                    }
                    let current_ish = crate::adjudication::conflict_state_hash_local(conn, space_id, &cid_s, &cur_status)?;
                    if let Some(want) = &expected_hash {
                        if want != &current_ish {
                            return Err(PersonalError::business("MTX-ADJUDICATION-STALE", format!("expected_input_state_hash mismatch: expected {want}, current {current_ish}")));
                        }
                    }

                    let members: Vec<(String, String, String, String, String)> = {
                        let mut stmt = conn.prepare(
                            "SELECT cm.revision_id, cm.stance, ar.assertion_id, ar.subject_entity_id, ar.predicate_id FROM conflict_members cm \
                             JOIN assertion_revisions ar ON ar.revision_id=cm.revision_id WHERE cm.space_id=?1 AND cm.conflict_id=?2",
                        )?;
                        let rows = stmt.query_map(params![space_id.to_string(), cid_s], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
                        rows.flatten().collect()
                    };
                    if members.is_empty() {
                        return Err(PersonalError::business("MTX-DOMAIN-CHECK", "conflict has no members"));
                    }
                    let (target_bid, _, _) = crate::db::space_branch_meta(conn, space_id)?;
                    let now = now_micros();
                    let mut final_rev: Option<Uuid> = None;
                    let mut last_commit_s: Option<String> = None;

                    match resolution.as_str() {
                        "accept_a" | "accept_b" | "keep_scoped_both" => {
                            let chosen_stance = if resolution == "accept_b" { "incumbent_value" } else { "proposed_value" };
                            let chosen = members.iter().find(|m| m.1 == chosen_stance).or_else(|| members.first());
                            if let Some(c) = chosen {
                                let rev = Uuid::parse_str(&c.0).map_err(|_| PersonalError::internal("bad member revision uuid"))?;
                                let aid = Uuid::parse_str(&c.2).map_err(|_| PersonalError::internal("bad member assertion uuid"))?;
                                let receipt = commit_on_branch(conn, space_id, target_bid, &principal, &agent_id, &format!("resolve conflict ({resolution}): {rationale}"), &cid_s, None)?;
                                let st_for_event = "active";
                                append_branch_event(conn, space_id, target_bid, aid, receipt.local_seq, Some(rev), st_for_event, receipt.commit_id, &now)?;
                                last_commit_s = Some(receipt.commit_id.to_string());
                                final_rev = Some(rev);
                            }
                        }
                        "accept_edit" => {
                            let txt = edited.as_deref().unwrap_or("").trim().to_string();
                            let prop = members.iter().find(|m| m.1 == "proposed_value").or_else(|| members.first()).unwrap();
                            let subj = Uuid::parse_str(&prop.3).map_err(|_| PersonalError::internal("bad subject uuid"))?;
                            let aid = Uuid::parse_str(&prop.2).map_err(|_| PersonalError::internal("bad assertion uuid"))?;
                            let pred = prop.4.clone();
                            let receipt = commit_on_branch(conn, space_id, target_bid, &principal, &agent_id, &format!("resolve conflict accept_edit: {rationale}"), &cid_s, None)?;
                            let new_rid = Uuid::now_v7();
                            let new_aid = aid;
                            let scope_j = "{}";
                            let scope_h = scope_hash_of(&json!({}))?;
                            let ov_s = Value::String(txt.clone()).to_string();
                            conn.execute(
                                "INSERT INTO assertion_revisions(revision_id, assertion_id, space_id, subject_entity_id, predicate_id, object_value_json, scope_json, scope_hash, valid_from, time_precision, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, source_committed_at, created_at) \
                                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'instant',?10,'actual','positive',0.95,'active','corrected',?11,?12)",
                                params![new_rid.to_string(), new_aid.to_string(), space_id.to_string(), subj.to_string(), pred, ov_s, scope_j, scope_h, now, now, now, now],
                            )?;
                            upsert_search_doc(conn, "fact", &new_rid.to_string(), &pred, &format!("{pred} {txt}"))?;
                            insert_local_vector_if_sync(conn, space_id, "fact", &new_rid.to_string(), &format!("{pred} {txt}"))?;
                            append_branch_event(conn, space_id, target_bid, new_aid, receipt.local_seq, Some(new_rid), "active", receipt.commit_id, &now)?;
                            last_commit_s = Some(receipt.commit_id.to_string());
                            final_rev = Some(new_rid);
                        }
                        _ => {}
                    }

                    let note = if rationale.is_empty() { resolution.clone() } else { format!("{resolution}: {rationale}") };
                    conn.execute(
                        "UPDATE conflict_sets SET status='resolved', resolution_note=?1, resolved_by=?2, resolved_at=?3 WHERE space_id=?4 AND conflict_id=?5",
                        params![note, principal, now, space_id.to_string(), cid_s],
                    )?;
                    append_audit(conn, tenant_id_for_audit, &principal, "conflict.resolve", Some(space_id), Some("conflict"), Some(&cid_s), "allow")?;
                    let adj_id = Uuid::now_v7();
                    let mut out_c = json!({
                        "conflict_id": cid_s, "status": "resolved",
                        "adjudication_id": adj_id.to_string(), "input_state_hash": current_ish,
                        "policy_version": memtrace_core::adjudication::CONFLICT_POLICY_VERSION,
                    });
                    if let Some(fr) = final_rev {
                        out_c["revision_id"] = json!(fr.to_string());
                    }
                    let verdict = json!({"conflicts": [out_c], "resolved": true});
                    conn.execute(
                        "INSERT INTO adjudications(adjudication_id, space_id, adjudication_key, kind, subject_id, input_state_hash, request_hash, policy_version, verdict_json, actor_principal_id, commit_id, created_at) \
                         VALUES(?1,?2,?3,'conflict_resolution',?4,?5,?6,?7,?8,?9,?10,?11)",
                        params![
                            adj_id.to_string(), space_id.to_string(), adjudication_key, cid_s,
                            current_ish, req_hash, memtrace_core::adjudication::CONFLICT_POLICY_VERSION,
                            verdict.to_string(), principal, last_commit_s, now,
                        ],
                    )?;
                    Ok(verdict)
                }).await
            }
            other => Err(PersonalError::invalid_params(format!("unknown conflict action '{other}'"))),
        }
    }

    async fn close_conflict_simple(&self, space_id: Uuid, cid: &str, status: &str, note: &str, _why: &str, auth: &PersonalAuth) -> LocalResult<Value> {
        let principal = auth.principal_id.clone();
        let cid_s = cid.to_string();
        let st_c = status.to_string();
        let note_c = note.to_string();
        self.db.write(move |conn| {
            conn.execute(
                "UPDATE conflict_sets SET status=?1, resolution_note=?2, resolved_by=?3, resolved_at=?4 WHERE space_id=?5 AND conflict_id=?6",
                params![st_c, note_c, principal, now_micros(), space_id.to_string(), cid_s],
            )?;
            Ok(json!({"conflicts": [{"conflict_id": cid_s, "status": st_c}], "resolved": st_c == "resolved"}))
        }).await
    }

    pub async fn tool_inspect(&self, auth: &PersonalAuth, input: &Value) -> LocalResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let kind = input.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
        let space_id = self.resolve_space_id(input)?;
        let pack_id = input.get("pack_id").and_then(Value::as_str).map(str::to_string);
        let item_id = input.get("item_id").and_then(Value::as_str).map(str::to_string);
        let revision_id = input.get("revision_id").and_then(Value::as_str).map(str::to_string);
        let job_id = input.get("job_id").and_then(Value::as_str).map(str::to_string);
        let limit = input.get("limit").and_then(Value::as_u64).unwrap_or(20).clamp(1, 200) as i64;
        if kind == "verify_erasure" {
            let item_id_opt = input.get("item_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            let eps: Vec<Uuid> = if let Some(eid) = item_id_opt {
                vec![eid]
            } else {
                let strs: Vec<String> = self.db().read(move |conn| {
                    let mut st = conn.prepare("SELECT episode_id FROM episodes WHERE space_id=?1 AND erased_at IS NOT NULL ORDER BY erased_at DESC LIMIT ?2")?;
                    let v = st.query_map(params![space_id.to_string(), limit.clamp(1, 100)], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
                    Ok(v)
                }).await?;
                strs.into_iter().filter_map(|s| Uuid::parse_str(&s).ok()).collect()
            };
            let mut records = Vec::new();
            for eid in eps {
                records.push(self.verify_episode_erasure_local(auth, space_id, eid).await?);
            }
            return Ok(json!({"kind": "verify_erasure", "records": records}));
        }
        let principal = auth.principal_id.clone();
        let scopes: Vec<String> = auth.scopes.iter().map(|s| s.as_str().to_string()).collect();
        let is_read_only_handle = self.db.read_only;

        self.db.read(move |conn| {
            let records: Vec<Value> = match kind.as_str() {
                "adjudications" => crate::adjudication::list_adjudications_local(conn, space_id, item_id.as_deref(), limit)?,
                "entity_merges" => crate::entity_merge::list_entity_merges_local(conn, space_id, item_id.as_deref(), limit)?,
                "entity_merge_candidates" => crate::entity_merge::compute_entity_merge_candidates_local(conn, space_id, limit)?,
                "why_recalled" => {
                    let row: Option<(String, String)> = match &pack_id {
                        Some(p) => conn.query_row("SELECT pack_id, trace_json FROM retrieval_traces WHERE space_id=?1 AND pack_id=?2", params![space_id.to_string(), p], |r| Ok((r.get(0)?, r.get(1)?))).ok(),
                        None => conn.query_row("SELECT pack_id, trace_json FROM retrieval_traces WHERE space_id=?1 ORDER BY created_at DESC LIMIT 1", params![space_id.to_string()], |r| Ok((r.get(0)?, r.get(1)?))).ok(),
                    };
                    match row {
                        Some((pid_s, tj_s)) => {
                            let trace: Value = serde_json::from_str(&tj_s).unwrap_or_else(|_| json!({"items": []}));
                            vec![json!({"pack_id": pid_s, "trace": trace})]
                        }
                        None => vec![],
                    }
                }
                "provenance" => {
                    let target = revision_id.clone().or_else(|| item_id.clone());
                    type ProvRevTuple = (String, String, String, String, String, f64, String, String, String);
                    let rev_row: Option<ProvRevTuple> = match target {
                        Some(t) => conn.query_row(
                            "SELECT revision_id, assertion_id, subject_entity_id, predicate_id, COALESCE(object_value_json,''), confidence, initial_status, valid_from, created_at FROM assertion_revisions WHERE space_id=?1 AND (revision_id=?2 OR assertion_id=?2) ORDER BY created_at DESC LIMIT 1",
                            params![space_id.to_string(), t],
                            |r| -> rusqlite::Result<ProvRevTuple> { Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)) },
                        ).ok(),
                        None => None,
                    };
                    match rev_row {
                        Some((rid_s, aid_s, subj_s, pred, ov_s, conf, st, vf, ca)) => {
                            let mut ev_list = Vec::new();
                            let mut stmt = conn.prepare("SELECT e.episode_id, e.content_json, e.erased_at, e.created_at, e.actor_id, el.span_start, el.span_end, el.quote_sha256 FROM evidence_links el JOIN episodes e ON e.episode_id=el.episode_id WHERE el.revision_id=?1")?;
                            let rows = stmt.query_map(params![rid_s], |r| Ok((
                                r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?,
                                r.get::<_, Option<i64>>(5)?, r.get::<_, Option<i64>>(6)?, r.get::<_, Option<String>>(7)?,
                            )))?;
                            for r in rows.flatten() {
                                let erased = r.2.is_some();
                                let mut ev = json!({
                                    "episode_id": r.0, "erased": erased, "created_at": r.3, "actor_id": r.4,
                                    "span_start": r.5, "span_end": r.6, "quote_sha256": r.7,
                                });
                                if !erased {
                                    if let Some(raw) = r.1.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).and_then(|v| v.get("inline_text").and_then(Value::as_str).map(str::to_string)) {
                                        ev["text"] = json!(raw);
                                    }
                                }
                                ev_list.push(ev);
                            }
                            vec![json!({
                                "revision_id": rid_s, "assertion_id": aid_s, "subject_entity_id": subj_s, "predicate_id": pred,
                                "object_value": serde_json::from_str::<Value>(&ov_s).unwrap_or(Value::Null),
                                "confidence": conf, "initial_status": st, "valid_from": vf, "created_at": ca, "evidence": ev_list,
                            })]
                        }
                        None => vec![],
                    }
                }
                "history" => {
                    let mut stmt = conn.prepare("SELECT commit_id, branch_id, local_seq, space_seq, parent_commit_id, author_principal_id, reason, committed_at FROM space_commits WHERE space_id=?1 ORDER BY space_seq DESC LIMIT ?2")?;
                    let rows = stmt.query_map(params![space_id.to_string(), limit], |r| Ok(json!({
                        "commit_id": r.get::<_, String>(0)?, "branch_id": r.get::<_, String>(1)?, "local_seq": r.get::<_, i64>(2)?,
                        "space_seq": r.get::<_, i64>(3)?, "parent_commit_id": r.get::<_, Option<String>>(4)?,
                        "author_principal_id": r.get::<_, String>(5)?, "reason": r.get::<_, String>(6)?, "committed_at": r.get::<_, String>(7)?,
                    })))?;
                    rows.flatten().collect()
                }
                "revisions" => {
                    let mut stmt = conn.prepare(
                        "SELECT revision_id, assertion_id, predicate_id, object_entity_id, object_value_json, epistemic_origin, initial_status, confidence, created_at FROM assertion_revisions \
                         WHERE space_id=?1 AND (?2 IS NULL OR assertion_id=?2 OR revision_id=?2) ORDER BY created_at DESC LIMIT ?3",
                    )?;
                    let filter_s = item_id.clone().or_else(|| revision_id.clone());
                    let rows = stmt.query_map(params![space_id.to_string(), filter_s, limit], |r| {
                        let ov_s: Option<String> = r.get(4)?;
                        Ok(json!({
                            "revision_id": r.get::<_, String>(0)?, "assertion_id": r.get::<_, String>(1)?, "predicate_id": r.get::<_, String>(2)?,
                            "object_entity_id": r.get::<_, Option<String>>(3)?,
                            "object_value": ov_s.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null),
                            "epistemic_origin": r.get::<_, String>(5)?, "status": r.get::<_, String>(6)?,
                            "confidence": r.get::<_, f64>(7)?, "created_at": r.get::<_, String>(8)?,
                        }))
                    })?;
                    rows.flatten().collect()
                }
                "job" => {
                    let mut stmt = conn.prepare("SELECT job_id, kind, status, attempt, max_attempts, updated_at FROM jobs WHERE space_id=?1 AND (?2 IS NULL OR job_id=?2) ORDER BY created_at DESC LIMIT ?3")?;
                    let rows = stmt.query_map(params![space_id.to_string(), job_id, limit], |r| Ok(json!({
                        "job_id": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?, "status": r.get::<_, String>(2)?,
                        "attempt": r.get::<_, i64>(3)?, "max_attempts": r.get::<_, i64>(4)?, "updated_at": r.get::<_, String>(5)?,
                    })))?;
                    rows.flatten().collect()
                }
                "effective_access" => {
                    vec![json!({"principal_id": principal, "scopes": scopes, "space_id": space_id.to_string(), "read_only": is_read_only_handle})]
                }
                "rollback_impact" => {
                    let cnt: i64 = conn.query_row("SELECT COUNT(*) FROM space_commits WHERE space_id=?1", params![space_id.to_string()], |r| r.get(0))?;
                    vec![json!({"space_id": space_id.to_string(), "commits": cnt, "strategy": "compensating_events_only"})]
                }
                other => return Err(PersonalError::invalid_params(format!("unsupported inspect kind '{other}'"))),
            };
            Ok(json!({"kind": kind, "records": records}))
        }).await
    }
}

fn uuid_hex_simple() -> String {
    Uuid::new_v4().simple().to_string()
}

fn trust_tier_for_source(source_kind: &str) -> &'static str {
    match source_kind {
        "user_direct" => "owner_verified",
        "tool_verified" => "verified_tool",
        "system_of_record" => "authoritative_system",
        "assistant_inferred" => "trusted_first_party",
        "peer_agent" => "peer_agent",
        "web_untrusted" => "external_untrusted",
        "external_doc" => "external_untrusted",
        _ => "trusted_first_party",
    }
}

async fn build_embedder_from_meta(db: &DbHandle) -> LocalResult<Arc<dyn LocalEmbedder>> {
    let prof_s = db.read(|conn| meta_get(conn, "embedding_profile_json")).await?;
    let prof = prof_s.and_then(|s| serde_json::from_str::<memtrace_core::embed::EmbeddingProfile>(&s).ok());
    if let Some(p) = prof {
        if p.provider == "openai-compatible" {
            let base_url = db.read(|conn| meta_get(conn, "embedding_base_url")).await?.unwrap_or_else(|| "http://127.0.0.1:11434".into());
            let api_key = db.read(|conn| meta_get(conn, "embedding_api_key")).await?;
            let emb = OpenAiHttpEmbedder::new(&base_url, api_key, &p.model_name, &p.model_revision_digest, p.dim, &p.model_profile_id)?;
            return Ok(Arc::new(emb));
        }
    }
    Ok(Arc::new(OfflineHashEmbedder::default()))
}

fn active_embedder_profile(conn: &Connection) -> memtrace_core::embed::EmbeddingProfile {
    meta_get(conn, "embedding_profile_json").ok().flatten()
        .and_then(|s| serde_json::from_str::<memtrace_core::embed::EmbeddingProfile>(&s).ok())
        .unwrap_or_else(memtrace_core::embed::EmbeddingProfile::local_default)
}

fn insert_local_vector_if_sync(conn: &Connection, space_id: Uuid, item_kind: &str, item_id: &str, text: &str) -> LocalResult<()> {
    let prof = active_embedder_profile(conn);
    if prof.provider == "local-deterministic" {
        let v = memtrace_core::embed_hash::embed_feature_hash(&[text.to_string()], prof.dim as usize).into_iter().next().unwrap_or_default();
        let blob = floats_to_le_blob(&v);
        let now = now_micros();
        let h = sha_tag(text.as_bytes());
        conn.execute(
            "INSERT INTO embeddings(item_kind, item_id, model_profile_id, model_fingerprint, dim, vector_le_f32, source_text_sha256, updated_at) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8) \
             ON CONFLICT(item_kind, item_id, model_profile_id) DO UPDATE SET vector_le_f32=excluded.vector_le_f32, model_fingerprint=excluded.model_fingerprint, updated_at=excluded.updated_at",
            params![item_kind, item_id, prof.model_profile_id, prof.fingerprint_sha256, prof.dim as i64, blob, h, now],
        )?;
        Ok(())
    } else {
        let _ = crate::jobs::enqueue_embed_job(conn, space_id, item_kind, item_id, &prof.model_profile_id, text)?;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_episode_simple(
    conn: &Connection, space_id: Uuid, actor: &str, experiencer: &str, source_kind: &str, trust_tier: &str,
    ref_time: &str, text: &str, ep_id: Uuid, commit_id: Uuid, local_seq: i64, now: &str,
) -> LocalResult<()> {
    conn.execute(
        "INSERT INTO episodes(episode_id, space_id, session_id, actor_id, experiencer_id, subject_ids_json, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, time_precision, content_json, content_sha256, sensitivity, legal_hold, commit_id, local_seq, created_at) \
         VALUES(?1,?2,NULL,?3,?4,'[]',?5,?6,'actual','positive',?7,?8,'instant',?9,?10,'none',0,?11,?12,?13)",
        params![ep_id.to_string(), space_id.to_string(), actor, experiencer, source_kind, trust_tier, ref_time, ref_time, json!({"inline_text": text}).to_string(), sha_tag(text.as_bytes()), commit_id.to_string(), local_seq, now],
    )?;
    Ok(())
}

fn value_short_text(ov: &Option<Value>) -> String {
    match ov {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

pub(crate) fn fact_text_repr(pred: &str, oe: Option<Uuid>, ov: &Option<Value>, conn: &Connection, space_id: Uuid) -> String {
    let obj_s = if let Some(u) = oe {
        conn.query_row("SELECT canonical_name FROM entities WHERE space_id=?1 AND entity_id=?2", params![space_id.to_string(), u.to_string()], |r| r.get::<_, String>(0))
            .unwrap_or_else(|_| u.to_string())
    } else {
        value_short_text(ov)
    };
    format!("{pred} {obj_s}")
}

fn parse_interval_opt(v: Option<&Value>) -> LocalResult<Option<(String, Option<String>)>> {
    let Some(iv) = v.filter(|x| x.is_object()) else { return Ok(None) };
    let f = match iv.get("from").and_then(Value::as_str) {
        Some(s) => to_micros_str(parse_dt(s)?),
        None => now_micros(),
    };
    let t = match iv.get("to").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Some(s) => Some(to_micros_str(parse_dt(s)?)),
        None => None,
    };
    Ok(Some((f, t)))
}

type FactSpecTuple = (Uuid, String, Option<Uuid>, Option<Value>, f64, String, Option<String>, bool);

fn parse_fact_spec(fact_obj: &Option<Value>, content: &str, self_entity: Uuid, reference_time: &str) -> LocalResult<FactSpecTuple> {
    if let Some(f) = fact_obj.as_ref().filter(|v| v.is_object()) {
        let subj = f.get("subject_entity_id").and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(|| PersonalError::invalid_params("fact.subject_entity_id must be a uuid"))?;
        let pred = f.get("predicate_id").and_then(Value::as_str)
            .ok_or_else(|| PersonalError::invalid_params("fact.predicate_id is required"))?
            .to_string();
        let oe = f.get("object_entity_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        let ov = match f.get("object_value") {
            Some(v) if !v.is_null() => Some(v.clone()),
            _ => if oe.is_some() { None } else { Some(Value::String(content.to_string())) },
        };
        let conf = f.get("confidence").and_then(Value::as_f64).unwrap_or(0.9).clamp(0.0, 1.0);
        let (vf, vt) = parse_interval_opt(f.get("valid_during"))?.unwrap_or((reference_time.to_string(), None));
        let explicit_corr = f.get("expected_revision_id").and_then(Value::as_str).is_some();
        return Ok((subj, pred, oe, ov, conf, vf, vt, explicit_corr));
    }
    Ok((self_entity, "user_statement".to_string(), None, Some(Value::String(content.to_string())), 0.85, reference_time.to_string(), None, false))
}

fn ensure_predicate_registered(conn: &Connection, space_id: Uuid, predicate_id: &str, is_entity_obj: bool) -> LocalResult<()> {
    if !predicate_id.chars().next().map(|c| c.is_ascii_lowercase()).unwrap_or(false)
        || !predicate_id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        || !(2..=64).contains(&predicate_id.chars().count())
    {
        return Err(PersonalError::invalid_params(format!("invalid predicate_id '{predicate_id}'")));
    }
    let exists: i64 = conn.query_row("SELECT COUNT(*) FROM predicate_defs WHERE space_id=?1 AND predicate_id=?2", params![space_id.to_string(), predicate_id], |r| r.get(0))?;
    if exists == 0 {
        let vt = if is_entity_obj { "entity" } else { "string" };
        conn.execute(
            "INSERT INTO predicate_defs(space_id, predicate_id, value_type, cardinality, temporal_kind, conflict_scope_dims_json, authority_policy, mutually_exclusive_with_json, pii_class, ontology_version) \
             VALUES(?1,?2,?3,'many','state','[]','prefer_subject_statement','[]','none','1')",
            params![space_id.to_string(), predicate_id, vt],
        )?;
    }
    Ok(())
}

fn slugify_rule_name(content: &str) -> String {
    let mut s: String = content.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    let trimmed = s.trim_matches('-').chars().take(40).collect::<String>();
    let clean = trimmed.trim_matches('-').to_string();
    if clean.is_empty() || clean.chars().count() < 2 {
        format!("rule-{}", &uuid_hex_simple()[..12])
    } else {
        format!("{}-{}", clean, &uuid_hex_simple()[..10]).chars().take(64).collect()
    }
}

fn tool_manifest_from_value(v: Option<&Value>) -> Option<Vec<ToolInfo>> {
    let arr = v.and_then(Value::as_array)?;
    Some(arr.iter().filter_map(|t| {
        Some(ToolInfo {
            name: t.get("name")?.as_str()?.to_string(),
            capabilities: t.get("capabilities").and_then(Value::as_array).map(|c| c.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
            input_schema: t.get("input_schema").cloned(),
            operation: t.get("operation").and_then(Value::as_str).map(str::to_string),
        })
    }).collect())
}

fn build_binding_report_entry(space_id: Uuid, pv: &Value, tool_manifest: Option<&[ToolInfo]>, include_content: bool) -> (Value, Vec<Value>) {
    let pvid = Uuid::parse_str(pv.get("procedure_version_id").and_then(Value::as_str).unwrap_or("")).unwrap_or_else(|_| Uuid::nil());
    let st = pv.get("status").and_then(Value::as_str).unwrap_or("");
    let wf = pv.get("workflow").filter(|w| !w.is_null());
    let summary = if let Some(w) = wf {
        check_workflow_binding(w, tool_manifest, false)
    } else {
        check_workflow_binding(&json!({"steps": [], "required_capabilities": []}), tool_manifest, false)
    };
    let binding_status_str = summary.status.as_str().to_string();
    let mapped: Vec<Value> = summary.mapped_tools.iter().map(|(c, t)| json!({"capability": c, "tool_name": t})).collect();
    let mut notes = summary.notes.clone();
    if st != "active" {
        notes.push(format!("procedure status is {st}, not active; not injected into active policy context"));
    }
    for sb in &summary.steps {
        if !sb.enabled {
            notes.push(format!("step {} ({}) disabled: {}", sb.step_id, sb.capability, sb.note));
        }
    }
    let report = json!({
        "procedure_version_id": pvid.to_string(),
        "status": binding_status_str,
        "mapped_tools": mapped,
        "missing_capabilities": summary.missing_capabilities,
        "notes": notes,
    });
    let mut items = Vec::new();
    if include_content || (st == "active" && summary.status == memtrace_core::types::BindingStatus::Compatible) {
        let mut item = procedure_to_item(space_id, pv, Some(&binding_status_str));
        if !include_content && !summary.mapped_tools.is_empty() {
            item["text"] = json!(pv.get("display_description").and_then(Value::as_str).unwrap_or(""));
        }
        items.push(item);
    }
    (report, items)
}

fn list_conflict_rows(conn: &Connection, space_id: Uuid, conflict_id: Option<&str>) -> LocalResult<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT conflict_id, status, policy_reason_code, subject_entity_id, predicate_id, created_at, resolution_note FROM conflict_sets \
         WHERE space_id=?1 AND (?2 IS NULL OR conflict_id=?2) ORDER BY created_at DESC LIMIT 100",
    )?;
    let base: Vec<Value> = stmt.query_map(params![space_id.to_string(), conflict_id], |r| Ok(json!({
        "conflict_id": r.get::<_, String>(0)?, "status": r.get::<_, String>(1)?, "policy_reason_code": r.get::<_, String>(2)?,
        "subject_entity_id": r.get::<_, Option<String>>(3)?, "predicate_id": r.get::<_, Option<String>>(4)?,
        "created_at": r.get::<_, String>(5)?, "resolution_note": r.get::<_, Option<String>>(6)?,
    })))?.flatten().collect();
    let mut out = Vec::new();
    for mut c in base {
        let cid_s = c["conflict_id"].as_str().unwrap_or("").to_string();
        let mut stmt = conn.prepare(
            "SELECT cm.revision_id, cm.stance, ar.object_value_json, ar.object_entity_id FROM conflict_members cm \
             JOIN assertion_revisions ar ON ar.revision_id=cm.revision_id WHERE cm.space_id=?1 AND cm.conflict_id=?2 ORDER BY cm.stance DESC, cm.revision_id",
        )?;
        let members: Vec<Value> = stmt.query_map(params![space_id.to_string(), cid_s], |r| {
            let ov: Option<String> = r.get(2)?;
            Ok(json!({
                "revision_id": r.get::<_, String>(0)?, "stance": r.get::<_, String>(1)?,
                "object_value": ov.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null),
                "object_entity_id": r.get::<_, Option<String>>(3)?,
            }))
        })?.flatten().collect();
        c["members"] = json!(members);
        let st_for_h = c["status"].as_str().unwrap_or("").to_string();
        let ish = crate::adjudication::conflict_state_hash_local(conn, space_id, &cid_s, &st_for_h)?;
        c["input_state_hash"] = json!(ish);
        out.push(c);
    }
    Ok(out)
}

fn current_fact_revision_map(conn: &Connection, space_id: Uuid, branch_id: Uuid) -> LocalResult<BTreeMap<Uuid, Uuid>> {
    let head: i64 = conn.query_row("SELECT head_local_seq FROM branches WHERE branch_id=?1", params![branch_id.to_string()], |r| r.get(0))?;
    let now = now_micros();
    let rows = load_valid_facts_for_space_pub(conn, space_id, branch_id, head, &now)?;
    Ok(rows)
}

fn load_valid_facts_for_space_pub(conn: &Connection, space_id: Uuid, branch_id: Uuid, head: i64, _now: &str) -> LocalResult<BTreeMap<Uuid, Uuid>> {
    let mut stmt = conn.prepare(
        "SELECT bae.assertion_id, bae.revision_id FROM branch_assertion_events bae \
         JOIN (SELECT assertion_id, MAX(event_seq) AS mx FROM branch_assertion_events WHERE space_id=?1 AND branch_id=?2 AND event_seq<=?3 GROUP BY assertion_id) m \
         ON m.assertion_id=bae.assertion_id AND m.mx=bae.event_seq \
         WHERE bae.space_id=?1 AND bae.branch_id=?2 AND bae.state IN ('active','corroborated','contested') AND bae.revision_id IS NOT NULL",
    )?;
    let mut out = BTreeMap::new();
    let rows = stmt.query_map(params![space_id.to_string(), branch_id.to_string(), head.max(1)], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for r in rows.flatten() {
        if let (Ok(a), Ok(rv)) = (Uuid::parse_str(&r.0), Uuid::parse_str(&r.1)) {
            out.insert(a, rv);
        }
    }
    Ok(out)
}

fn compute_branch_diff(conn: &Connection, space_id: Uuid, branch_id: Uuid, target_branch: Uuid, default_head: i64) -> LocalResult<Value> {
    let _ = default_head;
    let src = current_fact_revision_map(conn, space_id, branch_id)?;
    let dst = current_fact_revision_map(conn, space_id, target_branch)?;
    let mut added = 0i64;
    let mut modified = 0i64;
    let mut removed = 0i64;
    for (aid, srid) in &src {
        match dst.get(aid) {
            None => added += 1,
            Some(drid) if drid != srid => modified += 1,
            _ => {}
        }
    }
    for aid in dst.keys() {
        if !src.contains_key(aid) {
            removed += 1;
        }
    }
    Ok(json!({"added": added, "modified": modified, "removed": removed, "conflict_count": 0}))
}

#[cfg(test)]
mod rule_name_uniqueness_tests {
    use super::*;

    #[test]
    fn slugify_rule_name_unique_for_cjk_and_long_shared_prefixes() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..300 {
            let n1 = slugify_rule_name("周报在周五下午四点前发送草稿");
            assert!(seen.insert(n1), "pure CJK rule names must never collide");
        }
        let shared = "a".repeat(60);
        for _ in 0..300 {
            let n2 = slugify_rule_name(&shared);
            assert!(seen.insert(n2), "long shared-prefix rule names must never collide");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn consecutive_pure_chinese_rules_and_auto_forks_succeed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
        let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
        for text in ["发布前必须检查星桥网关监控大盘并通知值班人", "周报在周五下午四点前发送草稿", "候选技能规则不自动激活测试"] {
            engine.execute_tool(&auth, "memtrace_remember", &json!({"kind": "rule", "content": text})).await.unwrap();
        }
        for _ in 0..3 {
            engine.execute_tool(&auth, "memtrace_branch", &json!({"action": "fork", "space_id": engine.default_space_id().to_string()})).await.unwrap();
        }
        let (rules, branches): (i64, i64) = engine.db().read(|conn| -> LocalResult<(i64, i64)> {
            let r: i64 = conn.query_row("SELECT COUNT(*) FROM procedure_versions WHERE kind='rule'", [], |r| r.get(0))?;
            let b: i64 = conn.query_row("SELECT COUNT(*) FROM branches", [], |r| r.get(0))?;
            Ok((r, b))
        }).await.unwrap();
        assert_eq!(rules, 3);
        assert!(branches >= 4, "1 default branch + 3 auto-named forks: got {branches}");
        engine.db().barrier().await.unwrap();
    }
}
