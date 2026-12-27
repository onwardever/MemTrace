//! Reproducible performance benchmark for MemTrace Personal (engine + real binary cold-start / stdio).
//!
//! Run from `crates/memtrace-personal`:
//!   cargo run --release --locked --example personal_bench -- \
//!     --label baseline --sizes 10000,100000 --samples 15 --out /tmp/bench-baseline.json
//!
//! Notes on methodology:
//! - Dataset is preloaded in batched writer transactions using the exact same tables, `upsert_search_doc`
//!   FTS maintenance, `embed_feature_hash` vectors and `branch_assertion_events` as production `remember`.
//! - Real `remember` write throughput is measured separately via `execute_tool("memtrace_remember")`.
//! - Database files for cold-start and stdio measurements live in a native container filesystem dir
//!   (pass `--work-root /tmp/...` to avoid slow network/9p mounts).

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use memtrace_personal::auth::PersonalAuth;
use memtrace_personal::backup::create_online_snapshot;
use memtrace_personal::db::{append_branch_event, commit_on_branch, now_micros, scope_hash_of, upsert_search_doc};
use memtrace_personal::embed::floats_to_le_blob;
use memtrace_personal::mtrace_export::{export_personal_bundle, pack_export_files, PersonalExportOptions};
use memtrace_personal::mtrace_import::{execute_import_plan, plan_import_from_bytes, ImportPlanOptions};
use memtrace_personal::{LocalResult, PersonalEngine};
use serde_json::{json, Value};

struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

struct Args {
    label: String,
    sizes: Vec<usize>,
    samples: usize,
    out: PathBuf,
    work_root: PathBuf,
    skip_export_import: bool,
    export_import_max_size: usize,
    profile_only: bool,
}

fn parse_args() -> Args {
    let mut a = Args {
        label: "run".into(),
        sizes: vec![10_000, 100_000],
        samples: 60,
        out: PathBuf::from("personal-bench.json"),
        work_root: std::env::temp_dir().join(format!("mt-personal-bench-{}", std::process::id())),
        skip_export_import: false,
        export_import_max_size: 100_000,
        profile_only: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        if k == "--skip-export-import" {
            a.skip_export_import = true;
            continue;
        }
        if k == "--profile-only" {
            a.profile_only = true;
            continue;
        }
        let v = it.next().unwrap_or_default();
        match k.as_str() {
            "--label" => a.label = v,
            "--sizes" => a.sizes = v.split(',').filter_map(|s| s.trim().parse::<usize>().ok()).collect(),
            "--samples" => a.samples = v.parse().unwrap_or(60),
            "--out" => a.out = PathBuf::from(v),
            "--work-root" => a.work_root = PathBuf::from(v),
            "--export-import-max-size" => a.export_import_max_size = v.parse().unwrap_or(100_000),
            _ => {}
        }
    }
    a
}

fn synth_episode_text(rng: &mut XorShift64, i: usize) -> String {
    let kinds = ["coffee_brew", "timeout_ms", "deploy_region", "editor_theme", "runtime_ver", "conn_code", "retry_budget"];
    let kind = kinds[i % kinds.len()];
    let hot = rng.below(100) < 3;
    match i % 4 {
        0 => {
            if hot {
                format!("星桥网关熔断阈值设置讨论记录 #{i}：团队决定将星桥网关熔断阈值调到 {}ms 并观察窗口期，附注代号 BQ-{}", 40 + rng.below(10), rng.below(99999))
            } else {
                format!("中文偏好记录 #{i}：项目 {kind} 的第 {idx} 项配置采用方案 {choice}，负责人代号 U-{u}，备注 {tag}",
                    idx = rng.below(9999), choice = rng.below(7), u = rng.below(50000), tag = rng.below(100000))
            }
        }
        1 => {
            if hot {
                format!("外部排障日志 {i}：上游连接报错 ERR_CONN_RESET_402，已切换连接池并开启熔断阈值保护，实例 instance-{}", rng.below(50000))
            } else {
                format!("英文现场日志 entry {i}：worker node-{n} reported transient timeout after {ms}ms in queue {q}, batch_size={b}, hash={h:x}",
                    n = rng.below(20000), ms = rng.below(9000), q = rng.below(64), b = rng.below(512), h = rng.next())
            }
        }
        2 => {
            format!("英文配置陈述 note {i}：default {kind} value is option-{v} for environment env-{e} version {maj}.{min}.{pat}",
                v = rng.below(19), e = rng.below(50), maj = rng.below(9), min = rng.below(20), pat = rng.below(100))
        }
        _ => {
            {
                let hex = format!("{:x}", rng.next() % 0xffffff);
                format!("混合技术便签 {i}：组件 {kind} 与代号 CODE-{hex} 关联，版本 v{maj}.{min}，错误参考码 ERR_CONN_RESET_{c}",
                    maj = rng.below(5), min = rng.below(30), c = 100 + rng.below(500))
            }
        }
    }
}

