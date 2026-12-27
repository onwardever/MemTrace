#!/usr/bin/env python3
"""Cross-platform cold-start smoke test for the `memtrace-personal` binary (stdlib only).

Usage:
  python scripts/personal-stdio-smoke.py --bin /path/to/memtrace-personal

Verifies in an isolated temporary directory (no source tree present):
  1. `init` produces valid JSON and exit code 0 (records cold init latency).
  2. `mcp --stdio` speaks pure JSONL on stdout (every stdout line parses as JSON; stderr drained in background),
     completes initialize -> tools/list (exact 12 canonical tools) -> remember episode -> recall hits marker
     -> context returns non-empty text, then exits cleanly with code 0 on stdin EOF.
  3. `--read-only mcp --stdio` serves reads and refuses writes without modifying memory.db.
  4. `doctor` exits 0 with valid JSON output.

Prints a JSON summary on stdout. Suitable for Windows/macOS/Linux CI runners and local verification.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

EXPECTED_TOOLS = sorted([
    "memtrace_context", "memtrace_recall", "memtrace_remember", "memtrace_correct",
    "memtrace_feedback", "memtrace_procedure", "memtrace_mount", "memtrace_branch",
    "memtrace_consolidate", "memtrace_conflict", "memtrace_transfer", "memtrace_inspect",
])


def clean_env() -> dict:
    env = dict(os.environ)
    for k in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "ALL_PROXY", "all_proxy"):
        env.pop(k, None)
    return env


class StdioSession:
    def __init__(self, cmd: list[str], timeout: float = 20.0):
        self.p = subprocess.Popen(
            cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            bufsize=0,
        )
        self.timeout = timeout
        self.stderr_lines: list[bytes] = []
        self.non_json_stdout: list[str] = []
        self._t_err = threading.Thread(target=self._drain_stderr, daemon=True)
        self._t_out = threading.Thread(target=self._drain_stdout, daemon=True)
        self._responses: dict[int, dict] = {}
        self._lock = threading.Lock()
        self._cond = threading.Condition(self._lock)
        self._t_err.start()
        self._t_out.start()
        self._next_id = 1

    def _drain_stderr(self):
        try:
            for line in iter(self.p.stderr.readline, b""):
                self.stderr_lines.append(line)
                if len(self.stderr_lines) > 200:
                    self.stderr_lines.pop(0)
        except Exception:
            pass

    def _drain_stdout(self):
        try:
            for raw in iter(self.p.stdout.readline, b""):
                if not raw.strip():
                    continue
                try:
                    msg = json.loads(raw.decode("utf-8"))
                except Exception:
                    self.non_json_stdout.append(raw.decode("utf-8", errors="replace")[:200])
                    continue
                if isinstance(msg, dict) and "id" in msg:
                    with self._cond:
                        self._responses[msg["id"]] = msg
                        self._cond.notify_all()
        except Exception:
            pass

    def notify(self, method: str, params: dict | None = None):
        payload = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            payload["params"] = params
        data = (json.dumps(payload, ensure_ascii=False) + "\n").encode("utf-8")
        self.p.stdin.write(data)
        self.p.stdin.flush()

    def call(self, method: str, params: dict | None = None, timeout: float | None = None) -> dict:
        rid = self._next_id
        self._next_id += 1
        payload = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            payload["params"] = params
        deadline = time.time() + (timeout or self.timeout)
        with self._cond:
            if self.p.poll() is not None:
                raise RuntimeError(f"stdio process exited early (rc={self.p.returncode}): {self.stderr_tail()}")
            self.p.stdin.write((json.dumps(payload, ensure_ascii=False) + "\n").encode("utf-8"))
            self.p.stdin.flush()
            while rid not in self._responses:
                remaining = deadline - time.time()
                if remaining <= 0:
                    raise RuntimeError(f"timeout waiting for {method} response; stderr tail:\n{self.stderr_tail()}")
                self._cond.wait(timeout=min(remaining, 0.5))
            return self._responses.pop(rid)

    def stderr_tail(self) -> str:
        return b"".join(self.stderr_lines[-40:]).decode("utf-8", errors="replace")

    def close_and_wait(self) -> int:
        try:
            self.p.stdin.close()
        except Exception:
            pass
        try:
            rc = self.p.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.p.kill()
            self.p.wait(timeout=5)
            raise RuntimeError(f"stdio server did not exit within 20s on stdin EOF; stderr tail:\n{self.stderr_tail()}")
        self._t_out.join(timeout=3)
        return rc


def run_cli_json(cmd: list[str], timeout: float = 60) -> tuple[float, dict]:
    t0 = time.perf_counter()
    p = subprocess.run(cmd, capture_output=True, timeout=timeout, env=clean_env())
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    if p.returncode != 0:
        raise RuntimeError(f"command failed rc={p.returncode}: {cmd}\nstdout={p.stdout.decode('utf-8', errors='replace')[-2000:]}\nstderr={p.stderr.decode('utf-8', errors='replace')[-2000:]}")
    return elapsed_ms, json.loads(p.stdout.decode("utf-8"))


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True, help="Path to memtrace-personal executable")
    ap.add_argument("--data-dir", default=None, help="Optional fixed data dir (default: fresh temp dir)")
    ap.add_argument("--keep", action="store_true", help="Keep temporary directory for inspection")
    args = ap.parse_args()

    bin_path = Path(args.bin).resolve()
    if not bin_path.is_file():
        raise SystemExit(f"binary not found: {bin_path}")

    work = Path(args.data_dir).resolve() if args.data_dir else Path(tempfile.mkdtemp(prefix="mt-personal-smoke-"))
    work.mkdir(parents=True, exist_ok=True)
    data_dir = work / "data"
    try:
        init_ms, init_json = run_cli_json([str(bin_path), "--data-dir", str(data_dir), "init"], timeout=60)
        assert init_json.get("status") == "ok", f"init status not ok: {init_json}"

        # Read-write stdio MCP session.
        s = StdioSession([str(bin_path), "--data-dir", str(data_dir), "mcp", "--stdio"])
        init_resp = s.call("initialize", {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "personal-stdio-smoke", "version": "1"},
        })
        assert "result" in init_resp, f"initialize failed: {init_resp}"
        s.notify("notifications/initialized")

        tl = s.call("tools/list", {})
        tools = sorted(t["name"] for t in tl["result"]["tools"])
        assert tools == EXPECTED_TOOLS, f"tools/list mismatch (expected 12 canonical tools): {tools}"

        marker = "ZQX_SMOKE_7749"
        wr = s.call("tools/call", {
            "name": "memtrace_remember",
            "arguments": {"kind": "episode", "content": f"冷机冒烟独特标记 {marker} 星桥网关发布前检查灰度策略"},
        })
        assert not wr.get("result", {}).get("isError"), f"remember isError: {wr}"

        rec = s.call("tools/call", {
            "name": "memtrace_recall",
            "arguments": {"query": marker, "channels": ["bm25"], "top_k": 5},
        })
        results = rec["result"].get("structuredContent", {}).get("results")
        if results is None:
            # Some MCP bridges wrap structuredContent or JSON text content; accept text match too.
            content_txt = json.dumps(rec["result"], ensure_ascii=False)
            assert marker in content_txt, f"recall did not return marker in structuredContent or text: {rec}"
        else:
            assert any(marker in json.dumps(r, ensure_ascii=False) for r in results), f"marker missing in results: {results}"

        ctx = s.call("tools/call", {
            "name": "memtrace_context",
            "arguments": {"query": marker, "token_budget": 1500},
        })
        assert not ctx.get("result", {}).get("isError"), f"context failed: {ctx}"

        # Content-only MCP clients (e.g. cloud connectors like Qianwen APP) ignore structuredContent:
        # verify the human/model-readable content[] text blocks alone carry the recalled body and context body.
        def content_text(resp: dict) -> str:
            blocks = resp.get("result", {}).get("content") or []
            return "\n".join(b.get("text", "") for b in blocks if isinstance(b, dict) and b.get("type") == "text")

        assert marker in content_text(rec), f"recall content[] text missing memory marker (content-only clients would see no body): {content_text(rec)}"
        assert marker in content_text(ctx), f"context content[] text missing memory marker: {content_text(ctx)[:400]}"

        # Measure simple recall round-trip over stdio for smoke-level reporting.
        samples: list[float] = []
        for _ in range(15):
            t0 = time.perf_counter()
            s.call("tools/call", {"name": "memtrace_recall", "arguments": {"query": marker, "channels": ["bm25"], "top_k": 3}})
            samples.append((time.perf_counter() - t0) * 1000.0)
        samples.sort()
        p50 = samples[len(samples) // 2]

        rc = s.close_and_wait()
        assert rc == 0, f"mcp --stdio exit code {rc} on EOF; stderr tail: {s.stderr_tail()}"
        assert not s.non_json_stdout, f"non-JSON bytes on MCP stdout: {s.non_json_stdout[:3]}"

        # Strict read-only session: recall works, remember rejected, DB file hash unchanged.
        db_file = data_dir / "memory.db"
        before_hash = hashlib.sha256(db_file.read_bytes()).hexdigest()
        ro = StdioSession([str(bin_path), "--data-dir", str(data_dir), "--read-only", "mcp", "--stdio"])
        ri = ro.call("initialize", {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "personal-readonly-smoke", "version": "1"},
        })
        assert "result" in ri, f"readonly initialize failed: {ri}"
        ro.notify("notifications/initialized")
        rrec = ro.call("tools/call", {"name": "memtrace_recall", "arguments": {"query": marker, "channels": ["bm25"], "top_k": 3}})
        assert not rrec.get("result", {}).get("isError"), f"readonly recall failed: {rrec}"
        rwr = ro.call("tools/call", {"name": "memtrace_remember", "arguments": {"kind": "episode", "content": "should be rejected in read-only"}})
        ro.close_and_wait()
        rejected = ("error" in rwr) or bool(rwr.get("result", {}).get("isError"))
        assert rejected, f"--read-only must reject remember writes: {rwr}"
        after_hash = hashlib.sha256(db_file.read_bytes()).hexdigest()
        assert before_hash == after_hash, "memory.db hash changed during --read-only session"

        doc_ms, doc_json = run_cli_json([str(bin_path), "--data-dir", str(data_dir), "doctor"], timeout=60)

        summary = {
            "status": "ok",
            "binary": str(bin_path),
            "cold_init_ms": round(init_ms, 2),
            "doctor_ms": round(doc_ms, 2),
            "tool_count": len(tools),
            "stdio_recall_p50_ms": round(p50, 2),
            "stdio_pure_json_stdout": True,
            "read_only_enforced_and_db_unchanged": True,
            "doctor_ok": True,
        }
        print(json.dumps(summary, ensure_ascii=False, indent=2))
        return 0
    finally:
        if not args.keep and not args.data_dir:
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
