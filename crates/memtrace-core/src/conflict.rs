use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::temporal::{parse_dt, IntervalSpec};
use crate::types::{AuthorityPolicy, Cardinality, TrustTier};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictRelation {
    SameLineageIntervalRefinement,
    CoexistMulti,
    CoexistScope,
    TemporalNonOverlapSuccessor,
    SameSlotSameScopeValueConflict,
    DuplicateEquivalent,
}

impl ConflictRelation {
    pub fn as_wire(&self) -> &'static str {
        match self {
            Self::SameLineageIntervalRefinement => "same_lineage_interval_refinement",
            Self::CoexistMulti => "coexist_multi",
            Self::CoexistScope => "coexist_scope",
            Self::TemporalNonOverlapSuccessor => "temporal_non_overlap_successor",
            Self::SameSlotSameScopeValueConflict => "same_slot_same_scope_value_conflict",
            Self::DuplicateEquivalent => "duplicate_equivalent",
        }
    }
}

pub fn conflict_relation(ra: &Value, rb: &Value, pred: &Value) -> ConflictRelation {
    let aid_a = ra.get("assertion_id").and_then(Value::as_str).unwrap_or("");
    let aid_b = rb.get("assertion_id").and_then(Value::as_str).unwrap_or("");
    if aid_a == aid_b {
        return ConflictRelation::SameLineageIntervalRefinement;
    }
    if pred.get("cardinality").and_then(Value::as_str) == Some("many") {
        return ConflictRelation::CoexistMulti;
    }
    let dims: Vec<&str> = pred
        .get("conflict_scope_dims")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let empty = Value::Object(Default::default());
    let null = Value::Null;
    let sa = ra.get("scope").unwrap_or(&empty);
    let sb = rb.get("scope").unwrap_or(&empty);
    let ka: Vec<&Value> = dims.iter().map(|d| sa.get(*d).unwrap_or(&null)).collect();
    let kb: Vec<&Value> = dims.iter().map(|d| sb.get(*d).unwrap_or(&null)).collect();
    if ka != kb {
        return ConflictRelation::CoexistScope;
    }
    if let (Ok(ia), Ok(ib)) = (IntervalSpec::from_json(&ra["valid_during"]), IntervalSpec::from_json(&rb["valid_during"])) {
        if !ia.overlaps(&ib) {
            return ConflictRelation::TemporalNonOverlapSuccessor;
        }
    }
    if ra.get("object").unwrap_or(&Value::Null) != rb.get("object").unwrap_or(&Value::Null) {
        ConflictRelation::SameSlotSameScopeValueConflict
    } else {
        ConflictRelation::DuplicateEquivalent
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictAction {
    InsertNew,
    MergeEvidenceDuplicate,
    CoexistScope,
    CoexistMulti,
    TemporalSuccessor,
    UserCorrection,
    PredicateAuthorityPrevails,
    HoldHighAuthority,
    PeerConflictDisputed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConflictResolution {
    pub action: ConflictAction,
    pub reason_code: String,
    pub supersede_assertion_ids: Vec<String>,
    pub state_overrides: Vec<(String, String)>,
    pub incoming_status: String,
}

fn parse_trust(v: &Value) -> TrustTier {
    v.get("trust_tier")
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
        .unwrap_or(TrustTier::TrustedFirstParty)
}

fn ref_time_of(v: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    v.get("reference_time").and_then(Value::as_str).and_then(|s| parse_dt(s).ok())
}

/// Deterministic graded conflict policy evaluated inside the short Phase B write
/// transaction. High-authority facts are never closed when any lower-trust
/// challenger is present; peer unresolvable conflicts become disputed.
pub fn resolve_conflict(
    incoming: &Value,
    existing: &[Value],
    pred: &Value,
) -> ConflictResolution {
    let auth: AuthorityPolicy = pred
        .get("authority_policy")
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
        .unwrap_or(AuthorityPolicy::LatestVerifiedSameTier);
    let card = pred
        .get("cardinality")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<Cardinality>().ok())
        .unwrap_or(Cardinality::OnePerScope);

    let mut supersede_ids: Vec<String> = Vec::new();
    let mut dup_of_ids: Vec<String> = Vec::new();
    let mut saw_user_corr = false;
    let mut saw_authority = false;
    let mut saw_successor = false;
    let mut blocked_by_high_authority = false;
    let mut disputed_assertion_ids: Vec<String> = Vec::new();

    for ex in existing {
        match conflict_relation(incoming, ex, pred) {
            ConflictRelation::SameLineageIntervalRefinement
            | ConflictRelation::CoexistMulti
            | ConflictRelation::CoexistScope
            | ConflictRelation::TemporalNonOverlapSuccessor => continue,
            ConflictRelation::DuplicateEquivalent => {
                if let Some(aid) = ex.get("assertion_id").and_then(Value::as_str) {
                    dup_of_ids.push(aid.to_string());
                }
            }
            ConflictRelation::SameSlotSameScopeValueConflict => {
                let ex_id = ex.get("assertion_id").and_then(Value::as_str).unwrap_or("").to_string();
                let ex_rank = crate::types::trust_tier_rank(parse_trust(ex));
                let in_rank = crate::types::trust_tier_rank(parse_trust(incoming));
                let origin = incoming.get("epistemic_origin").and_then(Value::as_str).unwrap_or("");
                let source_kind = incoming.get("source_kind").and_then(Value::as_str).unwrap_or("");
                let is_user_corr = (origin == "corrected" && source_kind == "user_direct")
                    || incoming.get("explicit_user_correction").and_then(Value::as_bool).unwrap_or(false);

                if is_user_corr {
                    saw_user_corr = true;
                    supersede_ids.push(ex_id);
                    continue;
                }

                let rank_diff = in_rank as i32 - ex_rank as i32;
                if rank_diff >= 15 {
                    if auth == AuthorityPolicy::PreferSubjectStatement
                        && source_kind != "user_direct"
                        && ex.get("source_kind").and_then(Value::as_str) == Some("user_direct")
                    {
                        blocked_by_high_authority = true;
                    } else {
                        saw_authority = true;
                        supersede_ids.push(ex_id);
                    }
                    continue;
                }
                if rank_diff <= -15 {
                    blocked_by_high_authority = true;
                    continue;
                }

                // Same tier: clean temporal cutover only when explicit newer valid_from and non-inferred modality=actual.
                let clean_cutover = match (
                    IntervalSpec::from_json(&incoming["valid_during"]),
                    IntervalSpec::from_json(&ex["valid_during"]),
                    ref_time_of(incoming),
                    ref_time_of(ex),
                ) {
                    (Ok(iv_in), Ok(iv_ex), Some(rt_in), Some(rt_ex)) => {
                        let explicit_anchor = incoming.get("explicit_time_anchor").and_then(Value::as_bool).unwrap_or(true);
                        explicit_anchor
                            && incoming.get("modality").and_then(Value::as_str).unwrap_or("actual") == "actual"
                            && origin != "inferred"
                            && (iv_in.from > iv_ex.from || rt_in > rt_ex)
                    }
                    _ => false,
                };
                if clean_cutover {
                    saw_successor = true;
                    supersede_ids.push(ex_id);
                } else {
                    disputed_assertion_ids.push(ex_id);
                }
            }
        }
    }

    if blocked_by_high_authority {
        return ConflictResolution {
            action: ConflictAction::HoldHighAuthority,
            reason_code: "LOW_TRUST_CHALLENGE_HELD".into(),
            supersede_assertion_ids: Vec::new(),
            state_overrides: Vec::new(),
            incoming_status: "contested".into(),
        };
    }
    if !disputed_assertion_ids.is_empty() {
        supersede_ids.sort();
        supersede_ids.dedup();
        disputed_assertion_ids.sort();
        disputed_assertion_ids.dedup();
        let state_overrides = disputed_assertion_ids.into_iter().map(|id| (id, "disputed".into())).collect();
        return ConflictResolution {
            action: ConflictAction::PeerConflictDisputed,
            reason_code: "PEER_CONFLICT_DISPUTED".into(),
            supersede_assertion_ids: Vec::new(),
            state_overrides,
            incoming_status: "disputed".into(),
        };
    }

    supersede_ids.sort();
    supersede_ids.dedup();
    dup_of_ids.sort();
    dup_of_ids.dedup();

    if !supersede_ids.is_empty() {
        let (action, reason_code) = if saw_user_corr {
            (ConflictAction::UserCorrection, "USER_EXPLICIT_CORRECTION")
        } else if saw_authority {
            (ConflictAction::PredicateAuthorityPrevails, "PREDICATE_AUTHORITY_PREVAILS")
        } else if saw_successor {
            (ConflictAction::TemporalSuccessor, "TEMPORAL_SUCCESSOR_CLEAN_CUTOVER")
        } else {
            (ConflictAction::TemporalSuccessor, "NO_VISIBLE_CONFLICT")
        };
        return ConflictResolution {
            action,
            reason_code: reason_code.into(),
            supersede_assertion_ids: supersede_ids,
            state_overrides: Vec::new(),
            incoming_status: "active".into(),
        };
    }

    if card == Cardinality::Many {
        return ConflictResolution {
            action: ConflictAction::CoexistMulti,
            reason_code: "MULTI_CARDINALITY".into(),
            supersede_assertion_ids: Vec::new(),
            state_overrides: Vec::new(),
            incoming_status: "active".into(),
        };
    }
    if !dup_of_ids.is_empty() {
        return ConflictResolution {
            action: ConflictAction::MergeEvidenceDuplicate,
            reason_code: "DUPLICATE_EQUIVALENT".into(),
            supersede_assertion_ids: Vec::new(),
            state_overrides: Vec::new(),
            incoming_status: "active".into(),
        };
    }
    let reason = if supersede_ids.is_empty() { "NO_VISIBLE_CONFLICT" } else { "SCOPE_COEXIST" };
    ConflictResolution {
        action: ConflictAction::InsertNew,
        reason_code: reason.into(),
        supersede_assertion_ids: Vec::new(),
        state_overrides: Vec::new(),
        incoming_status: "active".into(),
    }
}