async fn seed_benchmark_library(engine: &Arc<PersonalEngine>, target_episodes: usize, seed: u64) -> LocalResult<(u64, usize)> {
    let space_id = engine.default_space_id();
    let branch_id = engine.default_branch_id();
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false)?;

    // Pre-create entities pool and custom predicates so SQL inserts never violate FK.
    engine.db().write({
        let space_id = space_id.to_string();
        move |conn| {
            for i in 0..500usize {
                let eid = uuid::Uuid::from_u128(0x7000_0000_0000_0000_0000_0000_0000_0000u128 + i as u128).to_string();
                conn.execute(
                    "INSERT INTO entities(entity_id, space_id, entity_type, canonical_name, normalized_name, created_at) VALUES(?1,?2,'Thing',?3,?3,'2026-12-01T00:00:00.000000Z') ON CONFLICT DO NOTHING",
                    rusqlite::params![eid, space_id, format!("基准实体{i}")],
                )?;
            }
            for p in 0..32usize {
                conn.execute(
                    "INSERT INTO predicate_defs(space_id, predicate_id, value_type, cardinality, temporal_kind, conflict_scope_dims_json, authority_policy, mutually_exclusive_with_json, pii_class, ontology_version) \
                     VALUES(?1,?2,'string','many','state','[]','prefer_subject_statement','[]','none','1') ON CONFLICT DO NOTHING",
                    rusqlite::params![space_id, format!("bench_attr_{p}")],
                )?;
            }
            Ok(())
        }
    }).await?;
    let _ = auth;

    let mut rng = XorShift64(seed);
    let fact_target = target_episodes / 4;
    let mut ep_done = 0usize;
    let mut fact_done = 0usize;
    let batch = 500usize;

    let prof = engine.current_embedder().profile();
    let texts_cache = prof.clone();

    while ep_done < target_episodes {
        let cur_batch = batch.min(target_episodes - ep_done);
        // Pre-generate texts and vectors outside DB lock to measure pure seed throughput cleanly (and batch embed once).
        let mut items: Vec<(String, String, Value, String)> = Vec::with_capacity(cur_batch);
        for j in 0..cur_batch {
            let idx = ep_done + j;
            let t = synth_episode_text(&mut rng, idx);
            items.push((uuid::Uuid::now_v7().to_string(), t, json!({"inline_text": ""}), String::new()));
        }
        let plain_texts: Vec<String> = items.iter().map(|x| x.1.clone()).collect();
        let vecs = memtrace_core::embed_hash::embed_feature_hash(&plain_texts, texts_cache.dim as usize);

        // Decide how many facts in this batch.
        let facts_this = fact_target.saturating_sub(fact_done).min(cur_batch / 2);
        let mut fact_rows: Vec<(String, String, String, Value, String, Vec<f32>)> = Vec::new();
        for k in 0..facts_this {
            let rid = uuid::Uuid::now_v7().to_string();
            let aid = uuid::Uuid::now_v7().to_string();
            let pred = format!("bench_attr_{}", k % 32);
            let subj = uuid::Uuid::from_u128(0x7000_0000_0000_0000_0000_0000_0000_0000u128 + (k % 500) as u128).to_string();
            let ov = json!(format!("value_{}_{}", rng.below(20000), k % 7));
            let fact_text = format!("{} {}", pred, ov.as_str().unwrap_or(""));
            let fv = memtrace_core::embed_hash::embed_feature_hash(std::slice::from_ref(&fact_text), texts_cache.dim as usize).into_iter().next().unwrap_or_default();
            fact_rows.push((rid, aid, subj, ov, pred, fv));
        }

        let prof_mp = texts_cache.model_profile_id.clone();
        let prof_fp = texts_cache.fingerprint_sha256.clone();
        let prof_dim = texts_cache.dim;
        engine.db().write(move |conn| -> LocalResult<()> {
            let space_s = space_id.to_string();
            for (j, (ep_id, text, _, _)) in items.iter().enumerate() {
                let receipt = commit_on_branch(conn, space_id, branch_id, "local:owner", "local:owner", "bench seed batch", &format!("ep-{ep_id}"), None)?;
                let now = now_micros();
                let csha = memtrace_core::hash::sha_tag(text.as_bytes());
                conn.execute(
                    "INSERT INTO episodes(episode_id, space_id, session_id, actor_id, experiencer_id, subject_ids_json, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, time_precision, content_json, content_sha256, sensitivity, legal_hold, commit_id, local_seq, created_at) \
                     VALUES(?1,?2,NULL,'local:owner','local:owner','[]','user_direct','owner_verified','actual','positive',?3,?3,'instant',?4,?5,'none',0,?6,?7,?3)",
                    rusqlite::params![ep_id, space_s, now, json!({"inline_text": text}).to_string(), csha, receipt.commit_id.to_string(), receipt.local_seq],
                )?;
                upsert_search_doc(conn, "episode", ep_id, &text.chars().take(64).collect::<String>(), text)?;
                let blob = floats_to_le_blob(&vecs[j]);
                conn.execute(
                    "INSERT INTO embeddings(item_kind, item_id, model_profile_id, model_fingerprint, dim, vector_le_f32, source_text_sha256, updated_at) VALUES('episode',?1,?2,?3,?4,?5,?6,?7)",
                    rusqlite::params![ep_id, prof_mp.as_str(), prof_fp.as_str(), prof_dim as i64, blob, memtrace_core::hash::sha_tag(text.as_bytes()), now],
                )?;
            }

            for (k, (rid, aid, subj, ov, pred, fv)) in fact_rows.iter().enumerate() {
                let receipt = commit_on_branch(conn, space_id, branch_id, "local:owner", "local:owner", "bench seed fact", &format!("rev-{rid}"), None)?;
                let now = now_micros();
                let scope_s = "{}";
                let scope_h = scope_hash_of(&json!({}))?;
                let ov_s = ov.to_string();
                let text_ev = synth_episode_text(&mut XorShift64(k as u64 + 999), k + 3_000_000);
                let ep_id = uuid::Uuid::now_v7();
                conn.execute(
                    "INSERT INTO episodes(episode_id, space_id, session_id, actor_id, experiencer_id, subject_ids_json, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, time_precision, content_json, content_sha256, sensitivity, legal_hold, commit_id, local_seq, created_at) \
                     VALUES(?1,?2,NULL,'local:owner','local:owner','[]','user_direct','owner_verified','actual','positive',?3,?3,'instant',?4,?5,'none',0,?6,?7,?3)",
                    rusqlite::params![ep_id.to_string(), space_s, now, json!({"inline_text": text_ev}).to_string(), memtrace_core::hash::sha_tag(text_ev.as_bytes()), receipt.commit_id.to_string(), receipt.local_seq],
                )?;
                upsert_search_doc(conn, "episode", &ep_id.to_string(), &text_ev.chars().take(64).collect::<String>(), &text_ev)?;
                let ev_vec = memtrace_core::embed_hash::embed_feature_hash(std::slice::from_ref(&text_ev), texts_cache.dim as usize).into_iter().next().unwrap_or_default();
                conn.execute(
                    "INSERT INTO embeddings(item_kind, item_id, model_profile_id, model_fingerprint, dim, vector_le_f32, source_text_sha256, updated_at) VALUES('episode',?1,?2,?3,?4,?5,?6,?7)",
                    rusqlite::params![ep_id.to_string(), prof_mp.as_str(), prof_fp.as_str(), prof_dim as i64, floats_to_le_blob(&ev_vec), memtrace_core::hash::sha_tag(text_ev.as_bytes()), now],
                )?;

                let vf = "2026-01-01T00:00:00.000000Z";
                conn.execute(
                    "INSERT INTO assertion_revisions(revision_id, assertion_id, space_id, subject_entity_id, predicate_id, object_entity_id, object_value_json, scope_json, scope_hash, valid_from, valid_to, time_precision, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, source_committed_at, created_at) \
                     VALUES(?1,?2,?3,?4,?5,NULL,?6,?7,?8,?9,NULL,'instant',?9,'actual','positive',0.9,'active','stated',?10,?10)",
                    rusqlite::params![rid, aid, space_s, subj, pred, ov_s, scope_s, scope_h, vf, now],
                )?;
                let disp = format!("{pred} = {}", ov.as_str().unwrap_or(""));
                upsert_search_doc(conn, "fact", rid, pred, &disp)?;
                conn.execute(
                    "INSERT INTO embeddings(item_kind, item_id, model_profile_id, model_fingerprint, dim, vector_le_f32, source_text_sha256, updated_at) VALUES('fact',?1,?2,?3,?4,?5,?6,?7)",
                    rusqlite::params![rid, prof_mp.as_str(), prof_fp.as_str(), prof_dim as i64, floats_to_le_blob(fv), memtrace_core::hash::sha_tag(disp.as_bytes()), now],
                )?;
                append_branch_event(conn, space_id, branch_id, uuid::Uuid::parse_str(aid).unwrap(), receipt.local_seq, Some(uuid::Uuid::parse_str(rid).unwrap()), "active", receipt.commit_id, &now)?;
                conn.execute(
                    "INSERT INTO evidence_links(evidence_id, space_id, revision_id, episode_id, role, span_start, span_end, quote_sha256, created_at) VALUES(?1,?2,?3,?4,'supports',0,?5,?6,?7)",
                    rusqlite::params![uuid::Uuid::now_v7().to_string(), space_s, rid, ep_id.to_string(), text_ev.len() as i64, memtrace_core::hash::sha_tag(text_ev.as_bytes()), now],
                )?;
            }
            Ok(())
        }).await?;

        ep_done += cur_batch;
        fact_done += facts_this;
    }

    Ok((1, ep_done))
}

