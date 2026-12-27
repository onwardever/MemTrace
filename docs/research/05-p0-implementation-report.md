# 05 P0 开发者调试核心控制台：实施与验证报告

- 日期：2026-12-26
- 状态：**P0（含 OD-1–OD-5 推荐默认项）已实现并验证通过**
- 前置文档：
  - [01 竞品深度调研报告](./01-memory-admin-clients-survey.md)
  - [02 桌面 vs 页面中立选型决策报告](./02-form-factor-decision-desktop-vs-web.md)
  - [03 信息架构与核心页面线框](./03-information-architecture-and-wireframes.md)
  - [04 后端 API 缺口、安全权限与路线图](./04-backend-api-security-and-roadmap.md)

> **用户确认记录**：用户在审阅 01–04 方案及 `OD-1`–`OD-5` 推荐默认项后回复「确认」，据此执行了完整 P0 范围开发。本文记录实际交付内容、精确验证数字、浏览器端到端实操结果及测试期间发现并修复的真实问题。

---

## 1. 已确认的 OD-1–OD-5 决策执行结果

| 决策项 | 确认内容（推荐默认值） | 实际执行结果 |
| --- | --- | --- |
| OD-1 投递形态 | A：纯静态 Web SPA 内嵌 Rust `/console` 同源伺服；同一份 `dist/` 免费支持 B 独立静态托管（CORS 默认关、显式白名单开）；Tauri 2 留 P2 条件触发，不做 Electron，永不直连 PG 5432 | 已实现：内嵌 `/console` 与同源 API；`cors_allowed_origins` 默认 `[]`（关闭 CORS），启用时强制精确白名单、含 `*` 拒绝启动；前端构建产物与代码不依赖任何特定宿主原生 API |
| OD-2 前端栈 | React + Vite + TS + Tailwind + Radix 自有组件 + TanStack Query，不用 Next.js、不引 Monaco | 已实现：React 18.3 + TypeScript + Vite 5 + Tailwind 3 + Radix Dialog/Tooltip + TanStack Query 5 + Zustand + HashRouter；无 Next.js、无 Monaco |
| OD-3 认证 | Token 登录 + OIDC 授权码 PKCE 登录同批交付，不自建用户库 | 已实现：Token 内存/可选 sessionStorage 登录 + OIDC PKCE（S256）纯前端登录与 `/console/auth/callback` 回调路由，无新增用户表、无后端 Session |
| OD-4 GAP-09 安全加固 | 在 P0 同步实施 `GAP-09` 修正 | 已实施：09a 内部 `resolution` 白名单兜底、09b `accept_edit` 缺/空 `edited_content` 前置拒绝（测试证明冲突状态保持 `open`）、09c `consolidate` 的 `dedupe`/`hierarchy` 立即写副作用收敛为仅 `commit` 模式执行、09d `branch merge` 输出补 `target_branch_id` 并同步 Schema 校验通过；`legal_hold` 核查确认数据库函数本已强保护（`MTX-LEGAL-HOLD`） |
| OD-5 P0 范围 | 完整 P0（含 ContextPack 双对比帧 diff），P05 图谱/P06 挂载模拟器/P07 审批台/P09 迁移向导放 P1 | 已实现：P0 全部页面含双对比帧 diff 与三模式切换；严格未提前膨胀 P1 的重型画布/迁移向导（仅顺带提供了已建后端的只读提案列表与任务队列/上下文块管理视图，保证左树与三种工作模式每个入口都有真实可用页面而非空壳） |

---

## 2. 代码与工程结构变更清单

### 2.1 变更纪律

- **`Cargo.toml` 与 `Cargo.lock` 零改动**：没有新增任何 Rust crate 依赖（内嵌静态资源用 `build.rs` + 标准库 `include_bytes!` 生成静态表，gzip 预压缩用 Node 内置 `zlib`，CORS 用工作区已有的 `tower-http` 已开启的 `cors` feature）。完全兼容 `cargo build --locked`、`--offline` 构建与项目 `cargo-deny` 配置。
- **无 SQL 编辑器、无 SQL 执行端点、无裸表写接口**：所有新增后端业务接口均为只读领域查询，全部走 `run_in_tenant_tx`（RLS 业务池 `memtrace_app` + `app.authz_ticket` 票据）并叠加 `auth.require_scope` 与 `ensure_space_access`。零新增使用 `admin_pool` 查业务明细的接口（仅 `/v1/spaces` 保留了原有"先 `get_allowed_space_ids` 过滤再查元数据"模式，改为单条 `ANY($2)` 查询消除 N+1 并去掉 `to_jsonb(s.*)` 改为显式列投影）。
- **MCP 12 个模型工具不变**：`tools/list` 仍精确为 12 个 `memtrace_*` 工具（现有硬编码断言 `len == 12` 与 ADR-004 测试全部通过）。未给现有工具添加 `ui.resourceUri`（MCP Apps 留 P2）。
- **未执行 git commit**：所有变更留在工作区（无远程推送）。

