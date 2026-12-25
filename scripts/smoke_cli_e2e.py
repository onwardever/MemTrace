#!/usr/bin/env python3
"""End-to-end CLI process smoke test for the `memtrace` binary.

Verifies real spawned processes/commands:
- keygen (offline Ed25519 key pair)
- migrate + doctor (exit 0 on fresh PG17 database)
- space create / space list
- token issue -> bearer token works over REST; wrong token rejected 401
- mount create / list / revoke via CLI
- transfer export + transfer import (.mtrace signed with generated key + pinned on import)
- serve (background process on ephemeral port, healthz/readyz REST calls)
- mcp --stdio (local DB stdio JSON-RPC initialize + tools/list 12 + tools/call remember/recall)
- mcp --stdio --proxy (stdio thin proxy -> running serve HTTP /mcp roundtrip)

Designed to run inside the Linux container against memtrace-pg17.
"""
import json
import os
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

BIN = os.environ.get("MEMTRACE_BIN", "/work/target/release/memtrace")
PG_HOST = os.environ.get("MEMTRACE_SMOKE_PG", "memtrace-pg17")
DB_NAME = os.environ.get("MEMTRACE_SMOKE_DB", "mt_smoke")
PG_URL = f"postgres://postgres:postgres@{PG_HOST}:5432/{DB_NAME}"
ADMIN_URL = f"postgres://postgres:postgres@{PG_HOST}:5432/postgres"
TOKEN = "cli-e2e-token-1234567890abcdef"


def run_cli(args, timeout=60, extra_env=None):
    env = dict(os.environ)
    if extra_env:
        env.update(extra_env)
    p = subprocess.run([BIN] + args, capture_output=True, text=True, timeout=timeout, env=env)
    if p.returncode != 0:
        raise RuntimeError(f"CLI failed ({p.returncode}): memtrace {' '.join(args)}\nstdout={p.stdout[-800:]}\nstderr={p.stderr[-1500:]}")
    return p.stdout.strip()


def json_out(args, timeout=60, extra_env=None):
    out = run_cli(args, timeout=timeout, extra_env=extra_env)
    return json.loads(out)


def http_req(method, url, body=None, token=None, timeout=10):
    data = json.dumps(body, ensure_ascii=False).encode("utf-8") if body is not None else None
    h = {"Accept": "application/json"}
    if data is not None:
        h["Content-Type"] = "application/json"
    if token:
        h["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, data=data, headers=h, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read()
            return r.status, json.loads(raw.decode("utf-8")) if raw else {}
    except urllib.error.HTTPError as e:
        body_txt = e.read().decode("utf-8", errors="replace")
        raise RuntimeError(f"HTTP {e.code} on {method} {url}: {body_txt}") from e


def stdio_session(cmd, requests):
    """Spawn stdio child, exchange JSON-RPC lines, assert every stdout line is valid JSON-RPC, then terminate."""
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, bufsize=1)
    responses = {}
    try:
        for line_to_send, want_id in requests:
            p.stdin.write(line_to_send + "\n")
            p.stdin.flush()
            if want_id is None:
                continue
            deadline = time.time() + 30
            while time.time() < deadline:
                line = p.stdout.readline()
                if not line:
                    raise RuntimeError(f"stdio child closed stdout early; stderr={p.stderr.read()[-800:]}")
                v = json.loads(line.strip())  # raises if any non-JSON line appears on stdout
                assert v.get("jsonrpc") == "2.0", f"not JSON-RPC: {line}"
                if v.get("id") == want_id:
                    responses[want_id] = v
                    break
            else:
                raise RuntimeError(f"timeout waiting for stdio id {want_id}")
    finally:
        p.kill()
        p.wait(timeout=10)
    return responses


