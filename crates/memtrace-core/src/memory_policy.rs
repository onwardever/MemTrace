use chrono::{DateTime, Utc};
use serde_json::Value;

pub const SENSITIVITY_LEVELS: [&str; 4] = ["public", "internal", "confidential", "pii"];

/// Sensitivity rank for clearance comparisons. Legacy `none`/unknown values map to 0 (public).
pub fn sensitivity_rank_str(s: &str) -> i32 {
    match s {
        "pii" => 3,
        "confidential" => 2,
        "internal" => 1,
        _ => 0,
    }
}

pub fn stricter_rank(a: Option<i32>, b: Option<i32>) -> Option<i32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

pub fn max_sensitivity_rank_from_input(input: &Value) -> Result<Option<i32>, String> {
    match input.get("max_sensitivity").and_then(Value::as_str) {
        Some(s) => match s {
            "public" => Ok(Some(0)),
            "internal" => Ok(Some(1)),
            "confidential" => Ok(Some(2)),
            "pii" => Ok(Some(3)),
            other => Err(format!("invalid max_sensitivity '{other}' (expected public/internal/confidential/pii)")),
        },
        None => Ok(None),
    }
}

pub fn remember_sensitivity_and_retention(input: &Value) -> Result<(String, Option<DateTime<Utc>>), String> {
    let sensitivity = match input.get("sensitivity") {
        None | Some(Value::Null) => "internal".to_string(),
        Some(Value::String(s)) if SENSITIVITY_LEVELS.contains(&s.as_str()) => s.clone(),
        Some(other) => return Err(format!("invalid sensitivity value: {other}")),
    };
    let retention_until = match input.get("retention_until") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => {
            let dt = DateTime::parse_from_rfc3339(s.trim())
                .map_err(|e| format!("invalid retention_until RFC3339 timestamp '{s}': {e}"))?;
            Some(dt.with_timezone(&Utc))
        }
        Some(Value::String(_)) => None,
        Some(other) => return Err(format!("retention_until must be RFC3339 string or null, got {other}")),
    };
    Ok((sensitivity, retention_until))
}

/// Gentle access reinforcement: bounded multiplicative boost in [1.0, 1.06] applied only to items
/// actually returned to callers. Never penalizes unused/old memories (decays back to 1.0 baseline),
/// grows logarithmically with selection count (max +6%), half-life 14 days.
/// Relevance (RRF/BM25/dense) remains dominant: candidates separated by >6% score never swap from this alone.
pub fn access_multiplier(access_count: i64, secs_since_last_selected: Option<f64>) -> f64 {
    if access_count <= 0 {
        return 1.0;
    }
    let base = (0.02 * (1.0 + access_count as f64).ln()).min(0.06);
    let decay = match secs_since_last_selected {
        Some(s) if s.is_finite() && s > 0.0 => 0.5_f64.powf(s / (14.0 * 86_400.0)),
        _ => 1.0,
    };
    (1.0 + base * decay).clamp(1.0, 1.06)
}

pub fn validate_entity_merge_pair(source_entity_id: &str, target_entity_id: &str) -> Result<(), String> {
    if source_entity_id == target_entity_id {
        return Err("cannot merge an entity into itself".to_string());
    }
    Ok(())
}