### 2.2 新增文件

| 路径 | 作用 |
| --- | --- |
| `crates/memtrace-server/build.rs` | 扫描 `web/console/dist` 与预压缩 `.gz` 生成 `OUT_DIR/console_assets.rs`（含 `CONSOLE_BUNDLE_PRESENT` 标志）；未构建 `dist` 时回退编译说明页以保证纯 Rust `cargo test` 可离线编译；带 `rerun-if-changed` 追踪 |
| `crates/memtrace-server/src/console_ui.rs` | `/console` → 302 `/console/`；`/console/` 与 `/console/{*path}` 静态伺服；`index.html` 资源路径改写为 `/console/assets/` 绝对路径；严格 SPA fallback（非文件路径回 `index.html`，缺失的哈希静态资源返回 404 不返回 HTML）；预压缩 gzip 直接返回；严格 CSP / `nosniff` / `frame-ancestors 'none'` / 缓存头 |
| `crates/memtrace-server/src/console_api.rs` | 控制台受保护接口路由、`/v1/console/meta`、公开 `/v1/console/public-config`、外层 `CorsLayer` 构造 |
| `crates/memtrace-store/src/console.rs` | 只读查询模块：全部分页列表/详情/汇总方法（三段式鉴权 + RLS 业务事务 + base64url 游标分页，limit 上限 200，动态 `position()` 子串过滤防通配符注入，PG 参数全部 `$n` 绑定） |
| `crates/memtrace-server/tests/console_p0.rs` | 6 项真实 PG 集成测试（下文详列） |
| `web/console/`（`package.json` + `package-lock.json`、`vite.config.ts`、`tsconfig.json`、Tailwind/PostCSS 配置、`scripts/precompress.mjs`、`index.html`、`README.md`、`src/**`） | 完整 React + Vite + TS 控制台前端工程与 28 项 Vitest 单元测试 |

### 2.3 修改的已有文件（合计 +222 / -29 行）

| 文件 | 变更要点 |
| --- | --- |
| `crates/memtrace-server/src/config.rs` | 新增 `ConsoleConfig`（`enabled`、`static_dir`、`cors_allowed_origins`、`oidc_public_client_id`、`oidc_scopes`）与 TOML/环境变量支持、`validate_console()` 通配符拒绝校验 |
| `crates/memtrace-server/src/app.rs` | `build_runtime_with_store` 启动时执行 `cfg.validate_console()?` |
| `crates/memtrace-server/src/http.rs` | 挂载控制台静态路由与 API 路由；`CorsLayer` 挂在最外层（预检 `OPTIONS` 先于 `auth_middleware` 短路）；`rest_list_spaces` 改显式列投影与单条 `ANY` 查询；辅助函数 `pub(crate)` 可见性 |
| `crates/memtrace-store/src/console.rs` 的注册 | `crates/memtrace-store/src/lib.rs` 注册 `pub mod console;` |
| `crates/memtrace-store/src/ops.rs` | GAP-04 字段补齐与 `rollback_impact` 补 `LIMIT $4`；GAP-09a 内部白名单、09b `accept_edit` 前置非空校验、09c `dedupe`/`hierarchy` 仅 `commit_now` 写 |
| `crates/memtrace-store/src/branch.rs` | `merge` 各返回分支补充 `"target_branch_id": target_branch` |
| `crates/memtrace-store/src/recall.rs` | `retrieval_traces` 的 `trace.items` 每项补充 `uri`/`item_kind`/`section`（被排除项也补充 `channels` 排名），顶层补 `used_tokens`/`budget_tokens`，使 P04 能将 trace 与条目精确关联并显示排除项的通道排名 |
| `spec/jsonschema/mcp-tools.schema.json` | `contextInput` 新增**可选**属性 `channels`、`top_k`、`include_disputed`（向后兼容，透传给 `recall_candidates` 已有的过滤实现，让 ContextPack 原生支持通道消融）；`branchOutput` 属性新增可选 `target_branch_id`（保持 `additionalProperties:false` 通过输出校验） |
| `Dockerfile` | 新增 Node 24 `ui-builder` 多阶段构建（`npm ci` + `npm run build`），将 `/ui/dist` 复制到 Rust builder 的 `./web/console/dist` 后执行 `cargo build` |
| `.github/workflows/ci.yml` | `rust-checks` 在跑 `cargo build/test` 前插入 Node 20 setup 与前端 `npm ci`、`typecheck`、`npm test`、`npm run build` 步骤（保证 CI 内嵌真实 UI 且 Vitest 纳入 CI 门禁）；保持 LF 行尾 |
| `.dockerignore` / `.gitignore` / `deploy/systemd/config.toml.example` | 忽略 `**/node_modules` 与 `web/console/dist`；示例 TOML 增加注释的 `[console]` 配置段 |

### 2.4 本次控制台新增的只读 HTTP 接口（全部受 `auth_middleware` 保护、走 RLS 业务池）

