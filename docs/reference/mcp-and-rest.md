# MCP 与 REST API 参考

本文是 MemTrace Server 对外接口的参考文档（Diátaxis Reference）。接口路径核对自 `crates/memtrace-server/src/http.rs`、`console_api.rs`、`console_ui.rs`，12 个工具名称与描述核对自 `mcp_handler.rs` 与 `spec/jsonschema/mcp-tools.schema.json`。

## 传输端点总览

| 端点 | 鉴权 | 说明 |
|---|---|---|
| `POST`/`GET` 等 `/mcp` | Bearer Token（或配置的 OAuth JWT） | 原生 MCP Streamable HTTP 端点 |
| `/mcp/mounts/{mprof_id}` | Bearer Token + MountProfile 归属/授权 | 绑定特定挂载档案的专属 MCP URL（挂载特定智能体的记忆） |
| `/v1/tools/{tool_name}` | Bearer Token | REST 包装直接执行指定 MCP 同名工具（如 `/v1/tools/memtrace_recall`），请求体即工具参数 JSON |
| `/v1/spaces` | Bearer Token | `GET` 列出可访问空间（返回 `{"spaces":[...]}`）；`POST` 创建空间（`201`，返回 `space_id`、`branch_id` 等） |
| `/v1/spaces/{space_id}/grants` | Bearer Token（`memory:grant`/属主） | `POST` 授权 `{"principal":"agent-b","scopes":["memory:read"]}` |
| `/v1/spaces/{space_id}/rebalance` | Bearer Token（`memory:policy`） | `POST` 跨分片在线搬迁 `{"target_shard_group_id": N}`，同步执行内置搬迁器并返回结果 |
| `/v1/context-blocks` | Bearer Token | 工作记忆块 `GET`（query `space_id`）/ `PUT` 写入 |
| `/v1/worker/run` | Bearer Token | `POST` 手动触发一轮后台任务处理 |
| `/v1/routing/{space_id}` | Bearer Token | `GET` 查看空间路由信息（不含敏感连接凭据） |
| `/v1/exports/{name}` | Bearer Token（`memory:export` scope 检查） | `GET` 下载 `.mtrace` 导出包；先查共享存储（PG `transfer_blobs` 或 S3），跨 Pod 可下载 |
| `/healthz`、`/readyz` | 公开 | 存活与就绪探针（就绪依赖 DB 连通，失败返回 503） |
| `/metrics` | 公开 | Prometheus 文本指标 |
| `/.well-known/oauth-protected-resource`（含子路径通配） | 公开 | RFC 9728 Protected Resource Metadata（PRM） |
| `/v1/console/public-config` | 公开 | 管理控制台前端启动公开配置（不泄露 Token） |
| `/v1/console/*` 与 `/v1/spaces/{space_id}/episodes`、`/assertions`、`/procedures` 等查询路由 | Bearer Token | 管理控制台数据 API（时间线、详情、断言、提案、冲突集、任务、自检等），由控制台前端自动携带令牌 |
| `/console`（302 → `/console/`）、`/console/`、`/console/{*path}` | HTML 公开壳 | Web 管理客户端静态页面（默认开启，可用 `MEMTRACE_CONSOLE_ENABLED=false` 关闭）；页面内 API 仍需登录 |

### Streamable HTTP 协议细节（实测）

- 服务端使用 `rmcp` 的 `StreamableHttpService` 配合 `NeverSessionManager`（**无状态**）：不签发 `Mcp-Session-Id` 响应头，后续请求无需携带会话头。
- 请求头要求：`Content-Type: application/json`、`Accept: application/json, text/event-stream`、`Authorization: Bearer <token>`。
- 实测 `protocolVersion: "2025-11-25"` 与 `"2025-06-18"` 的 `initialize` 均返回 HTTP `200` 且 `Content-Type: application/json`，`result.serverInfo.name = "memtrace"`；随后可直接发 `tools/list`、`tools/call`（返回 `result.content` 文本与 `result.structuredContent` 结构化结果）。
- **两种返回载体的兼容约定**：`result.structuredContent` 是符合 `outputSchema` 的完整结构化 JSON；`result.content` 的 TextContent 自包含可读正文（`recall`/`context` 直接给出每条记忆正文/上下文包正文）或有界完整 JSON（其余工具，超字符上限时按字符安全截断并附缩小查询范围提示），由 `memtrace_core::mcp_summary` 在 Server 与个人版间共用。因此只把 `content` 文本块交给模型的云端 MCP 连接器（如千问 APP 自定义 MCP）也能读到完整正文；不要指望这类客户端读取 `structuredContent`。业务失败返回 `isError: true` 与错误文本 `content`，不携带 `structuredContent`。
- 挂载 URL `/mcp/mounts/{mprof_id}` 与主 `/mcp` 协议形态完全一致，自动带上挂载的空间/分支、模式与 scope 收窄。

