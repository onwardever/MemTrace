use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use memtrace_core::types::ScopeName;

use crate::engine::Engine;
use crate::error::{StoreError, SResult};
use crate::AuthContext;

const ASSERTION_STATES: [&str; 7] = [
    "active", "corroborated", "contested", "disputed", "superseded", "retracted", "candidate",
];
const JOB_STATUSES: [&str; 7] = [
    "queued", "leased", "running", "succeeded", "failed", "dead_letter", "cancelled",
];
const PROPOSAL_STATUSES: [&str; 5] = ["pending", "approved", "rejected", "applied", "expired"];
const SOURCE_KINDS: [&str; 7] = [
    "user_direct", "tool_verified", "system_of_record", "assistant_inferred", "peer_agent", "external_doc", "web_untrusted",
];
const TRUST_TIERS: [&str; 6] = [
    "owner_verified", "authoritative_system", "trusted_first_party", "verified_tool", "peer_agent", "external_untrusted",
];

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct EpisodeListParams {
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    pub session_id: Option<String>,
    pub actor_id: Option<String>,
    pub experiencer_id: Option<String>,
    pub source_kind: Option<String>,
    pub trust_tier: Option<String>,
    pub sensitivity: Option<String>,
    pub modality: Option<String>,
    pub q: Option<String>,
    pub include_erased: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct AssertionListParams {
    pub branch_id: Option<String>,
    pub state: Option<String>,
    pub subject_entity_id: Option<String>,
    pub predicate_id: Option<String>,
    pub q: Option<String>,
    pub modality: Option<String>,
    pub polarity: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProcedureListParams {
    pub status: Option<String>,
    pub kind: Option<String>,
    pub risk_tier: Option<String>,
    pub q: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProposalListParams {
    pub status: Option<String>,
    pub kind: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ConflictSetListParams {
    pub status: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct JobListParams {
    pub status: Option<String>,
    pub kind: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SummaryParams {
    pub branch_id: Option<String>,
}

fn opt_non_empty(s: Option<&str>, max_chars: usize) -> Option<String> {
    s.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| v.chars().take(max_chars).collect())
}

fn validate_opt_in(val: Option<&str>, allowed: &[&str], field: &str) -> SResult<Option<String>> {
    match opt_non_empty(val, 128) {
        Some(v) => {
            if allowed.contains(&v.as_str()) {
                Ok(Some(v))
            } else {
                Err(StoreError::invalid_params(format!("invalid {field}: {v}")))
            }
        }
        None => Ok(None),
    }
}

fn parse_csv_enum(val: Option<&str>, allowed: &[&str], field: &str) -> SResult<Option<Vec<String>>> {
    let Some(raw) = val.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if raw.eq_ignore_ascii_case("all") {
        return Ok(Some(allowed.iter().map(|s| s.to_string()).collect()));
    }
    let mut out = Vec::new();
    for part in raw.split(',') {
        let p = part.trim();
        if !allowed.contains(&p) {
            return Err(StoreError::invalid_params(format!("invalid {field} value '{p}'")));
        }
        if !out.contains(&p.to_string()) {
            out.push(p.to_string());
        }
    }
    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

fn opt_uuid(s: Option<&str>, field: &str) -> SResult<Option<Uuid>> {
    match opt_non_empty(s, 64) {
        Some(v) => Uuid::parse_str(&v)
            .map(Some)
            .map_err(|_| StoreError::invalid_params(format!("invalid uuid for {field}"))),
        None => Ok(None),
    }
}

fn clamp_limit(v: Option<i64>, default: i64) -> i64 {
    v.unwrap_or(default).clamp(1, 200)
}

fn encode_cursor(v: &Value) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(v).unwrap_or_default())
}

fn decode_ts_uuid_cursor(s: Option<&str>) -> SResult<(Option<DateTime<Utc>>, Option<Uuid>)> {
    let Some(raw) = s.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok((None, None));
    };
    let bytes = URL_SAFE_NO_PAD.decode(raw.as_bytes()).map_err(|_| StoreError::invalid_params("invalid cursor encoding"))?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| StoreError::invalid_params("invalid cursor payload"))?;
    let arr = v.as_array().filter(|a| a.len() == 2).ok_or_else(|| StoreError::invalid_params("malformed cursor"))?;
    let ts_s = arr[0].as_str().ok_or_else(|| StoreError::invalid_params("invalid cursor timestamp"))?;
    let ts = DateTime::parse_from_rfc3339(ts_s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|_| StoreError::invalid_params("invalid cursor timestamp format"))?;
    let id = Uuid::parse_str(arr[1].as_str().unwrap_or("")).map_err(|_| StoreError::invalid_params("invalid cursor id"))?;
    Ok((Some(ts), Some(id)))
}

fn decode_text_uuid_cursor(s: Option<&str>) -> SResult<(Option<String>, Option<Uuid>)> {
    let Some(raw) = s.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok((None, None));
    };
    let bytes = URL_SAFE_NO_PAD.decode(raw.as_bytes()).map_err(|_| StoreError::invalid_params("invalid cursor encoding"))?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| StoreError::invalid_params("invalid cursor payload"))?;
    let arr = v.as_array().filter(|a| a.len() == 2).ok_or_else(|| StoreError::invalid_params("malformed cursor"))?;
    let txt = arr[0].as_str().map(str::to_string).ok_or_else(|| StoreError::invalid_params("invalid cursor text"))?;
    let id = Uuid::parse_str(arr[1].as_str().unwrap_or("")).map_err(|_| StoreError::invalid_params("invalid cursor id"))?;
    Ok((Some(txt), Some(id)))
}

fn ts_opt(ts: Option<DateTime<Utc>>) -> Value {
    match ts {
        Some(t) => json!(t.to_rfc3339_opts(SecondsFormat::Millis, true)),
        None => Value::Null,
    }
}

