# 01 记忆库管理客户端竞品深度调研报告

- 日期：2026-12-26
- 状态：调研交付稿（供评审，本文不含任何产品代码实现）
- 适用对象：MemTrace「记忆库」管理客户端立项与形态选型
- 配套文档：
  - [02 桌面 vs 页面中立选型决策报告](./02-form-factor-decision-desktop-vs-web.md)
  - [03 信息架构与核心页面线框](./03-information-architecture-and-wireframes.md)
  - [04 后端 API 缺口、安全权限与路线图](./04-backend-api-security-and-roadmap.md)

---

## 1. 调研目标与已确认边界

用户希望为 MemTrace「记忆库」提供一个类似关系型数据库管理客户端的产品，需要先判断：**桌面端合适，还是页面端合适**。

经过与用户确认，本轮调研严格遵守以下四条边界：

1. **形态立场：按证据与权重中立裁决**。不预设内嵌 Web 或桌面结论，把各候选形态放进同一套加权决策矩阵和敏感性分析中比较（裁决过程见文档 02）。
2. **MVP 首要核心角色：Agent 开发者调试联调**。核心问题是：某 Agent/空间记了什么、为什么召回或没召回（ContextPack 预算与各检索通道 trace）、挂载给 Agent B 后 B 视角看到什么、双时态下值何时变成什么、分支之间差在哪。治理、运维、图谱浏览作为次级模式或模块。
3. **不做 SQL 工作台，不做 SQL 编辑器**。不提供裸 SQL 输入框，也不设计 SQL 沙箱接口。数据修改只走 MemTrace 领域 API，保证不可变修订（Immutable Revision）、双时态事件流、冲突策略与审计不被绕过。
4. **交付形式：调研与设计文档 + 线框；允许公开 Demo 只读走查，绝不登录、绝不输入任何凭证**。

### 1.1 「记忆库管理客户端」与「关系型数据库客户端」的同与不同

| 维度 | 传统关系型数据库客户端（DBeaver / pgAdmin / DataGrip 类） | 记忆库管理客户端（MemTrace） |
| --- | --- | --- |
| 基本操作单元 | 表（Table）、行（Row） | 空间（Space）、分支（Branch）、情景（Episode）、不可变断言修订（`assertion_revisions`）、程序版本（`procedure_versions`） |
| 数据可变性与"修改一行" | 通常原地 `UPDATE` 行 | **禁止原地改值**：修改通过 `correct` / 新 `revision` + `branch_assertion_events` 状态事件完成；物理行不可变（[ADR-002](../architecture/adrs/ADR-002-bitemporal-immutable-branch-model.md)） |
| 时间维度 | 业务字段里的普通时间列 | **双时态**：业务有效时间 `valid_from`/`valid_to`（`valid_during`）× 事务/认知时间 `known_at`（`commit` / `tx_from` / `local_seq`） |
| 核心使用问题 | "这张表有哪些行？帮我查/改数据" | "Agent 此刻为什么拿到这条上下文？这条结论哪来的？谁什么时候把 15% 改成 30%？B 挂载后看到的是什么？" |
| 关系表达 | 外键约束、`pg_constraint` | 实体与谓词（`entities` / `predicate_defs`）、证据链接（`evidence_links`：`supports`/`contradicts` + 字节区间 `span_start`/`span_end` + `quote_sha256`）、修订关系（`revision_links`：`SUPERSEDES`/`CONTRADICTS`/`CORROBORATES` 等 7 种） |
| 权限模型 | 数据库角色 / 表级 GRANT | OAuth/API Key Scope（`ScopeName` 7 种）× 空间 ACL × RLS（`app.authz_ticket` 票据）× MountProfile 权限收窄 × 空间归属者校验（[ADR-003](../architecture/adrs/ADR-003-space-sharding-epoch-fencing.md)、[ADR-004](../architecture/adrs/ADR-004-mcp-stateless-dual-mount.md)） |
| 特有对象 | 索引、视图、触发器、存储过程 | 上下文块（`context_blocks`）、挂载配置（`mount_profiles` / `mounts`）、冲突集（`conflict_sets`）与审批提案（`proposals`）、后台任务（`jobs`）、迁移包（`.mtrace`） |

**核心判断**：关系型客户端值得借鉴的是它的**对象导航心智、网格浏览与筛选、引用跳转面板、历史/状态作用域提示、多连接环境隔离**；不能直接照搬的是"连上数据库后用 SQL 改表"的执行模型。一旦允许裸 SQL 写库，MemTrace 的不可变修订、分支事件一致性、`space_commits` 哈希链、`acl_epoch` 权限失效与审计链都会失去单一入口保障。

---

## 2. 调研方法与证据等级

本轮共核实 **17 个产品/项目条目 + 1 项开放协议规范（MCP Apps / SEP-1865）**，阅读官方文档、官方 GitHub README/Wiki、Schema 与源码清单、近期 Release Changelog 等一手来源 30 余个，并对 3 个公开站点做了内置浏览器只读走查。

每条结论按以下证据等级标注（卡片正文中以 `[E1]`–`[E4]` 或来源类型注明）：

| 等级 | 含义 | 可信度说明 |
| --- | --- | --- |
| **E1 公开站点实机走查** | 用内置浏览器在后台标签页打开公开免登录 URL，读取渲染后的 DOM 文本/元素快照或截图 | 直接观察到当期真实页面，但仅覆盖免登录可见范围；若遇登录墙、连接失败或前端卡死，如实记录，不绕过 |
| **E2 官方仓库源码 / README / Wiki / 迁移或配置文件核实** | 阅读官方 GitHub 仓库中的 README、`FEATURES.md`、架构 Wiki、构建 Wiki、SQL 迁移或前端配置源码 | 对技术栈、目录结构、接口字段、权限校验、许可证最可靠 |
| **E3 官方产品文档 / 正式规范原文** | 阅读官方 docs 站、官方帮助中心、正式发布的协议规范文件 | 对产品定位、页面功能、操作步骤、安全策略最权威；但不一定反映最新未发布改动 |
| **E4 第三方资料（仅作线索）** | 第三方博客对多个工具的横评 | 仅用于交叉理解产品分层定位，凡与 E2/E3 冲突一律以 E2/E3 为准，并在正文明确指出 |

**外部依赖状态说明（诚实记录）**：
- 部分 SaaS（Zep Cloud、LangSmith Cloud、Neo4j Aura/Cloud）与商业控制台需要登录账号。按用户要求**一律未登录**，其界面与能力描述均来自官方文档/官方仓库（E2/E3），不冒充"亲手点过 SaaS 后台"。
- `modelcontextprotocol.io` 主站与 `play.dgraph.io` 在本次网络环境下直连失败，相关内容改由 `raw.githubusercontent.com` 上的官方 `ext-apps` 仓库规范原文与 README 核实（规范版本 `2026-01-26` Stable 原文 1767 行已完整读取关键章节）。

---

## 3. 公开站点浏览器只读走查实录（E1）

调研纪律：全程 **0 次** `fill`/`type_text` 输入账号密码或 API Key，**0 次**点击登录按钮；只创建后台标签（`visible=false`，不弹面板打扰用户），**不调用** `switch_tab`/`activate_panel`；结束时我创建的所有标签均已关闭（`browser.get_state` 返回 `tabs: []`），未触碰用户其他标签。

| 目标 URL | 预期 | 实际结果（E1） | 证据细节 | 后续处理 |
| --- | --- | --- | --- | --- |
| `https://demo.qdrant.tech/dashboard` | 打开 Qdrant 内嵌 Web UI Dashboard | **免登录打开成功，但页面不是 Qdrant Web UI**，而是 Startup Search 向量搜索示例站 | 页面标题 `Startup Search \| Qdrant Demo`；正文显示 "Search 3,000,000 startup profiles. Switch between semantic, keyword, and hybrid search to see how each one ranks."；顶部按钮/切换项 `Semantic` `Keyword` `Hybrid`；模型标识 `mode: hybrid model: mxbai-embed-large-v1`；结果卡片含 `Match 0.833`、`Find similar`、`Website`、城市标签（如 Durham、Tokyo）；DOM 文本块 17 个，`scanTruncated: false` | 只读快照，未输入自定义查询，未写数据，已关闭标签。Qdrant Web UI 本体结论改以 E2/E3（官方仓库 `qdrant/qdrant-web-ui` README 与官方文档）为准 |
| `https://demo.cloudbeaver.io/` | 免登录体验 CloudBeaver 的 Database Navigator 与 Data Editor | **首屏 HTML 可达（标题 `CloudBeaver Enterprise`），但 SPA 一直停在 `Loading...`，未进入工作区** | 初次打开后等待 `dom_ready`、再 `page.wait_for` 等 `Loading...` 消失（15 秒超时），文档级 `page.text.snapshot` 仍只有 1 个文本块 `Loading...`，`page.elements.snapshot` 返回 `total: 0`。随后 `tab.reload` 报 `NAVIGATION_FAILED`（15 秒未开始新导航，疑似慢 `beforeunload` 或主线程阻塞）；再次读取时 `loading: true`（`generation: 2`，重载已开始），`page.text.snapshot` 发生 MCP 请求超时 | 未填写任何登录表单或连接信息，直接从浏览器层 `browser.close_tab` 关闭无响应标签。CloudBeaver 布局结论改以 E2/E3 官方 README 与 Server Architecture 文档、近期 changelog 为准 |
| `https://play.dgraph.io/` | 打开 Dgraph Ratel 官方公共在线版 | **连接失败，未加载出任何 HTML** | `browser.get_state` 显示 `url: "https://play.dgraph.io/"`、`title: ""`、`error: ERR_CONNECTION_CLOSED` | 关闭标签。Ratel 官方仓库 `dgraph-io/ratel`（`main` 分支 README）确认 Apache 2.0 开源、支持 `docker run -p 8000:8000 dgraph/ratel:latest` 自托管与独立二进制构建（`INSTRUCTIONS.md`），其形态结论以 E2/E3 为准 |

### 3.1 从三次走查中得到的真实产品启示

这三次结果看似"不顺"，但对选型反而是高价值证据：

1. **公共托管 Demo 的可用性不可控**：`play.dgraph.io` 直接 TCP/TLS 连接关闭；`demo.cloudbeaver.io` 前端长时间卡在 `Loading...` 且重载后渲染进程阻塞。团队日常调试记忆库如果依赖"官方托管的一个网页去连你的库"，一旦该网页不可用或加载缓慢，排查链路就断了。**控制台必须能随你自己的 MemTrace 实例本地交付、离线可用**。
2. **公共演示域名 ≠ 产品内嵌 UI**：`demo.qdrant.tech/dashboard` 被 Startup Search 示例站占用，并不是 Qdrant 集群自带的 `:6333/dashboard`。Qdrant 官方 README 明确说它的 Web UI "supposed to be served by Qdrant itself, but you can use it as a standalone application"——同一前端产物既能被主服务内嵌伺服，也能独立静态托管。这正是文档 02 重点比较的 A 与 B 两种形态在同一份代码上的关系。
3. **Startup Search 页本身提供了一个极好的交互样本**：它没有给用户裸 HTTP 控制台，而是把向量库最核心的调试问题——"同一个查询，语义检索、关键词检索、混合检索分别召回什么、分数多少"——做成三个一键切换按钮（`Semantic` / `Keyword` / `Hybrid`）加 `Match 0.833` 分数徽标。这直接印证了 MemTrace ContextPack 调试台应该以**通道消融切换 + 分数/排除原因透明化**为第一公民，而不是以 SQL/JSON 命令行为主。
4. **前端首屏白屏/卡在 `Loading...` 是重型 SPA 的真实运维风险**：CloudBeaver 首屏卡住时 DOM 中没有任何可点击的错误提示或重试按钮。MemTrace 控制台若采用轻量 SPA，应保证：静态资源极轻、首屏不依赖复杂的初始化 GraphQL 串行瀑布、初始化失败时渲染纯前端可见的错误卡与「重试 / 检查 `/readyz` / 检查 token」按钮。

---

## 4. A 组：AI 记忆与上下文平台（7 个条目）

### A1. Letta ADE（Agent Development Environment）

- **形态与投递**：Web 工作台（现行官方 ADE 托管于 `https://app.letta.com`，可连接本地自托管 Letta Server 如 `http://localhost:8283`；早期 MemGPT 有桌面包装形态，现行主推浏览器 ADE）。[E3]
- **定位**："Agent IDE"——围绕**单个 Agent** 的配置、模拟运行与状态观察设计三栏式工作台，而不是围绕数据库表设计。
- **三栏布局与模块** [E3]：
  - **左栏 Agent Configuration**：模型选择、System Instructions（展示/只读上下文说明）、Tools 挂载配置、Data Sources、上下文窗口与温度等参数；
  - **中栏 Agent Simulator**：直接与当前 Agent 对话测试、发送 system message 模拟外部事件、实时观察响应与工具调用过程；
  - **右栏 Agent State Visualization**：Context Window Viewer（当前上下文窗口里实际装了什么）、Core Memory Blocks 查看与编辑、Archival Memory 监控与搜索。
- **状态迁移**：支持 `.af`（Agent File）序列化文件导入/导出 Agent 状态包——与 MemTrace 的 `.mtrace` 逻辑迁移包在"把记忆打包带到别处"上高度同构。[E3]
- **写操作与边界**：允许直接编辑 Core Memory Block 文本（Letta 的 Core Memory 是可变 prompt 块），但不可变情景/档案层以追加与检索为主。
- **可借鉴点**：
  1. **三栏 IDE 心智**：左参数/配置 → 中运行/输出模拟 → 右状态/结构化详情，非常契合 MemTrace 的 ContextPack 实验室（左查询参数、中 ContextPack 文本与分区、右召回 trace 与溯源详情）。
  2. **"上下文窗口查看器"独立成一级视图**：Agent 开发者最关心"此刻 prompt 里实际进了哪几段"，Letta 把它放在右栏核心位置。
  3. **`.af` 状态包导入导出做成一等公民入口**，降低迁移心智成本。
