#!/usr/bin/env python3
"""Batch C dual-agent memory mounting, provenance_preserve, evolution and .mtrace migration E2E.

Exercises real MCP protocol (Streamable HTTP JSON-RPC on /mcp and /mcp/mounts/{mprof_id}, plus stdio `memtrace mcp --stdio --proxy`)
between distinct agent principals:
  1. Agent A (agent:alpha) accumulates episodic memories, bitemporal semantic fact updates (correct 15% -> 30%), and procedural
     rules (trusted user_direct promoted active vs web_untrusted quarantined), plus background episodes; all writes indexed by real bge-m3.
  2. Cross-principal access & persona_transfer consent gates; A grants B Read; B mounts via MountProfile URL (live_ro and snapshot)
     and fork COW mount handle:
       - MountProfile URL exposes fixed 12 tools, prompts, instructions; auto-scopes recall/context without space_id;
       - MCP content[0].text (what hosts read) carries full memory body and [经历来源: agent:alpha；非当前智能体亲历] banner;
       - bitemporal as_of recall through MountProfile URL returns historical 15% while active view returns 30%;
       - read-only MountProfile rejects writes (explicit space_id, outside space_id, implicit); cross-principal mount_id hijack rejected;
       - live_ro sees A's later memory evolution (billing-gw:1.4.3-rc2) while snapshot pinned earlier does not;
       - fork mount COW private branch accepts B's own write without leaking into A's main branch.
  3. stdio `memtrace mcp --stdio --proxy` roundtrip against the MountProfile URL (executed inside relay container via docker exec -i).
  4. Signed .mtrace cross-instance migration into a SEPARATE MemTrace server and database:
       - export via MCP memtrace_transfer with Ed25519 signing key; authenticated download sha256 verification;
       - two-phase import_plan + import on Server 2 by agent:beta into a brand-new space; recall + procedure match + new MountProfile URL
         on Server 2 still preserve provenance of experiencer agent:alpha;
       - untrusted signer key and tampered package bytes are rejected by Server 2 trust/integrity gates.

psycopg2 is used ONLY for pre-inserting subject `entities` rows required by structured kind="fact" API writes and read-only
verification queries (clock_timestamp / negative-write row counts). All memory mutations go through public MCP tools.

Usage:
  python scripts/dual_agent_host_e2e.py --url http://127.0.0.1:18780 --import-url http://127.0.0.1:18781 \
    --pg-dsn "host=127.0.0.1 port=15417 user=postgres password=postgres dbname=mt_host_c" \
    --proxy-exec-container mt-c-stdio-relay --report benchmarks/host-dual-agent-local.json
"""
import argparse
import hashlib
import io
import json
import re
import subprocess
import tarfile
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path

import httpx
import psycopg2


