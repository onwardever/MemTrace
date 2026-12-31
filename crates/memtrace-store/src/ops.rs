use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use memtrace_core::types::ScopeName;

use crate::authz::AuthContext;
use crate::commits::{append_audit, commit_batch, load_branch_meta, BranchEventSpec};
use crate::context_block::recompute_dirty_merkle_path;
use crate::engine::Engine;
use crate::error::{StoreError, SResult};
use crate::fact_view::query_visible_facts;
use crate::facts::write_fact_in_tx;
use crate::proc::{insert_procedure_version_tx, set_procedure_status_in_tx, ProcVersionSpec};

fn deterministic_uuid(seed: &str) -> Uuid {
    let h = memtrace_core::hash::sha256_hex(seed.as_bytes());
    let hex16 = &h[..32];
    Uuid::parse_str(&format!("{}-{}-{}-{}-{}", &hex16[0..8], &hex16[8..12], &hex16[12..16], &hex16[16..20], &hex16[20..32])).unwrap_or_else(|_| Uuid::now_v7())
}

impl Engine {
    pub async fn tool_consolidate(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        let mode = input.get("mode").and_then(Value::as_str).unwrap_or("propose");
        let space_id_s = input.get("space_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("space_id required for consolidate"))?;
        let space_id = Uuid::parse_str(space_id_s).map_err(|_| StoreError::invalid_params("space_id invalid uuid"))?;
        self.ensure_space_access(auth, space_id, ScopeName::Write).await?;
        let branch_id = match input.get("branch_id").and_then(Value::as_str) {
            Some(b) => Uuid::parse_str(b).map_err(|_| StoreError::invalid_params("branch_id invalid uuid"))?,
            None => self.default_branch_of(space_id).await?,
        };
        let kinds: Vec<String> = input.get("kinds").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_else(|| vec!["observations".into(), "profiles".into(), "procedures".into(), "dedupe".into(), "hierarchy".into()]);

        let merge_gov = |mut s: Value, e: Value| -> Value {
            if let (Some(sm), Some(em)) = (s.as_object_mut(), e.as_object()) {
                for (k, v) in em {
                    sm.insert(k.clone(), v.clone());
                }
            }
            s
        };
        if mode == "dry_run" {
            let summary = self.consolidate_preview(auth, space_id, branch_id).await?;
            let gov = self.run_governance_consolidate_kinds(auth, space_id, &kinds, true).await?;
            return Ok(json!({"status": "dry_run", "proposal_ids": [], "summary": merge_gov(summary, gov)}));
        }

        let do_commit = mode == "commit";
        let min_root_verified = input.get("min_root_verified").and_then(Value::as_i64).unwrap_or(5).clamp(1, 1000);
        let (proposal_ids, summary) = self.run_consolidation_with_min_roots(auth, space_id, branch_id, &kinds, do_commit, min_root_verified).await?;
        let gov = self.run_governance_consolidate_kinds(auth, space_id, &kinds, false).await?;
        Ok(json!({"status": "completed", "proposal_ids": proposal_ids, "summary": merge_gov(summary, gov)}))
    }

    async fn consolidate_preview(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid) -> SResult<Value> {
        self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let bm = load_branch_meta(&mut *conn, space_id, branch_id).await?;
                let facts = query_visible_facts(&mut *conn, space_id, branch_id, bm.head_local_seq, Utc::now(), false, &[], &[]).await?;
                Ok(json!({"visible_facts": facts.len(), "branch_head_local_seq": bm.head_local_seq, "llm_calls_planned": 0}))
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn run_consolidation(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid, kinds: &[String], commit_now: bool) -> SResult<(Vec<Uuid>, Value)> {
        self.run_consolidation_with_min_roots(auth, space_id, branch_id, kinds, commit_now, 5).await
    }

    pub async fn run_consolidation_with_min_roots(&self, auth: &AuthContext, space_id: Uuid, branch_id: Uuid, kinds: &[String], commit_now: bool, min_root_verified: i64) -> SResult<(Vec<Uuid>, Value)> {
        let kset: BTreeSet<String> = kinds.iter().cloned().collect();
        let (facts, roots_map, branch_head, scopeless) = self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let bm = load_branch_meta(&mut *conn, space_id, branch_id).await?;
                let facts = query_visible_facts(&mut *conn, space_id, branch_id, bm.head_local_seq, Utc::now(), false, &[], &[]).await?;
                let mut roots: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
                let rows = sqlx::query("SELECT revision_id, episode_id FROM evidence_links WHERE space_id=$1")
                    .bind(space_id).fetch_all(&mut *conn).await?;
                for r in rows {
                    let rid: Uuid = r.try_get("revision_id")?;
                    let eid: Uuid = r.try_get("episode_id")?;
                    roots.entry(rid).or_default().push(eid);
                }
                Ok((facts, roots, bm.head_local_seq, bm))
            
    }).await;
    (tx, res)
})
}).await?;
        let _ = scopeless;

        let mut proposal_ids = Vec::new();
        let mut obs_written = 0usize;
        let mut profiles_written = 0usize;
        let mut proc_candidates = 0usize;
        let mut dedup_links = 0usize;
        let mut dirty_summaries = 0usize;

        if kset.contains("observations") || kset.contains("profiles") {
            // Group by (subject, predicate) counting independent root episodes.
            let mut groups: BTreeMap<(String, String, String), Vec<&crate::fact_view::FactView>> = BTreeMap::new();
            for f in &facts {
                let key = (f.subject_entity_id.to_string(), f.predicate_id.clone(), f.object_name.clone());
                groups.entry(key).or_default().push(f);
            }

            let mut obs_rows: Vec<Value> = Vec::new();
            for ((subj_id_s, pred, obj_name), members) in &groups {
                let mut root_eps = BTreeSet::new();
                let mut sup_revs = Vec::new();
                for f in members {
                    for e in roots_map.get(&f.revision_id).into_iter().flatten() {
                        root_eps.insert(*e);
                    }
                    sup_revs.push(f.revision_id);
                }
                sup_revs.sort();
                sup_revs.dedup();
                if root_eps.len() >= 2 || kset.contains("profiles") {
                    let first = members[0];
                    let root_list: Vec<Uuid> = root_eps.into_iter().collect();
                    let proof = root_list.len() as i64;
                    let conf = (0.55 + 0.1 * proof as f64).min(0.95);
                    let obs_id = deterministic_uuid(&format!("obs:{}:{}:{}:{}", space_id, subj_id_s, pred, first.assertion_id));
                    let stmt = format!("{} 的 {} 记录为 {}（{} 个独立根来源印证）", first.subject_name, pred, obj_name, proof);
                    obs_rows.push(json!({
                        "observation_id": obs_id, "space_id": space_id, "statement": stmt,
                        "supporting_revision_ids": sup_revs, "root_episode_ids": root_list,
                        "root_proof_count": proof, "confidence": conf, "valid_from": first.valid_from,
                        "covered_commit_id": facts.first().map(|_| Uuid::nil()).unwrap_or_else(Uuid::nil),
                        "covered_local_seq": branch_head,
                    }));
                }
            }

            // Pre-fetch commit id for covered_commit_id from branch metadata.
            let head_cid = self.store.run_space_tx(space_id, auth, |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;
 Ok(load_branch_meta(&mut *conn, space_id, branch_id).await?.head_commit_id) 
    }).await;
    (tx, res)
})
}).await?;

            if kset.contains("observations") {
                for mut o in obs_rows {
                    o["covered_commit_id"] = json!(head_cid);
                    if commit_now {
                        self.store.run_space_tx(space_id, auth, |mut tx| {
                            let o = &o;
Box::pin(async move {
    let res = insert_observation_in_tx(&mut tx, space_id, o, head_cid).await.map(|_| ());
    (tx, res)
})
}).await?;
                        obs_written += 1;
                    } else {
                        let pid = self.create_proposal(auth, space_id, "observation", branch_id, &o).await?;
                        proposal_ids.push(pid);
                    }
                }
            }

            if kset.contains("profiles") {
                #[allow(clippy::type_complexity)]
                let mut by_subj: BTreeMap<Uuid, (String, Vec<String>, Vec<String>, Vec<Uuid>)> = BTreeMap::new();
                for f in &facts {
                    let entry = by_subj.entry(f.subject_entity_id).or_insert_with(|| (f.subject_name.clone(), Vec::new(), Vec::new(), Vec::new()));
                    let fact_str = f.display_text();
                    if f.epistemic_origin == "inferred" {
                        if !entry.2.contains(&fact_str) { entry.2.push(fact_str); }
                    } else if !entry.1.contains(&fact_str) {
                        entry.1.push(fact_str);
                    }
                    entry.3.push(f.revision_id);
                }
                for (subj_id, (sname, explicit, implicit, rev_ids)) in by_subj {
                    if explicit.is_empty() && implicit.is_empty() {
                        continue;
                    }
                    let subject_key = format!("{}:{}", subj_id, sname);
                    // Read existing page and do delta merge per section (ACE-style anti-collapse).
                    let existing = self.store.run_space_tx(space_id, auth, |mut tx| {

                        let sk_c = subject_key.clone();
                        
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                            let v = sqlx::query_scalar::<_, Value>("SELECT content_json FROM profile_pages WHERE space_id=$1 AND subject_key=$2 AND branch_id=$3")
                                .bind(space_id).bind(&sk_c).bind(branch_id).fetch_optional(&mut *conn).await.map_err(StoreError::from)?;
                            Ok(v)
                        
    }).await;
    (tx, res)
})
}).await?;
                    let mut content = existing.unwrap_or_else(|| json!({"explicit_facts": [], "implicit_traits": []}));
                    let mut ef: Vec<String> = content.get("explicit_facts").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
                    let mut it: Vec<String> = content.get("implicit_traits").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
                    for s in explicit {
                        if !ef.contains(&s) { ef.push(s); }
                    }
                    for s in implicit {
                        if !it.contains(&s) { it.push(s); }
                    }
                    ef.truncate(80);
                    it.truncate(80);
                    content["explicit_facts"] = json!(ef);
                    content["implicit_traits"] = json!(it.iter().take(80).cloned().collect::<Vec<_>>());
                    let profile_payload = json!({"subject_key": subject_key, "branch_id": branch_id, "content_json": content, "evidence_revision_ids": rev_ids, "covered_local_seq": branch_head});
                    if commit_now {
                        self.upsert_profile_page(auth, space_id, &profile_payload).await?;
                        profiles_written += 1;
                    } else {
                        proposal_ids.push(self.create_proposal(auth, space_id, "profile_page", branch_id, &profile_payload).await?);
                    }
                }
            }
        }

        if kset.contains("procedures") {
            // Distill candidate procedure drafts from successful procedure_feedback roots (never auto-active).
            let helpful = self.store.run_space_tx(space_id, auth, |mut tx| {

Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    let rows = sqlx::query(
                        "SELECT procedure_version_id, COUNT(DISTINCT task_run_id) AS n FROM procedure_feedback WHERE space_id=$1 AND verdict='helpful' GROUP BY procedure_version_id HAVING COUNT(DISTINCT task_run_id) >= 1 ORDER BY n DESC LIMIT 20",
                    )
                    .bind(space_id).fetch_all(&mut *conn).await?;
                    let mut out = Vec::new();
                    for r in rows {
                        out.push((r.try_get::<Uuid, _>("procedure_version_id")?, r.try_get::<i64, _>("n")?));
                    }
                    Ok(out)

    }).await;
    (tx, res)
})
}).await?;
            let mut seen_names = BTreeSet::new();
            for (base_pvid, helpful_n) in helpful {
                let name_slug = format!("distilled-{}", &memtrace_core::hash::sha256_hex(base_pvid.as_bytes())[0..10]);
                if !seen_names.insert(name_slug.clone()) { continue; }
                let candidates_row = self.store.run_space_tx(space_id, auth, |mut tx| {

Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        sqlx::query("SELECT name, display_description, kind, rule, workflow, risk_tier, origin_trust_tier FROM procedure_versions WHERE space_id=$1 AND procedure_version_id=$2")
                            .bind(space_id).bind(base_pvid).fetch_optional(&mut *conn).await.map_err(StoreError::from)
    }).await;
    (tx, res)
})
}).await?;
                if let Some(r) = candidates_row {
                    let orig_name: String = r.try_get("name")?;
                    let desc: String = r.try_get("display_description")?;
                    let risk: String = r.try_get("risk_tier")?;
                    let trust: String = r.try_get("origin_trust_tier")?;
                    let rule_v: Value = r.try_get("rule")?;
                    let rule_opt: Option<Value> = if rule_v.is_null() { None } else { Some(rule_v.clone()) };
                    let kind_s = if rule_opt.is_none() { "case".to_string() } else { "rule".to_string() };
                    let candidate_name = name_slug.chars().take(60).collect::<String>();
                    let dist_desc: String = format!("蒸馏候选（源自 {orig_name}，{helpful_n} 个独立正向根任务）：{desc}").chars().take(500).collect();
                    if commit_now {
                        let spec = ProcVersionSpec {
                            procedure_id: Uuid::now_v7(), name: candidate_name.clone(),
                            display_description: dist_desc.clone(),
                            kind: kind_s.clone(),
                            status: "candidate".into(),
                            risk_tier: risk.clone(), origin_trust_tier: trust.clone(), target_role: "any".into(), scope: json!({}),
                            rule: rule_opt.clone(), workflow: None, skill_manifest: None,
                            derived_from_revision_ids: vec![base_pvid], derived_from_episode_ids: vec![],
                            activation: None, valid_from: Utc::now(), valid_to: None,
                        };
                        let pv_id = self.store.run_space_tx(space_id, auth, |mut tx| {

Box::pin(async move {
    let res = insert_procedure_version_tx(&mut tx, space_id, &spec, &auth.principal_id).await;
    (tx, res)
})
}).await?;
                        proposal_ids.push(self.create_proposal(auth, space_id, "promote_procedure", branch_id, &json!({
                            "procedure_version_id": pv_id, "source_procedure_version_id": base_pvid,
                            "min_root_verified": min_root_verified, "current_helpful_roots": helpful_n,
                        })).await?);
                    } else {
                        proposal_ids.push(self.create_proposal(auth, space_id, "procedure_candidate_draft", branch_id, &json!({
                            "name": candidate_name, "display_description": dist_desc, "kind": kind_s,
                            "rule": rule_opt.clone().unwrap_or(Value::Null),
                            "risk_tier": risk, "origin_trust_tier": trust,
                            "source": base_pvid, "source_procedure_version_id": base_pvid,
                            "helpful_roots": helpful_n, "min_root_verified": min_root_verified,
                        })).await?);
                    }
                    proc_candidates += 1;
                }
            }
        }

        if commit_now && kset.contains("dedupe") {
            dedup_links = self.link_exact_duplicates(auth, space_id).await?;
        }

        if commit_now && kset.contains("hierarchy") {
            dirty_summaries = self.recompute_all_dirty_collections(auth, space_id).await?;
        }

        let deferred: Vec<&str> = if commit_now { Vec::new() } else {
            ["dedupe", "hierarchy"].into_iter().filter(|k| kset.contains(*k)).collect()
        };
        Ok((proposal_ids, json!({
            "observations_written": obs_written, "profiles_updated": profiles_written,
            "procedure_candidates": proc_candidates, "dedupe_links": dedup_links,
            "dirty_summaries_recomputed": dirty_summaries, "mode_commit": commit_now,
            "min_root_verified": min_root_verified, "deferred_to_commit": deferred,
        })))
    }

    async fn create_proposal(&self, auth: &AuthContext, space_id: Uuid, kind: &str, branch_id: Uuid, payload: &Value) -> SResult<Uuid> {
        let pid = Uuid::now_v7();
        let k = kind.to_string();
        let p = payload.clone();
        self.store.run_space_tx(space_id, auth, |mut tx| {

            let k2 = k.clone();
            let p2 = p.clone();
            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                sqlx::query("INSERT INTO proposals (tenant_id, space_id, proposal_id, kind, status, target_branch_id, payload, created_by) VALUES (memtrace_ticket_tenant(), $1, $2, $3, 'pending', $4, $5, $6)")
                    .bind(space_id).bind(pid).bind(&k2).bind(branch_id).bind(&p2).bind(&auth.principal_id).execute(&mut *conn).await?;
                Ok(())
            
    }).await;
    (tx, res)
})
}).await?;
        Ok(pid)
    }

    async fn upsert_profile_page(&self, auth: &AuthContext, space_id: Uuid, p: &Value) -> SResult<()> {
        self.store.run_space_tx(space_id, auth, |mut tx| {
Box::pin(async move {
    let res = upsert_profile_page_in_tx(&mut tx, space_id, p).await;
    (tx, res)
})
}).await
    }

    async fn link_exact_duplicates(&self, auth: &AuthContext, space_id: Uuid) -> SResult<usize> {
        let n = self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let res = sqlx::query(
                    "INSERT INTO revision_links (tenant_id, space_id, from_revision_id, to_revision_id, link_type, created_by)
                     SELECT r1.tenant_id, r1.space_id, r1.revision_id, MIN(r2.revision_id::text)::uuid, 'DUPLICATE_OF', 'system:consolidator'
                     FROM assertion_revisions r1 JOIN assertion_revisions r2
                       ON r2.space_id=r1.space_id AND r2.assertion_statement=r1.assertion_statement AND r2.assertion_statement <> '' AND r2.revision_id <> r1.revision_id
                     WHERE r1.space_id=$1 AND r1.assertion_statement <> ''
                     GROUP BY r1.tenant_id, r1.space_id, r1.revision_id
                     ON CONFLICT DO NOTHING",
                )
                .bind(space_id).execute(&mut *conn).await?;
                Ok(res.rows_affected() as usize)
            
    }).await;
    (tx, res)
})
}).await?;
        Ok(n)
    }

    async fn recompute_all_dirty_collections(&self, auth: &AuthContext, space_id: Uuid) -> SResult<usize> {
        let roots: Vec<Uuid> = self.store.run_space_tx(space_id, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                sqlx::query_scalar("SELECT collection_id FROM collections WHERE space_id=$1 AND parent_id IS NULL")
                    .bind(space_id).fetch_all(&mut *conn).await.map_err(StoreError::from)
            
    }).await;
    (tx, res)
})
}).await?;
        let mut total = 0usize;
        for r in roots {
            total += self.store.run_space_tx(space_id, auth, |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;
 recompute_dirty_merkle_path(&mut *conn, space_id, r).await.map(|x| x as usize) 
    }).await;
    (tx, res)
})
}).await?;
        }
        Ok(total)
    }

    pub async fn tool_conflict(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("list").to_string();
        match action.as_str() {
            "list" => {
                let space_ids = if let Some(s) = input.get("space_id").and_then(Value::as_str) {
                    let sid = Uuid::parse_str(s).map_err(|_| StoreError::invalid_params("space_id invalid"))?;
                    self.ensure_space_access(auth, sid, ScopeName::Read).await?;
                    vec![sid]
                } else {
                    self.get_allowed_space_ids(auth).await?
                };
                let mut conflicts = Vec::new();
                for sid in space_ids {
                    let items: Vec<Value> = self.store.run_space_tx(sid, auth, |mut tx| {
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;
        let rows = sqlx::query("SELECT conflict_id, status, policy_reason_code, resolution_note FROM conflict_sets WHERE space_id=$1 ORDER BY created_at DESC LIMIT 100")
            .bind(sid).fetch_all(&mut *conn).await?;
        let mut out = Vec::new();
        for r in rows {
            let cid_r: Uuid = r.get("conflict_id");
            let st_r: String = r.get("status");
            let ish = crate::adjudication::conflict_state_hash_tx(&mut *conn, sid, cid_r, &st_r).await?;
            let mut o = json!({
                "conflict_id": cid_r,
                "status": st_r,
                "space_id": sid,
                "policy_reason_code": r.get::<String, _>("policy_reason_code"),
                "input_state_hash": ish,
            });
            if let Some(rn) = r.try_get::<Option<String>, _>("resolution_note")? {
                o["resolution_note"] = json!(rn);
            }
            out.push(o);
        }
        Ok(out)
    }).await;
    (tx, res)
})
}).await?;
                    for o in items {
                        conflicts.push(o);
                    }
                }
                Ok(json!({"conflicts": conflicts, "resolved": false}))
            }
            "get" => {
                if let Some(cid_s) = input.get("conflict_id").and_then(Value::as_str) {
                    let cid = Uuid::parse_str(cid_s).map_err(|_| StoreError::invalid_params("conflict_id invalid"))?;
                    let sid_s = input.get("space_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("space_id required with conflict_id"))?;
                    let sid = Uuid::parse_str(sid_s).map_err(|_| StoreError::invalid_params("space_id invalid"))?;
                    self.ensure_space_access(auth, sid, ScopeName::Read).await?;
                    let recs = self.store.run_space_tx(sid, auth, |mut tx| {
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                            let rows = sqlx::query("SELECT conflict_id, status, policy_reason_code, resolution_note FROM conflict_sets WHERE space_id=$1 AND conflict_id=$2")
                                .bind(sid).bind(cid).fetch_all(&mut *conn).await?;
                            let mut out = Vec::new();
                            for row in rows {
                                let mrows = sqlx::query(
                                    "SELECT cm.revision_id, cm.stance, r.assertion_id, r.predicate_id, r.subject_entity_id, r.object_entity_id, r.object_value, r.assertion_statement, r.valid_from, r.valid_to                                      FROM conflict_members cm JOIN assertion_revisions r ON r.space_id=cm.space_id AND r.revision_id=cm.revision_id                                      WHERE cm.space_id=$1 AND cm.conflict_id=$2 ORDER BY cm.stance DESC, cm.revision_id",
                                )
                                .bind(sid).bind(cid).fetch_all(&mut *conn).await?;
                                let mut members = Vec::new();
                                for (idx, mr) in mrows.iter().enumerate() {
                                    let label = if idx == 0 { "a" } else if idx == 1 { "b" } else { "other" };
                                    members.push(json!({
                                        "slot_label": label,
                                        "revision_id": mr.get::<Uuid, _>("revision_id"),
                                        "assertion_id": mr.get::<Uuid, _>("assertion_id"),
                                        "stance": mr.get::<String, _>("stance"),
                                        "predicate_id": mr.get::<String, _>("predicate_id"),
                                        "subject_entity_id": mr.get::<Uuid, _>("subject_entity_id"),
                                        "object_entity_id": mr.try_get::<Option<Uuid>, _>("object_entity_id")?,
                                        "object_value": mr.try_get::<Option<Value>, _>("object_value")?.unwrap_or(Value::Null),
                                        "statement": mr.get::<String, _>("assertion_statement"),
                                        "valid_from": mr.get::<DateTime<Utc>, _>("valid_from"),
                                        "valid_to": mr.try_get::<Option<DateTime<Utc>>, _>("valid_to")?,
                                    }));
                                }
                                let ma = members.first().and_then(|m| m.get("revision_id")).cloned().unwrap_or(Value::Null);
                                let mb = members.get(1).and_then(|m| m.get("revision_id")).cloned().unwrap_or(Value::Null);
                                let mut o = json!({
                                    "conflict_id": row.get::<Uuid, _>("conflict_id"), "status": row.get::<String, _>("status"),
                                    "space_id": sid, "policy_reason_code": row.get::<String, _>("policy_reason_code"),
                                    "members": members, "member_a_revision_id": ma, "member_b_revision_id": mb,
                                });
                                if let Some(rn) = row.try_get::<Option<String>, _>("resolution_note")? {
                                    o["resolution_note"] = json!(rn);
                                }
                                let st_row: String = row.get("status");
                                let cid_row: Uuid = row.get("conflict_id");
                                o["input_state_hash"] = json!(crate::adjudication::conflict_state_hash_tx(&mut *conn, sid, cid_row, &st_row).await?);
                                out.push(o);
                            }
                            Ok(out)

    }).await;
    (tx, res)
})
}).await?;
                    return Ok(json!({"conflicts": recs, "resolved": false}));
                }
                if let Some(pid_s) = input.get("proposal_id").and_then(Value::as_str) {
                    let pid = Uuid::parse_str(pid_s).map_err(|_| StoreError::invalid_params("proposal_id invalid"))?;
                    let sid_s = input.get("space_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("space_id required with proposal_id"))?;
                    let sid = Uuid::parse_str(sid_s).map_err(|_| StoreError::invalid_params("space_id invalid"))?;
                    self.ensure_space_access(auth, sid, ScopeName::Read).await?;
                    let recs = self.store.run_space_tx(sid, auth, |mut tx| {
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                            let r = sqlx::query("SELECT status, kind, payload, diff FROM proposals WHERE space_id=$1 AND proposal_id=$2")
                                .bind(sid).bind(pid).fetch_optional(&mut *conn).await?;
                            let mut out = Vec::new();
                            if let Some(row) = r {
                                out.push(json!({
                                    "conflict_id": pid, "status": row.get::<String, _>("status"),
                                    "kind": row.get::<String, _>("kind"), "payload": row.get::<Value, _>("payload"), "diff": row.get::<Value, _>("diff"),
                                }));
                            }
                            Ok(out)

    }).await;
    (tx, res)
})
}).await?;
                    return Ok(json!({"conflicts": recs, "resolved": false}));
                }
                Err(StoreError::invalid_params("conflict_id or proposal_id required for get"))
            }
            "approve" | "reject" => {
                auth.require_scope(ScopeName::Policy)?;
                let pid_s = input.get("proposal_id").and_then(Value::as_str).ok_or_else(|| StoreError::invalid_params("proposal_id required"))?;
                let pid = Uuid::parse_str(pid_s).map_err(|_| StoreError::invalid_params("proposal_id invalid"))?;
                let sid = match input.get("space_id").and_then(Value::as_str) {
                    Some(s) => Uuid::parse_str(s).map_err(|_| StoreError::invalid_params("space_id invalid"))?,
                    None => self.find_proposal_space(auth, pid).await?.ok_or_else(|| StoreError::not_found("proposal not found"))?,
                };
                if action == "reject" {
                    let n = self.store.run_space_tx(sid, auth, |mut tx| {
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                            let r = sqlx::query("UPDATE proposals SET status='rejected', resolved_at=clock_timestamp() WHERE space_id=$1 AND proposal_id=$2 AND status='pending'")
                                .bind(sid).bind(pid).execute(&mut *conn).await?;
                            Ok(r.rows_affected())

    }).await;
    (tx, res)
})
}).await?;
                    if n == 0 {
                        return Err(StoreError::version_conflict("proposal already resolved or not found"));
                    }
                    return Ok(json!({"conflicts": [{"conflict_id": pid, "status": "rejected"}], "resolved": true}));
                }
                self.approve_proposal(auth, sid, pid).await
            }
            "resolve" => {
                self.resolve_conflict_set(auth, input).await
            }
            _ => Err(StoreError::invalid_params(format!("unsupported conflict action '{action}'"))),
        }
    }

    async fn find_proposal_space(&self, auth: &AuthContext, pid: Uuid) -> SResult<Option<Uuid>> {
        let local: Option<Uuid> = self.store.run_in_tenant_tx(auth, |mut tx| {
Box::pin(async move {
    let res = sqlx::query_scalar::<_, Uuid>("SELECT space_id FROM proposals WHERE proposal_id=$1 LIMIT 1")
        .bind(pid).fetch_optional(&mut *tx).await.map_err(StoreError::from);
    (tx, res)
})
}).await?;
        if local.is_some() {
            return Ok(local);
        }
        let pools = self.store.list_all_shard_admin_pools().await?;
        for (_label, pool) in pools {
            let found: Option<Uuid> = sqlx::query_scalar("SELECT space_id FROM proposals WHERE tenant_id=$1 AND proposal_id=$2 LIMIT 1")
                .bind(auth.tenant_id).bind(pid).fetch_optional(&pool).await?;
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    async fn approve_proposal(&self, auth: &AuthContext, space_id: Uuid, proposal_id: Uuid) -> SResult<Value> {
        auth.require_scope(ScopeName::Policy)?;
        self.store.run_space_tx(space_id, auth, |mut tx| {
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

        let row = sqlx::query("SELECT kind, payload, target_branch_id FROM proposals WHERE space_id=$1 AND proposal_id=$2 AND status='pending' FOR UPDATE")
            .bind(space_id).bind(proposal_id).fetch_optional(&mut *conn).await?
            .ok_or_else(|| StoreError::version_conflict("proposal missing or already resolved"))?;
        let kind: String = row.get("kind");
        let payload: Value = row.get("payload");
        let target_branch: Option<Uuid> = row.try_get("target_branch_id")?;
        let mut out_item = json!({"conflict_id": proposal_id, "status": "applied"});

        match kind.as_str() {
            "activate_rule" => {
                let pvid = Uuid::parse_str(payload["procedure_version_id"].as_str().unwrap_or(""))
                    .map_err(|_| StoreError::internal("proposal missing procedure_version_id"))?;
                let risk_review = payload.get("explicit_risk_review").and_then(Value::as_bool).unwrap_or(true);
                let activation = json!({
                    "mode": "user_approval",
                    "approved_by": auth.principal_id,
                    "approved_at": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    "explicit_risk_review": risk_review,
                });
                set_procedure_status_in_tx(conn, space_id, pvid, "active", Some(activation), &auth.principal_id).await?;
                out_item["procedure_version_id"] = json!(pvid);
            }
            "branch_merge" => {
                let tb = target_branch.or_else(|| payload.get("target_branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()))
                    .ok_or_else(|| StoreError::internal("branch_merge proposal missing target branch"))?;
                let ev_vals = payload["events"].as_array().cloned().unwrap_or_default();
                let mut events = Vec::new();
                for v in ev_vals {
                    let aid = Uuid::parse_str(v["assertion_id"].as_str().unwrap_or("")).unwrap_or_else(|_| Uuid::nil());
                    let rid = v.get("revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                    let st = v["state"].as_str().unwrap_or("active").to_string();
                    events.push(BranchEventSpec { assertion_id: aid, revision_id: rid, state: st });
                }
                commit_batch(conn, space_id, tb, &auth.principal_id, &auth.agent_id, "approved branch merge", &proposal_id.to_string(), None, "branch.merge.approved", &json!({"proposal_id": proposal_id}), &events).await?;
            }
            "observation" => {
                let root_eps: Vec<Uuid> = serde_json::from_value(payload["root_episode_ids"].clone()).unwrap_or_default();
                if !root_eps.is_empty() {
                    let erased_roots: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM episodes WHERE space_id=$1 AND episode_id = ANY($2::uuid[]) AND erased_at IS NOT NULL")
                        .bind(space_id).bind(&root_eps).fetch_one(&mut *conn).await?;
                    if erased_roots > 0 {
                        return Err(StoreError::version_conflict("observation proposal cites erased source episodes; proposal left pending and not applied"));
                    }
                }
                let o = &payload;
                let head_cid = match o["covered_commit_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()).filter(|u| !u.is_nil()) {
                    Some(c) => c,
                    None => sqlx::query_scalar::<_, Uuid>("SELECT head_commit_id FROM branches WHERE space_id=$1 AND branch_id=(SELECT default_branch_id FROM spaces WHERE space_id=$1)")
                        .bind(space_id).fetch_one(&mut *conn).await?,
                };
                let oid = insert_observation_in_tx(conn, space_id, o, head_cid).await?;
                out_item["observation_id"] = json!(oid);
            }
            "profile_page" => {
                let ev_ids: Vec<Uuid> = serde_json::from_value(payload["evidence_revision_ids"].clone()).unwrap_or_default();
                if !ev_ids.is_empty() {
                    let unsupported: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM unnest($2::uuid[]) rid WHERE EXISTS (SELECT 1 FROM evidence_links el WHERE el.space_id=$1 AND el.revision_id=rid AND el.role='supports') \
                         AND NOT EXISTS (SELECT 1 FROM evidence_links el JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id WHERE el.space_id=$1 AND el.revision_id=rid AND el.role='supports' AND e.erased_at IS NULL)",
                    )
                    .bind(space_id).bind(&ev_ids).fetch_one(&mut *conn).await?;
                    if unsupported > 0 {
                        return Err(StoreError::version_conflict("profile_page proposal cites erased evidence; proposal left pending and not applied"));
                    }
                }
                upsert_profile_page_in_tx(conn, space_id, &payload).await?;
            }
            "promote_procedure" => {
                let pvid = Uuid::parse_str(payload["procedure_version_id"].as_str().unwrap_or(""))
                    .map_err(|_| StoreError::invalid_params("promote_procedure proposal missing procedure_version_id"))?;
                let min_roots = payload["min_root_verified"].as_i64().unwrap_or(5).max(1);
                let mut pvids = vec![pvid];
                if let Some(src) = payload["source_procedure_version_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) {
                    if src != pvid {
                        pvids.push(src);
                    }
                }
                let status_row = sqlx::query("SELECT status FROM procedure_versions WHERE space_id=$1 AND procedure_version_id=$2 FOR UPDATE")
                    .bind(space_id).bind(pvid).fetch_optional(&mut *conn).await?
                    .ok_or_else(|| StoreError::not_found("procedure version for promote_procedure not found"))?;
                let cur_status: String = status_row.get("status");
                if cur_status != "candidate" && cur_status != "validating" && cur_status != "shadow" {
                    return Err(StoreError::version_conflict(format!("procedure version status '{cur_status}' cannot be promoted via proposal")));
                }
                let actual_roots: i64 = sqlx::query_scalar(
                    "SELECT COUNT(DISTINCT task_run_id) FROM procedure_feedback WHERE space_id=$1 AND procedure_version_id = ANY($2) AND verdict='helpful'",
                )
                .bind(space_id).bind(&pvids).fetch_one(&mut *conn).await?;
                if actual_roots < min_roots {
                    return Err(StoreError::business(
                        "MTX-PROC-PROMOTE-GATE",
                        format!("helpful root tasks {actual_roots} below required min_root_verified {min_roots}; proposal kept pending and version stays candidate"),
                    ));
                }
                let risk_review = payload.get("explicit_risk_review").and_then(Value::as_bool).unwrap_or(true);
                let activation = json!({
                    "mode": "user_approval",
                    "approved_by": auth.principal_id,
                    "approved_at": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    "explicit_risk_review": risk_review,
                });
                set_procedure_status_in_tx(conn, space_id, pvid, "active", Some(activation), &auth.principal_id).await?;
                out_item["procedure_version_id"] = json!(pvid);
            }
            "procedure_candidate_draft" => {
                let name = payload["name"].as_str().unwrap_or("").trim().to_string();
                if name.is_empty() {
                    return Err(StoreError::invalid_params("procedure_candidate_draft proposal missing name"));
                }
                let rule_opt = payload.get("rule").cloned().filter(|v| !v.is_null());
                let kind_spec = match payload["kind"].as_str().unwrap_or("") {
                    "case" | "rule" | "workflow" | "skill_package" => payload["kind"].as_str().unwrap_or("rule").to_string(),
                    _ => if rule_opt.is_some() { "rule".into() } else { "case".into() },
                };
                let rule_bind = if kind_spec == "case" && rule_opt.is_none() { None } else { rule_opt };
                let desc = payload["display_description"].as_str().unwrap_or("蒸馏候选草案").chars().take(500).collect::<String>();
                let desc = if desc.is_empty() { "蒸馏候选草案".to_string() } else { desc };
                let derived_from: Vec<Uuid> = payload["source_procedure_version_id"].as_str()
                    .or_else(|| payload["source"].as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .map(|u| vec![u]).unwrap_or_default();
                let spec = ProcVersionSpec {
                    procedure_id: Uuid::now_v7(),
                    name: name.chars().take(120).collect(),
                    display_description: desc,
                    kind: kind_spec,
                    status: "candidate".into(),
                    risk_tier: payload["risk_tier"].as_str().unwrap_or("read_only").to_string(),
                    origin_trust_tier: payload["origin_trust_tier"].as_str().unwrap_or("trusted_first_party").to_string(),
                    target_role: "any".into(),
                    scope: payload.get("scope").cloned().unwrap_or_else(|| json!({})),
                    rule: rule_bind,
                    workflow: None,
                    skill_manifest: None,
                    derived_from_revision_ids: derived_from,
                    derived_from_episode_ids: vec![],
                    activation: None,
                    valid_from: Utc::now(),
                    valid_to: None,
                };
                let new_pvid = insert_procedure_version_tx(conn, space_id, &spec, &auth.principal_id).await?;
                out_item["procedure_version_id"] = json!(new_pvid);
            }
            other => {
                return Err(StoreError::business("MTX-PROPOSAL-UNSUPPORTED", format!("unsupported proposal kind '{other}' for approval; proposal left pending")));
            }
        }

        let applied_pvid_str = out_item["procedure_version_id"].as_str().map(str::to_string);
        let upd = sqlx::query(
            "UPDATE proposals SET status='applied', resolved_at=clock_timestamp(),              payload = CASE WHEN $3::text IS NULL THEN payload ELSE payload || jsonb_build_object('applied_procedure_version_id', $3::text) END              WHERE space_id=$1 AND proposal_id=$2 AND status='pending'",
        )
        .bind(space_id).bind(proposal_id).bind(applied_pvid_str).execute(&mut *conn).await?;
        if upd.rows_affected() != 1 {
            return Err(StoreError::version_conflict("proposal was concurrently resolved"));
        }

        Ok(json!({"conflicts": [out_item], "resolved": true}))

    }).await;
    (tx, res)
})
}).await
    }

    async fn resolve_conflict_set(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        auth.require_scope(ScopeName::Write)?;
        let cid = Uuid::parse_str(input.get("conflict_id").and_then(Value::as_str).unwrap_or(""))
            .map_err(|_| StoreError::invalid_params("conflict_id required and must be uuid"))?;
        let sid = Uuid::parse_str(input.get("space_id").and_then(Value::as_str).unwrap_or(""))
            .map_err(|_| StoreError::invalid_params("space_id required"))?;
        self.ensure_space_access(auth, sid, ScopeName::Write).await?;
        let resolution = input.get("resolution").and_then(Value::as_str).unwrap_or("defer").to_string();
        if !matches!(resolution.as_str(), "defer" | "accept_a" | "accept_b" | "keep_scoped_both" | "accept_edit") {
            return Err(StoreError::invalid_params(format!("unsupported resolution '{resolution}'")));
        }
        if resolution == "accept_edit"
            && input.get("edited_content").and_then(Value::as_str).map(str::trim).unwrap_or("").is_empty()
        {
            return Err(StoreError::invalid_params("edited_content must be non-empty for accept_edit"));
        }
        if resolution == "defer" {
            return Ok(json!({"conflicts": [{"conflict_id": cid, "status": "open"}], "resolved": false}));
        }

        let branch_id = self.default_branch_of(sid).await?;
        let rationale = input.get("rationale").and_then(Value::as_str).unwrap_or("resolved via memtrace_conflict").to_string();
        let edited = input.get("edited_content").and_then(Value::as_str).map(str::to_string);
        let chosen_rev_in = input.get("chosen_revision_id").and_then(Value::as_str).map(str::to_string);
        let req_hash = memtrace_core::adjudication::resolution_request_hash(
            &sid.to_string(), &cid.to_string(), &resolution,
            chosen_rev_in.as_deref(), edited.as_deref(),
        );
        let idem_opt: Option<String> = input.get("idempotency_key").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        let idem_present = idem_opt.is_some();
        let adjudication_key = match &idem_opt {
            Some(k) => format!("key:{k}"),
            None => format!("conflict:{cid}"),
        };
        let expected_hash: Option<String> = input.get("expected_input_state_hash").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);

        self.store.run_space_tx(sid, auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let cset = sqlx::query("SELECT status FROM conflict_sets WHERE space_id=$1 AND conflict_id=$2 FOR UPDATE")
                    .bind(sid).bind(cid).fetch_optional(&mut *conn).await?
                    .ok_or_else(|| StoreError::not_found("conflict set not found"))?;
                let cur_status: String = cset.try_get("status")?;
                let existing_adj = sqlx::query(
                    "SELECT input_state_hash, request_hash, verdict FROM adjudications WHERE space_id=$1 AND adjudication_key=$2",
                ).bind(sid).bind(&adjudication_key).fetch_optional(&mut *conn).await?;
                if let Some(er) = existing_adj {
                    let stored_rh: String = er.try_get("request_hash")?;
                    if stored_rh == req_hash {
                        let mut v: Value = er.try_get("verdict")?;
                        if let Some(first) = v.get_mut("conflicts").and_then(Value::as_array_mut).and_then(|a| a.first_mut()).and_then(Value::as_object_mut) {
                            first.insert("replayed".into(), Value::Bool(true));
                        }
                        return Ok(v);
                    }
                    if idem_present {
                        return Err(StoreError::business("MTX-IDEMPOTENCY-KEY-REUSED", "idempotency_key already used for a different conflict resolution decision"));
                    }
                }
                if cur_status != "open" {
                    return Ok(json!({"conflicts": [{"conflict_id": cid, "status": cur_status}], "resolved": cur_status == "resolved"}));
                }
                let current_ish = crate::adjudication::conflict_state_hash_tx(&mut *conn, sid, cid, &cur_status).await?;
                if let Some(want) = &expected_hash {
                    if want != &current_ish {
                        return Err(StoreError::business("MTX-ADJUDICATION-STALE", format!("expected_input_state_hash mismatch: expected {want}, current {current_ish}")));
                    }
                }

                let mrows = sqlx::query(
                    "SELECT cm.revision_id, cm.stance, r.assertion_id FROM conflict_members cm JOIN assertion_revisions r ON r.space_id=cm.space_id AND r.revision_id=cm.revision_id WHERE cm.space_id=$1 AND cm.conflict_id=$2 ORDER BY cm.stance DESC, cm.revision_id",
                )
                .bind(sid).bind(cid).fetch_all(&mut *conn).await?;

                let bm = load_branch_meta(&mut *conn, sid, branch_id).await?;
                let mut events = Vec::new();
                let chosen_idx: usize = if let Some(cr_s) = input.get("chosen_revision_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    let cr = Uuid::parse_str(cr_s).map_err(|_| StoreError::invalid_params("chosen_revision_id invalid uuid"))?;
                    mrows.iter().position(|mr| mr.get::<Uuid, _>("revision_id") == cr)
                        .ok_or_else(|| StoreError::invalid_params("chosen_revision_id is not a member of this conflict"))?
                } else if resolution == "accept_b" { 1 } else { 0 };
                let mut _chosen_rev: Option<Uuid> = None;
                let mut last_commit_id: Option<Uuid> = None;

                if resolution == "accept_edit" {
                    if let Some(txt) = &edited {
                        let prop = mrows.iter().find(|r| r.get::<String, _>("stance") == "proposed_value").or_else(|| mrows.first());
                        if let Some(pr) = prop {
                            let rrow = sqlx::query("SELECT to_jsonb(r.*) AS j FROM assertion_revisions r WHERE space_id=$1 AND revision_id=$2")
                                .bind(sid).bind(pr.get::<Uuid, _>("revision_id")).fetch_one(&mut *conn).await?;
                            let j: Value = rrow.get("j");
                            let spec = crate::facts::FactWriteSpec {
                                subject_entity_id: serde_json::from_value(j["subject_entity_id"].clone()).unwrap_or_else(|_| Uuid::nil()),
                                predicate_id: j["predicate_id"].as_str().unwrap_or("note").to_string(),
                                object_entity_id: None, object_value: Some(Value::String(txt.clone())),
                                scope: j.get("scope").cloned().unwrap_or(json!({})),
                                valid_from: Utc::now(), valid_to: None, time_precision: "instant".into(),
                                modality: "actual".into(), polarity: "positive".into(), confidence: 0.95,
                                trust_tier: "owner_verified".into(), source_kind: "user_direct".into(),
                                epistemic_origin: "corrected".into(), reference_time: Utc::now(),
                                assertion_id: None, assertion_statement: txt.clone(), expected_revision_id: None,
                                explicit_user_correction: true, explicit_time_anchor: true,
                            };
                            let r = write_fact_in_tx(self, &mut *conn, sid, &bm, auth, &spec, None, None, None).await?;
                            _chosen_rev = Some(r.revision_id);
                            // Retract old disputed pointers in the new commit's next batch via state events.
                            for mr in &mrows {
                                let aid = mr.get::<Uuid, _>("assertion_id");
                                events.push(BranchEventSpec { assertion_id: aid, revision_id: None, state: "retracted".into() });
                            }
                            let new_aid: Uuid = r.assertion_id;
                            // commit_batch from write_fact already committed inside tx; append state overrides in a second commit.
                            let c_ov = commit_batch(&mut *conn, sid, branch_id, &auth.principal_id, &auth.agent_id, "resolve disputed siblings", &cid.to_string(), None, "conflict.resolve", &json!({"conflict_id": cid}), &events).await?;
                            last_commit_id = Some(c_ov.commit_id);
                            let _ = new_aid;
                        }
                    }
                } else {
                    for (i, mr) in mrows.iter().enumerate() {
                        let aid = mr.get::<Uuid, _>("assertion_id");
                        let rid = mr.get::<Uuid, _>("revision_id");
                        let is_chosen = if resolution == "keep_scoped_both" { true } else { i == chosen_idx.min(mrows.len().saturating_sub(1)) };
                        let st = if is_chosen { "active" } else { "superseded" };
                        events.push(BranchEventSpec { assertion_id: aid, revision_id: Some(rid), state: st.into() });
                        if is_chosen && _chosen_rev.is_none() {
                            _chosen_rev = Some(rid);
                        }
                    }
                    if !events.is_empty() {
                        let c_main = commit_batch(&mut *conn, sid, branch_id, &auth.principal_id, &auth.agent_id, &format!("resolve conflict {resolution}"), &cid.to_string(), None, "conflict.resolve", &json!({"conflict_id": cid, "resolution": resolution}), &events).await?;
                        last_commit_id = Some(c_main.commit_id);
                    }
                }

                sqlx::query("UPDATE conflict_sets SET status='resolved', resolution_note=$3, resolved_by=$4, resolved_at=clock_timestamp() WHERE space_id=$1 AND conflict_id=$2")
                    .bind(sid).bind(cid).bind(&rationale).bind(&auth.principal_id).execute(&mut *conn).await?;
                append_audit(&mut *conn, "conflict.resolve", Some(sid), "conflict_set", &cid.to_string(), "resolved", &json!({"resolution": resolution})).await?;
                let adj_id = Uuid::now_v7();
                let mut out_c = json!({
                    "conflict_id": cid, "status": "resolved",
                    "adjudication_id": adj_id, "input_state_hash": current_ish,
                    "policy_version": memtrace_core::adjudication::CONFLICT_POLICY_VERSION,
                });
                if let Some(rv) = _chosen_rev {
                    out_c["revision_id"] = json!(rv);
                }
                let verdict = json!({"conflicts": [out_c], "resolved": true});
                sqlx::query(
                    "INSERT INTO adjudications (tenant_id, adjudication_id, space_id, adjudication_key, kind, subject_id, input_state_hash, request_hash, policy_version, verdict, actor_principal_id, commit_id) \
                     VALUES (memtrace_ticket_tenant(), $1, $2, $3, 'conflict_resolution', $4, $5, $6, $7, $8, $9, $10)",
                )
                .bind(adj_id).bind(sid).bind(&adjudication_key).bind(cid.to_string())
                .bind(&current_ish).bind(&req_hash).bind(memtrace_core::adjudication::CONFLICT_POLICY_VERSION)
                .bind(&verdict).bind(&auth.principal_id).bind(last_commit_id)
                .execute(&mut *conn).await?;
                Ok(verdict)
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn tool_inspect(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let kind = input.get("kind").and_then(Value::as_str).unwrap_or("provenance").to_string();
        let space_id = Uuid::parse_str(input.get("space_id").and_then(Value::as_str).unwrap_or(""))
            .map_err(|_| StoreError::invalid_params("space_id must be valid uuid"))?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        let limit = input.get("limit").and_then(Value::as_i64).unwrap_or(50).clamp(1, 500);

        let kind_orig = kind.clone();
        let item_filter_c = input.get("item_id").and_then(Value::as_str).map(str::to_string);
        let records = match kind.as_str() {
            "adjudications" => {
                self.store.run_space_tx(space_id, auth, |mut tx| {
                    Box::pin(async move {
                        let res = crate::adjudication::list_adjudications_tx(&mut tx, space_id, item_filter_c, limit).await;
                        (tx, res)
                    })
                }).await?
            }
            "entity_merges" => {
                self.store.run_space_tx(space_id, auth, |mut tx| {
                    Box::pin(async move {
                        let res = crate::entity_merge::list_entity_merges_tx(&mut tx, space_id, item_filter_c, limit).await;
                        (tx, res)
                    })
                }).await?
            }
            "entity_merge_candidates" => {
                self.store.run_space_tx(space_id, auth, |mut tx| {
                    Box::pin(async move {
                        let res = crate::entity_merge::compute_entity_merge_candidates_tx(&mut tx, space_id, limit).await;
                        (tx, res)
                    })
                }).await?
            }
            "provenance" => {
                let rev_opt = input.get("revision_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                self.store.run_space_tx(space_id, auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        let rows = sqlx::query(
                            "SELECT el.revision_id, el.episode_id, el.role, el.span_start, el.span_end, el.quote_sha256, e.content->>'inline_text' AS txt, e.experiencer_id, e.trust_tier
                             FROM evidence_links el JOIN episodes e ON e.space_id=el.space_id AND e.episode_id=el.episode_id
                             WHERE el.space_id=$1 AND ($2::uuid IS NULL OR el.revision_id=$2) LIMIT $3",
                        )
                        .bind(space_id).bind(rev_opt).bind(limit).fetch_all(&mut *conn).await?;
                        let mut out = Vec::new();
                        for r in rows {
                            let mut o = json!({
                                "revision_id": r.get::<Uuid, _>("revision_id"),
                                "episode_id": r.get::<Uuid, _>("episode_id"),
                                "role": r.get::<String, _>("role"),
                                "trust_tier": r.get::<String, _>("trust_tier"),
                                "experiencer_id": r.get::<String, _>("experiencer_id"),
                            });
                            if let Some(qh) = r.try_get::<Option<String>, _>("quote_sha256")? {
                                o["quote_sha256"] = json!(qh);
                            }
                            if let (Some(s), Some(e), Some(t)) = (r.try_get::<Option<i64>, _>("span_start")?, r.try_get::<Option<i64>, _>("span_end")?, r.try_get::<Option<String>, _>("txt")?) {
                                o["span_start"] = json!(s);
                                o["span_end"] = json!(e);
                                if let Some(q) = t.get(s as usize..e as usize) {
                                    o["quote"] = json!(q);
                                }
                            }
                            out.push(o);
                        }
                        Ok(out)
                    
    }).await;
    (tx, res)
})
}).await?
            }
            "why_recalled" => {
                let pack_opt = input.get("pack_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                self.store.run_space_tx(space_id, auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        let rows = sqlx::query("SELECT pack_id, trace FROM retrieval_traces WHERE space_id=$1 AND ($2::uuid IS NULL OR pack_id=$2) ORDER BY created_at DESC LIMIT $3")
                            .bind(space_id).bind(pack_opt).bind(limit).fetch_all(&mut *conn).await?;
                        let mut out = Vec::new();
                        for r in rows {
                            out.push(json!({"pack_id": r.get::<Uuid, _>("pack_id"), "trace": r.get::<Value, _>("trace")}));
                        }
                        Ok(out)
                    
    }).await;
    (tx, res)
})
}).await?
            }
            "history" | "revisions" => {
                let item = input.get("item_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                let branch_f = input.get("branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                self.store.run_space_tx(space_id, auth, |mut tx| {

                    let kind_c = kind_orig.clone();
                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        if kind_c == "history" && item.is_none() {
                            let rows = sqlx::query("SELECT commit_id, branch_id, local_seq, space_seq, committed_at, reason, author_principal_id, actor_agent_id, parent_commit_id FROM space_commits WHERE space_id=$1 AND ($2::uuid IS NULL OR branch_id=$2) ORDER BY local_seq DESC LIMIT $3")
                                .bind(space_id).bind(branch_f).bind(limit).fetch_all(&mut *conn).await?;
                            let mut out = Vec::new();
                            for r in rows {
                                out.push(json!({"commit_id": r.get::<Uuid, _>("commit_id"), "branch_id": r.get::<Uuid, _>("branch_id"), "local_seq": r.get::<i64, _>("local_seq"), "space_seq": r.get::<i64, _>("space_seq"), "committed_at": r.get::<DateTime<Utc>, _>("committed_at").to_rfc3339(), "reason": r.get::<String, _>("reason"), "author_principal_id": r.get::<String, _>("author_principal_id"), "actor_agent_id": r.try_get::<Option<String>, _>("actor_agent_id")?, "parent_commit_id": r.try_get::<Option<Uuid>, _>("parent_commit_id")?}));
                            }
                            return Ok(out);
                        }
                        let rows = sqlx::query("SELECT revision_id, assertion_id, predicate_id, valid_from, valid_to, initial_status, confidence, epistemic_origin, created_at, subject_entity_id, object_entity_id, object_value, scope FROM assertion_revisions WHERE space_id=$1 AND ($2::uuid IS NULL OR assertion_id=$2 OR revision_id=$2) ORDER BY created_at DESC LIMIT $3")
                            .bind(space_id).bind(item).bind(limit).fetch_all(&mut *conn).await?;
                        let mut out = Vec::new();
                        for r in rows {
                            out.push(json!({
                                "revision_id": r.get::<Uuid, _>("revision_id"), "assertion_id": r.get::<Uuid, _>("assertion_id"),
                                "predicate_id": r.get::<String, _>("predicate_id"), "initial_status": r.get::<String, _>("initial_status"),
                                "valid_from": r.get::<DateTime<Utc>, _>("valid_from").to_rfc3339(), "valid_to": r.try_get::<Option<DateTime<Utc>>, _>("valid_to")?,
                                "created_at": r.get::<DateTime<Utc>, _>("created_at").to_rfc3339(), "confidence": r.get::<f64, _>("confidence"),
                                "subject_entity_id": r.get::<Uuid, _>("subject_entity_id"),
                                "object_entity_id": r.try_get::<Option<Uuid>, _>("object_entity_id")?,
                                "object_value": r.try_get::<Option<Value>, _>("object_value")?.unwrap_or(Value::Null),
                                "epistemic_origin": r.get::<String, _>("epistemic_origin"),
                                "scope": r.try_get::<Option<Value>, _>("scope")?.unwrap_or(json!({})),
                            }));
                        }
                        Ok(out)
                    
    }).await;
    (tx, res)
})
}).await?
            }
            "effective_access" => {
                let scopes = self.resolve_space_scopes(auth, space_id).await?;
                let scope_strs: Vec<String> = scopes.iter().map(|s| s.as_str().to_string()).collect();
                vec![json!({"principal_id": auth.principal_id, "space_id": space_id, "effective_scopes": scope_strs, "persona_transfer_authorized": auth.persona_transfer_authorized})]
            }
            "job" => {
                let jid = input.get("job_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                self.store.run_space_tx(space_id, auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        let rows = sqlx::query("SELECT job_id, kind, status, attempt, max_attempts, checkpoint, run_after, updated_at, lease_owner, lease_expires_at FROM jobs WHERE space_id=$1 AND ($2::uuid IS NULL OR job_id=$2) ORDER BY updated_at DESC LIMIT $3")
                            .bind(space_id).bind(jid).bind(limit).fetch_all(&mut *conn).await?;
                        let mut out = Vec::new();
                        for r in rows {
                            out.push(json!({
                                "job_id": r.get::<Uuid, _>("job_id"), "kind": r.get::<String, _>("kind"), "status": r.get::<String, _>("status"),
                                "attempt": r.get::<i32, _>("attempt"), "max_attempts": r.get::<i32, _>("max_attempts"),
                                "checkpoint": r.get::<Value, _>("checkpoint"), "run_after": r.get::<DateTime<Utc>, _>("run_after").to_rfc3339(),
                                "updated_at": r.get::<DateTime<Utc>, _>("updated_at").to_rfc3339(),
                                "lease_owner": r.try_get::<Option<String>, _>("lease_owner")?,
                                "lease_expires_at": r.try_get::<Option<DateTime<Utc>>, _>("lease_expires_at")?.map(|t| t.to_rfc3339()),
                            }));
                        }
                        Ok(out)
                    
    }).await;
    (tx, res)
})
}).await?
            }
            "rollback_impact" => {
                let cid = input.get("commit_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                let bid = input.get("branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                self.store.run_space_tx(space_id, auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        let mut out = Vec::new();
                        if let Some(c) = cid {
                            let base_ls: Option<i64> = sqlx::query_scalar("SELECT local_seq FROM space_commits WHERE space_id=$1 AND commit_id=$2")
                                .bind(space_id).bind(c).fetch_optional(&mut *conn).await?.flatten();
                            if let Some(bls) = base_ls {
                                let rows = sqlx::query("SELECT commit_id, branch_id, local_seq, reason FROM space_commits WHERE space_id=$1 AND ($2::uuid IS NULL OR branch_id=$2) AND local_seq > $3 ORDER BY local_seq LIMIT $4")
                                    .bind(space_id).bind(bid).bind(bls).bind(limit).fetch_all(&mut *conn).await?;
                                for r in rows {
                                    out.push(json!({"commit_id": r.get::<Uuid, _>("commit_id"), "branch_id": r.get::<Uuid, _>("branch_id"), "local_seq": r.get::<i64, _>("local_seq"), "reason": r.get::<String, _>("reason"), "will_be_superseded_by_compensation": true}));
                                }
                            }
                        }
                        Ok(out)
                    
    }).await;
    (tx, res)
})
}).await?
            }
            "verify_erasure" => {
                let ep_opt = input.get("item_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
                let target_ids = match ep_opt {
                    Some(eid) => vec![eid],
                    None => self.list_recent_erased_episode_ids(auth, space_id, limit.clamp(1, 100)).await?,
                };
                let mut out = Vec::new();
                for eid in target_ids {
                    out.push(self.verify_episode_erasure(auth, space_id, eid).await?);
                }
                out
            }
            _ => return Err(StoreError::invalid_params(format!("unsupported inspect kind '{kind}'"))),
        };

        Ok(json!({"kind": kind, "records": records}))
    }

    pub async fn process_jobs_once(&self, worker_id: &str, max_jobs: i64) -> SResult<usize> {
        self.process_jobs_once_on_pool(&self.store.admin_pool, worker_id, max_jobs).await
    }

    pub async fn process_jobs_once_on_pool(&self, pool: &PgPool, worker_id: &str, max_jobs: i64) -> SResult<usize> {
        sqlx::query("UPDATE jobs SET status='queued', lease_owner=NULL, lease_expires_at=NULL WHERE status IN ('leased','running') AND lease_expires_at IS NOT NULL AND lease_expires_at < clock_timestamp()")
            .execute(pool).await?;

        #[derive(Debug)]
        struct Claimed {
            tenant_id: Uuid,
            space_id: Uuid,
            job_id: Uuid,
            kind: String,
            input: Value,
            attempt: i32,
            max_attempts: i32,
        }

        let mut tx = pool.begin().await?;
        let rows = sqlx::query(
            "SELECT tenant_id, space_id, job_id, kind, input, attempt, max_attempts FROM jobs
             WHERE status='queued' AND run_after <= clock_timestamp()
             ORDER BY run_after ASC LIMIT $1 FOR UPDATE SKIP LOCKED",
        )
        .bind(max_jobs).fetch_all(&mut *tx).await?;
        let mut claimed = Vec::new();
        for r in rows {
            let tid: Uuid = r.try_get("tenant_id")?;
            let sid: Uuid = r.try_get("space_id")?;
            let jid: Uuid = r.try_get("job_id")?;
            sqlx::query("UPDATE jobs SET status='leased', lease_owner=$4, lease_expires_at=clock_timestamp() + make_interval(secs => $5), attempt=attempt+1, updated_at=clock_timestamp() WHERE tenant_id=$1 AND space_id=$2 AND job_id=$3")
                .bind(tid).bind(sid).bind(jid).bind(worker_id).bind(self.config.job_lease_seconds.max(1) as f64).execute(&mut *tx).await?;
            claimed.push(Claimed {
                tenant_id: tid, space_id: sid, job_id: jid, kind: r.try_get("kind")?,
                input: r.try_get("input")?, attempt: r.try_get::<i32, _>("attempt")? + 1, max_attempts: r.try_get("max_attempts")?,
            });
        }
        tx.commit().await?;

        let mut done = 0usize;
        for job in claimed {
            let already: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM job_effects WHERE tenant_id=$1 AND space_id=$2 AND job_id=$3 AND effect_ordinal=0)")
                .bind(job.tenant_id).bind(job.space_id).bind(job.job_id).fetch_one(pool).await?;
            if already {
                sqlx::query("UPDATE jobs SET status='succeeded', lease_owner=NULL, lease_expires_at=NULL, updated_at=clock_timestamp() WHERE tenant_id=$1 AND space_id=$2 AND job_id=$3 AND lease_owner=$4 AND status IN ('leased','running')")
                    .bind(job.tenant_id).bind(job.space_id).bind(job.job_id).bind(worker_id).execute(pool).await?;
                done += 1;
                continue;
            }

            let lease_refreshed = sqlx::query("UPDATE jobs SET lease_expires_at=clock_timestamp() + make_interval(secs => $4), updated_at=clock_timestamp() WHERE tenant_id=$1 AND space_id=$2 AND job_id=$3 AND lease_owner=$5 AND status IN ('leased','running')")
                .bind(job.tenant_id).bind(job.space_id).bind(job.job_id).bind(self.config.job_lease_seconds.max(1) as f64).bind(worker_id)
                .execute(pool).await?.rows_affected();
            if lease_refreshed == 0 {
                continue;
            }

            let lease_secs = self.config.job_lease_seconds.max(1) as f64;
            let hb_interval = std::time::Duration::from_secs_f64((lease_secs / 3.0).clamp(0.2, 30.0));
            let hb_pool = pool.clone();
            let hb_wid = worker_id.to_string();
            let (htid, hsid, hjid) = (job.tenant_id, job.space_id, job.job_id);
            let hb_handle = tokio::spawn(async move {
                let mut ticker = tokio::time::interval(hb_interval);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                ticker.tick().await;
                loop {
                    ticker.tick().await;
                    let r = sqlx::query("UPDATE jobs SET lease_expires_at=clock_timestamp() + make_interval(secs => $4), updated_at=clock_timestamp() WHERE tenant_id=$1 AND space_id=$2 AND job_id=$3 AND lease_owner=$5 AND status IN ('leased','running')")
                        .bind(htid).bind(hsid).bind(hjid).bind(lease_secs).bind(&hb_wid)
                        .execute(&hb_pool).await;
                    match r {
                        Ok(upd) if upd.rows_affected() == 1 => {}
                        _ => break,
                    }
                }
            });

            let worker_auth = AuthContext::system_worker(job.tenant_id);
            let result = self.execute_job(&worker_auth, &job.space_id, &job.kind, &job.input).await;
            hb_handle.abort();
            match result {
                Ok(res_ref) => {
                    let mut wtx = pool.begin().await?;
                    sqlx::query("INSERT INTO job_effects (tenant_id, space_id, job_id, effect_ordinal, result_ref) VALUES ($1, $2, $3, 0, $4) ON CONFLICT DO NOTHING")
                        .bind(job.tenant_id).bind(job.space_id).bind(job.job_id).bind(&res_ref).execute(&mut *wtx).await?;
                    let upd = sqlx::query("UPDATE jobs SET status='succeeded', checkpoint=$4, lease_owner=NULL, lease_expires_at=NULL, updated_at=clock_timestamp() WHERE tenant_id=$1 AND space_id=$2 AND job_id=$3 AND lease_owner=$5 AND status IN ('leased','running')")
                        .bind(job.tenant_id).bind(job.space_id).bind(job.job_id).bind(json!({"result": res_ref})).bind(worker_id).execute(&mut *wtx).await?;
                    if upd.rows_affected() == 1 {
                        wtx.commit().await?;
                        done += 1;
                    } else {
                        wtx.rollback().await?;
                        tracing::warn!(job_id = %job.job_id, worker_id, "job completion discarded because lease ownership was lost");
                    }
                }
                Err(e) => {
                    tracing::warn!(job_id = %job.job_id, error = %e.message, "background job failed");
                    let next_status = if job.attempt >= job.max_attempts { "dead_letter" } else { "queued" };
                    sqlx::query("UPDATE jobs SET status=$4, lease_owner=NULL, lease_expires_at=NULL, run_after=clock_timestamp() + ($5::int * interval '2 seconds'), checkpoint=$6, updated_at=clock_timestamp() WHERE tenant_id=$1 AND space_id=$2 AND job_id=$3 AND lease_owner=$7 AND status IN ('leased','running')")
                        .bind(job.tenant_id).bind(job.space_id).bind(job.job_id).bind(next_status).bind(job.attempt * job.attempt)
                        .bind(json!({"last_error_code": e.code, "last_error": e.message.chars().take(500).collect::<String>()}))
                        .bind(worker_id)
                        .execute(pool).await?;
                }
            }
        }
        Ok(done)
    }

    async fn execute_job(&self, auth: &AuthContext, space_id: &Uuid, kind: &str, input: &Value) -> SResult<Value> {
        let sid = *space_id;
        match kind {
            "extract_episode" => {
                let ep_id = input.get("episode_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok())
                    .ok_or_else(|| StoreError::invalid_params("extract_episode job missing episode_id"))?;
                let bid = match input.get("branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) {
                    Some(b) => b,
                    None => self.default_branch_of(sid).await?,
                };
                let n = self.extract_episode_for_job(auth, sid, bid, ep_id).await?;
                Ok(json!({"facts_extracted": n, "episode_id": ep_id}))
            }
            "consolidate" => {
                let bid = match input.get("branch_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) {
                    Some(b) => b,
                    None => self.default_branch_of(sid).await?,
                };
                let kinds = input.get("kinds").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_else(|| vec!["observations".into(), "profiles".into()]);
                let commit_flag = match input.get("mode").and_then(Value::as_str) {
                    Some("commit") => true,
                    Some("propose") => false,
                    _ => input.get("commit").and_then(Value::as_bool).unwrap_or(true),
                };
                let min_rv = input.get("min_root_verified").and_then(Value::as_i64).unwrap_or(5).clamp(1, 1000);
                let (_pids, summary) = self.run_consolidation_with_min_roots(auth, sid, bid, &kinds, commit_flag, min_rv).await?;
                if input.get("auto").and_then(Value::as_bool).unwrap_or(false) {
                    let watermark = input.get("max_change_seq").and_then(Value::as_i64).unwrap_or(0);
                    let tid = auth.tenant_id;
                    self.store.run_space_tx(sid, auth, |mut tx| {
                        Box::pin(async move {
                            let r = sqlx::query(
                                "INSERT INTO consolidation_state (tenant_id, space_id, last_space_seq, last_consolidated_at, updated_at) \
                                 VALUES ($1, $2, $3, clock_timestamp(), clock_timestamp()) \
                                 ON CONFLICT (tenant_id, space_id) DO UPDATE SET \
                                 last_space_seq = GREATEST(consolidation_state.last_space_seq, EXCLUDED.last_space_seq), \
                                 last_consolidated_at = clock_timestamp(), updated_at = clock_timestamp()",
                            )
                            .bind(tid).bind(sid).bind(watermark).execute(&mut *tx).await.map(|_| ());
                            (tx, r.map_err(StoreError::from))
                        })
                    }).await?;
                }
                Ok(summary)
            }
            "reembed_space" => {
                let batch_size = input.get("batch_size").and_then(Value::as_i64).unwrap_or(128).clamp(1, 1024);
                let max_items = input.get("max_items_per_job").and_then(Value::as_i64).unwrap_or(10000).clamp(1, 1_000_000);
                let cleanup = input.get("cleanup_stale_profiles").and_then(Value::as_bool).unwrap_or(true);
                self.run_reembed_space(auth, sid, batch_size, max_items, cleanup).await
            }
            "reembed" => {
                let items: Vec<(Uuid, String)> = input.get("items").and_then(Value::as_array).map(|a| {
                    a.iter().filter_map(|x| Some((Uuid::parse_str(x.get("id")?.as_str()?).ok()?, x.get("text")?.as_str()?.to_string()))).collect()
                }).unwrap_or_default();
                if items.is_empty() {
                    return Ok(json!({"reembedded": 0}));
                }
                let texts: Vec<String> = items.iter().map(|x| x.1.clone()).collect();
                let vecs = self.embedder.embed(&texts).await?;
                let prof = self.embedder.profile().model_profile_id;
                let n_items = items.len();
                self.store.run_space_tx(sid, auth, |mut tx| {

                    
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                        for ((id, txt), vec) in items.iter().zip(vecs.iter()) {
                            crate::facts::upsert_embedding_row(&mut *conn, sid, &prof, "fact_text", *id, txt, vec, "assertion_revision").await?;
                        }
                        Ok(())
                    
    }).await;
    (tx, res)
})
}).await?;
                Ok(json!({"reembedded": n_items, "llm_extract_calls": 0}))
            }
            "build_space_hnsw_partial" => {
                self.build_space_hnsw_partial_online(auth.tenant_id, sid).await
            }
            "entity_merge_candidates" => {
                self.run_entity_merge_candidates_job(auth, sid).await
            }
            "retention_sweep" => {
                self.run_retention_sweep_job(auth, sid).await
            }
            _ => Err(StoreError::business("MTX-JOB-UNKNOWN", format!("unknown job kind '{kind}'"))),
        }
    }
}