- **对 MemTrace 的边界提醒**：MemTrace 是**记忆与上下文基础设施**，不是完整 Agent Runtime，不应照搬 ADE 去维护 Agent 的模型配置、系统提示词编排与多步 Agent Loop。**可借鉴其形，替换其核**：把 ADE 的"Agent Simulator"替换为 MemTrace 的**"记忆探针（Memory Probe）"**——不跑真实 Agent loop，直接调用现有 `memtrace_context` / `memtrace_recall` 看"如果用户说这句话，当前记忆库会注入什么上下文"。
- **来源**：
  - https://docs.letta.com/v1-sdk/ade

### A2. Mem0 Self-hosted Server Dashboard（与已退役 OpenMemory 对照）

- **形态与投递**：**双进程分离部署**——FastAPI 后端 API（`:8888`）+ **独立 Next.js Dashboard 前端服务**（`server/dashboard/`，`:3000`）+ PostgreSQL `pgvector/pgvector:pg17`（Docker Compose 编排）。[E2]
- **演进事实（重要教训）**：Mem0 早期主推过 **OpenMemory**（独立本地 MCP Server + 独立 Next.js `ui/` + Qdrant + 自带账户体系）。当前官方仓库 `openmemory` 路径已挂 **Sunsetting Notice**（日落退役声明），官方明确引导："For local self-hosted memory with a dashboard, please use the Mem0 self-hosted server instead"（本地自托管且需要 Dashboard，请改用 Mem0 自托管 Server）。OpenMemory 已从主仓移除。[E2]
  - **启示**：再做一个独立的"记忆管理后端 + 独立前端工程 + 独立用户库"会带来双倍维护面，一旦战略收缩就会被砍掉合并。**管理客户端应当尽量是主服务的薄视图层，而不是另起一个有独立数据库、独立用户体系的子系统**。
- **数据库与认证设计** [E2]：
  - 同一个 Postgres 实例中分两个库：`mem0`（存记忆数据）与 `mem0_app`（存控制台自身的 auth/config/request logs 等应用数据）；
  - 初始化：`make bootstrap` 一键拉起并创建首个 admin（邮箱/密码）和首个 API Key（只打印一次）；或浏览器访问 `:3000` 走 Setup Wizard；
  - 认证分离：Dashboard 人用 **JWT 登录**；程序调用走 **`X-API-Key`**；默认开启认证（`AUTH_DISABLED=true` 仅限本地开发）。
- **页面清单与亮点** [E2]：
  - **Requests**：API 调用审计日志（method/path/status/latency，存 append-only `request_logs` 表）。官方 README 明确给出容量警示：**10 req/s ≈ 864,000 行/天**，因此用 BRIN 索引加速时间范围删除，并提供 `make prune-logs`（默认清理 30 天前日志，需 cron/systemd 定时执行）。
  - **Memories**：记忆浏览、按 `user_id` 过滤；
  - **Entities**：列出所有 `user_id`/`agent_id`/`run_id` 属主及各自记忆数，支持**按属主维度查看与级联删除记忆**；
  - **API Keys**：创建、打标签、吊销；
  - **Configuration**：运行时覆盖 LLM / embedder 配置（存 `mem0_app` 库，重启后重放，叠加在 `.env` 之上）；
  - **Settings**：账号与修改密码。
- **安全响应头细节** [E2]：Dashboard 响应带 `X-Frame-Options: DENY` 与 `Content-Security-Policy: frame-ancestors 'none'`、`X-Content-Type-Options: nosniff`、`Referrer-Policy`。
  - **对 MemTrace 的对照意义**：全局 `frame-ancestors 'none'` 对独立后台是良好防点击劫持实践，**但如果未来要做 MCP Apps（必须被宿主放在受控沙箱 iframe 里渲染）或 VS Code Webview 内嵌，就不能全局一刀切 `DENY` / `'none'`**。正确做法是按路径分治：`/console` 主控制台默认严格防嵌，MCP Apps 专用资源路由单独设置允许宿主嵌入的策略。
- **可借鉴与避坑**：
  - 借鉴：`Entities` 按主体聚合记忆数与归属、`Requests` 接口耗时与状态码审计视角、`make prune-logs` 明确告知日志增长速率（10 req/s = 86.4 万行/天这个数量级应写进 MemTrace 运维面板提示）。
  - 避坑：Next.js 独立 `:3000` 容器 + FastAPI `:8888` 双端口带来的跨域/Cookie/反代配置复杂度；`mem0_app` 自建用户库带来的密码重置/会话管理负担；在 UI 里直接改运行时 LLM/Embedder 全局配置对记忆库一致性的风险（向量维度与模型切换会影响索引——MemTrace 应把模型与向量配置设为**只读展示**，迁移时的向量复用/重嵌在 `.mtrace` 预检报告中显式呈现）。
- **来源**：
  - https://github.com/mem0ai/mem0/tree/main/server
  - https://raw.githubusercontent.com/mem0ai/mem0/main/server/README.md
  - https://github.com/mem0ai/mem0/tree/main/openmemory

### A3. Zep Cloud Dashboard 与开源 Graphiti

- **形态与投递**：
  - **Graphiti**（Zep 开源的时序知识图谱框架 / MCP Server）：**没有官方富图形管理 UI**，开发者通常借助 Neo4j Browser/Bloom 或通用图客户端看底层图数据。[E2/E3]
  - **Zep Cloud Dashboard**：商业 SaaS Web 控制台（本轮按约定未登录 SaaS；以下基于官方帮助中心文档 E3）。
- **时序上下文图谱的数据模型呈现** [E3]（Zep Context Graph overview）：
  - **三类元素**：
    1. **Entity nodes（实体节点）**：含实体摘要；记录提及该实体的源剧集 `episode_uuids`（注意：最多直接返回 100 个，超出会带 `episode_uuids_truncated` 截断标志——UI 若遇到截断必须显式提示"仅显示前 100 条出处"，不能假装是全量）；
    2. **Entity edges（实体边）**：**事实/关系放在边上**，并带有有效/失效时间戳与源 Episode 溯源引用；
    3. **Episodic nodes（情景节点/源数据）**：原始输入片段。
  - **官方明确的认识论提示**：文档专门指出 provenance（来源链）表明事实"来自哪里"，**并不保证来源本身或事实内容必然正确**——这一点对记忆库详情抽屉设计极重要（溯源证据 ≠ 事实为真，界面不能把"有出处"渲染成"已证实为真"的绿色保证徽章，应与 `trust_tier`、`confidence` 分开表达）。
- **图谱可视化助手（Graph Visualizer Assistant）** [E3]：
  - **严格只读**：不能通过助手增删改图谱数据；会话锁定当前打开的一张图，关闭画布即销毁助手会话；
  - 两种模式：**Fast**（≤3 轮检索快速回答）/ **Deep**（先产出 `Plan` 计划再分页检索执行）；
  - **步骤卡透明展示**：面板逐步展示 `Making Decision` / `Plan` / `Search` / `List entities` / `List facts` / `Neighbors` / `Details` 步骤卡（含操作名、参数摘要、结果摘要、耗时 ms，点击可展开完整参数与结果）；
  - **步骤 ↔ 画布双向联动**：点击某一步，画布高亮这一步检索到的实体/事实；答案下方列出的引用证据支持 **"Show on graph"**（在图上定位）；
  - **有界画布与 "Not on canvas" 诚实分区**：画布只渲染有界子集，检索到但未加载到画布上的项单独列在 **"Not on canvas"** 区域；分页游标明确区分 `more on page` 与 `complete`；喂给模型的列表文本有约 4000 字符预算——**不隐瞒截断，是专业图谱工具的关键可信度设计**；
  - **合规与模型能力门控**：HIPAA 账号默认关闭助手（因推理供应商无 BAA，需管理员显式 opt-in）；BYOM（自带模型）为非 OpenAI 模型时禁用该助手并显示原因 tooltip（不允许静默降级出错误结果）。
- **控制台内容访问策略（Dashboard Content Access Policies）——教科书级安全设计** [E3]：
  - **只减不加**：角色 RBAC 决定基础可读范围，内容访问策略只能在此基础上**进一步遮蔽**，不能放大权限；
  - **在服务端 API 出口过滤**（原文："before data leaves the API"）——**前端按 F12 打开开发者工具也拿不到被隐藏的数据**。这与"前端隐藏按钮/列"有本质区别；
  - **两种遮蔽粒度**：
    - `hide_content_only`：只显示基础 profile 字段，隐藏 threads/messages、episodes/observations/summaries、图数据、metadata 与内容计数，搜索仅匹配可见的 profile 字段；
    - `hide_all`：列表、搜索、详情、分页、计数全部隐藏，**通过直接 URL 访问时的表现与"对象不存在"完全一致**（防探测枚举）；
  - **多策略冲突取最严格者**：`hide_all` > `hide_content_only`；
  - **故障关闭（fail-closed）**：当策略引用的目标被删除导致策略 broken 时，**返回 HTTP 503 阻断受保护内容读取**，但 `Access Policies` 管理修复页本身不阻断，让管理员能进去修复；
  - **作用域隔离与审计克制**：Dashboard 可见性策略与 API Key / Context MCP 访问策略互不影响；策略变更、成员/角色变动只记**操作审计元数据**，不把被保护的内容正文和姓名写进审计日志。
- **可借鉴与避坑**：
  - 直接借鉴到 MemTrace：① 事实在边上、带有效时间区间、可一键跳回 Episode 原文片段（MemTrace 的 `assertion_revisions` + `evidence_links.span_start/span_end` 完全支持，且比 Zep 多了字节级 quote 哈希）；② 画布有界子集 + 未入图列表 + 截断标志显式化；③ 服务端出口过滤（MemTrace 已有 RLS + `ScopeName` 强约束，未来若加"敏感字段遮蔽策略"也必须在 SQL/引擎出口过滤）；④ 直接 URL 访问隐藏对象时返回与"不存在"一致的表现（RLS 天然做到这点）。
  - 避免：把 AI 助手做成默认开启且拥有写权限的聊天框（Zep 也刻意做成只读并加合规门控）。MemTrace MVP 不做 AI 聊天治理助手，专注确定性调试。
- **来源**：
  - https://help.getzep.com/graph-overview
  - https://help.getzep.com/graph-visualizer-assistant
  - https://help.getzep.com/dashboard-content-access-policies
  - https://github.com/getzep/graphiti

### A4. Cognee UI（`cognee-frontend`）

- **形态与投递**：**Next.js 前端，与 Cognee Cloud 共用同一套前端代码**；本地使用时隐藏云专属页面（`Activity`、`Analytics`、`Memory Coverage`、Overview 的 live memory graph、Cost Savings 等位置渲染文字占位，提示 "Build your own dashboard from the API, or use the hosted one in Cognee Cloud"），其余 `Datasets`、`Search`、`Skills`、`Sessions`、`Graph`、`Integrations` 在本地与云端一致可用。[E3]
- **两种启动方式** [E3]：
  - Python SDK `cognee.start_ui()`：拉子进程启动 Next.js（`:3000`）+ Cognee 后端（`:8000`），默认 `open_browser=True` 自动打开浏览器；
  - `docker compose --profile ui up`：启动官方 `cognee/cognee-ui` 容器镜像。
- **官方文档逐条承认的运维痛点（极佳的反面教材，E3 原文事实）**：
  1. **pip 包默认不含前端产物**：首次启动要联网从 GitHub Release 下载匹配版本的前端压缩包缓存到 `~/.cognee/ui-cache/`——**内网离线环境或 GitHub 访问受限环境直接卡住**；
  2. **本机依赖 Node.js / npm**：用户机器没有 Node 时会尝试自动安装 nvm/Node——一个 Python/Rust 后端产品为了看个界面去改用户系统的 Node 运行时，侵入性强；
  3. **跨端口 Cookie 与 Origin 陷阱**：前端 `:3000` 与后端 `:8000` 不同源；`localhost` 与 `127.0.0.1` 被视为不同 host 导致 Cookie 不共享，出现"登录成功又跳回 `/local-login`"；`UI_APP_URL` / `CORS_ALLOWED_ORIGINS` 必须精确匹配浏览器地址栏 origin；
  4. **构建期内联 API 地址**：`NEXT_PUBLIC_LOCAL_API_URL` 在 `next build` 时内联进产物、运行时不可改（后来才补了运行时读取的 `COGNEE_BACKEND_URL`）——预编译镜像换环境就失效；
  5. **浏览器直连与服务端代理 URL 冲突导致部分接口 502**：部分请求（如图谱可视化）走 Next.js 服务端代理路由，UI 容器里 `COGNEE_BACKEND_URL=localhost` 会解析到 UI 容器自身，导致**图谱接口 502 而其他页面正常**（因为代理是在容器网络内请求后端，而配的 `localhost` 本来是给宿主机浏览器用的地址）。
- **对 MemTrace 的直接设计铁律（由上述痛点反推）**：
  - 管理控制台前端必须是**纯静态构建产物（Vite SPA，不用 Next.js SSR/服务端代理层）**；
  - 由 **MemTrace Rust 二进制在同源同端口直接伺服**（如 `/console` 路径下调 `/v1/*`、`/mcp`），从根上消灭跨端口 CORS、`localhost`/`127.0.0.1` Cookie 分裂、容器内 `localhost` 自指、构建期硬编码后端 URL 这整类故障；
  - 前端静态资源**随二进制或发布包离线交付**（`rust-embed` 嵌入二进制或同版本 tar 包内附带），绝不运行时去 GitHub 下载 UI；
  - 本地隐藏/不可用的功能不显示"去用我们云版"营销占位，而是**按能力开关（capability flags）干净地裁剪视图**（类似 Prisma Studio 的 `allowedViews`）。
