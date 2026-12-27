# 04 后端 API 缺口、安全权限模型与实施路线图

- 日期：2026-12-26
- 状态：工程实施方案（供评审；仅给出接口契约、权限与安全设计、工程与排期建议，不含任何产品代码实现）
- 前置阅读：
  - [01 竞品深度调研报告](./01-memory-admin-clients-survey.md)
  - [02 桌面 vs 页面中立选型决策报告](./02-form-factor-decision-desktop-vs-web.md)
  - [03 信息架构与核心页面线框](./03-information-architecture-and-wireframes.md)（本文的 `GAP-01`–`GAP-10` 与文档 03 中的引用一一对应）

---

## 1. 总体原则与四条不可逾越的红线

1. **红线一：无 SQL 编辑器、无 SQL 执行端点、无裸表写端点。**
   - 不新增 `/v1/sql` 之类的接口，不提供通用 `PATCH /v1/table/{table_name}` 或任意表名/列名的查询端点。
   - 所有读取只走**明确的领域查询接口或现有 12 个 MCP 工具**；所有写入只走**现有 12 个工具（经 `engine.execute_tool`）与现有已鉴权的领域 REST**（`POST /v1/spaces`、`POST /v1/spaces/{id}/grants`、`PUT /v1/context-blocks`、`POST /v1/worker/run` 以及迁移工具）。
2. **红线二：业务数据读取默认走 RLS 业务事务（`run_in_tenant_tx` / `memtrace_app` + `app.authz_ticket`），严禁图省事用 `admin_pool` 查业务表给前端。**
   - RLS 策略与票据 GUC 校验是 MemTrace 隔离多租户与多主体的最后防线（见 [ADR-001](../architecture/adrs/ADR-001-rust-engine-unified-postgres.md)、[ADR-002](../architecture/adrs/ADR-002-bitemporal-immutable-branch-model.md)）。
   - 允许使用 `admin_pool` 的例外必须逐条列入本文第 3.11 节的**白名单表**，并满足强制过滤条件；其余任何新接口若收到走 `admin_pool` 查 `episodes` / `assertion_revisions` 代码，在 Code Review 中直接打回。
3. **红线三：保持 MCP 固定 12 个模型工具契约与双输出校验不破坏。**
   - 现有测试硬编码断言 `tools/list` 返回 12 个工具（`mcp_protocol.rs`），[ADR-004](../architecture/adrs/ADR-004-mcp-stateless-dual-mount.md) 规定 `tools/list` 不得因其他工具调用副作用在同一连接上变化。
   - `engine.execute_tool` 对输入做 JSON Schema 校验、对输出也做 JSON Schema 校验（`crates/memtrace-store/src/engine.rs:94-145`）。**凡修改现有工具返回字段，必须先核对 `spec/jsonschema/mcp-tools.schema.json` 对应 `*Output` 是否允许新增属性**，不能改完 Rust 代码导致线上工具返回触发 `MTX-INTERNAL` 输出校验失败。
4. **红线四：前端隐藏不等于权限控制，一切权限与可见性在服务端出口强制执行。**
   - 借鉴 Zep 的 "before data leaves the API"（文档 01 A3）与 Prisma Studio `allowedViews` fail-closed（文档 01 B3）：前端禁用按钮、隐藏菜单只是为了体验；后端每个接口必须独立做 `auth.require_scope(...)` 与 `ensure_space_access(...)` 或 RLS 过滤。

---

## 2. 现有接口与底层能力精确盘点（全部经源码与 Schema 核实）

### 2.1 HTTP 路由现状（`crates/memtrace-server/src/http.rs:25-79`）

`build_router` 把路由分为三组：**公开无鉴权组**、**受 `auth_middleware` 保护的 `/v1/*` 组**、**受 `auth_middleware` 保护的 `/mcp` 组**。

| 方法 | 路径 | 鉴权 | Scope / 权限要求 | 请求参数 | 响应（成功） | 备注与源码行号 |
| --- | --- | --- | --- | --- | --- | --- |
| GET | `/healthz` | 无 | — | — | 200 `{"status":"ok","service":"memtrace"}` | `http.rs:124` |
| GET | `/readyz` | 无 | — | — | 200 `{"status":"ready"}` 或 503 `{"status":"not_ready"}` | 用 `admin_pool` 执行 `SELECT 1`（`http.rs:128-133`） |
| GET | `/metrics` | 无 | — | — | `text/plain; version=0.0.4` Prometheus 文本 | `http.rs:136-138`；含 `http_requests`、`worker_jobs_done`（`http.rs:420`）等指标 |
| GET | `/.well-known/oauth-protected-resource`（含 `/{*rest}`） | 无 | — | — | RFC 9728 PRM JSON：`resource = {public_base_url}/mcp`，`authorization_servers` 取 `jwt.issuer`（无则回退 `public_base_url`） | 供 OAuth 客户端发现授权服务器 |
| ANY | `/mcp` | `auth_middleware` | 按各 MCP 方法/工具检查 | MCP Streamable HTTP（`json_response=true`、`NeverSessionManager`、`legacy_session_mode=false`） | MCP JSON-RPC 响应（`json_response` 模式返回 JSON） | `rmcp` `allowed_hosts` 在此层生效（含 `public_base_url` host、`allowed_hosts_extra`、listen host，`http.rs:30-47`） |
| ANY | `/mcp/mounts/{mprof_id}` | `auth_middleware` | 同上 + MountProfile 权限交集 | 同上，URL 绑定 `mprof_...` | 同上 | `mprof_` 不是密码，仍需 Token 鉴权（ADR-004） |
| POST | `/v1/tools/{tool_name}` | `auth_middleware` | 由对应工具内部决定 | JSON body（工具 `inputSchema` 严格校验） | 200 工具输出 JSON（通过 `outputSchema` 校验后）；失败走 `map_store_error` | `http.rs:58,227-230`；未知工具名报 `invalid_params` |
| GET | `/v1/spaces` | `auth_middleware` | 已认证即可，只返回当前身份可访问空间 | 无 | 200 `{"spaces":[<spaces 整行 JSON>, ...]}` | `rest_list_spaces`（`http.rs:233-253`）：先 `engine.get_allowed_space_ids(&auth)`，再对每个 sid 用 `admin_pool` 执行 `SELECT to_jsonb(s.*) FROM spaces s WHERE tenant_id=$1 AND space_id=$2`。**安全注意见 GAP-08** |
| POST | `/v1/spaces` | `auth_middleware` | `engine.create_space` 内要求 `memory:write`（`spaces.rs:33`）；附带 `grant_principals` 时调 `grant_space_scope`（需相应权限） | body：`space_kind`（可选，默认 `"agent_experience"`，须为 6 种合法值之一）、`policy_config`（可选 JSON）、`grant_principals`（可选 `[{"principal":"...","scopes":["memory:read"]}]`） | **201**（不是 200！前端按 2xx 判断）`v`（含 `space_id` 等）；若附带 grant 失败会返回错误（此时空间可能已创建，UI 需提示"空间已创建但部分授权失败，请检查 grants"） | `http.rs:255-282` |
| POST | `/v1/spaces/{space_id}/grants` | `auth_middleware` | `engine.grant_space_scope`（需 `memory:grant` 或属主权限） | `{"principal":"...", "scopes":["memory:read","memory:write"]}`（`principal` 非空且 `scopes` 非空，否则 400 `{"error":"principal and scopes required"}`） | 200 `{"granted":true}` | `http.rs:285-303`；未提供"列出空间全部 grants"接口（见 GAP-06） |
| GET | `/v1/context-blocks` | `auth_middleware` | `engine.list_context_blocks`（空间读权限） | query **必须**带 `space_id=<uuid>`（用简单字符串切分解析 query，缺则 400 `{"error":"space_id query param required"}`） | 200 `{"blocks":[...]}` | `http.rs:306-321` |
| PUT | `/v1/context-blocks` | `auth_middleware` | `memory:write` + 空间 Write（`context_block.rs:30-31`） | body：`space_id`（必填 UUID）、`block_id`（可选 UUID，不传为新建）、`scope`（`session`/`branch`/`space`，默认 `space`）、`session_id`、`label`（默认 `notes`）、`content`、`token_limit`（默认 2000）、`pinned`（默认 false）、`write_policy`（默认 `agents_with_grant`，可选 `owner_only`/`agents_with_grant`/`consolidator_read_only`）、**`expected_version`**（可选整数，乐观锁） | 200 引擎返回 JSON | `http.rs:324-352`；`context_blocks` 表列含 `version`、`updated_at`（`0001_initial_draft.sql:826-840`） |
| POST | `/v1/worker/run` | `auth_middleware` | **`memory:admin` 或 `memory:policy`**（`http.rs:358`） | 无 | 200 `{"processed": n}` | 同步调用 `engine.process_jobs_once("rest-worker", 128)`，单次最多 128 个任务 |
| GET | `/v1/routing/{space_id}` | `auth_middleware` | `ensure_space_access(Read)` | query 可选 `consistency`（默认 `"session_causal"`；`common.schema.json:110` 枚举有 `strict`/`session_causal`/`per_space_snapshot`/`eventual`） | 200 `resolve_space_routing` 返回的 JSON | `http.rs:392-403` |
| GET | `/v1/exports/{name}` | `auth_middleware` | **`memory:export`**（`http.rs:374`） | 路径 `name` 白名单校验 | 200 二进制字节流（`.zst` 为 `application/zstd`，其余 `application/x-tar`） | `http.rs:370-389`：严格校验只允许 ASCII 字母数字 `.` `_` `-`、不含 `..`、长度 ≤128、后缀 `.mtrace`/`.tar`/`.zst`；从 `data_dir/blobs/exports/` 或 `data_dir/exports/` 用 `std::fs::read` 整读（建议后续改为流式读取） |

**其他现有源码事实**：
- `read_json_body`（`http.rs:204-206`）用 `axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)` 把请求体整体读进内存，上限 **64MB**——因此所有 `/v1/tools/*` JSON 调用不能超过 64MB，且 `.mtrace` 二进制迁移包上传**绝不能**用 base64 塞进 JSON 走该函数（见 GAP-07 流式方案）。
- 后台 worker（`spawn_background_worker`，`http.rs:406-444`）：当 `cfg.enable_worker` 为 true 时，按 `cfg.worker_poll_ms`（下限 50ms）周期循环，每轮 `process_jobs_once` 处理 **32** 个任务，每约 60 秒调 `cleanup_orphan_partial_hnsw_indexes()` 回收孤儿部分 HNSW 索引并累加指标 `worker_jobs_done` / `worker_errors`。
- `allowed_hosts` 作用范围澄清：`scfg.allowed_hosts` 只传给了 `StreamableHttpService`（即 `/mcp` 与 `/mcp/mounts/{id}`），**`/v1/*` 路由本身没有 Host 白名单中间件**。未来 `/console` 静态页面挂在普通 axum 路由上不会受 MCP `allowed_hosts` 拦截；团队内网通过 `http://<服务器IP>:8765/console` 访问页面和 `/v1` 接口可行（但若浏览器页跨域调 `/mcp` 或远端 Host 与 `public_base_url` 不符，仍需按需在 `allowed_hosts_extra` 中配置允许的 Host）。

### 2.2 统一错误格式 `map_store_error` 与前端错误处理映射（`http.rs:162-198`）

所有引擎 `StoreError` 经 `map_store_error` 返回，响应 JSON 体固定为：

```json
{
  "error": "<e.code，机器可读错误码>",
  "message": "<e.message>",
  "public_message": "<e.public_message()，面向外部调用者的安全描述>",
  "latest": null
}
```

HTTP 状态码映射规则（**前端拦截器必须同时看 HTTP 状态和 body 里的 `error` 字段，不能只看状态码**）：

| HTTP 状态 | 触发条件（源码 `http.rs:163-177`） | 典型错误码 `body.error` | 前端标准处理动作 |
| --- | --- | --- | --- |
| 400 | `e.is_protocol == true`；或其他不在特例中、且 `code` 不含 `CONFLICT`/`POLICY` 的错误 | 参数 Schema 校验失败（`is_protocol`）；`MTX-TAG-IMMUTABLE`；`MTX-NOT-CONFIGURED`；`MTX-INVALID-PARAMS` 类 | **Tag 冲突**：`error=="MTX-TAG-IMMUTABLE"` → 提示"标签已指向其他不可变 commit"，展示 `latest`（若有）并引导换名；**迁移未启用**：`error=="MTX-NOT-CONFIGURED"` → 在 P09 显示灰色能力未开启横幅而非报错弹窗；其余参数错误高亮表单对应字段并展示 `public_message` |
| 401 | `auth_middleware` 认证失败（`http.rs:113-120`），返回 `{"error":"unauthorized","message":"..."}` 并带 `WWW-Authenticate` 头 | `"unauthorized"` | 触发重新登录流程；不清空当前页面路由与只读查询条件 |
| 403 | `code` 为 `MTX-SCOPE-DENIED` / `MTX-SPACE-FORBIDDEN` / `MTX-POLICY-DENIED`（带 `WWW-Authenticate` 头） | `MTX-SCOPE-DENIED`、`MTX-SPACE-FORBIDDEN`、`MTX-POLICY-DENIED` | 显示无权限卡/按钮置灰提示；若 `inspect` 可预检则同步刷新该空间 `effective_scopes` 缓存；**不要当成空数据展示** |
| 404 | `code == "MTX-NOT-FOUND"` | `MTX-NOT-FOUND` | 详情抽屉显示"对象不存在或已被删除/不可见"（RLS 下不可见与不存在同样表现为查不到，防枚举） |
| 409 | `code` 为 `MTX-VERSION-CONFLICT` / `MTX-IDEMPOTENCY-KEY-REUSED`；或 **`code` 含 `"CONFLICT"` 或 `"POLICY"` 子串的任何其他错误** | `MTX-VERSION-CONFLICT`、`POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED`（含 `"POLICY"`！） | 乐观锁冲突：提示"数据已被他人更新"，提供「查看最新版本（`latest`）并合并重试」；`POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED`：即使状态码是 409 也要识别 `error` 字符串，给出"该 Token 未授权人格迁移（persona_transfer），请改用 provenance_preserve 或申请授权"专门引导 |
| 500 | `code == "MTX-INTERNAL"` | `MTX-INTERNAL` | 显示通用服务异常提示 + `public_message`，记录 correlation 时间供查服务端日志，不无限自动重试非幂等写操作 |

### 2.3 `memtrace_inspect` 七种 `kind` 精确契约（`ops.rs:823-997` + `inspectInput`/`inspectOutput`）

- 公共入参：`kind`（必填，7 选 1）与 `space_id`（必填 UUID，**全部是空间内查询，没有跨空间聚合**）；`limit`（可选整数，默认 50，服务端 `.clamp(1, 500)`）。公共权限：`memory:read` scope + `ensure_space_access(Read)`。
- 统一返回信封（`ops.rs:996`）：**`{"kind": "<kind>", "records": [...]}`**。
  - `inspectOutput` Schema（`mcp-tools.schema.json:1675-1696`）：顶层 `additionalProperties:false`，属性有 `kind`、`records`、`next_cursor`（string，**Schema 已预留但目前代码没返回**）；`records.items` 是 `{"type":"object"}`（**没有 `additionalProperties:false`**）。
  - **结论**：在 `records` 的元素对象里增加字段不会触发 `validate_tool_output` 失败，属于**非破坏性输出扩充**（GAP-04 安全可行）；如果还想在顶层返回 `next_cursor` 也已符合现有 Schema。

| `kind` | 专用可选入参 | SQL 过滤与排序（`run_in_tenant_tx` RLS 内） | `records` 每项实际字段 | 已知局限 / 缺口 |
| --- | --- | --- | --- | --- |
| `provenance` | `revision_id`（可选 UUID；不传则返回空间内前 limit 条） | `evidence_links JOIN episodes`，`$2::uuid IS NULL OR el.revision_id=$2`，无显式 ORDER BY，`LIMIT limit` | `revision_id`, `episode_id`, `role`（supports/contradicts）, `trust_tier`, `experiencer_id`；若 `span_start`/`span_end`/`inline_text` 均存在则附 `span_start`, `span_end`, `quote` | 不返回源 Episode 完整正文（需 GAP-01 详情接口）；非 `inline_text` 或字节偏移不在 UTF-8 字符边界时无 `quote`；SQL 查了 `quote_sha256` 未放入返回（GAP-04 补）；无 `branch_id` 过滤 |
| `why_recalled` | `pack_id`（可选 UUID；不传则返回该空间最近 limit 次 trace） | `retrieval_traces WHERE space_id=$1 AND ($2::uuid IS NULL OR pack_id=$2) ORDER BY created_at DESC` | `pack_id`, `trace`（原始 JSON，内含每条 item 的 `included` / `exclude_reason` / `channels` / `score` 等） | 依赖 trace 已落库（若异步写入需重试）；只按 `space_id` 查 |
| `history`（`item_id` 为空） | `branch_id`（可选 UUID 过滤分支）、`limit` | `space_commits WHERE space_id=$1 AND ($2::uuid IS NULL OR branch_id=$2) ORDER BY local_seq DESC` | `commit_id`, `branch_id`, `local_seq`, `space_seq`, `committed_at`（RFC3339）, `reason` | **SQL 已查 `author_principal_id` 但漏放 JSON**；也缺 `actor_agent_id`/`parent_commit_id`/`policy_version`（GAP-04 补） |
| `history`（传了 `item_id`）或 `revisions` | `item_id`（UUID，匹配 `assertion_id=$2 OR revision_id=$2`）、`limit`（`branch_id` 在此 SQL 分支未用于过滤！） | `assertion_revisions WHERE space_id=$1 AND ($2::uuid IS NULL OR assertion_id=$2 OR revision_id=$2) ORDER BY created_at DESC` | `revision_id`, `assertion_id`, `predicate_id`, `initial_status`, `valid_from`, `valid_to`, `created_at`, `confidence` | **不含 `object_value`/`object_entity_id`/`subject_entity_id`**，画不出值 diff（GAP-04 补）；`epistemic_origin` SQL 查了但没放入 JSON（GAP-04 补）；`revisions` 传 `branch_id` 不会过滤分支，前端不要以为传了就生效 |
| `effective_access` | 无 | `self.resolve_space_scopes(auth, space_id)` | `principal_id`（当前调用者）、`space_id`、`effective_scopes`（字符串数组）、`persona_transfer_authorized`（bool） | **只返回当前调用者自己**在这个空间的有效权限，不是空间所有被授权成员列表（成员列表见 GAP-06） |
| `job` | `job_id`（可选 UUID；不传则取该空间最近 limit 个任务） | `jobs WHERE space_id=$1 AND ($2::uuid IS NULL OR job_id=$2) ORDER BY updated_at DESC` | `job_id`, `kind`, `status`, `attempt`, `max_attempts`, `checkpoint`, `run_after` | 不支持按 `status` 过滤，且只取前 limit 条；SQL 查了 `updated_at` 未放入 JSON（GAP-04 补 `updated_at` 与 `lease_owner`/`lease_expires_at`）；跨空间概览需 GAP-02 |
| `rollback_impact` | `commit_id`（需传才查）、`branch_id`（可选限定后续提交所在分支） | 先查 `commit_id` 对应 `local_seq`（**不校验 `branch_id` 是否匹配该 commit 的分支**），再查 `local_seq > base_ls` 的 `space_commits` | `commit_id`, `branch_id`, `local_seq`, `reason`, `will_be_superseded_by_compensation: true` | `commit_id` 不存在时静默返回 `records: []`（GAP-04 或前端先核对存在性）；无分页 LIMIT（提交极多时会一次返回全部后续提交——**建议 GAP-09 或 GAP-04 顺手加 `.limit` 保护，如对 `rollback_impact` 应用 `limit` 上限并返回 `truncated`**！检查 `ops.rs:979` SQL 确实没有 `LIMIT $x`，只有 `WHERE ... local_seq > $3 ORDER BY local_seq`——所以 `rollback_impact` 目前**不受 `limit` 参数约束**！大分支回滚影响查询会一次拉出几万条 commit，必须给前端和后端同时加上限保护） |