async fn upsert_profile_page_in_tx(conn: &mut sqlx::PgConnection, space_id: Uuid, p: &Value) -> SResult<()> {
    let sk = p["subject_key"].as_str().unwrap_or("").to_string();
    let bid: Uuid = serde_json::from_value(p["branch_id"].clone()).map_err(|e| StoreError::internal(e.to_string()))?;
    let existing: Option<(Uuid, i64)> = sqlx::query("SELECT profile_id, version FROM profile_pages WHERE space_id=$1 AND subject_key=$2 AND branch_id=$3 FOR UPDATE")
        .bind(space_id).bind(&sk).bind(bid).fetch_optional(&mut *conn).await?
        .map(|r| (r.get("profile_id"), r.get("version")));
    let (pid, ver) = match existing {
        Some((id, v)) => (id, v + 1),
        None => (Uuid::now_v7(), 1),
    };
    let content = p["content_json"].clone();
    let ev: Vec<Uuid> = serde_json::from_value(p["evidence_revision_ids"].clone()).unwrap_or_default();
    sqlx::query(
        "INSERT INTO profile_pages (tenant_id, space_id, profile_id, subject_key, branch_id, content_json, evidence_revision_ids, covered_local_seq, version)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (tenant_id, space_id, profile_id) DO UPDATE SET content_json=EXCLUDED.content_json, evidence_revision_ids=EXCLUDED.evidence_revision_ids, covered_local_seq=EXCLUDED.covered_local_seq, version=EXCLUDED.version, updated_at=clock_timestamp()",
    )
    .bind(space_id).bind(pid).bind(&sk).bind(bid).bind(&content).bind(&ev).bind(p["covered_local_seq"].as_i64().unwrap_or(0)).bind(ver)
    .execute(&mut *conn).await?;
    Ok(())
}