| 接口 | 所需权限 | 说明 |
| --- | --- | --- |
| `GET /v1/console/meta` | 有效 Token | 返回版本、`api_contract_version`、UI `bundle_present`、当前 `principal_id`/`agent_id`/`tenant_id`/`token_scopes`/`persona_transfer_authorized`、能力开关（`transfer_enabled` 等）与限制 |
| `GET /v1/console/public-config`（公开） | 无（不返回秘密） | `console_enabled`、`token_login_enabled`、可选公开 `oidc`（`issuer`/`client_id`/`scopes`） |
| `GET /v1/spaces/{space_id}/episodes` | `memory:read` + 空间 Read | 游标分页（`occurred_from DESC, episode_id DESC`），支持 `q`/`session_id`/`actor_id`/`experiencer_id`/`source_kind`/`trust_tier`/`sensitivity`/`modality`/`include_erased`；只回 `preview_text`（≤120 字符），已擦除行 `preview_text=null` |
| `GET /v1/spaces/{space_id}/episodes/{episode_id}` | 同上 | 完整详情（含 `content`、`legal_hold`、`erased_at` 墓碑态）与反向 `evidence_links` 引用摘要 |
| `GET /v1/spaces/{space_id}/assertions` | 同上 | 基于 `branch_state_map` 的分支有效状态 `effective_state`（非 `initial_status`），联表实体名称与 `supports`/`contradicts` 证据计数；支持 `branch_id`/`state`（CSV）/`subject_entity_id`/`predicate_id`/`q`/`modality`/`polarity` 过滤与游标分页 |
| `GET /v1/spaces/{space_id}/assertions/{assertion_id}` | 同上 | 入参可传 `assertion_id` 或 `revision_id`（自动解析所属 `assertion_id`）；一次返回当前 `effective_state`/`current_revision_id`、全部 `revisions`（含 `object_value`/`object_entity_id`/`epistemic_origin`/`scope`）、`revision_links` 关系 `links` 与所属 `conflict_memberships` |
| `GET /v1/spaces/{space_id}/procedures` 与 `/{procedure_id}` | 同上 | 程序分页列表（联最新/当前版本，按 `name` 游标排序）与详情（含完整 `rule`/`workflow`/`skill_manifest`/`stats`/派生来源/版本列表/关联 `pending` 提案）；详情支持传 `procedure_id` 或 `procedure_version_id` |
| `GET /v1/spaces/{space_id}/branches` | 同上 | 分支列表（含 `head_local_seq`/`head_commit_id`/`status`）与 `tags` 列表、`default_branch_id` |
| `GET /v1/spaces/{space_id}/summary` | 同上 | 精确汇总 `open_conflicts`、`pending_proposals`、`jobs_by_status`（7 状态全键）、`my_active_mounts`（RLS 下当前用户挂载）与 `latest_commit`（含 `author_principal_id`） |
| `GET /v1/spaces/{space_id}/proposals` 与 `/{proposal_id}`（GAP-03 提前交付） | 同上 | 补齐 `memtrace_conflict(list)` 不返回 `proposals` 的关键缺口！可按 `status`/`kind` 过滤查看 `activate_rule`/`promote_procedure`/`branch_merge` 等提案详情 |
| `GET /v1/spaces/{space_id}/conflict-sets` 与 `/{conflict_id}`（GAP-03 成员部分提前交付） | 同上 | 冲突集列表与含 `conflict_members` 成员明细的详情（按 `stance` 业务顺序排列而非字典序） |
| `GET /v1/spaces/{space_id}/jobs`（GAP-02 基础部分提前交付） | 同上 | 按 `status`（支持 CSV 过滤）与 `kind` 过滤、游标分页，并返回全量 `counts_by_status` 计数卡 |

**留待 P1/P2 的缺口接口**（按原路线图未提前膨胀）：
- P1：`GAP-02` 跨空间管理聚合与部分 HNSW 索引观测、`GAP-05` 双时态图谱子图、`GAP-06` 空间 grants 只读列表、`GAP-07` 浏览器 `.mtrace` 流式上传与内部 `internal://` 引用，以及 P07 审批台 approve/reject 按钮交互、P06 挂载管理完整台、P09 迁移向导页。
- P2：`GAP-10` `audit_log` 只读管理与哈希链校验接口、SSE 实时事件、Tauri 2 桌面壳、MCP Apps 卡片。

### 2.5 前端页面与交互实现摘要