> **刚核实出的新细节（补充 `rollback_impact` 无 LIMIT 风险）**：`ops.rs:979` 的 `rollback_impact` SQL 是 `WHERE space_id=$1 AND ($2::uuid IS NULL OR branch_id=$2) AND local_seq > $3 ORDER BY local_seq`，**没有写 `LIMIT`**——虽然函数入口解析了 `limit` 参数，但其他分支都用了 `LIMIT $3`，唯独 `rollback_impact` 没用！如果分支有几万个后续提交，调用一次 `rollback_impact` 会把几万行全拉进内存并包在 JSON 返回。我们把它加入 **GAP-04/GAP-09** 后端修正项：`rollback_impact` 补上 `LIMIT $4`（应用 `limit`）并在超限时截断标记，保证前端预览弹窗不卡死。

### 2.4 其余 11 个工具的入参、权限与副作用速查（供前端表单组装）

所有调用均可通过 `POST /v1/tools/{tool_name}`（body 直接为工具入参 JSON 对象，无需包 `{arguments:...}`——`http.rs:227` 直接把 `body` 传给 `engine.execute_tool`）执行。

| 工具 | 控制台主要用途 | 核心入参（`additionalProperties:false`，未用字段必须删掉） | Scope 与空间权限要求 | 返回要点与风险提醒 |
| --- | --- | --- | --- | --- |
| `memtrace_recall` | 纯召回测试、通道消融、`explain` 排名 | `query`, `space_id`（或 `space_ids` / `mount_id` / `mount_profile_id`）, `top_k`, `channels`（`["bm25","dense","time","graph"]` 子集）, `memory_types`, `as_of:{valid_at?,known_at?}`, `explain:true` | `memory:read`（`recall.rs:756`）+ 空间 Read | 返回 **`results`** 候选数组（键名是 `results`）与 `channel_ranks`（`explain:true` 时，`memory_types` 用 `episodic`/`semantic`/`procedural` 而非 `episode/fact/rule`）；不产生 ContextPack 文本也不写 `retrieval_traces` |
| `memtrace_context` | ContextPack 实验室主调用（P04） | `query`*, `token_budget`*, `space_ids`（数组，非 `space_id`）/`mount_id`/`mount_profile_id`, `memory_types`（`episodic`/`semantic`/`procedural` 等）, `as_of`, `tool_manifest`，以及 P0 新增可选透传 `channels`/`top_k`/`include_disputed` | `memory:read`（`recall.rs:811`）+ 空间 Read | 返回 `pack_id`, `text`, `sections`（`{section, items: contextItem[]}[]`）, `snapshot_commits`, `used_tokens`, `budget_tokens`, `partial`, `causal_token`, `warnings`；写 `retrieval_traces`（P0 起 trace items 含 `uri`/`item_kind`/`section`/`channels`/`included`/`exclude_reason`） |
| `memtrace_remember` | 新建空间后写入测试数据、手动补录情景/事实/规则 | `kind` ∈ `episode`/`fact`/`rule`, `space_id`（或挂载目标）, `content` 等（按 `rememberInput` 具体字段）, `sync` ∈ `raw`(默认)/`indexed`/`extracted` | `memory:write`（`ops.rs:27` 等）+ 空间 Write | `kind="rule"` 写入规则候选 `procedure_versions`（初始 `init_status` 非 active）并**自动创建 `proposals` `kind='activate_rule'` 提案**（`facts.rs:948-975`）；`sync="extracted"` 触发抽取 job 异步完成 |
| `memtrace_correct` | 记忆纠正/失效/取代/擦除/恢复 | `mode` ∈ `invalidate`/`supersede`/`correct`/`erase`/`restore`, `target_kind` ∈ `assertion`(默认)/`procedure`/`episode`/`source`, `item_id`（UUID，`source` 模式改用 `selector`）, `reason` | `erase` → **`memory:erase`**；其他 mode → `memory:write`；**`target_kind=="procedure"` 且非 erase 额外需 `memory:policy`**（`facts.rs:1030-1036`）+ 空间权限 | episode `erase` 清空正文/哈希/检索串、删向量 `embeddings_mp_default`、`acl_epoch+1`、写审计与 commit（`facts.rs:1051-1070`），成功后 P03 应重新拉详情并展示墓碑态 |
| `memtrace_conflict` | 冲突集与提案的查询与裁决 | `action` ∈ `list`/`get`/`resolve`/`approve`/`reject` + 对应 ID 字段（见下） | `list`/`get`：`memory:read` + 空间 Read；`approve`/`reject`：**`memory:policy`**（收 **`proposal_id`**）；`resolve`：**`memory:write`** + 空间 Write（收 **`conflict_id`**） | 见文档 03 D2/D3/D4 与本文 GAP-03/GAP-09：list 只列 `conflict_sets` 不列 `proposals`；`resolve` 的 `resolution` 未知字符串静默选第一条、`accept_edit` 漏 `edited_content` 仍标记 resolved（高危，需 GAP-09 修） |
| `memtrace_procedure` | 程序查询、匹配、`check_binding` 预检、运行反馈 `report_run` | `action` ∈ `match`/`get`/`check_binding`/`report_run`，`space_id` 或挂载参数、`query`（match）、`procedure_id`/`procedure_version_id`（按 Schema）、`tool_manifest`（`[{name, server_id?, description?, input_schema?, operation?}]`，`additionalProperties:false` 已核实）、`run_report`（`report_run` 必填：`{task_run_id, procedure_version_id, outcome}`） | 入口统一 `memory:read`（`proc.rs:164`）；`action=="report_run"` 额外 **`memory:write`**（`proc.rs:176`） | 晋升（approve）**不走** `memtrace_procedure`，走 `memtrace_conflict(action="approve")`！`report_run` 的 `outcome`: `success`→helpful、`failure`→harmful、其他→neutral（`proc.rs:181-183`）。`binding_report` 项含 `procedure_version_id, status, mapped_tools, missing_capabilities, notes` |
| `memtrace_branch` | 分支 fork/tag/diff/merge/revert/rebase | `action` + `space_id`* + 各动作参数（精确表见文档 03 P08） | `fork`/`diff`：空间 Read；`tag`/`revert`/`rebase`：空间 Write；`merge`：空间 Read + **目标分支写权限 `ensure_branch_write_access`**（dry_run 也查） | `merge.dry_run` 默认 true；`revert`/`rebase` **无 dry_run 直接执行**；`tag` 不可变（`MTX-TAG-IMMUTABLE`）；`merge` 有冲突返回 `status="approval_required"` 并创建 `proposals(kind='branch_merge')` |
| `memtrace_mount` | 创建/查询/描述/撤销挂载 | `action` ∈ `create`/`list`/`describe`/`revoke`；create 参数见文档 03 P06 | create 基础 `memory:read` + 空间 Read；`live_rw` 需空间 `Write`；`persona_transfer` 需 `persona_transfer_authorized`；revoke 按属主/权限 | `fork`/`overlay` 立即建新私有分支；返回 `endpoint_url`、`mcp_config`、`mounts[]`、`mount_profile_id` |
| `memtrace_transfer` | `.mtrace` 导入导出（P09） | `action` ∈ `export_plan`/`export`/`import_plan`/`import`；`space_id`, `branch_id`, `commit_id`, `from_commit_id`, `package_kind` ∈ `snapshot`/`incremental`/`filtered_subset`/`redacted_skill_pack`/`dr_clone`, `include_vectors`, `redaction_profile`, **`upload_url`**（import 来源 URI，格式 `uri`）, `conflict_policy` ∈ `into_new_space`/`into_new_branch`/`skip`/`keep_scoped_both`/`supersede_by_policy`/`fail_on_conflict`, `target_space_id`, `target_branch_id`, **`dry_run`（Schema default true）**, `import_plan_id`（UUID）, `plan_hash`（`sha256:...` 格式 `sha256Digest`） | 由 transfer handler 内部校验（导出/下载需 `memory:export`） | **真实导入必须显式传 `dry_run:false` + `import_plan_id` + `plan_hash`**（不要依赖 Schema `default` 自动注入！JSON Schema 校验器不会修改对象填默认值）；返回 `status` ∈ `planned`/`uploading`/`running`/`completed`/`failed`/`dry_run`，可能带 `job_id`（异步任务时前端轮询）；`import` 真实执行用 `plan_hash` 校验预检未变（防 TOCTOU） |
| `memtrace_feedback` | 在详情/探针对某条结果给有用/有害反馈 | `verdict` 与 `task_run_id`（均必填）+ 目标标识（按 `feedbackInput` Schema） | 按引擎反馈权限（写权限/读+反馈范围） | 记入程序 `stats` 或条目反馈统计；UI 可在详情抽屉放「👍 有帮助 / 👎 有误」轻反馈（L1 确认或轻提示） |
| `memtrace_consolidate` | 固化面板手动触发固化/去重/层级重算 | `space_id`*, `mode` ∈ `propose`(默认)/`commit`/`dry_run`, `target` ∈ `space`/`branch`/`session`/`time_window`（按 Schema 条件）, `branch_id`, `kinds`（默认 `["observations","profiles","procedures","dedupe","hierarchy"]`） | **`memory:write` + 空间 Write（含 `dry_run`！）**（`ops.rs:27,31`） | 只有 `dry_run` 纯只读（返回 `status:"dry_run"`）；`propose` 返回 `proposal_ids` 与 `summary` 且 `dedupe`/`hierarchy` 会实际写库（`ops.rs:329-335`）；`commit` 直接提交（`mode_commit` 字段） |

### 2.5 认证底层与权限原语（`authn.rs` 与 `ScopeName`）

- **已支持的凭证类型**（`crates/memtrace-server/src/authn.rs`）：
  1. `local_bearer_token`：本地开发便捷 token，认证为 `local:owner` 全权 principal；
  2. 配置文件 `api_tokens`：静态配置的 token，每条映射指定 `principal`、`scopes`、可选 `tenant_id`/`space_ids`/`persona_transfer`；
  3. `v1.` 前缀 HMAC 票据（短期签名票据）；
  4. 数据库 API Key：`mtk_...` 形式（`memtrace token issue` CLI 签发，哈希存 `api_keys` 表，含 `principal`、`scopes`、可选 `space_ids` 与过期时间 `exp`——见 `cli.rs:549` 插入参数）；
  5. **JWT**（`jwt` 配置块：`issuer` / `audience` / `jwks_url` 或 `jwks_json` / `default_scopes`；支持 RS256/384/512、ES256/384；JWKS 缓存 300s、未知 `kid` 强制刷新、拉取超时保护；`scope`/`scp` claim 映射 `ScopeName`；`sub` 清洗映射为 `usr:<sub>`；支持 `persona_transfer` scope 判定）。Batch C 已在真实 Keycloak 上全链路验证过 JWT 验签与 OAuth PRM 流程。
- **`ScopeName` 七个枚举**（`memtrace_core::types::ScopeName`）：
  `memory:read`、`memory:write`、`memory:policy`、`memory:export`、`memory:grant`、`memory:erase`、`memory:admin`。
- **空间级权限与 RLS**：除 Token 自带 scopes 外，引擎还通过 `ensure_space_access(auth, space_id, scope)` 检查空间 ACL/属主授权；业务 SQL 在 `run_in_tenant_tx` 中 `SET LOCAL ROLE memtrace_app` 并设置 `app.authz_ticket` HMAC 票据 GUC，PostgreSQL RLS 策略强制校验 `tenant_id`、principal 与空间可见性。`mounts` 表 RLS 甚至额外要求 `owner_principal_id = ticket_principal()`（同租户 Alice 也看不到 Bob 的挂载句柄，ADR-004）。

---

## 3. 后端 API 缺口清单与精确契约设计（`GAP-01`–`GAP-10`）

> 设计说明：
> - 下列新接口路径建议统一挂在 `/v1/` 下并全部加入现有 `protected` Router（自动经过 `auth_middleware`）。
> - 请求/响应中凡涉及 UUID 均按字符串序列化；时间戳统一 RFC3339（UTC 带 `Z` 或偏移）。
> - **新接口返回格式**：业务只读列表统一 `{items: [...], next_cursor: string|null, ...}`（`next_cursor` 为 `null` 表示已到末尾；不使用 offset 深分页）。
> - 优先级说明：**P0 必须** = MVP 必需；**P1 必须** = 治理/挂载/迁移闭环必需；**P2 增强** = 运维与审计增强。

### GAP-01（P0 必须）：空间内三类对象分页列表与单条详情接口

**为什么现有接口不够**：`inspect(revisions)` 不含 object 值与主体实体、不支持游标分页和状态过滤；没有 `episodes` 浏览接口；`memtrace_procedure(action="match")` 是按语义匹配不是全量列表。P02 分类网格与 P03 详情抽屉离不开这组接口。

**连接池与隔离**：**全部走 `engine.store.run_in_tenant_tx(auth, ...)`（RLS 业务事务）**，查询时 SQL 显式带上 `space_id = $1` 并利用 `tenant_id` RLS 策略兜底；绝不走 `admin_pool`。

#### 1) `GET /v1/spaces/{space_id}/episodes`

- **Scope**：`memory:read` + `ensure_space_access(Read)`。
- **Query 参数**（全部可选，除分页外后端校验白名单枚举）：
  - `branch_id`（可选 UUID；按分支关联情景过滤，默认不过滤或按默认分支关联视图——`record_branch_episode` 记录了分支与 episode 关联，实施时以现有分支情景关联表/视图为准）；
  - `limit`（整数，默认 50，clamp 1..200）、`cursor`（不透明 base64url 字符串，编码 `(occurred_from, episode_id)` 或 `(created_at, episode_id)` 游标）；
  - `session_id`（string）、`actor_id`（string）、`experiencer_id`（string）、`source_kind`（7 枚举之一）、`trust_tier`（6 枚举之一）、`sensitivity`（`public`/`internal`/`confidential`/`pii`）、`modality`（4 枚举之一）；
  - `q`（string，长度 ≤200；走现有 `search_documents` / `search_body` 的 FTS/ILIKE 前缀索引查询，**禁止把未转义的 `%`/`_` 拼成任意慢 LIKE**——转义通配符或复用现有检索工具函数）；
  - `occurred_from_gte` / `occurred_from_lt`（RFC3339 时间）、`include_erased`（bool，默认 `true`）。
- **SQL 语义要点**：走 `idx_episodes_time (tenant_id, space_id, occurred_from DESC)` 或 `idx_episodes_session`；排序固定 `ORDER BY occurred_from DESC, episode_id DESC` + 游标 `(occurred_from, episode_id) < ($c1, $c2)`（利用主键做 tie-breaker 保证分页稳定不重不漏）；多取 `limit+1` 条判断 `next_cursor`。
- **响应 200**：
  ```json
  {
    "items": [
      {
        "episode_id": "uuid",
        "session_id": "sess-42",
        "actor_id": "usr:alice",
        "experiencer_id": "agent:alpha",
        "subject_ids": ["agent:alpha"],
        "source_kind": "user_direct",
        "trust_tier": "trusted_first_party",
        "modality": "actual",
        "polarity": "positive",
        "sensitivity": "internal",
        "reference_time": "2026-12-26T10:00:00Z",
        "occurred_from": "2026-12-26T09:58:00Z",
        "occurred_to": null,
        "time_precision": "second",
        "preview_text": "我上周已经搬到了上海……(前120字符纯文本摘要，服务端截断)",
        "content_format": "inline_text",
        "erased_at": null,
        "legal_hold": false,
        "import_batch_id": null,
        "created_at": "2026-12-26T10:00:01Z"
      }
    ],
    "next_cursor": "eyJvIjoiLi4uIn0",
    "limit": 50
  }
  ```
  - 列表接口**只返回 `preview_text`（≤120 字符）不返回完整大正文**，减小网络载荷；完整正文由下面的单条详情接口返回。已擦除行 `erased_at` 非空且 `preview_text` 固定返回 `null`（不从别处拼出已擦除内容）。

#### 2) `GET /v1/spaces/{space_id}/episodes/{episode_id}`

- **Scope**：`memory:read` + `ensure_space_access(Read)`（RLS 查不到返回 404，与不存在一致）。
- **响应 200**：返回完整 `episodes` 白名单字段，包含 `content`（原样 `{"inline_text":"..."}` 或 `{"inline_json":{...}}`，若 `erased_at` 非空则 `content: null`）、`content_sha256`、`blob_sha256`/`blob_bytes`、`occurred_during`、`time_zone`、`time_text`、`retention_until`、`legal_hold`、`erased_at` 等；并附带聚合的反向引用摘要 `refs`：`{"evidence_for_revision_ids": ["uuid", ...], "evidence_count": 5}`（查 `evidence_links WHERE episode_id=$1` 利用 `idx_evidence_episode`）。

#### 3) `GET /v1/spaces/{space_id}/assertions`

- **Scope**：`memory:read` + `ensure_space_access(Read)`。
- **Query 参数**：`branch_id`（可选，不传用空间 `default_branch_id`；指定后用于计算 `effective_state`）、`as_of_valid_at`、`as_of_known_at`（可选 RFC3339，用于双时态列表切片）、`state`（按**分支有效状态**过滤，7 态之一或逗号分隔多个，如 `active,corroborated`）、`subject_entity_id`（UUID）、`predicate_id`（string）、`q`（string ≤200，过滤 `object_value` 文本或实体 `canonical_name`）、`modality`、`polarity`、`include_inactive`（默认 false 仅当 `state` 未指定时的简化选项；推荐前端直接传明确的 `state` 列表）、`limit`、`cursor`。
- **核心 SQL 语义（在 RLS 事务内）**：
  - 先确定分支 `b`（`branch_id` 或默认分支）与该分支在 `known_at`（缺省当前最新）对应的 `local_seq` 上界 `max_seq`；
  - 对候选 `assertion_revisions r`（按 `branch_assertion_events` 归属分支关联，或按空间内修订联表最新分支事件）求分支状态投影：每个 `assertion_id` 在 `branch_assertion_events`（`event_seq` 对应不超过 `max_seq` 的最新一条）取 `(revision_id, state)`——若 `state='retracted'` 则 `current_revision_id` 为 NULL；
  - 返回的每一行代表「分支当前指针指向的断言视图」，字段同时给出 `effective_state` 与该 `revision_id` 行的 `initial_status`（两者同时给，UI 优先展示 `effective_state`）。若 SQL 投影较复杂，可在 `memtrace-store` 复用已有的 `branch_state_map(conn, space_id, branch_id, local_seq)` 函数（`branch.rs:15` 已有这个现成函数返回 `BTreeMap<Uuid(assertion_id), (Option<revision_id>, String(state))>`！）——**强烈建议直接复用现成的 `branch_state_map`**，它已经在分支 diff/revert 里实现并测试过分支状态投影逻辑，不用手写一套容易写错的 SQL！
- **响应 200**：
  ```json
  {
    "branch_id": "uuid",
    "items": [
      {
        "assertion_id": "uuid",
        "revision_id": "uuid 或 null(retracted时)",
        "subject_entity_id": "uuid",
        "subject_name": "张三",
        "subject_type": "Person",
        "predicate_id": "lives_in",
        "object_entity_id": null,
        "object_value": "上海",
        "effective_state": "active",
        "initial_status": "active",
        "valid_from": "2026-11-10T00:00:00Z",
        "valid_to": null,
        "confidence": 0.95,
        "modality": "actual",
        "polarity": "positive",
        "epistemic_origin": "stated",
        "trust_tier": "trusted_first_party",
        "supports_count": 2,
        "contradicts_count": 0,
        "created_at": "2026-12-26T08:00:00Z"
      }
    ],
    "next_cursor": "..."
  }
  ```

#### 4) `GET /v1/spaces/{space_id}/assertions/{assertion_id}`（单条断言详情聚合）

- **Scope**：`memory:read` + 空间 Read；RLS 内查询。
- **Query**：`branch_id`（可选）。
- **响应 200**：`assertion_id`、分支当前投影（`effective_state`, `current_revision_id`）、`revisions` 全量/分页列表（每项含 `revision_id, subject_entity_id, predicate_id, object_entity_id, object_value, scope, valid_from, valid_to, time_precision, reference_time, modality, polarity, confidence, initial_status, epistemic_origin, created_at`）、`links`（`revision_links` 中与这些 `revision_id` 相关的 `from_revision_id, to_revision_id, link_type, created_by, created_at` 列表，供 P03 References 面板展示 `SUPERSEDES`/`CONTRADICTS` 等 7 类关系）、`conflict_memberships`（该断言各 revision 出现在哪些 `open` `conflict_id` 中，方便详情页一键「前往处理冲突」）。对于单条修订值/对象实体详情也可由 `GET .../revisions/{revision_id}` 或本聚合接口覆盖——**推荐本聚合接口一次返回，前端 P03 只调一次 + `provenance`**，减少瀑布请求。

