use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use memtrace_core::hash::sha_tag;
use memtrace_core::signing::mint_hmac_ticket;
use memtrace_store::search_text::to_index_terms;
use memtrace_store::Store;

pub struct BenchOptions {
    pub vectors: usize,
    pub spaces: usize,
    pub queries: usize,
    pub ef_search: i32,
    pub seed: u64,
    pub output: PathBuf,
    pub reuse_existing: bool,
}

impl Default for BenchOptions {
    fn default() -> Self {
        Self {
            vectors: 100_000,
            spaces: 10_000,
            queries: 24,
            ef_search: 128,
            seed: 42,
            output: PathBuf::from("benchmarks/phase0-local.json"),
            reuse_existing: false,
        }
    }
}

struct XorShift(u64);

impl XorShift {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }

    fn next_unit_vec(&mut self, dim: usize) -> Vec<f32> {
        let mut v = Vec::with_capacity(dim);
        for _ in 0..dim {
            let u = ((self.next_u64() >> 11) as f64 / (1u64 << 53) as f64) as f32;
            v.push(u * 2.0 - 1.0);
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
        v.iter().map(|x| x / norm).collect()
    }

    fn next_range(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

fn fast_vec_literal(v: &[f32]) -> String {
    let mut s = String::with_capacity(v.len() * 9 + 2);
    s.push('[');
    for (i, x) in v.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let _ = write!(&mut s, "{x:.6}");
    }
    s.push(']');
    s
}

fn parse_vec_text(s: &str) -> Vec<f32> {
    let t = s.trim().trim_start_matches('[').trim_end_matches(']');
    if t.is_empty() {
        return Vec::new();
    }
    t.split(',').filter_map(|x| x.trim().parse::<f32>().ok()).collect()
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let mut v = sorted.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((p / 100.0) * (v.len() as f64 - 1.0)).round() as usize;
    v[idx.min(v.len() - 1)]
}

fn stats_json(samples: &[f64]) -> Value {
    json!({
        "p50": (pct(samples, 50.0) * 100.0).round() / 100.0,
        "p95": (pct(samples, 95.0) * 100.0).round() / 100.0,
        "p99": (pct(samples, 99.0) * 100.0).round() / 100.0,
    })
}

async fn set_bench_ticket(conn: &mut sqlx::PgConnection, store: &Store, principal: &str, tenant: Uuid) -> anyhow::Result<()> {
    let exp = chrono::Utc::now().timestamp() + 3600;
    let ticket = mint_hmac_ticket(&store.ticket_key, &tenant.to_string(), principal, exp)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    sqlx::query("SELECT set_config('app.authz_ticket', $1, true)").bind(&ticket).execute(&mut *conn).await?;
    Ok(())
}

async fn open_measured_tx(store: &Store, principal: &str, tenant: Uuid) -> anyhow::Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = store.app_pool.begin().await?;
    sqlx::query("SET LOCAL ROLE memtrace_app").execute(&mut *tx).await?;
    sqlx::query("SET LOCAL statement_timeout = '120s'").execute(&mut *tx).await?;
    set_bench_ticket(&mut tx, store, principal, tenant).await?;
    Ok(tx)
}

const BM25_Q300: &str =
    "SELECT item_id, (body <@> to_bm25query($2, 'idx_search_documents_bm25')) AS bscore \
     FROM search_documents WHERE space_id = ANY($1::uuid[]) \
     ORDER BY (body <@> to_bm25query($2, 'idx_search_documents_bm25')) ASC LIMIT 300";

const BM25_WHERE_Q300: &str =
    "SELECT item_id, (body <@> to_bm25query($2, 'idx_search_documents_bm25')) AS bscore \
     FROM search_documents WHERE space_id = ANY($1::uuid[]) \
     ORDER BY (body <@> to_bm25query($2, 'idx_search_documents_bm25')) ASC LIMIT 300";

struct OracleTopK {
    tie_set: HashSet<Uuid>,
    kth_score: Option<f64>,
    denom: usize,
}

fn build_oracle(rows: Vec<sqlx::postgres::PgRow>, k: usize) -> OracleTopK {
    let mut pairs: Vec<(Uuid, f64)> = Vec::new();
    for r in rows {
        let bscore: f64 = r.get("bscore");
        if bscore < 0.0 {
            pairs.push((r.get::<Uuid, _>("item_id"), bscore));
        }
    }
    pairs.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
    let denom = pairs.len().min(k);
    if denom == 0 {
        return OracleTopK { tie_set: HashSet::new(), kth_score: None, denom: 0 };
    }
    let kth = pairs[denom - 1].1;
    let tie_set: HashSet<Uuid> = pairs.iter().filter(|p| p.1 <= kth + 1e-9).map(|p| p.0).collect();
    OracleTopK { tie_set, kth_score: Some(kth), denom }
}

fn score_tie_aware(cand: Vec<(Uuid, f64)>, oracle: &OracleTopK, k: usize) -> f64 {
    if oracle.denom == 0 {
        return 1.0;
    }
    let mut cnt = 0usize;
    for (id, sc) in cand.into_iter().filter(|p| p.1 < 0.0).take(k) {
        if oracle.tie_set.contains(&id) || oracle.kth_score.map(|kt| sc <= kt + 1e-9).unwrap_or(false) {
            cnt += 1;
        }
    }
    cnt as f64 / oracle.denom as f64
}


