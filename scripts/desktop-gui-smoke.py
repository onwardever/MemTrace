#!/usr/bin/env python3
"""Desktop shell (Tauri 2) end-to-end GUI smoke test for MemTrace Personal on Linux.

Covers (all real, no mocks):
  1. Window creation with expected title on X11 (`xdotool` window tree lookup).
  2. Embedded WebView loads our loopback `ui_url` and completes `#t=` pairing so that
     real X11 keyboard typing into the quick-record box followed by Ctrl+Enter persists
     an episode into SQLite `memory.db`.
  3. Single-instance behavior: launching a second process with the same data dir exits
     on its own while the first instance stays alive and no duplicate window appears.
  4. Screenshot capture for visual inspection (`--screenshot <path>`).
  5. Graceful close via WM_DELETE_WINDOW (`xdotool windowclose`): process exits with 0,
     WAL is truncated to 0 bytes, `desktop.lock` and `session.lock` can be locked again,
     and the typed memory is durable on disk.

Usage on Linux (re-execs itself inside xvfb-run + dbus-run-session when no DISPLAY is set):
  python3 scripts/desktop-gui-smoke.py --bin desktop/src-tauri/target/debug/memtrace-personal-desktop \
      --screenshot /tmp/personal-desktop.png
"""
from __future__ import annotations

import argparse
import fcntl
import http.cookiejar
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path


def clean_gui_env() -> dict:
    env = dict(os.environ)
    for k in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "ALL_PROXY", "all_proxy"):
        env.pop(k, None)
    env["NO_PROXY"] = "127.0.0.1,localhost"
    env["no_proxy"] = "127.0.0.1,localhost"
    # Software rendering inside containers / CI Xvfb (avoid DMA-BUF / GPU compositor failures).
    env.setdefault("WEBKIT_DISABLE_DMABUF_RENDERER", "1")
    env.setdefault("WEBKIT_DISABLE_COMPOSITING_MODE", "1")
    return env


def run_out(cmd: list[str], env: dict | None = None, timeout: int = 15) -> str:
    p = subprocess.run(cmd, capture_output=True, text=True, env=env, timeout=timeout)
    return (p.stdout or "") + (p.stderr or "")


def find_window_ids(title: str, env: dict) -> list[str]:
    out = run_out(["xdotool", "search", "--name", title], env=env)
    return [x.strip() for x in out.splitlines() if x.strip().isdigit()]


def send_wm_delete_window(win_id_str: str) -> None:
    """Send standard ICCCM WM_DELETE_WINDOW ClientMessage directly via libX11.

    Works reliably even on bare Xvfb without a window manager (where `xdotool windowclose`
    would otherwise call XDestroyWindow directly and bypass CloseRequested).
    """
    import ctypes

    x11 = ctypes.cdll.LoadLibrary("libX11.so.6")
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
    x11.XInternAtom.restype = ctypes.c_ulong
    x11.XSendEvent.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_long, ctypes.c_void_p]
    x11.XSendEvent.restype = ctypes.c_int
    x11.XFlush.argtypes = [ctypes.c_void_p]
    x11.XCloseDisplay.argtypes = [ctypes.c_void_p]

    dpy = x11.XOpenDisplay(None)
    assert dpy, "XOpenDisplay failed in send_wm_delete_window"
    try:
        wm_protocols = x11.XInternAtom(dpy, b"WM_PROTOCOLS", 0)
        wm_delete = x11.XInternAtom(dpy, b"WM_DELETE_WINDOW", 0)
        # XClientMessageEvent layout on 64-bit Linux (offsets verified for x86_64 glibc X11).
        ev = (ctypes.c_long * 24)()  # 192-byte XEvent union storage
        ctypes.c_int.from_buffer(ev, 0).value = 33  # ClientMessage
        ctypes.c_void_p.from_buffer(ev, 24).value = dpy  # display ptr at offset 24
        ctypes.c_ulong.from_buffer(ev, 32).value = int(win_id_str)  # window
        ctypes.c_ulong.from_buffer(ev, 40).value = wm_protocols  # message_type
        ctypes.c_int.from_buffer(ev, 48).value = 32  # format = 32
        ctypes.c_long.from_buffer(ev, 56).value = wm_delete  # data.l[0]
        ctypes.c_long.from_buffer(ev, 64).value = 0  # data.l[1] (CurrentTime)
        rc = x11.XSendEvent(dpy, ctypes.c_ulong(int(win_id_str)), 0, 0, ctypes.byref(ev))
        assert rc != 0, "XSendEvent WM_DELETE_WINDOW returned 0"
        x11.XFlush(dpy)
    finally:
        x11.XCloseDisplay(dpy)