- **壳与导航**：顶栏环境色条（LOCAL / STAGING / PRODUCTION 按主机名识别）、三种工作模式切换（调试默认 → 调试首页；治理 → 预置 `contested,disputed` 过滤的语义断言视图；运维 → 任务队列 Jobs 视图，三个模式都有真实可用页面）、明/暗/自动主题切换、快速空间切换下拉、当前身份与 Scope 徽章弹窗（逐条列出 7 种 Scope 授予情况与中文解释）、`allowedViews` / `chrome` 宿主裁剪（深链重写与空列表 fail-closed）。
- **左树**：空间按 `space_kind` 六类分组（支持关键词过滤空间/属主/类型），展开当前空间显示对象入口，`审批提案` 与 `任务队列` 角标显示真实 `pending_proposals` 与 `dead_letter` 计数；支持「新建空间」（走 `POST /v1/spaces` 接受 201）。
- **登录**：Token 登录（密码遮罩+眼睛切换、内存默认或 `sessionStorage` 可选保持）+ OIDC PKCE 按钮（公开 `public-config` 开启时显示）+ 401 自动回到登录页并保留当前 hash 深链与 URL 草稿参数、重新登录后自动回到原深链页面。真实浏览器实测：未勾选 `sessionStorage` 时刷新页面回到登录页且 URL 深链不变，重新输入 Token 后自动恢复原抽屉与选中修订。
- **P01 调试首页**：空间元信息与 epoch 只读展示、快速记忆探针（调 `memtrace_context`，结果摘要 + 预算条 + 跳转实验室深链）、4 个真实汇总卡、最近提交动态（含 `author_principal_id`）、需要关注面板、写入测试情景弹窗（`memtrace_remember`）。
- **P02 三类对象网格**：情景 / 语义断言 / 程序三套专属列、筛选器、状态快选 Tab（语义断言 `state` 同步 URL searchParams）、游标分页上一页/下一页栈、TanStack Query `AbortSignal` 竞态取消、`placeholderData: keepPreviousData`、已擦除墓碑行与程序非 `active` 不注入提示、分支视图选择器。
- **P03 详情与溯源抽屉**：URL 深链参数驱动（`item`/`itemKind`/`itemSpace`/`rev`），支持抽屉内关联跳转与 Esc 关闭并自动清理 URL 参数。
  - 溯源证据 `provenance` 关联完整 Episode 原文按 UTF-8 字节偏移高亮（`QuoteHighlight` 纯 React 节点三段转义渲染，绝无 `dangerouslySetInnerHTML`）；`inline_json` 源、`quote` 缺失、已擦除源均有明确降级提示；无证据链接的修订如实显示"暂无该修订的直接证据链接记录"。
  - 修订链列表与两版值行级 diff（`-` 红删除线 / `+` 绿新增），清晰区分分支 `effective_state` 与修订 `initial_status`。
  - References 面板（`revision_links` 7 类关系与所属 `conflict_memberships`）与原始 JSON 视图。
  - 领域动作（按 `target_kind` 精确区分）：断言 `correct`/`invalidate`/`restore`（`correct` 的乐观锁 `expected_revision_id` 锁定**当前分支最新修订**，历史修订仅作为值模板预填），程序 `invalidate`→`deprecated` 与 `restore`→`active`（额外 `memory:policy` 提示），Episode 仅提供物理擦除 `erase`（L3 强确认，要求输入 ID 后 6 位，`legal_hold` 时禁用）。所有写按钮在抽屉外层即按 `token_scopes` 和空间 `effective_scopes` 双重置灰并附缺失 Scope tooltip；成功后自动切到新 `revision_id` 并刷新全部相关查询。
- **P04 ContextPack 实验室（王牌页）**：
  - 左栏三栏参数：`ContextPack` / `纯 Recall` 切换、Query、`channels` 四通道勾选与 `full`/`bm25_only`/`vector_only`/`hybrid`/`time_only` 预设、三类主要 `memory_types`（含扩展类型折叠）、`token_budget` 滑块与数字框、`top_k` 候选池大小、`include_disputed` 开关、挂载视角（`mount_id` 下拉来自真实 `memtrace_mount(list)` 或手填 `mprof_`，选挂载模式未填 ID 时禁止运行且绝不悄悄退回本空间假结果）、高级折叠双时态 `as_of`（`valid_at`/`known_at` 本地转 UTC RFC3339）与 `tool_manifest`（仅 ContextPack 模式发送）。
  - 中栏：预算仪表（`used_tokens`/`budget_tokens`、百分比、`partial` 黄色警示横幅、`warnings` 原样列出、`causal_token`、耗时）、`结构化 sections`（分组显示 `core_blocks`/`procedures`/`profile_pages`/`facts`/`episodes` 与 `uri` 关联自 trace 的 `channel_ranks`）/ 注入文本 `text` 原样转义 `<pre>` 视图 / 原始 `JSON` 视图；纯 Recall 模式展示带 `channel_ranks` 的 ranked `results` 并如实说明不写 `retrieval_traces`。
  - 右栏：`why_recalled` trace（按 `pack_id` 查询，空结果自动延迟重试与手动「重试拉取 trace」按钮）、纳入/排除数量与 `exclude_reason` 动态分组计数（如 `over_budget: 3`）、排除项列表（含被排除项的 `channels` 通道排名）与全部 trace 列表，底部选中项详情与「查看溯源与原文详情」跳转（支持被排除项通过 `uri` 解析跳转）。
  - 对比帧：最多保留最近 12 帧在内存 store（按空间隔离），`并排对比两帧` 弹窗可任选左右帧并排展示参数/预算对比、`左 → 右` 方向明确的条目数变化、新增/消失/共同分数变化三类 Tab 列表；任一帧请求失败时明确拒绝计算增删差异（防止把失败误读成"全被删光"）。
  - URL 参数实时镜像（保留抽屉参数互不干扰），`⌘/Ctrl+Enter` 全局快捷键运行且带 IME 中文输入保护。
