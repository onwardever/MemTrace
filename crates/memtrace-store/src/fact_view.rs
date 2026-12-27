use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::error::SResult;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactView {
    pub revision_id: Uuid,
    pub assertion_id: Uuid,
    pub space_id: Uuid,
    pub slot_id: Option<Uuid>,
    pub subject_entity_id: Uuid,
    pub subject_name: String,
    pub predicate_id: String,
    pub object_entity_id: Option<Uuid>,
    pub object_value: Option<Value>,
    pub object_name: String,
    pub scope: Value,
    pub valid_from: DateTime<Utc>,
    pub valid_to: Option<DateTime<Utc>>,
    pub modality: String,
    pub polarity: String,
    pub confidence: f64,
    pub state: String,
    pub epistemic_origin: String,
    pub trust_tier: String,
    pub source_kind: Option<String>,
    pub assertion_statement: String,
    pub experiencer_id: Option<String>,
}

impl FactView {
    pub fn object_json(&self) -> Value {
        if let Some(eid) = self.object_entity_id {
            json!({"kind": "entity", "entity_id": eid})
        } else {
            json!({"kind": "value", "value": self.object_value.clone().unwrap_or(Value::Null)})
        }
    }

    pub fn interval_json(&self) -> Value {
        json!({
            "from": self.valid_from.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            "to": self.valid_to.map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)),
        })
    }

    pub fn display_text(&self) -> String {
        if !self.assertion_statement.is_empty() {
            return self.assertion_statement.clone();
        }
        format!("{} {} {}", self.subject_name, self.predicate_id, self.object_name.trim_matches('"'))
    }

    pub fn to_conflict_json(&self) -> Value {
        json!({
            "assertion_id": self.assertion_id.to_string(),
            "revision_id": self.revision_id.to_string(),
            "object": self.object_json(),
            "scope": self.scope,
            "scope_hash": memtrace_core::hash::scope_hash(&self.scope).unwrap_or_default(),
            "valid_during": self.interval_json(),
            "trust_tier": self.trust_tier,
            "reference_time": self.valid_from.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            "state": self.state,
        })
    }
}

const FACT_VIEW_SELECT: &str = "SELECT r.revision_id, r.assertion_id, r.space_id, r.slot_id, r.subject_entity_id,
        COALESCE(es.canonical_name, r.subject_entity_id::text) AS subject_name,
        r.predicate_id, r.object_entity_id, r.object_value,
        CASE WHEN r.object_entity_id IS NOT NULL THEN COALESCE(eo.canonical_name, r.object_entity_id::text)
             ELSE COALESCE(r.object_value #>> '{}', '') END AS object_name,
        r.scope, r.valid_from, r.valid_to, r.modality, r.polarity, r.confidence, v.out_state AS state,
        r.epistemic_origin, r.trust_tier, r.source_kind, r.assertion_statement,
        ev.experiencer_id
 FROM memtrace_visible_assertions($1, $2, $3, $4, $5) v
 JOIN assertion_revisions r ON r.space_id=$1 AND r.revision_id=v.out_revision_id
 LEFT JOIN entities es ON es.space_id=$1 AND es.entity_id=r.subject_entity_id
 LEFT JOIN entities eo ON eo.space_id=$1 AND eo.entity_id=r.object_entity_id
 LEFT JOIN LATERAL (
     SELECT e.experiencer_id FROM evidence_links el
     JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id
     WHERE el.space_id=$1 AND el.revision_id=r.revision_id LIMIT 1
 ) ev ON true
 WHERE (cardinality($6::text[]) = 0 OR r.predicate_id = ANY($6::text[]))
   AND (cardinality($7::uuid[]) = 0 OR r.subject_entity_id = ANY($7::uuid[]))";

fn map_fact_row(r: &sqlx::postgres::PgRow) -> SResult<FactView> {
    Ok(FactView {
        revision_id: r.try_get("revision_id")?,
        assertion_id: r.try_get("assertion_id")?,
        space_id: r.try_get("space_id")?,
        slot_id: r.try_get("slot_id")?,
        subject_entity_id: r.try_get("subject_entity_id")?,
        subject_name: r.try_get("subject_name")?,
        predicate_id: r.try_get("predicate_id")?,
        object_entity_id: r.try_get("object_entity_id")?,
        object_value: r.try_get("object_value")?,
        object_name: r.try_get("object_name")?,
        scope: r.try_get("scope")?,
        valid_from: r.try_get("valid_from")?,
        valid_to: r.try_get("valid_to")?,
        modality: r.try_get("modality")?,
        polarity: r.try_get("polarity")?,
        confidence: r.try_get("confidence")?,
        state: r.try_get("state")?,
        epistemic_origin: r.try_get("epistemic_origin")?,
        trust_tier: r.try_get("trust_tier")?,
        source_kind: r.try_get("source_kind")?,
        assertion_statement: r.try_get("assertion_statement")?,
        experiencer_id: r.try_get("experiencer_id")?,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn query_visible_facts(
    conn: &mut PgConnection,
    space_id: Uuid,
    branch_id: Uuid,
    local_seq: i64,
    valid_at: DateTime<Utc>,
    include_disputed: bool,
    predicates: &[String],
    subject_ids: &[Uuid],
) -> SResult<Vec<FactView>> {
    let rows = sqlx::query(FACT_VIEW_SELECT)
        .bind(space_id)
        .bind(branch_id)
        .bind(local_seq)
        .bind(valid_at)
        .bind(include_disputed)
        .bind(predicates.to_vec())
        .bind(subject_ids.to_vec())
        .fetch_all(&mut *conn)
        .await?;
    rows.iter().map(map_fact_row).collect()
}

#[allow(clippy::too_many_arguments)]
pub async fn query_visible_facts_limited(
    conn: &mut PgConnection,
    space_id: Uuid,
    branch_id: Uuid,
    local_seq: i64,
    valid_at: DateTime<Utc>,
    include_disputed: bool,
    predicates: &[String],
    subject_ids: &[Uuid],
    limit: i64,
) -> SResult<Vec<FactView>> {
    let sql = format!("{FACT_VIEW_SELECT} ORDER BY r.valid_from DESC, r.revision_id ASC LIMIT $8");
    let rows = sqlx::query(&sql)
        .bind(space_id)
        .bind(branch_id)
        .bind(local_seq)
        .bind(valid_at)
        .bind(include_disputed)
        .bind(predicates.to_vec())
        .bind(subject_ids.to_vec())
        .bind(limit.clamp(1, 200_000))
        .fetch_all(&mut *conn)
        .await?;
    rows.iter().map(map_fact_row).collect()
}

#[allow(clippy::too_many_arguments)]
pub async fn query_visible_facts_by_ids(
    conn: &mut PgConnection,
    space_id: Uuid,
    branch_id: Uuid,
    local_seq: i64,
    valid_at: DateTime<Utc>,
    include_disputed: bool,
    predicates: &[String],
    subject_ids: &[Uuid],
    ids: &[Uuid],
) -> SResult<Vec<FactView>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!("{FACT_VIEW_SELECT} AND r.revision_id = ANY($8::uuid[])");
    let rows = sqlx::query(&sql)
        .bind(space_id)
        .bind(branch_id)
        .bind(local_seq)
        .bind(valid_at)
        .bind(include_disputed)
        .bind(predicates.to_vec())
        .bind(subject_ids.to_vec())
        .bind(ids.to_vec())
        .fetch_all(&mut *conn)
        .await?;
    rows.iter().map(map_fact_row).collect()
}
