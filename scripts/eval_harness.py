#!/usr/bin/env python3
"""MemTrace behavioral retrieval & context evaluation harness.

Evaluates against a live memtrace HTTP endpoint:
- episodic Recall@5 and MRR using unique per-topic ground-truth anchors in documents
  and natural-language queries (predicate checks unique anchor, not fragile label substrings).
- ContextPack token budget compliance.
- Episode erase application.

Usage:
  python scripts/eval_harness.py --url http://127.0.0.1:18766 --token <bearer> --report benchmarks/eval-local.json
"""
import argparse
import json
import urllib.request
import uuid
from datetime import datetime, timezone
from pathlib import Path


def post(base, token, path, body):
    req = urllib.request.Request(
        f"{base.rstrip('/')}{path}",
        data=json.dumps(body, ensure_ascii=False).encode("utf-8"),
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {token}"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.loads(r.read().decode("utf-8"))


def call(base, token, tool, body):
    return post(base, token, f"/v1/tools/{tool}", body)


def rank_of(results, anchor):
    for i, item in enumerate(results, 1):
        if anchor in item.get("text", ""):
            return i
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", default="http://127.0.0.1:18766")
    ap.add_argument("--token", default="sdk-owner-token-abcdef1234567890")
    ap.add_argument("--report", default="benchmarks/eval-local.json")
    args = ap.parse_args()

    sp = post(args.url, args.token, "/v1/spaces", {"space_kind": "agent_experience"})
    sid = sp["space_id"]
    run_tag = uuid.uuid4().hex[:8]

    topics = [
        ("项目发布窗口定在每月第二个周二上午十点", "项目发布窗口 时间", "EPANCHOR0"),
        ("差旅住宿报销上限每晚六百五十元", "差旅报销上限 金额", "EPANCHOR1"),
        ("主代码仓库托管在内部 GitLab 实例上", "代码仓库托管 GitLab", "EPANCHOR2"),
        ("严重告警五分钟内未响应自动升级到值班主管", "告警升级 值班主管", "EPANCHOR3"),
        ("生产数据库每日凌晨三点全量快照并保留三十天", "数据库 全量快照 保留", "EPANCHOR4"),
        ("新功能灰度先开放百分之五内部白名单用户", "灰度 白名单 开放比例", "EPANCHOR5"),
        ("API 签名密钥每九十天轮换一次并保留双密钥宽限期", "密钥 轮换 周期", "EPANCHOR6"),
        ("企业客户专线客服热线优先级高于普通工单队列", "客服热线 优先级", "EPANCHOR7"),
    ]

    ep_ranks = []
    for doc_body, query, anchor in topics:
        ep_text = f"{run_tag} 情景记录[{anchor}]：{doc_body}"
        call(args.url, args.token, "memtrace_remember", {"kind": "episode", "space_id": sid, "content": ep_text})
        er = call(args.url, args.token, "memtrace_recall", {"query": f"{run_tag} {query}", "space_ids": [sid], "memory_types": ["episodic"], "top_k": 5})
        ep_ranks.append(rank_of(er["results"], anchor))

    a_ep = call(args.url, args.token, "memtrace_remember", {"kind": "episode", "space_id": sid, "content": f"{run_tag} 原始版本住在北城 VALID_VER_1"})
    inv = call(args.url, args.token, "memtrace_correct", {"target_kind": "episode", "mode": "erase", "space_id": sid, "item_id": a_ep["episode_id"], "reason": "eval erase"})
    erased_ok = inv.get("status") == "applied"

    ctx = call(args.url, args.token, "memtrace_context", {"query": f"{run_tag} 发布窗口 报销", "space_ids": [sid], "token_budget": 600})
    budget_ok = ctx.get("used_tokens", 999999) <= 600

    ep_hits = [r for r in ep_ranks if r is not None]
    mrr = sum(1.0 / r for r in ep_ranks if r is not None) / len(topics)
    metrics = {
        "measured_at": datetime.now(timezone.utc).isoformat(),
        "space_id": sid,
        "num_episodic_queries": len(topics),
        "episodic_recall_at_5": round(len(ep_hits) / len(topics), 4),
        "episodic_mrr": round(mrr, 4),
        "context_budget_compliance": bool(budget_ok),
        "episode_erase_applied": bool(erased_ok),
        "detail_ranks": ep_ranks,
        "notes": "Ground truth identified by unique anchor token embedded per document; queries are natural topical queries without anchors. Uses offline LocalFeatureHashEmbedder default profile.",
    }
    out = Path(args.report)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(metrics, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps(metrics, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
