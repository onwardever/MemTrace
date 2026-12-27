#!/usr/bin/env python3
"""In-container benchmark worker invoked by scripts/bench-personal-isolated.py.

Not intended to be run directly on a workstation without a cgroup memory cap. Expects Linux release
binaries at /opt/bin/personal_bench and /opt/bin/memtrace-personal inside a memory-limited container.
"""
from __future__ import annotations

import argparse
import hashlib
import http.client
import http.server
import json
import math
import os
import platform
import random
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

BENCH_BIN = "/opt/bin/personal_bench"
CLI_BIN = "/opt/bin/memtrace-personal"


def clean_env() -> dict:
    env = dict(os.environ)
    for k in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "ALL_PROXY", "all_proxy"):
        env.pop(k, None)
    env["NO_PROXY"] = "127.0.0.1,localhost"
    env["no_proxy"] = "127.0.0.1,localhost"
    env["RUST_LOG"] = "warn"
    env["MEMTRACE_PERSONAL_BIN"] = CLI_BIN
    return env


def cgroup_read(name: str) -> str:
    try:
        return Path(f"/sys/fs/cgroup/{name}").read_text().strip()
    except Exception:
        return "unknown"


def cgroup_write(name: str, value: str) -> bool:
    try:
        Path(f"/sys/fs/cgroup/{name}").write_text(value)
        return True
    except Exception:
        return False


def memory_events() -> dict:
    out = {}
    for ln in cgroup_read("memory.events").splitlines():
        parts = ln.split()
        if len(parts) == 2:
            out[parts[0]] = int(parts[1])
    return out


def cgroup_peak_mb() -> float:
    v = cgroup_read("memory.peak")
    try:
        return round(int(v) / 1048576, 2)
    except Exception:
        return -1.0


def pct(sorted_vals: list[float], q: float) -> float:
    if not sorted_vals:
        return 0.0
    idx = int(round((len(sorted_vals) - 1) * q))
    return sorted_vals[max(0, min(len(sorted_vals) - 1, idx))]


def stats_ms(vals: list[float]) -> dict:
    s = sorted(vals)
    mean = sum(s) / len(s) if s else 0.0
    r = lambda x: round(x, 3)
    return {"n": len(s), "mean_ms": r(mean), "p50_ms": r(pct(s, 0.5)), "p95_ms": r(pct(s, 0.95)), "p99_ms": r(pct(s, 0.99)), "max_ms": r(s[-1] if s else 0.0)}


def do_env() -> dict:
    cpu = "unknown"
    try:
        for ln in Path("/proc/cpuinfo").read_text().splitlines():
            if ln.lower().startswith("model name"):
                cpu = ln.split(":", 1)[1].strip()
                break
    except Exception:
        pass
    mem_total_mb = -1.0
    try:
        for ln in Path("/proc/meminfo").read_text().splitlines():
            if ln.startswith("MemTotal:"):
                mem_total_mb = round(int(ln.split()[1]) / 1024, 1)
    except Exception:
        pass
    try:
        fs_line = subprocess.run(["df", "-T", "/tmp"], capture_output=True, text=True).stdout.splitlines()[-1].split()
        fs_type = fs_line[1]
    except Exception:
        fs_type = "unknown"
    return {
        "cpu_model": cpu,
        "cgroup_cpu_max": cgroup_read("cpu.max"),
        "logical_cpus_visible_in_container": os.cpu_count(),
        "cgroup_memory_max_bytes": cgroup_read("memory.max"),
        "cgroup_memory_swap_max_bytes": cgroup_read("memory.swap.max"),
        "vm_or_host_mem_total_mb": mem_total_mb,
        "kernel": platform.release(),
        "os": platform.platform(),
        "libc": os.confstr("CS_GNU_LIBC_VERSION") if hasattr(os, "confstr") else "unknown",
        "tmp_fs_type": fs_type,
        "rust_profile": "release: opt-level=3, lto='thin', codegen-units=16 (crates/memtrace-personal/Cargo.toml)",
    }