- **来源**：
  - https://docs.cognee.ai/cognee-cloud/local-ui

### A5. LangSmith Studio（原 LangGraph Studio）

- **形态与投递**：Web 应用（LangSmith 平台内组件 / 自托管 LangSmith 组成部分），定位为 **"specialized agent IDE"**，通过实现 Agent Server API 连接本地运行的 Agent Server 或云端部署。[E3] 本轮未登录 SaaS。
- **双模式设计** [E3]：
  - **Graph mode（图模式）**：面向开发者，展示完整 Agent 图架构、各节点轨迹、节点间中间状态流转；
  - **Chat mode（对话模式）**：面向业务用户或快速验证，提供简洁聊天测试界面（适配 `MessagesState` 类型 Agent）。两种模式切换同一后端会话。
- **核心能力清单** [E3]：
  - Threads（会话线程）管理与筛选、Assistants 管理；
  - **长期记忆（Long-term memory）管理界面**：查看/管理 Agent 跨线程存储的记忆条目；
  - Prompt 迭代与数据集实验（Dataset & Experiment 对比）；
  - **基于 checkpoint 的 Time Travel 调试**：回到任意历史 checkpoint 查看当时状态，并从该点**分叉（fork）修改状态重新运行**；
  - 一键将本地调试好的 Agent 部署到 LangSmith Cloud。
- **可借鉴点**：
  1. **专业调试模式 / 简洁模式双轨切换**：同一产品内不让新手被 DAG 和事件流淹没，也不让开发者被简化视图挡住细节。对应 MemTrace 的「调试模式 / 治理模式 / 运维模式」切换。
  2. **Time travel + 从某点分叉**的交互闭环：回看历史不是静态截图，而是可以基于历史 `commit_id` / `local_seq` 直接 `branch fork` 出一个隔离分支去试效果——MemTrace 的 `memtrace_branch(action="fork", commit_id=...)` 和 `inspect` 的 `as_of` 天然支持这一闭环，且**不污染主分支**。
  3. **Thread / 会话维度筛选**：MemTrace `episodes.session_id` 有专门索引（`idx_episodes_session`），按会话回放一个 Agent 的经历形成过程非常自然。
- **来源**：
  - https://docs.langchain.com/langsmith/studio

### A6. MemOS Local Viewer（与 MemTrace 技术诉求最同构的开源样本）

- **来源与定位**：开源项目 `MemTensor/MemOS` 中本地记忆插件自带的查看器（`apps/memos-local-plugin/viewer/`），本轮直接阅读其官方 `README.md` 原文 [E2]。
- **技术栈与体积（极致轻量派代表）** [E2]：
  - **Vite + Preact + signals**（框架运行时约 9 kB）+ **零 CSS 框架**（自建 tokens → semantic → components 三层 CSS 变量体系）；
  - 自写约 40 行基于 signal 的 **hash router**（不引 react-router）；
  - **单文件 bundle 压缩后 < 60 kB（min+gzip）**。
- **投递方式** [E2]：
  - 由插件自带的 HTTP server 在 **`/ui/` 路径下直接伺服** `viewer/dist/` 静态文件；
  - 也可作为独立静态包嵌入其他宿主工具（一份产物两种用法）。
- **三大显式设计目标（原文优先级顺序）** [E2]：
  1. **"Stay out of the algorithm's way"（不挡算法的道）**：**read-mostly（读为主）**；所有写操作**收窄到极少的显式动作**（显式反馈 feedback、技能退役 retire、API key 保存），且**强制要求确认步骤（confirmation step）**；
  2. **极简可审计（minimal & auditable）**：界面本身不引入难以追踪的黑盒状态与自动化批处理；
  3. **美观与无障碍**：Inter / JetBrains Mono 字体、light / dark / auto 三主题、WCAG-AA 对比度、`aria-label` / `aria-current` / `role="dialog"` 语义化无障碍属性。
- **通信与安全细节（直接可抄作业）** [E2]：
  - REST JSON（`Authorization: Bearer <key>` 或 `x-api-key` 请求头）+ **SSE（Server-Sent Events）实时事件流**；
  - **浏览器原生 `EventSource` 不能自定义 `Authorization` 请求头的坑及解法**：Viewer 不用原生 `EventSource`，而是用 **`fetch` + `ReadableStream` 自己解析 SSE 帧**，从而能给实时流请求带上 Bearer 鉴权头，并自行控制重连。
- **页面视图与类型契约** [E2]：
  - 视图：`Overview`（关键指标 + live 事件尾）、`Events`、`Logs`、`Sessions`（Episode 会话列表 + trace 时间线）、`Memories`（三层记忆检索 + 排序命中的 ranked hits 展示）、`Skills`（技能库 + retire 退役按钮）、`Feedback`、`Settings`；
  - 类型共享：`viewer/src/api/types.ts` 直接 re-export 后端 `agent-contract/` 中的 DTO 类型定义，保证前后端字段不漂移；
  - 测试策略：用 Vitest 配合 `globalThis` shim（不引 jsdom）单测 API client、SSE 解析器与 hash router 纯逻辑——轻量快速。
- **对 MemTrace 的评价**：它验证了"**内嵌路径伺服 + 读为主写确认 + Bearer 内存持有 + fetch 解析 SSE + 技能退役显式确认**"这条路线在记忆系统里完全跑得通，而且体量可以做到极小。
- **它的局限（MemTrace 不应止步于此）**：MemOS Local Viewer 是极简单页查看器，没有复杂多条件筛选网格、多策略并排对比、双时态图画布、分支 diff 与两阶段导入向导。MemTrace 若采用 React 生态换取复杂组件与图可视化效率，会失去它那种 60KB 极限体积，因此需要设定明确的 bundle 预算与路由级懒加载纪律（详见文档 02 与 04）。
- **来源**：
  - https://raw.githubusercontent.com/MemTensor/MemOS/main/apps/memos-local-plugin/viewer/README.md

### A7. mcp-memory-service（`doobidoo/mcp-memory-service`）

- **形态与投递**：**单进程自包含 Python 服务**（pip 包 / Docker 镜像），把 REST API、MCP Server、OAuth 2.0（含 DCR 动态客户端注册）、CLI 与 **Web Dashboard 全部跑在同一进程同一端口 `:8000`** 下，**没有独立前端容器**。[E2]
- **Dashboard 8 个 Tab** [E2]：`Dashboard`、`Search`、`Browse`、`Documents`、`Manage`、`Analytics`、`Quality`、`API Docs`；另提供**交互式 3D 知识图谱**可视化（包含有向因果/关系边，如 `causes` / `fixes` / `contradicts`）。
- **多 Agent 共享场景的实时性设计** [E2]：
  - **SSE 实时推送其他 Agent 的写入/删除事件到 Dashboard**：多个 Agent 同时写一个共享记忆库时，人盯着控制台能看到新记忆实时流入，不用手动刷新；
  - **`X-Agent-ID` 请求头自动打 `agent:<id>` 标签**：按主体归属维度做检索与过滤（与 MemTrace 的 `experiencer_id` / `actor_id` 概念对应）。
- **记忆治理特性展示** [E2]：文档强调自动固化（autonomous consolidation）、受控遗忘（controlled forgetting）、信念与矛盾处理（旧信念被取代时打 superseded 标记而非物理删除）。
- **工具 Profile 分级的侧面印证** [E2]：MCP 工具暴露分 `minimal`（5 个）/ `core`（12 个）/ `full`（29 个）三档——因为每多一个 MCP 工具，其 JSON Schema 都要占用模型上下文 token。这从侧面印证了 MemTrace 坚持**固定 12 个扁平工具 + `action` 字段分发**的合理性（也解释了为什么控制台不能为了加几个管理按钮就往 `tools/list` 里乱加工具）。
- **可借鉴与避坑**：
  - 借鉴：单端口同进程伺服 UI 的零运维体验；SSE 推送其他 Agent 写入动态让控制台"活"起来；`Quality` 与矛盾/superseded 关系在列表和详情里可视化。
  - 避坑：3D 力导向图谱看起来很炫，但节点超过几百个后遮挡与定位效率通常不如**带筛选和聚焦邻域的 2D 图 + 邻接列表联动**；对以精确排查为主的开发者工具，2D 主画布 + 可选局部展开更实用。
- **来源**：
  - https://raw.githubusercontent.com/doobidoo/mcp-memory-service/main/README.md

---

## 5. B 组：关系型与数据管理客户端范式（6 个条目）

### B1. DBeaver（桌面 Community / PRO）

- **形态与技术栈**：Java / Eclipse OSGi 富桌面客户端（跨 Windows/macOS/Linux），支持 350+ JDBC/ODBC 数据源；同时提供 Eclipse 与 VS Code 插件形态。[E2/E3]
- **核心界面心智（关系型管理客户端的"标准答案"）** [E2/E3]：
  - **Database / Project Navigator 左树**：连接 → 数据库/Schema → 表/视图/索引/存储过程等节点；支持 Simple / Advanced 视图切换、节点过滤、收藏夹与分组折叠；
  - **Data Editor（数据编辑器）**：网格浏览 + 列级筛选/排序/格式化 + JSON/XML/文本值查看器 + 行详情面板；**References Panel（引用关系面板）**在选中一条记录时直接列出引用它/它引用的关联记录并可点击跳转；侧边还有 Value / Metadata / Grouping / Query trace 面板；
  - **SQL Editor + 执行计划**：脚本编辑、自动补全、执行计划可视化；
  - **ER Diagrams（ER 图）**：表结构与外键关系图自动布局；
  - **Data transfer / compare**：跨连接数据迁移导入导出、表数据/Schema 对比；
  - **Session Manager / Background Tasks**：查看当前数据库会话、锁与后台任务进度；
  - **Dashboards / AI Chat**：数据库监控仪表盘；AI 助手与作为 MCP server 被外部调用。
- **连接与凭证安全** [E2/E3]：支持 SSH 隧道 / SOCKS 代理、SSL；密码可存操作系统安全存储（OS Keychain / Windows Credential Manager，PRO 版提供企业级 KeyStore 策略）。
- **为什么 MemTrace 不能做成"裸连 PG 的 DBeaver"**：
  1. **绕过领域不变量**：直连 5432 用 SQL 改 `assertion_revisions` 或 `branch_assertion_events`，会绕过 `engine.execute_tool` 的参数/输出 JSON Schema 校验（`engine.rs:96-112`）、槽位基数守卫以外的应用层校验、`authz_ticket` 语义、`acl_epoch` 递增、挂载权限交集计算与审计写入；
  2. **`audit_log` 对业务角色不可读**：迁移中明确 `REVOKE SELECT, UPDATE, DELETE ON public.audit_log FROM memtrace_app`（只 GRANT INSERT，且有防 UPDATE/DELETE 触发器）。普通业务数据库账号在 DBeaver 里根本 `SELECT` 不了审计表；
  3. **权限逃逸**：要给 DBeaver 用户能查审计和全部空间的体验，就得发高权限 PG 账号（绕过 RLS），一旦泄露等于整库裸奔；如果发 `memtrace_app` 账号，又缺少引擎签发的 `app.authz_ticket` 会话 GUC，RLS 策略直接拒绝或查不到行。
- **可借鉴点（只取 UI 心智，不取直连方式）**：左树 Simple/Advanced 视图、References Panel（对应 MemTrace 的证据链/引用实体/修订关联面板）、后台任务进度中心、按项目/环境隔离连接工作区。
- **许可证**：Community 版 Apache-2.0（企业 PRO 闭源）。[E2]
- **来源**：
  - https://github.com/dbeaver/dbeaver
  - https://github.com/dbeaver/dbeaver/wiki/Architecture

### B2. CloudBeaver（Web 版，DBeaver 同门）

- **形态与架构** [E2]：
  - 后端：**Java OSGI（Equinox）+ Jetty**，复用 **headless DBeaver 插件**（数据库连接、项目管理等核心逻辑与桌面版同源——注意：这也是"桌面客户端内核直接搬到服务端"的路线，因此继承了 DBeaver 直连 DB 的驱动/连接池模型）；
  - 前端：**TypeScript + React**；前后端通信用 **GraphQL API**；实时事件与后台任务进度用 **WebSocket**（失败时降级 HTTP Long-Polling）；CE 版 Apache 2.0。
- **公共演示站实测** [E1]：`https://demo.cloudbeaver.io/` 标题为 `CloudBeaver Enterprise`（官方在线演示跑的是 Enterprise 商业版，不是 CE）。本次走查卡在 `Loading...` 未进入工作区（详见第 3 节实录）。官方文档说明演示站预置 MariaDB/MongoDB/PostgreSQL/SQLite，不支持用户自定义连接。[E2/E3]
- **近期 Changelog（26.1–26.2）暴露的真实 Web 数据库客户端安全与工程风险（写安全规范的最佳弹药，E2）**：
  1. 用户输入未充分消毒导致 **XSS**；
  2. 登录成功后未更换 session ID 导致 **session fixation（会话固定）**；
  3. 服务尚未初始化完成时**配置接口未加访问限制**（初始化窗口期暴露敏感配置）；
  4. **文件系统 API 路径遍历（Path Traversal）**（Web 客户端提供服务器文件浏览/导入导出时的经典漏洞）；
  5. 反向代理后 **`Cookie Secure` 属性与转发协议识别**问题；
  6. **WebSocket 正常关闭后降级 long-polling 卡死**，导致查询界面一直转圈 Loading（实时通道降级逻辑要有超时兜底，不能永久挂起）；
  7. 大表查询未强制 `LIMIT` 导致**内存撑爆**（任何列表接口后端都必须强制分页上限，不能信任前端传 `limit`）；
  8. 中文输入法（IME）在 SQL 编辑器里把拼音候选词当文本直接插入（`compositionstart`/`compositionend` 事件处理不当——搜索框监听 Enter 搜索时必须判断 `e.nativeEvent.isComposing`！对中文用户是每天遇到的高频 Bug）；
  9. 多标签页间目录拖拽/树状态不同步；多用户共享项目权限越权校验修复（再次印证权限必须在后端逐请求校验）。
