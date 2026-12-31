import os
import unittest

from memtrace_sdk import MemTraceClient, MemTraceMemoryToolHandler

BASE_URL = os.environ.get("MEMTRACE_TEST_URL", "http://127.0.0.1:18766")
TOKEN = os.environ.get("MEMTRACE_TEST_TOKEN", "sdk-owner-token-abcdef1234567890")


class TestMemoryToolLiveHttp(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.owner = MemTraceClient(base_url=BASE_URL, api_key=TOKEN)
        cls.space_id = cls.owner.create_space("agent_experience")["space_id"]
        cls.handler = MemTraceMemoryToolHandler(cls.owner, space_id=cls.space_id)

    def test_full_anthropic_memory_lifecycle_and_progressive_tools(self):
        h = self.handler
        empty = h.handle({"command": "view", "path": "/memories"})
        self.assertIn("empty", empty.lower())

        created = h.handle({"command": "create", "path": "/memories/profile/name.md", "file_text": "名字是林晓\n喜欢手冲咖啡\n偏好简洁回答"})
        self.assertIn("created successfully", created, created)
        dup = h.handle({"command": "create", "path": "/memories/profile/name.md", "file_text": "other"})
        self.assertTrue(dup.startswith("Error:"), dup)

        listed = h.handle({"command": "view", "path": "/memories"})
        self.assertIn("/memories/profile/name.md", listed)

        full = h.handle({"command": "view", "path": "/memories/profile/name.md"})
        self.assertIn("名字是林晓", full)
        self.assertIn("喜欢手冲咖啡", full)
        part = h.handle({"command": "view", "path": "/memories/profile/name.md", "view_range": [2, 2]})
        self.assertIn("喜欢手冲咖啡", part)
        self.assertNotIn("名字是林晓", part)

        sr = h.handle({"command": "str_replace", "path": "/memories/profile/name.md", "old_str": "手冲咖啡", "new_str": "手冲耶加雪菲"})
        self.assertIn("edited successfully", sr, sr)
        multi = h.handle({"command": "str_replace", "path": "/memories/profile/name.md", "old_str": " ", "new_str": "-"})
        self.assertTrue(multi.startswith("Error:") or "手冲" in part, multi)

        ins = h.handle({"command": "insert", "path": "/memories/profile/name.md", "insert_line": 0, "insert_text": "# 用户档案"})
        self.assertIn("edited with the inserted content", ins, ins)

        folder_create = h.handle({"command": "create", "path": "/memories/projects/name.md", "file_text": "星桥项目代号 ALPHA_ZQ99"})
        self.assertIn("created successfully", folder_create)
        conflict_rename = h.handle({"command": "rename", "old_path": "/memories/profile", "new_path": "/memories/projects"})
        self.assertTrue(conflict_rename.startswith("Error:"), conflict_rename)
        self.assertIn("名字是林晓", h.handle({"command": "view", "path": "/memories/profile/name.md"}))
        self.assertIn("ALPHA_ZQ99", h.handle({"command": "view", "path": "/memories/projects/name.md"}))

        self_rename = h.handle({"command": "rename", "old_path": "/memories/projects", "new_path": "/memories/projects/sub"})
        self.assertTrue(self_rename.startswith("Error:"), self_rename)

        ok_rename = h.handle({"command": "rename", "old_path": "/memories/profile/name.md", "new_path": "/memories/profile/identity.md"})
        self.assertIn("Successfully renamed", ok_rename, ok_rename)
        self.assertTrue(h.handle({"command": "view", "path": "/memories/profile/name.md"}).startswith("Error:"))
        self.assertIn("耶加雪菲", h.handle({"command": "view", "path": "/memories/profile/identity.md"}))

        root_del = h.handle({"command": "delete", "path": "/memories"})
        self.assertTrue(root_del.startswith("Error:"))
        trav = h.handle({"command": "view", "path": "/memories/../../etc/passwd"})
        self.assertTrue(trav.startswith("Error:"))

        idx = self.owner.call_tool("memtrace_context", {"view": "index", "space_ids": [self.space_id]})
        self.assertIn("identity.md", idx["text"])
        self.assertEqual(idx["sections"][0]["section"], "core_blocks")

        pack = self.owner.call_tool("memtrace_context", {"query": "耶加雪菲", "token_budget": 2000, "space_ids": [self.space_id]})
        self.assertIn("<memory_index>", pack["text"])
        self.assertIn("identity.md", pack["text"])

        w1 = self.owner.call_tool("memtrace_remember", {
            "kind": "block", "space_id": self.space_id, "label": "idem/live.md",
            "content": "live idempotent v1", "idempotency_key": "live-blk-idem-1",
        })
        w2 = self.owner.call_tool("memtrace_remember", {
            "kind": "block", "space_id": self.space_id, "label": "idem/live.md",
            "content": "live idempotent v1", "idempotency_key": "live-blk-idem-1",
        })
        self.assertEqual(w1["proposed_diff"][0]["version"], 1)
        self.assertEqual(w2["proposed_diff"][0]["version"], 1)
        self.assertTrue(w2.get("deduplicated"))

        with self.assertRaises(Exception) as ctx:
            self.owner.call_tool("memtrace_remember", {
                "kind": "block", "space_id": self.space_id, "label": "idem/live.md",
                "content": "different payload", "idempotency_key": "live-blk-idem-1",
            })
        self.assertIn("MTX-IDEMPOTENCY-KEY-REUSED", str(ctx.exception))

        del_id = w1["proposed_diff"][0]["block_id"]
        d1 = self.owner.call_tool("memtrace_correct", {
            "target_kind": "context_block", "mode": "erase", "space_id": self.space_id,
            "item_id": del_id, "reason": "cleanup", "idempotency_key": "live-blk-del-1",
        })
        d2 = self.owner.call_tool("memtrace_correct", {
            "target_kind": "context_block", "mode": "erase", "space_id": self.space_id,
            "item_id": del_id, "reason": "cleanup", "idempotency_key": "live-blk-del-1",
        })
        self.assertEqual(d1["status"], "applied")
        self.assertEqual(d1["commit_id"], d2["commit_id"])

        self.assertIn("created successfully", h.handle({"command": "create", "path": "/memories/cleanup/a.md", "file_text": "a"}))
        self.assertIn("created successfully", h.handle({"command": "create", "path": "/memories/cleanup/b.md", "file_text": "b"}))
        gone = h.handle({"command": "delete", "path": "/memories/cleanup"})
        self.assertIn("Successfully deleted", gone)
        self.assertIn("(2 file(s))", gone)


if __name__ == "__main__":
    unittest.main()