def do_scale(args: argparse.Namespace) -> dict:
    size = args.size
    work_root = Path(f"/tmp/mt-bench/work_{args.label}_{size}")
    out_json = Path(f"/tmp/mt-bench/out_{args.label}_{size}.json")
    err_log = Path(f"/tmp/mt-bench/err_{args.label}_{size}.log")
    for p in (work_root, out_json, err_log):
        if isinstance(p, Path) and p.exists():
            if p.is_dir():
                shutil.rmtree(p, ignore_errors=True)
            else:
                p.unlink()
    cgroup_write("memory.reclaim", "256M")
    cgroup_write("memory.peak", "0")
    ev_before = memory_events()
    t0 = time.time()
    cmd = [
        BENCH_BIN, "--label", f"{args.label}_{size}", "--sizes", str(size), "--samples", str(args.samples),
        "--work-root", str(work_root), "--out", str(out_json), "--export-import-max-size", str(args.export_max),
    ]
    if args.skip_export_import:
        cmd.append("--skip-export-import")
    if getattr(args, "profile_only", False):
        cmd.append("--profile-only")
    timeout_flag = False
    with open(out_json.parent / f"stdout_{args.label}_{size}.log", "wb") as f_out, open(err_log, "wb") as f_err:
        try:
            p = subprocess.run(cmd, env=clean_env(), stdout=f_out, stderr=f_err, timeout=2700)
            rc = p.returncode
        except subprocess.TimeoutExpired:
            rc = -999
            timeout_flag = True
    wall_s = time.time() - t0
    peak_mb = cgroup_peak_mb()
    ev_after = memory_events()
    oom_kill_delta = ev_after.get("oom_kill", 0) - ev_before.get("oom_kill", 0)
    oom_delta = ev_after.get("oom", 0) - ev_before.get("oom", 0)
    err_tail = err_log.read_text(errors="replace").splitlines()[-12:] if err_log.is_file() else []
    parsed_size = None
    last_stage = None
    if out_json.is_file():
        try:
            doc = json.loads(out_json.read_text(encoding="utf-8"))
            last_stage = doc.get("last_completed_stage")
            sizes = doc.get("sizes", [])
            if sizes:
                parsed_size = sizes[0]
        except Exception as e:
            err_tail.append(f"failed parsing bench json: {e}")
    shutil.rmtree(work_root, ignore_errors=True)
    cgroup_write("memory.reclaim", "128M")
    res = {
        "size": size,
        "label": args.label,
        "rc": rc,
        "timeout": timeout_flag,
        "wall_secs": round(wall_s, 2),
        "cgroup_memory_peak_mb": peak_mb,
        "oom_delta": oom_delta,
        "oom_kill_delta": oom_kill_delta,
        "stderr_tail": err_tail,
        "completed": parsed_size is not None and (last_stage in (None, "all_sizes_done")) and rc == 0,
        "last_completed_stage": last_stage,
        "result": parsed_size,
    }
    Path(f"/tmp/mt-bench/res_{args.label}_{size}.json").write_text(json.dumps(res, ensure_ascii=False, indent=2), encoding="utf-8")
    summary = {k: res[k] for k in ("size", "label", "rc", "wall_secs", "cgroup_memory_peak_mb", "oom_kill_delta", "completed")}
    if parsed_size:
        summary["write_ops"] = parsed_size.get("remember_write_ops_per_sec")
        summary["bm25_p50"] = parsed_size.get("recall_bm25_only", {}).get("p50_ms")
        summary["dense_p50"] = parsed_size.get("recall_dense_only", {}).get("p50_ms")
        summary["dense_p95"] = parsed_size.get("recall_dense_only", {}).get("p95_ms")
        summary["all_p50"] = parsed_size.get("recall_all_channels_no_model_http", {}).get("p50_ms")
        summary["all_p95"] = parsed_size.get("recall_all_channels_no_model_http", {}).get("p95_ms")
        summary["rss_hwm_mb"] = parsed_size.get("process_peak_rss_hwm_mb")
        summary["export_import"] = parsed_size.get("export_import_vectors")
    print(json.dumps(summary, ensure_ascii=False), flush=True)
    return res


