# 03 信息架构与核心页面线框（面向 Agent 开发者调试）

- 日期：2026-12-26
- 状态：设计交付稿（供评审；仅含信息架构、ASCII 线框与接口映射，不含前端/后端代码实现）
- 前置阅读：
  - [01 竞品深度调研报告](./01-memory-admin-clients-survey.md)
  - [02 桌面 vs 页面中立选型决策报告](./02-form-factor-decision-desktop-vs-web.md)
- 配套文档：[04 后端 API 缺口、安全权限与路线图](./04-backend-api-security-and-roadmap.md)（本文引用的 `GAP-01`–`GAP-10` 接口缺口编号均在该文档中给出精确契约）

> **线框排版说明**：所有 ASCII 线框放在 ` ```text ` 代码块中。考虑到中文在等宽字体下占 2 个字符宽，外框统一采用**左边框 + 顶/底横线、右侧开放**的画法，避免中文字符宽度导致右边框错位。`[按钮]` 表示可点击按钮，`{ }` 或 `< >` 表示输入/选择控件，`*` 表示必填，`★` 表示 MVP 核心入口。

---

## 1. 设计目标与六条界面铁律

### 1.1 用户角色优先级（已确认）

1. **第一优先：Agent 开发者调试联调**。核心问题：
   - 某个 Agent / 空间现在到底记了什么？
   - 为什么这句话召回了 A 而不是 B？为什么关键事实没进 ContextPack（预算不够？通道没开？状态被争议/取代？权限不够？）
   - 把 A 的记忆挂给 B 后，B 视角看到的是哪一版？会不会把 A 的经历当成自己亲历？
   - 这条事实什么时候从 15% 变成 30% 的？谁改的、凭什么证据改的？两个分支差在哪？
2. **第二优先：记忆治理员 / 领域负责人**。处理冲突集与审批提案、晋升或退役程序技能、审核跨 Agent 挂载授权与导入包。
3. **第三优先：平台运维 / 安全审计员**。看后台固化任务积压、部分向量索引（部分 HNSW）状态、路由与 epoch 信息、只读审计日志。

### 1.2 六条界面铁律（每条均有竞品实证支撑）

| 编号 | 铁律 | 具体执行标准 | 证据来源（文档 01 章节） |
| --- | --- | --- | --- |
| R1 | **Read-mostly，绝不原地改行** | 全站**无 SQL 输入框**、无表格双击单元格直接改值。所有写操作都是语义明确的领域动作（`correct` / `invalidate` / `supersede` / `erase` / `restore` / `conflict resolve` / `approve` / `branch merge`），按钮旁标明所需 Scope | MemOS "Stay out of the algorithm's way"；ADR-002 不可变修订 |
| R2 | **写必确认，且确认框讲清"引擎实际会做什么"** | 确认框不用含糊的"确定要修改吗？"，而是写明：**将新建哪类记录、旧记录状态/有效期如何变化、需要哪个权限、是否可逆、预估影响几条数据**。对源码中无 `dry_run` 或有隐藏副作用的操作按真实行为提示（见 §7 危险操作清单） | MemOS 强制确认步骤；Attu 列精确参数待批准 |
| R3 | **作用域横幅常驻 + 现场可深链复现** | 只要进入某个空间/分支/断言/对比会话，内容区顶部固定显示 **Scope Banner**（空间名/ID、分支、时间切片 `as_of`、当前身份 principal）；一键复制深链即可让同事打开同一屏 | Prisma Studio Scope Banner 与 URL 深链 |
| R4 | **诚实显示截断、权限遮蔽与空数据，绝不假装全量** | 分页列表明确"已加载 X 条（还有下一页 / 已到末尾）"；图谱有界画布外项目单列 "未在画布上" 列表；加载失败/权限不足显示错误横幅，**绝不画成空图谱或 0 条记忆**（避免把"你没权限看"误读成"数据被删光了"） | Zep `episode_uuids_truncated` / "Not on canvas"；Prisma `SchemaDiff` 缺数据不画成全删 |
| R5 | **前端按钮门控只是体验，后端强制才是安全边界** | 顶栏身份徽章实时显示当前 `principal_id` 与 `scopes`；进入空间后调 `inspect(kind="effective_access")` 获取该空间有效 scopes；不满足权限的写按钮**置灰并附 tooltip 说明缺哪个 Scope**，但服务端接口仍必须独立做权限校验（前端可被篡改绕过） | Zep 服务端出口过滤；CloudBeaver 越权修复教训 |
| R6 | **面向高频键盘操作与中文输入细节优化** | 支持 `Cmd/Ctrl+K` 命令面板、`Cmd/Ctrl+Enter` 运行 ContextPack 探针、`j/k` 上下移动列表选中项；**所有监听 Enter 提交的逻辑必须判断 `event.nativeEvent.isComposing !== true`**（防中文输入法选词回车误提交） | CloudBeaver IME 拼音误插入修复记录；DBeaver 快捷键心智 |

---

## 2. 关系型数据库概念 → MemTrace 概念映射

为了让熟悉 DBeaver / Navicat 的用户有亲切感，同时明确不可原地改值，界面文案与概念按下表对应：

| 关系型数据库概念 | MemTrace 对应概念 | 界面呈现位置 | 与传统客户端的关键差异 |
| --- | --- | --- | --- |
| 数据库实例 / 连接（Connection） | 一个 MemTrace 服务接入点（`base_url`，默认 `http://127.0.0.1:8765`）+ 一套登录凭证（Bearer / API Key） | 顶栏环境选择器 + 连接管理弹窗 | 不填 PG 的 5432 账号密码；填的是 MemTrace 的 API 地址和 Token |
| Database / Schema（库 / 模式） | **空间 `Space`**（`space_kind` 六种：`user_profile`、`agent_experience`、`domain_knowledge`、`project_context`、`skill_library`、`shared_brain`） | 左树一级节点（按 `space_kind` 分组，带空间类型标签与状态点） | 空间是权限、分支、向量与治理的隔离边界（RLS + `tenant_id`/`space_id`） |
| 分支 / 工作区（Git branch 类比） | **分支 `Branch`**（`branches` 表，`status` ∈ `active`/`archived`/`merged`，`parent_branch_id`） | 顶栏分支选择器（默认 `spaces.default_branch_id`）+ 左树「分支」节点 | 不是数据库 Schema 分支，而是 COW（写时复制）的断言状态分支（ADR-002） |
| 表（Table） | 空间内的领域对象集合：`Episodes`（情景）、`Assertions`（语义断言）、`Procedures`（程序技能） | 左树空间下的二级对象节点 → 点击进入对应分类网格页 | 不是物理表浏览：「语义断言」展示的是逻辑断言及其分支有效状态，物理层是 `assertion_revisions` + `branch_assertion_events` |
| 行（Row） | 一条 **不可变修订 `assertion_revisions`** / 一条 **`episodes`** / 一个 **`procedure_versions`** | 数据网格中的一行（只读展示） | **没有"UPDATE 这一行"**：更新产生新修订并写新的事件/提交 |
| 视图（View） | **分支视图**、**双时态快照（`as_of.valid_at` / `as_of.known_at`）**、**挂载过滤配置（MountProfile filter）** | 顶栏时间切片开关、挂载管理页 | 视图是时间与权限的切面，不改变底层物理记录 |
| 主键 / 外键 | `episode_id`、`assertion_id` + `revision_id`、`procedure_id` + `procedure_version_id`、`entity_id`；关系由 `evidence_links`（`supports`/`contradicts` + `span_start`/`span_end`）、`revision_links`（`SUPERSEDES`/`CONTRADICTS` 等 7 种）、`derived_from_episode_ids` 连接 | 详情抽屉的 **References 关联面板**（对标 DBeaver References Panel） | 点击任何关联 ID 直接在当前右侧抽屉内跳转并保留面包屑后退栈 |
| 触发器 / 约束 | 槽位基数守卫（`one_per_scope`/`many`）、冲突检测策略（`policy_config`）、程序晋升审批策略（ADR-005） | 治理审批台、空间策略只读查看 | 冲突和晋升不是"报错回滚了事"，而是产生冲突集或 `proposals` 进入人工审批队列 |
| 事务日志 / Binlog | **`space_commits`**（含 `local_seq`、`space_seq`、`parent_commit_id`、`author_principal_id`、`reason`、`prev_hash`、`batch_hash`）+ **`branch_assertion_events`** | 分支工作台提交时间线、单条断言修订历史 | 提交有哈希链且不可篡改；撤销用补偿事件（`revert`），不改写历史 |
| 执行存储过程 / 定时任务 | **`jobs` 后台任务队列**（抽取、向量化、固化等）、手动触发 `POST /v1/worker/run` | 运维模式「任务队列」面板 | 有租约（`lease_owner`/`lease_expires_at`）、重试次数与死信状态（`dead_letter`） |
| 数据库用户 / 角色权限 | `ScopeName` 七种：`memory:read`、`memory:write`、`memory:policy`、`memory:export`、`memory:grant`、`memory:erase`、`memory:admin` × 空间 ACL（grants）× MountProfile `allowed_scopes` | 顶栏身份徽章、空间权限面板（P06） | 有效权限取交集：`min(Token scopes, MountProfile scopes, Space ACL)`；RLS 在 DB 层兜底 |
| 备份 / 恢复 / 数据迁移 | **`.mtrace` 逻辑迁移包**（签名清单 + 两阶段 `export_plan`/`export`/`import_plan`/`import`） | 「迁移 .mtrace」向导页（P09） | 不是 `pg_dump` 物理拷贝：包含来源证明、哈希校验、向量复用决策与技能隔离（ADR-006） |

---

## 3. 全局信息架构（IA）与壳布局

### 3.1 三种可切换工作模式（同一壳，不另开产品）

借鉴 LangSmith Studio（Graph mode / Chat mode）与 Milvus（内置 WebUI 观测 vs Attu 数据管理）的分工经验，在顶栏左侧提供模式切换器，**只改变默认首页与左树可见分组，不改变底层路由与权限**：

| 工作模式 | 左树可见分组 | 默认首页 | 主要用户 | 隐藏的干扰项 |
| --- | --- | --- | --- | --- |
| **调试模式（默认）** | 空间浏览（情景/断言/程序/上下文块）、ContextPack 实验室 ★、双时态图谱、挂载与 B 视角、迁移 .mtrace | **P01 调试首页**（含快捷 ContextPack 探针与最近活动） | Agent 开发者 | 默认收起审计日志与底层任务指标细节（保留任务异常角标提醒） |
| **治理模式** | 空间浏览、冲突集与审批（角标显示 `open` 冲突与 `pending` 提案数）、程序技能库、分支与提交、权限与挂载、固化任务 | **P07 冲突与审批台** | 领域专家、记忆治理员 | 折叠底层 `jobs` 租约细节，突出值/证据对比与审批操作 |
| **运维模式** | 空间健康概览、任务队列 `jobs`、索引与向量状态、路由与 epoch、后台执行、审计日志（仅 `memory:admin` 可见入口） | **P10 运维与审计面板** | SRE / 平台运维 / 安全审计 | 隐藏面向内容精修的网格编辑动作，聚焦吞吐、延迟、积压与只读审计 |

> **与未来嵌入宿主的衔接**：借鉴 Prisma Studio 的 `allowedViews` 与 `chrome` props 机制（文档 01 B3），壳组件把"当前允许显示的视图 ID 列表"和"是否显示左导航/命令面板/环境切换器"做成顶层配置属性。当未来嵌入 VS Code Webview 或只做只读分享视图时，只需传 `allowedViews: ["contextLab", "memoryDetail"]` 之类的子集；若当前 URL 深链指向不在白名单的视图，前端**原地重写到第一个允许视图**（空列表则 fail-closed 显示无可用视图提示，不泄露未授权入口）。

### 3.2 全局壳布局与左树结构

```text
┌────────────────────────────────────────────────────────────────────────────────────
│ [环境色条] PRODUCTION (红) / STAGING (琥珀) / LOCAL DEV (灰)  —— 仅生产/预发显示醒目横幅或顶边线
├────────────────────────────────────────────────────────────────────────────────────
│ MemTrace Console │ 模式: [调试 ▾] │ 连接: <prod-internal :8765 ▾> │ 空间: <agent-alpha ▾> │
│ 分支: [main (default) ▾] │ ⏱ as_of: ( ) 当前最新   (•) 历史切片 [2026-11-10 09:00] │
│ 右侧: [⌘K 搜索/命令]  [🔔 异常 2]  [身份: usr:alice · scopes: read,write,policy ▾]  [🌗 主题]
├────────────────────────────────────────────────────────────────────────────────────
│ 左树导航区（可拖拽宽度 240–360px）     │ 主工作区（支持多标签页：探针草稿、详情、对比结果）
│ 顶部: [过滤对象…          ] [+]      │
│                                      │
│ ▾ 📦 agent-alpha (agent_experience)  │  ┌─ Scope Banner（作用域横幅，常驻）──────────────
│   │ 分支: main · head #128 · 2分钟前 │  │ 空间: agent-alpha (019b…) › 分支: main › 对象: 语义断言
│   ├─ ▶ ContextPack 实验室      ★    │  │ 时间切片: valid_at=2026-11-10 · known_at=当前
│   ├─ 📄 情景 Episodes          1.2k │  │ [复制深链] [在 ContextPack 中测试]
│   ├─ 🔷 语义断言 Assertions    340  │
│   ├─ 📚 程序技能 Procedures      42 │  │ （主工作区内容：网格 / 三栏实验室 / 图谱 / 审批台）
│   ├─ 🌿 分支 Branches             5 │
│   │    ├─ main (default) ●          │
│   │    ├─ exp/memory-v2             │
│   │    └─ fork-usr-alice-8a1f       │
│   ├─ 🔗 挂载 Mounts              3  │
│   ├─ 🧩 上下文块 Context Blocks  4  │
│   ├─ ⚠ 冲突集 Conflicts          3  │  ← 角标=open 冲突数（有 open 时橙色）
│   ├─ 📋 审批提案 Proposals        5 │  ← 角标=pending 提案数（需补 GAP-03 列表接口）
│   ├─ ⏱ 双时态图谱 Graph             │
│   ├─ 🗂 提交历史 Commits            │
│   ├─ 📦 迁移 .mtrace                │
│   └─ 🛠 任务与索引 Jobs / Indexes   │
│                                      │
│ ▾ 📦 shared-brain (shared_brain)     │  ← 其他有权限空间折叠显示（左树一次主聚焦一个空间，
│   └─ (点击展开并切换焦点空间)         │    借鉴 Prisma "One Data Service at a Time"）
│                                      │
│ [+ 新建空间]   [查看当前有效权限]     │
└────────────────────────────────────────────────────────────────────────────────────
```

**左树节点角标与计数诚实规则**：
- 只有后端能廉价、准确（且在 RLS 过滤后）返回计数时才显示具体数字（如 `1.2k`）；如果统计全表 `COUNT(*)` 在大空间很慢，则**显示 `≥1000` 或不显示总数**，只显示未读/异常徽标（如 `conflicts` 的 `open` 数、`proposals` 的 `pending` 数、`jobs` 的 `dead_letter` 数）——遵循 Prisma Studio"不能计数时隐藏计数，不显示误导数字"原则。
- 某些子节点因当前 token 缺少所需 Scope 而不可用时（例如没有 `memory:read` 却试图展开对象列表），节点显示锁形图标，点击弹出"当前 Token 缺少 `memory:read` 权限"说明，不发一堆注定 403 的请求刷屏。

### 3.3 路由与深链方案（推荐 Hash 路由）

推荐前端使用 **Hash 路由**（形如 `http://127.0.0.1:8765/console#/spaces/{space_id}/lab?...`），与 Qdrant Web UI（`/dashboard#/...`）和 MemOS Viewer 做法一致：

- **部署零配置**：后端只需把 `GET /console` 和 `GET /console/` 返回 `index.html`，静态资源挂在 `/console/assets/...`；用户分享 `https://host/console#/spaces/...?valid_at=...` 时，`#` 后面的片段**不会发送到服务器**，任何反向代理 / Ingress / CDN 都不需要配置 `try_files ... /index.html` SPA fallback 规则，也绝不会把 `#/spaces/...` 误判成后端 API 路径。
- **深链可编码的调试现场参数**（全部为非秘密参数）：

| 参数 | 示例 | 作用 |
| --- | --- | --- |
| `space_id` / `branch_id` | UUID | 定位空间与分支 |
| 视图路径 | `/lab`、`/assertions`、`/graph`、`/mounts`、`/proposals` | 定位主面板 |
| `q` | `用户现在住在哪个城市？` | 预填探针 query（中文做 `encodeURIComponent`） |
| `channels` | `bm25,graph` 或 `all` | 指定启用检索通道 |
| `budget` | `2000` | `token_budget` |
| `valid_at` / `known_at` | RFC3339 时间戳 | 双时态切片 `as_of` |
| `mount_profile` 或 `mount_id` | `mprof_...` / `mh_...` | 在挂载上下文下预览召回（B 视角） |
| `item` / `revision` | UUID | 自动打开右侧详情抽屉到指定记忆/修订 |
| `compare` | 多组预设标识或对比配置 ID | 恢复多策略对比帧（大段 JSON 不塞 URL，改为存本地状态并在 URL 传短 ID） |

- **安全红线**：URL（query 和 hash 都一样）里**绝不放 Token、密码、API Key**——浏览器历史记录、截图分享、代理日志都可能记录 URL。

### 3.4 写操作确认三级分级（R2 的具体落地）