- **次级真实功能页**：上下文块（新建/编辑带 `expected_version` 乐观锁与 L1 确认）、任务队列 Jobs（7 状态计数卡点击过滤、`POST /v1/worker/run` 手动处理确认）、提案只读列表与详情（补齐了 `proposals` 可视化入口，可一键跳转关联程序详情）。

---

## 3. 自动化验证结果（全部真实执行通过）

执行环境：隔离 Docker 网络 `memtrace-console-test-net` 内独立的 `memtrace/pg:17` 与 `memtrace/pg:18`（源码编译 `pgvector` + `pg_textsearch` 扩展并预加载 `pg_textsearch`）、`ghcr.io/project-zot/zot:v2.1.23` OCI 测试仓库（均不发布宿主机端口、测试后已清理）以及本地 Rust 1.100.1 构建容器（Linux 命名卷加速）。

| 门禁 / 测试 | 命令 | 实测结果 |
| --- | --- | --- |
| Rust 全量编译（含测试目标） | `cargo test --workspace --no-run --locked` | **通过（RC=0）**，零编译警告 |
| **Rust 全量测试套件**（真实 PG17/PG18 + Zot） | `cargo test --workspace --no-fail-fast --locked -- --test-threads=4` | **65 passed / 0 failed（RC=0）**（原有 58 项全过，含之前单独跑因未起 zot 而失败的 OCI 迁移推送测试在起 zot 后通过；新增 `console_p0.rs` 6 项全部通过） |
| **Clippy 严格门禁** | `cargo clippy --workspace --all-targets --locked -- -D warnings` | **0 warnings / 0 errors（RC=0）** |
| 前端 TypeScript 严格检查 | `cd web/console && npm run typecheck`（`tsc --noEmit`） | **0 errors** |
| 前端 Vitest 单元测试 | `cd web/console && npm test` | **4 个测试文件 28 passed / 0 failed**（覆盖错误信封解析含 409 内 `POLICY_*` 识别、`compactObject` 保留 `false`/`0` 只删 `undefined`、权限映射、UTF-8 字节偏移 quote 高亮、LCS 行 diff 与对比帧分组、IME 229/isComposing 检测、PKCE base64url 向量、XSS 转义静态渲染断言、`parseMemoryUri`、`buildToolInput` 字段白名单与挂载缺失报错、trace 汇总与 `uri` 排名关联、`allowedViews` fail-closed 与重写） |
| 前端生产构建与包体预算 | `cd web/console && npm run build` | 单 JS 产物 raw 469.8 KiB / **gzip 146.7 KiB**（预算 ≤350 KiB），CSS **gzip 6.3 KiB**，总 `dist` **0.49 MiB**（预算 ≤5 MiB），预压缩 `.gz` 生成成功 |
| 部署静态/语法校验 | `python scripts/validate-deployments.py` | **`ALL DEPLOYMENT VALIDATIONS PASSED`**（含 CI YAML 与 LF、示例 TOML、Compose 配置校验） |

### 3.1 新增 Rust 集成测试（`console_p0.rs` 6 项）覆盖内容

