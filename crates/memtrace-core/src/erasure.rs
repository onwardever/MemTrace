//! Pure helpers for lineage-aware erasure and memory-control maintenance.
//! Database transactions in Server (PostgreSQL) and Personal (SQLite) call these helpers
//! so profile page sanitization and stale-proposal matching follow one identical rule.

use std::collections::{HashSet, HashSet as StringSet};

use serde_json::{json, Value};

/// Rebuild a profile page's derived fact lists by keeping ONLY strings backed by currently
/// surviving, visible facts (`(display_text, is_inferred)`).
/// Strings not produced by any surviving fact (e.g. from erased or retracted evidence) are dropped.
pub fn recompute_profile_content(existing: &Value, surviving_facts: &[(String, bool)]) -> Value {
    let explicit_pool: StringSet<&str> = surviving_facts.iter().filter(|(_, inferred)| !*inferred).map(|(t, _)| t.as_str()).collect();
    let implicit_pool: StringSet<&str> = surviving_facts.iter().filter(|(_, inferred)| *inferred).map(|(t, _)| t.as_str()).collect();

    let filter_arr = |key: &str, pool: &StringSet<&str>| -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for s in existing.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            if pool.contains(s) && seen.insert(s.to_string()) {
                out.push(s.to_string());
                if out.len() >= 80 {
                    break;
                }
            }
        }
        out
    };

    let ef = filter_arr("explicit_facts", &explicit_pool);
    let it = filter_arr("implicit_traits", &implicit_pool);

    let mut obj = existing.as_object().cloned().unwrap_or_default();
    obj.insert("explicit_facts".to_string(), json!(ef));
    obj.insert("implicit_traits".to_string(), json!(it));
    Value::Object(obj)
}

pub fn profile_content_is_empty(content: &Value) -> bool {
    let ef = content.get("explicit_facts").and_then(Value::as_array).map(|a| a.is_empty()).unwrap_or(true);
    let it = content.get("implicit_traits").and_then(Value::as_array).map(|a| a.is_empty()).unwrap_or(true);
    ef && it
}

/// True when a proposal payload references any of `target_ids` either in one of `array_keys`
/// (arrays of id strings) or one of `scalar_keys` (single id strings).
pub fn payload_references_any(
    payload: &Value,
    array_keys: &[&str],
    scalar_keys: &[&str],
    target_ids: &HashSet<String>,
) -> bool {
    if target_ids.is_empty() {
        return false;
    }
    for k in array_keys {
        if let Some(arr) = payload.get(*k).and_then(Value::as_array) {
            if arr.iter().filter_map(Value::as_str).any(|s| target_ids.contains(s)) {
                return true;
            }
        }
    }
    for k in scalar_keys {
        if let Some(s) = payload.get(*k).and_then(Value::as_str) {
            if target_ids.contains(s) {
                return true;
            }
        }
    }
    false
}


/// Import-time procedure status policy (cross-instance .mtrace import).
/// ADR-005 forbids auto-activating imported skills (`active` etc. land as `candidate`),
/// but negative lifecycle states must NEVER be washed into activatable `candidate`:
/// `rejected`/`quarantined`/`deprecated` are preserved, and any skill whose declared episode
/// lineage contains erased or missing source episodes on the target is forced to `quarantined`.
pub fn imported_procedure_status(src_status: &str, lineage_has_erased_or_missing_source: bool) -> &'static str {
    let base = match src_status {
        "rejected" => "rejected",
        "quarantined" => "quarantined",
        "deprecated" => "deprecated",
        _ => "candidate",
    };
    if base == "candidate" && lineage_has_erased_or_missing_source {
        return "quarantined";
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_recompute_drops_erased_and_keeps_only_surviving_strings() {
        let existing = json!({
            "explicit_facts": ["用户喜欢咖啡", "用户住北京", "用户喜欢咖啡"],
            "implicit_traits": ["偏好安静环境", "喜欢重辣"],
            "subject_note_meta": 3,
        });
        let surviving = vec![
            ("用户喜欢咖啡".to_string(), false),
            ("偏好安静环境".to_string(), true),
            ("用户不住北京了".to_string(), false),
        ];
        let out = recompute_profile_content(&existing, &surviving);
        assert_eq!(out["explicit_facts"], json!(["用户喜欢咖啡"]));
        assert_eq!(out["implicit_traits"], json!(["偏好安静环境"]));
        assert_eq!(out["subject_note_meta"], json!(3));
        assert!(!profile_content_is_empty(&out));
    }

    #[test]
    fn profile_recompute_all_erased_becomes_empty() {
        let existing = json!({"explicit_facts": ["秘密A"], "implicit_traits": ["秘密B"]});
        let out = recompute_profile_content(&existing, &[]);
        assert!(profile_content_is_empty(&out));
    }

    #[test]
    fn import_status_never_washes_negative_states_and_quarantines_erased_lineage() {
        assert_eq!(imported_procedure_status("active", false), "candidate");
        assert_eq!(imported_procedure_status("shadow", false), "candidate");
        assert_eq!(imported_procedure_status("candidate", false), "candidate");
        assert_eq!(imported_procedure_status("quarantined", false), "quarantined");
        assert_eq!(imported_procedure_status("rejected", false), "rejected");
        assert_eq!(imported_procedure_status("deprecated", false), "deprecated");
        assert_eq!(imported_procedure_status("active", true), "quarantined");
        assert_eq!(imported_procedure_status("candidate", true), "quarantined");
    }

    #[test]
    fn payload_reference_matching_handles_arrays_scalars_and_empty_targets() {
        let p = json!({"evidence_revision_ids": ["r1", "r2"], "episode_id": "e9"});
        let mut t = HashSet::new();
        assert!(!payload_references_any(&p, &["evidence_revision_ids"], &["episode_id"], &t));
        t.insert("e9".to_string());
        assert!(payload_references_any(&p, &["evidence_revision_ids"], &["episode_id"], &t));
        let mut t2 = HashSet::new();
        t2.insert("r2".to_string());
        assert!(payload_references_any(&p, &["evidence_revision_ids"], &["episode_id"], &t2));
        let p_bad = json!({"evidence_revision_ids": "not-an-array"});
        assert!(!payload_references_any(&p_bad, &["evidence_revision_ids"], &[], &t2));
    }
}