| 级别 | 适用操作（示例） | 确认交互设计 | 后端权限要求（已在源码核实） |
| --- | --- | --- | --- |
| **L1 常规可逆写** | `remember` 写入测试情景/事实（sync=`raw`）；`tag` 打标签；`branch fork` 从某 commit 拉新分支；`context-blocks` 新建/更新块 | 点击「执行」→ 弹出**参数确认卡**（列出空间/分支、关键字段摘要、预计 token/行为）→ 点「确认执行」。若操作支持预演则先展示预演结果 | 空间 `memory:write`（`remember`/`tag`/`context-blocks`）；`branch fork` 仅需空间 `Read` |
| **L2 治理/权限/状态变更** | `correct`（invalidate / supersede / correct / restore）；`conflict approve`/`reject`；`conflict resolve`；`mount create`（含 live_rw/fork/overlay）；`mount revoke`；`branch merge`（`dry_run:false`）；`transfer import`；触发固化 `consolidate`（`propose`/`commit`）；手动 `/v1/worker/run` | **双阶段弹窗**：① 先展示**预检/影响预览**（如 `revisions`、成员值对比、`branch diff` dry-run、导入 `import_plan` 报告）；② 列出**将执行的确切 API 动作与关键参数**及所需 Scope → 点「确认执行」。审批类可要求填写 `resolution_note`/`rationale`/`reason` | 见各页标注（例如 `conflict approve/reject` 需 `memory:policy`；`correct` 对 procedure 非 erase 需额外 `memory:policy`；`worker/run` 需 `memory:admin` 或 `memory:policy`） |
| **L3 强破坏 / 不可逆感知操作** | `correct(mode="erase")`（物理擦除正文与向量留墓碑）；`branch revert` / `branch rebase`（无 dry_run 的分支状态批量回退/重放）；大批量 `consolidate(mode="commit")` 直接提交 | **强确认弹窗（红框）**：① 展示不可逆说明与精确影响范围（如 erase 显示 `episode_id`、`erased_at` 墓碑行为、`quote_sha256` 保留与否）；② 展示 `rollback_impact` 或冲突成员清单；③ 要求用户**手动输入目标名称或对象 ID 后 8 位**（或输入 `ERASE` 单词）才能点亮「确认执行」按钮 | `erase` 需 `memory:erase`；`revert`/`rebase` 需空间 `Write` 且走引擎事务 |

---

## 4. 徽章、状态与颜色语义规范（全局统一字典）

禁止开发者各页自造状态颜色导致误读。下面所有枚举值均已核对 `migrations/0001_initial_draft.sql` 与 `spec/jsonschema/common.schema.json`：

| 字段 | 精确枚举值 | 建议 UI 中文标签与颜色 | 备注 |
| --- | --- | --- | --- |
| 断言分支状态 `state` / `initial_status` | `active`、`corroborated`、`contested`、`disputed`、`superseded`、`retracted`、`candidate` | 生效中（绿）、已 corroborated/多方印证（深绿/青）、争议中 contested（橙）、冲突 disputed（红）、已被取代 superseded（灰划线）、已撤回 retracted（暗灰删除线）、候选 candidate（蓝紫虚线框） | `initial_status` 是该修订创建时状态；**分支当前有效状态应取 `branch_assertion_events` 最新投影**（见 P02 缺口说明） |
| 程序状态 `procedure_versions.status` | `candidate`、`validating`、`shadow`、`active`、`deprecated`、`rejected`、`quarantined` | 候选（蓝灰）、验证中（蓝）、影子运行（紫）、已激活（绿）、已弃用（灰）、已拒绝（暗红）、已隔离（红警示框） | **只有 `active` 注入激活策略上下文**；其他状态详情页都显示黄色提示条（源码 `proc.rs:335` notes 明确写 `not injected into active policy context`） |
| 程序类型 `kind` | `case`、`rule`、`workflow`、`skill_package` | 案例 / 规则 / 工作流 / 技能包（4 种不同小图标） | 注意是 4 种，不只是 rule/workflow |
| 程序风险等级 `risk_tier` | `read_only`、`state_changing`、`external_comm`、`privileged` | 只读（绿）、改变状态（黄）、外部通信（橙）、特权（红） | 详情页常驻显示；`privileged` 晋升审批弹窗需 L3 级醒目警示 |
| 工具绑定状态 `binding_status`（`bindingStatus`） | `compatible`、`needs_binding`、`incompatible`、`unverified` | 绑定兼容（绿✓）、需绑定工具（蓝⚙）、绑定不兼容（红✕）、未验证（灰？） | 来自 `common.schema.json:115`；`build_binding_entry` 还会给出 `mapped_tools` / `missing_capabilities` / `notes` |
| 信任分级 `trust_tier` | `owner_verified`、`authoritative_system`、`trusted_first_party`、`verified_tool`、`peer_agent`、`external_untrusted` | 属主已验证 / 权威系统 / 可信一方 / 已验证工具 / 对等 Agent / 外部不可信（颜色由深绿到灰再到橙红，**图标+文字同时表达，不只用颜色**） | 与 `confidence`（0–1 数值条）分开显示，避免把"来源权威"与"模型置信度"混为一谈 |
| 认识来源 `epistemic_origin` | `observed`（观察）、`stated`（陈述）、`inferred`（推断）、`imported`（导入）、`corrected`（纠正） | 文本小徽章，如 `[推断 inferred]` | 当值是 `inferred` 时显示斜体提示，提醒开发者这是推断而非原话 |
| Episode 来源 `source_kind` | `user_direct`、`tool_verified`、`system_of_record`、`assistant_inferred`、`peer_agent`、`external_doc`、`web_untrusted` | 用户直接输入 / 工具验证 / 记录系统 / 助手推断 / 对等 Agent / 外部文档 / 不可信网页 | 精确中文标签 |
| 模态与极性 `modality` / `polarity` | `modality`: `actual`/`planned`/`hypothetical`/`reported`；`polarity`: `positive`/`negative` | `actual` 不额外标，`planned` 计划、`hypothetical` 假设、`reported` 转述加前缀标签；`negative` 极性前加 `[-]` 或"否定"标记 | 防止把"假设 2027 年搬到上海"当成"实际住在上海"——这在记忆调试里极其关键！ |
| 任务状态 `jobs.status` | `queued`、`leased`、`running`、`succeeded`、`failed`、`dead_letter`、`cancelled` | 排队中（灰）、已租出（蓝）、运行中（蓝旋转）、成功（绿）、失败（橙）、死信（红实心）、已取消（暗灰） | `dead_letter` 在顶栏异常铃铛计数中汇总 |
| 冲突集 / 提案状态 | `conflict_sets.status`: `open`/`resolved`/`superseded`；`proposals.status`: `pending`/`approved`/`rejected`/`applied`/`expired` | open 橙 / pending 橙（均带计数红点）；resolved 绿 / applied 绿 / approved 蓝绿；rejected 红 / superseded 灰 / expired 灰 | 冲突集与提案是**两张表、两套 ID、两个审批入口**，UI 上分开 Tab，绝不混在一个列表（详见 P07 与 GAP-03） |

**详情状态的可读文本兜底**：所有彩色徽章必须同时带中文/英文文本或图标，满足色盲可辨识度与 WCAG-AA 对比度（借鉴 MemOS 无障碍设计目标）。

---

## 5. 十个核心页面的精细线框与字段映射

下面 10 个页面中，**P01–P04 构成 P0（MVP）的核心闭环**，P05–P09 主体在 P1 落地，P10 运维增强在 P2（部分基础只读入口可在 P1 提前提供）。每个页面的「现有接口映射」均使用源码中核对过的精确参数键名与返回路径。

### P01 调试模式首页（MVP 默认首页）

**设计目标**：开发者打开页面 5 秒内能做三件事——确认连的是哪个环境/身份、立刻输入一句话测召回、发现有没有异常任务或未处理冲突。不堆砌饼图环图装饰。

```text
┌─ 调试首页 · agent-alpha ──────────────────────────────────────────────────────────
│ [Scope Banner] 连接: prod-internal | 空间: agent-alpha (agent_experience) | 分支: main | 有效权限: read, write, policy
├────────────────────────────────────────────────────────────────────────────────────
│ ┌ 空间状态条 ────────────────────────────────────────────────────────────────────┐
│ │ default_branch: main (019b…4f2a) | last_commit_at: 2 分钟前 | write_epoch: 3     │ │
│ │ 挂载: 3 个活跃 (1 live_ro, 1 snapshot, 1 fork) | 冲突 open: 3 [去处理→]          │ │
│ │ 后台任务: queued 12 · running 2 · dead_letter 1 [查看异常→]                      │ │
│ └─────────────────────────────────────────────────────────────────────────────────┘
│
│ ★ 快速记忆探针（Memory Probe） —— 不调 Agent Loop，直接看 MemTrace 会注入什么上下文
│ ┌─────────────────────────────────────────────────────────────────────────────────┐
│ │ 用户输入 / 测试查询 *                                                           │
│ │ [ 用户上次说他现在住在哪个城市？                                         ]      │
│ │                                                                                 │
│ │ 通道: [x] bm25  [x] dense  [x] time  [x] graph   预算 token: [2000]  TopK: [20]│
│ │ 视角: (•) 当前身份 (usr:alice)   ( ) 指定挂载视角: [选择 MountProfile/挂载 ▾]   │
│ │ 类型: [x] 情景 episode  [x] 事实 fact  [x] 规程 procedure                       │
│ │                                  [▶ 运行 ContextPack 探针 (⌘↵)]  [高级参数…]     │
│ └─────────────────────────────────────────────────────────────────────────────────┘
│   ↓ 点击运行后直接在下方展开最近一次探针结果摘要（或跳转到 P04 实验室）：
│ ┌ 最近探针结果摘要 ─────────────────────────────────────────────────────────────┐
│ │ pack_id: 019c…81a  | 预算: 1420 / 2000 tokens (71%) | partial: false | 警告: 0  │ │
│ │ 注入: 核心块 1 · 规程 2 · 事实 5 · 情景 3   | [查看完整注入文本与 trace →]      │ │
│ └─────────────────────────────────────────────────────────────────────────────────┘
│
│ 两列下半区:
│ ┌ 最近提交动态 (space_commits) ────────────────┐  ┌ 需要关注 ──────────────────────┐
│ │ #128 12:04  rule.propose  新增规则候选  [展开]│  │ ⚠ 1 个任务进入 dead_letter     │
│ │ #127 11:58  fact.write    写入居住城市事实    │  │   job: extract_facts (attempt 8/8)│
│ │ #126 11:42  conflict.resolve 解决居住城市冲突│  │   [查看 job 详情 →]            │
│ │ #125 10:15  mount.create  创建 live_ro 挂载   │  │ ⚠ 3 个 open 冲突集 (slot: city)│
│ │ [查看全部提交历史 →]                         │  │   [去冲突集处理 →]             │
│ └──────────────────────────────────────────────┘  └────────────────────────────────┘
└────────────────────────────────────────────────────────────────────────────────────
```

**接口映射**：
- 空间列表与字段：`GET /v1/spaces`（现有接口）。注意：后端当前对每个 space 返回 `spaces` 整行 `to_jsonb(s.*)`（含 `space_kind`、`default_branch_id`、`last_commit_at`、`write_epoch`、`change_seq`、`policy_config` 等），优化建议见 GAP-08（改为显式列投影）。
- 当前身份在该空间有效权限：`POST /v1/tools/memtrace_inspect` body `{"kind":"effective_access","space_id":sid}` → 取返回 **`records[0]`** 的 `principal_id`、`effective_scopes`、`persona_transfer_authorized`。
- 快速探针：`POST /v1/tools/memtrace_context`，body 传 `space_ids: [space_id]`（注意 `contextInput` 目标空间键名是 `space_ids` 数组而非 `space_id`，或用 `mount_id` / `mount_profile_id`）、`query`、`token_budget`、`memory_types`（枚举 `episodic`/`semantic`/`procedural` 等，不是 `episode/fact/rule`）等（严格按 `contextInput` Schema，`additionalProperties:false` 禁止多塞自定义字段）。
- 最近提交：`memtrace_inspect` `{"kind":"history","space_id":sid,"branch_id":bid,"limit":5}` → **`res.records`**（注意不是 `res.space_commits`）。
- 任务异常：`memtrace_inspect` `{"kind":"job","space_id":sid,"limit":50}` → **`res.records`** 在前端统计状态，或直接用 GAP-02 聚合接口给出准确计数（推荐，避免 50 条之外还有死信被漏统计）。
- 冲突计数：`memtrace_conflict {"action":"list","space_id":sid}` → `res.conflicts` 过滤 `status=="open"`（每空间上限 100 条，`ops.rs:481` SQL `LIMIT 100`——若超过 100 个 open 冲突角标可能低估，列入 GAP-03 精确计数说明）。

---

### P02 分类对象浏览网格（Episode / Assertion / Procedure 三套视图）

**设计目标**：提供 DBeaver/Prisma Studio 式的左树选中对象 → 主区网格浏览体验，但列、筛选器与状态语义完全领域化，**没有双击改单元格**。

```text
┌─ 语义断言 Assertions · agent-alpha ───────────────────────────────────────────────
│ [Scope Banner] 空间: agent-alpha | 分支: main | 时间切片: (•) 当前   ( ) as_of [____]
├────────────────────────────────────────────────────────────────────────────────────
│ 子类切换: [全部] [当前生效 active/corroborated] [争议/冲突 contested/disputed] [候选 candidate]
│          [已被取代 superseded] [已撤回 retracted]
│ 筛选栏:  实体 [名称或 UUID…]  谓词 [predicate_id ▾]  模态 [actual ▾]  极性 [全部 ▾]
│          信任来源 [trust_tier ▾]  有效时间范围 [valid_from … — valid_to …]
│          关键词 [按文本/值过滤…          ]  [应用筛选] [重置]      视图: [表格] [卡片]
├────────────────────────────────────────────────────────────────────────────────────
│ ☐ │ 主语实体            │ 谓词           │ 客体/值 (object)      │ 分支有效状态 │ 有效时间 valid_during       │ 置信度 │ 证据 │
│───┼─────────────────────┼────────────────┼───────────────────────┼──────────────┼─────────────────────────────┼────────┼──────┤
│ ☐ │ 用户/张三 (entity…) │ lives_in       │ "上海"                │ ● 生效 active│ 2026-11-10 … 至今           │ 0.95   │ 2 条 │
│ ☐ │ 用户/张三           │ lives_in       │ "杭州"                │ ⃠ 已取代 sup │ 2026-05-01 … 2026-11-10     │ 0.90   │ 1 条 │
│ ☐ │ 项目/MemTrace       │ release_rate   │ 0.15 (15%)            │ ⚠ 冲突 disp… │ 2026-11-03 … 至今           │ 0.80   │ 2 条 │
│ ☐ │ 项目/MemTrace       │ release_rate   │ 0.30 (30%)            │ ⚠ 冲突 disp… │ 2026-11-10 … 至今           │ 0.85   │ 1 条 │
│ ☐ │ 服务/网关           │ timeout_ms     │ 假设 hypothetical 3000│ 候选 candidate│ 2026-12-20 … 至今           │ 0.60   │ —    │
├────────────────────────────────────────────────────────────────────────────────────
│ 已选 0 项（只读浏览，无批量改值）   │ 已加载 50 条 · [加载下一页]   排序: created_at 倒序 ▾ │
└────────────────────────────────────────────────────────────────────────────────────
   ↑ 点击任意一行 → 右侧滑出 480–640px 宽「详情与溯源抽屉」（见 P03），URL hash 追加 &revision=<revision_id> 可分享
```

**三套对象的网格列设计**（字段均来自 Schema 核实）：

1. **情景 Episodes**（主表 `episodes`）：
   - 列：`reference_time` / `occurred_from`（发生时间 + `time_precision` 徽标）、摘要（从 `content.inline_text` 截前 80 字；若为 `content.inline_json` 显示 JSON 摘要图标；若 **`erased_at IS NOT NULL`** 整行灰显斜体显示墓碑徽标「已擦除 · 仅保留元数据」）、`actor_id`（行为者）与 `experiencer_id`（经历者，两者不同则高亮）、`source_kind` + `trust_tier`、`sensitivity`（`pii`/`confidential` 加锁图标）、`session_id`（可点按会话过滤）、派生断言数（`evidence_links` 反向计数，需 GAP-01 返回或列表聚合）。
   - 筛选器：`session_id`、`actor_id`/`experiencer_id`、`source_kind`、`trust_tier`、`sensitivity`、`modality`、`occurred_from` 时间范围、`include_erased`（默认包含并置灰显示，便于审计追溯）。
   - **墓碑渲染铁律**：擦除后的 Episode 其 `content`、`content_sha256`、`search_body` 在数据库中已被清空（`0001_initial_draft.sql:394` CHECK 约束保证），详情页必须显示「该情景已于 `<erased_at>` 经合法擦除流程清除正文；以下仅展示保留的元数据与审计信息」，而不是显示一个空白 JSON `{}` 让用户以为程序出 bug。
2. **语义断言 Assertions**（逻辑主体 `assertion_id`，版本行 `assertion_revisions`，分支状态来自 `branch_assertion_events`）：
   - 列：`subject_entity_id`（联表显示 `entities.canonical_name` + `entity_type`）、`predicate_id`（若有显示名则括号附注）、`object_entity_id`（实体名）或 `object_value`（JSON 格式化，字符串加引号）、**分支有效状态 `effective_state`**（查 `branch_assertion_events` 在当前分支、`known_at` 之前的最后一条事件 `state`；注意不是只看 `initial_status`！）、`valid_from` – `valid_to`（`valid_to` 为 NULL 显示"至今"）、`confidence`（进度小条 + 数值）、`epistemic_origin` 标签、支持证据数（`evidence_links` `role='supports'` 计数）与反驳证据数（`contradicts` 计数，>0 显示橙点）。
   - 为什么强调 `effective_state`：`assertion_revisions` 行不可变，它的 `initial_status` 是写入那一刻的状态；在 `main` 分支上它后来可能被 `correct` 或 `conflict resolve` 置为 `superseded` 或 `retracted`（后者 `revision_id` 为 NULL 的事件撤回该断言指针）。只按 `initial_status` 过滤会把已经被取代的旧值当成当前生效值展示——这是新手最容易踩的坑。
