import unittest
from urllib.parse import quote

from memtrace_sdk import (
    MemTraceMemoryToolHandler,
    anthropic_memory_tool_definition,
    is_anthropic_memory_tool,
)


class FakeMemoryClient:
    """In-memory fake of MemTraceClient.call_tool enforcing MCP-style schema fields and CAS."""

    def __init__(self):
        self.blocks = {}  # label -> dict(block_id, version, content, pinned)
        self.calls = []

    def call_tool(self, name, args):
        self.calls.append((name, dict(args)))
        if name == "memtrace_context":
            assert "query" not in args or args.get("query"), "context topic/index must not send empty query"
            rel = str(args.get("topic_path", "/memories"))
            if rel == "/memories":
                rel = ""
            matched = [
                b for lbl, b in sorted(self.blocks.items())
                if not rel or lbl == rel or lbl.startswith(rel + "/")
            ]
            items = [
                {
                    "uri": f"memtrace://spaces/s/context_blocks/{b['block_id']}?v={b['version']}&p={1 if b['pinned'] else 0}&label={quote(lbl, safe='')}",
                    "space_id": "s",
                    "item_kind": "context_block",
                    "text": b["content"],
                    "score": 1.0,
                }
                for lbl, b in [(b["label"], b) for b in matched]
            ]
            sections = [{"section": "core_blocks", "items": items}] if items else []
            return {"sections": sections, "text": "ok"}
        if name == "memtrace_remember":
            assert args.get("kind") == "block"
            lbl = args["label"]
            if lbl in self.blocks:
                cur_v = self.blocks[lbl]["version"]
                if args.get("expected_version") != cur_v:
                    raise RuntimeError("MTX-VERSION-CONFLICT")
                ver = cur_v + 1
                bid = self.blocks[lbl]["block_id"]
            else:
                if "expected_version" in args:
                    raise RuntimeError("MTX-VERSION-CONFLICT: missing block for expected_version")
                ver = 1
                bid = f"blk-{len(self.blocks) + 1}"
            self.blocks[lbl] = {"block_id": bid, "version": ver, "content": args["content"], "pinned": bool(args.get("pinned", False)), "label": lbl}
            return {"status": "committed", "proposed_diff": [{"block_id": bid, "version": ver}]}
        if name == "memtrace_correct":
            assert args["target_kind"] == "context_block" and args["mode"] == "erase"
            bid = args["item_id"]
            for lbl, b in list(self.blocks.items()):
                if b["block_id"] == bid:
                    del self.blocks[lbl]
            return {"status": "applied"}
        raise AssertionError(f"unexpected tool {name}")