- **可借鉴点**：
  - **Data Editor 的 References panel**（新版加入）：在选中行详情里直接列出关联记录并点击跳转——正好对应 MemTrace 记忆详情的「证据 Episode / 引用该修订的其他修订 / 所属实体 / 关联冲突集」面板；
  - GraphQL 单一接口聚合 + WebSocket 实时任务进度（对 MemTrace 而言，REST + SSE/轮询已足够，不必引入 GraphQL 服务器）。
- **对 MemTrace 的架构结论**：CloudBeaver 证明了"把桌面数据库客户端内核塞进 Java 服务端、用浏览器远程连库"有多重（Java OSGI + Jetty + 驱动池 + 自建用户/项目/权限体系 + GraphQL + WS）。MemTrace 已经有 Rust 引擎与完善的 HTTP/工具接口，**绝不需要再引入一层这样的重型中间件**。
- **来源**：
  - https://github.com/dbeaver/cloudbeaver
  - https://dbeaver.com/docs/cloudbeaver/Server-Architecture/
  - https://github.com/dbeaver/cloudbeaver/wiki/Demo-Server
  - https://dbeaver.com/docs/cloudbeaver/ （changelog 发布说明）

### B3. Prisma Studio（`@prisma/studio-core`）

- **形态与投递**：Web 技术栈数据浏览器，三种使用方式并存 [E2/E3]：
  1. 本地 CLI（`npx prisma studio` / `prisma studio`）启动后在**浏览器**打开；
  2. **内嵌进 VS Code 扩展面板**（Prisma 官方 VS Code 扩展直接嵌入 Prisma Studio，在编辑器内浏览/新增/编辑记录而不切换窗口）；
  3. **`@prisma/studio-core` 作为组件库嵌入第三方应用**（甚至作为 MCP Apps 卡片嵌入 ChatGPT 等对话宿主）。
- **定位与 SQL 的关系**：核心定位本身就是**"可视化数据浏览器与编辑器"，不以 SQL 编辑器为中心**——表格网格浏览、内联筛选、排序、外键关系跳转，与用户给 MemTrace 确认的"只做领域可视化、不做 SQL 编辑器"高度一致。[E2]
- **从官方 `FEATURES.md`（717 行原文）核实的高价值交互契约** [E2]：
  1. **Data Grid 工程细节**：
     - 服务端分页与**无限滚动开关并存**（底栏紧凑组合：无限滚动开关、页码跳转、固定每页行数下拉）；无限滚动固定每次拉 25 行预加载追加且**不跳回滚动顶部**；
     - 宽表非固定列**横向虚拟化**（防止几十列把 DOM 撑爆）；
     - 快速连续修改筛选/排序时**中止过期请求（AbortController）**，保证最后发出的请求结果权威（防竞态覆盖）；
     - 空态/过滤后计数诚实展示（无法计算总数时隐藏计数，**绝不显示误导性的精确总数**）。
  2. **History（历史记录流）与 Scope Banner（作用域横幅）**：
     - 表头 History 按钮跳到该表历史事件流；选中单行时自动缩窄为该行历史；
     - 深链进入历史流时顶部显示**作用域横幅（scope banner）**——即使用户滚动或折叠了搜索条件，也始终清楚当前在看"哪张表 / 哪一行"的历史。
     - **MemTrace 直接照搬**：当用户在某个 `space_id` + `branch_id` 或某条 `assertion_id` 的 `revisions` / `history` 时间线页面时，顶部常驻作用域横幅 `[空间: agent-alpha/prod] [分支: main] [断言: 9f2a… · lives_in]`，避免跨空间复制粘贴看错上下文。
  3. **Migrations View / SchemaDiff（UML 风格差异画布）**：
     - 新增绿色、删除红色删除线、修改黄色并显示 `before → after` 字段变化，无关邻居节点灰显淡化；切换版本时画布**平滑过渡而不是清空重绘**；
     - **关键防误导原则**：当某次迁移缺少对比契约数据时，显式展示说明横幅，**绝不把"缺少数据"画成"所有节点被删除/全部新增"**。这条原则直接适用于记忆图谱双时态对比和分支 diff：权限不足或加载失败绝不能渲染成"记忆已被删空"！
  4. **Host Embedding Controls（宿主嵌入裁剪契约）**：
     - props `allowedViews`：裁剪允许显示的视图，**同一规则同时作用于左侧导航、命令面板、跨视图链接、toast 跳转链接与 URL 深链 hash**；遇到不在白名单的 hash 路由原地重写回第一个可用视图；若 `allowedViews` 为空则 **fail-closed**；
     - props `chrome`：精细开关 `navigation` / `commandPalette` / `refreshSchema` 等外壳元素（嵌入小卡片时关掉多余外壳）；
     - props `themeMode`：`light` / `dark` / `system` 跟随宿主主题；
     - 左栏**一次只聚焦一个数据源（One Data Service at a Time in the Sidebar）**：左树一次只展开/聚焦当前选中连接的对象，防止在 A 生产库的标签页里误操作了以为在 B 测试库的数据。
  5. **MCP Apps 无凭证原则（官方原文金句）**：Prisma Studio 的 `SchemaDiff` 自包含 MCP Apps resource 支持 ChatGPT 插件、宿主主题与宿主消息传递，官方明确写出：**"It needs no database credentials in the browser."（它不需要在浏览器/iframe 里持有数据库凭证）**——数据通过宿主桥接消息获取。
- **可借鉴总结**：Prisma Studio 是本轮调研中与 MemTrace「**非 SQL 可视化浏览 + 嵌入宿主 + 深链作用域**」最契合的参照系。文档 03 的 `allowedViews`/`chrome` 壳裁剪、作用域横幅、diff 防"缺数据画成全删"原则均直接源自对它的源码级特性核实。
- **来源**：
  - https://github.com/prisma/studio/blob/main/FEATURES.md
  - https://github.com/prisma/studio
  - https://www.prisma.io/docs/guides/postgres/vscode

### B4. pgAdmin 4

- **形态与技术栈（官方 Code Overview 明确，E3）**：
  - 主体是 **Python Flask + ReactJS（Material UI）Web 应用**；
  - **桌面版 runtime 用 Electron 编写**，包装本地 Python server 与内嵌浏览器窗口（注意：网上不少过时文章写 QtWebEngine，早已淘汰，现行官方文档明确为 Electron）；
  - 桌面模式：单默认本地用户**无需登录**；Server（Web）模式：多用户登录（Flask-Security，支持配置密码重置）；用户偏好设置存 SQLite 或外部库。
- **架构模式（对象树 REST 契约）** [E3]：
  - 模块化 Flask Blueprint（`PgAdminModule` hooks 注册菜单、CSS、JS、面板）；
  - 树节点统一抽象 `NodeView`：为不同对象类型（Server、Database、Schema、Table…）统一暴露 `list` / `create` / `update` / `delete` / `children` / `statistics` / `dependencies` 等 REST 端点。
- **可借鉴点**：
  - **对象树节点统一接口契约**：MemTrace 的空间树子节点（情景/断言/程序/分支/挂载/任务）可以收敛到一致的列表响应信封（如 `{items, next_cursor, total_estimate?, scope_banner}`），降低前端树组件复杂度；
  - **桌面单用户免登 vs 服务端多用户登录的区分**：pgAdmin 桌面模式默认单用户免登（因为能打开你本机桌面会话的人已经拥有本机控制权），Web 模式才要求登录——这与 Attu（下述）的做法一致，是行业共识。
- **避坑点**：Electron 壳里跑一个本地 Python HTTP 服务监听本机端口，必须防范同机其他用户进程抢端口、跨站请求伪造（CSRF）调用本地管理端口。pgAdmin 桌面历史上依赖随机端口 + 本地 session token 防护。这再次说明：与其为了"桌面感"去跑本地 HTTP 服务套 Electron，不如直接复用已有的 MemTrace `serve` 端口。
- **来源**：
  - https://www.pgadmin.org/docs/pgadmin4/latest/code_overview.html
  - https://github.com/pgadmin-org/pgadmin4

### B5. Supabase Studio

- **形态与投递**：Next.js + Tailwind Web 应用，**Supabase Cloud 控制台与自托管 Studio 共用同一套代码**（`apps/studio/`）。[E2]
- **部署方式**：自托管时通过 Docker Compose 作为**独立 Studio 服务容器**运行，通过 `.env` 注入 `POSTGRES_PASSWORD`、`SUPABASE_ANON_KEY`、`SUPABASE_SERVICE_KEY`。[E2]
- **明确的产品边界声明（官方 README 原文，E2）**：
  - Studio 只管理数据库本身（Table Editor、SQL Editor、数据库 Policies/roles/extensions/replication、API 文档）；
  - README 明确写出：**"It is not intended for managing the deployment and administration of projects — that's out of scope."**、**"Managing Project Settings is out of scope"**（项目的部署运维与部署级配置管理不在 Studio 职责内，那些应通过 docker-compose 文件、环境变量、Vault/secrets manager 管理）。
- **对 MemTrace 的启发**：
  - 控制台职责聚焦「**记忆数据、双时态与分支、上下文调试、冲突/程序审批、挂载与迁移**」；
  - 部署级物理配置（分片放置 `placement_shard_group`、Postgres 连接池参数、KEK 密钥引用 `kek_ref`、JWT JWKS 地址、S3 迁移桶凭证等）**只读展示或干脆不放 UI**，不要学 Mem0 `Configuration` 在网页里改运行时模型/数据库全局参数，避免多实例配置漂移与误改生产参数。
  - 同时提醒：Supabase Studio 把 `SUPABASE_SERVICE_KEY`（绕过 RLS 的超级密钥）放在服务端环境变量里供前端代管查询——这也是它能"看全库"的原因。MemTrace 不应走"后端拿 `admin_pool` 替前端查所有数据再靠前端过滤"的路，业务数据查询必须走带 RLS 票据的业务连接池（详见文档 04 对 `admin_pool` 使用红线的规定）。
- **来源**：
  - https://raw.githubusercontent.com/supabase/supabase/master/apps/studio/README.md

### B6. RedisInsight

- **形态与技术栈（构建 Wiki 与 README 实证，E2）**：
  - **许可证为 SSPL**（Server Side Public License，README 明确）——**只能参考交互与架构思路，严禁复制其前端或后端源码**（SSPL 对作为服务提供有强传染性约束）。
  - monorepo 目录分工清晰：
    - `redisinsight/ui`：**React + Vite** 前端；
    - `redisinsight/api`：**NestJS** 后端 API；
    - `redisinsight/desktop`：**Electron** 桌面主进程；
    - `redisinsight/api-client`：由后端 Swagger/OpenAPI **自动生成的 TypeScript 客户端**，前端统一从这里调接口（不手写 fetch URL）；
    - `packages`：共享包；`tests`：**Playwright 同时维护 Chromium 与 Electron 两套 E2E 测试套件**。
  - 原生依赖：`better-sqlite3`（本地存连接与应用状态）、`keytar`（调 OS 原生钥匙串存数据库密码）；
  - 分发渠道：MS Store、Mac App Store、Snap、Flathub 安装包 + 官方 VS Code 扩展（`Redis-for-VS-Code`）。
- **同码多形态运行机制** [E2]：
  - **桌面形态**：Electron 主进程拉起本地 NestJS API，并在 Electron 窗口中加载 React UI；
  - **Docker Web 形态**：由 NestJS 进程直接伺服 `ui` 构建静态产物并暴露 `/api/*`（默认 `localhost:5530` 界面，`/api/docs` 文档）——同一套 UI + BFF API 既能跑在 Electron 内，也能作为单个 Docker 容器对外提供 Web。
- **功能模块**：Browser（树形/键浏览、多格式查看 JSON/Hex/MessagePack 等、批量删除操作确认）、Workbench（Monaco 命令行编辑器与自动补全）、Profiler（实时命令流分析——**对 MemTrace 对应"实时召回/写入请求 trace 流"**）、SlowLog（慢命令分析——对应慢召回/慢检索）、内存与 Key 空间 Analysis、Search/向量检索可视化、插件化自定义可视化视图。
- **可借鉴与避坑**：
  - 借鉴：① `api-client` 从后端 Schema 自动生成（MemTrace 有 JSON Schema `SchemaRegistry` 与可补充的 OpenAPI，前端 TS 类型必须由 Schema 生成而非手写）；② Profiler 思路对应 MemTrace 的 ContextPack/Recall 实时 trace；③ Chromium + Webview/Electron 共用 UI 包的测试矩阵思路。
  - 避坑：Electron + NestJS + better-sqlite3 + keytar 原生模块意味着三个平台都要编译原生模块、处理签名公证与自动更新，运维链很重。MemTrace 后端已经是 Rust 单体，没有理由在客户端再塞一个 Node/NestJS 服务。
- **来源**：
  - https://raw.githubusercontent.com/RedisInsight/RedisInsight/main/README.md
  - https://github.com/RedisInsight/RedisInsight/wiki/How-to-build-and-contribute

---

## 6. C 组：向量数据库与图数据库自带客户端（4 个条目）

### C1. Qdrant Web UI

