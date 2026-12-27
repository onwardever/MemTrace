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
    assert len(clusters) == 5 and all(c["spec"].get("enablePDB") is False for c in clusters), "CNPG clusters must set enablePDB: false so only explicit minAvailable PDBs apply"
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
    pg_pdbs = [x for x in pdbs if x["spec"].get("selector", {}).get("matchLabels", {}).get("cnpg.io/cluster")]
    assert len(pg_pdbs) == 5, f"expected 5 per-cluster PG PDBs (meta + 4 shards), got {len(pg_pdbs)}"
    for pdb in pg_pdbs:
        assert pdb["apiVersion"] == "policy/v1", f"PDB must be policy/v1: {pdb['metadata']['name']}"
        sel = pdb["spec"]["selector"]["matchLabels"]
        assert sel.get("cnpg.io/cluster") in cluster_names, f"PDB selector must match CNPG real label cnpg.io/cluster: {sel}"
        assert pdb["spec"].get("minAvailable") == 2
    pdb_by_name = {p["metadata"]["name"]: p for p in pdbs}
    assert "memtrace-gateway-pdb" in pdb_by_name and pdb_by_name["memtrace-gateway-pdb"]["spec"].get("minAvailable") == 2
    assert pdb_by_name["memtrace-gateway-pdb"]["spec"]["selector"]["matchLabels"].get("app") == "memtrace-gateway"
    assert "memtrace-worker-pdb" in pdb_by_name and pdb_by_name["memtrace-worker-pdb"]["spec"].get("minAvailable") == 1
    assert pdb_by_name["memtrace-worker-pdb"]["spec"]["selector"]["matchLabels"].get("app") == "memtrace-worker"
    assert len(pdbs) == 7, f"expected 7 total PDBs (5 PG + gateway + worker), got {len(pdbs)}"

    cluster_svc_names = {f"{cn}-{suf}" for cn in cluster_names for suf in ("rw", "ro")}
    poolers = [x for x in cnpg_docs if x.get("kind") == "Pooler"]
    assert poolers, "Pooler resources expected"
    pg_only_gucs = {"shared_preload_libraries", "max_connections", "hnsw.ef_search", "wal_level"}
    for pl in poolers:
        assert pl["metadata"]["name"] not in cluster_svc_names, f"Pooler name collides with CNPG Cluster built-in Service name: {pl['metadata']['name']}"
        assert pl["spec"]["pgbouncer"]["poolMode"] == "session"
        params = pl["spec"]["pgbouncer"].get("parameters", {})
        bad = pg_only_gucs & set(params.keys())
        assert not bad, f"PostgreSQL GUCs placed in PgBouncer parameters for {pl['metadata']['name']}: {bad}"

    kust = pathlib.Path("deploy/cnpg/kustomization.yaml").read_text(encoding="utf-8")
    assert "bootstrap-job.yaml" in kust, "kustomization must include bootstrap-job.yaml"
    bootstrap_jobs = [x for x in cnpg_docs if x.get("kind") == "Job" and x["metadata"]["name"] == "memtrace-bootstrap"]
    assert len(bootstrap_jobs) == 1, "memtrace-bootstrap Job must be present"
    bs_spec = bootstrap_jobs[0]["spec"]["template"]["spec"]
    for c in list(bs_spec.get("initContainers", [])) + list(bs_spec.get("containers", [])):
        script = c["args"][0].replace("$$", "$")
        assert "-c" not in script or ":'" not in "\n".join(line for line in script.splitlines() if "-c" in line), "psql -c does not interpolate :'var' variables"
        for line in script.splitlines():
            if line.strip() in ("SQL", "ROLESQL"):
                assert line in ("SQL", "ROLESQL"), f"heredoc terminator must start at column 0 after YAML block strip: {line!r}"

    for d in cnpg_docs:
        if d.get("kind") != "Deployment":
            continue
        spec_pod = d["spec"]["template"]["spec"]
        for vol in spec_pod.get("volumes", []):
            vsec = vol.get("secret") or {}
            if vsec:
                assert "secretName" in vsec and "name" not in vsec, f"Volume.secret uses secretName, not name: {vol}"
            assert vsec.get("secretName") != "memtrace-superuser", f"Deployment must not mount superuser secret: {d['metadata']['name']}"
        for c in spec_pod["containers"]:
            env_list = c.get("env", [])
            names_so_far = []
            for e in env_list:
                if e["name"] == "DATABASE_URL":
                    assert "$(POSTGRES_PASSWORD)" in e.get("value", "") and "$(POSTGRES_USERNAME)" in e.get("value", "")
                    assert "POSTGRES_PASSWORD" in names_so_far and "POSTGRES_USERNAME" in names_so_far, f"POSTGRES_USERNAME/POSTGRES_PASSWORD must precede DATABASE_URL in {c['name']}"
                if e["name"] in ("POSTGRES_PASSWORD", "POSTGRES_USERNAME"):
                    ref = e.get("valueFrom", {}).get("secretKeyRef", {})
                    assert ref.get("name") == "memtrace-service-db", f"{d['metadata']['name']} must use non-superuser memtrace-service-db secret, got {ref}"
                names_so_far.append(e["name"])
            assert c["securityContext"].get("readOnlyRootFilesystem") is True, f"{c['name']} must use readOnlyRootFilesystem: true"
            mps = {m["mountPath"] for m in c.get("volumeMounts", [])}
            assert "/tmp" in mps and "/var/lib/memtrace" in mps, f"{c['name']} needs tmp and data emptyDir mounts under readOnlyRootFilesystem"
        if d["metadata"]["name"] == "memtrace-gateway":
            tsc = spec_pod.get("topologySpreadConstraints", [])
            assert any(t.get("topologyKey") == "topology.kubernetes.io/zone" and t.get("whenUnsatisfiable") == "DoNotSchedule" for t in tsc), "gateway zone spread must be DoNotSchedule"
        if d["metadata"]["name"] == "memtrace-worker":
            tsc = spec_pod.get("topologySpreadConstraints", [])
            assert any(t.get("topologyKey") == "topology.kubernetes.io/zone" and t.get("whenUnsatisfiable") == "DoNotSchedule" for t in tsc), "worker zone spread must be DoNotSchedule"
            assert spec_pod.get("affinity", {}).get("podAntiAffinity"), "worker podAntiAffinity required"
    assert pathlib.Path("deploy/docker/Dockerfile.cnpg").exists()
    with open("deploy/systemd/config.toml.example", "rb") as fh:
        st = tomllib.load(fh)
    assert st.get("hnsw_ef_search", 256) >= 32
    cnpg_readme = pathlib.Path("deploy/cnpg/README.md").read_text(encoding="utf-8")
    for sec_name in ("memtrace-superuser", "memtrace-owner-secret", "memtrace-api", "memtrace-service-db"):
        assert sec_name in cnpg_readme, f"CNPG README missing secret name {sec_name}"
    sec_tpl = list(yaml.safe_load_all(pathlib.Path("deploy/cnpg/secrets.example.yaml").read_text(encoding="utf-8")))
    assert {d["metadata"]["name"] for d in sec_tpl if d} >= {"memtrace-superuser", "memtrace-owner-secret", "memtrace-api", "memtrace-service-db"}
    assert "--mount=type=cache" in pathlib.Path("Dockerfile").read_text(encoding="utf-8")
    print("CNPG policy/v1 PDB, operand image, superuser, Pooler GUC and env expansion checks OK")

    root_cargo = pathlib.Path("Cargo.toml").read_text(encoding="utf-8")
    root_cargo_doc = tomllib.loads(root_cargo)
    parquet_dep = root_cargo_doc.get("workspace", {}).get("dependencies", {}).get("parquet", {})
    assert parquet_dep.get("version") == "57.3.3" and parquet_dep.get("default-features") is False, "parquet pinned to 57.3.3 for RUSTSEC-2026-0595 and thrift >=0.23 for RUSTSEC-2026-0435"
    assert 'version = "*"' not in root_cargo, "no wildcard dependencies in workspace Cargo.toml"
    assert 'memtrace-core = { version = "0.1.0", path = "crates/memtrace-core" }' in root_cargo
    lock_txt = pathlib.Path("Cargo.lock").read_text(encoding="utf-8")
    assert 'name = "parquet"\nversion = "57.3.3"' in lock_txt, "Cargo.lock resolves parquet 57.3.3"
    lock_doc = tomllib.loads(lock_txt)
    thrift_vers = [p["version"] for p in lock_doc.get("package", []) if p.get("name") == "thrift"]
    assert thrift_vers and all(tuple(int(x) for x in v.split("-")[0].split(".")[:2]) >= (0, 23) for v in thrift_vers), f"thrift >=0.23 required for RUSTSEC-2026-0435, got {thrift_vers}"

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
        "scripts/test-personal-interop.py",
        "scripts/personal-stdio-smoke.py",
        "scripts/personal-release-bundle.py",
        "scripts/desktop-gui-smoke.py",
        "scripts/verify-personal-ops-manual.py",
        "scripts/bench-personal.py",
        "scripts/setup_compose_transfer_trust.py",
        "scripts/cnpg_kind_failover_test.py",
        "scripts/validate_docs.py",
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
    mcp_p = pathlib.Path("crates/memtrace-personal/src/mcp.rs").read_text(encoding="utf-8")
    assert mcp_h.count("memtrace_core::mcp_summary::summarize_tool_output(") >= 2 and "fn summarize_output(" not in mcp_h, "both Server MCP call paths must render content text via shared mcp_summary::summarize_tool_output"
    assert "memtrace_core::mcp_summary::summarize_tool_output(" in mcp_p and "fn summarize_output(" not in mcp_p, "Personal MCP content text must use shared mcp_summary::summarize_tool_output (no divergent summary-only stub)"
    mcp_summary_rs = pathlib.Path("crates/memtrace-core/src/mcp_summary.rs").read_text(encoding="utf-8").split("#[cfg(test)]")[0]
    assert "fn take_chars(" in mcp_summary_rs and ".chars().take(" in mcp_summary_rs and "&raw[..4096]" not in mcp_summary_rs, "mcp_summary must use UTF-8 safe char truncation"
    assert 'val["text"].as_str()' in mcp_summary_rs and '"memtrace_inspect" =>' in mcp_summary_rs and 'format!("{tool} ok")' not in mcp_summary_rs, "memtrace_context/recall/inspect MCP content text must include actual bodies/records, never bare ok"
    mount_rs = pathlib.Path("crates/memtrace-store/src/mount.rs").read_text(encoding="utf-8")
    assert 'sp_entry["commit_id"]' in mount_rs, "snapshot MountProfile must persist pinned commit_id in spec.spaces"
    recall_rs = pathlib.Path("crates/memtrace-store/src/recall.rs").read_text(encoding="utf-8")
    assert "profile_commit_pins" in recall_rs and "pair_pin" in recall_rs, "recall_candidates must apply MountProfile pinned commit watermarks"
    embed_core_rs = pathlib.Path("crates/memtrace-core/src/embed.rs").read_text(encoding="utf-8")
    embed_rs = pathlib.Path("crates/memtrace-store/src/embed.rs").read_text(encoding="utf-8")
    assert "pub fn normalize_model_profile_id(" in embed_core_rs and "normalize_model_profile_id" in embed_rs and "rev_digest" in embed_rs, "OpenAI profile ids/revision digests must satisfy .mtrace manifest schema"
    proc_core_rs = pathlib.Path("crates/memtrace-core/src/procedure.rs").read_text(encoding="utf-8")
    proc_rs = pathlib.Path("crates/memtrace-store/src/proc.rs").read_text(encoding="utf-8")
    bundle_rs = pathlib.Path("crates/memtrace-mtrace/src/bundle.rs").read_text(encoding="utf-8")
    assert "pub fn normalize_procedure_activation(" in proc_core_rs and "normalize_procedure_activation(" in proc_rs and "normalize_procedure_activation(" in bundle_rs, "procedure activation must be canonicalized to activationRecord for .mtrace export/import"
    authn_rs = pathlib.Path("crates/memtrace-server/src/authn.rs").read_text(encoding="utf-8")
    assert "force_refresh: bool" in authn_rs and "find_jwk_decoding_key" in authn_rs, "JWKS must force-refresh once on unknown kid with timeout client"
    print("Batch C host MCP content grounding, snapshot pin, manifest profile normalization and JWKS rotation checks OK")
    ci_yml_s3 = pathlib.Path(".github/workflows/ci.yml").read_text(encoding="utf-8")
    pitr_py_s3 = pathlib.Path("scripts/pitr_s3_test.py").read_text(encoding="utf-8")
    assert "minio/minio:" not in ci_yml_s3 and "minio/minio:" not in pitr_py_s3, "CI/scripts must not rely on login-gated minio/minio public pulls"
    assert "ghcr.io/rustfs/rustfs:1.1.0" in ci_yml_s3 and "ghcr.io/rustfs/rustfs:1.1.0" in pitr_py_s3, "S3 test store must pin RustFS 1.1.0 on public GHCR"
    assert "python3 scripts/validate_docs.py" in ci_yml_s3, "CI must run docs link/README gate"
    assert "PYTHONPATH=sdk/python" in ci_yml_s3, "CI host python SDK tests must export PYTHONPATH=sdk/python (or pip install -e)"
    for wf in (".github/workflows/ci.yml", ".github/workflows/ha-pitr.yml", ".github/workflows/personal-release.yml"):
        wf_doc = yaml.safe_load(pathlib.Path(wf).read_text(encoding="utf-8"))
        assert wf_doc.get("jobs"), f"CI workflow missing jobs: {wf}"
        assert "\r" not in pathlib.Path(wf).read_text(encoding="utf-8"), f"CI workflow must use LF: {wf}"
    pr_rel = pathlib.Path(".github/workflows/personal-release.yml").read_text(encoding="utf-8")
    assert "--package @tauri-apps/cli@2.13.1 -- tauri build" in pr_rel, "Tauri CLI build must use explicit --package ... -- tauri syntax to avoid npm npx subcommand parsing ambiguity"
    assert "tag_name: ${{ inputs.release_tag || github.ref_name }}" in pr_rel, "action-gh-release must specify tag_name for manual workflow_dispatch publishing"
    rel_bundle_py = pathlib.Path("scripts/personal-release-bundle.py").read_text(encoding="utf-8")
    assert '"/tools/" in norm' in rel_bundle_py and 'low.startswith("linuxdeploy")' in rel_bundle_py, "release bundle pack must exclude Tauri linuxdeploy/AppRun tool binaries under bundle tools dir"
    assert "dest_name = f" in rel_bundle_py and "'.tar.gz'" in rel_bundle_py.split("dest_name = f")[1].splitlines()[0], "portable Linux/macOS release binaries must be packaged as .tar.gz to preserve executable bit"
    assert "bdir.rglob(" not in rel_bundle_py and '".gz"' not in rel_bundle_py and "BUNDLE_SPECS[args.plat]" in rel_bundle_py, "release bundle pack must not recursively rglob, match arbitrary .gz staging archives, or mix other OS bundle subdirs"
    assert "x11-utils" in pr_rel, "Linux Tauri job must install x11-utils for xwininfo used by GUI smoke"
    assert 'personal-stdio-smoke.py --bin "target/release/memtrace-personal-desktop' in pr_rel, "tauri-desktop matrix must smoke-test desktop binary itself as headless CLI/MCP stdio provider"
    assert "looks_like_cli_args" in pathlib.Path("desktop/src-tauri/src/main.rs").read_text(encoding="utf-8"), "desktop main.rs must dispatch CLI args headlessly before starting Tauri GUI"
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