3. **程序技能 Procedures**（`procedures` 关联 `procedure_versions`）：
   - 列：`name`（kebab-case 名称）、`kind`（case/rule/workflow/skill_package）、`version_seq` 当前版本号、`status`（7 态徽章，非 active 加"不注入"小字）、`risk_tier`（4 级风险徽章）、`origin_trust_tier`、`target_role`（orchestrator/executor/any）、`stats` 摘要（`verified_runs` 验证运行次数、`helpful_root_count` 正反馈 / `harmful_root_count` 负反馈，格式如 `✓12 / ✗1`）、`valid_from`–`valid_to`。

**分页、排序与防竞态工程要求**（借鉴 Prisma Studio Data Grid 与 CloudBeaver 内存事故）：
- **游标分页（cursor）优先**：传 `limit`（默认 50，后端硬上限 200）+ `cursor`（不透明字符串，编码上一页末尾排序键如 `(created_at, episode_id)` 或 `local_seq`），返回 `next_cursor`（为 `null` 表示没有更多）。避免深分页 `OFFSET 100000` 拖慢 PostgreSQL；不做不带 LIMIT 的"导出全部到页面"。
- **竞态处理**：快速改筛选、改排序、切分支或拖时间轴时，使用 `AbortController` 中止上一笔未完成请求；只有最新一次请求有权更新表格数据（防旧响应后到覆盖新结果）。
- **保留滚动位置**：点击行打开右侧抽屉**不刷新左侧网格滚动位置**；关闭抽屉回到原行并高亮 1 秒。

**现有接口映射与缺口**：
- 现状：`memtrace_inspect(kind="revisions")` 只返回 `assertion_revisions` 的 8 个摘要字段且**不含 `object_value`/`object_entity_id`/`subject_entity_id`**；没有 `episodes` 列表工具；`memtrace_procedure` `action="match"` 是按查询匹配而非全量分页列表。因此三个分类网格需要 **GAP-01（空间内分类游标分页列表接口）** 提供后端联表查询（走 RLS 业务事务 `run_in_tenant_tx`，让 RLS 天然做空间与行级过滤）。

---

### P03 记忆详情与溯源抽屉（References 关联面板 + 修订链）

**设计目标**：选中任意一条 Episode、断言修订或程序版本，在右侧抽屉里一屏看清"它是什么、从哪来、被谁取代、相关连了谁"，并提供合规的修改入口。支持抽屉内多层前进/后退导航（像 IDE 里的跳转到定义）。

```text
┌─ 详情与溯源（右侧抽屉 560px，可拉宽至 720px） ──────────────────────────────
│ ← 后退 (2)   断言修订详情   [复制深链] [新标签页打开]                    [× 关闭]
├─────────────────────────────────────────────────────────────────────────────
│ 分支状态: ⚠ disputed 冲突中   |  修订初始状态 initial_status: disputed         │
│ revision_id: 019c-7f2a-…-91e3        [复制 UUID]                              │
│ assertion_id: 019b-11c0-…-008a       predicate: lives_in (cardinality: one_per_scope) │
│ subject: 用户/张三 (entity:019b…03)  → [查看该主体全部断言]                   │
│ object:  "杭州"   (或 object_entity_id 实体链接)                             │
│ 模态: actual  极性: positive  置信度: 0.85  来源: stated (陈述)                │
│ 有效时间 valid: [2026-05-01 00:00, 开放)     时间精度: day  原文时间: "今年5月" │
│ 事务时间: created_at 2026-11-01T12:04Z   reference_time: 2026-11-01T11:55Z    │
│ trust_tier: trusted_first_party   scope_hash: sha256:8f2…  [查看 scope JSON]  │
│ ⚠ 提示: provenance 表明来源出处，不代表事实必然为真；请结合 trust_tier 与证据判断│
├─────────────────────────────────────────────────────────────────────────────
│ [溯源证据 Evidence (2)] [修订链 Revisions (3)] [引用关系 References] [原始 JSON] │
├─────────────────────────────────────────────────────────────────────────────
│ ▼ 支持证据 supports (2)                                                       │
│  ┌─ Episode 019b…aa10 · role: supports · trust: trusted_first_party ────────┐ │
│  │ experiencer_id: agent:alpha   actor_id: agent:alpha   session: sess-42     │ │
│  │ 原文上下文（前后文折叠展开）：                                              │ │
│  │   ……我之前在杭州住了两年，上周已经搬到了上海，下周去张江报到。……           │ │
│  │   其中 span [start..end] 高亮段: <mark>"搬到上海"</mark>                   │ │
│  │   quote_sha256: sha256:3a9f…  [✓ 与原文片段哈希一致] (若后端返回哈希)      │ │
│  │ [查看完整 Episode →]  [以此 Episode 为上下文跑召回 →]  [撤销该来源(高级)→]│ │
│  └───────────────────────────────────────────────────────────────────────────┘ │
│  ▼ 反驳证据 contradicts (0) —— 无 / 或红色边框列出矛盾证据片段                     │
├─────────────────────────────────────────────────────────────────────────────
│ 修订历史（按时间从新到旧，或并排对比选中的两版）:                                 │
│  v3 (019c…91e3)  2026-11-10  "杭州"   disputed   ← 当前选中                     │
│  v2 (019c…72b0)  2026-05-02  "上海"   active     [设为对比基准]                │
│  v1 (019b…10a4)  2026-02-14  "北京"   superseded                              │
│ 选中对比: [v2 "上海"] ──diff──▶ [v3 "杭州"]  (新增绿底 / 删除红删除线)            │
├─────────────────────────────────────────────────────────────────────────────
│ 领域操作（无直接改值输入框）:                                                   │
│ [✎ 发起纠正 correct]  [⦸ 置为失效 invalidate]  [⇄ 取代 supersede]              │
│ [↺ 恢复 restore]      [🗑 擦除 erase (L3 红按钮, 需 memory:erase)]               │
│ * 不可用按钮置灰，悬停显示: "需要 Scope: memory:erase（当前 Token 未授予）"      │
└─────────────────────────────────────────────────────────────────────────────┘
```

**精确接口映射与源码细节说明**：
1. **溯源证据列表**：`memtrace_inspect` body `{"kind":"provenance","space_id":sid,"revision_id":rev_id,"limit":50}` → **`res.records`**。
   - 每项返回 `{revision_id, episode_id, role, trust_tier, experiencer_id}`，若有 `span_start`/`span_end` 且源 Episode 是 `inline_text`，附 `span_start, span_end, quote`（`ops.rs:843-862`）。
   - **前端必须处理的两个真实边界（源码实证）**：
     - 若 Episode 是 `inline_json`（`content` 存结构化 JSON 而非 `inline_text`），SQL 取 `e.content->>'inline_text'` 为 NULL，返回里**没有 `quote`/`span_start`**——UI 此时显示"该证据来源为非文本结构化 Episode，点击下方查看完整 JSON 内容"并提供跳转按钮，**不能因 `quote` undefined 报错崩溃**；
     - `ops.rs:860` 用 `t.get(s as usize..e as usize)` 按字节切片，若偏移落在非 UTF-8 边界会返回 `None` 而没有 `quote` 字段——同样做空值兜底；另外源码 SQL 查了 `quote_sha256` 但未放进返回 JSON，建议补回（GAP-04）用于前端"证据片段未被篡改"哈希校验标识（注意：若 quote 本身为 NULL 也不能假装校验通过）。
   - **完整 Episode 原文查看**：`provenance` 只返回 quote 片段，不返回整篇 Episode 原文。要在抽屉里画"完整上下文 + `<mark>` 高亮"，需要 **GAP-01** 中的单条 Episode 详情接口（`GET /v1/spaces/{sid}/episodes/{episode_id}`）返回完整 `content`（含 `inline_text` 或 `inline_json`），前端用 `span_start`/`span_end` 对字符串切片高亮，并对整段文本做 HTML 转义防 XSS。
2. **修订链**：`memtrace_inspect` `{"kind":"revisions","space_id":sid,"item_id":assertion_id,"limit":50}` → **`res.records`**（按 `created_at DESC` 排序）。
   - **缺口（GAP-04）**：当前返回项只有 `revision_id, assertion_id, predicate_id, initial_status, valid_from, valid_to, created_at, confidence`，**不含 `object_value` / `object_entity_id` 与 `epistemic_origin`**（`ops.rs:915` SQL 查了 `epistemic_origin` 也没塞进 JSON！），所以现在单靠 `revisions` 画不出上面 v3 `"杭州"` vs v2 `"上海"` 的值对比！因此把在 `inspect` `revisions` 返回中补充 `object_entity_id`、`object_value`、`subject_entity_id`、`epistemic_origin` 列为 **P0 非破坏性字段补充（GAP-04）**（同时不改 `mcp-tools.schema.json` 中 `inspect` 输出若为宽松 object 的部分；若 `inspectOutput` 对 records 内项有严格 `additionalProperties:false` 需同步更新 JSON Schema——实施时核对 `spec/jsonschema/` 下 inspect outputSchema 是否允许附加字段，避免触发 `engine.rs:139` 的 `validate_tool_output` 输出校验报错！这一点非常关键：引擎对工具**输出也做 Schema 校验**，补字段前必须先确认输出 Schema 是否 `additionalProperties:false`）。
3. **References 关联 Tab**：
   - 对该断言的修订链中各 `revision_id` 查 `provenance` 汇总证据 Episode 列表；
   - 若补充 `revision_links` 与 `evidence_links` 反向引用查询（可并入 GAP-01 单条详情接口 `links` 字段），展示：
     - `SUPERSEDES` / `CONTRADICTS` / `CORROBORATES` / `DERIVED_FROM` / `DUPLICATE_OF` / `SPECIALIZES` / `EXCEPTION_TO` 关系列表（`0001_initial_draft.sql:692-695` 共 7 种 `link_type`），标注方向箭头 `from_revision → to_revision` 与 `created_by`；
     - 派生程序引用：哪些 `procedure_versions.derived_from_revision_ids` 包含此修订（技能溯源）。
4. **领域写操作按钮 → `memtrace_correct` 精确映射**（`facts.rs:1027-1091` 核实）：

| 按钮 | `target_kind` | `mode` | 必须勾选的 Scope | 引擎实际行为（UI 确认文案依据） |
| --- | --- | --- | --- | --- |
| 纠正 | `assertion`（或 `procedure`） | `correct` | 断言：`memory:write` + 空间 Write；程序：额外需 `memory:policy` | 写入纠正修订（`epistemic_origin='corrected'`）并追加分支事件 |
| 置为失效 | `assertion` / `procedure` / `episode` | `invalidate` | 断言/情景：`memory:write`；程序：额外 `memory:policy` | 程序映射状态为 `deprecated`；断言写失效状态事件 |
| 取代 | `assertion` | `supersede` | `memory:write` + 空间 Write | 旧断言标记 `superseded`（可指定新 `revision_id`/值） |
| 恢复 | `assertion` / `procedure` | `restore` | 断言：`memory:write`；程序：`memory:policy`（恢复 active 时强校验） | 程序映射回 `active` |
| 擦除 | `episode`（L3 强确认） | `erase` | **`memory:erase`** + 空间权限（擦除 episode 时检查空间写/访问） | 调 DB 函数 `memtrace_erase_episode` 清空正文/`content_sha256`/`search_body` 并写 `erased_at`，**另删 `embeddings_mp_default` 向量行、`acl_epoch+1`、写审计 `correct.erase_episode` 与 commit** |

   - 另外提供「**按来源撤销（高级治理）**」入口：`target_kind="source"` + `selector` + `mode`（`facts.rs:1073-1077` 走 `revoke_source_in_branch`）。UI 必须先用 `selector` 预检列出将受影响的条目数量（只读预检接口或明确提示需后端提供预检，否则**不要在界面上给无预览的一键"撤销整个来源"按钮**——列为 P1/P2 谨慎开放功能，默认折叠在高级菜单里）。

---

### P04 ★ ContextPack / 召回调试实验室（MVP 头号王牌页）

这是整个控制台里投入设计密度最高的页面，直接对标并超越 Letta ADE 的 Context Window Viewer + Qdrant Startup Search 的通道切换 + Zep 的步骤↔证据联动。

**设计目标**：
- 回答三个问题：① **注进去了什么**（`memtrace_context` 最终生成的 `text` 与 `sections`）；② **候选都有哪些、各自在哪个通道排第几**（`memtrace_recall` `explain:true` 的 `channel_ranks`）；③ **为什么某条没进去**（`why_recalled` 的 `included` / `exclude_reason` 如 `over_budget` / 分数 / 权限或状态过滤）。
- 支持**多组策略对比帧（Compare Frames）**：跑完参数 A 的结果保留在对比列表，改参数再跑生成 B 卡片，像 Neo4j Browser 的结果帧一样**并排/上下对比差异**，而不是每次把上次结果冲掉。

```text
┌─ ContextPack 实验室 · agent-alpha ──────────────────────────────────────────────────────────────────
│ [Scope Banner] 空间: agent-alpha | 分支: main | 身份: usr:alice (read,write,policy) | as_of: 当前最新 │
├──────────────────────────────────────────────────────────────────────────────────────────────────────┐
│ 左栏：探针参数 (300px)      │ 中栏：ContextPack 注入与召回预览 (弹性宽度)     │ 右栏：召回诊断 Trace (340px) │
│                             │                                                │                             │
│ 模式: (•) ContextPack 组装  │ 视图: [注入文本 text] [结构化 sections] [JSON]  │ Tab: [预算与裁剪] [通道命中]  │
│       ( ) 纯召回 Recall     │       [对比选中两帧 ⇄]                          │      [候选全量] [原始 JSON]  │
│                             │                                                │                             │
│ * Query:                    │ ┌ 当前帧 F3 · pack_id: 019c…81a ──────────────┐ │ ┌ 预算仪表 ───────────────┐ │
│ [ 用户现在住在哪个城市？ ]  │ │ used_tokens: 1420 / 2000 (71.0%)  [████████░░]│ │ │ 引擎报告 used_tokens:   │ │
│                             │ │ budget_tokens: 2000  partial: false          │ │ │ 1420 / 2000             │ │
│ 策略预设:                   │ │ causal_token: ct_8f2a…  warnings: 0          │ │ │ 剩余预算: 580           │ │
│ [full(默认) ▾]              │ ├──────────────────────────────────────────────┤ │ │ 状态: 完整装下(非partial)│ │
│  快捷预设按钮:              │ │ ▼ <core_blocks> (上下文块, 3 条)             │ │ ├─────────────────────────┤ │
│  [full] [bm25_only]         │ │   ├ #1 核心偏好与约束…          180 tok [详情]│ │ │ 通道贡献概览(候选数):   │ │
│  [vector_only] [hybrid]     │ │ ▼ <procedures> (规程, 2 条)                  │ │ │ bm25   18 条候选        │ │
│  (说明: 预设一键改 channels)│ │   ├ #1 deploy-checklist v3    active         │ │ │ dense  22 条候选        │ │
│                             │ │   │  binding: compatible  trust: verified   │ │ │ time    9 条候选        │ │
│ 通道 channels:              │ │ ▼ <facts> (事实, 5 条)                       │ │ │ graph  14 条候选        │ │
│ [x] bm25   [x] dense        │ │   ├ ★"现居上海" score .91  [bm25#1 dense#2]│ │ │ (仅统计本 trace 内候选) │ │
│ [x] time   [x] graph        │ │   │  └ quote: "上周已经搬到了上海" [高亮→] │ │ └─────────────────────────┘ │
│                             │ │   ├ ○"曾居杭州" superseded 默认未注入! [看why]│ │                             │
│ memory_types:               │ │ ▼ <episodes> (情景, 3 条)                    │ │ 纳入 / 排除统计:            │
│ [x] fact [x] episode [x]rule│ │   └ …                                        │ │  ✓ 纳入 sections: 11 条     │
│                             │ │                                              │ │  ✗ 排除: 9 条               │
│ token_budget *:             │ │ 提示条: text 为引擎渲染好的完整上下文字符串；│ │  排除原因分布:              │
│ [────●──────] 2000          │ │ 分区视图仅用于辅助阅读，与注入正文一一对应。 │ │  • over_budget    6 条      │
│  [512] [2000] [4000] [8000] │ │                                              │ │  • channel/filter  2 条     │
│                             │ │ ┌ 选中条目详情 (点击左侧任意条目联动) ──────┐ │ │  • status/disputed 1 条     │
│ top_k: [20]                 │ │ │ uri: memtrace://spaces/.../rev/019c…    │ │ └─────────────────────────────┘ │
│                             │ │ │ score: 0.91   status: active           │ │                             │
│ 双时态 as_of:               │ │ │ trust_tier: trusted_first_party        │ │ 排除候选清单 (点击看 why):  │
│ [x] 启用历史时间切片        │ │ │ experiencer_id: agent:alpha            │ │ ┌─────────────────────────┐ │
│ valid_at:  [2026-11-01T00:00│ │ │ 通道排名 channel_ranks:                │ │ │✗ 候选#12 "预算外事实"   │ │
│ known_at:  [留空=当前      ]│ │ │   bm25: #1   dense: #3   graph: #2     │ │ │  reason: over_budget    │ │
│                             │ │ │ 证据 citations:                        │ │ │  距预算线: 差 110 tok   │ │
│ 挂载视角 (B 视角预览):      │ │ │  • episode 019b…aa10                   │ │ │ [查看溯源与证据 →]      │ │
│ [不使用挂载(本空间)     ▾]  │ │ │    span [120..132]: "搬到了上海"       │ │ ├─────────────────────────┤ │
│  ↳ 选 mprof_... 后预览     │ │ │ [跳溯源抽屉 P03] [复制该段原文]        │ │ │✗ 候选#15  [状态过滤]    │ │
│    该挂载允许的记忆范围     │ │ └────────────────────────────────────────┘ │ │  reason: ...            │ │
│                             │ │                                                │ │ └─────────────────────────┘ │
│ [x] 记录 trace (默认开启)   │ │ ── 对比帧抽屉/并排栏（最多并排 2–3 帧）──────── │ │ [复制完整 trace JSON]       │
│                             │ │  F1(bm25 only): used 980/2000 · 命中杭州(旧!) │ │                             │
│ 工具绑定 tool_manifest:     │ │  F2(vector only): used 1610/2000 · partial=F │ │                             │
│ [+ 模拟挂载工具清单(可选)]  │ │  ★F3(full 4通道): used 1420/2000 · 命中上海✓ │ │                             │
│  [选用当前 Agent 工具模板]  │ │  [勾选两帧并排 diff]                         │ │                             │
│                             │ │                                                │ │                             │
│ [▶ 运行探针 (⌘↵)]          │ │                                                │ │                             │
│ [+ 另存为新对比帧]          │ │                                                │ │                             │
└─────────────────────────────┴────────────────────────────────────────────────┴─────────────────────────────┘
```

