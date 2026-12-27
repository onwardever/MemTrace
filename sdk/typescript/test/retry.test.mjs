import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";

import { MemTraceClient, MemTraceError } from "../memtrace.mjs";

function startMockServer(script) {
  const state = { requests: [], calls: 0 };
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const raw = Buffer.concat(chunks).toString("utf8");
      state.requests.push(raw ? JSON.parse(raw) : {});
      const idx = state.calls++;
      const [status, payload] = script[Math.min(idx, script.length - 1)];
      const body = JSON.stringify(payload);
      res.writeHead(status, { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(body) });
      res.end(body);
    });
  });
  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      const url = `http://127.0.0.1:${server.address().port}`;
      resolve({ url, state, close: () => new Promise((r) => server.close(r)) });
    });
  });
}

test("503/502 retries reuse identical idempotency_key", async () => {
  const m = await startMockServer([
    [503, { error: "HTTP_503", message: "down" }],
    [502, { error: "HTTP_502", message: "bad gateway" }],
    [200, { status: "committed", deduplicated: false }],
  ]);
  try {
    const c = new MemTraceClient({ baseUrl: m.url, apiKey: "tok", maxRetries: 4 });
    const out = await c.remember("hello", { spaceId: "s1" });
    assert.equal(out.status, "committed");
    assert.equal(m.state.requests.length, 3);
    const keys = new Set(m.state.requests.map((r) => r.idempotency_key));
    assert.equal(keys.size, 1);
  } finally {
    await m.close();
  }
});

test("retryable flag and MTX-CAUSAL-LAG bodies retried", async () => {
  const m = await startMockServer([
    [409, { error: "MTX-CAUSAL-LAG", code: "MTX-CAUSAL-LAG", retryable: true }],
    [503, { error: "MTX-X", retryable: true }],
    [200, { results: [42] }],
  ]);
  try {
    const c = new MemTraceClient({ baseUrl: m.url });
    const out = await c.recall("q");
    assert.deepEqual(out.results, [42]);
    assert.equal(m.state.requests.length, 3);
  } finally {
    await m.close();
  }
});

test("stale read_only write fence retried only for idempotent writes; migrating fence fails fast", async () => {
  const m = await startMockServer([
    [409, { error: "MTX-WRITE-FENCED", retryable: false, latest: { state: "read_only" } }],
    [200, { status: "committed" }],
  ]);
  try {
    const c = new MemTraceClient({ baseUrl: m.url });
    const out = await c.remember("after cutover", { spaceId: "s1" });
    assert.equal(out.status, "committed");
    assert.equal(m.state.requests.length, 2);

    const m2 = await startMockServer([[409, { error: "MTX-WRITE-FENCED", latest: { state: "migrating" } }]]);
    try {
      const c2 = new MemTraceClient({ baseUrl: m2.url });
      await assert.rejects(() => c2.remember("x", { spaceId: "s1" }), MemTraceError);
      assert.equal(m2.state.requests.length, 1);
    } finally {
      await m2.close();
    }

    const m3 = await startMockServer([[409, { error: "MTX-WRITE-FENCED", latest: { state: "read_only" } }]]);
    try {
      const c3 = new MemTraceClient({ baseUrl: m3.url });
      await assert.rejects(() => c3.branch("fork", "s1"), MemTraceError);
      assert.equal(m3.state.requests.length, 1);
    } finally {
      await m3.close();
    }
  } finally {
    await m.close();
  }
});

test("non-retryable scope denied fails once", async () => {
  const m = await startMockServer([[403, { error: "MTX-SCOPE-DENIED", retryable: false, message: "no" }]]);
  try {
    const c = new MemTraceClient({ baseUrl: m.url });
    await assert.rejects(() => c.remember("x", { spaceId: "s1" }), (err) => err.code === "MTX-SCOPE-DENIED");
    assert.equal(m.state.requests.length, 1);
  } finally {
    await m.close();
  }
});