async fn insert_observation_in_tx(conn: &mut sqlx::PgConnection, space_id: Uuid, o: &Value, head_cid: Uuid) -> SResult<Uuid> {
    let oid: Uuid = serde_json::from_value(o["observation_id"].clone()).unwrap_or_else(|_| Uuid::now_v7());
    let ver: i32 = sqlx::query_scalar("SELECT COALESCE(MAX(version_seq), 0) + 1 FROM observations WHERE space_id=$1 AND observation_id=$2")
        .bind(space_id).bind(oid).fetch_one(&mut *conn).await?;
    let sup: Vec<Uuid> = serde_json::from_value(o["supporting_revision_ids"].clone()).unwrap_or_default();
    let roots: Vec<Uuid> = serde_json::from_value(o["root_episode_ids"].clone()).unwrap_or_default();
    let rev_id = sup.first().copied().unwrap_or_else(Uuid::now_v7);
    sqlx::query(
        "INSERT INTO observations (tenant_id, space_id, observation_id, version_seq, revision_id, statement, supporting_revision_ids, root_episode_ids, root_proof_count, confidence, valid_from, status, covered_commit_id)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'active', $11)",
    )
    .bind(space_id).bind(oid).bind(ver).bind(rev_id)
    .bind(o["statement"].as_str().unwrap_or("")).bind(&sup).bind(&roots)
    .bind(o["root_proof_count"].as_i64().unwrap_or(0)).bind(o["confidence"].as_f64().unwrap_or(0.6))
    .bind(Utc::now()).bind(head_cid)
    .execute(&mut *conn).await?;
    Ok(oid)
}