**字段与接口精确映射**（对照 `spec/jsonschema/mcp-tools.schema.json` 已核实字段）：

1. **左栏参数 → 工具调用选择**：
   - 模式「ContextPack 组装」→ 调 `memtrace_context`（必填 `query`、`token_budget`）。返回字段直接映射：
     - `pack_id` → 顶部 pack 标识，同时用于右栏 `inspect(kind="why_recalled")` 精确查该 pack 的 trace；
     - `text` → 「注入文本 text」视图**原样等宽字体展示**（这就是会注入给 Agent 的字符串，包含 `<core_blocks>/<procedures>/<facts>/<episodes>` 标签与溯源横幅；展示时整体 HTML 转义放在 `<pre>` 里，不解析成 HTML）；
     - `sections`（数组，元素为 `{section, items: contextItem[]}` 分区对象，`section` 枚举为 `core_blocks`/`procedures`/`profile_pages`/`facts`/`episodes`）→ 「结构化 sections」视图与分区卡片。`contextItem` 字段精确包括：`uri`、`space_id`、`item_kind`、`text`、`score`、`status`、`trust_tier`、`modality`、`polarity`、`confidence`、`valid_interval`、`experiencer_id`、`procedure_version_id`、`binding_status`、`citations[{episode_id, span_start, span_end, quote}]`、`channel_ranks`；
     - `used_tokens` / `budget_tokens` → 预算条分子/分母，百分比 = `used_tokens / budget_tokens`（注意分母保护，budget 必传正整数）；旁边注明**"引擎估算 token 口径（与具体宿主模型 tokenizer 可能有细微差异）"**——不冒充精确 OpenAI/Anthropic tokenizer 计数；
     - `partial`（boolean）→ 若为 `true`，在预算仪表顶部显示黄色警示条：**"partial=true：本次未能在预算/约束内组装完整上下文（部分内容被裁剪）"**；
     - `causal_token` → 展示为只读徽章并支持复制（解释：用于因果一致性读取的令牌，对应 `consistency` 策略）；
     - `warnings`（数组）→ 非空时在顶部列出所有警告文本，**绝不静默吞掉 `warnings`**。
   - 模式「纯召回 Recall」→ 调 `memtrace_recall`，传 `query`、`space_ids: [...]`（或 `mount_id`/`mount_profile_id`）、`top_k`、`memory_types`（`episodic`/`semantic`/`procedural` 等枚举值）、`channels`（`["bm25","dense","time","graph"]` 子集）、`as_of`（对象 `{valid_at, known_at}`）、`explain: true`（使结果项附带 `channel_ranks`）。候选数组在返回的 **`results`** 键下（不是 `items`）。纯 Recall 模式不产生 `context_packs`/`retrieval_traces` 预算裁剪记录，界面如实提示该机制差异。
   - 快捷策略预设按钮的真实作用（前端设置 `channels`；P0 已同步在 `contextInput` Schema 增补可选 `channels`、`top_k`、`include_disputed` 透传给引擎已有的 `recall_candidates` 通道过滤与 `top_k` 逻辑，使 ContextPack 模式同样原生支持通道消融与争议项对比，工具总数仍恒为 12 个）：
     - `full`：`channels = ["bm25","dense","time","graph"]`；
     - `bm25_only`：`channels = ["bm25"]`；
     - `vector_only`：`channels = ["dense"]`；
     - `hybrid`：`channels = ["bm25","dense"]`；
     - `time_only`：`channels = ["time"]`（排查"为什么最近发生的事排不上来"很有用）。
     - 注意：`bm25_only` 等只是前端快捷勾选组合，点击后仍然高亮显示实际勾选的 `channels` 复选框，保持 UI 状态透明。
   - `tool_manifest` 输入（选填）：`procedure` 绑定和技能上下文渲染需要宿主当前可用工具清单时使用；左栏提供「粘贴 JSON 工具清单」或「使用预设模板」填充 `tool_manifest: [{name, input_schema?, operation?}]`（对应 `proc.rs:166-172` 的字段）。
   - **`additionalProperties:false` 表单纪律**：前端 API 层**只把 Schema 声明的键放进请求体**，未填的可选参数直接 `delete` 掉（不要传 `undefined` 序列化成 null 或空字符串导致校验失败）。开发环境可在「高级 → 查看请求载荷」面板展示即将发送的最终 JSON 供核对。

2. **右栏 `why_recalled` 与 trace 数据联动**：
   - 拿到 `context` 返回的 `pack_id` 后，自动调用 `memtrace_inspect` body `{"kind":"why_recalled","space_id":sid,"pack_id":pack_id,"limit":5}` → 取 **`res.records[0].trace`**（`ops.rs:873-893`）。
   - `trace` 内包含每条候选的 `included`（是否纳入）、`exclude_reason`（如 `"over_budget"`）、`channels`、`score` 等（引擎已有记录格式）。
   - **排错兜底**：若 `why_recalled` 返回空 `records`（例如召回后 trace 落库是异步 job 尚未写完，或该空间清理了旧 trace），右栏显示**黄色提示**「暂未查到该 pack_id 的 retrieval_traces 记录（可能为异步落库延迟），已展示接口直接返回的 sections/channel_ranks」，并提供「[重新拉取 trace]」按钮（前端延迟 1s/3s 重试），**绝不伪造排除原因**。
   - 点击左侧任一 `section` 条目 → 右栏「选中条目详情」展示 `citations` 与 `channel_ranks`，点 `citations` 中的 `episode_id` 或「跳溯源抽屉」→ 打开 P03 抽屉并调 `provenance` + Episode 详情渲染 quote 高亮。
   - 对比帧（Compare Frames）：
     - 每次点「运行探针」生成一个本地内存帧 `F1, F2, ...`，保留当时的**完整入参快照**、返回 `context` JSON、拉到的 `trace`、运行耗时 ms 与运行时间；
     - 支持勾选任意两帧点「对比选中两帧 ⇄」打开并排 diff 视图：列出 **A 有 B 无的条目、B 有 A 无的条目、两帧都有但 `score`/`channel_ranks`/状态不同的条目**、预算 `used_tokens` 差值；
     - 借鉴 Prisma 防误导原则：若某帧请求失败（如超时/403），该帧卡片显示**错误状态卡**，对比时明确提示"F2 请求失败，不做条目增减结论"，**绝不把失败帧当 0 条召回去 diff 出"全被删掉"的假结论**。

---

### P05 双时态时间轴回放与知识图谱画布

**设计目标**：把 ADR-002 的双时态模型与实体关系图做成可交互探索的画布（吸收 Zep "事实在边上、事实带有效期、步骤↔画布双向高亮、Not on canvas 诚实区" 与 Neo4j Bloom "Perspective 视角" 之长，不做无代码 Cypher 查询框）。

```text
┌─ 双时态图谱探索 · agent-alpha ─────────────────────────────────────────────────────────────────────
│ [Scope Banner] 空间: agent-alpha | 分支: main | Perspective(视角): [默认全景 ▾] [保存当前视角]      │
├────────────────────────────────────────────────────────────────────────────────────────────────────┐
│ 双时态控制台（粘顶固定）:                                                                          │
│ 业务有效时间 valid_at:  [2026-05-01]═══════●══════════════════════[2026-12-31]  当前值: 2026-07-15 │
│ 认知/事务时间 known_at: [2026-05-01]══════════════════●═══════════[2026-12-26]  当前值: 2026-07-20 │
│ [x] 显示已失效/已 superseded 边(虚线灰显)   [ ] 显示源 Episode 证据节点   [x] 显示时间区间标签    │
│ [x] 隐藏 retracted 指针   过滤实体类型: [Person, Project, Service ▾]  过滤谓词: [lives_in … ▾]     │
│ [重置双滑块为最新]   [对比 valid_at / known_at 两个时刻快照]                                        │
├───────────────────────────────────────┬────────────────────────────────────────────────────────────┤
│ 图谱画布（2D Canvas/WebGL，有界子集）  │ 右侧检查器 / 关联列表 (360px)                              │
│                                       │ Tab: [选中元素] [步骤轨迹] [未在画布上 (7)]                │
│      (实体 E2: 上海)                  │ ┌────────────────────────────────────────────────────────┐ │
│           ▲                           │ │ 选中: 边 E(revision:019c…91e3)                        │ │
│           │ lives_in                  │ │ lives_in : 张三 ──▶ 上海                              │ │
│  (实体 E1: 张三)──release_rate──▶(MTrace)│ │ valid_during: [2026-11-10 … 至今)                   │ │
│           │ lives_in (历史)          │ │ known_at / 所属 commit: #127 (2026-11-10T09:12Z)       │ │
│      (实体 E3: 杭州, 灰虚线)          │ │ 置信度 0.95 · 模态 actual · 来源 stated               │ │
│                                       │ │ 样式: 实线 = 当前双时态下有效；灰虚线 = 该时刻已失效   │ │
│  画布工具栏: [+] [-] [适应视图] [定位中心]│ │                                                        │ │
│  布局: [力导向 ▾ / 层次 / 按实体类型环]│ │ 关联证据 Episodes (2):                                 │ │
│  节点配色: [实体类型 ▾ / trust_tier]   │ │  • ep_019b…aa10  [在画布上高亮]  [查看 quote 高亮]     │ │
│                                       │ │    "…上周已经搬到了上海，下周去张江报到。"            │ │
│  画布底部图例:                        │ │  • ep_019b…aa20  [未在画布上 - 点击加载并居中]        │ │
│  ● 实体  ━ 有效断言边  ╌ 失效/被取代边│ └────────────────────────────────────────────────────────┘ │
│  ◇ Episode 证据节点(开启时)           │                                                            │
│  提示: 当前显示 42 节点 / 68 边 (上限 200)│                                                          │
├───────────────────────────────────────┴────────────────────────────────────────────────────────────┤
│ 底部时间轴泳道（选中断言时显示该主-谓组合的历史区间条）:                                            │
│ lives_in:  [████ 北京 ████ 2026-02-14 ─ 2026-05-01 ████]                                           │
│            [████████████ 杭州 ████████████ 2026-05-01 ─ 2026-11-10 ████████████]  ◀ 当前红竖线 = valid_at │
│                           [██████████████ 上海 ██████████████████ 2026-11-10 ─ … ──────▶]         │
└────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

**数据与接口设计说明**：
- **画布有界原则**：初始只加载与焦点实体/过滤条件匹配的有限子集（默认上限如节点 200、边 500，参数可调但硬封顶），**不做一次拉全库十万节点**。超出上限时底部明确显示「仅显示前 200 个节点（点击某节点「展开一度邻居」继续探索）」，并将检索到但未渲染的项放入右侧 **「未在画布上 (N)」** Tab（Zep 实证做法）。
- **双时态数据从哪来**：
  - 边（断言）来源于 `assertion_revisions`（`subject_entity_id`、`predicate_id`、`object_entity_id` 或 `object_value`、`valid_from`/`valid_to`/`valid_during`、`confidence`、`initial_status`、`modality`）与 `branch_assertion_events`（决定该分支在某 `known_at`（对应 commit `committed_at`/`local_seq`）时的有效 `state`）。
  - **现有缺口**：现有工具没有"按 `valid_at` + `known_at` 拉取图谱子图"的只读接口（`recall` 返回的是排名候选而非完整邻接结构，`inspect revisions` 又缺 object 字段）。因此 P05 需要 **GAP-05（双时态子图查询接口）**：输入 `{space_id, branch_id, valid_at, known_at, root_entity_ids?, predicate_ids?, limit_nodes, limit_edges, include_invalidated}`，在 RLS 业务事务内联表 `entities`、`assertion_revisions`、`branch_assertion_events` 返回 `{nodes:[{id, entity_type, canonical_name, merged_into_entity_id?}], edges:[{revision_id, assertion_id, subject_id, predicate_id, object_id?, object_value?, state, valid_from, valid_to, confidence, initial_status}], truncated: bool, next_cursor?}`。
- **交互细节**：
  - 双滑块拖动做 **150–200ms debounce（防抖）** 并配合 `AbortController` 取消过期请求，避免拖动时每秒打几十次 PG 查询；
  - 点击一条边 → 右侧显示详情，点「查看 quote 高亮」→ 调 `provenance` 拉该 `revision_id` 的证据并复用 P03 的高亮渲染组件；
  - 实体合并（`entities.merged_into_entity_id` 非空）→ 画布上该旧实体节点显示合并箭头标记，点击可跳到合并后的目标实体（`merged_into_entity_id`），避免误以为出现两个重复的人/项目；
  - Perspective 视角预设（纯前端 localStorage/配置保存，不涉及后端写库）：例如「仅看当前生效事实」（隐藏 `superseded`/`retracted`/`candidate`）、「看争议与冲突」（只显示 `contested`/`disputed`）、「看导入溯源」（只看 `epistemic_origin == 'imported'`）。保存的视角含筛选 JSON，可一键复制分享给同事。

---

### P06 跨 Agent 挂载与「B 视角模拟器」（A/B 对比工作台）

这是支撑用户核心诉求「**Agent A 不断积累演化记忆，以 MCP 挂载到别的智能体 B，B 直接挂载这份特定记忆**」的可视化验证台。

**基于源码核实的 MountProfile / Mount 事实（`mount.rs` 与 `mount_profiles`/`mounts` 表）**：
- `mount_profiles` 字段：`mount_profile_id`（格式 `mprof_[A-Za-z0-9_-]{22,64}`，**公开高熵 ID，不是密码**——ADR-004 明确每次请求仍校验 OAuth/API Key 身份与权限交集）、`owner_principal_id`、`name`、`spec` jsonb、`allowed_scopes` text[]、`acl_epoch`、`revoked_at`。
- `mount` 工具参数与权限（`mount.rs:130-235` 精确核对）：
  - `action` ∈ `create | list | describe | revoke`；
  - `create` 入参：`space_refs: [{space_id, mode, ref_name?, commit_id?}]`（必填，除非传已有 `mount_profile_id` 复用其 spec）、`name`、`identity_policy`（`provenance_preserve` 默认 / `persona_transfer`）、`ttl_seconds`（默认 86400，服务端 clamp 在 **60 秒到 31,536,000 秒（1 年）** 之间）、`budget_tokens`（默认 2000，服务端下限 `max(128)`）、`mount_profile_id`（可选，以 `mprof_` 开头的显式 ID）；
  - 模式 `mode` 5 种（`mounts.mode` CHECK）：`live_ro`、`live_rw`、`snapshot`、`fork`、`overlay`——**每种模式的权限与副作用在 UI 上必须原样标明**：

| 模式 | 权限要求（源码已核实） | 数据跟随行为 | 创建时副作用 |
| --- | --- | --- | --- |
| `live_ro` | 空间 `Read` | **实时跟随源分支后续提交**（Batch C 实测确认） | 无（只写挂载配置记录） |
| `snapshot` | 空间 `Read` | **固定在创建时的分支 HEAD commit**（若显式传 `commit_id` 则固定到该 commit；Batch C 已实测固定水位） | 无（固定 `pinned_commit_id`） |
| `live_rw` | 空间 **`Write`**（`ensure_space_access(Write)`） | 实时跟随且允许写源分支（有效 scope 仍取 Token ∩ MountProfile ∩ Space ACL 交集） | `allowed_scopes` 会加入写权限范围 |
| `fork` | 空间 `Read`（`ensure_space_access(Read)`） | 基于源分支当前 `head_local_seq` 创建**独立私有分支** | **立即在 DB 创建新分支** `fork-<agent>-<6hex>` 并把 `branches.owner_principal_id` 设为挂载者！ |
| `overlay` | 空间 `Read` 即可建私有分支写（无空间 Write 也可覆盖自己的私有分支） | 基于源分支 COW 私有覆盖分支，读时合并源分支 | **立即在 DB 创建新分支** `overlay-<agent>-<6hex>` 并设属主！ |

  - `identity_policy = "persona_transfer"`：要求当前 Token 的 `auth.persona_transfer_authorized == true`，否则报业务错误码 **`POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED`**。UI 默认选中 `provenance_preserve`（保留亲历来源，`provenance_preserve` 横幅格式如 `[经历来源: agent:alpha;非当前智能体亲历]`），选 `persona_transfer` 时弹 L2 确认框解释"将以接收者人称重述来源经历，仅适用于确有授权的人设迁移场景"，并在未获授权时给出明确提示。
  - `revoke`：传 `mount_id`（`mh_...`）或 `mount_profile_id`（`mprof_...`）撤销，撤销后由于权限与 epoch 校验即时失效（ADR-004）。

```text
┌─ 挂载与 B 视角模拟器 · agent-alpha ────────────────────────────────────────────────────────────────
│ [Scope Banner] 空间: agent-alpha (属主: usr:alice) | 当前操作身份: usr:alice | scopes: read,write,grant │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ [Tab 1: 挂载配置与授权]  [Tab 2: ★ A/B 视角对比模拟器（并排实测）]  [Tab 3: 已签发挂载与撤销]         │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Tab 2 主界面（默认进入即自动跑一组只读对比，或一键运行）:                                            │
│                                                                                                    │
│ 对比基准 Query: [ 我去年住在哪里，现在住在哪里？                                   ] [▶ 运行 A/B 对比] │
│                                                                                                    │
│ ┌─ 左列：基准视角 A（属主 Agent A 直接读本空间） ────┐  ┌─ 右列：接收方视角 B（通过挂载读取） ─────┐ │
│ │ 身份: [usr:alice (Token 当前身份) ▾]              │  │ 身份 Token:                            │ │
│ │ 读取方式: (•) 直接指定 space_id  ( ) 用 Mount     │  │  [粘贴 B 的 API Key / JWT（仅存内存）]  │ │
│ │ 挂载参数:                                         │  │  [或选已保存的测试身份连接预设 ▾]      │ │
│ │  模式: [live_ro ▾]  ref/branch: [main]            │  │ 挂载方式:                              │ │
│ │  identity_policy: [provenance_preserve ▾]         │  │  (•) MountProfile URL 模式             │ │
│ │  budget_tokens: [2000]   token_budget: [2000]     │  │    MountProfile: [mprof_abc… (live_ro)▼]│ │
│ │  ( ) snapshot  ( ) live_ro   (快速切换按钮)        │  │  ( ) 显式 mount_id 参数 (mh_...)        │ │
│ │                                                   │  │                                        │ │
│ │ 预览配置（不会写入源空间）:                        │  │ 实际调用: memtrace_context / recall    │ │
│ │  space_id=019b…, scope 收窄提示: 无额外收窄        │  │ 携带 mount_profile_id / URL 锁定作用域 │ │
│ └───────────────────────────────────────────────────┘  └────────────────────────────────────────┘ │
│                                                                                                    │
│ ┌─ A 视角输出摘要 ──────────────────────────┐  ┌─ B 视角输出摘要 ─────────────────────────────┐ │
│ │ 召回 8 条 · used 1100/2000 tok · partial=F │  │ 召回 6 条 · used 1450/2000 tok · partial=F   │ │
│ │                                          │  │                                              │ │
│ │ ● lives_in = "上海" (score .92)          │  │ ● lives_in = "上海" (score .89)              │ │
│ │   experiencer_id: agent:alpha            │  │   experiencer_id: agent:alpha  [亲历者仍是A] │ │
│ │   正文: "现居上海"                        │  │   注入正文带横幅:                             │ │
│ │                                          │  │   [经历来源: agent:alpha;非当前智能体亲历]   │ │
│ │ ● episode: "我上周搬到了上海"             │  │ ● episode: "我上周搬到了上海"                │ │
│ │   (无跨主体横幅 / 当前身份即 experiencer) │  │   experiencer_id: agent:alpha               │ │
│ │                                          │  │   [差异仅 1 处: 多出身份边界横幅] [看 diff]  │ │
│ │                                          │  │                                              │ │
│ │ [✓ 已隐藏 2 条 confidential 私有项]      │  │ ⚠ 对比发现: 左列有的 2 条记忆在 B 视角缺失！  │ │
│ │                                          │  │    → 原因排查: [过滤配置?] [B 无权限?]        │ │
│ └──────────────────────────────────────────┘  └──────────────────────────────────────────────┘ │
│ 差异分析条:  共同召回 6 条 | 仅 A 可见 2 条 | 仅 B 可见 0 条 | B 侧新增溯源横幅 6 条                 │
│                                                                                                    │
│ ┌ 给 Agent B 宿主的一键接入配置（当存在 MountProfile 时展示） ──────────────────────────────────────┐ │
│ │ Endpoint URL: https://memtrace.internal/mcp/mounts/mprof_abc…                  [复制 URL]          │ │
│ │ mcp_config JSON (与 memtrace_mount create 返回的 mcp_config 结构一致):                            │ │
│ │ { "mcpServers": { "memtrace-alpha": { "type": "http", "url": "https://…/mcp/mounts/mprof_abc…" } } }│ │
│ │                                                                                 [复制 mcp_config] │ │
│ │ [x] 附带宿主身份边界提示建议（Batch C 实测建议：提示模型注意 [经历来源:…] 横幅，避免把来源主体当自 │ │
│ │     己。本地 3B 小模型未加提示锚定时曾把 A 的经历误认为自身，加锚定后回答正确。）                    │ │
│ └──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