## MCP 12 个工具一览

工具输入/输出均为严格 JSON Schema（`additionalProperties: false`，多余字段返回参数校验错误）。除下表常用参数外，所有 schema 细节以文末 [`mcp-tools.schema.json`](../../spec/jsonschema/mcp-tools.schema.json) 为准。

| 工具名 | 作用（与 Server `tools/list` 描述对齐） | 必填参数（Schema `required`）与关键枚举 | 权限提示 |
|---|---|---|---|
| `memtrace_context` | 获取带预算、来源与因果快照的上下文包 ContextPack，或按 `view` 渐进式浏览目录索引/主题块（记忆正文直接在 content 文本块与 text 字段返回），适合对话轮次前调用 | `view` 取 `pack`（默认，必填 `query`、`token_budget`）/`index`（无必填，`token_budget` 可选）/`topic`（必填 `topic_path`，如 `/memories/prefs` 或 `prefs/food.md`）；可选 `space_ids`、`session_id`、`mount_id`/`mount_profile_id`、`memory_types`、`channels`、`as_of`、`persona_transfer`、`tool_manifest` 等（Schema 用 `allOf` 条件必填约束） | 读权限 |
| `memtrace_recall` | 混合检索情景/语义/程序性记忆（每条结果的正文在 content 文本块与 text 字段直接返回，无需再调 inspect 取正文），支持 as_of 双时态、分支、挂载句柄与过滤召回 | 必填 `query`；可选 `space_ids`、`memory_types`、`channels`（`bm25`/`dense`/`time`/`graph` 非空子集）、`predicates`、`subject_entity_ids`、`top_k`、`include_disputed`、`as_of`、`explain` 等 | 读权限 |
| `memtrace_remember` | 写入情景（episode）、语义（fact）、规则候选（rule）或版本化上下文块（block）记忆，支持幂等键、作用域与有效期 | 必填 `kind`（`episode`/`fact`/`rule`/`block`）、`content`；`sync` 枚举 `raw`/`indexed`/`extracted`（仅 `extracted` 走内联同步抽取，其余同步提交后异步抽取）；`kind=fact` 需 `fact` 对象；`kind=block` 可选 `label`/`topic_path`（默认随机 `inbox/note-*`）、`description`、`pinned`、`token_limit`、`write_policy`（`owner_only`/`agents_with_grant`/`consolidator_read_only`）、`expected_version`（CAS 乐观锁，冲突报 `MTX-VERSION-CONFLICT`）与 `session_id` | 写权限（非擦除改块需 `memory:write`） |
| `memtrace_correct` | 修正、使失效、排期生效或安全擦除既有记忆与上下文块；擦除源 Episode 会同事务撤回其无其它独立证据支撑的派生断言并隔离派生技能/清理画像页 | 必填 `target_kind`（`assertion`/`procedure`/`episode`/`source`/`context_block`）、`mode`、`reason`；组合约束：`episode` 与 `context_block` 仅 `erase`（`context_block` 还需 `item_id` 传块 UUID），`source` 取 `invalidate`/`erase`/`restore`，`assertion`/`procedure` 取全部 5 种 `mode`（处理冲突集/提案请用 `memtrace_conflict`）；可选 `item_id`、`selector`、`replacement`、`idempotency_key` 等 | 写权限（擦除含删块需 `memory:erase`，非擦除改技能需 `memory:policy`） |
| `memtrace_feedback` | 记录程序性技能/规则在具体任务运行（`task_run_id`）上的反馈，驱动固化生命周期 | 必填 `verdict`（`helpful`/`harmful`/`outdated`/`wrong`/`neutral`）、`task_run_id`；可选技能/版本关联字段见 `feedbackInput` | 写权限 |
| `memtrace_procedure` | 查询程序性技能/规则候选（match/get）、检查工具绑定（check_binding）或上报任务运行（report_run）；晋升/激活经提案由 memtrace_conflict 审批（memory:policy） | 必填 `action`（枚举仅 `match`/`get`/`check_binding`/`report_run`）；可选 `query`、`space_id`、`procedure_id`、`procedure_version_id`、`tool_manifest`、`run_report` 等 | 查询/绑定检查/上报按空间权限；审批另走 `memtrace_conflict` |
| `memtrace_mount` | 创建/列出/查看/撤销跨智能体记忆挂载（live_ro/live_rw/snapshot/fork/overlay 与 MountProfile URL） | 必填 `action`（`create`/`list`/`describe`/`revoke`）；`create` 传 `name`、`space_refs: [{space_id, mode}]`（`mode` 为 `live_ro`/`live_rw`/`snapshot`/`fork`/`overlay`） | 创建需对源空间相应权限；撤销仅属主 |
| `memtrace_branch` | 创建分支、查看分支差异、三方合并、rebase 或补偿回滚（revert），支持 dry_run | 必填 `action`（`fork`/`tag`/`diff`/`merge`/`revert`/`rebase`）、`space_id`；其余字段见 `branchInput` | 写/管理权限按动作校验 |
| `memtrace_consolidate` | 触发记忆固化：从情景/反馈提炼语义与程序性候选、画像页与技能巩固提案 | 必填 `target`（`space`/`branch`/`session`/`time_window`）、`mode`（`propose`/`commit`/`dry_run`）；`target=space` 时需传 `space_id`（代码强校验），可选 `kinds`、`min_root_verified` | `memory:write` |
| `memtrace_conflict` | 查询、审批或解决冲突集与提案（scope/authority/confidence 分级冲突消解） | 必填 `action`（`list`/`get`/`resolve`/`approve`/`reject`）；可选 `conflict_id`、`proposal_id`、`space_id`、`resolution`（`accept_a`/`accept_b`/`keep_scoped_both`/`accept_edit`/`defer`）、`chosen_revision_id`、`edited_content` 等 | `approve`/`reject` 需 `memory:policy` |
| `memtrace_inspect` | 溯源、审计与擦除验证查询（非浏览正文工具；读正文请用 memtrace_recall/context），返回 `kind` 与 `records` JSON | 必填 `kind`（`provenance`/`why_recalled`/`history`/`effective_access`/`job`/`revisions`/`rollback_impact`/`verify_erasure`）、`space_id`；`verify_erasure` 传 `item_id` 指定 episode UUID（不传则抽查近期已擦除项），`records[].ok` 表示正文/FTS/向量/派生断言/派生程序均无残留 | 读权限 |
| `memtrace_transfer` | `.mtrace` 导出与两阶段导入（ImportPlan、签名信任门、原子发布、向量复用/重嵌） | 必填 `action`（`export_plan`/`export`/`import_plan`/`import`）；`package_kind`（`snapshot`/`incremental`/`filtered_subset`/`redacted_skill_pack`/`dr_clone`）、`conflict_policy`（6 种策略见下文 Schema）；非 dry-run 执行导入需 `import_plan_id` + `plan_hash` | 导出需 `memory:export`，导入需写权限 |