fn is_safe_sql_ident(s: &str) -> bool {
    !s.is_empty() && s.len() <= 63 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn partial_hnsw_child_ident(idx_name: &str, part_table: &str) -> String {
    let suffix = part_table.strip_prefix("embeddings_mp_default_").unwrap_or(part_table);
    let clean: String = suffix.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(16).collect();
    format!("{idx_name}_{clean}")
}

fn extract_pred_space_id(pred: &str) -> Option<Uuid> {
    let s = pred.find('\'')?;
    let e = pred[s + 1..].find('\'')? + s + 1;
    Uuid::parse_str(&pred[s + 1..e]).ok()
}

async fn ensure_partial_hnsw_parent_shell(
    conn: &mut sqlx::PgConnection,
    idx_name: &str,
    sid: Uuid,
    max_indexes: i64,
    parent_exists: bool,
) -> SResult<Option<Value>> {
    if !is_safe_sql_ident(idx_name) {
        return Err(StoreError::internal(format!("unsafe index identifier '{idx_name}'")));
    }
    if !parent_exists {
        if max_indexes <= 0 {
            return Ok(Some(json!({
                "partial_hnsw_index": idx_name,
                "space_id": sid,
                "skipped": "disabled",
                "max_partial_hnsw_indexes": max_indexes,
            })));
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_class c
             JOIN pg_index ix ON ix.indexrelid = c.oid
             JOIN pg_am am ON am.oid = c.relam
             WHERE c.relkind = 'I' AND am.amname = 'hnsw' AND ix.indpred IS NOT NULL
               AND c.relnamespace = 'public'::regnamespace
               AND c.relname LIKE 'idx_emb_hnsw_%'",
        )
        .fetch_one(&mut *conn)
        .await?;
        if count >= max_indexes {
            return Ok(Some(json!({
                "partial_hnsw_index": idx_name,
                "space_id": sid,
                "skipped": "quota_exceeded",
                "partial_hnsw_count": count,
                "max_partial_hnsw_indexes": max_indexes,
            })));
        }
    }
    let ddl = format!(
        "CREATE INDEX IF NOT EXISTS \"{idx_name}\" ON ONLY public.embeddings_mp_default USING hnsw (embedding vector_cosine_ops) WITH (m = 32, ef_construction = 128) WHERE space_id = '{sid}'::uuid"
    );
    sqlx::query(&ddl).execute(&mut *conn).await?;
    Ok(None)
}

async fn build_partial_hnsw_online_conn(
    conn: &mut sqlx::PgConnection,
    idx_name: &str,
    sid: Uuid,
    max_indexes: i64,
) -> SResult<Value> {
    sqlx::query("SET statement_timeout = '3600s'").execute(&mut *conn).await?;
    sqlx::query("SET lock_timeout = '30s'").execute(&mut *conn).await?;
    sqlx::query("SET maintenance_work_mem = '256MB'").execute(&mut *conn).await?;

    let lock_key = format!("memtrace-partial-hnsw:{idx_name}");
    let got_lock: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
        .bind(&lock_key)
        .fetch_one(&mut *conn)
        .await?;
    if !got_lock {
        return Ok(json!({"partial_hnsw_index": idx_name, "space_id": sid, "skipped": "in_progress"}));
    }

    let run_res = build_partial_hnsw_locked(conn, idx_name, sid, max_indexes).await;
    let _ = sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
        .bind(&lock_key)
        .execute(&mut *conn)
        .await;
    run_res
}

async fn build_partial_hnsw_locked(
    conn: &mut sqlx::PgConnection,
    idx_name: &str,
    sid: Uuid,
    max_indexes: i64,
) -> SResult<Value> {
    let parent_valid: Option<bool> = sqlx::query_scalar(
        "SELECT ix.indisvalid FROM pg_class c
         JOIN pg_index ix ON ix.indexrelid = c.oid
         WHERE c.relname = $1 AND c.relnamespace = 'public'::regnamespace AND c.relkind = 'I'",
    )
    .bind(idx_name)
    .fetch_optional(&mut *conn)
    .await?;
    if parent_valid == Some(true) {
        return Ok(json!({
            "partial_hnsw_index": idx_name,
            "space_id": sid,
            "already_existed": true,
            "online": true,
            "skipped": false,
            "indisvalid": true,
        }));
    }
    let parent_exists = parent_valid.is_some();

    sqlx::query("SELECT pg_advisory_lock(hashtextextended('memtrace-partial-hnsw-quota', 0))")
        .execute(&mut *conn)
        .await?;
    let crit = ensure_partial_hnsw_parent_shell(conn, idx_name, sid, max_indexes, parent_exists).await;
    let _ = sqlx::query("SELECT pg_advisory_unlock(hashtextextended('memtrace-partial-hnsw-quota', 0))")
        .execute(&mut *conn)
        .await;
    if let Some(skip_json) = crit? {
        return Ok(skip_json);
    }

    let parts: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname FROM pg_inherits i
         JOIN pg_class c ON c.oid = i.inhrelid
         WHERE i.inhparent = 'public.embeddings_mp_default'::regclass AND c.relkind IN ('r', 'p')
         ORDER BY c.relname",
    )
    .fetch_all(&mut *conn)
    .await?;
    if parts.is_empty() {
        return Err(StoreError::internal("embeddings_mp_default has no leaf partitions"));
    }

    let mut attached_now = 0usize;
    for part in &parts {
        if !is_safe_sql_ident(part) {
            return Err(StoreError::internal(format!("unsafe partition name '{part}'")));
        }
        let child = partial_hnsw_child_ident(idx_name, part);
        if !is_safe_sql_ident(&child) {
            return Err(StoreError::internal(format!("unsafe child index name '{child}'")));
        }
        let child_state: Option<(bool, bool)> = sqlx::query_as(
            "SELECT ix.indisvalid,
                    EXISTS (
                        SELECT 1 FROM pg_inherits pi
                        JOIN pg_class p ON p.oid = pi.inhparent
                        WHERE pi.inhrelid = c.oid AND p.relname = $2 AND p.relnamespace = 'public'::regnamespace
                    ) AS attached
             FROM pg_class c
             JOIN pg_index ix ON ix.indexrelid = c.oid
             WHERE c.relname = $1 AND c.relnamespace = 'public'::regnamespace AND c.relkind = 'i'",
        )
        .bind(&child)
        .bind(idx_name)
        .fetch_optional(&mut *conn)
        .await?;

        match child_state {
            Some((true, true)) => {
                attached_now += 1;
                continue;
            }
            Some((true, false)) => {
                let attach_sql = format!("ALTER INDEX public.\"{idx_name}\" ATTACH PARTITION public.\"{child}\"");
                sqlx::query(&attach_sql).execute(&mut *conn).await?;
                attached_now += 1;
                continue;
            }
            Some((false, true)) => {
                return Err(StoreError::internal(format!(
                    "attached child index {child} is unexpectedly invalid"
                )));
            }
            Some((false, false)) => {
                let drop_sql = format!("DROP INDEX CONCURRENTLY IF EXISTS public.\"{child}\"");
                sqlx::query(&drop_sql).execute(&mut *conn).await?;
            }
            None => {}
        }

        let create_sql = format!(
            "CREATE INDEX CONCURRENTLY \"{child}\" ON public.\"{part}\" USING hnsw (embedding vector_cosine_ops) WITH (m = 32, ef_construction = 128) WHERE space_id = '{sid}'::uuid"
        );
        sqlx::query(&create_sql).execute(&mut *conn).await?;

        let attach_sql = format!("ALTER INDEX public.\"{idx_name}\" ATTACH PARTITION public.\"{child}\"");
        sqlx::query(&attach_sql).execute(&mut *conn).await?;
        attached_now += 1;
    }

    let final_valid: Option<bool> = sqlx::query_scalar(
        "SELECT ix.indisvalid FROM pg_class c
         JOIN pg_index ix ON ix.indexrelid = c.oid
         WHERE c.relname = $1 AND c.relnamespace = 'public'::regnamespace",
    )
    .bind(idx_name)
    .fetch_optional(&mut *conn)
    .await?;

    if final_valid == Some(true) {
        Ok(json!({
            "partial_hnsw_index": idx_name,
            "space_id": sid,
            "already_existed": parent_exists,
            "online": true,
            "skipped": false,
            "indisvalid": true,
            "partitions_attached": attached_now,
        }))
    } else {
        Err(StoreError::internal(format!(
            "partial HNSW index {idx_name} is not valid after attaching {attached_now} partitions"
        )))
    }
}

