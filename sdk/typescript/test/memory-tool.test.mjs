import test from "node:test";
import assert from "node:assert/strict";
import {
  MemTraceMemoryToolHandler,
  anthropicMemoryToolDefinition,
  isAnthropicMemoryTool,
} from "../memtrace_memory_tool.mjs";

class FakeClient {
  constructor() {
    this.blocks = new Map();
    this.seq = 0;
  }

  async callTool(name, args = {}) {
    if (name === "memtrace_context") {
      let rel = String(args.topic_path || "/memories");
      if (rel === "/memories") rel = "";
      const items = [];
      for (const b of [...this.blocks.values()].sort((a, b) => a.label.localeCompare(b.label))) {
        if (!rel || b.label === rel || b.label.startsWith(`${rel}/`)) {
          items.push({
            uri: `memtrace://spaces/s/context_blocks/${b.block_id}?v=${b.version}&p=${b.pinned ? 1 : 0}&label=${encodeURIComponent(b.label)}`,
            space_id: "s",
            item_kind: "context_block",
            text: b.content,
            score: 1,
          });
        }
      }
      return { sections: items.length ? [{ section: "core_blocks", items }] : [], text: "ok" };
    }
    if (name === "memtrace_remember") {
      assert.equal(args.kind, "block");
      const prev = this.blocks.get(args.label);
      if (prev) {
        if (args.expected_version !== prev.version) throw new Error("MTX-VERSION-CONFLICT");
        prev.version += 1;
        prev.content = args.content;
        prev.pinned = Boolean(args.pinned);
        return { status: "committed", proposed_diff: [{ block_id: prev.block_id, version: prev.version }] };
      }
      this.seq += 1;
      const rec = { block_id: `blk-${this.seq}`, label: args.label, version: 1, content: args.content, pinned: Boolean(args.pinned) };
      this.blocks.set(args.label, rec);
      return { status: "committed", proposed_diff: [{ block_id: rec.block_id, version: 1 }] };
    }
    if (name === "memtrace_correct") {
      for (const [k, v] of this.blocks.entries()) {
        if (v.block_id === args.item_id) this.blocks.delete(k);
      }
      return { status: "applied" };
    }
    throw new Error(`unexpected tool ${name}`);
  }
}

test("Anthropic memory tool definition and full lifecycle", async () => {
  assert.deepEqual(anthropicMemoryToolDefinition(), { type: "memory_20250818", name: "memory" });
  assert.equal(isAnthropicMemoryTool({ type: "memory_20250818", name: "memory" }), true);
  assert.equal(isAnthropicMemoryTool({ type: "function", name: "memory" }), false);

  const client = new FakeClient();
  const h = new MemTraceMemoryToolHandler(client, { spaceId: "11111111-1111-1111-1111-111111111111" });

  assert.match(await h.handle({ command: "create", path: "/memories/prefs/food.md", file_text: "喜欢潮汕牛肉火锅\n对花生过敏" }), /File created successfully/);
  assert.match(await h.handle({ command: "create", path: "/memories/prefs/food.md", file_text: "dup" }), /already exists/);

  const dir = await h.handle({ command: "view", path: "/memories" });
  assert.match(dir, /\t\/memories\/prefs\/food\.md/);

  const fv = await h.handle({ command: "view", path: "/memories/prefs/food.md", view_range: [2, 2] });
  assert.equal(fv, "     2\t对花生过敏");

  assert.match(await h.handle({ command: "str_replace", path: "/memories/prefs/food.md", old_str: "花生", new_str: "腰果" }), /edited successfully/);
  assert.match(await h.handle({ command: "str_replace", path: "/memories/prefs/food.md", old_str: "不存在" }), /Error:/);

  assert.match(await h.handle({ command: "insert", path: "/memories/prefs/food.md", insert_line: 0, insert_text: "饮食偏好置顶说明" }), /inserted content/);
  assert.match(await h.handle({ command: "rename", path: "/x", old_path: "/memories/prefs/food.md", new_path: "/memories/prefs/diet.md" }), /Successfully renamed/);
  assert.match(await h.handle({ command: "delete", path: "/memories" }), /Cannot delete/);
  assert.match(await h.handle({ command: "delete", path: "/memories/prefs/diet.md" }), /Successfully deleted/);
});

test("path security and zero-partial-write rename conflict preflight", async () => {
  const client = new FakeClient();
  const h = new MemTraceMemoryToolHandler(client);
  for (const p of ["/memories/../../etc/passwd", "/etc/passwd", "/memories/%2e%2e/x", "/memories/a\\b"]) {
    const out = await h.handle({ command: "create", path: p, file_text: "hack" });
    assert.match(out, /Error:/, p);
  }
  assert.equal(client.blocks.size, 0);

  await h.handle({ command: "create", path: "/memories/a/one.md", file_text: "1" });
  await h.handle({ command: "create", path: "/memories/a/two.md", file_text: "2" });
  await h.handle({ command: "create", path: "/memories/b/two.md", file_text: "keep" });
  const out = await h.handle({ command: "rename", old_path: "/memories/a", new_path: "/memories/b" });
  assert.match(out, /already exists/);
  assert.equal(client.blocks.get("b/two.md").content, "keep");
  assert.ok(client.blocks.has("a/one.md") && client.blocks.has("a/two.md"));
});
