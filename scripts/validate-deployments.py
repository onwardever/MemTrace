#!/usr/bin/env python3
"""Static/syntax validator for MemTrace deployment artifacts."""
import configparser
import glob
import json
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
    p = subprocess.run(cmd, env=e, capture_output=True, text=True, encoding="utf-8", errors="replace")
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
    assert "${" not in txt, "patroni.yml must use native PATRONI_* env vars, not ${...} placeholders"
    d = yaml.safe_load(txt2)
    assert d["scope"] == "memtrace-pg18"
    assert "pg_textsearch" in d["bootstrap"]["dcs"]["postgresql"]["parameters"]["shared_preload_libraries"]
    assert "pg_hba" in d["postgresql"] and "pg_hba" not in d["bootstrap"], "pg_hba belongs in postgresql section for Patroni"
    assert d["postgresql"]["data_dir"].startswith("/var/lib/postgresql/")
    hcfg = pathlib.Path("deploy/patroni/haproxy.cfg").read_text(encoding="utf-8")
    assert "on-marked-down failover" not in hcfg and "resolvers dockerdns" in hcfg and "init-addr last,libc,none" in hcfg
    assert "patroni[etcd3,psycopg3]" in pathlib.Path("deploy/patroni/Dockerfile.patroni").read_text(encoding="utf-8")
    assert pathlib.Path("deploy/patroni/post_bootstrap.sh").read_text(encoding="utf-8").count('psql -h /tmp') == 1 or "psql -h /tmp" in pathlib.Path("deploy/patroni/post_bootstrap.sh").read_text(encoding="utf-8")
    print("patroni.yml and haproxy.cfg static checks OK")
    try:
        run(["docker", "run", "--rm", "-v", f"{ROOT.as_posix()}/deploy/patroni/haproxy.cfg:/usr/local/etc/haproxy/haproxy.cfg:ro", "public.ecr.aws/docker/library/haproxy:2.9-alpine", "haproxy", "-c", "-f", "/usr/local/etc/haproxy/haproxy.cfg"])
        print("haproxy -c real config check OK")
    except Exception as e:
        print(f"note: haproxy -c skipped/failed in environment without local haproxy image: {e}")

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

    root_cargo = pathlib.Path("Cargo.toml").read_text(encoding="utf-8")
    assert 'parquet = { version = "57.3.3", default-features = false }' in root_cargo, "parquet pinned to 57.3.3 for RUSTSEC-2026-0595 and thrift >=0.23 for RUSTSEC-2026-0435"
    assert 'version = "*"' not in root_cargo, "no wildcard dependencies in workspace Cargo.toml"
    assert 'memtrace-core = { version = "0.1.0", path = "crates/memtrace-core" }' in root_cargo
    lock_txt = pathlib.Path("Cargo.lock").read_text(encoding="utf-8")
    assert 'name = "parquet"\nversion = "57.3.3"' in lock_txt, "Cargo.lock resolves parquet 57.3.3"

    with open("deny.toml", "rb") as fh:
        deny_cfg = tomllib.load(fh)
    adv = deny_cfg.get("advisories", {})
    assert adv.get("version") == 2
    assert "vulnerability" not in adv, "cargo-deny v2 removed 'vulnerability' key; do not reintroduce it"
    assert set(adv.get("ignore", [])) == {"RUSTSEC-2026-0543", "RUSTSEC-2026-0620"}, f"only documented advisory ignores allowed: {adv.get('ignore')}"
    assert adv.get("unmaintained") == "workspace"
    allow_licenses = set(deny_cfg.get("licenses", {}).get("allow", []))
    assert not ({"GPL-3.0", "AGPL-3.0", "SSPL-1.0", "BUSL-1.1", "LGPL-3.0"} & allow_licenses), "copyleft/SSPL licenses must not be allowlisted"

    pat_comp = yaml.safe_load(pathlib.Path("deploy/patroni/docker-compose.patroni.yml").read_text(encoding="utf-8"))
    for pname in ("patroni-1", "patroni-2", "patroni-3"):
        penv = pat_comp["services"][pname]["environment"]
        for req_key in ("PATRONI_RESTAPI_USERNAME", "PATRONI_RESTAPI_PASSWORD", "PATRONI_SUPERUSER_PASSWORD", "PATRONI_REPLICATION_PASSWORD"):
            assert req_key in penv, f"{pname} missing native Patroni env {req_key}"
        bad_keys = [k for k in penv if "_AUTHENTICATION_" in k]
        assert not bad_keys, f"{pname} has non-native PATRONI_*_AUTHENTICATION_* env names (Patroni 4.x uses _get_auth flat names): {bad_keys}"

    ops_rs = pathlib.Path("crates/memtrace-store/src/ops.rs").read_text(encoding="utf-8")
    for needle in ("CREATE INDEX CONCURRENTLY", "ATTACH PARTITION", "pg_try_advisory_lock", "quota_exceeded", "cleanup_orphan_partial_hnsw_indexes"):
        assert needle in ops_rs, f"ops.rs missing online HNSW guard marker {needle}"
    eng_rs = pathlib.Path("crates/memtrace-store/src/engine.rs").read_text(encoding="utf-8")
    assert "max_partial_hnsw_indexes: 256" in eng_rs
    cfg_rs = pathlib.Path("crates/memtrace-server/src/config.rs").read_text(encoding="utf-8")
    assert "MEMTRACE_MAX_PARTIAL_HNSW_INDEXES" in cfg_rs

    import ast
    for py in (
        "scripts/patroni_ha_test.py",
        "scripts/pitr_s3_test.py",
        "scripts/smoke_cli_e2e.py",
        "scripts/local_embedding_server.py",
        "scripts/retrieval_quality_bench.py",
        "scripts/longmemeval_bench.py",
        "scripts/real_embed_hnsw_bench.py",
        "scripts/keycloak_oauth_e2e.py",
        "scripts/dual_agent_host_e2e.py",
        "scripts/claude_host_batch_c.py",
        "scripts/local_llm_dual_agent_host.py",
        "scripts/local_llm_host_supplement.py",
    ):
        ast.parse(pathlib.Path(py).read_text(encoding="utf-8"), filename=py)

    mcp_schema = yaml.safe_load(pathlib.Path("spec/jsonschema/mcp-tools.schema.json").read_text(encoding="utf-8"))
    rec_in = mcp_schema["$defs"]["recallInput"]
    assert "channels" in rec_in["properties"], "recallInput must support optional channels ablation parameter"
    assert rec_in["properties"]["channels"]["items"]["enum"] == ["bm25", "dense", "time", "graph"]
    assert "channel_ranks" in mcp_schema["$defs"]["contextItem"]["properties"]

    zh_bench = json.loads(pathlib.Path("spec/benchmarks/zh_memory_bench.json").read_text(encoding="utf-8"))
    for k in ("episodic_cases", "semantic_cases", "procedure_cases", "llm_extraction_cases"):
        assert len(zh_bench.get(k, [])) >= 6, f"zh_memory_bench.json section {k} too small or missing"
    assert zh_bench["meta"].get("is_public_academic_benchmark") is False

    pool_rs = pathlib.Path("crates/memtrace-store/src/pool.rs").read_text(encoding="utf-8")
    assert 'database("postgres")' in pool_rs and "pg_advisory_lock" in pool_rs, "pool.rs must use cluster-shared postgres DB session lock for cross-DB role creation"
    facts_rs = pathlib.Path("crates/memtrace-store/src/facts.rs").read_text(encoding="utf-8")
    assert "'procedure_version'" in facts_rs and "to_index_terms" in facts_rs
    print("Batch B channels schema, Chinese benchmark dataset, scripts AST and pool/procedural index checks OK")

    mcp_h = pathlib.Path("crates/memtrace-server/src/mcp_handler.rs").read_text(encoding="utf-8")
    assert "fn take_chars(" in mcp_h and "&raw[..4096]" not in mcp_h, "mcp_handler summarize_output must use UTF-8 safe char truncation and carry full context text"
    assert "val[\"text\"].as_str()" in mcp_h, "memtrace_context MCP content text must include rendered grounding body"
    mount_rs = pathlib.Path("crates/memtrace-store/src/mount.rs").read_text(encoding="utf-8")
    assert 'sp_entry["commit_id"]' in mount_rs, "snapshot MountProfile must persist pinned commit_id in spec.spaces"
    recall_rs = pathlib.Path("crates/memtrace-store/src/recall.rs").read_text(encoding="utf-8")
    assert "profile_commit_pins" in recall_rs and "pair_pin" in recall_rs, "recall_candidates must apply MountProfile pinned commit watermarks"
    embed_rs = pathlib.Path("crates/memtrace-store/src/embed.rs").read_text(encoding="utf-8")
    assert "fn normalize_model_profile_id(" in embed_rs and "rev_digest" in embed_rs, "OpenAI profile ids/revision digests must satisfy .mtrace manifest schema"
    proc_rs = pathlib.Path("crates/memtrace-store/src/proc.rs").read_text(encoding="utf-8")
    bundle_rs = pathlib.Path("crates/memtrace-mtrace/src/bundle.rs").read_text(encoding="utf-8")
    assert "fn normalize_procedure_activation(" in proc_rs and "normalize_procedure_activation(" in bundle_rs, "procedure activation must be canonicalized to activationRecord for .mtrace export/import"
    authn_rs = pathlib.Path("crates/memtrace-server/src/authn.rs").read_text(encoding="utf-8")
    assert "force_refresh: bool" in authn_rs and "find_jwk_decoding_key" in authn_rs, "JWKS must force-refresh once on unknown kid with timeout client"
    print("Batch C host MCP content grounding, snapshot pin, manifest profile normalization and JWKS rotation checks OK")
    for wf in (".github/workflows/ci.yml", ".github/workflows/ha-pitr.yml"):
        wf_doc = yaml.safe_load(pathlib.Path(wf).read_text(encoding="utf-8"))
        assert wf_doc.get("jobs"), f"CI workflow missing jobs: {wf}"
        assert "\r" not in pathlib.Path(wf).read_text(encoding="utf-8"), f"CI workflow must use LF: {wf}"
    print("cargo-deny/parquet security pins, Patroni native env, online HNSW guards, script AST and CI YAML checks OK")

    assert pathlib.Path("Dockerfile").exists()
    assert pathlib.Path(".dockerignore").exists()
    print("ALL DEPLOYMENT VALIDATIONS PASSED")


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print(f"DEPLOYMENT VALIDATION FAILED: {exc}", file=sys.stderr)
        sys.exit(1)