async fn cleanup_orphan_partial_hnsw(pool: &sqlx::PgPool) -> SResult<Vec<String>> {
    let rows = sqlx::query(
        "SELECT c.relname, pg_get_expr(ix.indpred, ix.indrelid) AS pred
         FROM pg_class c
         JOIN pg_index ix ON ix.indexrelid = c.oid
         JOIN pg_am am ON am.oid = c.relam
         WHERE c.relkind = 'I' AND am.amname = 'hnsw' AND ix.indpred IS NOT NULL
           AND c.relnamespace = 'public'::regnamespace
           AND c.relname LIKE 'idx_emb_hnsw_%'",
    )
    .fetch_all(pool)
    .await?;

    let all_child_names: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname FROM pg_class c
         WHERE c.relkind = 'i' AND c.relnamespace = 'public'::regnamespace
           AND c.relname LIKE 'idx_emb_hnsw_%'",
    )
    .fetch_all(pool)
    .await?;

    let mut removed = Vec::new();
    for r in rows {
        let idx_name: String = r.try_get("relname")?;
        let pred: Option<String> = r.try_get("pred")?;
        if !is_safe_sql_ident(&idx_name) {
            continue;
        }
        let Some(sid) = pred.as_deref().and_then(extract_pred_space_id) else {
            continue;
        };
        let space_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.spaces WHERE space_id = $1)")
            .bind(sid)
            .fetch_one(pool)
            .await?;
        if space_exists {
            continue;
        }

        let mut conn = pool.acquire().await?;
        let res = drop_one_orphan_index(&mut conn, &idx_name).await;
        let _ = conn.close().await;
        res?;

        let prefix = format!("{idx_name}_");
        for child in &all_child_names {
            if child.starts_with(&prefix) && is_safe_sql_ident(child) {
                let mut c2 = pool.acquire().await?;
                let r2 = drop_unattached_index_concurrently(&mut c2, child).await;
                let _ = c2.close().await;
                r2?;
            }
        }
        removed.push(idx_name);
    }
    Ok(removed)
}