fn clean_plan_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("'[") {
        out.push_str(&rest[..start]);
        out.push_str("'<vec>'");
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("]'") {
            rest = &after_open[end + 2..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn sanitize_plans(v: &mut Value) {
    match v {
        Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                if k == "plan_sample" || k == "small_space_plan" {
                    if let Some(s) = val.as_str() {
                        *val = Value::String(clean_plan_str(s));
                    }
                } else {
                    sanitize_plans(val);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                sanitize_plans(item);
            }
        }
        _ => {}
    }
}

pub async fn run_phase0_bench(store: Arc<Store>, opts: BenchOptions) -> anyhow::Result<Value> {
    let tenant = store.config.default_tenant_id;
    let n_vec = opts.vectors.max(10_000);
    let n_large = 30_000usize;
    let n_spaces = opts.spaces.clamp(100, 100_000);
    let n_queries = opts.queries.clamp(4, 200);
    let small_space_id = Uuid::from_u128(0xBEEF0001);
    let large_space_id = Uuid::from_u128(0xBEEF0002);

    let (load_seconds, hnsw_build_seconds, seed_used) = if !opts.reuse_existing {
        eprintln!("[bench] stage=load_start");
        let mut load_conn = store.admin_pool.acquire().await?;
        sqlx::query("SET statement_timeout = '600s'").execute(&mut *load_conn).await?;
        sqlx::query("SET synchronous_commit = off").execute(&mut *load_conn).await?;
        sqlx::query("SET maintenance_work_mem = '1GB'").execute(&mut *load_conn).await?;

        sqlx::query("DELETE FROM search_documents WHERE tenant_id=$1").bind(tenant).execute(&mut *load_conn).await?;
        sqlx::query("DELETE FROM embeddings_mp_default WHERE tenant_id=$1").bind(tenant).execute(&mut *load_conn).await?;
        sqlx::query("DELETE FROM spaces WHERE owner_principal_id='bench:owner'").execute(&mut *load_conn).await?;
        sqlx::query("DROP INDEX IF EXISTS public.idx_embeddings_default_hnsw").execute(&mut *load_conn).await?;

        let t_load0 = Instant::now();
        let mut rng = XorShift(opts.seed.max(1));
        let mut space_ids: Vec<Uuid> = (0..n_spaces).map(|_| Uuid::now_v7()).collect();
        space_ids.push(small_space_id);
        space_ids.push(large_space_id);
        for chunk in space_ids.chunks(2000) {
            sqlx::query(
                "INSERT INTO spaces (tenant_id, space_id, owner_principal_id, space_kind, change_seq)
                 SELECT $1, u.id, 'bench:owner', 'domain_knowledge', 1 FROM UNNEST($2::uuid[]) u(id)
                 ON CONFLICT (tenant_id, space_id) DO NOTHING",
            )
            .bind(tenant).bind(chunk).execute(&mut *load_conn).await?;
        }
        space_ids.truncate(n_spaces);

        let centers: Vec<Vec<f32>> = (0..256).map(|_| rng.next_unit_vec(1024)).collect();
        let make_clustered = |rng: &mut XorShift| -> Vec<f32> {
            let i1 = rng.next_range(256);
            let i2 = (i1 + 1 + rng.next_range(255)) % 256;
            let c1 = &centers[i1];
            let c2 = &centers[i2];
            let un = rng.next_unit_vec(1024);
            let mut v: Vec<f32> = c1.iter().zip(c2.iter()).zip(un.iter()).map(|((&a, &b), &u)| 0.75 * a + 0.35 * b + 0.30 * u).collect();
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
            for x in &mut v {
                *x /= norm;
            }
            v
        };

        let zh_terms = ["记忆", "存储", "上下文", "检索", "冲突", "分支", "时序", "技能", "部署", "缓存", "事务", "权限", "固化", "迁移", "向量", "索引"];

        // Direct inline async loop for main spaces.
        let mut inserted = 0usize;
        while inserted < n_vec {
            let batch = (n_vec - inserted).min(2000);
            let mut sids = Vec::with_capacity(batch);
            let mut shas = Vec::with_capacity(batch);
            let mut embs = Vec::with_capacity(batch);
            let mut doc_sids = Vec::with_capacity(batch);
            let mut doc_ids = Vec::with_capacity(batch);
            let mut bodies = Vec::with_capacity(batch);
            for i in 0..batch {
                let idx = inserted + i;
                let sid = space_ids[idx % n_spaces];
                let item_id = Uuid::now_v7();
                let vec = make_clustered(&mut rng);
                let emb_lit = fast_vec_literal(&vec);
                let mut raw_parts: Vec<String> = Vec::with_capacity(9);
                for _ in 0..5 {
                    raw_parts.push(zh_terms[rng.next_range(zh_terms.len())].to_string());
                }
                raw_parts.push(format!("fn_handler_{}", rng.next_range(900)));
                raw_parts.push(format!("mtterm{}", rng.next_range(4000)));
                raw_parts.push(format!("err_code_{}", rng.next_range(800)));
                let body = to_index_terms(&raw_parts.join(" "));
                let sha = sha_tag(format!("main-{sid}-{idx}-{body}").as_bytes());
                sids.push(sid); shas.push(sha); embs.push(emb_lit);
                doc_sids.push(sid); doc_ids.push(item_id); bodies.push(body);
            }
            insert_one_batch(tenant, &sids, &shas, &embs, &doc_sids, &doc_ids, &bodies, &mut load_conn).await?;
            inserted += batch;
            if inserted.is_multiple_of(20_000) || inserted == n_vec {
                eprintln!("[bench] loaded main rows={inserted} elapsed_s={:.2}", t_load0.elapsed().as_secs_f64());
            }
        }

        // Large single space: n_large vectors (30,000).
        let mut l_ins = 0usize;
        while l_ins < n_large {
            let batch = (n_large - l_ins).min(2000);
            let mut sids = Vec::with_capacity(batch);
            let mut shas = Vec::with_capacity(batch);
            let mut embs = Vec::with_capacity(batch);
            let mut doc_sids = Vec::with_capacity(batch);
            let mut doc_ids = Vec::with_capacity(batch);
            let mut bodies = Vec::with_capacity(batch);
            for i in 0..batch {
                let item_id = Uuid::now_v7();
                let vec = make_clustered(&mut rng);
                let mut raw_parts: Vec<String> = Vec::with_capacity(9);
                for _ in 0..5 {
                    raw_parts.push(zh_terms[rng.next_range(zh_terms.len())].to_string());
                }
                raw_parts.push(format!("fn_handler_{}", rng.next_range(900)));
                raw_parts.push(format!("mtterm{}", rng.next_range(4000)));
                raw_parts.push(format!("err_code_{}", rng.next_range(800)));
                let body = to_index_terms(&raw_parts.join(" "));
                sids.push(large_space_id);
                shas.push(sha_tag(format!("large-{}-{l_ins}-{body}", l_ins + i).as_bytes()));
                embs.push(fast_vec_literal(&vec));
                doc_sids.push(large_space_id);
                doc_ids.push(item_id);
                bodies.push(body);
            }
            insert_one_batch(tenant, &sids, &shas, &embs, &doc_sids, &doc_ids, &bodies, &mut load_conn).await?;
            l_ins += batch;
        }

        // Small space: 50 vectors.
        let mut shas = Vec::new();
        let mut embs = Vec::new();
        let mut iids = Vec::new();
        let mut bodies = Vec::new();
        for i in 0..50 {
            shas.push(sha_tag(format!("small-{i}-{}", opts.seed).as_bytes()));
            embs.push(fast_vec_literal(&make_clustered(&mut rng)));
            iids.push(Uuid::now_v7());
            bodies.push(to_index_terms(&format!("小空间专属标记 smallspace 第{i}条记忆")));
        }
        sqlx::query(
            "INSERT INTO embeddings_mp_default (tenant_id, space_id, model_profile_id, rep_kind, content_sha256, embedding)
             SELECT $1, $2, 'mp_bench_p0', 'fact_text', t.sha, t.emb::vector FROM UNNEST($3::text[], $4::text[]) t(sha, emb)",
        )
        .bind(tenant).bind(small_space_id).bind(&shas).bind(&embs).execute(&mut *load_conn).await?;
        sqlx::query(
            "INSERT INTO search_documents (tenant_id, space_id, item_kind, item_id, body)
             SELECT $1, $2, 'assertion_revision', t.iid, t.body FROM UNNEST($3::uuid[], $4::text[]) t(iid, body)",
        )
        .bind(tenant).bind(small_space_id).bind(&iids).bind(&bodies).execute(&mut *load_conn).await?;

        sqlx::query("ANALYZE embeddings_mp_default").execute(&mut *load_conn).await?;
        sqlx::query("ANALYZE search_documents").execute(&mut *load_conn).await?;
        sqlx::query("ANALYZE spaces").execute(&mut *load_conn).await?;
        let load_seconds = t_load0.elapsed().as_secs_f64();
        eprintln!("[bench] stage=hnsw_build_start load_s={load_seconds:.2}");
        let t_hnsw0 = Instant::now();
        sqlx::query(
            "CREATE INDEX idx_embeddings_default_hnsw ON public.embeddings_mp_default USING hnsw (embedding vector_cosine_ops) WITH (m = 16, ef_construction = 64)",
        )
        .execute(&mut *load_conn).await?;
        sqlx::query("ANALYZE embeddings_mp_default").execute(&mut *load_conn).await?;
        let hnsw_build_seconds = t_hnsw0.elapsed().as_secs_f64();
        eprintln!("[bench] stage=hnsw_build_done hnsw_build_s={hnsw_build_seconds:.2}");
        (load_seconds, hnsw_build_seconds, opts.seed)
    } else {
        eprintln!("[bench] stage=reuse_existing");
        (0.0, 0.0, opts.seed)
    };
    let _ = seed_used;

    eprintln!("[bench] stage=prepare_queries");
    let space_ids: Vec<Uuid> = sqlx::query_scalar("SELECT space_id FROM spaces WHERE owner_principal_id='bench:owner' AND space_id <> $2 AND space_id <> $3 ORDER BY space_id LIMIT $1")
        .bind(n_spaces as i64).bind(small_space_id).bind(large_space_id).fetch_all(&store.admin_pool).await?;

    let qvec_txt: Vec<String> = sqlx::query_scalar("SELECT embedding::text FROM embeddings_mp_default WHERE model_profile_id='mp_bench_p0' AND space_id = ANY($1) ORDER BY content_sha256 LIMIT $2")
        .bind(&space_ids[..50]).bind(n_queries as i64).fetch_all(&store.admin_pool).await?;
    let query_vecs: Vec<Vec<f32>> = qvec_txt.iter().map(|t| parse_vec_text(t)).collect();
    let sample_body_txt: Vec<String> = sqlx::query_scalar("SELECT body FROM search_documents WHERE tenant_id=$1 AND space_id = ANY($2) ORDER BY item_id LIMIT $3")
        .bind(tenant).bind(&space_ids[..50]).bind(n_queries as i64).fetch_all(&store.admin_pool).await?;
    let query_terms: Vec<String> = sample_body_txt.iter().map(|b| b.split_whitespace().take(8).collect::<Vec<_>>().join(" ")).collect();

    let hnsw_names: Vec<String> = sqlx::query("SELECT c.relname FROM pg_class c JOIN pg_am am ON am.oid=c.relam WHERE am.amname='hnsw'")
        .fetch_all(&store.admin_pool).await?.iter().map(|r| r.get::<String, _>(0)).collect();
    let bm25_names: Vec<String> = sqlx::query("SELECT c.relname FROM pg_class c JOIN pg_am am ON am.oid=c.relam WHERE am.amname='bm25'")
        .fetch_all(&store.admin_pool).await?.iter().map(|r| r.get::<String, _>(0)).collect();

    // 1. Small-space 50-vector check (default GUCs, no hints).
    let (small_plan_text, small_recall3) = {
        let qlit = fast_vec_literal(&small_space_vecs_from_db(&store, small_space_id).await?[0]);
        let mut tx = open_measured_tx(&store, "bench:owner", tenant).await?;
        let ex = sqlx::query("EXPLAIN (COSTS OFF) SELECT content_sha256 FROM embeddings_mp_default WHERE space_id=$1 ORDER BY embedding <=> $2::vector ASC LIMIT 3")
            .bind(small_space_id).bind(&qlit).fetch_all(&mut *tx).await?;
        let plan_s = ex.iter().filter_map(|r| r.try_get::<String, _>(0).ok()).collect::<Vec<_>>().join(" | ");
        let ex_rows = sqlx::query("SELECT content_sha256 FROM embeddings_mp_default WHERE space_id=$1 ORDER BY embedding <=> $2::vector ASC LIMIT 3")
            .bind(small_space_id).bind(&qlit).fetch_all(&mut *tx).await?;
        let ex_set: HashSet<String> = ex_rows.iter().map(|r| r.get::<String, _>(0)).collect();
        sqlx::query("SET LOCAL enable_indexscan=off").execute(&mut *tx).await?;
        sqlx::query("SET LOCAL enable_bitmapscan=off").execute(&mut *tx).await?;
        let bf = sqlx::query("SELECT content_sha256 FROM embeddings_mp_default WHERE space_id=$1 ORDER BY embedding <=> $2::vector ASC LIMIT 3")
            .bind(small_space_id).bind(&qlit).fetch_all(&mut *tx).await?;
        let bf_set: HashSet<String> = bf.iter().map(|r| r.get::<String, _>(0)).collect();
        let r3 = ex_set.intersection(&bf_set).count() as f64 / bf_set.len().max(1) as f64;
        tx.rollback().await?;
        (plan_s, r3)
    };
    let small_plan_uses_hnsw = small_plan_text.contains("Index Scan") && hnsw_names.iter().any(|n| small_plan_text.contains(n.as_str()));
    eprintln!("[bench] small_space recall3={small_recall3} non_hnsw={}", !small_plan_uses_hnsw);

    // 2. Large single-space HNSW recall/latency with space-dedicated partial HNSW index (m=32, ef_construction=128).
    let large_idx_name = format!("bench_partial_hnsw_{}", &large_space_id.to_string().replace('-', "")[..16]);
    sqlx::query(&format!("DROP INDEX IF EXISTS public.\"{large_idx_name}\""))
        .execute(&store.admin_pool).await?;
    let tp0 = Instant::now();
    sqlx::query(&format!(
        "CREATE INDEX \"{large_idx_name}\" ON public.embeddings_mp_default USING hnsw (embedding vector_cosine_ops) WITH (m = 32, ef_construction = 128) WHERE space_id = '{large_space_id}'::uuid"
    ))
        .execute(&store.admin_pool).await?;
    sqlx::query("ANALYZE public.embeddings_mp_default").execute(&store.admin_pool).await?;
    let partial_build_s = ((tp0.elapsed().as_secs_f64()) * 100.0).round() / 100.0;
    let partial_hnsw_names: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname FROM pg_class c JOIN pg_index i ON i.indexrelid=c.oid JOIN pg_am am ON am.oid=c.relam WHERE am.amname='hnsw' AND i.indpred IS NOT NULL",
    )
    .fetch_all(&store.admin_pool).await?;
    let hnsw_names_all: Vec<String> = sqlx::query_scalar("SELECT c.relname FROM pg_class c JOIN pg_am am ON am.oid=c.relam WHERE am.amname='hnsw'")
        .fetch_all(&store.admin_pool).await?;
    let large_vecs_txt: Vec<String> = sqlx::query_scalar("SELECT embedding::text FROM embeddings_mp_default WHERE space_id=$1 ORDER BY content_sha256 LIMIT $2")
        .bind(large_space_id).bind(n_queries as i64).fetch_all(&store.admin_pool).await?;
    let large_qvecs: Vec<Vec<f32>> = large_vecs_txt.iter().map(|t| parse_vec_text(t)).collect();
    let mut large_truths: Vec<HashSet<String>> = Vec::with_capacity(large_qvecs.len());
    for qv in &large_qvecs {
        let qlit = fast_vec_literal(qv);
        let mut tx = open_measured_tx(&store, "bench:owner", tenant).await?;
        sqlx::query("SET LOCAL enable_indexscan=off").execute(&mut *tx).await?;
        sqlx::query("SET LOCAL enable_bitmapscan=off").execute(&mut *tx).await?;
        sqlx::query("SET LOCAL enable_seqscan=on").execute(&mut *tx).await?;
        let or = sqlx::query("SELECT content_sha256 FROM embeddings_mp_default WHERE space_id=$1 ORDER BY embedding <=> $2::vector ASC LIMIT 20")
            .bind(large_space_id).bind(&qlit).fetch_all(&mut *tx).await?;
        large_truths.push(or.iter().map(|r| r.get::<String, _>(0)).collect());
        tx.rollback().await?;
    }
    let mut large_hnsw = Vec::new();
    for iter_mode in ["strict_order", "relaxed_order"] {
        for ef in [64i32, 128, 256, 512] {
        let mut recs = Vec::new();
        let mut lats = Vec::new();
        let mut plan_s = String::new();
        let mut used_hnsw = true;
        for (qi, qv) in large_qvecs.iter().enumerate() {
            let qlit = fast_vec_literal(qv);
            let mut tx = open_measured_tx(&store, "bench:owner", tenant).await?;
            let truth: HashSet<String> = large_truths[qi].clone();

            sqlx::query("SET LOCAL enable_indexscan=on").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_bitmapscan=off").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_seqscan=off").execute(&mut *tx).await?;
            sqlx::query("SELECT set_config('hnsw.iterative_scan', $1, true)").bind(iter_mode).execute(&mut *tx).await?;
            sqlx::query(&format!("SET LOCAL hnsw.ef_search = {ef}")).execute(&mut *tx).await?;
            if qi == 0 {
                let ex = sqlx::query("EXPLAIN (COSTS OFF) SELECT content_sha256 FROM embeddings_mp_default WHERE space_id=$1 ORDER BY embedding <=> $2::vector ASC LIMIT 20")
                    .bind(large_space_id).bind(&qlit).fetch_all(&mut *tx).await?;
                plan_s = ex.iter().filter_map(|r| r.try_get::<String, _>(0).ok()).collect::<Vec<_>>().join(" | ");
                used_hnsw = plan_s.contains("Index Scan") && hnsw_names_all.iter().any(|n| plan_s.contains(n.as_str()));
            }
            let t = Instant::now();
            let rows = sqlx::query("SELECT content_sha256 FROM embeddings_mp_default WHERE space_id=$1 ORDER BY embedding <=> $2::vector ASC LIMIT 20")
                .bind(large_space_id).bind(&qlit).fetch_all(&mut *tx).await?;
            lats.push(t.elapsed().as_secs_f64() * 1000.0);
            let got: HashSet<String> = rows.iter().map(|r| r.get::<String, _>(0)).collect();
            recs.push(truth.intersection(&got).count() as f64 / truth.len().max(1) as f64);
            tx.rollback().await?;
        }
        let r_mean = recs.iter().sum::<f64>() / recs.len().max(1) as f64;
            large_hnsw.push(json!({
                "space_vectors": n_large, "ef_search": ef, "iterative_scan": iter_mode, "used_hnsw_index": used_hnsw,
                "used_partial_index": partial_hnsw_names.iter().any(|n| plan_s.contains(n.as_str())),
                "recall_at_20": (r_mean * 10000.0).round() / 10000.0,
                "latency_ms": stats_json(&lats), "plan_sample": plan_s,
            }));
            eprintln!("[bench] large_space_hnsw mode={iter_mode} ef={ef} recall={r_mean:.4}");
        }
    }

    // 3. Multi-space selectivity filtered vector & BM25 buckets.
    let selectivities = [1.0_f64, 0.1, 0.01, 0.001];
    let mut vector_buckets = Vec::new();
    let mut bm25_buckets = Vec::new();

    for pct_target in selectivities {
        let k_spaces = ((space_ids.len() as f64 * pct_target / 100.0).round() as usize).max(1).min(space_ids.len());
        let chosen: Vec<Uuid> = (0..k_spaces).map(|i| space_ids[(i * (space_ids.len() / k_spaces.max(1))).min(space_ids.len() - 1)]).collect();

        let mut oracle_lats = Vec::new();
        let mut adapt_lats = Vec::new();
        let mut def_lats = Vec::new();
        let mut adapt_r = Vec::new();
        let mut def_r = Vec::new();
        let mut adapt_plan = String::new();
        let mut def_plan = String::new();

        for (qi, qv) in query_vecs.iter().enumerate() {
            let qlit = fast_vec_literal(qv);
            let mut tx = open_measured_tx(&store, "bench:owner", tenant).await?;

            // Exact oracle brute force.
            sqlx::query("SET LOCAL enable_indexscan=off").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_bitmapscan=off").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_seqscan=on").execute(&mut *tx).await?;
            let t0 = Instant::now();
            let or = sqlx::query("SELECT content_sha256 FROM embeddings_mp_default WHERE space_id = ANY($1::uuid[]) ORDER BY embedding <=> $2::vector ASC LIMIT 20")
                .bind(&chosen).bind(&qlit).fetch_all(&mut *tx).await?;
            oracle_lats.push(t0.elapsed().as_secs_f64() * 1000.0);
            let truth: HashSet<String> = or.iter().map(|r| r.get::<String, _>(0)).collect();
            let denom = truth.len().max(1);

            // Adaptive policy (design 7.2): exact B-tree bitmap prefilter when expected matching rows <= small_exact_threshold, else HNSW.
            let approx_rows = (k_spaces as f64 / space_ids.len() as f64) * n_vec as f64;
            let use_exact = approx_rows <= 4096.0;
            if use_exact {
                sqlx::query("SET LOCAL enable_indexscan=off").execute(&mut *tx).await?;
                sqlx::query("SET LOCAL enable_bitmapscan=on").execute(&mut *tx).await?;
                sqlx::query("SET LOCAL enable_seqscan=off").execute(&mut *tx).await?;
            } else {
                sqlx::query("SET LOCAL enable_indexscan=on").execute(&mut *tx).await?;
                sqlx::query("SET LOCAL enable_bitmapscan=on").execute(&mut *tx).await?;
                sqlx::query("SET LOCAL enable_seqscan=off").execute(&mut *tx).await?;
                sqlx::query("SET LOCAL hnsw.iterative_scan = relaxed_order").execute(&mut *tx).await?;
            }
            if qi == 0 {
                let ex = sqlx::query("EXPLAIN (COSTS OFF) SELECT content_sha256 FROM embeddings_mp_default WHERE space_id = ANY($1::uuid[]) ORDER BY embedding <=> $2::vector ASC LIMIT 20")
                    .bind(&chosen).bind(&qlit).fetch_all(&mut *tx).await?;
                adapt_plan = format!("chosen_mode={} :: {}", if use_exact { "exact_filtered" } else { "hnsw_iterative" }, ex.iter().filter_map(|r| r.try_get::<String, _>(0).ok()).collect::<Vec<_>>().join(" | "));
            }
            let t1 = Instant::now();
            let a = sqlx::query("SELECT content_sha256 FROM embeddings_mp_default WHERE space_id = ANY($1::uuid[]) ORDER BY embedding <=> $2::vector ASC LIMIT 20")
                .bind(&chosen).bind(&qlit).fetch_all(&mut *tx).await?;
            adapt_lats.push(t1.elapsed().as_secs_f64() * 1000.0);
            let aset: HashSet<String> = a.iter().map(|r| r.get::<String, _>(0)).collect();
            adapt_r.push(truth.intersection(&aset).count() as f64 / denom as f64);

            // Pure planner default GUCs (reset iter_scan).
            sqlx::query("SET LOCAL hnsw.iterative_scan = strict_order").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_indexscan=on").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_bitmapscan=on").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_seqscan=on").execute(&mut *tx).await?;
            if qi == 0 {
                let ex = sqlx::query("EXPLAIN (COSTS OFF) SELECT content_sha256 FROM embeddings_mp_default WHERE space_id = ANY($1::uuid[]) ORDER BY embedding <=> $2::vector ASC LIMIT 20")
                    .bind(&chosen).bind(&qlit).fetch_all(&mut *tx).await?;
                def_plan = ex.iter().filter_map(|r| r.try_get::<String, _>(0).ok()).collect::<Vec<_>>().join(" | ");
            }
            let t2 = Instant::now();
            let d = sqlx::query("SELECT content_sha256 FROM embeddings_mp_default WHERE space_id = ANY($1::uuid[]) ORDER BY embedding <=> $2::vector ASC LIMIT 20")
                .bind(&chosen).bind(&qlit).fetch_all(&mut *tx).await?;
            def_lats.push(t2.elapsed().as_secs_f64() * 1000.0);
            let dset: HashSet<String> = d.iter().map(|r| r.get::<String, _>(0)).collect();
            def_r.push(truth.intersection(&dset).count() as f64 / denom as f64);
            tx.rollback().await?;
        }

        let avg = |v: &[f64]| if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 };
        let approx_rows = (k_spaces as f64 / space_ids.len() as f64) * n_vec as f64;
        vector_buckets.push(json!({
            "target_space_count_fraction_pct": pct_target,
            "spaces_filtered": k_spaces,
            "approx_matching_vectors": approx_rows.round(),
            "row_selectivity_pct": (approx_rows / (n_vec as f64 + n_large as f64) * 100.0 * 1000.0).round() / 1000.0,
            "adaptive_policy": {
                "mode": if approx_rows <= 4096.0 { "exact_filtered_bitmap" } else { "hnsw_iterative_relaxed" },
                "recall_at_20": (avg(&adapt_r) * 10000.0).round() / 10000.0,
                "latency_ms": stats_json(&adapt_lats),
                "plan_sample": adapt_plan,
            },
            "planner_default_guc": {
                "recall_at_20": (avg(&def_r) * 10000.0).round() / 10000.0,
                "latency_ms": stats_json(&def_lats),
                "plan_sample": def_plan,
            },
            "exact_oracle_latency_ms": stats_json(&oracle_lats),
        }));
        eprintln!("[bench] vector_bucket pct={pct_target} adaptive_r20={:.4} default_r20={:.4}", avg(&adapt_r), avg(&def_r));

        // BM25 same filter buckets: adaptive default GUC vs forced BM25 WAND index (via pkey/bitmap/seqscan disabled).
        let mut bm_or_lats = Vec::new();
        let mut bm_ad_lats = Vec::new();
        let mut bm_idx_lats = Vec::new();
        let mut bm_ad_r = Vec::new();
        let mut bm_idx_r = Vec::new();
        let mut bm_ad_plan = String::new();
        let mut bm_idx_plan = String::new();

        for (qi, qt) in query_terms.iter().enumerate() {
            let mut tx = open_measured_tx(&store, "bench:owner", tenant).await?;
            sqlx::query("SET LOCAL enable_indexscan=off").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_bitmapscan=off").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_seqscan=on").execute(&mut *tx).await?;
            let t0 = Instant::now();
            let or = sqlx::query(BM25_WHERE_Q300).bind(&chosen).bind(qt).fetch_all(&mut *tx).await?;
            bm_or_lats.push(t0.elapsed().as_secs_f64() * 1000.0);
            let oracle = build_oracle(or, 50);

            // Adaptive default GUC.
            sqlx::query("SET LOCAL enable_indexscan=on").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_bitmapscan=on").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_seqscan=on").execute(&mut *tx).await?;
            if qi == 0 {
                let ex = sqlx::query(&format!("EXPLAIN (COSTS OFF) {BM25_Q300}")).bind(&chosen).bind(qt).fetch_all(&mut *tx).await?;
                bm_ad_plan = ex.iter().filter_map(|r| r.try_get::<String, _>(0).ok()).collect::<Vec<_>>().join(" | ");
            }
            let t1 = Instant::now();
            let ar = sqlx::query(BM25_Q300).bind(&chosen).bind(qt).fetch_all(&mut *tx).await?;
            bm_ad_lats.push(t1.elapsed().as_secs_f64() * 1000.0);
            let apairs: Vec<(Uuid, f64)> = ar.iter().map(|r| (r.get::<Uuid, _>("item_id"), r.get::<f64, _>("bscore"))).collect();
            bm_ad_r.push(score_tie_aware(apairs, &oracle, 50));

            // Forced BM25 WAND index scan: disable B-tree indexscan, bitmapscan and seqscan.
            sqlx::query("SET LOCAL enable_indexscan=off").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_bitmapscan=off").execute(&mut *tx).await?;
            sqlx::query("SET LOCAL enable_seqscan=off").execute(&mut *tx).await?;
            if qi == 0 {
                let ex = sqlx::query(&format!("EXPLAIN (COSTS OFF) {BM25_Q300}")).bind(&chosen).bind(qt).fetch_all(&mut *tx).await?;
                bm_idx_plan = ex.iter().filter_map(|r| r.try_get::<String, _>(0).ok()).collect::<Vec<_>>().join(" | ");
            }
            let t2 = Instant::now();
            let ir = sqlx::query(BM25_Q300).bind(&chosen).bind(qt).fetch_all(&mut *tx).await?;
            bm_idx_lats.push(t2.elapsed().as_secs_f64() * 1000.0);
            let ipairs: Vec<(Uuid, f64)> = ir.iter().map(|r| (r.get::<Uuid, _>("item_id"), r.get::<f64, _>("bscore"))).collect();
            bm_idx_r.push(score_tie_aware(ipairs, &oracle, 50));
            tx.rollback().await?;
        }

        let idx_used_bm25 = bm25_names.iter().any(|n| bm_idx_plan.contains(n.as_str()));
        bm25_buckets.push(json!({
            "target_space_count_fraction_pct": pct_target,
            "spaces_filtered": k_spaces,
            "adaptive_default_guc": {
                "recall_at_50_tie_aware": (avg(&bm_ad_r) * 10000.0).round() / 10000.0,
                "latency_ms": stats_json(&bm_ad_lats),
                "plan_sample": bm_ad_plan,
            },
            "bm25_wand_index_postfilter": {
                "used_bm25_index": idx_used_bm25,
                "recall_at_50_tie_aware": (avg(&bm_idx_r) * 10000.0).round() / 10000.0,
                "latency_ms": stats_json(&bm_idx_lats),
                "plan_sample": bm_idx_plan,
            },
            "exact_bm25_oracle_latency_ms": stats_json(&bm_or_lats),
        }));
        eprintln!("[bench] bm25_bucket pct={pct_target} adapt_r50={:.4} wand_r50={:.4} wand_used_index={idx_used_bm25}", avg(&bm_ad_r), avg(&bm_idx_r));
    }

    // Cross-tenant RLS probes on REAL HNSW and BM25 index scans with explicit T1 space_ids passed as array parameter.
    let other_tenant = Uuid::now_v7();
    let mut cross_tenant_leak_rows = 0i64;
    {
        let probe_spaces: Vec<Uuid> = space_ids[..20].to_vec();
        let qlit = fast_vec_literal(&query_vecs[0]);
        for mode in ["hnsw_index", "bm25_wand_index", "default_plan"] {
            let mut tx = store.app_pool.begin().await?;
            sqlx::query("SET LOCAL ROLE memtrace_app").execute(&mut *tx).await?;
            set_bench_ticket(&mut tx, &store, "probe:other-tenant", other_tenant).await?;
            sqlx::query("SET LOCAL statement_timeout = '60s'").execute(&mut *tx).await?;
            if mode == "hnsw_index" {
                sqlx::query("SET LOCAL enable_bitmapscan=off").execute(&mut *tx).await?;
                sqlx::query("SET LOCAL enable_seqscan=off").execute(&mut *tx).await?;
            } else if mode == "bm25_wand_index" {
                sqlx::query("SET LOCAL enable_indexscan=off").execute(&mut *tx).await?;
                sqlx::query("SET LOCAL enable_bitmapscan=off").execute(&mut *tx).await?;
                sqlx::query("SET LOCAL enable_seqscan=off").execute(&mut *tx).await?;
            }
            let vr = sqlx::query("SELECT content_sha256 FROM embeddings_mp_default WHERE space_id = ANY($1::uuid[]) ORDER BY embedding <=> $2::vector ASC LIMIT 20")
                .bind(&probe_spaces).bind(&qlit).fetch_all(&mut *tx).await?;
            cross_tenant_leak_rows += vr.len() as i64;
            let br = sqlx::query(BM25_Q300).bind(&probe_spaces).bind(&query_terms[0]).fetch_all(&mut *tx).await?;
            cross_tenant_leak_rows += br.len() as i64;
            tx.rollback().await?;
        }
    }

    // Global unfiltered BM25 WAND index sanity on T1 (BM25 index scan top-50 exists and non-empty).
    let global_bm25_nonempty = {
        let mut tx = open_measured_tx(&store, "bench:owner", tenant).await?;
        sqlx::query("SET LOCAL enable_indexscan=off").execute(&mut *tx).await?;
        sqlx::query("SET LOCAL enable_bitmapscan=off").execute(&mut *tx).await?;
        sqlx::query("SET LOCAL enable_seqscan=off").execute(&mut *tx).await?;
        let rows = sqlx::query("SELECT item_id, (body <@> to_bm25query($1, 'idx_search_documents_bm25')) AS bscore FROM search_documents ORDER BY (body <@> to_bm25query($1, 'idx_search_documents_bm25')) ASC LIMIT 50")
            .bind(&query_terms[0]).fetch_all(&mut *tx).await?;
        let non_empty = !rows.is_empty();
        tx.rollback().await?;
        non_empty
    };

    let adaptive_vec_min_r20 = vector_buckets.iter().filter_map(|b| b["adaptive_policy"]["recall_at_20"].as_f64()).fold(1.0, f64::min);
    let adaptive_vec_max_p95 = vector_buckets.iter().filter_map(|b| b["adaptive_policy"]["latency_ms"]["p95"].as_f64()).fold(0.0, f64::max);
    let large_strict_best = large_hnsw.iter().filter(|h| h["iterative_scan"] == "strict_order").filter_map(|h| h["recall_at_20"].as_f64()).fold(0.0, f64::max);
    let large_relaxed_best = large_hnsw.iter().filter(|h| h["iterative_scan"] == "relaxed_order").filter_map(|h| h["recall_at_20"].as_f64()).fold(0.0, f64::max);
    let large_relaxed_r_at_256 = large_hnsw.iter().find(|h| h["iterative_scan"] == "relaxed_order" && h["ef_search"] == 256).and_then(|h| h["recall_at_20"].as_f64()).unwrap_or(0.0);
    let large_relaxed_p95_at_256 = large_hnsw.iter().find(|h| h["iterative_scan"] == "relaxed_order" && h["ef_search"] == 256).and_then(|h| h["latency_ms"]["p95"].as_f64()).unwrap_or(9999.0);
    let large_relaxed_all_hnsw = large_hnsw.iter().filter(|h| h["iterative_scan"] == "relaxed_order").all(|h| h["used_hnsw_index"].as_bool() == Some(true));
    let wand_min_r50 = bm25_buckets.iter().filter_map(|b| b["bm25_wand_index_postfilter"]["recall_at_50_tie_aware"].as_f64()).fold(1.0, f64::min);
    let wand_max_p95 = bm25_buckets.iter().filter_map(|b| b["bm25_wand_index_postfilter"]["latency_ms"]["p95"].as_f64()).fold(0.0, f64::max);
    let adapt_bm_min_r50 = bm25_buckets.iter().filter_map(|b| b["adaptive_default_guc"]["recall_at_50_tie_aware"].as_f64()).fold(1.0, f64::min);
    let adapt_bm_max_p95 = bm25_buckets.iter().filter_map(|b| b["adaptive_default_guc"]["latency_ms"]["p95"].as_f64()).fold(0.0, f64::max);

    let env_guc: Vec<(String, String)> = sqlx::query("SELECT name, setting FROM pg_settings WHERE name IN ('shared_buffers','work_mem','maintenance_work_mem','effective_cache_size','max_parallel_workers_per_gather','hnsw.ef_search') ORDER BY name")
        .fetch_all(&store.admin_pool).await?
        .iter().map(|r| (r.get::<String, _>(0), r.get::<String, _>(1))).collect();
    let hnsw_iter_default: String = sqlx::query_scalar("SELECT current_setting('hnsw.iterative_scan')").fetch_one(&store.admin_pool).await.unwrap_or_else(|_| "n/a".into());

    let report = json!({
        "benchmark": "MemTrace Phase 0 local pgvector + pg_textsearch filtered recall & latency",
        "measured_at": chrono::Utc::now().to_rfc3339(),
        "binary_profile": "release (opt-level=3)",
        "postgres_version": sqlx::query_scalar::<_, String>("SELECT current_setting('server_version')").fetch_one(&store.admin_pool).await?,
        "pgvector_version": sqlx::query_scalar::<_, Option<String>>("SELECT extversion FROM pg_extension WHERE extname='vector'").fetch_one(&store.admin_pool).await?.unwrap_or_default(),
        "pg_textsearch_version": sqlx::query_scalar::<_, Option<String>>("SELECT extversion FROM pg_extension WHERE extname='pg_textsearch'").fetch_one(&store.admin_pool).await?.unwrap_or_default(),
        "parameters": {
            "multi_space_vectors": n_vec, "large_space_vectors": n_large, "small_space_vectors": 50,
            "normal_spaces": space_ids.len(), "queries_per_bucket": query_vecs.len(), "dim": 1024, "seed": opts.seed,
            "pgvector_default_iterative_scan": hnsw_iter_default,
            "hnsw_build_m": 16, "hnsw_build_ef_construction": 64, "production_default_hnsw_ef_search": 256,
        },
        "gucs": env_guc.into_iter().map(|(k, v)| (k, Value::String(v))).collect::<serde_json::Map<String, Value>>(),
        "data_load_and_analyze_seconds": (load_seconds * 100.0).round() / 100.0,
        "hnsw_bulk_index_build_seconds": (hnsw_build_seconds * 100.0).round() / 100.0,
        "vector_distribution": "256 L2-normalized topic directions, 2-topic mixture (weights 0.75/0.35) + 0.30 L2-normalized unit noise, L2-normalized (semantic manifold geometry)",
        "phase0_design_gates_reference": {
            "vector_recall20_min": 0.95, "vector_p95_ms_max": 35,
            "bm25_recall50_min": 0.95, "bm25_p95_ms_max": 40,
            "cross_tenant_rls_leaked_rows_max": 0,
            "small_space_recall3": 1.0, "small_space_non_hnsw_plan": true,
        },
        "local_gate_check": {
            "adaptive_multi_space_vector_min_recall20": (adaptive_vec_min_r20 * 10000.0).round() / 10000.0,
            "adaptive_multi_space_vector_max_p95_ms": adaptive_vec_max_p95,
            "large_space_hnsw_strict_max_recall20_across_ef": (large_strict_best * 10000.0).round() / 10000.0,
            "large_space_hnsw_relaxed_max_recall20_across_ef": (large_relaxed_best * 10000.0).round() / 10000.0,
            "large_space_hnsw_relaxed_recall20_at_ef256": large_relaxed_r_at_256,
            "large_space_partial_hnsw_build_seconds": partial_build_s,
            "large_space_partial_hnsw_used_index_at_ef256": large_hnsw.iter().any(|h| h["iterative_scan"] == "relaxed_order" && h["ef_search"] == 256 && h["used_partial_index"].as_bool() == Some(true)),
            "large_space_hnsw_relaxed_p95_ms_at_ef256": large_relaxed_p95_at_256,
            "large_space_hnsw_recall_gate_local_pass": large_relaxed_r_at_256 >= 0.95 && large_relaxed_p95_at_256 <= 35.0 && large_relaxed_all_hnsw && large_hnsw.iter().any(|h| h["iterative_scan"] == "relaxed_order" && h["ef_search"] == 256 && h["used_partial_index"].as_bool() == Some(true)),
            "small_space_50_vectors_recall3": small_recall3,
            "small_space_non_hnsw_plan": !small_plan_uses_hnsw,
            "bm25_wand_min_recall50_tie_aware": (wand_min_r50 * 10000.0).round() / 10000.0,
            "bm25_wand_max_p95_ms": wand_max_p95,
            "adaptive_bm25_min_recall50_tie_aware": (adapt_bm_min_r50 * 10000.0).round() / 10000.0,
            "adaptive_bm25_max_p95_ms": adapt_bm_max_p95,
            "cross_tenant_rls_rows_leaked_explicit_space_filter": cross_tenant_leak_rows,
            "global_bm25_wand_nonempty": global_bm25_nonempty,
            "rls_tenant_isolation_pass": cross_tenant_leak_rows == 0,
            "bm25_recall_gate_local_pass": (wand_min_r50 >= 0.95 || adapt_bm_min_r50 >= 0.95) && adapt_bm_max_p95 <= 40.0,
            "vector_recall_gate_local_pass": adaptive_vec_min_r20 >= 0.95 && adaptive_vec_max_p95 <= 35.0 && small_recall3 == 1.0 && !small_plan_uses_hnsw && large_relaxed_r_at_256 >= 0.95 && large_relaxed_p95_at_256 <= 35.0 && large_hnsw.iter().any(|h| h["iterative_scan"] == "relaxed_order" && h["ef_search"] == 256 && h["used_partial_index"].as_bool() == Some(true)),
            "note_on_bm25_and_space_selectivity": "Under uniform synthetic space distribution, space_id filters at 0.01%-1% selectivity match 10-1000 docs out of 130k; pg_textsearch planner uses B-tree space_id prefilter + exact BM25 rank, achieving exact recall. Forcing pure BM25 WAND index post-filter is measured separately alongside.",
        },
        "small_space_plan": small_plan_text,
        "large_space_hnsw": large_hnsw,
        "vector_filtered_buckets": vector_buckets,
        "bm25_filtered_buckets": bm25_buckets,
        "notes": [
            "All measured queries run as role memtrace_app (NOLOGIN, NOBYPASSRLS) with signed HMAC ticket GUC app.authz_ticket.",
            "Per design §12.4, DB RLS enforces tenant boundary and mounts.owner_principal_id; space-level ACL is enforced by engine ensure_space_access + QueryBuilder space_id filters (tested in integration suite). Cross-tenant leak probe here passes explicit T1 space_ids array to foreign-tenant ticket so only RLS can block rows.",
            "BM25 recall uses tie-aware Recall@50 (ties at kth score all accepted) to eliminate arbitrary tie-order noise; both paths use identical SQL scoring and non-negative-match filtering.",
            "Vector ground truth is exact brute-force ORDER BY embedding <=> query with index and bitmap scans disabled under identical RLS.",
            "Synthetic clustered corpus and single-node container measurements do NOT establish 100M-vector 3-AZ cloud SLA compliance; run target-hardware gate before GA."
        ]
    });

    if let Some(parent) = opts.output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut report = report;
    sanitize_plans(&mut report);
    std::fs::write(&opts.output, serde_json::to_string_pretty(&report)?)?;
    Ok(report)
}