fn pct(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * q).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn summary_stats(mut samples_ms: Vec<f64>) -> Value {
    samples_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = samples_ms.len();
    let mean = if n > 0 { samples_ms.iter().sum::<f64>() / n as f64 } else { 0.0 };
    json!({
        "n": n,
        "mean_ms": (mean * 100.0).round() / 100.0,
        "p50_ms": (pct(&samples_ms, 0.50) * 100.0).round() / 100.0,
        "p95_ms": (pct(&samples_ms, 0.95) * 100.0).round() / 100.0,
        "p99_ms": (pct(&samples_ms, 0.99) * 100.0).round() / 100.0,
        "max_ms": (samples_ms.last().copied().unwrap_or(0.0) * 100.0).round() / 100.0,
    })
}

#[derive(Clone, Copy)]
enum QueryKind { Bm25, Dense, All, Context }

async fn run_one_query(engine: &Arc<PersonalEngine>, mode: QueryKind, q: &str) -> LocalResult<Value> {
    let auth = PersonalAuth::local_owner(engine.tenant_id(), false)?;
    match mode {
        QueryKind::Bm25 => engine.execute_tool(&auth, "memtrace_recall", &json!({"query": q, "channels": ["bm25"], "top_k": 20})).await,
        QueryKind::Dense => engine.execute_tool(&auth, "memtrace_recall", &json!({"query": q, "channels": ["dense"], "top_k": 20})).await,
        QueryKind::All => engine.execute_tool(&auth, "memtrace_recall", &json!({"query": q, "top_k": 20})).await,
        QueryKind::Context => engine.execute_tool(&auth, "memtrace_context", &json!({"query": q, "token_budget": 2000})).await,
    }
}