- **定位与投递（官方 README 原文）** [E2]：
  - README 原文："supposed to be served by Qdrant itself, but you can use it as a standalone application. Similar to Kibana for Elasticsearch, but does not require any additional services."
  - **由 Qdrant 主服务进程自身在 `/dashboard` 路径伺服**，**不要求任何额外服务/容器**；同时也支持作为独立静态站构建运行（产物在 `build/` 目录）。[E2/E3]
- **技术栈**：React + MUI（Material UI）+ Axios；构建产物为纯静态文件；路由使用 hash 路由（如 `/dashboard#/tutorial`、`/dashboard#/jwt`）——**hash 路由对静态托管极其友好，不需要 nginx 配置 `try_files` SPA fallback**（对 `/dashboard` 下的多级深链尤其省心；若用 Browser History API 路由则需后端把 `/console/*` fallback 到 `index.html`，两者在文档 02/04 中有取舍对比）。[E2]
- **功能模块** [E2/E3]：
  - **Console**：网页内直接向当前 Qdrant 实例发送 REST 请求（Qdrant 是 REST/gRPC 原生 API 所以直接发 HTTP；**MemTrace 不做 SQL 编辑器，也不鼓励把裸 HTTP/SQL 控制台当主界面**，对应位置用结构化的"领域工具调用预览与结果查看"或 ContextPack 探针替代）；
  - **Collections**：集合列表、详情、搜索、快照上传/下载管理；
  - **Points**：点数据浏览与测试查询（向量/过滤条件测试检索）；
  - **JWT 小工具**（`#/jwt`）、交互式 **Tutorial**、图结构可视化工具。
- **认证与暴露安全** [E3]：本地直连 `http://localhost:6333/dashboard` 无需额外登录（若 Qdrant 配置了 API Key 则在界面填 Key 存浏览器侧）；远程/云集群通过集群 URL + `/dashboard` 加 API Key 访问。官方文档建议远程使用 `ssh -L` 本地端口转发隧道访问，**不要把 6333 管理端口直接暴露到公网**。
- **公共站实测纠正** [E1]：如前所述，`https://demo.qdrant.tech/dashboard` 实际打开的是 Startup Search 示例应用而非 Qdrant Web UI，说明 Qdrant 的公共 demo 域名专门跑演示 App，Web UI 只在真实集群实例上访问。
- **对 MemTrace 的借鉴**：Qdrant 是"**Rust 数据库主二进制内嵌伺服管理 SPA、零附加服务**"路线最贴近的同行业样板。MemTrace 用 Rust（axum）写服务端，内嵌静态目录到 `/console` 在技术栈上完全对齐。
- **来源**：
  - https://github.com/qdrant/qdrant-web-ui
  - https://qdrant.tech/documentation/interfaces/web-ui/

### C2. Milvus：内置 WebUI、Attu 3.0 与 Birdwatcher 三层分工

**三层官方定位分工** [E3/E4]：
- **Milvus 内置 WebUI**：随 Milvus 进程自带的**系统观测界面**（组件状态、指标、配置检查），偏运维监控；
- **Attu**：独立部署的**数据与 Schema 管理、向量检索测试、多集群管理、备份、权限、诊断**图形客户端（Milvus 生态的主力管理客户端）；
- **Birdwatcher**：命令行底层调试与动态配置工具（面向内核专家）。
- 对照启示：**"系统健康观测"与"数据/记忆内容调试治理"是两类心智**。Milvus 把轻量健康页内置进进程，把重数据管理做成独立 Attu；MemTrace 体量与交互逻辑上不需要拆成两个独立部署的产品，用同一前端内的「调试模式 / 治理模式 / 运维模式」即可覆盖，避免两套系统维护成本。

**Attu 3.0 详查（许可证变动 + 双形态分治 + 安全细节，全部 E2 官方 README 与官方博客核实）**：

- **许可证红线（必须先讲）**：
  - Apache 2.0 开源**仅到 v2.5.12**；
  - **自 v2.6.0 起改为专有商业软件（proprietary）**；
  - 结论：**只可借鉴其交互设计与产品机制，严禁复制 v2.6+ 的任何代码、UI 组件源码或图标资产**。
- **形态与"non-Electron"误读纠正**：
  - 提供 **Web App**（Docker 镜像 `zilliz/attu`、K8s 部署、或 Standalone Server `.tar` 压缩包）与 **Desktop App**（macOS `.dmg`、Linux `.AppImage`/`.deb`、Windows `.exe`）；
  - 官方博客提到 "non-Docker, non-Electron package" 时指的是 **Standalone Server 压缩包**（仍然需要目标机安装 **Node.js 24.x** 来跑 Node bundle，只是不用 Docker 也不用 Electron）；而 **Attu 桌面 App 本身仍然是 Electron**（README 多处明确写 `Desktop/Electron builds`、`ATTU_RUNTIME` 环境变量由 Electron 设为 `desktop`、macOS quarantine 处理说明）。这里特别纠正预调研阶段的字面误读。
- **认证按形态分治（行业最佳实践范式，E2）**：
  - **Docker / Server 模式**：默认 `ATTU_AUTH_MODE=local` —— **多用户本地登录**（首访创建管理员账号密码、Session Cookie 认证、默认会话有效期 30 天、HTTPS 或 `X-Forwarded-Proto: https` 时自动给 Cookie 加 `Secure`、支持 `ATTU_ADMIN_RESET_*` 环境变量启动时一次性重置管理员密码）；
  - **桌面 Electron 模式**：默认 **`AUTH_MODE=none`（单用户模式，不做多用户登录界面）**——桌面端直接进入工作区，由本机用户身份保护。
- **本地状态库**：Attu 自带 **SQLite（`/data/attu.db`）**存连接配置、AI 助手会话历史、自定义 skills、LLM 配置与界面偏好，重启不丢（这也是 Attu 需要一个独立服务端进程的原因之一）。
- **多集群与防误操作设计（E2）**：
  - 左侧持久连接列表：每个连接显示绿/红健康状态点、一键切换连接、**必须先 Test connection 通过才允许保存**、支持 TLS / Token / 用户名密码认证；
  - **每个集群独立 workspace 隔离**：切换集群后进入该集群专属工作区上下文，防把生产当测试误操作；
  - 数据导航层级树：`database → collection → partition`；
  - 支持环境变量 `MILVUS_ADDRESS` 预配置默认连接（启动自动建连，免手工填表）。
- **核心功能面（E2）**：
  - Data Explorer（数据网格内联查看/编辑、CSV/JSON/Parquet 导入导出）；
  - Vector Search（向量检索测试面板，可配置外部 embedding provider 把文本转向量再查）；
  - **AI Agent 助手**：50+ Milvus 工具 + 4 个专家诊断技能（集群健康/检索性能/写入诊断/配置审计）；**破坏性/敏感操作弹确认框并列出精确参数等用户批准**；显示每次工具调用记录与 token 用量；
  - Prometheus 指标面板与集群拓扑图、GUI 备份恢复（S3/MinIO/GCS/Azure）、REST API Playground、RBAC 管理、Task Queue、Slow Request（慢请求）、Audit Logs。
- **审计与 SSRF 防护细节（可直接借鉴进文档 04，E2）**：
  - 审计日志存 Attu 自己的 SQLite（与 Milvus 原生日志分开）；**只审计写操作**（浏览/查询不记审计以免噪音爆炸）；默认保留 **90 天**自动清理（`ATTU_AUDIT_RETENTION_DAYS`）；**字段名含 `password` / `token` / `secret` / `apiKey` / `privateKey` / `cert` / `credential` 自动脱敏**（不记明文）；
  - **SSRF 防护默认生产开启**：目标为私网/回环 IP（**包含域名解析后的 IP**，防 DNS rebinding 绕过字面判断）需在 `ATTU_SSRF_ALLOWLIST` 显式放行；云元数据地址 `169.254.169.254` 与 `metadata.google.internal` **永远硬封禁不可 allowlist**；拒绝 URL 中内嵌用户名密码（`user:pass@host`）。
- **容器部署经典坑（README FAQ 明示，E2）**：`MILVUS_ADDRESS` 填 `localhost` / `127.0.0.1` 时指向的是 **Attu 容器自己**而不是宿主机上的 Milvus，导致连不上，必须填 Docker Compose 服务名或 `host.docker.internal`。
- **来源**：
  - https://github.com/zilliztech/attu （README）
  - https://milvus.io/blog/attu-3-0-beta.md
  - https://milvus.io/docs/quickstart_with_attu.md
  - https://www.droptica.com/blog/attu-ui-introduction-graphical-interface-milvus-database/ （E4，仅用于三层工具定位交叉印证，具体结论均已对齐官方文档）

### C3. Dgraph Ratel

- **形态与运行方式** [E2/E3]：
  - 定位："Ratel is the Dgraph IDE"；
  - Web 应用，纯静态前端构建，**不需要与 Dgraph 绑定的后端代理**：跑在浏览器里，用户在界面填入 Dgraph Alpha 服务地址后，**浏览器直接向该 Alpha 的 HTTP 端点发查询**（纯前端直连后端 API 架构）；
  - 官方支持 `docker run -p 8000:8000 dgraph/ratel:latest` 本地起容器（`http://localhost:8000`），也支持按 `INSTRUCTIONS.md` 编译独立二进制运行，还发布为 `@dgraph/ratel` 相关静态包/CLI；
  - 官方曾托管公共在线实例 `https://play.dgraph.io`。
- **功能模块** [E3]：Schema 查看与编辑（Dgraph 类型/谓词/索引方向）、查询与变更（DQL 查询编辑器 + JSON 结果）、数据可视化（把查询结果画成节点-边图并支持展开邻居）、集群健康节点列表与备份管理。
- **公共站在线走查** [E1]：`https://play.dgraph.io/` 本次浏览器访问报 `ERR_CONNECTION_CLOSED` 未能打开（详见第 3 节）。这提示纯前端"公共在线 IDE 连任意数据库"模式对外部托管可用性和跨域配置高度敏感。
- **纯前端直连模式的利弊分析（对 MemTrace 很重要）**：
  - 优点：不需要给 Web UI 配后端 BFF，任何静态服务器甚至本地双击 HTML 都能跑；后端 CORS 一开就能跨机器连多个环境。
  - 缺点与风险：
    1. 每个 MemTrace 实例都必须配置 CORS 允许前端所在域（Cognee/Attu 都踩过 CORS 与 Origin 匹配坑）；
    2. 浏览器直接持有后端 API Key/Bearer（存 localStorage 易被 XSS 偷，存内存刷新即丢）；
    3. 如果用户连的是 `https://console.x.com` 页面而 MemTrace 是内网 `http://192.168.x.x:8765`，会撞上**浏览器混合内容（Mixed Content）拦截**与 **Private Network Access（PWA / CORS-RFC1918）预检拦截**——公网 HTTPS 页面调内网 HTTP 服务在现代 Chrome 中默认被禁。
  - 因此 Ratel 的"纯前端直连"只适合做**备选投递方式 B（独立静态 SPA）**，不适合做默认主投递；默认主投递 A（同源内嵌 `/console`）没有跨域与混合内容问题。
- **来源**：
  - https://raw.githubusercontent.com/dgraph-io/ratel/main/README.md
  - https://docs.dgraph.io/ratel/

### C4. Neo4j Browser 与 Bloom（图数据库的"双界面分工"）

- **Neo4j Browser**：面向**写 Cypher 查询的开发者**。上方 Cypher 查询框 + 下方多帧（frame）结果流（每个查询结果是一张独立卡片帧，可切换 Graph 图视图 / Table 表格视图 / Code 原始 JSON / Plan 执行计划；帧可固定、翻历史）。[E3]
  - **借鉴点**：**"每次查询产生一张可留存的结果帧（result frame）"**的交互非常适合调试台：开发者调一次 `ContextPack` 参数 → 生成一张结果卡片（带参数摘要、token 用量、时间戳），再改一个参数（比如关掉 `dense` 通道或调小 `token_budget`）→ 在旁边生成新结果帧，**多张帧并排放着对比**，不用反复切历史记录。这比只能看"上一次结果"的工具调试效率高得多。
- **Neo4j Bloom**：面向**不写代码的业务探索者**的无代码图探索界面。[E3]
  - 近自然语言搜索（输入实体名/关系词联想出搜索短语）、**Perspective（视角）**：保存一套"关注哪些实体类型、什么颜色、什么关系、默认展开深度"的视图配置，业务人员只在自己关心的视角里探索；
  - 交互以画布为中心：点节点展开邻居、框选高亮、右侧检查器看属性与过滤、按属性配色和大小映射；
  - **Web 版（Bloom in Browser / Cloud）与 Neo4j Desktop 内嵌版的核心交互能力几乎一致**——图探索 UI 跑在浏览器还是桌面壳里，用户感知不到本质差别，再次印证"界面技术选 Web、壳是可选投递方式"的判断。
- **两者对 MemTrace 分工的映射**：
  - 开发者查记忆 = 「ContextPack 实验室（可留存多组对比帧）」；
  - 非技术/领域专家浏览记忆 = 「时序图谱探索（支持保存"视角/Perspective"：例如"只看冲突相关实体""只看某 Agent 亲历的事实""隐藏已失效边"）」。
- **说明**：Neo4j Sandbox / Aura 均需登录，本轮未登录；结论基于官方文档（E3）。
- **来源**：
  - https://neo4j.com/docs/desktop/current/explore/
  - https://neo4j.com/docs/bloom-user-guide/current/

---

## 7. D 组：协议级 UI 投递形态 —— MCP Apps（SEP-1865）

MCP Apps 不是某个具体竞品，而是 **MCP 官方扩展规范定义的"工具结果自带交互式 UI 卡片"机制**。由于用户明确要求 MemTrace 原生支持 MCP 工具接口、且记忆要能通过 MCP 挂载给不同智能体，MCP Apps 是除"独立管理后台（Web/桌面）"之外，**唯一能直接把记忆调试/溯源/审批卡片嵌进 Agent 对话现场**的形态。

