use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

use crate::error::CoreError;
use crate::types::AssertionStatus;

pub fn parse_dt(s: &str) -> Result<DateTime<Utc>, CoreError> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| CoreError::InvalidInput(format!("invalid RFC3339 timestamp '{s}': {e}")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HalfOpenInterval {
    pub from: DateTime<Utc>,
    pub to: Option<DateTime<Utc>>,
}

impl HalfOpenInterval {
    pub fn new(from: DateTime<Utc>, to: Option<DateTime<Utc>>) -> Result<Self, CoreError> {
        let iv = Self { from, to };
        if iv.is_valid() {
            Ok(iv)
        } else {
            Err(CoreError::InvalidInput("interval to must be strictly greater than from".into()))
        }
    }

    pub fn is_valid(&self) -> bool {
        self.to.map(|t| t > self.from).unwrap_or(true)
    }

    pub fn contains(&self, t: DateTime<Utc>) -> bool {
        self.from <= t && self.to.map(|end| t < end).unwrap_or(true)
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        self.to.map(|at| other.from < at).unwrap_or(true)
            && other.to.map(|bt| self.from < bt).unwrap_or(true)
    }
}

pub type IntervalSpec = HalfOpenInterval;

impl IntervalSpec {
    pub fn from_json(v: &Value) -> Result<Self, CoreError> {
        let obj = v.as_object().ok_or_else(|| CoreError::InvalidInput("interval must be object".into()))?;
        let from_str = obj
            .get("from")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::InvalidInput("interval.from missing".into()))?;
        let to = match obj.get("to") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(parse_dt(s)?),
            _ => return Err(CoreError::InvalidInput("interval.to must be timestamp or null".into())),
        };
        Self::new(parse_dt(from_str)?, to)
    }

    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "from": self.from.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "to": self.to.map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        })
    }
}

/// Reference model of branch_history closed-interval segments used by .mtrace
/// and proptest reference comparisons. Mirrors SQL memtrace_visible_assertions.
#[allow(clippy::too_many_arguments)]
pub fn query_wire_visible_revs(
    branches: &[Value],
    history: &[Value],
    revisions: &[Value],
    branch_id: &str,
    local_seq: i64,
    valid_at: &str,
    predicate_filter: Option<&str>,
    include_disputed: bool,
) -> Result<Vec<String>, CoreError> {
    let bmap: HashMap<&str, &Value> = branches
        .iter()
        .filter_map(|b| b.get("branch_id").and_then(Value::as_str).map(|id| (id, b)))
        .collect();
    let rmap: HashMap<&str, &Value> = revisions
        .iter()
        .filter_map(|r| r.get("revision_id").and_then(Value::as_str).map(|id| (id, r)))
        .collect();

    fn lineage(
        bid: &str,
        bmap: &HashMap<&str, &Value>,
        depth_guard: usize,
    ) -> Vec<(String, Option<i64>, usize)> {
        let mut out = vec![(bid.to_string(), None, 0)];
        if depth_guard > 16 {
            return out;
        }
        if let Some(b) = bmap.get(bid) {
            if let Some(pb) = b.get("parent_branch_id").and_then(Value::as_str) {
                let fork_seq = b.get("fork_parent_local_seq").and_then(Value::as_i64);
                for (anc, anc_seq, d) in lineage(pb, bmap, depth_guard + 1) {
                    if d == 0 {
                        out.push((anc, fork_seq, 1));
                    } else {
                        out.push((anc, anc_seq, d + 1));
                    }
                }
            }
        }
        out
    }

    let mut best: BTreeMap<String, (usize, Option<String>, String)> = BTreeMap::new();
    for (anc, fixed_seq, depth) in lineage(branch_id, &bmap, 0) {
        let seq = if depth == 0 { local_seq } else { fixed_seq.unwrap_or(0) };
        for h in history {
            if h.get("branch_id").and_then(Value::as_str) != Some(anc.as_str()) {
                continue;
            }
            let from_seq = h.get("local_seq_from").and_then(Value::as_i64).unwrap_or(i64::MIN);
            let to_seq = h.get("local_seq_to").and_then(Value::as_i64);
            if from_seq <= seq && to_seq.map(|t| seq < t).unwrap_or(true) {
                if let Some(aid) = h.get("assertion_id").and_then(Value::as_str) {
                    let replace = match best.get(aid) {
                        None => true,
                        Some((best_depth, _, _)) => depth < *best_depth,
                    };
                    if replace {
                        best.insert(
                            aid.to_string(),
                            (
                                depth,
                                h.get("revision_id").and_then(Value::as_str).map(str::to_string),
                                h.get("state").and_then(Value::as_str).unwrap_or("").to_string(),
                            ),
                        );
                    }
                }
            }
        }
    }

    let vat = parse_dt(valid_at)?;
    let mut result = Vec::new();
    for (_, (_, rev_opt, state)) in best {
        let Some(rid) = rev_opt else { continue };
        let allowed = match <AssertionStatus as std::str::FromStr>::from_str(&state).ok() {
            Some(AssertionStatus::Active | AssertionStatus::Corroborated | AssertionStatus::Contested) => true,
            Some(AssertionStatus::Disputed) => include_disputed,
            _ => false,
        };
        if !allowed {
            continue;
        }
        let Some(r) = rmap.get(rid.as_str()) else { continue };
        if let Some(pf) = predicate_filter {
            if r.get("predicate_id").and_then(Value::as_str) != Some(pf) {
                continue;
            }
        }
        if let Some(Ok(iv)) = r.get("valid_during").map(IntervalSpec::from_json) {
            if iv.contains(vat) {
                result.push(rid);
            }
        }
    }
    result.sort();
    Ok(result)
}
