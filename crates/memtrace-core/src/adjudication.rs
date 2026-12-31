use serde_json::{json, Value};

use crate::hash::sha_tag;

pub const CONFLICT_POLICY_VERSION: &str = "memtrace-conflict-policy-v1";

pub fn canonicalize_value(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for k in keys {
                out.insert(k.clone(), canonicalize_value(&map[k]));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_value).collect()),
        other => other.clone(),
    }
}

pub fn canonical_hash(v: &Value) -> String {
    let c = canonicalize_value(v);
    sha_tag(&serde_json::to_vec(&c).unwrap_or_default())
}

/// Deterministic hash of the adjudication input state of a conflict set.
/// Read via `memtrace_conflict` list/get (`input_state_hash`), pass back as `expected_input_state_hash`
/// on `resolve` for TOKI-style compare-and-swap against concurrent membership/status drift.
pub fn conflict_input_state_hash(
    space_id: &str,
    conflict_id: &str,
    status: &str,
    members: &[(String, String, String)],
) -> String {
    let mut sorted = members.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mjson: Vec<Value> = sorted.iter().map(|(rid, stance, aid)| json!({
        "revision_id": rid,
        "stance": stance,
        "assertion_id": aid,
    })).collect();
    canonical_hash(&json!({
        "kind": "conflict_input_state",
        "space_id": space_id,
        "conflict_id": conflict_id,
        "status": status,
        "members": mjson,
        "policy_version": CONFLICT_POLICY_VERSION,
    }))
}

/// Canonical hash of the resolution decision request (idempotency-key payload binding).
pub fn resolution_request_hash(
    space_id: &str,
    conflict_id: &str,
    resolution: &str,
    chosen_revision_id: Option<&str>,
    edited_content: Option<&str>,
) -> String {
    canonical_hash(&json!({
        "kind": "conflict_resolution_request",
        "space_id": space_id,
        "conflict_id": conflict_id,
        "resolution": resolution,
        "chosen_revision_id": chosen_revision_id.filter(|s| !s.is_empty()),
        "edited_content": edited_content,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_hash_ignores_key_order_and_is_stable() {
        let a: Value = serde_json::from_str(r#"{"b":2,"a":{"z":1,"y":[{"n":2,"m":1}]}}"#).unwrap();
        let b = json!({"a": {"y": [{"m": 1, "n": 2}], "z": 1}, "b": 2});
        assert_eq!(canonical_hash(&a), canonical_hash(&b));
        assert_ne!(canonical_hash(&json!({"a": 1})), canonical_hash(&json!({"a": 2})));
    }

    #[test]
    fn conflict_input_state_hash_order_independent_and_status_sensitive() {
        let m1 = vec![
            ("r2".into(), "incumbent_value".into(), "a2".into()),
            ("r1".into(), "proposed_value".into(), "a1".into()),
        ];
        let m2 = vec![
            ("r1".into(), "proposed_value".into(), "a1".into()),
            ("r2".into(), "incumbent_value".into(), "a2".into()),
        ];
        assert_eq!(conflict_input_state_hash("s", "c", "open", &m1), conflict_input_state_hash("s", "c", "open", &m2));
        assert_ne!(conflict_input_state_hash("s", "c", "open", &m1), conflict_input_state_hash("s", "c", "resolved", &m1));
    }

    #[test]
    fn resolution_request_hash_binds_decision_payload() {
        let h1 = resolution_request_hash("s", "c", "accept_a", Some("r1"), None);
        assert_eq!(h1, resolution_request_hash("s", "c", "accept_a", Some("r1"), None));
        assert_ne!(h1, resolution_request_hash("s", "c", "accept_b", Some("r1"), None));
        assert_eq!(
            resolution_request_hash("s", "c", "accept_a", None, None),
            resolution_request_hash("s", "c", "accept_a", Some(""), None)
        );
    }
}
