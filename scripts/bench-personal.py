#!/usr/bin/env python3
"""Local (non-Docker-isolated) orchestrator for MemTrace Personal performance benchmarks (T-MP4-3).

For 100k/200k scales, prefer `scripts/bench-personal-isolated.py` which enforces a hard cgroup memory
limit in a dedicated throwaway container so a runaway peak can never exhaust the Docker Desktop WSL VM.

Runs the release-built `personal_bench` Rust example in a fresh process per scale so heap
fragmentation and cross-size cache state never accumulate between scales, captures host/container
hardware & cgroup environment metadata, and merges the per-size JSON into one report.

Usage:
  python scripts/bench-personal.py --sizes 10000,100000,200000 --samples 100 \
      --out benchmarks/personal-perf.json --work-root /tmp/personal-bench-work

Options:
  --skip-build         Reuse already-built release `personal_bench` and `memtrace-personal` binaries.
  --skip-export-import Skip the large `.mtrace` export/import sub-benchmark (e.g. for recall-only sweeps).
"""
from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent


def clean_env() -> dict:
    env = dict(os.environ)
    for k in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "ALL_PROXY", "all_proxy"):
        env.pop(k, None)
    return env


def run(cmd: list[str], cwd: Path | None = None, timeout: int = 1800) -> None:
    print("[bench-orchestrator] running:", " ".join(cmd), flush=True)
    p = subprocess.run(cmd, cwd=str(cwd) if cwd else None, env=clean_env(), timeout=timeout)
    if p.returncode != 0:
        raise RuntimeError(f"command failed rc={p.returncode}: {cmd}")


def read_text_first(paths: list[str]) -> str:
    for p in paths:
        try:
            txt = Path(p).read_text(encoding="utf-8", errors="replace").strip()
            if txt:
                return txt
        except Exception:
            continue
    return "unknown"


def cgroup_value(name: str, default: str = "unlimited") -> str:
    v = read_text_first([f"/sys/fs/cgroup/{name}"])
    return v if v else default


def detect_environment(work_root: Path) -> dict:
    cpu_model = "unknown"
    physical_cores = "unknown"
    try:
        txt = Path("/proc/cpuinfo").read_text(errors="replace")
        for line in txt.splitlines():
            if line.lower().startswith("model name"):
                cpu_model = line.split(":", 1)[1].strip()
                break
    except Exception:
        cpu_model = platform.processor() or platform.machine()

    rustc_v = "unknown"
    try:
        p = subprocess.run(["rustc", "--version", "--verbose"], capture_output=True, text=True, timeout=20)
        if p.returncode == 0:
            rustc_v = p.stdout.strip().splitlines()[0]
    except Exception:
        pass

    try:
        fs_type = subprocess.run(["df", "-T", str(work_root)], capture_output=True, text=True, timeout=10).stdout.splitlines()[-1].split()[1]
    except Exception:
        fs_type = "unknown"

    mem_max = cgroup_value("memory.max")
    cpu_max = cgroup_value("cpu.max")
    return {
        "os": f"{platform.system()} {platform.release()} ({platform.machine()})",
        "cpu_model": cpu_model,
        "logical_cpus_visible": os.cpu_count(),
        "cgroup_memory_max_bytes": mem_max,
        "cgroup_cpu_max": cpu_max,
        "host_or_vm_mem_total_mb": round((os.sysconf("SC_PHYS_PAGES") * os.sysconf("SC_PAGE_SIZE")) / 1048576, 1) if hasattr(os, "sysconf") and sys.platform != "win32" else "n/a",
        "work_root_fs_type": fs_type,
        "rustc": rustc_v,
        "rust_profile": "release: opt-level=3, lto='thin', codegen-units=16 (crates/memtrace-personal/Cargo.toml)",
        "work_root": str(work_root),
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--sizes", default="10000,100000,200000")
    ap.add_argument("--samples", type=int, default=100)
    ap.add_argument("--out", required=True)
    ap.add_argument("--work-root", default=None)
    ap.add_argument("--skip-build", action="store_true")
    ap.add_argument("--skip-export-import", action="store_true")
    args = ap.parse_args()

    sizes = [int(s.strip()) for s in args.sizes.split(",") if s.strip()]
    work_root = Path(args.work_root).resolve() if args.work_root else Path(tempfile.mkdtemp(prefix="mt-personal-bench-"))
    work_root.mkdir(parents=True, exist_ok=True)

    personal_cargo = REPO_ROOT / "crates" / "memtrace-personal" / "Cargo.toml"
    target_dir = Path(os.environ.get("CARGO_TARGET_DIR", str(personal_cargo.parent / "target")))
    # Cargo uses workspace target directory: for isolated sub-workspace without CARGO_TARGET_DIR it's crates/memtrace-personal/target,
    # in this repo builder CARGO_TARGET_DIR=/work/target. Resolve via cargo metadata to be exact.
    if not args.skip_build:
        run(["cargo", "build", "--release", "--locked", "--manifest-path", str(personal_cargo), "--bin", "memtrace-personal", "--example", "personal_bench"])

    try:
        meta_p = subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps", "--manifest-path", str(personal_cargo)],
                                capture_output=True, text=True, env=clean_env(), timeout=60)
        if meta_p.returncode == 0:
            target_dir = Path(json.loads(meta_p.stdout)["target_directory"])
    except Exception:
        pass

    bench_bin = target_dir / "release" / "examples" / ("personal_bench.exe" if sys.platform == "win32" else "personal_bench")
    cli_bin = target_dir / "release" / ("memtrace-personal.exe" if sys.platform == "win32" else "memtrace-personal")
    if not bench_bin.is_file() or not cli_bin.is_file():
        raise SystemExit(f"missing built binaries: bench={bench_bin} exists={bench_bin.is_file()}, cli={cli_bin} exists={cli_bin.is_file()}")

    env = detect_environment(work_root)
    env["cli_binary"] = str(cli_bin)

    per_size = []
    for size in sizes:
        out_one = work_root / f"size_{size}_report.json"
        w_root = work_root / f"run_{size}"
        cmd = [
            str(bench_bin), "--label", f"size_{size}", "--sizes", str(size), "--samples", str(args.samples),
            "--work-root", str(w_root), "--out", str(out_one),
        ]
        if args.skip_export_import:
            cmd.append("--skip-export-import")
        e = clean_env()
        e["MEMTRACE_PERSONAL_BIN"] = str(cli_bin)
        print(f"[bench-orchestrator] measuring size={size} ...", flush=True)
        t0 = time.time()
        p = subprocess.run(cmd, env=e, timeout=1800)
        if p.returncode != 0 or not out_one.is_file():
            raise RuntimeError(f"personal_bench failed for size={size} rc={p.returncode}")
        data = json.loads(out_one.read_text(encoding="utf-8"))
        per_size.extend(data.get("sizes", []))
        # Remove large temporary library files for this size to free disk and page cache.
        shutil.rmtree(w_root, ignore_errors=True)

    report = {
        "report_type": "memtrace-personal-benchmark",
        "generated_at_epoch": time.time(),
        "environment": env,
        "sizes_requested": sizes,
        "samples_per_query_mode_requested": args.samples,
        "results": per_size,
    }
    out_path = Path(args.out).resolve()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"[bench-orchestrator] wrote full benchmark report to {out_path}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