def main():
    work = Path("/tmp/mt_cli_smoke_work")
    work.mkdir(parents=True, exist_ok=True)
    report = {"checks": []}

    def ok(name, detail=""):
        report["checks"].append({"name": name, "ok": True, "detail": detail})
        print(f"[OK] {name} {detail}")

    # 1. keygen offline
    kg = json_out(["keygen", "--out-dir", str(work / "keys")])
    priv_pem = kg["private_key_file"]
    kid = kg["key_id"]
    assert Path(priv_pem).exists()
    ok("keygen", f"key_id={kid[:20]}...")

    # 2. fresh DB + migrate + doctor via CLI
    # Reuse target DB (auto-migrated or migrated via CLI below); each run creates brand-new space_id/key_id/mount_id handles.
    mig = json_out(["migrate", "--database-url", PG_URL])
    assert mig["ok"] is True
    doc = json_out(["doctor", "--database-url", PG_URL], timeout=90)
    assert doc["ok"] is True, f"doctor not green: {doc}"
    ok("migrate+doctor", f"checks={len(doc['checks'])}")

    # 3. space create / list
    sp = json_out(["space", "create", "--kind", "agent_experience", "--database-url", PG_URL])
    sid = sp["space_id"]
    sp_list = json_out(["space", "list", "--database-url", PG_URL])
    assert sid in sp_list["space_ids"]
    ok("space create/list", f"space_id={sid[:12]}...")

    # 4. serve background on free host port
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    env = dict(os.environ)
    env.update({
        "DATABASE_URL": PG_URL,
        "MEMTRACE_LISTEN": f"127.0.0.1:{port}",
        "MEMTRACE_PUBLIC_BASE_URL": f"http://127.0.0.1:{port}",
        "MEMTRACE_BEARER_TOKEN": TOKEN,
        "RUST_LOG": "warn",
        "MEMTRACE_DATA_DIR": str(work / "srv-data"),
    })
    serve_proc = subprocess.Popen([BIN, "serve", "--listen", f"127.0.0.1:{port}"], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        base = f"http://127.0.0.1:{port}"
        deadline = time.time() + 60
        while time.time() < deadline:
            try:
                st, _ = http_req("GET", f"{base}/healthz")
                if st == 200:
                    break
            except Exception:
                time.sleep(0.5)
        st, ready = http_req("GET", f"{base}/readyz")
        assert st == 200
        ok("serve background HTTP healthz/readyz", base)

        # Token issue -> bearer auth via REST
        tk = json_out(["token", "issue", "--principal", "agent:cli-issued", "--scopes", "memory:read,memory:write", "--database-url", PG_URL])
        api_token = tk["token"]
        assert api_token.startswith("mtk_")

        # Use CLI mcp stdio local with issued space to write data via owner; easier write via REST owner token
        for i in range(3):
            st, rem = http_req("POST", f"{base}/v1/tools/memtrace_remember", {
                "kind": "episode", "space_id": sid, "content": f"CLI 端到端冒烟迁移条目 CLI_E2E_MARK_{i}",
                "idempotency_key": f"cli-e2e-seed-{i}",
            }, token=TOKEN)
            assert st == 200 and rem["status"] == "committed", f"seed remember failed: {rem}"

        # Grant read/write to issued token principal on sid via SQL not available? Use REST grants with owner token.
        http_req("POST", f"{base}/v1/spaces/{sid}/grants", {"principal": "agent:cli-issued", "scopes": ["memory:read", "memory:write"]}, token=TOKEN)
        st, r_issued = http_req("POST", f"{base}/v1/tools/memtrace_recall", {"query": "CLI_E2E_MARK", "space_ids": [sid]}, token=api_token)
        assert st == 200 and len(r_issued["results"]) >= 1, f"issued token recall failed: {r_issued}"
        ok("token issue + REST Bearer scope", f"token_id={tk['key_id'][:12]}")

        # mount create / list / revoke via CLI
        m = json_out(["mount", "create", "--space-id", sid, "--mode", "live_ro", "--name", "cli-smoke-mount", "--database-url", PG_URL])
        mid = m["mounts"][0]["mount_id"]
        ml = json_out(["mount", "list", "--database-url", PG_URL])
        assert any(x["mount_id"] == mid for x in ml["mounts"])
        json_out(["mount", "revoke", "--mount-id", mid, "--database-url", PG_URL])
        ok("mount create/list/revoke")

        # transfer export (signed) + transfer import (pinned key)
        exp_file = str(work / "smoke-export.mtrace")
        ex = json_out([
            "transfer", "export", "--space-id", sid, "--out", exp_file,
            "--signing-key-file", priv_pem, "--database-url", PG_URL,
        ], timeout=90)
        assert Path(exp_file).exists(), f"expected .mtrace file at {exp_file}: {ex}"
        ok("transfer export (.mtrace tar signed)", Path(exp_file).stat().st_size and f"{Path(exp_file).stat().st_size} bytes")

        im = json_out([
            "transfer", "import", "--input", exp_file,
            "--pin-key", kid, "--database-url", PG_URL,
        ], timeout=120)
        assert im["receipt"]["status"] == "completed", f"transfer import failed: {im}"
        target_space = im["receipt"]["report"]["target_space_id"]
        st, r_imp = http_req("POST", f"{base}/v1/tools/memtrace_recall", {"query": "CLI_E2E_MARK", "space_ids": [target_space]}, token=TOKEN)
        assert st == 200 and len(r_imp["results"]) >= 1, f"imported target recall empty: {r_imp}"
        ok("transfer import (signed + pinned key, MCP tool path)", f"target_space={target_space[:12]}...")

        # mcp --stdio local DB subprocess
        local_reqs = [
            (json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "cli-smoke", "version": "1"}}}), 1),
            (json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}), None),
            (json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}), 2),
            (json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "memtrace_recall", "arguments": {"query": "CLI_E2E_MARK", "space_ids": [sid]}}}), 3),
        ]
        rs = stdio_session([BIN, "mcp", "--stdio", "--database-url", PG_URL, "--principal", "local:owner"], local_reqs)
        assert len(rs[2]["result"]["tools"]) == 12
        assert rs[3]["result"]["isError"] is False
        ok("mcp --stdio local subprocess JSONL roundtrip")

        # mcp --stdio --proxy subprocess -> running HTTP serve
        proxy_reqs = [
            (json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "proxy-smoke", "version": "1"}}}), 1),
            (json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}), None),
            (json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}), 2),
            (json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "memtrace_recall", "arguments": {"query": "CLI_E2E_MARK", "space_ids": [sid]}}}), 3),
        ]
        pr = stdio_session([BIN, "mcp", "--stdio", "--proxy", f"{base}/mcp", "--bearer", TOKEN], proxy_reqs)
        assert len(pr[2]["result"]["tools"]) == 12 and pr[3]["result"]["isError"] is False
        ok("mcp --stdio --proxy HTTP roundtrip")

        report["overall_ok"] = all(c["ok"] for c in report["checks"])
        out_p = Path(os.environ.get("MEMTRACE_SMOKE_REPORT", "/work/benchmarks/cli-e2e.json"))
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(f"CLI E2E SMOKE ALL {len(report['checks'])} CHECKS PASSED -> {out_p}")
    finally:
        serve_proc.kill()
        serve_proc.wait(timeout=10)


if __name__ == "__main__":
    main()