#### 5) `GET /v1/spaces/{space_id}/procedures` 与 `GET /v1/spaces/{space_id}/procedures/{procedure_id}`

- **Scope**：`memory:read` + 空间 Read；走 `run_in_tenant_tx` RLS。
- **列表 Query**：`status`（7 态多选）、`kind`（`case`/`rule`/`workflow`/`skill_package`）、`risk_tier`（4 态）、`q`（匹配 `name`/`display_description`）、`limit`、`cursor`。
- **列表返回项**（联表 `procedures p` 与 `procedure_versions pv` 取 `pv.procedure_version_id = p.current_version_id` 或最新版本，同时可返回 `active_version_id` 如果有 active 版本指针）：
  `{procedure_id, name, current_version_id, version_seq, display_description, kind, status, risk_tier, origin_trust_tier, target_role, stats, valid_from, valid_to, updated/created_at}`。
- **详情返回**：`procedure` 基本信息 + 指定/当前 `procedure_version` 完整字段（`rule`, `workflow`, `skill_manifest` jsonb、`derived_from_revision_ids`、`derived_from_episode_ids`、`activation`、`stats`、`created_by`）+ 其他版本摘要 `versions: [{procedure_version_id, version_seq, status, created_by, created_at}]` + 关联的 `pending` `proposals`（`proposal_id, kind, status` 列表，便于用户看到这个技能正有一个待审批晋升提案）。

#### 6) 其他轻量空间内列表（供左树角标与分支选择器，P0 顺带实现）

- `GET /v1/spaces/{space_id}/branches`（需 `memory:read` + 空间 Read，RLS）：返回 `branches` 列表 `{branch_id, name, status, parent_branch_id, head_commit_id, owner_principal_id, created_at}`（`branches` 具体列名以 `0001_initial_draft.sql` 中 `CREATE TABLE branches` 定义为准实现，上文已确认含 `head_commit_id`、`status` ∈ `active`/`archived`/`merged`、`name`、`parent_branch_id`、`owner_principal_id`）+ `tags` 列表（或 `include_tags=true` 时附 `tags: [{tag_name, commit_id}]`）。
- `GET /v1/spaces/{space_id}/summary`（轻量计数汇总，供 P01 首页与左树角标）：在 RLS 事务内一次返回精确或受限计数 `{open_conflicts, pending_proposals, active_mount_profiles, jobs_by_status:{queued,leased,running,failed,dead_letter}, latest_commit:{commit_id, local_seq, committed_at, reason}}`（计数查询加 `WHERE status='open'` 等走部分索引或限制扫描，避免全表慢 COUNT）。有了它，P01 与左树角标**不必为了数冲突去拉 100 条 conflict 列表**，也不会低估超过 100 的数量（消除文档 03 P01 提到的 LIMIT 100 低估问题）。

---

### GAP-02（P1 必须）：任务队列筛选与运维状态聚合接口

**现状不足**：`inspect(kind="job")` 不能按 `status` 过滤，只按 `updated_at DESC` 取前 `limit` 条，跨空间还要逐空间调用；`jobs` 的 `lease_owner`、`lease_expires_at`、`updated_at` 未返回；部分 HNSW 索引与孤儿索引回收无只读查看接口。

#### 1) `GET /v1/spaces/{space_id}/jobs`

- **Scope**：`memory:read` + `ensure_space_access(Read)`（或要求 `memory:policy`/`memory:admin` 才能看全部空间——建议普通有空间读权限的用户也能看本空间 job 状态以便排查自己记忆为何未 indexed，但 `checkpoint` 里若可能含敏感输入片段则默认只给 `memory:policy`/`admin` 返回完整 `checkpoint`，普通读用户只给摘要；为简单与安全起见，也可约定本接口需要 `memory:read` 且对 `checkpoint` 仅返回 keys/大小摘要，完整 JSON 仅 `memory:admin`/`policy` 可见）。
- **Query**：`status`（7 态多选逗号分隔）、`kind`、`limit`（默认 50，上限 200）、`cursor`（编码 `(updated_at, job_id)`）。
- **执行方式**：`run_in_tenant_tx` RLS 内查 `jobs`，利用 `(tenant_id, space_id, status, updated_at DESC)` 索引（若无该组合索引，在本迁移迭代补一个 `CREATE INDEX IF NOT EXISTS ... ON jobs (tenant_id, space_id, status, updated_at DESC)` 迁移，属于正常增量迁移）。
- **响应 200**：`{items:[{job_id, kind, status, attempt, max_attempts, run_after, lease_owner, lease_expires_at, updated_at, checkpoint_summary}], next_cursor, counts_by_status:{queued, leased, running, succeeded, failed, dead_letter, cancelled}}`（`counts_by_status` 为同空间各状态精确计数，一次性算好供运维状态卡展示，不受 `limit` 截断影响）。

#### 2) 部分 HNSW / 向量索引观测接口（可并入 P2 运维增强）

- `GET /v1/spaces/{space_id}/index-status`（**Scope：`memory:admin` 或 `memory:policy`**）：
  - 第一步先在 `run_in_tenant_tx` 中校验该 `space_id` 属于当前 `auth.tenant_id` 且调用者有权访问（`ensure_space_access`）；
  - 第二步用只读事务查 `pg_indexes` / `pg_class` / `pg_index`（`indisvalid`, `indisready`）中属于 MemTrace 向量表（如 `embeddings_mp_default` 及各空间**部分 HNSW 索引**命名规则匹配）的索引名、大小 `pg_relation_size(indexrelid)`、是否有效；
  - 严格按空间标识过滤索引清单，**只返回已确认属于当前 `tenant_id` 下该 `space_id` 的索引行**（禁止把全库所有租户的 `pg_class` 原样倒出）；
  - 返回 `{space_id, default_vector_table_indexes:[{name, size_bytes, indisvalid, indisready}], partial_hnsw_indexes:[...], recent_orphan_cleanup_hint:"系统后台每分钟自动清理孤儿部分 HNSW 索引（见 http.rs:429）"}`。

---

### GAP-03（P0 尾/P1 必须，建议提前到 P0）：提案 `proposals` 列表与冲突成员详情接口

> 附：P01 首页与左树角标需要的「`open` 冲突精确计数、`pending` 提案精确计数、`jobs` 各状态精确计数」统一由 GAP-01 第 6 项 `GET /v1/spaces/{space_id}/summary` 提供，避免 `memtrace_conflict(list)` 的 `LIMIT 100` 造成计数低估。

**这是全篇最关键的缺口之一**：现有 `memtrace_conflict(action="list")` 只查 `conflict_sets`（且每空间 LIMIT 100），不查 `proposals`；`action="get"` 传 `conflict_id` 也不返回 `conflict_members` 成员值。没有这个接口，控制台里**根本列不出任何待审批的 `activate_rule` / `promote_procedure` / `branch_merge` 提案，也看不到冲突集里双方的具体值**（审批台 P07 会沦为摆设）。工作量很小（纯只读 SELECT），强烈建议在 P0 阶段就一并交付。

#### 1) `GET /v1/spaces/{space_id}/proposals`

- **Scope**：`memory:read` + 空间 Read；**`run_in_tenant_tx` RLS** 内查 `proposals`（让 RLS 自己控制行可见性）。
- **Query**：`status`（`pending`/`approved`/`rejected`/`applied`/`expired` 多选，默认 `pending`）、`kind`（`activate_rule`/`promote_procedure`/`procedure_candidate_draft`/`branch_merge` 等字符串精确匹配）、`limit`（默认 50，上限 200）、`cursor`（`(created_at, proposal_id)`）。
- **响应 200**：
  ```json
  {
    "items": [
      {
        "proposal_id": "uuid",
        "kind": "activate_rule",
        "status": "pending",
        "target_branch_id": "uuid",
        "base_commit_id": "uuid",
        "created_by": "agent:alpha",
        "created_at": "2026-12-26T10:00:00Z",
        "payload": {"procedure_version_id": "uuid", "procedure_id": "uuid"},
        "diff": null,
        "has_conflict_members": false
      }
    ],
    "next_cursor": null
  }
  ```
  - 返回 `payload` 与 `diff` 原文 JSON 对象（它们本就是提案审批要审的内容）；若某类 payload 体积巨大可列表截断、由 `GET .../proposals/{proposal_id}` 单条返回全量——推荐同时提供轻量单条 `GET /v1/spaces/{space_id}/proposals/{proposal_id}` 返回完整 `payload` 与 `diff`，列表里 `diff` 超过 16KB 时返回摘要或截断标志。

#### 2) `GET /v1/spaces/{space_id}/conflict-sets/{conflict_id}`（冲突集完整详情含成员）

- **Scope**：`memory:read` + 空间 Read；`run_in_tenant_tx` RLS。
- **响应 200**：联表查询 `conflict_sets c`、`conflict_members cm`、`assertion_revisions r`、`entities`（主客体名称），返回：
  ```json
  {
    "conflict_id": "uuid",
    "slot_id": "uuid 或 null",
    "status": "open",
    "policy_reason_code": "single_slot_value_mismatch",
    "resolution_note": null,
    "resolved_by": null,
    "created_at": "...",
    "resolved_at": null,
    "members": [
      {
        "revision_id": "uuid",
        "stance": "proposed_value",
        "assertion_id": "uuid",
        "subject_entity_id": "uuid",
        "predicate_id": "lives_in",
        "object_entity_id": null,
        "object_value": "上海",
        "valid_from": "2026-11-10T00:00:00Z",
        "valid_to": null,
        "confidence": 0.85,
        "initial_status": "disputed",
        "trust_tier": "trusted_first_party",
        "epistemic_origin": "stated"
      }
    ]
  }
  ```
  - `members` 按固定业务顺序排（如 `incumbent_value` 在前、`proposed_value` 其次、`counter_evidence` 最后，按显式 CASE 排序而非字典序！），UI 明确按 `stance` 标签分组渲染，彻底消除 `stance DESC` 字典序带来的歧义。

#### 3) 提议的 `memtrace_conflict resolve` 显式目标修订参数（配合 GAP-09）

为了让 UI 确认框里"用户选了保留哪一条 `revision_id`"与后端执行严格一致，建议在 `conflictInput` Schema（`spec/jsonschema/`）中**为 `resolve` 新增可选字段 `keep_revision_ids`**（UUID 数组，非破坏新增可选键），语义：指定哪些成员修订保留为 `active`、同冲突其余成员置为 `superseded`；若传了 `keep_revision_ids` 则优先按它生成 events（校验这些 `revision_id` 必须属于该 `conflict_id` 的成员集合，不属于则报 `invalid_params`），未传时保持原有 `resolution` 兼容逻辑但加上 GAP-09 的严格枚举白名单。**这比继续猜测 `accept_a`/`accept_b` 对应索引 0 还是 1 安全得多。**

---

### GAP-04（P0 必须，零新路由）：补齐 `memtrace_inspect` 已有返回中遗漏的字段

全部为**只改 `ops.rs` 中拼 JSON 的 map，不改 SQL 表结构、不改顶层信封、不破坏 `inspectOutput` Schema**（已核实 `records.items` 是宽松 `{"type":"object"}`）的非破坏性补充：

| `inspect.kind` | 需要补入 `records` 元素的字段 | 代码现状（SQL 已查出但漏放 or 需微调 SELECT） |
| --- | --- | --- |
| `history`（commit 分支） | `author_principal_id`（必补）、`actor_agent_id`、`parent_commit_id`（后两者需在 SELECT 列表加上对应列，表里有） | `ops.rs:907` SELECT 已查 `author_principal_id`，但第 911 行 `json!({...})` 漏写，直接补 `"author_principal_id": r.get::<String,_>("author_principal_id")` 即可 |
| `revisions` / 传 `item_id` 的 `history` | `object_entity_id`、`object_value`、`subject_entity_id`（SELECT 加列）、`epistemic_origin`（SQL 已查漏放 JSON）、`scope`（SELECT 加列，便于看作用域差异） | `ops.rs:915` SELECT 当前为 `revision_id, assertion_id, predicate_id, valid_from, valid_to, initial_status, confidence, epistemic_origin, created_at` → 扩 SELECT 列并把字段放入 `json!` |
| `provenance` | `quote_sha256`（SQL 第 843 行已查 `el.quote_sha256`，放入 JSON）；若源 Episode 是 `inline_json`，可附带 `"source_format": "inline_json"` 提示前端去拉详情（不必强塞 JSON 切片 quote） | `ops.rs:843,850-862` |
| `job` | `updated_at`（SQL 第 947 行已查漏放，转 RFC3339）、`lease_owner`、`lease_expires_at`（SELECT 加列） | `ops.rs:947-955` |
| `rollback_impact` | 给 SQL（`ops.rs:979`）**补上 `LIMIT $4`**（使用函数入口已解析的 `limit` 参数，clamp 1..500），避免大分支一次拉出全部后续提交撑爆内存 | 当前 SQL 无 LIMIT（见 2.3 节末尾新发现） |

- **测试要求**：修改后跑现有 `inspect` 相关集成测试与 MCP 工具输出 Schema 校验测试，确认 `execute_tool` 的 `finish_validate`（`engine.rs:139-143`）全部绿灯；`tools/list` 12 个工具断言不受影响。

---

### GAP-05（P1 必须）：双时态图谱子图只读查询接口

**用途**：支撑 P05 双时态知识图谱画布（节点=实体、边=断言修订+分支状态、可选证据节点），一次返回结构良好的子图 JSON，避免前端为几百个节点逐条发 N+1 请求。

- **接口**：`POST /v1/spaces/{space_id}/graph/query`（用 POST body 传复杂过滤条件，避免超长 query string；虽然语义只读但用 POST 传 JSON 过滤 DSL 在 REST 只读查询中很常见；也可提供 GET 简化版）。
- **权限**：`memory:read` + `ensure_space_access(Read)`，**强制在 `run_in_tenant_tx` RLS 事务内执行**。
- **请求 JSON**：
  ```json
  {
    "branch_id": "uuid 可选(默认 default_branch_id)",
    "as_of": {"valid_at": "RFC3339 可选", "known_at": "RFC3339 可选"},
    "root_entity_ids": ["uuid 可选：从指定焦点实体出发"],
    "predicate_ids": ["lives_in", "..."],
    "entity_types": ["Person", "Project"],
    "include_invalidated": true,
    "include_episodes": false,
    "limit_nodes": 200,
    "limit_edges": 500,
    "cursor": "可选分页游标(用于加载下一批未在画布上的节点/边)"
  }
  ```
- **后端处理流程**：
  1. 参数校验与上限钳制：`limit_nodes` clamp 1..500，`limit_edges` clamp 1..2000（硬上限保护内存与渲染）；
  2. 解析分支在 `known_at`（缺省最新 commit）对应的 `local_seq` 上界，复用 `branch_state_map` 或等价的 RLS SQL 得到分支断言状态映射；
  3. 选边（`assertion_revisions`）：
     - 当 `include_invalidated=false` 时只保留 `effective_state IN ('active','corroborated')`（或当前分支有效非 superseded/retracted/candidate 状态，规则与列表一致并写明）；
     - 按 `as_of.valid_at` 过滤 `valid_from <= valid_at AND (valid_to IS NULL OR valid_to > valid_at)`（`valid_at` 缺省当前时间）；
     - 客体条件：`object_entity_id` 非空 → 连向目标实体节点；`object_value` 非空 → 可生成「字面值属性节点」（轻量，可选参数 `include_value_nodes` 默认 false，避免图谱被大量纯字符串节点淹没；默认把 `object_value` 作为边标签显示在 `subject → ?` 属性卡或折叠列表中——**推荐默认：仅 `object_entity_id` 非空的断言作为实体间连线，纯 `object_value` 断言在选中实体时列在右侧「属性断言」面板**，这样图谱连线干净清晰！线框图里也都画的是实体间连线）；
     - 支持 `root_entity_ids` 一度/二度邻居 BFS 展开（限制深度 ≤2）；
  4. 按 `limit_nodes` / `limit_edges` 截断，计算真实 `truncated` 标志与 `not_loaded_count`（若能廉价估算则给数值，否则返回 `has_more: true`）；
  5. `include_episodes=true` 时附带选中断言的 `evidence_links` 对应 Episode 轻量节点（`episode_id`, `occurred_from`, `trust_tier`）与 `supports`/`contradicts` 证据边。
- **响应 200**：
  ```json
  {
    "branch_id": "uuid",
    "as_of": {"valid_at": "...", "known_at": "..."},
    "nodes": [{"id": "uuid", "kind": "entity", "entity_type": "Person", "label": "张三", "merged_into_entity_id": null}],
    "edges": [{"id": "revision_uuid", "assertion_id": "uuid", "subject_id": "uuid", "predicate_id": "lives_in", "object_entity_id": "uuid", "state": "active", "initial_status": "active", "valid_from": "...", "valid_to": null, "confidence": 0.95}],
    "evidence_links": [],
    "truncated": false,
    "limits_applied": {"limit_nodes": 200, "limit_edges": 500}
  }
  ```

---

### GAP-06（P1 必须）：空间授权成员（Grants）只读列表接口

- **现状**：`POST /v1/spaces/{space_id}/grants` 已有（授予 principal scopes），`inspect(effective_access)` 只返回当前调用者自己；`spaces` 有 `owner_principal_id`。没有查看"谁被授予了这个空间什么权限"的接口，P06 权限管理面板无法回显已授权成员。
- **接口**：`GET /v1/spaces/{space_id}/grants`
- **权限**：`memory:read` + 空间 Read 可查看基本列表，或更严格地要求 `memory:grant` / 空间属主才可见完整列表——**推荐：查看 grants 列表要求 `ensure_space_access(Read)` 且返回脱敏/非敏感字段（principal_id 与 scopes 本就不是秘密，团队协作者看到谁有权限是合理需求）；若要修改仍需 `POST` 时的原有 `grant` 权限**。为最小惊讶原则，定为：`memory:read` + `ensure_space_access(Read)`（若空间 ACL 表 RLS 本身已限制只能属主/授权者读，则 RLS 自动处理）。
- **执行**：在 `run_in_tenant_tx` 中查空间授权存储表（实现时定位 `grant_space_scope` 写入的底层表，如空间成员/ACL 表，以代码中实际表名为准），强制带 `tenant_id` 与 `space_id` 条件。
- **响应 200**：`{owner_principal_id: "...", items: [{principal_id: "usr:bob", scopes: ["memory:read"], granted_at: "...", expires_at: null}], next_cursor: null}`。
- **说明**：当前只有 `POST` 授予 scopes（未见 `DELETE` revoke grant 路由），如果治理上需要"撤销某成员的空间权限"，可另评估补 `DELETE /v1/spaces/{space_id}/grants`（body `principal` + `scopes` 移除，需 `memory:grant` 且不可移除最后属主）——列为 P1/P2 可选项，不在 P0 强塞；P0/P1 页面先做只读回显与新增授权，撤权通过 MountProfile `revoke` 管理挂载维度。

---

### GAP-07（P1 必须）：浏览器 `.mtrace` 文件流式上传与内部导入引用

**为什么必须新增**：`transferInput` 中 `import_plan` 的来源字段叫 **`upload_url`**（`format: uri`），由后端 transfer handler 去读取。Batch C 实测直接把受 Bearer 保护的 `download_url` 交给 `import_plan` 会 401（后端下载器不携带调用者的 Bearer token），而且把任意外部 URL 交给后端拉取还有 SSRF 风险。浏览器下载到本地再导入是最自然的工作流，需要一个服务端上传暂存接口。

#### 1) `POST /v1/imports/uploads`（流式上传 `.mtrace` 包）