1. `console_static_serving_fallback_gzip_and_meta`：`/console` → 302 `/console/`（`redirect::Policy::none` 单独验证 Location）；`/console/` 与 `/console/auth/callback?code=...` 与多级 SPA 深链返回 200 HTML 且 `src="/console/assets/..."` 为绝对路径；缺失的 `/console/assets/*.js` 返回 404；路径穿越 `%2e%2e` 非 200；带 `Accept-Encoding: gzip` 请求哈希 JS 返回 `Content-Encoding: gzip` 且首两字节为 gzip magic `1f 8b`；CSP/`nosniff`/`X-Frame-Options` 头齐全；无 token 访问 `/v1/console/meta` 401，公开 `public-config` 200；携带有效 token 的 `meta` 字段正确且 `bundle_present=true`；`console.enabled=false` 时不提供页面（无 token 401、带 token 走既有鉴权 fallback 404）。
2. `console_cors_preflight_outer_of_auth_and_whitelist`：`cors_allowed_origins` 含 `*` 时 `validate_console()` 报错拒绝；默认配置不返回 CORS 允许头；配置精确白名单后**不带 Authorization 的 `OPTIONS` 预检返回 200** 且 `access-control-allow-origin` 精确等于白名单 Origin（验证 CORS 位于鉴权外层）；未声明 Origin 不返回放行头。
3. `console_space_acl_and_cross_tenant_isolation`：仅被授予 `space_b` 权限的 `usr:bob` API Key 访问 `space_a` 的 8 个新增子资源接口全部返回 **403**（即使同租户业务 RLS 只看 `tenant_id`，空间级 `ensure_space_access` 仍严格阻断）；owner 的 `q` 关键词过滤精确命中；跨 `tenant_id` 的 `AuthContext` 直调引擎查询被拒绝。
4. `console_gap01_lists_pagination_details_tombstones_and_summary`：游标分页无重复、`preview_text`、Episode 完整详情、`lives_in_city` 断言 `correct` 后 `revisions` 同时含新旧 `object_value`（杭州/上海）、规则写入生成 `candidate` 程序与 `activate_rule` 提案且 `/proposals` 列表与单条详情可查、`legal_hold` 情景擦除报 `MTX-LEGAL-HOLD`、正常擦除后 `erased_at` 非空 `content=null` 且 `include_erased=false` 隐藏、分支列表、summary 含 7 状态任务计数与 `author_principal_id`、jobs 列表含 `counts_by_status`。
5. `console_gap04_and_gap09_safety_hardening`：`inspect` 返回 `records` 信封且补齐 `author_principal_id`/`parent_commit_id`/`epistemic_origin`/`object_value`；`memtrace_context` 传 `channels:["bm25"]` 与 `["dense"]` 消融正常返回有效 ContextPack；trace items 含 `uri`；`accept_edit` 不传或传空白 `edited_content` 返回错误且数据库 `conflict_sets.status` **保持 `open`**；乱写 `resolution` 字符串被 Schema 枚举拒绝；合法 `accept_edit` 正常 resolved；`consolidate(propose)` 返回 `mode_commit=false` 且 `dedupe_links=0`、`dirty_summaries_recomputed=0`；`branch merge(dry_run)` 返回 `target_branch_id` 并通过 `branchOutput` 严格 Schema 输出校验。
6. `console_gap01_outputs_pass_engine_schema_and_unexpected_shapes`：跨空间提案详情隔离（通过 `space_b` 查 `space_a` 的 `proposal_id` 返回 `MTX-NOT-FOUND`）。

---

## 4. 浏览器端到端实操验收记录（真实内嵌二进制 + 隔离 PG，非 mock）

使用内置桌面浏览器在后台标签打开真实编译并运行中的 `memtrace serve`（`http://127.0.0.1:18765/console`，数据库为专用隔离 PG 18 容器）执行人工等价点击、输入、键盘 Esc 操作，逐项核对渲染 DOM 与后端实际落库状态。测试完成后该标签页已关闭、隔离容器已全部删除。

### 4.1 实操通过的用例与观察到的真实结果