class McpStdioClient:
    def __init__(self, data_dir: str):
        self.p = subprocess.Popen(
            [CLI_BIN, "--data-dir", data_dir, "mcp", "--stdio"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=clean_env(),
        )
        self.rid = 1
        self._call_raw("initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "mp4-mock-bench", "version": "1"}})
        self.p.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
        self.p.stdin.flush()

    def _call_raw(self, method: str, params: dict):
        rid = self.rid
        self.rid += 1
        msg = {"jsonrpc": "2.0", "id": rid, "method": method, "params": params}
        self.p.stdin.write((json.dumps(msg, ensure_ascii=False) + "\n").encode("utf-8"))
        self.p.stdin.flush()
        while True:
            line = self.p.stdout.readline()
            if not line:
                raise RuntimeError("MCP stdio EOF")
            m = json.loads(line.decode("utf-8"))
            if m.get("id") == rid:
                if "error" in m:
                    raise RuntimeError(f"MCP error: {m['error']}")
                return m.get("result", {})

    def tool(self, name: str, arguments: dict):
        r = self._call_raw("tools/call", {"name": name, "arguments": arguments})
        if r.get("isError"):
            raise RuntimeError(f"tool {name} isError: {str(r)[:300]}")
        return r

    def close(self):
        try:
            self.p.stdin.close()
        except Exception:
            pass
        try:
            rc = self.p.wait(timeout=20)
            assert rc == 0, f"mcp stdio exited {rc}"
        finally:
            if self.p.poll() is None:
                self.p.kill()
                self.p.wait()


def do_mock_embed(args: argparse.Namespace) -> dict:
    pool = []
    rng = random.Random(20261227)
    for _ in range(256):
        v = [rng.gauss(0.0, 1.0) for _ in range(1024)]
        n = math.sqrt(sum(x * x for x in v))
        pool.append([x / n for x in v])

    state = {"delay_ms": 0.0, "req_count": 0, "srv_ms_sum": 0.0, "payload_bytes_sum": 0}

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        disable_nagle_algorithm = True

        def log_message(self, *a):
            pass

        def do_POST(self):
            if not self.path.endswith("/embeddings"):
                self.send_response(404)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            t0 = time.perf_counter()
            length = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(length).decode("utf-8"))
            inp = body.get("input", [])
            texts = [inp] if isinstance(inp, str) else list(inp)
            d = state["delay_ms"]
            if d > 0:
                time.sleep(d / 1000.0)
            data = []
            for i, t in enumerate(texts):
                h = hashlib.sha256(str(t).encode("utf-8")).digest()
                idx = int.from_bytes(h[:2], "big") % len(pool)
                data.append({"object": "embedding", "index": i, "embedding": pool[idx]})
            out = json.dumps({"object": "list", "data": data, "model": body.get("model", "mock")}, separators=(",", ":")).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)
            state["req_count"] += 1
            state["srv_ms_sum"] += (time.perf_counter() - t0) * 1000.0
            state["payload_bytes_sum"] += len(out)

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    srv.daemon_threads = True
    import threading
    th = threading.Thread(target=srv.serve_forever, daemon=True)
    th.start()
    port = srv.server_address[1]
    base_url = f"http://127.0.0.1:{port}"

    lib = Path(tempfile.mkdtemp(prefix="mt-mock-embed-lib-"))
    out = {"base_url": base_url, "seed_episodes": args.episodes, "port": port}
    try:
        env = clean_env()
        p_init = subprocess.run([CLI_BIN, "--data-dir", str(lib), "init"], env=env, capture_output=True, timeout=120)
        assert p_init.returncode == 0, f"init failed: {p_init.stderr.decode(errors='replace')}"

        c = McpStdioClient(str(lib))
        for i in range(args.episodes):
            c.tool("memtrace_remember", {"kind": "episode", "content": f"mock embed latency 记录 {i} 星桥网关熔断阈值 项目配置 value_{i % 50} ERR_CONN_RESET_{i % 300}"})
        c.close()

        state["delay_ms"] = 0.0
        t_r = time.time()
        p_re = subprocess.run(
            [CLI_BIN, "--data-dir", str(lib), "reembed", "--base-url", base_url, "--model", "mock-1024", "--dim", "1024", "--profile-id", "mp_mock_http", "--max-steps", "200000"],
            env=clean_env(), capture_output=True, timeout=900,
        )
        re_json = json.loads(p_re.stdout.decode("utf-8")) if p_re.returncode == 0 else {"raw_err": p_re.stderr.decode(errors="replace")[-500:]}
        assert p_re.returncode == 0 and re_json.get("jobs_remaining") == 0 and re_json.get("jobs_failed_total") == 0 and re_json.get("vector_rows") == args.episodes, f"reembed to mock failed rc={p_re.returncode} out={p_re.stdout[:300]} err={p_re.stderr[-300:]}"
        out["reembed_ms"] = round((time.time() - t_r) * 1000.0, 1)
        out["reembed_vector_rows"] = re_json.get("vector_rows")

        queries = ["星桥网关熔断阈值", "ERR_CONN_RESET_42", "项目配置 value_17", "mock embed latency 记录", "配置 value_3 阈值"]

        def http_once(new_conn: bool) -> float:
            t0 = time.perf_counter()
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            conn.request("POST", "/v1/embeddings", body=json.dumps({"model": "mock-1024", "input": ["星桥网关熔断阈值"]}), headers={"Content-Type": "application/json"})
            resp = conn.getresponse()
            data = resp.read()
            assert resp.status == 200 and len(data) > 100
            conn.close()
            return (time.perf_counter() - t0) * 1000.0

        def http_keepalive(n: int) -> list[float]:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            times = []
            try:
                for _ in range(n):
                    t0 = time.perf_counter()
                    conn.request("POST", "/v1/embeddings", body=json.dumps({"model": "mock-1024", "input": ["星桥网关熔断阈值"]}), headers={"Content-Type": "application/json"})
                    resp = conn.getresponse()
                    resp.read()
                    assert resp.status == 200
                    times.append((time.perf_counter() - t0) * 1000.0)
            finally:
                conn.close()
            return times

        c = McpStdioClient(str(lib))
        try:
            by_delay = {}
            for delay_ms in args.delays:
                state["delay_ms"] = float(delay_ms)
                state["req_count"] = 0
                state["srv_ms_sum"] = 0.0
                state["payload_bytes_sum"] = 0

                for i in range(5):
                    c.tool("memtrace_recall", {"query": queries[i % len(queries)], "channels": ["dense"], "top_k": 20})

                def measure_tool(name: str, arg_fn, n: int):
                    times = []
                    for i in range(n):
                        t0 = time.perf_counter()
                        c.tool(name, arg_fn(i))
                        times.append((time.perf_counter() - t0) * 1000.0)
                    return times

                r_dense = measure_tool("memtrace_recall", lambda i: {"query": queries[i % len(queries)], "channels": ["dense"], "top_k": 20}, args.samples)
                req_before = state["req_count"]
                r_all = measure_tool("memtrace_recall", lambda i: {"query": queries[i % len(queries)], "top_k": 20}, args.samples)
                all_reqs = state["req_count"] - req_before
                r_ctx = measure_tool("memtrace_context", lambda i: {"query": queries[i % len(queries)], "token_budget": 2000}, args.samples)
                r_rem = measure_tool("memtrace_remember", lambda i: {"kind": "episode", "content": f"mock http remember {delay_ms}ms 唯一标记 {i} {time.time_ns()}"}, 20)
                http_ka = http_keepalive(args.samples)
                http_new = [http_once(True) for _ in range(20)]

                by_delay[str(delay_ms)] = {
                    "mock_delay_ms_per_http_call": delay_ms,
                    "recall_dense_only_mcp_ms": stats_ms(r_dense),
                    "recall_all_channels_mcp_ms": stats_ms(r_all),
                    "context_pack_mcp_ms": stats_ms(r_ctx),
                    "remember_episode_mcp_ms": stats_ms(r_rem),
                    "raw_http_embeddings_keepalive_ms": stats_ms(http_ka),
                    "raw_http_embeddings_new_conn_ms": stats_ms(http_new),
                    "http_requests_per_all_channel_recall": round(all_reqs / args.samples, 3),
                    "server_avg_handler_ms_incl_delay": round(state["srv_ms_sum"] / max(1, state["req_count"]), 3),
                    "avg_json_payload_kb": round(state["payload_bytes_sum"] / max(1, state["req_count"]) / 1024.0, 2),
                    "total_http_requests": state["req_count"],
                }
            out["by_delay_ms"] = by_delay
            out["note"] = "Mock OpenAI-compatible loopback HTTP endpoint (/v1/embeddings) returning deterministic 1024-dim vectors with injected artificial delay; measures HTTP + JSON + client pipeline overhead and sensitivity to model-serving latency, NOT real neural model inference FLOP time."
        finally:
            c.close()
    finally:
        srv.shutdown()
        srv.server_close()
        shutil.rmtree(lib, ignore_errors=True)

    out_path = Path(args.out)
    out_path.write_text(json.dumps(out, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"status": "ok", "out": str(out_path), "delays": list(out.get("by_delay_ms", {}).keys())}, ensure_ascii=False), flush=True)
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("env")
    ps = sub.add_parser("scale")
    ps.add_argument("--size", type=int, required=True)
    ps.add_argument("--samples", type=int, default=80)
    ps.add_argument("--label", default="main")
    ps.add_argument("--export-max", type=int, default=200000)
    ps.add_argument("--skip-export-import", action="store_true")
    ps.add_argument("--profile-only", action="store_true")
    pm = sub.add_parser("mock-embed")
    pm.add_argument("--episodes", type=int, default=3000)
    pm.add_argument("--samples", type=int, default=60)
    pm.add_argument("--delays", type=lambda s: [int(x) for x in s.split(",") if x.strip()], default=[0, 15, 30])
    pm.add_argument("--out", default="/tmp/mt-bench/mock_embed_result.json")
    args = ap.parse_args()
    Path("/tmp/mt-bench").mkdir(parents=True, exist_ok=True)
    if args.cmd == "env":
        env_info = do_env()
        env_info["rustc"] = os.environ.get("RUSTC_VERSION_STR", "see host capture")
        Path("/tmp/mt-bench/env.json").write_text(json.dumps(env_info, ensure_ascii=False, indent=2), encoding="utf-8")
        print(json.dumps(env_info, ensure_ascii=False))
    elif args.cmd == "scale":
        r = do_scale(args)
        if r["rc"] != 0:
            return 2
    elif args.cmd == "mock-embed":
        do_mock_embed(args)
    return 0


if __name__ == "__main__":
    sys.exit(main())