- **路由层注意（工程硬细节）**：
  - axum 的 `Bytes` / `Json` extractor 默认带 **2MB `DefaultBodyLimit`**，而 `http.rs` 现有 `read_json_body` 是手动 `to_bytes` 读到 64MB。**本上传接口绝不能把文件读进 `Bytes` 内存**，必须直接消费 `req.into_body()`（`axum::body::Body` → 流式 `http_body_util::BodyExt::into_data_stream` / `Frame` 流）逐 chunk 异步写入 `tokio::fs::File`；并确保该路由不挂或放宽 `DefaultBodyLimit`（例如 `.layer(DefaultBodyLimit::disable())` 后由**我们自己流式计数器**强制 `cfg` 上限）。
- **鉴权与 Scope**：受 `auth_middleware` 保护；要求调用者具备导入权限——由于 `transfer` 权限由 handler 内部决定，建议上传接口要求 **`memory:export`** 或新增约定 `memory:admin`/`memory:write` + `memory:export`（为避免权限过严导致普通空间拥有者无法导入自己空间，推荐上传接口要求 `memory:export` **或** `memory:write` + 指定目标 `target_space_id` 的空间写权限，与后续 `import_plan` 本身权限校验配合；最简单清晰方案：**上传接口要求 `memory:export` scope**，因为导入外部数据与导出同级敏感——下文统一写 `memory:export` 并在实施时与 transfer handler 的 import 权限校验对齐保持一致）。
- **落盘规则（防路径遍历）**：
  - 忽略客户端传来的任何文件名路径，只用 `Uuid::now_v7()` 生成服务端文件名，存到固定受控目录：`{cfg.data_dir}/imports/incoming/{tenant_id}/{upload_uuid}.mtrace`；
  - 用 `OpenOptions` `.create_new(true)` 防符号链接/覆盖竞态；目录权限设为仅运行用户可读写（`0700`）；上传接口在 URL query 或 header 不接受目标目录路径；
  - 流式写入同时用 `sha2::Sha256` 累加计算 SHA-256，累计字节数超过 `max_import_upload_bytes`（建议默认 512MB，可配置）立即中止流、删除半截临时文件并返回 **413 Payload Too Large**；
  - 写入成功后落盘最终路径前校验后缀统一为 `.mtrace`。
- **响应 200/201**：
  ```json
  {
    "upload_id": "uuid",
    "size_bytes": 48291023,
    "sha256": "sha256:9f2a...",
    "upload_url": "internal://memtrace-imports/{upload_uuid}"
  }
  ```
- **内部引用协议（关键设计决策）**：返回的 `upload_url` 使用**非 HTTP 的内部自定义 scheme（如 `internal://memtrace-imports/{uuid}`）**（或者若现有 transfer 实现已支持 `file://`，可返回受控目录下的 `file://` URI，**首选内部 scheme 更干净**）。在 transfer 的 `import_plan` 读取 `upload_url` 处补一个分支：识别 `internal://memtrace-imports/{uuid}` 时，**直接拼接受控目录 `{data_dir}/imports/incoming/{tenant_id}/{uuid}.mtrace` 读本地文件**（严格校验 `{uuid}` 是合法 UUID 无斜杠，禁止任何 `..`，并校验文件确实属于当前 `auth.tenant_id` 目录且 `upload_id` 在暂存登记表中未过期），**绝不发起 HTTP 网络请求**。
  - 这一设计同时消灭三个问题：① 带 Bearer 的下载 URL 后端拉取 401；② SSRF；③ 跨租户偷读别人上传的包。

#### 2) 暂存文件生命周期与清理

- 记录导入上传登记表或文件 mtime：已消费完成导入（`import` 成功）的暂存文件可保留短期（如 24h 供审计/重试）后清理；未消费的孤儿暂存文件由后台定时任务（挂在现有 `spawn_background_worker` 的每小时清理分支旁）清理超过 TTL（如 24 小时）的文件；在 `doctor` / 磁盘告警中关注 `data_dir/imports` 占用。
- 清理接口（可选）：`DELETE /v1/imports/uploads/{upload_id}`（仅上传者本人或 `memory:admin` 可删，删前校验路径必须属于该 `tenant_id` 且文件名 UUID 匹配）。

---

### GAP-08（P0 必须）：控制台元信息接口 `/v1/console/meta` 与 `/v1/spaces` 返回字段收敛

#### 1) `GET /v1/console/meta`（控制台启动第一请求）

- **权限**：受 `auth_middleware` 保护（需有效 Token），返回当前认证上下文与服务端能力开关，**不返回任何秘密配置**。
- **响应 200**：
  ```json
  {
    "server_version": "0.1.0",
    "api_contract_version": 1,
    "ui": {
      "enabled": true,
      "build_version": "0.1.0",
      "min_api_contract_version": 1
    },
    "auth": {
      "principal_id": "usr:alice",
      "agent_id": "agent:alpha",
      "tenant_id": "uuid",
      "token_scopes": ["memory:read", "memory:write", "memory:policy"],
      "persona_transfer_authorized": false,
      "is_local_owner_token": false,
      "oidc_login_hint": {
        "enabled": true,
        "issuer": "https://sso.example.com/realms/memtrace",
        "public_client_id": "memtrace-console"
      }
    },
    "features": {
      "transfer_enabled": true,
      "jwt_enabled": true,
      "background_worker_enabled": true,
      "mcp_apps_enabled": false
    },
    "limits": {
      "default_page_size": 50,
      "max_page_size": 200,
      "max_import_upload_bytes": 536870912,
      "tool_input_max_bytes": 67108864
    },
    "endpoints": {
      "mcp_url": "https://memtrace.internal/mcp",
      "public_base_url": "https://memtrace.internal"
    }
  }
  ```
  - 用途：① 登录页在**未登录**时需要一个**公开的极简版配置端点**（见下 `GET /v1/console/public-config`）告诉前端是否显示「使用企业 SSO 登录」按钮及其 `issuer`/`client_id`（OIDC issuer 与 public client_id 本来就是公开的，不含 client_secret）；② 登录后 `/v1/console/meta` 告诉前端当前 `principal_id`、`token_scopes`（`auth` 对象里需有 scopes 访问器，实施时确认 `AuthContext` 字段或方法名）、`transfer_enabled`（检查 `engine.transfer_handler` 是否已注册，替代前端盲调报错）、`api_contract_version`（前端版本兼容检查）。

#### 2) `GET /v1/console/public-config`（公开、不挂 `auth_middleware`）

- **返回最小公开信息**：`{"console_enabled": true, "oidc": {"enabled": true, "issuer": "...", "client_id": "memtrace-console", "scopes": "openid profile memory:read memory:write"} | null, "password_or_token_login_enabled": true}`。
- **安全说明**：OIDC `issuer` 和 public `client_id` 属于公开元数据（RFC 8414 discovery 本来就公开），**绝不返回** JWT 签名私钥/HMAC 密钥、`local_bearer_token`、数据库连接串、`api_tokens` 内容或 `jwks_json` 中的私有信息。

#### 3) 收敛现有 `GET /v1/spaces` 的整行返回与 `admin_pool` N+1 查询

- **现状问题**（`http.rs:233-253` 源码走读发现）：
  1. 用 `to_jsonb(s.*)` 把 `spaces` 表**所有列**原样返回——包含 `kek_ref`（密钥加密密钥引用名，虽不是密钥明文但属内部安全元数据）、`placement_shard_group`、`policy_config` 内部细节，且未来谁往 `spaces` 表加一列敏感配置（例如内部密钥路径、租户内部标记），`to_jsonb(s.*)` 会**自动泄露给所有能列出空间的前端调用者**；
  2. 先调 `get_allowed_space_ids` 再循环每个 sid 发一条 `admin_pool` 查询（N+1 次查询，且直接跨 RLS 用管理员池在 handler 里写 SQL）。
- **收敛方案（向后兼容字段子集）**：
  - 保持响应顶层结构 `{"spaces": [...]}` 与原有常用键名（`space_id`, `tenant_id`, `space_kind`, `owner_principal_id`, `default_branch_id`, `write_epoch`, `change_seq`, `last_commit_at`, `created_at`, `policy_config`）不变，**改为显式列清单 `SELECT space_id, tenant_id, space_kind, ...`（去掉 `kek_ref` 和未打算公开的内部列）**；
  - 消除 N+1：用一条 SQL `WHERE tenant_id = $1 AND space_id = ANY($2::uuid[])` 批量查这已确认的 `ids`（`ids` 已由 `get_allowed_space_ids(&auth)` 过滤过；若 `ids` 为空直接返回 `{"spaces":[]}` 省掉一次查询）；
  - 详情或运维页确实需要 `kek_ref`/`placement_shard_group` 只读展示时，放到 `memory:admin` 权限的运维详情字段中单独控制。

---

### GAP-09（P0 安全加固，高优先级）：现有写工具的危险输入与副作用收敛

以下 4 项是本次源码走读发现的**真实接口缺陷或高危防呆缺口**。虽然严格说属于引擎工具行为修正而非"新增 REST 接口"，但它们直接决定管理客户端做出来安不安全，强烈建议在开发控制台 UI 前一并修掉（全部在 `memtrace-store` 层改，REST `/v1/tools/*` 与 MCP `/mcp` 同时受益）：

| 子项 | 位置 | 现状问题 | 修正建议（含兼容性处理） |
| --- | --- | --- | --- |
| GAP-09a `conflict resolve` 内部白名单兜底（已随 P0 实施） | `ops.rs` `resolve_conflict_set` | 核实更正：`conflictInput` Schema **本就对 `resolution` 定义了 5 值 enum**（`accept_a`/`accept_b`/`keep_scoped_both`/`accept_edit`/`defer`），因此经 `execute_tool` 的公开调用早已拒绝未知枚举值；但 `resolve_conflict_set` 函数内部对非预期字符串仍会默认落 `chosen_idx=0` | 本次在 `resolve_conflict_set` 内部补 5 值白名单兜底（防御绕过 Schema 的内部直调），不改变任何公开合法调用的兼容性 |
| GAP-09b `accept_edit` 缺 `edited_content` 仍标 resolved | `ops.rs:764-795, 812-815` | `resolution=="accept_edit"` 且 `edited_content` 为 None（或空串导致未写入预期）时，内层 `if let Some(txt)` 跳过写新事实，但后面 `UPDATE conflict_sets SET status='resolved'` **照样执行** → 数据没改、冲突却关闭了 | 在函数入口处（`resolve_conflict_set` 开头、`mode`/`resolution` 解析后）加前置校验：`if resolution == "accept_edit" && input.get("edited_content").and_then(Value::as_str).map(str::trim).unwrap_or("").is_empty() { return Err(StoreError::invalid_params("edited_content required and non-empty for accept_edit")); }`——把校验放到事务外最早位置，零副作用 |
| GAP-09c `consolidate` `propose` 模式 `dedupe`/`hierarchy` 越权写 | `ops.rs:39-46, 329-335` | 用户以为 `mode="propose"` 只是"生成提案不落地"，但 `link_exact_duplicates`（dedupe）和 `recompute_all_dirty_collections`（hierarchy）不看 `commit_now` 直接写库 | 两种修法选一并写进工具描述：① **收敛一致性（推荐）**：`propose` 模式下将 `dedupe_links`/`dirty_summaries` 也改为只计算建议或生成提案，仅 `commit` 模式落库；② 若短期保留行为兼容，则在 `mcp-tools.schema.json` 工具 `description` 与 `summary` 返回中明确标明 `side_effects_applied: ["dedupe","hierarchy"]`，控制台 P07 按 L2 有写副作用提示（即便选②也要如实告知）。实施时先 grep 测试确认是否有测试断言 `propose` 产生 dedupe 副作用 |
| GAP-09d `merge` 返回 `branch_id` 歧义与 `revert` 无预览 | `branch.rs:209-212` | `merge` 真实提交到 `target_branch`，但返回 JSON 的 `"branch_id"` 写的是 `src_branch`，调用方极易跳错分支 | 非破坏补充 `"target_branch_id": target_branch` 键（同时核对 `branchOutput` JSON Schema 是否 `additionalProperties:false`！若是则先在 Schema properties 加上 `target_branch_id` 再改 Rust），旧 `branch_id` 暂时保留兼容；`revert` 新增可选 `dry_run`（默认 false 保持兼容）支持预演更好，但前端在引擎支持前**一律不准传 `dry_run` 当预览用**，统一走 `rollback_impact` 预检 |

> **Schema 同步提醒（反复强调的原因）**：因为 `engine.execute_tool` 在成功返回前会跑 `finish_validate`（`engine.rs:139-143`），如果某个工具的 `*Output` Schema 里写了 `"additionalProperties": false` 而你只在 Rust `json!` 里加键，线上会直接返回内部错误！GAP-09d 若改 `branch` 返回、或任何改动 `context`/`recall`/`transfer` 返回字段时，都必须**先查 `spec/jsonschema/mcp-tools.schema.json` 对应 `*Output` 的 `additionalProperties` 配置并同步更新 Schema**。相比之下 GAP-04（`inspectOutput` 的 `records.items` 无 `additionalProperties:false`）已核实是安全的。

---

### GAP-10（P2 增强，或安全审计要求高时提前到 P1）：`audit_log` 只读管理接口与链校验

**底层硬约束（已在迁移 SQL 核实，`0001_initial_draft.sql:1073-1176` 与 `0002_runtime_extensions.sql:135-176`）**：
- `audit_log` 列：`audit_seq`（bigint identity）、`tenant_id`、`actor_principal_id`、`action`、`space_id`（可空）、`target_type`、`target_id`、`decision`、`request_hash`（`sha256:...` 格式）、`prev_mac`、`mac`、`created_at`。**没有明文 `detail` 列**——`request_hash` 是请求详情哈希，MAC 用数据库内 `memtrace_private.key_store` 的 `hmac_key` 计算（含 `prev_mac | tenant_id | actor | action | space_id | target_type | target_id | decision | request_hash` 拼接串的 HMAC-SHA256 hex），链按 **`tenant_id`** 串联（`prev_mac` 初始为 `'genesis'`，追加时用事务级 advisory lock `memtrace-audit-<tenant_id>` 串行化）。
- 权限保护：`BEFORE UPDATE OR DELETE` 触发器抛 `55000`；`REVOKE SELECT, UPDATE, DELETE ON public.audit_log FROM memtrace_app`，只 `GRANT INSERT`；追加通过 `SECURITY DEFINER` 函数 `public.memtrace_append_audit(...)` 且强制要求有效票据 GUC。
- **因此读取审计必须绕开 `memtrace_app`（用 `admin_pool`），但正因为 `admin_pool` 绕过 RLS，以下护栏一条都不能少！**

#### 1) `GET /v1/console/audit-log`（只读分页查询）

- **权限与隔离护栏（写死在代码里，不可配置关闭）**：
  1. 路由挂在 `protected`（有 `auth_middleware`），函数第一行执行 **`auth.require_scope(ScopeName::Admin)?`**（硬性要求 `memory:admin` scope——不是前端隐藏入口就算数）；
  2. 强制绑定 `auth.tenant_id`：SQL 的 **`WHERE a.tenant_id = $1`** 中 `$1` **只能绑定 `auth.tenant_id`**，**绝不接受客户端 query 参数传任意 `tenant_id` 覆盖**（跨租户安全审计应走独立专用流程而非普通控制台）；
  3. 在 `admin_pool` 上开启**只读事务**（`BEGIN READ ONLY`）并设置本地 `statement_timeout`（如 `SET LOCAL statement_timeout = '5s'`）防慢查询拖垮库；
  4. 强制分页：按 `audit_seq DESC` 键集分页（游标编码最后一个 `audit_seq`），`limit` 默认 50、clamp 1..200；时间范围默认最近 24h（若客户端未传 `from`/`to` 自动补最近 24h，避免无条件扫全表大排序）；
  5. 可选过滤白名单：`action`（精确匹配或前缀，禁止把 `%` 未转义拼接）、`actor_principal_id`（精确匹配）、`space_id`（UUID）、`target_type`、`decision`、`from`/`to`（RFC3339）。
- **响应 200**：`{items: [{audit_seq, actor_principal_id, action, space_id, target_type, target_id, decision, request_hash, prev_mac, mac, created_at}], next_cursor}`——原样返回表内哈希与 MAC 字段即可（它们本身就是密码学摘要，不含明文秘密；**绝不关联 `key_store` 或附带 `detail` 明文猜测值**）。

#### 2) `POST /v1/console/audit-log/verify`（服务端链完整性校验，绝不导出密钥）

- **权限**：`memory:admin` + `auth.tenant_id` 强制绑定 + 只读事务。
- **请求**：`{"limit": 1000, "from_audit_seq": 12345}`（`limit` clamp 1..10000）。
- **实现方式**：服务端内部读取 `memtrace_private.key_store` 的 `hmac_key` 到 Rust 内存（或使用受控数据库函数在库内计算比对），按 `audit_seq ASC` 逐条重算 HMAC-SHA256 并与存储的 `mac` 比对、检查 `prev_mac` 链接是否等于上一条 `mac`（注意校验窗口开头第一条需先取窗口前最近一条的 `mac` 作为基准 `prev_mac` 才能不误报窗口首条断链！这个边界细节写进实现规范能避免实现时误报）。**`hmac_key` 绝不进入 HTTP 响应、日志或错误消息。**
- **响应 200**：`{"scope":"current_tenant","checked_count": 1000, "first_audit_seq": 12345, "last_audit_seq": 13344, "ok": true, "broken_at_audit_seq": null}`（若失败返回第一个断链的 `audit_seq` 供 Runbook [事故与擦除审计](../runbooks/incident-erasure-audit.md) 处置）。

---

### 3.11 `admin_pool` 使用白名单与红线汇总表

| 接口 / 场景 | 是否允许用 `admin_pool` | 强制条件 |
| --- | --- | --- |
| GAP-01 全部对象列表/详情 | **禁止**（必须 `run_in_tenant_tx` RLS） | 使用业务池 + `app.authz_ticket`，让 PostgreSQL RLS 强制过滤 |
| GAP-02 `/jobs` 列表与计数 | **禁止**（必须 RLS 业务事务） | `jobs` 有 RLS 保护，走 `run_in_tenant_tx` |
| GAP-02 部分 HNSW / `pg_class` 索引观测 | 允许（只读事务），但必须先用业务事务/查询确认空间归属 | 要求 `memory:admin` 或 `memory:policy`；`SET TRANSACTION READ ONLY`；只返回经确认属于 `auth.tenant_id` 下该 `space_id` 的索引，不输出全库未过滤物理索引清单 |
| GAP-03 proposals / conflict_sets / 成员详情 | **禁止**（必须 RLS 业务事务） | RLS 自动保证不可越权读其他空间提案 |
| GAP-05 graph/query 子图 | **禁止**（必须 RLS 业务事务） | 强 `limit_nodes`/`limit_edges` 上限 |
| GAP-06 grants 列表 | **禁止**（优先走 RLS 业务事务） | 若底层授权表未启用 RLS，则必须 `WHERE tenant_id=$auth.tenant_id AND space_id=$1` + `ensure_space_access(Read)` 硬过滤，并在代码注释说明原因 |
| GAP-07 导入包上传落盘与内部读取 | 不涉及 DB 查询业务表（若登记暂存表则显式 `tenant_id`） | 文件路径完全由服务端生成并限制在 `{data_dir}/imports/incoming/{auth.tenant_id}/` 下，拒绝一切客户端路径输入 |
| GAP-08 `/v1/console/meta` 与 `/v1/spaces` | `/v1/spaces` 可保留现有"先 `get_allowed_space_ids` 过滤，再 `WHERE tenant_id=$1 AND space_id=ANY($2)` 显式列查询"模式（因空间元数据列表聚合要跨 RLS 受限但已用 allowed_ids 显式收敛） | **去掉 `to_jsonb(s.*)`**，改显式列清单；合并为单条 `ANY($2)` 查询消除 N+1；禁止把 `get_allowed_space_ids` 之前未过滤的 space_id 直接拿去 `admin_pool` 查 |
| GAP-10 `/v1/console/audit-log` 与 `/verify` | **允许且必须**（因 `memtrace_app` 被 `REVOKE SELECT`，RLS 救不了） | ① 强制 `ScopeName::Admin`；② SQL 硬编码 `WHERE tenant_id = $1` 且 `$1` 绑定 `auth.tenant_id`（不可由请求参数覆盖）；③ 只读事务 + `statement_timeout` + 游标分页 limit ≤200；④ `/verify` 在服务端算 HMAC 只返回 bool 结果，永不返回 `hmac_key` |
| 其他任何未来新增接口 | **默认禁止** | 必须在 PR 描述中写明不能使用 RLS 业务池的理由并通过安全 review |

