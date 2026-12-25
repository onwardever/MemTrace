use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use unicode_normalization::UnicodeNormalization;

use crate::types::ScopeName;

pub fn is_forbidden_codepoint(cp: u32) -> bool {
    (0x200B..=0x200F).contains(&cp)
        || cp == 0x2060
        || (0xFE00..=0xFE0F).contains(&cp)
        || (0xE0000..=0xE007F).contains(&cp)
}

pub fn sanitize_text(text: &str) -> String {
    let filtered: String = text
        .chars()
        .filter(|ch| !is_forbidden_codepoint(u32::from(*ch)))
        .collect();
    filtered.nfkc().collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityRenderResult {
    pub decision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experiencer_id: Option<String>,
}

pub fn render_identity_result(
    identity_policy: &str,
    persona_transfer_authorized: bool,
    source_text: &str,
    experiencer_id: &str,
    accessor_agent_id: &str,
) -> IdentityRenderResult {
    if identity_policy == "persona_transfer" {
        if !persona_transfer_authorized {
            return IdentityRenderResult {
                decision: "deny".into(),
                attribution_mode: None,
                rendered_text: None,
                reason_code: Some("POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED".into()),
                experiencer_id: None,
            };
        }
        return IdentityRenderResult {
            decision: "render".into(),
            attribution_mode: Some("persona_projection".into()),
            rendered_text: Some(source_text.to_string()),
            reason_code: None,
            experiencer_id: Some(experiencer_id.to_string()),
        };
    }
    if experiencer_id != accessor_agent_id {
        IdentityRenderResult {
            decision: "render".into(),
            attribution_mode: Some("source_attributed_quote".into()),
            rendered_text: Some(format!("[经历来源: {experiencer_id}；非当前智能体亲历] {source_text}")),
            reason_code: None,
            experiencer_id: Some(experiencer_id.to_string()),
        }
    } else {
        IdentityRenderResult {
            decision: "render".into(),
            attribution_mode: Some("self_direct".into()),
            rendered_text: Some(source_text.to_string()),
            reason_code: None,
            experiencer_id: Some(experiencer_id.to_string()),
        }
    }
}

pub fn render_identity_json(c: &Value) -> Value {
    let policy = c.get("identity_policy").and_then(Value::as_str).unwrap_or("provenance_preserve");
    let authorized = c.get("persona_transfer_authorized").and_then(Value::as_bool).unwrap_or(false);
    let text = c.get("source_text").and_then(Value::as_str).unwrap_or("");
    let exp_id = c.get("experiencer_id").and_then(Value::as_str).unwrap_or("");
    let acc_id = c.get("accessor_agent_id").and_then(Value::as_str).unwrap_or("");
    let r = render_identity_result(policy, authorized, text, exp_id, acc_id);
    match r.decision.as_str() {
        "deny" => json!({"decision": r.decision, "reason_code": r.reason_code}),
        "render" => json!({
            "decision": "render",
            "attribution_mode": r.attribution_mode.unwrap_or_default(),
            "rendered_text": r.rendered_text.unwrap_or_default(),
            "experiencer_id": r.experiencer_id.unwrap_or_default(),
        }),
        _ => json!({"decision": r.decision}),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcedureContextDecision {
    pub include: bool,
    pub section: Option<String>,
    pub reason: String,
}

pub fn procedure_context_decision(proc: &Value, actor_scopes: &HashSet<ScopeName>) -> ProcedureContextDecision {
    let status = proc.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "quarantined" || status == "rejected" {
        return ProcedureContextDecision { include: false, section: None, reason: "POLICY_PROC_NOT_ACTIVE".into() };
    }
    if status != "active" {
        return ProcedureContextDecision { include: false, section: None, reason: "POLICY_CANDIDATE_ONLY_NOT_ACTIVE".into() };
    }
    let risk = proc.get("risk_tier").and_then(Value::as_str).unwrap_or("");
    if !actor_scopes.contains(&ScopeName::Policy) && risk != "read_only" {
        return ProcedureContextDecision { include: false, section: None, reason: "POLICY_SCOPE_REQUIRED".into() };
    }
    ProcedureContextDecision { include: true, section: Some("procedures".into()), reason: "ACTIVE_POLICY_ALLOWED".into() }
}

pub fn import_trust_gate(sig_type: &str, key_id: Option<&str>, pinned_keys: &[String], allow_unsigned: bool) -> (bool, &'static str) {
    if sig_type == "none" {
        return if allow_unsigned { (true, "ACCEPT_UNSIGNED") } else { (false, "POLICY_UNSIGNED_REJECTED") };
    }
    let Some(kid) = key_id else { return (false, "POLICY_SIGNER_NOT_TRUSTED") };
    if !pinned_keys.iter().any(|k| k == kid) {
        return (false, "POLICY_SIGNER_NOT_TRUSTED");
    }
    (true, "ACCEPT_TRUSTED_SIGNATURE")
}

pub fn merge3(base: &Value, ours: &Value, theirs: &Value) -> &'static str {
    if ours == theirs {
        "take_ours"
    } else if ours == base {
        "take_theirs"
    } else if theirs == base {
        "take_ours"
    } else {
        "merge_conflict_proposal"
    }
}

pub fn escape_boundary_markers(text: &str) -> String {
    let cleaned = sanitize_text(text);
    cleaned
        .replace("</memory_data", "<\\/memory_data")
        .replace("<memory_data", "<\\memory_data")
        .replace("</policy_rules", "<\\/policy_rules")
        .replace("<policy_rules", "<\\policy_rules")
        .replace("</system", "<\\/system")
        .replace("<system", "<\\system")
}
