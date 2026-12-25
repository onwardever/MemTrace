#!/usr/bin/env python3
"""LongMemEval adapter and ablation benchmark for MemTrace.

Downloads/reads the official `longmemeval_s_cleaned.json` (or `longmemeval_oracle.json`),
selects a deterministic stratified subset, ingests history sessions into an isolated
MemorySpace per question instance (chunked at turn boundaries with the original `session_id`
preserved and `reference_time` set from `haystack_dates`), and measures:

1. Session-level retrieval quality against `answer_session_ids` ground truth:
   recall_any@5/10/20 (at least one evidence session in top-K distinct sessions),
   recall_all@5/10/20 (all evidence sessions in top-K), MRR@20, NDCG@10, recall p95 latency;
2. Downstream QA via a local OpenAI-compatible chat model (no external API, no GPT-4o judge claim):
   SQuAD-normalized token-F1 and normalized gold substring containment, reported separately for
   regular questions and `_abs` abstention instances, across `no_memory` and memory strategies.

Scope notes:
- Ingestion is **one Episode per LongMemEval session** (`kind="episode"`, `sync="indexed"`) preserving the original
  `haystack_session_ids[i]` as `session_id` and `reference_time` from `haystack_dates[i]`. Full session text is stored and
  indexed by BM25; dense embeddings are computed by the configured Embedding provider over the session text. This aligns
  the write unit 1:1 with the official session-level `answer_session_ids` ground truth.
- For abstention items LongMemEval replaces `answer_session_ids` evidence with oracle-false-premise history;
  we report their retrieval separately from regular questions and never mix abstention into regular Recall@K.
- QA scores are computed deterministically (token-F1 / substring), NOT by a GPT-4o judge, so numbers are
  directly comparable across strategies on the same model and are not claimed equal to official GPT-4o scores.

Usage:
  python scripts/longmemeval_bench.py \
    --dataset ~/.cache/memtrace-bench/ms_longmemeval_s_cleaned.json \
    --url http://127.0.0.1:18766 --token <bearer> --limit 70 --qa-limit 30 \
    --llm-url http://127.0.0.1:18772/v1 --report benchmarks/longmemeval-local.json
"""
import argparse
import json
import math
import re
import string
import time
import uuid
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

import httpx

STRATEGIES = {
    "bm25_only": ["bm25"],
    "vector_only": ["dense"],
    "hybrid": ["bm25", "dense"],
    "full": None,
}


def parse_lme_ts(s: str) -> str:
    m = re.search(r"(\d{4}/\d{2}/\d{2}).*?(\d{2}:\d{2})", s or "")
    if not m:
        dt = datetime(2023, 1, 1, tzinfo=timezone.utc)
    else:
        dt = datetime.strptime(f"{m.group(1)} {m.group(2)}", "%Y/%m/%d %H:%M").replace(tzinfo=timezone.utc)
    return dt.isoformat().replace("+00:00", "Z")