### 7.1 规范状态与客户端生态（E2/E3 已核实）

- **规范状态**：**`2026-01-26` 版为 Stable（稳定版）**，`draft` 分支继续演进开发；仓库为 `modelcontextprotocol/ext-apps`（Apache 2.0），提案编号 **SEP-1865**。
- **官方 README 列出的已公开支持客户端（以徽章与官方文档链接列出）**：**ChatGPT**（支持 MCP Apps）、**Claude**（Connectors 支持 MCP Apps）、**VS Code**（2026-01-26 官方博客宣布支持 MCP Apps）、**Goose**（Block 开源 Agent）、**Postman**、**MCPJam**、**mcp-use inspector**、**Alpic playground**。官方同时提示"Host support varies"，各宿主具体支持子集以官方客户端矩阵页为准。
- **重要架构边界（官方 README 明确声明）**：该仓库**没有官方"标准宿主（supported host）"产品实现**，只提供参考实现 `examples/basic-host` 与三种角色的 SDK：
  - `@modelcontextprotocol/ext-apps`：写 View（卡片前端，`App` 类、`PostMessageTransport`）；
  - `@modelcontextprotocol/ext-apps/react`：React hooks（`useApp`、`useHostStyles` 等）；
  - `@modelcontextprotocol/ext-apps/app-bridge`：给想自己当宿主的人嵌入 View 并与 View 通信（支持 Web 宿主场景）；
  - `@modelcontextprotocol/ext-apps/server`：给 MCP Server 作者在工具上注册 UI 元数据与 `ui://` 资源。
  - 另外官方提到社区 `mcp-ui` 客户端 SDK 实现了完整 MCP Apps 框架，部分宿主使用它或自研实现。
- **版本兼容**：SDK 已进入 `2.x`（要求 Node.js 20+，`@modelcontextprotocol/core` / `@modelcontextprotocol/client` `^2.0.0` peer），**`ext-apps` 1.x 与 2.x 的线协议（wire protocol）保持不变**：2.x 写的 View 可以在 1.x 宿主里跑，2.x 宿主也能渲染 1.x View。这降低了现在投入的风险。
- **4 个官方 Agent Skills**（帮助 AI 编码代理生成/改造 MCP App）：
  - `create-mcp-app`（从零脚手架）、`migrate-oai-app`（把 OpenAI Apps SDK 应用迁移为 MCP Apps）、`add-app-to-server`（给现有 MCP Server 的工具加 UI）、**`convert-web-app`（把现有 Web App 改造成"Web 与 MCP App 双模"混合应用）**——最后一个直接意味着：**如果 MemTrace 先用标准 React Web 技术开发控制台，未来可以借助 `convert-web-app` 的路径把选定子视图包装成 MCP App 卡片，不需要重写两套 UI**。
- **Starter 模板覆盖框架**：React、Vue、Svelte、**Preact**、Solid、Vanilla JS 官方都有示例。

### 7.2 线协议与资源契约（逐条对照 `apps.mdx` 规范原文，E2）

- **扩展 ID 与能力协商**：`io.modelcontextprotocol/ui`。客户端在请求 `_meta` / capabilities 的 `extensions` 中声明：
  `"io.modelcontextprotocol/ui": { "mimeTypes": ["text/html;profile=mcp-app"] }`。
- **强制向后兼容（底线要求）**：不支持该扩展的宿主仍必须拿到**有用的文本回退结果**（MemTrace 现有 12 个工具返回 `structuredContent` + 简短 `TextContent`，天然满足文本回退底线）。
- **资源 URI 与 MIME 硬要求**：
  - 资源 URI **MUST** 以 `ui://` 开头；
  - `mimeType` **MUST** 为 **`text/html;profile=mcp-app`**；
  - 内容放在 `resources/read` 结果的 `text`（内联 HTML 字符串）或 `blob`（base64 编码）中，且必须是合法 HTML5 文档；
  - 工具通过 **`_meta.ui.resourceUri`** 字段关联该资源（注意：扁平写法 `_meta["ui/resourceUri"]` **已废弃**，文档与代码示例务必使用嵌套的 `_meta.ui.resourceUri`）。
- **HTML 内容打包形态**：因为 `resources/read` 返回的是一份 HTML 文档字符串，最稳妥的方式是用 **Vite 单文件构建插件（如 `vite-plugin-singlefile` 类方案）把该卡片的 JS/CSS 全部内联进单个 HTML 文件**——这样 CSP `script-src 'self' 'unsafe-inline'`（或宿主仅允许的 inline script）下不依赖外部静态资源服务器，天然可在宿主沙箱中离线运行。
  - 注意：MCP Apps 默认 CSP 里 `script-src 'self' 'unsafe-inline'`、`connect-src 'none'`，如果卡片里再 `<script type="module" src="./assets/index-xxx.js">` 引用外部相对 JS 文件，在 `ui://` 自定义协议源下很可能加载失败或被 CSP 拦截。**所以 MCP App 卡片必须是 self-contained 单 HTML（JS/CSS 内联）**，不要复用主控制台那种外链 hashed JS/CSS 的多文件构建形态（可以共享 React 组件源码，用单独的 Vite 构建入口打成单文件）。

### 7.3 CSP、权限与沙箱安全模型（规范强制级要求，E2）

- **`ui.csp` 可声明字段（精确拼写已核对规范 TypeScript 定义）**：
  - `connectDomains?: string[]` → 映射 CSP `connect-src`（控制 `fetch` / `XMLHttpRequest` / `WebSocket` 可连的源）；
  - `resourceDomains?: string[]` → 映射 CSP `script-src` / `img-src` / `style-src` / `font-src` 等资源源；
  - `frameDomains?: string[]` → 映射 `frame-src`（允许嵌套 iframe 的源，未提供则默认 `frame-src 'none'`）；
  - `baseUriDomains?: string[]` → 映射 `base-uri`（未提供则默认 `base-uri 'self'`）；
  - 另有 `permissions`（如 `camera` / `microphone` / `geolocation`）映射 iframe `allow` 权限策略属性。
- **省略 `ui.csp` 时宿主的强制默认（规范第 275–284 行原文）**：
  ```text
  default-src 'none';
  script-src 'self' 'unsafe-inline';
  style-src 'self' 'unsafe-inline';
  img-src 'self' data:;
  media-src 'self' data:;
  connect-src 'none';
  ```
  另加 `frame-src 'none'`、`base-uri 'self'`（见规范第 1740–1742 行）。
- **Host 只能收紧不能放宽**：Host MAY further restrict, **MUST NOT allow undeclared domains**（即使宿主愿意放宽，也不能放行 View 未在 `ui.csp` 中声明的域）；Host SHOULD 记录 CSP 配置供安全审计。
- **关键含义**：默认情况下卡片 **`connect-src 'none'`——卡片里的 JS 根本不能自己 `fetch` 任何网络地址！** 它要拿数据只能走两条路：
  1. 通过宿主桥（`PostMessageTransport`）调用宿主代理的 MCP `tools/call` / `resources/read`（数据经宿主鉴权后传进卡片——这就是 Prisma Studio 所说 "needs no database credentials in the browser" 的原理）；
  2. 如果确实需要卡片直接 `fetch` 你自己的 MemTrace API，必须显式在 `ui.csp.connectDomains` 声明 API origin，且宿主允许该域、接口允许 CORS——但这会把 Bearer token 带进沙箱 iframe，**安全上远逊于走宿主桥**。**MemTrace 的 MCP App 卡片应坚持 `connect-src 'none'`，一切数据调用经宿主桥走 `tools/call`。**
- **沙箱 iframe 强制要求与双 iframe 架构**：
  - View 必须在 sandbox iframe 中运行；若宿主本身是 Web 页面（例如 ChatGPT 网页版），规范 **MUST 要求采用双 iframe 架构**（Host 页面 → 中间层 **Sandbox proxy iframe**（与 Host **不同源**）→ 内部 View iframe），防止卡片脚本通过 `window.parent` 直接摸到宿主页面 DOM/Cookie；
  - iframe sandbox 权限涉及 `allow-scripts`、`allow-same-origin`（内层在沙箱代理隔离下赋予）；
  - **严格握手顺序**：
    1. 内层发出 `ui/notifications/sandbox-proxy-ready`（沙箱代理就绪，由代理发出）→
    2. Host 发送 `ui/notifications/sandbox-resource-ready`（携带 HTML 内容、`csp`、`permissions`）→
    3. View 加载后发送 JSON-RPC 请求 `ui/initialize` →
    4. View 收到初始化结果后发送通知 `ui/notifications/initialized`；
    - **规范强制：Host 在收到 `ui/notifications/initialized` 之前，不得向 View 发送业务消息（如 `tool-input`）。**（如果业务方自己写宿主或调试桥，顺序错会导致首包工具输入丢失，卡片空白。）

### 7.4 工具可见性（`visibility`）与消息清单（对 MemTrace 最关键的约束）

- **工具可见性分层**：
  - 工具 `_meta.ui.visibility` 默认值为 **`["model", "app"]`**；
  - 当设为 **`["app"]`** 时：**宿主 MUST 不把该工具放进给模型看的 `tools/list`，并且拒绝 App 去调用任何 `_meta.ui.visibility` 中不含 `"app"` 的工具的 `tools/call`**。
  - **设计红利**：MCP Apps 规范原生提供了"**只给管理卡片用、不占用模型工具目录和 token 预算**"的工具类型！这正好解决了"管理辅助操作"与"模型可用工具"分离的问题。
- **⚠ 与 MemTrace 现有 12 工具契约的碰撞与解法（必须在设计阶段说清楚）**：
  - MemTrace 当前 `tools/list` **固定返回 12 个 `memtrace_*` 工具，且有测试硬编码断言 `tools.len() == 12`**（`mcp_protocol.rs`）；ADR-004 同时强调：`tools/list` **不得因其他工具调用的副作用在同一连接上变化**，只能因请求授权凭证不同而不同（MCP 规范 MUST NOT）。
  - **不推荐做法 A**：直接给现有 `memtrace_recall` / `memtrace_context` 等常用工具加上 `_meta.ui.resourceUri`——后果是模型每次正常调用召回工具时，ChatGPT/Claude 对话里都会弹出一张大卡片，打扰对话流；而且 `memtrace_context` 的 `_meta.ui.visibility` 不能简单改成 `["app"]`（否则模型在 `tools/list` 里看不到它，直接废掉核心工具！）。
  - **可选方案对比**：
    - **方案 U1（推荐 P2 稳妥路线）**：**不动现有 12 个工具的定义与 `visibility`（模型默认无感），新增极少量专门供 App/人触发的卡片工具，设置 `_meta.ui.visibility = ["app"]`**。因为 `visibility:["app"]` 的工具按规范 **MUST NOT 出现在给模型的 `tools/list` 中**，如果 `rmcp` 服务端在生成 `tools/list` 响应时能按规范过滤掉 `visibility` 不含 `"model"` 的工具，模型看到的 `tools/list` **仍然是精确的 12 个工具**（现有断言 `len == 12` 完全不用改！），而支持 MCP Apps 的宿主内部 App 通道可以调用这些 `["app"]` 工具。
      - **需要在开发期验证的前提**：当前使用的 `rmcp` 版本是否原生支持按 `_meta.ui.visibility` 过滤 `tools/list` 输出；如果不支持，由 MemTrace 服务端在 MCP handler 包装层过滤 `tools/list` 结果（过滤掉 `_meta.ui.visibility` 不含 `"model"` 的项），**这不违反"不因其他工具调用副作用变化"规则**，因为它是静态声明过滤而非动态状态变化。同时 ADR-004 文档届时需补充一句"`tools/list` 对模型恒为 12 个模型可见工具"。
    - **方案 U2（零新增工具的极简路线）**：不给任何工具加 `resourceUri`，完全不做 MCP Apps（控制台本身已是 Web，浏览器里一样能开 `https://host/console`）。如果团队评估"开发者在 IDE 里看浏览器控制台"已足够，U2 最省事。**本报告把 MCP Apps 放在 P2（演进项）而非 MVP（P0），理由正是优先保证核心调试台与 12 工具契约稳固。**
- **标准消息清单（写卡片/宿主对接时以这些为准，均已核对规范原文）**：
  - Host → View 通知：
    - `ui/notifications/tool-input`：完整工具入参（**必须在 `tool-result` 之前发送，且至多发送一次**）；
    - `ui/notifications/tool-input-partial`：流式部分入参（可选；一旦发了完整 `tool-input` 必须停止发送 partial）；
    - `ui/notifications/tool-result`：工具执行结果；
    - `ui/notifications/tool-cancelled`：工具被取消通知（**强制**，View 收到应停止加载态并提示已取消）；
    - `ui/resource-teardown`：资源/iframe 拆除前通知（View 做清理）；
    - `ui/notifications/host-context-changed`：主题（light/dark）、可用尺寸、显示模式、宿主 locale 等上下文变更（卡片据此跟随 ChatGPT/Claude 深色模式）。
  - View → Host 请求 / 通知：
    - `ui/open-link`（请求）：请宿主在外部浏览器打开链接（沙箱卡片**不能直接 `window.open` 跳出宿主控制**）；
    - `ui/message`（请求）：往宿主聊天窗发送一条用户消息（例如"请帮我重新分析这几条冲突记忆"——会触发新一轮对话，要慎用并弹确认）；
    - `ui/request-display-mode`（请求）：请求切换显示模式，枚举值已核实为 **`"inline" | "fullscreen" | "pip"`**。View 必须在 `ui/initialize` 的 `appCapabilities.availableDisplayModes` 中声明自己支持的模式（例如 `["inline", "fullscreen"]`）；Host 也只能切换到自己在 `HostContext.availableDisplayModes` 声明支持、且在 View 声明列表中的模式，并返回实际生效的 `mode`。全屏看图谱/看长 trace 就靠它；
    - `ui/update-model-context`（请求）：**更新后续对话的模型上下文而不立即触发一轮生成**。规范说明宿主可延迟到下一次用户消息时附带，或对重复更新去重。
      - **对 MemTrace 杀手级用法**：开发者在 ChatGPT/Claude/VS Code 里排查 Agent 记忆问题，在 MCP Apps 卡片里勾选了 3 条相关记忆 + 1 条冲突证据 → 点「带入后续分析上下文」→ 调 `ui/update-model-context` 把这几条的 `uri`、摘要与原文 quote 放进模型后续可见上下文，**不突然打断当前对话另开一轮**，用户接着输入"基于这几条证据帮我修正这条规则"即可。
    - `ui/notifications/size-changed`（通知）：View 高度自适应（auto-resize）时**必须发送**，宿主据此调整 iframe 高度防止内容被截断。