渐进式目录浏览、块级 CAS/幂等语义、会话级块隔离与 Anthropic `memory_20250818` Python/TS SDK Handler 的完整说明见 [`reference/memory-tool-handler.md`](memory-tool-handler.md)。

## CLI 子命令参考

运行二进制子命令均支持 `--help` 查看精确参数：

| 子命令 | 用途与常用参数 |
|---|---|
| `memtrace serve` | 启动 HTTP + MCP 服务；`--listen`、`--no-worker`、`--no-migrate` |
| `memtrace worker` | 以独立 worker 进程运行后台任务循环（跨所有活跃分片库消费 `jobs`） |
| `memtrace migrate` | 自动建目标库（不存在时）并应用 `0001`–`0008` 迁移；全局 `--database-url` 或 `DATABASE_URL` |
| `memtrace-personal doctor`（个人版 CLI） | 本地库健康自检；`--restore-check <snapshot.db>` 离线校验快照；`--verify-erasure <episode_uuid>` 验证指定已擦除 Episode 的正文/全文索引/向量/无独立证据派生断言/派生程序均无残留（`ok=false` 时退出码非 0） |
| `memtrace doctor` | 输出 17 项自检 JSON 报告（扩展、预加载、RLS、角色、密钥隔离、HMAC 票据、索引、行隔离探针等），失败退出码非 0 |
| `memtrace keygen` | 生成 Ed25519 密钥对：`--out-dir <dir>`，返回 `key_id`、`private_key_file`、`public_key_file`、`public_key_pem` |
| `memtrace mcp` | `--stdio` 运行 stdio MCP；`--proxy <url>` 代理到远端 HTTP；`--bearer <token>`；或 `--mount <mprof_id>`、`--principal <主体>`、`--scopes <逗号分隔>`、`--migrate` |
| `memtrace token` | `issue` 签发 API Key（`--principal`、`--scopes`、`--space-ids` 等）、撤销等 |
| `memtrace space` | `create` / `list` / `export` / `import` / `rebalance --space-id <uuid> --target-shard-group <i32>` |
| `memtrace mount` | `create` / `list` / `revoke`（挂载管理 CLI 封装） |
| `memtrace transfer` | `export`、`import`、`plan`（参数以 `memtrace transfer <子命令> --help` 为准） |
| `memtrace bench` | 本地 Phase 0 向量/召回基准 |

