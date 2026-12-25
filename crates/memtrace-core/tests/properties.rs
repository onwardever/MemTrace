use chrono::{Duration, TimeZone, Utc};
use memtrace_core::hash::{jcs_bytes, jcs_canonical_string};
use memtrace_core::policy::merge3;
use memtrace_core::temporal::{query_wire_visible_revs, HalfOpenInterval};
use proptest::prelude::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

proptest! {
    #[test]
    fn half_open_interval_never_overlaps_adjacent_siblings(
        s in -1000i64..1000,
        len_a in 1i64..500,
        len_b in 1i64..500,
        t in -2000i64..2000,
    ) {
        let base = Utc.timestamp_opt(1_700_000_000 + s, 0).unwrap();
        let a = HalfOpenInterval::new(base, Some(base + Duration::seconds(len_a))).unwrap();
        let b = HalfOpenInterval::new(base + Duration::seconds(len_a), Some(base + Duration::seconds(len_a + len_b))).unwrap();
        prop_assert!(!a.overlaps(&b), "adjacent half-open intervals must not overlap");
        prop_assert!(!b.overlaps(&a));
        let point = base + Duration::seconds(t);
        prop_assert!(!(a.contains(point) && b.contains(point)), "a point cannot be inside both adjacent intervals");
        prop_assert_eq!(a.to.unwrap(), b.from);
    }

    #[test]
    fn interval_merge_and_split_preserves_point_membership(
        f1 in 0i64..500,
        f2 in 0i64..500,
        len1 in 1i64..200,
        len2 in 1i64..200,
    ) {
        let base = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
        let a = HalfOpenInterval::new(base + Duration::seconds(f1), Some(base + Duration::seconds(f1 + len1))).unwrap();
        let b = HalfOpenInterval::new(base + Duration::seconds(f2), Some(base + Duration::seconds(f2 + len2))).unwrap();
        for k in 0..1200i64 {
            let pt = base + Duration::seconds(k);
            let union_member = a.contains(pt) || b.contains(pt);
            if a.overlaps(&b) || a.to == Some(b.from) || b.to == Some(a.from) {
                let union_from = a.from.min(b.from);
                let union_to = match (a.to, b.to) {
                    (Some(x), Some(y)) => Some(x.max(y)),
                    _ => None,
                };
                let u = HalfOpenInterval::new(union_from, union_to).unwrap();
                prop_assert_eq!(u.contains(pt), union_member);
            }
        }
    }

    #[test]
    fn merge3_never_silently_drops_unilateral_change(v in 1u64..1_000_000, w in 1u64..1_000_000) {
        prop_assume!(v != w);
        let base = json!(0);
        let ours = json!(v);
        let theirs = json!(w);
        prop_assert_eq!(merge3(&base, &ours, &theirs), "merge_conflict_proposal");
        prop_assert_eq!(merge3(&base, &base, &theirs), "take_theirs");
        prop_assert_eq!(merge3(&base, &ours, &base), "take_ours");
        prop_assert_eq!(merge3(&base, &ours, &ours), "take_ours");
    }

    #[test]
    fn jcs_is_deterministic_and_independent_of_insertion_order(seed in 1u64..1_000_000) {
        let mut m1 = serde_json::Map::new();
        m1.insert("10".into(), json!(seed));
        m1.insert("2".into(), json!(seed + 1));
        m1.insert("😀".into(), json!("emoji"));
        m1.insert("\u{e000}".into(), json!("bmp"));
        m1.insert("b".into(), json!([1, 2, 3]));

        let mut m2 = serde_json::Map::new();
        m2.insert("b".into(), json!([1, 2, 3]));
        m2.insert("\u{e000}".into(), json!("bmp"));
        m2.insert("😀".into(), json!("emoji"));
        m2.insert("2".into(), json!(seed + 1));
        m2.insert("10".into(), json!(seed));

        let s1 = jcs_canonical_string(&Value::Object(m1)).unwrap();
        let s2 = jcs_canonical_string(&Value::Object(m2)).unwrap();
        prop_assert_eq!(&s1, &s2);
        let p10 = s1.find("\"10\"").unwrap();
        let p2 = s1.find("\"2\"").unwrap();
        let pemoji = s1.find('😀').unwrap();
        let pbmp = s1.find('\u{e000}').unwrap();
        prop_assert!(p10 < p2, "numeric-like key order violated");
        prop_assert!(pemoji < pbmp, "utf16 surrogate order violated");
    }

    #[test]
    fn jcs_floats_and_unsafe_integers_are_rejected(v in 1u64..1_000_000) {
        let f = serde_json::from_str::<Value>(&format!("{{\"x\": {}.5}}", v % 1000)).unwrap();
        prop_assert!(jcs_bytes(&f).is_err());
        let big = format!("{{\"x\": {}}}", (memtrace_core::hash::MAX_SAFE_INTEGER as u64) + v);
        let vb = serde_json::from_str::<Value>(&big).unwrap();
        prop_assert!(jcs_bytes(&vb).is_err());
    }
}

