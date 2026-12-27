#!/usr/bin/env python3
"""End-to-end S3 (MinIO) base backup + continuous WAL archive + PITR verification for MemTrace.

Runs on the Docker host using Python + Docker CLI (list-argument subprocess calls, no shell quoting):
  - Starts a dedicated bridge network, a MinIO container, a source PG 18 container (memtrace/pg-cnpg:18)
    and a separate restore PG 18 container, plus a glibc-matched client container to run the freshly built
    `memtrace` binary (migrate/doctor).
  - Verifies WAL archiving to S3, runs barman-cloud-backup, inserts post-backup T2 rows and post-target T3 rows,
    then restores to an isolated container with recovery_target_time and verifies:
      * T1 and T2 rows survive, T3 rows are excluded (while still present on source),
      * instance is promoted (not in recovery) and archive_mode=off (never writes back to source archive),
      * `memtrace doctor` reports ok=true with all 17 checks passing on the restored database.

Scope boundary: single Docker host (local MinIO container, bridge network); does not measure multi-AZ
object store durability SLAs or cross-region disaster recovery network partitions.
"""
import argparse
import json
import subprocess
import time
from datetime import datetime, timezone
from pathlib import Path

BUCKET = "mt-pitr-bucket"
SERVER_NAME = "memtrace_src"
S3_URL = f"s3://{BUCKET}"
MINIO_ENDPOINT = "http://minio:9000"

SRC_CONTAINER = "memtrace-pitr-src"
DST_CONTAINER = "memtrace-pitr-restored"
MINIO_CONTAINER = "memtrace-pitr-minio"
CLIENT_CONTAINER = "memtrace-pitr-client"
NETWORK = "memtrace-pitr-net"

S3_COMMON = [
    "--cloud-provider", "aws-s3",
    "--endpoint-url", MINIO_ENDPOINT,
    "--addressing-style", "path",
]


def run(cmd, check=True, timeout=120, input_text=None):
    p = subprocess.run(
        cmd,
        input=input_text,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )
    if check and p.returncode != 0:
        raise RuntimeError(
            f"command failed (rc={p.returncode}): {' '.join(cmd)}\nSTDOUT:\n{p.stdout[-4000:]}\nSTDERR:\n{p.stderr[-4000:]}"
        )
    return p.stdout.strip()


def docker_exec(container, cmd, check=True, timeout=120, input_text=None):
    return run(["docker", "exec"] + (["-i"] if input_text is not None else []) + [container] + cmd,
               check=check, timeout=timeout, input_text=input_text)


def psql(container, sql, db="memtrace", check=True, timeout=60):
    out = run(
        ["docker", "exec", "-i", container, "psql", "-h", "/tmp", "-p", "5432", "-U", "postgres",
         "-d", db, "-v", "ON_ERROR_STOP=1", "-qAt"],
        check=check, timeout=timeout, input_text=sql,
    )
    lines = [ln for ln in out.splitlines() if ln.strip()]
    return lines[-1].strip() if lines else ""


def psql_scalar(container, sql, db="memtrace"):
    return psql(container, sql, db=db).strip()


def start_idle_container(name, image, env=None, volumes=None, entrypoint=("bash", "-c", "sleep infinity"), workdir=None):
    cmd = ["docker", "run", "-d", "--name", name, "--network", NETWORK]
    for k, v in (env or {}).items():
        cmd += ["-e", f"{k}={v}"]
    for v in (volumes or []):
        cmd += ["-v", v]
    if workdir:
        cmd += ["-w", workdir]
    cmd += ["--entrypoint", entrypoint[0], image] + list(entrypoint[1:])
    run(cmd, timeout=60)


