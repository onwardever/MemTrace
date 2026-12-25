#!/usr/bin/env python3
"""Chinese long-term memory retrieval, temporal/conflict, procedural gating and LLM extraction benchmark.

Runs against a live MemTrace HTTP endpoint (`/v1/tools/{tool}` and `/v1/spaces`) using the curated
dataset `spec/benchmarks/zh_memory_bench.json`. Compares ablation strategies over the exact same
seeded spaces (controlled candidate pool):
  - `bm25_only`   -> recall channels=["bm25"]
  - `vector_only` -> recall channels=["dense"]
  - `hybrid`      -> recall channels=["bm25", "dense"]
  - `full`        -> default MemTrace recall (all channels enabled)

`psycopg2` is used ONLY to pre-insert subject `entities` rows required by structured `kind="fact"` API
writes and to read aggregate evidence/grounding statistics; all memory writes, corrections, recalls,
procedure approvals and extractions go through public MemTrace HTTP tools.

Usage:
  python scripts/retrieval_quality_bench.py \
    --url http://127.0.0.1:18766 --token <bearer> \
    --pg-dsn "host=127.0.0.1 port=15417 user=postgres password=postgres dbname=<bench_db>" \
    --label bge-m3-qwen3b --run-qa --llm-url http://127.0.0.1:18772/v1 \
    --report benchmarks/zh-quality-local.json
"""
import argparse
import json
import re
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path

import httpx
import psycopg2

STRATEGY_CHANNELS = {
    "bm25_only": ["bm25"],
    "vector_only": ["dense"],
    "hybrid": ["bm25", "dense"],
    "full": None,
}

NORM_RE = re.compile(r"[\s\W_]+", re.UNICODE)


def norm_text(s: str) -> str:
    return NORM_RE.sub("", s or "").lower()


def char_ngrams(s: str, n: int = 2):
    s = norm_text(s)
    if len(s) < n:
        return {s} if s else set()
    return {s[i:i + n] for i in range(len(s) - n + 1)}


def char_f1(a: str, b: str) -> float:
    ga, gb = char_ngrams(a), char_ngrams(b)
    if not ga or not gb:
        return 1.0 if ga == gb else 0.0
    inter = len(ga & gb)
    p, r = inter / len(ga), inter / len(gb)
    return 0.0 if p + r == 0 else round(2 * p * r / (p + r), 4)


class BenchClient:
    def __init__(self, base_url: str, token: str):
        self.http = httpx.Client(
            base_url=base_url.rstrip("/"),
            headers={"Authorization": f"Bearer {token}"},
            timeout=httpx.Timeout(360.0, connect=15.0),
            limits=httpx.Limits(max_connections=16),
            trust_env=False,
        )

    def tool(self, name: str, body: dict):
        last_err = None
        for attempt in range(3):
            t0 = time.monotonic()
            try:
                r = self.http.post(f"/v1/tools/{name}", json=body)
                dt = (time.monotonic() - t0) * 1000.0
            except httpx.TransportError as e:
                last_err = e
                time.sleep(0.25 * (attempt + 1))
                continue
            if r.status_code == 400 and "MTX-EMBEDDING-UPSTREAM" in r.text and "DIM-MISMATCH" not in r.text and attempt < 2:
                time.sleep(0.25 * (attempt + 1))
                continue
            if r.status_code >= 400:
                raise RuntimeError(f"tool {name} HTTP {r.status_code}: {r.text[:600]}")
            out = r.json()
            if isinstance(out, dict) and out.get("isError") is True:
                raise RuntimeError(f"tool {name} isError: {json.dumps(out)[:500]}")
            return out, round(dt, 2)
        raise RuntimeError(f"tool {name} failed after retries: {last_err}")

    def create_space(self, kind: str = "agent_experience") -> str:
        r = self.http.post("/v1/spaces", json={"space_kind": kind})
        if r.status_code >= 400:
            raise RuntimeError(f"create space failed {r.status_code}: {r.text[:400]}")
        out = r.json()
        return out["space_id"]

    def recall(self, sid: str, query: str, strategy: str, memory_types=None, top_k: int = 20, extra=None):
        body = {"query": query, "space_ids": [sid], "top_k": top_k}
        body["memory_types"] = memory_types or ["episodic"]
        ch = STRATEGY_CHANNELS.get(strategy)
        if ch:
            body["channels"] = ch
        if extra:
            body.update(extra)
        r, lat = self.tool("memtrace_recall", body)
        return r.get("results", []), lat


