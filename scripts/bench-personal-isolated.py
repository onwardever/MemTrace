#!/usr/bin/env python3
"""Memory-isolated Docker benchmark orchestrator for MemTrace Personal (MP4-3).

Why this script exists: running 100k/200k benchmarks directly inside a shared Rust builder container
or on a workstation without a hard memory boundary can exhaust Docker Desktop's WSL VM memory and
freeze Docker Desktop itself. This orchestrator always runs benchmark processes inside a dedicated
temporary container with hard cgroup limits (default memory=2g, memory-swap=2g -> 0 swap, cpus=4).
Every scale runs as its own fresh OS process via `docker exec`, and `memory.events` oom_kill deltas are
recorded per run. The temporary container is ALWAYS removed in a `finally` block.

Inputs for release binaries (pick one):
  --builder-container <name>   `docker cp` from `<name>:/work/target/release/...` (default: memtrace-mp0-builder)
  --bin-dir <dir>              Host directory containing `memtrace-personal` and `personal_bench`
                               (or `<dir>/examples/personal_bench`), for native Linux hosts with prebuilt release binaries.

Examples:
  python scripts/bench-personal-isolated.py --phase main --samples 80
  python scripts/bench-personal-isolated.py --phase sweep --sizes 30000,60000,150000 --samples 60
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DEFAULT_OUT = REPO / "benchmarks" / "personal-perf-mp4.json"
CONTAINER = "mt-perf-isolated"
DEFAULT_IMAGE = "memtrace-rust-dev:local"


def clean_host_env() -> dict:
    env = dict(os.environ)
    for k in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "ALL_PROXY", "all_proxy"):
        env.pop(k, None)
    return env


def run(cmd: list[str], timeout: int = 600, check: bool = True) -> subprocess.CompletedProcess:
    p = subprocess.run(cmd, env=clean_host_env(), capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=timeout)
    if check and p.returncode != 0:
        raise RuntimeError(f"command failed rc={p.returncode}: {cmd}\nstdout={p.stdout[-2000:]}\nstderr={p.stderr[-2000:]}")
    return p


def dexec(args: list[str], timeout: int = 3600, env_extra: dict | None = None, check: bool = False) -> subprocess.CompletedProcess:
    cmd = ["docker", "exec"]
    for k, v in (env_extra or {}).items():
        cmd += ["-e", f"{k}={v}"]
    cmd.append(CONTAINER)
    cmd += args
    return run(cmd, timeout=timeout, check=check)


def read_cjson(path: str) -> dict | None:
    p = dexec(["cat", path], timeout=60, check=False)
    if p.returncode != 0 or not p.stdout.strip():
        return None
    return json.loads(p.stdout)


def save_report(path: Path, doc: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    tmp.replace(path)


def stage_and_start_container(args: argparse.Namespace) -> dict:
    tmp = Path(tempfile.mkdtemp(prefix="mt-perf-stage-"))
    try:
        host_bench = tmp / "personal_bench"
        host_cli = tmp / ("memtrace-personal.exe" if os.name == "nt" else "memtrace-personal")
        container_cli_name = "memtrace-personal"
        if args.builder_container:
            run(["docker", "cp", f"{args.builder_container}:/work/target/release/examples/personal_bench", str(host_bench)], timeout=180)
            run(["docker", "cp", f"{args.builder_container}:/work/target/release/memtrace-personal", str(host_cli)], timeout=180)
        else:
            bin_dir = Path(args.bin_dir).resolve()
            src_cli = bin_dir / "memtrace-personal"
            src_bench = bin_dir / "personal_bench"
            if not src_bench.is_file():
                src_bench = bin_dir / "examples" / "personal_bench"
            if not src_cli.is_file() or not src_bench.is_file():
                raise SystemExit(f"missing release binaries under {bin_dir} ({src_cli}, {src_bench})")
            shutil.copy2(src_cli, host_cli)
            shutil.copy2(src_bench, host_bench)
            if sys.platform == "win32":
                raise SystemExit("--bin-dir with Windows binaries cannot run inside Linux benchmark container; use Linux release binaries or --builder-container")

        run(["docker", "rm", "-fv", CONTAINER], timeout=60, check=False)
        run([
            "docker", "run", "-d", "--name", CONTAINER,
            "--label", "memtrace.test=personal-perf",
            f"--memory={args.memory}", f"--memory-swap={args.memory_swap}", f"--cpus={args.cpus}",
            "-e", "HTTP_PROXY=", "-e", "HTTPS_PROXY=", "-e", "http_proxy=", "-e", "https_proxy=",
            "-e", "ALL_PROXY=", "-e", "all_proxy=",
            args.image, "sleep", "infinity",
        ], timeout=120)
        run(["docker", "exec", CONTAINER, "mkdir", "-p", "/opt/bin", "/tmp/mt-bench"], timeout=60)
        run(["docker", "cp", str(host_bench), f"{CONTAINER}:/opt/bin/personal_bench"], timeout=120)
        run(["docker", "cp", str(host_cli), f"{CONTAINER}:/opt/bin/memtrace-personal"], timeout=120)
        worker_src = Path(__file__).resolve().parent / "personal_perf_container_worker.py"
        run(["docker", "cp", str(worker_src), f"{CONTAINER}:/tmp/mt_perf_iso_helper.py"], timeout=60)
        run(["docker", "exec", CONTAINER, "chmod", "755", "/opt/bin/personal_bench", "/opt/bin/memtrace-personal"], timeout=60)
        cli_size_mb = round(host_cli.stat().st_size / 1048576, 2)
        bench_size_mb = round(host_bench.stat().st_size / 1048576, 2)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    rustc_v = args.rustc_version
    if not rustc_v and args.builder_container:
        rustc_v = run(["docker", "exec", args.builder_container, "bash", "-lc", "export PATH=/usr/local/cargo/bin:$PATH; rustc --version"], timeout=30).stdout.strip()
    p_env = dexec(["python3", "/tmp/mt_perf_iso_helper.py", "env"], timeout=60, env_extra={"RUSTC_VERSION_STR": rustc_v or "unknown"}, check=True)
    env_info = json.loads(p_env.stdout.strip().splitlines()[-1])
    env_info["image"] = args.image
    env_info["cli_binary_size_mb"] = cli_size_mb
    env_info["bench_binary_size_mb"] = bench_size_mb
    env_info["configured_container_limits"] = {"memory": args.memory, "memory_swap": args.memory_swap, "cpus": args.cpus}
    env_info["isolation_note"] = "Each scale runs as its own fresh process inside a dedicated temporary Docker container with hard cgroup memory limit and zero swap. Any internal OOM kill hits only that test process and is recorded via cgroup memory.events oom_kill delta; container is always removed in finally."
    return env_info


def run_scale(size: int, samples: int, label: str, export_max: int, skip_ei: bool, timeout_s: int = 3600, profile_only: bool = False) -> dict:
    cmd_args = [
        "python3", "/tmp/mt_perf_iso_helper.py", "scale",
        "--size", str(size), "--samples", str(samples), "--label", label,
        "--export-max", str(export_max),
    ]
    if skip_ei:
        cmd_args.append("--skip-export-import")
    if profile_only:
        cmd_args.append("--profile-only")
    p = dexec(cmd_args, timeout=timeout_s, check=False)
    res = read_cjson(f"/tmp/mt-bench/res_{label}_{size}.json")
    if res is None:
        res = {"size": size, "label": label, "rc": p.returncode, "completed": False, "helper_stdout": p.stdout[-1500:], "helper_stderr": p.stderr[-1500:]}
    print(f"[iso-bench] size={size} label={label} rc={res.get('rc')} completed={res.get('completed')} peak_cgroup_mb={res.get('cgroup_memory_peak_mb')} oom_kill_delta={res.get('oom_kill_delta')} wall_s={res.get('wall_secs')}", flush=True)
    if res.get("result"):
        r = res["result"]
        print(f"   write_ops={r.get('remember_write_ops_per_sec')} bm25_p50/p95={r['recall_bm25_only']['p50_ms']}/{r['recall_bm25_only']['p95_ms']} dense_p50/p95={r['recall_dense_only']['p50_ms']}/{r['recall_dense_only']['p95_ms']} all_p50/p95={r['recall_all_channels_no_model_http']['p50_ms']}/{r['recall_all_channels_no_model_http']['p95_ms']} rss_hwm_mb={r.get('process_peak_rss_hwm_mb')}", flush=True)
        ei = r.get("export_import_vectors") or {}
        print(f"   export_import skipped={ei.get('skipped')} ok={ei.get('ok')} pkg_mb={ei.get('package_bytes_mb')} export_ms={ei.get('export_pack_ms')} plan_ms={ei.get('import_plan_ms')} exec_ms={ei.get('import_execute_ms')} err={ei.get('error')}", flush=True)
    else:
        print("   stderr tail:", res.get("stderr_tail") or res.get("helper_stderr"), flush=True)
    return res


def upsert_by_size(items: list[dict], res: dict) -> None:
    items[:] = [x for x in items if x.get("size") != res.get("size")]
    items.append(res)
    items.sort(key=lambda x: x.get("size", 0))


def ensure_container_running(args: argparse.Namespace, doc: dict) -> None:
    p = run(["docker", "inspect", "-f", "{{.State.Running}}", CONTAINER], timeout=30, check=False)
    if p.returncode == 0 and p.stdout.strip() == "true":
        return
    print(f"[iso-bench] {CONTAINER} not running (likely killed by a previous scale OOM); recreating fresh isolated container...", flush=True)
    env_info = stage_and_start_container(args)
    doc["environment"] = env_info
    doc.setdefault("container_recreations", []).append({"reason": "previous container not running (likely cgroup OOM killed container init)", "at_epoch": time.time()})
    save_report(Path(args.out).resolve(), doc)


def baseline_reference() -> dict:
    return {
        "measured_at_same_machine_and_image_before_mp4_memory_search_changes": True,
        "size_10000": {
            "remember_write_ops_per_sec": 1072.0,
            "remember_write_latency_p50_ms": 0.33,
            "remember_write_latency_p95_ms": 5.1,
            "recall_bm25_p50_ms": 26.56, "recall_bm25_p95_ms": 39.56,
            "recall_dense_p50_ms": 51.89, "recall_dense_p95_ms": 60.58,
            "recall_all_p50_ms": 70.42, "recall_all_p95_ms": 84.89,
            "context_p50_ms": 63.47, "context_p95_ms": 79.05,
            "dense_episode_vector_blob_scan_only_p50_ms": 21.57,
            "cold_start_to_healthz_ms": 8.76,
            "package_bytes_mb": 88.4,
            "process_peak_rss_hwm_mb_approx": 1000.0,
        },
        "size_100000_baseline_outcome": "OOM killed (SIGKILL exit 137, cgroup oom_kill=1) during export/import: serde_json::Value record trees + DomainContext::from_records r.clone() deep copies + verified.clone()/files.clone() and Vec<VectorRow> + parquet c5 buffer + SharedBuf final .clone() multiplied multi-GB peaks; also dense channel built full HashSet valid-ID maps and scanned branch_assertion_events per query.",
    }


def phase_main(args: argparse.Namespace, out_path: Path) -> None:
    env_info = stage_and_start_container(args)
    if out_path.is_file():
        doc = json.loads(out_path.read_text(encoding="utf-8"))
        doc["environment"] = env_info
    else:
        doc = {
            "report_type": "memtrace-personal-benchmark-mp4",
            "generated_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "environment": env_info,
            "methodology": {
                "dataset": "Seeded in batched writer transactions (500 episodes/batch) with production tables, upsert_search_doc FTS maintenance, local feature-hash 1024-d vectors and branch_assertion_events. For target N the seeder also inserts 1 evidence episode per fact (N/4 facts) -> actual episode vector rows = 1.25*N and fact vector rows = 0.25*N; exact SQL COUNTs recorded per scale.",
                "remember_write": "2000 sequential real execute_tool('memtrace_remember', kind=episode) calls measured individually after seeding.",
                "query_modes": "memtrace_recall channels=['bm25'], ['dense'], all channels (local-deterministic offline embedder, 0 external model HTTP calls), and memtrace_context token_budget=2000; 2 warmup + N measured samples. Query embedding vector is computed only when 'dense' is among requested channels (pure bm25 calls do not invoke embedder).",
                "export_import": "Default PersonalExportOptions (include_vectors=true, Ed25519 signed) -> pack_export_files(use_zstd=false) -> plan_import_from_bytes (signer key_id pinned) -> execute_import_plan into a separate fresh target engine in-process; stage durations, package bytes and process RSS sampled. Enabled for size <= export_import_max_size.",
                "cold_start_and_stdio": "Online backup snapshot copied to fresh dirs; real memtrace-personal binary `serve` cold start to /healthz HTTP 200 and MCP stdio initialize + 200 tools/call memtrace_recall round-trips measured.",
                "memory_metrics": "process_peak_rss_hwm_mb is bench process VmHWM (includes resident file-backed mmap pages once mmap_size is enabled); process_anon_mb_end and export_import anon_mb_* read /proc/self/smaps_rollup Anonymous (true heap/anon memory); cgroup_anon_mb_end and cgroup_file_cache_mb_end read cgroup v2 memory.stat; cgroup_memory_peak_mb is cgroup v2 memory.peak (includes reclaimable page cache) under hard 2GB cap with 0 swap; oom_kill_delta from cgroup memory.events.",
            },
            "baseline_before_mp4_optimization": baseline_reference(),
            "main_scales": [],
            "sweep_scales": [],
            "mock_http_embedding_latency": None,
        }
    save_report(out_path, doc)
    try:
        for size in args.sizes:
            ensure_container_running(args, doc)
            res = run_scale(size, args.samples, "main", args.export_import_max_size, False)
            upsert_by_size(doc["main_scales"], res)
            save_report(out_path, doc)
        if not args.skip_mock_embed:
            ensure_container_running(args, doc)
            p_m = dexec([
                "python3", "/tmp/mt_perf_iso_helper.py", "mock-embed",
                "--episodes", "3000", "--samples", "60", "--delays", args.mock_delays,
                "--out", "/tmp/mt-bench/mock_embed_result.json",
            ], timeout=1500, check=False)
            mres = read_cjson("/tmp/mt-bench/mock_embed_result.json")
            if mres is None:
                mres = {"error": "mock-embed failed", "rc": p_m.returncode, "stdout_tail": p_m.stdout[-2000:], "stderr_tail": p_m.stderr[-2000:]}
            doc["mock_http_embedding_latency"] = mres
            save_report(out_path, doc)
            print("[iso-bench] mock HTTP embedding latency results written to report", flush=True)
    finally:
        run(["docker", "rm", "-fv", CONTAINER], timeout=120, check=False)
        print(f"[iso-bench] cleanup done: {CONTAINER} removed", flush=True)


def phase_sweep(args: argparse.Namespace, out_path: Path) -> None:
    if not out_path.is_file():
        raise SystemExit("run main phase first (or provide existing --out report) before --phase sweep")
    doc = json.loads(out_path.read_text(encoding="utf-8"))
    stage_and_start_container(args)
    try:
        for size in args.sizes:
            ensure_container_running(args, doc)
            res = run_scale(size, args.samples, "sweep", 0, True, profile_only=True)
            upsert_by_size(doc.setdefault("sweep_scales", []), res)
            save_report(out_path, doc)
    finally:
        run(["docker", "rm", "-fv", CONTAINER], timeout=120, check=False)
        print(f"[iso-bench] cleanup done: {CONTAINER} removed", flush=True)


def parse_sizes(s: str) -> list[int]:
    return [int(x.strip()) for x in s.split(",") if x.strip()]


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--phase", choices=["main", "sweep"], default="main")
    ap.add_argument("--sizes", type=parse_sizes, default=parse_sizes("10000,100000,200000"))
    ap.add_argument("--samples", type=int, default=80)
    ap.add_argument("--export-import-max-size", type=int, default=200000)
    ap.add_argument("--skip-mock-embed", action="store_true")
    ap.add_argument("--mock-delays", default="0,15,30")
    ap.add_argument("--memory", default="2g")
    ap.add_argument("--memory-swap", default="2g")
    ap.add_argument("--cpus", default="4")
    ap.add_argument("--image", default=DEFAULT_IMAGE)
    ap.add_argument("--builder-container", default="memtrace-mp0-builder")
    ap.add_argument("--bin-dir", default=None)
    ap.add_argument("--rustc-version", default=None)
    ap.add_argument("--out", default=str(DEFAULT_OUT))
    args = ap.parse_args()
    if not args.builder_container and not args.bin_dir:
        ap.error("provide either --builder-container or --bin-dir")
    out_path = Path(args.out).resolve()
    if args.phase == "main":
        phase_main(args, out_path)
    else:
        phase_sweep(args, out_path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