def query_episode_contents(db_path: Path) -> list[str]:
    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=3)
    try:
        rows = conn.execute("SELECT content_json FROM episodes WHERE erased_at IS NULL").fetchall()
        out = []
        for (cj,) in rows:
            if not cj:
                continue
            try:
                v = json.loads(cj)
                if isinstance(v, dict) and isinstance(v.get("inline_text"), str):
                    out.append(v["inline_text"])
                elif isinstance(v, str):
                    out.append(v)
            except Exception:
                pass
        return out
    finally:
        conn.close()


def run_desktop_http_self_check(port: int, data_dir: Path) -> dict:
    base = f"http://127.0.0.1:{port}"
    token = (data_dir / "server_token").read_text(encoding="utf-8").strip()
    no_cookie = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    invite_req = urllib.request.Request(
        f"{base}/papi/auth/invite",
        data=b"{}",
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {token}",
            "x-memtrace-local": "1",
            "Origin": base,
        },
    )
    with no_cookie.open(invite_req, timeout=10) as r:
        invite = json.loads(r.read().decode("utf-8"))
    url = invite.get("url", "")
    assert "#t=" in url, f"invite response missing #t= url: {invite}"
    fresh_ticket = url.split("#t=", 1)[1].strip()

    cj = http.cookiejar.CookieJar()
    authed = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPCookieProcessor(cj))
    pair_req = urllib.request.Request(
        f"{base}/papi/auth/pair",
        data=json.dumps({"ticket": fresh_ticket}).encode("utf-8"),
        method="POST",
        headers={"Content-Type": "application/json", "Origin": base},
    )
    with authed.open(pair_req, timeout=10) as r:
        pair_res = json.loads(r.read().decode("utf-8"))
    assert pair_res.get("ok") is True, f"pair failed: {pair_res}"

    out = {}
    for label, payload in (("rw", {}), ("read_only", {"read_only": True})):
        req = urllib.request.Request(
            f"{base}/papi/mcp-config/self-check",
            data=json.dumps(payload).encode("utf-8"),
            method="POST",
            headers={
                "Content-Type": "application/json",
                "x-memtrace-local": "1",
                "Origin": base,
                "sec-fetch-site": "same-origin",
            },
        )
        with authed.open(req, timeout=30) as r:
            res = json.loads(r.read().decode("utf-8"))
        assert res.get("ok") is True, f"desktop HTTP self-check ({label}) failed: {json.dumps(res, ensure_ascii=False)}"
        assert res.get("tool_count") == 12, f"self-check tool_count != 12: {res.get('tool_count')}"
        assert "memtrace-personal-desktop" in str(res.get("command", "")), (
            f"self-check command does not point to desktop binary: {res.get('command')}"
        )
        out[label] = {
            "ok": True,
            "tool_count": res["tool_count"],
            "elapsed_ms": res.get("elapsed_ms"),
            "command": res.get("command"),
        }
    return out


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--screenshot", default=None)
    ap.add_argument("--data-dir", default=None)
    ap.add_argument("--inner", action="store_true", help=argparse.SUPPRESS)
    args = ap.parse_args()

    if sys.platform != "linux":
        print("desktop-gui-smoke currently implements X11/Xvfb checks on Linux", file=sys.stderr)
        return 2

    if not args.inner:
        if not shutil.which("xvfb-run") or not shutil.which("xdotool"):
            print("xvfb-run and xdotool are required on Linux for desktop GUI smoke", file=sys.stderr)
            return 2
        inner_cmd = [sys.executable, str(Path(__file__).resolve()), "--bin", args.bin]
        if args.screenshot:
            inner_cmd += ["--screenshot", args.screenshot]
        if args.data_dir:
            inner_cmd += ["--data-dir", args.data_dir]
        inner_cmd.append("--inner")
        wrapper = ["xvfb-run", "-a", "-s", "-screen 0 1440x960x24"]
        if shutil.which("dbus-run-session"):
            wrapper += ["dbus-run-session", "--"]
        p = subprocess.run(wrapper + inner_cmd, timeout=180)
        return p.returncode

    bin_path = Path(args.bin).resolve()
    assert bin_path.is_file(), f"desktop binary not found: {bin_path}"

    tmp_root = Path(args.data_dir).resolve() if args.data_dir else Path(tempfile.mkdtemp(prefix="mt-desktop-gui-"))
    tmp_root.mkdir(parents=True, exist_ok=True)
    data_dir = tmp_root / "data"
    data_dir.mkdir(parents=True, exist_ok=True)
    ticket = "desktop-gui-smoke-ticket-77a1b2c3"
    title = "MemTrace Personal · 个人记忆"
    marker = "DESKTOP_GUI_SMOKE_UNIQUE_9917"

    env = clean_gui_env()
    env["DISPLAY"] = os.environ.get("DISPLAY", "")
    assert env["DISPLAY"], "DISPLAY must be set inside xvfb-run inner mode"

    log_path = tmp_root / "desktop-instance.log"
    log_f = open(log_path, "w", encoding="utf-8")
    p1 = subprocess.Popen([str(bin_path), "--data-dir", str(data_dir), "--pair-ticket", ticket],
                          env=env, stdout=log_f, stderr=subprocess.STDOUT)

    try:
        # Wait for embedded HTTP server and window creation.
        deadline = time.time() + 40
        port = None
        while time.time() < deadline:
            if p1.poll() is not None:
                raise RuntimeError(f"desktop process exited early rc={p1.returncode}; log:\n{log_path.read_text(errors='replace')}")
            sj = data_dir / "server.json"
            if sj.is_file():
                try:
                    port = json.loads(sj.read_text())["port"]
                    break
                except Exception:
                    pass
            time.sleep(0.25)
        assert port, "server.json with port not written in time"

        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        deadline = time.time() + 15
        while time.time() < deadline:
            try:
                with opener.open(f"http://127.0.0.1:{port}/healthz", timeout=2) as r:
                    if r.status == 200:
                        break
            except Exception:
                time.sleep(0.25)
        else:
            raise RuntimeError("embedded HTTP server did not become healthy")

        # Wait for X11 window to appear.
        win_ids: list[str] = []
        deadline = time.time() + 20
        while time.time() < deadline:
            win_ids = find_window_ids(title, env)
            if win_ids:
                break
            time.sleep(0.5)
        assert win_ids, f"X11 window with title '{title}' not found; desktop log:\n{log_path.read_text(errors='replace')}"
        win_id = win_ids[0]

        wname = run_out(["xdotool", "getwindowname", win_id], env=env).strip()
        assert wname == title, f"unexpected window name: {wname!r}"

        # Poll for desktop-window.json: X11 window maps slightly before WebviewWindowBuilder::build()
        # returns on GTK main thread and the diagnostics JSON is written right after build().
        dwj = None
        dwj_path = data_dir / "desktop-window.json"
        dwj_deadline = time.time() + 10.0
        while time.time() < dwj_deadline:
            if dwj_path.is_file():
                try:
                    cand = json.loads(dwj_path.read_text(encoding="utf-8"))
                    if cand.get("port") == port:
                        dwj = cand
                        break
                except Exception:
                    pass
            time.sleep(0.1)
        assert dwj is not None, "desktop-window.json was not written within 10s after window mapped"
        assert dwj["port"] == port and dwj["loaded_url"].startswith(f"http://127.0.0.1:{port}/#t="), f"unexpected desktop-window.json: {dwj}"

        # Give WebKit time to load axum UI and exchange #t= ticket for HttpOnly cookie.
        time.sleep(4.0)

        # Focus the window, click into the quick-record textarea area, type ASCII marker and press Ctrl+Enter.
        run_out(["xdotool", "windowactivate", "--sync", win_id], env=env)
        time.sleep(0.5)
        # Window geometry from xwininfo root tree to compute safe interior click point (top-left of editor box).
        eval_out = run_out(["xwininfo", "-id", win_id], env=env)
        abs_x = abs_y = 0
        width = 1200
        for line in eval_out.splitlines():
            if "Absolute upper-left X:" in line:
                abs_x = int(line.split(":")[1].strip())
            elif "Absolute upper-left Y:" in line:
                abs_y = int(line.split(":")[1].strip())
            elif "Width:" in line:
                width = int(line.split(":")[1].strip())
        # Click in the main card textarea area (below header, left side).
        click_x = abs_x + int(min(width, 1000) * 0.28)
        click_y = abs_y + 175
        run_out(["xdotool", "mousemove", str(click_x), str(click_y), "click", "1"], env=env)
        time.sleep(0.3)
        run_out(["xdotool", "type", "--delay", "12", f"{marker} typed inside real Tauri WebView window"], env=env)
        time.sleep(0.4)
        run_out(["xdotool", "key", "ctrl+Return"], env=env)
        time.sleep(2.5)

        contents = query_episode_contents(data_dir / "memory.db")
        typed_saved = any(marker in c for c in contents)
        print(f"[gui-smoke] episode persisted after WebView typing + Ctrl+Enter: {typed_saved} (episodes in DB: {len(contents)})")
        assert typed_saved, f"typed memory not found in SQLite; desktop log tail:\n{log_path.read_text(errors='replace')[-2000:]}"

        # Exercise the exact HTTP backend behind the UI "一键测试本机 stdio 挂载" button while the
        # GUI holds the database open; it spawns current_exe with `mcp --stdio` on the same data dir.
        self_check_res = run_desktop_http_self_check(port, data_dir)
        print(f"[gui-smoke] running-GUI HTTP stdio self-check passed: {json.dumps(self_check_res, ensure_ascii=False)}")

        # Second launch with the same data directory must trigger single-instance and exit without duplicating windows.
        p2 = subprocess.Popen([str(bin_path), "--data-dir", str(data_dir)], env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        try:
            p2_out, _ = p2.communicate(timeout=15)
            p2_rc = p2.returncode
        except subprocess.TimeoutExpired:
            p2.kill()
            p2.communicate()
            raise AssertionError("second desktop instance did not exit within 15s (single-instance not effective)")
        assert p1.poll() is None, "first desktop instance must remain alive after second launch"
        time.sleep(1.0)
        win_ids_after = find_window_ids(title, env)
        print(f"[gui-smoke] single-instance: second exit code={p2_rc}, first alive=True, window count={len(win_ids_after)}")
        assert p2_rc == 0, f"second instance expected clean exit code 0, got {p2_rc}: {p2_out.decode('utf-8', errors='replace')}"
        assert len(win_ids_after) == 1, f"expected exactly 1 main window after second launch, got {win_ids_after}"

        # Screenshot before close.
        shot_path = Path(args.screenshot).resolve() if args.screenshot else (tmp_root / "desktop-gui.png")
        shot_path.parent.mkdir(parents=True, exist_ok=True)
        run_out(["scrot", str(shot_path)], env=env, timeout=20)
        assert shot_path.is_file() and shot_path.stat().st_size > 1000, "screenshot file missing or empty"
        print(f"[gui-smoke] screenshot saved: {shot_path}")

        # Trigger graceful close via standard ICCCM WM_DELETE_WINDOW (drives real CloseRequested handler).
        send_wm_delete_window(win_id)
        rc = p1.wait(timeout=25)
        assert rc == 0, f"desktop process exited with {rc} after graceful close request; log:\n{log_path.read_text(errors='replace')[-2000:]}"
        time.sleep(0.5)

        wal = data_dir / "memory.db-wal"
        wal_size = wal.stat().st_size if wal.exists() else 0
        assert wal_size == 0, f"WAL must be checkpointed to 0 bytes on graceful exit, got {wal_size}"

        # Verify data-dir lock and session.lock can both be re-acquired immediately.
        with open(data_dir / "desktop.lock", "r+") as f:
            fcntl.flock(f.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(f.fileno(), fcntl.LOCK_UN)
        with open(data_dir / "session.lock", "r+") as f:
            fcntl.flock(f.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(f.fileno(), fcntl.LOCK_UN)

        # Durable data after reopening fresh DB connection.
        contents_final = query_episode_contents(data_dir / "memory.db")
        assert any(marker in c for c in contents_final), "persisted episode missing after graceful shutdown"

        print(json.dumps({
            "status": "ok",
            "window_title": wname,
            "webview_pairing_and_typing_persisted": True,
            "http_stdio_self_check_while_gui_running": self_check_res,
            "single_instance_second_exit_code": p2_rc,
            "graceful_close_exit_code": rc,
            "wal_size_after_shutdown": wal_size,
            "all_locks_released": True,
            "screenshot": str(shot_path),
        }, ensure_ascii=False, indent=2))
        return 0
    finally:
        if p1.poll() is None:
            p1.kill()
            try:
                p1.wait(timeout=5)
            except Exception:
                pass
        log_f.close()


if __name__ == "__main__":
    sys.exit(main())
