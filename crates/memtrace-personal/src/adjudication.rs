use rusqlite::{params, Connection};
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::adjudication::{conflict_input_state_hash, CONFLICT_POLICY_VERSION};

use crate::db::now_micros;
use crate::error::LocalResult;

pub fn conflict_state_hash_local(conn: &Connection, space_id: Uuid, conflict_id: &str, status: &str) -> LocalResult<String> {
    let mut stmt = conn.prepare(
        "SELECT cm.revision_id, cm.stance, ar.assertion_id \
         FROM conflict_members cm LEFT JOIN assertion_revisions ar \
           ON ar.space_id=cm.space_id AND ar.revision_id=cm.revision_id \
         WHERE cm.space_id=?1 AND cm.conflict_id=?2",
    )?;
    let rows = stmt.query_map(params![space_id.to_string(), conflict_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut members: Vec<(String, String, String)> = Vec::new();
    for r in rows {
        let (rid, stance, aid) = r?;
        members.push((rid, stance, aid.unwrap_or_default()));
    }
    Ok(conflict_input_state_hash(&space_id.to_string(), conflict_id, status, &members))
}

pub fn record_auto_policy_local(
    conn: &Connection,
    space_id: Uuid,
    subject_id: &str,
    input_state_hash: &str,
    verdict: &Value,
    actor: &str,
    commit_id: Option<&str>,
) -> LocalResult<()> {
    conn.execute(
        "INSERT INTO adjudications(adjudication_id, space_id, adjudication_key, kind, subject_id, input_state_hash, request_hash, policy_version, verdict_json, actor_principal_id, commit_id, created_at) \
         VALUES(?1,?2,?3,'auto_policy',?4,?5,?5,?6,?7,?8,?9,?10) \
         ON CONFLICT(space_id, adjudication_key) DO NOTHING",
        params![
            Uuid::now_v7().to_string(),
            space_id.to_string(),
            format!("auto:{input_state_hash}"),
            subject_id,
            input_state_hash,
            CONFLICT_POLICY_VERSION,
            verdict.to_string(),
            actor,
            commit_id,
            now_micros(),
        ],
    )?;
    Ok(())
}

pub fn list_adjudications_local(
    conn: &Connection,
    space_id: Uuid,
    item_filter: Option<&str>,
    limit: i64,
) -> LocalResult<Vec<Value>> {
    let filt = item_filter.filter(|s| !s.trim().is_empty()).map(str::to_string);
    let mut sql = String::from(
        "SELECT adjudication_id, adjudication_key, kind, subject_id, input_state_hash, request_hash, policy_version, verdict_json, actor_principal_id, commit_id, created_at \
         FROM adjudications WHERE space_id=?1",
    );
    let mut ps: Vec<rusqlite::types::Value> = vec![space_id.to_string().into()];
    if let Some(f) = filt {
        let idx = ps.len() + 1;
        sql.push_str(&format!(" AND (subject_id=?{idx} OR adjudication_key=?{idx} OR verdict_json LIKE '%' || ?{idx} || '%')"));
        ps.push(f.into());
    }
    let lim_idx = ps.len() + 1;
    sql.push_str(&format!(" ORDER BY created_at DESC, adjudication_id DESC LIMIT ?{lim_idx}"));
    ps.push(limit.clamp(1, 500).into());

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(ps), |r| {
        let vj: String = r.get(7)?;
        let verdict: Value = serde_json::from_str(&vj).unwrap_or(Value::Null);
        Ok(json!({
            "adjudication_id": r.get::<_, String>(0)?,
            "adjudication_key": r.get::<_, String>(1)?,
            "kind": r.get::<_, String>(2)?,
            "subject_id": r.get::<_, String>(3)?,
            "input_state_hash": r.get::<_, String>(4)?,
            "request_hash": r.get::<_, String>(5)?,
            "policy_version": r.get::<_, String>(6)?,
            "verdict": verdict,
            "actor_principal_id": r.get::<_, String>(8)?,
            "commit_id": r.get::<_, Option<String>>(9)?,
            "created_at": r.get::<_, String>(10)?,
        }))
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}
