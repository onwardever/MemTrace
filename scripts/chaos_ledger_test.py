#!/usr/bin/env python3
"""MemTrace chaos / fault-injection ledger consistency test (Docker isolated targets).

Only touches containers explicitly named memtrace-chaos-pg and memtrace-chaos-server.
Never touches developer or production containers.

Scenarios:
  1. PG SIGKILL + restart mid-write: 6 concurrent writers issue idempotent remember calls.
     After PG recovery, ALL attempted (idempotency_key, payload) operations are reconciled
     to completion, then verified to have produced exactly one episode each and a
     contiguous space_seq ledger with zero gaps/duplicates.
  2. MemTrace server process kill -9 + restart mid-write: same assertions.

Usage:
  python scripts/chaos_ledger_test.py --report benchmarks/chaos-local.json --cleanup
"""
import argparse
import json
import os
import random
import subprocess
import threading
import time
import urllib.request
import uuid
from datetime import datetime, timezone
from pathlib import Path

PG_CONTAINER = "memtrace-chaos-pg"
SRV_CONTAINER = "memtrace-chaos-server"
NETWORK = os.environ.get("MEMTRACE_CHAOS_NETWORK", "memtrace-devnet")
PG_IMAGE = os.environ.get("MEMTRACE_CHAOS_PG_IMAGE", "memtrace/pg:17")
SRV_IMAGE = os.environ.get("MEMTRACE_CHAOS_SRV_IMAGE", "memtrace-rust-dev:local")
PG_PASSWORD = "chaos_postgres_pw"
OWNER_TOKEN = "chaos-owner-token-1234567890abcdef"
TENANT_DB = "mt_chaos_ledger"
HOST_PORT = int(os.environ.get("MEMTRACE_CHAOS_HOST_PORT", "18770"))
BASE_URL = f"http://127.0.0.1:{HOST_PORT}"


def run_cmd(cmd, check=True, timeout=60):
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if check and p.returncode != 0:
        raise RuntimeError(f"command failed {cmd}:\n{p.stdout}\n{p.stderr}")
    return p.stdout.strip()


def http_json(method, path, body=None, timeout=3.0):
    data = json.dumps(body, ensure_ascii=False).encode("utf-8") if body is not None else None
    headers = {"Accept": "application/json"}
    if data is not None:
        headers["Content-Type"] = "application/json"
    if OWNER_TOKEN:
        headers["Authorization"] = f"Bearer {OWNER_TOKEN}"
    req = urllib.request.Request(f"{BASE_URL}{path}", data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=timeout) as r:
        raw = r.read()
        return r.status, json.loads(raw.decode("utf-8")) if raw else {}


def wait_http_ok(timeout_s=90):
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(f"{BASE_URL}/healthz", timeout=2) as r:
                if r.status == 200:
                    return True
        except Exception:
            pass
        time.sleep(0.8)
    return False


def psql_scalar(sql):
    out = run_cmd([
        "docker", "exec", PG_CONTAINER, "psql", "-U", "postgres", "-d", TENANT_DB, "-t", "-A", "-c", sql,
    ], timeout=30)
    return out.strip()


def start_server_exec():
    run_cmd([
        "docker", "exec", "-d", "-w", "/tmp",
        SRV_CONTAINER,
        "/usr/local/bin/memtrace", "serve", "--listen", "0.0.0.0:8765",
    ])


def setup_stack(binary_host_path):
    for name in (SRV_CONTAINER, PG_CONTAINER):
        run_cmd(["docker", "rm", "-f", name], check=False)

    run_cmd([
        "docker", "run", "-d", "--name", PG_CONTAINER, "--network", NETWORK,
        "-e", f"POSTGRES_PASSWORD={PG_PASSWORD}",
        "-e", f"POSTGRES_DB={TENANT_DB}",
        PG_IMAGE,
        "postgres", "-c", "shared_preload_libraries=pg_textsearch,pg_stat_statements", "-c", "max_connections=150",
    ])

    deadline = time.time() + 90
    while time.time() < deadline:
        p = subprocess.run(["docker", "exec", PG_CONTAINER, "pg_isready", "-U", "postgres", "-d", TENANT_DB], capture_output=True)
        if p.returncode == 0:
            break
        time.sleep(1.0)
    else:
        raise RuntimeError("isolated chaos postgres never became ready")

    pg_internal_url = f"postgres://postgres:{PG_PASSWORD}@{PG_CONTAINER}:5432/{TENANT_DB}"
    # SRV_IMAGE has bash & curl, but not prebuilt memtrace -> copy binary in and run serve as PID 1 wrapper via bash -c 'exec ...'.
    run_cmd([
        "docker", "run", "-d", "--name", SRV_CONTAINER, "--network", NETWORK, "-p", f"127.0.0.1:{HOST_PORT}:8765",
        "-e", f"DATABASE_URL={pg_internal_url}",
        "-e", "MEMTRACE_LISTEN=0.0.0.0:8765",
        "-e", f"MEMTRACE_PUBLIC_BASE_URL={BASE_URL}",
        "-e", f"MEMTRACE_BEARER_TOKEN={OWNER_TOKEN}",
        SRV_IMAGE, "bash", "-c", "sleep infinity",
    ])
    run_cmd(["docker", "cp", binary_host_path, f"{SRV_CONTAINER}:/usr/local/bin/memtrace"])
    run_cmd(["docker", "exec", SRV_CONTAINER, "chmod", "+x", "/usr/local/bin/memtrace"])
    run_cmd([
        "docker", "exec", SRV_CONTAINER, "/usr/local/bin/memtrace", "migrate",
    ], timeout=120)
    start_server_exec()
    if not wait_http_ok(90):
        raise RuntimeError("chaos server never became healthy")


