#!/usr/bin/env python3
"""HNSW Recall@20 gate and partial-index parameter calibration on real bge-m3 embedding distribution.

Embeds real English conversation turns sampled from LongMemEval via a live OpenAI-compatible
embedding endpoint (default local bge-m3 INT8 server on 127.0.0.1:18771), inserts them into
`embeddings_mp_default` on a clean benchmark database, and compares:
  - shared HNSW (`m=16, ef_construction=64` from migrations) at ef_search in {40,64,128,256,512}
    under strict_order and relaxed_order;
  - dedicated partial HNSW (`WHERE space_id=<large>`) built via MemTrace's real worker online build
    (`POST /v1/worker/run` processing `build_space_hnsw_partial` jobs enqueued by large-space recall),
    at m=32/ef_construction=128 (MemTrace production default) and ef_search in {64,128,256,512}.

Measures Recall@20 vs exact seqscan ground truth (held-out real query turns NOT inserted into DB),
latency p50/p95 (SQL `EXPLAIN ANALYZE` execution time or client wall time recorded explicitly),
actual index usage from `EXPLAIN`, build wall time and `pg_relation_size` storage footprint.

Usage:
  python scripts/real_embed_hnsw_bench.py \
    --pg-dsn "host=127.0.0.1 port=15417 user=postgres password=postgres dbname=mt_hnsw_real" \
    --memtrace-url http://127.0.0.1:18767 --token <bearer> \
    --emb-url http://127.0.0.1:18771/v1 --large-vectors 30000 --normal-vectors 10000 --queries 48 \
    --report benchmarks/hnsw-real-embeddings.json
"""
import argparse
import hashlib
import json
import random
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path

import httpx
import psycopg2

GATE_RECALL20_MIN = 0.95
GATE_P95_MS_MAX = 35.0


def sha_tag(text: str) -> str:
    return "sha256:" + hashlib.sha256(text.encode("utf-8")).hexdigest()


def embed_batch(emb_url, texts, timeout=120):
    with httpx.Client(timeout=timeout, trust_env=False) as c:
        for attempt in range(4):
            try:
                r = c.post(emb_url.rstrip("/") + "/embeddings", json={"model": "bge-m3", "input": texts})
                if r.status_code < 400:
                    data = sorted(r.json()["data"], key=lambda d: d["index"])
                    return [x["embedding"] for x in data]
            except httpx.TransportError:
                pass
            time.sleep(0.5 * (attempt + 1))
        raise RuntimeError(f"embed failed after retries at {emb_url}")


def vec_lit(v):
    return "[" + ",".join(f"{x:.6f}" for x in v) + "]"


def collect_turns(dataset_path, total_needed):
    raw = json.loads(Path(dataset_path).read_text(encoding="utf-8"))
    rng = random.Random(20261225)
    for min_len, max_len in ((120, 900), (60, 1500), (20, 3000)):
        texts = []
        for item in raw:
            for turns in item["haystack_sessions"]:
                for t in turns:
                    c = (t.get("content") or "").strip()
                    if min_len <= len(c) <= max_len:
                        texts.append(c)
        rng.shuffle(texts)
        seen = set()
        uniq = []
        for t in texts:
            h = hashlib.sha256(t.encode("utf-8")).hexdigest()
            if h not in seen:
                seen.add(h)
                uniq.append(t)
        if len(uniq) >= total_needed:
            return uniq[:total_needed]
    raise RuntimeError(f"not enough unique real turns in dataset: have {len(uniq)}, need {total_needed}")