pub fn entity_hop_rank(hop: i64, position: i64) -> i64 {
    hop * 50 + position.max(0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntitySummary {
    pub entity_id: String,
    pub normalized_name: String,
    pub aliases: Vec<String>,
    pub keys: Vec<(String, String)>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntityMergeCandidate {
    pub source_entity_id: String,
    pub target_entity_id: String,
    pub basis: String,
    pub detail: String,
}

/// Deterministic, high-precision merge *candidate* finder (never auto-merges).
/// Signals: shared normalized entity key (strongest), or exact normalized name/alias equality.
/// Oldest `created_at` entity is proposed as surviving target; already merged/proposed sources excluded.
pub fn find_entity_merge_candidates(
    entities: &[EntitySummary],
    excluded_sources: &std::collections::HashSet<String>,
    limit: usize,
) -> Vec<EntityMergeCandidate> {
    let mut pair_map: std::collections::BTreeMap<(String, String), (String, String)> = std::collections::BTreeMap::new();
    let mut by_key: std::collections::HashMap<(String, String), Vec<usize>> = std::collections::HashMap::new();
    for (i, e) in entities.iter().enumerate() {
        for (kt, kv) in &e.keys {
            if kv.trim().len() < 2 {
                continue;
            }
            by_key.entry((kt.clone(), kv.trim().to_lowercase())).or_default().push(i);
        }
    }
    let mut key_groups: Vec<_> = by_key.into_iter().collect();
    key_groups.sort_by(|a, b| a.0.cmp(&b.0));
    for ((kt, _), mut idxs) in key_groups {
        idxs.sort_unstable();
        idxs.dedup();
        for ii in 0..idxs.len().min(50) {
            for jj in (ii + 1)..idxs.len().min(50) {
                let (a, b) = (entities[idxs[ii]].entity_id.clone(), entities[idxs[jj]].entity_id.clone());
                let pair = if a < b { (a, b) } else { (b, a) };
                pair_map.entry(pair).or_insert(("shared_entity_key".into(), kt.clone()));
            }
        }
    }

    let mut by_name: std::collections::HashMap<String, Vec<usize>> = std::collections::HashMap::new();
    for (i, e) in entities.iter().enumerate() {
        let mut names: Vec<String> = Vec::new();
        if e.normalized_name.trim().chars().count() >= 2 {
            names.push(e.normalized_name.trim().to_lowercase());
        }
        for a in &e.aliases {
            if a.trim().chars().count() >= 2 {
                names.push(a.trim().to_lowercase());
            }
        }
        names.sort();
        names.dedup();
        for n in names {
            by_name.entry(n).or_default().push(i);
        }
    }
    let mut name_groups: Vec<_> = by_name.into_iter().collect();
    name_groups.sort_by(|a, b| a.0.cmp(&b.0));
    for (nm, mut idxs) in name_groups {
        idxs.sort_unstable();
        idxs.dedup();
        for ii in 0..idxs.len().min(50) {
            for jj in (ii + 1)..idxs.len().min(50) {
                let (a, b) = (entities[idxs[ii]].entity_id.clone(), entities[idxs[jj]].entity_id.clone());
                let pair = if a < b { (a, b) } else { (b, a) };
                pair_map.entry(pair).or_insert(("exact_alias_name".into(), nm.clone()));
            }
        }
    }

    let by_id: std::collections::HashMap<&str, &EntitySummary> = entities.iter().map(|e| (e.entity_id.as_str(), e)).collect();
    let mut out = Vec::new();
    for ((a, b), (basis, detail)) in pair_map {
        let ea = by_id.get(a.as_str());
        let eb = by_id.get(b.as_str());
        let (Some(ea), Some(eb)) = (ea, eb) else { continue };
        let (src, tgt) = if ea.created_at.as_str() > eb.created_at.as_str() {
            (a, b)
        } else if ea.created_at.as_str() < eb.created_at.as_str() {
            (b, a)
        } else if a > b {
            (a, b)
        } else {
            (b, a)
        };
        if excluded_sources.contains(&src) {
            continue;
        }
        out.push(EntityMergeCandidate { source_entity_id: src, target_entity_id: tgt, basis, detail });
        if out.len() >= limit.max(1) {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sensitivity_ranks_and_stricter_clearance() {
        assert_eq!(sensitivity_rank_str("none"), 0);
        assert_eq!(sensitivity_rank_str("public"), 0);
        assert_eq!(sensitivity_rank_str("internal"), 1);
        assert_eq!(sensitivity_rank_str("confidential"), 2);
        assert_eq!(sensitivity_rank_str("pii"), 3);
        assert_eq!(stricter_rank(Some(3), Some(1)), Some(1));
        assert_eq!(stricter_rank(Some(2), None), Some(2));
        assert_eq!(stricter_rank(None, None), None);
        assert_eq!(max_sensitivity_rank_from_input(&json!({"max_sensitivity": "pii"})).unwrap(), Some(3));
        assert!(max_sensitivity_rank_from_input(&json!({"max_sensitivity": "bogus"})).is_err());
    }

    #[test]
    fn retention_and_sensitivity_parse_validates_input() {
        let (s, r) = remember_sensitivity_and_retention(&json!({})).unwrap();
        assert_eq!(s, "internal");
        assert!(r.is_none());
        let (s2, r2) = remember_sensitivity_and_retention(&json!({"sensitivity": "pii", "retention_until": "2026-01-01T00:00:00Z"})).unwrap();
        assert_eq!(s2, "pii");
        assert_eq!(r2.unwrap().to_rfc3339(), "2026-01-01T00:00:00+00:00");
        assert!(remember_sensitivity_and_retention(&json!({"sensitivity": "top_secret"})).is_err());
        assert!(remember_sensitivity_and_retention(&json!({"retention_until": "not-a-time"})).is_err());
        let (s3, r3) = remember_sensitivity_and_retention(&json!({"retention_until": null})).unwrap();
        assert_eq!(s3, "internal");
        assert!(r3.is_none());
    }

    #[test]
    fn access_multiplier_is_bounded_non_penalizing_and_decays() {
        assert_eq!(access_multiplier(0, None), 1.0);
        let m1 = access_multiplier(1, Some(0.0));
        let m5 = access_multiplier(5, Some(0.0));
        let m100 = access_multiplier(100, Some(0.0));
        assert!(m1 > 1.0 && m1 < m5 && m5 < m100);
        assert!(m100 <= 1.06 + 1e-12);
        let old = access_multiplier(20, Some(365.0 * 86_400.0));
        assert!(old > 1.0 && old < 1.001, "long-unused decays close to baseline 1.0 without penalty, got {old}");
    }

    #[test]
    fn entity_merge_candidates_deterministic_and_excludes_pending() {
        let list = vec![
            EntitySummary { entity_id: "e-old".into(), normalized_name: "linxingqiao".into(), aliases: vec!["阿桥".into()], keys: vec![("email".into(), "L@x.com".into())], created_at: "2026-01-01".into() },
            EntitySummary { entity_id: "e-new".into(), normalized_name: "阿桥".into(), aliases: vec!["阿桥".into()], keys: vec![("email".into(), "l@x.com".into())], created_at: "2026-06-01".into() },
            EntitySummary { entity_id: "e-other".into(), normalized_name: "张三".into(), aliases: vec![], keys: vec![], created_at: "2026-06-01".into() },
        ];
        let mut ex = std::collections::HashSet::new();
        let c = find_entity_merge_candidates(&list, &ex, 10);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].source_entity_id, "e-new");
        assert_eq!(c[0].target_entity_id, "e-old");
        assert_eq!(c[0].basis, "shared_entity_key");
        ex.insert("e-new".to_string());
        assert!(find_entity_merge_candidates(&list, &ex, 10).is_empty());
    }
}
