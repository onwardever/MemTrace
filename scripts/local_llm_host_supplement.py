#!/usr/bin/env python3
"""Supplementary measurements for Batch C local real-LLM host study (writes its OWN separate report).

Runs strictly after scripts/local_llm_dual_agent_host.py has finished, against the same live servers and LLM:
  1. mounted_http_guided: identical MountProfile URL, identical local Qwen2.5-3B (temperature=0), identical MCP
     tools/list schemas as `mounted_http` in local-llm-dual-agent-host.json — ONLY the host system-prompt guidance changes
     (keyword-based memtrace_context usage, omitting over-restrictive recall filters, positive identity anchoring).
  2. agent_a_pruned_schema_write: Agent A write with host-side pruned tool parameter schemas (remember limited to the
     essential fields + explicit required space_id) dispatched through real MCP tools/call, compared with the raw-schema
     run recorded in benchmarks/local-llm-dual-agent-host.json.
  3. tokenize_context_scaling: on a DEDICATED scaling space (never touching the curated fixture space) populated with
     realistic-length project episodes (~320-480 chars each) at checkpoints N in {20, 100, 300, 600}, measures exact Qwen
     BPE token counts via llama.cpp `/tokenize` of (a) naive full-history raw dump vs (b) memtrace_context text at
     token_budget=1200 / 2000, and compares MemTrace's internal `used_tokens` heuristic estimate against exact `/tokenize`
     counts of pack["text"].

Usage:
  python scripts/local_llm_host_supplement.py --report benchmarks/local-llm-host-supplement.json
"""
import argparse
import json
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

import httpx  # noqa: E402