---

## 4. 明确不做（Non-goals）清单

为防止开发范围蔓延，本管理客户端方案明确**不做**以下事项：

1. **不做 SQL 编辑器 / SQL 控制台 / SQL 沙箱**（即使只读 SELECT 也不开放裸 SQL 端点）；
2. **不做任意 JSON 请求行随意直发内部网络地址的通用 Proxy Playground**（避免做成 SSRF 工具；ContextPack 实验室只调封装好的固定工具接口）；
3. **不自建用户名密码用户数据库、不存密码哈希、不做密码重置邮件流**（复用 MemTrace 现有 Bearer/API Key/OIDC JWT 体系）；
4. **不在 Web UI 修改服务端部署级配置**（不改 PG 连接串、分片 `placement_shard_group`、KEK/JWKS 配置、向量模型维度等；遵循 Supabase Studio "Project Settings out of scope" 原则）；
5. **不做 AI 聊天式治理机器人自动改库**（避免 Zep/Attu 助手带来的提示注入误操作风险；所有变更由人显式点选并确认精确参数）；
6. **不在 MVP 承诺跨 PG 物理备份恢复（pg_basebackup/PITR）图形化**——物理备份恢复遵循现有 Runbook [备份与恢复](../runbooks/backup-restore.md) 运维流程，控制台只做 `.mtrace` 逻辑迁移包导入导出。

---

## 5. 认证、会话与角色权限方案

### 5.1 为什么推荐「无自建用户库的 Bearer/OIDC Token 方案」

对比三种方案（对应文档 01 中 Mem0、Attu、pgAdmin 的实践）：

| 方案 | 机制 | 优点 | 缺点与风险 | 裁决 |
| --- | --- | --- | --- | --- |
| **① 复用现有 Bearer / API Key / OIDC JWT（推荐）** | 前端拿用户的 `mtk_` API Key 或 JWT access token，直接放 `Authorization: Bearer <token>` 调 `/v1/*`；后端用现有 `AuthManager.authenticate_headers` 认证，无 Session 表、无 Cookie | 零新增用户表/密码策略；与 MCP 调用方权限模型完全一致（人在 UI 能看到的 = 持同样 token 的 Agent 能看到的，调试真实可信）；分布式多副本无状态任意 Pod 可服务；天然免 Cookie CSRF | 纯 Token 模式下浏览器刷新需保留会话（可用 `sessionStorage` 缓解）或重输；需要配 OIDC 才有一键跳转体验 | **主推荐（P0 第一期做 Token 登录，P0 同阶段补齐 OIDC PKCE）** |
| ② 控制台自建账号密码 + HttpOnly Cookie Session | 像 Mem0 `mem0_app` 库或 Attu `attu.db` 一样，后端建 `console_users` 表存 bcrypt/argon2 哈希，登录发 Session Cookie | 浏览器登录体验传统、关页面后 30 天免登 | 需要新建用户表、密码哈希/强度/重置/锁定策略、Cookie Session 表或签名 cookie、**CSRF Token 防护**、且后端要把 Session 用户映射回 MemTrace principal 与 scopes 再走 RLS——等于在 OAuth Resource Server 旁边又造了一个身份系统；Mem0 退役 OpenMemory 教训表明独立账号子系统维护负担重 | **不推荐** |
| ③ 后端 BFF Session 代理持 Token | 浏览器存 Cookie，后端存用户 OAuth refresh token，代调内层 API | token 不暴露给浏览器 JS | 需加密存 refresh token、做 token 轮换刷新锁、多副本共享 Session 状态（Redis 或 PG 表）或粘滞会话；所有工具调用要多穿一层 BFF 改写逻辑，和直接调 `/v1/tools/*` 相比无功能增量 | **不推荐（复杂度换不来实质安全收益）** |

### 5.2 推荐的登录流程细节

#### 方式 A：Token / API Key 登录（P0 第一天就能用）

1. 未登录访问 `/console`，静态页面直接加载（`/console` HTML/JS 无需鉴权即可下载——里面不含任何秘密），前端发现内存无 token 则渲染登录页。
2. 用户粘贴 Token（`mtk_...` 或配置的 Bearer token）→ 前端先用该 token 调 `GET /v1/console/meta`（带 `Authorization: Bearer ...`）：
   - 成功 → 把 `AuthContext` 信息（`principal_id`、`tenant_id`、`token_scopes`、`persona_transfer_authorized`）写入前端状态，token 存入**内存变量**；若用户勾选「关闭标签页前保持登录」，才额外把 token 写入 `sessionStorage`（key 名如 `memtrace.console.token`），**绝不写 `localStorage`**（`localStorage` 跨标签页共享且持久化，一旦任何依赖链出现 XSS 会长期泄露管理员 token）。
   - 失败（401）→ 登录页原地显示"Token 无效或已过期"，不清空输入框方便用户核对（输入框默认 `type="password"` 遮罩防旁观窥屏，旁边有「显示」小眼睛）。
3. 「退出登录」按钮：清空内存 token 与 `sessionStorage` 中该 key，跳回登录页。因为后端无 Cookie Session，退出后旧 token 在别处若未吊销仍有效——界面上对「退出」文案写「清除本地凭证」（准确措辞），并提供「吊销 API Key」链接提示（若后续有吊销接口）。

#### 方式 B：OIDC Authorization Code + PKCE 登录（对接现有 `jwt` 配置）

适用场景：团队多人共用内网/生产控制台，已部署 Keycloak 等 OIDC IdP（MemTrace 后端已配 `jwt.issuer` + `jwks_url` + `jwt.audience` 并实测验签通过）。

- **模式**：**纯浏览器 SPA 公共客户端（Public Client）+ PKCE（S256）**，MemTrace Rust 后端**不参与** OAuth code 换 token 的回调处理（不需要 `client_secret` 放后端，也不需要 Session 表）：
  1. 前端点「使用企业 SSO 登录」→ 读取公开配置 `/v1/console/public-config` 得到 `issuer`、`client_id` 与 scopes；
  2. 前端用 Web Crypto API 生成随机 `code_verifier` 与 `state`，计算 `S256` `code_challenge`；把 `code_verifier` 和 `state` 临时存 `sessionStorage`（键名含 state 防混淆，登录完立即删除）；
  3. 浏览器跳转 `{issuer}/authorize?response_type=code&client_id=...&redirect_uri=...&scope=openid+profile+offline_access?（按需，不加 offline_access 则用纯在线会话）&state=...&code_challenge=...&code_challenge_method=S256`；
  4. **`redirect_uri` 精确设为 `{origin}/console/auth/callback`**（不带 `#`）！IdP 回调时会在 query 里带 `?code=...&state=...`——后端把 `/console/auth/callback` 也路由到同一个 `index.html`（见 §8 SPA fallback 规则），前端在该路径组件里读取 `window.location.search` 的 `code`/`state`，校验 `state` 与 `sessionStorage` 一致后，前端直接 `fetch` IdP 的 token 端点（从 `issuer` 的 `.well-known/openid-configuration` 发现 `token_endpoint`，或用标准约定路径；CORS 需 IdP 允许 `memtrace-console` public client 的 origin——Keycloak 配置 client 的 `Web Origins` 为 `+`（跟随 redirect_uri）或精确控制台 origin 即可）换取 `access_token`；
  5. 前端清除 `sessionStorage` 中的 `code_verifier`，用浏览器 `history.replaceState` 把地址栏里的 `?code=...` 替换为干净的 `/console#/...` URL（防 code 留在浏览器历史里），`access_token` 存内存（JWT 通常 5–15 分钟有效，过期返回 401 时静默跳转 SSO 重新走一次授权码——因 IdP 有 SSO Cookie 通常无需用户输密码秒回；若希望无感刷新可在会话内短期内存保留 refresh token 并配合轮换，但绝不落 `localStorage`）。
- **配置要求提醒**：MemTrace 服务端 JWT 校验的 `jwt.audience` 必须与 OIDC client 签发 token 的 `aud` 匹配（若 client 拿的 token `aud` 是 `memtrace` 或专用 audience 映射，按现有 `jwt.audience` 配置对齐；Batch C Keycloak 配置可作参照）。`token_scopes` 通过 JWT `scope` claim 映射 `ScopeName`。

### 5.3 控制台逻辑角色 ↔ Scope 组合映射（方便发 Key 与解释权限）

不新建数据库角色表，只是在 CLI `memtrace token issue` 签发 API Key 或配置 `api_tokens` / OIDC client scope 时，推荐使用以下命名组合（文档中说明，UI 按实际 `token_scopes` 计算权限，**绝不按角色名字硬编码权限判断**）：

| 控制台逻辑角色 | 建议授予的 `ScopeName` 组合 | 在控制台里能做什么 | 额外受空间 ACL 限制吗？ |
| --- | --- | --- | --- |
| **只读观察者 `viewer`** | `memory:read` | 浏览有权空间的列表/详情/图谱、跑 ContextPack 与 Recall 探针（只读工具）、查看 `why_recalled`/`provenance`；写按钮全部置灰（连 `consolidate dry_run` 和 `merge dry_run` 也会提示需要写权限） | 是，只看得见 ACL 允许的空间 |
| **调试操作员 `operator`** | `memory:read` + `memory:write` | 在 viewer 基础上：写入测试记忆 `remember`、对断言做 `correct`/`invalidate` 等（非 procedure）、`context-blocks` 编辑（带 `expected_version`）、创建 `live_ro`/`fork`/`overlay` 挂载、拉分支 `fork`/`tag`/`revert`、解冲突集 `resolve`、`consolidate` 各模式、工具运行反馈 `report_run` | 是，还需各空间 `Write` 或分支写权限 |
| **治理审批员 `approver`** | `operator` 基础上加 **`memory:policy`** | 审批提案 `memtrace_conflict approve/reject`（含 `activate_rule` 规则激活、`branch_merge` 合并冲突提案）；对 `target_kind="procedure"` 执行 `correct`（含恢复 active）；运行 `POST /v1/worker/run`（admin 或 policy） | 是，同时受空间策略与 MountProfile 收窄约束 |
| **迁移专员 `exporter`**（按需叠加在 operator 上） | 增加 **`memory:export`** | 执行 `.mtrace` `export` 与下载 `/v1/exports/{name}`（需 `memory:export`）、上传导入包并发起导入（导入目标空间仍需相应写权限） | 是，导出导入均受目标空间权限约束 |
| **安全/系统管理员 `security_admin`**（高权限，少发） | 按职责最小授予：`memory:admin`（查审计、看全部管理状态）和/或 `memory:grant`（授予空间权限）和/或 `memory:erase`（物理擦除） | `memory:admin` 解锁 P10 审计查询与链校验、部分索引管理视图；`memory:erase` 解锁 L3 物理擦除 `erase`；**建议不要把 `memory:admin` 和日常调试 Key 混在一个长期 token 里** | `memory:admin` 不代表绕过所有空间 ACL（引擎多数 `inspect`/工具仍走 `ensure_space_access`，`admin_pool` 例外接口按本文 3.11 规则） |

> **权限展示最佳实践**：顶栏身份徽章直接显示 `principal_id` 和实际 `token_scopes`（如 `[read, write, policy]`），点开后展开一个「权限说明卡」逐条列出 7 种 Scope 哪些已授予、哪些未授予（如 `memory:erase ✗ 未授予（因此物理擦除按钮禁用）`），再叠加上进入当前空间后 `inspect(effective_access)` 返回的 `effective_scopes` 与 `persona_transfer_authorized`——用户一眼就知道为什么某个按钮点不了。

---

## 6. 写操作安全、审计纪律与防误操作设计

### 6.1 写请求的唯一入口原则

- 前端所有**写业务数据**的请求只允许调：
  1. `POST /v1/tools/{tool_name}`（`tool_name` 必须是前端白名单中的 11 个可写/读工具名——前端写死允许调用的工具列表 `memtrace_recall`/`context`/`remember`/`correct`/`conflict`/`procedure`/`branch`/`mount`/`transfer`/`feedback`/`consolidate`/`inspect`，防止 URL 拼接错误；后端本身也会对未知工具名报错）；
  2. `POST /v1/spaces`、`POST /v1/spaces/{id}/grants`、`PUT /v1/context-blocks`、`POST /v1/worker/run`、`POST /v1/imports/uploads`（GAP-07）。
- 后端**不提供**任何通用 SQL 执行、通用 JSON Patch 应用或通用批量 UPDATE 端点。
- 对 `PUT /v1/context-blocks` 这类可变对象：前端必须带回当前读到的 `version` 作为 `expected_version` 提交（乐观锁）；若返回 409（`MTX-VERSION-CONFLICT` 或相关错误），弹窗提示"该上下文块已被他人修改（当前 version 已变）"，展示「查看最新内容（`latest`）」与「放弃我的修改」选项，**绝不静默重试覆盖别人的写入**。

### 6.2 浏览器请求来源标识（轻量审计元数据增强，可选非破坏项）

- 前端在调 `/v1/tools/*` 与受控写 REST 时统一附带自定义请求头 `X-MemTrace-Client: console`（注意：跨域 B 模式下若开 CORS，`Access-Control-Allow-Headers` 需包含 `Authorization, Content-Type, X-MemTrace-Client`）。
- 后端在写审计（`append_audit` 的 detail 哈希输入对象）中，若检测到该 header 值严格等于 `"console"`（**只认固定字面量白名单，不把任意客户端 header 字符串直接写日志或拼进 SQL**），可在审计哈希载荷里附 `"origin_client": "console"`——虽然 `audit_log` 表本身只存 `request_hash` 和 `action`/`decision`，但 `action` 本身已由引擎区分（如 `correct.erase_episode`、`conflict.resolve`、`rule.propose`），已经能清楚回答"谁在何时对什么对象做了什么动作、结果 decision 如何"。因此该 `origin_client` 属于**可选锦上添花项，不做也不影响审计闭环**，P0 不为此改动审计函数签名。

### 6.3 危险操作的服务端与前端双重防线

- 文档 03 §7 列出的 D1–D14 项在开发任务分解时应逐条变为**代码评审检查项与测试用例**。特别强调三条最容易出人命的：
  1. `erase`（`memory:erase`）：L3 红框强确认 + 输入对象 ID 片段确认 + 确认框文案写明"正文、向量索引项与检索文本将被清除，仅保留元数据墓碑与审计记录（参考 [擦除审计 Runbook](../runbooks/incident-erasure-audit.md)）"；若 `legal_hold == true`（Episode 有法律保留标记！`episodes.legal_hold` 字段已核实）→ **前端直接禁用 erase 按钮并提示"该记录处于法律保留（legal_hold）状态，禁止擦除"**（已核实数据库函数 `memtrace_erase_episode` 内建 `FOR UPDATE` + `legal_hold` 检查并抛 SQLSTATE `55000`，由 `error.rs` 映射为专门错误码 `MTX-LEGAL-HOLD`（HTTP 400）；P0 前端已同时在外层禁用按钮并支持识别 `MTX-LEGAL-HOLD` 提示）。
  2. `revert` / `rebase`（无 dry_run）：绝不标"预演"；先 `rollback_impact` 展示后续 commit 数（已修 GAP-04 LIMIT）并 L3 强确认。
  3. `conflict resolve`：一律使用 GAP-03 的 `keep_revision_ids` 显式指定保留的修订 ID（后端落地该字段后），并在确认弹窗逐行列出将激活的 `revision_id`（含值文本）与将 `superseded` 的 `revision_id`（含值文本）——彻底告别 `accept_a`/`accept_b` 猜测。

---

## 7. Web 前端与静态托管安全规范（写代码前对照执行）

本节综合 CloudBeaver 26.1–26.2 修复史、Mem0 安全头、Attu SSRF/审计规则与 MCP Apps 规范制定。

### 7.1 HTTP 响应安全头（按路径精确分治，不要全局一刀切）

| 响应头 | `/console` 页面与静态资源 | `/v1/*` 与 `/mcp` API | 未来 MCP Apps HTTP 预览资源（如有） |
| --- | --- | --- | --- |
| `Content-Security-Policy` | `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self' wss:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'; frame-src 'none'`（若开启 B 跨域静态托管且需连外部 API，`connect-src` 由部署方反代或构建时追加指定 API origin；内嵌 A 模式连外域都不需要，`connect-src 'self'` 即可） | API JSON 响应可设 `default-src 'none'; frame-ancestors 'none'` | **绝不能设 `frame-ancestors 'none'`**！按规范由 MCP Apps 资源机制或专用路由放行受信宿主；不走 HTTP 的 `ui://` 资源不经过 axum 响应头 |
| `X-Content-Type-Options` | `nosniff` | `nosniff` | `nosniff` |
| `X-Frame-Options` | `DENY` | `DENY`（可选） | **不设 DENY**（与 MCP Apps iframe 嵌入互斥——Mem0 全局 DENY 的做法只适用于纯独立后台） |
| `Referrer-Policy` | `no-referrer` | `no-referrer` | `no-referrer` |
| `Cross-Origin-Opener-Policy` | `same-origin`（若 OIDC 登录弹窗用重定向整页跳转则兼容；若以后用 popup 窗口做 OAuth 登录需注意 COOP 会隔断 `window.opener`，届时调为 `same-origin-allow-popups`） | — | — |
| `Permissions-Policy` | `camera=(), microphone=(), geolocation=()` | — | — |
| `Cache-Control` | `index.html` 与 `/console` fallback：`no-cache`；`/console/assets/*`（文件名带内容 hash）：`public, max-age=31536000, immutable` | `no-store`（防代理/浏览器缓存鉴权 API 响应！**建议给 `protected` 的 `/v1` JSON 响应加 `Cache-Control: no-store`**） | 按规范资源哈希或短期缓存 |

> **CSP 与构建工具链的注意**：Vite 生产构建默认生成的 JS 是外链 `<script type="module" src="/console/assets/index-hash.js">`，CSS 是外链 `<link rel="stylesheet">`，因此 `script-src 'self'` 完全够用，**不需要给主控制台开 `'unsafe-inline'` 脚本**（这比 MCP Apps 单文件内联场景默认允许 `'unsafe-inline'` 更安全——主控制台能这样收紧是因为我们不把 JS 内联进 HTML）。`style-src 'unsafe-inline'` 是因为部分组件库/React inline style 需要，若全部用纯 CSS 类可进一步去掉 `'unsafe-inline'`。React 渲染不会触发 eval，因此严禁加 `'unsafe-eval'`。

### 7.2 XSS 防护（记忆正文是不可信输入！）

MemTrace 里存的内容来自用户对话、外部网页（`source_kind='web_untrusted'`）、其他不可信 Agent（`peer_agent`/`external_untrusted`）——**记忆正文里极可能被人恶意塞入 `<img src=x onerror=...>` 或 `<script>` 作为提示注入/存储型 XSS 测试**！控制台作为拥有 `memory:write`/`policy`/`erase` Token 的高权限前端，一旦 XSS 后果严重：

- 规则 1：**默认一律用 React 文本节点 `{text}` 渲染**——React 会自动 HTML 转义，**全站禁止对记忆正文、Episode 内容、断言文本、工具返回字符串使用 `dangerouslySetInnerHTML`**（在 ESLint 配置中开启 `react/no-danger` 规则直接报错，CI 拦截！）。
- 规则 2：**quote `<mark>` 高亮不用字符串拼 HTML**：把原文切分成三段 React 元素：`[<span>{before}</span>, <mark>{hit}</mark>, <span>{after}</span>]`——全是 React 节点天然转义，比正则替换字符串塞 `<mark>` 标签安全一百倍（用字符串替换 `replace(quote, "<mark>"+quote+"</mark>")` 再 innerHTML 是教科书级自造 XSS！）。
- 规则 3：`SKILL.md` / Markdown 预览：默认展示纯文本 `<pre>{content}</pre>`；若确实要渲染 Markdown 排版，使用明确配置 `html: false`（不解析内嵌 HTML）的 Markdown 渲染器（如 `marked` 配严格 sanitizer `DOMPurify` 白名单，或 `react-markdown` **不启用 `rehype-raw`** 插件——`react-markdown` 默认就不渲染原始 HTML，只把它当文本显示，最省心），链接组件自定义 `href` 校验：只允许 `http:`、`https:`（其他协议如 `javascript:`、`data:`、`vbscript:` 一律渲染为不可点纯文本），外链加 `rel="noopener noreferrer"` 并可选走确认弹窗。
- 规则 4：深链与 JSON 参数展示：所有来自 URL query/hash 的值只作为 React state 数据使用，绝不拼进 `innerHTML` 或 `eval`；客户端路由跳转拒绝外部 `javascript:` 协议目标（只允许站内相对 hash 路径）。
- 规则 5：避免 `DOM clobbering` 与 HTML 注入依赖：第三方依赖版本定期 `npm audit` 检查高危漏洞。

