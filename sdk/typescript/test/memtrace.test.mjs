import test from "node:test";
import assert from "node:assert/strict";
import net from "node:net";
import { randomUUID } from "node:crypto";

import { MemTraceClient, MemTraceError } from "../memtrace.mjs";

const BASE_URL = process.env.MEMTRACE_TEST_URL || "http://127.0.0.1:18766";
const TOKEN = process.env.MEMTRACE_TEST_TOKEN || "sdk-owner-token-abcdef1234567890";

function startDropFirstResponseProxy(upstreamPort, marker, upstreamHost = "127.0.0.1") {
  return new Promise((resolve) => {
    const state = { droppedCount: 0, forwardedCount: 0, server: null };
    const server = net.createServer((client) => {
      let buf = Buffer.alloc(0);
      client.on("data", (chunk) => {
        buf = Buffer.concat([buf, chunk]);
        const headerEnd = buf.indexOf("\r\n\r\n");
        if (headerEnd < 0) return;
        const headerText = buf.subarray(0, headerEnd).toString("latin1");
        const m = /content-length:\s*(\d+)/i.exec(headerText);
        const clen = m ? parseInt(m[1], 10) : 0;
        if (buf.length < headerEnd + 4 + clen) return;

        // Remove listeners so we only forward complete request once per connection.
        client.removeAllListeners("data");
        const reqBytes = Buffer.from(buf.subarray(0, headerEnd + 4 + clen));
        const upstream = net.connect(upstreamPort, upstreamHost, () => {
          upstream.write(reqBytes); // byte-exact forward, preserve UTF-8 bytes and Content-Length
        });
        const upChunks = [];
        upstream.on("data", (d) => {
          upChunks.push(d);
          const all = Buffer.concat(upChunks);
          const hEnd = all.indexOf("\r\n\r\n");
          if (hEnd < 0) return;
          const hm = /content-length:\s*(\d+)/i.exec(all.subarray(0, hEnd).toString("latin1"));
          const expected = hm ? parseInt(hm[1], 10) : 0;
          if (all.length < hEnd + 4 + expected) return;

          state.forwardedCount += 1;
          upstream.destroy();
          if (state.droppedCount === 0 && reqBytes.toString("utf8").includes(marker)) {
            state.droppedCount += 1;
            client.destroy(); // Drop completed response -> simulate lost network response!
            return;
          }
          client.write(all, () => client.end());
        });
        upstream.on("error", () => client.destroy());
      });
      client.on("error", () => {});
    });
    server.listen(0, "127.0.0.1", () => {
      state.port = server.address().port;
      state.close = () => new Promise((r) => server.close(r));
      resolve(state);
    });
  });
}

const owner = new MemTraceClient({ baseUrl: BASE_URL, apiKey: TOKEN });
const created = await owner.createSpace("agent_experience");
const spaceId = created.space_id;

test("TypeScript SDK lifecycle, recall, context block, and tool manifest", async () => {
  const client = new MemTraceClient({
    baseUrl: BASE_URL,
    apiKey: TOKEN,
    defaultSpaceId: spaceId,
    toolManifest: () => [{ name: "web_search", description: "web", input_schema: { type: "object" } }],
  });
  const r = await client.afterTurn("本周三去了青岛参加开发者大会 TS_SDK_ANCHOR_1", { sessionId: "sess-ts-1" });
  assert.equal(r.status, "committed");

  const pack = await client.beforeTurn("青岛 开发者大会", { spaceIds: [spaceId], sessionId: "sess-ts-1" });
  assert.ok(pack.contextText.includes("TS_SDK_ANCHOR_1"));

  const rec = await client.recall("TS_SDK_ANCHOR_1", { spaceIds: [spaceId] });
  assert.ok(rec.results.length >= 1);
  assert.ok(rec.causal_token.length > 0);

  await client.upsertContextBlock({ spaceId, label: "规则", content: "默认中文回复" });

  await assert.rejects(
    () => client.remember("bad", { extra: { invalid_extra_field_xyz: 1 } }),
    (err) => err instanceof MemTraceError && err.status === 400,
  );
});

test("TypeScript SDK lost-response retry reuses idempotency_key (no duplicate)", async () => {
  const marker = `TS_DROP_UNIQUE_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  const parsedBase = new URL(BASE_URL);
  const upstreamPort = Number(parsedBase.port || (parsedBase.protocol === "https:" ? 443 : 80));
  const proxy = await startDropFirstResponseProxy(upstreamPort, marker, parsedBase.hostname);
  try {
    const client = new MemTraceClient({
      baseUrl: `http://127.0.0.1:${proxy.port}`,
      apiKey: TOKEN,
      timeoutMs: 6000,
      maxRetries: 5,
    });
    const out = await client.remember(`${marker} 丢包重试唯一性验证`, { kind: "episode", spaceId });
    assert.ok(out.status === "committed" || out.status === "duplicate_ignored");
    assert.equal(proxy.droppedCount, 1, "proxy dropped exactly one committed response");
    assert.ok(proxy.forwardedCount >= 2, "client retried after lost response");

    const rec = await client.recall(marker, { spaceIds: [spaceId], memoryTypes: ["episodic"], topK: 50 });
    const matches = rec.results.filter((r) => r.text.includes(marker));
    assert.equal(matches.length, 1, `exactly one episode after dropped-response retry, got ${JSON.stringify(matches)}`);

    const k = `ts-key-${randomUUID().slice(0, 12)}`;
    const a = await client.remember("显式幂等键验证 TS", { spaceId, idempotencyKey: k });
    const b = await client.remember("显式幂等键验证 TS", { spaceId, idempotencyKey: k });
    assert.equal(a.episode_id, b.episode_id);
    assert.equal(b.deduplicated, true);

    await assert.rejects(
      () => client.remember("不同负载复用幂等键", { spaceId, idempotencyKey: k }),
      (err) => err instanceof MemTraceError && err.status === 409,
    );
  } finally {
    await proxy.close();
  }
});

test("TypeScript SDK 401 unauthorized mapping", async () => {
  const bad = new MemTraceClient({ baseUrl: BASE_URL, apiKey: "wrong-token", maxRetries: 0 });
  await assert.rejects(() => bad.recall("test"), (err) => err instanceof MemTraceError && err.status === 401);
});
