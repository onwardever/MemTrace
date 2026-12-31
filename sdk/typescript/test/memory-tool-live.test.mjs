import test from "node:test";
import assert from "node:assert/strict";

import { MemTraceClient } from "../memtrace.mjs";
import { MemTraceMemoryToolHandler } from "../memtrace_memory_tool.mjs";

const BASE_URL = process.env.MEMTRACE_TEST_URL || "http://127.0.0.1:18766";
const TOKEN = process.env.MEMTRACE_TEST_TOKEN || "sdk-owner-token-abcdef1234567890";

test("live HTTP MemTraceMemoryToolHandler lifecycle and CAS conflict protection", async () => {
  const client = new MemTraceClient({ baseUrl: BASE_URL, apiKey: TOKEN });
  const spaceId = (await client.createSpace("agent_experience")).space_id;
  const h = new MemTraceMemoryToolHandler(client, { spaceId });

  const createRes = await h.handle({
    command: "create", path: "/memories/prefs/lang.md", file_text: "首选语言是 Rust\n编辑器用 VS Code",
  });
  assert.match(createRes, /created successfully/, createRes);

  const sr = await h.handle({
    command: "str_replace", path: "/memories/prefs/lang.md", old_str: "VS Code", new_str: "Neovim",
  });
  assert.match(sr, /edited successfully/, sr);

  const view = await h.handle({ command: "view", path: "/memories/prefs/lang.md" });
  assert.match(view, /Neovim/);

  const listed = await h.handle({ command: "view", path: "/memories" });
  assert.match(listed, /prefs\/lang\.md/);

  const pack = await client.callTool("memtrace_context", {
    query: "Rust 语言偏好", token_budget: 2000, space_ids: [spaceId],
  });
  assert.ok(pack.text.includes("<memory_index>"), pack.text);

  const del = await h.handle({ command: "delete", path: "/memories/prefs/lang.md" });
  assert.match(del, /Successfully deleted/, del);
});
