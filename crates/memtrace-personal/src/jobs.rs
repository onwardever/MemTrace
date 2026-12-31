use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use rusqlite::params;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::db::now_micros;
use crate::embed::floats_to_le_blob;
use crate::engine::PersonalEngine;
use crate::error::{LocalResult, PersonalError};

pub fn enqueue_embed_job(
    conn: &rusqlite::Connection,
    space_id: Uuid,
    kind: &str,
    item_id: &str,
    model_profile_id: &str,
    text: &str,
) -> LocalResult<Option<String>> {
    let dedupe_key = format!("{item_id}:{model_profile_id}");
    let input = serde_json::to_string(&json!({
        "item_kind": kind,
        "item_id": item_id,
        "model_profile_id": model_profile_id,
        "text": text,
    }))
    .unwrap_or_else(|_| "{}".into());
    let now = now_micros();
    let existing: Option<(String, String)> = conn
        .query_row(
            "SELECT job_id, status FROM jobs WHERE space_id=?1 AND kind='embed_text' AND dedupe_key=?2",
            params![space_id.to_string(), dedupe_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    if let Some((jid, st)) = existing {
        if st == "queued" || st == "running" || st == "retry_wait" {
            return Ok(None);
        }
        conn.execute(
            "UPDATE jobs SET status='queued', run_after=?1, attempt=0, input_json=?2, updated_at=?1, last_error=NULL WHERE job_id=?3",
            params![now, input, jid],
        )?;
        return Ok(Some(jid));
    }
    let job_id = Uuid::now_v7().to_string();
    conn.execute(
        "INSERT INTO jobs(job_id, space_id, kind, status, dedupe_key, run_after, attempt, max_attempts, input_json, updated_at, created_at) \
         VALUES(?1, ?2, 'embed_text', 'queued', ?3, ?4, 0, 5, ?5, ?4, ?4)",
        params![job_id, space_id.to_string(), dedupe_key, now, input],
    )?;
    Ok(Some(job_id))
}

pub fn enqueue_simple_job(conn: &rusqlite::Connection, space_id: Uuid, kind: &str, dedupe_key: &str) -> LocalResult<String> {
    let now = now_micros();
    if let Ok(jid) = conn.query_row(
        "SELECT job_id FROM jobs WHERE space_id=?1 AND kind=?2 AND dedupe_key=?3 AND status IN ('queued','running','retry_wait') LIMIT 1",
        rusqlite::params![space_id.to_string(), kind, dedupe_key], |r| r.get::<_, String>(0),
    ) {
        return Ok(jid);
    }
    let jid = Uuid::now_v7().to_string();
    conn.execute(
        "INSERT INTO jobs(job_id, space_id, kind, status, dedupe_key, run_after, attempt, max_attempts, input_json, updated_at, created_at)          VALUES(?1,?2,?3,'queued',?4,?5,0,3,?6,?5,?5) ON CONFLICT(space_id, kind, dedupe_key) DO NOTHING",
        rusqlite::params![jid, space_id.to_string(), kind, dedupe_key, now, serde_json::json!({"space_id": space_id.to_string()}).to_string()],
    )?;
    Ok(jid)
}

pub fn enqueue_reembed_all(conn: &rusqlite::Connection, space_id: Uuid, model_profile_id: &str) -> LocalResult<String> {
    let dedupe_key = format!("all:{model_profile_id}");
    let now = now_micros();
    let input = serde_json::to_string(&json!({"model_profile_id": model_profile_id})).unwrap_or_else(|_| "{}".into());
    // jobs has unconditional UNIQUE(space_id, kind, dedupe_key): a previously succeeded/failed reembed_all
    // for the same profile must be re-queued in place instead of failing with a UNIQUE violation.
    let existing: Option<String> = conn
        .query_row(
            "SELECT job_id FROM jobs WHERE space_id=?1 AND kind='reembed_all' AND dedupe_key=?2",
            params![space_id.to_string(), dedupe_key],
            |r| r.get(0),
        )
        .ok();
    if let Some(jid) = existing {
        conn.execute(
            "UPDATE jobs SET status='queued', run_after=?1, attempt=0, max_attempts=5, input_json=?2, updated_at=?1, last_error=NULL WHERE job_id=?3",
            params![now, input, jid],
        )?;
        return Ok(jid);
    }
    let job_id = Uuid::now_v7().to_string();
    conn.execute(
        "INSERT INTO jobs(job_id, space_id, kind, status, dedupe_key, run_after, attempt, max_attempts, input_json, updated_at, created_at) \
         VALUES(?1, ?2, 'reembed_all', 'queued', ?3, ?4, 0, 5, ?5, ?4, ?4)",
        params![job_id, space_id.to_string(), dedupe_key, now, input],
    )?;
    Ok(job_id)
}

pub struct JobWorkerHandle {
    stop: Arc<AtomicBool>,
    pub join: Option<tokio::task::JoinHandle<()>>,
}

impl JobWorkerHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for JobWorkerHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

pub fn spawn_job_worker(engine: Arc<PersonalEngine>) -> JobWorkerHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let join = tokio::spawn(async move {
        loop {
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            let did_work = run_one_job_step(&engine).await.unwrap_or(false);
            if !did_work {
                tokio::time::sleep(Duration::from_millis(200)).await;
            } else {
                tokio::task::yield_now().await;
            }
        }
        let _ = engine.db().write(|conn| {
            let now = now_micros();
            conn.execute("UPDATE jobs SET status='queued', updated_at=?1 WHERE status='running'", params![now])?;
            Ok(())
        }).await;
    });
    JobWorkerHandle { stop, join: Some(join) }
}

async fn claim_next_job(engine: &PersonalEngine) -> LocalResult<Option<(String, String, Value, i64, i64)>> {
    engine.db().write(|conn| {
        let now = now_micros();
        let row: Option<(String, String, String, i64, i64)> = conn
            .query_row(
                "SELECT job_id, kind, input_json, attempt, max_attempts FROM jobs \
                 WHERE status IN ('queued', 'retry_wait') AND run_after <= ?1 \
                 ORDER BY run_after ASC, created_at ASC LIMIT 1",
                params![now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        let Some((jid, kind, input_s, attempt, max_attempts)) = row else { return Ok(None) };
        let changed = conn.execute(
            "UPDATE jobs SET status='running', attempt=?1, updated_at=?2 WHERE job_id=?3 AND status IN ('queued', 'retry_wait')",
            params![attempt + 1, now, jid],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let val = serde_json::from_str::<Value>(&input_s).unwrap_or_else(|_| json!({}));
        Ok(Some((jid, kind, val, attempt + 1, max_attempts)))
    }).await
}

async fn mark_job_succeeded(engine: &PersonalEngine, jid: &str) -> LocalResult<()> {
    let jid_c = jid.to_string();
    engine.db().write(move |conn| {
        let now = now_micros();
        conn.execute(
            "UPDATE jobs SET status='succeeded', updated_at=?1, last_error=NULL WHERE job_id=?2",
            params![now, jid_c],
        )?;
        Ok(())
    }).await
}

async fn mark_job_failed(engine: &PersonalEngine, jid: &str, attempt: i64, max_attempts: i64, err: &PersonalError) -> LocalResult<()> {
    let jid_c = jid.to_string();
    let err_msg = format!("{}: {}", err.code, err.message).chars().take(500).collect::<String>();
    engine.db().write(move |conn| {
        let now = now_micros();
        let backoff_ms = 500u64.saturating_mul(1u64 << attempt.min(6));
        let next_run = chrono::DateTime::from_timestamp_millis((Utc::now().timestamp_millis() + backoff_ms as i64).max(0))
            .map(crate::db::to_micros_str)
            .unwrap_or_else(now_micros);
        let st = if attempt >= max_attempts { "failed" } else { "retry_wait" };
        conn.execute(
            "UPDATE jobs SET status=?1, run_after=?2, updated_at=?3, last_error=?4 WHERE job_id=?5",
            params![st, next_run, now, err_msg, jid_c],
        )?;
        Ok(())
    }).await
}

async fn run_one_job_step(engine: &PersonalEngine) -> LocalResult<bool> {
    let Some((jid, kind, input, attempt, max_attempts)) = claim_next_job(engine).await? else {
        return Ok(false);
    };
    match kind.as_str() {
        "embed_text" => {
            match execute_embed_text_job(engine, &input).await {
                Ok(()) => mark_job_succeeded(engine, &jid).await?,
                Err(e) => mark_job_failed(engine, &jid, attempt, max_attempts, &e).await?,
            }
        }
        "reembed_all" => match execute_reembed_batch_job(engine, &input).await {
            Ok(true) => mark_job_succeeded(engine, &jid).await?,
            Ok(false) => {
                engine.db().write({
                    let jid = jid.clone();
                    move |conn| {
                        let now = now_micros();
                        conn.execute(
                            "UPDATE jobs SET status='queued', attempt=0, updated_at=?1 WHERE job_id=?2",
                            params![now, jid],
                        )?;
                        Ok(())
                    }
                }).await?;
            }
            Err(e) => mark_job_failed(engine, &jid, attempt, max_attempts, &e).await?,
        },
        "entity_merge_candidates" => {
            let sid = input.get("space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).unwrap_or_else(|| engine.default_space_id());
            let r = engine.db().write(move |conn| {
                crate::entity_merge::propose_entity_merge_candidates_local(conn, sid, "consolidator:jobs", 200)?;
                Ok(())
            }).await;
            match r {
                Ok(()) => mark_job_succeeded(engine, &jid).await?,
                Err(e) => mark_job_failed(engine, &jid, attempt, max_attempts, &e).await?,
            }
        }
        "retention_sweep" => {
            let sid = input.get("space_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()).unwrap_or_else(|| engine.default_space_id());
            let r = engine.db().write(move |conn| {
                crate::entity_merge::run_retention_sweep_local(conn, sid, "consolidator:jobs")?;
                Ok(())
            }).await;
            match r {
                Ok(()) => mark_job_succeeded(engine, &jid).await?,
                Err(e) => mark_job_failed(engine, &jid, attempt, max_attempts, &e).await?,
            }
        }
        other => {
            let e = PersonalError::invalid_params(format!("unknown local job kind '{other}'"));
            mark_job_failed(engine, &jid, max_attempts, max_attempts, &e).await?;
        }
    }
    Ok(true)
}

async fn execute_embed_text_job(engine: &PersonalEngine, input: &Value) -> LocalResult<()> {
    let item_kind = input.get("item_kind").and_then(Value::as_str).unwrap_or("episode").to_string();
    let item_id = input.get("item_id").and_then(Value::as_str).unwrap_or("").to_string();
    let text = input.get("text").and_then(Value::as_str).unwrap_or("").to_string();
    if item_id.is_empty() || text.is_empty() {
        return Ok(());
    }
    let profile = engine.current_embedder().profile();
    let vectors = engine.current_embedder().embed(std::slice::from_ref(&text)).await?;
    let vec = vectors.into_iter().next().unwrap_or_default();
    if vec.len() != profile.dim as usize {
        return Err(PersonalError::business("MTX-EMBEDDING-DIM-MISMATCH", "embedded vector dim mismatch"));
    }
    let blob = floats_to_le_blob(&vec);
    let src_hash = memtrace_core::hash::sha_tag(text.as_bytes());
    engine.db().write(move |conn| {
        let now = now_micros();
        conn.execute(
            "INSERT INTO embeddings(item_kind, item_id, model_profile_id, model_fingerprint, dim, vector_le_f32, source_text_sha256, updated_at)              VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)              ON CONFLICT(item_kind, item_id, model_profile_id) DO UPDATE SET vector_le_f32=excluded.vector_le_f32, model_fingerprint=excluded.model_fingerprint, dim=excluded.dim, source_text_sha256=excluded.source_text_sha256, updated_at=excluded.updated_at",
            params![item_kind, item_id, profile.model_profile_id, profile.fingerprint_sha256, profile.dim as i64, blob, src_hash, now],
        )?;
        Ok(())
    }).await
}

pub async fn run_jobs_until_idle(engine: &PersonalEngine, max_steps: usize) -> LocalResult<usize> {
    let mut steps = 0usize;
    while steps < max_steps {
        let did = run_one_job_step(engine).await?;
        if !did {
            break;
        }
        steps += 1;
    }
    Ok(steps)
}

/// Processes one batch of items lacking embeddings for the active profile.
/// Returns `true` when no items remain (job can be marked succeeded), `false` to continue next batch.
async fn execute_reembed_batch_job(engine: &PersonalEngine, _input: &Value) -> LocalResult<bool> {
    let profile = engine.current_embedder().profile();
    let candidates: Vec<(String, String, String)> = engine.db().read({
        let target_pid = profile.model_profile_id.clone();
        move |conn| {
            let mut out: Vec<(String, String, String)> = Vec::new();
            {
                // Filter missing vectors for the active profile INSIDE SQL before LIMIT. Selecting a fixed
                // LIMIT 2000 slice first and filtering in Rust starved all rows beyond the first 2000 once
                // the first 2000 were embedded (false "done" after 2000 embeddings).
                let mut s1 = conn.prepare(
                    "SELECT e.episode_id, COALESCE(json_extract(e.content_json, '$.inline_text'), '') FROM episodes e WHERE e.erased_at IS NULL AND NOT EXISTS (SELECT 1 FROM embeddings em WHERE em.item_kind='episode' AND em.item_id=e.episode_id AND em.model_profile_id=?1) ORDER BY e.episode_id LIMIT 128"
                )?;
                let rows = s1.query_map(params![target_pid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for r in rows.flatten() {
                    out.push(("episode".into(), r.0, r.1));
                }
            }
            {
                let mut s2 = conn.prepare(
                    "SELECT ar.revision_id, ar.predicate_id, COALESCE(ar.object_value_json, ''), ar.object_entity_id FROM assertion_revisions ar WHERE NOT EXISTS (SELECT 1 FROM embeddings em WHERE em.item_kind='fact' AND em.item_id=ar.revision_id AND em.model_profile_id=?1) ORDER BY ar.revision_id LIMIT 128"
                )?;
                let rows = s2.query_map(params![target_pid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)))?;
                for r in rows.flatten() {
                    let (rid, pred, raw_ov, oe_opt) = r;
                    let label = if let Some(oe_s) = oe_opt {
                        conn.query_row("SELECT canonical_name FROM entities WHERE entity_id=?1 LIMIT 1", rusqlite::params![oe_s], |er| er.get::<_, String>(0)).ok().unwrap_or_default()
                    } else {
                        serde_json::from_str::<String>(&raw_ov).unwrap_or(raw_ov)
                    };
                    let text = if label.is_empty() { pred } else { format!("{pred} {label}") };
                    out.push(("fact".into(), rid, text));
                }
            }
            out.truncate(128);
            Ok(out)
        }
    }).await?;

    if candidates.is_empty() {
        return Ok(true);
    }

    let texts: Vec<String> = candidates.iter().map(|(_, _, t)| t.clone()).collect();
    let vectors = engine.current_embedder().embed(&texts).await?;
    let mpid_for_write = profile.model_profile_id.clone();
    engine.db().write(move |conn| {
        let now = now_micros();
        for ((k, id, t), v) in candidates.into_iter().zip(vectors) {
            if v.len() != profile.dim as usize {
                continue;
            }
            let blob = floats_to_le_blob(&v);
            let h = memtrace_core::hash::sha_tag(t.as_bytes());
            conn.execute(
                "INSERT INTO embeddings(item_kind, item_id, model_profile_id, model_fingerprint, dim, vector_le_f32, source_text_sha256, updated_at)                  VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)                  ON CONFLICT(item_kind, item_id, model_profile_id) DO UPDATE SET vector_le_f32=excluded.vector_le_f32, model_fingerprint=excluded.model_fingerprint, dim=excluded.dim, source_text_sha256=excluded.source_text_sha256, updated_at=excluded.updated_at",
                params![k, id, mpid_for_write.clone(), profile.fingerprint_sha256, profile.dim as i64, blob, h, now],
            )?;
        }
        Ok(())
    }).await?;

    let still_missing: i64 = engine.db().read(move |conn| {
        let n: i64 = conn.query_row(
            "SELECT (SELECT COUNT(*) FROM episodes e WHERE erased_at IS NULL AND NOT EXISTS (SELECT 1 FROM embeddings em WHERE em.item_kind='episode' AND em.item_id=e.episode_id AND em.model_profile_id=?1)) +                     (SELECT COUNT(*) FROM assertion_revisions ar WHERE NOT EXISTS (SELECT 1 FROM embeddings em WHERE em.item_kind='fact' AND em.item_id=ar.revision_id AND em.model_profile_id=?1))",
            params![profile.model_profile_id],
            |r| r.get(0),
        )?;
        Ok(n)
    }).await?;
    Ok(still_missing == 0)
}
