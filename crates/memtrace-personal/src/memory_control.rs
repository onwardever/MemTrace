use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use uuid::Uuid;

use memtrace_core::hash::sha_tag;

use crate::auth::PersonalAuth;
use crate::db::{append_audit, append_branch_event, commit_on_branch, now_micros, remove_search_doc};
use crate::engine::PersonalEngine;
use crate::error::{LocalResult, PersonalError};
use crate::search::valid_fact_revision_ids;

type DerivedLineageSummary = (Vec<String>, Vec<(String, Uuid)>);

fn derive_unsupported_revisions_tx(
    conn: &Connection,
    space_id: Uuid,
    episode_ids: &[Uuid],
) -> LocalResult<DerivedLineageSummary> {
    if episode_ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let ids_json = serde_json::to_string(&episode_ids.iter().map(ToString::to_string).collect::<Vec<_>>())
        .map_err(|e| PersonalError::internal(format!("json encode failed: {e}")))?;
    let sid_s = space_id.to_string();

    let mut st_a = conn.prepare(
        "SELECT DISTINCT el.revision_id FROM evidence_links el WHERE el.space_id=?1 AND el.role='supports' \
         AND el.episode_id IN (SELECT value FROM json_each(?2)) ORDER BY el.revision_id",
    )?;
    let all_rev_ids: Vec<String> = st_a.query_map(params![sid_s, ids_json], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    drop(st_a);
    if all_rev_ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    let rev_json = serde_json::to_string(&all_rev_ids).map_err(|e| PersonalError::internal(format!("json encode failed: {e}")))?;
    let mut st_s = conn.prepare(
        "SELECT el.revision_id, COUNT(DISTINCT e.episode_id) FROM evidence_links el \
         JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id AND e.erased_at IS NULL \
         WHERE el.space_id=?1 AND el.role='supports' AND el.revision_id IN (SELECT value FROM json_each(?2)) \
         GROUP BY el.revision_id",
    )?;
    let mut surv: HashMap<String, i64> = HashMap::new();
    for r in st_s.query_map(params![sid_s, rev_json], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (k, v) = r?;
        surv.insert(k, v);
    }
    drop(st_s);

    let zero_ids: Vec<String> = all_rev_ids.iter().filter(|r| surv.get(*r).copied().unwrap_or(0) == 0).cloned().collect();
    if zero_ids.is_empty() {
        return Ok((all_rev_ids, Vec::new()));
    }
    let zero_json = serde_json::to_string(&zero_ids).map_err(|e| PersonalError::internal(format!("json encode failed: {e}")))?;
    let mut st_z = conn.prepare(
        "SELECT revision_id, assertion_id FROM assertion_revisions WHERE space_id=?1 AND revision_id IN (SELECT value FROM json_each(?2)) ORDER BY revision_id",
    )?;
    let mut pairs = Vec::new();
    for r in st_z.query_map(params![sid_s, zero_json], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (rid, aid_s) = r?;
        if let Ok(aid) = Uuid::parse_str(&aid_s) {
            pairs.push((rid, aid));
        }
    }
    Ok((all_rev_ids, pairs))
}

fn retire_derived_procedures_tx(conn: &Connection, space_id: Uuid, episode_ids: &[Uuid]) -> LocalResult<usize> {
    if episode_ids.is_empty() {
        return Ok(0);
    }
    let ids_json = serde_json::to_string(&episode_ids.iter().map(ToString::to_string).collect::<Vec<_>>())
        .map_err(|e| PersonalError::internal(format!("json encode failed: {e}")))?;
    let n = conn.execute(
        "UPDATE procedure_versions SET status = CASE WHEN status='active' THEN 'deprecated' ELSE 'quarantined' END \
         WHERE space_id=?1 AND status IN ('candidate','validating','shadow','active') \
         AND EXISTS (SELECT 1 FROM json_each(procedure_versions.derived_from_episode_ids_json) j WHERE j.value IN (SELECT value FROM json_each(?2)))",
        params![space_id.to_string(), ids_json],
    )?;
    Ok(n)
}

fn resolve_source_episodes_tx(conn: &Connection, space_id: Uuid, selector: &Value) -> LocalResult<Vec<Uuid>> {
    let ep_sel = selector
        .get("source_episode_id")
        .or_else(|| selector.get("episode_id"))
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok());
    let sess_sel = selector.get("session_id").and_then(Value::as_str).map(str::to_string);
    let mut st = conn.prepare(
        "SELECT episode_id FROM episodes WHERE space_id=?1 AND (?2 IS NULL OR episode_id=?2) AND (?3 IS NULL OR session_id=?3) ORDER BY episode_id",
    )?;
    let ids: Vec<String> = st.query_map(params![space_id.to_string(), ep_sel.map(|u| u.to_string()), sess_sel], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for s in ids {
        if let Ok(u) = Uuid::parse_str(&s) {
            out.push(u);
        }
    }
    if out.is_empty() {
        return Err(PersonalError::not_found("no episodes matched source selector"));
    }
    Ok(out)
}

impl PersonalEngine {
    pub async fn erase_episodes_with_closure(
        &self,
        auth: &PersonalAuth,
        space_id: Uuid,
        branch_id_opt: Option<Uuid>,
        ep_ids: &[Uuid],
        reason: &str,
    ) -> LocalResult<Value> {
        let mut sorted_ids = ep_ids.to_vec();
        sorted_ids.sort();
        sorted_ids.dedup();
        if sorted_ids.is_empty() {
            return Err(PersonalError::invalid_params("episode erase requires item_id uuid"));
        }
        let reason_c = reason.to_string();
        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();
        let tenant_id = self.tenant_id();

        let (commit_id, blob_candidates) = self.db().write(move |conn| {
            let branch_id = branch_id_opt.unwrap_or(crate::db::space_branch_meta(conn, space_id)?.0);
            let mut blobs: Vec<String> = Vec::new();
            for id in &sorted_ids {
                let row: Option<(Option<String>, i64, Option<String>)> = conn.query_row(
                    "SELECT erased_at, legal_hold, blob_sha256 FROM episodes WHERE space_id=?1 AND episode_id=?2",
                    params![space_id.to_string(), id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                ).optional()?;
                let Some((erased_at, legal_hold, blob_sha)) = row else {
                    return Err(PersonalError::not_found(format!("episode {id} not found")));
                };
                if legal_hold != 0 {
                    return Err(PersonalError::business("MTX-LEGAL-HOLD", "episode is under legal_hold and cannot be erased"));
                }
                if erased_at.is_some() {
                    return Err(PersonalError::business("MTX-ALREADY-ERASED", "episode is already erased"));
                }
                if let Some(b) = blob_sha {
                    if !b.trim().is_empty() {
                        blobs.push(b);
                    }
                }
            }

            let seed = sha_tag(format!("erase:{}:{}", space_id, sorted_ids.iter().map(ToString::to_string).collect::<Vec<_>>().join(",")).as_bytes());
            let receipt = commit_on_branch(conn, space_id, branch_id, &principal, &agent_id, &reason_c, &seed, None)?;
            let now = now_micros();

            for id in &sorted_ids {
                let id_s = id.to_string();
                conn.execute(
                    "UPDATE episodes SET erased_at=?1, content_json=NULL, content_sha256=NULL, blob_sha256=NULL, blob_bytes=NULL WHERE episode_id=?2 AND space_id=?3 AND erased_at IS NULL",
                    params![now, id_s, space_id.to_string()],
                )?;
                remove_search_doc(conn, "episode", &id_s)?;
                conn.execute("DELETE FROM embeddings WHERE item_kind='episode' AND item_id=?1", params![id_s])?;
            }

            let (_all_rev_ids, zero_pairs) = derive_unsupported_revisions_tx(conn, space_id, &sorted_ids)?;
            let mut seen_assertions: HashSet<Uuid> = HashSet::new();
            for (rid, aid) in &zero_pairs {
                if seen_assertions.insert(*aid) {
                    append_branch_event(conn, space_id, branch_id, *aid, receipt.local_seq, None, "retracted", receipt.commit_id, &now)?;
                    remove_search_doc(conn, "fact", rid)?;
                    remove_search_doc(conn, "episode_fact", rid)?;
                    conn.execute("DELETE FROM embeddings WHERE item_kind IN ('fact','episode_fact') AND item_id=?1", params![rid])?;
                }
            }

            retire_derived_procedures_tx(conn, space_id, &sorted_ids)?;

            append_audit(
                conn, tenant_id, &principal, "correct.erase_episode", Some(space_id),
                Some("episode_set"), Some(&sorted_ids[0].to_string()), "allow",
            )?;

            Ok((receipt.commit_id, blobs))
        }).await?;

        self.cleanup_unreferenced_cas_blobs(&blob_candidates).await;

        Ok(json!({
            "status": "applied",
            "commit_id": commit_id.to_string(),
        }))
    }

    async fn cleanup_unreferenced_cas_blobs(&self, hex_candidates: &[String]) {
        let root = self.root_dir().to_path_buf();
        for hex in hex_candidates {
            if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
                continue;
            }
            let hex_c = hex.clone();
            let referenced = self.db().read(move |conn| {
                let ep_cnt: i64 = conn.query_row("SELECT COUNT(*) FROM episodes WHERE blob_sha256=?1", params![hex_c], |r| r.get(0))?;
                let proc_cnt: i64 = conn.query_row("SELECT COUNT(*) FROM procedure_versions WHERE instr(skill_manifest_json, ?1) > 0", params![hex_c], |r| r.get(0))?;
                Ok(ep_cnt + proc_cnt > 0)
            }).await;
            if matches!(referenced, Ok(false)) {
                let path: PathBuf = root.join("blobs").join("sha256").join(hex);
                if let Err(e) = std::fs::remove_file(&path) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(path = %path.display(), error = %e, "failed to remove unreferenced CAS blob after erase");
                    }
                }
            }
        }
    }

    pub async fn revoke_source_in_branch_local(
        &self,
        auth: &PersonalAuth,
        space_id: Uuid,
        branch_id_opt: Option<Uuid>,
        selector: Value,
        mode: &str,
        reason: &str,
    ) -> LocalResult<Value> {
        let mode_c = mode.to_string();
        let reason_c = reason.to_string();
        let principal = auth.principal_id.clone();
        let agent_id = auth.agent_id.clone();
        let tenant_id = self.tenant_id();

        self.db().write(move |conn| {
            let branch_id = branch_id_opt.unwrap_or(crate::db::space_branch_meta(conn, space_id)?.0);
            let ep_ids = resolve_source_episodes_tx(conn, space_id, &selector)?;
            let ep_json = serde_json::to_string(&ep_ids.iter().map(ToString::to_string).collect::<Vec<_>>())
                .map_err(|e| PersonalError::internal(format!("json encode failed: {e}")))?;
            let sid_s = space_id.to_string();
            let is_restore = mode_c == "restore";

            let mut st = conn.prepare(
                "SELECT el.revision_id, ar.assertion_id FROM evidence_links el \
                 JOIN assertion_revisions ar ON ar.space_id=el.space_id AND ar.revision_id=el.revision_id \
                 WHERE el.space_id=?1 AND el.role='supports' AND el.episode_id IN (SELECT value FROM json_each(?2)) \
                 GROUP BY el.revision_id ORDER BY el.revision_id",
            )?;
            let revs: Vec<(String, String)> = st.query_map(params![sid_s, ep_json], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(st);

            let mut by_assertion: BTreeMap<String, (Uuid, Option<Uuid>, &'static str)> = BTreeMap::new();
            for (rid_s, aid_s) in &revs {
                let (Ok(rid), Ok(aid)) = (Uuid::parse_str(rid_s), Uuid::parse_str(aid_s)) else { continue };
                let others: i64 = conn.query_row(
                    "SELECT COUNT(DISTINCT e.episode_id) FROM evidence_links el \
                     JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id AND e.erased_at IS NULL \
                     WHERE el.space_id=?1 AND el.revision_id=?2 AND el.role='supports' AND el.episode_id NOT IN (SELECT value FROM json_each(?3))",
                    params![sid_s, rid_s, ep_json],
                    |r| r.get(0),
                )?;
                if is_restore {
                    by_assertion.insert(aid_s.clone(), (aid, Some(rid), "active"));
                } else if others == 0 {
                    by_assertion.insert(aid_s.clone(), (aid, None, "retracted"));
                }
            }

            let seed = sha_tag(format!("source-{}:{}", mode_c, ep_json).as_bytes());
            let receipt = commit_on_branch(conn, space_id, branch_id, &principal, &agent_id, &reason_c, &seed, None)?;
            let now = now_micros();
            for (aid, rid_opt, st) in by_assertion.values() {
                append_branch_event(conn, space_id, branch_id, *aid, receipt.local_seq, *rid_opt, st, receipt.commit_id, &now)?;
            }
            if !is_restore {
                let _ = retire_derived_procedures_tx(conn, space_id, &ep_ids)?;
            }
            append_audit(
                conn, tenant_id, &principal, "correct.source", Some(space_id),
                Some("episode_source"), Some(&format!("{} eps", ep_ids.len())), "allow",
            )?;
            Ok(json!({"status": "applied", "commit_id": receipt.commit_id.to_string()}))
        }).await
    }

    pub async fn resolve_source_episode_ids(&self, space_id: Uuid, selector: Value, item_id: Option<Uuid>) -> LocalResult<Vec<Uuid>> {
        let mut sel = if selector.is_object() { selector } else { json!({}) };
        if sel.get("source_episode_id").is_none() {
            if let Some(i) = item_id {
                sel["source_episode_id"] = json!(i.to_string());
            }
        }
        self.db().read(move |conn| resolve_source_episodes_tx(conn, space_id, &sel)).await
    }

    pub async fn verify_episode_erasure_local(&self, auth: &PersonalAuth, space_id: Uuid, ep_id: Uuid) -> LocalResult<Value> {
        let _ = auth;
        self.db().read(move |conn| {
            let default_branch = crate::db::space_branch_meta(conn, space_id)?.0;
            let sid_s = space_id.to_string();
            let eid_s = ep_id.to_string();
            let row: Option<(Option<String>, i64)> = conn.query_row(
                "SELECT erased_at, (CASE WHEN content_json IS NULL AND content_sha256 IS NULL AND blob_sha256 IS NULL AND blob_bytes IS NULL THEN 1 ELSE 0 END) FROM episodes WHERE space_id=?1 AND episode_id=?2",
                params![sid_s, eid_s],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional()?;
            let Some((erased_at, cleared_flag)) = row else {
                return Err(PersonalError::not_found(format!("episode {eid_s} not found")));
            };
            let erased = erased_at.is_some();
            let tombstone_clean = cleared_flag == 1;

            let search_residue: i64 = conn.query_row(
                "SELECT COUNT(*) FROM search_docs WHERE item_kind='episode' AND item_id=?1",
                params![eid_s], |r| r.get(0),
            )?;
            let emb_residue: i64 = conn.query_row(
                "SELECT COUNT(*) FROM embeddings WHERE item_kind='episode' AND item_id=?1",
                params![eid_s], |r| r.get(0),
            )?;

            let (all_affected, zero_pairs) = derive_unsupported_revisions_tx(conn, space_id, &[ep_id])?;
            let zero_rev_ids: Vec<String> = zero_pairs.iter().map(|(r, _)| r.clone()).collect();

            let mut branch_ids: Vec<Uuid> = Vec::new();
            {
                let mut bst = conn.prepare("SELECT branch_id FROM branches WHERE space_id=?1")?;
                for s in bst.query_map(params![sid_s], |r| r.get::<_, String>(0))?.flatten() {
                    if let Ok(u) = Uuid::parse_str(&s) {
                        branch_ids.push(u);
                    }
                }
            }
            if !branch_ids.contains(&default_branch) {
                branch_ids.push(default_branch);
            }

            let mut leaking_derived: Vec<String> = Vec::new();
            for bid in branch_ids {
                let visible = valid_fact_revision_ids(conn, space_id, bid, i64::MAX / 2, &now_micros(), true, &all_affected)?;
                for rid in visible {
                    if zero_rev_ids.contains(&rid) && !leaking_derived.contains(&rid) {
                        leaking_derived.push(rid);
                    }
                }
            }

            let ep_json = json!([eid_s]).to_string();
            let active_derived_procs: i64 = conn.query_row(
                "SELECT COUNT(*) FROM procedure_versions WHERE space_id=?1 AND status IN ('active','candidate','validating','shadow') \
                 AND EXISTS (SELECT 1 FROM json_each(procedure_versions.derived_from_episode_ids_json) j WHERE j.value IN (SELECT value FROM json_each(?2)))",
                params![sid_s, ep_json], |r| r.get(0),
            )?;

            let ok = erased
                && tombstone_clean
                && search_residue == 0
                && emb_residue == 0
                && leaking_derived.is_empty()
                && active_derived_procs == 0;

            Ok(json!({
                "episode_id": eid_s,
                "erased": erased,
                "tombstone_clean": tombstone_clean,
                "search_docs_residue": search_residue,
                "embeddings_residue": emb_residue,
                "unsupported_derived_revisions_total": zero_rev_ids.len(),
                "leaking_derived_revisions": leaking_derived,
                "active_derived_procedure_residue": active_derived_procs,
                "ok": ok,
            }))
        }).await
    }
}