def groups_hit(results, required_groups, top_k):
    texts = [x.get("text", "") for x in results[:top_k]]
    blob = "\n".join(texts)
    return all(any(re.search(pat, blob) for pat in grp) for grp in required_groups)


def stale_hit(results, patterns, top_k, active_only=False):
    items = results[:top_k]
    if active_only:
        items = [x for x in items if x.get("status") in ("active", "corroborated")]
    blob = "\n".join(x.get("text", "") for x in items)
    return any(re.search(p, blob) for p in patterns) if patterns else False


def run_episodic(client, cases, strategies, run_qa, llm_cfg):
    strategies_list = ["bm25_only", "vector_only", "hybrid", "full"] if strategies == "default" else strategies.split(",")
    stats = {s: {"hit1": 0, "r5": 0, "r10": 0, "rr_sum": 0.0, "lat_ms": []} for s in strategies_list}
    by_cat = {}
    details = []
    seeded = []

    for case in cases:
        sid = client.create_space("agent_experience")
        ep_ids = []
        for step in case["ingest"]:
            body = {
                "kind": "episode",
                "space_id": sid,
                "content": step["content"],
                "sync": "indexed",
                "idempotency_key": uuid.uuid4().hex,
            }
            if step.get("reference_time"):
                body["reference_time"] = step["reference_time"]
            r, _ = client.tool("memtrace_remember", body)
            if r.get("episode_id"):
                ep_ids.append(r["episode_id"])
        seeded.append((case, sid, ep_ids))

        rx = re.compile(case["relevant_regex"])
        cat = case.get("category", "all")
        by_cat.setdefault(cat, {s: {"n": 0, "r5": 0.0, "mrr": 0.0} for s in strategies_list})
        for s in strategies_list:
            res, lat = client.recall(sid, case["query"], s, memory_types=["episodic"], top_k=20)
            rank = None
            for i, item in enumerate(res, 1):
                if rx.search(item.get("text", "")):
                    rank = i
                    break
            stats[s]["r5"] += 1 if (rank is not None and rank <= 5) else 0
            stats[s]["r10"] += 1 if (rank is not None and rank <= 10) else 0
            stats[s]["hit1"] += 1 if rank == 1 else 0
            stats[s]["rr_sum"] += (1.0 / rank) if rank else 0.0
            stats[s]["lat_ms"].append(lat)
            by_cat[cat][s]["n"] += 1
            by_cat[cat][s]["r5"] += 1.0 if (rank is not None and rank <= 5) else 0.0
            by_cat[cat][s]["mrr"] += (1.0 / rank) if rank else 0.0
            details.append({"id": case["id"], "strategy": s, "rank": rank})

    n = max(1, len(cases))
    summary = {}
    for s, d in stats.items():
        lats = sorted(d["lat_ms"])
        summary[s] = {
            "queries": len(cases),
            "hit_at_1": round(d["hit1"] / n, 4),
            "recall_at_5": round(d["r5"] / n, 4),
            "recall_at_10": round(d["r10"] / n, 4),
            "mrr_at_20": round(d["rr_sum"] / n, 4),
            "recall_p50_latency_ms": round(lats[len(lats) // 2], 2) if lats else None,
        }
    cat_summary = {}
    for cat, m in by_cat.items():
        cat_summary[cat] = {
            s: {"recall_at_5": round(v["r5"] / max(1, v["n"]), 4), "mrr_at_20": round(v["mrr"] / max(1, v["n"]), 4)}
            for s, v in m.items()
        }

    qa_summary = {}
    if run_qa and llm_cfg.get("url"):
        qa_strategies = ["no_memory", "bm25_only", "vector_only", "hybrid", "full"]
        qa_rows = []
        for s in qa_strategies:
            qa_rows.append({"strategy": s, "gold_hit": 0, "f1_sum": 0.0, "samples": []})
        with httpx.Client(timeout=httpx.Timeout(180.0, connect=10.0), trust_env=False) as lclient:
            for case, sid, _ep_ids in seeded:
                for row in qa_rows:
                    s = row["strategy"]
                    if s == "no_memory":
                        ctx = "（未提供任何记忆片段）"
                    else:
                        res, _ = client.recall(sid, case["query"], s, memory_types=["episodic"], top_k=5)
                        ctx = "\n".join(f"- {x.get('text', '')}" for x in res[:5]) or "（检索结果为空）"
                    prompt = (
                        "你是记忆问答助手。仅根据下面的记忆片段简短回答问题（不超过40字），不要编造；"
                        "若记忆片段中没有答案，请回答“记忆中没有”。\n\n"
                        f"记忆片段：\n{ctx}\n\n问题：{case['query']}\n\n简短答案："
                    )
                    r = lclient.post(
                        llm_cfg["url"].rstrip("/") + "/chat/completions",
                        json={"model": llm_cfg.get("model", "local-model"), "messages": [{"role": "user", "content": prompt}],
                              "temperature": 0, "max_tokens": 100, "stream": False},
                    )
                    if r.status_code >= 400:
                        raise RuntimeError(f"QA LLM HTTP {r.status_code}: {r.text[:300]}")
                    ans = r.json()["choices"][0]["message"]["content"].strip()
                    gold = case["gold_answer"]
                    hit = norm_text(gold) in norm_text(ans) or bool(re.search(case["relevant_regex"], ans))
                    f1 = char_f1(ans, gold)
                    row["gold_hit"] += 1 if hit else 0
                    row["f1_sum"] += f1
                    if len(row["samples"]) < 6:
                        row["samples"].append({"id": case["id"], "gold": gold, "answer": ans, "hit": bool(hit)})
        nq = max(1, len(seeded))
        for row in qa_rows:
            qa_summary[row["strategy"]] = {
                "questions": len(seeded),
                "gold_accuracy": round(row["gold_hit"] / nq, 4),
                "mean_char_f1": round(row["f1_sum"] / nq, 4),
                "samples": row["samples"],
            }

    return {"strategies": summary, "by_category": cat_summary, "qa": qa_summary, "details": details}


def ensure_entity(conn, space_id: str, name: str, entity_type: str = "Person") -> str:
    eid = str(uuid.uuid5(uuid.NAMESPACE_URL, f"memtrace-bench-entity:{space_id}:{name}"))
    with conn.cursor() as cur:
        cur.execute("SELECT tenant_id FROM spaces WHERE space_id=%s", (space_id,))
        row = cur.fetchone()
        if not row:
            raise RuntimeError(f"space {space_id} not in DB")
        tenant_id = str(row[0])
        cur.execute(
            "INSERT INTO entities (tenant_id, space_id, entity_id, entity_type, canonical_name) VALUES (%s,%s,%s,%s,%s) "
            "ON CONFLICT (tenant_id, space_id, entity_id) DO NOTHING",
            (tenant_id, space_id, eid, entity_type, name),
        )
    conn.commit()
    return eid


def entity_for_object(conn, space_id: str, name: str) -> str:
    return ensure_entity(conn, space_id, name, "Entity")


def run_semantic(client, cases, strategies, pg_dsn):
    strategies_list = ["bm25_only", "vector_only", "hybrid", "full", "full_include_disputed"] if strategies == "default" else strategies.split(",")
    agg = {s: {"n": 0, "hit": 0, "stale": 0, "stale_active": 0} for s in strategies_list}
    qdetails = []

    with psycopg2.connect(pg_dsn) as pg:
        for case in cases:
            sid = client.create_space("user_profile")
            subj_id = ensure_entity(pg, sid, case["subject_name"], "Person")
            case_known_at = None
            for step in case["steps"]:
                pred = step["predicate_id"]
                with pg.cursor() as cur:
                    cur.execute("SELECT value_type FROM predicate_defs WHERE space_id=%s AND predicate_id=%s", (sid, pred))
                    r = cur.fetchone()
                vtype = r[0] if r else "string"

                if step["op"] == "fact":
                    fact_obj = {"subject_entity_id": subj_id, "predicate_id": pred}
                    if vtype == "entity":
                        oid = entity_for_object(pg, sid, step["object_value"])
                        fact_obj["object_entity_id"] = oid
                    else:
                        fact_obj["object_value"] = step["object_value"]
                    if step.get("valid_from"):
                        fact_obj["valid_during"] = {"from": step["valid_from"], "to": step.get("valid_to")}
                    body = {
                        "kind": "fact",
                        "space_id": sid,
                        "content": step["content"],
                        "source_kind": step.get("source_kind", "user_direct"),
                        "fact": fact_obj,
                    }
                    if step.get("valid_from"):
                        body["reference_time"] = step["valid_from"]
                    out, _ = client.tool("memtrace_remember", body)
                    if out.get("status") not in ("committed", "duplicate_ignored"):
                        raise RuntimeError(f"unexpected fact status {out}")
                elif step["op"] == "correct":
                    insp, _ = client.tool("memtrace_inspect", {"kind": "revisions", "space_id": sid, "limit": 200})
                    recs = [x for x in insp.get("records", []) if x.get("predicate_id") == pred]
                    if not recs:
                        raise RuntimeError(f"no revision found for predicate {pred} in correct step")
                    item_id = recs[0]["assertion_id"]
                    exp_rev = recs[0]["revision_id"]
                    with pg.cursor() as cur:
                        cur.execute("SELECT clock_timestamp()")
                        case_known_at = cur.fetchone()[0].isoformat()
                    repl = {"content": step["content"]}
                    if vtype == "entity":
                        repl["object_entity_id"] = entity_for_object(pg, sid, step["object_value"])
                    else:
                        repl["object_value"] = step["object_value"]
                    if step.get("valid_from"):
                        repl["valid_during"] = {"from": step["valid_from"], "to": step.get("valid_to")}
                    out, _ = client.tool("memtrace_correct", {
                        "target_kind": "assertion", "mode": "correct", "reason": "benchmark update",
                        "space_id": sid, "item_id": item_id, "expected_revision_id": exp_rev, "replacement": repl,
                    })
                    if out.get("status") != "applied":
                        raise RuntimeError(f"correct not applied: {out}")
                else:
                    raise ValueError(f"unknown semantic step op {step['op']}")

            for q in case["queries"]:
                for s in strategies_list:
                    if s == "full_include_disputed":
                        extra = {"include_disputed": True}
                        base_s = "full"
                    else:
                        extra = {}
                        base_s = s
                    if q.get("as_of"):
                        a = dict(q["as_of"])
                        if q.get("use_known_at") and case_known_at:
                            a["known_at"] = case_known_at
                        extra["as_of"] = a
                    res, _ = client.recall(sid, q["query"], base_s, memory_types=q.get("memory_types", ["semantic"]), top_k=10, extra=extra)
                    hit = groups_hit(res, q["required_groups"], 5)
                    st = stale_hit(res, q.get("stale_patterns", []), 5, active_only=False)
                    st_act = stale_hit(res, q.get("stale_patterns", []), 5, active_only=True)
                    agg[s]["n"] += 1
                    agg[s]["hit"] += 1 if hit else 0
                    agg[s]["stale"] += 1 if st else 0
                    agg[s]["stale_active"] += 1 if st_act else 0
                    qdetails.append({"case": case["id"], "qid": q["id"], "strategy": s, "hit": hit, "stale_leak": st, "stale_leak_active_only": st_act})

    out = {}
    for s, d in agg.items():
        n = max(1, d["n"])
        out[s] = {
            "queries": d["n"],
            "required_groups_hit_at_5": round(d["hit"] / n, 4),
            "stale_leak_rate_at_5_all_results": round(d["stale"] / n, 4),
            "stale_leak_rate_at_5_active_results": round(d["stale_active"] / n, 4),
        }
    return {"strategies": out, "details": qdetails}


def run_procedures(client, cases):
    rows = []
    for case in cases:
        sid = client.create_space("skill_library")
        rule_outs = []
        for r in case["rules"]:
            out, _ = client.tool("memtrace_remember", {"kind": "rule", "space_id": sid, "content": r["content"], "source_kind": r["source_kind"]})
            info = {"source_kind": r["source_kind"], "initial_status": out.get("status"), "approve": r["approve"], "approve_ok": None}
            if r["approve"] and out.get("proposal_id"):
                ap, _ = client.tool("memtrace_conflict", {"action": "approve", "proposal_id": out["proposal_id"], "space_id": sid})
                info["approve_ok"] = ap.get("resolved") is True
            rule_outs.append(info)

        res, _ = client.recall(sid, case["query"], "full", memory_types=["procedural"], top_k=10, extra={"channels": ["bm25"]})
        blob = "\n".join(x.get("text", "") for x in res)
        exp_ok = all(re.search(p, blob) for p in case.get("expected_in_recall_regex", []))
        forb_ok = not any(re.search(p, blob) for p in case.get("forbidden_in_recall_regex", []))
        match_out, _ = client.tool("memtrace_procedure", {"action": "match", "space_id": sid, "query": case["query"], "top_k": 10})
        proc_matches = match_out.get("results", [])
        rows.append({
            "id": case["id"],
            "rules": rule_outs,
            "recall_result_count": len(res),
            "expected_active_rule_present": exp_ok,
            "forbidden_unapproved_or_quarantined_absent": forb_ok,
            "case_gate_pass": bool(exp_ok and forb_ok),
            "procedure_match_tool_count": len(proc_matches),
        })
    n = max(1, len(rows))
    return {
        "cases": len(rows),
        "gate_pass_count": sum(1 for x in rows if x["case_gate_pass"]),
        "gate_pass_rate": round(sum(1 for x in rows if x["case_gate_pass"]) / n, 4),
        "details": rows,
    }


def run_extraction(client, cases, pg_dsn):
    rows = []
    with psycopg2.connect(pg_dsn) as pg:
        for case in cases:
            sid_raw = client.create_space("user_profile")
            client.tool("memtrace_remember", {
                "kind": "episode", "space_id": sid_raw, "content": case["content"],
                "sync": "raw", "source_kind": case.get("source_kind", "user_direct"),
                "reference_time": case.get("reference_time") or "2026-12-01T00:00:00Z",
                "idempotency_key": uuid.uuid4().hex,
            })
            res_raw, _ = client.recall(sid_raw, case["query"], "full", memory_types=["semantic"], top_k=10)
            raw_hit = groups_hit(res_raw, case["required_groups"], 10)

            sid_ext = client.create_space("user_profile")
            out, ms = client.tool("memtrace_remember", {
                "kind": "episode", "space_id": sid_ext, "content": case["content"],
                "sync": "extracted", "source_kind": case.get("source_kind", "user_direct"),
                "reference_time": case.get("reference_time") or "2026-12-01T00:00:00Z",
                "idempotency_key": uuid.uuid4().hex,
            })
            # Extraction completed inline within extracted_wait_ms; job row is marked succeeded by extract_episode_now.
            # Do NOT call global /v1/worker/run here (it would also extract control-group `sync=raw` episodes and lease a 128-job batch).
            res_ext, _ = client.recall(sid_ext, case["query"], "full", memory_types=["semantic"], top_k=10)
            ext_hit = groups_hit(res_ext, case["required_groups"], 10)
            res_ext_inc, _ = client.recall(sid_ext, case["query"], "full", memory_types=["semantic"], top_k=10, extra={"include_disputed": True})
            ext_hit_inc = groups_hit(res_ext_inc, case["required_groups"], 10)

            insp, _ = client.tool("memtrace_inspect", {"kind": "revisions", "space_id": sid_ext, "limit": 200})
            n_facts = len(insp.get("records", []))
            with pg.cursor() as cur:
                cur.execute("SELECT COUNT(*), COUNT(span_start) FROM evidence_links WHERE space_id=%s", (sid_ext,))
                ev_total, ev_span = cur.fetchone()
                cur.execute("SELECT status, COUNT(*) FROM jobs WHERE space_id=%s AND kind='extract_episode' GROUP BY status", (sid_ext,))
                job_states = {r[0]: r[1] for r in cur.fetchall()}
            quote_grounding = round(ev_span / ev_total, 4) if ev_total else None
            rows.append({
                "id": case["id"],
                "raw_semantic_hit": raw_hit,
                "extracted_semantic_hit": ext_hit,
                "extracted_semantic_hit_include_disputed": ext_hit_inc,
                "facts_extracted": n_facts,
                "remember_total_ms": ms,
                "warnings": out.get("warnings"),
                "evidence_links_total": ev_total,
                "evidence_links_with_exact_span": ev_span,
                "quote_span_grounding_rate": quote_grounding,
                "extract_job_statuses": job_states,
            })
    n = max(1, len(rows))
    n_ev = sum(x["evidence_links_total"] for x in rows)
    n_span = sum(x["evidence_links_with_exact_span"] for x in rows)
    return {
        "cases": len(rows),
        "raw_episodes_semantic_view_hit_rate": round(sum(1 for x in rows if x["raw_semantic_hit"]) / n, 4),
        "llm_extracted_semantic_view_hit_rate": round(sum(1 for x in rows if x["extracted_semantic_hit"]) / n, 4),
        "llm_extracted_semantic_view_hit_rate_include_disputed": round(sum(1 for x in rows if x.get("extracted_semantic_hit_include_disputed")) / n, 4),
        "mean_facts_per_case": round(sum(x["facts_extracted"] for x in rows) / n, 3),
        "mean_extracted_episode_latency_ms": round(sum(x["remember_total_ms"] for x in rows) / n, 1),
        "overall_quote_span_grounding_rate": round(n_span / n_ev, 4) if n_ev else None,
        "all_extract_jobs_succeeded": all(x["extract_job_statuses"].get("succeeded", 0) >= 1 and len(x["extract_job_statuses"]) == 1 for x in rows),
        "all_remember_calls_without_warnings": all(not x.get("warnings") for x in rows),
        "details": rows,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", default="http://127.0.0.1:18766")
    ap.add_argument("--token", default="sdk-owner-token-abcdef1234567890")
    ap.add_argument("--dataset", default="spec/benchmarks/zh_memory_bench.json")
    ap.add_argument("--pg-dsn", default="host=127.0.0.1 port=15417 user=postgres password=postgres dbname=memtrace")
    ap.add_argument("--label", default="local-run")
    ap.add_argument("--strategies", default="default")
    ap.add_argument("--skip-episodic", action="store_true")
    ap.add_argument("--skip-semantic", action="store_true")
    ap.add_argument("--skip-procedure", action="store_true")
    ap.add_argument("--skip-extraction", action="store_true")
    ap.add_argument("--run-qa", action="store_true")
    ap.add_argument("--llm-url", default="http://127.0.0.1:18772/v1")
    ap.add_argument("--llm-model", default="local-model")
    ap.add_argument("--report", default="benchmarks/zh-quality-local.json")
    args = ap.parse_args()

    data = json.loads(Path(args.dataset).read_text(encoding="utf-8"))
    client = BenchClient(args.url, args.token)
    started = datetime.now(timezone.utc).isoformat()
    t0 = time.monotonic()

    report = {
        "suite": "MemTrace Chinese long-term memory benchmark (ablation + LLM extraction + QA)",
        "label": args.label,
        "dataset_meta": data["meta"],
        "server_url": args.url,
        "started_at": started,
        "overall_completed": False,
    }

    if not args.skip_episodic:
        report["episodic_retrieval_and_qa"] = run_episodic(
            client, data["episodic_cases"], args.strategies, args.run_qa, {"url": args.llm_url, "model": args.llm_model}
        )
    if not args.skip_semantic:
        report["semantic_temporal_conflict_ablation"] = run_semantic(client, data["semantic_cases"], args.strategies, args.pg_dsn)
    if not args.skip_procedure:
        report["procedural_promotion_gating"] = run_procedures(client, data["procedure_cases"])
    if not args.skip_extraction:
        report["llm_extraction_vs_raw"] = run_extraction(client, data["llm_extraction_cases"], args.pg_dsn)

    report["elapsed_seconds"] = round(time.monotonic() - t0, 1)
    report["finished_at"] = datetime.now(timezone.utc).isoformat()
    report["overall_completed"] = True

    Path(args.report).parent.mkdir(parents=True, exist_ok=True)
    Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    brief = {k: v for k, v in report.items() if k not in ("episodic_retrieval_and_qa", "semantic_temporal_conflict_ablation", "llm_extraction_vs_raw")}
    if "procedural_promotion_gating" in brief:
        pg = brief["procedural_promotion_gating"]
        brief["procedural_promotion_gating"] = {k: v for k, v in pg.items() if k != "details"}
    print(json.dumps(brief, indent=2, ensure_ascii=False)[:2500])
    if "llm_extraction_vs_raw" in report:
        ex = report["llm_extraction_vs_raw"]
        print("LLM EXTRACTION SUMMARY:", json.dumps({k: v for k, v in ex.items() if k != "details"}, ensure_ascii=False), flush=True)
    if "episodic_retrieval_and_qa" in report:
        print("EPISODIC STRATEGIES:", json.dumps(report["episodic_retrieval_and_qa"]["strategies"], ensure_ascii=False), flush=True)
        print("EPISODIC BY CATEGORY:", json.dumps(report["episodic_retrieval_and_qa"]["by_category"], ensure_ascii=False), flush=True)
        if report["episodic_retrieval_and_qa"].get("qa"):
            print("QA SUMMARY:", json.dumps({k: {kk: vv for kk, vv in v.items() if kk != "samples"} for k, v in report["episodic_retrieval_and_qa"]["qa"].items()}, ensure_ascii=False), flush=True)
    if "semantic_temporal_conflict_ablation" in report:
        print("SEMANTIC ABLATION:", json.dumps(report["semantic_temporal_conflict_ablation"]["strategies"], ensure_ascii=False), flush=True)
    print(f"Report written to {args.report}")


if __name__ == "__main__":
    main()
