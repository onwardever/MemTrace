
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use memtrace_core::policy::procedure_context_decision;
use memtrace_core::types::{ScopeName, TrustTier};
use memtrace_core::workflow::{check_workflow_binding, ToolInfo};

use crate::authz::AuthContext;
use crate::commits::{append_audit, commit_batch};
use crate::engine::Engine;
use crate::error::{StoreError, SResult};
use crate::search_text::to_index_terms;

pub struct ProcVersionSpec {
    pub procedure_id: Uuid,
    pub name: String,
    pub display_description: String,
    pub kind: String,
    pub status: String,
    pub risk_tier: String,
    pub origin_trust_tier: String,
    pub target_role: String,
    pub scope: Value,
    pub rule: Option<Value>,
    pub workflow: Option<Value>,
    pub skill_manifest: Option<Value>,
    pub derived_from_revision_ids: Vec<Uuid>,
    pub derived_from_episode_ids: Vec<Uuid>,
    pub activation: Option<Value>,
    pub valid_from: DateTime<Utc>,
    pub valid_to: Option<DateTime<Utc>>,
}

pub fn procedure_to_item(space_id: Uuid, pv: &Value, binding_status: Option<&str>) -> Value {
    let vid = pv.get("procedure_version_id").and_then(Value::as_str).unwrap_or("");
    let desc = pv.get("display_description").and_then(Value::as_str).unwrap_or("");
    let name = pv.get("name").and_then(Value::as_str).unwrap_or("");
    let kind = pv.get("kind").and_then(Value::as_str).unwrap_or("rule");
    let detail = match kind {
        "rule" => serde_json::to_string(&pv.get("rule").cloned().unwrap_or(Value::Null)).unwrap_or_default(),
        "workflow" => serde_json::to_string(&pv.get("workflow").cloned().unwrap_or(Value::Null)).unwrap_or_default(),
        _ => String::new(),
    };
    let mut o = json!({
        "uri": format!("memtrace://spaces/{space_id}/procedure_versions/{vid}"),
        "space_id": space_id,
        "item_kind": "procedural",
        "text": format!("[{name}] {desc}\n{detail}"),
        "procedure_version_id": vid,
        "status": pv.get("status").and_then(Value::as_str).unwrap_or("candidate"),
    });
    if let Some(b) = binding_status {
        o["binding_status"] = json!(b);
    }
    o
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_procedure_version_tx(
    conn: &mut PgConnection,
    space_id: Uuid,
    spec: &ProcVersionSpec,
    created_by: &str,
) -> SResult<Uuid> {
    let pv_id = Uuid::now_v7();
    // Enforce domain invariants before touching DB (defense in depth alongside Schema and PG CHECK).
    if spec.status == "active" {
        let act = spec.activation.as_ref().filter(|a| !a.is_null()).ok_or_else(|| StoreError::business("MTX-PROC-ACTIVATION", "active procedure requires activation record"))?;
        let mode = act.get("mode").and_then(Value::as_str).unwrap_or("");
        let rr = act.get("explicit_risk_review").and_then(Value::as_bool).unwrap_or(false);
        if spec.risk_tier == "state_changing" && !matches!(mode, "user_approval" | "verified_canary") {
            return Err(StoreError::business("MTX-PROC-RISK-MODE", "state_changing active requires user_approval or verified_canary"));
        }
        if matches!(spec.risk_tier.as_str(), "external_comm" | "privileged") && !(mode == "user_approval" && rr) {
            return Err(StoreError::business("MTX-PROC-RISK-REVIEW", "external_comm/privileged active requires user_approval and explicit_risk_review"));
        }
        if spec.origin_trust_tier == "external_untrusted" && !(mode == "user_approval" && rr) {
            return Err(StoreError::business("MTX-PROC-UNTRUSTED-ACTIVE", "external_untrusted active requires user_approval and explicit_risk_review"));
        }
    }

    // Validate workflow domain rules when workflow supplied.
    if let Some(wf) = spec.workflow.as_ref().filter(|w| !w.is_null()) {
        let codes = memtrace_core::workflow::validate_workflow_codes(wf);
        if !codes.is_empty() {
            return Err(StoreError::business("MTX-DOMAIN-CHECK", format!("workflow domain rules failed: {}", codes.join(","))));
        }
    }

    // Ensure logical procedure row exists (or create under name).
    let mut proc_id = spec.procedure_id;
    let exists: Option<Uuid> = sqlx::query_scalar("SELECT procedure_id FROM procedures WHERE space_id=$1 AND procedure_id=$2")
        .bind(space_id).bind(proc_id).fetch_optional(&mut *conn).await?;
    if exists.is_none() {
        // If name already taken, find existing procedure_id by name.
        let by_name: Option<Uuid> = sqlx::query_scalar("SELECT procedure_id FROM procedures WHERE space_id=$1 AND name=$2")
            .bind(space_id).bind(&spec.name).fetch_optional(&mut *conn).await?;
        if let Some(existing_pid) = by_name {
            proc_id = existing_pid;
        } else {
            sqlx::query("INSERT INTO procedures (tenant_id, space_id, procedure_id, name) VALUES (memtrace_ticket_tenant(), $1, $2, $3)")
                .bind(space_id).bind(proc_id).bind(&spec.name).execute(&mut *conn).await?;
        }
    }

    let ver_seq: i32 = sqlx::query_scalar("SELECT COALESCE(MAX(version_seq), 0) + 1 FROM procedure_versions WHERE space_id=$1 AND procedure_id=$2")
        .bind(space_id).bind(proc_id).fetch_one(&mut *conn).await?;

    sqlx::query(
        "INSERT INTO procedure_versions (tenant_id, space_id, procedure_version_id, procedure_id, version_seq, name, display_description, kind, status, risk_tier, origin_trust_tier, target_role, scope, rule, workflow, skill_manifest, derived_from_revision_ids, derived_from_episode_ids, created_by, activation, valid_from, valid_to)
         VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21)",
    )
    .bind(space_id)
    .bind(pv_id)
    .bind(proc_id)
    .bind(ver_seq)
    .bind(&spec.name)
    .bind(&spec.display_description)
    .bind(&spec.kind)
    .bind(&spec.status)
    .bind(&spec.risk_tier)
    .bind(&spec.origin_trust_tier)
    .bind(&spec.target_role)
    .bind(&spec.scope)
    .bind(&spec.rule)
    .bind(&spec.workflow)
    .bind(&spec.skill_manifest)
    .bind(&spec.derived_from_revision_ids)
    .bind(&spec.derived_from_episode_ids)
    .bind(created_by)
    .bind(&spec.activation)
    .bind(spec.valid_from)
    .bind(spec.valid_to)
    .execute(&mut *conn)
    .await?;

    if spec.status == "active" {
        sqlx::query("UPDATE procedures SET current_version_id=$3 WHERE space_id=$1 AND procedure_id=$2")
            .bind(space_id).bind(proc_id).bind(pv_id)
            .execute(&mut *conn)
            .await?;
    }

    let idx_body = to_index_terms(&format!("{} {} {}", spec.name, spec.display_description, spec.rule.as_ref().map(|r| r.to_string()).unwrap_or_default()));
    sqlx::query(
        "INSERT INTO search_documents (tenant_id, space_id, item_kind, item_id, body)
         VALUES (memtrace_ticket_tenant(), $1, 'procedure_version', $2, $3)
         ON CONFLICT (tenant_id, space_id, item_kind, item_id) DO UPDATE SET body=EXCLUDED.body, updated_at=clock_timestamp()",
    )
    .bind(space_id)
    .bind(pv_id)
    .bind(idx_body)
    .execute(&mut *conn)
    .await?;

    Ok(pv_id)
}

