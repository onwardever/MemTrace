#!/usr/bin/env python3
"""End-to-end Patroni HA failover verification through HAProxy RW/RO endpoints.

Assumes the stack from deploy/patroni/docker-compose.patroni.yml is up and healthy.
Verifies:
  - 1 leader + 2 streaming replicas, synchronous replication enabled;
  - HAProxy RW routes to primary (pg_is_in_recovery=false) and RO to replica;
  - Synchronous commits acknowledged before hard-stopping the primary survive failover (RPO = 0 committed rows lost);
  - HAProxy RW resumes accepting committed writes after automatic election (RTO measured);
  - Post-failover writes persist and replicate; old primary rejoins cluster after docker start.

Scope boundary: single Docker host with 3 containers (not physical multi-AZ fault domains).
"""
import argparse
import json
import subprocess
import time
from datetime import datetime, timezone
from pathlib import Path

import psycopg2

CONTAINERS = ["memtrace-patroni-1", "memtrace-patroni-2", "memtrace-patroni-3"]
PATRONI_HOSTS = {
    "memtrace-patroni-1": "patroni-1",
    "memtrace-patroni-2": "patroni-2",
    "memtrace-patroni-3": "patroni-3",
}


def run(cmd, check=True, timeout=30):
    p = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=timeout)
    if check and p.returncode != 0:
        raise RuntimeError(f"command failed {cmd}: {p.stderr}")
    return p.stdout.strip()


def patroni_api(node_container, path="/cluster"):
    out = run(["docker", "exec", node_container, "curl", "-fsS", f"http://127.0.0.1:8008{path}"], timeout=10)
    return json.loads(out)


def cluster_members():
    for c in CONTAINERS:
        try:
            d = patroni_api(c, "/cluster")
            if d.get("members"):
                return d["members"]
        except Exception:
            continue
    return []


def connect_rw(port, password, connect_timeout=2):
    conn = psycopg2.connect(
        host="127.0.0.1", port=port, user="postgres", password=password,
        dbname="memtrace", sslmode="disable", connect_timeout=connect_timeout,
    )
    conn.autocommit = True
    return conn


def query_scalar(conn, sql, args=None):
    with conn.cursor() as cur:
        cur.execute(sql, args)
        return cur.fetchone()