async fn drop_unattached_index_concurrently(conn: &mut sqlx::PgConnection, child: &str) -> SResult<()> {
    sqlx::query("SET statement_timeout = '3600s'").execute(&mut *conn).await?;
    sqlx::query("SET lock_timeout = '30s'").execute(&mut *conn).await?;
    let sql = format!("DROP INDEX CONCURRENTLY IF EXISTS public.\"{child}\"");
    sqlx::query(&sql).execute(&mut *conn).await?;
    Ok(())
}

async fn drop_one_orphan_index(conn: &mut sqlx::PgConnection, idx_name: &str) -> SResult<()> {
    sqlx::query("SET statement_timeout = '60s'").execute(&mut *conn).await?;
    sqlx::query("SET lock_timeout = '5s'").execute(&mut *conn).await?;
    let sql = format!("DROP INDEX IF EXISTS public.\"{idx_name}\"");
    sqlx::query(&sql).execute(&mut *conn).await?;
    Ok(())
}

impl Engine {
    pub async fn build_space_hnsw_partial_online(&self, tenant_id: Uuid, sid: Uuid) -> SResult<Value> {
        let idx_name = crate::engine::partial_hnsw_index_name(tenant_id, sid);
        let admin_pool = match self.store.resolve_space_admin_pool(sid).await {
            Ok(p) => p,
            Err(e) if e.code == "MTX-NOT-FOUND" => self.store.admin_pool.clone(),
            Err(e) => return Err(e),
        };
        let mut conn = admin_pool.acquire().await?;
        let res = build_partial_hnsw_online_conn(&mut conn, &idx_name, sid, self.config.max_partial_hnsw_indexes).await;
        let _ = conn.close().await;
        res
    }

    pub async fn cleanup_orphan_partial_hnsw_indexes(&self) -> SResult<Vec<String>> {
        let pools = self.store.list_all_shard_admin_pools().await?;
        let mut out = Vec::new();
        for (_label, pool) in pools {
            match cleanup_orphan_partial_hnsw(&pool).await {
                Ok(mut v) => out.append(&mut v),
                Err(e) => tracing::warn!(code = %e.code, error = %e.message, "partial HNSW orphan cleanup failed on backend"),
            }
        }
        Ok(out)
    }
}