impl Engine {
    pub async fn tool_procedure(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let action = input.get("action").and_then(Value::as_str).unwrap_or("match").to_string();
        let tool_manifest = input.get("tool_manifest").and_then(Value::as_array).map(|arr| {
            arr.iter().filter_map(|t| Some(ToolInfo {
                name: t.get("name")?.as_str()?.to_string(),
                capabilities: Vec::new(),
                input_schema: t.get("input_schema").cloned(),
                operation: t.get("operation").and_then(Value::as_str).map(str::to_string),
            })).collect::<Vec<_>>()
        });

        if action == "report_run" {
            auth.require_scope(ScopeName::Write)?;
            let rr = input.get("run_report").cloned().ok_or_else(|| StoreError::invalid_params("run_report required for report_run"))?;
            let task_run = rr.get("task_run_id").and_then(Value::as_str).unwrap_or("");
            let pvid = Uuid::parse_str(rr.get("procedure_version_id").and_then(Value::as_str).unwrap_or(""))
                .map_err(|_| StoreError::invalid_params("run_report.procedure_version_id invalid uuid"))?;
            let outcome = rr.get("outcome").and_then(Value::as_str).unwrap_or("success");
            let verdict = if outcome == "success" { "helpful" } else if outcome == "failure" { "harmful" } else { "neutral" };
            let out = self.record_procedure_feedback(auth, pvid, task_run, verdict, None).await?;
            return Ok(json!({"results": [out], "binding_report": []}));
        }

        if action == "check_binding" {
            let mut binding_report = Vec::new();
            if let Some(pvid_s) = input.get("procedure_version_id").and_then(Value::as_str) {
                let pvid = Uuid::parse_str(pvid_s).map_err(|_| StoreError::invalid_params("procedure_version_id invalid"))?;
                let row = self.load_procedure_version_row(auth, pvid, None).await?;
                if let Some((space_id, pv)) = row {
                    let (report, items) = self.build_binding_entry(auth, space_id, &pv, tool_manifest.as_deref(), true).await?;
                    binding_report.push(report);
                    let _ = items;
                }
            }
            return Ok(json!({"results": [], "binding_report": binding_report}));
        }

        if action == "get" {
            let pvid = match input.get("procedure_version_id").and_then(Value::as_str) {
                Some(s) => Uuid::parse_str(s).map_err(|_| StoreError::invalid_params("procedure_version_id invalid"))?,
                None => {
                    if let Some(pid_s) = input.get("procedure_id").and_then(Value::as_str) {
                        let pid = Uuid::parse_str(pid_s).map_err(|_| StoreError::invalid_params("procedure_id invalid"))?;
                        let space_id = match input.get("space_id").and_then(Value::as_str) {
                            Some(s) => Uuid::parse_str(s).map_err(|_| StoreError::invalid_params("space_id invalid"))?,
                            None => return Err(StoreError::invalid_params("space_id required with procedure_id")),
                        };
                        sqlx::query_scalar::<_, Uuid>("SELECT COALESCE(current_version_id, (SELECT procedure_version_id FROM procedure_versions WHERE space_id=$1 AND procedure_id=$2 ORDER BY version_seq DESC LIMIT 1)) FROM procedures WHERE space_id=$1 AND procedure_id=$2")
                            .bind(space_id).bind(pid).fetch_optional(&self.store.admin_pool).await.map_err(StoreError::from)?
                            .ok_or_else(|| StoreError::not_found("procedure has no versions"))?
                    } else {
                        return Err(StoreError::invalid_params("procedure_version_id or procedure_id required for get"));
                    }
                }
            };
            let row = self.load_procedure_version_row(auth, pvid, None).await?.ok_or_else(|| StoreError::not_found("procedure version not found or not accessible"))?;
            let (space_id, pv) = row;
            self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
            let st = pv.get("status").and_then(Value::as_str).unwrap_or("");
            if st == "quarantined" || st == "rejected" {
                return Err(StoreError::business("MTX-SPACE-FORBIDDEN", "procedure version is quarantined or rejected"));
            }
            let (report, items) = self.build_binding_entry(auth, space_id, &pv, tool_manifest.as_deref(), input.get("include_content").and_then(Value::as_bool).unwrap_or(false)).await?;
            return Ok(json!({"results": items, "binding_report": [report]}));
        }

        // action == "match"
        let top_k = input.get("top_k").and_then(Value::as_u64).unwrap_or(10).clamp(1, 50) as usize;
        let space_ids = if let Some(s) = input.get("space_id").and_then(Value::as_str) {
            let sid = Uuid::parse_str(s).map_err(|_| StoreError::invalid_params("space_id invalid"))?;
            self.ensure_space_access(auth, sid, ScopeName::Read).await?;
            vec![sid]
        } else {
            self.get_allowed_space_ids(auth).await?
        };
        let risk_filter: Vec<String> = input.get("risk_tiers").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();

        let mut results = Vec::new();
        let mut binding_report = Vec::new();
        for sid in space_ids {
            let scopes = self.resolve_space_scopes(auth, sid).await?;
            let rows = self.store.run_in_tenant_tx(auth, |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    sqlx::query("SELECT to_jsonb(pv.*) AS j FROM procedure_versions pv WHERE pv.space_id=$1 AND pv.version_seq=(SELECT MAX(v2.version_seq) FROM procedure_versions v2 WHERE v2.space_id=pv.space_id AND v2.procedure_id=pv.procedure_id) ORDER BY pv.created_at DESC LIMIT 100")
                        .bind(sid).fetch_all(&mut *conn).await.map_err(StoreError::from)
                
    }).await;
    (tx, res)
})
}).await?;
            for r in rows {
                let pv: Value = r.get("j");
                let st = pv.get("status").and_then(Value::as_str).unwrap_or("");
                if st == "quarantined" || st == "rejected" {
                    continue;
                }
                if !risk_filter.is_empty() && !risk_filter.contains(&pv.get("risk_tier").and_then(Value::as_str).unwrap_or("").to_string()) {
                    continue;
                }
                if action == "match" && st == "active" {
                    let dec = procedure_context_decision(&pv, &scopes);
                    if !dec.include {
                        continue;
                    }
                }
                let (report, mut items) = self.build_binding_entry(auth, sid, &pv, tool_manifest.as_deref(), input.get("include_content").and_then(Value::as_bool).unwrap_or(false)).await?;
                if action == "match" && items.is_empty() {
                    // Include candidate references in match results when caller wants to review proposals, marked by status.
                    items.push(procedure_to_item(sid, &pv, report.get("status").and_then(Value::as_str)));
                }
                binding_report.push(report);
                results.extend(items);
                if results.len() >= top_k {
                    break;
                }
            }
            if results.len() >= top_k {
                break;
            }
        }
        results.truncate(top_k);
        binding_report.truncate(top_k.max(1));
        Ok(json!({"results": results, "binding_report": binding_report}))
    }

    async fn load_procedure_version_row(&self, auth: &AuthContext, pvid: Uuid, space_filter: Option<Uuid>) -> SResult<Option<(Uuid, Value)>> {
        self.store.run_in_tenant_tx(auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let row = sqlx::query("SELECT space_id, to_jsonb(pv.*) AS j FROM procedure_versions pv WHERE pv.procedure_version_id=$1 AND ($2::uuid IS NULL OR pv.space_id=$2) ORDER BY version_seq DESC LIMIT 1")
                    .bind(pvid).bind(space_filter).fetch_optional(&mut *conn).await?;
                match row {
                    Some(r) => Ok(Some((r.try_get("space_id")?, r.try_get("j")?))),
                    None => Ok(None),
                }
            
    }).await;
    (tx, res)
})
}).await
    }

    async fn build_binding_entry(&self, _auth: &AuthContext, space_id: Uuid, pv: &Value, tool_manifest: Option<&[ToolInfo]>, include_content: bool) -> SResult<(Value, Vec<Value>)> {
        let pvid = Uuid::parse_str(pv.get("procedure_version_id").and_then(Value::as_str).unwrap_or("")).unwrap_or_else(|_| Uuid::nil());
        let st = pv.get("status").and_then(Value::as_str).unwrap_or("");
        let wf = pv.get("workflow").filter(|w| !w.is_null());
        let summary = if let Some(w) = wf {
            check_workflow_binding(w, tool_manifest, false)
        } else {
            // Rule/case procedures: unverified without manifest or compatible as read_only guidance.
            check_workflow_binding(&json!({"steps": [], "required_capabilities": []}), tool_manifest, false)
        };
        let binding_status_str = if st != "active" {
            // Non-active procedures reported with their binding state, while results mark non-active clearly.
            summary.status.as_str().to_string()
        } else {
            summary.status.as_str().to_string()
        };

        let mapped: Vec<Value> = summary.mapped_tools.iter().map(|(c, t)| json!({"capability": c, "tool_name": t})).collect();
        let mut notes = summary.notes.clone();
        if st != "active" {
            notes.push(format!("procedure status is {st}, not active; not injected into active policy context"));
        }
        for sb in &summary.steps {
            if !sb.enabled {
                notes.push(format!("step {} ({}) disabled: {}", sb.step_id, sb.capability, sb.note));
            }
        }

        let report = json!({
            "procedure_version_id": pvid,
            "status": binding_status_str,
            "mapped_tools": mapped,
            "missing_capabilities": summary.missing_capabilities,
            "notes": notes,
        });

        let mut items = Vec::new();
        if include_content || (st == "active" && summary.status == memtrace_core::types::BindingStatus::Compatible) {
            let mut item = procedure_to_item(space_id, pv, Some(&binding_status_str));
            if !include_content && !summary.mapped_tools.is_empty() {
                // Active summary guidance stays compact.
                item["text"] = json!(pv.get("display_description").and_then(Value::as_str).unwrap_or(""));
            }
            items.push(item);
        }
        Ok((report, items))
    }

    pub async fn tool_feedback(&self, auth: &AuthContext, input: &Value) -> SResult<Value> {
        auth.require_scope(ScopeName::Read)?;
        let verdict = input.get("verdict").and_then(Value::as_str).unwrap_or("neutral");
        let task_run_id = input.get("task_run_id").and_then(Value::as_str).unwrap_or("");
        let pvid_list: Vec<Uuid> = input.get("procedure_version_ids").and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).filter_map(|s| Uuid::parse_str(s).ok()).collect())
            .unwrap_or_default();
        let score = input.get("outcome_score").and_then(Value::as_f64).map(|s| s.clamp(-1.0, 1.0));

        let mut accepted = 0i64;
        let mut deduplicated = 0i64;
        if pvid_list.is_empty() {
            // Pack-level feedback without procedure ids accepted once per task_run_id marker.
            if let Some(pack_id_s) = input.get("pack_id").and_then(Value::as_str) {
                if let Ok(pack_id) = Uuid::parse_str(pack_id_s) {
                    if let Some(sid) = self.find_pack_space(auth, pack_id).await? {
                        self.ensure_space_access(auth, sid, ScopeName::Read).await?;
                        self.store.run_in_tenant_tx(auth, |mut tx| {

                            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                                sqlx::query("UPDATE retrieval_traces SET trace = trace || $3::jsonb WHERE space_id=$1 AND pack_id=$2")
                                    .bind(sid).bind(pack_id).bind(json!({"last_feedback": verdict, "feedback_task_run": task_run_id}))
                                    .execute(&mut *conn).await?;
                                Ok(())
                            
    }).await;
    (tx, res)
})
}).await?;
                        accepted += 1;
                    }
                }
            }
            return Ok(json!({"accepted": accepted, "deduplicated": deduplicated}));
        }

        for pvid in pvid_list {
            let space_id = match self.store.run_in_tenant_tx(auth, |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    sqlx::query_scalar::<_, Uuid>("SELECT space_id FROM procedure_versions WHERE procedure_version_id=$1 LIMIT 1")
                        .bind(pvid).fetch_optional(&mut *conn).await.map_err(StoreError::from)
                
    }).await;
    (tx, res)
})
}).await? {
                Some(s) => s,
                None => continue,
            };
            self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
            match self.record_procedure_feedback_in_space(auth, space_id, pvid, task_run_id, verdict, score).await {
                Ok(true) => accepted += 1,
                Ok(false) => deduplicated += 1,
                Err(e) if e.code == "MTX-ALREADY-EXISTS" => deduplicated += 1,
                Err(e) => return Err(e),
            }
        }
        Ok(json!({"accepted": accepted, "deduplicated": deduplicated}))
    }

    async fn find_pack_space(&self, auth: &AuthContext, pack_id: Uuid) -> SResult<Option<Uuid>> {
        self.store.run_in_tenant_tx(auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                sqlx::query_scalar::<_, Uuid>("SELECT space_id FROM context_packs WHERE pack_id=$1 LIMIT 1")
                    .bind(pack_id).fetch_optional(&mut *conn).await.map_err(StoreError::from)
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn record_procedure_feedback(&self, auth: &AuthContext, pvid: Uuid, task_run: &str, verdict: &str, score: Option<f64>) -> SResult<Value> {
        let space_id = self.store.run_in_tenant_tx(auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                sqlx::query_scalar::<_, Uuid>("SELECT space_id FROM procedure_versions WHERE procedure_version_id=$1 LIMIT 1")
                    .bind(pvid).fetch_optional(&mut *conn).await.map_err(StoreError::from)
            
    }).await;
    (tx, res)
})
}).await?.ok_or_else(|| StoreError::not_found("procedure version not found"))?;
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        let inserted = self.record_procedure_feedback_in_space(auth, space_id, pvid, task_run, verdict, score).await?;
        Ok(json!({"accepted": inserted, "deduplicated": !inserted, "procedure_version_id": pvid}))
    }

    async fn record_procedure_feedback_in_space(&self, auth: &AuthContext, space_id: Uuid, pvid: Uuid, task_run: &str, verdict: &str, score: Option<f64>) -> SResult<bool> {
        let inserted = self.store.run_in_tenant_tx(auth, |mut tx| {

            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let res = sqlx::query(
                    "INSERT INTO procedure_feedback (tenant_id, space_id, feedback_id, procedure_version_id, task_run_id, verdict, outcome_score, created_by)
                     VALUES (memtrace_ticket_tenant(), $1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
                )
                .bind(space_id).bind(Uuid::now_v7()).bind(pvid).bind(task_run).bind(verdict).bind(score).bind(&auth.principal_id)
                .execute(&mut *conn).await?;
                Ok(res.rows_affected() > 0)
            
    }).await;
    (tx, res)
})
}).await?;
        if inserted {
            // Deterministic non-LLM stats update on procedure_versions JSONB stats.
            self.store.run_in_tenant_tx(auth, |mut tx| {

                
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                    let pv_row = sqlx::query("SELECT stats FROM procedure_versions WHERE space_id=$1 AND procedure_version_id=$2 FOR UPDATE")
                        .bind(space_id).bind(pvid).fetch_optional(&mut *conn).await?;
                    if let Some(r) = pv_row {
                        let mut stats = r.try_get::<Value, _>("stats").unwrap_or(json!({}));
                        let helpful = stats.get("helpful_root_count").and_then(Value::as_u64).unwrap_or(0);
                        let harmful = stats.get("harmful_root_count").and_then(Value::as_u64).unwrap_or(0);
                        let exposure = stats.get("exposure_count").and_then(Value::as_u64).unwrap_or(0);
                        let verified = stats.get("verified_runs").and_then(Value::as_u64).unwrap_or(0);
                        if verdict == "helpful" {
                            stats["helpful_root_count"] = json!(helpful + 1);
                            stats["verified_runs"] = json!(verified + 1);
                        } else if verdict == "harmful" || verdict == "wrong" {
                            stats["harmful_root_count"] = json!(harmful + 1);
                            stats["verified_runs"] = json!(verified + 1);
                        }
                        stats["exposure_count"] = json!(exposure + 1);
                        sqlx::query("UPDATE procedure_versions SET stats=$3 WHERE space_id=$1 AND procedure_version_id=$2")
                            .bind(space_id).bind(pvid).bind(&stats).execute(&mut *conn).await?;
                    }
                    Ok(())
                
    }).await;
    (tx, res)
})
}).await?;
        }
        Ok(inserted)
    }

    /// Promote or transition a procedure version status with activation governance.
    pub async fn set_procedure_status(&self, auth: &AuthContext, space_id: Uuid, pvid: Uuid, target_status: &str, activation: Option<Value>) -> SResult<Value> {
        if target_status == "active" {
            auth.require_scope(ScopeName::Policy)?;
        }
        self.ensure_space_access(auth, space_id, ScopeName::Read).await?;
        let target_s = target_status.to_string();
        let target_u = Uuid::new_v4();
        let _ = target_u;
        let pid_for_act = auth.principal_id.clone();
        self.store.run_in_tenant_tx(auth, |mut tx| {

            let ts_c = target_s.clone();
            let act_c = activation.clone();
            let pid_for_act_c = pid_for_act.clone();
            
Box::pin(async move {
    let res = (async {
        let conn: &mut sqlx::PgConnection = &mut tx;

                let row = sqlx::query("SELECT procedure_id, risk_tier, origin_trust_tier, status FROM procedure_versions WHERE space_id=$1 AND procedure_version_id=$2 FOR UPDATE")
                    .bind(space_id).bind(pvid).fetch_optional(&mut *conn).await?
                    .ok_or_else(|| StoreError::not_found("procedure version not found"))?;
                let proc_id: Uuid = row.try_get("procedure_id")?;
                let risk: String = row.try_get("risk_tier")?;
                let trust: String = row.try_get("origin_trust_tier")?;
                if ts_c == "active" {
                    let act = act_c.clone().unwrap_or(json!({}));
                    let mode = act.get("mode").and_then(Value::as_str).unwrap_or("");
                    let rr = act.get("explicit_risk_review").and_then(Value::as_bool).unwrap_or(false);
                    if risk == "state_changing" && !matches!(mode, "user_approval" | "verified_canary") {
                        return Err(StoreError::business("MTX-PROC-RISK-MODE", "state_changing active requires user_approval or verified_canary"));
                    }
                    if matches!(risk.as_str(), "external_comm" | "privileged") && !(mode == "user_approval" && rr) {
                        return Err(StoreError::business("MTX-PROC-RISK-REVIEW", "high-risk active requires explicit risk review"));
                    }
                    if trust == "external_untrusted" && !(mode == "user_approval" && rr) {
                        return Err(StoreError::business("MTX-PROC-UNTRUSTED-ACTIVE", "untrusted source active requires explicit approval"));
                    }
                }
                let act_bind = if ts_c == "active" || act_c.as_ref().map(|v| v.is_object()).unwrap_or(false) {
                    Some(normalize_procedure_activation(
                        act_c.as_ref(), &risk, &trust, &ts_c, &pid_for_act_c,
                        &Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    ))
                } else {
                    act_c.clone()
                };
                sqlx::query("UPDATE procedure_versions SET status=$3, activation=COALESCE($4, activation) WHERE space_id=$1 AND procedure_version_id=$2")
                    .bind(space_id).bind(pvid).bind(&ts_c).bind(&act_bind).execute(&mut *conn).await?;
                if ts_c == "active" {
                    sqlx::query("UPDATE procedures SET current_version_id=$3 WHERE space_id=$1 AND procedure_id=$2")
                        .bind(space_id).bind(proc_id).bind(pvid).execute(&mut *conn).await?;
                }
                let prow = sqlx::query("SELECT name, display_description, rule, workflow FROM procedure_versions WHERE space_id=$1 AND procedure_version_id=$2")
                    .bind(space_id).bind(pvid).fetch_one(&mut *conn).await?;
                let pname: String = prow.try_get("name")?;
                let pdesc: String = prow.try_get::<Option<String>, _>("display_description")?.unwrap_or_default();
                let prule: Option<Value> = prow.try_get::<Option<Value>, _>("rule")?.filter(|v| !v.is_null());
                let pworkflow: Option<Value> = prow.try_get::<Option<Value>, _>("workflow")?.filter(|v| !v.is_null());
                let extra_txt = prule.or(pworkflow).map(|v| v.to_string()).unwrap_or_default();
                let idx_body = crate::search_text::to_index_terms(&format!("{pname} {pdesc} {extra_txt}"));
                sqlx::query(
                    "INSERT INTO search_documents (tenant_id, space_id, item_kind, item_id, body)
                     VALUES (memtrace_ticket_tenant(), $1, 'procedure_version', $2, $3)
                     ON CONFLICT (tenant_id, space_id, item_kind, item_id) DO UPDATE SET body=EXCLUDED.body, updated_at=clock_timestamp()",
                )
                .bind(space_id).bind(pvid).bind(&idx_body).execute(&mut *conn).await?;
                let space_uuid = Uuid::parse_str(&space_id.to_string()).unwrap();
                Ok(json!({"procedure_version_id": pvid, "status": ts_c, "space_id": space_uuid}))
            
    }).await;
    (tx, res)
})
}).await
    }

    pub async fn ensure_policy_write(&self, auth: &AuthContext, space_id: Uuid) -> SResult<()> {
        self.ensure_space_access(auth, space_id, ScopeName::Policy).await
    }

    pub fn parse_trust(s: &str) -> TrustTier {
        s.parse().unwrap_or(TrustTier::TrustedFirstParty)
    }

    pub async fn commit_audit_proc(&self, conn: &mut PgConnection, space_id: Uuid, branch_id: Uuid, pvid: Uuid, note: &str, auth: &AuthContext) -> SResult<()> {
        commit_batch(&mut *conn, space_id, branch_id, &auth.principal_id, &auth.agent_id, note, &pvid.to_string(), None, "procedure.event", &json!({"procedure_version_id": pvid}), &[]).await?;
        append_audit(&mut *conn, "procedure.update", Some(space_id), "procedure_version", &pvid.to_string(), "applied", &json!({"note": note})).await
    }

}


