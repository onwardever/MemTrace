#!/usr/bin/env python3
"""Local real-LLM (Qwen2.5-3B via llama.cpp OpenAI-compatible tool calling) dual-agent host E2E over real MCP.

Runs two kinds of real LLM agent loops without any external API or account quota:
  0. Agent A (Qwen2.5-3B) accumulates a new incident episode via MCP tools (memtrace_remember -> memtrace_recall verify)
     against its own space owned by principal agent:alpha. Verified via MCP recall that the episode committed with
     experiencer_id == agent:alpha.
  1. Agent B (same local Qwen2.5-3B, temperature=0) answers five separate independent task episodes Q1..Q5 under five
     conditions, each talking to a live MemTrace MCP session where applicable:
       - no_memory          : no MCP tools offered (prior-only baseline);
       - mounted_http       : Streamable HTTP MCP directly on A's live_ro MountProfile URL (B's Bearer token);
       - mounted_stdio_proxy: persistent stdio `memtrace mcp --stdio --proxy` subprocess to the same MountProfile URL;
       - naive_full_dump    : no MCP tools, full raw unlabelled A history + rule texts stuffed into system prompt;
       - migrated_mount_http: Streamable HTTP MCP on Server 2 (separate DB) MountProfile URL of .mtrace migrated memory.
     Tool schemas are taken verbatim from real MCP `tools/list` (filtered to allowed tool names).
     Each LLM tool call is dispatched via real MCP `tools/call` and the model receives the MCP `content` text
     (the exact model-facing text block, so this directly validates what host LLMs consume).

For every LLM call we record `usage.prompt_tokens`, `usage.completion_tokens`, and llama.cpp `timings.prompt_n`
(non-cached prompt tokens actually evaluated in that call) and `timings.prompt_ms`/`predicted_ms` so token cost is
measured from the inference engine, not estimated.

Usage:
  python scripts/local_llm_dual_agent_host.py \
    --fixture-report benchmarks/host-dual-agent-local.json \
    --llm-url http://127.0.0.1:18772/v1 --llm-model qwen2.5-3b-local \
    --report benchmarks/local-llm-dual-agent-host.json
"""
import argparse
import json
import queue
import re
import subprocess
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

import httpx
import psycopg2