## JSON Schema 契约（Draft 2020-12）

| 文件 | `$id` 与内容 |
|---|---|
| [`spec/jsonschema/common.schema.json`](../../spec/jsonschema/common.schema.json) | `https://schemas.memtrace.dev/common/v1/common.schema.json`：公共 UUID/时间/主体引用（禁 `.` 保证票据分隔安全）/SHA-256 摘要/全部共享枚举 |
| [`spec/jsonschema/mtrace-manifest.schema.json`](../../spec/jsonschema/mtrace-manifest.schema.json) | `.../mtrace/v1/mtrace-manifest.schema.json`：`.mtrace` 根清单（`required_features` 兼容机制、`persona_transfer` 必带 `identity_mapping`、增量必带 `from_commit_id` 与 `commit_delta`、JCS 安全整数上界、Ed25519 条件必填） |
| [`spec/jsonschema/mtrace-records.schema.json`](../../spec/jsonschema/mtrace-records.schema.json) | `.../mtrace/v1/mtrace-records.schema.json`：14 种记录 `$defs` + 封闭 `conditionAst`（6 类算子）与 `workflowSpec`/`workflowStep`（6 类扁平步骤）+ `active` 晋升条件约束 |
| [`spec/jsonschema/mcp-tools.schema.json`](../../spec/jsonschema/mcp-tools.schema.json) | `.../mcp/v1/mcp-tools.schema.json`：`x-memtrace-tools` 映射 **12 个 `memtrace_*` 工具**到 24 组输入/输出 `$defs`（均 `additionalProperties:false`；非 dry-run 导入强制 `import_plan_id` + `plan_hash`；实现期增补 `mount_id`/`mount_profile_id`/`branch_id`/`causal_token` 可选参数；`recallInput` 另支持可选 `channels`（`bm25`/`dense`/`time`/`graph`，至少 1 项）做通道选择/消融，`explain: true` 时结果返回 `channel_ranks` 实际命中通道排名） |

## 契约测试夹具

- **[`spec/examples/README.md`](../../spec/examples/README.md)** — 夹具索引、验证统计、JCS/哈希/签名精确公式、Schema 与领域分层原则、14 种记录映射与 `LEAD` 折叠公式、全部 `MT-*` 领域规则编号、分支可见性求解伪代码与最小 Python 复跑片段。
- [`spec/examples/canonical-vectors.json`](../../spec/examples/canonical-vectors.json) — 6 组 RFC 8785 JCS 规范化与 SHA-256 测试向量（覆盖 UTF-16 代理项排序与数字样式键陷阱）。
- [`spec/examples/bundle-valid/mtrace-manifest.json`](../../spec/examples/bundle-valid/mtrace-manifest.json)（目录 `spec/examples/bundle-valid/`）— 真实迷你 `.mtrace` 包：14 个记录 JSONL（68 条记录）、3 个内容寻址 Blob、`checksums.sha256` 与真实 **Ed25519 分离签名**。
- [`spec/examples/mcp-tools-valid.json`](../../spec/examples/mcp-tools-valid.json) — 12 个 MCP 工具输入/输出正例。
- [`spec/examples/schema-invalid-cases.json`](../../spec/examples/schema-invalid-cases.json) — 14 个 Schema 负例（`base` + RFC 6902 `patch`）。
- [`spec/examples/domain-scenarios.json`](../../spec/examples/domain-scenarios.json) — 9 个“Schema 通过但领域规则拒绝”边界负例（精确到 `MT-*` 错误码）与全部正向领域场景（双时态/分支真值、冲突矩阵、身份渲染、增量映射、向量复用/重嵌、合并、清洗、信任门等）。