/// Canonicalize stored activation JSON to the `.mtrace` `activationRecord` contract (also accepting legacy approved_* keys).
pub fn normalize_procedure_activation(raw: Option<&Value>, risk_tier: &str, origin_trust_tier: &str, status: &str, fallback_actor: &str, fallback_time: &str) -> Value {
    let obj = raw.and_then(Value::as_object);
    let allowed_modes = ["user_approval", "policy_auto_readonly", "verified_canary", "imported_pinned", "system_seed"];
    let raw_mode = obj.and_then(|m| m.get("mode")).and_then(Value::as_str).unwrap_or("");
    let mode_in = if allowed_modes.contains(&raw_mode) { raw_mode } else { "user_approval" };

    let strict_user_only = status == "active" && (matches!(risk_tier, "external_comm" | "privileged") || origin_trust_tier == "external_untrusted");
    let state_changing_active = status == "active" && risk_tier == "state_changing";
    let final_mode = if strict_user_only {
        "user_approval"
    } else if state_changing_active {
        if matches!(mode_in, "user_approval" | "verified_canary") { mode_in } else { "user_approval" }
    } else {
        mode_in
    };

    let rr_in = obj.and_then(|m| m.get("explicit_risk_review")).and_then(Value::as_bool).unwrap_or(false);
    let rr_out = strict_user_only || rr_in;

    let cand_actor = obj
        .and_then(|m| m.get("activated_by").or_else(|| m.get("approved_by")))
        .and_then(Value::as_str)
        .unwrap_or("");
    let actor = if memtrace_core::types::is_valid_principal_ref(cand_actor) {
        cand_actor.to_string()
    } else if memtrace_core::types::is_valid_principal_ref(fallback_actor) {
        fallback_actor.to_string()
    } else {
        "system:worker".to_string()
    };

    let cand_at = obj
        .and_then(|m| m.get("activated_at").or_else(|| m.get("approved_at")))
        .and_then(Value::as_str)
        .unwrap_or("");
    let at_out = chrono::DateTime::parse_from_rfc3339(cand_at)
        .map(|d| d.with_timezone(&Utc).to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(fallback_time).map(|d| d.with_timezone(&Utc).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)))
        .unwrap_or_else(|_| Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));

    let pv_raw = obj.and_then(|m| m.get("policy_version")).and_then(Value::as_str).unwrap_or("").trim();
    let policy_version = if pv_raw.is_empty() {
        "1".to_string()
    } else {
        pv_raw.chars().take(64).collect::<String>()
    };

    json!({
        "mode": final_mode,
        "activated_by": actor,
        "activated_at": at_out,
        "policy_version": policy_version,
        "explicit_risk_review": rr_out,
    })
}

