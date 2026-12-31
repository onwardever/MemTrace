# ADR-004：MCP 无状态双挂载机制（MountProfile URL + 显式 `mount_id`）

- 状态：Accepted
- 日期：2026-12-24

## 背景

用户要求 Agent A 积累的记忆可以通过 MCP 直接挂载到 Agent B。MCP 的现实约束是：

1. MCP 连接由 Host/Client 管理，MCP Server **不能强行修改宿主配置去新建另一条 MCP Server 连接**。
2. MCP `2026-07-28` 移除协议级 session、`Mcp-Session-Id` 与 `initialize` 握手，采用每请求 `_meta` 版本/capabilities、`server/discover` 和无状态 Streamable HTTP；同时许多现有宿主仍使用 `2025-11-25` 及更早的握手/会话模式。
3. 规范要求 `tools/list` 和 `resources/list` **不得**因其他工具调用的副作用在同一连接上变化（MUST NOT），只能因请求授权凭证不同而不同。
4. 安全规范明确：状态句柄只是名称/参数，**持有句柄不等于已认证**，必须绑定服务端已认证用户；断流后客户端以**新的 JSON-RPC request id** 重发请求（SSE 重放已移除）。

## 决策

### 1. 双时代协议与固定工具面

- 使用官方 `rmcp` 钉住安全测试版本（当前调研为 `3.12.x`，远高于修复 OAuth RFC 9728 `resource` 校验漏洞的 `2.0.0`），双时代支持 `2026-07-28` 与目标旧版（`2025-11-25`、`2025-06-18` 等，发布矩阵写明实测版本）。
- 固定 12 个 `memtrace_` 前缀工具，字典序输出，`inputSchema` 用 `additionalProperties:false` 扁平参数（减少模型 JSON Schema union 出错），`outputSchema` + `structuredContent` 承载完整结构化结果，同时 `content` TextContent 自包含可读正文/有界完整 JSON（由 `memtrace_core::mcp_summary::summarize_tool_output` 统一渲染，兼容只读取 `content` 而忽略 `structuredContent` 的云端 MCP 客户端，绝不只返回条数或 `"ok"`）；业务执行失败返回 `isError:true` 文本（不带 `structuredContent`），协议/参数 Schema 失败走 JSON-RPC `-32602`。
- 新能力在固定 12 工具内部以参数扩展落地，不增加第 13 个工具：渐进式目录/主题浏览经 `memtrace_context` 的 `view`（`pack`/`index`/`topic`）与 `topic_path`（条件必填用 JSON Schema `allOf` 表达），版本化目录块写入经 `memtrace_remember kind="block"`，块删除经 `memtrace_correct target_kind="context_block"`；Anthropic `memory_20250818` 等外部记忆协议由客户端 SDK Handler（`sdk/python`、`sdk/typescript`）翻译为上述 3 个既有工具调用，宿主 MCP `tools/list` 保持恒定。详见 [`reference/memory-tool-handler.md`](../../reference/memory-tool-handler.md)。
- 所有跨调用状态只存 PostgreSQL，不依赖内存连接 session；验证兼容时关闭 legacy session 粘性，负载均衡无需粘会话。
- 扩展严格按 capabilities 协商并提供普通工具回退：Skills 扩展（不可变版本 URI + SHA-256/字节清单）都有 `memtrace_procedure` 兜底；Tasks 仅在客户端声明支持时返回 Task，否则返回 `{job_id}` 供 `memtrace_inspect` 轮询；MRTR 仅对协商支持方返回 `InputRequiredResult`，否则返回 `{status:"approval_required", proposal_id}`。不依赖已弃用的 Roots、Sampling、Logging。

### 2. 双挂载路径

**路径 A：URL 绑定的 `MountProfile`（推荐零客户端开发挂载）**

