#!/usr/bin/env python3
"""CloudNativePG 3-instance cross-zone failover drill for MemTrace (isolated Kind cluster by default).

Safety contract:
- Uses a throwaway kubeconfig inside a fresh temp directory and passes --kubeconfig explicitly to every
  kind/kubectl invocation; never writes or switches the user's ~/.kube/config.
- Refuses to run if Docker already has a container named `<cluster-name>-control-plane` (never touches an
  existing cluster such as toolradar).
- Deletes ONLY the Kind cluster created by this run in `finally` (unless `--keep-cluster` is given).
- Result report explicitly records `is_physical_3az=false` and `simulated_zones_on_single_docker_host=true`:
  zone labels on one Docker host simulate AZ placement and failover logic, not physical power/network isolation.

Requires on PATH (or via flags): kind, kubectl, docker, python (with PyYAML + repo sdk/python), and preloaded
local images for CNPG operator, operand (`memtrace/pg-cnpg:18`) and MemTrace server.
"""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import secrets as pysecrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

import yaml

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT / "sdk" / "python"))

NS = "memtrace-ha-verify"
PG_CLUSTER = "memtrace-meta"


def run_cmd(cmd, *, check=True, timeout=120, env=None):
    p = subprocess.run(
        [str(c) for c in cmd],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        env=env,
    )
    if check and p.returncode != 0:
        raise RuntimeError(
            f"command failed ({p.returncode}): {' '.join(str(c) for c in cmd)}\n"
            f"stdout:\n{(p.stdout or '')[-1500:]}\nstderr:\n{(p.stderr or '')[-2000:]}"
        )
    return p