### 7.3 CSRF 与 CORS 规则

- **CSRF**：因为推荐方案使用 `Authorization: Bearer` 请求头携带凭证（JS 内存/sessionStorage 注入 header），**浏览器不会自动跨站附带 Bearer 头**，所以经典 CSRF 对纯 Bearer 模式天然无效。`fetch` 配置 `credentials: 'omit'`（同源内嵌也不带 Cookie，更干净；若未来混部有 Cookie 需求用 `'same-origin'`）。
- **CORS（内嵌 A 模式完全不需要 CORS！）**：
  - 同源 `/console` 调 `/v1` 是 same-origin 请求，浏览器不发 CORS 预检，无需任何 `Access-Control-Allow-Origin` 头——这也是内嵌方案 D2 安全性拿 5 分的原因之一。
  - **仅当用户显式配置 B（独立静态站）或 Tauri 桌面壳直连 API 时**，才在服务端新增 `console.cors_allowed_origins: Vec<String>`（**默认空数组 `[]` = 不挂任何 CORS 层，浏览器跨域自动被同源策略拦截**）：
    - 启用时中间件用精确白名单匹配 `Origin`（例如 `["https://portal.corp.example", "http://tauri.localhost", "tauri://localhost"]`），**禁止配 `"*"`**（除非同时关闭鉴权——本方案鉴权必开，所以代码层直接拒绝 `cors_allowed_origins` 包含 `"*"` 的配置并拒绝启动，fail-fast！）；
    - `Access-Control-Allow-Credentials` **设 false**（我们用 Bearer header 不需要 Cookie credentials）；
    - `Access-Control-Allow-Headers` 明确列 `Authorization, Content-Type`（若加来源标识头再列 `X-MemTrace-Client`）；`Access-Control-Allow-Methods` 列 `GET, POST, PUT, DELETE, OPTIONS`；`Access-Control-Max-Age` 设合理值（如 600）减少预检开销；
    - **中间件顺序铁律**：`CorsLayer`（`tower_http::cors::CorsLayer`）必须挂在 `auth_middleware` **外层**（即 `.layer(cors_layer)` 在 router 最外层包裹，使得 `OPTIONS` 预检请求由 `CorsLayer` 直接短路返回 200/204 并带 CORS 头，而不会被 `auth_middleware` 因无 Authorization 拦截返回 401！）。`allowed_hosts`（MCP `rmcp` 内）只管 `Host` 头与 DNS rebinding，不承担浏览器 CORS 职责。

### 7.4 文件上传、路径遍历、SSRF 与审计防泄露

- **上传（GAP-07）**：不接受客户端路径；UUID 文件名 + `.create_new(true)`；固定受控根目录拼接；流式计数超上限立即删文件中止；校验 `tenant_id` 目录隔离；上传临时文件定期清理。与 CloudBeaver 的"文件系统 API 路径遍历"教训一一对应。
- **下载（现有 `/v1/exports/{name}`）**：沿用现有严格文件名字符白名单与后缀校验（`http.rs:377-380`）；建议把 `std::fs::read`（同步阻塞 tokio worker 线程且全量读内存）替换为 `tokio::fs::File` + `ReaderStream` 异步流式返回，并设置 `Content-Disposition: attachment; filename="..."`（文件名同样严格过滤 CR/LF 防响应头分割）与正确 `Content-Type`。
- **SSRF**：本方案中控制台**不要求后端去拉取任意外部 URL**——导入 `.mtrace` 走浏览器上传到本地内部 scheme，不走后端 HTTP 下载器，所以从架构上砍掉了最大 SSRF 面。若未来新增任何"从 URL 导入"功能，必须照抄 Attu 规则（文档 01 C2）：默认禁止私网/回环（**含域名解析后的 IP 地址校验**，防 DNS rebinding）+ 显式 allowlist + **永远硬封禁 `169.254.169.254` 与 `metadata.google.internal`（不可 allowlist）** + 拒绝 `user:pass@host` 内嵌凭证 URL + 禁止重定向到未校验地址（手动处理 redirect 并重新校验每一跳目标 IP）。
- **日志与前端 console 纪律**：
  - 前端代码里**禁止 `console.log(token)`、`console.log(responseOfSensitiveMemory)`**，生产构建用 Vite/esbuild `pure`/`drop` 配置移除调试 `console.debug`（保留必要的 `console.error` 但只打脱敏错误码不打请求体）；
  - 后端 tracing 日志记录新接口请求时只记录 `space_id`、数量、耗时、状态码与 `request_id`，**不打印完整记忆正文或 Authorization 头**；
  - 审计表只存 `request_hash` 不存明文 detail 是 MemTrace 已有的优秀隐私设计，新增接口**不要画蛇添足新建一张存明文参数 body 的"控制台操作日志表"**去泄露敏感记忆内容。

---

## 8. 工程结构与构建接入设计（仅方案，不含代码）

### 8.1 前端技术选型对比与推荐（中立权衡）

| 关注点 | 方案 R1：React 18/19 + Vite + TypeScript（**推荐**） | 方案 R2：Preact + signals + Vite（MemOS Viewer 路线） | 方案 R3：Next.js（App Router） |
| --- | --- | --- | --- |
| 包体（框架+运行时） | React+ReactDOM gzip 约 45KB；配组件库/表格后首屏 gzip 约 200–320KB | Preact+compat gzip 约 12KB；MemOS 全站做到 <60KB gzip [E2] | 框架运行时大，且带 SSR/RSC 服务端开销 |
| 复杂组件生态（虚拟化表格、可拖拽分栏、图可视化封装、弹窗 Drawer/Tabs） | **最成熟**：TanStack Table/Query/Virtual、React Flow / Cytoscape / Sigma 封装、Radix UI / shadcn 无样式无障碍原语全部原生支持 React | Preact `compat` 能跑大部分 React 库，但涉及复杂 context/ref 调度或第三方 React 18 并发特性时偶发兼容问题；图库封装需自己验证 | React 生态相同，但 SSR 模型对纯控制台无收益 |
| 对复杂调试台（P04 多帧对比、P05 画布联动、P08 分支 DAG）的开发效率 | **最高**（开发者招聘与 AI 辅助编码生态最成熟） | 中等，极简页面很爽，复杂交互状态多时需要更多手写基建（MemOS 因此自写了 hash router） | 低（多一层服务端/客户端组件边界心智负担） |
| 部署形态匹配（纯静态、内嵌 `/console`、免 Node 运行时） | **完美匹配**：`vite build` 出纯静态 `dist/`，用 `rust-embed` 嵌入 | 完美匹配（同样出纯静态 `dist/`） | **不匹配**：App Router 强依赖 Next Node 服务器或复杂静态导出限制，重蹈 Cognee 跨端口/构建期 URL 内联/代理 502 覆辙（文档 01 A4 实证） |
| 与 MCP Apps 未来复用 | 官方 `@modelcontextprotocol/ext-apps/react` 与官方 React starter 原生支持 [E2] | 官方也有 `basic-server-preact` starter [E2] | 需先剥离 SSR 逻辑，费劲 |

- **明确推荐 R1**：**React 18/19 + TypeScript + Vite 纯静态 SPA，坚决不用 Next.js**。包体比 Preact 大几十 KB，但用 React 官方生态支撑 P04/P05/P08 复杂调试界面节省的工程人日远超几十 KB 带宽（而且 Rust 内嵌 gzip/br 伺服在本地和内网几乎零延迟）。
- **具体库选型建议**（全部选许可证干净的 MIT/Apache-2.0 主流开源库，避开 SSPL/专有组件）：
  - **路由**：Hash 路由——可直接用 TanStack Router 的 `createHashHistory()` 或轻量 `react-router-dom` 的 `HashRouter`（成熟稳定、支持嵌套路由与 search params 序列化；深链格式 `http://host:8765/console#/spaces/...` 与后端路径清晰分离）。
  - **服务端状态/请求缓存**：`@tanstack/react-query`（QueryClient 自带 `AbortSignal` 传给 queryFn，天然实现竞态取消；`staleTime` 管理避免切标签页重复猛刷）。
  - **客户端轻状态**：`zustand`（极小，适合放当前空间/分支选择、内存 token 引用、多对比帧状态——token 存 zustand 内存不落 localStorage）。
  - **UI 组件与样式**：推荐 **Tailwind CSS + Radix UI Primitives（或 shadcn/ui 模式把组件源码直接生成进本仓库 `web/console/src/components/ui/`）**——优点：组件代码就在仓库里，零黑盒、可审计、样式定制彻底（方便画 Prisma 风格高密度开发者网格与 Scope Banner），且源码自有无第三方 UI 库运行时锁死问题。若团队更偏好开箱即用主题，可选 Ant Design（MIT）按需引入（注意包体与 CSS 体积控制）。**不要用 RedisInsight（SSPL）或 Attu ≥2.6 的任何组件代码。**
  - **数据网格**：`@tanstack/react-table`（headless 逻辑层）+ `@tanstack/react-virtual`（大行数虚拟滚动；宽表横向虚拟化）配合自写 CSS Grid 表格样式。
  - **JSON / Diff 展示**：轻量 `diff`（jsdiff，MIT）计算文本/JSON 行 diff 自绘高亮列表；**不引入 Monaco Editor 或 SQL 编辑器**（省下 3MB+ 体积与 WASM worker 部署麻烦；只读 JSON 用轻量语法着色或纯文本等宽展示）。
  - **图谱与流程可视化（按场景选最合适的，懒加载分包）**：
    - **实体关系知识图谱探索（P05）**：二选一——**Cytoscape.js**（MIT，纯 JS API 稳定，内置 cose-bilkent/elk 等丰富布局，点选/框选/邻域高亮/边标签成熟，适合几百节点级有界画布）或 **Sigma.js v3 + graphology**（MIT，WebGL 渲染，节点上千仍流畅，样式极客风；布局 ForceAtlas2 在 worker 中跑）。**建议默认 Cytoscape.js**（交互事件和邻域展开 API 写起来最顺，画布上限 200–500 节点完全够用），重布局 worker 按需懒加载；
    - **分支提交 DAG / 程序 `workflow` AST 步骤流程图（P07/P08）**：**React Flow（`@xyflow/react`，MIT）+ ELK 布局（`elkjs`）或轻量自绘 SVG 树**——React Flow 专门擅长有向节点-边流程图（文档 01 B3 Prisma 也用 ELK 布局画 schema 关系图）。懒加载 chunk 只在打开对应 Tab 时下载。
  - **图标**：`lucide-react`（MIT/ISC，干净矢量图标树摇优化，不用任何商业 UI 图标）。

### 8.2 包体预算（写进 CI 卡线）

- 首屏必需 JS（含 React、Router、Query、UI 基础组件、首页代码）**gzip ≤ 300KB**（硬上限 350KB）；
- 首屏 CSS **gzip ≤ 40KB**；
- 异步懒加载 chunk：
  - 图谱画布（Cytoscape）gzip ≤ 200KB；
  - 流程 DAG（React Flow + ELK）gzip ≤ 200KB（ELK 单独分包）；
  - ContextPack 实验室主体 chunk gzip ≤ 80KB；
- 全部 `dist/` 产物（未压缩总和）**≤ 5MB**（保证嵌入 Rust 二进制后增量体积可控，见文档 02 §9）；
- CI 加构建后大小检查脚本（超预算 fail）与 bundle 组成分析产物上传（仅 CI artifact，不留在仓库源码里）。

### 8.3 仓库目录与 Rust 构建集成建议（目标结构规划）

```text
MemTrace/
├── web/
│   └── console/                  # 新增的前端工程（纯 Vite SPA，独立 package.json，不动根 Cargo workspace 结构）
│       ├── package.json
│       ├── tsconfig.json
│       ├── vite.config.ts        # base: './'（相对路径引用 assets，保证 /console/ 下任何路径加载资源都对）
│       └── src/
│           ├── api/              # apiClient.ts（Bearer/错误信封/AbortSignal）、generated/（由 spec/jsonschema 生成 TS 类型）
│           ├── app/              # 路由（hash）、壳布局、allowedViews 过滤、主题
│           ├── auth/             # Token 上下文、OIDC PKCE 纯前端流程、权限徽章组件
│           ├── components/       # ScopeBanner、ConfirmDialog(L1-L3)、JsonView、SafeMarkdown、StatusBadge
│           ├── features/         # 按领域拆：overview / episodes / assertions / procedures / context-lab /
│           │                     # provenance / graph / mounts / governance / branches / transfer / ops
│           └── styles/
├── crates/
│   └── memtrace-server/
│       └── src/
│           ├── http.rs           # 注册 console 路由与 meta/public-config 接口
│           └── console_ui.rs     # 新增：rust-embed 静态资源伺服 + 安全头 + SPA fallback（未来实施时创建）
├── spec/
│   └── jsonschema/               # 现有工具 Schema；如需给新只读 REST 生成类型可补充 OpenAPI 或 JSON Schema
└── scripts/ 或 CI workflow       # 串接前端 build 与 cargo build
```

**`base: './'`（相对路径）细节**：Vite 配 `base: './'` 后，构建出的 `index.html` 引用 `./assets/index-hash.js` 而不是 `/assets/...`——这样：
- 直接挂在 `/console/` 下时相对解析为 `/console/assets/...`（不会撞根路径已有的任何路由）；
- 同一产物拷给 B 方案放在任意子路径（如 `https://portal.corp/memtrace/`）也能直接跑；
- 未来在 Tauri 自定义协议（`tauri://localhost`）或单文件 HTML 里加载也更省心。
（注意：若路由使用 hash 路由 `#/...`，则浏览器页面路径始终是 `/console/` 或 `/console/index.html`，`./assets/...` 的基准路径固定是 `/console/`，**不会有深链路径导致相对资源路径错位的问题**——这正是 Hash 路由 + 相对 `base` 组合的额外红利！）

**Rust 侧嵌入方式选型**：
- 首选 **`rust-embed`**（MIT）：在 `console_ui.rs` 用 `#[derive(RustEmbed)] #[folder = "$CARGO_MANIFEST_DIR/../../web/console/dist"]`（路径相对于 crate manifest dir 写对）嵌入产物目录；同时可配合 `rust-embed` 的预压缩或构建期生成 `.gz` 文件直接返回（减少每次请求实时压缩 CPU 消耗——分布式高并发下预压缩 `.br`/`.gz` 静态响应 CPU 开销为零，契合高性能要求）；
- 构建顺序依赖：`cargo build` 前必须先有 `web/console/dist/`。两种处理方式：
  1. **发布构建/CI**：先 `cd web/console && npm ci && npm run build` 再 `cargo build --release`；在 `build.rs` 输出 `println!("cargo:rerun-if-changed=../../web/console/dist")` 并在 dist 缺失时给出清晰 panic 提示（或编译开关 fallback）；
  2. **纯 Rust 开发者只想 `cargo build` 跑后端测试**：避免让只跑后端 Rust 单测的同学强制装 Node——**强烈建议加 Cargo feature 开关 `console-ui`（默认开启正式内嵌包，或提供 fallback 占位页）**，或者 `rust-embed` 启用 `debug-embed` / 在 dist 不存在时嵌入一个极简的 `"console assets not built"` HTML 提示页（返回构建说明文案），这样后端 `cargo test` 不需要先装 npm 依赖也能编译通过！等 CI E2E 流水线里显式先跑 `npm ci && npm run build` 再跑 Playwright 测完整内嵌页面。这个细节能避免前端工程接入第一天就把后端同学的 `cargo test` 卡死。

**前端开发模式热更新**：
- 开发者本机跑 `cd web/console && npm run dev`（Vite dev server `127.0.0.1:5173`），在 `vite.config.ts` 的 `server.proxy` 中把 `/v1`、`/mcp`、`/healthz`、`/readyz` 代理到 `http://127.0.0.1:8765`——因为 Vite dev server 自带代理，浏览器访问 `http://127.0.0.1:5173` 时**前端代码与代理后的 `/v1` 在浏览器眼里也是同源**（同样无跨域 CORS 问题！）；
- 生产/联调验证内嵌产物：`npm run build` 后通过配置 `console.static_dir`（可选运行时覆盖目录）指向 `web/console/dist` 重启或直接读取，或直接 cargo build 验证内嵌。生产默认走内嵌保证版本一致。

**类型契约生成**：
- 现有工具入参/出参类型从 `spec/jsonschema/mcp-tools.schema.json` 和 `common.schema.json` 用 `json-schema-to-typescript` 编译生成 `src/api/generated/tool-types.ts`（写一条 `npm run codegen` 脚本），**严禁手写与 Schema 可能漂移的 interface 重复维护**；
- 新增 GAP REST 接口：在 Rust 侧定义 `serde` 请求/响应 struct 后用 `utoipa` / `schemars` 导出 OpenAPI 或 JSON Schema（若项目不想引入新 Rust 依赖，也可用 `ts-rs` 导出 TS 类型或手写一份 `spec/openapi/console-api.json` 并用 `openapi-typescript` 生成 TS）——**优先级建议：`schemars`/`ts-rs` 若与现有依赖冲突最少就用哪个，核心是单一事实源（SSOT）自动生成，手写 TS 类型仅作禁止的兜底**。前端 API 函数统一返回生成类型，`POST` 工具入参经类型检查杜绝多传字段（编译期拦截 `additionalProperties:false` 错误！）。

### 8.4 测试策略（与 MemTrace 现有测试文化对齐）

项目当前有非常扎实的 Rust 集成测试与真实 PG 测试文化（RLS 票据测试、双挂载测试、Batch A/B/C 实测），控制台测试应延续这个标准：

1. **前端纯逻辑单测（Vitest）**：
   - 覆盖 `apiClient`：`2xx`（含 201）判定、`map_store_error` 四种字段解析（`error`/`message`/`public_message`/`latest`）、401 触发重登回调且不循环、409 `POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED` 识别；
   - 权限判定纯函数：给定 `token_scopes` 与 `effective_scopes` 计算每个按钮是否可用与禁用原因文案；
   - quote 高亮切片函数（UTF-8 字节偏移转安全切片/边界保护）与 XSS 字符串渲染测试（断言 `<img onerror>` 被当纯文本转义而非生成元素）；
   - IME 键盘处理函数（`isComposing=true` 时按 Enter 不触发搜索）；
   - 参数组装函数（断言可选空字段从 payload 中删除、merge 传 `dry_run` 显式值、import 显式传 `dry_run:false`）。
2. **后端 Rust 集成测试（真实 PostgreSQL）**：
   - 为 GAP-01..10 编写集成测试（沿用项目现有测试库初始化方式）：
     - **跨空间/跨租户 RLS 隔离测试**：用 Alice 的 token 请求 Bob 私有空间的 `episodes`/`proposals`/`jobs`/`graph` 应返回 403 或空列表/404（遵循 RLS 表现），绝不能返回 Bob 的数据（即使 handler 内部有误走 `admin_pool` 的苗头也会在测试里暴露——同时加一条测试断言：构造只有 `memory:read` 但没有目标空间 ACL 的 token 去查 GAP-01/GAP-03，验证返回结果为空）；
     - **审计接口权限测试**：只有 `memory:read`/`write` 的 token 调 `/v1/console/audit-log` 返回 **403**；带 `memory:admin` 的同租户 token 能查到本租户记录，且返回里绝不含其他 `tenant_id` 的行、不含 `hmac_key`；
     - **上传安全测试**：超限 body 返回 413 且临时文件被清理；上传响应的 `upload_id` 路径不含用户输入；用 A 上传的 `upload_id` 构造内部引用，B 租户 `import_plan` 无法读取；
     - **GAP-04 Schema 校验测试**：调用 `memtrace_inspect` 全部 7 个 kind 走 `engine.execute_tool` 完整流程（含 `finish_validate`）通过，且新补字段确实在 JSON 里存在；
     - **GAP-09 防呆测试**：`conflict resolve` 传乱写字符串返回参数错误；`accept_edit` 不传 `edited_content` 返回参数错误且 `conflict_sets.status` 仍为 `open`；`tools/list` 依然精确断言 12 个工具不变。