- **来源**：
  - https://github.com/modelcontextprotocol/ext-apps
  - https://raw.githubusercontent.com/modelcontextprotocol/ext-apps/main/README.md
  - https://github.com/modelcontextprotocol/ext-apps/blob/main/specification/2026-01-26/apps.mdx
  - https://apps.extensions.modelcontextprotocol.io/

---

## 8. 跨产品汇总矩阵（17 个条目横向对比）

> 说明："—"表示官方资料未见该能力或不适用；所有判断基于上文各卡片标注的 E1–E3 证据，未核实项不做美化。

### 8.1 形态、投递、运行时依赖、认证与许可证

| # | 产品 / 项目 | 投递形态 | 前端技术栈 | 运行时是否需额外 Node/独立前端容器 | 认证与凭证存放 | 许可证与复用约束 |
| --- | --- | --- | --- | --- | --- | --- |
| A1 | Letta ADE | Web 工作台（托管网页连本地或云端 Server） | React 系 Web 应用 [E3] | 用户侧不需要；官方托管网页或自托管 Web | 连 Server 凭证 / 平台账号 [E3] | 本轮未核对 LICENSE 原文，仅借鉴交互 |
| A2 | Mem0 Self-hosted Dashboard | 独立 Next.js Web 服务（`:3000`）+ FastAPI（`:8888`） | Next.js（React）[E2] | **是**：独立 Next.js 前端容器 + `mem0_app` 库 | 人：JWT 登录（自建用户库）；机：`X-API-Key`；默认强制认证 [E2] | 仅借鉴设计；OpenMemory 已日落移除 |
| A3 | Zep Cloud Dashboard / Graphiti | SaaS Web 控制台；开源 Graphiti 无官方富 UI | Web（未深入核实内部库） | SaaS 无需自部署；Graphiti 仅框架/MCP Server | SaaS 账号 + 细粒度 Dashboard 可见性策略（服务端过滤）[E3] | Graphiti 开源框架（无官方 UI 可复制）；Zep UI 闭源仅借鉴交互 |
| A4 | Cognee UI | Next.js Web（本地子进程 `:3000` 或 `cognee-ui` 容器） | Next.js（React），与 Cloud 同码 [E3] | **是**：需 Node/npm 或独立容器；pip 首启联网下载前端包 | 本地登录 Cookie + CORS origin 精确匹配（多坑）[E3] | 仅借鉴交互，避坑其 SSR 代理架构 |
| A5 | LangSmith Studio | Web（LangSmith 平台内） | Web（React 系）[E3] | SaaS 无需；连接本地 Agent Server | LangSmith 账号 / API Key [E3] | 商业平台闭源，仅借鉴交互 |
| A6 | MemOS Local Viewer | **内嵌在插件自带 HTTP server 的 `/ui/` 路径伺服** + 可独立静态嵌入 | **Vite + Preact + signals，零 CSS 框架，hash router** [E2] | **否**：纯静态产物由后端直接伺服（gzip <60KB） | `Bearer` 或 `x-api-key`；SSE 用 `fetch`+`ReadableStream` 带头 [E2] | 开源仓库组件；借鉴其模式，自用代码仍建议自写 |
| A7 | mcp-memory-service | **单进程同端口内嵌 Web Dashboard（`:8000`）** | 服务端内嵌 Web UI [E2] | **否**：单 Python 进程同时跑 MCP/REST/OAuth/UI | OAuth 2.0（支持 DCR）/ API Key [E2] | Apache 2.0（README 明示） |
| B1 | DBeaver | **原生桌面**（另有 VS Code/Eclipse 插件） | Java / Eclipse OSGi SWT | 无需浏览器/Node，但需 JVM 桌面环境 | 数据库账号密码存 OS 钥匙串/KeyStore；SSH 隧道 [E2] | CE 版 Apache 2.0 |
| B2 | CloudBeaver | Web（Java Jetty 服务端 + React 浏览器端） | React + TypeScript，GraphQL [E2] | 需 Java OSGI/Jetty 独立服务容器 | 自建多用户账号/权限/项目体系 [E2] | CE 版 Apache 2.0；changelog 暴露多起 Web 安全修复史 |
| B3 | Prisma Studio | **浏览器本地服务 + VS Code Webview 内嵌 + 可嵌入组件/MCP App** 三栖 | React + TypeScript（`studio-core`）[E2] | 本地 CLI 临时拉起，或纯组件嵌入宿主，无需常驻独立 UI 服务器 | 继承 Prisma 连接；**MCP App 模式浏览器不持库凭证** [E2] | 仅借鉴交互契约；嵌入宿主 props 设计非常成熟 |
| B4 | pgAdmin 4 | **Web（Flask 服务端）+ Electron 桌面壳包本地 Flask** | React + Material UI [E3] | 桌面版内嵌 Python server；Web 版需 Flask 服务 | 桌面单用户免登；Web 多用户 Flask-Security [E3] | 仅借鉴 `NodeView` 树节点 REST 契约 |
| B5 | Supabase Studio | Web（云端控制台同码；自托管独立 Compose 服务） | Next.js + Tailwind [E2] | **是**：自托管需独立 Studio 容器 | 服务端持有 `SUPABASE_SERVICE_KEY`（绕 RLS）[E2] | 仅借鉴"项目部署配置不进 UI"边界原则 |
| B6 | RedisInsight | **Electron 桌面 + Docker 单容器 Web + VS Code 扩展** | React + Vite；后端 NestJS；SQLite/keytar [E2] | 桌面 Electron 内嵌 NestJS；Web 为 NestJS 单容器伺服 UI | keytar 存 OS 钥匙串；本地 SQLite 存连接 [E2] | **SSPL**：严禁复制源码，仅借鉴架构 |
| C1 | Qdrant Web UI | **内嵌于 Qdrant 进程 `/dashboard` 伺服**（也可独立静态托管） | React + MUI + Axios，hash 路由 [E2] | **否**：不增加任何服务 [E2] | 界面填 API Key（开启鉴权时）；官方建议 SSH 隧道勿裸开公网 [E3] | 开源；借鉴内嵌静态伺服路线 |
| C2 | Milvus 内置 WebUI / Attu 3.0 | 内置 WebUI 随进程；Attu 提供 **Web Docker/Server + Electron 桌面** | Web（Node 服务端）+ Electron 壳 [E2] | 内置 WebUI 否；Attu **是**（Docker/Node 24.x 或桌面 Electron） | Server 默认本地多用户 Session Cookie（`AUTH_MODE=local`）；**桌面默认 `AUTH_MODE=none` 单用户免登**；SQLite `attu.db` [E2] | **≤2.5.12 Apache 2.0；≥2.6.0 专有商业软件**：严禁复制 ≥2.6 代码/图标 |
| C3 | Dgraph Ratel | 静态 Web IDE（Docker `:8000` / 二进制 / 在线站） | Web 前端，**纯前端直连 Alpha HTTP** [E2/E3] | Docker 起一个轻静态服务或本地二进制；无额外数据库代理 | 界面填 Alpha 地址与凭证，浏览器直连后端（需 CORS）[E3] | Apache 2.0（README 明示） |
| C4 | Neo4j Browser / Bloom | Browser：Web/桌面内嵌；Bloom：Web 与 Desktop 内嵌同能力 | Web 技术 [E3] | 随 Neo4j/Workspace 提供 | Neo4j 连接凭证 [E3] | 商业/闭源界面，仅借鉴 Browser 结果帧与 Bloom Perspective 心智 |
| D | MCP Apps（协议规范） | **宿主对话内联沙箱 iframe 卡片**（`ui://` HTML 资源） | 任意前端框架，**单文件 HTML（JS/CSS 内联）**最佳 [E2] | 由宿主（Claude/ChatGPT/VS Code 等）渲染，无需自己部署 UI 服务 | **卡片不持凭证**，经宿主桥调 `tools/call`（默认 `connect-src 'none'`）[E2] | Apache 2.0 规范与 SDK |

### 8.2 核心交互能力、写操作门控与对 MemTrace 的借鉴点

| # | 产品 / 项目 | 左树 / 导航心智 | 非 SQL 浏览与写操作边界 | 图谱 / 溯源可视化 | 历史回放 / 版本 / 差异 | 最值得 MemTrace 借鉴的 1–2 点 |
| --- | --- | --- | --- | --- | --- | --- |
| A1 | Letta ADE | 围绕"单个 Agent"而非数据库层级 | Core Memory Block 可直接编辑；Archival 监控搜索 | Context Window Viewer 看上下文实际装入内容 | 会话与状态观察；`.af` 文件迁移 | 三栏 IDE（配置/参数 → 模拟 → 状态可视化）与"上下文窗口查看器" |
| A2 | Mem0 Dashboard | `Memories` / `Entities`（按 user/agent/run 属主）/ `Requests` / `API Keys` | 记忆浏览过滤；Entities 支持按属主级联删除 | 基础记忆列表，无强图谱画布 | Requests 记录 API 调用日志（提醒日志量增长与定期 prune） | 主体归属聚合视图；运维侧显式警示审计/日志行数膨胀（86.4 万行/天 @10rps） |
| A3 | Zep / Graphiti | 用户/剧集（threads/episodes）→ 上下文图谱 | 助手**严格只读**；权限策略只减不加 | **事实在边上**带有效/失效时间 + 源 Episode 链接；有界画布 + "Not on canvas" 区 + 步骤↔画布高亮 | 事实有效期与失效时间 | 服务端出口过滤（F12 也拿不到）、直接 URL 访问表现同不存在、失败关闭 503、画布截断诚实标注 |
| A4 | Cognee UI | `Datasets` / `Search` / `Skills` / `Sessions` / `Graph` | 本地与云端同码，隐藏云专属页面但留营销文字占位 | Graph 图谱可视化（走 Next.js 代理踩了容器 localhost 502 坑） | Sessions 维度查看 | **反面教材**：独立 Next.js 代理导致跨端口 Cookie、CORS、容器内 localhost 自指、首启联网下载 UI——坚定我们纯静态同源方案 |
| A5 | LangSmith Studio | Threads 会话树 + Assistants | Graph mode（专业）/ Chat mode（简洁）切换；长期记忆管理 | Agent 图架构与节点状态可视化 | **Checkpoint time travel 查看任意点状态并 fork 分叉** | 专业/简洁双模式切换；回溯历史与 `fork` 分支联动；`session_id` 维度回放 |
| A6 | MemOS Local Viewer | `Overview` / `Sessions` / `Memories` / `Skills` / `Events` | **read-mostly 读为主**；写操作极窄且**强制确认步骤**（反馈、技能 retire） |  ranked hits 检索排序展示、Session trace 时间线 | 轻量 Events/Logs 尾部流 | 内嵌 `/ui/` 伺服、read-mostly 哲学、`fetch`+`ReadableStream` 带 Bearer 解析 SSE、紧凑 hash 深链 |
| A7 | mcp-memory-service | 8 Tab（Dashboard/Search/Browse/Documents/Manage/Analytics/Quality/API Docs） | 记忆管理与质量页 | 3D 知识图谱 + 因果关系边（causes/contradicts） | superseded 信念取代标记 | SSE 实时推送其他 Agent 写入动态（共享记忆可观测）；按 `X-Agent-ID` 归属过滤 |
| B1 | DBeaver | Database Navigator（连接→库→Schema→表），Simple/Advanced | Data Editor 网格 + **References 引用关系面板**；SQL 编辑器 | ER Diagrams 外键关系图 | 数据对比（Data compare） | 左树过滤/收藏、**References 引用面板**（对应证据/修订关联跳转）、环境分组 |
| B2 | CloudBeaver | Database Navigator（多用户共享项目） | Data Editor + References panel；大表强制分页（修过未加 LIMIT 撑爆内存） | 轻量关系展示 | 后台任务进度（WebSocket，断开后降级 long-polling 曾卡死） | References panel；反面教训：XSS 消毒、session fixation、路径遍历、中文输入法 `isComposing` 处理 |
| B3 | Prisma Studio | **左栏一次只聚焦一个数据源**，关系导航跳转 | **以非 SQL 网格浏览/筛选为核心**；过期请求 AbortController 中止；横向虚拟化 | Schema Visualizer（ELK 正交布局 + 手动位置记忆 + 一键重置） | **History 流 + Scope Banner 作用域横幅**；**Migrations UML diff 画布**（缺数据不画成全删） | `allowedViews`/`chrome` 嵌入裁剪 fail-closed、Scope Banner、diff 防"缺数据画成全删"、MCP App 浏览器零凭证 |
| B4 | pgAdmin 4 | 对象树 `NodeView` 统一 REST 接口（list/children/statistics/dependencies） | 表数据网格 + 对象 DDL/属性面板 | Dependencies 依赖视图 | 对象 DDL 历史与备份恢复向导 | 左树子节点统一响应信封契约；桌面免登/服务端多用户分治 |
| B5 | Supabase Studio | Table Editor / Policies / Roles / API 文档 | 表格编辑 + 策略管理；**明确声明部署配置管理 out of scope** | — | SQL/迁移记录 | **部署与密钥配置不进管理 UI** 的克制边界 |
| B6 | RedisInsight | Browser 树/键浏览 + 多连接管理 | 多格式值查看、批量删除确认；Workbench 命令行 | 插件化自定义可视化 | Profiler 实时命令流、SlowLog 慢查询 | OpenAPI 自动生成前端 `api-client`、Profiler/SlowLog 对应召回 trace 与慢检索、Chromium+壳双 E2E |
| C1 | Qdrant Web UI | Collections → Points | Points 浏览与测试查询；Console 发 REST；快照上传下载 | Graph 可视化工具 | Collections 快照管理 | **Rust 主进程 `/dashboard` 内嵌伺服 SPA 零附加服务**；hash 路由免配 nginx fallback |
| C2 | Attu 3.0 | 左栏持久连接列表（健康点+Test 后才保存）→ 每集群独立 workspace → `db→collection→partition` 树 | Data Explorer 内联编辑、多格式导入导出；AI Agent 敏感操作列精确参数等批准 | 拓扑图 + 指标面板 | Task Queue、Slow Request、Audit Logs（只审写、90 天清理、敏感字段脱敏） | 集群 workspace 隔离防误操作、Test connection 后再保存、桌面免登/Web 多用户分治、审计脱敏与 SSRF 硬封禁规则 |
| C3 | Dgraph Ratel | Schema 面板 + 查询编辑器 + 结果画布 | 查询与 Schema 管理（直接浏览器发 HTTP） | 查询结果节点-边图展开 | 集群节点与备份视图 | 纯静态前端多环境连接参考（同时警示跨域 CORS 与公网 HTTPS 调内网 HTTP 的 Mixed Content 拦截） |
| C4 | Neo4j Browser / Bloom | Browser：查询历史帧列表；Bloom：Perspective 视角切换 | Bloom 无代码点选展开探索，Browser 以查询驱动 | Browser 每查询一张独立结果帧（图/表/JSON 切换）；Bloom 视角化画布探索 | Browser 查询帧可留存对比 | **Browser 可留存结果帧并排对比**（用于 ContextPack 多参数对比）；**Bloom Perspective 视角保存**（用于图谱预设过滤视角） |