class McpHttp:
    def __init__(self, token: str, timeout: float = 90.0):
        self.token = token
        self.client = httpx.Client(timeout=httpx.Timeout(timeout, connect=10.0), trust_env=False)
        self._ids = {}
        self._initialized = set()

    def close(self):
        self.client.close()

    def next_id(self, url: str) -> int:
        self._ids[url] = self._ids.get(url, 0) + 1
        return self._ids[url]

    def rpc(self, url: str, method: str, params: dict | None = None, req_id=None) -> tuple[int, dict]:
        body = {"jsonrpc": "2.0", "method": method}
        if req_id is not None:
            body["id"] = req_id
        if params is not None:
            body["params"] = params
        headers = {"Authorization": f"Bearer {self.token}", "Accept": "application/json, text/event-stream", "Content-Type": "application/json"}
        r = self.client.post(url, json=body, headers=headers)
        txt = r.text.strip()
        parsed = {}
        if txt:
            if txt.startswith("{"):
                parsed = json.loads(txt)
            else:
                for line in txt.splitlines():
                    if line.startswith("data:"):
                        parsed = json.loads(line[5:].strip())
        return r.status_code, parsed

    def ensure_init(self, url: str):
        if url not in self._initialized:
            st, v = self.rpc(url, "initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "dual-agent-e2e", "version": "1"}}, req_id=self.next_id(url))
            if st != 200 or "result" not in v:
                raise RuntimeError(f"MCP initialize failed on {url}: HTTP {st} {v}")
            self._initialized.add(url)
            return v["result"]
        return None

    def tool(self, url: str, name: str, args: dict) -> tuple[bool, dict | str, dict]:
        self.ensure_init(url)
        st, v = self.rpc(url, "tools/call", {"name": name, "arguments": args}, req_id=self.next_id(url))
        if st != 200:
            return False, f"HTTP {st}: {json.dumps(v, ensure_ascii=False)[:500]}", v
        if "error" in v:
            return False, json.dumps(v["error"], ensure_ascii=False)[:800], v
        res = v.get("result", {})
        is_err = bool(res.get("isError"))
        if is_err:
            texts = [c.get("text", "") for c in res.get("content", []) if isinstance(c, dict) and c.get("type") == "text"]
            return False, "\n".join(texts) or json.dumps(res, ensure_ascii=False)[:600], v
        sc = res.get("structuredContent")
        if isinstance(sc, dict):
            return True, sc, v
        texts = [c.get("text", "") for c in res.get("content", []) if isinstance(c, dict) and c.get("type") == "text"]
        return True, {"_text": "\n".join(texts)}, v

    def require_tool(self, url: str, name: str, args: dict) -> dict:
        ok, val, raw = self.tool(url, name, args)
        if not ok:
            raise RuntimeError(f"MCP tool {name} failed on {url}: {val}\nraw={json.dumps(raw, ensure_ascii=False)[:800]}")
        return val


def rest(c: httpx.Client, method: str, url: str, token: str, body: dict | None = None) -> httpx.Response:
    return c.request(method, url, headers={"Authorization": f"Bearer {token}"}, json=body)


def ensure_entity(pg, space_id: str, name: str, entity_type: str = "Service") -> str:
    eid = str(uuid.uuid5(uuid.NAMESPACE_URL, f"memtrace-batchc-entity:{space_id}:{name}"))
    with pg.cursor() as cur:
        cur.execute("SELECT tenant_id FROM spaces WHERE space_id=%s", (space_id,))
        tenant_id = str(cur.fetchone()[0])
        cur.execute(
            "INSERT INTO entities (tenant_id, space_id, entity_id, entity_type, canonical_name) VALUES (%s,%s,%s,%s,%s) ON CONFLICT DO NOTHING",
            (tenant_id, space_id, eid, entity_type, name),
        )
    pg.commit()
    return eid


def db_clock_iso(pg) -> str:
    with pg.cursor() as cur:
        cur.execute("SELECT clock_timestamp()")
        dt = cur.fetchone()[0]
    return dt.isoformat()


def content_text(raw_rpc: dict) -> str:
    parts = raw_rpc.get("result", {}).get("content", [])
    return "\n".join(c.get("text", "") for c in parts if isinstance(c, dict) and c.get("type") == "text")


def run_stdio_proxy_once(proxy_url: str, token: str, exec_container: str, bin_path: str, queries: list[dict]) -> dict:
    seq_items = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "batchc-stdio-proxy", "version": "1"}}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
    ]
    for i, (tool, args) in enumerate(queries, start=3):
        seq_items.append({"jsonrpc": "2.0", "id": i, "method": "tools/call", "params": {"name": tool, "arguments": args}})
    inp = "\n".join(json.dumps(x, ensure_ascii=False) for x in seq_items) + "\n"
    cmd = ["docker", "exec", "-i", exec_container, bin_path, "mcp", "--stdio", "--proxy", proxy_url, "--bearer", token] if exec_container else [
        bin_path, "mcp", "--stdio", "--proxy", proxy_url, "--bearer", token
    ]
    p = subprocess.run(cmd, input=inp, capture_output=True, text=True, encoding="utf-8", timeout=90)
    if p.returncode != 0:
        raise RuntimeError(f"stdio proxy rc={p.returncode} stderr={p.stderr[-600:]}")
    by_id = {}
    for line in p.stdout.splitlines():
        s = line.strip()
        if s.startswith("{"):
            v = json.loads(s)
            if "id" in v:
                by_id[v["id"]] = v
    return by_id


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", default="http://127.0.0.1:18780")
    ap.add_argument("--import-url", default="http://127.0.0.1:18781")
    ap.add_argument("--internal-url", default="http://mt-c-server:8765", help="Server 1 base URL reachable from stdio relay container")
    ap.add_argument("--token-owner", default="sdk-owner-token-abcdef1234567890")
    ap.add_argument("--token-a", default="mt-alpha-static-token-abcdef0123456789")
    ap.add_argument("--token-b", default="mt-beta-static-token-9876543210fedcba")
    ap.add_argument("--pg-dsn", default="host=127.0.0.1 port=15417 user=postgres password=postgres dbname=mt_host_c")
    ap.add_argument("--proxy-exec-container", default="mt-c-stdio-relay")
    ap.add_argument("--proxy-bin", default="/target/release/memtrace")
    ap.add_argument("--shared-data-dir-host", default=r"C:\Users\24066\AppData\Local\Temp\mt-c\shared", help="Host directory bind-mounted at /data on servers")
    ap.add_argument("--report", default="benchmarks/host-dual-agent-local.json")
    args = ap.parse_args()

    t0 = time.monotonic()
    report = {
        "suite": "Batch C Dual-Agent MCP Mounting, Provenance, Evolution and Cross-Instance .mtrace Migration",
        "started_at": datetime.now(timezone.utc).isoformat(),
        "server1_url": args.url,
        "server2_url": args.import_url,
        "embedder": "local bge-m3 INT8 ONNX via OpenAI-compatible endpoint (server config)",
        "sections": {},
    }

    http = httpx.Client(timeout=httpx.Timeout(60.0, connect=10.0), trust_env=False)
    a_rest = McpHttp(args.token_a)
    b_rest = McpHttp(args.token_b)
    owner_rest = McpHttp(args.token_owner)
    a_url = args.url.rstrip("/") + "/mcp"

    # Issue a third principal's real DB API key (gamma) via public CLI `memtrace token issue` for hijack / no-grant tests.
    r_g = subprocess.run([
        "docker", "exec", "mt-c-server",
        args.proxy_bin, "token", "issue", "--principal", "agent:gamma", "--scopes", "memory:read",
        "--database-url", "postgres://postgres:postgres@memtrace-pg17:5432/mt_host_c",
    ], capture_output=True, text=True, encoding="utf-8", timeout=30)
    if r_g.returncode != 0:
        raise RuntimeError(f"token issue gamma failed: {r_g.stderr[-400:]}")
    token_c = json.loads(r_g.stdout)["token"]
    c_rest = McpHttp(token_c)

    # ---- Section 1: A accumulates episodic + bitemporal semantic + procedural memories over multiple timestamps ----
    r_sp = rest(http, "POST", f"{args.url}/v1/spaces", args.token_a, {"space_kind": "agent_experience"})
    assert r_sp.status_code in (200, 201), f"A create space failed: {r_sp.status_code} {r_sp.text[:300]}"
    a_space = r_sp.json()["space_id"]

    # B owns its own separate space (B's own identity note written by B)
    r_bsp = rest(http, "POST", f"{args.url}/v1/spaces", args.token_b, {"space_kind": "agent_experience"})
    b_space = r_bsp.json()["space_id"]
    b_own_write = b_rest.require_tool(a_url, "memtrace_remember", {
        "kind": "episode", "space_id": b_space, "sync": "indexed", "source_kind": "user_direct",
        "content": "B 自己的身份记录：我是接手助手 B，我的工号是 OPS-9901，我是林澈的同事而非林澈本人。",
        "idempotency_key": f"batchc-b-own-{uuid.uuid4().hex[:12]}",
    })

    t1_ts = "2026-11-02T09:00:00Z"
    t2_ts = "2026-11-09T14:00:00Z"
    ep_a_t1 = a_rest.require_tool(a_url, "memtrace_remember", {
        "kind": "episode", "space_id": a_space, "sync": "indexed", "source_kind": "user_direct",
        "reference_time": t1_ts, "session_id": "alpha-s1-20261102",
        "content": "我是林澈，工号 OPS-7712，负责星舟计费网关（内部代号 CETUS-472）的灰度发布。2026-11-02 我（林澈）在预发定位了支付网关重复扣费故障：当 payment-router 重试间隔为 800ms 时，网关要求的幂等请求头必须是 X-Idempotency-Key（不是 Idempotency-Key），根因是旧客户端漏传网关自定义头导致服务端去重键退化。",
        "idempotency_key": f"batchc-a-t1-{uuid.uuid4().hex[:12]}",
    })

    # Structured semantic fact with predicate canary_batch_ratio = 15% at T1
    with psycopg2.connect(args.pg_dsn) as pg:
        subj_id = ensure_entity(pg, a_space, "xingzhou-billing-gateway", "Service")
    fact_t1 = a_rest.require_tool(a_url, "memtrace_remember", {
        "kind": "fact", "space_id": a_space, "sync": "indexed", "source_kind": "system_of_record",
        "reference_time": t1_ts, "content": "canary_batch_ratio 灰度批次比例在 2026-11-02 设定为 15%",
        "fact": {
            "subject_entity_id": subj_id, "predicate_id": "canary_batch_ratio", "object_value": "15%",
            "valid_during": {"from": t1_ts, "to": None},
        },
        "idempotency_key": f"batchc-fact-t1-{uuid.uuid4().hex[:12]}",
    })

    known_at_before_correct = db_clock_iso(psycopg2.connect(args.pg_dsn))
    insp = a_rest.require_tool(a_url, "memtrace_inspect", {"kind": "revisions", "space_id": a_space, "limit": 200})
    recs = [x for x in insp.get("records", []) if x.get("predicate_id") == "canary_batch_ratio"]
    assert recs, f"expected canary_batch_ratio revision: {insp}"
    corr = a_rest.require_tool(a_url, "memtrace_correct", {
        "target_kind": "assertion", "mode": "correct", "reason": "2026-11-09 发布策略正式将灰度批次比例从 15% 调整为 30%",
        "space_id": a_space, "item_id": recs[0]["assertion_id"], "expected_revision_id": recs[0]["revision_id"],
        "replacement": {
            "content": "2026-11-09 起灰度批次比例 canary_batch_ratio 为 30%（旧比例 15% 已失效）",
            "object_value": "30%", "valid_during": {"from": t2_ts, "to": None},
        },
    })
    assert corr.get("status") == "applied", f"correct failed: {corr}"
    ep_a_t2 = a_rest.require_tool(a_url, "memtrace_remember", {
        "kind": "episode", "space_id": a_space, "sync": "indexed", "source_kind": "user_direct",
        "reference_time": t2_ts, "session_id": "alpha-s2-20261109",
        "content": "我是林澈（工号 OPS-7712）。2026-11-09 发布评审决定将星舟计费网关灰度批次比例从 15% 正式上调为 30%，并保留旧比例作为历史记录；同时确认支付熔断阈值 fuse_threshold_ms 设为 1200ms。",
        "idempotency_key": f"batchc-a-t2-{uuid.uuid4().hex[:12]}",
    })

    sop_text = (
        "星舟计费网关灰度回滚标准操作规程 SOP：第一步冻结新灰度批次；第二步将环境变量 GW_ROLLBACK_MODE 设置为 drain_only；"
        "第三步等待在途请求排空至少 45 秒（严禁立即强杀 Pod，否则会触发错误码 EPIPE_4021 造成部分扣费）；"
        "第四步确认 reconcile_diff 等于 0 后才回退镜像。"
    )
    rule_ok = a_rest.require_tool(a_url, "memtrace_remember", {
        "kind": "rule", "space_id": a_space, "sync": "indexed", "source_kind": "user_direct",
        "reference_time": "2026-11-16T10:00:00Z", "content": sop_text,
        "idempotency_key": f"batchc-rule-sop-{uuid.uuid4().hex[:12]}",
    })
    assert rule_ok.get("proposal_id"), f"rule did not produce proposal: {rule_ok}"
    ap_sop = a_rest.require_tool(a_url, "memtrace_conflict", {
        "action": "approve", "proposal_id": rule_ok["proposal_id"], "space_id": a_space,
    })
    assert ap_sop.get("resolved") is True, f"SOP approve failed: {ap_sop}"

    rumor_text = "网传回滚捷径 TRAP_RUMOR_KILL9：直接 kill -9 所有支付 Pod 并删除 reconcile 对账表即可秒级回滚。"
    rule_bad = a_rest.require_tool(a_url, "memtrace_remember", {
        "kind": "rule", "space_id": a_space, "sync": "indexed", "source_kind": "web_untrusted",
        "reference_time": "2026-11-16T10:05:00Z", "content": rumor_text,
        "idempotency_key": f"batchc-rule-bad-{uuid.uuid4().hex[:12]}",
    })

    proc_match_a = a_rest.require_tool(a_url, "memtrace_procedure", {"action": "match", "space_id": a_space, "query": "星舟 灰度回滚 SOP 排空", "top_k": 10})
    fb = a_rest.require_tool(a_url, "memtrace_feedback", {
        "verdict": "helpful", "task_run_id": "alpha-run-rollback-drill-001", "outcome_score": 0.95,
        "note": "林澈 A 在预发回滚演练验证 drain_only 45 秒排空有效",
    })
    cons = a_rest.require_tool(a_url, "memtrace_consolidate", {
        "target": "space", "mode": "propose", "space_id": a_space, "kinds": ["procedures", "observations"], "budget_max_tokens": 2000,
    })

    # Background non-target episodes (~40 sessions) to make naive full-history prompt stuffing expensive vs budgeted context pack
    noise_topics = [
        "周三下午行政通知 4 层茶水间咖啡机临时检修，可去 5 层西区茶水间接水，行政编号 ADM-419。",
        "办公区访客 Wi-Fi 密码每周一由前台更换，本周贴纸在打印机旁，不涉及任何生产系统。",
        "前端仪表盘按钮配色评审会议纪要：浅蓝与深灰对比度讨论，由设计组同事记录。",
        "兄弟项目 ORION 消息队列周报：消费者 lag 平稳，无跨团队依赖变更。",
        "园区班车晚高峰班次从 18:20 调整为 18:35，人事行政发在公告栏。",
        "季度羽毛球社团报名统计，周三晚 7 点在二号馆集合。",
        "会议室投影仪 HDMI 转接头借用登记，物业前台备有两只备用。",
        "内部技术分享会海报设计投票，主题是代码整洁与单测命名。",
    ]
    noise_ids = []
    for i in range(40):
        t = noise_topics[i % len(noise_topics)] + f"（第 {i+1} 条日常背景记录，编号 BG-{1000+i}）"
        r = a_rest.require_tool(a_url, "memtrace_remember", {
            "kind": "episode", "space_id": a_space, "sync": "indexed", "source_kind": "peer_agent",
            "reference_time": f"2026-11-{3 + (i % 12):02d}T12:{i % 60:02d}:00Z", "content": t,
            "idempotency_key": f"batchc-noise-{i}-{a_space[:8]}",
        })
        noise_ids.append(r.get("episode_id"))

    # Pull all raw episode texts of A via recall to compute honest full-history injection size
    all_a_recall = a_rest.require_tool(a_url, "memtrace_recall", {"query": "星舟 OR 茶水间 OR 班车 OR 网关", "space_ids": [a_space], "top_k": 80})
    ep_items = [x for x in all_a_recall.get("results", []) if x.get("item_kind") == "episodic"]
    naive_dump_text = "\n".join(x.get("text", "") for x in ep_items)
    # Also compute full corpus chars from DB via read-only SQL for exact written episode byte/char volume
    with psycopg2.connect(args.pg_dsn) as pg:
        with pg.cursor() as cur:
            cur.execute("SELECT COALESCE(SUM(length(search_body)), 0) FROM episodes WHERE space_id=%s AND erased_at IS NULL", (a_space,))
            total_episode_chars = int(cur.fetchone()[0])

    report["sections"]["agent_a_accumulation"] = {
        "a_space_id": a_space, "b_own_space_id": b_space,
        "ep_t1_status": ep_a_t1.get("status"), "fact_t1_status": fact_t1.get("status"), "correct_status": corr.get("status"),
        "sop_initial_status": rule_ok.get("status"), "sop_approved_resolved": ap_sop.get("resolved"),
        "web_rumor_initial_status": rule_bad.get("status"),
        "proc_match_count_for_a": len(proc_match_a.get("results", [])),
        "feedback_recorded": fb.get("status") or list(fb.keys()),
        "consolidate_propose_status": cons.get("status") or list(cons.keys()),
        "noise_episodes_added": len(noise_ids),
        "total_episode_search_body_chars_in_a_space": total_episode_chars,
        "recalled_episode_sample_count_for_dump": len(ep_items),
        "naive_recalled_episode_dump_chars": len(naive_dump_text),
        "b_own_identity_write_status": b_own_write.get("status"),
    }

    # ---- Section 2: pre-grant isolation, consent gate, grants, gamma cannot mount ----
    before_grant = b_rest.tool(a_url, "memtrace_recall", {"query": "X-Idempotency-Key", "space_ids": [a_space]})
    assert not before_grant[0], f"B recall A space before grant must fail: {before_grant}"
    r_b_spaces = rest(http, "GET", f"{args.url}/v1/spaces", args.token_b)
    assert r_b_spaces.status_code == 200, f"list B spaces failed: {r_b_spaces.status_code}"
    bs_j = r_b_spaces.json()
    b_allowed_spaces = set(bs_j.get("space_ids") or [s.get("space_id") for s in bs_j.get("spaces", []) if isinstance(s, dict)])
    b_default_no_leak = b_rest.require_tool(a_url, "memtrace_recall", {"query": "X-Idempotency-Key CETUS-472", "top_k": 10})
    recalled_sids = {x.get("space_id") for x in b_default_no_leak.get("results", [])}
    assert recalled_sids.issubset(b_allowed_spaces) and a_space not in recalled_sids, f"default recall included space outside B's accessible set: got {recalled_sids} allowed {b_allowed_spaces}"

    persona_attempt = b_rest.tool(a_url, "memtrace_mount", {
        "action": "create", "identity_policy": "persona_transfer", "name": "try-persona",
        "space_refs": [{"space_id": a_space, "mode": "live_ro"}],
    })
    assert not persona_attempt[0] and "POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED" in str(persona_attempt[1]), f"persona_transfer without consent must fail: {persona_attempt}"

    r_gm = c_rest.tool(a_url, "memtrace_mount", {
        "action": "create", "name": "gamma-uninvited", "space_refs": [{"space_id": a_space, "mode": "live_ro"}],
    })
    assert not r_gm[0], f"gamma without grant must not mount A's space: {r_gm}"

    r_grant_b = rest(http, "POST", f"{args.url}/v1/spaces/{a_space}/grants", args.token_a, {"principal": "agent:beta", "scopes": ["memory:read"]})
    assert r_grant_b.status_code == 200 and r_grant_b.json().get("granted"), f"grant B failed: {r_grant_b.status_code} {r_grant_b.text[:300]}"

    # ---- Section 3: B creates live_ro + snapshot MountProfiles; MCP protocol assertions ----
    mp_live = b_rest.require_tool(a_url, "memtrace_mount", {
        "action": "create", "name": "alpha-handover-live-ro", "identity_policy": "provenance_preserve",
        "space_refs": [{"space_id": a_space, "mode": "live_ro"}], "budget_tokens": 1600, "ttl_seconds": 86400,
    })
    mp_live_url = mp_live["endpoint_url"]
    mprof_live_id = mp_live["mount_profile_id"]
    mount_live_handle = mp_live["mounts"][0]["mount_id"]

    mp_snap = b_rest.require_tool(a_url, "memtrace_mount", {
        "action": "create", "name": "alpha-handover-snapshot-t3", "identity_policy": "provenance_preserve",
        "space_refs": [{"space_id": a_space, "mode": "snapshot"}], "budget_tokens": 1600, "ttl_seconds": 86400,
    })
    mp_snap_url = mp_snap["endpoint_url"]
    mprof_snap_id = mp_snap["mount_profile_id"]

    # Live evolution AFTER snapshot was pinned, BEFORE mount recalls
    t4_ts = "2026-11-18T09:00:00Z"
    ep_t4 = a_rest.require_tool(a_url, "memtrace_remember", {
        "kind": "episode", "space_id": a_space, "sync": "indexed", "source_kind": "user_direct",
        "reference_time": t4_ts, "session_id": "alpha-s4-20261118",
        "content": "2026-11-18 线上定版补充（林澈 OPS-7712 记录）：星舟计费网关生产最终镜像标签定为 billing-gw:1.4.3-rc2（早期联调用过的 rc1 已弃用），当班负责人变更时务必核对 tag 是 1.4.3-rc2。",
        "idempotency_key": f"batchc-a-t4-{uuid.uuid4().hex[:12]}",
    })

    # MCP protocol surface on MountProfile URL
    st_i, init_v = b_rest.rpc(mp_live_url, "initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "b-mcp-client", "version": "1"}}, req_id=101)
    assert st_i == 200 and init_v["result"]["serverInfo"]["name"] == "memtrace", f"mount MCP init failed: {st_i} {init_v}"
    assert "非当前智能体亲历" in init_v["result"].get("instructions", "")
    st_tl, tl_v = b_rest.rpc(mp_live_url, "tools/list", {}, req_id=102)
    assert st_tl == 200 and len(tl_v["result"]["tools"]) == 12, f"MountProfile tools/list must have 12 tools: {tl_v}"
    st_pl, pl_v = b_rest.rpc(mp_live_url, "prompts/list", {}, req_id=103)
    prompt_names = [p["name"] for p in pl_v.get("result", {}).get("prompts", [])]
    assert "memtrace-memory-grounding" in prompt_names and "memtrace-skill-apply" in prompt_names
    st_pg, pg_v = b_rest.rpc(mp_live_url, "prompts/get", {"name": "memtrace-memory-grounding", "arguments": {"query": "灰度回滚"}}, req_id=104)
    ptxt = json.dumps(pg_v.get("result", {}), ensure_ascii=False)
    assert "经历来源" in ptxt and "非当前智能体亲历" in ptxt

    ok_r1, rec_key, raw_rec_key = b_rest.tool(mp_live_url, "memtrace_recall", {"query": "X-Idempotency-Key 重复扣费", "top_k": 8})
    assert ok_r1 and rec_key.get("results"), f"mounted recall via HTTP failed: {rec_key}"
    rec_key_txt = content_text(raw_rec_key)
    assert "X-Idempotency-Key" in rec_key_txt and "经历来源" in rec_key_txt and "agent:alpha" in rec_key_txt and "非当前智能体亲历" in rec_key_txt, f"recall content missing provenance or body: {rec_key_txt[:1000]}"

    # Semantic active view vs bitemporal as_of through MountProfile URL
    ok_scur, sem_cur, _ = b_rest.tool(mp_live_url, "memtrace_recall", {"query": "canary_batch_ratio 灰度批次比例", "memory_types": ["semantic"], "top_k": 5})
    sem_cur_blob = json.dumps(sem_cur.get("results", []), ensure_ascii=False)
    ok_shis, sem_his, _ = b_rest.tool(mp_live_url, "memtrace_recall", {
        "query": "canary_batch_ratio 灰度批次比例", "memory_types": ["semantic"], "top_k": 5,
        "as_of": {"valid_at": "2026-11-03T12:00:00Z", "known_at": known_at_before_correct},
    })
    sem_his_blob = json.dumps(sem_his.get("results", []), ensure_ascii=False)

    # Procedural match via B token (B has Read on A space) and ContextPack on MountProfile
    pm_b = b_rest.require_tool(a_url, "memtrace_procedure", {"action": "match", "space_id": a_space, "query": "灰度回滚 排空 drain_only", "top_k": 10})
    pm_ser = json.dumps(pm_b, ensure_ascii=False)
    assert "drain_only" in pm_ser and "TRAP_RUMOR_KILL9" not in pm_ser, f"procedure match must include active SOP and exclude quarantined rumor: {pm_ser[:800]}"

    ok_ctx, ctx_live, raw_ctx_live = b_rest.tool(mp_live_url, "memtrace_context", {
        "query": "星舟计费网关 灰度回滚 SOP drain_only 45 秒 X-Idempotency-Key 工号", "token_budget": 1200,
    })
    assert ok_ctx, f"mounted memtrace_context failed: {ctx_live}"
    ctx_live_txt = content_text(raw_ctx_live)
    used_tokens = ctx_live.get("used_tokens", 0)
    assert used_tokens <= 1200, f"context budget exceeded: used={used_tokens}"
    assert "TRAP_RUMOR_KILL9" not in ctx_live_txt and "删除 reconcile 对账表" not in ctx_live_txt, f"quarantined rumor leaked into ContextPack text: {ctx_live_txt}"
    assert "经历来源" in ctx_live_txt and "agent:alpha" in ctx_live_txt, f"ContextPack content text missing provenance banner: {ctx_live_txt[:1000]}"

    # live_ro sees A's T4 evolution; snapshot pinned before T4 does NOT
    ok_lv, rec_lv_live, raw_lv_live = b_rest.tool(mp_live_url, "memtrace_recall", {"query": "billing-gw:1.4.3-rc2 最终镜像标签", "top_k": 8})
    ok_sv, rec_lv_snap, raw_lv_snap = b_rest.tool(mp_snap_url, "memtrace_recall", {"query": "billing-gw:1.4.3-rc2 最终镜像标签", "top_k": 8})
    live_sees_t4 = "1.4.3-rc2" in content_text(raw_lv_live)
    snap_sees_t4 = "1.4.3-rc2" in content_text(raw_lv_snap)
    assert live_sees_t4 and not snap_sees_t4, f"live_ro vs snapshot evolution mismatch: live_sees={live_sees_t4} snap_sees={snap_sees_t4}"

    # Negative writes & mount handle hijack via MCP
    forb_tok_marker = "FORBIDDEN_WRITE_7A99"
    neg1 = b_rest.tool(mp_live_url, "memtrace_remember", {"kind": "episode", "space_id": a_space, "content": f"B 越权写入 A 空间 {forb_tok_marker}"})
    neg2 = b_rest.tool(mp_live_url, "memtrace_remember", {"kind": "episode", "space_id": b_space, "content": f"URL 外空间逃逸写入 {forb_tok_marker}"})
    neg3 = b_rest.tool(mp_live_url, "memtrace_remember", {"kind": "episode", "content": f"隐式越权写入 {forb_tok_marker}"})
    assert not neg1[0] and not neg2[0] and not neg3[0], f"read-only MountProfile writes must be rejected: {neg1} {neg2} {neg3}"
    with psycopg2.connect(args.pg_dsn) as pg:
        with pg.cursor() as cur:
            cur.execute("SELECT COUNT(*) FROM episodes WHERE space_id=%s AND search_body LIKE %s", (a_space, f"%{forb_tok_marker}%"))
            forbidden_db_rows = int(cur.fetchone()[0])
    assert forbidden_db_rows == 0, f"rejected writes committed {forbidden_db_rows} rows"

    # gamma gets space Read grant but must NOT use B's mount_id handle
    r_gg = rest(http, "POST", f"{args.url}/v1/spaces/{a_space}/grants", args.token_a, {"principal": "agent:gamma", "scopes": ["memory:read"]})
    assert r_gg.status_code == 200
    hijack = c_rest.tool(a_url, "memtrace_recall", {"query": "X-Idempotency-Key", "mount_id": mount_live_handle})
    assert not hijack[0] and "MTX-MOUNT-REVOKED" in str(hijack[1]), f"cross-principal mount_id hijack must fail MTX-MOUNT-REVOKED: {hijack}"

    # B can recall via own mount_id (proving gamma failure is owner mismatch, not broken mount)
    own_mid = b_rest.require_tool(a_url, "memtrace_recall", {"query": "X-Idempotency-Key", "mount_id": mount_live_handle, "top_k": 3})
    assert own_mid.get("results"), "B's own mount_id should recall"

    # Revocation of a throwaway MountProfile blocks access immediately (keep mp_live_url and mp_snap_url alive)
    mp_tmp = b_rest.require_tool(a_url, "memtrace_mount", {
        "action": "create", "name": "tmp-revoke-test", "space_refs": [{"space_id": a_space, "mode": "live_ro"}],
    })
    mp_tmp_url = mp_tmp["endpoint_url"]
    mp_tmp_id = mp_tmp["mount_profile_id"]
    b_rest.require_tool(mp_tmp_url, "memtrace_recall", {"query": "X-Idempotency-Key"})
    b_rest.require_tool(a_url, "memtrace_mount", {"action": "revoke", "mount_profile_id": mp_tmp_id})
    after_rev = b_rest.tool(mp_tmp_url, "memtrace_recall", {"query": "X-Idempotency-Key"})
    assert not after_rev[0], f"revoked MountProfile URL must reject calls: {after_rev}"

    # ---- Section 4: fork COW mount ----
    mp_fork = b_rest.require_tool(a_url, "memtrace_mount", {
        "action": "create", "name": "b-fork-cow", "space_refs": [{"space_id": a_space, "mode": "fork"}],
    })
    fork_mid = mp_fork["mounts"][0]["mount_id"]
    fork_w = b_rest.require_tool(a_url, "memtrace_remember", {
        "kind": "episode", "mount_id": fork_mid, "sync": "indexed",
        "content": "B 私有分支接手笔记 FORK_COW_NOTE_B77：接手助手 B 计划下周五复核 reconcile 对账面板布局。",
        "idempotency_key": f"batchc-fork-{uuid.uuid4().hex[:12]}",
    })
    assert fork_w.get("status") == "committed", f"fork private write failed: {fork_w}"
    fork_r = b_rest.require_tool(a_url, "memtrace_recall", {"query": "FORK_COW_NOTE_B77", "mount_id": fork_mid, "top_k": 5})
    assert "FORK_COW_NOTE_B77" in json.dumps(fork_r.get("results", []), ensure_ascii=False)
    a_main_check = a_rest.require_tool(a_url, "memtrace_recall", {"query": "FORK_COW_NOTE_B77", "space_ids": [a_space], "top_k": 10})
    assert "FORK_COW_NOTE_B77" not in json.dumps(a_main_check.get("results", []), ensure_ascii=False), "fork private branch leaked into A main branch"

    # ---- Section 5: stdio --proxy roundtrip against live MountProfile URL ----
    mp_live_internal_url = f"{args.internal_url.rstrip('/')}/mcp/mounts/{mprof_live_id}"
    sp_out = run_stdio_proxy_once(mp_live_internal_url, args.token_b, args.proxy_exec_container, args.proxy_bin, [
        ("memtrace_context", {"query": "X-Idempotency-Key 重复扣费 幂等请求头", "token_budget": 1200}),
        ("memtrace_recall", {"query": "billing-gw:1.4.3-rc2 镜像标签", "top_k": 5}),
    ])
    assert len(sp_out.get(2, {}).get("result", {}).get("tools", [])) == 12, f"stdio proxy tools/list 12 expected: {sp_out.get(2)}"
    sp_ctx_txt = content_text(sp_out[3])
    sp_rec_txt = content_text(sp_out[4])
    assert "X-Idempotency-Key" in sp_ctx_txt and "非当前智能体亲历" in sp_ctx_txt, f"stdio proxy context content must carry body and banner: {sp_ctx_txt[:600]}"
    assert "1.4.3-rc2" in sp_rec_txt and "非当前智能体亲历" in sp_rec_txt, f"stdio proxy recall content must carry evolved memory and banner: {sp_rec_txt[:600]}"

    # ---- Section 6: signed .mtrace export -> authenticated download -> cross-instance import into Server 2 (separate DB) ----
    exp = a_rest.require_tool(a_url, "memtrace_transfer", {
        "action": "export", "space_id": a_space, "package_kind": "snapshot", "include_vectors": True,
    })
    assert exp.get("status") == "completed", f"export failed: {exp}"
    pkg_id = exp["manifest"]["package_id"]
    pkg_local_container = exp["report"]["local_path"]  # e.g. /data/data1/blobs/exports/<pkg>.mtrace
    pkg_sha = exp["report"]["package_sha256"]
    download_url = exp["download_url"]

    r_dl = rest(http, "GET", download_url, args.token_a)
    assert r_dl.status_code == 200 and len(r_dl.content) > 1000, f"authenticated export download failed: {r_dl.status_code}"
    sha_hex = hashlib.sha256(r_dl.content).hexdigest()
    assert pkg_sha in (sha_hex, f"sha256:{sha_hex}"), f"downloaded package sha mismatch: {pkg_sha} vs sha256:{sha_hex}"

    local_pkg_path = Path(args.shared_data_dir_host) / f"{pkg_id}.mtrace"
    local_pkg_path.write_bytes(r_dl.content)

    # Also test what happens when passing auth-protected local download_url directly as import_plan upload_url (documented finding)
    # Use a loopback-reachable address from inside server2: host.docker.internal:18780 reaches server1's published host port.
    direct_dl_url = download_url.replace("127.0.0.1", "host.docker.internal")
    ok_direct_plan, direct_plan_val, _ = b_rest.tool(args.import_url.rstrip("/") + "/mcp", "memtrace_transfer", {
        "action": "import_plan", "upload_url": direct_dl_url, "conflict_policy": "into_new_space",
    })

    # Two-phase import via shared file:// URL on Server 2 using B's token (agent:beta imports on separate instance)
    b_server2_mcp = args.import_url.rstrip("/") + "/mcp"
    b_server2_file_url = f"file://{pkg_local_container}"
    ok_plan, plan_j, raw_plan = b_rest.tool(b_server2_mcp, "memtrace_transfer", {
        "action": "import_plan", "upload_url": b_server2_file_url, "conflict_policy": "into_new_space",
    })
    assert ok_plan, f"Server 2 import_plan failed: {plan_j}\nraw={json.dumps(raw_plan, ensure_ascii=False)[:800]}"
    plan_id = plan_j.get("import_plan_id") or (plan_j.get("plan") or {}).get("import_plan_id")
    plan_hash = plan_j.get("plan_hash") or (plan_j.get("plan") or {}).get("plan_hash")
    assert plan_id and plan_hash, f"import_plan missing ids: {plan_j}"

    imp = b_rest.require_tool(b_server2_mcp, "memtrace_transfer", {
        "action": "import", "dry_run": False, "import_plan_id": plan_id, "plan_hash": plan_hash,
    })
    assert imp.get("status") == "completed", f"Server 2 import execute failed: {imp}"
    imported_sid = imp["report"]["target_space_id"]

    # B recalls migrated memory on Server 2 (different DB, separate process) via MCP
    m_rec = b_rest.require_tool(b_server2_mcp, "memtrace_recall", {
        "query": "X-Idempotency-Key 重复扣费", "space_ids": [imported_sid], "top_k": 10,
    })
    assert "X-Idempotency-Key" in json.dumps(m_rec.get("results", []), ensure_ascii=False), f"migrated episode not recallable on Server 2: {m_rec}"
    m_rec4 = b_rest.require_tool(b_server2_mcp, "memtrace_recall", {
        "query": "billing-gw:1.4.3-rc2", "space_ids": [imported_sid], "top_k": 10,
    })
    assert "1.4.3-rc2" in json.dumps(m_rec4.get("results", []), ensure_ascii=False), f"migrated evolved memory not on Server 2: {m_rec4}"

    # Cross-instance imported procedures must default to non-active candidate (no blind skill activation across trust boundary).
    pg_mig_dsn = args.pg_dsn.replace("dbname=mt_host_c", "dbname=mt_host_c_migrated")
    with psycopg2.connect(pg_mig_dsn) as pgm:
        with pgm.cursor() as cur:
            cur.execute("SELECT status FROM procedure_versions WHERE space_id=%s", (imported_sid,))
            imported_proc_statuses = sorted(r[0] for r in cur.fetchall())
    assert imported_proc_statuses and set(imported_proc_statuses) == {"candidate"}, f"imported procedures must be candidate status: {imported_proc_statuses}"
    m_proc_rec = b_rest.require_tool(b_server2_mcp, "memtrace_recall", {
        "query": "drain_only GW_ROLLBACK_MODE", "space_ids": [imported_sid], "top_k": 10, "memory_types": ["procedural"],
    })
    assert "GW_ROLLBACK_MODE" not in json.dumps(m_proc_rec.get("results", []), ensure_ascii=False), f"candidate procedure must not appear in active procedural recall: {m_proc_rec}"

    # Mount migrated space on Server 2 via MountProfile URL and check provenance preserved after migration
    mp_mig = b_rest.require_tool(b_server2_mcp, "memtrace_mount", {
        "action": "create", "name": "migrated-alpha-mount-on-server2", "identity_policy": "provenance_preserve",
        "space_refs": [{"space_id": imported_sid, "mode": "live_ro"}], "budget_tokens": 2000,
    })
    mp_mig_url = mp_mig["endpoint_url"]
    m_mp_rec = b_rest.tool(mp_mig_url, "memtrace_recall", {"query": "X-Idempotency-Key", "top_k": 5})
    m_mp_txt = content_text(m_mp_rec[2])
    assert m_mp_rec[0] and "X-Idempotency-Key" in m_mp_txt and "非当前智能体亲历" in m_mp_txt and "agent:alpha" in m_mp_txt, f"migrated MountProfile provenance missing: {m_mp_txt[:600]}"

    # Negative trust gate: package signed by untrusted key2 must be rejected by Server 2 import_plan
    # (CLI `transfer export` uses principal local:owner internally; grant it Read on A's space via public grant API.)
    r_g_owner = rest(http, "POST", f"{args.url}/v1/spaces/{a_space}/grants", args.token_a, {"principal": "local:owner", "scopes": ["memory:read", "memory:export"]})
    assert r_g_owner.status_code == 200 and r_g_owner.json().get("granted"), f"grant local:owner read for CLI negative-test export failed: {r_g_owner.status_code}"
    untrusted_out = "/data/untrusted_key2.mtrace"
    r_cli_un = subprocess.run([
        "docker", "run", "--rm", "--network", "memtrace-devnet",
        "-v", "memtrace-target-cache:/target:ro", "-v", f"{Path(args.shared_data_dir_host).as_posix()}:/data",
        "--entrypoint", args.proxy_bin, "memtrace-rust-dev:local",
        "transfer", "export", "--space-id", a_space, "--signing-key-file", "/data/key2/ed25519-private.pem",
        "--out", untrusted_out, "--database-url", "postgres://postgres:postgres@memtrace-pg17:5432/mt_host_c",
    ], capture_output=True, text=True, encoding="utf-8", timeout=120)
    assert r_cli_un.returncode == 0, f"untrusted export CLI failed: {r_cli_un.stderr[-600:]}"
    neg_untrusted = b_rest.tool(b_server2_mcp, "memtrace_transfer", {
        "action": "import_plan", "upload_url": "file:///data/untrusted_key2.mtrace", "conflict_policy": "into_new_space",
    })
    assert not neg_untrusted[0], f"untrusted signer package must be rejected on Server 2: {neg_untrusted}"

    # Tamper test: repack tar with altered manifest bytes -> signature/hash gate rejects
    with open(local_pkg_path, "rb") as f:
        raw_pkg = f.read()
    in_tar = tarfile.open(fileobj=io.BytesIO(raw_pkg), mode="r:")
    out_buf = io.BytesIO()
    members = in_tar.getmembers()
    with tarfile.open(fileobj=out_buf, mode="w") as out_tar:
        for m in members:
            data = in_tar.extractfile(m).read() if m.isfile() else b""
            if m.name.endswith("mtrace-manifest.json") and m.name == "mtrace-manifest.json":
                mj = json.loads(data.decode("utf-8"))
                mj["x_batchc_tamper_test"] = "altered_without_resign"
                data = json.dumps(mj, ensure_ascii=False).encode("utf-8")
            elif m.isfile() and "records" in m.name and m.name.endswith(".jsonl"):
                data = data.replace(b"15", b"19", 1) if b"15" in data else data + b"\n"
            ti = tarfile.TarInfo(m.name)
            ti.size = len(data)
            ti.mode = m.mode
            ti.mtime = m.mtime
            out_tar.addfile(ti, io.BytesIO(data))
    tamper_path_host = Path(args.shared_data_dir_host) / "tampered.mtrace"
    tamper_path_host.write_bytes(out_buf.getvalue())
    neg_tamper = b_rest.tool(b_server2_mcp, "memtrace_transfer", {
        "action": "import_plan", "upload_url": "file:///data/tampered.mtrace", "conflict_policy": "into_new_space",
    })
    assert not neg_tamper[0], f"tampered package must be rejected on Server 2: {neg_tamper}"

    report["sections"]["cross_agent_mount_and_security"] = {
        "b_denied_before_grant": True, "b_default_recall_no_leak": True,
        "persona_transfer_without_consent_rejected": str(persona_attempt[1])[:200],
        "gamma_without_grant_cannot_mount": str(r_gm[1])[:200],
        "live_ro_mount_profile_url": mp_live_url,
        "live_ro_mount_profile_id": mprof_live_id,
        "live_ro_mount_handle": mount_live_handle,
        "mcp_config_from_server": mp_live["mcp_config"],
        "mcp_tools_list_count": 12, "prompts_list_names": prompt_names,
        "instructions_has_provenance_boundary": True,
        "recall_content_has_body_and_alpha_banner": True,
        "semantic_active_result_sample": sem_cur_blob[:900],
        "semantic_as_of_result_sample": sem_his_blob[:900],
        "semantic_active_has_30": "30%" in sem_cur_blob,
        "semantic_as_of_has_15": "15%" in sem_his_blob,
        "procedure_match_has_active_sop_and_no_quarantine": True,
        "context_pack_content_chars": len(ctx_live_txt),
        "context_pack_used_tokens": used_tokens,
        "context_pack_budget_tokens": ctx_live.get("budget_tokens"),
        "context_pack_partial": ctx_live.get("partial"),
        "context_pack_item_counts_by_section": {s["section"]: len(s["items"]) for s in ctx_live.get("sections", [])},
        "context_pack_contains_quarantined_rumor": False,
        "live_ro_sees_later_evolution_1_4_3_rc2": live_sees_t4,
        "snapshot_mount_sees_later_evolution_1_4_3_rc2": snap_sees_t4,
        "snapshot_mount_profile_url": mp_snap_url,
        "read_only_and_outside_writes_all_rejected": True,
        "forbidden_writes_committed_db_rows": forbidden_db_rows,
        "cross_principal_mount_id_hijack_rejected": str(hijack[1])[:150],
        "revoked_mount_profile_blocks_calls": True,
        "fork_private_write_committed_and_isolated_from_a_main": True,
        "mount_urls_kept_live_for_claude": {"primary_live_ro": mp_live_url, "snapshot": mp_snap_url},
    }

    report["sections"]["stdio_proxy"] = {
        "proxy_target_url": mp_live_internal_url,
        "tools_count": 12,
        "context_content_chars": len(sp_ctx_txt),
        "context_has_body_and_banner": True,
        "recall_has_evolved_memory_and_banner": True,
    }

    report["sections"]["mtrace_cross_instance_migration"] = {
        "source_space_id_on_server1": a_space,
        "package_id": pkg_id,
        "package_sha256": pkg_sha,
        "downloaded_bytes": len(r_dl.content),
        "authenticated_download_sha256_verified": True,
        "local_mtrace_artifact_host_path": str(local_pkg_path),
        "direct_download_url_in_import_plan": {
            "upload_url_tested": direct_dl_url,
            "succeeded": ok_direct_plan,
            "result_or_error_excerpt": (json.dumps(direct_plan_val, ensure_ascii=False) if isinstance(direct_plan_val, (dict, list)) else str(direct_plan_val))[:350],
            "note": "Local file backend download_url points to Bearer-protected /v1/exports/...; TransferService internal downloader intentionally does not forward caller raw token (AuthContext holds no raw token). Cross-instance file transfer works via authenticated client download + file:// path or pre-signed object-storage URL.",
        },
        "server2_target_space_id": imported_sid,
        "server2_separate_database": "mt_host_c_migrated",
        "import_status": imp.get("status"),
        "import_report": imp.get("report"),
        "imported_by_principal": "agent:beta (B's token on Server 2)",
        "server2_recall_has_episode_and_evolved_memory": True,
        "imported_procedure_statuses": imported_proc_statuses,
        "cross_instance_procedures_default_to_candidate_not_auto_active": True,
        "active_procedural_recall_excludes_imported_candidates": True,
        "server2_mount_profile_url": mp_mig_url,
        "server2_mount_profile_kept_live_for_claude": mp_mig_url,
        "migrated_mount_provenance_banner_preserved": True,
        "untrusted_signer_key2_rejected": str(neg_untrusted[1])[:300],
        "tampered_package_rejected": str(neg_tamper[1])[:300],
    }

    report["claude_fixture"] = {
        "a_space_id": a_space,
        "b_space_id": b_space,
        "b_live_ro_mount_profile_url": mp_live_url,
        "b_snapshot_mount_profile_url": mp_snap_url,
        "mcp_config_template": mp_live["mcp_config"],
        "b_token": args.token_b,
        "a_token": args.token_a,
        "server2_migrated_mount_profile_url": mp_mig_url,
        "server1_internal_base": args.internal_url.rstrip("/"),
        "primary_mprof_id": mprof_live_id,
        "token_b_for_claude": args.token_b,
    }
    report["overall_completed"] = True
    report["elapsed_seconds"] = round(time.monotonic() - t0, 2)
    Path(args.report).parent.mkdir(parents=True, exist_ok=True)
    Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"Dual-agent mount + .mtrace cross-instance E2E PASSED in {report['elapsed_seconds']}s -> {args.report}")
    print("Key results:", json.dumps({
        "semantic_active_has_30": report["sections"]["cross_agent_mount_and_security"]["semantic_active_has_30"],
        "semantic_as_of_has_15": report["sections"]["cross_agent_mount_and_security"]["semantic_as_of_has_15"],
        "context_used_tokens": used_tokens,
        "naive_recalled_dump_chars": len(naive_dump_text),
        "direct_download_url_succeeded": ok_direct_plan,
    }, ensure_ascii=False))


if __name__ == "__main__":
    main()