class MemoryToolHandlerTests(unittest.TestCase):
    def setUp(self):
        self.client = FakeMemoryClient()
        self.h = MemTraceMemoryToolHandler(self.client, space_id="11111111-1111-1111-1111-111111111111")

    def test_tool_definition_and_detection(self):
        d = anthropic_memory_tool_definition()
        self.assertEqual(d, {"type": "memory_20250818", "name": "memory"})
        self.assertTrue(is_anthropic_memory_tool(d))
        self.assertFalse(is_anthropic_memory_tool({"type": "function", "name": "memory"}))

    def test_full_six_command_lifecycle(self):
        self.assertIn("File created successfully", self.h.handle({"command": "create", "path": "/memories/prefs/food.md", "file_text": "喜欢火锅\n对花生过敏"}))
        # Duplicate create refused deterministically.
        self.assertIn("already exists", self.h.handle({"command": "create", "path": "/memories/prefs/food.md", "file_text": "x"}))

        # Directory view format `<size>\t/path`.
        dv = self.h.handle({"command": "view", "path": "/memories"})
        self.assertIn("\t/memories/prefs/food.md", dv)

        # Numbered file view + view_range.
        fv = self.h.handle({"command": "view", "path": "/memories/prefs/food.md"})
        self.assertIn("     1\t喜欢火锅", fv)
        self.assertIn("     2\t对花生过敏", fv)
        vr = self.h.handle({"command": "view", "path": "/memories/prefs/food.md", "view_range": [2, 2]})
        self.assertEqual(vr, "     2\t对花生过敏")

        # str_replace exact unique and non-unique failure.
        r = self.h.handle({"command": "str_replace", "path": "/memories/prefs/food.md", "old_str": "花生", "new_str": "腰果"})
        self.assertIn("edited successfully", r)
        bad = self.h.handle({"command": "str_replace", "path": "/memories/prefs/food.md", "old_str": "不存在串", "new_str": "x"})
        self.assertIn("Error:", bad)

        # Non-unique old_str rejected with multiple-occurrence message.
        self.h.handle({"command": "str_replace", "path": "/memories/prefs/food.md", "old_str": "锅", "new_str": "汤"})
        self.h.handle({"command": "insert", "path": "/memories/prefs/food.md", "insert_line": 0, "insert_text": "火锅底料配料表如下"})
        multi = self.h.handle({"command": "str_replace", "path": "/memories/prefs/food.md", "old_str": "火", "new_str": "水"})
        self.assertIn("Multiple", multi)

        # Rename and delete.
        self.assertIn("Error:", self.h.handle({"command": "rename", "old_path": "/memories/prefs/food.md", "new_path": "/memories"}))
        ren = self.h.handle({"command": "rename", "old_path": "/memories/prefs/food.md", "new_path": "/memories/prefs/diet.md"})
        self.assertIn("Successfully renamed", ren)
        self.assertIn("/memories/prefs/diet.md", self.h.handle({"command": "view", "path": "/memories"}))

        self.assertIn("Cannot delete", self.h.handle({"command": "delete", "path": "/memories"}))
        self.assertIn("Successfully deleted", self.h.handle({"command": "delete", "path": "/memories/prefs/diet.md"}))
        self.assertIn("does not exist", self.h.handle({"command": "view", "path": "/memories/prefs/diet.md"}))

    def test_security_and_atomic_rename_conflict_preflight(self):
        for bad_path in ["/memories/../../etc/passwd", "/etc/passwd", "/memories/%2e%2e/x", "/memories/a\\b"]:
            out = self.h.handle({"command": "create", "path": bad_path, "file_text": "hack"})
            self.assertIn("Error:", out, bad_path)
            self.assertEqual(len(self.client.blocks), 0, f"must write nothing for {bad_path}")

        # Rename conflict preflight causes ZERO partial writes.
        self.h.handle({"command": "create", "path": "/memories/a/one.md", "file_text": "one"})
        self.h.handle({"command": "create", "path": "/memories/a/two.md", "file_text": "two"})
        self.h.handle({"command": "create", "path": "/memories/b/two.md", "file_text": "existing-target"})
        out = self.h.handle({"command": "rename", "old_path": "/memories/a", "new_path": "/memories/b"})
        self.assertIn("already exists", out)
        self.assertEqual(self.client.blocks["b/two.md"]["content"], "existing-target")
        self.assertIn("a/two.md", self.client.blocks)
        self.assertIn("a/one.md", self.client.blocks)

        # Backend CAS failure surfaces as clean Error string, not exception.
        self.h.handle({"command": "create", "path": "/memories/c.md", "file_text": "v1"})
        orig_remember = self.client.call_tool

        def failing_write(name, args):
            if name == "memtrace_remember":
                raise RuntimeError("MTX-VERSION-CONFLICT: simulated concurrent write")
            return orig_remember(name, args)

        self.client.call_tool = failing_write
        cas_out = self.h.handle({"command": "str_replace", "path": "/memories/c.md", "old_str": "v1", "new_str": "v2"})
        self.assertIn("Error:", cas_out)
        self.assertIn("MTX-VERSION-CONFLICT", cas_out)


if __name__ == "__main__":
    unittest.main()