async fn measure_queries(engine: &Arc<PersonalEngine>, mode: QueryKind, label: &str, samples: usize, queries: &[String]) -> Value {
    let mut times: Vec<f64> = Vec::new();
    for i in 0..2 {
        let _ = run_one_query(engine, mode, &queries[i % queries.len()]).await;
    }
    let probe_t = Instant::now();
    let _ = run_one_query(engine, mode, &queries[0]).await;
    let first_ms = probe_t.elapsed().as_secs_f64() * 1000.0;
    let budget_samples = if first_ms > 5000.0 { samples.min(8) } else if first_ms > 2000.0 { samples.min(20) } else { samples };
    for i in 0..budget_samples {
        let q = &queries[(i + 3) % queries.len()];
        let t0 = Instant::now();
        run_one_query(engine, mode, q).await.unwrap_or_else(|e| panic!("{label} query failed: {e}"));
        times.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    summary_stats(times)
}

fn read_self_rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status").ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()))
        .unwrap_or(0)
}

fn read_self_hwm_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status").ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()))
        .unwrap_or(0)
}

fn read_self_anon_kb() -> u64 {
    std::fs::read_to_string("/proc/self/smaps_rollup").ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("Anonymous:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()))
        .unwrap_or(0)
}

fn read_cgroup_mem_stat_mb() -> (f64, f64) {
    let mut anon_mb = -1.0f64;
    let mut file_mb = -1.0f64;
    if let Ok(txt) = std::fs::read_to_string("/sys/fs/cgroup/memory.stat") {
        for ln in txt.lines() {
            let mut it = ln.split_whitespace();
            match (it.next(), it.next().and_then(|v| v.parse::<f64>().ok())) {
                (Some("anon"), Some(v)) => anon_mb = (v / 1048576.0 * 10.0).round() / 10.0,
                (Some("file"), Some(v)) => file_mb = (v / 1048576.0 * 10.0).round() / 10.0,
                _ => {}
            }
        }
    }
    (anon_mb, file_mb)
}

fn anon_mb() -> f64 {
    (read_self_anon_kb() as f64 / 1024.0 * 10.0).round() / 10.0
}

fn read_proc_rss_kb(pid: u32) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/status")).ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()))
        .unwrap_or(0)
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}


async fn measure_substep_profile(engine: &Arc<PersonalEngine>, queries: &[String]) -> Value {
    let default_sid = engine.default_space_id();
    let idxs: Vec<usize> = (0..10usize).map(|k| (k * 37) % queries.len()).collect();
    let runs = idxs.len();
    let mut buckets: std::collections::BTreeMap<String, Vec<f64>> = std::collections::BTreeMap::new();
    let mut counts: std::collections::BTreeMap<String, Vec<i64>> = std::collections::BTreeMap::new();
    for idx in idxs {
        let q = queries[idx].clone();
        let sid = default_sid;
        let v = engine.db().read(move |conn| -> LocalResult<Value> {
            let ref_t = memtrace_personal::db::now_micros();
            let input = serde_json::json!({"query": q, "top_k": 20});
            let rp = memtrace_personal::search::RecallParams::from_input(&input, sid, &ref_t)?;
            let qv = memtrace_core::embed_hash::embed_feature_hash(std::slice::from_ref(&rp.query), 1024).into_iter().next();
            memtrace_personal::search::profile_recall_substeps(conn, &rp, qv.as_deref())
        }).await.unwrap();
        if let Value::Object(m) = v {
            for (k, val) in m {
                if let Some(fv) = val.as_f64() {
                    if k.contains("_ms") {
                        buckets.entry(k).or_default().push(fv);
                    } else {
                        counts.entry(k).or_default().push(val.as_i64().unwrap_or(0));
                    }
                }
            }
        }
    }
    let mut out = serde_json::Map::new();
    for (k, mut vals) in buckets {
        vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        out.insert(k, serde_json::json!(pct(&vals, 0.5)));
    }
    for (k, vals) in counts {
        out.insert(k, serde_json::json!(vals.iter().sum::<i64>() / vals.len().max(1) as i64));
    }
    out.insert("_samples_per_metric".into(), serde_json::json!(runs));
    Value::Object(out)
}

fn snapshot_to_root(snapshot_file: &Path, dest_root: &Path) {
    std::fs::create_dir_all(dest_root).unwrap();
    std::fs::copy(snapshot_file, dest_root.join("memory.db")).unwrap();
}

