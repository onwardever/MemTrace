import json
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from memtrace_sdk import MemTraceClient, MemTraceError


class _MockHandler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        clen = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(clen) if clen else b""
        body = json.loads(raw.decode("utf-8")) if raw else {}
        script = self.server.script
        self.server.requests.append(body)
        idx = self.server.calls
        self.server.calls += 1
        status, payload = script[min(idx, len(script) - 1)]
        raw_out = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw_out)))
        self.end_headers()
        self.wfile.write(raw_out)


class RetryUnitTests(unittest.TestCase):
    def setUp(self):
        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), _MockHandler)
        self.srv.requests = []
        self.srv.calls = 0
        self.srv.script = []
        self.t = threading.Thread(target=self.srv.serve_forever, daemon=True)
        self.t.start()
        self.url = f"http://127.0.0.1:{self.srv.server_address[1]}"

    def tearDown(self):
        self.srv.shutdown()
        self.srv.server_close()
        self.t.join(timeout=2)

    def client(self, **kw):
        return MemTraceClient(base_url=self.url, api_key="tok-test", max_retries=4, **kw)

    def test_503_reuses_same_idempotency_key(self):
        self.srv.script = [
            (503, {"error": "HTTP_503", "message": "unavailable"}),
            (502, {"error": "HTTP_502", "message": "bad gateway"}),
            (200, {"status": "committed", "deduplicated": False}),
        ]
        out = self.client().remember("hello", space_id="s1")
        self.assertEqual(out["status"], "committed")
        reqs = self.srv.requests
        self.assertEqual(len(reqs), 3)
        keys = {r.get("idempotency_key") for r in reqs}
        self.assertEqual(len(keys), 1, "idempotency_key must be identical across retries")

    def test_causal_lag_and_server_retryable_flag_retried(self):
        self.srv.script = [
            (409, {"error": "MTX-CAUSAL-LAG", "code": "MTX-CAUSAL-LAG", "retryable": True}),
            (503, {"error": "MTX-CUSTOM-RETRY", "retryable": True}),
            (200, {"results": [1]}),
        ]
        out = self.client().recall("q")
        self.assertEqual(out["results"], [1])
        self.assertEqual(len(self.srv.requests), 3)

    def test_stale_read_only_write_fence_retried_for_idempotent_writes_only(self):
        self.srv.script = [
            (409, {"error": "MTX-WRITE-FENCED", "retryable": False, "latest": {"state": "read_only"}}),
            (200, {"status": "committed"}),
        ]
        out = self.client().remember("after cutover", space_id="s1")
        self.assertEqual(out["status"], "committed")
        self.assertEqual(len(self.srv.requests), 2)

        # Non-idempotent action tool must NOT auto-retry write fence.
        self.srv.script = [
            (409, {"error": "MTX-WRITE-FENCED", "retryable": False, "latest": {"state": "read_only"}}),
            (200, {"ok": True}),
        ]
        self.srv.requests.clear()
        self.srv.calls = 0
        with self.assertRaises(MemTraceError):
            self.client().branch("fork", "s1")
        self.assertEqual(len(self.srv.requests), 1, "non-idempotent branch call must not auto-retry write fence")

        # Active migration fence (migrating) is NOT retried even on writes.
        self.srv.requests.clear()
        self.srv.calls = 0
        self.srv.script = [
            (409, {"error": "MTX-WRITE-FENCED", "retryable": False, "latest": {"state": "migrating"}}),
            (200, {"status": "committed"}),
        ]
        with self.assertRaises(MemTraceError):
            self.client().remember("during migrating", space_id="s1")
        self.assertEqual(len(self.srv.requests), 1, "explicit migrating fence fails fast")

    def test_scope_denied_not_retried(self):
        self.srv.script = [(403, {"error": "MTX-SCOPE-DENIED", "retryable": False, "message": "forbidden"})]
        with self.assertRaises(MemTraceError) as ctx:
            self.client().remember("x", space_id="s1")
        self.assertEqual(ctx.exception.code, "MTX-SCOPE-DENIED")
        self.assertEqual(len(self.srv.requests), 1)


if __name__ == "__main__":
    unittest.main()