3. **端到端测试（Playwright，打真实 `memtrace serve` 二进制 + 真实测试 PG，不用纯 mock）**：
   - 启动真实编译好的 `memtrace serve`（配置了 `enable_worker`、测试 token、临时 `data_dir`），浏览器直接访问 `http://127.0.0.1:<随机端口>/console`（**测的就是内嵌静态资源伺服本身，不是 vite dev server**）；
   - 覆盖文档 03 的 Journey 1（ContextPack 探针 + 通道预设切换 + `why_recalled` trace 渲染）、Journey 3（断言修订历史展示）作为 P0 E2E 必过集，P1 补 Journey 2/4/5；
   - 专门写安全 E2E 用例：写入一条内容为 `<img src=x onerror="window.__xss=1">` 的记忆 → 在网格与详情抽屉中展示 → 断言 `window.__xss` 未定义且 DOM 中无该 `<img>` 元素；
   - 测试未授权 401 跳登录页、403 无权限提示卡、中文输入法组合态 Enter 不误提交；
   - 如果未来加 Tauri 壳：参考 RedisInsight 的 Playwright Chromium + Electron/Tauri 双套件思路，把核心 Web E2E 用例在壳 webview 里复跑一遍冒烟（如文档 01 B6）。
4. **CI 集成**：在现有 CI workflow 中增加一个 job（或步骤）：`setup-node`（Node 20/22 LTS）→ `npm ci`（带 lockfile 缓存）→ `npm run typecheck && npm run lint && npm run test:unit && npm run build` → 前端产物体积检查 → `cargo test`（含 console 后端集成测试）→ 单独 E2E job 跑 Playwright（需装浏览器，可与现有 docker PG 测试服务编排在一起）。**当前用户要求不写代码，本阶段不创建上述目录与 CI 改动，此处仅作为获批后的实施蓝图。**

---

## 9. 部署接入与高可用设计（单节点、Compose、分布式 K8s）

### 9.1 后端静态路由与安全头接入方案（设计规格）

在 `build_router`（`http.rs`）中新增独立的 `console` 路由组（**不挂 `auth_middleware`**，因为静态壳公开可下载、无秘密；真正的数据与写接口全在 `protected` 组里强制 `auth_middleware`）：

- 挂载路径（受 `cfg.console_enabled` 控制，`console_enabled=false` 时完全不注册这些路由，直接 404）：
  - `GET /console` → 返回 `index.html`；
  - `GET /console/` → 返回 `index.html`；
  - `GET /console/auth/callback` → 返回 `index.html`（供 OIDC PKCE query 回调使用）；
  - `GET /console/{*path}` → 静态资源查找与 SPA fallback（见下）。
- **SPA fallback 精确规则（防踩坑）**：
  1. 把 `{*path}` 去掉开头的 `/`，若为空或等于 `index.html` → 返回 `index.html`；
  2. 在内嵌（或 `static_dir` 覆盖目录）文件中**精确匹配**该相对路径文件（先规范化路径并拒绝包含 `..` 或反斜杠的非法输入——防路径遍历）：命中则按扩展名设置正确 `Content-Type`（`.js`/`.mjs` → `text/javascript; charset=utf-8`，`.css` → `text/css; charset=utf-8`，`.svg` → `image/svg+xml`，`.json` → `application/json`，`.woff2` → `font/woff2`，`.png` → `image/png`，`.html` → `text/html; charset=utf-8`）返回文件字节；
  3. 未命中文件时：**只有当路径最后一段不含 `.`（不是请求某个具体静态文件名）且不以 `assets/` 开头时**，才 fallback 返回 `index.html`（`200`）；否则返回 **404 纯文本**。
     - **为什么必须这么做**：如果用户访问 `/console/assets/missing-hash.js` 也返回 `200 text/html`，浏览器会报 `Failed to load module script: Expected a JavaScript module script but the server responded with a MIME type of "text/html"`，排错极其痛苦（也是 CloudBeaver 卡 Loading 类问题的温床）。把静态资产路径严格 404 分离后，配合前端的 chunk 加载失败自动刷新机制（见下）就能自愈滚动更新窗口。
- **缓存与压缩**：预压缩 `.gz`（和/或 `.br`）在构建期生成并嵌入，请求带 `Accept-Encoding: br` 或 `gzip` 时直接返回对应预压缩字节并设 `Content-Encoding` 与 `Vary: Accept-Encoding`——相比运行时动态 gzip 压缩，CPU 开销几乎为零（满足高性能要求）。`index.html` 一律 `Cache-Control: no-cache`（每次校验确保拿到最新 HTML 引用的最新 hash 资源），`assets/*` 一律 `Cache-Control: public, max-age=31536000, immutable`。
- **安全响应头**：给整个 `console` 路由组挂一个轻量 axum middleware 统一加上 §7.1 表中的 CSP、`X-Content-Type-Options: nosniff`、`X-Frame-Options: DENY`、`Referrer-Policy: no-referrer`、`Permissions-Policy` 头。

### 9.2 配置项扩展建议（`crates/memtrace-server/src/config.rs`）

新增嵌套配置块 `[console]`（或在现有 `Config` 中加带 `serde(default)` 的字段，保持旧 TOML 配置文件向后兼容、不写也能启动）：

| 配置键（示例） | 类型与默认值 | 说明 |
| --- | --- | --- |
| `console.enabled` | bool，默认 `true` | 是否伺服 `/console` 静态页面。高安全环境可在对公网暴露的入口关闭或交给 Ingress 拦截 |
| `console.static_dir` | `Option<PathBuf>`，默认 `None` | 非空时从该外部目录读取前端构建产物（用于前端联调或灰度覆盖）；`None` 时用 `rust-embed` 编译期内嵌版本（生产推荐） |
| `console.cors_allowed_origins` | `Vec<String>`，默认 `[]`（空） | 空 = 完全不启用 CORS（仅同源可访问 API）。只有显式配置 B 独立静态部署或 Tauri 直连 origin 时才填精确 origin；**含 `"*"` 时启动报错拒绝** |
| `console.max_import_upload_bytes` | u64，默认 `536_870_912`（512MiB） | `.mtrace` 流式上传体积硬上限 |
| `console.oidc_public_client_id` | `Option<String>`，默认 `None` | 配置后 `/v1/console/public-config` 返回 OIDC 登录提示（`issuer` 直接取现有 `jwt.issuer`），前端自动显示「使用企业 SSO 登录」按钮；`None` 则只显示 Token 登录框 |
| `console.max_import_upload_ttl_secs` | u64，默认 `86400`（24h） | 上传未消费暂存文件的保留时间，后台定时清理 |

### 9.3 单节点部署方式（不变重现有习惯）

1. **本地二进制直接跑**（最简）：
   - 启动 `memtrace serve`（默认 `127.0.0.1:8765`），打开 `http://127.0.0.1:8765/console`。
   - 若需局域网内其他同事访问本机实例：配置 `listen = "0.0.0.0:8765"`，`public_base_url` 配成同事浏览器能访问到的地址（如 `http://192.168.1.50:8765`），这样 `memtrace_mount` 生成的 `endpoint_url` 与 OAuth PRM 里的地址都是同事可达的正确地址（不要填 `localhost` 发给别的机器用！）。
2. **Docker Compose 单节点**（复用现有 `deploy/` 模式）：
   - `memtrace` 服务镜像内已包含编译好的 `/console` 静态产物，**Compose 文件完全不需要新增 `ui` 或 `dashboard` 服务容器**；
   - 端口映射 `ports: ["8765:8765"]`（生产建议绑定到内网网卡 IP 或只暴露给反向代理网络）；
   - 若前面套 Caddy / Nginx 做 HTTPS 终止：把 `/`（或显式 `/console`、`/v1`、`/mcp`、`/.well-known`）统一反代到 `127.0.0.1:8765`，`public_base_url` 设为外部 `https://` 域名。
3. **systemd 裸机部署**：单个 Rust 二进制 + 一个 TOML 配置文件即可，前端静态资源在二进制里，升级只需替换二进制并 `systemctl restart`（优雅关闭逻辑 `serve_listener` 已有 `with_graceful_shutdown` 支持，`http.rs:446-458`）。

### 9.4 分布式部署与高可用（K8s / 多副本 + PG HA）

- **架构**：N 个 `memtrace serve` Pod（`replicas >= 2`，跨可用区/节点 `topologySpreadConstraints` 打散），前置一个 K8s `Service` + `Ingress`（或云 LB）：
  - `/console`、`/v1/*`、`/mcp`、`/mcp/mounts/*`、`/.well-known/*` 全部指向同一个 `Service` 端口——**无需为 UI 单独建 Service/Ingress/DNS 记录/证书**。
- **水平扩展与会话亲和**：
  - 前端本身无后端会话（`NeverSessionManager`、JWT/Bearer 无状态鉴权），任意 Pod 都能响应任何浏览器请求，**Ingress 不需要配置会话粘滞（affinity: cookie 不需要开）**；
  - 注意连接池与 RLS：`PgBouncer` 保持 `pool_mode = session`（或现有部署约定），因为引擎依赖会话级 GUC 票据设置与事务绑定（[ADR-003](../architecture/adrs/ADR-003-space-sharding-epoch-fencing.md) 与现有高可用 runbook）；控制台只是普通 HTTP 客户端，不改变引擎的数据库连接方式。
- **内网访问控制（推荐纵深防御）**：在 Ingress 或前置网关（如 Nginx/Envoy/云 WAF）对路径做分流策略：
  - 外部 Agent 调 `/mcp`、`/mcp/mounts/*` 按正常公网/专网 OAuth 策略放行；
  - `/console` 与 `/v1/console/*`（可选：仅管理 REST）限制来源 CIDR 为企业办公网/VPN 网段；
  - 注意 `/v1/*` 本身也是程序 REST 调用通道（有 `auth_middleware` 与 Scope 保护），是否对公网开放 `/v1/*` 按现有 API 暴露策略决定，`/console` 页面限制内网访问后，即使有人在外网直接调 API 也依然过不了 Bearer/RLS。
- **多副本滚动升级（Rolling Update）期间的前端 chunk 一致性（经典坑及标准解法）**：
  - 场景：滚动升级时，浏览器从已经升级到 v2 的 Pod 拿到了 `index.html`（引用 `index-v2hash.js` 和懒加载 chunk `graph-v2hash.js`），过一会儿用户点开「时序图谱」懒加载 `graph-v2hash.js`，负载均衡把这次请求分到了还没升级的 v1 Pod 上 → v1 Pod 内嵌资源只有 `graph-v1hash.js` → 返回 404 → 动态 `import()` 抛 `ChunkLoadError`。
  - **标准缓解（实施前端时必做）**：在路由懒加载封装里捕获 chunk 加载失败错误（`Failed to fetch dynamically imported module` / `ChunkLoadError` / `error loading dynamically imported module`），**自动执行一次带 `sessionStorage` 防抖标记的整页刷新 `window.location.reload()`**（用标记保证一次会话最多自动刷新 1 次，防无限刷新死循环；若刷新后仍失败则显示友好「资源版本正在更新，请点击重试」错误卡而非白屏）。
  - 由于 `index.html` 设了 `no-cache` 且所有静态文件带内容 hash，整页刷新后浏览器会从任一当前 Pod 拿到匹配的 HTML 与同版本 JS，问题自愈。无需为这点引入共享存储或改 B 独立静态部署。
- **高可用故障语义**：若某个 Pod 宕机，LB 健康检查用 `/readyz`（已有，`SELECT 1` 检查 DB 连通）自动把流量切走，用户浏览器下一次 API 请求由其他 Pod 处理；只读查询在途失败由 TanStack Query 做**最多 1–2 次有限重试（仅对 GET/幂等查询，写 POST 不盲目自动重试非幂等请求——引擎内部有幂等键与 `idempotency` 约束，但前端默认不对非幂等写自动重发，改为失败后让用户确认重试）**，保证写操作安全。

---

## 10. 分期实施路线图与工作量估算

### 10.1 估算口径（诚实透明）

- 单位：**人日（1 名工程师专注工作 1 天）**，范围包含编码、自测、单元/集成测试编写、代码评审修改与文档同步更新；按常规人工开发节奏估算（不把 AI 辅助编码的额外提速预先算进去，实际使用 AI 辅助通常还能更快）。
- 前后端人日**分开列出**，方便团队决定并行人力配置。
- 每期结束都有**可独立交付、可独立验收的真实价值**，不做"憋半年大招"的大瀑布。

### 10.2 P0：Agent 开发者调试核心 MVP（最高优先级）

**交付目标**：内嵌 `/console` 同源上线，Agent 开发者能用浏览器完成「连接登录 → 浏览空间/三类记忆 → 看溯源与修订 → ContextPack 实验室测召回、调通道、看预算与排除原因、双时态切片与对比帧 → 对错误记忆发起合规纠正」完整闭环（覆盖 Journey 1 与 Journey 3）。

| 工作模块 | 前端人日 | 后端人日 | 主要内容与验收标准 |
| --- | :---: | :---: | --- |
| 1. 前端工程基建与壳 | 5–7 | — | Vite+React+TS、hash 路由（`base:'./'`）、壳布局、三种模式切换（先落调试模式默认）、`allowedViews` 属性裁剪机制、Scope Banner、light/dark/auto 主题、错误卡/空态/403 卡组件、`apiClient`（错误信封解析 + AbortSignal）、从 JSON Schema 生成工具 TS 类型 |
| 2. 登录认证与身份徽章 | 2–3 | 1–2 | Token 登录页（内存+可选 sessionStorage）、401 重登与路由保持、顶栏 `principal_id`/`token_scopes` 徽章；OIDC 授权码 PKCE（含 `/console/auth/callback` 与 public-config）——若决定 P0 后半或提前可排在这里 |
| 3. 后端静态伺服与 P0 接口补齐 | — | 6–9 | `/console` 静态内嵌（`rust-embed` + 预压缩 + 安全头 + 严格 SPA fallback 404 规则 + `console.*` 配置）；GAP-01（episodes/assertions/procedures 分页列表 + 详情聚合 + branches + summary 轻量汇总，全走 RLS）；GAP-04（inspect 补字段 + `rollback_impact` 加 LIMIT）；GAP-08（meta + public-config + `/v1/spaces` 显式列与单查询收敛）；GAP-09（resolve 白名单校验、accept_edit 非空前置校验、consolidate propose 副作用收敛或明示、branchOutput 补 target_branch_id 前核 Schema、erase 检查 legal_hold 核查） |
| 4. P01 调试首页与左树 | 3–4 | — | 左树空间分组与对象节点（计数用 `summary` 接口）、快速记忆探针卡片、最近提交动态（`inspect history` 含新补 `author_principal_id`）、异常摘要入口 |
| 5. P02 三类分类对象网格 | 5–7 | — | Episodes / Assertions / Procedures 三套列与筛选器、游标分页、竞态取消、分支有效状态 `effective_state` 展示、Episode 擦除墓碑态、非 active 程序提示、程序绑定/风险徽章 |
| 6. P03 详情与溯源抽屉 | 5–7 | — | provenance quote 安全 `<mark>` 高亮（三段 React 节点转义）、Episode 完整正文与 inline_json 兜底、revisions 修订链与值 diff（用 GAP-04 新字段）、References 关系面板、`correct` 各 mode（含 procedure 额外 policy 提示与 erase L3 强确认 + legal_hold 禁用） |
| 7. P04 ContextPack 实验室（核心王牌） | 8–11 | — | 三栏布局；`memtrace_context` 与 `memtrace_recall` 双模式；channels 四通道勾选与快捷预设；`token_budget`、`top_k`、双时态 `as_of`、挂载视角选择；text（原样 `<pre>`）/sections/JSON 三视图；预算条与 `partial`/`warnings` 警示；`why_recalled` trace 与排除原因分布（含异步 trace 未落库重试兜底）；对比帧保留与两帧并排 diff（含失败帧不做全删 diff 保护） |
| 8. P0 测试、CI 接入与文档 | 4–5 | 3–4 | Vitest 单测（权限、apiClient 错误映射、XSS 转义、payload 组装）；后端真实 PG 集成测试（GAP RLS 隔离、inspect Schema 校验、GAP-09 防呆、12 工具断言不破）；Playwright 打真实 `memtrace serve` E2E（Journey 1、Journey 3、401/403、XSS 注入用例、IME Enter）；CI 串接 npm build + 包体预算门禁 + 后端构建 |
| **P0 合计** | **32–44** | **10–15** | **总计 42–59 人日**（前后端各 1 人并行约 **5–6.5 周**；若只做 1 人全栈串行约 **8.5–12 周**） |

> P0 范围弹性提示：若希望更快拿出第一版可用界面（例如 3–4 周内），可以把 P0 拆成 **P0a（最小可用调试台，约 26–34 人日）**：先上 Token 登录（OIDC 放 P0b）、P01 简版、P02 网格、P03 溯源抽屉（只读 + correct 基础）、P04 基础三栏（不含双帧 diff）；**P0b** 再补 OIDC、双帧 diff、完整 References 与 P0 全量测试。上表已把双帧 diff 算在 P0 内，是因为它正是开发者调试最能感知价值的差异化功能。

### 10.3 P1：跨 Agent 挂载、治理审批与双时态图谱闭环

**交付目标**：打通「A 的记忆 → 授权与 MountProfile → B 视角模拟验证 → 生成 mcp_config 挂载给 B」「冲突集与晋升/合并提案审批闭环」「双时态图谱可视化探索」「`.mtrace` 跨实例安全迁移与技能再激活」（覆盖 Journey 2 与 Journey 4）。

| 工作模块 | 前端人日 | 后端人日 | 主要内容 |
| --- | :---: | :---: | --- |
| 1. P1 后端接口补齐 | — | 8–11 | GAP-02（jobs 状态过滤分页与 `counts_by_status`、jobs 索引迁移）；GAP-03（`proposals` 列表/详情、`conflict-sets/{id}` 含 `members`、`keep_revision_ids` 参数支持——若未提前在 P0 做 proposals 列表基础则全部在此）；GAP-05（双时态子图查询，含 `limit_nodes`/`limit_edges` 硬上限）；GAP-06（grants 只读列表）；GAP-07（`.mtrace` 流式上传、UUID 受控落盘、SHA-256 校验、`internal://` 内部引用与 import_plan 对接、定期清理任务） |
| 2. P06 挂载与 B 视角模拟器 | 7–9 | — | 创建 MountProfile（5 模式权限/副作用标注、TTL 60s–1年、budget≥128、persona_transfer 409 专属引导）；双栏 A/B 对比（支持粘贴 B 的真实 Token 测真实视角，默认用 `live_ro`/`snapshot` 免刷垃圾分支）；`mcp_config` 与 endpoint 复制、Batch C 实测的宿主身份边界提示建议生成；已签发挂载与 `revoke` L2 管理；grants 授权列表与新增授权 |
| 3. P07 冲突与治理审批台 | 7–10 | — | 冲突集 vs 提案双队列 Tab 严格分开；冲突成员按 `stance` 分组值/证据并排对比与防呆裁决（优先 `keep_revision_ids`，展示将激活/取代的具体 ID）；提案队列（`activate_rule`/`promote_procedure`/`branch_merge`）详情、`payload`/`diff` 展示、`check_binding` 实时绑定预检面板、`approve`/`reject`（`proposal_id` + `memory:policy`）确认；`skill://` URI 复制与默认纯文本安全预览；固化 `consolidate` 三档面板（只有 `dry_run` 标预演，需 `memory:write`） |
| 4. P08 分支 Git 式工作台 | 5–7 | — | 提交时间线（`history` 含作者）、分支列表与不可变 tag（`MTX-TAG-IMMUTABLE` 提示）、`branch diff` 展示、`merge` 默认 `dry_run` 预演 → 无冲突带 `expected_target_commit_id` 乐观锁执行 / 冲突 `approval_required` 带 `proposal_id` 跳 P07、`fork`（可指定 `commit_id`）、`revert`/`rebase` L3 强确认（先 `rollback_impact`） |
| 5. P05 双时态图谱画布 | 8–11 | — | `valid_at`/`known_at` 双滑块防抖联动、Cytoscape 懒加载画布（实体/边状态样式、虚线失效边开关、Episode 证据节点开关）、有界画布与「未在画布上」Tab、边详情→`provenance` quote 联动、Perspective 视角预设保存/分享；`workflow` AST 与分支 DAG 只读图（React Flow 懒加载可拆到此处或精简自绘） |
| 6. P09 `.mtrace` 迁移向导 | 5–7 | — | 导出计划/执行、带 Bearer fetch Blob 下载与 SHA-256 展示（支持 `package_kind` 5 种与 `include_vectors`）；导入四步向导（流式上传到 GAP-07、`import_plan` 预检报告含向量复用/重嵌与技能落 `candidate` 黄条、6 种 `conflict_policy` 选择、显式 `dry_run:false` + `import_plan_id` + `plan_hash` L2 确认、异步 `job_id` 轮询、完成页三引导动作）；`MTX-NOT-CONFIGURED` 优雅降级 |
| 7. P1 测试与加固 | 4–5 | 3–4 | 后端：proposals/members 跨空间隔离、双时态子图边界、上传超限 413 与跨租户内部引用拒绝、导入两阶段 hash 校验测试；前端单测与 Playwright Journey 2、Journey 4 E2E（含 merge dry_run 不写库断言） |
| **P1 合计** | **36–49** | **11–15** | **总计 47–64 人日**（前后端各 1 人并行约 **5.5–7 周**） |

