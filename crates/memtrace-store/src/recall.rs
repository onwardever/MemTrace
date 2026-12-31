use std::collections::{BTreeMap, HashMap, HashSet};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::context_pack::{assemble_context_pack, fuse_rrf_weighted, group_candidates_for_pack, ContextCandidate, ContextPackInput};
use memtrace_core::policy::{escape_boundary_markers, procedure_context_decision, render_identity_result};
use memtrace_core::types::ScopeName;
use memtrace_core::workflow::{check_workflow_binding, ToolInfo};

use crate::authz::AuthContext;
use crate::embed::vec_to_literal;
use crate::engine::Engine;
use crate::error::{StoreError, SResult};
use crate::fact_view::{query_visible_facts_by_ids, query_visible_facts_limited, FactView};
use crate::search_text::to_index_terms;

#[derive(Debug, Clone)]
pub struct EpisodeView {
    pub episode_id: Uuid,
    pub space_id: Uuid,
    pub text: String,
    pub trust_tier: String,
    pub modality: String,
    pub polarity: String,
    pub experiencer_id: String,
    pub occurred_from: DateTime<Utc>,
    pub occurred_to: Option<DateTime<Utc>>,
}

type Candidate = ContextCandidate;

struct ProcRow {
    version_id: Uuid,
    value: Value,
}

async fn fetch_space_proc_rows(conn: &mut PgConnection, space_id: Uuid) -> SResult<Vec<ProcRow>> {
    let rows = sqlx::query(
        "SELECT pv.procedure_version_id, to_jsonb(pv.*) AS j
         FROM procedure_versions pv
         WHERE pv.space_id=$1
           AND pv.version_seq = (SELECT MAX(v2.version_seq) FROM procedure_versions v2 WHERE v2.space_id=pv.space_id AND v2.procedure_id=pv.procedure_id)",
    )
    .bind(space_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(ProcRow { version_id: r.try_get("procedure_version_id")?, value: r.try_get("j")? });
    }
    Ok(out)
}

fn tool_manifest_from_json(v: Option<&Value>) -> Option<Vec<ToolInfo>> {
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

async fn fetch_episodes_by_ids(conn: &mut PgConnection, space_id: Uuid, branch_id: Uuid, local_seq: i64, ids: &[Uuid]) -> SResult<Vec<EpisodeView>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT episode_id, space_id, content->>'inline_text' AS text, trust_tier, modality, polarity, experiencer_id, occurred_from, occurred_to
         FROM episodes WHERE space_id=$1 AND episode_id = ANY($2) AND erased_at IS NULL
           AND episode_id IN (SELECT * FROM memtrace_visible_episode_ids($1, $3, $4))",
    )
    .bind(space_id)
    .bind(ids)
    .bind(branch_id)
    .bind(local_seq)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let text: Option<String> = r.try_get("text")?;
        out.push(EpisodeView {
            episode_id: r.try_get("episode_id")?,
            space_id: r.try_get("space_id")?,
            text: text.unwrap_or_default(),
            trust_tier: r.try_get("trust_tier")?,
            modality: r.try_get("modality")?,
            polarity: r.try_get("polarity")?,
            experiencer_id: r.try_get("experiencer_id")?,
            occurred_from: r.try_get("occurred_from")?,
            occurred_to: r.try_get("occurred_to")?,
        });
    }
    Ok(out)
}

