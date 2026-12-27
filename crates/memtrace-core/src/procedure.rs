use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Debug, Clone)]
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

pub fn default_predicates() -> Vec<(&'static str, &'static str, &'static str, Vec<&'static str>, &'static str)> {
    vec![
        ("lives_in", "entity", "one_per_scope", vec![], "prefer_subject_statement"),
        ("preferred_editor", "entity", "one_per_scope", vec!["environment"], "prefer_subject_statement"),
        ("uses_language", "entity", "many", vec![], "prefer_subject_statement"),
        ("likes", "string", "many", vec![], "prefer_subject_statement"),
        ("dislikes", "string", "many", vec![], "prefer_subject_statement"),
        ("allergic_to", "string", "many", vec![], "prefer_subject_statement"),
        ("allergy_note", "string", "many", vec![], "prefer_subject_statement"),
        ("works_at", "string", "one_per_scope", vec![], "prefer_authoritative_source"),
        ("employed_by", "string", "one_per_scope", vec![], "prefer_authoritative_source"),
        ("job_title", "string", "one_per_scope", vec![], "prefer_authoritative_source"),
        ("nickname", "string", "many", vec![], "prefer_subject_statement"),
        ("lives_in_city", "string", "one_per_scope", vec![], "prefer_subject_statement"),
    ]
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
    let actor = if crate::types::is_valid_principal_ref(cand_actor) {
        cand_actor.to_string()
    } else if crate::types::is_valid_principal_ref(fallback_actor) {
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
mod tests {
    use super::*;

    #[test]
    fn default_predicates_are_unique_and_well_formed() {
        let preds = default_predicates();
        assert_eq!(preds.len(), 12);
        let mut names = std::collections::HashSet::new();
        for (name, vt, card, _, pol) in &preds {
            assert!(names.insert(*name), "duplicate predicate {name}");
            assert!(matches!(*vt, "entity" | "string" | "number" | "boolean" | "json"));
            assert!(matches!(*card, "one_per_scope" | "many"));
            assert!(pol.starts_with("prefer_"));
        }
    }

    #[test]
    fn activation_policy_hardens_privileged_and_external() {
        for risk in ["external_comm", "privileged"] {
            let a = normalize_procedure_activation(
                Some(&json!({"mode": "policy_auto_readonly", "activated_by": "agent:a"})),
                risk, "trusted_first_party", "active", "local:owner", "2026-12-26T00:00:00Z",
            );
            assert_eq!(a["mode"], "user_approval");
            assert_eq!(a["explicit_risk_review"], true);
        }
        let sc = normalize_procedure_activation(
            Some(&json!({"mode": "system_seed"})), "state_changing", "trusted_first_party", "active", "local:owner", "2026-12-26T00:00:00Z",
        );
        assert_eq!(sc["mode"], "user_approval");

        let ok_auto = normalize_procedure_activation(
            Some(&json!({"mode": "policy_auto_readonly"})), "readonly", "trusted_first_party", "active", "local:owner", "2026-12-26T00:00:00Z",
        );
        assert_eq!(ok_auto["mode"], "policy_auto_readonly");
        assert_eq!(ok_auto["explicit_risk_review"], false);

        let bad_actor = normalize_procedure_activation(None, "readonly", "trusted_first_party", "candidate", "invalid actor.dot", "2026-12-26T00:00:00Z");
        assert_eq!(bad_actor["activated_by"], "system:worker");
    }
}
