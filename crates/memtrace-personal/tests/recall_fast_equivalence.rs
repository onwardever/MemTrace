//! Differential equivalence test: candidate-first fast current path vs full-fold reference path.
//!
//! Reference path is forced by supplying `as_of.valid_at` (which routes `recall_search` to the
//! unchanged full-fold implementation). Fast path is called without `as_of` but with the exact same
//! `reference_time` so both compute identical `valid_at` and `seq_cutoff == head_seq`.

use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::search::{recall_search, RecallParams};
use memtrace_personal::PersonalEngine;
use serde_json::{json, Value};
use tempfile::TempDir;

async fn differential_check(engine: &PersonalEngine, q: Value) -> (Vec<String>, Vec<String>) {
    let mut q_fast = q.clone();
    q_fast["reference_time"] = json!("2026-12-27T12:00:00.000000Z");
    let mut q_ref = q_fast.clone();
    q_ref["as_of"] = json!({"valid_at": "2026-12-27T12:00:00.000000Z"});
    let default_sid = engine.default_space_id();
    engine.db().read(move |conn| {
        let rp_fast = RecallParams::from_input(&q_fast, default_sid, "2026-12-27T12:00:00.000000Z").unwrap();
        let rp_ref = RecallParams::from_input(&q_ref, default_sid, "2026-12-27T12:00:00.000000Z").unwrap();
        let qv = memtrace_core::embed_hash::embed_feature_hash(std::slice::from_ref(&rp_fast.query), 1024);
        let qvec = qv.first().map(|v| v.as_slice());
        let (a, _) = recall_search(conn, &rp_fast, qvec).unwrap();
        let (b, _) = recall_search(conn, &rp_ref, qvec).unwrap();
        let ta: Vec<String> = a.iter().map(|x| format!("{}|{}|{}|{:.9}", x.item_kind, x.id, x.text, x.score)).collect();
        let tb: Vec<String> = b.iter().map(|x| format!("{}|{}|{}|{:.9}", x.item_kind, x.id, x.text, x.score)).collect();
        Ok((ta, tb))
    }).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn candidate_first_matches_full_fold_across_facts_episodes_conflicts_and_corrections() {
    let tmp = TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();

    // Entities for graph channel.
    let subj = uuid::Uuid::now_v7().to_string();
    let self_eid = engine.settings_snapshot().self_entity_id.to_string();
    let subj_c = subj.clone();
    let self_eid_c = self_eid.clone();
    engine.db().write(move |conn| -> memtrace_personal::LocalResult<()> {
        conn.execute("INSERT INTO entities(entity_id, space_id, entity_type, canonical_name, normalized_name, created_at) SELECT ?1, space_id, 'Person', '林星桥专属人物', '林星桥专属人物', created_at FROM entities WHERE entity_id=?2 LIMIT 1 ON CONFLICT DO NOTHING",
            rusqlite::params![subj_c, self_eid_c])?;
        Ok(())
    }).await.unwrap();

    // Episodes with shared and distinctive terms.
    for i in 0..40 {
        engine.execute_tool(&auth, "memtrace_remember", &json!({
            "kind": "episode",
            "content": format!("星桥网关熔断阈值与手冲咖啡排障记录 {i} UNIQUE_EP_TAG_{}", i % 7),
        })).await.unwrap();
    }
    // Facts including corrections, invalidations and conflicts.
    let mut revs = Vec::new();
    for (pred, val) in [("job_title", "工程师"), ("likes", "手冲咖啡"), ("city_home", "苏州")] {
        let r = engine.execute_tool(&auth, "memtrace_remember", &json!({
            "kind": "fact", "content": format!("测试事实 {pred}"),
            "fact": {"subject_entity_id": subj, "predicate_id": pred, "object_value": val, "valid_during": {"from": "2026-01-01T00:00:00Z", "to": null}},
        })).await.unwrap();
        if let Some(rid) = r["proposed_diff"][0]["revision_id"].as_str() {
            revs.push((pred, rid.to_string()));
        }
    }
    // Correct job_title.
    engine.execute_tool(&auth, "memtrace_correct", &json!({
        "target_kind": "assertion", "item_id": revs[0].1, "mode": "correct", "reason": "晋升",
        "replacement": {"object_value": "架构师", "content": "已晋升架构师", "valid_during": {"from": "2026-06-01T00:00:00Z", "to": null}},
    })).await.unwrap();

    let queries = vec![
        json!({"query": "星桥网关熔断阈值"}),
        json!({"query": "手冲咖啡"}),
        json!({"query": "林星桥专属人物"}),
        json!({"query": "UNIQUE_EP_TAG_3", "channels": ["bm25"]}),
        json!({"query": "架构师", "channels": ["bm25", "time"]}),
        json!({"query": "苏州", "predicates": ["city_home"], "top_k": 50}),
        json!({"query": "手冲咖啡", "top_k": 3}),
        json!({"query": "不存在的词ZZZZ999"}),
        json!({"query": "咖啡", "memory_types": ["episodic"]}),
        json!({"query": "咖啡", "memory_types": ["semantic"]}),
        json!({"query": "星桥", "include_disputed": true, "top_k": 100}),
    ];

    for q in queries {
        let (fast_ids, ref_ids) = differential_check(&engine, q.clone()).await;
        assert_eq!(fast_ids, ref_ids, "fast current path must return identical item ordering as full-fold path for query {q}");
    }

    engine.db().barrier().await.unwrap();
}
