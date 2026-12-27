#!/usr/bin/env python3
"""Walk through docs/personal-edition/operations-and-recovery.md step-by-step in isolated temp dirs.

Treats the manual as an executable runbook ("follow the documented commands literally"):
  - Precreates a personal library and an online-style snapshot under `<dir>/backups/backup-*.db`.
  - Step 1: full directory copy rescue-backup (`shutil.copytree` equivalent of `cp -a`).
  - Step 2: `doctor` and `doctor --restore-check <backup>` checks (`ok: true`).
  - Step 3 Method A: copy backup as `new-personal-data/memory.db`, run `init` + `doctor`, verify all
    pre-snapshot test memories are readable via `mcp --stdio` recall.
  - Step 3 Method B: while a `serve` process is running on the library, `restore --from` MUST be
    refused (`MTX-DATABASE-IN-USE`); after stopping `serve`, `restore --from` succeeds, removes
    post-snapshot writes, preserves pre-snapshot data and creates `backups/pre-restore-*.db`.
  - Step 4: break one `search_docs` entry, run `rebuild-indexes`, verify BM25 finds it again.
  - Step 5: delete vectors, run `reembed --offline-hash`, verify `ok` and `jobs_remaining == 0`.
  - Section 4: run `serve` in background and verify `auth-url` returns a working pairing URL.
  - Section 7.2: baseline `export` (lazy key creation), move old `keys/ed25519-*.pem` out of `keys/`,
    rotate twice verifying three distinct `signer_key_id`s and fresh PEM files, verify `trust` lists
    the current key and `trust --remove <old_kid>` revokes the old fingerprint.

Usage:
  python scripts/verify-personal-ops-manual.py --bin /path/to/memtrace-personal
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime, timezone
from pathlib import Path


def clean_env() -> dict:
    env = dict(os.environ)
    for k in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "ALL_PROXY", "all_proxy"):
        env.pop(k, None)
    env["NO_PROXY"] = "127.0.0.1,localhost"
    env["no_proxy"] = "127.0.0.1,localhost"
    return env


def run_cli(bin_p: Path, data_dir: Path | str, args: list[str], expect_ok: bool = True) -> dict:
    cmd = [str(bin_p), "--data-dir", str(data_dir)] + args
    p = subprocess.run(cmd, capture_output=True, env=clean_env(), timeout=180)
    out = p.stdout.decode("utf-8", errors="replace")
    err = p.stderr.decode("utf-8", errors="replace")
    if expect_ok and p.returncode != 0:
        raise AssertionError(f"manual command failed rc={p.returncode}: {' '.join(cmd)}\nstdout={out}\nstderr={err}")
    if not expect_ok:
        return {"rc": p.returncode, "stdout": out, "stderr": err}
    return json.loads(out)


def mcp_call_seq(bin_p: Path, data_dir: Path | str, requests: list[dict], extra_flags: list[str] | None = None) -> list[dict]:
    cmd = [str(bin_p), "--data-dir", str(data_dir)] + (extra_flags or []) + ["mcp", "--stdio"]
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=clean_env())
    results: list[dict] = []
    try:
        rid = 1
        for r in requests:
            msg = {"jsonrpc": "2.0", "id": rid, "method": "tools/call", "params": {"name": r["tool"], "arguments": r["args"]}}
            p.stdin.write((json.dumps(msg, ensure_ascii=False) + "\n").encode("utf-8"))
            p.stdin.flush()
            while True:
                line = p.stdout.readline()
                if not line:
                    raise RuntimeError("stdio closed while waiting response: " + p.stderr.read().decode("utf-8", errors="replace"))
                m = json.loads(line.decode("utf-8"))
                if m.get("id") == rid:
                    results.append(m.get("result", m))
                    break
            rid += 1
        p.stdin.close()
        rc = p.wait(timeout=20)
        assert rc == 0, f"mcp stdio exited {rc}"
    finally:
        if p.poll() is None:
            p.kill()
            p.wait()
    return results


def mcp_recall_texts(bin_p: Path, data_dir: Path | str, query: str) -> list[str]:
    # Standard MCP client sequence with initialize handshake.
    cmd = [str(bin_p), "--data-dir", str(data_dir), "mcp", "--stdio"]
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=clean_env())
    texts: list[str] = []
    try:
        def send(o):
            p.stdin.write((json.dumps(o, ensure_ascii=False) + "\n").encode("utf-8"))
            p.stdin.flush()
        def wait_id(want: int):
            while True:
                line = p.stdout.readline()
                if not line:
                    raise RuntimeError("stdio closed: " + p.stderr.read().decode("utf-8", errors="replace"))
                m = json.loads(line.decode("utf-8"))
                if m.get("id") == want:
                    return m
        send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "manual-verify", "version": "1"}}})
        wait_id(1)
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        send({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "memtrace_recall", "arguments": {"query": query, "channels": ["bm25"], "top_k": 20}}})
        res = wait_id(2)["result"]
        for item in res.get("structuredContent", {}).get("results", []):
            if isinstance(item.get("text"), str):
                texts.append(item["text"])
        if not texts:
            for c in res.get("content", []):
                if c.get("type") == "text" and query in c.get("text", ""):
                    texts.append(c["text"])
        p.stdin.close()
        p.wait(timeout=15)
    finally:
        if p.poll() is None:
            p.kill()
            p.wait()
    return texts


def make_snapshot(src_root: Path) -> Path:
    backups = src_root / "backups"
    backups.mkdir(parents=True, exist_ok=True)
    stamp = datetime.now(timezone.utc).strftime("%Y%m%d-%H%M%S")
    dest = backups / f"backup-{stamp}-man1.db"
    if dest.exists():
        dest.unlink()
    s = sqlite3.connect(str(src_root / "memory.db"))
    d = sqlite3.connect(str(dest))
    s.backup(d)
    d.close()
    s.close()
    return dest


def seed_library(bin_p: Path, root: Path, prefix: str, count: int) -> list[str]:
    run_cli(bin_p, root, ["init"])
    markers = [f"{prefix}_MEMORY_MARKER_{i:02d}" for i in range(count)]
    calls = [{"tool": "memtrace_remember", "args": {"kind": "episode", "content": f"{m} 星桥运维手册验证记忆正文第 {i} 条"}} for i, m in enumerate(markers)]
    # Use mcp_call_seq after an initialize handshake wrapper.
    cmd = [str(bin_p), "--data-dir", str(root), "mcp", "--stdio"]
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=clean_env())
    try:
        def send(o):
            p.stdin.write((json.dumps(o, ensure_ascii=False) + "\n").encode("utf-8"))
            p.stdin.flush()
        def wait_id(want: int):
            while True:
                m = json.loads(p.stdout.readline().decode("utf-8"))
                if m.get("id") == want:
                    return m
        send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "seed", "version": "1"}}})
        wait_id(1)
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        for idx, c in enumerate(calls, start=2):
            send({"jsonrpc": "2.0", "id": idx, "method": "tools/call", "params": {"name": c["tool"], "arguments": c["args"]}})
            r = wait_id(idx)["result"]
            assert not r.get("isError"), f"seed remember failed: {r}"
        p.stdin.close()
        assert p.wait(timeout=20) == 0
    finally:
        if p.poll() is None:
            p.kill()
            p.wait()
    return markers


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    args = ap.parse_args()
    bin_p = Path(args.bin).resolve()
    assert bin_p.is_file(), f"binary missing: {bin_p}"

    base = Path(tempfile.mkdtemp(prefix="mt-ops-manual-verify-"))
    steps_passed: list[str] = []
    try:
        lib = base / "main-lib"
        pre_markers = seed_library(bin_p, lib, "PRE_SNAPSHOT", 6)

        # Pre-snapshot online snapshot under backups/.
        snap_db = make_snapshot(lib)
        print("[manual] snapshot created:", snap_db.name)

        # Add a post-snapshot episode to main-lib (should be rolled back by restore to this snapshot).
        seed_extra_markers = ["POST_SNAPSHOT_EXTRA_DIRTY_01"]
        cmd = [str(bin_p), "--data-dir", str(lib), "mcp", "--stdio"]
        p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=clean_env())
        try:
            p.stdin.write(b'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"p","version":"1"}}}\n')
            p.stdin.flush()
            while json.loads(p.stdout.readline().decode("utf-8")).get("id") != 1:
                pass
            p.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
            p.stdin.write((json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "memtrace_remember", "arguments": {"kind": "episode", "content": seed_extra_markers[0]}}}) + "\n").encode("utf-8"))
            p.stdin.flush()
            while json.loads(p.stdout.readline().decode("utf-8")).get("id") != 2:
                pass
            p.stdin.close()
            p.wait(timeout=15)
        finally:
            if p.poll() is None:
                p.kill()
                p.wait()

        # === Section 3 Step 1: full directory rescue backup ===
        rescue_copy = Path(str(lib) + ".rescue-backup")
        shutil.copytree(lib, rescue_copy)
        assert (rescue_copy / "memory.db").is_file(), "rescue-backup must contain memory.db"
        steps_passed.append("Step 1: rescue full-directory copy")

        # === Section 3 Step 2: doctor and doctor --restore-check ===
        d1 = run_cli(bin_p, lib, ["doctor"])
        assert d1["ok"] is True and d1["quick_check"] == "ok"
        d2 = run_cli(bin_p, lib, ["doctor", "--restore-check", str(snap_db)])
        assert d2["ok"] is True, f"restore-check on snapshot failed: {d2}"
        steps_passed.append("Step 2: doctor + doctor --restore-check")

        # === Section 3 Step 3 Method A: restore into a brand-new data directory ===
        new_dir = base / "new-personal-data"
        new_dir.mkdir(parents=True)
        shutil.copy2(snap_db, new_dir / "memory.db")
        init_rep = run_cli(bin_p, new_dir, ["init"])
        assert init_rep["status"] == "ok"
        doc_new = run_cli(bin_p, new_dir, ["doctor"])
        assert doc_new["ok"] is True
        for m in pre_markers:
            found = mcp_recall_texts(bin_p, new_dir, m)
            assert any(m in t for t in found), f"restored new-dir library missing pre-snapshot memory {m}"
        assert not any("POST_SNAPSHOT_EXTRA_DIRTY_01" in t for t in mcp_recall_texts(bin_p, new_dir, "POST_SNAPSHOT_EXTRA_DIRTY_01")), "post-snapshot dirty row must not exist in snapshot restore"
        steps_passed.append("Step 3 Method A: restore to new directory reads all pre-snapshot data")

        # === Section 3 Method B: restore --from refuses while serve is running ===
        sk = socket.socket()
        sk.bind(("127.0.0.1", 0))
        free_srv_port = sk.getsockname()[1]
        sk.close()
        serve_log = open(base / "serve.log", "w", encoding="utf-8")
        srv = subprocess.Popen([str(bin_p), "--data-dir", str(lib), "serve", "--listen", f"127.0.0.1:{free_srv_port}", "--no-browser"],
                               stdout=serve_log, stderr=subprocess.STDOUT, env=clean_env())
        try:
            time.sleep(2.0)
            busy = run_cli(bin_p, lib, ["restore", "--from", str(snap_db)], expect_ok=False)
            combined = busy["stdout"] + busy["stderr"]
            assert busy["rc"] != 0 and "MTX-DATABASE-IN-USE" in combined, f"restore while serve running must fail with MTX-DATABASE-IN-USE: rc={busy['rc']} {combined[:600]}"
            steps_passed.append("Method B: restore refused with MTX-DATABASE-IN-USE while serve is running")

            # Also verify auth-url from running serve (Section 4).
            au = run_cli(bin_p, lib, ["auth-url"])
            u = au["url"]
            assert u.startswith(f"http://127.0.0.1:{free_srv_port}/#t="), f"auth-url unexpected: {u}"
            ticket = u.split("#t=", 1)[1]
            base_url = f"http://127.0.0.1:{free_srv_port}"
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
            req = urllib.request.Request(base_url + "/papi/auth/pair", data=json.dumps({"ticket": ticket}).encode("utf-8"),
                                         headers={"Content-Type": "application/json", "Origin": base_url}, method="POST")
            with opener.open(req, timeout=5) as r:
                assert r.status == 200
            steps_passed.append("Section 4: auth-url returns working one-time pairing ticket")
        finally:
            srv.terminate()
            try:
                srv.wait(timeout=8)
            except subprocess.TimeoutExpired:
                srv.kill()
                srv.wait()
            serve_log.close()

        # Now restore --from on stopped library must succeed and keep safety pre-restore backup.
        rec = run_cli(bin_p, lib, ["restore", "--from", str(snap_db)])
        assert rec.get("ok", True) is not False, f"restore failed: {rec}"
        pre_restorations = list((lib / "backups").glob("pre-restore-*.db"))
        assert pre_restorations, "pre-restore-* safety backup must exist after restore"
        for m in pre_markers:
            assert any(m in t for t in mcp_recall_texts(bin_p, lib, m)), f"in-place restored library missing {m}"
        assert not any("POST_SNAPSHOT_EXTRA_DIRTY_01" in t for t in mcp_recall_texts(bin_p, lib, "POST_SNAPSHOT_EXTRA_DIRTY_01")), "post-snapshot row still present after restore"
        steps_passed.append("Method B: in-place restore after stopping serve succeeds with pre-restore backup")

        # === Section 3 Step 4: rebuild-indexes ===
        conn = sqlite3.connect(str(lib / "memory.db"))
        conn.execute("DELETE FROM search_docs WHERE item_kind='episode' AND rowid IN (SELECT rowid FROM search_docs WHERE item_kind='episode' LIMIT 3)")
        conn.commit()
        conn.close()
        rb = run_cli(bin_p, lib, ["rebuild-indexes"])
        assert rb["fts_rebuilt"] is True and rb["quick_check"] == "ok" and rb["ok"] is True
        for m in pre_markers:
            assert any(m in t for t in mcp_recall_texts(bin_p, lib, m)), f"episode {m} not searchable after rebuild-indexes"
        steps_passed.append("Step 4: rebuild-indexes restores broken FTS index")

        # === Section 3 Step 5: reembed --offline-hash ===
        conn = sqlite3.connect(str(lib / "memory.db"))
        conn.execute("DELETE FROM embeddings")
        conn.commit()
        conn.close()
        reemb = run_cli(bin_p, lib, ["reembed", "--offline-hash"])
        assert reemb["ok"] is True and reemb["jobs_remaining"] == 0 and reemb["vector_rows"] > 0, f"reembed result: {reemb}"
        steps_passed.append("Step 5: reembed --offline-hash fills missing vectors")

        # === Section 7.2 key rotation ===
        exp_before = run_cli(bin_p, lib, ["export", "--out", str(base / "before-key-rotation.mtrace")])
        old_kid = exp_before["signer_key_id"]
        assert (lib / "keys" / "ed25519-private.pem").is_file(), "first export must materialize ed25519 PEM files"

        old_keys_dir = base / "saved-old-keys"
        old_keys_dir.mkdir()
        shutil.move(str(lib / "keys" / "ed25519-private.pem"), str(old_keys_dir / "ed25519-private.pem"))
        shutil.move(str(lib / "keys" / "ed25519-public.pem"), str(old_keys_dir / "ed25519-public.pem"))
        exp_after = run_cli(bin_p, lib, ["export", "--out", str(base / "after-key-rotation.mtrace")])
        new_kid = exp_after["signer_key_id"]
        assert new_kid != old_kid, "moving old PEMs out of keys/ must generate a fresh key pair"
        # Rotate once more so a third distinct key_id is produced.
        shutil.move(str(lib / "keys" / "ed25519-private.pem"), str(old_keys_dir / "second-private.pem"))
        shutil.move(str(lib / "keys" / "ed25519-public.pem"), str(old_keys_dir / "second-public.pem"))
        exp_after2 = run_cli(bin_p, lib, ["export", "--out", str(base / "after-key-rotation-2.mtrace")])
        new_kid2 = exp_after2["signer_key_id"]
        assert len({old_kid, new_kid, new_kid2}) == 3, "key rotation must generate distinct key_id on every rotation"
        assert (lib / "keys" / "ed25519-private.pem").is_file() and (lib / "keys" / "ed25519-public.pem").is_file()
        trust_list = run_cli(bin_p, lib, ["trust"])
        trusted_kids = [it["key_id"] for it in trust_list["trusted"]]
        assert new_kid2 in trusted_kids, f"new self signer {new_kid2} must be in trust list"
        trust_rm = run_cli(bin_p, lib, ["trust", "--remove", old_kid])
        assert old_kid not in [it["key_id"] for it in trust_rm["trusted"]], "trust --remove must remove old fingerprint"
        steps_passed.append("Section 7.2: key rotation generates distinct key_id, trust lists new key, trust --remove revokes old key")

        print(json.dumps({
            "status": "ok",
            "manual_steps_verified": steps_passed,
            "total_checks": len(steps_passed),
        }, ensure_ascii=False, indent=2))
        return 0
    finally:
        shutil.rmtree(base, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
