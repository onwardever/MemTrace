use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::Utc;
use rusqlite::{params, Connection};
use serde_json::Value;
use uuid::Uuid;

use memtrace_core::context_pack::{
    fuse_rrf_weighted, ContextCandidate, DEFAULT_EPISODIC_RRF_WEIGHTS, DEFAULT_FACT_RRF_WEIGHTS,
};
use memtrace_core::search_text::to_index_terms;

use crate::db::{now_micros, to_micros_input};
use crate::embed::dot_le_blob;
use crate::error::{LocalResult, PersonalError};

#[derive(Debug, Clone)]
pub struct RecallParams {
    pub query: String,
    pub space_ids: Vec<Uuid>,
    pub channels: Vec<String>,
    pub top_k: usize,
    pub include_disputed: bool,
    pub explain: bool,
    pub predicates: Vec<String>,
    pub subject_entity_ids: Vec<Uuid>,
    pub valid_at: Option<String>,
    pub known_at: Option<String>,
    pub reference_time: Option<String>,
    pub memory_types: Vec<String>,
    pub session_id: Option<String>,
    pub branch_id: Option<Uuid>,
    pub include_expired: bool,
    pub max_sensitivity_rank: Option<i32>,
    pub access_reinforcement: bool,
}


/// Candidate item for bounded min-heap ordered by dot score only (ties keep insertion behavior of heap).
/// Candidate item for bounded min-heap ordered by (dot asc, scan_seq desc) so min-heap peek is
/// the worst retained item under (dot desc, scan_seq asc) stable-scan-order ranking.
struct DenseCand {
    dot: f32,
    seq: usize,
    id: String,
}

impl PartialEq for DenseCand {
    fn eq(&self, other: &Self) -> bool { self.dot.total_cmp(&other.dot).is_eq() && self.seq == other.seq }
}
impl Eq for DenseCand {}
impl PartialOrd for DenseCand {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> { Some(self.cmp(other)) }
}
impl Ord for DenseCand {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.dot.total_cmp(&other.dot).then_with(|| other.seq.cmp(&self.seq))
    }
}

/// Bounded Top-K dense vector scan: never materializes every dot>0.05 row into heap Strings.
/// Provably returns the exact same IDs in the exact same order as collecting all (id, dot) with dot > 0.05
/// in cursor order, stable-sorting by dot desc, and taking the first `k`.
fn dense_top_candidate_ids(conn: &Connection, where_item_kind_sql: &str, q_emb: &[f32], k: usize) -> LocalResult<Vec<String>> {
    let prof_json = crate::db::meta_get(conn, "embedding_profile_json")?.unwrap_or_default();
    let prof = match serde_json::from_str::<memtrace_core::embed::EmbeddingProfile>(&prof_json) {
        Ok(p) => p,
        Err(_) => return Ok(Vec::new()),
    };
    if q_emb.len() != prof.dim as usize || q_emb.is_empty() || k == 0 {
        return Ok(Vec::new());
    }
    let sql = format!("SELECT item_id, vector_le_f32 FROM embeddings WHERE {where_item_kind_sql} AND model_profile_id=?1 AND model_fingerprint=?2 AND dim=?3");
    let mut stmt = conn.prepare(&sql)?;
    let mut qit = stmt.query(params![prof.model_profile_id, prof.fingerprint_sha256, prof.dim as i64])?;
    let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<DenseCand>> = std::collections::BinaryHeap::with_capacity(k + 1);
    let mut seq = 0usize;
    while let Some(row) = qit.next()? {
        seq += 1;
        let id_s: &str = match row.get_ref(0) {
            Ok(rusqlite::types::ValueRef::Text(bytes)) => std::str::from_utf8(bytes).unwrap_or(""),
            _ => continue,
        };
        if id_s.is_empty() { continue; }
        if let Ok(rusqlite::types::ValueRef::Blob(blob)) = row.get_ref(1) {
            if let Some(dot) = dot_le_blob(blob, q_emb) {
                if dot > 0.05 {
                    if heap.len() < k {
                        heap.push(std::cmp::Reverse(DenseCand { dot, seq, id: id_s.to_string() }));
                    } else if heap.peek().map(|top| dot > top.0.dot).unwrap_or(false) {
                        heap.pop();
                        heap.push(std::cmp::Reverse(DenseCand { dot, seq, id: id_s.to_string() }));
                    }
                }
            }
        }
    }
    drop(qit);
    drop(stmt);
    let mut items: Vec<DenseCand> = heap.into_vec().into_iter().map(|r| r.0).collect();
    items.sort_by(|a, b| b.dot.partial_cmp(&a.dot).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.seq.cmp(&b.seq)));
    Ok(items.into_iter().map(|x| x.id).collect())
}

fn in_placeholders(n: usize) -> String {
    (0..n).map(|_| "?").collect::<Vec<_>>().join(",")
}


/// Batch visibility resolver for specific candidate revision_ids.
/// Uses the exact same state / valid_during semantics as `load_valid_facts_for_space`.
pub(crate) fn fully_erased_supported_revision_ids(
    conn: &Connection,
    space_id: Uuid,
    candidate_revision_ids: &[String],
) -> LocalResult<HashSet<String>> {
    let mut out = HashSet::new();
    if candidate_revision_ids.is_empty() {
        return Ok(out);
    }
    let ids_json = serde_json::to_string(candidate_revision_ids)
        .map_err(|e| PersonalError::internal(format!("json encode failed: {e}")))?;
    let mut stmt = conn.prepare(
        "SELECT j.value FROM json_each(?1) j \
         WHERE EXISTS (SELECT 1 FROM evidence_links el WHERE el.space_id=?2 AND el.revision_id=j.value AND el.role='supports') \
         AND NOT EXISTS (SELECT 1 FROM evidence_links el JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id \
                         WHERE el.space_id=?2 AND el.revision_id=j.value AND el.role='supports' AND e.erased_at IS NULL)",
    )?;
    for s in stmt.query_map(params![ids_json, space_id.to_string()], |r| r.get::<_, String>(0))?.flatten() {
        out.insert(s);
    }
    Ok(out)
}