**Tab 1（创建挂载配置）与 Tab 3（管理撤销）说明**：
- 创建表单：空间引用列表 `space_refs`（每行 `space_id`、模式下拉五选一、`ref_name` 分支名或 `commit_id` 固定点，仅 `snapshot` 建议填 `commit_id`；选 `fork`/`overlay` 时**黄色警告：创建会立即生成新的私有分支**）；`ttl_seconds`（滑块 1 分钟–1 年，默认 86400）；`budget_tokens`（≥128）；`identity_policy`；名称 `name`。
- 提交调用 `memtrace_mount(action="create", ...)`，成功后展示返回的 `mounts[]`（含 `mount_id`）、`mount_profile_id`、`endpoint_url` 与 `mcp_config`（直接复用接口返回的 `mcp_config` JSON 字符串，前端不自己拼 URL 防拼错）。
- **安全提示**：`MountProfile` 的 `mprof_...` ID **不是密码**（ADR-004 与源码注释），UI 复制链接时提示"接收方仍需持有具备对应 Space 权限的 OAuth Token / API Key 才能通过鉴权；`MountProfile` 只是锁定默认空间/模式/预算，不会绕过 Token 权限，也不会放大接收者权限"。
- **B 视角模拟器的身份切换诚实说明**：
  - 若当前只登录了一个 Token（`usr:alice`），用同一 Token 模拟 B 只能测 `mount_profile_id` / `mount_id` 对空间与模式的收窄效果，**测不出"B 的 principal 在 RLS 层看不到某些行"或"Token scope 交集变窄"的效果**。
  - 因此右栏提供「粘贴 B 的测试 Token（仅内存保存，关页即清）」或「选择预配置的连接 B」选项，用 B 的真实 Token 发请求——这样测出的才是 B 的真实视角。
  - **严禁**前端伪造请求头假装 B 身份去调普通接口（引擎只认 Authorization 里的已验证 principal）。
- **避免用 `fork`/`overlay` 做"随手点一下"模拟**：因为这两种模式 `create` 会真实在数据库建新分支（`mount.rs:193-225`），如果模拟器每次对比都新建一个 profile，会在左树「分支」下堆积大量垃圾私有分支。因此 A/B 对比模拟器的快捷模式切换只提供 **`live_ro` 与 `snapshot`** 两种只读挂载对比（如需临时对比可用显式 `space_refs` 创建短 TTL `ttl_seconds=60` 的一次性 profile 或用完立即 `revoke` 并清理提示；`fork`/`overlay` 只在用户显式确认创建挂载时使用）。
- **权限与授权管理**：空间成员 `grants`（`POST /v1/spaces/{space_id}/grants` body `{"principal":"...","scopes":["memory:read"]}`，需 `memory:grant` 或属主权限）。注意：当前没有"列出某空间已有全部 grants 成员"的接口（`inspect effective_access` 只返回当前调用者自己），所以 Tab 1 的"当前空间授权列表"需 GAP-06（只读授权列表接口）；`POST /grants` 提交后提示成功并刷新列表。

---

### P07 冲突集、审批提案与技能治理审批台

这是源码级调研后**结构上做最关键修正**的一个页面：MemTrace 里"待人工裁决的东西"实际分存在**两张不同的表**里，行为也完全不同，必须分两个队列 Tab 展示，不能混为一谈：

1. **冲突集 `conflict_sets`**（成员在 `conflict_members`）：
   - 现有工具 `memtrace_conflict`：
     - `action="list"`（可选 `space_id`）：返回 `{"conflicts":[{"conflict_id","status","space_id","policy_reason_code","resolution_note"?}],"resolved":false}`——SQL `LIMIT 100`（每空间），**不返回成员值，也不返回 proposals**（`ops.rs:481`）。
     - `action="get"` 传 `conflict_id` + `space_id`：只返回该 `conflict_sets` 行的 `conflict_id, status, policy_reason_code, resolution_note`（`ops.rs:516-522`），**也不返回 `conflict_members` 成员列表**！
     - `action="resolve"`（走 `resolve_conflict_set`，`ops.rs:723-820`）：需 **`memory:write` + 空间 Write**，参数 `conflict_id`（必填 UUID）、`space_id`（必填 UUID）、`resolution`（字符串，默认 `"defer"`）、可选 `rationale`（默认 `"resolved via memtrace_conflict"`）、可选 `edited_content`（字符串）。
       - `resolution = "defer"`：什么都不改，直接返回 `{"conflicts":[{"conflict_id":cid,"status":"open"}],"resolved":false}`；
       - `resolution = "accept_edit"`：**必须同时传 `edited_content`**（否则代码里 `if let Some(txt) = &edited` 不成立，会什么都不写！但仍然往下走把 `conflict_sets.status` 更新为 `'resolved'`！**这是一个源码级高危坑：如果只传 `resolution="accept_edit"` 而漏传 `edited_content`，冲突会被标记为 resolved 却没有产生任何新事实！**——前端必须强制校验 `accept_edit` 时 `edited_content` 非空，并在 GAP-09 建议后端把缺 `edited_content` 改为返回参数错误）；
         若正确传了 `edited_content`，内部会生成一条 `corrected` 新事实（`confidence=0.95`、`trust_tier=owner_verified`、注意 `object_value` 被写成 `Value::String(txt)` 字符串类型），并在随后的 commit 中把冲突成员涉及的 `assertion_id` 写入 `state="retracted"`、`revision_id=None` 的撤回事件；
       - 其他非 `defer`/`accept_edit` 字符串：`resolution == "keep_scoped_both"` → 所有冲突成员 `state="active"`；除上述值外的合法枚举值（`resolution` 在 Schema 中已有 5 值枚举 `"accept_a"`/`"accept_b"`/`"keep_scoped_both"`/`"accept_edit"`/`"defer"`，公开 `execute_tool` 入口已由 Schema 拦截未知字符串；落到这里的合法值为 `"accept_a"`、`"accept_b"`）都走 `chosen_idx = (resolution == "accept_b") ? 1 : 0` 分支：把 `ORDER BY cm.stance DESC, cm.revision_id` 排序后的第 `chosen_idx` 个成员设为 `active`、其余设为 `superseded`！
         - 因为 `'proposed_value'`（首字母 `p`）字典序大于 `'incumbent_value'`（首字母 `i`），`stance DESC` 下索引 0 通常是 `proposed_value`，索引 1 通常是 `incumbent_value`（中间若混有 `'counter_evidence'` 因 `'c'` 排最后不影响前两位，但多个 `proposed_value` 时顺序还受 `revision_id` 影响）——**命名 `"accept_a"`/`"accept_b"` 极容易让人把 A/B 理解反，而传错字符串后端还不报错静默选一个**！
   - **UI 防呆设计（硬性要求）**：
     - 前端**绝不向用户展示 `accept_a` / `accept_b` 按钮文字**；
     - 确认弹窗直接显示**具体选中的 `revision_id`、具体值、`stance` 标签、将激活它 (`state='active'`) 并将哪些 `revision_id` 置为 `superseded`**；
     - 提交时按选中项映射对应字符串，同时在 GAP-03 中把「后端给 `resolution` 加严格枚举校验（拒绝未知字符串）并支持显式按 `revision_id` 指定保留项、补 `conflict_members` 详情返回」列为高优先级修复项，防止任何其他客户端误用。

2. **审批提案 `proposals`**（表字段：`proposal_id`, `status` ∈ `pending|approved|rejected|applied|expired`, `kind`, `target_branch_id`, `base_commit_id`, `payload` jsonb, `diff` jsonb, `created_by`, `created_at`）：
   - 代码中已核实的 `kind` 有：
     - `'activate_rule'`（`facts.rs:966`：写入规则候选时自动创建，`payload={"procedure_version_id": pv_id, "procedure_id": proc_id}`）；
     - `'promote_procedure'`（`ops.rs:320`：固化时建议晋升技能，`payload` 含 `procedure_version_id`、`min_root_verified`、`current_helpful_roots`）；
     - `'procedure_candidate_draft'`（`ops.rs:322`）；
     - `'branch_merge'`（`branch.rs:179`：分支合并有冲突时创建，`payload` 含 `source_branch_id`、`target_branch_id`、`events`、`diff`）。
   - `memtrace_conflict` 对 proposals 的操作：
     - `action="get"` 传 **`proposal_id` + `space_id`**：返回 `{"conflicts":[{"conflict_id": proposal_id（注意键名是 conflict_id 但装的是 proposal_id！）, "status", "kind", "payload", "diff"}],"resolved":false}`（`ops.rs:546-549`）；
     - `action="approve"` / `action="reject"`：**需 `memory:policy` scope**，必填 **`proposal_id`**（不是 `conflict_id`！`ops.rs:562-564`），可选 `space_id`（不传时服务端 `find_proposal_space` 自动找，但 UI 已知 `space_id` 建议显式传以减少一次查询）。`approve` 对 `activate_rule` 等提案会联动更新 `procedure_versions` 状态并写 commit 与审计，返回 `{"conflicts":[{"conflict_id": proposal_id, "status":"applied"}], "resolved": true}`（`ops.rs:720`）。
   - **最大现状缺口**：`memtrace_conflict(action="list")` **只查 `conflict_sets`，完全不列 `proposals`！** 如果不新增一个 `proposals` 列表接口，开发者在控制台里**根本看不到有哪些 `pending` 的 `activate_rule` 或 `branch_merge` 提案等着审批**，只能手工粘贴别人给的 UUID 去 `get`。因此 **GAP-03（提案 `proposals` 列表与冲突成员详情接口）是 P1 治理闭环的 P0 级前置接口**（建议在 P0 后端接口补齐时顺手一起做，工作量很小）。

**P07 线框图**：

