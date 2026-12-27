#!/usr/bin/env python3
"""Generate Ed25519 signing keys and mutual-pinned trust Docker Compose override files.

Produces per-instance signing key material and a compose override that mounts only that
instance's key directory read-only, pins ONLY the peer signer key_id, and keeps unsigned
imports disabled (secure default). Never edits the project's .env or running containers.

Example (local memtrace binary):
  python scripts/setup_compose_transfer_trust.py pair --out-dir ./data/compose-keys/my-pair

Example (using a running build container or one-shot docker run for keygen):
  python scripts/setup_compose_transfer_trust.py pair \
    --out-dir ./data/compose-keys/pair1 \
    --keygen-command 'docker run --rm -v {dir}:/out memtrace/server:0.1.0 keygen --out-dir /out'
"""
from __future__ import annotations

import argparse
import json
import os
import shlex
import stat
import subprocess
import sys
from pathlib import Path


def run_keygen(template: str, out_dir: Path) -> dict:
    out_dir.mkdir(parents=True, exist_ok=True)
    raw_dir = out_dir / "keygen_raw"
    raw_dir.mkdir(parents=True, exist_ok=True)
    cmd = template.replace("{dir}", shlex.quote(raw_dir.resolve().as_posix()))
    env = dict(os.environ, MSYS_NO_PATHCONV="1")
    proc = subprocess.run(cmd, shell=True, capture_output=True, text=True, env=env, timeout=120)
    if proc.returncode != 0:
        raise RuntimeError(f"keygen command failed rc={proc.returncode}: {proc.stderr.strip()}")

    priv_src = raw_dir / "ed25519-private.pem"
    pub_src = raw_dir / "ed25519-public.pem"
    if not priv_src.exists() or not pub_src.exists():
        raise RuntimeError(f"keygen did not produce expected PEM files in {raw_dir}")
    key_id = None
    stdout_txt = proc.stdout.strip()
    for line in stdout_txt.splitlines()[::-1]:
        if line.strip().startswith("{"):
            try:
                obj = json.loads(stdout_txt)
                key_id = obj.get("key_id")
                break
            except Exception:
                try:
                    obj = json.loads(line)
                    key_id = obj.get("key_id")
                    break
                except Exception:
                    continue
    if not key_id:
        raise RuntimeError(f"could not parse key_id from keygen stdout: {stdout_txt[:300]}")

    priv_dst = out_dir / "signing.pem"
    pub_dst = out_dir / "public.pem"
    priv_dst.write_bytes(priv_src.read_bytes())
    pub_dst.write_bytes(pub_src.read_bytes())

    # Container runs as uid 10001. Try restrictive 0640 + group 10001; fall back to 0644 if chown not permitted.
    if os.name == "posix":
        os.chmod(out_dir, 0o755)
        os.chmod(pub_dst, 0o644)
        try:
            os.chmod(priv_dst, 0o640)
            os.chown(priv_dst, -1, 10001)
        except (PermissionError, OSError):
            os.chmod(priv_dst, 0o644)
    return {"key_id": key_id, "private_file": str(priv_dst), "public_file": str(pub_dst)}


def write_override(out_dir: Path, container_mount_base: str, peer_key_ids: list[str]) -> Path:
    mount_dir = (out_dir.resolve()).as_posix()
    ctr_dir = f"{container_mount_base.rstrip('/')}/{out_dir.name}"
    pinned = ",".join(peer_key_ids)
    yml = f"""services:
  memtrace:
    volumes:
      - {json.dumps(mount_dir + ':' + ctr_dir + ':ro')}
    environment:
      MEMTRACE_SIGNING_KEY_FILE: {json.dumps(ctr_dir + '/signing.pem')}
      MEMTRACE_PINNED_SIGNER_KEY_IDS: {json.dumps(pinned)}
      MEMTRACE_ALLOW_UNSIGNED_IMPORT: 'false'
      MEMTRACE_TRANSFER_ALLOW_PRIVATE_HTTP: 'true'
"""
    path = out_dir / "compose.override.yml"
    path.write_text(yml, encoding="utf-8", newline="\n")
    return path


def cmd_pair(args) -> int:
    root = Path(args.out_dir)
    a_dir = root / "a"
    b_dir = root / "b"
    a_info = run_keygen(args.keygen_command, a_dir)
    b_info = run_keygen(args.keygen_command, b_dir)
    a_ov = write_override(a_dir, args.container_mount_base, [b_info["key_id"]])
    b_ov = write_override(b_dir, args.container_mount_base, [a_info["key_id"]])
    print(json.dumps({
        "a_key_id": a_info["key_id"],
        "b_key_id": b_info["key_id"],
        "a_override": a_ov.as_posix(),
        "b_override": b_ov.as_posix(),
        "a_public_key_file": str((a_dir / "public.pem").resolve()),
        "b_public_key_file": str((b_dir / "public.pem").resolve()),
    }, indent=2))
    return 0


def cmd_init(args) -> int:
    out_dir = Path(args.out_dir) / args.name
    info = run_keygen(args.keygen_command, out_dir)
    peers = [p.strip() for p in args.peer_key_id.split(",") if p.strip()] if args.peer_key_id else []
    ov = write_override(out_dir, args.container_mount_base, peers)
    print(json.dumps({
        "key_id": info["key_id"],
        "override": ov.as_posix(),
        "public_key_file": str((out_dir / "public.pem").resolve()),
    }, indent=2))
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)

    common_cmd = 'memtrace keygen --out-dir {dir}'
    p_pair = sub.add_parser("pair", help="Generate two instances A and B with mutual pinned trust overrides")
    p_pair.add_argument("--out-dir", default="./data/compose-keys/pair")
    p_pair.add_argument("--container-mount-base", default="/etc/memtrace-keys")
    p_pair.add_argument("--keygen-command", default=common_cmd, help="Keygen command template containing {dir} placeholder")
    p_pair.set_defaults(fn=cmd_pair)

    p_init = sub.add_parser("init", help="Generate one named instance key directory and override")
    p_init.add_argument("--name", required=True)
    p_init.add_argument("--out-dir", default="./data/compose-keys")
    p_init.add_argument("--peer-key-id", default="", help="Comma-separated trusted peer key_ids to pin")
    p_init.add_argument("--container-mount-base", default="/etc/memtrace-keys")
    p_init.add_argument("--keygen-command", default=common_cmd, help="Keygen command template containing {dir} placeholder")
    p_init.set_defaults(fn=cmd_init)

    args = ap.parse_args()
    return args.fn(args)


if __name__ == "__main__":
    sys.exit(main())