async fn measure_cold_start_and_stdio(bin: &Path, snap_db: &Path, work: &Path, queries: &[String]) -> Value {
    let cold_root = work.join("cold_serve");
    snapshot_to_root(snap_db, &cold_root);
    let port = free_port();
    let listen = format!("127.0.0.1:{port}");
    let t0 = Instant::now();
    let mut child: Child = Command::new(bin)
        .args(["--data-dir", &cold_root.display().to_string(), "serve", "--listen", &listen, "--no-browser"])
        .env_remove("HTTP_PROXY").env_remove("HTTPS_PROXY").env_remove("http_proxy").env_remove("https_proxy")
        .stdout(Stdio::null()).stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut up_ms = 0.0;
    for _ in 0..4000 {
        if TcpStream::connect(&listen).is_ok() {
            // Confirm HTTP 200 /healthz.
            if let Ok(mut s) = TcpStream::connect(&listen) {
                let _ = s.write_all(format!("GET /healthz HTTP/1.1\r\nHost: {listen}\r\nConnection: close\r\n\r\n").as_bytes());
                let mut buf = [0u8; 64];
                use std::io::Read as _;
                if let Ok(n) = s.read(&mut buf) {
                    if n > 12 && std::str::from_utf8(&buf[..n]).map(|x| x.contains("200")).unwrap_or(false) {
                        up_ms = t0.elapsed().as_secs_f64() * 1000.0;
                        break;
                    }
                }
            }
        }
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    let _ = child.kill();
    let _ = child.wait();

    // MCP stdio round-trip on a separate snapshot copy.
    let stdio_root = work.join("stdio_mcp");
    snapshot_to_root(snap_db, &stdio_root);
    let mut p: Child = Command::new(bin)
        .args(["--data-dir", &stdio_root.display().to_string(), "mcp", "--stdio"])
        .env_remove("HTTP_PROXY").env_remove("HTTPS_PROXY").env_remove("http_proxy").env_remove("https_proxy")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = p.stdin.take().unwrap();
    let mut reader = BufReader::new(p.stdout.take().unwrap());
    let send = |stdin: &mut std::process::ChildStdin, v: &Value| {
        stdin.write_all(serde_json::to_string(v).unwrap().as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    };
    let mut line = String::new();
    send(&mut stdin, &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"bench","version":"1"}}}));
    loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "stdio bench child stdout EOF during initialize");
        let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        if v.get("id").and_then(Value::as_i64) == Some(1) { break; }
    }
    send(&mut stdin, &json!({"jsonrpc":"2.0","method":"notifications/initialized"}));

    let mut rt: Vec<f64> = Vec::new();
    let mut peak_rss: u64 = 0;
    for i in 0..200usize {
        let q = &queries[i % queries.len()];
        let t0 = Instant::now();
        send(&mut stdin, &json!({"jsonrpc":"2.0","id": 10 + i as u64, "method":"tools/call","params":{"name":"memtrace_recall","arguments":{"query": q, "channels":["bm25"], "top_k": 10}}}));
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "stdio bench child stdout EOF during recall #{i}");
            let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            if v.get("id").and_then(Value::as_i64) == Some(10 + i as i64) { break; }
        }
        rt.push(t0.elapsed().as_secs_f64() * 1000.0);
        peak_rss = peak_rss.max(read_proc_rss_kb(p.id()));
    }
    drop(stdin);
    let rc = p.wait().unwrap();
    assert!(rc.success(), "stdio bench child failed to exit cleanly");
    json!({
        "cold_start_to_healthz_ms": (up_ms * 100.0).round() / 100.0,
        "stdio_tools_call_bm25_ms": summary_stats(rt),
        "stdio_child_peak_observed_rss_mb": (peak_rss as f64 / 1024.0 * 10.0).round() / 10.0,
    })
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let args = parse_args();
    std::fs::create_dir_all(&args.work_root).unwrap();
    let bin = std::env::var("MEMTRACE_PERSONAL_BIN").map(PathBuf::from).unwrap_or_else(|_| {
        // Default sibling binary in target dir next to example binary.
        let cur = std::env::current_exe().unwrap();
        let target_dir = cur.parent().and_then(Path::parent).unwrap_or(Path::new(".")).to_path_buf();
        target_dir.join(format!("memtrace-personal{}", std::env::consts::EXE_SUFFIX))
    });
    if !bin.is_file() {
        eprintln!("Warning: sibling binary {} not found; cold-start/stdio subtests will fail unless MEMTRACE_PERSONAL_BIN is set", bin.display());
    }

    let mut all_results = Vec::new();
    for &size in &args.sizes {
        let mut ckpt_fields = serde_json::Map::new();
        let write_ckpt = |stage: &str, fields: &serde_json::Map<String, Value>| {
            let base = serde_json::json!({
                "label": args.label,
                "target_episodes": size,
                "target_episodes_requested": size,
            });
            let mut merged = base.as_object().cloned().unwrap_or_default();
            for (k, v) in fields { merged.insert(k.clone(), v.clone()); }
            let doc = serde_json::json!({"sizes": [Value::Object(merged)], "last_completed_stage": stage, "completed_size": false});
            let tmp = args.out.with_extension("ckpt.tmp");
            if std::fs::write(&tmp, serde_json::to_string_pretty(&doc).unwrap_or_default()).is_ok() {
                let _ = std::fs::rename(&tmp, &args.out);
            }
            eprintln!("[bench:{}] completed stage={stage} size={size}", args.label);
        };
        eprintln!("[bench:{}] seeding size={size} under {}", args.label, args.work_root.display());
        let root = args.work_root.join(format!("lib_{size}"));
        let engine = PersonalEngine::open(&root, false).await.unwrap();
        let auth = PersonalAuth::local_owner(engine.tenant_id(), false).unwrap();

        let t_seed = Instant::now();
        seed_benchmark_library(&engine, size, 0x5EED_1234 + size as u64).await.unwrap();
        let (seeded_eps_total, seeded_fact_rows, emb_episode_rows, emb_fact_rows): (usize, usize, usize, usize) = engine.db().read(|c| -> LocalResult<_> {
            let ep: i64 = c.query_row("SELECT COUNT(*) FROM episodes", [], |r| r.get(0))?;
            let fc: i64 = c.query_row("SELECT COUNT(*) FROM assertion_revisions", [], |r| r.get(0))?;
            let ee: i64 = c.query_row("SELECT COUNT(*) FROM embeddings WHERE item_kind='episode'", [], |r| r.get(0))?;
            let ef: i64 = c.query_row("SELECT COUNT(*) FROM embeddings WHERE item_kind='fact'", [], |r| r.get(0))?;
            Ok((ep as usize, fc as usize, ee as usize, ef as usize))
        }).await.unwrap();
        engine.db().barrier().await.unwrap();
        let seed_secs = t_seed.elapsed().as_secs_f64();
        ckpt_fields.insert("seed_wall_secs".into(), serde_json::json!((seed_secs * 100.0).round() / 100.0));
        ckpt_fields.insert("seeded_episode_rows_total_incl_fact_evidence".into(), serde_json::json!(seeded_eps_total));
        ckpt_fields.insert("seeded_fact_revision_rows".into(), serde_json::json!(seeded_fact_rows));
        ckpt_fields.insert("episode_vector_rows".into(), serde_json::json!(emb_episode_rows));
        ckpt_fields.insert("fact_vector_rows".into(), serde_json::json!(emb_fact_rows));
        ckpt_fields.insert("vector_dim".into(), serde_json::json!(engine.current_embedder().profile().dim));
        write_ckpt("seed_done", &ckpt_fields);

        // Build fixed query set from actual indexed vocabulary (hot keywords + selective tokens).
        let mut rng = XorShift64(0xBEE0 + size as u64);
        let mut queries: Vec<String> = Vec::new();
        for i in 0..200usize {
            let q = match i % 5 {
                0 => "星桥网关熔断阈值".to_string(),
                1 => "ERR_CONN_RESET_402".to_string(),
                2 => format!("worker node-{} reported transient timeout", rng.below(200)),
                3 => format!("bench_attr_{} value_{}", rng.below(32), rng.below(20000)),
                _ => format!("中文偏好记录 {kind} 第 {idx} 项配置", kind = ["coffee_brew", "timeout_ms", "deploy_region"][i % 3], idx = rng.below(9000)),
            };
            queries.push(q);
        }

        // Measure real remember throughput (2000 sequential writes via tool interface).
        let n_writes = 2000usize;
        let t_w = Instant::now();
        let mut w_times = Vec::with_capacity(n_writes);
        for i in 0..n_writes {
            let t0 = Instant::now();
            engine.execute_tool(&auth, "memtrace_remember", &json!({
                "kind": "episode", "content": synth_episode_text(&mut rng, 9_000_000 + i),
            })).await.unwrap();
            w_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let write_secs = t_w.elapsed().as_secs_f64();
        engine.db().checkpoint_wal_truncate().await.unwrap();
        ckpt_fields.insert("remember_write_ops_per_sec".into(), serde_json::json!((n_writes as f64 / write_secs.max(0.001) * 10.0).round() / 10.0));
        ckpt_fields.insert("remember_write_latency_ms".into(), summary_stats(w_times.clone()));
        write_ckpt("remember_done", &ckpt_fields);

        let bm25 = measure_queries(&engine, QueryKind::Bm25, "bm25", args.samples, &queries).await;
        let dense = measure_queries(&engine, QueryKind::Dense, "dense", args.samples, &queries).await;
        let all_ch = measure_queries(&engine, QueryKind::All, "all_channels", args.samples, &queries).await;
        let ctx = measure_queries(&engine, QueryKind::Context, "context_pack", args.samples, &queries).await;

        // Isolate pure SQL vector BLOB cursor + dot scan time on episode vectors.
        let qvec = engine.current_embedder().embed(&["星桥网关熔断阈值".to_string()]).await.unwrap().into_iter().next().unwrap();
        let prof = engine.current_embedder().profile();
        let vec_dim_report = prof.dim;
        let pure_vec_scan_ms: f64 = engine.db().read(move |conn| -> LocalResult<f64> {
            let mut best: Vec<(f32, String)> = Vec::new();
            let mut times = Vec::new();
            for _ in 0..10 {
                let t0 = Instant::now();
                let mut stmt = conn.prepare("SELECT item_id, vector_le_f32 FROM embeddings WHERE item_kind='episode' AND model_profile_id=?1 AND model_fingerprint=?2 AND dim=?3")?;
                let mut qit = stmt.query(rusqlite::params![prof.model_profile_id, prof.fingerprint_sha256, prof.dim as i64])?;
                best.clear();
                while let Some(row) = qit.next()? {
                    let id: String = row.get(0)?;
                    if let Ok(rusqlite::types::ValueRef::Blob(b)) = row.get_ref(1) {
                        if let Some(d) = memtrace_personal::embed::dot_le_blob(b, &qvec) {
                            if d > 0.05 { best.push((d, id)); }
                        }
                    }
                }
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            Ok(pct(&times, 0.5))
        }).await.unwrap();

        ckpt_fields.insert("recall_bm25_only".into(), bm25.clone());
        ckpt_fields.insert("recall_dense_only".into(), dense.clone());
        ckpt_fields.insert("recall_all_channels_no_model_http".into(), all_ch.clone());
        ckpt_fields.insert("context_pack_assembly_no_model_http".into(), ctx.clone());
        ckpt_fields.insert("dense_episode_vector_blob_scan_only_ms".into(), serde_json::json!((pure_vec_scan_ms * 100.0).round() / 100.0));
        ckpt_fields.insert("memory_db_size_mb".into(), serde_json::json!((std::fs::metadata(root.join("memory.db")).map(|m| m.len() as f64).unwrap_or(0.0) / 1048576.0 * 100.0).round() / 100.0));
        write_ckpt("queries_done", &ckpt_fields);

        let substep_prof = measure_substep_profile(&engine, &queries).await;
        ckpt_fields.insert("recall_substep_profile_ms".into(), substep_prof.clone());
        write_ckpt("substep_profile_done", &ckpt_fields);

        engine.db().checkpoint_wal_truncate().await.unwrap();
        let db_bytes = std::fs::metadata(root.join("memory.db")).map(|m| m.len()).unwrap_or(0);

        if args.profile_only {
            let partial = json!({
                "label": args.label,
                "profile_only": true,
                "target_episodes": size,
                "seeded_episode_rows_total_incl_fact_evidence": seeded_eps_total,
                "seeded_fact_revision_rows": seeded_fact_rows,
                "episode_vector_rows": emb_episode_rows,
                "fact_vector_rows": emb_fact_rows,
                "seed_wall_secs": (seed_secs * 100.0).round() / 100.0,
                "remember_write_ops_per_sec": (n_writes as f64 / write_secs.max(0.001) * 10.0).round() / 10.0,
                "remember_write_latency_ms": summary_stats(w_times),
                "recall_bm25_only": bm25,
                "recall_dense_only": dense,
                "recall_all_channels_no_model_http": all_ch,
                "context_pack_assembly_no_model_http": ctx,
                "dense_episode_vector_blob_scan_only_ms": (pure_vec_scan_ms * 100.0).round() / 100.0,
                "recall_substep_profile_ms": substep_prof,
                "process_anon_mb_end": anon_mb(),
            });
            std::fs::write(&args.out, serde_json::to_string_pretty(&json!({"sizes": [partial]})).unwrap()).unwrap();
            eprintln!("[bench:{}] profile-only wrote {}", args.label, args.out.display());
            return;
        }

        // Cold-start & MCP stdio roundtrip on snapshot copy of this size.
        let snap = create_online_snapshot(&engine).await.unwrap();
        let snap_name = snap["snapshot"]["file_name"].as_str().unwrap_or("").to_string();
        let snap_path = root.join("backups").join(snap_name);
        ckpt_fields.insert("memory_db_size_mb".into(), serde_json::json!((db_bytes as f64 / 1048576.0 * 100.0).round() / 100.0));
        write_ckpt("snapshot_done", &ckpt_fields);
        let cold_stdio = measure_cold_start_and_stdio(&bin, &snap_path, &args.work_root.join(format!("cold_{size}")), &queries).await;
        ckpt_fields.insert("cold_start_and_stdio".into(), cold_stdio.clone());
        ckpt_fields.insert("process_peak_rss_hwm_mb".into(), serde_json::json!((read_self_hwm_kb() as f64 / 1024.0 * 10.0).round() / 10.0));
        write_ckpt("cold_stdio_done", &ckpt_fields);

        let rss_before_export = (read_self_rss_kb() as f64 / 1024.0 * 10.0).round() / 10.0;
        let anon_before_export = anon_mb();
        let mut export_import_json = json!({"skipped": true});
        if size <= args.export_import_max_size && !args.skip_export_import {
            let t_e = Instant::now();
            match export_personal_bundle(&engine, &PersonalExportOptions::default()).await {
                Ok((bundle, extra)) => {
                    let pkg_bytes = pack_export_files(&bundle.files, false, None, &[]).unwrap();
                    let export_ms = t_e.elapsed().as_secs_f64() * 1000.0;
                    let pkg_mb = (pkg_bytes.len() as f64 / 1048576.0 * 100.0).round() / 100.0;
                    let kid = extra["signer"]["key_id"].as_str().unwrap_or("").to_string();
                    let rss_after_export = (read_self_rss_kb() as f64 / 1024.0 * 10.0).round() / 10.0;
                    let anon_after_export = anon_mb();
                    let mut ep_tmp = serde_json::Map::new();
                    ep_tmp.insert("skipped".into(), serde_json::json!(false));
                    ep_tmp.insert("stage".into(), serde_json::json!("export_pack_done"));
                    ep_tmp.insert("package_bytes_mb".into(), serde_json::json!(pkg_mb));
                    ep_tmp.insert("export_pack_ms".into(), serde_json::json!((export_ms * 10.0).round() / 10.0));
                    ep_tmp.insert("rss_after_export_mb".into(), serde_json::json!(rss_after_export));
                    ep_tmp.insert("anon_mb_after_export".into(), serde_json::json!(anon_after_export));
                    ckpt_fields.insert("export_import_vectors".into(), Value::Object(ep_tmp));
                    write_ckpt("export_pack_done", &ckpt_fields);
                    drop(bundle);
                    let dst_root = args.work_root.join(format!("import_dst_{size}"));
                    let dst_eng = PersonalEngine::open(&dst_root, false).await.unwrap();
                    let dst_auth = PersonalAuth::local_owner(dst_eng.tenant_id(), false).unwrap();
                    let opts_imp = ImportPlanOptions { trusted_key_ids: vec![kid], ..Default::default() };
                    let t_p = Instant::now();
                    let plan_res = plan_import_from_bytes(&dst_eng, &pkg_bytes, &opts_imp, true).await;
                    let plan_ms = t_p.elapsed().as_secs_f64() * 1000.0;
                    drop(pkg_bytes);
                    if let Ok(pl) = &plan_res {
                        let mut ep_tmp = serde_json::Map::new();
                        ep_tmp.insert("skipped".into(), serde_json::json!(false));
                        ep_tmp.insert("stage".into(), serde_json::json!("import_plan_done"));
                        ep_tmp.insert("package_bytes_mb".into(), serde_json::json!(pkg_mb));
                        ep_tmp.insert("export_pack_ms".into(), serde_json::json!((export_ms * 10.0).round() / 10.0));
                        ep_tmp.insert("import_plan_ms".into(), serde_json::json!((plan_ms * 10.0).round() / 10.0));
                        ep_tmp.insert("anon_mb_before_export".into(), serde_json::json!(anon_before_export));
                        ep_tmp.insert("anon_mb_after_export".into(), serde_json::json!(anon_after_export));
                        ep_tmp.insert("vector_mode".into(), pl["report"]["vector_restore"]["mode"].clone());
                        ckpt_fields.insert("export_import_vectors".into(), Value::Object(ep_tmp));
                        write_ckpt("import_plan_done", &ckpt_fields);
                    }
                    match plan_res {
                        Ok(plan) => {
                            let pid = uuid::Uuid::parse_str(plan["import_plan_id"].as_str().unwrap()).unwrap();
                            let ph = plan["plan_hash"].as_str().unwrap().to_string();
                            let t_i = Instant::now();
                            let exec_res = execute_import_plan(&dst_eng, &dst_auth, pid, &ph).await;
                            let exec_ms = t_i.elapsed().as_secs_f64() * 1000.0;
                            let rss_after_import = (read_self_rss_kb() as f64 / 1024.0 * 10.0).round() / 10.0;
                            let anon_after_import = anon_mb();
                            match exec_res {
                                Ok(rec) => {
                                    export_import_json = json!({
                                        "skipped": false,
                                        "ok": true,
                                        "package_bytes_mb": pkg_mb,
                                        "export_pack_ms": (export_ms * 10.0).round() / 10.0,
                                        "import_plan_ms": (plan_ms * 10.0).round() / 10.0,
                                        "import_execute_ms": (exec_ms * 10.0).round() / 10.0,
                                        "import_status": rec["status"],
                                        "export_stage_anon_mb": extra["stage_anon_mb"],
                                        "vector_mode": plan["report"]["vector_restore"]["mode"],
                                        "rss_before_export_mb": rss_before_export,
                                        "rss_after_export_mb": rss_after_export,
                                        "rss_after_import_mb": rss_after_import,
                                        "anon_mb_before_export": anon_before_export,
                                        "anon_mb_after_export": anon_after_export,
                                        "anon_mb_after_import": anon_after_import,
                                    });
                                }
                                Err(e) => {
                                    export_import_json = json!({"skipped": false, "ok": false, "stage": "import_execute", "error": format!("{e}"), "rss_after_export_mb": rss_after_export});
                                }
                            }
                        }
                        Err(e) => {
                            export_import_json = json!({"skipped": false, "ok": false, "stage": "import_plan", "error": format!("{e}"), "package_bytes_mb": pkg_mb, "rss_after_export_mb": rss_after_export});
                        }
                    }
                    dst_eng.db().barrier().await.ok();
                    drop(dst_eng);
                }
                Err(e) => {
                    export_import_json = json!({"skipped": false, "ok": false, "stage": "export", "error": format!("{e}")});
                }
            }
        }

        let (cg_anon_mb, cg_file_mb) = read_cgroup_mem_stat_mb();
        let size_report = json!({
            "recall_substep_profile_ms": substep_prof,
            "label": args.label,
            "target_episodes": size,
            "target_episodes_requested": size,
            "seeded_episode_rows_total_incl_fact_evidence": seeded_eps_total,
            "seeded_fact_revision_rows": seeded_fact_rows,
            "episode_vector_rows": emb_episode_rows,
            "fact_vector_rows": emb_fact_rows,
            "vector_dim": vec_dim_report,
            "seed_wall_secs": (seed_secs * 100.0).round() / 100.0,
            "seed_rows_per_sec_approx": ((size as f64 / seed_secs.max(0.001)) * 10.0).round() / 10.0,
            "remember_write_n": n_writes,
            "remember_write_ops_per_sec": (n_writes as f64 / write_secs.max(0.001) * 10.0).round() / 10.0,
            "remember_write_latency_ms": summary_stats(w_times),
            "recall_bm25_only": bm25,
            "recall_dense_only": dense,
            "recall_all_channels_no_model_http": all_ch,
            "context_pack_assembly_no_model_http": ctx,
            "dense_episode_vector_blob_scan_only_ms": (pure_vec_scan_ms * 100.0).round() / 100.0,
            "memory_db_size_mb": (db_bytes as f64 / 1048576.0 * 100.0).round() / 100.0,
            "process_peak_rss_hwm_mb": (read_self_hwm_kb() as f64 / 1024.0 * 10.0).round() / 10.0,
            "process_anon_mb_end": anon_mb(),
            "process_rss_mb_end": (read_self_rss_kb() as f64 / 1024.0 * 10.0).round() / 10.0,
            "cgroup_anon_mb_end": cg_anon_mb,
            "cgroup_file_cache_mb_end": cg_file_mb,
            "cold_start_and_stdio": cold_stdio,
            "export_import_vectors": export_import_json,
        });
        eprintln!("[bench:{}] size={size} summary: {}", args.label, serde_json::to_string(&size_report).unwrap());
        all_results.push(size_report);
        let partial_doc = json!({"label": args.label, "completed_sizes": all_results.len(), "sizes": all_results, "last_completed_stage": "all_sizes_done", "completed_size": true});
        let _ = std::fs::write(&args.out, serde_json::to_string_pretty(&partial_doc).unwrap_or_default());

        engine.db().barrier().await.unwrap();
        drop(engine);
        // Clean large seeded DB files for previous sizes to keep disk usage modest, except last size.
        if size != *args.sizes.last().unwrap() {
            std::fs::remove_dir_all(&root).ok();
        }
    }

    let report = json!({
        "label": args.label,
        "timestamp_utc": memtrace_personal::db::now_micros(),
        "rustc_version": option_env!("RUSTC_VERSION").unwrap_or("see cargo build release"),
        "profile_note": "cargo --release (memtrace-personal Cargo.toml: opt-level=3, lto='thin', codegen-units=16)",
        "work_root": args.work_root.display().to_string(),
        "sizes": all_results,
    });
    if let Some(parent) = args.out.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(&args.out, serde_json::to_string_pretty(&report).unwrap()).unwrap();
    eprintln!("[bench:{}] wrote report to {}", args.label, args.out.display());
}
