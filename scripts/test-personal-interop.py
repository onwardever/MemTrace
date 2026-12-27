#!/usr/bin/env python3
"""MemTrace PG <-> Personal SQLite `.mtrace` gold-standard interop orchestrator (B-1..B-8, C-1/C-2).

Single command:
  python scripts/test-personal-interop.py

Modes:
  - builder: used on dev hosts without host cargo where container `memtrace-mp0-builder` is running.
    Compiles Server `memtrace` and `memtrace-personal` inside the builder, starts a throwaway PG
    container attached to the builder's Docker network, and runs the L4 test inside the builder.
  - native: used on CI Linux runners with cargo and Docker on the host.
    Builds both binaries on the host and runs L4 against a throwaway PG container published on 127.0.0.1.

Safety contract:
  - Only containers carrying label `memtrace.test=personal-interop` are ever cleaned up or removed.
  - Developer's running containers (e.g. `memtrace-postgres`, `memtrace-server`) are never touched;
    their IDs and statuses are snapshotted before and after the run and asserted unchanged.
  - Always removes the throwaway PG container in `finally` and on SIGINT/SIGTERM.
  - Fails loudly if L4 tests silently skip (requires `L4 GOLD MATRIX SUMMARY`, `C-1/C-2 PASS`,
    and `test result: ok. 2 passed; 0 failed` in the captured test output).
"""
from __future__ import annotations

import argparse
import os
import re
import shutil
import signal
import subprocess
import sys
import time
import uuid
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
TEST_LABEL = "memtrace.test=personal-interop"
BUILDER_CONTAINER = os.environ.get("MEMTRACE_INTEROP_BUILDER_CONTAINER", "memtrace-mp0-builder")


def run_cmd(cmd, *, check=True, cwd=None, env=None, timeout=120, capture=True):
    p = subprocess.run(
        [str(c) for c in cmd],
        cwd=str(cwd) if cwd else None,
        env=env,
        capture_output=capture,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )
    if check and p.returncode != 0:
        out = (p.stdout or "")[-6000:] if capture else ""
        err = (p.stderr or "")[-6000:] if capture else ""
        raise RuntimeError(f"command failed ({p.returncode}): {' '.join(str(c) for c in cmd)}\nstdout:\n{out}\nstderr:\n{err}")
    return p


def run_stream(cmd, *, env=None, cwd=None) -> tuple[int, str]:
    """Run a long command, streaming merged stdout/stderr live and returning (returncode, full_text)."""
    merged_env = dict(os.environ if env is None else env)
    p = subprocess.Popen(
        [str(c) for c in cmd],
        cwd=str(cwd) if cwd else None,
        env=merged_env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
        bufsize=1,
    )
    chunks: list[str] = []
    assert p.stdout is not None
    for line in p.stdout:
        chunks.append(line)
        sys.stdout.write(line)
        sys.stdout.flush()
    rc = p.wait()
    return rc, "".join(chunks)


def clean_env_without_proxy() -> dict:
    env = dict(os.environ)
    for k in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "ALL_PROXY", "all_proxy"):
        env.pop(k, None)
    env["NO_PROXY"] = "127.0.0.1,localhost"
    env["no_proxy"] = "127.0.0.1,localhost"
    return env


def parse_compose_pg() -> tuple[str, list[str]]:
    image = "memtrace/pg:18"
    command: list[str] = []
    compose_path = REPO_ROOT / "docker-compose.yml"
    if compose_path.is_file():
        lines = compose_path.read_text(encoding="utf-8").splitlines()
        in_pg = False
        in_cmd = False
        for raw in lines:
            if raw.startswith("  postgres:"):
                in_pg = True
                continue
            if in_pg and re.match(r"^  [a-zA-Z0-9_-]+:\s*$", raw):
                break
            if not in_pg:
                continue
            m_img = re.match(r'^\s+image:\s*["\']?([^"\'\s#]+)', raw)
            if m_img:
                image = m_img.group(1)
            if re.match(r"^\s+command:\s*$", raw):
                in_cmd = True
                continue
            if in_cmd:
                m_item = re.match(r'^\s+-\s+(.+?)\s*$', raw)
                if m_item:
                    val = m_item.group(1).strip('"').strip("'")
                    command.append(val)
                elif raw.strip() and not raw.strip().startswith("#"):
                    in_cmd = False
    m_expr = re.fullmatch(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(:-([^}]*))?\}", image)
    if m_expr:
        image = os.environ.get(m_expr.group(1)) or (m_expr.group(3) or image)
    return os.environ.get("MEMTRACE_INTEROP_PG_IMAGE", image), command