def explain_top20(cur, sid, prof, qlit, top_k=20):
    sql = (
        "SELECT source_item_id FROM embeddings_mp_default "
        "WHERE space_id=%s AND model_profile_id=%s AND source_item_id IS NOT NULL "
        "ORDER BY embedding <=> %s::vector ASC LIMIT %s"
    )
    t_q = time.perf_counter()
    cur.execute("EXPLAIN (ANALYZE, COSTS OFF) " + sql, (sid, prof, qlit, top_k))
    wall_ms = (time.perf_counter() - t_q) * 1000.0
    plan_lines = [r[0] for r in cur.fetchall()]
    plan_txt = "\n".join(plan_lines)
    exec_ms = None
    for ln in plan_lines:
        if "Execution Time:" in ln:
            exec_ms = float(ln.split("Execution Time:")[1].strip().rstrip(" ms"))
    if exec_ms is None:
        exec_ms = wall_ms
    cur.execute(sql, (sid, prof, qlit, top_k))
    ids = [str(r[0]) for r in cur.fetchall()]
    return ids, exec_ms, plan_txt


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--pg-dsn", required=True)
    ap.add_argument("--memtrace-url", default="http://127.0.0.1:18766")
    ap.add_argument("--token", default="sdk-owner-token-abcdef1234567890")
    ap.add_argument("--emb-url", default="http://127.0.0.1:18771/v1")
    ap.add_argument("--dataset", default=str(Path.home() / ".cache" / "memtrace-bench" / "ms_longmemeval_s_cleaned.json"))
    ap.add_argument("--large-vectors", type=int, default=30000)
    ap.add_argument("--normal-vectors", type=int, default=10000)
    ap.add_argument("--normal-spaces", type=int, default=200)
    ap.add_argument("--queries", type=int, default=48)
    ap.add_argument("--report", default="benchmarks/hnsw-real-embeddings.json")
    args = ap.parse_args()

    t0 = time.monotonic()
    report = {
        "suite": "HNSW Recall@20 and partial HNSW calibration on real bge-m3 embeddings",
        "dataset_source": "Real conversation turns from LongMemEval s_cleaned embedded by local bge-m3 INT8 (dim=1024, CLS pooling, L2-normalized)",
        "embedding_endpoint": args.emb_url,
        "parameters": {
            "large_vectors": args.large_vectors,
            "normal_vectors": args.normal_vectors,
            "normal_spaces": args.normal_spaces,
            "queries_held_out": args.queries,
            "local_gate_recall20_min": GATE_RECALL20_MIN,
            "local_gate_p95_ms_max": GATE_P95_MS_MAX,
        },
        "started_at": datetime.now(timezone.utc).isoformat(),
    }

    total_needed = args.large_vectors + args.normal_vectors + args.queries
    print(f"sampling {total_needed} real turns...", flush=True)
    texts = collect_turns(args.dataset, total_needed)
    large_texts = texts[:args.large_vectors]
    normal_texts = texts[args.large_vectors:args.large_vectors + args.normal_vectors]
    query_texts = texts[-args.queries:]

    print(f"embedding {len(large_texts)} large-space vectors via {args.emb_url}...", flush=True)
    t_e = time.monotonic()
    large_embs = []
    bsz = 64
    for s in range(0, len(large_texts), bsz):
        large_embs.extend(embed_batch(args.emb_url, large_texts[s:s + bsz]))
        if (s // bsz) % 100 == 99:
            print(f"  embedded {min(len(large_texts), s+bsz)}/{len(large_texts)} ({time.monotonic()-t_e:.0f}s)", flush=True)
    report["large_embedding_seconds"] = round(time.monotonic() - t_e, 1)

    t_ne = time.monotonic()
    normal_embs = []
    for s in range(0, len(normal_texts), bsz):
        normal_embs.extend(embed_batch(args.emb_url, normal_texts[s:s + bsz]))
    query_embs = []
    for s in range(0, len(query_texts), bsz):
        query_embs.extend(embed_batch(args.emb_url, query_texts[s:s + bsz]))
    report["other_embedding_seconds"] = round(time.monotonic() - t_ne, 1)

    conn = psycopg2.connect(args.pg_dsn)
    conn.autocommit = True

    # Get tenant_id and profile defaults from spaces (or create a dedicated space via HTTP)
    http = httpx.Client(base_url=args.memtrace_url.rstrip("/"), headers={"Authorization": f"Bearer {args.token}"}, timeout=120, trust_env=False)
    # Ensure DB has tables migrated; caller runs `memtrace migrate` before this script.
    large_sid = http.post("/v1/spaces", json={"space_kind": "domain_knowledge"}).json()["space_id"]
    normal_sids = [http.post("/v1/spaces", json={"space_kind": "domain_knowledge"}).json()["space_id"] for _ in range(args.normal_spaces)]

    with conn.cursor() as cur:
        cur.execute("SELECT tenant_id FROM spaces WHERE space_id=%s", (large_sid,))
        tenant_id = str(cur.fetchone()[0])
        cur.execute("SELECT model_profile_id FROM embeddings_mp_default LIMIT 1")
        # Use fixed benchmark profile id matching server bge-m3 profile (`emb-bge-m3`) so recall dense queries use same profile
        prof = "emb-bge-m3"

    report["large_space_id"] = large_sid
    prof = "emb-bge-m3"

    print(f"inserting {args.large_vectors} large-space vectors...", flush=True)
    t_ins = time.monotonic()
    large_iids = [str(uuid.uuid4()) for _ in range(len(large_texts))]
    rng = random.Random(42)
    with conn.cursor() as cur:
        cur.execute("SET maintenance_work_mem = '512MB'")
        for start in range(0, len(large_texts), 500):
            end = min(len(large_texts), start + 500)
            sids_l = [large_sid] * (end - start)
            shas = [sha_tag(t + str(i)) for i, t in enumerate(large_texts[start:end])]
            lits = [vec_lit(v) for v in large_embs[start:end]]
            iids = large_iids[start:end]
            cur.execute(
                "INSERT INTO embeddings_mp_default (tenant_id, space_id, model_profile_id, rep_kind, content_sha256, embedding, source_item_id, source_item_kind) "
                "SELECT %s::uuid, t.sid::uuid, %s, 'fact_text', t.sha, t.emb::vector, t.iid::uuid, 'assertion_revision' "
                "FROM unnest(%s::text[], %s::text[], %s::text[], %s::text[]) AS t(sid, sha, emb, iid)",
                (tenant_id, prof, sids_l, shas, lits, iids),
            )
    print(f"normal space vectors inserting {args.normal_vectors} across {args.normal_spaces} spaces...", flush=True)
    with conn.cursor() as cur:
        for start in range(0, len(normal_texts), 500):
            end = min(len(normal_texts), start + 500)
            n = end - start
            sids_n = [normal_sids[(start + j) % len(normal_sids)] for j in range(n)]
            shas = [sha_tag(normal_texts[start + j] + str(start + j)) for j in range(n)]
            lits = [vec_lit(v) for v in normal_embs[start:end]]
            iids = [str(uuid.uuid4()) for _ in range(n)]
            cur.execute(
                "INSERT INTO embeddings_mp_default (tenant_id, space_id, model_profile_id, rep_kind, content_sha256, embedding, source_item_id, source_item_kind) "
                "SELECT %s::uuid, t.sid::uuid, %s, 'fact_text', t.sha, t.emb::vector, t.iid::uuid, 'assertion_revision' "
                "FROM unnest(%s::text[], %s::text[], %s::text[], %s::text[]) AS t(sid, sha, emb, iid)",
                (tenant_id, prof, sids_n, shas, lits, iids),
            )
        cur.execute("ANALYZE embeddings_mp_default")
    report["insert_and_analyze_seconds"] = round(time.monotonic() - t_ins, 1)

    # Ground truth via exact seqscan (disable index scans)
    query_lits = [vec_lit(v) for v in query_embs]
    ground_truth = []
    with conn.cursor() as cur:
        cur.execute("SET enable_indexscan = off")
        cur.execute("SET enable_bitmapscan = off")
        cur.execute("SET enable_seqscan = on")
        for qlit in query_lits:
            cur.execute(
                "SELECT source_item_id FROM embeddings_mp_default WHERE space_id=%s AND model_profile_id=%s AND source_item_id IS NOT NULL "
                "ORDER BY embedding <=> %s::vector ASC LIMIT 20",
                (large_sid, prof, qlit),
            )
            ground_truth.append(set(str(r[0]) for r in cur.fetchall()))
        cur.execute("RESET enable_indexscan")
        cur.execute("RESET enable_bitmapscan")
        cur.execute("RESET enable_seqscan")

    # Shared HNSW sweep (migrations created idx_embeddings_default_hnsw m=16 ef_construction=64)
    shared_results = {}
    with conn.cursor() as cur:
        cur.execute("SELECT indexname, indexdef FROM pg_indexes WHERE tablename='embeddings_mp_default_p0' OR schemaname='public'")
        report["existing_indexes_before_partial"] = [{"name": r[0], "def": r[1][:200]} for r in cur.fetchall()]
        cur.execute(
            "SELECT c.relname FROM pg_class c JOIN pg_index ix ON ix.indexrelid=c.oid "
            "JOIN pg_am am ON am.oid=c.relam WHERE am.amname='hnsw' AND c.relkind='i'"
        )
        hnsw_index_names = [r[0] for r in cur.fetchall()]

        for mode in ("strict_order", "relaxed_order"):
            for ef in (40, 64, 128, 256, 512):
                recalls = []
                times = []
                plans = []
                cur.execute("RESET enable_seqscan")
                cur.execute("SELECT set_config('hnsw.iterative_scan', %s, false)", (mode,))
                cur.execute("SELECT set_config('hnsw.ef_search', %s, false)", (str(ef),))
                for i, qlit in enumerate(query_lits):
                    ids, ex_ms, plan = explain_top20(cur, large_sid, prof, qlit, 20)
                    rec = len(set(ids) & ground_truth[i]) / max(1, len(ground_truth[i]))
                    recalls.append(rec)
                    times.append(ex_ms if ex_ms is not None else 0.0)
                    plans.append(plan)
                st = sorted(times)
                used_hnsw = sum(1 for p in plans if any(n in p for n in hnsw_index_names))
                shared_results[f"{mode}_ef{ef}"] = {
                    "recall_at_20": round(sum(recalls) / len(recalls), 4),
                    "exec_p50_ms": round(st[len(st) // 2], 2),
                    "exec_p95_ms": round(st[min(len(st) - 1, int(len(st) * 0.95))], 2),
                    "queries_using_hnsw_plan": used_hnsw,
                    "sample_plan_first_lines": [ln for ln in plans[0].splitlines() if "Scan" in ln][:3],
                }
                print(f"shared {mode} ef={ef}: {shared_results[f'{mode}_ef{ef}']['recall_at_20']} p95={shared_results[f'{mode}_ef{ef}']['exec_p95_ms']}ms", flush=True)
        cur.execute("RESET hnsw.iterative_scan")
        cur.execute("RESET hnsw.ef_search")

    report["shared_hnsw_sweep"] = shared_results

    # Enqueue build_space_hnsw_partial job with production dedupe_key shape and execute it via real HTTP worker endpoint
    with conn.cursor() as cur:
        jid = str(uuid.uuid4())
        cur.execute(
            "INSERT INTO jobs (tenant_id, space_id, job_id, kind, dedupe_key, input, max_attempts) VALUES (%s,%s,%s,'build_space_hnsw_partial',%s,%s::jsonb,3)",
            (tenant_id, large_sid, jid, f"partial_hnsw:{large_sid}", json.dumps({"space_id": large_sid})),
        )
    t_b0 = time.monotonic()
    r_w = http.post("/v1/worker/run", timeout=1800)
    report["worker_http_status"] = r_w.status_code
    report["worker_http_response"] = r_w.text[:300]
    # poll job completion (worker endpoint runs up to 128 jobs synchronously before responding)
    with conn.cursor() as cur:
        cur.execute("SELECT status, checkpoint FROM jobs WHERE job_id=%s", (jid,))
        st_row = cur.fetchone()
    report["online_partial_job_status"] = st_row[0]
    report["online_partial_job_checkpoint"] = st_row[1]
    report["online_partial_build_seconds_including_worker"] = round(time.monotonic() - t_b0, 3)

    with conn.cursor() as cur:
        cur.execute("ANALYZE embeddings_mp_default")
        cur.execute(
            "SELECT c.relname FROM pg_class c JOIN pg_index ix ON ix.indexrelid=c.oid WHERE c.relkind='I' AND c.relname LIKE 'idx_emb_hnsw_%' AND ix.indisvalid ORDER BY c.relname"
        )
        # Pick the parent index matching large_sid predicate
        cur.execute(
            "SELECT c.relname FROM pg_class c JOIN pg_index ix ON ix.indexrelid=c.oid "
            "WHERE c.relkind='I' AND ix.indisvalid AND pg_get_expr(ix.indpred, ix.indrelid) LIKE %s",
            (f"%{large_sid}%",),
        )
        r = cur.fetchone()
        partial_parent = r[0] if r else None
        report["partial_parent_index_name"] = partial_parent
        cur.execute(
            "SELECT COALESCE(SUM(pg_relation_size(c.oid)),0)::bigint FROM pg_class c JOIN pg_inherits i ON i.inhrelid=c.oid "
            "JOIN pg_class p ON p.oid=i.inhparent WHERE p.relname=%s",
            (partial_parent or "",),
        )
        report["partial_child_indexes_total_bytes"] = cur.fetchone()[0]
        cur.execute(
            "SELECT COALESCE(SUM(pg_relation_size(c.oid)),0)::bigint FROM pg_class c "
            "JOIN pg_index ix ON ix.indexrelid=c.oid JOIN pg_am am ON am.oid=c.relam "
            "WHERE am.amname='hnsw' AND c.relkind='i' AND c.relname LIKE 'embeddings_mp_default_p%_embedding_idx'"
        )
        report["shared_hnsw_index_bytes"] = cur.fetchone()[0]

    partial_results = {}
    if partial_parent:
        with conn.cursor() as cur:
            for mode in ("relaxed_order", "strict_order"):
                for ef in (64, 128, 256, 512):
                    recalls = []
                    times = []
                    used_partial = 0
                    plans = []
                    cur.execute("SELECT set_config('hnsw.iterative_scan', %s, false)", (mode,))
                    cur.execute("SELECT set_config('hnsw.ef_search', %s, false)", (str(ef),))
                    for i, qlit in enumerate(query_lits):
                        ids, ex_ms, plan = explain_top20(cur, large_sid, prof, qlit, 20)
                        rec = len(set(ids) & ground_truth[i]) / max(1, len(ground_truth[i]))
                        recalls.append(rec)
                        times.append(ex_ms if ex_ms is not None else 0.0)
                        plans.append(plan)
                        if partial_parent in plan:
                            used_partial += 1
                    st = sorted(times)
                    partial_results[f"{mode}_ef{ef}"] = {
                        "recall_at_20": round(sum(recalls) / len(recalls), 4),
                        "exec_p50_ms": round(st[len(st) // 2], 2),
                        "exec_p95_ms": round(st[min(len(st) - 1, int(len(st) * 0.95))], 2),
                        "queries_using_partial_index": used_partial,
                        "sample_plan_first_lines": [ln for ln in plans[0].splitlines() if "Scan" in ln][:4],
                    }
                    print(f"partial {mode} ef={ef}: {partial_results[f'{mode}_ef{ef}']['recall_at_20']} p95={partial_results[f'{mode}_ef{ef}']['exec_p95_ms']}ms used={used_partial}/{len(query_lits)}", flush=True)
    report["partial_hnsw_sweep"] = partial_results

    # Also test production partial index m=32/ef_construction=128 gate criterion
    prod_key = "relaxed_order_ef256"
    report["production_default_partial_gate"] = {
        "config": prod_key,
        "recall_at_20": partial_results.get(prod_key, {}).get("recall_at_20"),
        "exec_p95_ms": partial_results.get(prod_key, {}).get("exec_p95_ms"),
        "recall_gate_pass": (partial_results.get(prod_key, {}).get("recall_at_20") or 0) >= GATE_RECALL20_MIN,
        "latency_gate_pass": (partial_results.get(prod_key, {}).get("exec_p95_ms") or 1e9) <= GATE_P95_MS_MAX,
    }
    # Also best ef for partial index
    if partial_results:
        best = max(partial_results.items(), key=lambda kv: (kv[1]["recall_at_20"], -kv[1]["exec_p95_ms"]))
        report["best_partial_config"] = {"name": best[0], **best[1]}

    report["elapsed_seconds"] = round(time.monotonic() - t0, 1)
    report["finished_at"] = datetime.now(timezone.utc).isoformat()
    report["scope_boundary"] = (
        "Single local PostgreSQL 17 container on a single Docker host, real bge-m3 INT8 embeddings of real LongMemEval turns "
        "(query vectors held out from indexed turns), planner-issued EXPLAIN ANALYZE SQL times (not pure network p95). "
        "Not a 100M-scale or multi-AZ production benchmark."
    )
    Path(args.report).parent.mkdir(parents=True, exist_ok=True)
    Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"production_default_partial_gate": report["production_default_partial_gate"], "best_partial_config": report.get("best_partial_config")}, indent=2), flush=True)


if __name__ == "__main__":
    main()