| 场景 | 实际操作 | 浏览器观察结果 | 结论 |
| --- | --- | --- | --- |
| 静态内嵌加载与登录 | 打开 `http://127.0.0.1:18765/console` → 302 跳 `/console/`，在密码框填入测试 Token 点「验证 Token 并进入控制台」 | 页面标题 `MemTrace Console · 记忆库控制台`，登录页渲染完整；登录后顶栏显示 `local:owner [7 scopes]`，左树显示真实空间与 `审批提案（只读） 1` 角标 | 内嵌 HTML/JS/CSS 由 Rust 二进制同源伺服成功；Token 内存登录链路通 |
| P01 调试首页 | 查看首页各区块 | 显示 `待审批提案 pending = 1`（真实规则提案）、`排队/运行中任务 = 4`、最近提交 `#10 propose rule candidate` 带 `local:owner` 作者名与提交时间、ScopeBanner 有效权限 | `summary` 聚合与 GAP-04 `history` 补字段生效 |
| P02 断言网格 | 点左树「语义断言 Assertions」 | 路由进入 `#/spaces/<uuid>/assertions`；表格列出 `MemTrace控制台 release_rate 0.3` 与 `张三 lives_in_city 上海`（`生效 (active)`、`corrected`），底栏 `第 1 页 · 本页 2 条 已到最后一页` | 非 SQL 领域网格与分支有效状态正确 |
| P03 溯源高亮与修订 diff | 点击 `lives_in_city` 行打开抽屉 → 修订链 Tab → 选中 `杭州` 修订 → 回溯源 Tab | URL 自动追加 `item`/`itemKind`/`itemSpace`/`rev` 参数；无证据的新修订如实显示空态说明；选中旧修订后显示 `支持证据 (supports)`、原文 `张三在 2026 年 5 月自述目前住在杭州西湖区`（`<mark>` 高亮）与 `字节偏移 [0..57) · quote_sha256: sha256:c20fbf…`；修订 diff 显示 `- 杭州` 与 `+ 上海` | UTF-8 字节切片 `<mark>` 高亮、quote 哈希与 LCS 值 diff 真实工作 |
| `correct` 端到端写闭环 | 在当前分支最新修订上点「发起纠正」→ 将新值填为 `北京`、填写原因 → 下一步 → 确认弹窗核对 JSON 参数与 `memory:write ✓` → 确认执行 | 弹窗展示精确参数 JSON 与不可变说明；执行后页面 Toast `修正已生效（status=applied，commit …）`，后台网格行自动刷新为 `张三 lives_in_city 北京`、修订链计数变为 `(3)`；同时通过独立 HTTP GET 核实 PostgreSQL 实际 `current=北京`、`revisions` 为 `['北京','上海','杭州']` 三条（历史未变） | 从浏览器表单到不可变修订落库的全链路闭环成功 |
| 乐观锁安全保护（测试顺带实测） | 曾故意以历史旧修订（`杭州`）的 ID 作为乐观锁基线提交 `correct` | 后端返回 HTTP 409 `MTX-VERSION-CONFLICT`、弹窗保留并显示错误、数据库值保持未变 | 引擎乐观锁原子拒绝有效，无半截写入；据此优化了前端乐观锁基线语义（见 4.2 第 2 条） |
| 刷新 Token 安全与深链恢复 | 未勾选 sessionStorage 保持登录时刷新页面 → 重新输入 Token 登录 | 刷新后回到登录页（内存 token 按设计清除）且浏览器 URL hash 深链完整保留；重新登录后自动回到断言详情抽屉与原 `rev` 选中项 | Token 安全存储策略与深链恢复体验符合设计 |
| P04 ContextPack 探针与预算 trace | 输入长查询、将 `token_budget` 设为 `260` 后运行探针 | 生成 `F1` 帧（`used 241/260`、`partial=true` 警示横幅）；中栏分区列出 6 个条目（`<facts>` 2 + `<episodes>` 4）且每条显示从 trace 关联的通道排名（如 `bm25#1 dense#1`）；右栏显示 `trace 统计（共 9 条候选）`、`纳入 6 排除 3 over_budget: 3`，3 个排除项各带通道排名（`bm25#3`/`bm25#5`/`bm25#7`） | ContextPack 通道/预算参数透传、`why_recalled` trace 与 `uri` 关联高亮全部实测有效 |
| P04 双对比帧 Diff | 将预算改回 `2000` 再运行生成 `F2`（`used 309/2000`、`partial=false`、纳入 9 排除 0）→ 点「并排对比两帧」 | 弹窗显示左帧 `token_budget=260 partial=true` 与右帧 `token_budget=2000 partial=false` 参数对照、`条目数变化 6 → 9`、`新增（仅右帧有）+3`、`消失 -0`，下方列出恰好就是那 3 条被 `over_budget` 排除的记忆原文 | 双运行帧保留与方向明确的 Diff 体验符合设计目标 |
| 存储型 XSS 防护 | 播种含 `<img src=x onerror=window.__mtXssFired=1>` 和 `<script>...</script>` 的记忆并在 ContextPack 中召回展示，查询文档 DOM 中 `role=img` 元素 | DOM 文本快照中原样可见 `<img src=x ...>` 字符串（作为纯文本），而文档元素快照中 `role=img` 元素数为 **0** | XSS payload 被 React 转义为纯文本，未生成 HTML 元素（另有 Vitest `renderToStaticMarkup` 断言 `<img>`/`<script>` 字符串被转义） |
| 只读 Token 权限双重门控 | 退出后使用仅 `memory:read` 的 Bob Token 登录 → 打开断言详情 | 顶栏 `usr:bob [1 scopes]`、ScopeBanner `有效权限: read`；抽屉外层「发起纠正 correct」按钮**直接处于 `disabled` 置灰态**，悬停 `title` 为 `Token 缺少 Scope: memory:write；空间有效权限缺少: memory:write（服务端同样会拒绝）` | R5（按钮置灰+缺失 Scope 提示）与后端强制权限完全一致 |

### 4.2 测试过程中发现并当场修复的真实问题（诚实记录）

1. **相对 `base: './'` 在裸 `/console` 路径下的资源解析陷阱**：
   - 现象：首次浏览器打开 `/console` 后 HTML 加载成功（标题正确），但 `<div id="root">` 为空、`elements` 为 0（白屏）。`curl` 证实 Vite 产物引用 `./assets/index-*.js` 在 URL `/console`（无尾斜杠）下被浏览器解析到了根 `/assets/...`（404）。
   - 修复：后端将裸 `/console` 302 重定向到 `/console/`；同时在伺服 `index.html` 时把 `src="./` / `href="./` 改写为 `/console/` 绝对路径（保证 `/console/auth/callback` 多级回调路径也正确），而 `dist/` 原文件保持不动（不影响 B 独立子路径静态托管）。修复中曾短暂把 `/console/` 也绑到跳转函数导致自跳循环，随即拆分 `console_redirect` 与 `console_root` 两个独立 handler 修复，并在 Rust 测试中补了 302 Location 与回调页绝对资源路径断言永久防回归。