def read_log_tail(container, path, n=60):
    return docker_exec(container, ["bash", "-c", f"tail -n {n} {path} 2>&1 || true"], check=False)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--minio-secret", default="PitrMinioSecret_9f8e7d6c5b4a")
    ap.add_argument("--s3-image", default="ghcr.io/rustfs/rustfs:1.1.0", help="S3-compatible object store image (default RustFS 1.1.0 on public GHCR; MinIO registries require login)")
    ap.add_argument("--report", default="benchmarks/pitr-s3-local.json")
    ap.add_argument("--target-volume", default="memtrace-target-cache")
    ap.add_argument("--client-image", default="memtrace/server:0.1.0")
    ap.add_argument("--binary-path", default="/target-cache/release/memtrace")
    ap.add_argument("--keep", action="store_true", help="Keep containers and network on exit for debugging")
    args = ap.parse_args()

    report = {
        "suite": "MemTrace S3 (MinIO) base backup + continuous WAL archive + PITR to target timestamp",
        "scope_boundary": (
            "Single Docker host (MinIO container on an isolated bridge network, PG 18 source and separate PG 18 restore containers). "
            "Verifies base backup, WAL archiving, point-in-time recovery excluding post-target commits, promotion, archive_mode=off "
            "isolation, and memtrace doctor 17/17 on restored data. Not a multi-AZ object store durability SLA or cross-region DR drill."
        ),
        "started_at": datetime.now(timezone.utc).isoformat(),
        "overall_ok": False,
    }

    env_pg = {
        "HOME": "/tmp",
        "AWS_ACCESS_KEY_ID": "minioadmin",
        "AWS_SECRET_ACCESS_KEY": args.minio_secret,
        "AWS_DEFAULT_REGION": "us-east-1",
        "AWS_EC2_METADATA_DISABLED": "true",
    }

    try:
        for c in (CLIENT_CONTAINER, DST_CONTAINER, SRC_CONTAINER, MINIO_CONTAINER):
            subprocess.run(["docker", "rm", "-f", "-v", c], capture_output=True, timeout=30)
        subprocess.run(["docker", "network", "rm", NETWORK], capture_output=True, timeout=30)
        run(["docker", "network", "create", NETWORK], timeout=30)
        is_minio_img = "minio" in args.s3_image and "rustfs" not in args.s3_image
        cmd_args = ["server", "/data"] if is_minio_img else []
        run([
            "docker", "run", "-d", "--name", MINIO_CONTAINER, "--network", NETWORK, "--network-alias", "minio",
            "-e", "MINIO_ROOT_USER=minioadmin", "-e", f"MINIO_ROOT_PASSWORD={args.minio_secret}",
            "-e", "RUSTFS_ACCESS_KEY=minioadmin", "-e", f"RUSTFS_SECRET_KEY={args.minio_secret}",
            "-e", "MINIO_BROWSER=off",
            args.s3_image, *cmd_args,
        ], timeout=60)
        start_idle_container(SRC_CONTAINER, "memtrace/pg-cnpg:18", env=env_pg)
        start_idle_container(DST_CONTAINER, "memtrace/pg-cnpg:18", env=env_pg)

        vol_spec = f"{args.target_volume}:/target-cache:ro"
        start_idle_container(
            CLIENT_CONTAINER,
            args.client_image,
            env={"HOME": "/tmp"},
            volumes=[vol_spec],
            entrypoint=("sleep", "infinity"),
            workdir="/tmp",
        )

        boto_wait = (
            "import boto3, time\n"
            "from botocore.config import Config\n"
            "s3 = boto3.client('s3', endpoint_url='http://minio:9000', aws_access_key_id='minioadmin', "
            f"aws_secret_access_key='{args.minio_secret}', region_name='us-east-1', "
            "config=Config(s3={'addressing_style': 'path'}, retries={'max_attempts': 3}, connect_timeout=5, read_timeout=30))\n"
            "for _ in range(60):\n"
            "    try:\n"
            "        s3.list_buckets()\n"
            f"        s3.create_bucket(Bucket='{BUCKET}')\n"
            "        print('bucket_ready')\n"
            "        break\n"
            "    except Exception:\n"
            "        time.sleep(1)\n"
            "else:\n"
            "    raise SystemExit('MinIO S3 endpoint not ready within 60s')\n"
        )
        docker_exec(SRC_CONTAINER, ["python3", "-c", boto_wait], timeout=90)

        docker_exec(SRC_CONTAINER, [
            "initdb", "-D", "/tmp/pgdata", "-U", "postgres", "--encoding=UTF8", "--data-checksums",
            "--auth-local=trust", "--auth-host=trust",
        ], timeout=120)

        archive_cmd = (
            f"/usr/local/bin/barman-cloud-wal-archive --cloud-provider aws-s3 --endpoint-url {MINIO_ENDPOINT} "
            f"--addressing-style path {S3_URL} {SERVER_NAME} %p"
        )
        conf_append = f"""
listen_addresses = '0.0.0.0'
port = 5432
unix_socket_directories = '/tmp'
shared_preload_libraries = 'pg_textsearch,pg_stat_statements'
wal_level = 'replica'
max_wal_senders = 10
max_replication_slots = 10
track_commit_timestamp = 'on'
archive_mode = 'on'
archive_timeout = '5s'
archive_command = '{archive_cmd}'
"""
        docker_exec(SRC_CONTAINER, ["bash", "-c", "cat >> /tmp/pgdata/postgresql.conf"], input_text=conf_append)
        docker_exec(SRC_CONTAINER, ["bash", "-c", "printf 'host all all 0.0.0.0/0 trust\\nhost all all ::/0 trust\\n' >> /tmp/pgdata/pg_hba.conf"])
        try:
            docker_exec(SRC_CONTAINER, ["pg_ctl", "-D", "/tmp/pgdata", "-l", "/tmp/pg.log", "-w", "-t", "60", "start"], timeout=90)
        except Exception as e:
            raise RuntimeError(f"source pg_ctl start failed: {e}\n{read_log_tail(SRC_CONTAINER, '/tmp/pg.log')}")

        server_version = psql_scalar(SRC_CONTAINER, "SHOW server_version", db="postgres")
        preloads = psql_scalar(SRC_CONTAINER, "SHOW shared_preload_libraries", db="postgres")
        report["postgres_server_version"] = server_version
        report["shared_preload_libraries"] = preloads
        assert "pg_textsearch" in preloads, f"pg_textsearch preloaded on source: {preloads}"

        memtrace_bin = args.binary_path
        bin_version = docker_exec(CLIENT_CONTAINER, [memtrace_bin, "--version"], timeout=30)
        report["memtrace_binary_version"] = bin_version

        src_url = f"postgres://postgres@{SRC_CONTAINER}:5432/memtrace"
        run([
            "docker", "exec", "-e", f"DATABASE_URL={src_url}", CLIENT_CONTAINER,
            memtrace_bin, "migrate",
        ], timeout=180)
        src_doctor_raw = run([
            "docker", "exec", "-e", f"DATABASE_URL={src_url}", CLIENT_CONTAINER,
            memtrace_bin, "doctor",
        ], timeout=120)
        src_doctor = json.loads(src_doctor_raw)
        src_checks = src_doctor.get("checks", [])
        report["source_doctor"] = {
            "ok": src_doctor.get("ok") is True,
            "checks_total": len(src_checks),
            "checks_passed": sum(1 for c in src_checks if c.get("ok")),
            "extensions": src_doctor.get("extensions", {}),
        }
        assert report["source_doctor"]["ok"] and len(src_checks) == 17, f"source doctor 17 checks must pass: {src_doctor}"

        psql(SRC_CONTAINER, "CREATE SCHEMA IF NOT EXISTS pitr_drill; CREATE TABLE IF NOT EXISTS pitr_drill.pitr_probe (id bigint PRIMARY KEY, tag text NOT NULL, created_at timestamptz NOT NULL DEFAULT clock_timestamp());")
        psql(SRC_CONTAINER, "INSERT INTO pitr_drill.pitr_probe (id, tag) VALUES (1, 'T1'), (2, 'T1');")
        psql_scalar(SRC_CONTAINER, "SELECT pg_switch_wal()", db="postgres")

        t_bk0 = time.monotonic()
        bk_out = run([
            "docker", "exec", SRC_CONTAINER, "/usr/local/bin/barman-cloud-backup",
        ] + S3_COMMON + [
            "--aws-region", "us-east-1", "-h", "/tmp", "-p", "5432", "-U", "postgres", "-d", "postgres",
            "--immediate-checkpoint", "-z", S3_URL, SERVER_NAME,
        ], timeout=600)
        report["base_backup_seconds"] = round(time.monotonic() - t_bk0, 3)
        report["base_backup_output_tail"] = bk_out.splitlines()[-5:]

        list_out = run([
            "docker", "exec", SRC_CONTAINER, "/usr/local/bin/barman-cloud-backup-list",
        ] + S3_COMMON + ["--format", "json", S3_URL, SERVER_NAME], timeout=120)
        listed = json.loads(list_out)
        items = listed if isinstance(listed, list) else (listed.get("backups_list") or listed.get("backups") or [])
        assert items, f"backup list not empty: {list_out}"
        backup_ids = [x["backup_id"] if isinstance(x, dict) and "backup_id" in x else str(x).split()[0] for x in items]
        backup_id = sorted(backup_ids)[-1]
        report["backup_id"] = backup_id

        psql(SRC_CONTAINER, "INSERT INTO pitr_drill.pitr_probe (id, tag) VALUES (3, 'T2'), (4, 'T2');")
        psql_scalar(SRC_CONTAINER, "SELECT pg_switch_wal()", db="postgres")
        time.sleep(1.5)

        t_target = psql_scalar(
            SRC_CONTAINER,
            "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US') || '+00:00'",
            db="postgres",
        )
        report["target_time_utc"] = t_target
        time.sleep(1.5)

        psql(SRC_CONTAINER, "INSERT INTO pitr_drill.pitr_probe (id, tag) VALUES (5, 'T3_post_target'), (6, 'T3_post_target');")
        seg_before_switch = psql_scalar(SRC_CONTAINER, "SELECT pg_walfile_name(pg_current_wal_lsn())", db="postgres")
        psql_scalar(SRC_CONTAINER, "SELECT pg_switch_wal()", db="postgres")

        src_counts_before = json.loads(psql_scalar(
            SRC_CONTAINER,
            "SELECT json_build_object('t1', COUNT(*) FILTER (WHERE tag='T1'), 't2', COUNT(*) FILTER (WHERE tag='T2'), 't3', COUNT(*) FILTER (WHERE tag='T3_post_target'))::text FROM pitr_drill.pitr_probe",
        ))
        assert src_counts_before == {"t1": 2, "t2": 2, "t3": 2}, f"source pre-PITR counts: {src_counts_before}"

        t_arch0 = time.monotonic()
        arch_ok = False
        last_arch = ""
        while time.monotonic() - t_arch0 < 120:
            row = psql_scalar(
                SRC_CONTAINER,
                "SELECT archived_count || '|' || failed_count || '|' || COALESCE(last_archived_wal, '') FROM pg_stat_archiver",
                db="postgres",
            )
            parts = row.split("|")
            if len(parts) == 3 and int(parts[1]) == 0 and parts[2] >= seg_before_switch:
                last_arch = parts[2]
                arch_ok = True
                break
            time.sleep(2.0)
        report["wal_archive_wait_seconds"] = round(time.monotonic() - t_arch0, 3)
        report["last_archived_wal_before_restore"] = last_arch
        assert arch_ok, f"WAL archiving to MinIO did not catch up to {seg_before_switch} with failed_count=0 (last={row})"
        time.sleep(2.0)

        t_rto0 = time.monotonic()
        t_dl0 = time.monotonic()
        try:
            run([
                "docker", "exec", DST_CONTAINER, "/usr/local/bin/barman-cloud-restore",
            ] + S3_COMMON + [
                "--aws-region", "us-east-1", S3_URL, SERVER_NAME, backup_id, "/tmp/restored_pg",
            ], timeout=600)
        except Exception as e:
            raise RuntimeError(f"barman-cloud-restore failed: {e}")
        report["restore_download_seconds"] = round(time.monotonic() - t_dl0, 3)

        wal_restore_cmd = (
            f"/usr/local/bin/barman-cloud-wal-restore --cloud-provider aws-s3 --endpoint-url {MINIO_ENDPOINT} "
            f"--addressing-style path --spool-dir /tmp/wal_spool {S3_URL} {SERVER_NAME} %f %p"
        )
        auto_conf = f"""
listen_addresses = '0.0.0.0'
port = 5432
unix_socket_directories = '/tmp'
shared_preload_libraries = 'pg_textsearch,pg_stat_statements'
archive_mode = 'off'
restore_command = '{wal_restore_cmd}'
recovery_target_time = '{t_target}'
recovery_target_action = 'promote'
"""
        docker_exec(DST_CONTAINER, ["bash", "-c", "mkdir -p /tmp/wal_spool && rm -f /tmp/restored_pg/standby.signal && touch /tmp/restored_pg/recovery.signal"])
        docker_exec(DST_CONTAINER, ["bash", "-c", "cat >> /tmp/restored_pg/postgresql.auto.conf"], input_text=auto_conf)

        t_replay0 = time.monotonic()
        try:
            docker_exec(DST_CONTAINER, ["pg_ctl", "-D", "/tmp/restored_pg", "-l", "/tmp/pg_restored.log", "-w", "-t", "120", "start"], timeout=150)
        except Exception as e:
            raise RuntimeError(f"restored pg_ctl start failed: {e}\n{read_log_tail(DST_CONTAINER, '/tmp/pg_restored.log')}")

        promoted = False
        last_probe_err = ""
        while time.monotonic() - t_replay0 < 150:
            try:
                p = subprocess.run(
                    [
                        "docker", "exec", DST_CONTAINER, "psql", "-h", "/tmp", "-U", "postgres", "-d", "memtrace",
                        "-tAc", "SELECT NOT pg_is_in_recovery(), (SELECT COUNT(*) FROM pitr_drill.pitr_probe) >= 0",
                    ],
                    capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=10,
                )
                if p.returncode == 0 and "t|t" in p.stdout:
                    promoted = True
                    break
                last_probe_err = p.stderr.strip()
            except Exception as e:
                last_probe_err = str(e)
            time.sleep(1.0)

        report["recovery_replay_to_promote_seconds"] = round(time.monotonic() - t_replay0, 3)
        report["pitr_rto_seconds"] = round(time.monotonic() - t_rto0, 3)
        if not promoted:
            raise RuntimeError(f"restored instance did not promote within 150s: {last_probe_err}\n{read_log_tail(DST_CONTAINER, '/tmp/pg_restored.log')}")

        dst_counts = json.loads(psql_scalar(
            DST_CONTAINER,
            "SELECT json_build_object('t1', COUNT(*) FILTER (WHERE tag='T1'), 't2', COUNT(*) FILTER (WHERE tag='T2'), 't3', COUNT(*) FILTER (WHERE tag='T3_post_target'))::text FROM pitr_drill.pitr_probe",
        ))
        src_t3_still_present = int(psql_scalar(SRC_CONTAINER, "SELECT COUNT(*) FROM pitr_drill.pitr_probe WHERE tag='T3_post_target'"))
        restored_in_recovery = psql_scalar(DST_CONTAINER, "SELECT pg_is_in_recovery()") == "t"
        restored_archive_mode = psql_scalar(DST_CONTAINER, "SHOW archive_mode", db="postgres")
        restored_checksums = psql_scalar(DST_CONTAINER, "SHOW data_checksums", db="postgres")

        dst_url = f"postgres://postgres@{DST_CONTAINER}:5432/memtrace"
        t_doc0 = time.monotonic()
        dst_doctor_proc = subprocess.run(
            ["docker", "exec", "-e", f"DATABASE_URL={dst_url}", CLIENT_CONTAINER, memtrace_bin, "doctor"],
            capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=120,
        )
        report["post_restore_doctor_seconds"] = round(time.monotonic() - t_doc0, 3)
        dst_doctor = json.loads(dst_doctor_proc.stdout) if dst_doctor_proc.stdout.strip().startswith("{") else {}
        dst_checks = dst_doctor.get("checks", [])
        report["restored_doctor"] = {
            "exit_code": dst_doctor_proc.returncode,
            "ok": dst_doctor.get("ok") is True and dst_doctor_proc.returncode == 0,
            "checks_total": len(dst_checks),
            "checks_passed": sum(1 for c in dst_checks if c.get("ok")),
            "failed_checks": [c.get("name") for c in dst_checks if not c.get("ok")],
            "extensions": dst_doctor.get("extensions", {}),
        }
        if not report["restored_doctor"]["ok"]:
            report["restored_doctor"]["stderr_tail"] = dst_doctor_proc.stderr[-2000:]
            report["restored_doctor"]["stdout_tail"] = dst_doctor_proc.stdout[-2000:]

        s3_stats_py = (
            "import boto3, json\n"
            "from botocore.config import Config\n"
            "cfg = Config(s3={'addressing_style': 'path'}, retries={'max_attempts': 3}, connect_timeout=5, read_timeout=30)\n"
            "s3 = boto3.resource('s3', endpoint_url='http://minio:9000', aws_access_key_id='minioadmin', "
            f"aws_secret_access_key='{args.minio_secret}', region_name='us-east-1', config=cfg).Bucket('{BUCKET}')\n"
            "objs = list(s3.objects.all())\n"
            "wals = [o for o in objs if '/wals/' in o.key]\n"
            "base = [o for o in objs if '/base/' in o.key]\n"
            "print(json.dumps({'s3_objects_total': len(objs), 's3_wal_objects': len(wals), 's3_base_backup_objects': len(base), 's3_total_bytes': sum(o.size for o in objs)}))\n"
        )
        s3_stats = json.loads(docker_exec(SRC_CONTAINER, ["python3", "-c", s3_stats_py]).splitlines()[-1])

        report.update({
            "restored_rows": dst_counts,
            "source_t3_rows_after_restore": src_t3_still_present,
            "restored_is_in_recovery": restored_in_recovery,
            "restored_archive_mode": restored_archive_mode,
            "restored_data_checksums": restored_checksums,
            "s3_stats": s3_stats,
            "finished_at": datetime.now(timezone.utc).isoformat(),
        })
        report["overall_ok"] = bool(
            src_counts_before == {"t1": 2, "t2": 2, "t3": 2}
            and dst_counts == {"t1": 2, "t2": 2, "t3": 0}
            and src_t3_still_present == 2
            and not restored_in_recovery
            and restored_archive_mode == "off"
            and report["source_doctor"]["ok"]
            and report["restored_doctor"]["ok"]
            and report["restored_doctor"]["checks_total"] == 17
            and s3_stats["s3_wal_objects"] >= 1
        )
        Path(args.report).parent.mkdir(parents=True, exist_ok=True)
        Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(json.dumps(report, indent=2, ensure_ascii=False))
        if not report["overall_ok"]:
            raise SystemExit(2)
    except Exception as e:
        report["error"] = str(e)
        report["finished_at"] = datetime.now(timezone.utc).isoformat()
        Path(args.report).parent.mkdir(parents=True, exist_ok=True)
        Path(args.report).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        raise
    finally:
        if not args.keep:
            for c in (CLIENT_CONTAINER, DST_CONTAINER, SRC_CONTAINER, MINIO_CONTAINER):
                subprocess.run(["docker", "rm", "-f", "-v", c], capture_output=True, timeout=30)
            subprocess.run(["docker", "network", "rm", NETWORK], capture_output=True, timeout=30)


if __name__ == "__main__":
    main()