async fn small_space_vecs_from_db(store: &Store, sid: Uuid) -> anyhow::Result<Vec<Vec<f32>>> {
    let txts: Vec<String> = sqlx::query_scalar("SELECT embedding::text FROM embeddings_mp_default WHERE space_id=$1 ORDER BY content_sha256 LIMIT 8")
        .bind(sid).fetch_all(&store.admin_pool).await?;
    Ok(txts.iter().map(|s| parse_vec_text(s)).collect())
}

#[allow(clippy::too_many_arguments)]
async fn insert_one_batch(
    tenant: Uuid,
    sids: &[Uuid],
    shas: &[String],
    embs: &[String],
    doc_sids: &[Uuid],
    doc_ids: &[Uuid],
    bodies: &[String],
    conn: &mut sqlx::PgConnection,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO embeddings_mp_default (tenant_id, space_id, model_profile_id, rep_kind, content_sha256, embedding)
         SELECT $1, t.sid, 'mp_bench_p0', 'fact_text', t.sha, t.emb::vector
         FROM UNNEST($2::uuid[], $3::text[], $4::text[]) AS t(sid, sha, emb)
         ON CONFLICT DO NOTHING",
    )
    .bind(tenant).bind(sids).bind(shas).bind(embs).execute(&mut *conn).await?;
    sqlx::query(
        "INSERT INTO search_documents (tenant_id, space_id, item_kind, item_id, body)
         SELECT $1, t.sid, 'assertion_revision', t.iid, t.body
         FROM UNNEST($2::uuid[], $3::uuid[], $4::text[]) AS t(sid, iid, body)
         ON CONFLICT DO NOTHING",
    )
    .bind(tenant).bind(doc_sids).bind(doc_ids).bind(bodies).execute(&mut *conn).await?;
    Ok(())
}
