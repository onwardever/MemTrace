use std::collections::HashSet;

use serde_json::{json, Value};

use crate::db::{remove_search_doc, upsert_search_doc};
use crate::engine::fact_text_repr;
use crate::{LocalResult, PersonalEngine};

/// Reconciles `search_docs` with canonical non-erased episodes, assertion revisions and procedure
/// versions inside a single write transaction, then runs SQLite FTS5's official external-content
/// `rebuild` command to atomically rebuild `items_fts` from `search_docs`.
pub async fn rebuild_search_indexes(engine: &PersonalEngine) -> LocalResult<Value> {
    if engine.db().read_only {
        return Err(crate::PersonalError::scope_denied("cannot rebuild indexes on a read-only database handle"));
    }

    engine.db().write(|conn| -> LocalResult<Value> {
        let mut expected_keys: HashSet<(String, String)> = HashSet::new();
        let mut ep_count = 0usize;
        let mut fact_count = 0usize;
        let mut proc_count = 0usize;

        {
            let mut stmt = conn.prepare("SELECT episode_id, content_json FROM episodes WHERE erased_at IS NULL AND content_json IS NOT NULL")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for r in rows.flatten() {
                let Ok(v) = serde_json::from_str::<Value>(&r.1) else { continue };
                let Some(text) = v.get("inline_text").and_then(Value::as_str) else { continue };
                if text.is_empty() {
                    continue;
                }
                let title: String = text.chars().take(64).collect();
                upsert_search_doc(conn, "episode", &r.0, &title, text)?;
                expected_keys.insert(("episode".to_string(), r.0));
                ep_count += 1;
            }
        }

        {
            let mut stmt = conn.prepare("SELECT revision_id, predicate_id, object_entity_id, object_value_json, space_id FROM assertion_revisions")?;
            let rows = stmt.query_map([], |r| Ok((
                r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, String>(4)?,
            )))?;
            for r in rows.flatten() {
                let oe_uuid = r.2.as_deref().and_then(|s| uuid::Uuid::parse_str(s).ok());
                let space_u = uuid::Uuid::parse_str(&r.4).unwrap_or_else(|_| uuid::Uuid::nil());
                let ov_val: Option<Value> = r.3.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok());
                let ft = fact_text_repr(&r.1, oe_uuid, &ov_val, conn, space_u);
                upsert_search_doc(conn, "fact", &r.0, &r.1, &ft)?;
                expected_keys.insert(("fact".to_string(), r.0));
                fact_count += 1;
            }
        }

        {
            let mut stmt = conn.prepare("SELECT procedure_version_id, name, display_description FROM procedure_versions")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))?;
            for r in rows.flatten() {
                let desc = r.2.unwrap_or_default();
                upsert_search_doc(conn, "procedure", &r.0, &r.1, &desc)?;
                expected_keys.insert(("procedure".to_string(), r.0));
                proc_count += 1;
            }
        }

        let mut existing_docs: Vec<(String, String)> = Vec::new();
        {
            let mut stmt = conn.prepare("SELECT item_kind, item_id FROM search_docs")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for r in rows.flatten() {
                existing_docs.push(r);
            }
        }
        let mut orphan_removed = 0usize;
        for (kind, id) in existing_docs {
            if !expected_keys.contains(&(kind.clone(), id.clone())) {
                remove_search_doc(conn, &kind, &id)?;
                orphan_removed += 1;
            }
        }

        conn.execute("INSERT INTO items_fts(items_fts) VALUES('rebuild')", [])?;
        let quick: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;

        Ok(json!({
            "ok": quick == "ok",
            "quick_check": quick,
            "episodes_indexed": ep_count,
            "facts_indexed": fact_count,
            "procedures_indexed": proc_count,
            "orphan_docs_removed": orphan_removed,
            "search_docs_total": expected_keys.len(),
            "fts_rebuilt": true,
        }))
    }).await
}
