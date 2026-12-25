#!/usr/bin/env python3
"""Static/syntax validator for MemTrace deployment artifacts."""
import configparser
import glob
import os
import pathlib
import re
import subprocess
import sys
import tomllib

import yaml

ROOT = pathlib.Path(__file__).resolve().parent.parent
os.chdir(ROOT)


def run(cmd, env=None):
    e = dict(os.environ)
    if env:
        e.update(env)
    p = subprocess.run(cmd, env=e, capture_output=True, text=True)
    if p.returncode != 0:
        raise RuntimeError(f"command failed {cmd}:\n{p.stdout}\n{p.stderr}")
    return p.stdout


def main():
    env = {
        "POSTGRES_PASSWORD": "validate_pw",
        "MEMTRACE_BEARER_TOKEN": "validate_token",
        "PATRONI_REST_PASSWORD": "rest_pw",
        "POSTGRES_SUPERUSER_PASSWORD": "super_pw",
        "POSTGRES_REPLICATION_PASSWORD": "rep_pw",
    }
    run(["docker", "compose", "-f", "docker-compose.yml", "config", "--quiet"], env)
    rc_yml = yaml.safe_load(pathlib.Path("docker-compose.yml").read_text(encoding="utf-8"))
    assert "memtrace-pgdata:/var/lib/postgresql" in rc_yml["services"]["postgres"]["volumes"], "PG18 requires volume at /var/lib/postgresql (not /data)"
    print("docker compose root config: OK")
    run(["docker", "compose", "-f", "deploy/patroni/docker-compose.patroni.yml", "config", "--quiet"], env)
    print("docker compose patroni config: OK")

    for f in sorted(glob.glob("deploy/cnpg/*.yaml")):
        docs = [d for d in yaml.safe_load_all(pathlib.Path(f).read_text(encoding="utf-8")) if d is not None]
        assert docs, f"empty yaml {f}"
        for d in docs:
            assert "apiVersion" in d and "kind" in d, f"missing apiVersion/kind in {f}"
            if d["kind"] != "Kustomization":
                assert "metadata" in d and "name" in d["metadata"], f"missing metadata.name in {f}"
        print(f"YAML OK {f} ({len(docs)} docs)")

    txt = pathlib.Path("deploy/patroni/patroni.yml").read_text(encoding="utf-8")
    txt2 = re.sub(r"\$\{[A-Z_]+\}", "placeholder", txt)
    d = yaml.safe_load(txt2)
    assert d["scope"] == "memtrace-pg18"
    assert "pg_textsearch" in d["bootstrap"]["dcs"]["postgresql"]["parameters"]["shared_preload_libraries"]
    print("patroni.yml YAML OK")

    for f in sorted(glob.glob("deploy/systemd/*.service")):
        t = pathlib.Path(f).read_text(encoding="utf-8")
        for sec in ("[Unit]", "[Service]", "[Install]"):
            assert sec in t, f"missing {sec} in {f}"
        assert "User=memtrace" in t and "ExecStart=/usr/local/bin/memtrace" in t
        assert "NoNewPrivileges=true" in t
        print(f"systemd unit structure OK {f}")

    for f in ["deny.toml", "deploy/systemd/config.toml.example"]:
        with open(f, "rb") as fh:
            tomllib.load(fh)
        print(f"TOML OK {f}")

    cp = configparser.ConfigParser(interpolation=None)
    cp.read("deploy/pgbouncer/pgbouncer.ini", encoding="utf-8")
    assert cp.has_section("pgbouncer") and cp.get("pgbouncer", "pool_mode") == "session"
    assert "server_reset_query" in cp["pgbouncer"]
    print("pgbouncer.ini INI OK")

    cnpg_docs = []
    for f in sorted(glob.glob("deploy/cnpg/*.yaml")):
        cnpg_docs.extend(d for d in yaml.safe_load_all(pathlib.Path(f).read_text(encoding="utf-8")) if d)
    clusters = [x for x in cnpg_docs if x.get("kind") == "Cluster"]
    shard_clusters = [x for x in clusters if x["metadata"]["name"].startswith("memtrace-shard-")]
    assert len(shard_clusters) == 4
    assert any(x["metadata"]["name"] == "memtrace-meta" and x["spec"]["instances"] == 3 for x in clusters)
    for c in clusters:
        assert c["spec"]["instances"] == 3
        assert "pg_textsearch" in c["spec"]["postgresql"].get("shared_preload_libraries", [])
        assert "shared_preload_libraries" not in c["spec"]["postgresql"]["parameters"]
        sync = c["spec"]["postgresql"].get("synchronous", {})
        assert sync.get("dataDurability") == "required" and sync.get("failoverQuorum") is True
        init = c["spec"]["bootstrap"]["initdb"]
        app_sql = " ".join(init.get("postInitApplicationSQL") or [])
        maint_sql = " ".join(init.get("postInitSQL") or [])
        assert "pg_textsearch" in app_sql and "vector" in app_sql, f"extensions must be in postInitApplicationSQL (app DB): {c['metadata']['name']}"
        assert "CREATE EXTENSION" not in maint_sql, "postInitSQL runs in postgres DB, not app DB"
        assert "$$" not in (app_sql + maint_sql), "Kubernetes expands $$ to $ in container args; avoid dollar-quoting in initdb SQL"
        assert c["spec"].get("enableSuperuserAccess") is True, f"superuserSecret ignored without enableSuperuserAccess in {c['metadata']['name']}"
        tag = c["spec"]["imageName"].split(":")[-1]
        assert tag.startswith("18") and c["spec"]["imageName"] != "memtrace/pg:18", f"CNPG operand image/tag invalid: {c['spec']['imageName']}"

    cluster_names = {c["metadata"]["name"] for c in clusters}
    pdbs = [x for x in cnpg_docs if x.get("kind") == "PodDisruptionBudget"]
    assert len(pdbs) == 5, f"expected per-cluster PDBs (meta + 4 shards), got {len(pdbs)}"
    for pdb in pdbs:
        assert pdb["apiVersion"] == "policy/v1", f"PDB must be policy/v1: {pdb['metadata']['name']}"
        sel = pdb["spec"]["selector"]["matchLabels"]
        assert sel.get("cnpg.io/cluster") in cluster_names, f"PDB selector must match CNPG pod label cnpg.io/cluster: {sel}"
        assert pdb["spec"].get("minAvailable") == 2

    poolers = [x for x in cnpg_docs if x.get("kind") == "Pooler"]
    assert poolers, "Pooler resources expected"
    pg_only_gucs = {"shared_preload_libraries", "max_connections", "hnsw.ef_search", "wal_level"}
    for pl in poolers:
        assert pl["spec"]["pgbouncer"]["poolMode"] == "session"
        params = pl["spec"]["pgbouncer"].get("parameters", {})
        bad = pg_only_gucs & set(params.keys())
        assert not bad, f"PostgreSQL GUCs placed in PgBouncer parameters for {pl['metadata']['name']}: {bad}"

    for d in cnpg_docs:
        if d.get("kind") != "Deployment":
            continue
        for c in d["spec"]["template"]["spec"]["containers"]:
            env_list = c.get("env", [])
            names_so_far = []
            for e in env_list:
                if e["name"] == "DATABASE_URL" and "$(POSTGRES_PASSWORD)" in e.get("value", ""):
                    assert "POSTGRES_PASSWORD" in names_so_far, f"POSTGRES_PASSWORD must precede DATABASE_URL in {c['name']}"
                if e["name"] == "POSTGRES_PASSWORD":
                    ref = e.get("valueFrom", {}).get("secretKeyRef", {})
                    assert ref.get("name") == "memtrace-superuser" and ref.get("key") == "password"
                names_so_far.append(e["name"])
            if d["metadata"]["name"] == "memtrace-worker":
                db_url = next(e["value"] for e in env_list if e["name"] == "DATABASE_URL")
                assert "$(POSTGRES_PASSWORD)" in db_url
    assert pathlib.Path("deploy/docker/Dockerfile.cnpg").exists()
    with open("deploy/systemd/config.toml.example", "rb") as fh:
        st = tomllib.load(fh)
    assert st.get("hnsw_ef_search", 256) >= 32
    cnpg_readme = pathlib.Path("deploy/cnpg/README.md").read_text(encoding="utf-8")
    for sec_name in ("memtrace-superuser", "memtrace-owner-secret", "memtrace-api"):
        assert sec_name in cnpg_readme, f"CNPG README missing secret name {sec_name}"
    sec_tpl = list(yaml.safe_load_all(pathlib.Path("deploy/cnpg/secrets.example.yaml").read_text(encoding="utf-8")))
    assert {d["metadata"]["name"] for d in sec_tpl if d} >= {"memtrace-superuser", "memtrace-owner-secret", "memtrace-api"}
    assert "--mount=type=cache" in pathlib.Path("Dockerfile").read_text(encoding="utf-8")
    print("CNPG policy/v1 PDB, operand image, superuser, Pooler GUC and env expansion checks OK")
    assert pathlib.Path("Dockerfile").exists()
    assert pathlib.Path(".dockerignore").exists()
    print("ALL DEPLOYMENT VALIDATIONS PASSED")


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print(f"DEPLOYMENT VALIDATION FAILED: {exc}", file=sys.stderr)
        sys.exit(1)