2. **`correct` 乐观锁基线与历史修订选择的关系**：
   - 现象：在详情抽屉中选中历史旧修订后点「纠正」，旧代码把选中历史修订 ID 作为 `expected_revision_id` 传入，触发引擎正确的 409 乐观锁拒绝。
   - 修复：`correct` 的 `item_id` 与 `expected_revision_id` 统一使用分支当前最新修订（`detail.current_revision_id`），历史选中修订的值仅作为表单预填模板；补充了 409 友好解释文案；写成功后自动把抽屉选中 `activeRevId` 更新为新返回的 `revision_id`。
3. **写按钮门控层级从弹窗内提前到抽屉外层**：
   - 现象：初版外层写按钮可点开弹窗，在弹窗内禁用提交按钮；虽然安全上零越权，但与方案 R5"外层置灰并 tooltip 说明"有细节差距。
   - 修复：抽出 `AssertionActionFooter` 统一按 `token_scopes` 与空间 `effective_scopes` 计算，外层按钮直接 `disabled` 并设置具体缺失 Scope 的 `title` 提示，已在最终二进制上浏览器实测确认 `state=disabled`。
4. **axum 中间件 fallback 继承行为认知确认**：
   - `Router::layer(auth_middleware)` 包装的 fallback 在 `merge` 时会使未匹配路径先经过鉴权（无 token 401，带 token 404）。现有行为未改动，`console.enabled=false` 时据此断言 `/console` 不返回 HTML（401/404）。

---

## 5. 如何本地运行验证（开发者速查）

1. 正常开发启动（PG 就绪后）：
   - 先构建前端（只需一次或前端改动后）：`cd web/console && npm ci && npm run build`；
   - 再构建并启动服务端：`cargo build -p memtrace-server && ./target/debug/memtrace migrate && ./target/debug/memtrace serve`（配置 `MEMTRACE_BEARER_TOKEN`）；
   - 浏览器打开 `http://127.0.0.1:8765/console`，粘贴 Token 进入调试首页。
2. 前端热更新开发：`cd web/console && npm run dev`（默认代理到 `http://127.0.0.1:8765`，可通过 `MEMTRACE_DEV_API` 环境变量指定后端地址）。
3. 完整 Docker 镜像构建（已自动内嵌 UI）：`docker build -f Dockerfile -t memtrace/server:0.1.0 .`。

---

## 6. 建议的下一步（P1 范围，待你指示后再启动）

P0 已经把 Agent 开发者最核心的"查记忆 → 溯源 quote → 看修订历史与 diff → 合规纠正 → ContextPack 通道/预算/排除原因调试与多策略帧对比"闭环完整跑通。P1 可在现有壳、组件库和接口模式上直接增量扩展，无需返工：

1. **P06 挂载管理与 B 视角模拟器完整版**：5 模式 MountProfile 创建向导、A/B 双栏真实 Token 视角对比（`live_ro` vs `snapshot`）、`mcp_config` 与宿主身份锚定提示导出、挂载撤销与空间 `grants` 授权管理（后端补 `GAP-06` 只读授权列表）。预计前端 7–9 人日 + 后端 2–3 人日。
2. **P07 冲突与提案审批台完整交互**：冲突成员 `stance` 值/证据并排对比与防呆 `resolve` 裁决、提案队列的 `approve`/`reject`（`memory:policy` + L2 确认）、`check_binding` 绑定预检面板、`consolidate` 三档面板（后端接口已在 P0 备好，主要是前端 UI 与少量确认交互）。预计前端 7–10 人日。
3. **P08 分支 Git 式工作台**：分支列表/时间线增强、`branch diff` 可视化、`merge` dry-run → 乐观锁执行/冲突提案跳转、`fork`/`tag`/`revert`/`rebase` L3 确认（引擎接口全部已就绪，主要是前端工作台）。预计前端 5–7 人日。
4. **P05 双时态图谱画布**：后端补 `GAP-05` 双时态子图查询接口（RLS + 硬节点/边上限），前端接入懒加载 Cytoscape.js 画布、`valid_at`/`known_at` 双滑块防抖与「未在画布上」列表。预计前端 8–11 人日 + 后端 3–4 人日。
5. **P09 `.mtrace` 导入导出向导**：后端补 `GAP-07` 流式上传与内部 `internal://` 引用（消除下载 401 与 SSRF），前端实现带 Bearer Blob 下载与四步导入向导（`dry_run:false` + `import_plan_id` + `plan_hash` 两阶段确认与 `candidate` 技能提示）。预计前端 5–7 人日 + 后端 4–5 人日。
6. **P2 企业管理增强**：`audit_log` 只读审计接口与哈希链校验（`GAP-10`）、SSE 实时事件（`fetch`+`ReadableStream` 带 Bearer 解析）、按需触发 Tauri 2 桌面壳与 MCP Apps 溯源卡片。

本次所有变更（代码、测试、Dockerfile/CI 接入、文档）均保留在工作区，**未执行 git commit**。