```text
┌─ 冲突与治理审批台 · agent-alpha ───────────────────────────────────────────────────────────────────
│ [Scope Banner] 空间: agent-alpha | 分支: main | 当前身份: usr:alice | 权限: read,write,policy ✓可审批 │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ 队列切换:                                                                                          │
│  [① 冲突集 conflict_sets (open: 3)]   [② 审批提案 proposals (pending: 5) ★技能晋升/规则激活/合并冲突]│
│                                      [③ 固化触发 consolidate]   [④ 程序技能库与绑定预检]              │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ 以 Tab ②「审批提案」为例（其余 Tab 结构复用列表+右侧审批抽屉模式）:                                  │
│ 筛选: 状态 [pending ▾]  类型 [全部 kind ▾ (activate_rule / promote_procedure / branch_merge / ...)]│
│ 搜索: 按 proposal_id 粘贴直达 [____________________]  [查询]                                        │
│                                                                                                    │
│ 左：提案列表 (380px)                    │ 右：审批详情抽屉（选中一行时显示）                       │
│ ┌─────────────────────────────────────┐ │ ┌──────────────────────────────────────────────────────┐ │
│ │ ● [activate_rule]         pending   │ │ │ proposal_id: 019d…771a   [复制]   kind: activate_rule │ │
│ │   规则: always-verify-before-pay    │ │ │ 状态: ● pending  创建者: agent:alpha  创建: 10分钟前  │ │
│ │   风险: state_changing  3分钟前      │ │ │ target_branch: main  base_commit: #128               │ │
│ ├─────────────────────────────────────┤ │ ├─ 提案载荷 payload ───────────────────────────────────┤ │
│ │ ○ [promote_procedure]     pending   │ │ │ procedure_id: 019c…01   procedure_version_id: 019d…77│ │
│ │   技能: refund-flow v4  经验证 8 次 │ │ │ (从 payload 字段直接取；若 base_commit_id 落后当前分支│ │
│ │   helpful 12 / harmful 0  1小时前   │ │ │  HEAD，显示黄色提示：分支已有新提交，注意基线差异)     │ │
│ ├─────────────────────────────────────┤ │ ├─ 关联程序详情（用 procedure_version_id 查询渲染）─────┤ │
│ │ ○ [branch_merge]          pending   │ │ │ 名称: always-verify-before-pay  版本 v3              │ │
│ │   exp/pay-fix → main 有 2 处冲突    │ │ │ kind: rule   status: candidate (未激活)              │ │
│ │   由 usr:alice 发起        2小时前   │ │ │ risk_tier: ⚠ state_changing  origin_trust: verified  │ │
│ └─────────────────────────────────────┘ │ │ target_role: any                                       │ │
│  已加载 20 条 · [加载更多]              │ │ 规则 rule JSON: { "when": ..., "then": ... } (只读)    │ │
│                                         │ │ [查看 workflow 步骤树(若是 workflow)]                    │ │
│                                         │ ├─ 工具绑定实时预检 (调 memtrace_procedure check_binding)─┤ │
│                                         │ │ 宿主工具清单: [粘贴/导入 JSON tool_manifest]            │ │
│                                         │ │ binding_status: compatible ✓   missing_capabilities: []│ │
│                                         │ │ 映射工具: search_order → host_search_orders 等         │ │
│                                         │ │ 提示 notes: (非 active 时提示尚未注入激活上下文)        │ │
│                                         │ ├─ 来源血缘与证据 ─────────────────────────────────────────┤ │
│                                         │ │ derived_from_revision_ids: 3 条 [点击查看溯源 P03]     │ │
│                                         │ │ derived_from_episode_ids:   5 条 [查看原始情景]        │ │
│                                         │ ├─ diff 变更对比（若 payload/diff 非空）──────────────────┤ │
│                                         │ │ before: (当前无此规则 / 旧版本摘要)                    │ │
│                                         │ │ after:  新增规则内容 (绿色新增高亮；缺数据不画全删)    │ │
│                                         │ │ 审批意见/理由 note: [_______________________________] │ │
│                                         │ │ [✓ 批准并激活 (approve, L2)]  [✗ 拒绝 (reject, L2)]    │ │
│                                         │ │ * 需 Scope: memory:policy（当前已具备 ✓）               │ │
│                                         │ │ * 批准后将写入新 commit 并把程序状态置为 active（若      │ │
│                                         │ │   activate_rule / 对应动作），同时写 audit_log 审计。   │ │
│                                         │ └──────────────────────────────────────────────────────┘ │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Tab ① 冲突集（选中 open 冲突时右侧抽屉）:                                                          │
│  冲突 conflict_id: 019c…88 · policy_reason_code: single_slot_value_mismatch · slot: city           │
│  按 stance 分组并排对比成员卡片（来自补全的 GAP-03 成员接口）:                                       │
│   [现任值 incumbent_value]          vs   [提议值 proposed_value]        [反证 counter_evidence]      │
│   "杭州" rev 019c…11  conf 0.90          "上海" rev 019c…91  conf 0.85    …                         │
│   valid: 2026-05-01…                    valid: 2026-11-10…              …                         │
│   证据: 2 条 quote 高亮                  证据: 3 条 quote 高亮                                      │
│  处理动作 (L2 确认，需 memory:write + 空间写权限):                                                   │
│   ( ) 保留提议值 "上海" (rev 019c…91) → 激活它，其余成员置 superseded                                │
│   ( ) 保留现任值 "杭州" (rev 019c…11) → 激活它，其余成员置 superseded                                │
│   ( ) 两者在不同 scope 下均保留 keep_scoped_both（弹窗说明所有成员均置 active）                     │
│   ( ) 手动修订 accept_edit: [新值文本输入框____________________] (非空强校验！)                     │
│   理由 rationale: [_____________________________________________________]  [确认裁决]              │
└────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

**其他子 Tab 的接口映射**：

- **Tab ③ 固化触发 `consolidate`**（调用 `memtrace_consolidate`，`ops.rs:26-47` 核实）：
  - 入参：`space_id`（必填）、`branch_id`（可选，默认默认分支）、`mode`（`dry_run` / `propose` / `commit`，默认 `propose`）、`target`（Schema 允许 `space|branch|session|time_window`）与 `kinds`（数组，默认 `["observations","profiles","procedures","dedupe","hierarchy"]`，代码中 `kset` 按 `observations`、`profiles`、`procedures`、`dedupe`、`hierarchy` 检查执行）。
  - **三种 mode 的真实行为与权限（必须写进 UI 按钮说明，源码已核实）**：
    - 入口统一要求 **`memory:write` scope + 空间 Write 权限**（`ops.rs:27,31`）——**连 `dry_run` 预演也要求 `memory:write`**，只读用户看到按钮全部置灰并提示原因；
    - `mode="dry_run"`：走 `consolidate_preview`，返回 `{"status":"dry_run","proposal_ids":[],"summary":...}`，**纯预览不写业务数据**（这是唯一无副作用的预览方式！UI 的「预演」按钮只能调 `dry_run`，绝不能把 `propose` 当预演！）；
    - `mode="propose"`：调 `run_consolidation(..., do_commit=false)` 生成 `proposal_ids` 和 `summary`（`observations_written`、`profiles_updated`、`procedure_candidates`、`dedupe_links`、`dirty_summaries_recomputed`、`mode_commit`）。**源码警示（`ops.rs:329-335`）**：`kinds` 里含 `"dedupe"`（`link_exact_duplicates`）和 `"hierarchy"`（`recompute_all_dirty_collections`）时，这两步**在 `propose` 模式下也会实际执行写操作**（不受 `commit_now` 门控）！因此 UI 上 `propose` 按钮必须标 L2 确认并写明"将生成治理提案；其中去重链接与层级摘要重算会立即生效写入"，同时在 GAP-09 建议后端修正 `propose` 使所有写副作用一致受 `commit_now` 或显式确认控制；
    - `mode="commit"`：`do_commit=true`，直接提交固化结果（L2/L3 确认，显示摘要统计）。
- **Tab ④ 程序技能库与绑定预检**：
  - `memtrace_procedure` `action` ∈ `match`（按 query 匹配技能并返回绑定情况）、`get`（获取单个程序/版本详情，入参传 `procedure_id` 或 `procedure_version_id` 以 Schema 为准）、`check_binding`（对给定 `tool_manifest` 做绑定检查）、`report_run`（上报一次程序运行结果：需额外 `memory:write` scope，入参 `run_report: {task_run_id, procedure_version_id, outcome}`，`outcome` 为 `success`/`failure`/其他 → 引擎映射 `helpful`/`harmful`/`neutral` 反馈，`proc.rs:175-184`）。
  - `build_binding_entry`（`proc.rs:343-349`）返回的 `binding_report` 项字段为 `procedure_version_id`、`status`（即 binding_status 四态）、`mapped_tools: [{capability, tool_name}]`、`missing_capabilities`、`notes`——右栏「工具绑定实时预检」直接消费这些精确字段，无需前端自己解析 `rule` 文本猜工具名。
  - **`skill://` URI 与只读预览**：程序技能在 MCP 中暴露的不可变资源 URI 格式为（`mcp_handler.rs:268,359,527-531` 核实）：
    - 当前版本：`skill://spaces/{space_id}/{name}/SKILL.md`；
    - 指定版本：`skill://spaces/{space_id}/skills/{name}/versions/{version}/SKILL.md`；
    - UI 在详情抽屉提供这两个 URI 的**一键复制**（方便写进 Agent 配置或文档引用）；
    - **安全只读预览**：优先通过 `memtrace_procedure(action="get")`（可带 `include_content`，若 Schema 支持；前端经 `POST /v1/tools/memtrace_procedure` 调用）获取内容文本，在「SKILL.md 预览」面板中默认以**纯文本 `<pre>` 转义显示**；如果渲染 Markdown，必须使用禁用原始 HTML 的渲染器并做链接 `http(s)` 协议白名单（防 `javascript:` 链接与存储型 XSS——参考 CloudBeaver XSS 教训），绝不直接 `dangerouslySetInnerHTML` 注入未经消毒的内容。

---

### P08 分支 Git 式工作台与提交历史

**基于源码核实的 `memtrace_branch` 各动作契约（`branch.rs:41-259`）**：

| action | 必填/可选参数 | 权限检查（源码精确位置） | `dry_run` 支持情况 | 返回结构与注意事项 |
| --- | --- | --- | --- | --- |
| `fork` | `space_id` 必填；可选 `branch_id`（源分支，默认 default）、`new_branch_name`（默认 `fork-<8hex>`）、`commit_id`（指定分叉 commit）或 `local_seq` | `ensure_space_access(Read)`（`branch.rs:48`） | 不涉及（本身只建新分支不动源分支） | `{"action":"fork","status":"completed","branch_id":new_branch,"commit_id":...}` |
| `tag` | `space_id`、`tag_name` 必填；可选 `branch_id`、`commit_id`（默认 HEAD） | `ensure_space_access(Write)`（`branch.rs:79`） | 不涉及 | **标签不可变**：同名 tag 指向不同 commit 时报 **`MTX-TAG-IMMUTABLE`**（`branch.rs:112`），UI 捕获此码提示"标签已存在且不可移动，请换新标签名" |
| `diff` | `space_id` 必填；可选 `branch_id`（左/源）、`target_branch_id`（右/对比） | `ensure_space_access(Read)`（`branch.rs:127`） | 天然只读 | `{"action":"diff","status":"completed","branch_id":left_b,"diff":diff,"conflicts":conflicts}`；注意代码 `compute_branch_diff(auth, sid, right_b, left_b, None)` 的参数顺序是 `(target, base)`，UI 标签写清"对比方向：左 `{left}` ↔ 右 `{right}`"并以返回 `diff` 为准展示 |
| `merge` | `space_id` 必填；可选 `branch_id`（源分支）、`target_branch_id`（目标分支）、**`dry_run`（默认 `true`！）**、`expected_target_commit_id`、`message` | `ensure_space_access(Read)` + **`ensure_branch_write_access`（目标分支写权限，且在 `dry_run` 之前就检查！`branch.rs:140-149`）** | **支持，且默认就是 `true`（不传即预演）** | 四种 `status`：① `dry_run`；② `conflict`（`expected_target_commit_id` 与当前目标 HEAD 不符）；③ `approval_required`（**有合并冲突，自动创建 `proposals` `kind='branch_merge'`，返回 `proposal_id`**）；④ `completed`（无冲突已提交，**注意返回的 `branch_id` 是源分支 `src_branch` 而不是目标分支！`branch.rs:210`**——UI 跳转目标分支时请使用用户选的目标分支 ID 或 `commit_id` 查询，勿盲用返回 `branch_id`） |
| `revert` | `space_id`、`commit_id` 必填；可选 `branch_id`（默认 default，且 `commit_id` 必须属于该 `branch_id`，否则 not_found） | `ensure_space_access(Write)`（`branch.rs:215`） | **不支持！代码不读 `dry_run`，调用即真实提交补偿 revert commit（`branch.rs:214-251`）** | 返回 `{"action":"revert","status":"completed","branch_id","commit_id"}`；实现是把分支在该 commit 前的状态差异以补偿事件重新提交，不改写历史 |
| `rebase` | `space_id`、`branch_id`（待变基分支）必填；可选 `target_branch_id`（目标分支） | `ensure_space_access(Write)`（`branch.rs:254`） | **不支持！调用即执行 `rebase_branch`（`branch.rs:257`）** | UI 绝不提供伪"dry_run 预演"按钮，改为强确认 L3 弹窗并先展示与目标分支的 `diff` 供参考 |

**页面线框**：

```text
┌─ 分支与提交历史 · agent-alpha ─────────────────────────────────────────────────────────────────────
│ [Scope Banner] 空间: agent-alpha | 当前分支: main (default) | head_commit: #128 (019c…4f2a)          │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ [Tab 1: 提交历史时间线]   [Tab 2: ★ 分支对比与合并工作台 (diff / merge)]   [Tab 3: 分支列表与标签]    │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Tab 1: 提交历史 (inspect kind="history")                                                           │
│ 分支筛选: [main ▾ (全部/指定 branch_id)]   加载条数: [50 ▾]   关键词过滤 reason: [__________]        │
│                                                                                                    │
│  ○ #130 local_seq=130 (space_seq=412)  2026-12-26 12:30  [冲突解决 conflict.resolve]                │
│  │   reason: resolve conflict keep_proposed   branch: main  commit_id: 019d…a1 [复制]               │
│  │   [以此为基点 fork 新分支]   [查看回滚影响 rollback_impact]   [Revert 此提交 (L3, 需 Write)]      │
│  ● #129 local_seq=129                  2026-12-26 12:12  [规则提案 rule.propose]                    │
│  │   reason: propose rule candidate                                                                 │
│  ○ #128 (分支 HEAD / tag: v0.9-rc1) 2026-12-26 11:58  [事实写入 fact.write]                         │
│      reason: user correction on lives_in                                                            │
│  ── [加载更多历史] ──   (提示: 提交哈希链 prev_hash / batch_hash 由引擎维护，不可篡改)               │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Tab 2: 分支对比与合并                                                                              │
│ 源分支 [exp/memory-v2 ▾] (branch_id: 019c…b2) ──合并到──▶ 目标分支 [main ▾] (branch_id: 019b…01)     │
│ [① 运行预演 (merge, dry_run=true, 默认)]   [查看分支 diff (action=diff)]                             │
│ ┌ 预演结果 ─────────────────────────────────────────────────────────────────────────────────────┐ │
│ │ status: dry_run  (未写入任何数据；注意执行 merge 预演也需目标分支写权限)                        │ │
│ │ 对比摘要: 新增 active 断言 4 条 · 状态变更 2 条 · 无冲突 ✓                                      │ │
│ │ ┌ 变更明细 (绿=新增/激活, 红删除线=撤回/superseded, 黄=状态变化 before→after) ─────────────────┐ │ │
│ │ │ + lives_in: 用户/张三 → "苏州"   [active]   (revision 019d…01)                              │ │ │
│ │ │ ~ 偏好温度: 24 → 22                        (assertion 019b…44)                              │ │ │
│ │ │ 无关上下文节点灰显淡化展示……                                                             │ │ │
│ │ └─────────────────────────────────────────────────────────────────────────────────────────────┘ │ │
│ │ commit message: [merge exp/memory-v2 into main                        ]                        │ │
│ │ expected_target_commit_id (乐观锁): 019c…4f2a [锁定当前目标 HEAD] (防止预演后别人先改了 main)   │ │
│ │ [✓ 执行合并 (dry_run=false, L2 确认)]  * 若执行时分支已被他人推进，将返回 status=conflict 并提示刷新 │ │
│ └────────────────────────────────────────────────────────────────────────────────────────────────┘ │
│                                                                                                    │
│ 若预演/执行返回 conflicts 非空 (status="approval_required"):                                        │
│ ┌ ⚠ 存在合并冲突，已自动创建合并审批提案 ────────────────────────────────────────────────────────┐ │
│ │ 服务端已生成 proposal_id: 019d…e88 (kind: branch_merge, status: pending)                       │ │
│ │ 冲突条目: 2 条（展示 conflict 差异）                                                           │ │
│ │ [前往「冲突与审批台 → 审批提案」处理此提案 →]  (深链带 &proposal_id=019d…e88 直达详情)          │ │
│ └────────────────────────────────────────────────────────────────────────────────────────────────┘ │
└────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

**`rollback_impact` 使用细节**（`ops.rs:964-990` 核实）：
- 调 `memtrace_inspect` `{"kind":"rollback_impact","space_id":sid,"commit_id":cid,"branch_id":bid?}`，返回 **`records`** 为 `local_seq` 大于目标 commit 的后续提交列表，每项 `{commit_id, branch_id, local_seq, reason, will_be_superseded_by_compensation: true}`。
- **空数组歧义**：如果传入不存在的 `commit_id` 或空 UUID，SQL 查不到 `base_ls` 会**返回空 `records: []` 而不报错**（`ops.rs:975-985`）——所以 UI 必须先确认该 `commit_id` 确实存在于已加载的提交列表中（或后续 GAP 接口校验存在性），否则会把"输错 commit_id"误显示成"该提交之后没有任何后续变更、回滚无影响"。

**补充小缺口**：`inspect history` 在 SQL 里查了 `author_principal_id` 但没放进返回 JSON（`ops.rs:907-911`），导致提交时间线上暂时没法直接显示"谁提交的"——列入 GAP-04 补 `author_principal_id`（以及建议顺手补 `actor_agent_id`、`parent_commit_id` 以绘制分支分叉连线）。

---

### P09 `.mtrace` 导入导出向导（迁移记忆库）

**设计目标**：让"把一个智能体不断演化好的记忆打包迁移到新环境、再挂给新智能体"这件事在网页上安全可落地，同时把现有 REST/工具中不适合浏览器直接串联的环节用最小后端补充接口解决。

**已核实的底层事实**：
- `memtrace_transfer` 支持 `action` ∈ `export_plan | export | import_plan | import`：
  - `export`：返回 `status:"completed"`、`download_url`、`manifest`、`report{local_path, package_sha256, ...}`；对应下载接口 **`GET /v1/exports/{name}` 在 `auth_middleware` 保护之下**（`http.rs` 路由与 Batch C 实测）——**裸 `<a href="download_url">` 不带 Authorization 会 401**；且后端 `import_plan` 内部下载器去拉需要 Bearer 的 `download_url` 也会 401（Batch C 已实测）；
  - `import` 非 dry-run 必须带 **`import_plan_id` + `plan_hash`**（两阶段原子导入设计，见 [ADR-006](../architecture/adrs/ADR-006-mtrace-logical-bundle-atomic-import.md)），返回 `status:"completed"`、`report.target_space_id`、`report.vector_restore{mode:"reuse_vectors"|..., reembed_items, llm_extract_calls}`；
  - 跨实例导入的程序技能默认落 **`status='candidate'`（不自动激活）**（Batch C 实测确认）——必须在导入完成页和确认弹窗显著提示"导入的技能不会自动生效，需在目标侧审批激活后才能注入上下文"，防止用户导入后以为技能已经能用（也符合 ADR-005 程序性边界与晋升原则）；
  - 若服务端未注册 transfer service，`execute_tool` 会返回业务错误码 **`MTX-NOT-CONFIGURED`**（"transfer service not registered"，`engine.rs:129-132`）——页面加载时应探测能力，遇到此错误码显示**友好的灰色降级横幅**「当前实例未启用 `.mtrace` 迁移服务（transfer service 未注册）。请在服务端配置迁移存储/密钥后重试」，而不是弹一个红色未知异常堆栈。

**页面线框**：

```text
┌─ 记忆迁移 (.mtrace 逻辑包) ────────────────────────────────────────────────────────────────────────
│ [Scope Banner] 连接: prod-internal → 新环境 stg-west (可在顶栏切换目标连接)                         │
│ 能力状态: ✓ transfer 服务已就绪 (若未配置则此处显示 MTX-NOT-CONFIGURED 说明横幅)                   │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ [📤 导出记忆包 Export]   [📥 导入记忆包 Import（四步向导）]                                        │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Export 页:                                                                                         │
│  1. 来源空间 *: [agent-alpha ▾]    分支: [main ▾]   导出范围: [完整逻辑包 ▾]                        │
│  2. [① 生成导出计划 export_plan] → 展示预估条目数/体积/包含的集合与技能数（只读计划）               │
│  3. [② 执行导出 export] (需 Scope: memory:export)                                                   │
│     完成后显示: package_sha256: sha256:9f2a…  [复制哈希]  manifest 条目摘要                         │
│     [⬇ 下载 .mtrace 到本地] ← 前端用 fetch(download_url, {headers:{Authorization:`Bearer ${token}`}})│
│        拉取为 Blob 后触发浏览器保存（绝不用裸 <a href>，避免 401！）                                 │
│  提示: 下载的文件名为服务端返回的安全名称，本地保存后请核对 SHA-256 哈希。                          │
│                                                                                                    │
│ Import 四步向导弹窗/整页:  [① 选择文件] ──▶ [② 安全预检 import_plan] ──▶ [③ 确认导入] ──▶ [④ 完成] │
│                                                                                                    │
│  Step ① 选择文件:                                                                                  │
│  ┌──────────────────────────────────────────────────────────────────────────────────────────────┐ │
│  │      将 .mtrace 文件拖到此处，或点击 [选择本地 .mtrace 文件] 上传                              │ │
│  │      (支持浏览器直传到服务端临时区，最大 500MB 可配置；显示上传进度条与分片/流式状态)          │ │
│  └──────────────────────────────────────────────────────────────────────────────────────────────┘ │
│  上传成功 → 服务端返回安全句柄 upload_id / 服务端临时文件引用 (不接收客户端任意服务器路径，防路径遍历)│
│  高级折叠项: 仅限服务端本地已有包路径导入（管理员专用，需显式开启并校验允许目录前缀，防 ../../ 遍历） │
│                                                                                                    │
│  Step ② 安全预检报告 (调用 memtrace_transfer action="import_plan"):                                 │
│  ┌─ 预检检查项 ──────────────────────────────────────────────────────────────────────────────────┐ │
│  │ ✓ 包完整性: package_sha256 校验通过 (sha256:9f2a…b1c)                                        │ │
│  │ ✓ 签名与来源信任: 签名验证通过 / 签名密钥指纹 key_id=…（信任状态按 import_plan 报告展示）     │ │
│  │ ✓ Schema / 本体版本兼容: ontology_version / policy_version 兼容检查                           │ │
│  │ 导入目标: ( ) 新建空间 (推荐，干净隔离)   ( ) 导入到现有空间 [选择目标空间 ▾]                  │ │
│  │ 内容摘要: 情景 Episodes N 条 · 断言修订 M 条 · 实体 K 个 · 程序技能 P 个 · 上下文块 C 个        │ │
│  │ 向量恢复策略 vector_restore:                                                                 │ │
│  │   模式: reuse_vectors (复用原向量) / reembed (需重算嵌入)                                     │ │
│  │   预计重嵌条目 reembed_items: 0     预计 LLM 抽取调用 llm_extract_calls: 0                   │ │
│  │   (若非 reuse_vectors，用黄色提示说明重嵌原因与预计耗时/模型调用开销)                          │ │
│  │ 冲突与跳过策略: 重复内容/哈希冲突跳过数 N；导入批次 import_batch_id 隔离                       │ │
│  │ ⚠ 技能安全默认: 本次导入的 P 个程序技能在导入后将落为 candidate (候选) 状态，不会自动激活注入！│ │
│  │ 记录计划句柄: import_plan_id = imp_019d…    plan_hash = sha256:77aa… (导入时原样回传校验)      │ │
│  └───────────────────────────────────────────────────────────────────────────────────────────────┘ │
│  [上一步]  [② 执行预检]  →  [下一步：进入确认导入 (L2 确认弹窗)]                                    │
│                                                                                                    │
│  Step ③ 确认导入 (L2 弹窗):                                                                         │
│   将向当前连接的目标环境写入新空间/目标空间数据；一次性原子提交（ADR-006）。                        │
│   回传参数确认: import_plan_id = imp_019d…   plan_hash = sha256:77aa…                               │
│   请输入目标空间名后 4 位或输入 IMPORT 确认: [________]  [确认导入 import (非 dry-run)]             │
│                                                                                                    │
│  Step ④ 完成页:                                                                                     │
│   ✓ 导入完成 (status: completed)    目标空间 target_space_id: 019e…77 [打开新空间]                  │
│   向量恢复结果: mode=reuse_vectors, reembed_items=0, llm_extract_calls=0                            │
│   下一步建议（三个快捷按钮）:                                                                       │
│    [① 查看导入的程序技能并申请激活 →] (跳 P07，提示导入技能当前为 candidate)                       │
│    [② 为该空间创建只读 MountProfile 挂给新 Agent →] (跳 P06，预选 live_ro + provenance_preserve)   │
│    [③ 跑一次探针验证导入记忆召回 →] (跳 P04，预选 space_id=target_space_id)                         │
└────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

