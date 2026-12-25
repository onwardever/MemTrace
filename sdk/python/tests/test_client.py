import http.client
import json
import os
import socket
import threading
import time
import unittest
import urllib.request
import uuid

from memtrace_sdk import MemTraceClient, MemTraceError

BASE_URL = os.environ.get("MEMTRACE_TEST_URL", "http://127.0.0.1:18766")
TOKEN = os.environ.get("MEMTRACE_TEST_TOKEN", "sdk-owner-token-abcdef1234567890")


class DropFirstResponseProxy:
    """Forwards requests to upstream; for the FIRST matching POST, completes upstream
    request (so server commits!) but closes client socket without returning response.
    Simulates real response loss after commit."""

    def __init__(self, target_host: str, target_port: int, match_substr: str):
        self.target_host = target_host
        self.target_port = target_port
        self.match_substr = match_substr
        self.dropped_count = 0
        self.forwarded_count = 0
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", 0))
        self.sock.listen(32)
        self.port = self.sock.getsockname()[1]
        self._stop = threading.Event()
        self.thread = threading.Thread(target=self._accept_loop, daemon=True)
        self.thread.start()

    def close(self):
        self._stop.set()
        try:
            self.sock.close()
        except OSError:
            pass

    def _accept_loop(self):
        while not self._stop.is_set():
            try:
                client_sock, _ = self.sock.accept()
            except OSError:
                break
            t = threading.Thread(target=self._handle, args=(client_sock,), daemon=True)
            t.start()

    def _handle(self, client_sock):
        try:
            client_sock.settimeout(10)
            buf = b""
            while b"\r\n\r\n" not in buf:
                chunk = client_sock.recv(4096)
                if not chunk:
                    client_sock.close()
                    return
                buf += chunk
            head, body_start = buf.split(b"\r\n\r\n", 1)
            content_length = 0
            for line in head.decode("latin1").split("\r\n")[1:]:
                if line.lower().startswith("content-length:"):
                    content_length = int(line.split(":", 1)[1].strip())
            while len(body_start) < content_length:
                chunk = client_sock.recv(4096)
                if not chunk:
                    break
                body_start += chunk
            full_req = head + b"\r\n\r\n" + body_start
            self.forwarded_count += 1

            # Rewrite Host header target port to upstream port.
            lines = head.decode("latin1").split("\r\n")
            new_lines = [lines[0]]
            for ln in lines[1:]:
                if ln.lower().startswith("host:"):
                    ln = f"Host: {self.target_host}:{self.target_port}"
                new_lines.append(ln)
            full_req = ("\r\n".join(new_lines)).encode("latin1") + b"\r\n\r\n" + body_start

            upstream = socket.create_connection((self.target_host, self.target_port), timeout=10)
            upstream.sendall(full_req)
            resp = b""
            while True:
                chunk = upstream.recv(8192)
                if not chunk:
                    break
                resp += chunk
                if b"\r\n\r\n" in resp:
                    rhead, rbody = resp.split(b"\r\n\r\n", 1)
                    clen = 0
                    for ln in rhead.decode("latin1").split("\r\n")[1:]:
                        if ln.lower().startswith("content-length:"):
                            clen = int(ln.split(":", 1)[1].strip())
                    if len(rbody) >= clen:
                        break
            upstream.close()

            if self.dropped_count == 0 and self.match_substr.encode() in body_start:
                self.dropped_count += 1
                client_sock.close()
                return

            client_sock.sendall(resp)
            client_sock.close()
        except Exception:
            try:
                client_sock.close()
            except Exception:
                pass


class MemTracePythonSDKTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.owner = MemTraceClient(BASE_URL, api_key=TOKEN, timeout=15)
        cls.space_id = cls.owner.create_space("agent_experience")["space_id"]

    def test_01_lifecycle_recall_and_tool_manifest(self):
        c = MemTraceClient(
            BASE_URL,
            api_key=TOKEN,
            tool_manifest=lambda: [{"name": "web_search", "description": "搜索", "input_schema": {"type": "object"}}],
            default_space_id=self.space_id,
        )
        r1 = c.after_turn("我周一去了西安出差，记一下这个行程标记 XIAN_TRIP_1", session_id="sess-py-1")
        self.assertEqual(r1["status"], "committed")
        pack = c.before_turn("西安 出差", space_ids=[self.space_id], session_id="sess-py-1")
        self.assertIn("XIAN_TRIP_1", pack["context_text"])

        rec = c.recall("XIAN_TRIP_1", space_ids=[self.space_id], top_k=10)
        self.assertGreaterEqual(len(rec["results"]), 1)

        blk = c.upsert_context_block(self.space_id, "偏好", "回答使用简洁中文")
        self.assertIsNotNone(blk)

        tools = c.procedure("match", query="差旅", space_id=self.space_id)
        self.assertIn("results", tools)

        hist = c.inspect("history", self.space_id)
        self.assertGreater(len(hist["records"]), 0)

        with self.assertRaises(MemTraceError) as ctx:
            c.remember("bad", kind="episode", extra={"invalid_extra_field_xyz": 1})
        self.assertEqual(ctx.exception.status, 400)

        bad_auth = MemTraceClient(BASE_URL, api_key="wrong-token-000", max_retries=0)
        with self.assertRaises(MemTraceError) as ctx2:
            bad_auth.recall("x")
        self.assertEqual(ctx2.exception.status, 401)

    def test_02_lost_response_retry_reuses_idempotency_key_no_duplicate(self):
        marker = f"DROP_RETRY_UNIQUE_{uuid.uuid4().hex[:16]}"
        from urllib.parse import urlparse
        u = urlparse(BASE_URL)
        target_host = u.hostname or "127.0.0.1"
        target_port = u.port or (443 if u.scheme == "https" else 80)
        proxy = DropFirstResponseProxy(target_host, target_port, marker)
        try:
            proxy_url = f"http://127.0.0.1:{proxy.port}"
            proxy.target_host = target_host
            proxy.target_port = target_port
            c = MemTraceClient(proxy_url, api_key=TOKEN, timeout=6, max_retries=5)
            out = c.remember(marker + " 第一次响应被中间链路吞掉后的重试验证", space_id=self.space_id, kind="episode")
            self.assertIn(out["status"], ("committed", "duplicate_ignored"))
            self.assertEqual(proxy.dropped_count, 1, "proxy actually dropped exactly one completed response")
            self.assertGreaterEqual(proxy.forwarded_count, 2, "client retried after dropped response")

            # Verify exact single stored episode with this unique marker via inspect history / DB-agnostic recall.
            rec = c.recall(marker, space_ids=[self.space_id], memory_types=["episodic"], top_k=50)
            matches = [r for r in rec["results"] if marker in r.get("text", "")]
            self.assertEqual(len(matches), 1, f"expected exactly 1 stored episode after lost-response retry, got {matches}")

            # Explicit same idempotency_key replay is deduplicated.
            k = f"explicit-key-{uuid.uuid4().hex[:12]}"
            a = c.remember("显式幂等键重放测试内容", space_id=self.space_id, idempotency_key=k)
            b = c.remember("显式幂等键重放测试内容", space_id=self.space_id, idempotency_key=k)
            self.assertEqual(a.get("episode_id"), b.get("episode_id"))
            self.assertTrue(b["deduplicated"])

            with self.assertRaises(MemTraceError) as ctx:
                c.remember("不同内容复用旧幂等键", space_id=self.space_id, idempotency_key=k)
            self.assertEqual(ctx.exception.status, 409)
        finally:
            proxy.close()

    def test_03_mount_lifecycle_via_sdk(self):
        m = self.owner.mount(
            "create",
            name="sdk-ro-mount",
            space_refs=[{"space_id": self.space_id, "mode": "live_ro"}],
        )
        self.assertIn("mount_id", m["mounts"][0])
        self.assertIn("mount_profile_id", m)
        r = self.owner.recall("XIAN_TRIP_1", mount_id=m["mounts"][0]["mount_id"])
        self.assertIsInstance(r["results"], list)
        self.owner.mount("revoke", mount_id=m["mounts"][0]["mount_id"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