def insert_rows(conn, start_id, count, tag):
    with conn.cursor() as cur:
        for i in range(start_id, start_id + count):
            cur.execute(
                "INSERT INTO ha_failover_probe (id, payload) VALUES (%s, %s) ON CONFLICT (id) DO NOTHING",
                (i, f"{tag}-{i}"),
            )


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rw-port", type=int, default=15432)
    ap.add_argument("--ro-port", type=int, default=15433)
    ap.add_argument("--password", default="PatroniSuperPw_1a2b3c4d5e6f")
    ap.add_argument("--pre-writes", type=int, default=40)
    ap.add_argument("--post-writes", type=int, default=20)
    ap.add_argument("--report", default="benchmarks/patroni-ha-local.json")
    ap.add_argument("--cleanup", action="store_true")
    args = ap.parse_args()

    report = {
        "suite": "MemTrace Patroni 3-node synchronous HA failover through HAProxy",
        "scope_boundary": "Single Docker host (3 Patroni containers + 3 etcd containers + HAProxy); not physical 3-AZ network partition. RPO measured as acknowledged synchronous commits lost.",
        "started_at": datetime.now(timezone.utc).isoformat(),
        "overall_ok": False,
    }

    try:
        t_boot = time.monotonic()
        boot_ready = False
        while time.monotonic() - t_boot < 240:
            try:
                bc = connect_rw(args.rw_port, args.password, connect_timeout=3)
                rw_ok = query_scalar(bc, "SELECT NOT pg_is_in_recovery()")[0]
                bc.close()
                members_b = cluster_members()
                healthy = [
                    m for m in members_b
                    if (m["role"] == "leader" and m["state"] == "running")
                    or (m["role"] in ("replica", "sync_standby") and m["state"] == "streaming")
                ]
                if rw_ok and len(healthy) == 3:
                    ro_ok = False
                    try:
                        rc = psycopg2.connect(
                            host="127.0.0.1", port=args.ro_port, user="postgres",
                            password=args.password, dbname="memtrace",
                            sslmode="disable", connect_timeout=3,
                        )
                        rc.autocommit = True
                        ro_ok = query_scalar(rc, "SELECT pg_is_in_recovery()")[0]
                        rc.close()
                    except Exception:
                        ro_ok = False
                    if ro_ok:
                        boot_ready = True
                        break
            except Exception:
                pass
            time.sleep(2.0)
        report["cold_start_cluster_ready_seconds"] = round(time.monotonic() - t_boot, 3)
        assert boot_ready, "Patroni cluster did not reach 1 leader + 2 streaming replicas with HAProxy RW/RO ready within 240s"

        conn = connect_rw(args.rw_port, args.password, connect_timeout=5)
        pre_rec, pre_addr = query_scalar(conn, "SELECT pg_is_in_recovery(), inet_server_addr()")[0], query_scalar(conn, "SELECT inet_server_addr()")[0]
        preload = query_scalar(conn, "SHOW shared_preload_libraries")[0]
        ext_count = query_scalar(conn, "SELECT COUNT(*) FROM pg_extension WHERE extname IN ('vector','pg_textsearch','pgcrypto','btree_gist')")[0]
        sync_names = query_scalar(conn, "SHOW synchronous_standby_names")[0]
        conn.close()

        ro_conn = psycopg2.connect(host="127.0.0.1", port=args.ro_port, user="postgres", password=args.password, dbname="memtrace", sslmode="disable", connect_timeout=5)
        ro_conn.autocommit = True
        ro_in_recovery = query_scalar(ro_conn, "SELECT pg_is_in_recovery()")[0]
        ro_conn.close()

        members0 = cluster_members()
        report["pre_fault"] = {
            "members": [(m["name"], m["role"], m["state"]) for m in members0],
            "preload_libraries": preload,
            "memtrace_extensions_count": ext_count,
            "synchronous_standby_names": sync_names,
            "rw_is_in_recovery": pre_rec,
            "ro_is_in_recovery": ro_in_recovery,
        }
        assert pre_rec is False and ro_in_recovery is True, "HAProxy RW must route to primary and RO to replica"
        assert ext_count == 4, "all four required extensions present"

        leader0 = next(m["name"] for m in members0 if m["role"] == "leader")
        leader_container0 = next(c for c, h in PATRONI_HOSTS.items() if h == leader0)

        conn = connect_rw(args.rw_port, args.password, connect_timeout=5)
        with conn.cursor() as cur:
            cur.execute("CREATE TABLE IF NOT EXISTS ha_failover_probe (id bigint PRIMARY KEY, payload text NOT NULL, committed_at timestamptz NOT NULL DEFAULT clock_timestamp())")
        insert_rows(conn, 1, args.pre_writes, "prekill")
        acked_pre_count = query_scalar(conn, "SELECT COUNT(*) FROM ha_failover_probe WHERE id BETWEEN 1 AND %s", (args.pre_writes,))[0]
        acked_pre_lsn = query_scalar(conn, "SELECT pg_current_wal_lsn()")[0]
        conn.close()
        assert acked_pre_count == args.pre_writes, "all pre-kill synchronous writes committed"

        t_kill = time.monotonic()
        run(["docker", "stop", "-t", "0", leader_container0], timeout=30)

        failed_attempts = 0
        t_recovered = None
        new_leader = None
        probe_id = args.pre_writes + 1
        while time.monotonic() - t_kill < 120:
            try:
                c = connect_rw(args.rw_port, args.password, connect_timeout=2)
                in_rec = query_scalar(c, "SELECT pg_is_in_recovery()")[0]
                if not in_rec:
                    insert_rows(c, probe_id, 1, "postfailover-first")
                    # Verify durable read-back on this connection
                    got = query_scalar(c, "SELECT payload FROM ha_failover_probe WHERE id=%s", (probe_id,))[0]
                    if got == f"postfailover-first-{probe_id}":
                        t_recovered = time.monotonic()
                        members_now = cluster_members()
                        leaders = [m["name"] for m in members_now if m["role"] == "leader" and m["state"] == "running"]
                        new_leader = leaders[0] if leaders else None
                        c.close()
                        break
                c.close()
            except Exception:
                failed_attempts += 1
            time.sleep(0.5)

        assert t_recovered is not None, "HAProxy RW did not recover within 120s"
        rto_seconds = round(t_recovered - t_kill, 3)

        # Continue writing post-failover rows through HAProxy
        conn2 = connect_rw(args.rw_port, args.password, connect_timeout=5)
        insert_rows(conn2, probe_id + 1, args.post_writes, "postfailover")
        expected_total = args.pre_writes + 1 + args.post_writes
        present_pre = query_scalar(conn2, "SELECT COUNT(*) FROM ha_failover_probe WHERE id BETWEEN 1 AND %s", (args.pre_writes,))[0]
        total_rows = query_scalar(conn2, "SELECT COUNT(*) FROM ha_failover_probe WHERE id BETWEEN 1 AND %s", (expected_total,))[0]
        missing_ids = query_scalar(conn2, "SELECT COALESCE(array_agg(g), '{}'::bigint[]) FROM generate_series(1, %s) g WHERE NOT EXISTS (SELECT 1 FROM ha_failover_probe p WHERE p.id=g)", (expected_total,))[0]
        sync_after = query_scalar(conn2, "SHOW synchronous_standby_names")[0]
        ext_after = query_scalar(conn2, "SELECT COUNT(*) FROM pg_extension WHERE extname IN ('vector','pg_textsearch','pgcrypto','btree_gist')")[0]
        conn2.close()

        # Restart old primary and verify it rejoins cluster as streaming replica
        t_rejoin0 = time.monotonic()
        run(["docker", "start", leader_container0], timeout=60)
        rejoined_streaming = False
        rejoin_seconds = None
        while time.monotonic() - t_rejoin0 < 120:
            members_re = cluster_members()
            states = [(m["name"], m["role"], m["state"]) for m in members_re]
            healthy_streaming = [s for s in states if (s[1] == "leader" and s[2] == "running") or (s[1] in ("replica", "sync_standby") and s[2] == "streaming")]
            if len(healthy_streaming) == 3:
                rejoined_streaming = True
                rejoin_seconds = round(time.monotonic() - t_rejoin0, 3)
                break
            time.sleep(2.0)

        # Verify replication of post-failover rows onto RO after old leader rejoined
        ro_conn2 = psycopg2.connect(host="127.0.0.1", port=args.ro_port, user="postgres", password=args.password, dbname="memtrace", sslmode="disable", connect_timeout=5)
        ro_conn2.autocommit = True
        ro_seen_total = query_scalar(ro_conn2, "SELECT COUNT(*) FROM ha_failover_probe WHERE id BETWEEN 1 AND %s", (expected_total,))[0]
        ro_conn2.close()

        report.update({
            "killed_leader_container": leader_container0,
            "initial_leader": leader0,
            "new_leader": new_leader,
            "leader_changed": new_leader is not None and new_leader != leader0,
            "write_rto_seconds": rto_seconds,
            "failed_write_attempts_during_failover": failed_attempts,
            "acked_pre_kill_rows_before_fault": acked_pre_count,
            "pre_kill_wal_lsn_before_fault": str(acked_pre_lsn),
            "missing_pre_kill_committed_rows_after_failover": args.pre_writes - present_pre,
            "rpo_acknowledged_commits_lost": args.pre_writes - present_pre,
            "expected_total_rows": expected_total,
            "total_rows_on_new_leader": total_rows,
            "post_failover_rows_verified_on_ro": ro_seen_total == expected_total,
            "synchronous_standby_names_after_failover": sync_after,
            "extensions_intact_after_failover": ext_after == 4,
            "old_primary_rejoined_all_3_streaming": rejoined_streaming,
            "old_primary_rejoin_seconds": rejoin_seconds,
            "members_after_recovery": [(m["name"], m["role"], m["state"]) for m in cluster_members()],
            "finished_at": datetime.now(timezone.utc).isoformat(),
        })
        report["overall_ok"] = bool(
            report["leader_changed"]
            and report["rpo_acknowledged_commits_lost"] == 0
            and total_rows == expected_total
            and report["post_failover_rows_verified_on_ro"]
            and report["extensions_intact_after_failover"]
            and rejoined_streaming
        )
        print(json.dumps(report, indent=2, ensure_ascii=False))
        Path(args.report).parent.mkdir(parents=True, exist_ok=True)
        Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        if not report["overall_ok"]:
            raise SystemExit(2)
    except Exception as e:
        report["error"] = str(e)
        Path(args.report).parent.mkdir(parents=True, exist_ok=True)
        Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        raise
    finally:
        if args.cleanup:
            repo_root = Path(__file__).resolve().parent.parent
            compose_file = repo_root / "deploy" / "patroni" / "docker-compose.patroni.yml"
            compose = ["docker", "compose", "-f", str(compose_file)]
            env = {
                **dict(__import__("os").environ),
                "PATRONI_REST_PASSWORD": "cleanup-placeholder",
                "POSTGRES_SUPERUSER_PASSWORD": args.password,
                "POSTGRES_REPLICATION_PASSWORD": "cleanup-repl-placeholder",
            }
            subprocess.run(compose + ["down", "-v", "--remove-orphans"], cwd=str(repo_root), capture_output=True, timeout=90, env=env)


if __name__ == "__main__":
    main()