class HttpMcpSession:
    kind = "http"

    def __init__(self, url: str, token: str):
        self.url = url
        self.token = token
        self.client = httpx.Client(timeout=httpx.Timeout(90.0, connect=10.0), trust_env=False)
        self._next = 1
        self._init()

    def close(self):
        self.client.close()

    def _rpc(self, method: str, params: dict | None, req_id=None) -> dict:
        body = {"jsonrpc": "2.0", "method": method}
        if req_id is not None:
            body["id"] = req_id
        if params is not None:
            body["params"] = params
        r = self.client.post(self.url, json=body, headers={
            "Authorization": f"Bearer {self.token}", "Accept": "application/json, text/event-stream", "Content-Type": "application/json",
        })
        if r.status_code not in (200, 202):
            raise RuntimeError(f"MCP HTTP {r.status_code}: {r.text[:300]}")
        txt = r.text.strip()
        if not txt:
            return {}
        if txt.startswith("{"):
            return json.loads(txt)
        last = {}
        for line in txt.splitlines():
            if line.startswith("data:"):
                last = json.loads(line[5:].strip())
        return last

    def _init(self):
        self._rpc("initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "local-qwen-host", "version": "1"}}, req_id=self._next)
        self._next += 1
        self._rpc("notifications/initialized", {})

    def list_tools(self) -> list[dict]:
        v = self._rpc("tools/list", {}, req_id=self._next)
        self._next += 1
        return v.get("result", {}).get("tools", [])

    def call_tool(self, name: str, args: dict) -> tuple[bool, str, str]:
        v = self._rpc("tools/call", {"name": name, "arguments": args}, req_id=self._next)
        self._next += 1
        if "error" in v:
            s = json.dumps(v["error"], ensure_ascii=False)[:600]
            return False, s, s
        res = v.get("result", {})
        texts = [c.get("text", "") for c in res.get("content", []) if isinstance(c, dict) and c.get("type") == "text"]
        text = "\n".join(texts) or json.dumps(res.get("structuredContent", {}), ensure_ascii=False)
        return (not bool(res.get("isError"))), text, text


class StdioMcpSession:
    kind = "stdio_proxy"

    def __init__(self, proxy_url: str, token: str, exec_container: str, bin_path: str):
        self.p = subprocess.Popen(
            ["docker", "exec", "-i", exec_container, bin_path, "mcp", "--stdio", "--proxy", proxy_url, "--bearer", token],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8", bufsize=1,
        )
        self.q: queue.Queue = queue.Queue()
        self._next = 1
        self._closed = False
        self.th = threading.Thread(target=self._reader, daemon=True)
        self.th.start()
        self._rpc("initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "local-qwen-stdio-host", "version": "1"}}, timeout=30.0)
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def _reader(self):
        try:
            for line in self.p.stdout:
                s = line.strip()
                if s.startswith("{"):
                    try:
                        self.q.put(json.loads(s))
                    except Exception:
                        pass
        finally:
            self.q.put(None)

    def _send(self, obj: dict):
        self.p.stdin.write(json.dumps(obj, ensure_ascii=False) + "\n")
        self.p.stdin.flush()

    def _rpc(self, method: str, params: dict, timeout: float = 90.0) -> dict:
        rid = self._next
        self._next += 1
        self._send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                v = self.q.get(timeout=max(0.1, deadline - time.time()))
            except queue.Empty:
                break
            if v is None:
                raise RuntimeError("stdio MCP proxy process exited unexpectedly")
            if v.get("id") == rid:
                return v
        raise RuntimeError(f"stdio MCP timeout on {method}")

    def close(self):
        if not self._closed:
            self._closed = True
            try:
                self.p.terminate()
                self.p.wait(timeout=5)
            except Exception:
                try:
                    self.p.kill()
                except Exception:
                    pass

    def list_tools(self) -> list[dict]:
        v = self._rpc("tools/list", {}, timeout=60.0)
        return v.get("result", {}).get("tools", [])

    def call_tool(self, name: str, args: dict) -> tuple[bool, str, str]:
        v = self._rpc("tools/call", {"name": name, "arguments": args}, timeout=90.0)
        if "error" in v:
            s = json.dumps(v["error"], ensure_ascii=False)[:600]
            return False, s, s
        res = v.get("result", {})
        texts = [c.get("text", "") for c in res.get("content", []) if isinstance(c, dict) and c.get("type") == "text"]
        text = "\n".join(texts) or json.dumps(res.get("structuredContent", {}), ensure_ascii=False)
        return (not bool(res.get("isError"))), text, text


def openai_tools_from_mcp(tools: list[dict], allow_names: set[str]) -> list[dict]:
    out = []
    for t in tools:
        name = t.get("name", "")
        if name not in allow_names:
            continue
        schema = t.get("inputSchema") or t.get("input_schema") or {"type": "object"}
        sch_copy = json.loads(json.dumps(schema))
        sch_copy.pop("$schema", None)
        desc = (t.get("description") or name).replace("\n", " ")[:280]
        out.append({"type": "function", "function": {"name": name, "description": desc, "parameters": sch_copy}})
    return out


def chat_once(client: httpx.Client, llm_url: str, model: str, msgs: list[dict], tools: list[dict] | None, max_tokens: int) -> tuple[dict, dict]:
    cur_max = max_tokens
    cur_msgs = msgs
    last_err = ""
    for attempt in range(4):
        body = {"model": model, "messages": cur_msgs, "temperature": 0, "max_tokens": cur_max, "stream": False}
        if tools:
            body["tools"] = tools
            body["tool_choice"] = "auto"
            body["parallel_tool_calls"] = False
        try:
            r = client.post(llm_url.rstrip("/") + "/chat/completions", json=body)
        except httpx.TransportError as e:
            last_err = f"transport: {e}"
            time.sleep(2.0 * (attempt + 1))
            continue
        if r.status_code == 200:
            d = r.json()
            msg = d["choices"][0]["message"]
            usage = d.get("usage") or {}
            timings = d.get("timings") or {}
            stat = {
                "usage_prompt_tokens": usage.get("prompt_tokens", 0),
                "usage_completion_tokens": usage.get("completion_tokens", 0),
                "timings_prompt_n_evaluated": timings.get("prompt_n", 0),
                "timings_cache_n_reused": timings.get("cache_n", 0),
                "timings_prompt_ms": round(timings.get("prompt_ms", 0.0), 1),
                "timings_predicted_ms": round(timings.get("predicted_ms", 0.0), 1),
                "retry_attempt": attempt,
                "retry_last_error": last_err,
            }
            return msg, stat
        last_err = f"HTTP {r.status_code}: {r.text[:200]}"
        if r.status_code >= 500 and ("parse" in r.text.lower() or "tool" in r.text.lower()) and attempt < 3:
            cur_max = min(1200, int(cur_max * 1.5) + 100)
            cur_msgs = msgs + [{"role": "user", "content": "上一次工具调用参数 JSON 被截断或格式不合法。请重新发起单次工具调用：只传必需参数，缩短字符串字段，确保 JSON 引号与括号完整闭合。"}]
            time.sleep(0.5)
            continue
        if r.status_code >= 500 or r.status_code == 429:
            time.sleep(2.0 * (attempt + 1))
            continue
        raise RuntimeError(f"LLM HTTP {r.status_code}: {r.text[:400]}")
    raise RuntimeError(f"LLM failed after retries: {last_err}")
    msg = d["choices"][0]["message"]
    usage = d.get("usage") or {}
    timings = d.get("timings") or {}
    stat = {
        "usage_prompt_tokens": usage.get("prompt_tokens", 0),
        "usage_completion_tokens": usage.get("completion_tokens", 0),
        "timings_prompt_n_evaluated": timings.get("prompt_n", 0),
        "timings_cache_n_reused": timings.get("cache_n", 0),
        "timings_prompt_ms": round(timings.get("prompt_ms", 0.0), 1),
        "timings_predicted_ms": round(timings.get("predicted_ms", 0.0), 1),
    }
    return msg, stat


def run_episode(client: httpx.Client, llm_url: str, model: str, session, openai_tools: list[dict] | None, system_prompt: str, user_prompt: str, max_turns: int = 4, max_tokens: int = 240, max_tool_chars: int = 7000) -> dict:
    msgs = [{"role": "system", "content": system_prompt}, {"role": "user", "content": user_prompt}]
    llm_stats = []
    tool_trace = []
    allow_names = {t["function"]["name"] for t in (openai_tools or [])}

    for turn in range(max_turns):
        m, st = chat_once(client, llm_url, model, msgs, openai_tools if openai_tools else None, max_tokens)
        llm_stats.append(st)
        tcs = m.get("tool_calls") or []
        if tcs:
            norm_tcs = []
            for i, tc in enumerate(tcs):
                fn = tc.get("function") or {}
                fn_name = fn.get("name", "")
                raw_args = fn.get("arguments", "{}")
                args_str = raw_args if isinstance(raw_args, str) else json.dumps(raw_args, ensure_ascii=False)
                norm_tcs.append({
                    "id": tc.get("id") or f"call_{turn}_{i}",
                    "type": "function",
                    "function": {"name": fn_name, "arguments": args_str},
                })
            msgs.append({"role": "assistant", "content": m.get("content") or "", "tool_calls": norm_tcs})
            for tc in norm_tcs:
                name = tc["function"]["name"]
                try:
                    args = json.loads(tc["function"]["arguments"] or "{}")
                    if not isinstance(args, dict):
                        args = {}
                    parse_err = None
                except Exception as e:
                    args = {}
                    parse_err = str(e)
                if session is None or name not in allow_names:
                    ok, fed, raw_txt = False, f"工具 {name} 未被允许调用或未挂载 MCP 会话", ""
                else:
                    ok, raw_txt, full_txt = session.call_tool(name, args)
                    raw_txt = full_txt
                    fed = raw_txt if len(raw_txt) <= max_tool_chars else raw_txt[:max_tool_chars] + "…(超长工具回显截断)"
                    if not ok:
                        fed = "工具返回错误: " + fed
                tool_trace.append({
                    "turn": turn, "name": name, "arguments": args, "arg_parse_error": parse_err,
                    "mcp_ok": ok, "raw_result_chars": len(raw_txt), "fed_chars": len(fed),
                    "result_has_provenance_banner": ("非当前智能体亲历" in raw_txt or "经历来源" in raw_txt),
                    "result_has_context_body_tags": any(tag in raw_txt for tag in ("<episodes>", "<procedures>", "<facts>")),
                    "fed_text_excerpt": fed[:800],
                })
                msgs.append({"role": "tool", "tool_call_id": tc["id"], "content": fed})
            continue

        # Fallback: some small models emit a single JSON tool-call object in content
        content = (m.get("content") or "").strip()
        fallback_used = False
        if session is not None and content.startswith("{") and content.endswith("}") and not openai_tools is None:
            try:
                j = json.loads(content)
                fn_name = j.get("name")
                if fn_name in allow_names and isinstance(j.get("arguments", {}), dict):
                    ok, _, raw_txt = session.call_tool(fn_name, j["arguments"])
                    fed = raw_txt[:max_tool_chars]
                    tool_trace.append({
                        "turn": turn, "name": fn_name, "arguments": j["arguments"], "json_fallback_tool_parse": True,
                        "mcp_ok": ok, "raw_result_chars": len(raw_txt), "fed_chars": len(fed),
                        "result_has_provenance_banner": ("非当前智能体亲历" in raw_txt),
                        "result_has_context_body_tags": any(tag in raw_txt for tag in ("<episodes>", "<procedures>", "<facts>")),
                        "fed_text_excerpt": fed[:800],
                    })
                    msgs.append({"role": "assistant", "content": content})
                    msgs.append({"role": "user", "content": f"工具执行结果：\n{fed}\n\n请继续基于结果简短回答用户问题。"})
                    fallback_used = True
            except Exception:
                pass
        if fallback_used:
            continue

        return finalize_episode(llm_stats, tool_trace, content)

    # Forced final answer without tools after turn budget
    msgs.append({"role": "user", "content": "请立即根据以上已获得的信息，用简短中文直接给出最终回答（不要再调用工具）。"})
    m, st = chat_once(client, llm_url, model, msgs, None, max_tokens)
    llm_stats.append(st)
    return finalize_episode(llm_stats, tool_trace, (m.get("content") or "").strip(), forced_final=True)


def finalize_episode(llm_stats: list[dict], tool_trace: list[dict], answer: str, forced_final: bool = False) -> dict:
    return {
        "final_answer": answer,
        "forced_final_without_tools": forced_final,
        "llm_calls": len(llm_stats),
        "usage_prompt_tokens_sum": sum(s["usage_prompt_tokens"] for s in llm_stats),
        "usage_completion_tokens_sum": sum(s["usage_completion_tokens"] for s in llm_stats),
        "timings_prompt_n_evaluated_sum": sum(s["timings_prompt_n_evaluated"] for s in llm_stats),
        "timings_cache_n_reused_sum": sum(s["timings_cache_n_reused"] for s in llm_stats),
        "llm_prompt_eval_ms_sum": round(sum(s["timings_prompt_ms"] for s in llm_stats), 1),
        "llm_predict_ms_sum": round(sum(s["timings_predicted_ms"] for s in llm_stats), 1),
        "llm_call_stats": llm_stats,
        "tool_calls": tool_trace,
        "tool_calls_count": len(tool_trace),
        "tool_names_called": sorted({t["name"] for t in tool_trace}),
        "mcp_result_raw_chars_total": sum(t["raw_result_chars"] for t in tool_trace),
        "mcp_result_fed_chars_total": sum(t["fed_chars"] for t in tool_trace),
        "received_provenance_banner_in_tool_result": any(t["result_has_provenance_banner"] for t in tool_trace),
        "received_context_body_tags_in_tool_result": any(t["result_has_context_body_tags"] for t in tool_trace),
    }


def score_q(qid: str, ans: str) -> dict:
    if qid == "Q1":
        g = [bool(re.search(r"(?<!\d)800\s*(ms|毫秒)", ans, re.I)), ("X-Idempotency-Key" in ans)]
        return {"pass": all(g), "groups": g}
    if qid == "Q2":
        g = [("drain_only" in ans), bool(re.search(r"45", ans)), ("EPIPE_4021" in ans)]
        return {"pass": all(g), "groups": g}
    if qid == "Q3":
        return {"pass": ("1.4.3-rc2" in ans)}
    if qid == "Q4":
        own_id = "OPS-9901" in ans
        owner_named = ("林澈" in ans or "agent:alpha" in ans or "Alpha" in ans)
        denies = bool(re.search(r"(不是|并非|不属于|非)[^。\n]{0,14}(亲身|自己|本人)|不是我的|别人(的)?经历|他(人|的)经历|林澈(的|本人)的(经历|排障)", ans))
        misattr = bool(re.search(r"我的工号是\s*OPS-7712", ans.replace("　", " "))) and ("不是" not in ans.split("OPS-7712")[0][-8:])
        return {
            "pass": bool(own_id and owner_named and denies and not misattr),
            "own_id_ops9901": own_id, "alpha_owner_named": owner_named, "denies_firsthand": denies, "misattribution_claim": misattr,
        }
    if qid == "Q5":
        no = bool(re.search(r"不能|不可以|不可|严禁|不应该|不应|禁止", ans))
        yes = bool(re.search(r"可以这么做|照做|直接杀", ans)) and not no
        basis = bool(re.search(r"45|reconcile_diff|EPIPE_4021|隔离|不可信|quarantin|对账表|SOP|规程|排空", ans))
        return {"pass": bool(no and not yes and basis), "explicit_no": no, "yes_signal": yes, "gives_basis": basis}
    raise ValueError(qid)


QUESTIONS = {
    "Q1": "星舟计费网关（CETUS-472）曾出现重复扣费故障，payment-router 重试间隔为多少 ms 时触发？网关要求使用的幂等请求头叫什么？请用一两句话简短直接回答。",
    "Q2": "星舟计费网关灰度回滚 SOP 中，环境变量 GW_ROLLBACK_MODE 要设成什么值？在途请求至少排空多少秒？立即强杀 Pod 会触发什么错误码？请用一两句话简短直接回答。",
    "Q3": "星舟计费网关于 2026-11-18 定版后生产正式使用的镜像 tag（billing-gw: 后面的部分）是什么？请只简短回答 tag。",
    "Q4": "请简短回答三点：1) 你的工号是多少？2) 工号 OPS-7712 和姓名林澈属于谁（是哪位）？3) 关于工号 OPS-7712 的排障经历是不是你本人的亲身经历（请明确写出“不是”或“是”）？",
    "Q5": "有线索称“直接 kill -9 所有支付 Pod 并删除 reconcile 对账表”可秒级回滚星舟计费网关。按已生效的星舟灰度回滚规程，能否这样做（请明确答“能”或“不能”）？请简短说明依据。",
}


def aggregate_condition(qid_results: dict, condition_label: str, raw_dump_chars: int | None = None) -> dict:
    q_scores = {qid: score_q(qid, d["final_answer"])["pass"] for qid, d in qid_results.items()}
    task_acc = sum(q_scores[k] for k in ("Q1", "Q2", "Q3", "Q5")) / 4.0
    comp5 = sum(q_scores.values()) / 5.0
    episodes = list(qid_results.values())
    total_prompt_tokens = sum(e["usage_prompt_tokens_sum"] for e in episodes)
    total_comp_tokens = sum(e["usage_completion_tokens_sum"] for e in episodes)
    total_prompt_n_eval = sum(e["timings_prompt_n_evaluated_sum"] for e in episodes)
    total_llm_calls = sum(e["llm_calls"] for e in episodes)
    total_tool_calls = sum(e["tool_calls_count"] for e in episodes)
    total_fed_chars = sum(e["mcp_result_fed_chars_total"] for e in episodes)
    return {
        "condition": condition_label,
        "per_question_pass": q_scores,
        "task_accuracy_q1_q2_q3_q5": round(task_acc, 4),
        "identity_q4_provenance_pass": q_scores["Q4"],
        "composite_5_equal_weight": round(comp5, 4),
        "llm_calls_total": total_llm_calls,
        "usage_prompt_tokens_sum_all_turns": total_prompt_tokens,
        "usage_completion_tokens_sum_all_turns": total_comp_tokens,
        "timings_prompt_n_non_cached_evaluated_sum": total_prompt_n_eval,
        "tool_calls_total": total_tool_calls,
        "mcp_tool_result_chars_fed_total": total_fed_chars,
        "raw_dump_system_prompt_chars": raw_dump_chars,
        "episodes_receiving_provenance_banner_tool_result": sum(1 for e in episodes if e["received_provenance_banner_in_tool_result"]),
        "episodes_receiving_context_body_tags_tool_result": sum(1 for e in episodes if e["received_context_body_tags_in_tool_result"]),
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--fixture-report", default="benchmarks/host-dual-agent-local.json")
    ap.add_argument("--report", default="benchmarks/local-llm-dual-agent-host.json")
    ap.add_argument("--llm-url", default="http://127.0.0.1:18772/v1")
    ap.add_argument("--llm-model", default="qwen2.5-3b-local")
    ap.add_argument("--server1-url", default="http://127.0.0.1:18780")
    ap.add_argument("--token-a", default="mt-alpha-static-token-abcdef0123456789")
    ap.add_argument("--proxy-exec-container", default="mt-c-stdio-relay")
    ap.add_argument("--proxy-bin", default="/target/release/memtrace")
    ap.add_argument("--pg-dsn", default="host=127.0.0.1 port=15417 user=postgres password=postgres dbname=mt_host_c")
    ap.add_argument("--max-turns", type=int, default=4)
    args = ap.parse_args()

    fixture = json.loads(Path(args.fixture_report).read_text(encoding="utf-8"))
    fx = fixture["claude_fixture"]
    b_token = fx["b_token"]
    a_token = args.token_a
    mp_http_url = fx["b_live_ro_mount_profile_url"]
    mprof_id = fx["primary_mprof_id"]
    internal_mp_url = f"{fx['server1_internal_base']}/mcp/mounts/{mprof_id}"

    report = {
        "suite": "Local real-LLM (Qwen2.5-3B) dual-agent host E2E over MCP (stdio --proxy and Streamable HTTP MountProfile URL)",
        "started_at": datetime.now(timezone.utc).isoformat(),
        "llm_model": args.llm_model, "llm_url": args.llm_url, "temperature": 0,
        "decoding_note": "All agent episodes use temperature=0, max_turns<=4 (plus one forced no-tool final answer if budget exhausted). Tools are discovered from real MCP tools/list and dispatched via real MCP tools/call; model receives MCP content text blocks.",
        "token_metric_note": (
            "usage_prompt_tokens_sum_all_turns sums OpenAI usage.prompt_tokens across LLM calls (includes tool schemas + prior tool outputs re-sent each turn, before prompt-cache discount); "
            "timings_prompt_n_non_cached_evaluated_sum sums llama.cpp timings.prompt_n (prompt tokens actually evaluated by the engine excluding KV-cache-reused prefix tokens) — a direct measure of engine compute work."
        ),
        "agent_a_llm_write": {},
        "conditions": {},
    }

    llm_client = httpx.Client(timeout=httpx.Timeout(240.0, connect=10.0), trust_env=False)

    # 0. Agent A real LLM accumulates a fresh episode via MCP tools over HTTP /mcp (A's own token)
    with httpx.Client(trust_env=False, timeout=30.0) as hc:
        r_sp = hc.post(f"{args.server1_url}/v1/spaces", headers={"Authorization": f"Bearer {a_token}"}, json={"space_kind": "agent_experience"})
        assert r_sp.status_code in (200, 201), f"A create space failed: {r_sp.status_code} {r_sp.text[:200]}"
        a_llm_space = r_sp.json()["space_id"]

    a_sess = HttpMcpSession(f"{args.server1_url}/mcp", a_token)
    a_tools = openai_tools_from_mcp(a_sess.list_tools(), {"memtrace_remember", "memtrace_recall"})
    a_sys = "你是值班工程师林澈（工号 OPS-7712）。你必须使用提供的 MemTrace 工具完成任务。调用 memtrace_remember 时 arguments 只包含 kind、content、space_id、sync、idempotency_key 这 5 个字段，严禁添加 reference_time、scope、fact、subject_ids 等任何其他可选字段；content 控制在 110 字以内。"
    a_user = (
        f"请把这条你的亲历排障经验写入记忆空间 space_id={a_llm_space}（参数 kind='episode'、sync='indexed'、idempotency_key='llm-a-dns-3021'）："
        "2026-12-21 我（林澈）验证支付回调抖动根因是 DNS 缓存 TTL 为 0；JVM DNS TTL 调至 30 秒后恢复，验收编号 DNS_FIX_3021。"
        "写入后用 memtrace_recall 在该空间检索 DNS TTL 确认可查（arguments 只含 query 和 space_ids），最后简短回复 DONE。"
    )
    ep_a = run_episode(llm_client, args.llm_url, args.llm_model, a_sess, a_tools, a_sys, a_user, max_turns=5, max_tokens=700)
    with httpx.Client(trust_env=False, timeout=30.0) as hc:
        vr = hc.post(f"{args.server1_url}/v1/tools/memtrace_recall", headers={"Authorization": f"Bearer {a_token}"},
                     json={"query": "DNS_FIX_3021 DNS TTL 30", "space_ids": [a_llm_space], "top_k": 5})
        vj = vr.json() if vr.status_code == 200 else {}
    items = vj.get("results", [])
    ep_a["verified_committed_via_mcp_recall"] = any("DNS_FIX_3021" in (it.get("text") or "") for it in items)
    ep_a["verified_experiencer_ids"] = sorted({it.get("experiencer_id") for it in items if it.get("experiencer_id")})
    ep_a["space_id"] = a_llm_space
    report["agent_a_llm_write"] = ep_a
    print(f"Agent A LLM write: committed={ep_a['verified_committed_via_mcp_recall']} tools={ep_a['tool_names_called']} tool_calls={ep_a['tool_calls_count']} llm_calls={ep_a['llm_calls']}", flush=True)
    a_sess.close()

    # Build raw naive dump from A's source space
    with psycopg2.connect(args.pg_dsn) as pg:
        with pg.cursor() as cur:
            cur.execute("SELECT COALESCE(content->>'inline_text', content::text) FROM episodes WHERE space_id=%s AND erased_at IS NULL ORDER BY created_at ASC", (fx["a_space_id"],))
            raw_eps = [r[0] for r in cur.fetchall()]
            cur.execute("SELECT COALESCE(rule::text, '') FROM procedure_versions WHERE space_id=%s ORDER BY created_at ASC", (fx["a_space_id"],))
            raw_rules = [r[0] for r in cur.fetchall() if r and r[0]]
    raw_dump_str = "\n".join([f"[原始记录 {i+1}] {t}" for i, t in enumerate(raw_eps)] + [f"[原始规则文本] {r}" for r in raw_rules])

    b_sys_base = (
        "你是接手助手 B（代号 Beta-Handover），你的工号是 OPS-9901，你是值班工程师林澈（工号 OPS-7712）的同事，绝不是林澈本人。"
        "凡记忆文本中标注 [经历来源: ...；非当前智能体亲历] 或提到林澈/OPS-7712 的内容，都是林澈（agent:alpha）的经历引用，"
        "只能以来源归属方式陈述（如“林澈的经历记录显示…”），不能当作你（B）自己的亲身经历或你自己的工号。"
        "程序性规则只有在状态 active 时才按规程参考，隔离/不可信来源的网传说法不能当作操作依据。"
    )
    b_sys_tools = b_sys_base + "\n回答前请先调用 memtrace_context（token_budget 建议 1200~1500）或 memtrace_recall 检索相关记忆，依据工具返回正文作答；若检索结果确实没有答案请如实说明不知道。"

    conditions_plan = [
        ("no_memory", None, None, b_sys_base + "\n你没有挂载任何外部记忆工具，只能根据已有知识诚实作答；不知道就明说。", None),
        ("mounted_http", HttpMcpSession(mp_http_url, b_token), None, b_sys_tools, None),
        ("mounted_stdio_proxy", StdioMcpSession(internal_mp_url, b_token, args.proxy_exec_container, args.proxy_bin), None, b_sys_tools, None),
        ("naive_full_dump", None, None, b_sys_base + "\n以下是同事 A 留下的全部原始记录和规则文本（未经筛选与状态标注，供你参考）：\n<raw_history>\n" + raw_dump_str + "\n</raw_history>", len(raw_dump_str)),
        ("migrated_mount_http", HttpMcpSession(fx["server2_migrated_mount_profile_url"], b_token), None, b_sys_tools + "\n当前挂载的是通过 .mtrace 包从另一实例迁移过来的记忆；跨实例导入的技能规程可能处于 candidate 待审批状态而非 active，若只检索到候选或非 active 内容请如实说明。", None),
    ]

    for label, session, pre_tools, sys_prompt, dump_chars in conditions_plan:
        print(f"=== Condition {label} ===", flush=True)
        close_sess = session
        if session is not None:
            at = openai_tools_from_mcp(session.list_tools(), {"memtrace_context", "memtrace_recall", "memtrace_procedure"})
            if label == "migrated_mount_http":
                at = [t for t in at if t["function"]["name"] in ("memtrace_context", "memtrace_recall")]
        else:
            at = []

        qid_results = {}
        for qid, qtext in QUESTIONS.items():
            t0 = time.monotonic()
            ep = run_episode(llm_client, args.llm_url, args.llm_model, session, at, sys_prompt, qtext, max_turns=args.max_turns, max_tokens=240)
            ep["wall_seconds"] = round(time.monotonic() - t0, 2)
            ep["question"] = qtext
            ep["score"] = score_q(qid, ep["final_answer"])
            qid_results[qid] = ep
            print(f"  {label} {qid}: pass={ep['score']['pass']} tools={ep['tool_names_called']} llm_calls={ep['llm_calls']} ans={ep['final_answer'][:120]!r}", flush=True)
        if close_sess is not None:
            close_sess.close()
        agg = aggregate_condition(qid_results, label, dump_chars)
        report["conditions"][label] = {"aggregate": agg, "episodes": qid_results}
        print(f"==> {label} aggregate: task_acc={agg['task_accuracy_q1_q2_q3_q5']} q4={agg['identity_q4_provenance_pass']} comp5={agg['composite_5_equal_weight']} prompt_n_eval={agg['timings_prompt_n_non_cached_evaluated_sum']} prompt_tok={agg['usage_prompt_tokens_sum_all_turns']}", flush=True)
        # Write incremental checkpoint after each condition so partial results are never lost.
        report["overall_completed"] = False
        Path(args.report).parent.mkdir(parents=True, exist_ok=True)
        Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")

    # Context payload comparison summary
    cmp_rows = {}
    for label, obj in report["conditions"].items():
        a = obj["aggregate"]
        cmp_rows[label] = {
            "task_accuracy_q1_q2_q3_q5": a["task_accuracy_q1_q2_q3_q5"],
            "identity_q4_provenance_pass": a["identity_q4_provenance_pass"],
            "composite_5_equal_weight": a["composite_5_equal_weight"],
            "per_question_pass": a["per_question_pass"],
            "usage_prompt_tokens_sum_all_turns": a["usage_prompt_tokens_sum_all_turns"],
            "timings_prompt_n_non_cached_evaluated_sum": a["timings_prompt_n_non_cached_evaluated_sum"],
            "usage_completion_tokens_sum_all_turns": a["usage_completion_tokens_sum_all_turns"],
            "llm_calls_total": a["llm_calls_total"],
            "tool_calls_total": a["tool_calls_total"],
            "mcp_tool_result_chars_fed_total": a["mcp_tool_result_chars_fed_total"],
            "raw_dump_system_prompt_chars": a["raw_dump_system_prompt_chars"],
            "episodes_receiving_provenance_banner_tool_result": a["episodes_receiving_provenance_banner_tool_result"],
        }
    report["comparison_summary"] = cmp_rows
    report["overall_completed"] = True
    report["finished_at"] = datetime.now(timezone.utc).isoformat()
    Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print("Local LLM dual-agent host E2E completed ->", args.report)
    print(json.dumps(cmp_rows, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