### 10.4 P2：运维增强、实时事件与生态嵌入（各模块可独立挑选）

**交付目标**：满足生产运维、安全审计、实时观测，以及按真实需求触发的桌面壳与 MCP Apps 生态嵌入。

| 可选模块 | 前端人日 | 后端人日 | 小计（人日） | 触发条件 / 说明 |
| --- | :---: | :---: | :---: | --- |
| 1. P10 运维与审计面板完整版 | 4–6 | 4–6 | **8–12** | GAP-10（`audit_log` 强制 `memory:admin` + 显式 `tenant_id` 过滤 + 只读超时事务 + 服务端 HMAC 链校验不泄钥）+ 部分 HNSW 索引只读观测接口（`memory:admin`/`policy` 空间归属过滤）+ `/v1/worker/run` 手动触发面板 + `/v1/routing` 与 epoch 展示。生产多租户上线建议尽早安排 |
| 2. SSE 实时事件流（记忆写入/任务/冲突动态实时刷新） | 2–3 | 4–6 | **6–9** | 后端提供受 Bearer 鉴权的空间事件 SSE 流（连接复用 `run_in_tenant_tx` 校验权限，控制连接数与心跳间隔）；前端按 MemOS 实证经验**用 `fetch` + `ReadableStream` 自解析 SSE 帧**（原生 `EventSource` 带不了 Authorization 头！），带断线重连与退避。适合多 Agent 共享空间协作场景 |
| 3. Tauri 2 轻量桌面壳（包装同一 SPA） | 6–9 | 2–3（Rust 壳侧） | **8–12** | **仅当验证出强桌面需求时做**：OS Keychain 存多环境 token、原生文件对话框/拖拽 `.mtrace`、原生窗口菜单；处理 `tauri.localhost` / `tauri://localhost` CORS 精确放行或受控 IPC 白名单代理；三平台签名打包与自动更新配置、WebView 冒烟测试 |
| 4. MCP Apps 卡片试点（2 个只读/引导型卡片） | 6–9 | 2–3 | **8–12** | 见第 11 节详细方案：单文件 HTML 卡片、`ui.csp` 默认零外连经宿主桥通信、`visibility:["app"]` 工具过滤保持模型侧 `tools/list` 恒为 12 个、`ui/update-model-context` 一键带入溯源证据；在 1–2 个目标宿主（如 VS Code / Claude）实测 |

- **P2 全做合计**：**30–45 人日**（低 8+6+8+8=30，高 12+9+12+12=45）。
- **推荐裁剪**：如果团队不急需桌面壳或 MCP Apps，P2 只做模块 1（运维与审计面板，8–12 人日）+ 可选模块 2（SSE，6–9 人日）共 **14–21 人日**即可满足企业生产运维闭环。

### 10.5 里程碑总览

| 里程碑 | 总人日（前后端合计） | 并行人力（1 前端 + 1 Rust 后端）参考周期 | 核心验收标志 |
| --- | --- | --- | --- |
| **P0**（开发者调试核心 MVP） | **42–59 人日**（前端 32–44，后端 10–15） | 约 5–6.5 周（若做 P0a 精简版可缩至 3–4 周） | `memtrace serve` 二进制自带 `/console`；开发者完成 Journey 1/3 全流程；12 工具契约不破；RLS/权限与 XSS E2E 全绿 |
| **P1**（挂载、治理与迁移闭环） | **47–64 人日**（前端 36–49，后端 11–15） | 约 5.5–7 周 | 完成 Journey 2（B 视角对比挂载）与 Journey 4（`.mtrace` 迁移与技能再审批）全流程；冲突/提案审批无歧义 |
| **P2**（运维审计、实时与生态） | **14–21 人日**（运维+SSE 推荐包）或 **30–45 人日**（全选） | 约 2–4.5 周 | 审计面板与链校验上线；按需交付 SSE / Tauri 壳 / MCP Apps |

---

## 11. MCP Apps 演进专项设计（P2 候选，当前不实施）

### 11.1 为什么放在 P2 而不是 P0

1. 开发者做完整调试（多条件筛选网格、多策略帧并排 diff、双时态双滑块图）需要大屏幕和复杂工作台，对话内联卡片（inline）受宽度高度限制只适合**聚焦结论展示与轻量交互**；
2. 现有 12 工具 `tools/list` 契约很干净且有测试断言保护，P0 没必要为了加卡片冒改工具元数据影响宿主行为的险；
3. MCP Apps 宿主支持虽已有 ChatGPT、Claude、VS Code、Goose、Postman 等（文档 01 D 组），但各宿主支持子集有差异，放在 P2 等 P0/P1 组件库稳定后复用组件改造成卡片最划算（官方有 `convert-web-app` 思路与 React 模板）。

### 11.2 两个高价值、低风险的首批卡片候选

1. **卡片 M1：「记忆召回与来源溯源卡」（只读展示 + 一键带入证据）**
   - 展示：一次召回/探针的 top 几条命中（分数、状态、`trust_tier`、有效时间），点开某条展开 `provenance` 的 `quote` 证据片段高亮；
   - 交互亮点：用户勾选其中 2–3 条可靠证据 → 点「带入后续分析上下文」→ 调用 MCP Apps 的 **`ui/update-model-context`** 把这几条记忆的 `uri`、文本摘要与证据 quote 写入后续模型上下文（**不会立即触发一轮新对话打断用户**，用户在聊天框接着问"基于这些证据重新组织回答"即可）；
   - 想深入调试时：卡片底部「在完整控制台中打开」按钮 → 发 **`ui/open-link`** 请宿主打开 `https://<memtrace>/console#/spaces/...` 深链。
2. **卡片 M2：「冲突与规则晋升提案预览卡」（只读摘要 + 跳浏览器审批，不在 iframe 里直接批高危写）**
   - 展示：`activate_rule` 提案的规则内容、`risk_tier`、`tool_manifest` 绑定预检结果或冲突双方值对比；
   - **安全取舍（明确建议）**：卡片里**不放直接执行的「一键批准激活」按钮**，而是放「前往控制台审批 →」通过 `ui/open-link` 打开 P07 对应 `proposal_id` 深链，由开发者在主控制台登录态下看完整证据并走 L2 确认执行 `approve`。
   - 理由：① 审批是高权限治理动作，在独立的浏览器控制台里执行有更清晰的页面上下文、Scope Banner 作用域提示和二次确认空间，避免在聊天流里被提示注入话术诱导随手点批准（提示注入防呆：MCP Apps 卡片本身也是由模型工具调用触发弹出的，如果弹窗里直接给"一键批准规则"大按钮，恶意工具输出可能诱导模型或用户误点）；② 避免处理 `visibility` 与多宿主工具调用权限差异带来的复杂性。若未来用户强烈要求卡片内审批，也应限定白名单低危动作并强制弹 iframe 内原生确认 + 走 `app` 可见性专用工具。

### 11.3 技术实现约束清单（对照 SEP-1865 规范 `2026-01-26` 原文）

| 规范点 | 本项目的具体执行约束 |
| --- | --- |
| 资源与工具关联 | 每个卡片打包为**自包含单个 HTML5 文件**（用独立 Vite 入口把所有 JS/CSS inline 进去，便于放进 `resources/read` 的 `text` 字段）；URI 形如 `ui://memtrace/context-provenance.html`，`mimeType` 必须为 **`text/html;profile=mcp-app`**；工具 `_meta` 写嵌套的 **`_meta.ui.resourceUri`**（不用已废弃的 `_meta["ui/resourceUri"]`） |
| `ui.csp` 配置 | 显式声明最小 `ui.csp` 或直接省略走默认严格 CSP（规范默认：`default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; media-src 'self' data:; connect-src 'none'`）——**推荐保持 `connect-src 'none'`，卡片内 JS 绝不直接 `fetch` 网络，全部数据通过 `@modelcontextprotocol/ext-apps` 的 `PostMessageTransport` 经宿主桥发起 `tools/call` 获取**（即 Prisma Studio 说的 "no database credentials in the browser"，卡片里不放用户 Bearer token！） |
| 工具调用权限（宿主桥约束） | 注意规范规则：当工具设 `visibility: ["app"]` 时，**宿主会拒绝 App 去调用任何 `visibility` 不含 `"app"` 的工具**！这意味着：如果 M1 卡片本身是挂在某个 `["app"]` 工具上的，卡片里再通过宿主桥去调 `memtrace_inspect`（现有工具 `visibility` 默认 `["model","app"]` 含 `"app"`）——因为现有 12 个工具的 `visibility` 是默认 `["model", "app"]`（**包含 `"app"`**！），所以卡片通过宿主桥调它们取溯源/探针数据是**符合规范的**！这正好说明默认 `visibility` 包含 `"app"` 为我们留了桥接调用现有工具的便利 |
| 与「模型侧 12 工具」共存的实现（方案 U1） | 新增 1–2 个**专门用于渲染/刷新卡片数据**的工具（如 `memtrace_ui_inspect_card`），设置 `_meta.ui.visibility = ["app"]`（或 `["app"]` 配合对应资源）；按规范宿主在面向模型的 `tools/list` 中**MUST NOT**包含 `visibility` 不含 `"model"` 的工具。为确保 MemTrace 服务端输出的 `tools/list` 也满足现有测试 `len == 12`：在 `mcp_handler` 返回 `tools/list` 时统一**过滤掉 `_meta.ui.visibility` 数组中不含 `"model"` 的工具**（静态声明过滤，不因其他工具调用的运行副作用动态变化，符合 ADR-004 规则）。实施前先用现有测试验证 `rmcp` 序列化后的 `_meta` 能正常携带 `ui.resourceUri` 与 `ui.visibility`，并在宿主的 App 桥调用路径确认这些工具确实可被 App 调通 |
| 消息与生命周期 | 使用官方 `@modelcontextprotocol/ext-apps`（React hooks `@modelcontextprotocol/ext-apps/react` 的 `useApp` 等）处理握手与消息，不手写裸 `window.postMessage` 协议——SDK 已封装了双 iframe 沙箱握手（`sandbox-proxy-ready` → `sandbox-resource-ready` → `ui/initialize` → `ui/notifications/initialized`）、`tool-input` 先于 `tool-result`、取消通知 `ui/notifications/tool-cancelled` 与拆除 `ui/resource-teardown` 顺序 |
| 尺寸、主题与显示模式 | `appCapabilities.availableDisplayModes` 只声明自己真支持的，如 `["inline", "fullscreen"]`；监听 `ui/notifications/host-context-changed` 跟随宿主深色/浅色主题；inline 自适应高度时按规范发 `ui/notifications/size-changed`；不请求宿主不支持的显示模式 |
| 向后兼容底线 | 即使宿主不支持 `io.modelcontextprotocol/ui` 扩展，被调工具仍返回正常的 `structuredContent` 和简短 `TextContent` 文本摘要（现有工具天然如此） |
| HTTP 响应头隔离 | MCP Apps 的 HTML 通过 MCP `resources/read` 返回（走 `/mcp` JSON 响应），不经过 `/console` 的 HTML 页面路由，因此 `/console` 设置的 `X-Frame-Options: DENY` / `frame-ancestors 'none'` **不会影响 MCP Apps 在宿主沙箱中的渲染**；若未来给卡片加一个浏览器直接访问的调试预览 URL，单独为该路由放开 `frame-ancestors`，绝不动全局 `/console` 防护 |

---

## 12. 审阅后请拍板的开放决策（OD-1–OD-5）

以下 5 个决策点不影响本文档作为完整方案评审，但一旦确认就可以直接据此拆解开发任务、正式进入编码阶段。每项我都给了**推荐默认值**：

| 编号 | 待确认问题 | 推荐默认选项 | 备选与影响说明 |
| --- | --- | --- | --- |
| **OD-1** | 投递形态最终拍板：是否确认文档 02 的中立加权裁决结论？ | **确认 A：纯静态 Web SPA 内嵌于 Rust `memtrace serve` 的 `/console` 同源伺服为 MVP 主形态**；同一份 `dist/` 免费支持 B 独立静态托管（CORS 默认关、显式白名单开）；Tauri 2 桌面壳留 P2 条件触发，不做 Electron，永不直连 PG 5432 | 若你对团队本地免开 Web 端口/钥匙串有强烈刚需，可把 Tauri 2 提前到 P1（增加约 8–12 人日及三平台签名打包工作） |
| **OD-2** | 前端框架与组件库路线 | **React 18/19 + TypeScript + Vite + Tailwind CSS + Radix/shadcn 自有组件源码 + TanStack Query/Table/Virtual**（图谱 P05 懒加载 Cytoscape.js，流程 DAG 用 React Flow），不用 Next.js、不引入 Monaco | 若追求 MemOS 那种 60KB 极限包体可改 Preact，但复杂表格/图谱组件适配与开发效率略有折损（预计总人日 +5–10%） |
| **OD-3** | P0 认证范围 | **P0 同批交付 Token 登录 + OIDC 授权码 PKCE 登录**（Token 登录先做，OIDC 紧随其后）；前端不建自有用户库 | 若 MVP 只给自己本机用、想省 3–4 人日，可第一期只做 Token 登录，OIDC 顺延到 P1 |
| **OD-4** | 是否授权同步实施 `GAP-09` 引擎层安全防呆修正（含 `conflict resolve` 未知 `resolution` 报错与 `accept_edit` 空值拦截、`consolidate propose` 副作用收敛或显式标注、`legal_hold` 擦除阻断核查） | **授权在 P0 一并实施 `GAP-09`（09a/09b/09d 建议直接做，09c 按测试结果选择收敛或文档+UI 强提示）** | 若要求完全不改变现有工具对旧错误输入的行为，则只靠前端白名单规避（能保护控制台用户，但其他直接调 API 的调用方仍暴露于静默误选风险） |
| **OD-5** | P0 交付范围与节奏 | **按完整 P0（42–59 人日，含 ContextPack 双对比帧 diff）执行**，P05 时序图谱画布、P06 挂载模拟器、P07 审批台、P09 迁移向导放 P1 | 若想 3–4 周先看到可用界面，选 **P0a（26–34 人日）先上线**，P0b 紧随迭代（详见 §10.2 弹性提示） |

---

## 附录 A：本次源码核实位置索引（便于实施时快速定位）

| 主题 | 文件与行号 |
| --- | --- |
| 路由注册、`allowed_hosts` 作用范围、`auth_middleware` | `crates/memtrace-server/src/http.rs:25-122` |
| `map_store_error` 状态码与四字段 JSON 错误信封 | `crates/memtrace-server/src/http.rs:162-198` |
| `rest_list_spaces`（allowed_ids + `admin_pool` N+1 + `to_jsonb(s.*)`）、`rest_create_space`（201、`policy_config`、`grant_principals`）、`rest_grant_space` | `crates/memtrace-server/src/http.rs:233-304` |
| `context-blocks` GET/PUT（`expected_version`）与 `worker/run`（`memory:admin` 或 `memory:policy`，批大小 128） | `crates/memtrace-server/src/http.rs:306-368` |
| 导出下载（`memory:export`、文件名白名单、`std::fs::read`）、路由信息（`consistency` 默认 `session_causal`）、后台 worker（32/轮 + 部分 HNSW 回收） | `crates/memtrace-server/src/http.rs:370-444` |
| 默认监听与公开 URL（`127.0.0.1:8765`） | `crates/memtrace-server/src/config.rs:79-80` |
| `execute_tool` 输入/输出 Schema 双校验与 12 次可重试退避、`transfer` 未注册报 `MTX-NOT-CONFIGURED` | `crates/memtrace-store/src/engine.rs:94-145` |
| `correct` 各 mode/`target_kind` 权限叠加与 episode erase 具体行为（删向量、`acl_epoch+1`、审计） | `crates/memtrace-store/src/facts.rs:1027-1091` |
| `rule` 写入创建 `procedure_versions` 与 `proposals(kind='activate_rule')` | `crates/memtrace-store/src/facts.rs:948-976` |
| `conflict` list/get/approve/reject 字段与限制 | `crates/memtrace-store/src/ops.rs:461-569, 718-720` |
| `resolve_conflict_set` 的 `resolution` 分支与 `accept_edit` 行为 | `crates/memtrace-store/src/ops.rs:723-821` |
| `consolidate` 权限与三种 mode 副作用 | `crates/memtrace-store/src/ops.rs:26-47, 318-341` |
| `inspect` 全部分支 SQL 与 `{"kind", "records"}` 信封 | `crates/memtrace-store/src/ops.rs:823-997` |
| `branch` 各 action 权限、`MTX-TAG-IMMUTABLE`、merge 默认 dry_run/冲突提案/返回值 `branch_id`、revert/rebase 无 dry_run | `crates/memtrace-store/src/branch.rs:41-259`；`branch_state_map` 在 `branch.rs:15` |
| `procedure` scope、`report_run` 映射、`build_binding_entry` 的 `binding_report` 字段与非 active notes | `crates/memtrace-store/src/proc.rs:163-184, 315-349` |
| `mount` 创建权限、5 种 mode 副作用与 `persona_transfer` 检查 | `crates/memtrace-store/src/mount.rs:120-235` |
| `context_block` upsert 需 `memory:write` 与空间 Write | `crates/memtrace-store/src/context_block.rs:16-32` |
| `skill://` URI 格式与解析 | `crates/memtrace-server/src/mcp_handler.rs:268, 359, 527-531` |
| 工具 JSON Schema（`inspectInput`/`inspectOutput`、`transferInput`/`transferOutput`、`bindingStatus` 等） | `spec/jsonschema/mcp-tools.schema.json:69-100, 1484-1696`；`spec/jsonschema/common.schema.json:110-117` |
| 核心表结构（`spaces`、`space_commits`、`entities`、`episodes`、`assertion_revisions`、`branch_assertion_events`、`evidence_links`、`revision_links`、`conflict_sets`、`conflict_members`、`procedures`、`procedure_versions`、`context_blocks`、`jobs`、`mount_profiles`、`mounts`、`audit_log`） | `migrations/0001_initial_draft.sql`（`spaces`:138、`space_commits`:224、`entities`:298、`episodes`:349、`assertion_revisions`:408、`branch_assertion_events`:573、`evidence_links`:663、`revision_links`:687、`conflict_sets`:709、`procedures`:735、`context_blocks`:826、`jobs`:925、`mount_profiles`:1012、`mounts`:1025、`audit_log`:1073） |
| `audit_log` HMAC 链函数（按 `tenant_id` 串联、`SECURITY DEFINER` 校验票据、无 `detail` 列）与权限隔离 | `migrations/0002_runtime_extensions.sql:135-176`；`migrations/0001_initial_draft.sql:1174-1176` |