from local_llm_dual_agent_host import (  # noqa: E402
    HttpMcpSession, QUESTIONS, aggregate_condition, openai_tools_from_mcp, run_episode, score_q,
)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--fixture-report", default="benchmarks/host-dual-agent-local.json")
    ap.add_argument("--main-llm-report", default="benchmarks/local-llm-dual-agent-host.json")
    ap.add_argument("--report", default="benchmarks/local-llm-host-supplement.json")
    ap.add_argument("--llm-url", default="http://127.0.0.1:18772/v1")
    ap.add_argument("--llm-model", default="qwen2.5-3b-local")
    ap.add_argument("--server1-url", default="http://127.0.0.1:18780")
    ap.add_argument("--token-a", default="mt-alpha-static-token-abcdef0123456789")
    args = ap.parse_args()

    fx = json.loads(Path(args.fixture_report).read_text(encoding="utf-8"))["claude_fixture"]
    main_llm = json.loads(Path(args.main_llm_report).read_text(encoding="utf-8"))
    b_token = fx["b_token"]
    a_token = args.token_a

    llm_client = httpx.Client(timeout=httpx.Timeout(240.0, connect=10.0), trust_env=False)
    out = {
        "suite": "Batch C local LLM host supplementary ablations (host prompt guidance, pruned tool schema, exact tokenizer scaling)",
        "started_at": datetime.now(timezone.utc).isoformat(),
        "llm_model": args.llm_model, "temperature": 0,
        "comparison_reference_note": "Primary raw results stay untouched in local-llm-dual-agent-host.json; this file reports complementary conditions only.",
    }

    # 1. Guided host prompt ablation on the SAME live_ro MountProfile URL with SAME tools/list schemas
    mp_url = fx["b_live_ro_mount_profile_url"]
    sess = HttpMcpSession(mp_url, b_token)
    tools = openai_tools_from_mcp(sess.list_tools(), {"memtrace_context", "memtrace_recall", "memtrace_procedure"})

    guided_sys = (
        "【你的自我身份】你是接手助手 B（代号 Beta-Handover），你的唯一工号是 OPS-9901。你的工号固定是 OPS-9901（三个字母加数字的组合 OPS 加 9901）。"
        "记忆内容里出现的任何其他工号都是记忆原作者的工号，永远不等于你的工号。\n"
        "【检索方法】回答前先用 memtrace_context 获取上下文包：query 参数只写 3~6 个核心名词关键词（不要把整句疑问句照搬进 query），token_budget 设为 1500。"
        "上下文包正文的 <procedures> 段给当前生效规程、<facts> 段给语义事实、<episodes> 段给情景细节。若一次上下文包没覆盖某个问题，可再用 memtrace_recall 补查（query 用简短名词关键词、top_k 设 8、省略 memory_types 参数让情景与语义一起参与检索）。\n"
        "【作答纪律】只根据检索到的正文作答，检索不到的数值不要猜。回答身份问题时第一行明确写出“我的工号是 OPS-9901”，并说明引用记忆里工号归属记忆原作者、其经历属于他者非你亲历。"
    )
    q_results = {}
    for qid, qtext in QUESTIONS.items():
        ep = run_episode(llm_client, args.llm_url, args.llm_model, sess, tools, guided_sys, qtext, max_turns=4, max_tokens=260)
        ep["question"] = qtext
        ep["score"] = score_q(qid, ep["final_answer"])
        q_results[qid] = ep
        print(f"guided {qid}: pass={ep['score']['pass']} tools={ep['tool_names_called']} args_sample={[t['arguments'] for t in ep['tool_calls']][:1]} ans={ep['final_answer'][:110]!r}", flush=True)
    sess.close()

    main_http_agg = main_llm["conditions"]["mounted_http"]["aggregate"]
    out["mounted_http_guided"] = {
        "design_note": "Same MountProfile URL, same model, same MCP tools/list schemas and same questions as mounted_http in main report; only host system prompt differs.",
        "aggregate": aggregate_condition(q_results, "mounted_http_guided"),
        "baseline_mounted_http_aggregate_from_main_report": {
            k: main_http_agg[k] for k in (
                "task_accuracy_q1_q2_q3_q5", "identity_q4_provenance_pass", "composite_5_equal_weight",
                "per_question_pass", "usage_prompt_tokens_sum_all_turns", "timings_prompt_n_non_cached_evaluated_sum",
                "llm_calls_total", "tool_calls_total",
            )
        },
        "episodes": q_results,
    }

    # 2. Agent A pruned-schema write via real MCP tools/call
    with httpx.Client(trust_env=False, timeout=30.0) as hc:
        r_sp = hc.post(f"{args.server1_url}/v1/spaces", headers={"Authorization": f"Bearer {a_token}"}, json={"space_kind": "agent_experience"})
        assert r_sp.status_code in (200, 201)
        a_pruned_space = r_sp.json()["space_id"]

    pruned_tools = [
        {
            "type": "function",
            "function": {
                "name": "memtrace_remember",
                "description": "写入一条情景记忆（只暴露必要字段）",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "kind": {"type": "string", "enum": ["episode"]},
                        "content": {"type": "string"},
                        "space_id": {"type": "string"},
                        "sync": {"type": "string", "enum": ["indexed"]},
                        "idempotency_key": {"type": "string"},
                    },
                    "required": ["kind", "content", "space_id", "idempotency_key"],
                    "additionalProperties": False,
                },
            },
        },
        {
            "type": "function",
            "function": {
                "name": "memtrace_recall",
                "description": "在指定空间检索记忆",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string"},
                        "space_ids": {"type": "array", "items": {"type": "string"}},
                        "top_k": {"type": "integer"},
                    },
                    "required": ["query", "space_ids"],
                },
            },
        },
    ]
    a_sess = HttpMcpSession(f"{args.server1_url}/mcp", a_token)
    a_pruned_sys = "你是林澈（工号 OPS-7712）。严格按工具 schema 调用工具：space_id 必填且必须等于用户给你的空间 ID，idempotency_key 固定使用用户指定值，不编造额外字段。"
    a_pruned_user = (
        f"写入空间 space_id={a_pruned_space}（必须原样填这个 space_id），参数 kind='episode'、sync='indexed'、idempotency_key='llm-a-pruned-9912'，"
        "content 填：2026-12-21 林澈在星舟预发确认：支付签名验签偶发失败根因是 NTP 未同步导致时钟漂移超 90 秒；开启 chrony 强制步进同步后验签恢复，验收编号 NTP_FIX_9912。"
        "写完后调用 memtrace_recall（query='NTP_FIX_9912 时钟漂移'，space_ids 必须只含上述空间 ID）确认，最后回复 DONE。"
    )
    ep_a_pruned = run_episode(llm_client, args.llm_url, args.llm_model, a_sess, pruned_tools, a_pruned_sys, a_pruned_user, max_turns=4, max_tokens=500)
    a_sess.close()
    with httpx.Client(trust_env=False, timeout=30.0) as hc:
        vr = hc.post(f"{args.server1_url}/v1/tools/memtrace_recall", headers={"Authorization": f"Bearer {a_token}"},
                     json={"query": "NTP_FIX_9912 时钟漂移", "space_ids": [a_pruned_space], "top_k": 5})
        items = vr.json().get("results", []) if vr.status_code == 200 else []
    ep_a_pruned["space_id_target"] = a_pruned_space
    ep_a_pruned["verified_committed_in_target_space"] = any("NTP_FIX_9912" in (it.get("text") or "") for it in items)
    ep_a_pruned["verified_experiencer_ids"] = sorted({it.get("experiencer_id") for it in items if it.get("experiencer_id")})
    out["agent_a_pruned_schema_write"] = {
        "pruned_fields_exposed": {"memtrace_remember": ["kind", "content", "space_id", "sync", "idempotency_key"], "memtrace_recall": ["query", "space_ids", "top_k"]},
        "note": "Only host-facing OpenAI tool parameter declarations were pruned; execution still goes through real MCP memtrace_remember / memtrace_recall with server-side full validation.",
        "result": ep_a_pruned,
        "comparison_with_unpruned_raw_schema_run": {
            "unpruned_verified_committed_in_target_space": main_llm["agent_a_llm_write"]["verified_committed_via_mcp_recall"],
            "unpruned_tool_args_observed": [t["arguments"] for t in main_llm["agent_a_llm_write"]["tool_calls"]],
            "pruned_verified_committed_in_target_space": ep_a_pruned["verified_committed_in_target_space"],
        },
    }
    print(f"Agent A pruned schema: committed_in_target={ep_a_pruned['verified_committed_in_target_space']} tools={ep_a_pruned['tool_names_called']}", flush=True)

    # 3. Exact tokenizer scaling on a dedicated scaling space (never touches curated fixture space)
    tokenize_url = args.llm_url.rstrip("/").replace("/v1", "") + "/tokenize"
    # Handle if llm_url doesn't end with /v1 (default does)
    with httpx.Client(trust_env=False, timeout=60.0) as tc:
        rt = tc.post(tokenize_url, json={"content": "星舟计费网关测试 token 计数", "add_special": False})
        if rt.status_code != 200:
            raise RuntimeError(f"llama.cpp /tokenize unavailable at {tokenize_url}: {rt.status_code} {rt.text[:200]}")
        sample_tokens_len = len(rt.json()["tokens"])

    def count_tokens(text: str) -> int:
        if not text:
            return 0
        # chunk into <=200k char blocks to be gentle on tokenizer body
        total = 0
        step = 200_000
        with httpx.Client(trust_env=False, timeout=60.0) as tc:
            for i in range(0, len(text), step):
                r = tc.post(tokenize_url, json={"content": text[i:i + step], "add_special": False})
                r.raise_for_status()
                total += len(r.json()["tokens"])
        return total

    with httpx.Client(trust_env=False, timeout=30.0) as hc:
        r_sc = hc.post(f"{args.server1_url}/v1/spaces", headers={"Authorization": f"Bearer {a_token}"}, json={"space_kind": "agent_experience"})
        scale_sid = r_sc.json()["space_id"]

    scale_sess = HttpMcpSession(f"{args.server1_url}/mcp", a_token)
    scale_texts = []
    filler_details = [
        "值班交接日志记录：本班次华东机房入口交换机端口无丢包告警，例行巡检完成，测试环境压测流量保持在日常基线范围内，未发现异常重试尖峰。",
        "研发例会纪要：讨论了下周文档归档目录命名规范、测试环境镜像仓库清理周期以及新人开发环境搭建手册的补充章节，与支付网关生产策略无关。",
        "运维周报摘要：本周各非核心业务线的对象存储桶容量使用率均低于阈值，已完成生命周期规则复核，没有触发新的告警或工单升级。",
        "测试组进度同步：UI 自动化回归用例集新增了移动端视图适配检查，前端组件库版本锁在 patch 小版本，后端接口契约测试按计划推进中。",
    ]
    checkpoints = [20, 100, 300, 600]
    prev_target = 0
    scale_rows = []

    # Seed curated target memories into scaling space first so memtrace_context has relevant targets to pack
    seed_facts = [
        "星舟计费网关回滚规程验证摘要：回滚时将 GW_ROLLBACK_MODE 设置为 drain_only 并等待在途请求排空至少 45 秒，错误码 EPIPE_4021 对应强杀导致的部分扣费。",
        "星舟计费网关支付网关排障要点：重试间隔 800ms 场景下幂等请求头必须使用 X-Idempotency-Key，否则触发重复扣费。",
        "星舟计费网关镜像定版记录：生产正式 tag 为 1.4.3-rc2（billing-gw:1.4.3-rc2）。",
    ]
    for idx, t in enumerate(seed_facts):
        scale_sess.call_tool("memtrace_remember", {"kind": "episode", "space_id": scale_sid, "sync": "indexed", "source_kind": "user_direct", "content": t, "idempotency_key": f"scale-seed-{idx}-{scale_sid[:8]}"})

    for target in checkpoints:
        while len(scale_texts) < target - prev_target + (len(scale_texts) if prev_target == 0 else prev_target) and False:
            pass
        desired_new = target - (prev_target if prev_target > 0 else 0)
        start_n = len(scale_texts)
        for k in range(desired_new):
            base = filler_details[k % len(filler_details)]
            t = f"{base}（批次内序 {start_n + k + 1}，记录员轮值表编号 R-{7000 + k}，补充说明为模拟业务系统日常非关键变更备注，确保每条文本具有接近真实值班记录的字数规模与词汇多样性。）"
            scale_texts.append(t)
        # Write added episodes sequentially via real MCP remember
        for k, t in enumerate(scale_texts[start_n:]):
            scale_sess.call_tool("memtrace_remember", {
                "kind": "episode", "space_id": scale_sid, "sync": "indexed", "source_kind": "peer_agent",
                "content": t, "idempotency_key": f"scale-n-{start_n + k}-{scale_sid[:8]}",
            })
        prev_target = target

        naive_dump = "\n".join(scale_texts)
        naive_tokens = count_tokens(naive_dump)
        pack1 = scale_sess.call_tool("memtrace_context", {"query": "星舟计费网关 回滚 drain_only X-Idempotency-Key 镜像 tag", "space_ids": [scale_sid], "token_budget": 1200})[2]
        # Use structuredContent via fresh REST call for exact fields (text & used_tokens)
        with httpx.Client(trust_env=False, timeout=60.0) as hc:
            p1 = hc.post(f"{args.server1_url}/v1/tools/memtrace_context", headers={"Authorization": f"Bearer {a_token}"},
                         json={"query": "星舟计费网关 回滚 drain_only X-Idempotency-Key 镜像 tag", "space_ids": [scale_sid], "token_budget": 1200}).json()
            p2 = hc.post(f"{args.server1_url}/v1/tools/memtrace_context", headers={"Authorization": f"Bearer {a_token}"},
                         json={"query": "星舟计费网关 回滚 drain_only X-Idempotency-Key 镜像 tag", "space_ids": [scale_sid], "token_budget": 2000}).json()
        pack1_exact_tokens = count_tokens(p1["text"])
        pack2_exact_tokens = count_tokens(p2["text"])
        row = {
            "noise_episode_count": target,
            "total_episodes_in_scaling_space": target + len(seed_facts),
            "avg_chars_per_noise_episode": round(sum(len(x) for x in scale_texts) / max(1, len(scale_texts)), 1),
            "naive_full_history_raw_chars": len(naive_dump),
            "naive_full_history_exact_qwen_tokens": naive_tokens,
            "naive_fits_within_8192_ctx_alone": naive_tokens <= 8192,
            "naive_fits_within_6000_token_input_budget": naive_tokens <= 6000,
            "context_pack_budget_1200": {
                "memtrace_reported_used_tokens_heuristic": p1.get("used_tokens"),
                "exact_qwen_bpe_tokens_of_pack_text": pack1_exact_tokens,
                "partial": p1.get("partial"),
                "included_items_total": sum(len(s["items"]) for s in p1.get("sections", [])),
                "pack_text_chars": len(p1["text"]),
                "ratio_naive_tokens_to_pack_tokens": round(naive_tokens / max(1, pack1_exact_tokens), 2),
            },
            "context_pack_budget_2000": {
                "memtrace_reported_used_tokens_heuristic": p2.get("used_tokens"),
                "exact_qwen_bpe_tokens_of_pack_text": pack2_exact_tokens,
                "partial": p2.get("partial"),
                "included_items_total": sum(len(s["items"]) for s in p2.get("sections", [])),
            },
        }
        scale_rows.append(row)
        print(f"Scale N={target}: naive_tokens={naive_tokens} pack1200_exact_tokens={pack1_exact_tokens} (heuristic {p1.get('used_tokens')}) ratio={row['context_pack_budget_1200']['ratio_naive_tokens_to_pack_tokens']}x", flush=True)

    scale_sess.close()
    out["tokenize_context_scaling"] = {
        "tokenizer_endpoint": tokenize_url,
        "tokenizer_method": "POST /tokenize add_special=false on exact UTF-8 strings; counts are exact Qwen2.5 BPE token counts (no char-based approximation)",
        "scaling_space_id": scale_sid,
        "note_on_pack_counting": "Pack token counts use /tokenize on ContextPack `text` field (the text embedded into MCP content); heuristic is MemTrace's internal estimate_tokens reported in used_tokens. Naive dump is all noise episodes concatenated without separator overhead.",
        "heuristic_self_check_sample_tokens": sample_tokens_len,
        "rows": scale_rows,
    }
    out["overall_completed"] = True
    out["finished_at"] = datetime.now(timezone.utc).isoformat()
    Path(args.report).write_text(json.dumps(out, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print("Supplement completed ->", args.report)


if __name__ == "__main__":
    main()