---

## 9. 跨行业共性规律（8 条结论）

1. **规律一：真正主流的"桌面客户端"绝大多数内核就是 Web 页面，桌面与页面不是技术路线的对立，只是投递壳不同。**
   - 实证：pgAdmin 4 桌面版是 Electron 包本地 Flask + React（官方文档 E3）；RedisInsight 桌面是 Electron 拉 NestJS + React/Vite，Web 版是同一个 React/Vite 由 NestJS 伺服（构建 Wiki E2）；Attu 桌面是 Electron 包其 Web App（README E2）；Neo4j Bloom 在 Web 与 Desktop 内嵌交互几乎一致（E3）；DBeaver 为了上 Web 专门做了 CloudBeaver 复用 headless 内核。
   - 推论：对 MemTrace 而言，**"要不要开发两套 UI"是伪命题，"用 Web 技术开发一套前端后，默认用浏览器打开还是套个桌面壳分发"才是真问题**。这一点在文档 02 的加权矩阵中拆成独立维度评分。

2. **规律二：专业记忆管理界面的共识是 "read-mostly（读为主），写操作收窄到显式动作并强制确认"，而不是 Excel 式全表随便改。**
   - 实证：MemOS Local Viewer 把 "Stay out of the algorithm's way" 列为第一设计目标，只保留反馈、技能 retire、key 保存等少数显式写且强制确认（E2）；Attu AI Agent 对破坏性操作弹精确参数确认（E2）；Zep 图谱助手直接做成只读（E3）。
   - 对 MemTrace 强化：由于 MemTrace 底层是不可变修订 + 双时态事件（ADR-002），天然比传统表格更适合这种写哲学——**UI 上连"编辑单元格"都不要做成双击即改**，而是提供「纠正（correct）」「失效（invalidate）」「取代（supersede）」「擦除（erase）」等语义明确的领域动作按钮，每个动作弹出解释其后果（产生新修订、旧值如何闭合 `valid_to` 或如何写 `retracted` 事件）的确认框。

3. **规律三：独立 Next.js / SSR 前端子服务 + 跨端口 API 是运维故障与配置漂移的高发区；由主后端同源伺服纯静态 SPA 是数据库/基础软件最干净的内嵌路线。**
   - 实证：Cognee 官方文档逐条记录了 pip 首启联网下载 UI、用户机需 Node、Cookie 跨 `localhost`/`127.0.0.1` 丢失、构建期内联 URL、容器内 `localhost` 代理自指导致图谱 502 五大坑（E3）；Mem0 需要额外跑一个 Next.js 容器并维护 `mem0_app` 库（E2）；CloudBeaver 需要 Java Jetty 服务（E2）。
   - 反面对照：Qdrant 由主进程伺服 `/dashboard` "does not require any additional services"（E2）；MemOS 在 `/ui/` 伺服 gzip <60KB 静态产物（E2）；mcp-memory-service 单进程 `:8000` 同端口带 Dashboard（E2）。
   - 推论：Cognee 踩的每一个坑，在"**Rust 二进制内嵌静态产物、同源 `/console`、API 走相对路径 `/v1` 与 `/mcp`**"方案下都不存在。这条证据直接支撑文档 02 中 A 方案在 D3（运维成本）维度拿满分 5 分。

4. **规律四：可见性与权限必须在服务端出口强制执行，前端隐藏只是体验优化；故障时必须 fail-closed 而非静默放开。**
   - 实证：Zep 内容访问策略在 "before data leaves the API" 过滤，F12 也拿不到隐藏字段，策略 broken 时返回 503 阻断读取但保留修复管理页，直接 URL 访问隐藏项与"不存在"表现一致（E3）；CloudBeaver changelog 多次修复多用户共享项目越权与配置初始化窗口未授权访问（E2）；Prisma Studio 的 `allowedViews` 同时约束导航、命令面板、深链 hash，空列表 fail-closed（E2）。
   - 对 MemTrace 映射：MemTrace 已有 RLS（`app.authz_ticket`）+ `ScopeName` 7 种权限 + `ensure_space_access` + `MountProfile` 权限交集（`min(Token scopes, MountProfile scopes, Space ACL)`），底层基础很好。**但控制台后端新增管理聚合接口时，严禁为了省事直接用绕过 RLS 的 `admin_pool` 查业务数据给前端**（本文已在现有代码 `rest_list_spaces` 中发现 `admin_pool` + `to_jsonb(s.*)` 的隐患，详见文档 04 第 3 节）。

5. **规律五：可追溯不等于正确，且任何截断/缺数据都必须显式呈现，绝不把"没加载出来"画成"不存在/已删除"。**
   - 实证：Zep 官方明确 provenance 表明来源不保证事实正确（E3）；Zep 实体出处 `episode_uuids` 超 100 个返回 `episode_uuids_truncated`、画布外结果单列 "Not on canvas" 区、分页区分 `more on page` 与 `complete`（E3）；Prisma `SchemaDiff` 缺契约数据时显示说明而不画成全删、无法计数时不显示误导计数（E2）。
   - 对 MemTrace 映射：详情抽屉要把 `trust_tier`（信任分级）、`confidence`（置信度）、`epistemic_origin`（observed/stated/inferred/imported/corrected）和"出处 quote"分开展示；知识图谱画布、ContextPack trace、修订历史列表遇到分页/权限过滤/加载失败时必须显示明确的状态横幅。

6. **规律六：上下文/召回调试正在从"看日志和 SQL"转向"通道开关 + 预算与排除原因 + 可视化 trace"。**
   - 实证：Qdrant Startup Search 把 `Semantic / Keyword / Hybrid` 切换和 `Match 0.833` 分数放在首屏（E1 实测）；Letta ADE 右栏核心位置放 Context Window Viewer（E3）；MemOS Memories 展示三层检索与 ranked hits（E2）；RedisInsight 有 Profiler 实时流与 SlowLog（E2）。
   - 对 MemTrace 映射：MemTrace 手里有别人没有的王牌数据——`retrieval_traces` 中的 `included` / `exclude_reason`（如 `"over_budget"`）/ `channels` / `score` 以及 `memtrace_context` 返回的 `used_tokens` / `budget_tokens` / `partial` / `warnings` / `channel_ranks`。**把"为什么没召回"做到比"召回结果列表"更显眼**，是 MemTrace 控制台超越通用数据库客户端的差异化核心竞争力。

7. **规律七：Web 数据库客户端的安全漏洞高发点高度可枚举，可以在写代码前用清单预防。**
   - 实证（全部来自 CloudBeaver 26.1–26.2 changelog、Mem0 头策略、Attu README 安全节、pgAdmin 架构，E2/E3）：
     - XSS（记忆正文/用户标签/Markdown 渲染）→ 默认纯文本转义渲染，Markdown 渲染禁用原始 HTML；
     - 未强制 `LIMIT` 撑爆内存 → 所有列表接口后端强制 `limit` 上限（如最大 200），游标分页；
     - 路径遍历（文件导入导出/上传下载）→ `.mtrace` 上传不落用户传入文件名路径，服务端生成 UUID 临时文件句柄；
     - SSRF（若未来允许界面填写 URL 让后端去拉 `.mtrace` 或调 LLM）→ 默认禁止或内网 allowlist，永远硬封 `169.254.169.254` / `metadata.google.internal`（借鉴 Attu）；
     - 审计日志泄密与膨胀 → 只审写不审读（或采样）、敏感字段脱敏（`password|token|secret|apiKey|...`）、明确保留策略（借鉴 Attu 90 天与 Mem0 BRIN 清理警示）；
     - 中文输入法 IME 回车误触发搜索/提交 → 所有 Enter 快捷键处理判断 `isComposing`；
     - 点击劫持与 CSP → `/console` 设置 `frame-ancestors 'none'`（或 `'self'`），而未来 MCP Apps 路由单独允许受信宿主嵌入（不能与 Mem0 一样全局 `DENY` 后忘了给 MCP Apps 开口子）；
     - 审计表权限边界 → `audit_log` 对 `memtrace_app` REVOKE SELECT，控制台查审计必须走独立受控接口（`memory:admin` + 显式 `tenant_id` 过滤，绝不开给普通角色）。

8. **规律八：许可证雷区真实存在，开源客户端"能看不能抄"的情况不少。**
   - 实证：RedisInsight 是 **SSPL**（E2 README）；Milvus Attu 自 **v2.6.0 起转专有商业软件**（E2 README/博客）；商业控制台（Zep Cloud、LangSmith Studio、Neo4j Bloom）均闭源。
   - 结论：MemTrace 控制台应**全部自写前端代码**，只借鉴各产品的信息架构、交互模式与公开协议规范；图标使用自有设计或许可证清晰的图标库（如 MIT 许可的 Lucide Icons），不从 Attu/RedisInsight/Bloom 复制任何源码、CSS 或 SVG 资产。

---

## 10. 对 MemTrace 的直接输入与后续文档导航

把 17 个竞品与 MCP Apps 规范的证据收拢成一句话：

- **在交互上**，用户最认可的"类关系型数据库客户端体验"由四部分组成：**左树对象导航（像 DBeaver/pgAdmin）+ 非 SQL 的网格/详情浏览与 References 引用跳转（像 Prisma Studio / DBeaver）+ 上下文/召回调试三栏台（像 Letta ADE 与 Qdrant 通道切换）+ 状态历史回放与分支对比（像 LangSmith Studio checkpoint time-travel 与 Prisma History/SchemaDiff）**。这四块全部可以用 Web 技术实现，且**没有一块需要 SQL 编辑器**。
- **在投递上**，Qdrant、MemOS、mcp-memory-service 证明了"主服务内嵌静态页面、零附加服务"的简单可靠；Cognee、Mem0、CloudBeaver 展示了独立重型前端容器/SSR 代理的运维代价；pgAdmin、RedisInsight、Attu、Prisma Studio 证明了同一套 Web 前端未来可以低成本套进桌面壳、VS Code Webview 或 MCP Apps 沙箱卡片。
- **在安全上**，MemTrace 的核心资产（RLS 票据、不可变修订、12 工具 Schema 校验、`ScopeName`、审计表权限隔离）比多数传统数据库 Web 客户端强，**前提是我们坚持控制台只走领域 API/受控 REST、绝不开放裸 SQL、绝不绕过 RLS 直查业务表**。

下一步阅读顺序：

1. [02 桌面 vs 页面中立选型决策报告](./02-form-factor-decision-desktop-vs-web.md)：把内嵌静态 Web、独立静态 Web、Tauri 桌面壳、Electron 桌面壳、DBeaver 式原生桌面直连 PG 五种候选放进加权矩阵与敏感性分析，给出明确推荐与反超条件。
2. [03 信息架构与核心页面线框](./03-information-architecture-and-wireframes.md)：面向"Agent 开发者调试联调"，给出三种工作模式、关系型概念映射、左树结构、10 个核心页面的 ASCII 线框与字段级接口映射、5 个端到端调试故事板。
3. [04 后端 API 缺口、安全权限与路线图](./04-backend-api-security-and-roadmap.md)：源码级核实现有 12 工具/REST/`inspect` 的真实返回字段与隐藏陷阱，列出需补的接口契约、认证角色方案、Web/MCP Apps 安全头策略与 P0–P2 人日估算。