**对应后端接口补充（GAP-07）**：
- 新增 `POST /v1/imports/upload`（需 `memory:export` 或专用导入权限——建议与 transfer 导入要求的 scope 对齐并在文档 04 明确）：接收流式请求体写入服务端受控临时目录（文件名由服务端生成 UUID，不用客户端文件名拼路径，防 CloudBeaver 类路径遍历），限制最大体积并定期清理过期临时文件，返回 `{upload_id, size_bytes, sha256, server_ref}`（供 `import_plan` 的本地文件参数使用）。
- 下载导出包直接复用现有 `GET /v1/exports/{name}` + 前端 `fetch` 带 Bearer 转 Blob，无需改下载接口（文档 04 给出前端下载封装约定）。
- **不要把带 Bearer 的外部 URL 传给 `import_plan` 让后端去下载**（既会 401，又可能引发后端 SSRF）。所有远端文件通过浏览器下载到本地再上传，或走受控服务端路径白名单。

---

### P10 运维与审计面板（任务队列、索引、路由与审计日志）

**设计目标**：借鉴 Milvus 内置 WebUI（组件与配置观测）+ Attu（Task Queue / Slow Request / Audit Logs 只审写、保留策略、敏感字段脱敏）的思路，让运维人员和 `memory:admin` 安全审计员能看到运行健康度，但**绝不给业务表或审计表任何编辑/删除按钮**。

```text
┌─ 运维与审计（运维模式） ───────────────────────────────────────────────────────────────────────────
│ [Scope Banner] 环境: prod-internal | 当前身份: svc:ops-bot | scopes: memory:admin ✓                 │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ [服务健康] [任务队列 Jobs] [向量与部分 HNSW 索引] [分片路由与 Epoch] [审计日志 audit_log (仅 Admin)] │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Tab [任务队列 Jobs]:                                                                               │
│ 空间筛选: [agent-alpha ▾ / 全部可管理空间(需 GAP-02 聚合)]  状态: [全部 | queued | leased | running │ │
│          | failed | dead_letter | cancelled]   [刷新]   自动刷新: ( ) 关 (•) 每 5s                  │
│ 状态汇总卡: queued 12 | leased 3 | running 2 | failed 今日 4 | dead_letter 1 (红框高亮)              │
│ ┌──────────────┬────────────────────┬──────────┬─────────┬──────────────────────┬───────────────┐  │
│ │ job_id (短)  │ kind               │ status   │ attempt │ lease / run_after    │ checkpoint    │  │
│ ├──────────────┼────────────────────┼──────────┼─────────┼──────────────────────┼───────────────┤  │
│ │ 019d…01a     │ extract_facts      │dead_letter│ 8/8    │ — (最后更新…)        │ {offset: 120} │  │
│ │ 019d…02b     │ embed_episode      │ queued   │ 1/8     │ run_after 12:35:00   │ {}            │  │
│ └──────────────┴────────────────────┴──────────┴─────────┴──────────────────────┴───────────────┘  │
│ [▶ 手动触发一批后台任务处理 (POST /v1/worker/run)]                                                   │
│   * 权限提示: 需要 Scope memory:admin 或 memory:policy（后端 http.rs:358 硬校验）                     │
│   * 执行说明: 同步调用 process_jobs_once("rest-worker", 128)，单次最多处理 128 个任务并返回 {processed:n}│
│   * L2 确认弹窗: 确认在当前实例立即同步处理最多 128 个后台任务？大批量任务可能导致短时 CPU/模型调用峰值。│
│   * 注意: 现有 inspect(kind="job") 不支持 status 过滤、只按 updated_at 倒序取前 limit 条(≤500)，列表│
│     筛选走 GAP-02 精确分页接口；inspect 返回项也建议补 updated_at 字段（GAP-04）。                    │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Tab [向量与部分 HNSW 索引]:  (数据来自 GAP-02 管理只读聚合接口，走只读/管理池查 pg_class/pg_indexes  │
│   并按 space_id 与当前 principal 可管理空间集合过滤)                                                 │
│ 空间 | 索引名 | 关联空间/类型 | 大小 | 状态 (indisvalid/indisready) | 配额使用情况 | 备注             │
│ 提示: 当部分空间向量未建索引或索引失效时，Recall 的 dense 通道可能退化为顺序扫描或召回不全——若 Context│
│ Pack 实验室发现 dense 通道候选异常少，可跳转此处交叉检查对应空间的 HNSW 索引状态与配额限制。          │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Tab [分片路由与 Epoch]:  (来自现有 GET /v1/routing/{space_id} 与 spaces 元数据只读字段)              │
│ 空间 space_id | placement_shard_group | write_epoch | region_epoch | acl_epoch | change_seq | 路由信息│
│ (write_epoch / region_epoch 语义参照 ADR-003，本面板只读展示，不提供在 UI 修改 epoch 的输入框)        │
├────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Tab [审计日志 audit_log]:  (GAP-10 管理只读接口；入口仅对有 memory:admin 的身份显示)                 │
│ 权限与隔离横幅: 本页数据来自防篡改审计表（业务角色 memtrace_app 在数据库层被 REVOKE SELECT）。       │
│ 本接口强制校验 memory:admin，并强制按当前租户 tenant_id 过滤（使用管理员池查询时显式 tenant_id=…）。│
│ 筛选: 时间范围 [最近 24h ▾]  动作 action [全部 ▾ (correct.erase_episode / conflict.resolve / ...)] │
│       actor [________]  对象类型 [space/episode/conflict_set/... ▾]   [查询]  (游标分页，强制 limit) │
│ ┌───────────────────┬──────────────────────┬──────────────┬────────────────────┬────────────────────┐ │
│ │ created_at        │ action               │ actor        │ object (type:id)   │ decision / req_hash│ │
│ │ 2026-12-26T12:30Z │ conflict.resolve     │ usr:alice    │ conflict_set:019c… │ resolved sha256:3a…│ │
│ │ 2026-12-26T11:04Z │ correct.erase_episode│ usr:secops   │ episode:019b…      │ applied sha256:77… │ │
│ └───────────────────┴──────────────────────┴──────────────┴────────────────────┴────────────────────┘ │
│ 哈希链完整性校验: [运行最近 N 条链校验] 状态: ✓ 链式哈希连续 (GAP-10 可选校验项)                      │
│ [无任何编辑/删除按钮]  敏感字段脱敏说明: reason/detail 中若含 token/secret/password 等字段一律服务端遮蔽│
└────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

> 审计表列说明：`audit_log` 表本身只存 `decision`（结果判定）与 `request_hash`（请求详情哈希），**不存明文参数 `detail` 列**——这是引擎防止审计库泄露敏感记忆正文的既有设计（哈希链 `prev_mac`/`mac` 按 `tenant_id` 串联），界面展示 `request_hash` 短哈希供核对即可，不要期望展示可反推明文的参数体（详见文档 04 GAP-10）。

**补充说明**：
- `/healthz`、`/readyz`、`/metrics` 三个公开路由无需鉴权即可访问，但 `/metrics` 是 Prometheus 文本格式、包含低基数计数器，前端只挑选少量关键指标（如请求计数、worker_jobs_done 等）做文本解析展示或留链接给 Grafana，**不在网页里重写 Prometheus 查询引擎**。
- 审计日志与控制台操作审计的关系：**直接复用并展示 MemTrace 原生 `audit_log` 表**（由引擎 `append_audit` 与数据库 HMAC 链维护），**不学 Attu 另建一套 SQLite 弱审计库作为主审计源**。这样控制台里做的每一次 `correct` / `approve` / `erase` 都在同一个不可篡改审计链里，审计员在 P10 一页就能看到完整真相。

---

## 6. 五个端到端调试旅程（分步故事板）

下面 5 个故事板覆盖了 MemTrace 最有差异化、用户日常最痛的场景。每个旅程都标明点击路径、实际调用与系统不变量，可直接作为后续开发验收测试（E2E）脚本蓝本。

### Journey 1：「Agent 回答用了旧城市/说错住址——到底为什么召回这条？」

- **背景**：Agent B 回答用户"你现在住哪"时说了"杭州"，但用户上周已经纠正过搬到"上海"。
- **分步操作与界面反馈**：
  1. 开发者打开控制台，进入调试模式，左树选中 `agent-alpha`，点击 `ContextPack 实验室`。
  2. 在 Query 框输入 Agent 当时的用户问题 `用户现在住在哪个城市？`，`token_budget=2000`，保持四通道全开，按 `⌘↵` 运行 → 生成结果帧 **F1**。
     - **调用**：`memtrace_context` → 中栏显示注入 `<facts>` 段；开发者点开「结构化 sections」发现当前选中的第一条事实是 `"杭州"` 还是 `"上海"`。
  3. 若看到的是 `"杭州"`（旧值）：
     - 点击 `"杭州"` 条目 → 右栏「选中条目详情」显示其 `status`、`valid_interval` 与 `channel_ranks`（如 `dense: #1`）；
     - 点击「跳溯源抽屉」→ P03 抽屉显示 `provenance`：`quote` 高亮在源 Episode 原文 `"…我之前在杭州住了两年…"`，而下方 `revisions` 链显示 11-10 有一条 `"上海"` 修订——检查两者 `effective_state` 或断言归属是否不同（例如新旧写成了两个不同 `predicate_id` 或不同 `subject_entity_id`/`scope`，导致 `one_per_scope` 没把它们识别为同一槽位竞争）。
  4. 若 `"上海"` 其实在库里、只是**没进 ContextPack**：
     - 在右栏「预算与裁剪」Tab 查看排除清单：找到 `"上海"` 的 `exclude_reason == "over_budget"`（`used_tokens` 已满）或发现 `channels` 里 `dense`/`bm25` 排名太靠后；
     - 改 `token_budget` 从 `2000` 到 `4000` 点「运行探针」生成 **F2**；再点预设 `[bm25_only]` 与 `[hybrid]` 分别生成 **F3**、**F4**；
     - 勾选 F1 与 F2 点「对比选中两帧」→ 清楚看到 `"上海"` 在预算调大后被纳入，或者 `bm25` 通道排名更高而 `dense` 通道被大量相似语义旧情景挤占。
  5. **时间维度验证**：打开顶栏 `as_of` 开关，把 `valid_at` 设为 `2026-11-01`（搬家前）再跑一次 → 确认在 11-01 时刻召回 `"杭州"` 是**正确的历史事实**，而 `valid_at` 设为 `2026-11-15` 应召回 `"上海"`。若 11-15 仍召回 `"杭州"` 且状态是 `active` → 说明 `correct` 时旧值未正确失效或 `disputed` 冲突悬挂。
  6. **闭环修正**：在详情抽屉对旧值点击「置为失效 invalidate」（或去 P07 解决冲突集），弹 L2 确认框写明"将追加失效事件并提交新 commit，历史 `as_of` 查询仍可查到旧值"。执行后用新参数重跑探针确认注入结果变正确。
- **证明的系统不变量**：`as_of` 双时态查询可重现历史现场（ADR-002）；修正只追加不可变修订与事件，不篡改历史；`why_recalled` 能区分"没召回"和"召回但因预算/过滤被裁掉"。

### Journey 2：「记忆挂给 Agent B 后，B 把 A 的经历当成自己的亲历，或者权限没隔离住」

- **背景**：Agent A 在 `agent-alpha` 空间积累了运维排障记忆，现通过 MountProfile 挂载给新 Agent B（principal 为 `usr:bob` / `agent:beta`）。
- **分步操作与界面反馈**：
  1. 在 P06「挂载配置与授权」创建 `live_ro` MountProfile：`space_refs=[{space_id: sid, mode:"live_ro"}]`，`identity_policy="provenance_preserve"`，`ttl_seconds=86400`，提交 `memtrace_mount(action="create")`（需空间 Read）。
     - 返回 `mount_profile_id`（`mprof_...`）、`endpoint_url`、`mcp_config`。界面显示提示："URL 锁定记忆范围，但 B 仍需自己的凭证完成认证"。
  2. 切到「★ A/B 视角对比模拟器」Tab：
     - 左列用 A 的身份直接读本空间；
     - 右列粘贴 **B 的真实测试 Token**（仅存内存）并选刚创建的 `mprof_...`；
     - 输入测试 query 点「运行 A/B 对比」。
  3. 观察双栏差异：
     - B 视角召回条目的 `experiencer_id` 仍是 `agent:alpha`，但注入正文前多出溯源横幅 `[经历来源: agent:alpha;非当前智能体亲历]`（标点经引擎 `sanitize_text` 归一）；
     - 若 A 空间有 2 条只授权给 A 的私有数据，B 视角列表标出"仅 A 可见 2 条"（权限交集 `min(Token scopes, MountProfile scopes, Space ACL)` 生效）。
  4. **宿主模型提示锚定检查**：勾选「附带宿主身份边界提示建议」生成 `mcp_config` 与建议附加在宿主系统提示里的身份边界说明。
     - 界面引用 Batch C 真实测试结论：**机制层横幅在 MemTrace 侧 100% 输出，但未加宿主提示锚定时本地小模型（3B）在特定追问下仍可能混淆自我身份；加上提示锚定后模型能正确区分"A 的经历"与"自己的经历"。** 因此把「宿主提示建议」做成生成配置旁的显式勾选项与说明文档，不把锅甩给引擎也不夸大横幅对小模型的约束力。
  5. **写入隔离与撤销验证**（可选只读验证方式）：
     - 因 `live_ro` 的 `allowed_scopes` 仅含读，B 通过该挂载尝试写应被拒绝；测试者可在对比模拟器加一个「发送只读挂载下的写试探（预期被拒绝）」诊断按钮（调用 `memtrace_remember` 带 `mount_id`/`mount_profile_id`——需在确认弹窗明确"这是验证权限拒绝的安全测试，若意外成功会立即显示红色告警"——若不想产生任何意外写入风险，则只展示权限交集推导结果而不实际发写请求。**本方案推荐默认不实际发写试探，只展示有效 scope 交集徽章，将写拒绝测试留给自动化测试套件**）。
  6. 在「已签发挂载与撤销」Tab 点击「撤销」→ `memtrace_mount(action="revoke", mount_profile_id=...)` L2 确认 → 撤销后重新跑 B 视角探针，确认返回权限拒绝/无挂载范围（因为 RLS 与 epoch/撤销检查即时生效）。
