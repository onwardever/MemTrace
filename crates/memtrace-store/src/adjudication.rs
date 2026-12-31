use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::adjudication::{conflict_input_state_hash, CONFLICT_POLICY_VERSION};

use crate::error::SResult;

pub async fn conflict_state_hash_tx(conn: &mut PgConnection, space_id: Uuid, conflict_id: Uuid, status: &str) -> SResult<String> {
    let rows = sqlx::query(
        "SELECT cm.revision_id, cm.stance, ar.assertion_id \
         FROM conflict_members cm LEFT JOIN assertion_revisions ar \
           ON ar.space_id=cm.space_id AND ar.revision_id=cm.revision_id \
         WHERE cm.space_id=$1 AND cm.conflict_id=$2",
    )
    .bind(space_id)
    .bind(conflict_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut members: Vec<(String, String, String)> = Vec::new();
    for r in rows {
        let rid: Uuid = r.try_get("revision_id")?;
        let stance: String = r.try_get("stance")?;
        let aid: Option<Uuid> = r.try_get("assertion_id")?;
        members.push((rid.to_string(), stance, aid.map(|u| u.to_string()).unwrap_or_default()));
    }
    Ok(conflict_input_state_hash(&space_id.to_string(), &conflict_id.to_string(), status, &members))
}

pub async fn record_auto_policy_tx(
    conn: &mut PgConnection,
    space_id: Uuid,
    subject_id: &str,
    input_state_hash: &str,
    verdict: &Value,
    actor: &str,
) -> SResult<()> {
    sqlx::query(
        "INSERT INTO adjudications (tenant_id, adjudication_id, space_id, adjudication_key, kind, subject_id, input_state_hash, request_hash, policy_version, verdict, actor_principal_id) \
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, 'auto_policy', $4, $5, $5, $6, $7, $8) \
         ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(space_id)
    .bind(format!("auto:{input_state_hash}"))
    .bind(subject_id)
    .bind(input_state_hash)
    .bind(CONFLICT_POLICY_VERSION)
    .bind(verdict)
    .bind(actor)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn list_adjudications_tx(
    conn: &mut PgConnection,
    space_id: Uuid,
    item_filter: Option<String>,
    limit: i64,
) -> SResult<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT adjudication_id, adjudication_key, kind, subject_id, input_state_hash, request_hash, policy_version, verdict, actor_principal_id, commit_id, created_at \
         FROM adjudications WHERE space_id=$1 \
         AND ($2::text IS NULL OR subject_id=$2 OR adjudication_key=$2 OR verdict::text LIKE '%' || $2 || '%') \
         ORDER BY created_at DESC, adjudication_id DESC LIMIT $3",
    )
    .bind(space_id)
    .bind(item_filter.filter(|s| !s.trim().is_empty()))
    .bind(limit.clamp(1, 500))
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let ts: chrono::DateTime<chrono::Utc> = r.try_get("created_at")?;
        out.push(json!({
            "adjudication_id": r.try_get::<Uuid, _>("adjudication_id")?.to_string(),
            "adjudication_key": r.try_get::<String, _>("adjudication_key")?,
            "kind": r.try_get::<String, _>("kind")?,
            "subject_id": r.try_get::<String, _>("subject_id")?,
            "input_state_hash": r.try_get::<String, _>("input_state_hash")?,
            "request_hash": r.try_get::<String, _>("request_hash")?,
            "policy_version": r.try_get::<String, _>("policy_version")?,
            "verdict": r.try_get::<Value, _>("verdict")?,
            "actor_principal_id": r.try_get::<String, _>("actor_principal_id")?,
            "commit_id": r.try_get::<Option<Uuid>, _>("commit_id")?.map(|u| u.to_string()),
            "created_at": ts.to_rfc3339(),
        }));
    }
    Ok(out)
}