- 创建 `MountProfile`（一组 `{space_id, mode, ref_name 或 commit_id, priority, filter}` + 预算与身份策略），生成非秘密高熵公开 ID `mprof_<...>`。
- 暴露专用 Streamable HTTP URL：`https://host/mcp/mounts/{mount_profile_id}`（本地 stdio：`memtrace mcp --stdio --mount mprof_...`）。
- B 的宿主只需添加这一个 MCP URL 并完成 OAuth，就看到同一组固定 `memtrace_*` 工具，默认作用域已被 URL 锁定为这组记忆；工具列表本身不变，满足规范且 token 开销恒定。
- `mount_profile_id` 不是密码；每次请求仍校验 OAuth/API Key 身份与 `min(Token scopes, MountProfile scopes, Space ACL)`，撤销即时生效。
- OAuth PRM 统一声明 canonical MCP audience（如 `https://host/mcp`），避免不同 MountProfile 子路径推导出互相冲突的 RFC 8707 `resource`；Phase 0 必须在真实宿主上跑通该 OAuth 流程。

**路径 B：通用 `/mcp` + 显式 `mount_id` 参数（Agent 会话内自主挂载）**

- Agent 调 `memtrace_mount(action="create", space_refs=...)`，服务端确认当前 OAuth principal 有权访问目标空间后返回高熵 `mount_id`（`mh_<random>`）。
- PG `mounts` 表将句柄绑定 `owner_principal_id`（来自 Token）和 `acl_epoch`、过期时间；后续 `context/recall/remember` 传入 `mount_id`，每次校验归属与实时权限。
- **数据库 RLS 双保险**：`mounts` 表的 RLS 策略不仅要求 `tenant_id = ticket_tenant()`，还要求 `owner_principal_id = ticket_principal()`。即使同一租户内 Alice 猜到 Bob 的 `mount_id` 或出现 SQL 注入，数据库也查不到/改不动 Bob 的挂载句柄（已在真库以 Alice/Bob 同租户双角色实测通过）。

### 3. 五种模式支撑四种产品迁移形态

| 产品形态 | 对应 mode/机制 | 语义 |
|---|---|---|
| 实时远程挂载 | `live_ro` / `live_rw` / `snapshot`（前两者跟随分支头；`snapshot` 固定 `commit_id`） | 实时零拷贝、权限可撤；`snapshot` 用于可复现审计基线 |
| 快照克隆 / Fork | `fork`（或 `memtrace_branch(action="fork")`） | COW 分支基于固定父水位独立演化，显式三方 `merge`/`rebase` |
| 私有叠加 Overlay | `overlay` | 基础层只读固定，写入仅落挂载方私有增量分支，读时合并，可向上游提案合并 |
| 离线包迁移 | `.mtrace` 导出/导入（ADR-006） | 跨机器、跨隔离网、可签名的逻辑快照/增量包 |

### 4. 写入幂等与自动捕获的诚实边界

- 三层幂等：业务 `idempotency_key`（主推荐，SDK 重试复用）+ 服务端返回的 `server_dedupe_key` + 短窗口 `(principal, space, session, canonical_payload_sha256)` 自然去重防 LLM 无 key 断流重发；绝不使用 JSON-RPC `id`。
- 纯 MCP 工具是模型可控的，不能承诺“只挂 MCP URL 所有宿主就 100% 自动捕获每轮对话”。纯 MCP 完整支持全部操作；另交付生命周期 SDK 与可选宿主 Hooks 实现自动回合前召回/回合后捕获。

## 备选方案与否决理由

- **调用 `memory_mount` 后悄悄修改当前 HTTP session 的默认空间**：违反 2026 无会话模型与 `tools/list` 不因副作用变化的约束，多 Pod/重试下状态漂移。
- **为每个挂载记忆动态生成专属工具名**：工具列表膨胀、消耗大量工具描述 token，并触发列表副作用约束；MountProfile 用 URL 绑定作用域即可零定制复用固定工具。
- **把 `mount_id` 当 bearer token 只看随机强度不绑用户**：违反官方 State Handle Hijacking 防护指南，泄露句柄即泄露数据；已用 PG 行级归属条件根治。

## 参考与验证

- 协议：[Versioning](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning)、[Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)、[Resources](https://modelcontextprotocol.io/specification/2026-07-28/server/resources)、[Security Best Practices](https://modelcontextprotocol.io/specification/2026-07-28/basic/security_best_practices)、[Skills](https://modelcontextprotocol.io/extensions/skills/overview)。
- 契约验证：`spec/examples/mcp-tools-valid.json` 覆盖全部 12 个工具输入与输出（24/24 `$defs` 通过 Draft 2020-12 校验）；`schema-invalid-cases.json` 验证额外字段、预算越界、非 dry-run 导入缺计划等负例均被 Schema 拒绝。
