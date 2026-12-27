//! Performance baseline benchmark (ignored by default; run with `-- --ignored --nocapture`).
use std::time::Instant;

use memtrace_personal::embed::{dot_le_blob, floats_to_le_blob};
use memtrace_personal::PersonalEngine;
use serde_json::json;

#[tokio::test]
#[ignore]
async fn perf_100k_vector_scan_and_fts_baseline() {
    let tmp = tempfile::TempDir::new().unwrap();
    let engine = PersonalEngine::open(tmp.path(), false).await.unwrap();
    let auth = memtrace_personal::auth::PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();
    let space_id = engine.default_space_id();

    // Seed 2,000 Chinese/English episodes through full engine write path.
    let t_seed = Instant::now();
    for i in 0..2_000 {
        engine.execute_tool(&auth, "memtrace_remember", &json!({
            "kind": "episode", "content": format!("项目经验记录第 {i} 条：星桥网关熔断阈值配置经验与重试退避策略 case-{i}")
        })).await.unwrap();
    }
    let seed_ms = t_seed.elapsed().as_millis();

    // Measure full recall latency on 2,000 rich rows (FTS + vector + RRF + trace).
    let mut recall_ms = Vec::new();
    for _ in 0..15 {
        let t0 = Instant::now();
        let r = engine.execute_tool(&auth, "memtrace_recall", &json!({
            "query": "星桥网关熔断阈值", "top_k": 10, "space_ids": [space_id.to_string()]
        })).await.unwrap();
        assert!(r["results"].as_array().map(|a| !a.is_empty()).unwrap_or(false));
        recall_ms.push(t0.elapsed().as_millis());
    }

    // Populate 100,000 real f32 vectors (dim=1024, ~400MB total) and measure pure cosine scan.
    let prof = engine.current_embedder().profile();
    let q_vec = memtrace_core::embed_hash::embed_feature_hash(&["星桥网关熔断阈值".to_string()], prof.dim as usize).pop().unwrap();
    let prof_seed = prof.clone();
    engine.db().write(move |conn| {
        for i in 0..100_000i32 {
            let mut v = vec![0.0f32; prof.dim as usize];
            v[(i as usize * 13) % prof.dim as usize] = 1.0;
            v[(i as usize * 7) % prof.dim as usize] += 0.25;
            let blob = floats_to_le_blob(&v);
            let id = format!("bench-vec-{i:07}");
            conn.execute(
                "INSERT OR REPLACE INTO embeddings(item_kind, item_id, model_profile_id, model_fingerprint, dim, vector_le_f32, source_text_sha256, updated_at) \
                 VALUES('fact', ?1, ?2, ?3, ?4, ?5, 'bench', '2026-12-27T00:00:00.000000Z')",
                rusqlite::params![id, prof_seed.model_profile_id, prof_seed.fingerprint_sha256, prof_seed.dim as i64, blob],
            ).unwrap();
        }
        Ok(())
    }).await.unwrap();

    let mut scan_ms = Vec::new();
    for _ in 0..5 {
        let (elapsed, hits) = engine.db().read({
            let prof = prof.clone();
            let q_vec = q_vec.clone();
            move |conn| {
                let t = Instant::now();
                let mut stmt = conn.prepare("SELECT vector_le_f32 FROM embeddings WHERE model_profile_id=?1 AND dim=?2")?;
                let mut qiter = stmt.query(rusqlite::params![prof.model_profile_id, prof.dim as i64])?;
                let mut top_scores: Vec<f32> = Vec::with_capacity(11);
                let mut n = 0usize;
                while let Some(row) = qiter.next()? {
                    if let Ok(rusqlite::types::ValueRef::Blob(b)) = row.get_ref(0) {
                        if let Some(dot) = dot_le_blob(b, &q_vec) {
                            n += 1;
                            if top_scores.len() < 10 || dot > top_scores[9] {
                                top_scores.push(dot);
                                top_scores.sort_by(|a, b| b.partial_cmp(a).unwrap());
                                if top_scores.len() > 10 {
                                    top_scores.truncate(10);
                                }
                            }
                        }
                    }
                }
                Ok((t.elapsed().as_millis(), (n, top_scores)))
            }
        }).await.unwrap();
        eprintln!("PERF scan iteration: {elapsed} ms, vectors_scanned={}", hits.0);
        scan_ms.push(elapsed);
    }
    recall_ms.sort();
    scan_ms.sort();
    eprintln!(
        "PERF SUMMARY: 2000 writes seed={} ms; recall(2k rows) P50={}ms max={}ms; pure cosine scan over 100k dim={} vectors P50={}ms min={}ms max={}ms",
        seed_ms, recall_ms[7], recall_ms[14], prof.dim, scan_ms[2], scan_ms[0], scan_ms[4]
    );
}