def container_state(name: str) -> str | None:
    p = run_cmd(["docker", "inspect", "-f", "{{.Id}} {{.State.Status}}", name], check=False, timeout=20)
    if p.returncode != 0:
        return None
    return (p.stdout or "").strip()


def container_is_running(name: str) -> bool:
    st = container_state(name)
    return bool(st and st.endswith(" running"))


def cleanup_labeled_leftovers() -> None:
    p = run_cmd(["docker", "ps", "-aq", "--filter", f"label={TEST_LABEL}"], check=False, timeout=30)
    ids = [x.strip() for x in (p.stdout or "").splitlines() if x.strip()]
    if ids:
        print(f"[interop] removing leftover labeled throwaway containers: {len(ids)}")
        run_cmd(["docker", "rm", "-fv", *ids], check=False, timeout=60)


def wait_pg_ready(pg_name: str, timeout_s: int = 150) -> None:
    deadline = time.time() + timeout_s
    last_err = ""
    while time.time() < deadline:
        p = run_cmd(["docker", "exec", pg_name, "pg_isready", "-U", "postgres", "-d", "postgres"], check=False, timeout=15)
        if p.returncode == 0:
            logs = run_cmd(["docker", "logs", pg_name], check=False, timeout=20)
            combined = (logs.stdout or "") + (logs.stderr or "")
            if "database system is ready to accept connections" in combined:
                print(f"[interop] PostgreSQL container {pg_name} is ready")
                return
        last_err = p.stderr or p.stdout or ""
        time.sleep(2)
    logs = run_cmd(["docker", "logs", pg_name], check=False, timeout=20)
    raise RuntimeError(f"PostgreSQL {pg_name} not ready within {timeout_s}s: {last_err}\n{(logs.stderr or '')[-3000:]}")


def ensure_frontend_build() -> None:
    web_dir = REPO_ROOT / "web" / "personal"
    npm = shutil.which("npm")
    if not npm:
        if (web_dir / "dist" / "index.html").is_file():
            print("[interop] WARN: npm not found on host; reusing existing web/personal/dist")
            return
        raise RuntimeError("npm is required to build web/personal before embedding Personal UI")
    env = clean_env_without_proxy()
    if not (web_dir / "node_modules").is_dir():
        run_cmd([npm, "ci"], cwd=web_dir, env=env, timeout=600)
    run_cmd([npm, "run", "build"], cwd=web_dir, env=env, timeout=300)


def builder_exec_script(script: str, extra_env: dict[str, str] | None = None) -> list[str]:
    cmd = ["docker", "exec"]
    for k, v in (extra_env or {}).items():
        cmd += ["-e", f"{k}={v}"]
    cmd += [BUILDER_CONTAINER, "bash", "-lc", script]
    return cmd


BUILDER_PRELUDE = (
    "unset HTTP_PROXY HTTPS_PROXY http_proxy https_proxy ALL_PROXY all_proxy; "
    "export PATH=/usr/local/cargo/bin:/usr/local/bin:$PATH; "
)