fn load_valid_facts_by_ids(
    conn: &Connection,
    space_id: Uuid,
    branch_id: Uuid,
    seq_cutoff: i64,
    valid_at_micros: &str,
    include_disputed: bool,
    ids: &[String],
) -> LocalResult<HashMap<String, FactRow>> {
    let mut out: HashMap<String, FactRow> = HashMap::new();
    if ids.is_empty() || seq_cutoff <= 0 {
        return Ok(out);
    }
    let space_s = space_id.to_string();
    let branch_s = branch_id.to_string();
    let ids_json = serde_json::to_string(ids).map_err(|e| PersonalError::internal(format!("id list json encode failed: {e}")))?;
    let req_rids: HashSet<String> = ids.iter().cloned().collect();

    let mut stmt1 = conn.prepare(
        "SELECT DISTINCT ar.assertion_id FROM json_each(?1) j CROSS JOIN assertion_revisions ar WHERE ar.revision_id = j.value AND ar.space_id = ?2",
    )?;
    let mut aid_set: Vec<String> = stmt1.query_map(params![ids_json, space_s], |r| r.get::<_, String>(0))?.flatten().collect();
    drop(stmt1);
    aid_set.sort();
    aid_set.dedup();
    if aid_set.is_empty() { return Ok(out); }

    let aids_json = serde_json::to_string(&aid_set).map_err(|e| PersonalError::internal(format!("aid list json encode failed: {e}")))?;
    let mut stmt2 = conn.prepare(
        "SELECT j.value, (SELECT bae.state FROM branch_assertion_events bae WHERE bae.space_id=?2 AND bae.branch_id=?3 AND bae.assertion_id=j.value AND bae.event_seq<=?4 ORDER BY bae.event_seq DESC LIMIT 1) FROM json_each(?1) j",
    )?;
    let mut latest_state: HashMap<String, String> = HashMap::new();
    let rows2 = stmt2.query_map(params![aids_json, space_s, branch_s, seq_cutoff], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
    for r in rows2.flatten() {
        if let Some(st) = r.1 { latest_state.insert(r.0, st); }
    }
    drop(stmt2);

    let mut stmt3 = conn.prepare(
        "SELECT bae.assertion_id, bae.event_seq, ar.revision_id, ar.subject_entity_id, ar.predicate_id, ar.object_entity_id, ar.object_value_json, ar.valid_from, ar.valid_to, ar.modality, ar.polarity, ar.confidence FROM json_each(?1) j CROSS JOIN branch_assertion_events bae CROSS JOIN assertion_revisions ar WHERE bae.space_id=?2 AND bae.branch_id=?3 AND bae.assertion_id=j.value AND bae.event_seq<=?4 AND ar.revision_id=bae.revision_id AND ar.space_id=bae.space_id AND ar.valid_from<=?5",
    )?;
    type RowT = (String, i64, String, String, String, Option<String>, Option<String>, String, Option<String>, String, String, f64);
    let mut raw_all: Vec<(i64, RowT)> = Vec::new();
    let rows3 = stmt3.query_map(params![aids_json, space_s, branch_s, seq_cutoff, valid_at_micros], |r| {
        Ok((
            r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
            r.get::<_, String>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, Option<String>>(6)?,
            r.get::<_, String>(7)?, r.get::<_, Option<String>>(8)?, r.get::<_, String>(9)?, r.get::<_, String>(10)?,
            r.get::<_, f64>(11)?,
        ))
    })?;
    for r in rows3.flatten() { raw_all.push((r.1, r)); }
    drop(stmt3);
    raw_all.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut chosen: HashMap<String, FactRow> = HashMap::new();
    for (_, r) in raw_all {
        let (aid_s, _seq, rid_s, subj_s, pred, oe_s, ov_json, vf, vt, moda, pol, conf) = r;
        let Some(state) = latest_state.get(&aid_s).cloned() else { continue };
        if state == "retracted" || state == "superseded" { continue; }
        if state == "disputed" && !include_disputed { continue; }
        if chosen.contains_key(&aid_s) { continue; }
        if let Some(vt_s) = &vt {
            if vt_s.as_str() <= valid_at_micros { continue; }
        }
        let (Ok(revision_id), Ok(subject_entity_id)) = (Uuid::parse_str(&rid_s), Uuid::parse_str(&subj_s)) else { continue };
        chosen.insert(aid_s, FactRow {
            revision_id, subject_entity_id, predicate_id: pred,
            object_entity_id: oe_s, object_value_json: ov_json,
            valid_from: vf, valid_to: vt, modality: moda,
            polarity: pol, confidence: conf, status: state,
        });
    }

    for f in chosen.into_values() {
        let key = f.revision_id.to_string();
        if req_rids.contains(&key) {
            out.insert(key, f);
        }
    }
    let keys: Vec<String> = out.keys().cloned().collect();
    let drop_ids = fully_erased_supported_revision_ids(conn, space_id, &keys)?;
    out.retain(|k, _| !drop_ids.contains(k));
    Ok(out)
}

fn load_valid_episodes_by_ids(
    conn: &Connection,
    space_id: Uuid,
    seq_cutoff: i64,
    valid_at_micros: &str,
    ids: &[String],
) -> LocalResult<HashMap<String, EpRow>> {
    let mut out = HashMap::new();
    if ids.is_empty() || seq_cutoff < 1 {
        return Ok(out);
    }
    let ids_json = serde_json::to_string(ids).map_err(|e| PersonalError::internal(format!("id list json encode failed: {e}")))?;
    let mut stmt = conn.prepare(
        "SELECT e.episode_id, e.content_json, e.trust_tier, e.modality, e.polarity, e.experiencer_id, e.occurred_from, e.occurred_to, e.reference_time, e.local_seq FROM json_each(?1) j CROSS JOIN episodes e WHERE e.episode_id=j.value AND e.space_id=?2 AND e.erased_at IS NULL AND e.local_seq<=?3 AND e.occurred_from<=?4",
    )?;
    let rows = stmt.query_map(params![ids_json, space_id.to_string(), seq_cutoff, valid_at_micros], |r| {
        Ok((
            r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?,
            r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?,
            r.get::<_, String>(6)?, r.get::<_, Option<String>>(7)?, r.get::<_, String>(8)?, r.get::<_, i64>(9)?,
        ))
    })?;
    for r in rows.flatten() {
        if let Some(occ_to) = &r.7 {
            if occ_to.as_str() <= valid_at_micros {
                continue;
            }
        }
        let Ok(episode_id) = Uuid::parse_str(&r.0) else { continue };
        out.insert(r.0.clone(), EpRow {
            episode_id, content_json: r.1, trust_tier: r.2, modality: r.3, polarity: r.4, experiencer_id: r.5,
            occurred_from: r.6, occurred_to: r.7, reference_time: r.8,
        });
    }
    drop(stmt);
    Ok(out)
}

pub(crate) fn valid_fact_revision_ids(
    conn: &Connection,
    space_id: Uuid,
    branch_id: Uuid,
    seq_cutoff: i64,
    valid_at_micros: &str,
    include_disputed: bool,
    ids: &[String],
) -> LocalResult<HashSet<String>> {
    let mut out: HashSet<String> = HashSet::new();
    if ids.is_empty() || seq_cutoff <= 0 {
        return Ok(out);
    }
    let space_s = space_id.to_string();
    let branch_s = branch_id.to_string();
    let ids_json = serde_json::to_string(ids).map_err(|e| PersonalError::internal(format!("id list json encode failed: {e}")))?;
    let req_rids: HashSet<String> = ids.iter().cloned().collect();

    let mut stmt1 = conn.prepare(
        "SELECT DISTINCT ar.assertion_id FROM json_each(?1) j CROSS JOIN assertion_revisions ar WHERE ar.revision_id = j.value AND ar.space_id = ?2",
    )?;
    let mut aid_set: Vec<String> = stmt1.query_map(params![ids_json, space_s], |r| r.get::<_, String>(0))?.flatten().collect();
    drop(stmt1);
    aid_set.sort();
    aid_set.dedup();
    if aid_set.is_empty() { return Ok(out); }

    let aids_json = serde_json::to_string(&aid_set).map_err(|e| PersonalError::internal(format!("aid list json encode failed: {e}")))?;
    let mut stmt2 = conn.prepare(
        "SELECT j.value, (SELECT bae.state FROM branch_assertion_events bae WHERE bae.space_id=?2 AND bae.branch_id=?3 AND bae.assertion_id=j.value AND bae.event_seq<=?4 ORDER BY bae.event_seq DESC LIMIT 1) FROM json_each(?1) j",
    )?;
    let mut latest_state: HashMap<String, String> = HashMap::new();
    let rows2 = stmt2.query_map(params![aids_json, space_s, branch_s, seq_cutoff], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
    for r in rows2.flatten() {
        if let Some(st) = r.1 { latest_state.insert(r.0, st); }
    }
    drop(stmt2);

    let mut stmt3 = conn.prepare(
        "SELECT bae.assertion_id, bae.event_seq, ar.revision_id, ar.valid_to FROM json_each(?1) j CROSS JOIN branch_assertion_events bae CROSS JOIN assertion_revisions ar WHERE bae.space_id=?2 AND bae.branch_id=?3 AND bae.assertion_id=j.value AND bae.event_seq<=?4 AND ar.revision_id=bae.revision_id AND ar.space_id=bae.space_id AND ar.valid_from<=?5",
    )?;
    type NarrowT = (String, i64, String, Option<String>);
    let mut raw: Vec<NarrowT> = Vec::new();
    let rows3 = stmt3.query_map(params![aids_json, space_s, branch_s, seq_cutoff, valid_at_micros], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?))
    })?;
    for r in rows3.flatten() { raw.push(r); }
    drop(stmt3);
    raw.sort_by_key(|a| std::cmp::Reverse(a.1));

    let mut chosen: HashMap<String, String> = HashMap::new();
    for (aid_s, _seq, rid_s, vt) in raw {
        let Some(state) = latest_state.get(&aid_s) else { continue };
        if state == "retracted" || state == "superseded" { continue; }
        if state == "disputed" && !include_disputed { continue; }
        if chosen.contains_key(&aid_s) { continue; }
        if let Some(vt_s) = &vt {
            if vt_s.as_str() <= valid_at_micros { continue; }
        }
        let Ok(rev_u) = Uuid::parse_str(&rid_s) else { continue };
        chosen.insert(aid_s, rev_u.to_string());
    }

    for rid in chosen.into_values() {
        if req_rids.contains(&rid) { out.insert(rid); }
    }
    let cand_keys: Vec<String> = out.iter().cloned().collect();
    let drop_ids = fully_erased_supported_revision_ids(conn, space_id, &cand_keys)?;
    out.retain(|k| !drop_ids.contains(k));
    Ok(out)
}

fn valid_episode_ids_for_ids(
    conn: &Connection,
    space_id: Uuid,
    seq_cutoff: i64,
    valid_at_micros: &str,
    ids: &[String],
) -> LocalResult<HashSet<String>> {
    let mut out: HashSet<String> = HashSet::new();
    if ids.is_empty() || seq_cutoff < 1 {
        return Ok(out);
    }
    let ids_json = serde_json::to_string(ids).map_err(|e| PersonalError::internal(format!("id list json encode failed: {e}")))?;
    let mut stmt = conn.prepare(
        "SELECT e.episode_id FROM json_each(?1) j CROSS JOIN episodes e WHERE e.episode_id=j.value AND e.space_id=?2 AND e.erased_at IS NULL AND e.local_seq<=?3 AND e.occurred_from<=?4",
    )?;
    let rows = stmt.query_map(params![ids_json, space_id.to_string(), seq_cutoff, valid_at_micros], |r| r.get::<_, String>(0))?;
    for r in rows.flatten() {
        if Uuid::parse_str(&r).is_ok() {
            out.insert(r);
        }
    }
    drop(stmt);
    Ok(out)
}