fn ts_str(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

async fn resolve_branch_id_in_tx(
    conn: &mut sqlx::PgConnection,
    space_id: Uuid,
    requested: Option<Uuid>,
) -> SResult<(Uuid, i64)> {
    let row = sqlx::query(
        "SELECT b.branch_id, b.head_local_seq FROM branches b
         WHERE b.space_id=$1 AND b.branch_id = COALESCE($2::uuid, (SELECT s.default_branch_id FROM spaces s WHERE s.space_id=$1))
         LIMIT 1",
    )
    .bind(space_id)
    .bind(requested)
    .fetch_optional(&mut *conn)
    .await?;
    match row {
        Some(r) => Ok((r.try_get::<Uuid, _>("branch_id")?, r.try_get::<i64, _>("head_local_seq")?)),
        None => Err(StoreError::not_found("branch not found in space")),
    }
}

impl Engine {
    pub async fn console_list_episodes(&self, auth: &AuthContext, space_id: Uuid, p: &EpisodeListParams) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;

        let session_id = opt_non_empty(p.session_id.as_deref(), 128);
        let actor_id = opt_non_empty(p.actor_id.as_deref(), 128);
        let experiencer_id = opt_non_empty(p.experiencer_id.as_deref(), 128);
        let source_kind = validate_opt_in(p.source_kind.as_deref(), &SOURCE_KINDS, "source_kind")?;
        let trust_tier = validate_opt_in(p.trust_tier.as_deref(), &TRUST_TIERS, "trust_tier")?;
        let sensitivity = validate_opt_in(p.sensitivity.as_deref(), &["public", "internal", "confidential", "pii"], "sensitivity")?;
        let modality = validate_opt_in(p.modality.as_deref(), &["actual", "planned", "hypothetical", "reported"], "modality")?;
        let include_erased = p.include_erased.unwrap_or(true);
        let q = opt_non_empty(p.q.as_deref(), 200).map(|s| s.to_lowercase());
        let limit = clamp_limit(p.limit, 50);
        let (cur_ts, cur_id) = decode_ts_uuid_cursor(p.cursor.as_deref())?;

        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let rows = sqlx::query(
                    "SELECT episode_id, session_id, actor_id, experiencer_id, subject_ids, source_kind, trust_tier,
                            modality, polarity, sensitivity, reference_time, occurred_from, occurred_to, time_precision,
                            content, erased_at, legal_hold, import_batch_id, created_at
                     FROM episodes e
                     WHERE e.space_id=$1
                       AND ($2::text IS NULL OR e.session_id=$2)
                       AND ($3::text IS NULL OR e.actor_id=$3)
                       AND ($4::text IS NULL OR e.experiencer_id=$4)
                       AND ($5::text IS NULL OR e.source_kind=$5)
                       AND ($6::text IS NULL OR e.trust_tier=$6)
                       AND ($7::text IS NULL OR e.sensitivity=$7)
                       AND ($8::text IS NULL OR e.modality=$8)
                       AND ($9::bool = true OR e.erased_at IS NULL)
                       AND ($10::text IS NULL OR position($10 in lower(coalesce(e.search_body, ''))) > 0 OR position($10 in lower(coalesce(e.content->>'inline_text', ''))) > 0)
                       AND ($11::timestamptz IS NULL OR (e.occurred_from, e.episode_id) < ($11, $12::uuid))
                     ORDER BY e.occurred_from DESC, e.episode_id DESC
                     LIMIT $13",
                )
                .bind(space_id)
                .bind(&session_id)
                .bind(&actor_id)
                .bind(&experiencer_id)
                .bind(&source_kind)
                .bind(&trust_tier)
                .bind(&sensitivity)
                .bind(&modality)
                .bind(include_erased)
                .bind(&q)
                .bind(cur_ts)
                .bind(cur_id)
                .bind(limit)
                .fetch_all(&mut *conn)
                .await;

                let res = (async {
                    let rows = rows?;
                    let mut items = Vec::with_capacity(rows.len());
                    for r in &rows {
                        let content: Option<Value> = r.try_get("content")?;
                        let erased_at: Option<DateTime<Utc>> = r.try_get("erased_at")?;
                        let occurred_from: DateTime<Utc> = r.try_get("occurred_from")?;
                        let eid: Uuid = r.try_get("episode_id")?;
                        let (preview, format) = if erased_at.is_some() {
                            (Value::Null, "erased")
                        } else if let Some(txt) = content.as_ref().and_then(|c| c.get("inline_text")).and_then(Value::as_str) {
                            (json!(txt.chars().take(120).collect::<String>()), "inline_text")
                        } else if let Some(ij) = content.as_ref().and_then(|c| c.get("inline_json")) {
                            let s = serde_json::to_string(ij).unwrap_or_default();
                            (json!(s.chars().take(120).collect::<String>()), "inline_json")
                        } else {
                            (Value::Null, "none")
                        };
                        items.push(json!({
                            "episode_id": eid,
                            "session_id": r.try_get::<Option<String>, _>("session_id")?,
                            "actor_id": r.try_get::<String, _>("actor_id")?,
                            "experiencer_id": r.try_get::<String, _>("experiencer_id")?,
                            "subject_ids": r.try_get::<Vec<String>, _>("subject_ids")?,
                            "source_kind": r.try_get::<String, _>("source_kind")?,
                            "trust_tier": r.try_get::<String, _>("trust_tier")?,
                            "modality": r.try_get::<String, _>("modality")?,
                            "polarity": r.try_get::<String, _>("polarity")?,
                            "sensitivity": r.try_get::<String, _>("sensitivity")?,
                            "reference_time": ts_str(r.try_get::<DateTime<Utc>, _>("reference_time")?),
                            "occurred_from": ts_str(occurred_from),
                            "occurred_to": ts_opt(r.try_get::<Option<DateTime<Utc>>, _>("occurred_to")?),
                            "time_precision": r.try_get::<String, _>("time_precision")?,
                            "preview_text": preview,
                            "content_format": format,
                            "erased_at": ts_opt(erased_at),
                            "legal_hold": r.try_get::<bool, _>("legal_hold")?,
                            "import_batch_id": r.try_get::<Option<Uuid>, _>("import_batch_id")?,
                            "created_at": ts_str(r.try_get::<DateTime<Utc>, _>("created_at")?),
                        }));
                    }
                    let next_cursor = if items.len() as i64 == limit {
                        let last = &rows[rows.len() - 1];
                        let ts: DateTime<Utc> = last.try_get("occurred_from")?;
                        let id: Uuid = last.try_get("episode_id")?;
                        json!(encode_cursor(&json!([ts.to_rfc3339(), id.to_string()])))
                    } else {
                        Value::Null
                    };
                    Ok(json!({"items": items, "next_cursor": next_cursor, "limit": limit}))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_get_episode(&self, auth: &AuthContext, space_id: Uuid, episode_id: Uuid) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let row = sqlx::query(
                        "SELECT episode_id, session_id, actor_id, experiencer_id, subject_ids, source_kind, trust_tier,
                                modality, polarity, sensitivity, reference_time, occurred_from, occurred_to, time_precision,
                                time_zone, time_text, content, blob_sha256, blob_bytes, content_sha256, legal_hold, retention_until,
                                erased_at, import_batch_id, created_at
                         FROM episodes WHERE space_id=$1 AND episode_id=$2",
                    )
                    .bind(space_id)
                    .bind(episode_id)
                    .fetch_optional(&mut *conn)
                    .await?
                    .ok_or_else(|| StoreError::not_found("episode not found or not accessible"))?;
                    let erased_at: Option<DateTime<Utc>> = row.try_get("erased_at")?;
                    let content: Option<Value> = row.try_get("content")?;
                    let ev_rows = sqlx::query(
                        "SELECT revision_id, role, span_start, span_end FROM evidence_links
                         WHERE space_id=$1 AND episode_id=$2 ORDER BY created_at ASC LIMIT 200",
                    )
                    .bind(space_id)
                    .bind(episode_id)
                    .fetch_all(&mut *conn)
                    .await?;
                    let mut ev_list = Vec::new();
                    let mut rev_ids = Vec::new();
                    for er in &ev_rows {
                        let rid: Uuid = er.try_get("revision_id")?;
                        if !rev_ids.contains(&rid) {
                            rev_ids.push(rid);
                        }
                        ev_list.push(json!({
                            "revision_id": rid,
                            "role": er.try_get::<String, _>("role")?,
                            "span_start": er.try_get::<Option<i64>, _>("span_start")?,
                            "span_end": er.try_get::<Option<i64>, _>("span_end")?,
                        }));
                    }
                    Ok(json!({
                        "episode_id": episode_id,
                        "space_id": space_id,
                        "session_id": row.try_get::<Option<String>, _>("session_id")?,
                        "actor_id": row.try_get::<String, _>("actor_id")?,
                        "experiencer_id": row.try_get::<String, _>("experiencer_id")?,
                        "subject_ids": row.try_get::<Vec<String>, _>("subject_ids")?,
                        "source_kind": row.try_get::<String, _>("source_kind")?,
                        "trust_tier": row.try_get::<String, _>("trust_tier")?,
                        "modality": row.try_get::<String, _>("modality")?,
                        "polarity": row.try_get::<String, _>("polarity")?,
                        "sensitivity": row.try_get::<String, _>("sensitivity")?,
                        "reference_time": ts_str(row.try_get::<DateTime<Utc>, _>("reference_time")?),
                        "occurred_from": ts_str(row.try_get::<DateTime<Utc>, _>("occurred_from")?),
                        "occurred_to": ts_opt(row.try_get::<Option<DateTime<Utc>>, _>("occurred_to")?),
                        "time_precision": row.try_get::<String, _>("time_precision")?,
                        "time_zone": row.try_get::<Option<String>, _>("time_zone")?,
                        "time_text": row.try_get::<Option<String>, _>("time_text")?,
                        "content": if erased_at.is_some() { Value::Null } else { content.unwrap_or(Value::Null) },
                        "blob_sha256": row.try_get::<Option<String>, _>("blob_sha256")?,
                        "blob_bytes": row.try_get::<Option<i64>, _>("blob_bytes")?,
                        "content_sha256": row.try_get::<Option<String>, _>("content_sha256")?,
                        "legal_hold": row.try_get::<bool, _>("legal_hold")?,
                        "retention_until": ts_opt(row.try_get::<Option<DateTime<Utc>>, _>("retention_until")?),
                        "erased_at": ts_opt(erased_at),
                        "import_batch_id": row.try_get::<Option<Uuid>, _>("import_batch_id")?,
                        "created_at": ts_str(row.try_get::<DateTime<Utc>, _>("created_at")?),
                        "refs": {"evidence_count": ev_list.len(), "revision_ids": rev_ids, "evidence": ev_list}
                    }))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_list_assertions(&self, auth: &AuthContext, space_id: Uuid, p: &AssertionListParams) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;

        let branch_req = opt_uuid(p.branch_id.as_deref(), "branch_id")?;
        let states = match parse_csv_enum(p.state.as_deref(), &ASSERTION_STATES, "state")? {
            Some(s) => s,
            None => vec![
                "active".to_string(),
                "corroborated".to_string(),
                "contested".to_string(),
                "disputed".to_string(),
                "candidate".to_string(),
                "superseded".to_string(),
            ],
        };
        let subject_id = opt_uuid(p.subject_entity_id.as_deref(), "subject_entity_id")?;
        let predicate_id = opt_non_empty(p.predicate_id.as_deref(), 64);
        let modality = validate_opt_in(p.modality.as_deref(), &["actual", "planned", "hypothetical", "reported"], "modality")?;
        let polarity = validate_opt_in(p.polarity.as_deref(), &["positive", "negative"], "polarity")?;
        let q = opt_non_empty(p.q.as_deref(), 200).map(|s| s.to_lowercase());
        let limit = clamp_limit(p.limit, 50);
        let (cur_ts, cur_id) = decode_ts_uuid_cursor(p.cursor.as_deref())?;

        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let (branch_id, head_seq) = resolve_branch_id_in_tx(conn, space_id, branch_req).await?;
                    let bmap = crate::branch::branch_state_map(conn, space_id, branch_id, head_seq).await?;
                    let mut rid_to_meta: std::collections::HashMap<Uuid, (Uuid, String)> = std::collections::HashMap::new();
                    let mut rev_ids: Vec<Uuid> = Vec::new();
                    for (aid, (rid_opt, st)) in &bmap {
                        if let Some(rid) = rid_opt {
                            if states.contains(st) {
                                rid_to_meta.insert(*rid, (*aid, st.clone()));
                                rev_ids.push(*rid);
                            }
                        }
                    }

                    let mut items = Vec::new();
                    if !rev_ids.is_empty() {
                        let rows = sqlx::query(
                            "SELECT r.revision_id, r.assertion_id, r.subject_entity_id, r.predicate_id,
                                    r.object_entity_id, r.object_value, r.valid_from, r.valid_to, r.confidence,
                                    r.initial_status, r.epistemic_origin, r.modality, r.polarity, r.created_at,
                                    se.canonical_name AS subject_name, se.entity_type AS subject_type,
                                    oe.canonical_name AS object_name,
                                    (SELECT count(*) FROM evidence_links el WHERE el.space_id=r.space_id AND el.revision_id=r.revision_id AND el.role='supports') AS supports_count,
                                    (SELECT count(*) FROM evidence_links el WHERE el.space_id=r.space_id AND el.revision_id=r.revision_id AND el.role='contradicts') AS contradicts_count
                             FROM assertion_revisions r
                             LEFT JOIN entities se ON se.space_id=r.space_id AND se.entity_id=r.subject_entity_id
                             LEFT JOIN entities oe ON oe.space_id=r.space_id AND oe.entity_id=r.object_entity_id
                             WHERE r.space_id=$1 AND r.revision_id = ANY($2::uuid[])
                               AND ($3::uuid IS NULL OR r.subject_entity_id=$3)
                               AND ($4::text IS NULL OR r.predicate_id=$4)
                               AND ($5::text IS NULL OR r.modality=$5)
                               AND ($6::text IS NULL OR r.polarity=$6)
                               AND ($7::text IS NULL OR position($7 in lower(coalesce(r.object_value::text, '') || ' ' || coalesce(oe.canonical_name, '') || ' ' || coalesce(se.canonical_name, ''))) > 0)
                               AND ($8::timestamptz IS NULL OR (r.created_at, r.revision_id) < ($8, $9::uuid))
                             ORDER BY r.created_at DESC, r.revision_id DESC
                             LIMIT $10",
                        )
                        .bind(space_id)
                        .bind(&rev_ids)
                        .bind(subject_id)
                        .bind(&predicate_id)
                        .bind(&modality)
                        .bind(&polarity)
                        .bind(&q)
                        .bind(cur_ts)
                        .bind(cur_id)
                        .bind(limit)
                        .fetch_all(&mut *conn)
                        .await?;

                        for r in &rows {
                            let rid: Uuid = r.try_get("revision_id")?;
                            let (_, st) = rid_to_meta.get(&rid).cloned().unwrap_or((Uuid::nil(), "active".to_string()));
                            items.push(json!({
                                "revision_id": rid,
                                "assertion_id": r.try_get::<Uuid, _>("assertion_id")?,
                                "subject_entity_id": r.try_get::<Uuid, _>("subject_entity_id")?,
                                "subject_name": r.try_get::<Option<String>, _>("subject_name")?,
                                "subject_type": r.try_get::<Option<String>, _>("subject_type")?,
                                "predicate_id": r.try_get::<String, _>("predicate_id")?,
                                "object_entity_id": r.try_get::<Option<Uuid>, _>("object_entity_id")?,
                                "object_name": r.try_get::<Option<String>, _>("object_name")?,
                                "object_value": r.try_get::<Option<Value>, _>("object_value")?.unwrap_or(Value::Null),
                                "effective_state": st,
                                "initial_status": r.try_get::<String, _>("initial_status")?,
                                "valid_from": ts_str(r.try_get::<DateTime<Utc>, _>("valid_from")?),
                                "valid_to": ts_opt(r.try_get::<Option<DateTime<Utc>>, _>("valid_to")?),
                                "confidence": r.try_get::<f64, _>("confidence")?,
                                "epistemic_origin": r.try_get::<String, _>("epistemic_origin")?,
                                "modality": r.try_get::<String, _>("modality")?,
                                "polarity": r.try_get::<String, _>("polarity")?,
                                "supports_count": r.try_get::<i64, _>("supports_count")?,
                                "contradicts_count": r.try_get::<i64, _>("contradicts_count")?,
                                "created_at": ts_str(r.try_get::<DateTime<Utc>, _>("created_at")?),
                            }));
                        }
                    }
                    let next_cursor = if items.len() as i64 == limit {
                        let last_ts = items.last().and_then(|i| i["created_at"].as_str()).unwrap_or("").to_string();
                        let last_id = items.last().and_then(|i| i["revision_id"].as_str()).unwrap_or("").to_string();
                        json!(encode_cursor(&json!([last_ts, last_id])))
                    } else {
                        Value::Null
                    };
                    Ok(json!({"branch_id": branch_id, "items": items, "next_cursor": next_cursor, "limit": limit}))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_get_assertion(&self, auth: &AuthContext, space_id: Uuid, assertion_id: Uuid, branch_id_opt: Option<&str>) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        let branch_req = opt_uuid(branch_id_opt, "branch_id")?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let resolved_aid: Uuid = sqlx::query_scalar(
                        "SELECT assertion_id FROM assertion_revisions WHERE space_id=$1 AND (assertion_id=$2 OR revision_id=$2) ORDER BY (assertion_id=$2) DESC LIMIT 1",
                    )
                    .bind(space_id)
                    .bind(assertion_id)
                    .fetch_optional(&mut *conn)
                    .await?
                    .ok_or_else(|| StoreError::not_found("assertion not found"))?;
                    let (branch_id, head_seq) = resolve_branch_id_in_tx(conn, space_id, branch_req).await?;
                    let bmap = crate::branch::branch_state_map(conn, space_id, branch_id, head_seq).await?;
                    let (cur_rev, eff_state) = bmap.get(&resolved_aid).cloned().unwrap_or((None, "retracted".to_string()));

                    let rev_rows = sqlx::query(
                        "SELECT revision_id, assertion_id, subject_entity_id, predicate_id, object_entity_id, object_value,
                                scope, valid_from, valid_to, time_precision, reference_time, modality, polarity, confidence,
                                initial_status, epistemic_origin, created_at
                         FROM assertion_revisions
                         WHERE space_id=$1 AND (assertion_id=$2 OR revision_id=$2)
                         ORDER BY (assertion_id = $2) DESC, created_at DESC LIMIT 200",
                    )
                    .bind(space_id)
                    .bind(resolved_aid)
                    .fetch_all(&mut *conn)
                    .await?;
                    if rev_rows.is_empty() {
                        return Err(StoreError::not_found("assertion not found"));
                    }
                    let rev_ids: Vec<Uuid> = rev_rows.iter().filter_map(|r| r.try_get::<Uuid, _>("revision_id").ok()).collect();
                    let mut ent_ids: Vec<Uuid> = Vec::new();
                    for r in &rev_rows {
                        let se: Uuid = r.try_get("subject_entity_id")?;
                        if !ent_ids.contains(&se) {
                            ent_ids.push(se);
                        }
                        if let Some(oe) = r.try_get::<Option<Uuid>, _>("object_entity_id")? {
                            if !ent_ids.contains(&oe) {
                                ent_ids.push(oe);
                            }
                        }
                    }
                    let ent_rows = sqlx::query("SELECT entity_id, canonical_name, entity_type FROM entities WHERE space_id=$1 AND entity_id = ANY($2::uuid[])")
                        .bind(space_id)
                        .bind(&ent_ids)
                        .fetch_all(&mut *conn)
                        .await?;
                    let mut ent_map = std::collections::HashMap::new();
                    for er in ent_rows {
                        ent_map.insert(er.try_get::<Uuid, _>("entity_id")?, (er.try_get::<String, _>("canonical_name")?, er.try_get::<String, _>("entity_type")?));
                    }

                    let link_rows = sqlx::query(
                        "SELECT from_revision_id, to_revision_id, link_type, created_by, created_at FROM revision_links
                         WHERE space_id=$1 AND (from_revision_id = ANY($2::uuid[]) OR to_revision_id = ANY($2::uuid[]))
                         ORDER BY created_at DESC LIMIT 500",
                    )
                    .bind(space_id)
                    .bind(&rev_ids)
                    .fetch_all(&mut *conn)
                    .await?;
                    let links: Vec<Value> = link_rows
                        .iter()
                        .map(|r| {
                            Ok(json!({
                                "from_revision_id": r.try_get::<Uuid, _>("from_revision_id")?,
                                "to_revision_id": r.try_get::<Uuid, _>("to_revision_id")?,
                                "link_type": r.try_get::<String, _>("link_type")?,
                                "created_by": r.try_get::<String, _>("created_by")?,
                                "created_at": ts_str(r.try_get::<DateTime<Utc>, _>("created_at")?),
                            }))
                        })
                        .collect::<SResult<Vec<_>>>()?;

                    let cm_rows = sqlx::query(
                        "SELECT cm.conflict_id, cm.revision_id, cm.stance, cs.status, cs.policy_reason_code
                         FROM conflict_members cm JOIN conflict_sets cs ON cs.space_id=cm.space_id AND cs.conflict_id=cm.conflict_id
                         WHERE cm.space_id=$1 AND cm.revision_id = ANY($2::uuid[]) LIMIT 200",
                    )
                    .bind(space_id)
                    .bind(&rev_ids)
                    .fetch_all(&mut *conn)
                    .await?;
                    let memberships: Vec<Value> = cm_rows
                        .iter()
                        .map(|r| {
                            Ok(json!({
                                "conflict_id": r.try_get::<Uuid, _>("conflict_id")?,
                                "revision_id": r.try_get::<Uuid, _>("revision_id")?,
                                "stance": r.try_get::<String, _>("stance")?,
                                "status": r.try_get::<String, _>("status")?,
                                "policy_reason_code": r.try_get::<String, _>("policy_reason_code")?,
                            }))
                        })
                        .collect::<SResult<Vec<_>>>()?;

                    let mut revisions = Vec::new();
                    for r in &rev_rows {
                        let se: Uuid = r.try_get("subject_entity_id")?;
                        let oe: Option<Uuid> = r.try_get("object_entity_id")?;
                        let obj_val: Value = r.try_get::<Option<Value>, _>("object_value")?.unwrap_or(Value::Null);
                        let subject_name = ent_map.get(&se).map(|(n, _)| n.clone());
                        let object_name = oe.and_then(|id| ent_map.get(&id).map(|(n, _)| n.clone()));
                        revisions.push(json!({
                            "revision_id": r.try_get::<Uuid, _>("revision_id")?,
                            "assertion_id": r.try_get::<Uuid, _>("assertion_id")?,
                            "subject_entity_id": se,
                            "subject_name": subject_name,
                            "predicate_id": r.try_get::<String, _>("predicate_id")?,
                            "object_entity_id": oe,
                            "object_name": object_name,
                            "object_value": obj_val,
                            "scope": r.try_get::<Value, _>("scope")?,
                            "valid_from": ts_str(r.try_get::<DateTime<Utc>, _>("valid_from")?),
                            "valid_to": ts_opt(r.try_get::<Option<DateTime<Utc>>, _>("valid_to")?),
                            "time_precision": r.try_get::<String, _>("time_precision")?,
                            "reference_time": ts_str(r.try_get::<DateTime<Utc>, _>("reference_time")?),
                            "modality": r.try_get::<String, _>("modality")?,
                            "polarity": r.try_get::<String, _>("polarity")?,
                            "confidence": r.try_get::<f64, _>("confidence")?,
                            "initial_status": r.try_get::<String, _>("initial_status")?,
                            "epistemic_origin": r.try_get::<String, _>("epistemic_origin")?,
                            "created_at": ts_str(r.try_get::<DateTime<Utc>, _>("created_at")?),
                        }));
                    }
                    let first = &revisions[0];
                    Ok(json!({
                        "assertion_id": resolved_aid,
                        "branch_id": branch_id,
                        "effective_state": eff_state,
                        "current_revision_id": cur_rev,
                        "subject_entity_id": first["subject_entity_id"],
                        "subject_name": first["subject_name"],
                        "predicate_id": first["predicate_id"],
                        "revisions": revisions,
                        "links": links,
                        "conflict_memberships": memberships,
                    }))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_list_procedures(&self, auth: &AuthContext, space_id: Uuid, p: &ProcedureListParams) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        let status = validate_opt_in(
            p.status.as_deref(),
            &["candidate", "validating", "shadow", "active", "deprecated", "rejected", "quarantined"],
            "status",
        )?;
        let kind = validate_opt_in(p.kind.as_deref(), &["case", "rule", "workflow", "skill_package"], "kind")?;
        let risk_tier = validate_opt_in(p.risk_tier.as_deref(), &["read_only", "state_changing", "external_comm", "privileged"], "risk_tier")?;
        let q = opt_non_empty(p.q.as_deref(), 200).map(|s| s.to_lowercase());
        let limit = clamp_limit(p.limit, 50);
        let (cur_txt, cur_id) = decode_text_uuid_cursor(p.cursor.as_deref())?;

        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let rows = sqlx::query(
                        "SELECT p.procedure_id, p.name AS proc_name, p.current_version_id, p.created_at AS proc_created_at,
                                pv.procedure_version_id, pv.version_seq, pv.display_description, pv.kind, pv.status, pv.risk_tier,
                                pv.origin_trust_tier, pv.target_role, pv.stats, pv.valid_from, pv.valid_to
                         FROM procedures p
                         JOIN LATERAL (
                             SELECT v.* FROM procedure_versions v
                             WHERE v.space_id=p.space_id AND v.procedure_id=p.procedure_id
                             ORDER BY (v.procedure_version_id = p.current_version_id) DESC, v.version_seq DESC LIMIT 1
                         ) pv ON true
                         WHERE p.space_id=$1
                           AND ($2::text IS NULL OR pv.status=$2)
                           AND ($3::text IS NULL OR pv.kind=$3)
                           AND ($4::text IS NULL OR pv.risk_tier=$4)
                           AND ($5::text IS NULL OR position($5 in lower(pv.name || ' ' || pv.display_description)) > 0)
                           AND ($6::text IS NULL OR (p.name, p.procedure_id) > ($6, $7::uuid))
                         ORDER BY p.name ASC, p.procedure_id ASC
                         LIMIT $8",
                    )
                    .bind(space_id)
                    .bind(&status)
                    .bind(&kind)
                    .bind(&risk_tier)
                    .bind(&q)
                    .bind(&cur_txt)
                    .bind(cur_id)
                    .bind(limit)
                    .fetch_all(&mut *conn)
                    .await?;
                    let mut items = Vec::new();
                    for r in &rows {
                        items.push(json!({
                            "procedure_id": r.try_get::<Uuid, _>("procedure_id")?,
                            "name": r.try_get::<String, _>("proc_name")?,
                            "current_version_id": r.try_get::<Option<Uuid>, _>("current_version_id")?,
                            "procedure_version_id": r.try_get::<Uuid, _>("procedure_version_id")?,
                            "version_seq": r.try_get::<i32, _>("version_seq")?,
                            "display_description": r.try_get::<String, _>("display_description")?,
                            "kind": r.try_get::<String, _>("kind")?,
                            "status": r.try_get::<String, _>("status")?,
                            "risk_tier": r.try_get::<String, _>("risk_tier")?,
                            "origin_trust_tier": r.try_get::<String, _>("origin_trust_tier")?,
                            "target_role": r.try_get::<String, _>("target_role")?,
                            "stats": r.try_get::<Value, _>("stats")?,
                            "valid_from": ts_str(r.try_get::<DateTime<Utc>, _>("valid_from")?),
                            "valid_to": ts_opt(r.try_get::<Option<DateTime<Utc>>, _>("valid_to")?),
                            "created_at": ts_str(r.try_get::<DateTime<Utc>, _>("proc_created_at")?),
                        }));
                    }
                    let next_cursor = if items.len() as i64 == limit {
                        let last_name = items.last().and_then(|i| i["name"].as_str()).unwrap_or("").to_string();
                        let last_id = items.last().and_then(|i| i["procedure_id"].as_str()).unwrap_or("").to_string();
                        json!(encode_cursor(&json!([last_name, last_id])))
                    } else {
                        Value::Null
                    };
                    Ok(json!({"items": items, "next_cursor": next_cursor, "limit": limit}))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_get_procedure(&self, auth: &AuthContext, space_id: Uuid, procedure_id: Uuid) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let resolved_pid: Uuid = sqlx::query_scalar(
                        "SELECT procedure_id FROM procedure_versions WHERE space_id=$1 AND (procedure_id=$2 OR procedure_version_id=$2) ORDER BY (procedure_id=$2) DESC LIMIT 1",
                    )
                    .bind(space_id)
                    .bind(procedure_id)
                    .fetch_optional(&mut *conn)
                    .await?
                    .ok_or_else(|| StoreError::not_found("procedure not found"))?;
                    let procedure_id = resolved_pid;
                    let prow = sqlx::query("SELECT procedure_id, name, current_version_id, created_at FROM procedures WHERE space_id=$1 AND procedure_id=$2")
                        .bind(space_id)
                        .bind(procedure_id)
                        .fetch_optional(&mut *conn)
                        .await?
                        .ok_or_else(|| StoreError::not_found("procedure not found"))?;
                    let vrows = sqlx::query(
                        "SELECT procedure_version_id, version_seq, name, display_description, kind, status, risk_tier,
                                origin_trust_tier, target_role, scope, rule, workflow, skill_manifest, stats,
                                derived_from_revision_ids, derived_from_episode_ids, created_by, activation, valid_from, valid_to, created_at
                         FROM procedure_versions WHERE space_id=$1 AND procedure_id=$2 ORDER BY version_seq DESC LIMIT 50",
                    )
                    .bind(space_id)
                    .bind(procedure_id)
                    .fetch_all(&mut *conn)
                    .await?;
                    let mut versions = Vec::new();
                    let mut version_objs = Vec::new();
                    for v in &vrows {
                        versions.push(json!({
                            "procedure_version_id": v.try_get::<Uuid, _>("procedure_version_id")?,
                            "version_seq": v.try_get::<i32, _>("version_seq")?,
                            "status": v.try_get::<String, _>("status")?,
                            "risk_tier": v.try_get::<String, _>("risk_tier")?,
                            "created_by": v.try_get::<String, _>("created_by")?,
                            "created_at": ts_str(v.try_get::<DateTime<Utc>, _>("created_at")?),
                        }));
                        version_objs.push(json!({
                            "procedure_version_id": v.try_get::<Uuid, _>("procedure_version_id")?,
                            "version_seq": v.try_get::<i32, _>("version_seq")?,
                            "name": v.try_get::<String, _>("name")?,
                            "display_description": v.try_get::<String, _>("display_description")?,
                            "kind": v.try_get::<String, _>("kind")?,
                            "status": v.try_get::<String, _>("status")?,
                            "risk_tier": v.try_get::<String, _>("risk_tier")?,
                            "origin_trust_tier": v.try_get::<String, _>("origin_trust_tier")?,
                            "target_role": v.try_get::<String, _>("target_role")?,
                            "scope": v.try_get::<Value, _>("scope")?,
                            "rule": v.try_get::<Option<Value>, _>("rule")?.unwrap_or(Value::Null),
                            "workflow": v.try_get::<Option<Value>, _>("workflow")?.unwrap_or(Value::Null),
                            "skill_manifest": v.try_get::<Option<Value>, _>("skill_manifest")?.unwrap_or(Value::Null),
                            "stats": v.try_get::<Value, _>("stats")?,
                            "derived_from_revision_ids": v.try_get::<Vec<Uuid>, _>("derived_from_revision_ids")?,
                            "derived_from_episode_ids": v.try_get::<Vec<Uuid>, _>("derived_from_episode_ids")?,
                            "created_by": v.try_get::<String, _>("created_by")?,
                            "activation": v.try_get::<Option<Value>, _>("activation")?.unwrap_or(Value::Null),
                            "valid_from": ts_str(v.try_get::<DateTime<Utc>, _>("valid_from")?),
                            "valid_to": ts_opt(v.try_get::<Option<DateTime<Utc>>, _>("valid_to")?),
                            "created_at": ts_str(v.try_get::<DateTime<Utc>, _>("created_at")?),
                        }));
                    }
                    let cur_vid: Option<Uuid> = prow.try_get("current_version_id")?;
                    let chosen = if let Some(cv) = cur_vid {
                        version_objs
                            .iter()
                            .find(|o| o["procedure_version_id"].as_str() == Some(&cv.to_string()))
                            .cloned()
                            .unwrap_or_else(|| version_objs.first().cloned().unwrap_or(Value::Null))
                    } else {
                        version_objs.first().cloned().unwrap_or(Value::Null)
                    };

                    let pid_str = procedure_id.to_string();
                    let prop_rows = sqlx::query(
                        "SELECT proposal_id, kind, status, created_by, created_at, payload FROM proposals
                         WHERE space_id=$1 AND status='pending' ORDER BY created_at DESC LIMIT 200",
                    )
                    .bind(space_id)
                    .fetch_all(&mut *conn)
                    .await?;
                    let mut related_props = Vec::new();
                    for pr in prop_rows {
                        let payload: Value = pr.try_get("payload")?;
                        let matches_proc = payload.get("procedure_id").and_then(Value::as_str) == Some(pid_str.as_str());
                        let matches_ver = payload
                            .get("procedure_version_id")
                            .and_then(Value::as_str)
                            .map(|vs| vrows.iter().any(|v| v.try_get::<Uuid, _>("procedure_version_id").map(|u| u.to_string() == vs).unwrap_or(false)))
                            .unwrap_or(false);
                        if matches_proc || matches_ver {
                            related_props.push(json!({
                                "proposal_id": pr.try_get::<Uuid, _>("proposal_id")?,
                                "kind": pr.try_get::<String, _>("kind")?,
                                "status": pr.try_get::<String, _>("status")?,
                                "created_by": pr.try_get::<String, _>("created_by")?,
                                "created_at": ts_str(pr.try_get::<DateTime<Utc>, _>("created_at")?),
                            }));
                        }
                    }

                    Ok(json!({
                        "procedure_id": procedure_id,
                        "name": prow.try_get::<String, _>("name")?,
                        "current_version_id": cur_vid,
                        "created_at": ts_str(prow.try_get::<DateTime<Utc>, _>("created_at")?),
                        "current": chosen,
                        "versions": versions,
                        "version_details": version_objs,
                        "related_proposals": related_props,
                    }))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_list_branches(&self, auth: &AuthContext, space_id: Uuid) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let default_b: Option<Uuid> = sqlx::query_scalar("SELECT default_branch_id FROM spaces WHERE space_id=$1")
                        .bind(space_id)
                        .fetch_optional(&mut *conn)
                        .await?
                        .flatten();
                    let rows = sqlx::query(
                        "SELECT branch_id, name, parent_branch_id, head_local_seq, head_commit_id, last_commit_at, status, created_at
                         FROM branches WHERE space_id=$1 ORDER BY created_at ASC LIMIT 200",
                    )
                    .bind(space_id)
                    .fetch_all(&mut *conn)
                    .await?;
                    let mut branches = Vec::new();
                    for r in &rows {
                        branches.push(json!({
                            "branch_id": r.try_get::<Uuid, _>("branch_id")?,
                            "name": r.try_get::<String, _>("name")?,
                            "parent_branch_id": r.try_get::<Option<Uuid>, _>("parent_branch_id")?,
                            "head_local_seq": r.try_get::<i64, _>("head_local_seq")?,
                            "head_commit_id": r.try_get::<Option<Uuid>, _>("head_commit_id")?,
                            "last_commit_at": ts_opt(r.try_get::<Option<DateTime<Utc>>, _>("last_commit_at")?),
                            "status": r.try_get::<String, _>("status")?,
                            "created_at": ts_str(r.try_get::<DateTime<Utc>, _>("created_at")?),
                        }));
                    }
                    let tags_rows = sqlx::query("SELECT tag_name, commit_id, created_by FROM tags WHERE space_id=$1 ORDER BY tag_name ASC LIMIT 200")
                        .bind(space_id)
                        .fetch_all(&mut *conn)
                        .await?;
                    let tags: Vec<Value> = tags_rows
                        .iter()
                        .map(|r| {
                            Ok(json!({
                                "tag_name": r.try_get::<String, _>("tag_name")?,
                                "commit_id": r.try_get::<Uuid, _>("commit_id")?,
                                "created_by": r.try_get::<String, _>("created_by")?,
                            }))
                        })
                        .collect::<SResult<Vec<_>>>()?;
                    Ok(json!({"default_branch_id": default_b, "branches": branches, "tags": tags}))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_space_summary(&self, auth: &AuthContext, space_id: Uuid, p: &SummaryParams) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        let branch_req = opt_uuid(p.branch_id.as_deref(), "branch_id")?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let open_conflicts: i64 = sqlx::query_scalar("SELECT count(*) FROM conflict_sets WHERE space_id=$1 AND status='open'")
                        .bind(space_id)
                        .fetch_one(&mut *conn)
                        .await?;
                    let pending_proposals: i64 = sqlx::query_scalar("SELECT count(*) FROM proposals WHERE space_id=$1 AND status='pending'")
                        .bind(space_id)
                        .fetch_one(&mut *conn)
                        .await?;
                    let jrows = sqlx::query("SELECT status, count(*) AS n FROM jobs WHERE space_id=$1 GROUP BY status")
                        .bind(space_id)
                        .fetch_all(&mut *conn)
                        .await?;
                    let mut jobs_map = serde_json::Map::new();
                    for st in JOB_STATUSES {
                        jobs_map.insert(st.to_string(), json!(0));
                    }
                    for r in jrows {
                        let st: String = r.try_get("status")?;
                        let n: i64 = r.try_get("n")?;
                        jobs_map.insert(st, json!(n));
                    }
                    let (branch_id, head_seq, last_commit_at): (Option<Uuid>, Option<i64>, Option<DateTime<Utc>>) = if let Some(bid) = branch_req {
                        let brow = sqlx::query("SELECT branch_id, head_local_seq, last_commit_at FROM branches WHERE space_id=$1 AND branch_id=$2")
                            .bind(space_id)
                            .bind(bid)
                            .fetch_optional(&mut *conn)
                            .await?;
                        match brow {
                            Some(r) => (
                                Some(r.try_get::<Uuid, _>("branch_id")?),
                                Some(r.try_get::<i64, _>("head_local_seq")?),
                                r.try_get::<Option<DateTime<Utc>>, _>("last_commit_at")?,
                            ),
                            None => (None, None, None),
                        }
                    } else {
                        (None, None, None)
                    };
                    let latest_row = sqlx::query(
                        "SELECT commit_id, branch_id, local_seq, committed_at, reason, author_principal_id FROM space_commits
                         WHERE space_id=$1 AND ($2::uuid IS NULL OR branch_id=$2)
                         ORDER BY local_seq DESC LIMIT 1",
                    )
                    .bind(space_id)
                    .bind(branch_req)
                    .fetch_optional(&mut *conn)
                    .await?;
                    let latest_commit = match latest_row {
                        Some(r) => json!({
                            "commit_id": r.try_get::<Uuid, _>("commit_id")?,
                            "branch_id": r.try_get::<Uuid, _>("branch_id")?,
                            "local_seq": r.try_get::<i64, _>("local_seq")?,
                            "committed_at": ts_str(r.try_get::<DateTime<Utc>, _>("committed_at")?),
                            "reason": r.try_get::<String, _>("reason")?,
                            "author_principal_id": r.try_get::<String, _>("author_principal_id")?,
                        }),
                        None => Value::Null,
                    };
                    let my_mounts: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM mounts WHERE space_id=$1 AND revoked_at IS NULL AND expires_at > now()",
                    )
                    .bind(space_id)
                    .fetch_one(&mut *conn)
                    .await?;
                    Ok(json!({
                        "space_id": space_id,
                        "branch_id": branch_id.or(branch_req),
                        "head_local_seq": head_seq,
                        "last_commit_at": ts_opt(last_commit_at),
                        "open_conflicts": open_conflicts,
                        "pending_proposals": pending_proposals,
                        "my_active_mounts": my_mounts,
                        "jobs_by_status": Value::Object(jobs_map),
                        "latest_commit": latest_commit,
                    }))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_list_proposals(&self, auth: &AuthContext, space_id: Uuid, p: &ProposalListParams) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        let statuses = match parse_csv_enum(p.status.as_deref(), &PROPOSAL_STATUSES, "status")? {
            Some(s) => s,
            None => vec!["pending".to_string()],
        };
        let kind = opt_non_empty(p.kind.as_deref(), 64);
        let limit = clamp_limit(p.limit, 50);
        let (cur_ts, cur_id) = decode_ts_uuid_cursor(p.cursor.as_deref())?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let rows = sqlx::query(
                        "SELECT proposal_id, kind, status, target_branch_id, base_commit_id, payload, diff, created_by, created_at
                         FROM proposals WHERE space_id=$1 AND status = ANY($2::text[])
                           AND ($3::text IS NULL OR kind=$3)
                           AND ($4::timestamptz IS NULL OR (created_at, proposal_id) < ($4, $5::uuid))
                         ORDER BY created_at DESC, proposal_id DESC LIMIT $6",
                    )
                    .bind(space_id)
                    .bind(&statuses)
                    .bind(&kind)
                    .bind(cur_ts)
                    .bind(cur_id)
                    .bind(limit)
                    .fetch_all(&mut *conn)
                    .await?;
                    let mut items = Vec::new();
                    for r in &rows {
                        items.push(json!({
                            "proposal_id": r.try_get::<Uuid, _>("proposal_id")?,
                            "kind": r.try_get::<String, _>("kind")?,
                            "status": r.try_get::<String, _>("status")?,
                            "target_branch_id": r.try_get::<Option<Uuid>, _>("target_branch_id")?,
                            "base_commit_id": r.try_get::<Option<Uuid>, _>("base_commit_id")?,
                            "payload": r.try_get::<Value, _>("payload")?,
                            "diff": r.try_get::<Option<Value>, _>("diff")?.unwrap_or(Value::Null),
                            "created_by": r.try_get::<String, _>("created_by")?,
                            "created_at": ts_str(r.try_get::<DateTime<Utc>, _>("created_at")?),
                        }));
                    }
                    let next_cursor = if items.len() as i64 == limit {
                        let ts = items.last().and_then(|i| i["created_at"].as_str()).unwrap_or("").to_string();
                        let id = items.last().and_then(|i| i["proposal_id"].as_str()).unwrap_or("").to_string();
                        json!(encode_cursor(&json!([ts, id])))
                    } else {
                        Value::Null
                    };
                    Ok(json!({"items": items, "next_cursor": next_cursor}))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_get_proposal(&self, auth: &AuthContext, space_id: Uuid, proposal_id: Uuid) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let r = sqlx::query(
                        "SELECT proposal_id, kind, status, target_branch_id, base_commit_id, payload, diff, created_by, created_at
                         FROM proposals p
                         WHERE p.space_id=$1 AND p.proposal_id=$2",
                    )
                    .bind(space_id)
                    .bind(proposal_id)
                    .fetch_optional(&mut *conn)
                    .await?
                    .ok_or_else(|| StoreError::not_found("proposal not found"))?;
                    Ok(json!({
                        "proposal_id": r.try_get::<Uuid, _>("proposal_id")?,
                        "space_id": space_id,
                        "kind": r.try_get::<String, _>("kind")?,
                        "status": r.try_get::<String, _>("status")?,
                        "target_branch_id": r.try_get::<Option<Uuid>, _>("target_branch_id")?,
                        "base_commit_id": r.try_get::<Option<Uuid>, _>("base_commit_id")?,
                        "payload": r.try_get::<Value, _>("payload")?,
                        "diff": r.try_get::<Option<Value>, _>("diff")?.unwrap_or(Value::Null),
                        "created_by": r.try_get::<String, _>("created_by")?,
                        "created_at": ts_str(r.try_get::<DateTime<Utc>, _>("created_at")?),
                    }))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_list_conflict_sets(&self, auth: &AuthContext, space_id: Uuid, p: &ConflictSetListParams) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        let statuses = match parse_csv_enum(p.status.as_deref(), &["open", "resolved", "superseded"], "status")? {
            Some(s) => s,
            None => vec!["open".to_string()],
        };
        let limit = clamp_limit(p.limit, 50);
        let (cur_ts, cur_id) = decode_ts_uuid_cursor(p.cursor.as_deref())?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let rows = sqlx::query(
                        "SELECT c.conflict_id, c.status, c.policy_reason_code, c.resolution_note, c.resolved_by, c.created_at, c.resolved_at,
                                (SELECT count(*) FROM conflict_members cm WHERE cm.space_id=c.space_id AND cm.conflict_id=c.conflict_id) AS member_count
                         FROM conflict_sets c WHERE c.space_id=$1 AND c.status = ANY($2::text[])
                           AND ($3::timestamptz IS NULL OR (c.created_at, c.conflict_id) < ($3, $4::uuid))
                         ORDER BY c.created_at DESC, c.conflict_id DESC LIMIT $5",
                    )
                    .bind(space_id)
                    .bind(&statuses)
                    .bind(cur_ts)
                    .bind(cur_id)
                    .bind(limit)
                    .fetch_all(&mut *conn)
                    .await?;
                    let mut items = Vec::new();
                    for r in &rows {
                        items.push(json!({
                            "conflict_id": r.try_get::<Uuid, _>("conflict_id")?,
                            "status": r.try_get::<String, _>("status")?,
                            "policy_reason_code": r.try_get::<String, _>("policy_reason_code")?,
                            "resolution_note": r.try_get::<Option<String>, _>("resolution_note")?,
                            "resolved_by": r.try_get::<Option<String>, _>("resolved_by")?,
                            "created_at": ts_str(r.try_get::<DateTime<Utc>, _>("created_at")?),
                            "resolved_at": ts_opt(r.try_get::<Option<DateTime<Utc>>, _>("resolved_at")?),
                            "member_count": r.try_get::<i64, _>("member_count")?,
                        }));
                    }
                    let next_cursor = if items.len() as i64 == limit {
                        let ts = items.last().and_then(|i| i["created_at"].as_str()).unwrap_or("").to_string();
                        let id = items.last().and_then(|i| i["conflict_id"].as_str()).unwrap_or("").to_string();
                        json!(encode_cursor(&json!([ts, id])))
                    } else {
                        Value::Null
                    };
                    Ok(json!({"items": items, "next_cursor": next_cursor}))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_get_conflict_set(&self, auth: &AuthContext, space_id: Uuid, conflict_id: Uuid) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let c = sqlx::query(
                        "SELECT conflict_id, slot_id, status, policy_reason_code, resolution_note, resolved_by, created_at, resolved_at
                         FROM conflict_sets WHERE space_id=$1 AND conflict_id=$2",
                    )
                    .bind(space_id)
                    .bind(conflict_id)
                    .fetch_optional(&mut *conn)
                    .await?
                    .ok_or_else(|| StoreError::not_found("conflict set not found"))?;
                    let mrows = sqlx::query(
                        "SELECT cm.revision_id, cm.stance, r.assertion_id, r.subject_entity_id, r.predicate_id,
                                r.object_entity_id, r.object_value, r.valid_from, r.valid_to, r.confidence,
                                r.initial_status, r.epistemic_origin
                         FROM conflict_members cm
                         JOIN assertion_revisions r ON r.space_id=cm.space_id AND r.revision_id=cm.revision_id
                         WHERE cm.space_id=$1 AND cm.conflict_id=$2
                         ORDER BY CASE cm.stance WHEN 'incumbent_value' THEN 0 WHEN 'proposed_value' THEN 1 ELSE 2 END, cm.revision_id",
                    )
                    .bind(space_id)
                    .bind(conflict_id)
                    .fetch_all(&mut *conn)
                    .await?;
                    let mut members = Vec::new();
                    for r in &mrows {
                        members.push(json!({
                            "revision_id": r.try_get::<Uuid, _>("revision_id")?,
                            "stance": r.try_get::<String, _>("stance")?,
                            "assertion_id": r.try_get::<Uuid, _>("assertion_id")?,
                            "subject_entity_id": r.try_get::<Uuid, _>("subject_entity_id")?,
                            "predicate_id": r.try_get::<String, _>("predicate_id")?,
                            "object_entity_id": r.try_get::<Option<Uuid>, _>("object_entity_id")?,
                            "object_value": r.try_get::<Option<Value>, _>("object_value")?.unwrap_or(Value::Null),
                            "valid_from": ts_str(r.try_get::<DateTime<Utc>, _>("valid_from")?),
                            "valid_to": ts_opt(r.try_get::<Option<DateTime<Utc>>, _>("valid_to")?),
                            "confidence": r.try_get::<f64, _>("confidence")?,
                            "initial_status": r.try_get::<String, _>("initial_status")?,
                            "epistemic_origin": r.try_get::<String, _>("epistemic_origin")?,
                        }));
                    }
                    Ok(json!({
                        "conflict_id": conflict_id,
                        "space_id": space_id,
                        "slot_id": c.try_get::<Option<Uuid>, _>("slot_id")?,
                        "status": c.try_get::<String, _>("status")?,
                        "policy_reason_code": c.try_get::<String, _>("policy_reason_code")?,
                        "resolution_note": c.try_get::<Option<String>, _>("resolution_note")?,
                        "resolved_by": c.try_get::<Option<String>, _>("resolved_by")?,
                        "created_at": ts_str(c.try_get::<DateTime<Utc>, _>("created_at")?),
                        "resolved_at": ts_opt(c.try_get::<Option<DateTime<Utc>>, _>("resolved_at")?),
                        "members": members,
                    }))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }

    pub async fn console_list_jobs(&self, auth: &AuthContext, space_id: Uuid, p: &JobListParams) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        let statuses = parse_csv_enum(p.status.as_deref(), &JOB_STATUSES, "status")?;
        let kind = opt_non_empty(p.kind.as_deref(), 64);
        let limit = clamp_limit(p.limit, 50);
        let (cur_ts, cur_id) = decode_ts_uuid_cursor(p.cursor.as_deref())?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
            Box::pin(async move {
                let conn: &mut sqlx::PgConnection = &mut tx;
                let res = (async {
                    let jrows = sqlx::query("SELECT status, count(*) AS n FROM jobs WHERE space_id=$1 GROUP BY status")
                        .bind(space_id)
                        .fetch_all(&mut *conn)
                        .await?;
                    let mut jobs_map = serde_json::Map::new();
                    for st in JOB_STATUSES {
                        jobs_map.insert(st.to_string(), json!(0));
                    }
                    for r in jrows {
                        jobs_map.insert(r.try_get::<String, _>("status")?, json!(r.try_get::<i64, _>("n")?));
                    }
                    let rows = sqlx::query(
                        "SELECT job_id, kind, status, attempt, max_attempts, checkpoint, run_after, lease_owner, lease_expires_at, updated_at
                         FROM jobs WHERE space_id=$1
                           AND ($2::text[] IS NULL OR status = ANY($2::text[]))
                           AND ($3::text IS NULL OR kind=$3)
                           AND ($4::timestamptz IS NULL OR (updated_at, job_id) < ($4, $5::uuid))
                         ORDER BY updated_at DESC, job_id DESC LIMIT $6",
                    )
                    .bind(space_id)
                    .bind(&statuses)
                    .bind(&kind)
                    .bind(cur_ts)
                    .bind(cur_id)
                    .bind(limit)
                    .fetch_all(&mut *conn)
                    .await?;
                    let mut items = Vec::new();
                    for r in &rows {
                        items.push(json!({
                            "job_id": r.try_get::<Uuid, _>("job_id")?,
                            "kind": r.try_get::<String, _>("kind")?,
                            "status": r.try_get::<String, _>("status")?,
                            "attempt": r.try_get::<i32, _>("attempt")?,
                            "max_attempts": r.try_get::<i32, _>("max_attempts")?,
                            "checkpoint": r.try_get::<Value, _>("checkpoint")?,
                            "run_after": ts_str(r.try_get::<DateTime<Utc>, _>("run_after")?),
                            "lease_owner": r.try_get::<Option<String>, _>("lease_owner")?,
                            "lease_expires_at": ts_opt(r.try_get::<Option<DateTime<Utc>>, _>("lease_expires_at")?),
                            "updated_at": ts_str(r.try_get::<DateTime<Utc>, _>("updated_at")?),
                        }));
                    }
                    let next_cursor = if items.len() as i64 == limit {
                        let ts = items.last().and_then(|i| i["updated_at"].as_str()).unwrap_or("").to_string();
                        let id = items.last().and_then(|i| i["job_id"].as_str()).unwrap_or("").to_string();
                        json!(encode_cursor(&json!([ts, id])))
                    } else {
                        Value::Null
                    };
                    Ok(json!({"items": items, "next_cursor": next_cursor, "counts_by_status": Value::Object(jobs_map)}))
                })
                .await;
                (tx, res)
            })
        })
        .await
    }
}