#[cfg(test)]
mod activation_canonical_tests {
    use super::*;

    #[test]
    fn legacy_approval_keys_normalized_to_activation_record_shape() {
        let legacy = json!({"mode":"user_approval","approved_by":"local:owner","approved_at":"2026-11-16T10:00:00Z","explicit_risk_review":true});
        let n = normalize_procedure_activation(Some(&legacy), "readonly", "trusted_first_party", "active", "agent:beta", "2026-11-17T00:00:00Z");
        assert_eq!(n["mode"], "user_approval");
        assert_eq!(n["activated_by"], "local:owner");
        assert!(n.get("approved_by").is_none() && n.get("approved_at").is_none());
        assert_eq!(n["policy_version"], "1");
        assert_eq!(n["explicit_risk_review"], true);
        assert!(chrono::DateTime::parse_from_rfc3339(n["activated_at"].as_str().unwrap()).is_ok());

        let missing_mode = normalize_procedure_activation(None, "privileged", "external_untrusted", "active", "agent:beta", "2026-11-17T00:00:00Z");
        assert_eq!(missing_mode["mode"], "user_approval");
        assert_eq!(missing_mode["explicit_risk_review"], true);
        assert_eq!(missing_mode["activated_by"], "agent:beta");

        let bad_actor = json!({"mode":"weird-mode","activated_by":"1bad actor!!","policy_version":"x".repeat(80)});
        let n2 = normalize_procedure_activation(Some(&bad_actor), "readonly", "trusted", "active", "local:owner", "2026-11-17T00:00:00Z");
        assert!(memtrace_core::types::is_valid_principal_ref(n2["activated_by"].as_str().unwrap()));
        assert_eq!(n2["policy_version"].as_str().unwrap().chars().count(), 64);
    }
}