fn recall_search_current_fast(conn: &Connection, params: &RecallParams, query_vector: Option<&[f32]>) -> LocalResult<(Vec<RecalledItem>, Vec<Value>)> {
    let mut all_candidates: Vec<RecalledItem> = Vec::new();
    let mut snapshots: Vec<Value> = Vec::new();
    let valid_at = params.reference_time.clone().unwrap_or_else(now_micros);
    let fts_q = build_fts5_match(&params.query, 64);

    for sid in &params.space_ids {
        let (default_bid, head_seq, _head_cid): (String, i64, String) = conn.query_row(
            "SELECT s.default_branch_id, b.head_local_seq, b.head_commit_id FROM spaces s JOIN branches b ON b.branch_id=s.default_branch_id WHERE s.space_id=?1",
            params![sid.to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).map_err(|_| PersonalError::not_found(format!("space {sid} not found")))?;
        let default_bid_u = Uuid::parse_str(&default_bid).map_err(|_| PersonalError::internal("bad default branch uuid"))?;
        let branch_id = params.branch_id_for_space(conn, *sid, default_bid_u)?;

        // Without explicit known_at, full path uses branch head local_seq as cutoff.
        let seq_cutoff: i64 = head_seq;

        let snap_cid: Option<String> = conn.query_row(
            "SELECT commit_id FROM space_commits WHERE branch_id=?1 AND local_seq<=?2 ORDER BY local_seq DESC LIMIT 1",
            params![branch_id.to_string(), seq_cutoff.max(1)], |r| r.get(0),
        ).ok();
        if let Some(cid) = snap_cid {
            snapshots.push(serde_json::json!({"space_id": sid, "branch_id": branch_id, "commit_id": cid, "local_seq": seq_cutoff}));
        }

        // 1. Facts (candidate-first, narrow ID validity checks; full rows loaded once for final winners)
        if params.wants_item_kind("semantic") || params.wants_item_kind("fact") {
            let mut rank_map: HashMap<String, BTreeMap<String, i64>> = HashMap::new();

            if params.wants_channel("bm25") && !fts_q.is_empty() {
                let mut stmt = conn.prepare(
                    "SELECT s.item_id FROM items_fts JOIN search_docs s ON s.doc_id=items_fts.rowid WHERE items_fts MATCH ?1 AND s.item_kind IN ('fact', 'episode_fact') ORDER BY bm25(items_fts, 3.0, 1.0) ASC LIMIT 500",
                )?;
                let ids: Vec<String> = stmt.query_map(params![fts_q], |r| r.get(0))?.flatten().collect();
                let valid_ids = valid_fact_revision_ids(conn, *sid, branch_id, seq_cutoff, &valid_at, params.include_disputed, &ids)?;
                let mut rk = 0i64;
                for id in ids {
                    if !valid_ids.contains(&id) { continue; }
                    rk += 1;
                    rank_map.entry(id).or_default().insert("bm25".into(), rk);
                    if rk >= 100 { break; }
                }
            }

            if params.wants_channel("dense") {
                if let Some(q_emb) = query_vector {
                    let cand_ids = dense_top_candidate_ids(conn, "item_kind IN ('fact', 'episode_fact')", q_emb, 2000)?;
                    if !cand_ids.is_empty() {
                        let valid_ids = valid_fact_revision_ids(conn, *sid, branch_id, seq_cutoff, &valid_at, params.include_disputed, &cand_ids)?;
                        let mut rk = 0i64;
                        for id in cand_ids {
                            if !valid_ids.contains(&id) { continue; }
                            rk += 1;
                            rank_map.entry(id).or_default().insert("dense".into(), rk);
                            if rk >= 50 { break; }
                        }
                    }
                }
            }

            if params.wants_channel("time") {
                let mut stmt = conn.prepare(
                    "SELECT ar.revision_id FROM assertion_revisions ar WHERE ar.space_id=?1 AND ar.valid_from<=?2 ORDER BY ar.valid_from DESC, ar.revision_id ASC LIMIT 200",
                )?;
                let ids: Vec<String> = stmt.query_map(params![sid.to_string(), valid_at], |r| r.get(0))?.flatten().collect();
                let valid_ids = valid_fact_revision_ids(conn, *sid, branch_id, seq_cutoff, &valid_at, params.include_disputed, &ids)?;
                let mut rk = 0i64;
                for id in ids {
                    if !valid_ids.contains(&id) { continue; }
                    rk += 1;
                    rank_map.entry(id).or_default().insert("time".into(), rk);
                    if rk >= 20 { break; }
                }
            }

            if params.wants_channel("graph") {
                let ranked = graph_channel_ranked_ids(conn, *sid, &params.query, &params.subject_entity_ids, branch_id, seq_cutoff, &valid_at, params.include_disputed)?;
                for (idx, id) in ranked.into_iter().take(100).enumerate() {
                    rank_map.entry(id).or_default().insert("graph".into(), (idx + 1) as i64);
                }
            }

            let cand_rids: Vec<String> = rank_map.keys().cloned().collect();
            let fact_details = load_valid_facts_by_ids(conn, *sid, branch_id, seq_cutoff, &valid_at, params.include_disputed, &cand_rids)?;
            let mut facts_ordered: Vec<FactRow> = fact_details.into_values().collect();
            facts_ordered.sort_by_key(|f| f.revision_id);

            for f in &facts_ordered {
                if !params.predicates.is_empty() && !params.predicates.contains(&f.predicate_id) { continue; }
                if !params.subject_entity_ids.is_empty() && !params.subject_entity_ids.contains(&f.subject_entity_id) { continue; }
                let Some(ch) = rank_map.get(&f.revision_id.to_string()).cloned() else { continue };
                if ch.is_empty() { continue; }
                let pairs = [
                    ("bm25", ch.get("bm25").copied(), DEFAULT_FACT_RRF_WEIGHTS.bm25),
                    ("dense", ch.get("dense").copied(), DEFAULT_FACT_RRF_WEIGHTS.dense),
                    ("graph", ch.get("graph").copied(), DEFAULT_FACT_RRF_WEIGHTS.graph),
                    ("time", ch.get("time").copied(), DEFAULT_FACT_RRF_WEIGHTS.time),
                ];
                let (rrf, ch_clean) = fuse_rrf_weighted(&pairs);
                if ch_clean.is_empty() { continue; }
                let boost = if params.predicates.contains(&f.predicate_id) { 1.25 } else { 1.0 };
                let iv = valid_interval_json(&f.valid_from, f.valid_to.as_deref());
                all_candidates.push(RecalledItem {
                    access_multiplier: 1.0,
                    section: "facts".into(), item_kind: "semantic".into(), id: f.revision_id, space_id: *sid,
                    text: fact_display_text(conn, *sid, &f.predicate_id, f.object_entity_id.as_deref(), f.object_value_json.as_deref(), ""), score: rrf * boost, channels: ch_clean,
                    revision_id: Some(f.revision_id), procedure_version_id: None,
                    status: Some(f.status.clone()), trust_tier: None, modality: Some(f.modality.clone()),
                    polarity: Some(f.polarity.clone()), confidence: Some(f.confidence), valid_interval: Some(iv),
                    experiencer_id: None, binding_status: None,
                });
            }
        }

        // 2. Episodes (candidate-first, narrow ID validity checks)
        if params.wants_item_kind("episodic") || params.wants_item_kind("episode") {
            let mut rank_map: HashMap<String, BTreeMap<String, i64>> = HashMap::new();

            if params.wants_channel("bm25") && !fts_q.is_empty() {
                let mut stmt = conn.prepare(
                    "SELECT s.item_id FROM items_fts JOIN search_docs s ON s.doc_id=items_fts.rowid WHERE items_fts MATCH ?1 AND s.item_kind='episode' ORDER BY bm25(items_fts, 1.0, 1.0) ASC LIMIT 500",
                )?;
                let ids: Vec<String> = stmt.query_map(params![fts_q], |r| r.get(0))?.flatten().collect();
                let valid_ids = valid_episode_ids_for_ids(conn, *sid, seq_cutoff, &valid_at, &ids)?;
                let mut rk = 0i64;
                for id in ids {
                    if !valid_ids.contains(&id) { continue; }
                    rk += 1;
                    rank_map.entry(id).or_default().insert("bm25".into(), rk);
                    if rk >= 80 { break; }
                }
            }

            if params.wants_channel("dense") {
                if let Some(q_emb) = query_vector {
                    let cand_eids = dense_top_candidate_ids(conn, "item_kind='episode'", q_emb, 2000)?;
                    if !cand_eids.is_empty() {
                        let valid_ids = valid_episode_ids_for_ids(conn, *sid, seq_cutoff, &valid_at, &cand_eids)?;
                        let mut rk = 0i64;
                        for id in cand_eids {
                            if !valid_ids.contains(&id) { continue; }
                            rk += 1;
                            rank_map.entry(id).or_default().insert("dense".into(), rk);
                            if rk >= 50 { break; }
                        }
                    }
                }
            }

            let cand_eids: Vec<String> = rank_map.keys().cloned().collect();
            let ep_details = load_valid_episodes_by_ids(conn, *sid, seq_cutoff, &valid_at, &cand_eids)?;
            let mut eps_ordered: Vec<EpRow> = ep_details.into_values().collect();
            eps_ordered.sort_by_key(|e| e.episode_id);

            for e in &eps_ordered {
                let Some(ch) = rank_map.get(&e.episode_id.to_string()).cloned() else { continue };
                if ch.is_empty() { continue; }
                let pairs = [
                    ("bm25", ch.get("bm25").copied(), DEFAULT_EPISODIC_RRF_WEIGHTS.bm25),
                    ("dense", ch.get("dense").copied(), DEFAULT_EPISODIC_RRF_WEIGHTS.dense),
                ];
                let (rrf, ch_clean) = fuse_rrf_weighted(&pairs);
                if ch_clean.is_empty() { continue; }
                let ep_text = e.content_json.as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| v.get("inline_text").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default();
                all_candidates.push(RecalledItem {
                    access_multiplier: 1.0,
                    section: "episodes".into(), item_kind: "episodic".into(), id: e.episode_id, space_id: *sid,
                    text: ep_text, score: rrf, channels: ch_clean,
                    revision_id: None, procedure_version_id: None, status: None,
                    trust_tier: Some(e.trust_tier.clone()), modality: Some(e.modality.clone()),
                    polarity: Some(e.polarity.clone()), confidence: None,
                    valid_interval: Some(valid_interval_json(&e.occurred_from, e.occurred_to.as_deref())),
                    experiencer_id: Some(e.experiencer_id.clone()), binding_status: None,
                });
            }
        }

        // 3. Context blocks & 4. Procedures (bounded small queries, same as full path)
        if params.wants_item_kind("context_block") || params.wants_item_kind("core_block") {
            let mut stmt = conn.prepare("SELECT block_id, label, content, pinned FROM context_blocks WHERE space_id=?1 AND (scope <> 'session' OR (?2 IS NOT NULL AND session_id=?2)) ORDER BY pinned DESC, updated_at DESC LIMIT 20")?;
            let brows: Vec<(String, String, String, i64)> = stmt.query_map(params![sid.to_string(), params.session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.flatten().collect();
            for (idx, (bid_s, label, content, pinned)) in brows.into_iter().enumerate() {
                let Ok(bid) = Uuid::parse_str(&bid_s) else { continue };
                let rk = (idx + 1) as i64;
                let score = if pinned != 0 { 2.0 } else { memtrace_core::context_pack::rrf_score_from_rank(rk, 1.0) };
                all_candidates.push(RecalledItem {
                    access_multiplier: 1.0,
                    section: "core_blocks".into(), item_kind: "context_block".into(), id: bid, space_id: *sid,
                    text: format!("[{label}] {content}"), score, channels: [("context_block".into(), rk)].into_iter().collect(),
                    revision_id: None, procedure_version_id: None, status: None, trust_tier: None, modality: None,
                    polarity: None, confidence: None, valid_interval: None, experiencer_id: None, binding_status: None,
                });
            }
        }
        if params.wants_item_kind("procedural") || params.wants_item_kind("procedure") {
            let q_terms: Vec<String> = to_index_terms(&params.query).split_whitespace().map(str::to_string).collect();
            let mut stmt = conn.prepare(
                "SELECT procedure_version_id, name, display_description, origin_trust_tier FROM procedure_versions WHERE space_id=?1 AND status='active' ORDER BY version_seq DESC LIMIT 50",
            )?;
            let prows: Vec<(String, String, String, String)> = stmt.query_map(params![sid.to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.flatten().collect();
            let mut rk = 0i64;
            for (pvid_s, name, desc, trust) in prows {
                let hay = format!("{} {}", name, desc).to_lowercase();
                let matched = q_terms.is_empty() || q_terms.iter().any(|t| !t.is_empty() && hay.contains(t));
                if !matched { continue; }
                rk += 1;
                let Ok(pvid) = Uuid::parse_str(&pvid_s) else { continue };
                all_candidates.push(RecalledItem {
                    access_multiplier: 1.0,
                    section: "procedures".into(), item_kind: "procedural".into(), id: pvid, space_id: *sid,
                    text: format!("[{name}] {desc}"), score: memtrace_core::context_pack::rrf_score_from_rank(rk, 1.0),
                    channels: [("procedural".into(), rk)].into_iter().collect(),
                    revision_id: None, procedure_version_id: Some(pvid), status: Some("active".into()),
                    trust_tier: Some(trust), modality: None, polarity: None, confidence: None,
                    valid_interval: None, experiencer_id: None, binding_status: Some("compatible".into()),
                });
            }
        }
    }

    apply_personal_candidate_policy_and_reinforcement(conn, params, &mut all_candidates)?;
    all_candidates.sort_by(|a, b| {
        b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.confidence.unwrap_or(0.0).partial_cmp(&a.confidence.unwrap_or(0.0)).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut seen: HashSet<(String, Uuid)> = HashSet::new();
    all_candidates.retain(|c| seen.insert((c.item_kind.clone(), c.id)));
    Ok((all_candidates, snapshots))
}

impl RecallParams {
    pub fn from_input(input: &Value, default_space_id: Uuid, default_valid_at: &str) -> LocalResult<Self> {
        let query = input.get("query").and_then(Value::as_str).unwrap_or("").to_string();
        let space_ids: Vec<Uuid> = input
            .get("space_ids")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .filter_map(|s| Uuid::parse_str(s).ok())
            .collect();
        let space_ids = if space_ids.is_empty() { vec![default_space_id] } else { space_ids };

        let channels: Vec<String> = input
            .get("channels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .map(str::to_string)
            .collect();

        let top_k = input.get("top_k").and_then(Value::as_u64).unwrap_or(20).clamp(1, 200) as usize;
        let include_disputed = input.get("include_disputed").and_then(Value::as_bool).unwrap_or(false);
        let explain = input.get("explain").and_then(Value::as_bool).unwrap_or(false);

        let predicates: Vec<String> = input
            .get("predicates")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .map(str::to_string)
            .collect();

        let subject_entity_ids: Vec<Uuid> = input
            .get("subject_entity_ids")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .filter_map(|s| Uuid::parse_str(s).ok())
            .collect();

        let as_of = input.get("as_of");
        let known_at_raw = as_of.and_then(|a| a.get("known_at")).and_then(Value::as_str);
        let valid_at_raw = as_of.and_then(|a| a.get("valid_at")).and_then(Value::as_str);
        let known_at = match known_at_raw {
            Some(s) => Some(to_micros_input(s)?),
            None => None,
        };
        let valid_at = match valid_at_raw {
            Some(s) => Some(to_micros_input(s)?),
            None => None,
        };
        let reference_time = match input.get("reference_time").and_then(Value::as_str) {
            Some(s) => Some(to_micros_input(s)?),
            None => None,
        };
        let _ = default_valid_at;

        let memory_types: Vec<String> = input
            .get("memory_types")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .map(str::to_string)
            .collect();

        let include_expired = input.get("include_expired").and_then(Value::as_bool).unwrap_or(false);
        let max_sensitivity_rank = memtrace_core::memory_policy::max_sensitivity_rank_from_input(input).map_err(PersonalError::invalid_params)?;
        let access_reinforcement = input.get("access_reinforcement").and_then(Value::as_bool).unwrap_or(true);

        Ok(Self {
            query, space_ids, channels, top_k, include_disputed, explain, predicates, subject_entity_ids,
            valid_at, known_at, reference_time, memory_types, session_id: input.get("session_id").and_then(Value::as_str).map(str::to_string),
            branch_id: input.get("branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()),
            include_expired, max_sensitivity_rank, access_reinforcement,
        })
    }

    pub fn wants_channel(&self, name: &str) -> bool {
        self.channels.is_empty() || self.channels.iter().any(|c| c == name)
    }

    pub fn wants_item_kind(&self, kind: &str) -> bool {
        if self.memory_types.is_empty() {
            return true;
        }
        self.memory_types.iter().any(|m| m == kind)
    }
}

#[derive(Debug, Clone)]
pub struct RecalledItem {
    pub section: String,
    pub item_kind: String,
    pub id: Uuid,
    pub space_id: Uuid,
    pub text: String,
    pub score: f64,
    pub access_multiplier: f64,
    pub channels: BTreeMap<String, i64>,
    pub revision_id: Option<Uuid>,
    pub procedure_version_id: Option<Uuid>,
    pub status: Option<String>,
    pub trust_tier: Option<String>,
    pub modality: Option<String>,
    pub polarity: Option<String>,
    pub confidence: Option<f64>,
    pub valid_interval: Option<Value>,
    pub experiencer_id: Option<String>,
    pub binding_status: Option<String>,
}

impl RecalledItem {
    pub fn to_context_candidate(&self) -> ContextCandidate {
        ContextCandidate {
            item_kind: self.item_kind.clone(),
            section: self.section.clone(),
            id: self.id,
            space_id: self.space_id,
            text: self.text.clone(),
            score: self.score,
            channels: self.channels.clone(),
            revision_id: self.revision_id,
            procedure_version_id: self.procedure_version_id,
            status: self.status.clone(),
            trust_tier: self.trust_tier.clone(),
            modality: self.modality.clone(),
            polarity: self.polarity.clone(),
            confidence: self.confidence,
            valid_interval: self.valid_interval.clone(),
            experiencer_id: self.experiencer_id.clone(),
            binding_status: self.binding_status.clone(),
        }
    }

    pub fn to_context_item(&self) -> Value {
        self.to_context_candidate().to_context_item()
    }
}

/// Builds an injection-safe FTS5 MATCH expression: pre-tokenizes with `to_index_terms`,
/// strips punctuation via pre-tokenizer, double-quotes every token and escapes inner quotes.
pub fn build_fts5_match(query: &str, max_tokens: usize) -> String {
    let terms = to_index_terms(query);
    let toks: Vec<String> = terms
        .split_whitespace()
        .take(max_tokens.max(1))
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    if toks.is_empty() {
        return String::new();
    }
    toks.join(" OR ")
}

#[derive(Clone)]
struct FactRow {
    revision_id: Uuid,
    subject_entity_id: Uuid,
    predicate_id: String,
    object_entity_id: Option<String>,
    object_value_json: Option<String>,
    valid_from: String,
    valid_to: Option<String>,
    modality: String,
    polarity: String,
    confidence: f64,
    status: String,
}

fn fact_display_text(conn: &Connection, space_id: Uuid, predicate_id: &str, object_entity_id: Option<&str>, object_value_json: Option<&str>, content_fallback: &str) -> String {
    let obj_text = if let Some(oe) = object_entity_id {
        let nm: Option<String> = conn.query_row("SELECT canonical_name FROM entities WHERE space_id=?1 AND entity_id=?2", params![space_id.to_string(), oe], |r| r.get(0)).ok();
        nm.unwrap_or_else(|| oe.to_string())
    } else if let Some(ov) = object_value_json {
        match serde_json::from_str::<Value>(ov) {
            Ok(Value::String(s)) => s,
            Ok(v) => v.to_string(),
            Err(_) => ov.to_string(),
        }
    } else {
        content_fallback.to_string()
    };
    format!("{} = {}", predicate_id, obj_text)
}

pub fn branch_lineage_cutoffs(conn: &Connection, branch_id: Uuid, seq_cutoff: i64, known_at: Option<&str>) -> LocalResult<Vec<(Uuid, i64)>> {
    let mut chain = Vec::new();
    let mut cur_b = branch_id;
    let mut cur_cut = seq_cutoff;
    for _ in 0..32 {
        let row: Option<(Option<String>, Option<i64>)> = conn.query_row(
            "SELECT parent_branch_id, fork_parent_local_seq FROM branches WHERE branch_id=?1",
            params![cur_b.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).ok();
        let Some((parent_s, fork_seq)) = row else { break };
        if cur_cut > 0 {
            chain.push((cur_b, cur_cut));
        }
        let Some(p_s) = parent_s else { break };
        let Ok(p_bid) = Uuid::parse_str(&p_s) else { break };
        let mut p_cut = fork_seq.unwrap_or(cur_cut).min(cur_cut.max(1));
        if let Some(ka) = known_at {
            let p_known_cut: i64 = conn.query_row(
                "SELECT COALESCE(MAX(local_seq), 0) FROM space_commits WHERE branch_id=?1 AND committed_at<=?2",
                params![p_bid.to_string(), ka],
                |r| r.get(0),
            )?;
            p_cut = p_cut.min(p_known_cut);
        }
        cur_b = p_bid;
        cur_cut = p_cut;
    }
    Ok(chain)
}

fn load_valid_facts_for_space(
    conn: &Connection,
    space_id: Uuid,
    branch_id: Uuid,
    seq_cutoff: i64,
    valid_at_micros: &str,
    include_disputed: bool,
    known_at: Option<&str>,
) -> LocalResult<Vec<FactRow>> {
    let chain = branch_lineage_cutoffs(conn, branch_id, seq_cutoff, known_at)?;
    if chain.is_empty() {
        return Ok(Vec::new());
    }
    // Latest event overall per assertion <= cutoff gives transactional state at known_at (nearest branch in chain wins).
    let mut latest_state: HashMap<String, String> = HashMap::new();
    for (cbid, ccut) in &chain {
        let mut stmt = conn.prepare(
            "SELECT bae.assertion_id, bae.state FROM branch_assertion_events bae \
             JOIN (SELECT assertion_id, MAX(event_seq) AS mx FROM branch_assertion_events WHERE space_id=?1 AND branch_id=?2 AND event_seq<=?3 GROUP BY assertion_id) m \
             ON m.assertion_id=bae.assertion_id AND m.mx=bae.event_seq \
             WHERE bae.space_id=?1 AND bae.branch_id=?2",
        )?;
        let rows = stmt.query_map(params![space_id.to_string(), cbid.to_string(), *ccut], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for r in rows.flatten() {
            latest_state.entry(r.0).or_insert(r.1);
        }
    }

    // Candidate historical events with revisions known <= known_at and valid_from <= valid_at, newest commit first.
    type RawFactTuple = (String, i64, String, String, String, Option<String>, Option<String>, String, Option<String>, String, String, f64);
    let mut raw_all: Vec<(usize, i64, RawFactTuple)> = Vec::new();
    for (depth, (cbid, ccut)) in chain.iter().enumerate() {
        let mut stmt = conn.prepare(
            "SELECT bae.assertion_id, bae.event_seq, ar.revision_id, ar.subject_entity_id, ar.predicate_id, ar.object_entity_id, ar.object_value_json, \
                    ar.valid_from, ar.valid_to, ar.modality, ar.polarity, ar.confidence \
             FROM branch_assertion_events bae \
             JOIN assertion_revisions ar ON ar.revision_id = bae.revision_id AND ar.space_id = bae.space_id \
             WHERE bae.space_id=?1 AND bae.branch_id=?2 AND bae.event_seq<=?3 AND ar.valid_from<=?4",
        )?;
        let rows = stmt.query_map(params![space_id.to_string(), cbid.to_string(), *ccut, valid_at_micros], |r| {
            Ok((
                r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?,
                r.get::<_, String>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, Option<String>>(6)?,
                r.get::<_, String>(7)?, r.get::<_, Option<String>>(8)?, r.get::<_, String>(9)?, r.get::<_, String>(10)?,
                r.get::<_, f64>(11)?,
            ))
        })?;
        for r in rows.flatten() {
            raw_all.push((depth, r.1, r));
        }
    }
    raw_all.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));

    let mut chosen: HashMap<String, (String, FactRow)> = HashMap::new();
    for (_, _, r) in raw_all {
        let (aid_s, _seq, rid_s, subj_s, pred, oe_s, ov_json, vf, vt, moda, pol, conf) = r;
        let Some(state) = latest_state.get(&aid_s).cloned() else { continue };
        if state == "retracted" || state == "superseded" {
            continue;
        }
        if state == "disputed" && !include_disputed {
            continue;
        }
        if chosen.contains_key(&aid_s) {
            continue;
        }
        if let Some(vt_s) = &vt {
            if vt_s.as_str() <= valid_at_micros {
                continue;
            }
        }
        let Ok(revision_id) = Uuid::parse_str(&rid_s) else { continue };
        let Ok(subject_entity_id) = Uuid::parse_str(&subj_s) else { continue };
        chosen.insert(aid_s, (state.clone(), FactRow {
            revision_id, subject_entity_id, predicate_id: pred,
            object_entity_id: oe_s, object_value_json: ov_json,
            valid_from: vf, valid_to: vt, modality: moda,
            polarity: pol, confidence: conf, status: state,
        }));
    }

    let mut out: Vec<FactRow> = chosen.into_values().map(|(_, f)| f).collect();
    out.sort_by_key(|f| f.revision_id);
    let cand_keys: Vec<String> = out.iter().map(|f| f.revision_id.to_string()).collect();
    let drop_ids = fully_erased_supported_revision_ids(conn, space_id, &cand_keys)?;
    out.retain(|f| !drop_ids.contains(&f.revision_id.to_string()));
    Ok(out)
}

#[derive(Clone)]
struct EpRow {
    episode_id: Uuid,
    content_json: Option<String>,
    trust_tier: String,
    modality: String,
    polarity: String,
    experiencer_id: String,
    occurred_from: String,
    occurred_to: Option<String>,
    #[allow(dead_code)]
    reference_time: String,
}

fn load_episodes_for_space(conn: &Connection, space_id: Uuid, branch_id: Uuid, seq_cutoff: i64, valid_at_micros: &str) -> LocalResult<Vec<EpRow>> {
    if seq_cutoff < 1 {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT episode_id, content_json, trust_tier, modality, polarity, experiencer_id, occurred_from, occurred_to, reference_time, local_seq \
         FROM episodes WHERE space_id=?1 AND erased_at IS NULL AND local_seq<=?2 AND occurred_from<=?3 ORDER BY occurred_from DESC LIMIT 2000",
    )?;
    let _ = branch_id;
    let rows = stmt.query_map(params![space_id.to_string(), seq_cutoff, valid_at_micros], |r| {
        Ok((
            r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?,
            r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?,
            r.get::<_, String>(6)?, r.get::<_, Option<String>>(7)?, r.get::<_, String>(8)?, r.get::<_, i64>(9)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows.flatten() {
        if let Some(occ_to) = &r.7 {
            if occ_to.as_str() <= valid_at_micros {
                continue;
            }
        }
        let Ok(episode_id) = Uuid::parse_str(&r.0) else { continue };
        out.push(EpRow {
            episode_id, content_json: r.1, trust_tier: r.2, modality: r.3, polarity: r.4, experiencer_id: r.5,
            occurred_from: r.6, occurred_to: r.7, reference_time: r.8,
        });
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn graph_channel_ranked_ids(
    conn: &Connection,
    space_id: Uuid,
    query: &str,
    subject_entity_ids: &[Uuid],
    branch_id: Uuid,
    seq_cutoff: i64,
    valid_at_micros: &str,
    include_disputed: bool,
) -> LocalResult<Vec<String>> {
    let sid_s = space_id.to_string();
    let q_lower = query.to_lowercase();
    let mut estmt = conn.prepare("SELECT entity_id, canonical_name, merged_into_entity_id FROM entities WHERE space_id=?1")?;
    let erows = estmt.query_map(params![sid_s], |r| Ok((
        r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?,
    )))?;
    let mut all_entities: Vec<(String, String, Option<String>)> = Vec::new();
    let mut mi_map: HashMap<String, String> = HashMap::new();
    for r in erows.flatten() {
        if let Some(mi) = &r.2 {
            mi_map.insert(r.0.clone(), mi.clone());
        }
        all_entities.push(r);
    }
    let resolve_root = |start: &str| -> String {
        let mut cur = start.to_string();
        let mut visited = HashSet::new();
        visited.insert(cur.clone());
        for _ in 0..8 {
            match mi_map.get(&cur) {
                Some(next) if visited.insert(next.clone()) => cur = next.clone(),
                _ => break,
            }
        }
        cur
    };
    let mut merged_children_of: HashMap<String, Vec<String>> = HashMap::new();
    for (eid, _, mi) in &all_entities {
        if mi.is_some() {
            let rt = resolve_root(eid);
            merged_children_of.entry(rt).or_default().push(eid.clone());
        }
    }

    let mut seeds: HashSet<String> = HashSet::new();
    for (eid, cname, mi) in &all_entities {
        if mi.is_none() && cname.chars().count() >= 2 && q_lower.contains(&cname.to_lowercase()) {
            seeds.insert(eid.clone());
        }
    }
    let mut astmt = conn.prepare("SELECT a.entity_id, a.normalized_alias FROM entity_aliases a WHERE a.space_id=?1")?;
    let arows = astmt.query_map(params![sid_s], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for ar in arows.flatten() {
        if ar.1.chars().count() >= 2 && q_lower.contains(&ar.1.to_lowercase()) {
            seeds.insert(resolve_root(&ar.0));
        }
    }
    for s in subject_entity_ids {
        seeds.insert(resolve_root(&s.to_string()));
    }
    if seeds.is_empty() {
        return Ok(Vec::new());
    }

    let mut frontier: Vec<String> = seeds.iter().cloned().collect();
    for s in &seeds {
        if let Some(ch) = merged_children_of.get(s) {
            for c in ch {
                frontier.push(c.clone());
            }
        }
    }
    frontier.sort();
    frontier.dedup();
    frontier.truncate(1000);
    let mut visited_ents: HashSet<String> = frontier.iter().cloned().collect();
    let mut best_rank: HashMap<String, i64> = HashMap::new();

    for hop in 1..=2i64 {
        if frontier.is_empty() {
            break;
        }
        let ph = in_placeholders(frontier.len());
        let sql = format!(
            "SELECT revision_id, subject_entity_id, object_entity_id FROM assertion_revisions WHERE space_id=?1 AND (subject_entity_id IN ({ph}) OR object_entity_id IN ({ph})) ORDER BY revision_id ASC LIMIT 400"
        );
        let mut pv: Vec<rusqlite::types::Value> = vec![sid_s.clone().into()];
        for e in &frontier { pv.push(e.clone().into()); }
        for e in &frontier { pv.push(e.clone().into()); }
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(pv), |r| Ok((
            r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?,
        )))?;
        let mut next_frontier: Vec<String> = Vec::new();
        for (pos, r) in rows.flatten().enumerate() {
            let (rid, subj, obj) = r;
            let score = memtrace_core::memory_policy::entity_hop_rank(hop, pos as i64);
            best_rank.entry(rid).and_modify(|cur| { if score < *cur { *cur = score; } }).or_insert(score);
            if visited_ents.insert(subj.clone()) {
                next_frontier.push(subj);
            }
            if let Some(oe) = obj {
                if visited_ents.insert(oe.clone()) {
                    next_frontier.push(oe);
                }
            }
        }
        next_frontier.sort();
        next_frontier.dedup();
        next_frontier.truncate(1000);
        frontier = next_frontier;
    }

    let mut ordered: Vec<(i64, String)> = best_rank.into_iter().map(|(rid, sc)| (sc, rid)).collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let cand_rids: Vec<String> = ordered.into_iter().map(|(_, rid)| rid).collect();
    if cand_rids.is_empty() {
        return Ok(Vec::new());
    }
    let valid_ids = valid_fact_revision_ids(conn, space_id, branch_id, seq_cutoff, valid_at_micros, include_disputed, &cand_rids)?;
    Ok(cand_rids.into_iter().filter(|rid| valid_ids.contains(rid)).collect())
}

fn apply_personal_candidate_policy_and_reinforcement(
    conn: &Connection,
    params: &RecallParams,
    items: &mut Vec<RecalledItem>,
) -> LocalResult<()> {
    let keys: Vec<crate::memory_policy::PolicyItemKey> = items.iter().map(|c| (c.space_id, c.item_kind.clone(), c.id)).collect();
    let allowed = crate::memory_policy::filter_allowed_items(conn, &keys, params.include_expired, params.max_sensitivity_rank)?;
    items.retain(|c| allowed.contains(&(c.space_id, c.item_kind.clone(), c.id)));
    if params.access_reinforcement {
        let rem_keys: Vec<crate::memory_policy::PolicyItemKey> = items.iter().map(|c| (c.space_id, c.item_kind.clone(), c.id)).collect();
        let mults = crate::memory_policy::load_access_multipliers(conn, &rem_keys, true)?;
        for c in items.iter_mut() {
            let m = mults.get(&(c.space_id, c.item_kind.clone(), c.id)).copied().unwrap_or(1.0);
            c.access_multiplier = m;
            c.score *= m;
        }
    }
    Ok(())
}

pub fn recall_search(conn: &Connection, params: &RecallParams, query_vector: Option<&[f32]>) -> LocalResult<(Vec<RecalledItem>, Vec<Value>)> {
    if params.known_at.is_none() && params.valid_at.is_none() {
        return recall_search_current_fast(conn, params, query_vector);
    }
    let mut all_candidates: Vec<RecalledItem> = Vec::new();
    let mut snapshots: Vec<Value> = Vec::new();

    for sid in &params.space_ids {
        let (default_bid, head_seq, _head_cid): (String, i64, String) = conn
            .query_row(
                "SELECT s.default_branch_id, b.head_local_seq, b.head_commit_id FROM spaces s JOIN branches b ON b.branch_id=s.default_branch_id WHERE s.space_id=?1",
                params![sid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|_| PersonalError::not_found(format!("space {sid} not found")))?;
        let default_bid_u = Uuid::parse_str(&default_bid).map_err(|_| PersonalError::internal("bad default branch uuid"))?;
        let branch_id = params.branch_id_for_space(conn, *sid, default_bid_u)?;

        let seq_cutoff: i64 = if let Some(kat) = &params.known_at {
            conn.query_row(
                "SELECT COALESCE(MAX(local_seq), 0) FROM space_commits WHERE branch_id=?1 AND committed_at<=?2",
                params![branch_id.to_string(), kat],
                |r| r.get(0),
            )?
        } else {
            head_seq
        };

        // Snapshot for the evaluated point on the default/queried branch.
        let snap_cid: Option<String> = conn.query_row(
            "SELECT commit_id FROM space_commits WHERE branch_id=?1 AND local_seq<=?2 ORDER BY local_seq DESC LIMIT 1",
            params![branch_id.to_string(), seq_cutoff.max(1)],
            |r| r.get(0),
        ).ok();
        if let Some(cid) = snap_cid {
            snapshots.push(serde_json::json!({
                "space_id": sid.to_string(), "branch_id": branch_id.to_string(), "commit_id": cid, "local_seq": seq_cutoff,
            }));
        }

        let valid_at = params.valid_at.clone().or_else(|| params.reference_time.clone()).unwrap_or_else(now_micros);

        // 1. Facts (semantic)
        if params.wants_item_kind("semantic") || params.wants_item_kind("fact") {
            let facts = load_valid_facts_for_space(conn, *sid, branch_id, seq_cutoff, &valid_at, params.include_disputed, params.known_at.as_deref())?;
            let mut rank_map: HashMap<String, BTreeMap<String, i64>> = HashMap::new();

            let fact_valid_ids: HashSet<String> = facts.iter().map(|f| f.revision_id.to_string()).collect();

            // bm25 channel
            if params.wants_channel("bm25") {
                let fts_q = build_fts5_match(&params.query, 64);
                if !fts_q.is_empty() {
                    let valid_ids = &fact_valid_ids;
                    let mut stmt = conn.prepare(
                        "SELECT s.item_id FROM items_fts JOIN search_docs s ON s.doc_id=items_fts.rowid \
                         WHERE items_fts MATCH ?1 AND s.item_kind IN ('fact', 'episode_fact') ORDER BY bm25(items_fts, 3.0, 1.0) ASC LIMIT 500",
                    )?;
                    let ids: Vec<String> = stmt.query_map(params![fts_q], |r| r.get(0))?.flatten().collect();
                    let mut rk = 0i64;
                    for id in ids {
                        if !valid_ids.contains(&id) {
                            continue;
                        }
                        rk += 1;
                        rank_map.entry(id).or_default().insert("bm25".into(), rk);
                        if rk >= 100 {
                            break;
                        }
                    }
                }
            }

            // dense channel (only vectors matching active profile fingerprint + dim!)
            if params.wants_channel("dense") {
                let prof_json = crate::db::meta_get(conn, "embedding_profile_json")?.unwrap_or_default();
                let prof = serde_json::from_str::<memtrace_core::embed::EmbeddingProfile>(&prof_json).ok();
                if let Some(prof) = prof {
                    let valid_ids = &fact_valid_ids;
                    let q_emb: &[f32] = query_vector.filter(|v| v.len() == prof.dim as usize).unwrap_or(&[]);
                    if q_emb.len() == prof.dim as usize && !q_emb.is_empty() {
                        let mut stmt = conn.prepare(
                            "SELECT item_id, vector_le_f32 FROM embeddings WHERE item_kind IN ('fact', 'episode_fact') AND model_profile_id=?1 AND model_fingerprint=?2 AND dim=?3",
                        )?;
                        let mut qit = stmt.query(params![prof.model_profile_id, prof.fingerprint_sha256, prof.dim as i64])?;
                        let mut scored: Vec<(String, f32)> = Vec::new();
                        while let Some(row) = qit.next()? {
                            let id_s: &str = match row.get_ref(0) {
                                Ok(rusqlite::types::ValueRef::Text(bytes)) => std::str::from_utf8(bytes).unwrap_or(""),
                                _ => continue,
                            };
                            if id_s.is_empty() || !valid_ids.contains(id_s) {
                                continue;
                            }
                            if let Ok(rusqlite::types::ValueRef::Blob(blob)) = row.get_ref(1) {
                                if let Some(dot) = dot_le_blob(blob, q_emb) {
                                    if dot > 0.05 {
                                        scored.push((id_s.to_string(), dot));
                                    }
                                }
                            }
                        }
                        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                        for (idx, (id, _)) in scored.into_iter().take(50).enumerate() {
                            rank_map.entry(id).or_default().insert("dense".into(), (idx + 1) as i64);
                        }
                    }
                }
            }

            // time channel (recency / proximity to reference time)
            if params.wants_channel("time") {
                let mut by_time: Vec<&FactRow> = facts.iter().collect();
                by_time.sort_by(|a, b| b.valid_from.cmp(&a.valid_from));
                for (idx, f) in by_time.into_iter().take(20).enumerate() {
                    rank_map.entry(f.revision_id.to_string()).or_default().insert("time".into(), (idx + 1) as i64);
                }
            }

            // graph channel: alias/canonical seed + subject/object 1-2 hop BFS (aligned with Server)
            if params.wants_channel("graph") {
                let ranked = graph_channel_ranked_ids(conn, *sid, &params.query, &params.subject_entity_ids, branch_id, seq_cutoff, &valid_at, params.include_disputed)?;
                let mut gk = 0i64;
                for id in ranked {
                    if !fact_valid_ids.contains(&id) { continue; }
                    gk += 1;
                    rank_map.entry(id).or_default().insert("graph".into(), gk);
                }
            }

            // Map query-time predicates filter/boost
            for f in &facts {
                if !params.predicates.is_empty() && !params.predicates.contains(&f.predicate_id) {
                    continue;
                }
                if !params.subject_entity_ids.is_empty() && !params.subject_entity_ids.contains(&f.subject_entity_id) {
                    continue;
                }
                let Some(ch) = rank_map.get(&f.revision_id.to_string()).cloned() else { continue };
                if ch.is_empty() {
                    continue;
                }
                let mut pairs: Vec<(&str, Option<i64>, f64)> = Vec::new();
                for (name, w) in [
                    ("bm25", DEFAULT_FACT_RRF_WEIGHTS.bm25),
                    ("dense", DEFAULT_FACT_RRF_WEIGHTS.dense),
                    ("graph", DEFAULT_FACT_RRF_WEIGHTS.graph),
                    ("time", DEFAULT_FACT_RRF_WEIGHTS.time),
                ] {
                    pairs.push((name, ch.get(name).copied(), w));
                }
                let (rrf, ch_clean) = fuse_rrf_weighted(&pairs);
                if ch_clean.is_empty() {
                    continue;
                }
                let boost = if params.predicates.contains(&f.predicate_id) { 1.25 } else { 1.0 };
                let iv = valid_interval_json(&f.valid_from, f.valid_to.as_deref());
                all_candidates.push(RecalledItem {
                    access_multiplier: 1.0,
                    section: "facts".into(), item_kind: "semantic".into(), id: f.revision_id, space_id: *sid,
                    text: fact_display_text(conn, *sid, &f.predicate_id, f.object_entity_id.as_deref(), f.object_value_json.as_deref(), ""), score: rrf * boost, channels: ch_clean,
                    revision_id: Some(f.revision_id), procedure_version_id: None,
                    status: Some(f.status.clone()), trust_tier: None, modality: Some(f.modality.clone()),
                    polarity: Some(f.polarity.clone()), confidence: Some(f.confidence), valid_interval: Some(iv),
                    experiencer_id: None, binding_status: None,
                });
            }
        }

        // 2. Episodes (episodic)
        if params.wants_item_kind("episodic") || params.wants_item_kind("episode") {
            let eps = load_episodes_for_space(conn, *sid, branch_id, seq_cutoff, &valid_at)?;
            let mut rank_map: HashMap<String, BTreeMap<String, i64>> = HashMap::new();
            let ep_valid_ids: HashSet<String> = eps.iter().map(|e| e.episode_id.to_string()).collect();

            if params.wants_channel("bm25") {
                let fts_q = build_fts5_match(&params.query, 64);
                if !fts_q.is_empty() {
                    let valid_ids = &ep_valid_ids;
                    let mut stmt = conn.prepare(
                        "SELECT s.item_id FROM items_fts JOIN search_docs s ON s.doc_id=items_fts.rowid \
                         WHERE items_fts MATCH ?1 AND s.item_kind='episode' ORDER BY bm25(items_fts, 1.0, 1.0) ASC LIMIT 500",
                    )?;
                    let ids: Vec<String> = stmt.query_map(params![fts_q], |r| r.get(0))?.flatten().collect();
                    let mut rk = 0i64;
                    for id in ids {
                        if !valid_ids.contains(&id) {
                            continue;
                        }
                        rk += 1;
                        rank_map.entry(id).or_default().insert("bm25".into(), rk);
                        if rk >= 80 {
                            break;
                        }
                    }
                }
            }

            if params.wants_channel("dense") {
                let prof_json = crate::db::meta_get(conn, "embedding_profile_json")?.unwrap_or_default();
                if let Ok(prof) = serde_json::from_str::<memtrace_core::embed::EmbeddingProfile>(&prof_json) {
                    let valid_ids = &ep_valid_ids;
                    let q_emb: &[f32] = query_vector.filter(|v| v.len() == prof.dim as usize).unwrap_or(&[]);
                    if q_emb.len() == prof.dim as usize && !q_emb.is_empty() {
                        let mut stmt = conn.prepare(
                            "SELECT item_id, vector_le_f32 FROM embeddings WHERE item_kind='episode' AND model_profile_id=?1 AND model_fingerprint=?2 AND dim=?3",
                        )?;
                        let mut qit = stmt.query(params![prof.model_profile_id, prof.fingerprint_sha256, prof.dim as i64])?;
                        let mut scored: Vec<(String, f32)> = Vec::new();
                        while let Some(row) = qit.next()? {
                            let id_s: &str = match row.get_ref(0) {
                                Ok(rusqlite::types::ValueRef::Text(bytes)) => std::str::from_utf8(bytes).unwrap_or(""),
                                _ => continue,
                            };
                            if id_s.is_empty() || !valid_ids.contains(id_s) {
                                continue;
                            }
                            if let Ok(rusqlite::types::ValueRef::Blob(blob)) = row.get_ref(1) {
                                if let Some(dot) = dot_le_blob(blob, q_emb) {
                                    if dot > 0.05 {
                                        scored.push((id_s.to_string(), dot));
                                    }
                                }
                            }
                        }
                        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                        for (idx, (id, _)) in scored.into_iter().take(50).enumerate() {
                            rank_map.entry(id).or_default().insert("dense".into(), (idx + 1) as i64);
                        }
                    }
                }
            }

            for e in &eps {
                let Some(ch) = rank_map.get(&e.episode_id.to_string()).cloned() else { continue };
                if ch.is_empty() {
                    continue;
                }
                let pairs = [
                    ("bm25", ch.get("bm25").copied(), DEFAULT_EPISODIC_RRF_WEIGHTS.bm25),
                    ("dense", ch.get("dense").copied(), DEFAULT_EPISODIC_RRF_WEIGHTS.dense),
                ];
                let (rrf, ch_clean) = fuse_rrf_weighted(&pairs);
                if ch_clean.is_empty() {
                    continue;
                }
                let ep_text = e.content_json.as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| v.get("inline_text").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default();
                all_candidates.push(RecalledItem {
                    access_multiplier: 1.0,
                    section: "episodes".into(), item_kind: "episodic".into(), id: e.episode_id, space_id: *sid,
                    text: ep_text, score: rrf, channels: ch_clean,
                    revision_id: None, procedure_version_id: None, status: None,
                    trust_tier: Some(e.trust_tier.clone()), modality: Some(e.modality.clone()),
                    polarity: Some(e.polarity.clone()), confidence: None,
                    valid_interval: Some(valid_interval_json(&e.occurred_from, e.occurred_to.as_deref())),
                    experiencer_id: Some(e.experiencer_id.clone()), binding_status: None,
                });
            }
        }

        // 3. Context blocks (core_blocks) when space / matching
        if params.wants_item_kind("context_block") || params.wants_item_kind("core_block") {
            let mut stmt = conn.prepare("SELECT block_id, label, content, pinned FROM context_blocks WHERE space_id=?1 AND (scope <> 'session' OR (?2 IS NOT NULL AND session_id=?2)) ORDER BY pinned DESC, updated_at DESC LIMIT 20")?;
            let brows: Vec<(String, String, String, i64)> = stmt.query_map(params![sid.to_string(), params.session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.flatten().collect();
            for (idx, (bid_s, label, content, pinned)) in brows.into_iter().enumerate() {
                let Ok(bid) = Uuid::parse_str(&bid_s) else { continue };
                let rk = (idx + 1) as i64;
                let score = if pinned != 0 { 2.0 } else { memtrace_core::context_pack::rrf_score_from_rank(rk, 1.0) };
                all_candidates.push(RecalledItem {
                    access_multiplier: 1.0,
                    section: "core_blocks".into(), item_kind: "context_block".into(), id: bid, space_id: *sid,
                    text: format!("[{label}] {content}"), score, channels: [("context_block".into(), rk)].into_iter().collect(),
                    revision_id: None, procedure_version_id: None, status: None, trust_tier: None, modality: None,
                    polarity: None, confidence: None, valid_interval: None, experiencer_id: None, binding_status: None,
                });
            }
        }

        // 4. Procedures (procedural, active only) matched by text or binding query
        if params.wants_item_kind("procedural") || params.wants_item_kind("procedure") {
            let q_terms: Vec<String> = to_index_terms(&params.query).split_whitespace().map(str::to_string).collect();
            let mut stmt = conn.prepare(
                "SELECT procedure_version_id, name, display_description, origin_trust_tier FROM procedure_versions WHERE space_id=?1 AND status='active' ORDER BY version_seq DESC LIMIT 50",
            )?;
            let prows: Vec<(String, String, String, String)> = stmt.query_map(params![sid.to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.flatten().collect();
            let mut rk = 0i64;
            for (pvid_s, name, desc, trust) in prows {
                let hay = format!("{} {}", name, desc).to_lowercase();
                let matched = q_terms.is_empty() || q_terms.iter().any(|t| !t.is_empty() && hay.contains(t));
                if !matched {
                    continue;
                }
                rk += 1;
                let Ok(pvid) = Uuid::parse_str(&pvid_s) else { continue };
                all_candidates.push(RecalledItem {
                    access_multiplier: 1.0,
                    section: "procedures".into(), item_kind: "procedural".into(), id: pvid, space_id: *sid,
                    text: format!("[{name}] {desc}"), score: memtrace_core::context_pack::rrf_score_from_rank(rk, 1.0),
                    channels: [("procedural".into(), rk)].into_iter().collect(),
                    revision_id: None, procedure_version_id: Some(pvid), status: Some("active".into()),
                    trust_tier: Some(trust), modality: None, polarity: None, confidence: None,
                    valid_interval: None, experiencer_id: None, binding_status: Some("compatible".into()),
                });
            }
        }
    }

    apply_personal_candidate_policy_and_reinforcement(conn, params, &mut all_candidates)?;
    all_candidates.sort_by(|a, b| {
        b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.confidence.unwrap_or(0.0).partial_cmp(&a.confidence.unwrap_or(0.0)).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut seen: HashSet<(String, Uuid)> = HashSet::new();
    all_candidates.retain(|c| seen.insert((c.item_kind.clone(), c.id)));

    Ok((all_candidates, snapshots))
}

impl RecallParams {
    fn branch_id_for_space(&self, conn: &Connection, space_id: Uuid, default_bid: Uuid) -> LocalResult<Uuid> {
        if let Some(bid) = self.branch_id {
            let ok: i64 = conn.query_row(
                "SELECT COUNT(*) FROM branches WHERE space_id=?1 AND branch_id=?2",
                params![space_id.to_string(), bid.to_string()],
                |r| r.get(0),
            )?;
            if ok == 0 {
                return Err(PersonalError::not_found(format!("branch {bid} not in space {space_id}")));
            }
            return Ok(bid);
        }
        Ok(default_bid)
    }
}

pub fn valid_interval_json(from_micros: &str, to_micros: Option<&str>) -> Value {
    let fmt = |s: &str| -> String {
        crate::db::parse_dt(s)
            .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
            .unwrap_or_else(|_| s.to_string())
    };
    let to_v = match to_micros {
        Some(s) => serde_json::json!(fmt(s)),
        None => Value::Null,
    };
    serde_json::json!({"from": fmt(from_micros), "to": to_v})
}

pub fn build_causal_token_for_snapshots(snapshots: &[Value]) -> String {
    use base64::Engine as _;
    let token = serde_json::json!({"v": 1, "issued_at": Utc::now().to_rfc3339(), "snapshots": snapshots});
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&token).unwrap_or_default())
}


/// Coarse per-stage timing profiler for candidate-first recall (called by benchmarks/tests, not hot path).
/// Pruned FTS token candidates: drops isolated single CJK chars when bigrams exist and tiny pure-digit fragments.
fn build_fts5_match_pruned_v1(query: &str) -> String {
    let terms = to_index_terms(query);
    let all: Vec<&str> = terms.split_whitespace().collect();
    let has_cjk_pair = all.iter().any(|t| t.chars().count() == 2 && t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)));
    let mut keep: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for t in all {
        let cjk_n = t.chars().filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c)).count();
        let digits_only = t.chars().all(|c| c.is_ascii_digit());
        let n_chars = t.chars().count();
        if has_cjk_pair && cjk_n == 1 && n_chars == 1 { continue; }
        if digits_only && n_chars < 4 { continue; }
        if n_chars < 2 { continue; }
        let esc = format!("\"{}\"", t.replace('"', "\"\""));
        if seen.insert(esc.clone()) { keep.push(esc); }
        if keep.len() >= 32 { break; }
    }
    if keep.is_empty() {
        return build_fts5_match(query, 64);
    }
    keep.join(" OR ")
}

/// Whole-token variant: for ASCII snake/kebab words keep full word + long parts (>=4 chars); CJK bigrams + non-singleton Han runs.
fn build_fts5_match_pruned_v2(query: &str) -> String {
    let terms = to_index_terms(query);
    let all_toks: Vec<&str> = terms.split_whitespace().collect();
    let mut keep: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for w in all_toks {
        let has_cjk = w.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
        let n = w.chars().count();
        if has_cjk && n < 2 { continue; }
        if !has_cjk && n < 4 { continue; }
        if seen.insert(w.to_string()) { keep.push(w.to_string()); }
        if keep.len() >= 24 { break; }
    }
    if keep.is_empty() { return build_fts5_match(query, 64); }
    keep.join(" OR ")
}

/// Coarse per-stage timing profiler for candidate-first recall (called by benchmarks/tests, not hot path).
pub fn profile_recall_substeps(conn: &Connection, params: &RecallParams, query_vector: Option<&[f32]>) -> LocalResult<Value> {
    use std::time::Instant;
    let mut out = serde_json::Map::new();
    let t_all = Instant::now();
    let _ = recall_search(conn, params, query_vector)?;
    out.insert("recall_search_full_call_ms".into(), serde_json::json!(((t_all.elapsed().as_secs_f64() * 1000.0) * 100.0).round() / 100.0));

    for (label, ch) in [("recall_search_bm25_only_call_ms", "bm25"), ("recall_search_dense_only_call_ms", "dense")] {
        let j = params_to_json_for_channels(params, &[ch]);
        let rp = RecallParams::from_input(&j, params.space_ids[0], &params.reference_time.clone().unwrap_or_else(now_micros))?;
        let t = Instant::now();
        let _ = recall_search(conn, &rp, query_vector)?;
        out.insert(label.into(), serde_json::json!(((t.elapsed().as_secs_f64() * 1000.0) * 100.0).round() / 100.0));
    }

    let sid = params.space_ids[0];
    let default_bid: String = conn.query_row("SELECT default_branch_id FROM spaces WHERE space_id=?1", params![sid.to_string()], |r| r.get(0))?;
    let branch_id = params.branch_id_for_space(conn, sid, Uuid::parse_str(&default_bid).unwrap_or_default())?;
    let seq_cutoff: i64 = conn.query_row("SELECT head_local_seq FROM branches WHERE branch_id=?1", params![branch_id.to_string()], |r| r.get(0))?;
    let valid_at = params.reference_time.clone().unwrap_or_else(now_micros);
    let fts_q = build_fts5_match(&params.query, 64);

    if !fts_q.is_empty() {
        let mut stmt = conn.prepare("SELECT s.item_id FROM items_fts JOIN search_docs s ON s.doc_id=items_fts.rowid WHERE items_fts MATCH ?1 AND s.item_kind='episode' ORDER BY bm25(items_fts, 1.0, 1.0) ASC LIMIT 20")?;
        let t = Instant::now();
        let base_top: Vec<String> = stmt.query_map(params![fts_q], |r| r.get(0))?.flatten().collect();
        let base20_ms = t.elapsed().as_secs_f64() * 1000.0;
        drop(stmt);

        for (tag, mq) in [("cur", fts_q.clone()), ("v1", build_fts5_match_pruned_v1(&params.query)), ("v2", build_fts5_match_pruned_v2(&params.query))] {
            let mut st = conn.prepare("SELECT s.item_id FROM items_fts JOIN search_docs s ON s.doc_id=items_fts.rowid WHERE items_fts MATCH ?1 AND s.item_kind='episode' ORDER BY bm25(items_fts, 1.0, 1.0) ASC LIMIT 500")?;
            let t2 = Instant::now();
            let eids: Vec<String> = st.query_map(params![mq], |r| r.get(0))?.flatten().collect();
            out.insert(format!("fts_ep_sql_{tag}_ms"), serde_json::json!((t2.elapsed().as_secs_f64() * 100000.0).round() / 100.0));
            drop(st);
            out.insert(format!("fts_ep_ids_{tag}"), serde_json::json!(eids.len()));
            if tag != "cur" {
                let t3 = Instant::now();
                let _ = valid_episode_ids_for_ids(conn, sid, seq_cutoff, &valid_at, &eids)?;
                out.insert(format!("ep_valid_for_{tag}_500_ms"), serde_json::json!((t3.elapsed().as_secs_f64() * 100000.0).round() / 100.0));
                // Top-20 overlap against cur formulation.
                let mut st20 = conn.prepare("SELECT s.item_id FROM items_fts JOIN search_docs s ON s.doc_id=items_fts.rowid WHERE items_fts MATCH ?1 AND s.item_kind='episode' ORDER BY bm25(items_fts, 1.0, 1.0) ASC LIMIT 20")?;
                let top: Vec<String> = st20.query_map(params![mq], |r| r.get(0))?.flatten().collect();
                let shared = top.iter().filter(|id| base_top.contains(id)).count();
                out.insert(format!("fts_ep_top20_overlap_vs_cur_{tag}"), serde_json::json!(shared));
            }
        }
        out.insert("fts_ep_base20_ms".into(), serde_json::json!((base20_ms * 100.0).round() / 100.0));

        let t = Instant::now();
        let mut st = conn.prepare("SELECT s.item_id FROM items_fts JOIN search_docs s ON s.doc_id=items_fts.rowid WHERE items_fts MATCH ?1 AND s.item_kind IN ('fact', 'episode_fact') ORDER BY bm25(items_fts, 3.0, 1.0) ASC LIMIT 500")?;
        let fids: Vec<String> = st.query_map(params![fts_q], |r| r.get(0))?.flatten().collect();
        out.insert("fts_facts_sql_ms".into(), serde_json::json!((t.elapsed().as_secs_f64() * 100000.0).round() / 100.0));
        drop(st);
        out.insert("fts_facts_limit_ids".into(), serde_json::json!(fids.len()));

        let t = Instant::now();
        let _ = load_valid_facts_by_ids(conn, sid, branch_id, seq_cutoff, &valid_at, params.include_disputed, &fids)?;
        out.insert("fact_detail_load_after_fts500_ms".into(), serde_json::json!((t.elapsed().as_secs_f64() * 100000.0).round() / 100.0));

        let t = Instant::now();
        let _ = valid_fact_revision_ids(conn, sid, branch_id, seq_cutoff, &valid_at, params.include_disputed, &fids)?;
        out.insert("fact_valid_ids_500_ms".into(), serde_json::json!((t.elapsed().as_secs_f64() * 100000.0).round() / 100.0));
    }

    if let Some(qv) = query_vector {
        let t = Instant::now();
        let ftop = dense_top_candidate_ids(conn, "item_kind IN ('fact', 'episode_fact')", qv, 2000)?;
        out.insert("fact_dense_heap_top2000_ms".into(), serde_json::json!((t.elapsed().as_secs_f64() * 100000.0).round() / 100.0));

        let t = Instant::now();
        let _ = valid_fact_revision_ids(conn, sid, branch_id, seq_cutoff, &valid_at, params.include_disputed, &ftop)?;
        out.insert("fact_valid_narrow_2000_ms".into(), serde_json::json!((t.elapsed().as_secs_f64() * 100000.0).round() / 100.0));

        let t = Instant::now();
        let etop = dense_top_candidate_ids(conn, "item_kind='episode'", qv, 2000)?;
        out.insert("ep_dense_heap_top2000_ms".into(), serde_json::json!((t.elapsed().as_secs_f64() * 100000.0).round() / 100.0));

        let t = Instant::now();
        let _ = valid_episode_ids_for_ids(conn, sid, seq_cutoff, &valid_at, &etop)?;
        out.insert("ep_valid_narrow_2000_ms".into(), serde_json::json!((t.elapsed().as_secs_f64() * 100000.0).round() / 100.0));
    }

    let t_t = Instant::now();
    {
        let mut stmt = conn.prepare("SELECT ar.revision_id FROM assertion_revisions ar WHERE ar.space_id=?1 AND ar.valid_from<=?2 ORDER BY ar.valid_from DESC, ar.revision_id ASC LIMIT 200")?;
        let ids: Vec<String> = stmt.query_map(params![sid.to_string(), valid_at], |r| r.get(0))?.flatten().collect();
        drop(stmt);
        let _ = valid_fact_revision_ids(conn, sid, branch_id, seq_cutoff, &valid_at, params.include_disputed, &ids)?;
    }
    out.insert("time_channel_total_ms".into(), serde_json::json!((t_t.elapsed().as_secs_f64() * 100000.0).round() / 100.0));

    Ok(Value::Object(out))
}

fn params_to_json_for_channels(params: &RecallParams, channels: &[&str]) -> Value {
    serde_json::json!({
        "query": params.query,
        "channels": channels,
        "top_k": params.top_k,
        "include_disputed": params.include_disputed,
        "memory_types": params.memory_types,
        "reference_time": params.reference_time,
    })
}

