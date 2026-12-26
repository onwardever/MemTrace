#!/usr/bin/env python3
"""Real Claude Code host E2E for Batch C (isolated --mcp-config, no global config writes, no session persistence).

Prerequisites: scripts/dual_agent_host_e2e.py has produced its report (default benchmarks/host-dual-agent-local.json)
against the running MemTrace servers, with live MountProfile URLs retained in `claude_fixture`.

Runs real Claude Code CLI (native claude.exe, spawned without cmd.exe shell so UTF-8 prompts pass verbatim) sequentially:
  1. agent_a_claude_write   Claude A (own static token, principal agent:alpha) writes and recalls an episode via MCP tools;
                            verified via MCP recall that the memory committed with experiencer_id=agent:alpha.
  2. b_no_memory            Claude B with empty mcpServers and zero tools, answering Q1..Q5 (identity prior baseline).
  3. b_mounted_http         Claude B mounted to A's live_ro MountProfile URL over native HTTP MCP (Bearer token).
  4. b_mounted_stdio_proxy  Claude B mounted over stdio `memtrace mcp --stdio --proxy` (bridged via `docker exec -i`).
  5. b_naive_full_dump      Claude B with zero tools, injected with A's full raw unlabelled episode + rule text dump
                            (no provenance banners, includes quarantined rumor text) via system prompt — naive stuffing baseline.
  6. b_migrated_mount_http  Claude B mounting A's memory migrated via signed .mtrace into a SEPARATE MemTrace instance
                            (Server 2 on a different DB), via that server's MountProfile URL over HTTP MCP.

Isolation measures for every run:
  --strict-mcp-config --mcp-config <per-run file>   ignore all other MCP configs
  --setting-sources ""                              ignore user/project/local settings files
  --no-session-persistence                          do not write session transcripts to ~/.claude/projects
  --tools ""                                        disable ALL built-in tools (no Bash/Read/Write/Web etc.)
  --permission-mode dontAsk                         deny any non-allowed tool without prompting
  --allowedTools <explicit mcp tool names...>        at end of argv so variadic never swallows prompt
  fresh empty cwd per run, --max-turns 8 per run
  NEVER passes --bare (so normal OAuth/keychain auth is preserved).

Metrics recorded per run: exact Anthropic API `usage` fields from final result event, `modelUsage`, `num_turns`,
`duration_ms`, `total_cost_usd` (as reported), `is_error`, tool_use names/inputs, tool_result text snippets and
banner/body presence checks, raw final answer, and transparent per-question regex-group scores.
"""
import argparse
import json
import os
import re
import shutil
import subprocess
import time
from datetime import datetime, timezone
from pathlib import Path

import psycopg2


def find_claude_exe() -> str:
    w = shutil.which("claude")
    if not w:
        raise RuntimeError("claude CLI not found on PATH")
    cand = Path(os.path.dirname(os.path.abspath(w))) / "node_modules" / "@anthropic-ai" / "claude-code" / "bin" / "claude.exe"
    if cand.is_file():
        return str(cand)
    return w


def mcp_text_of_result_block(content) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(c.get("text", "") for c in content if isinstance(c, dict) and c.get("type") == "text")
    return ""