class Drill:
    def __init__(self, args):
        self.args = args
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="mt-cnpg-ha-"))
        self.kc = str(self.tmp / "kubeconfig")
        self.env = dict(os.environ)
        self.env["KUBECONFIG"] = self.kc
        self.created = False

    def kubectl(self, *args, check=True, timeout=120):
        return run_cmd([self.args.kubectl_bin, "--kubeconfig", self.kc, *args], check=check, timeout=timeout, env=self.env)

    def kubectl_json(self, *args):
        return json.loads(self.kubectl(*args, "-o", "json").stdout)

    def docker(self, *args, check=True, timeout=180):
        return run_cmd(["docker", *args], check=check, timeout=timeout)

    def load_image_ctr(self, image: str):
        for node in (f"{self.args.cluster_name}-control-plane", f"{self.args.cluster_name}-worker", f"{self.args.cluster_name}-worker2"):
            saved = subprocess.Popen(["docker", "save", "--platform", "linux/amd64", image], stdout=subprocess.PIPE)
            imp = subprocess.run(
                ["docker", "exec", "-i", node, "ctr", "-n", "k8s.io", "images", "import", "--platform", "linux/amd64", "-"],
                stdin=saved.stdout,
                capture_output=True,
                timeout=300,
            )
            saved.stdout.close()
            rc_save = saved.wait(timeout=120)
            if rc_save != 0 or imp.returncode != 0:
                raise RuntimeError(f"image import failed on {node} for {image}: {imp.stderr.decode('utf-8', 'replace')[-800:]}")

    def create_kind(self):
        probe = self.docker("container", "inspect", f"{self.args.cluster_name}-control-plane", check=False)
        if probe.returncode == 0:
            raise RuntimeError(f"refusing to use existing Docker container {self.args.cluster_name}-control-plane")
        kcfg = self.tmp / "kind-config.yaml"
        kcfg.write_text(
            "kind: Cluster\n"
            "apiVersion: kind.x-k8s.io/v1alpha4\n"
            "networking:\n  kubeProxyMode: iptables\n"
            "nodes:\n"
            "  - role: control-plane\n    labels:\n      topology.kubernetes.io/zone: az-a\n"
            "  - role: worker\n    labels:\n      topology.kubernetes.io/zone: az-b\n"
            "  - role: worker\n    labels:\n      topology.kubernetes.io/zone: az-c\n",
            encoding="utf-8",
        )
        run_cmd(
            [self.args.kind_bin, "create", "cluster", "--name", self.args.cluster_name, "--image", self.args.node_image,
             "--config", str(kcfg), "--kubeconfig", self.kc, "--wait", "120s"],
            env=self.env, timeout=360,
        )
        self.created = True
        self.kubectl("wait", "--for=condition=Ready", "nodes", "--all", "--timeout=120s")

    def load_and_install_operator(self):
        manifest = pathlib.Path(self.args.cnpg_manifest) if self.args.cnpg_manifest else self.tmp / "cnpg.yaml"
        if not manifest.is_file():
            run_cmd(["curl", "-sSfL", "--retry", "5", "--retry-all-errors", "-o", str(manifest), self.args.cnpg_url], timeout=180)
        docs = [d for d in yaml.safe_load_all(manifest.read_text(encoding="utf-8")) if d]
        op_image = None
        for d in docs:
            if d.get("kind") == "Deployment" and d["metadata"]["name"] == "cnpg-controller-manager":
                op_image = d["spec"]["template"]["spec"]["containers"][0]["image"]
        images = [self.args.operand_image, self.args.server_image] + ([op_image] if op_image else [])
        for img in images:
            self.load_image_ctr(img)
        self.kubectl("apply", "--server-side", "--force-conflicts", "-f", str(manifest), timeout=300)
        if op_image:
            self.kubectl(
                "-n", "cnpg-system", "patch", "deployment", "cnpg-controller-manager", "--type=json",
                "-p", json.dumps([{"op": "replace", "path": "/spec/template/spec/containers/0/imagePullPolicy", "value": "IfNotPresent"}]),
            )
        self.kubectl("-n", "cnpg-system", "rollout", "status", "deployment/cnpg-controller-manager", "--timeout=180s")

    def server_dry_run(self) -> dict:
        p = self.kubectl("apply", "--dry-run=server", "-k", str(REPO_ROOT / "deploy/cnpg"))
        lines = [ln for ln in p.stdout.splitlines() if "(server dry run)" in ln]
        rendered = yaml.safe_load_all(
            subprocess.run(
                [self.args.kubectl_bin, "--kubeconfig", self.kc, "kustomize", str(REPO_ROOT / "deploy/cnpg")],
                capture_output=True, text=True, encoding="utf-8", check=True,
            ).stdout
        )
        rendered_docs = [d for d in rendered if d]
        kinds = {}
        for d in rendered_docs:
            kinds[d["kind"]] = kinds.get(d["kind"], 0) + 1
        assert len(lines) == len(rendered_docs) == 20, f"expected 20 resources in server dry-run, got lines={len(lines)} docs={len(rendered_docs)}"
        return {"rc": 0, "resources_validated": len(lines), "kinds": kinds}

    def apply_test_cluster(self):
        super_pw, owner_pw, svc_pw, api_token = (pysecrets.token_hex(24) for _ in range(4))
        meta_docs = [d for d in yaml.safe_load_all((REPO_ROOT / "deploy/cnpg/meta-cluster.yaml").read_text(encoding="utf-8")) if d]
        cluster = next(d for d in meta_docs if d["kind"] == "Cluster")
        pdb = next(d for d in meta_docs if d["kind"] == "PodDisruptionBudget")
        cluster["metadata"]["namespace"] = NS
        pdb["metadata"]["namespace"] = NS
        cluster["spec"]["storage"]["size"] = "1Gi"
        cluster["spec"]["resources"] = {"requests": {"cpu": "50m", "memory": "128Mi"}, "limits": {"memory": "384Mi"}}
        cluster["spec"]["postgresql"]["parameters"]["shared_buffers"] = "32MB"
        cluster["spec"]["postgresql"]["parameters"]["max_connections"] = "120"
        cluster["spec"]["postgresql"]["parameters"]["synchronous_commit"] = "on"
        cluster["spec"]["affinity"]["podAntiAffinityType"] = "required"
        cluster["spec"]["affinity"]["tolerations"] = [
            {"key": "node-role.kubernetes.io/control-plane", "operator": "Exists", "effect": "NoSchedule"}
        ]

        secret_specs = [
            ("memtrace-superuser", {"username": "postgres", "password": super_pw}),
            ("memtrace-owner-secret", {"username": "memtrace_owner", "password": owner_pw}),
            ("memtrace-service-db", {"username": "memtrace_service", "password": svc_pw}),
            ("memtrace-api", {"bearer-token": api_token}),
        ]
        secret_docs = [
            {"apiVersion": "v1", "kind": "Secret", "metadata": {"name": n, "namespace": NS}, "stringData": s}
            for n, s in secret_specs
        ]
        ns_doc = {"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": NS}}
        f = self.tmp / "cluster.yaml"
        f.write_text(yaml.safe_dump_all([ns_doc, *secret_docs, cluster, pdb], explicit_start=True, sort_keys=False), encoding="utf-8")
        self.kubectl("apply", "-f", str(f))

        t0 = time.time()
        while time.time() - t0 < 300:
            cl = self.kubectl_json("get", "-n", NS, "cluster", PG_CLUSTER)
            conds = cl.get("status", {}).get("conditions", [])
            ready = next((c.get("status") for c in conds if c.get("type") == "Ready"), None)
            if ready == "True" and cl.get("status", {}).get("readyInstances") == 3:
                break
            time.sleep(5)
        else:
            raise TimeoutError("CNPG cluster did not reach 3 Ready instances")

        pods = self.kubectl_json("get", "-n", NS, "pods", "-l", f"cnpg.io/cluster={PG_CLUSTER}")["items"]
        zones = set()
        for p in pods:
            _, z = self.node_zone_of_pod(p["metadata"]["name"])
            zones.add(z)
        assert len(zones) == 3, f"expected PG instances on 3 distinct zones, got {zones}"

        # Seed group 1 local mapping only in single-cluster drill DB (full 5-shard seed requires all 5 Clusters).
        seed_sql_local = (
            "INSERT INTO shard_groups (group_id, rw_host, rw_port, ro_host, ro_port, az, state, database_name, app_database_url) "
            "VALUES (1, 'memtrace-meta-rw', 5432, 'memtrace-meta-ro', 5432, 'az-meta', 'active', 'memtrace_meta', NULL) "
            "ON CONFLICT (group_id) DO NOTHING;\n"
            "INSERT INTO shard_map (tenant_id, placement_shard_group, shard_group_id, write_epoch, state) "
            "VALUES ('00000000-0000-0000-0000-000000000001', 0, 1, 1, 'active') ON CONFLICT (tenant_id, placement_shard_group) DO NOTHING;\n"
        )
        boot = yaml.safe_load((REPO_ROOT / "deploy/cnpg/bootstrap-job.yaml").read_text(encoding="utf-8"))
        boot_sh = boot["spec"]["template"]["spec"]["containers"][0]["args"][0].replace("$$", "$")
        role_lines = []
        for ln in boot_sh.split("<<'ROLESQL'")[1].splitlines()[1:]:
            if ln.strip() == "ROLESQL":
                break
            role_lines.append(ln)
        role_block = "\n".join(role_lines)

        self._run_job_once(
            "ha-migrate",
            self.args.server_image,
            ["/bin/sh", "-ec"],
            "\n".join([
                "for i in $(seq 1 60); do",
                '  if /usr/local/bin/memtrace migrate --database-url "postgresql://postgres:$POSTGRES_PASSWORD@memtrace-meta-rw:5432/memtrace_meta" >/tmp/mig.log 2>&1; then',
                "    cat /tmp/mig.log",
                "    exit 0",
                "  fi",
                "  sleep 5",
                "done",
                "cat /tmp/mig.log >&2",
                "exit 1",
            ]),
            [{"name": "POSTGRES_PASSWORD", "valueFrom": {"secretKeyRef": {"name": "memtrace-superuser", "key": "password"}}}],
            uid=10001, gid=10001,
        )
        seed_sh = "\n".join([
            'psql -h memtrace-meta-rw -U postgres -d memtrace_meta -v ON_ERROR_STOP=1 -v svc_pw="$SERVICE_DB_PASSWORD" <<\'ROLESQL\'',
            role_block,
            "ROLESQL",
            "psql -h memtrace-meta-rw -U postgres -d memtrace_meta -v ON_ERROR_STOP=1 -c \"GRANT CONNECT ON DATABASE memtrace_meta TO memtrace_service\"",
            "psql -h memtrace-meta-rw -U postgres -d memtrace_meta -v ON_ERROR_STOP=1 <<'SQL'",
            seed_sql_local,
            "SQL",
        ])
        self._run_job_once(
            "ha-seed", self.args.operand_image, ["/bin/sh", "-ec"], seed_sh,
            [
                {"name": "PGPASSWORD", "valueFrom": {"secretKeyRef": {"name": "memtrace-superuser", "key": "password"}}},
                {"name": "SERVICE_DB_PASSWORD", "valueFrom": {"secretKeyRef": {"name": "memtrace-service-db", "key": "password"}}},
            ],
            uid=26, gid=26,
        )
        doctor_out = self._run_job_once(
            "ha-doctor", self.args.server_image, None, None,
            [
                {"name": "POSTGRES_USERNAME", "valueFrom": {"secretKeyRef": {"name": "memtrace-service-db", "key": "username"}}},
                {"name": "POSTGRES_PASSWORD", "valueFrom": {"secretKeyRef": {"name": "memtrace-service-db", "key": "password"}}},
                {"name": "DATABASE_URL", "value": "postgresql://$(POSTGRES_USERNAME):$(POSTGRES_PASSWORD)@memtrace-meta-rw:5432/memtrace_meta"},
            ],
            uid=10001, gid=10001, command_args=["doctor"], return_logs=True,
        )
        doctor_doc = json.loads(doctor_out)
        assert doctor_doc.get("ok") is True and len(doctor_doc.get("checks", [])) == 17 and all(c.get("ok") for c in doctor_doc["checks"]), "doctor must pass 17/17"

        gw_docs = [d for d in yaml.safe_load_all((REPO_ROOT / "deploy/cnpg/gateway-deployment.yaml").read_text(encoding="utf-8")) if d]
        gw_dep = next(d for d in gw_docs if d["kind"] == "Deployment" and d["metadata"]["name"] == "memtrace-gateway")
        gw_svc = next(d for d in gw_docs if d["kind"] == "Service")
        dep = json.loads(json.dumps(gw_dep))
        dep["metadata"]["name"] = "memtrace-ha-api"
        dep["metadata"]["namespace"] = NS
        dep["spec"]["replicas"] = 2
        dep["spec"]["strategy"] = {"type": "RollingUpdate", "rollingUpdate": {"maxSurge": 0, "maxUnavailable": 1}}
        c0 = dep["spec"]["template"]["spec"]["containers"][0]
        c0["image"] = self.args.server_image
        c0["imagePullPolicy"] = "IfNotPresent"
        c0["args"] = ["serve", "--no-worker", "--listen", "0.0.0.0:8765"]
        c0["resources"] = {"requests": {"cpu": "50m", "memory": "128Mi"}, "limits": {"memory": "384Mi"}}
        svc = json.loads(json.dumps(gw_svc))
        svc["metadata"]["name"] = "memtrace-ha-api"
        svc["metadata"]["namespace"] = NS
        fa = self.tmp / "api.yaml"
        fa.write_text(yaml.safe_dump_all([dep, svc], explicit_start=True, sort_keys=False), encoding="utf-8")
        self.kubectl("apply", "-f", str(fa))
        self.kubectl("-n", NS, "rollout", "status", "deployment/memtrace-ha-api", "--timeout=180s")
        return api_token, doctor_doc

    def _run_job_once(self, name, image, command, script, env_list, *, uid, gid, command_args=None, return_logs=False):
        self.kubectl("-n", NS, "delete", "job", name, "--ignore-not-found")
        container = {
            "name": name, "image": image, "imagePullPolicy": "IfNotPresent",
            "env": env_list,
            "securityContext": {"allowPrivilegeEscalation": False, "runAsNonRoot": True, "runAsUser": uid},
            "resources": {"requests": {"cpu": "30m", "memory": "64Mi"}, "limits": {"memory": "384Mi"}},
        }
        if command:
            container["command"] = command
        if script is not None:
            container["args"] = [script]
        elif command_args is not None:
            container["args"] = command_args
        job = {
            "apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": name, "namespace": NS},
            "spec": {
                "backoffLimit": 0, "ttlSecondsAfterFinished": 3600,
                "template": {
                    "metadata": {"labels": {"job": name}},
                    "spec": {
                        "restartPolicy": "Never",
                        "securityContext": {"runAsNonRoot": True, "runAsUser": uid, "runAsGroup": gid, "fsGroup": gid},
                        "containers": [container],
                    },
                },
            },
        }
        jf = self.tmp / f"{name}.json"
        jf.write_text(json.dumps(job), encoding="utf-8")
        self.kubectl("apply", "-f", str(jf))
        t0 = time.time()
        while time.time() - t0 < 360:
            st = self.kubectl_json("get", "-n", NS, "job", name).get("status", {})
            if st.get("succeeded", 0) >= 1:
                break
            for cond in st.get("conditions", []):
                if cond.get("type") == "Failed" and cond.get("status") == "True":
                    pods = self.kubectl_json("get", "-n", NS, "pods", "-l", f"job-name={name}")["items"]
                    logs = ""
                    for p in pods:
                        logs += self.kubectl("-n", NS, "logs", p["metadata"]["name"], check=False).stdout
                    raise RuntimeError(f"job {name} failed: {logs[-2000:]}")
            time.sleep(3)
        else:
            raise TimeoutError(f"job {name} timed out")
        pods = self.kubectl_json("get", "-n", NS, "pods", "-l", f"job-name={name}")["items"]
        logs = self.kubectl("-n", NS, "logs", pods[-1]["metadata"]["name"]).stdout
        return logs if return_logs else None

    def node_zone_of_pod(self, pod_name):
        pod = self.kubectl_json("get", "-n", NS, "pod", pod_name)
        node = pod["spec"]["nodeName"]
        nd = self.kubectl_json("get", "node", node)
        return node, nd["metadata"]["labels"].get("topology.kubernetes.io/zone")

    def current_primary_pod(self):
        data = self.kubectl_json("get", "-n", NS, "pods", "-l", f"cnpg.io/cluster={PG_CLUSTER},cnpg.io/instanceRole=primary")
        for it in data.get("items", []):
            if it.get("status", {}).get("phase") == "Running":
                return it["metadata"]["name"]
        return None

    def psql_primary(self, sql):
        pod = self.current_primary_pod()
        out = self.kubectl("-n", NS, "exec", pod, "-c", "postgres", "--", "psql", "-U", "postgres", "-d", "memtrace_meta", "-At", "-c", sql).stdout
        return [ln for ln in out.splitlines() if ln.strip()]

    def wait_healthy_3(self, timeout_s=240):
        t0 = time.time()
        while time.time() - t0 < timeout_s:
            cl = self.kubectl_json("get", "-n", NS, "cluster", PG_CLUSTER)
            st = cl.get("status", {})
            conds = st.get("conditions", [])
            ready = next((c.get("status") for c in conds if c.get("type") == "Ready"), None)
            if st.get("instances") == 3 and st.get("readyInstances") == 3 and ready == "True":
                return time.time()
            time.sleep(2)
        raise TimeoutError("cluster did not return to 3 Ready instances")

    def run_failover_round(self, round_name, kill_mode, base_url, token):
        from memtrace_sdk import MemTraceClient

        c_owner = MemTraceClient(base_url, api_key=token, timeout=10, max_retries=10)
        space_id = c_owner.create_space("agent_experience")["space_id"]
        sync_before = self.psql_primary("SELECT sync_state || ':' || state FROM pg_stat_replication")

        primary_before = self.current_primary_pod()
        node_before, zone_before = self.node_zone_of_pod(primary_before)

        stop_ev = threading.Event()
        lock = threading.Lock()
        ack_events = []
        fail_events = []
        outer_replay_count = [0]

        def writer(tid):
            cli = MemTraceClient(base_url, api_key=token, timeout=5, max_retries=14, retry_on_write_fenced=True)
            seq = 0
            while not stop_ev.is_set():
                seq += 1
                marker = f"HA_FAILOVER_{round_name}_{tid}_{seq}"
                idem = f"idem-{round_name}-{tid}-{seq}-{pysecrets.token_hex(3)}"
                out = None
                ok = False
                try:
                    out = cli.remember(marker, kind="episode", space_id=space_id, idempotency_key=idem)
                    if out.get("status") in ("committed", "duplicate_ignored"):
                        ok = True
                except Exception as e:
                    with lock:
                        fail_events.append((marker, getattr(e, "code", type(e).__name__), time.monotonic()))
                if not ok and not stop_ev.is_set():
                    for _ in range(4):
                        if stop_ev.is_set():
                            break
                        time.sleep(1.0)
                        try:
                            with lock:
                                outer_replay_count[0] += 1
                            out2 = cli.remember(marker, kind="episode", space_id=space_id, idempotency_key=idem)
                            if out2.get("status") in ("committed", "duplicate_ignored"):
                                ok = True
                                out = out2
                                break
                        except Exception:
                            pass
                if ok:
                    with lock:
                        ack_events.append((marker, time.monotonic(), out.get("status") if out else "committed"))

        threads = [threading.Thread(target=writer, args=(i,), daemon=True) for i in range(3)]
        for t in threads:
            t.start()
        time.sleep(6)
        with lock:
            ack_before = len(ack_events)
        t_kill = time.time()

        if kill_mode == "delete_pod":
            self.kubectl("-n", NS, "delete", "pod", primary_before, "--wait=false")
        elif kill_mode == "kill9":
            self.kubectl("-n", NS, "exec", primary_before, "-c", "postgres", "--", "sh", "-c", "kill -9 1")
        else:
            raise ValueError(kill_mode)

        t_promoted = None
        new_primary = None
        deadline = time.time() + 180
        while time.time() < deadline:
            p = self.current_primary_pod()
            if p and p != primary_before:
                new_primary = p
                pod_obj = self.kubectl_json("get", "-n", NS, "pod", p)
                if any(rc.get("name") == "postgres" and rc.get("ready") for rc in pod_obj.get("status", {}).get("containerStatuses", [])):
                    t_promoted = time.time()
                    break
            time.sleep(0.5)
        if not t_promoted:
            raise RuntimeError(f"[{round_name}] new primary not Ready within 180s")
        node_after, zone_after = self.node_zone_of_pod(new_primary)

        time.sleep(8)
        stop_ev.set()
        for t in threads:
            t.join(timeout=45)
        self.wait_healthy_3(timeout_s=240)
        t_hc3 = time.time()

        with lock:
            ack_list = list(ack_events)
            fails_list = list(fail_events)
        stored_rows = self.psql_primary(f"SELECT content->>'inline_text' FROM episodes WHERE space_id='{space_id}' AND content->>'inline_text' LIKE 'HA_FAILOVER_%' AND erased_at IS NULL")
        stored_counts = {}
        for s in stored_rows:
            stored_counts[s] = stored_counts.get(s, 0) + 1
        ack_markers = sorted({m for (m, _, _) in ack_list})
        missing_ack = [m for m in ack_markers if stored_counts.get(m, 0) == 0]
        dup_markers = [m for m, n in stored_counts.items() if n > 1]
        ack_ts = sorted(ts for (_, ts, _) in ack_list)
        gaps = sorted((b - a for a, b in zip(ack_ts, ack_ts[1:])), reverse=True)

        return {
            "round": round_name,
            "kill_mode": kill_mode,
            "primary_before": primary_before,
            "zone_before": zone_before,
            "node_before": node_before,
            "primary_after": new_primary,
            "zone_after": zone_after,
            "node_after": node_after,
            "primary_changed_zone": zone_before != zone_after,
            "pg_primary_ready_failover_seconds": round(t_promoted - t_kill, 3),
            "cluster_back_to_3_ready_seconds": round(t_hc3 - t_kill, 3),
            "total_acked_writes": len(ack_markers),
            "ack_before_kill": ack_before,
            "max_consecutive_ack_gap_seconds": round(gaps[0], 3) if gaps else 0.0,
            "sdk_internal_exhausted_events": len(fails_list),
            "outer_idempotent_replay_attempts": outer_replay_count[0],
            "acknowledged_but_missing_in_pg_rpo_loss_count": len(missing_ack),
            "duplicate_marker_values_count": len(dup_markers),
            "distinct_markers_in_pg": len(stored_counts),
            "sync_states_before": sync_before,
            "replication_states_after_recovery": self.psql_primary("SELECT sync_state || ':' || state FROM pg_stat_replication"),
        }

    def close(self):
        if self.created and not self.args.keep_cluster:
            run_cmd(
                [self.args.kind_bin, "delete", "cluster", "--name", self.args.cluster_name, "--kubeconfig", self.kc],
                check=False, timeout=180, env=self.env,
            )
        if not self.args.keep_cluster:
            shutil.rmtree(self.tmp, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser(description="Isolated Kind + CNPG cross-zone failover verification for MemTrace")
    ap.add_argument("--cluster-name", default="memtrace-cnpg-ha-drill")
    ap.add_argument("--kind-bin", default="kind")
    ap.add_argument("--kubectl-bin", default="kubectl")
    ap.add_argument("--node-image", default="memtrace-kindest-node:v1.33.1")
    ap.add_argument("--operand-image", default="memtrace/pg-cnpg:18")
    ap.add_argument("--server-image", default="memtrace/server:0.1.0")
    ap.add_argument("--cnpg-manifest", default="")
    ap.add_argument("--cnpg-url", default="https://github.com/cloudnative-pg/cloudnative-pg/releases/download/v1.31.0/cnpg-1.31.0.yaml")
    ap.add_argument("--report", default=str(REPO_ROOT / "benchmarks/cnpg-kind-az-failover.json"))
    ap.add_argument("--keep-cluster", action="store_true")
    args = ap.parse_args()
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{1,40}", args.cluster_name):
        raise SystemExit("invalid --cluster-name (must be lowercase DNS label <= 41 chars)")

    d = Drill(args)
    report = None
    try:
        d.create_kind()
        d.load_and_install_operator()
        dry = d.server_dry_run()
        token_info = d.apply_test_cluster()
        api_token, doctor_doc = token_info

        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        base_url = f"http://127.0.0.1:{port}"
        pf_proc = subprocess.Popen(
            [args.kubectl_bin, "--kubeconfig", d.kc, "-n", NS, "port-forward", "--address", "127.0.0.1", "svc/memtrace-ha-api", f"{port}:80"],
            env=d.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            t0 = time.time()
            while time.time() - t0 < 45:
                try:
                    with urllib.request.urlopen(base_url + "/healthz", timeout=2) as r:
                        if r.status == 200:
                            break
                except Exception:
                    pass
                time.sleep(0.5)
            ts_result = None
            if shutil.which("node"):
                ts_env = dict(d.env)
                ts_env["MEMTRACE_TEST_URL"] = base_url
                ts_env["MEMTRACE_TEST_TOKEN"] = api_token
                ts_p = subprocess.run(
                    ["node", "--test", str(REPO_ROOT / "sdk/typescript/test/memtrace.test.mjs")],
                    env=ts_env, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=120,
                )
                ts_result = {"executed": True, "ok": ts_p.returncode == 0, "rc": ts_p.returncode}
            r1 = d.run_failover_round("R1_DELETE", "delete_pod", base_url, api_token)
            time.sleep(10)
            d.wait_healthy_3(timeout_s=240)
            r2 = d.run_failover_round("R2_SIGKILL", "kill9", base_url, api_token)
        finally:
            pf_proc.kill()

        overall_ok = (
            r1["acknowledged_but_missing_in_pg_rpo_loss_count"] == 0
            and r2["acknowledged_but_missing_in_pg_rpo_loss_count"] == 0
            and r1["duplicate_marker_values_count"] == 0
            and r2["duplicate_marker_values_count"] == 0
            and r1["primary_changed_zone"] and r2["primary_changed_zone"]
            and r1["sdk_internal_exhausted_events"] == 0 and r2["sdk_internal_exhausted_events"] == 0
        )
        report = {
            "benchmark": "memtrace-cnpg-kind-az-failover",
            "date": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "environment": {
                "kind_cluster": args.cluster_name,
                "is_physical_3az": False,
                "simulated_zones_on_single_docker_host": True,
                "operand_image": args.operand_image,
                "server_image": args.server_image,
                "synchronous_replication": {"method": "any", "dataDurability": "required", "failoverQuorum": True, "number": 1},
                "service_db_user": "memtrace_service (non-superuser; migration 0006 GRANT CONNECT; app_pool SET ROLE memtrace_app)",
                "enablePDB": False,
            },
            "server_side_dry_run": dry,
            "non_superuser_doctor": {"ok": doctor_doc["ok"], "checks": len(doctor_doc["checks"])},
            "ts_sdk": ts_result,
            "rounds": [r1, r2],
            "overall_ok": overall_ok,
        }
        pathlib.Path(args.report).write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"report written: {args.report}; overall_ok={overall_ok}")
        return 0 if overall_ok else 1
    finally:
        d.close()


if __name__ == "__main__":
    sys.exit(main())