#[derive(Clone, Debug)]
struct Event {
    b: usize,
    aid: u32,
    seq: i64,
    rev_id: Option<String>,
    state: String,
}

proptest! {
    #[test]
    fn event_stream_model_equals_interval_fold_model(
        ops in proptest::collection::vec((0usize..3, 0u32..6, -1i32..8, 0u32..3), 1..90),
        cut1 in 1i64..6,
        cut2 in 1i64..7,
        include_disputed in any::<bool>(),
    ) {
        let parent_of: Vec<Option<(usize, i64)>> = vec![None, Some((0, cut1)), Some((1, cut2))];
        let mut branches = Vec::new();
        for (b, parent) in parent_of.iter().enumerate() {
            branches.push(json!({
                "branch_id": format!("b{b}"),
                "parent_branch_id": parent.map(|(p, _)| format!("b{p}")),
                "fork_parent_local_seq": parent.map(|(_, c)| c),
                "head_local_seq": 0,
            }));
        }

        let mut seq_counters = [0i64; 3];
        let mut events: Vec<Event> = Vec::new();
        for (b, aid, off, state_sel) in &ops {
            seq_counters[*b] += 1;
            let seq = seq_counters[*b];
            if *state_sel == 0 {
                events.push(Event { b: *b, aid: *aid, seq, rev_id: None, state: "retracted".into() });
            } else {
                let st = if *state_sel == 1 { "active" } else { "disputed" };
                events.push(Event {
                    b: *b, aid: *aid, seq,
                    rev_id: Some(format!("r-{}-{}-{}", b, aid, seq)),
                    state: st.into(),
                });
            }
            let _ = off;
        }

        // Materialize wire closed-interval segments from append-only events via LEAD.
        let mut grouped: BTreeMap<(usize, u32), Vec<&Event>> = BTreeMap::new();
        for e in &events {
            grouped.entry((e.b, e.aid)).or_default().push(e);
        }
        let mut wire_history = Vec::new();
        for ((b, aid), mut list) in grouped {
            list.sort_by_key(|e| e.seq);
            for i in 0..list.len() {
                wire_history.push(json!({
                    "branch_id": format!("b{b}"),
                    "assertion_id": format!("a{aid}"),
                    "revision_id": list[i].rev_id,
                    "state": list[i].state,
                    "local_seq_from": list[i].seq,
                    "local_seq_to": list.get(i + 1).map(|n| n.seq),
                }));
            }
        }

        let mut revisions = Vec::new();
        let mut rev_seen = BTreeSet::new();
        for e in &events {
            if let Some(rid) = &e.rev_id {
                if rev_seen.insert(rid.clone()) {
                    revisions.push(json!({
                        "revision_id": rid,
                        "assertion_id": format!("a{}", e.aid),
                        "predicate_id": "p",
                        "valid_during": {"from": "2025-01-01T00:00:00Z", "to": null}
                    }));
                }
            }
        }

        fn lineage(b: usize, parent_of: &[Option<(usize, i64)>]) -> Vec<(usize, Option<i64>, usize)> {
            let mut out = vec![(b, None, 0)];
            if let Some((p, fork_seq)) = parent_of[b] {
                for (anc, anc_seq, d) in lineage(p, parent_of) {
                    if d == 0 {
                        out.push((anc, Some(fork_seq), 1));
                    } else {
                        out.push((anc, anc_seq, d + 1));
                    }
                }
            }
            out
        }

        for (b, &cnt_b) in seq_counters.iter().enumerate() {
            for seq in 0..=cnt_b + 1 {
                // Independent event-stream model: iterate events ordered by seq desc and pick first match per (depth, aid).
                let mut candidates: Vec<(&Event, usize)> = Vec::new();
                for (ab, fixed_seq, depth) in lineage(b, &parent_of) {
                    let lim = if depth == 0 { seq } else { fixed_seq.unwrap_or(0) };
                    for e in &events {
                        if e.b == ab && e.seq <= lim {
                            candidates.push((e, depth));
                        }
                    }
                }
                candidates.sort_by(|a, b| a.1.cmp(&b.1).then(b.0.seq.cmp(&a.0.seq)));
                let mut seen_aid = BTreeSet::new();
                let mut expected = BTreeSet::new();
                for (e, _) in candidates {
                    if !seen_aid.insert(e.aid) {
                        continue;
                    }
                    let st_ok = e.state == "active" || (include_disputed && e.state == "disputed");
                    if st_ok {
                        if let Some(r) = &e.rev_id {
                            expected.insert(r.clone());
                        }
                    }
                }

                let mut wire: Vec<String> = query_wire_visible_revs(
                    &branches, &wire_history, &revisions,
                    &format!("b{b}"), seq, "2025-06-01T00:00:00Z", None, include_disputed,
                ).unwrap();
                wire.sort();
                let expected_vec: Vec<String> = expected.into_iter().collect();
                prop_assert_eq!(wire, expected_vec, "mismatch at branch {} seq {}", b, seq);
            }
        }
    }
}