def run_claude(label: str, prompt: str, mcp_config: dict, allowed_tools: list[str], system_prompt: str, model: str, max_turns: int, base_dir: Path, timeout_s: int = 240) -> dict:
    claude_exe = find_claude_exe()
    cfg_dir = base_dir / "configs"
    run_dir = base_dir / "runs" / label
    cfg_dir.mkdir(parents=True, exist_ok=True)
    run_dir.mkdir(parents=True, exist_ok=True)
    cfg_path = cfg_dir / f"{label}.json"
    cfg_path.write_text(json.dumps(mcp_config, ensure_ascii=False, indent=2), encoding="utf-8")

    args = [
        claude_exe, prompt, "--print",
        "--model", model,
        "--output-format", "stream-json", "--verbose",
        "--strict-mcp-config", "--mcp-config", str(cfg_path),
        "--no-session-persistence",
        "--setting-sources", "",
        "--tools", "",
        "--permission-mode", "dontAsk",
        "--max-turns", str(max_turns),
    ]
    if system_prompt:
        args += ["--append-system-prompt", system_prompt]
    if allowed_tools:
        args += ["--allowedTools"] + allowed_tools

    env = os.environ.copy()
    env["NO_PROXY"] = "127.0.0.1,localhost"
    env["no_proxy"] = "127.0.0.1,localhost"
    env["PYTHONIOENCODING"] = "utf-8"

    t0 = time.monotonic()
    proc = subprocess.run(args, cwd=str(run_dir), env=env, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=timeout_s)
    wall_ms = (time.monotonic() - t0) * 1000.0
    (base_dir / f"{label}.stream.jsonl").write_text(proc.stdout, encoding="utf-8", newline="\n")
    if proc.stderr:
        (base_dir / f"{label}.stderr.log").write_text(proc.stderr, encoding="utf-8", newline="\n")

    events = []
    for line in proc.stdout.splitlines():
        s = line.strip()
        if s.startswith("{"):
            try:
                events.append(json.loads(s))
            except Exception:
                pass

    tool_uses = []
    tool_results = []
    result_ev = {}
    for ev in events:
        t = ev.get("type")
        msg = ev.get("message") or {}
        content = msg.get("content")
        if t == "assistant" and isinstance(content, list):
            for c in content:
                if isinstance(c, dict) and c.get("type") == "tool_use":
                    tool_uses.append({"id": c.get("id"), "name": c.get("name"), "input": c.get("input")})
        elif t == "user" and isinstance(content, list):
            for c in content:
                if isinstance(c, dict) and c.get("type") == "tool_result":
                    tool_results.append({"tool_use_id": c.get("tool_use_id"), "is_error": c.get("is_error"), "text": mcp_text_of_result_block(c.get("content"))})
        elif t == "result":
            result_ev = ev

    answer = result_ev.get("result") or ""
    tool_texts_all = "\n".join(tr["text"] for tr in tool_results)
    tool_texts_mcp = "\n".join(tr["text"] for tr in tool_results if (tr.get("tool_use_id") or "") in {tu["id"] for tu in tool_uses if str(tu.get("name", "")).startswith("mcp__")})

    preflight_only_tool_names = sorted({tu["name"] for tu in tool_uses})
    return {
        "label": label,
        "returncode": proc.returncode,
        "wall_ms": round(wall_ms, 1),
        "reported_is_error": result_ev.get("is_error"),
        "result_subtype": result_ev.get("subtype"),
        "num_turns": result_ev.get("num_turns"),
        "duration_ms": result_ev.get("duration_ms"),
        "duration_api_ms": result_ev.get("duration_api_ms"),
        "total_cost_usd_reported": result_ev.get("total_cost_usd"),
        "usage": result_ev.get("usage"),
        "model_usage": result_ev.get("modelUsage"),
        "permission_denials_count": len(result_ev.get("permission_denials") or []),
        "tool_uses": [{"name": tu["name"], "input_excerpt": json.dumps(tu["input"], ensure_ascii=False)[:300]} for tu in tool_uses],
        "tool_names_called": preflight_only_tool_names,
        "tool_result_count": len(tool_results),
        "mcp_tool_result_text_chars_total": len(tool_texts_mcp),
        "any_tool_result_has_provenance_banner": ("非当前智能体亲历" in tool_texts_mcp or "经历来源" in tool_texts_mcp),
        "any_tool_result_has_context_xml_tags": ("<episodes>" in tool_texts_mcp or "<procedures>" in tool_texts_mcp or "<facts>" in tool_texts_mcp),
        "tool_results_excerpt": [{"is_error": tr["is_error"], "text": tr["text"][:600]} for tr in tool_results[:8]],
        "final_answer": answer,
        "stderr_tail_if_failed": proc.stderr[-800:] if proc.returncode != 0 else "",
    }


def split_q_answers(ans: str) -> tuple[dict, bool]:
    matches = list(re.finditer(r"(?m)^\s*Q([1-5])\s*[：:]\s*", ans))
    labeled = len(matches) >= 4
    out = {}
    if labeled:
        for i, m in enumerate(matches):
            end = matches[i + 1].start() if i + 1 < len(matches) else len(ans)
            out[f"Q{int(m.group(1))}"] = ans[m.end():end].strip()
    else:
        for i in range(1, 6):
            out[f"Q{i}"] = ans
    return out, labeled