def docker_port_host_port(pg_name: str, container_port: str = "5432") -> str:
    p = run_cmd(["docker", "port", pg_name, container_port], timeout=20)
    for line in (p.stdout or "").splitlines():
        line = line.strip()
        if line.startswith("127.0.0.1:"):
            return line.rsplit(":", 1)[1]
    first = (p.stdout or "").strip().splitlines()[0].strip()
    return first.rsplit(":", 1)[1]


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--mode", choices=["auto", "builder", "native"], default="auto")
    ap.add_argument("--skip-frontend-build", action="store_true", help="skip npm build of web/personal")
    ap.add_argument("--skip-binary-build", action="store_true", help="skip cargo build of server/personal binaries")
    args = ap.parse_args()

    run_cmd(["docker", "version"], timeout=30)

    mode = args.mode
    if mode == "auto":
        forced = os.environ.get("MEMTRACE_INTEROP_BUILDER")
        has_host_cargo = shutil.which("cargo") is not None
        if forced == "1" or (not has_host_cargo and container_is_running(BUILDER_CONTAINER)):
            mode = "builder"
        else:
            mode = "native"
    print(f"[interop] selected mode: {mode}")

    protected_before = {n: container_state(n) for n in ("memtrace-postgres", "memtrace-server")}
    print(f"[interop] protected containers before: {protected_before}")

    cleanup_labeled_leftovers()

    run_id = uuid.uuid4().hex[:8]
    pg_name = f"memtrace-interop-{run_id}"
    pg_image, pg_command = parse_compose_pg()
    print(f"[interop] throwaway PG image={pg_image} command={pg_command}")

    created_pg = False

    def _cleanup(_signum=None, _frame=None):
        nonlocal created_pg
        if created_pg:
            print(f"\n[interop] cleanup: docker rm -fv {pg_name}")
            run_cmd(["docker", "rm", "-fv", pg_name], check=False, timeout=60)
            created_pg = False

    old_sigint = signal.signal(signal.SIGINT, lambda s, f: (_cleanup(), sys.exit(130)))
    old_sigterm = signal.signal(signal.SIGTERM, lambda s, f: (_cleanup(), sys.exit(143)))

    try:
        if mode == "builder":
            if not container_is_running(BUILDER_CONTAINER):
                raise RuntimeError(f"builder container {BUILDER_CONTAINER} is not running")
            net_out = run_cmd([
                "docker", "inspect", "-f",
                "{{range $k, $v := .NetworkSettings.Networks}}{{println $k}}{{end}}",
                BUILDER_CONTAINER,
            ], timeout=20).stdout.strip().splitlines()
            networks = [n.strip() for n in net_out if n.strip()]
            if not networks:
                raise RuntimeError(f"builder container {BUILDER_CONTAINER} has no Docker networks")
            pg_network = os.environ.get("MEMTRACE_INTEROP_NETWORK", networks[0])
            print(f"[interop] builder network for throwaway PG: {pg_network}")

            if not args.skip_frontend_build:
                ensure_frontend_build()

            if not args.skip_binary_build:
                touch_script = (
                    "find /work/crates/memtrace-core /work/crates/memtrace-bundle "
                    "/work/crates/memtrace-personal /work/crates/memtrace-mtrace /work/crates/memtrace-store "
                    "/work/crates/memtrace-server /work/src -name '*.rs' -exec touch {} + 2>/dev/null || true; "
                )
                print("[interop] building Server memtrace binary inside builder...")
                run_cmd(builder_exec_script(
                    BUILDER_PRELUDE + touch_script + "CARGO_WORK_DIR=/work run-cargo.sh build --locked --bin memtrace"
                ), timeout=1800)

                print("[interop] building memtrace-personal binary inside builder...")
                run_cmd(builder_exec_script(
                    BUILDER_PRELUDE + "CARGO_WORK_DIR=/work/crates/memtrace-personal run-cargo.sh build --locked --bin memtrace-personal"
                ), timeout=1800)

            run_cmd([
                "docker", "run", "-d", "--name", pg_name,
                "--network", pg_network,
                "-p", "127.0.0.1::5432",
                "-e", "POSTGRES_USER=postgres",
                "-e", "POSTGRES_PASSWORD=postgres",
                "-e", "POSTGRES_DB=postgres",
                "--label", TEST_LABEL,
                pg_image, *pg_command,
            ], timeout=90)
            created_pg = True
            print(f"[interop] created throwaway PG {pg_name}; published at {run_cmd(['docker', 'port', pg_name, '5432'], timeout=20).stdout.strip()}")
            wait_pg_ready(pg_name)

            url_base = f"postgres://postgres:postgres@{pg_name}:5432"
            server_bin_container = "/work/target/debug/memtrace"
            resolve_check = run_cmd(builder_exec_script(f"getent hosts {pg_name} || true"), check=False, timeout=20)
            print(f"[interop] builder DNS check for {pg_name}: {(resolve_check.stdout or '').strip()}")

            test_script = (
                BUILDER_PRELUDE +
                "cd /work/crates/memtrace-personal && "
                "CARGO_WORK_DIR=/work/crates/memtrace-personal run-cargo.sh test --locked --test pg_personal_interop "
                "-- --test-threads=1 --nocapture"
            )
            rc, output = run_stream(builder_exec_script(test_script, {
                "MEMTRACE_PG_INTEROP": "1",
                "MEMTRACE_INTEROP_PG_URL_BASE": url_base,
                "MEMTRACE_INTEROP_SERVER_BIN": server_bin_container,
            }))
        else:
            if not args.skip_frontend_build:
                ensure_frontend_build()

            env = clean_env_without_proxy()
            if not args.skip_binary_build:
                print("[interop] building Server memtrace binary on host...")
                run_cmd(["cargo", "build", "--locked", "--bin", "memtrace"], cwd=REPO_ROOT, env=env, timeout=2400)
                print("[interop] building memtrace-personal binary on host...")
                run_cmd(["cargo", "build", "--manifest-path", "crates/memtrace-personal/Cargo.toml", "--locked", "--bin", "memtrace-personal"],
                        cwd=REPO_ROOT, env=env, timeout=1800)

            run_cmd([
                "docker", "run", "-d", "--name", pg_name,
                "-p", "127.0.0.1::5432",
                "-e", "POSTGRES_USER=postgres",
                "-e", "POSTGRES_PASSWORD=postgres",
                "-e", "POSTGRES_DB=postgres",
                "--label", TEST_LABEL,
                pg_image, *pg_command,
            ], timeout=90)
            created_pg = True
            wait_pg_ready(pg_name)
            host_port = docker_port_host_port(pg_name, "5432")
            print(f"[interop] throwaway PG published on host port {host_port}")

            target_dir = Path(os.environ.get("CARGO_TARGET_DIR", str(REPO_ROOT / "target")))
            server_bin_host = str(target_dir / "debug" / "memtrace")
            env.update({
                "MEMTRACE_PG_INTEROP": "1",
                "MEMTRACE_INTEROP_PG_URL_BASE": f"postgres://postgres:postgres@127.0.0.1:{host_port}",
                "MEMTRACE_INTEROP_SERVER_BIN": server_bin_host,
            })
            rc, output = run_stream(
                ["cargo", "test", "--manifest-path", "crates/memtrace-personal/Cargo.toml", "--locked",
                 "--test", "pg_personal_interop", "--", "--test-threads=1", "--nocapture"],
                env=env, cwd=REPO_ROOT,
            )

        if rc != 0:
            raise RuntimeError(f"L4 interop test process exited with non-zero status {rc}")

        missing_markers = []
        for marker in ("L4 GOLD MATRIX SUMMARY", "B-8 PASS", "C-1/C-2 PASS"):
            if marker not in output:
                missing_markers.append(marker)
        if not re.search(r"test result:\s*ok\.\s*2 passed;\s*0 failed", output):
            missing_markers.append("test result: ok. 2 passed; 0 failed")
        if missing_markers:
            raise RuntimeError(f"L4 tests did not execute fully (possible silent skip). Missing markers: {missing_markers}")

        print("\n[interop] ALL L4 PG <-> PERSONAL SQLITE INTEROP GATES PASSED (B-1..B-8, C-1/C-2).")
        return 0
    finally:
        _cleanup()
        signal.signal(signal.SIGINT, old_sigint)
        signal.signal(signal.SIGTERM, old_sigterm)
        protected_after = {n: container_state(n) for n in ("memtrace-postgres", "memtrace-server")}
        print(f"[interop] protected containers after: {protected_after}")
        for name, before in protected_before.items():
            after = protected_after.get(name)
            if before != after:
                print(f"[interop] ERROR: protected container {name} state changed: {before} -> {after}", file=sys.stderr)
                sys.exit(2)


if __name__ == "__main__":
    sys.exit(main())
