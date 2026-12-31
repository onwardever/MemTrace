# 渐进式记忆目录与 Anthropic Memory Tool Handler 参考

MemTrace 在固定 12 个 MCP 工具（[ADR-004](../architecture/adrs/ADR-004-mcp-stateless-dual-mount.md)，D1 决定）内提供渐进式披露（progressive disclosure）的目录与主题块读写，并在 Python / TypeScript SDK 中提供 Anthropic `memory_20250818` 协议的客户端 Handler。**Handler 运行在客户端侧，不会给 MCP 增加第 13 个工具**。

## 1. 三个原语上的扩展

| 工具 | 新增参数 / 取值 | 行为 |
| --- | --- | --- |
| `memtrace_context` | `view`: `"pack"`（默认）/`"index"`/`"topic"`；`topic_path` | `index` 返回目录树索引文本（`text`）与块摘要（`sections` 中 `section="core_blocks"` 的 items）；`topic` 按 `topic_path` 精确匹配块标签或按路径段前缀匹配目录子树；`pack` 在存在可见块时向 `<memory_context>` 注入紧凑 `<memory_index>` 目录段（无块空间字节保持不变） |
| `memtrace_remember` | `kind: "block"`，可选 `label`/`topic_path`、`description`、`pinned`、`token_limit`、`write_policy`、`expected_version`、`session_id`、`idempotency_key` | 写入或更新 `context_blocks`（带版本号 `version` 与 commit 记录）；`label` 支持 `/memories/` 前缀或相对路径（如 `prefs/food.md`），拒绝 `..`、反斜杠、`%`、控制字符、空段、深度 >8、长度 >240；`description` 写入 YAML frontmatter 供目录摘要展示 |
| `memtrace_correct` | `target_kind: "context_block"`, `mode: "erase"`, `item_id`（块 UUID）, `reason`, 可选 `idempotency_key` | 删除指定上下文块并写审计与 commit |

### 关键语义与约束

- **目录与正文分离**：`view="index"` / `view="topic"` 的 `text` 用于快速浏览目录与定位；SDK Handler 从 `sections` 的 `core_blocks` items 读取完整块正文（item `text` 为原始块内容，`uri` 查询参数携带 `v` 版本、`p` pinned 标记与 URL 编码的 `label`）。
- **CAS 乐观并发**：更新已存在块时传 `expected_version`（即上次读到的 `version`），版本不一致返回 `MTX-VERSION-CONFLICT`，不会静默覆盖并发写；不传 `expected_version` 则按 label 执行 upsert。
- **幂等**：`kind="block"` 与 `target_kind="context_block"` 均接入标准 `idempotency_keys`：同键同负载重放返回首次结果（块写入 `deduplicated: true`，删除返回相同 `commit_id` 且不报 not found）；Server 端块写入同键不同负载返回 `MTX-IDEMPOTENCY-KEY-REUSED`。
- **`write_policy` 与属主**：可选 `owner_only`、`agents_with_grant`、`consolidator_read_only`。非空间属主不能创建 `owner_only` 块（否则创建者本人后续也无法编辑）；非属主未指定时默认 `agents_with_grant`，属主未指定时默认 `owner_only`。
- **会话级块隔离**：带 `session_id` 写入的块 `scope="session"`，只有在 `recall`/`context` 传入相同 `session_id` 时才可见（无 `session_id` 的匿名索引/上下文不会泄露其它会话的块）。
- **权限**：读视图需 `memory:read` 且逐空间校验 `space_ids` 授权；写块需 `memory:write`；删除块需 `memory:erase`。Server 端删除通过 `SECURITY DEFINER` 函数 `memtrace_delete_context_block` 执行并在函数内再次校验 `memory:erase` grant（迁移 `0008` 同时建立非唯一标签索引 `context_blocks_label_scope_idx`，兼容控制台按 `block_id` 管理的存量同名块）。
- **个人版 schema 版本**：个人版 `context_blocks` 标签索引随 SQLite `user_version` 1→2 增量迁移落盘（`SCHEMA_VERSION = 2`），老库升级前自动生成 `backups/pre-migrate-v1-to-v2-*.db` 快照。