def run_phase(space_id, phase_name, fault_fn, duration_s):
    stop_event = threading.Event()
    barrier = threading.Barrier(6)
    attempted = {}
    attempted_lock = threading.Lock()
    stats = {"acknowledged_before_stop": 0, "retries": 0, "transport_errors": 0}
    stats_lock = threading.Lock()

    def worker(idx):
        seq = 0
        barrier.wait()
        while not stop_event.is_set():
            seq += 1
            key = f"chaos-{phase_name}-w{idx}-s{seq}"
            content = f"CHAOS_LEDGER_MARK {phase_name} w={idx} seq={seq} anchor={uuid.uuid4().hex[:10]}"
            with attempted_lock:
                attempted[key] = content
            ok = False
            for attempt in range(6):
                with stats_lock:
                    if attempt > 0:
                        stats["retries"] += 1
                try:
                    st, resp = http_json("POST", "/v1/tools/memtrace_remember",
                                         {"kind": "episode", "space_id": space_id, "content": content, "idempotency_key": key},
                                         timeout=2.5)
                    if st == 200 and "episode_id" in resp:
                        with stats_lock:
                            stats["acknowledged_before_stop"] += 1
                        ok = True
                        break
                except Exception:
                    with stats_lock:
                        stats["transport_errors"] += 1
                    time.sleep(min(0.08 * (2 ** attempt), 0.6) + random.uniform(0, 0.05))
            if not ok:
                time.sleep(0.2)

    threads = [threading.Thread(target=worker, args=(i,), daemon=True) for i in range(6)]
    for t in threads:
        t.start()

    time.sleep(2.0)
    t0 = time.time()
    fault_info = fault_fn()

    while time.time() - t0 < duration_s:
        time.sleep(0.5)
    stop_event.set()
    for t in threads:
        t.join(timeout=25)
    assert all(not t.is_alive() for t in threads), "chaos writer thread still alive after stop_event; refusing concurrent reconciliation"

    # Phase recovery complete -> deterministic reconciliation of EVERY attempted key with exact same payload.
    unresolved = 0
    reconciled_eps = {}
    for key, content in list(attempted.items()):
        success = False
        for attempt in range(15):
            try:
                st, resp = http_json("POST", "/v1/tools/memtrace_remember",
                                     {"kind": "episode", "space_id": space_id, "content": content, "idempotency_key": key},
                                     timeout=10.0)
                if st == 200 and "episode_id" in resp:
                    reconciled_eps[key] = resp["episode_id"]
                    success = True
                    break
            except Exception:
                pass
            time.sleep(1.0)
        if not success:
            unresolved += 1

    distinct_eps = len(set(reconciled_eps.values()))
    db_ep_cnt = int(psql_scalar(
        f"SELECT COUNT(*) FROM episodes WHERE space_id='{space_id}' AND content->>'inline_text' LIKE '%CHAOS_LEDGER_MARK {phase_name}%'"
    ) or "0")

    non_vacuous = len(attempted) >= 40 and stats["acknowledged_before_stop"] >= 10 and db_ep_cnt == len(attempted)
    assert non_vacuous, f"anti-vacuity failed: attempted={len(attempted)} ack={stats['acknowledged_before_stop']} db={db_ep_cnt} unresolved={unresolved}"
    return {
        "phase": phase_name,
        "fault": fault_info,
        "attempted_logical_ops": len(attempted),
        "acknowledged_before_stop": stats["acknowledged_before_stop"],
        "transport_or_timeout_errors_during_fault": stats["transport_errors"],
        "unresolved_after_reconcile": unresolved,
        "distinct_episode_ids_for_keys": distinct_eps,
        "db_episode_rows_for_phase_marker": db_ep_cnt,
        "exactly_once_effect_verified": unresolved == 0 and distinct_eps == len(attempted) and db_ep_cnt == len(attempted),
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--report", default="benchmarks/chaos-local.json")
    parser.add_argument("--cleanup", action="store_true", help="remove chaos containers after test")
    args = parser.parse_args()

    repo = Path(__file__).resolve().parent.parent
    tmp_bin = repo / ".chaos_memtrace_bin"
    p = subprocess.run(["docker", "cp", "memtrace-dev:/work/target/release/memtrace", str(tmp_bin)], capture_output=True)
    if p.returncode != 0 or not tmp_bin.exists():
        run_cmd(["docker", "cp", "memtrace-dev:/work/target/debug/memtrace", str(tmp_bin)])

    report = {
        "suite": "MemTrace chaos ledger consistency test",
        "started_at": datetime.now(timezone.utc).isoformat(),
        "isolation": {"pg_container": PG_CONTAINER, "server_container": SRV_CONTAINER, "untouched_other_containers": True},
        "phases": [],
    }

    try:
        setup_stack(str(tmp_bin))
        st, sp = http_json("POST", "/v1/spaces", {"space_kind": "agent_experience"}, timeout=30)
        assert st in (200, 201), f"create space failed: {st} {sp}"
        space_id = sp["space_id"]
        report["space_id"] = space_id

        def fault_pg_crash():
            t0 = time.time()
            run_cmd(["docker", "kill", "-s", "SIGKILL", PG_CONTAINER], timeout=30)
            time.sleep(4.0)
            run_cmd(["docker", "start", PG_CONTAINER], timeout=60)
            # Wait postgres ready again.
            deadline = time.time() + 60
            while time.time() < deadline:
                p = subprocess.run(["docker", "exec", PG_CONTAINER, "pg_isready", "-U", "postgres", "-d", TENANT_DB], capture_output=True)
                if p.returncode == 0:
                    break
                time.sleep(0.5)
            return {"action": "docker kill -9 postgres + docker start", "outage_detected_seconds": round(time.time() - t0, 2)}

        def fault_server_kill():
            t0 = time.time()
            kill_loop = 'for p in /proc/[0-9]*; do if [ "$(cat $p/comm 2>/dev/null)" = "memtrace" ]; then kill -9 "${p#/proc/}" 2>/dev/null || true; fi; done'
            run_cmd(["docker", "exec", SRV_CONTAINER, "bash", "-c", kill_loop], check=False)
            time.sleep(2.5)
            start_server_exec()
            ok = wait_http_ok(60)
            return {"action": "SIGKILL memtrace via /proc + respawn serve", "recovered": ok, "recovery_seconds": round(time.time() - t0, 2)}

        report["phases"].append(run_phase(space_id, "pg_sigkill_restart", fault_pg_crash, duration_s=20))
        wait_http_ok(60)
        report["phases"].append(run_phase(space_id, "server_kill_and_restart", fault_server_kill, duration_s=16))

        dup_space_seq = int(psql_scalar(
            f"SELECT COUNT(*) - COUNT(DISTINCT space_seq) FROM space_commits WHERE space_id='{space_id}'"
        ) or "0")
        min_max = psql_scalar(
            f"SELECT COALESCE(MIN(space_seq),0)::text || ':' || COALESCE(MAX(space_seq),0)::text || ':' || COUNT(*)::text FROM space_commits WHERE space_id='{space_id}'"
        ).split(":")
        mn, mx, cnt = int(min_max[0]), int(min_max[1]), int(min_max[2])
        contiguous = mn >= 1 and (mx - mn + 1 == cnt)
        report["space_seq_check"] = {"min": mn, "max": mx, "count": cnt, "duplicates": dup_space_seq, "contiguous": contiguous and dup_space_seq == 0}
        report["overall_ok"] = all(p["exactly_once_effect_verified"] for p in report["phases"]) and report["space_seq_check"]["contiguous"]
        report["finished_at"] = datetime.now(timezone.utc).isoformat()

        out_path = Path(args.report)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(json.dumps(report, indent=2, ensure_ascii=False))
        if not report["overall_ok"]:
            raise SystemExit(2)
    finally:
        tmp_bin.unlink(missing_ok=True)
        if args.cleanup:
            for name in (SRV_CONTAINER, PG_CONTAINER):
                run_cmd(["docker", "rm", "-f", name], check=False)


if __name__ == "__main__":
    main()