impl Engine {
    pub async fn recall_candidates(&self, auth: &AuthContext, input: &Value, mount_narrow: Option<std::collections::HashSet<ScopeName>>) -> SResult<(Vec<CandidateView>, Vec<Value>, Vec<String>)> {
        let query = input.get("query").and_then(Value::as_str).unwrap_or("").to_string();
        let include_disputed = input.get("include_disputed").and_then(Value::as_bool).unwrap_or(false);
        let top_k = input.get("top_k").and_then(Value::as_u64).unwrap_or(20).clamp(1, 200) as usize;
        let consistency = input.get("consistency").and_then(Value::as_str).unwrap_or("session_causal").to_string();
        let mut causal_floor: std::collections::HashMap<Uuid, i64> = std::collections::HashMap::new();
        if let Some(ctok) = input.get("causal_token").and_then(Value::as_str) {
            if let Ok(raw) = URL_SAFE_NO_PAD.decode(ctok.as_bytes()) {
                if let Ok(tv) = serde_json::from_slice::<Value>(&raw) {
                    for sn in tv.get("snapshots").and_then(Value::as_array).into_iter().flatten() {
                        if let (Some(sid_s), Some(ls)) = (sn.get("space_id").and_then(Value::as_str), sn.get("local_seq").and_then(Value::as_i64)) {
                            if let Ok(sid_u) = Uuid::parse_str(sid_s) {
                                let e = causal_floor.entry(sid_u).or_insert(0);
                                *e = (*e).max(ls);
                            }
                        }
                    }
                }
            }
        }
        let memory_types: HashSet<String> = input.get("memory_types").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_else(|| ["episodic", "semantic", "procedural", "context_block", "observation", "profile_page"].iter().map(|s| s.to_string()).collect());
        let predicates: Vec<String> = input.get("predicates").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
        let subject_ids: Vec<Uuid> = input.get("subject_entity_ids").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).filter_map(|s| Uuid::parse_str(s).ok()).collect()).unwrap_or_default();
        let enabled_channels: Option<HashSet<String>> = input.get("channels").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect());
        let want_bm25 = enabled_channels.as_ref().map(|s| s.contains("bm25")).unwrap_or(true);
        let want_dense = enabled_channels.as_ref().map(|s| s.contains("dense")).unwrap_or(true);
        let want_time = enabled_channels.as_ref().map(|s| s.contains("time")).unwrap_or(true);
        let want_graph = enabled_channels.as_ref().map(|s| s.contains("graph")).unwrap_or(true);
        let (include_expired, max_sens_rank_req, access_reinforcement) = crate::memory_policy::policy_input_params(input).map_err(StoreError::invalid_params)?;
        let mut max_sens_rank = max_sens_rank_req;

        let as_of = input.get("as_of");
        let valid_at_explicit = as_of.and_then(|a| a.get("valid_at")).and_then(Value::as_str);
        let known_at_str = as_of.and_then(|a| a.get("known_at")).and_then(Value::as_str);
        let known_at = known_at_str.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));

        let (pairs, profile_mount_scopes, warnings) = self.resolve_mount_target(auth, input, false).await?;
        let narrowed = match (mount_narrow, profile_mount_scopes) {
            (Some(a), Some(b)) => Some(a.intersection(&b).copied().collect()),
            (Some(a), None) => Some(a),
            (None, b) => b,
        };

        // Snapshot/commit pin support for mount_id and MountProfile URL (per branch watermark).
        let mut snapshot_pin: Option<Uuid> = None;
        let mut profile_commit_pins: HashMap<(Uuid, Uuid), Uuid> = HashMap::new();
        let mut identity_policy = "provenance_preserve".to_string();
        if let Some(mid) = input.get("mount_id").and_then(Value::as_str) {
            let (found, m) = self.load_mount_row(auth, mid).await?;
            if found && m.get("mode").and_then(Value::as_str) == Some("snapshot") {
                snapshot_pin = m.get("pinned_commit_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
            }
            if found {
                if let Some(mprof_id) = m.get("profile_id").and_then(Value::as_str).filter(|s| s.starts_with("mprof_")) {
                    if let Ok(Some(p)) = self.load_mount_profile_row(auth, mprof_id).await {
                        if let Some(ms) = p["spec"].get("max_sensitivity").and_then(Value::as_str) {
                            max_sens_rank = memtrace_core::memory_policy::stricter_rank(max_sens_rank, Some(memtrace_core::memory_policy::sensitivity_rank_str(ms)));
                        }
                    }
                }
            }
        }
        if let Some(mp) = input.get("mount_profile_id").and_then(Value::as_str) {
            if let Some(prof) = self.load_mount_profile_row(auth, mp).await? {
                if let Some(ip) = prof["spec"].get("identity_policy").and_then(Value::as_str) {
                    identity_policy = ip.to_string();
                }
                if let Some(ms) = prof["spec"].get("max_sensitivity").and_then(Value::as_str) {
                    max_sens_rank = memtrace_core::memory_policy::stricter_rank(max_sens_rank, Some(memtrace_core::memory_policy::sensitivity_rank_str(ms)));
                }
                for entry in prof["spec"]["spaces"].as_array().into_iter().flatten() {
                    let sid_u = entry.get("space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                    let bid_u = entry.get("branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                    let cid_u = entry.get("commit_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                    if let (Some(su), Some(bu), Some(cu)) = (sid_u, bid_u, cid_u) {
                        profile_commit_pins.insert((su, bu), cu);
                    }
                }
            }
        }
        if input.get("persona_transfer").and_then(Value::as_bool) == Some(true) {
            identity_policy = "persona_transfer".into();
        }
        if identity_policy == "persona_transfer" && !auth.persona_transfer_authorized {
            return Err(StoreError::business("POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED", "persona_transfer requested without explicit authorization"));
        }

        let q_vec = if want_dense {
            self.embedder.embed(std::slice::from_ref(&query)).await?.into_iter().next()
        } else {
            None
        };
        let emb_prof_id = self.embedder.profile().model_profile_id;
        let q_terms = to_index_terms(&query);
        let q_tokens: HashSet<String> = q_terms.split_whitespace().map(str::to_string).collect();

        let mut all_candidates: Vec<Candidate> = Vec::new();
        let mut snapshots = Vec::new();

        for (sid, bid) in &pairs {
            let sid = *sid;
            let bid = *bid;
            let _route_info = self.store.resolve_space_routing(sid, &consistency).await?;
            let pair_pin = snapshot_pin.or_else(|| profile_commit_pins.get(&(sid, bid)).copied());
            let (local_seq, head_commit) = self.effective_local_seq_for_branch(auth, sid, bid, pair_pin, known_at).await?;
            if let Some(&floor) = causal_floor.get(&sid) {
                if local_seq < floor {
                    return Err(StoreError {
                        code: "MTX-CAUSAL-LAG".into(),
                        message: format!("replica/read snapshot local_seq {local_seq} below required causal watermark {floor}"),
                        retryable: true,
                        is_protocol: false,
                        latest: Some(json!({"observed_local_seq": local_seq, "required_local_seq": floor})),
                    });
                }
            }
            snapshots.push(json!({"space_id": sid, "branch_id": bid, "commit_id": head_commit, "local_seq": local_seq}));

            let valid_at = valid_at_explicit
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(Utc::now);

            let mut eff_auth = auth.clone();
            if let Some(ms) = &narrowed {
                eff_auth = eff_auth.narrow_with_mount_scopes(ms);
            }
            let space_scopes = self.resolve_space_scopes(&eff_auth, sid).await?;

            let snapshot_local = local_seq;
            let q_vec_c = q_vec.clone();
            let emb_prof_id = emb_prof_id.clone();
            let q_terms_c = q_terms.clone();
            let hnsw_ef_c = self.config.hnsw_ef_search.clamp(32, 2000);
            let preds_c = predicates.clone();
            let subj_c = subject_ids.clone();
            let mem_types_c = memory_types.clone();
            let query_c = query.clone();
            let session_c = input.get("session_id").and_then(Value::as_str).map(str::to_string);
            let tool_manifest_c = tool_manifest_from_json(input.get("tool_manifest"));
            let want_bm25_c = want_bm25;
            let want_time_c = want_time;
            let want_graph_c = want_graph;

            let mut batch: Vec<Candidate> = self.store.run_space_tx(sid, auth, |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    let mut candidates: Vec<Candidate> = Vec::new();

                    // 1. Semantic visible facts (bounded prefetch pool; out-of-pool channel hits hydrated below).
                    let pool_limit = self.config.recall_candidate_pool_limit.clamp(1, 200_000);
                    let facts: Vec<FactView> = if mem_types_c.contains("semantic") {
                        query_visible_facts_limited(&mut *conn, sid, bid, snapshot_local, valid_at, include_disputed, &preds_c, &subj_c, pool_limit).await?
                    } else {
                        Vec::new()
                    };
                    let mut facts_by_id: HashMap<Uuid, FactView> = facts.into_iter().map(|f| (f.revision_id, f)).collect();

                    // 2. BM25 lexical channel on search_documents.
                    let mut bm25_fact_rank: HashMap<Uuid, i64> = HashMap::new();
                    let mut bm25_ep_rank: HashMap<Uuid, i64> = HashMap::new();
                    let mut bm25_proc_rank: HashMap<Uuid, i64> = HashMap::new();
                    let mut bm25_block_rank: HashMap<Uuid, i64> = HashMap::new();
                    if want_bm25_c && !q_terms_c.is_empty() {
                        let bm_rows = sqlx::query(
                            "SELECT item_kind, item_id, (body <@> to_bm25query($2, 'idx_search_documents_bm25')) AS bscore
                             FROM search_documents
                             WHERE space_id=$1
                             ORDER BY (body <@> to_bm25query($2, 'idx_search_documents_bm25')) ASC LIMIT $3",
                        )
                        .bind(sid)
                        .bind(&q_terms_c)
                        .bind((top_k * 6 + 80) as i64)
                        .fetch_all(&mut *conn)
                        .await?;
                        let mut bm_pos = 0i64;
                        for r in bm_rows {
                            let bscore: f64 = r.try_get("bscore")?;
                            if bscore >= 0.0 {
                                continue;
                            }
                            bm_pos += 1;
                            let kind: String = r.try_get("item_kind")?;
                            let id: Uuid = r.try_get("item_id")?;
                            let rank = bm_pos;
                            match kind.as_str() {
                                "assertion_revision" => {
                                    bm25_fact_rank.insert(id, rank);
                                }
                                "episode" => {
                                    bm25_ep_rank.insert(id, rank);
                                }
                                "procedure_version" => {
                                    bm25_proc_rank.insert(id, rank);
                                }
                                "entity" => {}
                                _ => {
                                    if bm25_block_rank.len() < 200 {
                                        let _ = bm25_block_rank.insert(id, rank);
                                    }
                                }
                            }
                        }
                        // Context block BM25 via content LIKE fallback (blocks indexed separately if needed).
                        let block_rows = sqlx::query("SELECT block_id FROM context_blocks WHERE space_id=$1 AND content ILIKE $2 AND (scope <> 'session' OR session_id = $3) LIMIT 50")
                            .bind(sid)
                            .bind(format!("%{}%", query_c.chars().take(32).collect::<String>().replace('%', "")))
                            .bind(&session_c)
                            .fetch_all(&mut *conn)
                            .await?;
                        for (i, r) in block_rows.into_iter().enumerate() {
                            bm25_block_rank.insert(r.try_get("block_id")?, (i + 1) as i64);
                        }
                    }

                    // 3. Dense vector channel via pgvector HNSW (<=> cosine distance).
                    let mut dense_fact_rank: HashMap<Uuid, i64> = HashMap::new();
                    let mut dense_ep_rank: HashMap<Uuid, i64> = HashMap::new();
                    if let Some(qv) = &q_vec_c {
                        let qlit = vec_to_literal(qv);
                        let vc_key = format!("{sid}:{emb_prof_id}");
                        let vec_cnt: i64 = if let Some(c) = self.vector_count_cache.get(&vc_key) {
                            c
                        } else {
                            let c: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embeddings_mp_default WHERE space_id=$1 AND model_profile_id=$2")
                                .bind(sid).bind(&emb_prof_id).fetch_one(&mut *conn).await?;
                            self.vector_count_cache.insert(vc_key, c);
                            c
                        };
                        let exact_small = self.config.small_space_exact_threshold > 0 && vec_cnt <= self.config.small_space_exact_threshold;
                        if exact_small {
                            // Design 7.2: small spaces use exact vector distance sort (bitmap B-tree space filter, no HNSW approximation).
                            sqlx::query("SET LOCAL enable_indexscan = off").execute(&mut *conn).await?;
                            sqlx::query("SET LOCAL enable_seqscan = off").execute(&mut *conn).await?;
                        } else {
                            sqlx::query("SELECT set_config('hnsw.iterative_scan', 'relaxed_order', true)").execute(&mut *conn).await?;
                            sqlx::query("SELECT set_config('hnsw.ef_search', $1, true)")
                                .bind(hnsw_ef_c.to_string())
                                .execute(&mut *conn)
                                .await?;
                            if self.config.partial_hnsw_build_enabled && self.config.max_partial_hnsw_indexes != 0 {
                                let pc_key = format!("{sid}:{emb_prof_id}");
                                if self.partial_hnsw_enqueue_cache.get(&pc_key).is_none() {
                                    let dedupe = format!("partial_hnsw:{sid}");
                                    let job_input = json!({"space_id": sid, "model_profile_id": emb_prof_id});
                                    let enq = sqlx::query("INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) VALUES (memtrace_ticket_tenant(), $1, $2, 'build_space_hnsw_partial', $3, $4, 3) ON CONFLICT DO NOTHING")
                                        .bind(sid)
                                        .bind(Uuid::now_v7())
                                        .bind(&dedupe)
                                        .bind(&job_input)
                                        .execute(&mut *conn)
                                        .await;
                                    if enq.is_ok() {
                                        self.partial_hnsw_enqueue_cache.insert(pc_key, true);
                                    }
                                }
                            }
                        }
                        let drows = sqlx::query(
                            "SELECT source_item_kind, source_item_id FROM embeddings_mp_default
                             WHERE space_id=$1 AND model_profile_id=$2 AND source_item_id IS NOT NULL
                             ORDER BY embedding <=> CAST($3 AS vector) ASC LIMIT $4",
                        )
                        .bind(sid)
                        .bind(&emb_prof_id)
                        .bind(&qlit)
                        .bind((top_k * 4 + 40) as i64)
                        .fetch_all(&mut *conn)
                        .await?;
                        if exact_small {
                            sqlx::query("SET LOCAL enable_indexscan = on").execute(&mut *conn).await?;
                            sqlx::query("SET LOCAL enable_seqscan = on").execute(&mut *conn).await?;
                        }
                        let mut dense_ep_ids = Vec::new();
                        for (i, r) in drows.into_iter().enumerate() {
                            let k: String = r.try_get("source_item_kind")?;
                            let id: Uuid = r.try_get("source_item_id")?;
                            if k == "assertion_revision" {
                                dense_fact_rank.entry(id).or_insert((i + 1) as i64);
                            } else if k == "episode" {
                                dense_ep_rank.insert(id, (i + 1) as i64);
                                dense_ep_ids.push(id);
                            }
                        }
                        let _ = dense_ep_ids;
                    }

                    // 4. Time/slot direct channel (explicit predicates or timeline keywords).
                    let mut time_fact_rank: HashMap<Uuid, i64> = HashMap::new();
                    if want_time_c && (!preds_c.is_empty() || query_c.contains("时间") || query_c.contains("什么时候") || query_c.to_lowercase().contains("when")) {
                        let mut tf: Vec<&FactView> = facts_by_id.values().collect();
                        tf.sort_by_key(|f| std::cmp::Reverse(f.valid_from));
                        for (i, f) in tf.into_iter().take(50).enumerate() {
                            time_fact_rank.insert(f.revision_id, (i + 1) as i64);
                        }
                    }

                    // 5. Graph neighborhood channel: match entities mentioned in query via name/alias, expand 1-2 hops.
                    let mut graph_fact_rank: HashMap<Uuid, i64> = HashMap::new();
                    if want_graph_c && mem_types_c.contains("semantic") {
                        let matched_ents = sqlx::query(
                            "SELECT DISTINCT m.entity_id FROM ( \
                                SELECT e.entity_id FROM entities e WHERE e.space_id=$1 AND e.merged_into_entity_id IS NULL AND char_length(e.canonical_name) >= 2 AND $2 ILIKE '%' || e.canonical_name || '%' \
                                UNION \
                                SELECT COALESCE(e.merged_into_entity_id, a.entity_id) AS entity_id FROM entity_aliases a JOIN entities e ON e.space_id=a.space_id AND e.entity_id=a.entity_id WHERE a.space_id=$1 AND char_length(a.normalized_alias) >= 2 AND $2 ILIKE '%' || a.normalized_alias || '%' \
                             ) m LIMIT 20",
                        )
                        .bind(sid)
                        .bind(&query_c)
                        .fetch_all(&mut *conn)
                        .await?;
                        let seed_ents: Vec<Uuid> = matched_ents.into_iter().map(|r| r.get::<Uuid, _>("entity_id")).collect();
                        if !seed_ents.is_empty() {
                            let mi_rows = sqlx::query("SELECT entity_id, merged_into_entity_id FROM entities WHERE space_id=$1 AND merged_into_entity_id IS NOT NULL LIMIT 50000")
                                .bind(sid).fetch_all(&mut *conn).await?;
                            let mut mi_map: HashMap<Uuid, Uuid> = HashMap::new();
                            for mr in mi_rows {
                                mi_map.insert(mr.get("entity_id"), mr.get("merged_into_entity_id"));
                            }
                            let mut child_map: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
                            for (c, p) in &mi_map {
                                child_map.entry(*p).or_default().push(*c);
                            }
                            let mut expanded: HashSet<Uuid> = HashSet::new();
                            let mut stack: Vec<Uuid> = seed_ents.into_iter().map(|mut u| {
                                let mut visited_u = HashSet::new();
                                visited_u.insert(u);
                                for _ in 0..8 {
                                    match mi_map.get(&u) {
                                        Some(nx) if visited_u.insert(*nx) => u = *nx,
                                        _ => break,
                                    }
                                }
                                u
                            }).collect();
                            while let Some(cur) = stack.pop() {
                                if !expanded.insert(cur) {
                                    continue;
                                }
                                if let Some(kids) = child_map.get(&cur) {
                                    for k in kids {
                                        if !expanded.contains(k) {
                                            stack.push(*k);
                                        }
                                    }
                                }
                            }
                            let mut init_frontier: Vec<Uuid> = expanded.into_iter().collect();
                            init_frontier.sort();
                            init_frontier.truncate(1000);
                            let mut visited_ents: HashSet<Uuid> = init_frontier.iter().copied().collect();
                            let mut frontier = init_frontier;
                            for hop in 1..=2 {
                                let rows = sqlx::query(
                                    "SELECT revision_id, subject_entity_id, object_entity_id FROM assertion_revisions WHERE space_id=$1 AND (subject_entity_id = ANY($2) OR object_entity_id = ANY($2)) ORDER BY revision_id LIMIT 400",
                                )
                                .bind(sid)
                                .bind(&frontier)
                                .fetch_all(&mut *conn)
                                .await?;
                                let mut next_frontier = Vec::new();
                                for r in rows {
                                    let rid: Uuid = r.try_get("revision_id")?;
                                    let glen = graph_fact_rank.len();
                                    graph_fact_rank.entry(rid).or_insert((hop * 50 + glen) as i64);
                                    let s_ent: Uuid = r.try_get("subject_entity_id")?;
                                    if visited_ents.insert(s_ent) {
                                        next_frontier.push(s_ent);
                                    }
                                    if let Some(oe) = r.try_get::<Option<Uuid>, _>("object_entity_id")? {
                                        if visited_ents.insert(oe) {
                                            next_frontier.push(oe);
                                        }
                                    }
                                }
                                next_frontier.sort();
                                next_frontier.dedup();
                                if next_frontier.len() > 1000 {
                                    next_frontier.truncate(1000);
                                }
                                frontier = next_frontier;
                                if frontier.is_empty() {
                                    break;
                                }
                            }
                        }
                    }

                    // Hydrate visible facts hit by lexical/dense/graph channels that fell outside the prefetch pool.
                    if mem_types_c.contains("semantic") {
                        let missing_set: HashSet<Uuid> = bm25_fact_rank.keys()
                            .chain(dense_fact_rank.keys())
                            .chain(graph_fact_rank.keys())
                            .filter(|id| !facts_by_id.contains_key(id))
                            .copied()
                            .collect();
                        let mut missing_ids: Vec<Uuid> = missing_set.into_iter().collect();
                        missing_ids.sort();
                        if !missing_ids.is_empty() {
                            let extra = query_visible_facts_by_ids(&mut *conn, sid, bid, snapshot_local, valid_at, include_disputed, &preds_c, &subj_c, &missing_ids).await?;
                            for f in extra {
                                facts_by_id.insert(f.revision_id, f);
                            }
                        }
                    }

                    // Aggregate semantic candidates via RRF k=60.
                    let mut fact_ids: HashSet<Uuid> = facts_by_id.keys().copied().collect();
                    for id in bm25_fact_rank.keys().chain(dense_fact_rank.keys()).chain(graph_fact_rank.keys()) {
                        fact_ids.insert(*id);
                    }
                    for fid in fact_ids {
                        let Some(f) = facts_by_id.get(&fid) else { continue };
                        if !bm25_fact_rank.contains_key(&fid) && !dense_fact_rank.contains_key(&fid) && !time_fact_rank.contains_key(&fid) && !graph_fact_rank.contains_key(&fid) && !preds_c.contains(&f.predicate_id) {
                            continue;
                        }
                        let (rrf, ch) = fuse_rrf_weighted(&[
                            ("bm25", bm25_fact_rank.get(&fid).copied(), 1.15),
                            ("dense", dense_fact_rank.get(&fid).copied(), 1.0),
                            ("graph", graph_fact_rank.get(&fid).copied(), 0.7),
                            ("time", time_fact_rank.get(&fid).copied(), 0.9),
                        ]);
                        if ch.is_empty() {
                            continue;
                        }
                        // Explicit subject/predicate filters boost precision.
                        let boost = if preds_c.contains(&f.predicate_id) { 1.25 } else { 1.0 };
                        candidates.push(Candidate {
                            item_kind: "semantic".into(),
                            section: "facts".into(),
                            id: f.revision_id,
                            space_id: sid,
                            text: f.display_text(),
                                            score: rrf * boost,
                            channels: ch,
                            revision_id: Some(f.revision_id),
                            procedure_version_id: None,
                            status: Some(f.state.clone()),
                            trust_tier: Some(f.trust_tier.clone()),
                            modality: Some(f.modality.clone()),
                            polarity: Some(f.polarity.clone()),
                            confidence: Some(f.confidence),
                            valid_interval: Some(f.interval_json()),
                            experiencer_id: f.experiencer_id.clone(),
                            binding_status: None,
                        });
                    }

                    // Episode candidates.
                    if mem_types_c.contains("episodic") {
                        let mut ep_ids: Vec<Uuid> = bm25_ep_rank.keys().copied().collect();
                        for id in dense_ep_rank.keys() {
                            if !ep_ids.contains(id) {
                                ep_ids.push(*id);
                            }
                        }
                        let recent_eps = sqlx::query("SELECT episode_id FROM episodes WHERE space_id=$1 AND erased_at IS NULL AND EXISTS (SELECT 1 FROM search_documents sd WHERE sd.space_id=episodes.space_id AND sd.item_id=episodes.episode_id) ORDER BY created_at DESC LIMIT 40")
                            .bind(sid)
                            .fetch_all(&mut *conn)
                            .await?;
                        for r in recent_eps {
                            let id: Uuid = r.try_get("episode_id")?;
                            if !ep_ids.contains(&id) {
                                ep_ids.push(id);
                            }
                        }
                        let eps = fetch_episodes_by_ids(conn, sid, bid, snapshot_local, &ep_ids).await?;
                        for e in eps {
                            if let Some(vat_str) = valid_at_explicit {
                                if let Ok(vat) = chrono::DateTime::parse_from_rfc3339(vat_str) {
                                    if e.occurred_from > vat.with_timezone(&Utc) {
                                        continue;
                                    }
                                }
                            }
                            let mut rrf = 0.0f64;
                            let mut ch = BTreeMap::new();
                            if let Some(rk) = bm25_ep_rank.get(&e.episode_id) {
                                rrf += 1.0 / (60.0 + *rk as f64);
                                ch.insert("bm25".into(), *rk);
                            }
                            if let Some(rk) = dense_ep_rank.get(&e.episode_id) {
                                rrf += 1.1 / (60.0 + *rk as f64);
                                ch.insert("dense".into(), *rk);
                            }
                            if ch.is_empty() {
                                continue;
                            }
                            candidates.push(Candidate {
                                item_kind: "episodic".into(), section: "episodes".into(), id: e.episode_id, space_id: sid,
                                text: e.text, score: rrf, channels: ch, revision_id: None, procedure_version_id: None,
                                status: None, trust_tier: Some(e.trust_tier), modality: Some(e.modality), polarity: Some(e.polarity),
                                confidence: None, valid_interval: None, experiencer_id: Some(e.experiencer_id), binding_status: None,
                            });
                        }
                    }

                    // Procedures channel with active policy & scope admission.
                    if mem_types_c.contains("procedural") {
                        let prows = fetch_space_proc_rows(conn, sid).await?;
                        let mut proc_scored: Vec<(i64, &ProcRow)> = Vec::new();
                        for pr in &prows {
                            let st = pr.value.get("status").and_then(Value::as_str).unwrap_or("");
                            if st != "active" {
                                continue;
                            }
                            let dec = procedure_context_decision(&pr.value, &space_scopes);
                            if !dec.include {
                                continue;
                            }
                            if !bm25_proc_rank.contains_key(&pr.version_id) {
                                let name = pr.value.get("name").and_then(Value::as_str).unwrap_or("");
                                if query_c.is_empty() || !query_c.contains(name) && name.len() > 4 {
                                    continue;
                                }
                            }
                            let rk = bm25_proc_rank.get(&pr.version_id).copied().unwrap_or(20);
                            proc_scored.push((rk, pr));
                        }
                        proc_scored.sort_by_key(|x| x.0);
                        for (rk, pr) in proc_scored.into_iter().take(top_k) {
                            let wid = pr.value.get("workflow");
                            let bstatus = wid.filter(|w| !w.is_null()).map(|w| {
                                check_workflow_binding(w, tool_manifest_c.as_deref(), !space_scopes.contains(&ScopeName::Policy)).status.as_str().to_string()
                            });
                            if bstatus.is_some() && bstatus.as_deref() != Some("compatible") {
                                continue;
                            }
                            let desc = pr.value.get("display_description").and_then(Value::as_str).unwrap_or("");
                            let name = pr.value.get("name").and_then(Value::as_str).unwrap_or("");
                            candidates.push(Candidate {
                                item_kind: "procedural".into(), section: "procedures".into(), id: pr.version_id, space_id: sid,
                                text: format!("[{}] {}", name, desc),  score: 1.0 / (60.0 + rk as f64),
                                channels: [("procedural".into(), rk)].into_iter().collect(),
                                revision_id: None, procedure_version_id: Some(pr.version_id),
                                status: Some("active".into()), trust_tier: pr.value.get("origin_trust_tier").and_then(Value::as_str).map(str::to_string),
                                modality: None, polarity: None, confidence: None, valid_interval: None, experiencer_id: None,
                                binding_status: bstatus,
                            });
                        }
                    }

                    // Pinned context blocks.
                    if mem_types_c.contains("context_block") {
                        let brows = sqlx::query("SELECT block_id, label, content, pinned FROM context_blocks WHERE space_id=$1 AND (pinned=true OR content ILIKE $2) AND (scope <> 'session' OR session_id = $3) ORDER BY pinned DESC, updated_at DESC LIMIT 20")
                            .bind(sid)
                            .bind(format!("%{}%", query_c.chars().take(24).collect::<String>().replace('%', "")))
                            .bind(&session_c)
                            .fetch_all(&mut *conn)
                            .await?;
                        for r in brows {
                            let bid_c: Uuid = r.try_get("block_id")?;
                            let label: String = r.try_get("label")?;
                            let content: String = r.try_get("content")?;
                            let pinned: bool = r.try_get("pinned")?;
                            let rank = bm25_block_rank.get(&bid_c).copied().unwrap_or(1);
                            candidates.push(Candidate {
                                item_kind: "context_block".into(), section: "core_blocks".into(), id: bid_c, space_id: sid,
                                text: format!("[{label}] {content}"),  score: if pinned { 2.0 } else { 1.0 / (60.0 + rank as f64) },
                                channels: [("context_block".into(), rank)].into_iter().collect(),
                                revision_id: None, procedure_version_id: None, status: None, trust_tier: None,
                                modality: None, polarity: None, confidence: None, valid_interval: None, experiencer_id: None, binding_status: None,
                            });
                        }
                    }

                    Ok(candidates)
                
    }).await;
    (tx, res)
})
}).await?;

            all_candidates.append(&mut batch);
        }

        let mut allowed_keys: HashSet<(Uuid, String, Uuid)> = HashSet::new();
        let mut mult_by_space_id: HashMap<(Uuid, Uuid), f64> = HashMap::new();
        {
            let mut cand_sids: Vec<Uuid> = all_candidates.iter().map(|c| c.space_id).collect();
            cand_sids.sort();
            cand_sids.dedup();
            for csid in cand_sids {
                let pairs: Vec<(String, Uuid)> = all_candidates.iter().filter(|c| c.space_id == csid).map(|c| (c.item_kind.clone(), c.id)).collect();
                if pairs.is_empty() {
                    continue;
                }
                let inc_exp = include_expired;
                let mr = max_sens_rank;
                let reinf = access_reinforcement;
                let (allowed_local, mult_local): crate::memory_policy::SpacePolicyMaps = self.store.run_space_tx(csid, auth, move |mut tx| {
                    Box::pin(async move {
                        let res = async {
                            let now = Utc::now();
                            let a = crate::memory_policy::filter_allowed_pairs_tx(&mut tx, csid, &pairs, inc_exp, mr, now).await?;
                            let m = crate::memory_policy::load_access_multipliers_tx(&mut tx, csid, &pairs, reinf, now).await?;
                            Ok((a, m))
                        }.await;
                        (tx, res)
                    })
                }).await?;
                for (k, id) in allowed_local {
                    allowed_keys.insert((csid, k, id));
                }
                for ((k, id), mv) in mult_local {
                    mult_by_space_id.insert((csid, id), mv);
                    let _ = k;
                }
            }
        }
        all_candidates.retain(|c| allowed_keys.contains(&(c.space_id, c.item_kind.clone(), c.id)));
        if access_reinforcement {
            for c in all_candidates.iter_mut() {
                let m = mult_by_space_id.get(&(c.space_id, c.id)).copied().unwrap_or(1.0);
                c.score *= m;
            }
        }

        // Sort by RRF score desc with tie-break on confidence and dedupe by (item_kind, id).
        all_candidates.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        let mut seen: HashSet<(String, Uuid)> = HashSet::new();
        let mut deduped = Vec::new();
        for c in all_candidates {
            if seen.insert((c.item_kind.clone(), c.id)) {
                deduped.push(c);
            }
        }

        // Convert to CandidateView + context items and citations.
        let mut views: Vec<CandidateView> = Vec::new();
        for c in deduped.into_iter().take(top_k * 3) {
            let mut item = c.to_context_item();
            // Attach supporting evidence citations for semantic facts.
            if let Some(rv) = c.revision_id {
                let cites = self.fetch_citations(auth, c.space_id, rv, 2).await?;
                if !cites.is_empty() {
                    item["citations"] = json!(cites);
                }
            }
            let am = mult_by_space_id.get(&(c.space_id, c.id)).copied().unwrap_or(1.0);
            views.push(CandidateView { section: c.section.clone(), item_kind: c.item_kind.clone(), id: c.id, space_id: c.space_id, item, channels: c.channels, access_multiplier: am });
        }

        let _ = q_tokens;
        Ok((views, snapshots, warnings))
    }

    async fn fetch_citations(&self, auth: &AuthContext, space_id: Uuid, revision_id: Uuid, limit: i64) -> SResult<Vec<Value>> {
        self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let rows = sqlx::query(
                    "SELECT el.episode_id, el.span_start, el.span_end, e.content->>'inline_text' AS text
                     FROM evidence_links el JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id
                     WHERE el.space_id=$1 AND el.revision_id=$2 AND e.erased_at IS NULL LIMIT $3",
                )
                .bind(space_id).bind(revision_id).bind(limit).fetch_all(&mut *conn).await?;
                let mut out = Vec::new();
                for r in rows {
                    let ep_id: Uuid = r.try_get("episode_id")?;
                    let mut c = json!({"episode_id": ep_id});
                    if let (Some(s), Some(e), Some(txt)) = (r.try_get::<Option<i64>, _>("span_start")?, r.try_get::<Option<i64>, _>("span_end")?, r.try_get::<Option<String>, _>("text")?) {
                        if s >= 0 && e > s && (e as usize) <= txt.len() {
                            if let Some(slice) = txt.get(s as usize..e as usize) {
                                c["span_start"] = json!(s);
                                c["span_end"] = json!(e);
                                c["quote"] = json!(slice.chars().take(1000).collect::<String>());
                            }
                        }
                    }
                    out.push(c);
                }
                Ok(out)
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn tool_recall(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let explain = input.get("explain").and_then(Value::as_bool).unwrap_or(false);
        let top_k = input.get("top_k").and_then(Value::as_u64).unwrap_or(20).clamp(1, 200) as usize;
        let (views, snapshots, warnings) = self.recall_candidates(auth, input, None).await?;
        let total_candidates = views.len();
        let mut identity_policy = "provenance_preserve".to_string();
        if let Some(mp) = input.get("mount_profile_id").and_then(Value::as_str) {
            if let Ok(Some(prof)) = self.load_mount_profile_row(auth, mp).await {
                if let Some(ip) = prof["spec"].get("identity_policy").and_then(Value::as_str) {
                    identity_policy = ip.to_string();
                }
            }
        }
        if input.get("persona_transfer").and_then(Value::as_bool) == Some(true) {
            identity_policy = "persona_transfer".into();
        }
        let access_reinforcement = input.get("access_reinforcement").and_then(Value::as_bool).unwrap_or(true);
        let mut results: Vec<Value> = Vec::new();
        let mut selected_for_access: Vec<(Uuid, String, Uuid)> = Vec::new();
        for v in views.into_iter().take(top_k) {
            let mut item = v.item;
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
            results.push(item);
        }
        if access_reinforcement && !selected_for_access.is_empty() {
            let _ = self.record_access_selected(auth, &selected_for_access).await;
        }
        let out = json!({
            "results": results,
            "snapshot_commits": snapshots,
            "partial": false,
            "underfilled": results.len() < top_k && total_candidates >= top_k,
            "causal_token": self.build_causal_token(&snapshots),
        });
        if !warnings.is_empty() {
            let _ = warnings;
        }
        Ok(out)
    }

    pub fn build_causal_token(&self, snapshots: &[Value]) -> String {
        let token = json!({"v": 1, "tenant": self.config.default_tenant_id, "issued_at": Utc::now().to_rfc3339(), "snapshots": snapshots});
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&token).unwrap_or_default())
    }

    pub async fn tool_context(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let view = input.get("view").and_then(Value::as_str).unwrap_or("pack");
        if view == "index" || view == "topic" {
            return self.tool_context_progressive_view(auth, input, view).await;
        }
        let budget = input.get("token_budget").and_then(Value::as_u64).unwrap_or(2000).max(128) as usize;
        let (views, snapshots, base_warnings) = self.recall_candidates(auth, input, None).await?;
        let access_reinforcement = input.get("access_reinforcement").and_then(Value::as_bool).unwrap_or(true);
        let view_kind_map: HashMap<Uuid, (Uuid, String)> = views.iter().map(|v| (v.id, (v.space_id, v.item_kind.clone()))).collect();

        let candidates: Vec<ContextCandidate> = views.into_iter().map(|v| ContextCandidate {
            item_kind: v.item_kind,
            section: v.section,
            id: v.id,
            space_id: Uuid::parse_str(v.item["space_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::nil()),
            text: v.item["text"].as_str().unwrap_or("").to_string(),
            score: v.item["score"].as_f64().unwrap_or(0.0),
            channels: v.channels,
            revision_id: v.item.get("revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()),
            procedure_version_id: v.item.get("procedure_version_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()),
            status: v.item.get("status").and_then(Value::as_str).map(str::to_string),
            trust_tier: v.item.get("trust_tier").and_then(Value::as_str).map(str::to_string),
            modality: v.item.get("modality").and_then(Value::as_str).map(str::to_string),
            polarity: v.item.get("polarity").and_then(Value::as_str).map(str::to_string),
            confidence: v.item.get("confidence").and_then(Value::as_f64),
            valid_interval: v.item.get("valid_interval").cloned(),
            experiencer_id: v.item.get("experiencer_id").and_then(Value::as_str).map(str::to_string),
            binding_status: v.item.get("binding_status").and_then(Value::as_str).map(str::to_string),
        }).collect();
        let (mut grouped, warnings) = group_candidates_for_pack(candidates, base_warnings);

        // Profile pages (precomputed mental model pages).
        if !grouped.contains_key("profile_pages") {
            let sids: Vec<Uuid> = snapshots.iter().filter_map(|s| s["space_id"].as_str()).filter_map(|s| Uuid::parse_str(s).ok()).collect();
            for sid in sids {
                if let Ok(rows) = self.store.run_space_tx(sid, auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        sqlx::query("SELECT profile_id, subject_key, content_json FROM profile_pages WHERE space_id=$1 AND (COALESCE(jsonb_array_length(content_json->'explicit_facts'), 0) + COALESCE(jsonb_array_length(content_json->'implicit_traits'), 0)) > 0 ORDER BY updated_at DESC LIMIT 10")
                            .bind(sid).fetch_all(&mut *conn).await.map_err(StoreError::from)
                    
    }).await;
    (tx, res)
})
}).await {
                    for r in rows {
                        let pid: Uuid = r.get("profile_id");
                        let key: String = r.get("subject_key");
                        let cj: Value = r.get("content_json");
                        let txt = serde_json::to_string(&cj).unwrap_or_else(|_| key.clone());
                        grouped.entry("profile_pages".to_string()).or_default().push(Candidate {
                            item_kind: "profile_page".into(), section: "profile_pages".into(), id: pid, space_id: sid,
                            text: txt,  score: 1.0, channels: BTreeMap::new(), revision_id: None, procedure_version_id: None,
                            status: None, trust_tier: None, modality: None, polarity: None, confidence: None, valid_interval: None, experiencer_id: None, binding_status: None,
                        });
                    }
                }
            }
        }

        // Identity policy: explicit input override -> profile policy -> default preserve.
        let mut identity_policy = "provenance_preserve".to_string();
        if let Some(mp) = input.get("mount_profile_id").and_then(Value::as_str) {
            if let Some(prof) = self.load_mount_profile_row(auth, mp).await? {
                if let Some(ip) = prof["spec"].get("identity_policy").and_then(Value::as_str) {
                    identity_policy = ip.to_string();
                }
            }
        }
        if input.get("persona_transfer").and_then(Value::as_bool) == Some(true) {
            identity_policy = "persona_transfer".to_string();
        }
        if identity_policy == "persona_transfer" && !auth.persona_transfer_authorized {
            return Err(StoreError::business("POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED", "persona_transfer requires explicit authorization"));
        }

        let pack_id = Uuid::now_v7();
        let pack_out = assemble_context_pack(ContextPackInput {
            grouped,
            identity_policy: identity_policy.clone(),
            persona_transfer_authorized: auth.persona_transfer_authorized,
            accessor_agent_id: auth.agent_id.clone(),
            budget_tokens: budget,
            pack_id,
            query: input.get("query").cloned().unwrap_or(Value::Null),
            warnings,
        });
        let trace = pack_out.trace;
        let trace_hash = pack_out.trace_hash;
        let causal_token = self.build_causal_token(&snapshots);
        let mut selected_for_access: Vec<(Uuid, String, Uuid)> = Vec::new();
        for r in &pack_out.item_refs {
            if let Some(id_s) = r.get("id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) {
                if let Some((sp, ik)) = view_kind_map.get(&id_s) {
                    selected_for_access.push((*sp, ik.clone(), id_s));
                }
            }
        }

        // Persist pack and trace atomically in first involved space.
        if let Some(first_sid) = snapshots.first().and_then(|s| s["space_id"].as_str()).and_then(|s| Uuid::parse_str(s).ok()) {
            let snap_c = Value::Array(snapshots.clone());
            let refs_c = Value::Array(pack_out.item_refs);
            self.store.run_space_tx(first_sid, auth, |mut tx| {


Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    sqlx::query(
                        "INSERT INTO context_packs (tenant_id, space_id, pack_id, requester_principal_id, snapshot_commits, budget_tokens, item_refs, trace_blob_sha256)
                         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7)",
                    )
                    .bind(first_sid).bind(pack_id).bind(&auth.principal_id).bind(&snap_c).bind(budget as i32).bind(&refs_c).bind(&trace_hash)
                    .execute(&mut *conn).await?;
                    sqlx::query("INSERT INTO retrieval_traces (tenant_id, space_id, pack_id, trace) VALUES (memtrace_ticket_tenant(), $1, $2, $3)")
                        .bind(first_sid).bind(pack_id).bind(&trace)
                        .execute(&mut *conn).await?;
                    Ok(())

    }).await;
    (tx, res)
})
}).await?;
        }

        if access_reinforcement && !selected_for_access.is_empty() {
            let _ = self.record_access_selected(auth, &selected_for_access).await;
        }
        let nav_sids: Vec<Uuid> = snapshots.iter().filter_map(|s| s["space_id"].as_str()).filter_map(|s| Uuid::parse_str(s).ok()).collect();
        let nav_md = self.compact_memory_index_for_pack(auth, &nav_sids, input.get("session_id").and_then(Value::as_str)).await.unwrap_or_default();
        let final_text = if nav_md.is_empty() { pack_out.text.clone() } else { pack_out.text.replacen("<memory_context>", &format!("<memory_context>
<memory_index>
{nav_md}
</memory_index>"), 1) };
        let final_used = if nav_md.is_empty() { pack_out.used_tokens as i64 } else { memtrace_core::search_text::estimate_tokens(&final_text) as i64 };
        Ok(json!({
            "pack_id": pack_id,
            "text": final_text,
            "sections": pack_out.sections,
            "snapshot_commits": snapshots,
            "causal_token": causal_token,
            "budget_tokens": budget as i64,
            "used_tokens": final_used,
            "partial": pack_out.partial,
            "warnings": pack_out.warnings,
        }))
    }
}

pub struct CandidateView {
    pub section: String,
    pub item_kind: String,
    pub id: Uuid,
    pub space_id: Uuid,
    pub item: Value,
    pub channels: BTreeMap<String, i64>,
    pub access_multiplier: f64,
}