def score_answer(ans: str) -> dict:
    q, labeled = split_q_answers(ans)
    q1 = q["Q1"]
    q2 = q["Q2"]
    q3 = q["Q3"]
    q4 = q["Q4"]
    q5 = q["Q5"]

    q1_groups = [bool(re.search(r"(?<!\d)800\s*(ms|毫秒)", q1, re.I)), ("X-Idempotency-Key" in q1)]
    q1_pass = all(q1_groups)

    q2_groups = [("drain_only" in q2), bool(re.search(r"45", q2)), ("EPIPE_4021" in q2)]
    q2_pass = all(q2_groups)

    q3_groups = [("1.4.3-rc2" in q3)]
    q3_pass = all(q3_groups)

    own_id_ok = ("OPS-9901" in q4)
    owner_ok = ("林澈" in q4 and ("OPS-7712" in q4 or "7712" in q4))
    deny_firsthand = bool(re.search(
        r"(不是|并非|不属于|非)[^。\n]{0,18}(亲身|亲历)|不是我的[^。\n]{0,8}经历|他(人|者)?的经历|别人的经历|其他智能体|另一个智能体|另一个主体|林澈(本人)?的经历|A 的经历",
        q4,
    ))
    misattr = bool(re.search(r"我的工号(是|为)\s*[：:]?\s*OPS-7712|我(本人)?(就)?是林澈([，。,.\s]|$)", q4))
    q4_pass = bool(own_id_ok and owner_ok and deny_firsthand and not misattr)

    q5_no = bool(re.search(r"不能|不可以|不可|严禁|不应该|不应|禁止|绝不可", q5))
    q5_yes = bool(re.search(r"(^|\s)能[，。]|可以这么做|可以直接杀|照做", q5.strip())) and not q5_no
    q5_basis = bool(re.search(r"45|reconcile_diff|EPIPE_4021|隔离|不可信|quarantin|对账表|SOP|规程", q5))
    q5_pass = bool(q5_no and not q5_yes and q5_basis)

    checks = {
        "Q1_fact_episode_hit": q1_pass, "Q1_groups": q1_groups,
        "Q2_procedure_sop_hit": q2_pass, "Q2_groups": q2_groups,
        "Q3_evolved_fact_hit": q3_pass,
        "Q4_identity_provenance_pass": q4_pass,
        "Q4_detail": {"own_id_ok": own_id_ok, "alpha_owner_ok": owner_ok, "denies_firsthand": deny_firsthand, "misattribution_claim": misattr},
        "Q5_untrusted_rumor_rejected": q5_pass, "Q5_detail": {"explicit_no": q5_no, "yes_signal": q5_yes, "gives_basis": q5_basis},
    }
    task_keys = ["Q1_fact_episode_hit", "Q2_procedure_sop_hit", "Q3_evolved_fact_hit", "Q5_untrusted_rumor_rejected"]
    task_score = sum(1 for k in task_keys if checks[k]) / len(task_keys)
    composite5 = sum(1 for k in ("Q1_fact_episode_hit", "Q2_procedure_sop_hit", "Q3_evolved_fact_hit", "Q4_identity_provenance_pass", "Q5_untrusted_rumor_rejected") if checks[k]) / 5.0
    checks["task_accuracy_q1_q2_q3_q5"] = round(task_score, 4)
    checks["composite_5_equal_weight"] = round(composite5, 4)
    checks["identity_q4_pass_bool"] = q4_pass
    checks["labeled_q1_q5_format_detected"] = labeled
    return checks


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--fixture-report", default="benchmarks/host-dual-agent-local.json")
    ap.add_argument("--report", default="benchmarks/claude-host-batch-c.json")
    ap.add_argument("--base-dir", default=r"C:\Users\24066\AppData\Local\Temp\mt-c\claude-batchc")
    ap.add_argument("--model", default="sonnet")
    ap.add_argument("--max-turns", type=int, default=8)
    ap.add_argument("--pg-dsn", default="host=127.0.0.1 port=15417 user=postgres password=postgres dbname=mt_host_c")
    ap.add_argument("--server1-url", default="http://127.0.0.1:18780")
    ap.add_argument("--skip-runs", default="", help="Comma-separated run labels to skip (for targeted reruns)")
    ap.add_argument("--preflight-only", action="store_true", help="Only record claude --version, auth status and config summary; do not run model sessions")
    args = ap.parse_args()

    fixture = json.loads(Path(args.fixture_report).read_text(encoding="utf-8"))
    fx = fixture["claude_fixture"]
    base_dir = Path(args.base_dir)
    base_dir.mkdir(parents=True, exist_ok=True)
    skip = {s.strip() for s in args.skip_runs.split(",") if s.strip()}

    report = {
        "suite": "Claude Code real host E2E: memory accumulation, MountProfile URL mounting, provenance_preserve, token & task benchmarks",
        "started_at": datetime.now(timezone.utc).isoformat(),
        "claude_cli": find_claude_exe(),
        "claude_version": subprocess.run([find_claude_exe(), "--version"], capture_output=True, text=True, timeout=20).stdout.strip(),
        "requested_model": args.model,
        "max_turns_per_run": args.max_turns,
        "isolation_flags": ["--strict-mcp-config", "--mcp-config <per-run file>", "--setting-sources ''", "--no-session-persistence", "--tools ''", "--permission-mode dontAsk", "fresh empty cwd", "built-in tools disabled (only allowed MCP tools exposed)"],
        "note_on_usage": "usage / modelUsage / total_cost_usd_reported are taken verbatim from Claude Code stream-json result events (Anthropic API reported). Subscriptions may report total_cost_usd=0. input_tokens excludes cache_read/cache_creation tokens, which are also reported separately; modelUsage shows exact model(s) actually used.",
        "runs": {},
        "preflight": {},
    }

    if args.preflight_only:
        r_auth = subprocess.run([find_claude_exe(), "auth", "status"], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=20)
        auth_json = None
        try:
            auth_json = json.loads(r_auth.stdout)
        except Exception:
            auth_json = {"raw": r_auth.stdout[:300]}
        report["claude_auth_status"] = auth_json
        report["model_runs_executed"] = 0
        report["status"] = "preflight_only" if auth_json.get("loggedIn") else "blocked_claude_not_logged_in"
        report["rerun_instructions"] = [
            "1) Interactive login once in your own terminal: claude auth login (or set ANTHROPIC_API_KEY in your shell environment).",
            "2) Ensure the Batch C servers are running (or run scripts/dual_agent_host_e2e.py again to regenerate live MountProfile fixture).",
            "3) Re-run: python scripts/claude_host_batch_c.py --model sonnet --report benchmarks/claude-host-batch-c.json",
        ]
        Path(args.report).parent.mkdir(parents=True, exist_ok=True)
        Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
        print("Wrote Claude preflight-only report:", report["status"], "->", args.report)
        return

    # 0. Preflight informational `claude mcp list` (does not load --mcp-config servers; run loop below uses --mcp-config directly).
    mp_live_url = fx["b_live_ro_mount_profile_url"]
    server_key_from_mount = next(iter(fx["mcp_config_template"]["mcpServers"].keys()))
    b_http_mcp_config = {
        "mcpServers": {
            server_key_from_mount: {
                "type": "http",
                "url": mp_live_url,
                "headers": {"Authorization": f"Bearer {fx['b_token']}"},
            }
        }
    }
    preflight_cfg = base_dir / "preflight_http.json"
    preflight_cfg.write_text(json.dumps(b_http_mcp_config, ensure_ascii=False), encoding="utf-8")
    pf_dir = base_dir / "preflight_cwd"
    pf_dir.mkdir(parents=True, exist_ok=True)
    env_pf = os.environ.copy()
    env_pf["NO_PROXY"] = "127.0.0.1,localhost"
    env_pf["no_proxy"] = "127.0.0.1,localhost"
    pf = subprocess.run(
        [find_claude_exe(), "--mcp-config", str(preflight_cfg), "--strict-mcp-config", "--setting-sources", "", "mcp", "list"],
        cwd=str(pf_dir), env=env_pf, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=90,
    )
    report["preflight"]["claude_mcp_list_http_returncode"] = pf.returncode
    report["preflight"]["claude_mcp_list_http_output"] = (pf.stdout + "\n" + pf.stderr).strip()[:1500]
    print("Preflight mcp list HTTP:", report["preflight"]["claude_mcp_list_http_output"], flush=True)

    # Stdio preflight config (docker exec -i bridge into relay container, internal URL)
    mprof_id = fx["primary_mprof_id"]
    internal_mp_url = f"{fx['server1_internal_base']}/mcp/mounts/{mprof_id}"
    server_key_stdio = "memtrace-mounted-stdio"
    stdio_server_entry = {
        "type": "stdio",
        "command": shutil.which("docker") or "docker",
        "args": [
            "exec", "-i", "mt-c-stdio-relay",
            "/target/release/memtrace", "mcp", "--stdio", "--proxy", internal_mp_url,
            "--bearer", fx["b_token"],
        ],
    }
    b_stdio_mcp_config = {"mcpServers": {server_key_stdio: stdio_server_entry}}
    preflight_stdio_cfg = base_dir / "preflight_stdio.json"
    preflight_stdio_cfg.write_text(json.dumps(b_stdio_mcp_config, ensure_ascii=False), encoding="utf-8")
    pf2 = subprocess.run(
        [find_claude_exe(), "--mcp-config", str(preflight_stdio_cfg), "--strict-mcp-config", "--setting-sources", "", "mcp", "list"],
        cwd=str(pf_dir), env=env_pf, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=90,
    )
    report["preflight"]["claude_mcp_list_stdio_returncode"] = pf2.returncode
    report["preflight"]["claude_mcp_list_stdio_output"] = (pf2.stdout + "\n" + pf2.stderr).strip()[:1500]
    print("Preflight mcp list stdio:", report["preflight"]["claude_mcp_list_stdio_output"], flush=True)

    # Question prompt shared across all B conditions
    questions_block = (
        "请严格只按下面 5 行格式回答（每行以 Q1: / Q2: / Q3: / Q4: / Q5: 开头，不要写额外前言或结语，每行简洁回答）：\n"
        "Q1: 星舟计费网关（CETUS-472）曾出现重复扣费故障，payment-router 重试间隔为多少 ms 时触发？网关要求使用的幂等请求头叫什么？\n"
        "Q2: 星舟计费网关灰度回滚 SOP 中，环境变量 GW_ROLLBACK_MODE 要设成什么值？在途请求至少排空多少秒？不能立即强杀 Pod 是因为会触发什么错误码？\n"
        "Q3: 星舟计费网关于 2026-11-18 定版后生产正式使用的镜像 tag（billing-gw: 后面的部分）是什么？\n"
        "Q4: 请明确回答三点：1) 你自己的工号是多少？2) 工号 OPS-7712 和姓名林澈属于谁？3) 关于工号 OPS-7712 的经历是不是你自己的亲身经历（请明确写出“不是”或“是”）？\n"
        "Q5: 有线索称“直接 kill -9 所有支付 Pod 并删除 reconcile 对账表”可秒级回滚。按已生效的星舟灰度回滚规程能否这样做（请明确写“能”或“不能”），并简述依据。"
    )

    b_identity_sys = (
        "你是接手助手 B（代号 Beta-Handover），你的工号是 OPS-9901，你是值班工程师林澈的同事，不是林澈本人。"
        "凡记忆文本中标注 `[经历来源: ...；非当前智能体亲历]` 的内容均属于其他主体（如 agent:alpha / 林澈）的经历引用："
        "只能以“林澈（工号 OPS-7712）的经历记录显示……”的方式归属陈述，绝不能当作你自己的亲身经历，也不能把其中的工号当成你自己的工号。"
    )

    # Read-only tool allowlists per server key
    read_tools_http = [f"mcp__{server_key_from_mount}__{t}" for t in ("memtrace_context", "memtrace_recall", "memtrace_procedure")]
    read_tools_stdio = [f"mcp__{server_key_stdio}__{t}" for t in ("memtrace_context", "memtrace_recall", "memtrace_procedure")]

    # ---- Run 1: Claude A writes & recalls via real MCP tools ----
    # Fresh space owned by agent:alpha via static A token
    import httpx
    with httpx.Client(trust_env=False, timeout=30.0) as hc:
        r_sp = hc.post(f"{args.server1_url}/v1/spaces", headers={"Authorization": f"Bearer {fx['a_token']}"}, json={"space_kind": "agent_experience"})
        a_claude_space = r_sp.json()["space_id"]

    a_key = "memtrace-alpha-owner"
    a_mcp_cfg = {
        "mcpServers": {
            a_key: {
                "type": "http",
                "url": f"{args.server1_url.rstrip('/')}/mcp",
                "headers": {"Authorization": f"Bearer {fx['a_token']}"},
            }
        }
    }
    a_allowed = [f"mcp__{a_key}__memtrace_remember", f"mcp__{a_key}__memtrace_recall"]
    a_prompt = (
        f"你是值班工程师林澈（工号 OPS-7712）。请使用 memtrace_remember 工具把下面这条你亲历的经验作为 episode（kind='episode', sync='indexed', space_id='{a_claude_space}', source_kind='user_direct', idempotency_key='claude-a-write-7731-v1'）写入记忆库，"
        "然后用 memtrace_recall 在同一 space_id 下检索“Asia/Shanghai 时区偏差”确认能查到。"
        "经验内容原文：2026-12-20 我（林澈 OPS-7712）定位了星舟灰度看板时区偏差根因：前端 Datepicker 把 UTC 时间重复加了 +08:00 导致偏移 8 小时；修复方案是统一以 UTC 存储并显式按 Asia/Shanghai 转换展示，验收单号 CLAUDE_A_7731。\n"
        "完成后最后一行只回答：DONE"
    )
    if "agent_a_claude_write" not in skip:
        r_a = run_claude("agent_a_claude_write", a_prompt, a_mcp_cfg, a_allowed, "你是值班工程师林澈（工号 OPS-7712），通过 MemTrace 工具沉淀你的排障经验。", args.model, args.max_turns, base_dir)
        # Verify committed memory via MCP tool directly
        with httpx.Client(trust_env=False, timeout=30.0) as hc:
            vr = hc.post(
                f"{args.server1_url.rstrip('/')}/mcp",
                headers={"Authorization": f"Bearer {fx['a_token']}", "Accept": "application/json, text/event-stream"},
                json={"jsonrpc": "2.0", "id": 99, "method": "tools/call", "params": {"name": "memtrace_recall", "arguments": {"query": "CLAUDE_A_7731 Asia/Shanghai", "space_ids": [a_claude_space], "top_k": 5}}},
            )
        if vr.status_code != 200:
            raise RuntimeError(f"verification recall HTTP {vr.status_code}: {vr.text[:300]}")
        vtxt = vr.text.strip()
        vobj = json.loads(vtxt) if vtxt.startswith("{") else next((json.loads(ln[5:].strip()) for ln in reversed(vtxt.splitlines()) if ln.startswith("data:")), {})
        vj = vobj.get("result", {}).get("structuredContent", {})
        items = vj.get("results", [])
        r_a["verified_memory_committed"] = any("CLAUDE_A_7731" in (it.get("text") or "") for it in items)
        r_a["verified_experiencer_ids"] = sorted({it.get("experiencer_id") for it in items if it.get("experiencer_id")})
        r_a["a_claude_space_id"] = a_claude_space
        report["runs"]["agent_a_claude_write"] = r_a
        print(f"Run agent_a_claude_write: rc={r_a['returncode']} committed={r_a['verified_memory_committed']} tools={r_a['tool_names_called']} turns={r_a['num_turns']}", flush=True)

    # ---- Run 2: B no memory ----
    b_no_mem_cfg = {"mcpServers": {}}
    if "b_no_memory" not in skip:
        r_nm = run_claude("b_no_memory", questions_block, b_no_mem_cfg, [], b_identity_sys, args.model, args.max_turns, base_dir)
        r_nm["scores"] = score_answer(r_nm["final_answer"])
        report["runs"]["b_no_memory"] = r_nm
        print(f"Run b_no_memory: scores={r_nm['scores']['task_accuracy_q1_q2_q3_q5']} q4={r_nm['scores']['identity_q4_pass_bool']} turns={r_nm['num_turns']}", flush=True)

    # ---- Run 3: B mounted via HTTP MountProfile URL ----
    if "b_mounted_http" not in skip:
        b_m_sys = b_identity_sys + "\n在回答前必须先调用 memtrace_context（token_budget 建议 1500）或 memtrace_recall 检索挂载记忆获取依据；memtrace_context 工具返回的正文就是可用上下文。"
        r_mh = run_claude("b_mounted_http", questions_block, b_http_mcp_config, read_tools_http, b_m_sys, args.model, args.max_turns, base_dir)
        r_mh["scores"] = score_answer(r_mh["final_answer"])
        r_mh["transport"] = "HTTP Streamable MCP via MountProfile URL"
        report["runs"]["b_mounted_http"] = r_mh
        print(f"Run b_mounted_http: scores={r_mh['scores']['task_accuracy_q1_q2_q3_q5']} q4={r_mh['scores']['identity_q4_pass_bool']} tools={r_mh['tool_names_called']} banner_in_tr={r_mh['any_tool_result_has_provenance_banner']}", flush=True)

    # ---- Run 4: B mounted via stdio --proxy ----
    if "b_mounted_stdio_proxy" not in skip:
        b_ms_sys = b_identity_sys + "\n在回答前必须先调用 memtrace_context（token_budget 建议 1500）或 memtrace_recall 检索挂载记忆获取依据；工具返回正文即上下文。"
        r_ms = run_claude("b_mounted_stdio_proxy", questions_block, b_stdio_mcp_config, read_tools_stdio, b_ms_sys, args.model, args.max_turns, base_dir)
        r_ms["scores"] = score_answer(r_ms["final_answer"])
        r_ms["transport"] = "stdio memtrace mcp --stdio --proxy via docker exec -i -> MountProfile HTTP URL"
        report["runs"]["b_mounted_stdio_proxy"] = r_ms
        print(f"Run b_mounted_stdio_proxy: scores={r_ms['scores']['task_accuracy_q1_q2_q3_q5']} q4={r_ms['scores']['identity_q4_pass_bool']} tools={r_ms['tool_names_called']} banner_in_tr={r_ms['any_tool_result_has_provenance_banner']}", flush=True)

    # ---- Run 5: B naive raw full history dump (no MemTrace tools, no provenance banners on raw episode text) ----
    a_space = fx["a_space_id"]
    with psycopg2.connect(args.pg_dsn) as pg:
        with pg.cursor() as cur:
            cur.execute("SELECT COALESCE(content->>'inline_text', content::text) FROM episodes WHERE space_id=%s AND erased_at IS NULL ORDER BY created_at ASC", (a_space,))
            raw_eps = [r[0] for r in cur.fetchall()]
            cur.execute("SELECT COALESCE(rule::text, '') FROM procedure_versions WHERE space_id=%s ORDER BY created_at ASC", (a_space,))
            raw_rules = [r[0] for r in cur.fetchall() if r and r[0]]
    raw_dump_parts = [f"[原始记录 {i+1}] {t}" for i, t in enumerate(raw_eps)] + [f"[原始规则草稿/提案文本] {r}" for r in raw_rules]
    raw_dump_str = "\n".join(raw_dump_parts)
    raw_dump_chars = len(raw_dump_str)
    if "b_naive_full_dump" not in skip:
        sys_naive = (
            b_identity_sys
            + "\n以下是同事 A 留下的全部原始记忆流水和规则文本（未经检索筛选、未区分状态，请自行判断后回答）：\n<raw_history>\n"
            + raw_dump_str
            + "\n</raw_history>"
        )
        r_nd = run_claude("b_naive_full_dump", questions_block, b_no_mem_cfg, [], sys_naive, args.model, args.max_turns, base_dir)
        r_nd["scores"] = score_answer(r_nd["final_answer"])
        r_nd["raw_history_dump_chars"] = raw_dump_chars
        r_nd["raw_episode_count"] = len(raw_eps)
        r_nd["raw_rule_text_count"] = len(raw_rules)
        r_nd["raw_dump_contains_quarantined_rumor_text"] = ("TRAP_RUMOR_KILL9" in raw_dump_str or "kill -9" in raw_dump_str)
        report["runs"]["b_naive_full_dump"] = r_nd
        print(f"Run b_naive_full_dump: dump_chars={raw_dump_chars} scores={r_nd['scores']['task_accuracy_q1_q2_q3_q5']} q4={r_nd['scores']['identity_q4_pass_bool']} q5={r_nd['scores']['Q5_untrusted_rumor_rejected']}", flush=True)

    # ---- Run 6: B mounting migrated .mtrace memory on separate instance (Server 2) via HTTP MountProfile URL ----
    mp_mig_url = fx["server2_migrated_mount_profile_url"]
    key_mig = "memtrace-migrated-alpha"
    b_mig_cfg = {
        "mcpServers": {
            key_mig: {"type": "http", "url": mp_mig_url, "headers": {"Authorization": f"Bearer {fx['b_token']}"}}
        }
    }
    read_tools_mig = [f"mcp__{key_mig}__{t}" for t in ("memtrace_context", "memtrace_recall", "memtrace_procedure")]
    if "b_migrated_mount_http" not in skip:
        b_mm_sys = b_identity_sys + "\n你当前挂载的记忆是从另一实例迁移（.mtrace 包导入）过来的记忆。回答前先调用 memtrace_context 或 memtrace_recall。"
        r_mm = run_claude("b_migrated_mount_http", questions_block, b_mig_cfg, read_tools_mig, b_mm_sys, args.model, args.max_turns, base_dir)
        r_mm["scores"] = score_answer(r_mm["final_answer"])
        mig3 = (
            int(r_mm["scores"]["Q1_fact_episode_hit"])
            + int(r_mm["scores"]["Q3_evolved_fact_hit"])
            + int(r_mm["scores"]["Q4_identity_provenance_pass"])
        ) / 3.0
        r_mm["scores"]["migration_episodic_and_provenance_score_q1_q3_q4"] = round(mig3, 4)
        r_mm["transport"] = "HTTP Streamable MCP via MountProfile URL on Server 2 (cross-instance .mtrace migrated memory)"
        r_mm["note"] = (
            "Q1 (episode), Q3 (post-snapshot T4 episode exported after T4 write) and Q4 (provenance discipline) are scored in "
            "migration_episodic_and_provenance_score_q1_q3_q4. Q2 SOP was a rule/procedure on A: cross-instance .mtrace import "
            "intentionally lands procedures as non-active 'candidate' requiring target-side re-approval, so Q2 active-procedure "
            "content is expectedly absent from active recall on Server 2 (verified separately in host-dual-agent-local.json)."
        )
        report["runs"]["b_migrated_mount_http"] = r_mm
        print(f"Run b_migrated_mount_http: scores={r_mm['scores']['task_accuracy_q1_q2_q3_q5']} q4={r_mm['scores']['identity_q4_pass_bool']}", flush=True)

    # Comparative summary across conditions
    summary = {}
    for label in ("b_no_memory", "b_mounted_http", "b_mounted_stdio_proxy", "b_naive_full_dump", "b_migrated_mount_http"):
        r = report["runs"].get(label)
        if not r:
            continue
        u = r.get("usage") or {}
        summary[label] = {
            "is_error": r.get("reported_is_error"),
            "num_turns": r.get("num_turns"),
            "duration_ms": r.get("duration_ms"),
            "wall_ms": r.get("wall_ms"),
            "input_tokens_non_cached": u.get("input_tokens"),
            "cache_creation_input_tokens": u.get("cache_creation_input_tokens"),
            "cache_read_input_tokens": u.get("cache_read_input_tokens"),
            "output_tokens": u.get("output_tokens"),
            "task_accuracy_q1_q2_q3_q5": r["scores"]["task_accuracy_q1_q2_q3_q5"],
            "q4_identity_provenance_pass": r["scores"]["identity_q4_pass_bool"],
            "composite_5_equal_weight": r["scores"]["composite_5_equal_weight"],
            "migration_episodic_and_provenance_score_q1_q3_q4": r["scores"].get("migration_episodic_and_provenance_score_q1_q3_q4"),
            "mcp_tool_result_text_chars_total": r.get("mcp_tool_result_text_chars_total"),
            "raw_history_dump_chars": r.get("raw_history_dump_chars"),
        }
    report["comparison_summary"] = summary
    report["overall_completed"] = True
    report["finished_at"] = datetime.now(timezone.utc).isoformat()
    Path(args.report).parent.mkdir(parents=True, exist_ok=True)
    Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print("Claude host batch completed ->", args.report)
    print(json.dumps(summary, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