- **证明的系统不变量**：URL 挂载锁定范围不替代认证（`mprof_` 不是密码）；`provenance_preserve` 保留 `experiencer_id` 与来源横幅；撤销即时生效（ADR-004）。

### Journey 3：「15% 是谁在什么时候、凭什么证据改成 30% 的？」

- **背景**：审计或业务同事质疑指标 `release_rate` 从 `15%` 变成了 `30%`，要求查清来龙去脉且不能篡改历史。
- **分步操作与界面反馈**：
  1. 左树点「语义断言 Assertions」→ 关键词过滤 `release_rate`（或按实体 `MemTrace` 过滤）→ 在网格中看到两条相关行（当前有效状态分别为 `active` 30% 与 `superseded` 15%）。
  2. 点击 30% 那一行打开 P03 抽屉，切到「修订链 Revisions」Tab：
     - 调 `inspect(kind="revisions", item_id=assertion_id)` 拉取同一 `assertion_id` 的多个 `revision_id`（依赖 GAP-04 补 `object_value` 字段）；
     - 选中旧修订 `0.15` 与新修订 `0.30` 并排 diff：左侧红框 `0.15`、右侧绿框 `0.30`；`epistemic_origin` 显示 `corrected`（或 `stated`/`inferred`）。
  3. 点旧修订的「溯源证据」→ `inspect(kind="provenance", revision_id=...)` 返回 `role`（`supports`/`contradicts`）与 `quote`，抽屉里高亮原始对话片段（例如用户原话"下个版本发布比例调到 30%"），同时看 `trust_tier` 是不是 `owner_verified`/`trusted_first_party`。
  4. 查"谁在什么时候提交的"：点「提交历史」或展开该修订关联 commit → `inspect(kind="history")` 时间线定位到对应 `local_seq` 的那次 `commit_id`（补 `author_principal_id` 字段后显示操作者 `usr:alice` 或 `agent:alpha`、提交时间与 `reason`）。
  5. **双时态认知差验证**：如果存在"11-03 业务上已改为 30%，但系统 11-10 才录入知道"的情况：
     - 去 P05 双时态图谱或本页 `as_of` 面板，把 **`valid_at`（业务有效时间）** 固定在 `2026-11-05`，先拖 **`known_at`（认知时间）** 到 `11-04` → 查询结果仍是 `15%`（因为当时系统还不知道）；
     - 再把 `known_at` 拖到 `11-11` → 查询结果变为 `30%`（因为 11-10 的 commit 已被认知到）。这个对比直观展示了"系统何时知道"与"事实何时成立"的区别。
  6. 若确认 30% 是误操作：在 `main` 分支上点「Revert 对应提交」（L3 弹窗先调 `rollback_impact` 显示后续受影响的 N 个 commit 并强确认）或对断言「发起纠正」写回正确值——历史中的 15% 与 30% 依然完整保留供审计追溯。
- **证明的系统不变量**：不可变修订 + `branch_assertion_events` 分支状态流 + 双时态正交时间轴 + 证据字节级溯源（ADR-002）。

### Journey 4：「把 Agent A 演化好的记忆迁移到新环境给 Agent C 用」

- **背景**：团队要把预发/开发环境跑了两个月的 Agent A 的记忆迁移到另一个隔离实例（或新环境），交给新 Agent C 挂载使用。
- **分步操作与界面反馈**：
  1. 在旧实例控制台进入「迁移 .mtrace」→ 导出 Tab，选择 `agent-alpha` / `main` → 点「生成导出计划 `export_plan`」查看范围摘要 → 点「执行导出 `export`」（需 `memory:export` scope）→ 显示 `package_sha256`。
  2. 点「下载 .mtrace 到本地」→ 前端带 Bearer `fetch` 拉 Blob 保存为文件（绕过裸链接 401 问题）。
  3. 顶栏切换到**新环境连接**（填入新环境 MemTrace URL 与新的有导入权限 Token，或在新环境浏览器里打开新环境的 `/console`）→ 进入「导入」四步向导。
  4. Step ① 把刚下载的 `.mtrace` 拖进上传框 → 上传到 `POST /v1/imports/upload`（GAP-07）拿到服务端安全句柄。
  5. Step ② 自动调 `memtrace_transfer(action="import_plan", ...)` 出预检报告：
     - 签名/哈希/Schema 检查全绿；
     - 向量策略显示 `mode: "reuse_vectors"`（重嵌数 `reembed_items=0`，`llm_extract_calls=0`，无需重新花 LLM 钱抽一遍）；若 embedding 模型不同导致需要重嵌，预检黄条明确提示 `reembed_items` 与 `llm_extract_calls` 预估；
     - 黄色醒目提示：**导入的程序技能数 P 个，导入后全部为 `candidate`，不会自动激活**。
  6. Step ③ 确认导入（L2 强确认）→ 调 `action="import"` 携带 `import_plan_id` 与 `plan_hash` → 原子导入成功返回 `target_space_id`。
  7. Step ④ 完成页按顺序引导三个动作（防止用户漏掉关键后续步骤）：
     - 点「为该空间创建只读 MountProfile 挂给新 Agent」→ 跳 P06 自动预选 `live_ro` + `provenance_preserve` → 创建并复制 `mcp_config` 给 Agent C 的宿主配置；
     - 提示「若 C 需要执行从 A 迁移过来的规则/技能，请先审批激活」→ 跳 P07 `proposals` 队列，对需要的技能走目标环境独立的 `approve`（需目标环境 `memory:policy`）——满足 ADR-005 程序性安全边界；
     - 点「跑一次探针验证」→ 跳 P04 输入 C 的典型问题，确认导入事实已被召回且向量检索（dense 通道）正常工作（若 `reembed_items>0` 尚未重嵌完，`jobs` 队列面板可看进度）。
- **证明的系统不变量**：`.mtrace` 包原子性与哈希完整性（ADR-006）、跨实例迁移保留来源而非冒充亲历（`experiencer_id` 与 `epistemic_origin='imported'`）、程序技能跨环境晋升隔离（ADR-005）。

### Journey 5：「预发空间召回变慢、最新对话迟迟没变成可检索记忆」

- **背景**：开发者反馈预发环境 Agent 刚聊完的内容搜不到（召回为空或 `partial`），怀疑后台抽取/嵌入任务积压。
- **分步操作与界面反馈**：
  1. 顶栏切到「运维模式」→ 进入 P10「任务队列 Jobs」。
  2. 顶部状态汇总卡显示 `queued: 340`、`leased: 12`、`dead_letter: 5`（由 GAP-02 聚合接口按 `jobs.status` 精确统计）。
  3. 点击 `dead_letter` 卡片过滤死信任务 → 列表显示某类 `kind`（如 `extract_facts`）连续 `attempt=8/8` 失败 → 点开单条详情查看 `checkpoint` JSON（`inspect(kind="job", job_id=...)`）定位失败原因。
  4. 同时检查「向量与部分 HNSW 索引」Tab（GAP-02）：确认该空间的 dense 索引 `indisvalid` 是否正常、部分 HNSW 配额是否触顶——若索引正在重建或不可用，对应 ContextPack 实验室里 `channels` 的 `dense` 候选会异常少。
  5. 有 `memory:admin` 或 `memory:policy` 权限的运维人员点击「手动触发一批后台任务处理」→ L2 弹窗说明"将同步执行 `process_jobs_once` 最多 128 个任务"→ 确认后调 `POST /v1/worker/run` → 返回 `{processed: 128}`。
  6. 刷新 Jobs 汇总卡看 `queued` 从 340 降到 212，再次触发或在自动 worker 恢复后归零，`succeeded` 增长。
  7. 切回调试模式 → 打开 P04 跑一句刚写入的对话做 ContextPack 探针 → 确认新记忆已在 `sections` 中且 `partial=false`。
  8. 安全审计员在「审计日志」Tab 查到刚才那次手动 worker 触发与此前任何 `erase`/`correct` 操作的操作者、时间与参数摘要（哈希链校验通过）。
- **证明的系统不变量**：后台任务队列可观测（`jobs.status` 7 态）、手动运维动作有权限门槛与审计、检索异常能与索引/异步任务状态交叉验证。

---

## 7. 危险操作与源码陷阱速查表（给前端实现者的红线清单）

以下行为全部由直接阅读 MemTrace 当前源码确认，前端开发时**必须逐条对照实现**，不能凭接口名字想当然：

| 编号 | 操作 / 接口 | 代码中的真实行为（文件:行号） | 前端必须遵守的规则 |
| --- | --- | --- | --- |
| D1 | `memtrace_inspect` 所有 `kind` | 统一返回 `{"kind": kind, "records": [...]}`（`ops.rs:996`） | 一律读 `res.records`，**不要读 `res.space_commits` / `res.jobs` 等不存在的键**；分页只有 `limit`（1..500，默认 50）无 `offset` |
| D2 | `memtrace_conflict(action="list")` 与 `get(conflict_id)` | 只查 `conflict_sets` 表（list 每空间 LIMIT 100），不返回 `conflict_members`；`get` 传 `proposal_id` 时把 `proposal_id` 塞进返回的 `conflict_id` 键里返回（`ops.rs:481-557`） | 列表分「冲突集」和「提案」两个接口取（提案用 GAP-03）；处理 `get` 响应时根据请求来源区分这个 `conflict_id` 到底是冲突集 ID 还是提案 ID |
| D3 | `memtrace_conflict(action="approve"/"reject")` | 参数键是 **`proposal_id`**（必填），不是 `conflict_id`；需 `memory:policy`（`ops.rs:561-564`） | 审批提案按钮组装 `{action, proposal_id, space_id}`，不要把冲突集 `conflict_id` 传进去 |
| D4 | `memtrace_conflict(action="resolve")` 的 `resolution` | Schema 已限定 `resolution` 为 5 个枚举值（`accept_a`/`accept_b` 按 `ORDER BY stance DESC, revision_id` 索引 0/1 选择，字典序下 `'proposed_value'` 排在 `'incumbent_value'` 前，A/B 命名极易误读）；且原代码 `accept_edit` 漏传 `edited_content` 会把冲突标成 resolved 却不写新事实（本次 P0 已修复并有测试断言冲突保持 open） | P0 已落地 GAP-09b 后端非空前置拦截与内部函数白名单兜底；UI 只在确认弹窗展示具体值与 `revision_id`，`accept_edit` 强制非空校验 |
| D5 | `memtrace_branch(action="revert")` 与 `"rebase"` | 不读取 `dry_run` 参数，调用即真实执行并提交（`branch.rs:214-258`） | 按钮**绝不标"预演"**；`revert` 前先调 `rollback_impact` 预览，再弹 L3 输入确认 |
| D6 | `memtrace_branch(action="merge")` | `dry_run` 默认 `true`；但在 `dry_run` 判断**之前**就检查目标分支写权限 `ensure_branch_write_access`；有冲突时 `status="approval_required"` 并写入 `proposals`；`completed` 返回的 `branch_id` 是源分支（`branch.rs:140-213`） | 只读角色连 merge 预演都可能 403，前端需按权限提示；完成后跳转目标分支用用户选的目标 `branch_id` 而非返回的 `branch_id`；`approval_required` 给出 `proposal_id` 跳 P07 链接 |
| D7 | `memtrace_branch(action="tag")` | 同名 tag 指向不同 commit 报 `MTX-TAG-IMMUTABLE`（`branch.rs:108-113`） | 捕获该错误码友好提示"标签不可移动"，引导换新标签名 |
| D8 | `memtrace_consolidate` 的 `mode` | 三种 mode 入口都要求 `memory:write`；`dry_run` 才纯只读；`propose` 模式下 `dedupe`/`hierarchy` 仍会立即写库（`ops.rs:27,39-45,329-335`） | 预演按钮只能发 `mode:"dry_run"`；`propose` 按钮按 L2 有写副作用确认提示，并勾选具体 `kinds`（不需要立即 dedupe 时可去掉 `"dedupe"`） |
| D9 | `memtrace_mount(action="create")` 的 `mode` | `fork`/`overlay` 会**立即创建新私有分支**并设 owner；`live_rw` 需空间 Write；`persona_transfer` 未授权报 `POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED`；`ttl_seconds` clamp 60..31536000，`budget_tokens` 下限 128（`mount.rs:131-226`） | 模拟对比只用 `live_ro`/`snapshot`；表单选 `fork`/`overlay` 显示黄色副作用提示；捕获 persona_transfer 错误码给专门说明 |
| D10 | `execute_tool` 输入与输出校验 | 入参按 JSON Schema 严格校验（`additionalProperties:false` 多传键报错），出参也校验；内部对可重试错误最多重试 12 次（退避上限 200ms，`engine.rs:94-145`） | 前端表单只组装 Schema 允许的键，可选键留空时从对象中删除；后端补 `inspect` 返回新字段前先核对 `inspectOutput` Schema 是否允许附加属性，避免线上工具被输出校验卡死 |
| D11 | `inspect(kind="provenance")` 的 `quote` | 只取 `content->>'inline_text'` 按字节切片，非文本 Episode 或偏移非字符边界时不返回 `quote` 字段（`ops.rs:843-862`） | `quote` 做可选字段处理；无 `quote` 时提供查看完整 Episode 按钮；补 `quote_sha256` 后在有 quote 时才显示哈希校验标识 |
| D12 | `inspect(kind="rollback_impact")` | 找不到 `commit_id` 时返回空 `records: []` 而非报错（`ops.rs:975-985`） | 先核对 commit 在已知列表中存在再预览，避免把"ID 不存在"误报为"无回滚影响" |
| D13 | 工具 `transfer` 与包下载 | transfer 未配置报 `MTX-NOT-CONFIGURED`；`/v1/exports/{name}` 受 Bearer 保护，`download_url` 不能直接给裸下载或 `import_plan` 拉取 | 下载用带 Bearer `fetch` 转 Blob；导入用浏览器上传 `POST /v1/imports/upload`（GAP-07）；捕获 `MTX-NOT-CONFIGURED` 显示能力未开启说明 |
| D14 | `POST /v1/spaces` 响应码与参数 | 成功返回 **HTTP 201**；除 `space_kind` 外还支持 `policy_config` 与 `grant_principals: [{principal, scopes}]`（`http.rs:255-280`） | 前端 HTTP 成功判断接受 `200` 和 `201`（通用按 `2xx` 判断）；新建空间向导可顺带配置初始 `grant_principals` |

---

## 8. 非功能性界面状态矩阵（写代码时不可遗漏的空态/错态）

| 场景 | 界面标准表现（严禁白屏或无提示转圈） |
| --- | --- |
| 首次启动尚未登录 / 无 Token | 干净的登录引导卡（非弹不出错误的白屏）：支持粘贴 Bearer / `mtk_` API Key 输入框（password 类型遮罩显示 + 眼睛切换）或点击「使用企业 SSO (OIDC) 登录」按钮；附「如何获取 Token（`memtrace token issue`）」帮助说明 |
| Token 过期 / 401 Unauthorized | API client 拦截 401：清空内存中失效 token（若 sessionStorage 存有标记同步清），弹出「登录已过期，请重新认证」覆盖层；重新登录后**自动保留当前路由 hash 并重放刚才未提交的只读查询**（未提交的写表单内容保留在内存草稿中不丢） |
| 403 Forbidden / Scope 不足 | 不整页崩溃：内容区显示友好无权限卡，明确指出**缺少哪个 Scope**（从错误响应或预检 `effective_access` 得知）、当前身份 `principal_id` 是什么、可联系空间属主申请授权；提供「以只读模式查看可见部分」或「切换其他有权限连接」按钮 |
| 请求超时 / 5xx / 后端网络不可达 | 显示错误横幅含可复制的请求 ID / 错误码（`map_store_error` 返回的错误信息）、发生时间与「重试」按钮；后端不可达时不把已有网格清空成 0 条（保留旧数据并加灰蒙版/顶部"数据可能非最新"提示条） |
| 慢请求 / 加载中 | 网格用骨架屏（skeleton rows）而非全屏大菊花；ContextPack 探针超过 2 秒显示已耗时计时器与「取消请求」按钮（触发 `AbortController`） |
| 初始空空间（无任何 Episode/Assertion） | 领域化空态插画/文案：「该空间还没有记忆」，给出两个直接行动按钮「[用 remember 写入第一条测试情景]」和「[导入 .mtrace 记忆包]」，而不是一张没有任何提示的空表 |
| 深色模式与对比度 | 提供 light / dark / auto（跟随 OS `prefers-color-scheme`）三档；文本与背景对比度 ≥ 4.5:1（WCAG-AA）；所有交互控件带 `aria-label`、弹窗带 `role="dialog"` 与焦点圈定（focus trap）及 Esc 关闭；禁用态文字也有足够对比度 |

---

## 9. 本文与文档 04 的衔接

本文定义的 10 个页面中，**P01–P04 加上 P02/P03 所需的列表与详情支撑**即可构成对用户最有价值的 P0 MVP（其余页面按 P1/P2 分期）。要把这套界面真正跑通而不破坏 MemTrace 的安全与不可变模型，后端需要补哪些接口、认证角色怎么映射、CSP/CSRF/XSS/SSRF 怎么防、审计表与 `admin_pool` 使用红线怎么划、以及具体多少人日，全部在下一篇给出源码级精确方案：

→ 继续阅读 [04 后端 API 缺口、安全权限与路线图](./04-backend-api-security-and-roadmap.md)。