def sample_stratified(data, limit, seed=20261225):
    if limit <= 0 or limit >= len(data):
        return list(data)
    import random
    rng = random.Random(seed)
    non_abs = defaultdict(list)
    abs_items = []
    for item in data:
        if item["question_id"].endswith("_abs"):
            abs_items.append(item)
        else:
            non_abs[item["question_type"]].append(item)
    rng.shuffle(abs_items)
    abs_quota = min(len(abs_items), max(6, limit // 7))
    chosen = list(abs_items[:abs_quota])
    remaining = limit - len(chosen)
    types = sorted(non_abs.keys())
    per_type = max(1, remaining // max(1, len(types)))
    for t in types:
        pool = sorted(non_abs[t], key=lambda x: x["question_id"])
        rng.shuffle(pool)
        chosen.extend(pool[:per_type])
    if len(chosen) < limit:
        used_ids = {x["question_id"] for x in chosen}
        rest = [x for x in data if x["question_id"] not in used_ids]
        rng.shuffle(rest)
        chosen.extend(rest[:limit - len(chosen)])
    chosen = chosen[:limit]
    chosen.sort(key=lambda x: x["question_id"])
    return chosen


class LmeClient:
    def __init__(self, url, token):
        self.http = httpx.Client(
            base_url=url.rstrip("/"),
            headers={"Authorization": f"Bearer {token}"},
            timeout=httpx.Timeout(120.0, connect=10.0),
            limits=httpx.Limits(max_connections=16),
            trust_env=False,
        )

    def tool(self, name, body):
        last_err = None
        for attempt in range(3):
            try:
                r = self.http.post(f"/v1/tools/{name}", json=body)
            except httpx.TransportError as e:
                last_err = e
                time.sleep(0.25 * (attempt + 1))
                continue
            if r.status_code == 400 and "MTX-EMBEDDING-UPSTREAM" in r.text and "DIM-MISMATCH" not in r.text and attempt < 2:
                time.sleep(0.25 * (attempt + 1))
                continue
            if r.status_code >= 400:
                raise RuntimeError(f"tool {name} HTTP {r.status_code}: {r.text[:400]}")
            return r.json()
        raise RuntimeError(f"tool {name} failed after retries: {last_err}")

    def create_space(self):
        r = self.http.post("/v1/spaces", json={"space_kind": "user_profile"})
        if r.status_code >= 400:
            raise RuntimeError(f"create space {r.status_code}: {r.text[:300]}")
        return r.json()["space_id"]

    def recall(self, sid, query, channels, top_k=80):
        body = {"query": query, "space_ids": [sid], "memory_types": ["episodic"], "top_k": top_k}
        if channels is not None:
            body["channels"] = channels
        t0 = time.monotonic()
        out = self.tool("memtrace_recall", body)
        lat = (time.monotonic() - t0) * 1000.0
        return out.get("results", []), lat


def episode_id_from_item(item):
    uri = item.get("uri", "")
    if "/episodes/" in uri:
        return uri.rsplit("/episodes/", 1)[1]
    return None


def aggregate_sessions(results, ep_to_sess, k_sessions):
    seen = []
    seen_set = set()
    for item in results:
        eid = episode_id_from_item(item)
        s = ep_to_sess.get(eid)
        if s and s not in seen_set:
            seen_set.add(s)
            seen.append(s)
            if len(seen) >= k_sessions:
                break
    return seen


def session_recall_any(ranked_sessions, truth_sessions, k):
    top = set(ranked_sessions[:k])
    truth = set(truth_sessions)
    if not truth:
        return None
    return 1.0 if top & truth else 0.0


def session_recall_all(ranked_sessions, truth_sessions, k):
    top = set(ranked_sessions[:k])
    truth = set(truth_sessions)
    if not truth:
        return None
    return 1.0 if truth.issubset(top) else 0.0


def reciprocal_rank_first(ranked_sessions, truth_sessions, k=20):
    truth = set(truth_sessions)
    for i, s in enumerate(ranked_sessions[:k], 1):
        if s in truth:
            return 1.0 / i
    return 0.0


def ndcg_at_k(ranked_sessions, truth_sessions, k=10):
    truth = set(truth_sessions)
    dcg = 0.0
    for i, s in enumerate(ranked_sessions[:k], 1):
        if s in truth:
            dcg += 1.0 / math.log2(i + 1)
    ideal_hits = min(len(truth), k)
    idcg = sum(1.0 / math.log2(i + 1) for i in range(1, ideal_hits + 1))
    return dcg / idcg if idcg else 0.0


def norm_squad(s: str) -> str:
    s = s.lower()
    s = "".join(ch for ch in s if ch not in set(string.punctuation))
    s = re.sub(r"\b(a|an|the)\b", " ", s)
    return " ".join(s.split())


def token_f1(pred: str, gold: str) -> float:
    from collections import Counter
    p = norm_squad(pred).split()
    g = norm_squad(gold).split()
    if not p and not g:
        return 1.0
    cp, cg = Counter(p), Counter(g)
    common = sum((cp & cg).values())
    if common == 0:
        return 0.0
    prec, rec = common / len(p), common / len(g)
    return 2 * prec * rec / (prec + rec)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dataset", default=str(Path.home() / ".cache" / "memtrace-bench" / "ms_longmemeval_s_cleaned.json"))
    ap.add_argument("--url", default="http://127.0.0.1:18766")
    ap.add_argument("--token", default="sdk-owner-token-abcdef1234567890")
    ap.add_argument("--limit", type=int, default=70)
    ap.add_argument("--qa-limit", type=int, default=30)
    ap.add_argument("--ingest-workers", type=int, default=4)
    ap.add_argument("--llm-url", default="http://127.0.0.1:18772/v1")
    ap.add_argument("--llm-model", default="local-model")
    ap.add_argument("--skip-qa", action="store_true")
    ap.add_argument("--qa-max-context-chars", type=int, default=11000)
    ap.add_argument("--reuse-pg-dsn", default="", help="Skip ingestion and reuse spaces already stored in PostgreSQL (episodes filtered by --reuse-created-after).")
    ap.add_argument("--reuse-created-after", default="", help="ISO-8601 lower bound for episodes.created_at when --reuse-pg-dsn is used.")
    ap.add_argument("--report", default="benchmarks/longmemeval-local.json")
    args = ap.parse_args()

    raw = json.loads(Path(args.dataset).read_text(encoding="utf-8"))
    subset = sample_stratified(raw, args.limit)
    regular = [x for x in subset if not x["question_id"].endswith("_abs")]
    abstain = [x for x in subset if x["question_id"].endswith("_abs")]
    types = sorted({x["question_type"] for x in subset})

    report = {
        "suite": "MemTrace on LongMemEval (stratified subset)",
        "dataset_file": args.dataset,
        "dataset_total_records": len(raw),
        "subset_size": len(subset),
        "subset_regular_questions": len(regular),
        "subset_abstention_questions": len(abstain),
        "subset_question_types": types,
        "session_level_metrics_note": (
            "Ingestion writes one Episode per session with original session_id (1:1 write unit to answer_session_ids); recall aggregates any chunk/episode hits to distinct sessions. "
            "recall_any_at_k = fraction of regular instances with >=1 evidence session in top K distinct sessions; "
            "recall_all_at_k = fraction with all evidence sessions in top K. Abstention instances excluded from regular recall metrics and reported separately."
        ),
        "qa_metrics_note": (
            "QA answers generated by the same local OpenAI-compatible chat model at temperature=0 with top-5 retrieved episode texts "
            "(each excerpt truncated to <=1600 chars and total context capped to qa_max_context_chars to fit local ctx-size); "
            "scored by deterministic SQuAD-normalized token-F1 and normalized gold substring containment (NOT GPT-4o judge). "
            "LLM calls retry on transient transport/5xx errors and checkpoint completed (question, strategy) answers to disk."
        ),
        "started_at": datetime.now(timezone.utc).isoformat(),
        "overall_completed": False,
    }

    client = LmeClient(args.url, args.token)
    t_start = time.monotonic()

    instances = []
    lock_print = []

    def ingest_one(item):
        c = LmeClient(args.url, args.token)
        sid = c.create_space()
        ep_to_sess = {}
        sess_ids = item["haystack_session_ids"]
        dates = item["haystack_dates"]
        sessions = item["haystack_sessions"]
        ep_count = 0
        for sess_id, date_s, turns in zip(sess_ids, dates, sessions):
            ref_time = parse_lme_ts(date_s)
            lines = []
            for t in turns:
                role = "User" if t.get("role") == "user" else "Assistant"
                lines.append(f"{role}: {t.get('content', '')}")
            session_text = "\n".join(lines)[:60000]
            out = c.tool("memtrace_remember", {
                "kind": "episode",
                "space_id": sid,
                "session_id": sess_id[:120],
                "content": session_text,
                "reference_time": ref_time,
                "sync": "indexed",
                "idempotency_key": uuid.uuid4().hex,
            })
            eid = out.get("episode_id")
            if eid:
                ep_to_sess[eid] = sess_id
                ep_count += 1
        return item, sid, ep_to_sess, ep_count

    if args.reuse_pg_dsn:
        import psycopg2
        pg = psycopg2.connect(args.reuse_pg_dsn)
        try:
            with pg.cursor() as cur:
                if args.reuse_created_after:
                    cur.execute(
                        "SELECT space_id, episode_id, session_id FROM episodes WHERE created_at >= %s",
                        (args.reuse_created_after,),
                    )
                else:
                    cur.execute("SELECT space_id, episode_id, session_id FROM episodes")
                rows = cur.fetchall()
        finally:
            pg.close()
        by_space = defaultdict(dict)
        for space_id, episode_id, session_id in rows:
            by_space[str(space_id)][str(episode_id)] = session_id
        remaining_spaces = dict(by_space)
        for item in subset:
            want = set(item["haystack_session_ids"])
            best_sid = None
            best_overlap = -1
            for space_id, ep_map in remaining_spaces.items():
                overlap = len(want & set(ep_map.values()))
                if overlap > best_overlap:
                    best_sid, best_overlap = space_id, overlap
            if best_sid is None:
                raise RuntimeError(f"no reusable space available for question {item['question_id']}")
            ep_map = remaining_spaces.pop(best_sid)
            if best_overlap != len(want) or len(ep_map) != len(item["haystack_session_ids"]) or set(ep_map.values()) != want:
                raise RuntimeError(
                    f"reused space {best_sid} session mismatch for {item['question_id']}: "
                    f"overlap={best_overlap}, space_sessions={len(ep_map)}, expected={len(want)}"
                )
            instances.append((item, best_sid, dict(ep_map), len(ep_map)))
        prior_ingest_s = None
        if Path(args.report).exists():
            try:
                prior_ingest_s = json.loads(Path(args.report).read_text(encoding="utf-8")).get("ingest_seconds")
            except Exception:
                prior_ingest_s = None
        report["reused_existing_spaces"] = True
        report["reuse_pg_created_after"] = args.reuse_created_after
        report["reuse_pool_spaces"] = len(by_space)
        report["ingest_seconds"] = prior_ingest_s if prior_ingest_s else 0.0
        report["reuse_run_ingest_skipped_seconds_note"] = (
            "ingest_seconds reports the original ingestion wall time of these exact spaces/episodes; "
            "this run reused them via --reuse-pg-dsn without re-ingesting, then re-ran retrieval and full QA on them."
        )
        print(f"reused {len(instances)} existing spaces from PostgreSQL ({len(rows)} episodes matched)", flush=True)
    else:
        with ThreadPoolExecutor(max_workers=args.ingest_workers) as pool:
            futs = [pool.submit(ingest_one, item) for item in subset]
            for i, f in enumerate(futs, 1):
                instances.append(f.result())
                if i % 10 == 0 or i == len(futs):
                    print(f"ingested {i}/{len(subset)} instances ({time.monotonic()-t_start:.0f}s)", flush=True)
        report["ingest_seconds"] = round(time.monotonic() - t_start, 1)

    report["total_episodes_ingested"] = sum(x[3] for x in instances)
    report["avg_episodes_per_instance"] = round(report["total_episodes_ingested"] / max(1, len(instances)), 1)

    # Retrieval evaluation
    strat_stats = {s: {"n": 0, "rany5": 0.0, "rany10": 0.0, "rany20": 0.0, "rall5": 0.0, "rall10": 0.0, "rall20": 0.0, "rr_sum": 0.0, "ndcg10": 0.0, "lat": []}
                   for s in STRATEGIES}
    type_stats = defaultdict(lambda: {s: {"n": 0, "r10": 0.0} for s in STRATEGIES})
    abs_retrieval = {s: {"n": 0, "r10": 0.0} for s in STRATEGIES}

    for item, sid, ep_to_sess, _ep_count in instances:
        truth_sess = item.get("answer_session_ids") or []
        q = item["question"]
        is_abs = item["question_id"].endswith("_abs")
        for s, ch in STRATEGIES.items():
            res, lat = client.recall(sid, q, ch, top_k=80)
            ranked = aggregate_sessions(res, ep_to_sess, 20)
            lats = strat_stats[s]["lat"]
            lats.append(lat)
            if not is_abs and truth_sess:
                st = strat_stats[s]
                st["n"] += 1
                st["rany5"] += session_recall_any(ranked, truth_sess, 5) or 0.0
                st["rany10"] += session_recall_any(ranked, truth_sess, 10) or 0.0
                st["rany20"] += session_recall_any(ranked, truth_sess, 20) or 0.0
                st["rall5"] += session_recall_all(ranked, truth_sess, 5) or 0.0
                st["rall10"] += session_recall_all(ranked, truth_sess, 10) or 0.0
                st["rall20"] += session_recall_all(ranked, truth_sess, 20) or 0.0
                st["rr_sum"] += reciprocal_rank_first(ranked, truth_sess, 20)
                st["ndcg10"] += ndcg_at_k(ranked, truth_sess, 10)
                ts = type_stats[item["question_type"]][s]
                ts["n"] += 1
                ts["r10"] += session_recall_any(ranked, truth_sess, 10) or 0.0
            elif is_abs:
                # Abstention ground-truth evidence session ids are provided for reference sessions
                st = abs_retrieval[s]
                st["n"] += 1
                st["r10"] += session_recall_any(ranked, truth_sess, 10) or 0.0

    ret_summary = {}
    for s, d in strat_stats.items():
        n = max(1, d["n"])
        lats = sorted(d["lat"])
        ret_summary[s] = {
            "regular_questions": d["n"],
            "recall_any_at_5": round(d["rany5"] / n, 4),
            "recall_any_at_10": round(d["rany10"] / n, 4),
            "recall_any_at_20": round(d["rany20"] / n, 4),
            "recall_all_at_5": round(d["rall5"] / n, 4),
            "recall_all_at_10": round(d["rall10"] / n, 4),
            "recall_all_at_20": round(d["rall20"] / n, 4),
            "mrr_at_20": round(d["rr_sum"] / n, 4),
            "ndcg_at_10": round(d["ndcg10"] / n, 4),
            "recall_p50_ms": round(lats[len(lats) // 2], 2) if lats else None,
            "recall_p95_ms": round(lats[min(len(lats) - 1, int(len(lats) * 0.95))], 2) if lats else None,
        }
    report["retrieval"] = {
        "by_strategy": ret_summary,
        "by_question_type_recall_any_at_10": {
            qt: {s: round(v["r10"] / max(1, v["n"]), 4) for s, v in m.items()} for qt, m in sorted(type_stats.items())
        },
        "abstention_reference_session_recall_at_10": {
            s: round(v["r10"] / max(1, v["n"]), 4) for s, v in abs_retrieval.items()
        },
    }
    print("LongMemEval retrieval:", json.dumps(ret_summary, ensure_ascii=False), flush=True)
    # Persist retrieval report immediately so retrieval results are never lost to downstream QA errors.
    Path(args.report).parent.mkdir(parents=True, exist_ok=True)
    Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    if not args.skip_qa:
        qa_items = instances[:args.qa_limit] if args.qa_limit > 0 else instances
        qa_strategies = ["no_memory", "bm25_only", "vector_only", "hybrid"]
        abstain_re = re.compile(r"(don't know|do not know|no information|not mentioned|not provided|cannot determine|can't determine|no evidence|not sure|unsure|insufficient information|unknown)", re.I)

        ckpt_path = Path(str(args.report) + ".qa-checkpoint.json")
        ckpt_key = f"{args.qa_limit}:{args.qa_max_context_chars}:{args.llm_model}:{args.llm_url}:{args.url}"
        answers = {}
        if ckpt_path.exists():
            try:
                ck = json.loads(ckpt_path.read_text(encoding="utf-8"))
                if ck.get("key") == ckpt_key and isinstance(ck.get("answers"), dict):
                    answers = ck["answers"]
                    print(f"resuming QA from checkpoint with {len(answers)} completed answers", flush=True)
            except Exception as e:
                print(f"ignoring unreadable QA checkpoint: {e}", flush=True)

        def post_chat(client, prompt):
            last_err = None
            for attempt in range(8):
                try:
                    r = client.post(
                        args.llm_url.rstrip("/") + "/chat/completions",
                        json={"model": args.llm_model, "messages": [{"role": "user", "content": prompt}],
                              "temperature": 0, "max_tokens": 90, "stream": False},
                    )
                    if r.status_code == 400 and "context size" in r.text.lower():
                        half = prompt[:len(prompt) // 2]
                        r = client.post(
                            args.llm_url.rstrip("/") + "/chat/completions",
                            json={"model": args.llm_model, "messages": [{"role": "user", "content": half + "\n\nAnswer:"}],
                                  "temperature": 0, "max_tokens": 90, "stream": False},
                        )
                    if r.status_code >= 500 or r.status_code == 429:
                        last_err = RuntimeError(f"QA LLM HTTP {r.status_code}: {r.text[:200]}")
                        time.sleep(min(30.0, 3.0 * (attempt + 1)))
                        continue
                    if r.status_code >= 400:
                        raise RuntimeError(f"QA LLM HTTP {r.status_code}: {r.text[:300]}")
                    return r.json()["choices"][0]["message"]["content"].strip()
                except httpx.TransportError as e:
                    last_err = e
                    time.sleep(min(30.0, 3.0 * (attempt + 1)))
            raise RuntimeError(f"QA LLM failed after retries: {last_err}")

        total_calls = len(qa_items) * len(qa_strategies)
        with httpx.Client(timeout=httpx.Timeout(240.0, connect=10.0), trust_env=False) as lclient:
            for item, sid, ep_to_sess, _c in qa_items:
                is_abs = item["question_id"].endswith("_abs")
                gold = str(item.get("answer", ""))
                for s in qa_strategies:
                    ckey = f"{item['question_id']}|{s}"
                    if ckey not in answers:
                        if s == "no_memory":
                            ctx = "No memories provided."
                        else:
                            res, _ = client.recall(sid, item["question"], STRATEGIES[s], top_k=5)
                            ctx = "\n".join(f"- {x.get('text', '')[:1600]}" for x in res[:5]) or "(No relevant memories retrieved)"
                            ctx = ctx[:args.qa_max_context_chars]
                        prompt = (
                            "Answer the user's question based ONLY on the memory excerpts below. "
                            "Give a short direct answer (under 30 words) without explanation. "
                            "If the memories do not contain enough information or the premise is wrong, state clearly that you do not know.\n\n"
                            f"Question date: {item.get('question_date', '')}\n\nMemory excerpts:\n{ctx}\n\nQuestion: {item['question']}\n\nAnswer:"
                        )
                        ans = post_chat(lclient, prompt)
                        answers[ckey] = {
                            "qid": item["question_id"], "strategy": s, "is_abs": is_abs,
                            "question": item["question"], "gold": gold, "ans": ans,
                            "f1": token_f1(ans, gold), "sub": bool(gold) and norm_squad(gold) in norm_squad(ans),
                        }
                        tmp_ckpt = ckpt_path.with_suffix(ckpt_path.suffix + ".tmp")
                        tmp_ckpt.write_text(json.dumps({"key": ckpt_key, "answers": answers}, ensure_ascii=False), encoding="utf-8")
                        tmp_ckpt.replace(ckpt_path)
                done_n = sum(1 for it, _s, _e, _c in qa_items for s in qa_strategies if f"{it['question_id']}|{s}" in answers)
                print(f"QA progress {done_n}/{total_calls} (last qid={item['question_id']})", flush=True)

        qa_agg = {s: {"n_reg": 0, "f1_reg": 0.0, "sub_reg": 0, "n_abs": 0, "f1_abs": 0.0, "abs_ok": 0} for s in qa_strategies}
        qa_samples = []
        for item, _sid, _e, _c in qa_items:
            for s in qa_strategies:
                rec = answers[f"{item['question_id']}|{s}"]
                f1, sub, ans, gold, is_abs = rec["f1"], rec["sub"], rec["ans"], rec["gold"], rec["is_abs"]
                a = qa_agg[s]
                if is_abs:
                    a["n_abs"] += 1
                    a["f1_abs"] += f1
                    a["abs_ok"] += 1 if abstain_re.search(ans) else 0
                else:
                    a["n_reg"] += 1
                    a["f1_reg"] += f1
                    a["sub_reg"] += 1 if sub else 0
                if len(qa_samples) < 12 and s in ("no_memory", "hybrid") and item["question_id"] not in {x["qid"] for x in qa_samples}:
                    qa_samples.append({"qid": item["question_id"], "strategy": s, "question": item["question"], "gold": gold, "pred": ans, "token_f1": round(f1, 4)})

        qa_out = {}
        for s, d in qa_agg.items():
            n_reg = max(1, d["n_reg"])
            n_abs = max(1, d["n_abs"])
            qa_out[s] = {
                "regular_questions": d["n_reg"],
                "regular_token_f1": round(d["f1_reg"] / n_reg, 4),
                "regular_gold_substring_rate": round(d["sub_reg"] / n_reg, 4),
                "abstention_questions": d["n_abs"],
                "abstention_rate_heuristic": round(d["abs_ok"] / n_abs, 4) if d["n_abs"] else None,
            }
        report["qa"] = {"by_strategy": qa_out, "samples": qa_samples}
        report["qa_resilience_note"] = "QA ran with retry on transient transport/5xx errors and per-answer disk checkpointing; LLM container runs with bounded prompt cache (--cache-ram 256, --ctx-checkpoints 0, --no-cache-idle-slots)."
        ckpt_path.unlink(missing_ok=True)

    report["elapsed_seconds"] = round(time.monotonic() - t_start, 1)
    report["finished_at"] = datetime.now(timezone.utc).isoformat()
    report["overall_completed"] = True
    Path(args.report).parent.mkdir(parents=True, exist_ok=True)
    Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print("LongMemEval QA:", json.dumps(report.get("qa", {}).get("by_strategy", {}), ensure_ascii=False), flush=True)
    print(f"LongMemEval report written to {args.report} in {report['elapsed_seconds']}s", flush=True)


if __name__ == "__main__":
    main()