## 2. Anthropic `memory_20250818` Handler

Anthropic Memory Tool 让模型对 `/memories` 虚拟文件系统发出 6 种命令：`view`、`create`、`str_replace`、`insert`、`delete`、`rename`。Handler 把这些命令映射到上面的 `memtrace_context(view="topic")`、`memtrace_remember(kind="block")` 与 `memtrace_correct(target_kind="context_block")`，返回可直接放进 `tool_result.content` 的字符串（错误统一返回 `"Error: ..."` 供模型自我纠正）。

### Python

```python
from memtrace_sdk import MemTraceClient, MemTraceMemoryToolHandler, anthropic_memory_tool_definition

client = MemTraceClient("http://127.0.0.1:8765", api_key="your-token")
space_id = client.create_space("agent_experience")["space_id"]

# Anthropic Messages API tools 列表中加入：
tools = [anthropic_memory_tool_definition()]  # {"type": "memory_20250818", "name": "memory"}

handler = MemTraceMemoryToolHandler(client, space_id=space_id)
result_text = handler.handle({
    "command": "create",
    "path": "/memories/profile/preferences.md",
    "file_text": "喜欢手冲咖啡\n对花生过敏",
})
# 将 result_text 作为对应 tool_use.id 的 tool_result.content 回传给模型
```

### TypeScript

```ts
import { MemTraceClient } from "../sdk/typescript/memtrace.mjs";
import { MemTraceMemoryToolHandler, anthropicMemoryToolDefinition } from "../sdk/typescript/memtrace_memory_tool.mjs";

const client = new MemTraceClient({ baseUrl: "http://127.0.0.1:8765", apiKey: "your-token" });
const { space_id } = await client.createSpace("agent_experience");
const tools = [anthropicMemoryToolDefinition()];

const handler = new MemTraceMemoryToolHandler(client, { spaceId: space_id });
const resultText = await handler.handle({
  command: "str_replace",
  path: "/memories/profile/preferences.md",
  old_str: "手冲咖啡",
  new_str: "手冲耶加雪菲",
});
```

### Handler 行为保证

- **`view`**：目录返回 `<字节数>\t/memories/...` 列表；文件返回 6 位行号正文，支持 `view_range: [start, end]`（`end=-1` 表示到文件末尾）。
- **`create`**：目标已存在时报错不覆盖；未显式传 `pinned` 时 `system/` 前缀路径默认 `pinned=true`。
- **`str_replace` / `insert`**：要求 `old_str` 在原文中**恰好出现一次**（0 次或多次均报错不改写）；`insert_line` 范围 `0..=行数`（`0` 插到开头）；写回均带 `expected_version` CAS。
- **`rename`**：支持单文件与目录前缀重命名；**在任何写入前预检全部目标路径**，任一目标已被非源内文件占用则整体中止（0 部分写入）；拒绝把目录改名到自身子目录，`old_path == new_path` 直接返回不变。
- **`delete`**：支持删除单文件或目录下全部匹配块；**禁止删除 `/memories` 根目录**。
- **路径安全**：所有命令统一拒绝反斜杠、`%` 编码、控制字符、`.`/`..` 段、绝对路径非 `/memories/` 前缀及超深/超长路径。

## 3. 验证入口

- 个人版 MCP 端到端测试：`crates/memtrace-personal/tests/progressive_blocks.rs`（含 v1→v2 自动备份迁移测试与幂等/CAS/越权断言）。
- Server PG 测试：`crates/memtrace-server/tests/pg_progressive_blocks.rs`。
- 真实 HTTP SDK 与 Handler 集成测试：`sdk/python/tests/test_memory_tool_live.py`、`sdk/typescript/test/memory-tool-live.test.mjs`（CI 在 `127.0.0.1:18766` 真实 Server 上运行）。
