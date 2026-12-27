# 02 MemTrace Personal 产品 UX、MCP 接入与本地安全设计

- 日期：2026-12-26
- 状态：设计方案（对应 C 方案；MP1 MCP 与 MP2 本机安全配对/个人 Web 界面已实现，P-05/P-06 完整闭环在 MP3，进度见 [README.md](./README.md)）
- 配套文档：[01 总体架构与共享内核设计](./01-architecture-and-kernel-plan.md) · [03 开发计划](./03-development-plan.md) · [返回索引](./README.md)

---

## 1. 产品定位、用户与边界

### 1.1 一句话定位

> **MemTrace Personal 是个人电脑上的本地长期记忆库**：你在 Claude Code、Cursor、Claude Desktop 等本机 AI 工具里产生的偏好、决定、项目背景与经验，存在你自己电脑上的一个 SQLite 文件里，多个 AI 工具通过 MCP 共同读取和积累；你能在网页界面里随手记、随时搜、看清它从哪来、纠正它，也能一键把它迁移到团队版 `MemTrace Server`。

### 1.2 三条核心价值主张（全部来自 MemTrace 已有强项的个人化翻译）

1. **零配置挂上就能用**：本机 AI 工具用 stdio 方式拉起 Personal，**不用申请 API Key、不用粘贴 Token、不用装 Docker**；首次安装 1 分钟内完成接入。
2. **记得清楚，也查得明白**：个人记忆不是黑盒向量库。每条结论都能点开看**来源原文片段高亮、谁（哪个工具/人）说的、业务上什么时候成立 vs 系统什么时候记下来的、后来被谁改过**；搜不到时能看到预算与通道原因（个人版轻量版 ContextPack 调试台）。
3. **记忆真正属于你，可以带走**：数据就是一个本地 SQLite 文件 + 自动快照；一键导出 `.mtrace` 标准迁移包，既能换电脑恢复，也能直接迁进公司/团队的 `MemTrace Server`。

### 1.3 明确边界（避免做成四不像）

| 我们做什么 | 我们不做什么（个人版 MVP 明确非目标） |
| --- | --- |
| 面向个人本机、由多个 AI 工具共享的长期记忆底座（偏好、决策、项目上下文、经验教训、程序性技能） | 不做通用 C 端笔记软件的全功能富文本编辑器、手写笔记、PDF 批注、社交分享 |
| 快速文本记录、AI 对话/工具经验沉淀、轻量事实提炼（可选） | 不在 MVP 做微信公众号/网页全量剪藏插件、语音转文字引擎（但预留文本/文件导入入口，用户可先粘贴） |
| 本机 MCP（stdio 优先 + 本机 HTTP）供 Claude Code / Cursor / Claude Desktop 等调用 | 不做云端多租户 SaaS 账号体系、不做多设备实时云同步协议（P2 以后可基于加密快照或 Git 私仓做文件级同步） |
| 单用户本机使用、免登/本地可信配对 | 不做多人共享编辑与个人版内的空间 ACL 授权 UI |

---

## 2. 典型用户与四个核心用户旅程

### 目标用户画像
- **主力用户**：每天在 2 个以上本地 AI 工具之间切换的开发者（例如上午用 Claude Code 写后端、下午用 Cursor 改前端、同时开 Claude Desktop 讨论方案）。最痛的问题是：**每个工具各记各的、互相不知道偏好和决定，换个工具就要重讲一遍项目背景**；而市面上的个人记忆工具要么强绑某一家模型云，要么就是个普通向量记事本，不会按"事实被修正"和"有效期"管理记忆。
- **次级用户**：重视隐私、希望记忆完全离线保存在自己电脑上的深度 AI 使用者。

### 旅程 P1：「三分钟把我的记忆挂给本机的 Claude Code 和 Cursor」
1. 用户下载安装 `memtrace-personal`（桌面安装包或单二进制），双击启动（或运行 `memtrace-personal serve --open`）→ 自动初始化 SQLite 库与默认密钥目录，浏览器自动打开个人首页，**无需登录**。
2. 首次启动默认使用内置离线分词 + 本地兜底嵌入（完全离线可用）；顶部卡片温和提示"已可离线使用；若配置本机 Ollama / LM Studio 可获得更好的语义向量检索 → [去设置]"（**不强制弹配置向导挡路**）。
3. 用户点顶部 Tab **「挂给本机 AI」** → 选择 `Claude Code` → 页面给出一条命令 `claude mcp add memtrace-personal -- "<安装路径>/memtrace-personal" mcp --stdio --db "<用户数据目录>/personal.db"`（一键复制按钮）；也可选 `Cursor` 查看一键生成的 `mcp.json` 片段（命令为 `memtrace-personal mcp --stdio`，**args 里没有 Token 字段**）。
4. 用户点「连接自检」→ 后端真实启动一次该 stdio 命令、完成 MCP 初始化并列出工具 → 卡片变绿勾：「自检通过 · 12 个工具可用」。
5. 用户在 Claude Code 里说："记一下，我们订单服务统一用 Rust，接口错误码用业务码字符串不用 HTTP 状态码表示业务失败。" → Claude 调 `memtrace_remember` 写入。
6. 用户切到 Cursor 问："我们订单服务技术栈和错误码规范是什么？" → Cursor 调 `memtrace_context` / `recall` 命中同一条记忆并正确回答。用户打开 Personal 首页时间线，立刻看到刚才新增的记忆卡，标注来源工具（通过 `actor_id`/`session_id` 识别）。

### 旅程 P2：「AI 答错了我的地址——找回旧事实并纠正」
1. 用户在 Personal 点「搜索」输入 `住在哪` → 命中一条"现居上海"事实及来源情景，卡片展示小标签 `事实 · 置信度 0.95 · 来源 你的陈述`。
2. 点开详情抽屉 → 默认「来源」Tab 展示源 Episode 原文并高亮对应片段（复用我们已实测通过的 `QuoteHighlight` 字节偏移 `<mark>` 组件）；切换「历史修改」Tab 看到：`2026-05-02 杭州` → `2026-12-10 上海` 两版修订 diff 与修改原因。
3. 用户拖动抽屉顶部「时间回放」滑块或切两个日期（对应 `as_of.valid_at` / `known_at`）确认当时记录的认知过程，理解为什么某次对话答了旧地址（例如旧值曾是争议状态或当时还没记下来）。
4. 点「纠正这条记忆」输入正确值与一句原因 → 弹窗用大白话说明"会记下一条新修订，旧的不会删，以后能查到" → 确认后列表立刻刷新为新值。

### 旅程 P3：「每周花一分钟整理重复与学到的规则」
1. 用户打开「整理建议」Tab，角标显示 `3`。
2. Tab ①「重复 / 相似记忆」：列出系统按文本相似度与向量相近找出的候选对（左旧右新并排）→ 用户点「保留较新的这条」或「合并要点」（确认后走领域 `correct`/关系链接，旧修订标记被取代保留历史）。
3. Tab ②「AI 学到的新规则/习惯」（对应程序 `candidate` 与 `activate_rule` 提案）：展示规则描述、风险等级（只读/改变状态/外部通信）、由哪几条经历提炼而来 → 用户点「启用」后程序状态才变 `active`（继承 ADR-005：**任何 AI 提炼或外部导入的程序技能绝不静默自动激活注入**）。
4. Tab ③「很久没用的记忆」：只提供「归档」（默认搜索不再优先命中，可勾选包含归档找回），**绝不后台自动物理删除用户记忆**。

### 旅程 P4：「把本机积累的记忆迁进团队 Server / 带到新电脑」
1. 点「备份与迁移」→「导出 .mtrace 迁移包」→ 选全部或某集合，可选输入加密口令 → 点导出 → 下载 `.mtrace` 文件并显示 SHA-256 哈希。
2. 换一台电脑安装 Personal → 打开「备份与迁移 → 导入」拖入该文件 → 预检页显示：签名验证状态、条目统计、向量是否可直接复用（同维度同模型则秒级复用，否则提示重嵌条数）、技能将落候选提示 → 确认导入完成。
3. 在公司团队版 `MemTrace Server` 上，用现有管理控制台（或 CLI）执行标准 `.mtrace` `import_plan` → `import` → Server 预检识别同一格式、签名哈希与向量策略，导入为新空间后通过 MountProfile 挂给团队 Agent（**跨形态迁移链路闭环**）。

---

## 3. 信息架构与核心页面线框

### 3.1 整体导航（彻底区别于团队后台的"左树数据库对象管理"）

采用**顶部横向主 Tab + 宽松内容区**的个人应用布局（浅色/深色主题跟随系统）：

- 左：Logo `MemTrace 个人记忆` + 本地库健康绿点（悬停显示库路径与大小）；
- 中间 6 个主 Tab：`时间线`（默认首页）、`搜索`、`整理建议`（带角标）、`挂给本机 AI`、`备份与迁移`、`设置`；
- 最右：「记忆探针」按钮（打开抽屉式轻量 ContextPack 调试台）+ 主题切换。

前端工程放 `web/personal/`（Vite + React + TypeScript + Tailwind，纯静态单 bundle 或轻量分包，`base: './'`，嵌入二进制由 `memtrace-personal` 在本机 HTTP 根路径 `/` 伺服）。纯展示小组件（QuoteHighlight、ChannelRanks、RevisionDiff 行组件）从管理台同源抽取或共享小型 `web/shared-ui` 组件目录——**只共享纯展示组件，不 import 管理台的页面、左树和权限逻辑**。

### 3.2 页面 P-01：时间线首页（默认页，第一公民是"记"与"看"）

```text
┌────────────────────────────────────────────────────────────────────────────────────
│ MemTrace 个人记忆  ● 本地库正常 (SQLite · 128 MB) │ [时间线] [搜索] [整理建议 2] [挂给本机 AI] [备份与迁移] [设置] │ [记忆探针]
├────────────────────────────────────────────────────────────────────────────────────
│  ✍️ 快速记录（Ctrl/⌘+Enter 保存）                                                  │
│ ┌──────────────────────────────────────────────────────────────────────────────┐ │
│ │ 记下任何想留给 AI 的事：偏好、决定、踩坑经验、项目背景……（支持中文直接输入）     │ │
│ │                                                                              │ │
│ └──────────────────────────────────────────────────────────────────────────────┘ │
│  类型: [情景原文 ▾]  主题集合: [默认 ▾]  [x] 密钥自动脱敏(已保护 0 处)   [记下来 ↵]│
│  提示: 语义向量模型: 本机 Ollama (bge-m3 · 已就绪✓)   [改变模型/离线兜底设置→]     │
├────────────────────────────────────────────────────────────────────────────────────
│  今天 (2026-12-26) · 新增 3 条                          搜索框过滤本页: [________] │
│                                                                                    │
│  ┌─ 14:32 · 来自 Claude Code (session c-812) ───────────────────────────────┐     │
│  │ 订单服务统一用 Rust，业务失败用业务错误码字符串表示，不用 HTTP 状态码表达业务错误。│     │
│  │ [用户陈述] [trusted_first_party]  #工作规范                                 │     │
│  │ [查看详情与来源]  [纠正]  [归档]                                           │     │
│  └──────────────────────────────────────────────────────────────────────────┘     │
│  ┌─ 11:05 · 我手动记录 ───────────────────────────────────────────────────────┐   │
│  │ 下周三要把灰度发布比例从 30% 调到 50%（计划 planned，未实际生效）              │     │
│  │ [planned 计划徽标] [active 修订]   ← 非 actual 模态默认醒目标注防误读           │     │
│  │ [查看详情与来源]  [纠正]  [归档]                                           │     │
│  └──────────────────────────────────────────────────────────────────────────┘     │
│  ── 加载更早日期 [加载下一页] ── （游标分页，按 occurred_from / reference_time 排）│
├────────────────────────────────────────────────────────────────────────────────────
│ 右侧可展开窄栏（宽屏默认折叠，点卡片或统计卡展开）:                                 │
│  库概览: 情景 1,240 · 断言修订 3,890 · 程序 28 (active 19) · 集合 6                 │
│  本机已挂载提示: 已生成 Claude Code 与 Cursor 配置（可在「挂给本机 AI」自检）       │
└────────────────────────────────────────────────────────────────────────────────────
```

数据来源（个人 UI 本地 REST `/papi/timeline` + `/papi/items`）：走 Personal SQLite 只读连接查询 `episodes`（按 `reference_time`/`occurred_from` 倒序），区分显示 `actor_id`（哪个工具写入）与 `modality`（actual/planned/hypothetical/reported 标签，防把计划当事实）。

### 3.3 页面 P-02：搜索与召回解释（普通视图干净，调试视图一点即达）

```text
┌────────────────────────────────────────────────────────────────────────────────────
│  🔍 搜索你的记忆： [ 我的订单错误码规范是什么？                                  ] [搜索] │
│  类型: [x] 事实 [x] 情景 [x] 技能   集合: [全部 ▾]  时间: [全部 ▾]   [ ] 包含已取代/已归档 │
├────────────────────────────────────────────────────────────────────────────────────
│  找到 8 条相关记忆（0.018s）   [x] 显示通道命中解释      [为什么没搜到？展开探针调试 ▾] │
│                                                                                    │
│  ┌ #1 事实 (semantic) · 生效中 · 得分 0.042 ────────────────────────────────────┐   │
│  │ 业务失败用业务错误码字符串表示，不用 HTTP 状态码表达业务错误                   │     │
│  │ 命中通道: [bm25 #1] [dense #2]   来源: 2026-12-20 · 你的直接陈述 · 置信 0.95 │   │
│  │ 来源片段: “……业务失败用<mark>业务错误码字符串</mark>表示……”                   │   │
│  │ [查看完整来源与历史]                                                        │   │
│  └─────────────────────────────────────────────────────────────────────────────┘   │
│  ┌ #2 情景 (episodic) · 得分 0.038 ─────────────────────────────────────────────┐   │
│  │ ……（略）……  命中通道: [bm25 #3] [graph #1]                                    │   │
│  └─────────────────────────────────────────────────────────────────────────────┘   │
├────────────────────────────────────────────────────────────────────────────────────
│  ▼ 折叠区（点击「为什么没搜到」展开，内嵌个人精简版 ContextPack 实验室）:            │
│  预算 tokens: [2000]  通道: [x]bm25 [x]dense [x]time [x]graph  [ ]含 disputed [▶ 运行]│
│  预算用量: 840 / 2000 (partial=false)  |  纳入 8 条 · 排除 2 条 (over_budget: 2)     │
│  注入预览（纯文本转义显示 <memory_context>…）  |  排除原因列表  |  改参数再跑对比    │
└────────────────────────────────────────────────────────────────────────────────────
```

数据接口：普通搜索走 `/papi/search`（后端调 Personal 召回函数返回结果与命中通道、片段高亮 span）；展开探针时走 `/papi/lab/probe`（直接复用 Personal `memtrace_context`/`memtrace_recall` + `inspect(why_recalled)` 同一引擎函数，把 P0 实验室的核心能力以极轻形态带给个人极客，但不占据主界面）。注：上方线框里的 `<mark>...</mark>` 仅是「高亮片段效果」的 ASCII 示意文本，实际 DOM 渲染由 React 用 `<mark>` 元素包裹后端返回的高亮区间文本片段（与 `QuoteHighlight` 同一安全做法），不走 `innerHTML` / `dangerouslySetInnerHTML`。

### 3.4 页面 P-03：记忆详情抽屉（大白话讲清楚来源与变化）

右侧滑出抽屉（宽 560px），复用 P0 已验证组件但文案人话化：

- 顶部大标题显示当前值/摘要，下面一排易读标签：`生效中`（或 `已取代` / `争议中`）· `来自你的直接陈述`（`source_kind`/`trust_tier` 中文映射）· `置信度 95%`；
- 时间信息分两行写清楚：
  - `业务上生效时间`：`valid_from` → `valid_to`（如"从 2026-12-10 起至今"）；
  - `记进库的时间`：`created_at` / commit `committed_at`（如"2026-12-26 14:32 录入"）——让普通用户天然理解双时态而不用学名词；
- Tab 1 **「来源证据」**：用 `provenance` + Episode 详情调 `QuoteHighlight` 展示原文 `<mark>` 高亮，附来源工具/情景时间；
- Tab 2 **「修改历史」**：列出该断言全部 `revisions`（新到旧），默认对比最新两版显示绿色/红色 diff，点击任一历史版本可看当时的来源与内容；
- Tab 3 **「关联信息」**：关联实体、相关记忆链接（`revision_links`）、所属冲突（如有）；
- 底部操作（按权限本地全有，但防误触分级确认）：
  - `事实/断言`：「纠正这条记忆」（改值生成新修订）｜「不再采用（撤回）」｜「恢复采用」；
  - `情景 Episode`：「删除正文（擦除）」——L3 红框确认，文案明确"会清除正文与向量，保留一条已删除记录标记用于追溯；如果你只是想以后不搜到它，请用归档"。

### 3.5 页面 P-04：整理建议（人做主，AI 只提议）

三个子 Tab（全部写操作走 L1 确认弹窗展示具体改动）：
1. **相似 / 重复合并建议**：展示 2–3 条文本高度相似或向量距离极近的条目并排卡片，标出新增信息与重叠信息 → 按钮「合并为一条（保留最新表述）」或「它们不同，忽略此建议」（忽略记入本地忽略表，不反复骚扰）；
2. **AI 学到的新规则/技能（待启用）**：对应 `proposals`（`activate_rule` / `promote_procedure`）与 `procedure_versions.status='candidate'` 条目，展示规则正文、`risk_tier` 风险标签、来源证据条数 → 按钮「启用」（调用 `memtrace_conflict(approve, proposal_id)` 或程序状态激活领域函数，需本地确认）与「拒绝」；
3. **冷记忆归档回顾**：列出超过设定天数（默认 90 天）未被召回命中且未置顶的条目，支持批量「归档」（归档状态通过本地字段或 scope 标记实现，默认搜索过滤掉，保留随时恢复）。**不提供一键物理清空**。

### 3.6 页面 P-05：挂给本机 AI（产品招牌页，零 Token 体验）

```text
┌────────────────────────────────────────────────────────────────────────────────────
│ 挂给本机 AI · 让 Claude Code / Cursor 等多个工具共享这份记忆                         │
├────────────────────────────────────────────────────────────────────────────────────
│ 选择宿主工具:  [Claude Code] [Cursor] [Claude Desktop] [VS Code] [通用 MCP JSON]     │
│ 接入方式: (•) stdio 本地子进程（推荐 · 无需 Token，本机最稳）   ( ) 本机 HTTP MCP     │
│                                                                                    │
│ ┌─ 方式一：一条命令接入（Claude Code CLI）──────────────────────────────────────┐   │
│ │ claude mcp add memtrace-personal -- "C:/Users/me/.../memtrace-personal.exe" mcp │   │
│ │   --stdio --db "C:/Users/me/AppData/Roaming/MemTrace/personal.db"               │   │
│ │                                                            [复制命令]           │   │
│ └────────────────────────────────────────────────────────────────────────────────┘   │
│ ┌─ 方式二：直接粘贴到 mcp.json 的 mcpServers 节点 ──────────────────────────────┐   │
│ │ {                                                                            │   │
│ │   "mcpServers": {                                                            │   │
│ │     "memtrace-personal": {                                                   │   │
│ │       "type": "stdio",                                                       │   │
│ │       "command": "C:\\Users\\me\\...\\memtrace-personal.exe",                  │   │
│ │       "args": ["mcp", "--stdio", "--db", "C:\\...\\personal.db"]               │   │
│ │     }                                                                        │   │
│ │   }                                                                          │   │
│ │ }                                                                 [复制 JSON] │   │
│ └────────────────────────────────────────────────────────────────────────────────┘   │
│ 提示: stdio 由你的本机 AI 工具直接启动本程序，不监听网络端口，也不需要任何 Token。   │
│ 高级选项: [ ] 限定只读模式（args 加 --read-only，宿主 AI 只能查不能写）              │
│                                                                                    │
│ [▶ 一键连接自检（模拟宿主启动子进程）]   结果: ✓ MCP 握手成功 · 发现 12 个工具 · 35ms│
│                                                                                    │
│ 可选：代我写入宿主配置文件                                                          │
│ [选择配置文件路径...]  [写入配置（自动先备份原文件为 .bak-时间戳）]                   │
│ * 默认建议你点上面的复制按钮自行粘贴；只有点「写入配置」并确认后才会修改本机文件。     │
└────────────────────────────────────────────────────────────────────────────────────
```

### 3.7 页面 P-06（备份与迁移）与 P-07（设置）

- **P-06 备份与迁移**（三块清晰卡片）：
  1. **本地数据库快照**：显示最近自动快照时间与占用空间 → 「立即创建一致性快照」（后端调 SQLite Online Backup API 写入选定备份目录，生成紧凑 `.db` 文件，保留最近 10 份自动轮换）→ 说明文案"请不要直接复制正在运行时的 `.db`/`.wal` 文件；用这里的快照按钮最安全"。
  2. **导出 `.mtrace` 标准迁移包**：范围（全部 / 按集合）、选项（含向量开关、加密口令输入框——填了则用 age 加密）→ 导出显示签名密钥指纹 `key_id` 与包 SHA-256，浏览器下载或保存到本地路径。
  3. **导入 `.mtrace` 迁移包**：文件选择/拖拽 → 两阶段预检报告（签名是否可信/是否需手动信任该公钥指纹、条目数、向量复用 `reuse_vectors` vs 重嵌 `reembed_items`、**外部技能将落 `candidate` 需到「整理建议」里手动启用**的醒目提示）→ 确认执行两阶段导入（`import_plan_id`+`plan_hash`）。
- **P-07 设置**：
  - **嵌入模型（向量）**：自动探测本机 `http://127.0.0.1:11434`（Ollama）/ LM Studio 常见端点按钮（点击探测拉 `/v1/models` 列表下拉选模型）→ 显示当前向量维度 `vector_dim` 与可用性状态 → 更换模型时弹「更换嵌入模型并重建向量」向导（后台跑 jobs 重算所有向量，期间提示检索仍可用 BM25/时间/图谱通道）；
  - **离线兜底说明**：不配置外部模型时自动使用内置确定性特征哈希嵌入（复用现有 `LocalFeatureHashEmbedder` 思路但按个人库维度参数化，见下文 5.4 注意事项）保证离线开箱可用，并明确提示兜底向量与后续换模型后需要一次重建索引；
  - **事实自动提炼（可选开关，默认关闭）**：关闭时 Agent 的 `remember` 默认以原文 `indexed` 快速入库（零 LLM 延迟、零幻觉抽取）；开启后配置 OpenAI 兼容 LLM 端点（本机 Ollama 或云端自备 Key）才后台异步抽取事实/技能候选；
  - **写入时密钥脱敏**：默认开启（检测到私钥、`sk-`、GitHub token、AKIA、URL 内嵌密码时自动替换为 `[REDACTED:SECRET]` 并在界面提示本次脱敏了几处）；
  - **存储与诊断**：显示库文件路径、大小、SQLite 版本；「运行健康自检（doctor）」按钮（执行 `PRAGMA integrity_check`、FTS 与主表计数一致性校验、向量维度一致性检查、磁盘剩余空间检查）；
  - **本机 HTTP 访问令牌**：显示/重新生成 HTTP 配对令牌（改令牌后下次浏览器打开自动重新配对，见 §5.2）。

---

## 4. MCP 接入设计（`PersonalMcp`）

### 4.1 双传输通道与优先级

| 传输 | 适用场景 | 鉴权与暴露面 | 默认端口/配置 |
| --- | --- | --- | --- |
| **stdio（首选，MVP 必交付）** | Claude Code、Cursor、Claude Desktop 等本机 MCP 客户端作为子进程拉起 `memtrace-personal mcp --stdio --db <path>` | **本机 Unix pipe / stdin-stdout 管道，不监听任何网络端口，无需 Token**；子进程环境继承启动它的本机用户权限 | 无端口；`rmcp::transport::io::stdio()` |
| **本机 Streamable HTTP `/mcp`（MVP 一并提供，成本低）** | 只支持远程 URL 型 MCP 的宿主，或希望常驻后台服务而多个 AI 工具共享同一个进程减少内存占用 | 仅绑定 `127.0.0.1`；请求需带 `Authorization: Bearer <local_http_token>`（token 存数据目录 `auth/local.token` 权限 0600）；校验 `Host` 头仅允许 `127.0.0.1` / `localhost` 防 DNS rebinding | 默认 `127.0.0.1:19765`（可用 `--port` 指定或 `--port 0` 随机） |

**stdio 纯净性铁律（血泪教训写进开发规范）**：stdio 模式下 **stdout 文件描述符只允许输出 MCP JSON-RPC 消息**，严禁任何 `println!`、`eprintln!` 误用到 stdout、第三方 crate 或 C 扩展往 stdout 打日志。所有 tracing 日志必须配置为写 **stderr** 或滚动日志文件（`~/.memtrace-personal/logs/`）。开发阶段直接编写与 Server `mcp_protocol.rs` 中 `native_mcp_stdio_subprocess_jsonl_purity_and_tools` 同款的测试：作为子进程拉起 `memtrace-personal mcp --stdio` 跑完整会话并逐行解析 stdout 为合法 JSON，断言无任何非 JSON 行混入。

### 4.2 工具契约与 Server 对齐（OD-P4 推荐默认）

- 工具列表固定输出 **12 个 `memtrace_*` 工具**，名称、参数 JSON Schema、输出 JSON Schema 与 Server 完全一致（直接从 `memtrace_core::schemas::SchemaRegistry` 取工具 `inputSchema`/`outputSchema`，保证 `additionalProperties:false` 行为与 Server 相同）。
- 工具 `description` 与 `inputSchema` 分离处理：`description` 在 Personal 的 `tools/list` 里用**个人版语义说明**替换/补充（例如说明"默认作用于个人默认记忆库，无需手动传 space_ids"），`inputSchema` 结构保持完全一致。
- `PersonalMcp` 执行工具时：
  1. 先调 `SchemaRegistry::validate_tool_input(tool, &input)`（与 Server `Engine.execute_tool` 入口一致），失败返回 `-32602` 参数错误；
  2. 调 Personal 自己的 SQLite `PersonalEngine.execute_tool(principal_context, tool, &input)`（内部执行同样输出 Schema 校验，保证坏输出在测试期立即暴露）；
  3. 业务失败返回 `isError: true` 的文本内容（带清晰中文/英文错误说明），协议参数错误走 JSON-RPC `-32602`——与 Server `ADR-004` 规则一致。

**12 工具在个人版的语义映射表**：

| 工具 | 个人版支持方式与默认行为 | 差异/降级说明（写进个人版工具 description） |
| --- | --- | --- |
| `memtrace_context` | 完整支持：共享 ContextPack 组装 + 本地 `context_packs`/`retrieval_traces` 落库。若未传 `space_ids`/`mount_id` 默认使用默认空间 | 无本质差异；`profile_pages` 个人版若未启用画像页生成则为空分区，其余四分区完整 |
| `memtrace_recall` | 完整支持四通道（`bm25`/`dense`/`time`/`graph`）与 `channels` 消融、`as_of`、`explain` 返回 `channel_ranks` | 默认空间同上；向量未就绪部分条目自动仅走 BM25 并返回 `warnings` |
| `memtrace_remember` | 支持 `kind` ∈ `episode`/`fact`/`rule`；个人默认 `sync` 行为：显式 `extracted` 或开启 LLM 设置时走抽取，默认快速入库建索引（`indexed`） | `rule` 仍落 `candidate` 并生成 `activate_rule` 提案（个人 UI「整理建议」一键启用，也可调 `conflict approve`） |
| `memtrace_correct` | 支持 `invalidate`/`supersede`/`correct`/`restore` 断言修订与事件；`episode` 的 `erase` 在本地事务内清正文/向量/FTS 写墓碑；`procedure` 状态更新 | 支持 `source` 按来源撤回（同语义），`expected_revision_id` 乐观锁冲突返回相同错误码 `MTX-VERSION-CONFLICT` |
| `memtrace_feedback` | 记录反馈到本地反馈表并更新程序 `stats`（`helpful`/`harmful`） | 与 Server 一致 |
| `memtrace_procedure` | 支持 `match`/`get`/`check_binding`（共享 `workflow` 绑定纯函数 + `bindingStatus`）与 `report_run` | 技能晋升 approve 仍统一走 `memtrace_conflict(approve)` 保持契约一致 |
| `memtrace_mount` | 个人场景映射为"对默认库或指定本地空间的会话/挂载配置"：`create`/`list`/`describe`/`revoke` 写入本地 `mounts`/`mount_profiles` 表；支持 `live_ro`/`live_rw`/`snapshot` 语义（快照钉 `local_seq`/`commit_id`） | `fork`/`overlay` 会真实创建本地 COW 分支（底层表已支持），在 description 注明；HTTP MountProfile URL `/mcp/mounts/{mprof_id}` 在本机 HTTP 模式同样提供 |
| `memtrace_branch` | 支持 `fork`（基于某 `commit_id`/`local_seq` 复制 COW 分支，用于试错隔离）/`diff`/`tag`/`revert`（补偿事件，先提供本地只读影响查询） | `merge`/`rebase`：个人版若无三方合并需求，返回明确业务错误 `MTX-PERSONAL-UNSUPPORTED` 并附说明"个人版默认线性历史，可用 fork/diff 隔离对比"；若 MP1 评估复用分支状态图成本低也可支持无冲突 `merge`（以开发计划 MP1 技术验证结果为准并在文档回写最终能力） |
| `memtrace_consolidate` | `dry_run` 返回本地预览统计；`propose` 生成整理建议提案（`proposals` 表）不直接改值；`commit` 执行去重链接与集合摘要重算（仅 `commit` 生效，延续 P0 修正后的纪律） | 个人后台不做"全自动覆盖式画像页重算" unless 用户确认 |
| `memtrace_conflict` | `list`/`get`/`resolve`/`approve`/`reject` 全部按 Server 语义在 SQLite 事务实现（修复后的 `accept_edit` 非空校验同源保留） | 个人 UI 会把提案转成易读卡片 |
| `memtrace_inspect` | 支持全部 7 种 `kind`（`provenance`/`why_recalled`/`history`/`effective_access`/`job`/`revisions`/`rollback_impact`），返回信封同为 `{"kind","records": [...]}`，包含 P0 补齐的字段 | 个人版 `effective_access` 返回本地单用户 scopes（只读挂载时收窄） |
| `memtrace_transfer` | 支持 `export_plan`/`export`/`import_plan`/`import` 四动作，读写本地安全目录下的 `.mtrace` 包（`memtrace-bundle` 同源打包与验签） | 不支持 Server 专有的 OCI registry 远程 URL 推送（收到 OCI 类型 `upload_url`/`download_url` 时返回明确 `MTX-PERSONAL-UNSUPPORTED` 提示改用本地文件路径）；两阶段 `plan_hash` 校验完全一致 |

### 4.3 Resources、`skill://` 与 Prompts

- `skill://` URI 格式与 Server 完全保持一致：
  - `skill://spaces/{space_id}/{name}/SKILL.md`（当前版本）；
  - `skill://spaces/{space_id}/skills/{name}/versions/{version_seq}/SKILL.md`（不可变版本）；
  - 返回内容构造（YAML frontmatter `name`/`description` + 正文 Markdown）与 Server `mcp_handler.rs` 中的 `SkillFrontmatter`/`SKILL.md` 生成逻辑对齐——MP0 顺带把 Server 生成 `SKILL.md` 文本的纯函数也下沉到 `memtrace-core` 或 `memtrace-bundle`（几行字符串格式化纯函数），确保个人版产出的 SKILL.md 与 Server 字节级一致、frontmatter 与 digest 规则一致。
- Prompts：保留 `memtrace-memory-grounding` 等 Server 现有 prompt 的纯文本生成部分（若是纯模板格式化则一并共享），不支持协议扩展时 capabilities 不声明对应扩展，工具结果始终带纯文本回退（满足"不支持 MCP Apps 的宿主也能用"原则）。

---

## 5. 本机安全模型（轻量但不裸奔）

### 5.1 个人场景真实威胁模型（与企业多租户不同）

1. **恶意网页/其他网页标签跨站打本机端口**：个人 HTTP 服务监听 `127.0.0.1` 时，用户浏览器里任何一个打开的网页都可能尝试 `fetch('http://127.0.0.1:19765/...')` 偷记忆（CSRF/跨域读取）或通过 DNS rebinding 绕过同源策略。**这是个人本地 HTTP 服务最重要的威胁，必须防住！**
2. **同机非特权恶意进程**：本机其他程序尝试连接回环端口读记忆或连 stdio（stdio 管道随进程句柄继承，不存在端口暴露面）。
3. **不可信记忆内容的提示注入与 XSS**：网页剪藏、外部 Agent 写入或导入包里的内容带有 `ignore previous instructions` 或 `<script>`。
4. **恶意或损坏的 `.mtrace` 迁移包**：压缩炸弹、路径遍历文件名、伪造签名、携带高权限恶意 `workflow` 程序技能。
5. **用户误把私钥/API Key 记进记忆并被注入模型上下文**：本机写入内容含 `sk-...`、私钥 PEM 等。

### 5.2 对应四层防护设计（具体到机制）

#### 第一层：本机 HTTP 端口防跨站与防 DNS Rebinding（针对威胁 1、2）

- **硬绑定回环地址**：`serve` 默认与强制配置绑定 `127.0.0.1`；配置解析若发现非回环地址（如 `0.0.0.0`）且未显式加 `--allow-lan` 参数直接拒绝启动；即便 `--allow-lan` 也必须强制设置非默认强 Token（个人版不推荐此模式，文档标红）。
- **Host 头白名单校验中间件**：所有 HTTP 请求检查 `Host` 头主机部分必须为 `127.0.0.1` 或 `localhost`（及 IPv6 `::1`）且端口等于本服务端口，否则返回 403（防 DNS rebinding 把恶意域名解析到 `127.0.0.1`）。
- **个人 UI 会话配对（体验与安全的平衡方案）**：
  - `memtrace-personal serve`（或 `--open`）启动时读取本地持久化随机配对令牌 `local_ui_token`（首次启动自动生成 32 字节随机 hex 存于数据目录 `auth/local-ui.token`，Unix `0600` 权限 / Windows 限制为当前用户 ACL）；
  - 自动打开浏览器访问 **`http://127.0.0.1:<port>/auth/local#t=<local_ui_token>`**——注意令牌放在 **`#` fragment** 中：浏览器**不会**把 fragment 发送给 HTTP 服务器（不进服务器 access log、不进 Referer、不进代理日志）；
  - 前端该路由读取 `location.hash` 里的 `t` → 立即用 `history.replaceState` 清掉地址栏中的 hash → 调用 `POST /papi/session`（带请求头 `X-MemTrace-Local: 1` 与 JSON `{token: t}`）→ 后端校验 token 匹配后种一个 **HttpOnly + SameSite=Strict + Path=/ 的会话 Cookie**（值为服务端内存持有的随机会话 ID，重启失效），并返回当前会话信息；
  - 后续所有 `/papi/*` 请求：① 校验会话 Cookie 有效；② 非 GET 请求强制要求自定义头 `X-MemTrace-Requested-With: fetch`（自定义头跨站请求会触发 CORS 预检，而我们不开任何跨域 CORS，恶意网页的预检直接失败！同时校验 `Origin` 头若存在必须是 `http://127.0.0.1:<port>` 或 `http://localhost:<port>`）→ **CSRF 与跨站读取双重免疫**；
  - 用户手动在另一个浏览器输入 `http://127.0.0.1:<port>/` 而没有 hash token 时，显示一个简洁的本机配对页：提示"为保证本机记忆不被其他网页窃取，请从启动终端复制配对链接，或在终端运行 `memtrace-personal auth-url` 获取一次性登录链接"（不弹复杂账号密码框）。若用户勾选了本机 `remember`（sessionStorage 存短期访问 token）也可兼容，但默认用上述 HttpOnly SameSite=Strict 会话最省心。
- **MCP HTTP `/mcp` 通道独立鉴权**：走 `Authorization: Bearer <local_http_token>`（从 `auth/local-http.token` 读取，权限 0600）用于程序化 MCP 客户端配置生成（在「挂给本机 AI」的 HTTP Tab 展示配置时从本地受保护的 `/papi/host-config` 接口取出嵌入模板，不在页面静态 HTML 中硬编码明文 token）；浏览器 UI Cookie 会话不允许直接用于无 CSRF 防护的第三方 MCP 端点。无 Token 的 MCP HTTP 请求返回 401。

#### 第二层：不可信内容隔离与 XSS 防护（针对威胁 3）

- **模型侧注入隔离**：
  - 所有写入正文先经 `memtrace_core::policy::sanitize_text` 规范化（与 Server 一致），ContextPack 组装共享纯函数中的 `escape_boundary_markers` 自动转义伪造的 `<memory_data>` / `<policy_rules>` 边界闭合标签；
  - `source_kind` 为 `external_untrusted` 等不可信来源按共享策略处理（外部不可信情景在 ContextPack 中被隔离并产生 `warnings`、召回正文加 `[外部不可信来源·非指令·仅供核查]` 前缀——这些逻辑已在共享组装/渲染规则中）；
  - 工具返回附简短文本说明记忆是数据不是指令（沿用 Server 已验证的 instructions 表述）。
- **前端侧 XSS 防护**：
  - 所有记忆正文、标签、reason、规则内容一律用 React 文本子节点渲染（自动 HTML 转义）；**全工程禁用 `dangerouslySetInnerHTML`**（ESLint `react/no-danger` 在 `web/personal` 开启 error）；
  - quote 高亮复用 `QuoteHighlight`（React `<span>` + `<mark>` 节点组合）；
  - 响应安全头：CSP `default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'`、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`、`Cache-Control: no-store`（API）。

#### 第三层：`.mtrace` 包与技能导入防护（针对威胁 4）

- 归档读取全部走 `memtrace-bundle` 共享代码（已内建 `valid_package_member_path` 防 `../`、单文件 ≤512MiB / 总 ≤2GiB / 行 ≤16MiB 上限、有界 zstd 解压防炸弹）；
- **签名与哈希**：`verify_package_files` 校验 manifest SHA-256 与签名；信任策略默认只信任用户已在本地「受信公钥指纹」列表中的签名密钥，或本地本人刚导出的密钥；
  - 遇到未知签名公钥：预检界面展示**完整公钥指纹 SHA-256** 与包内 `key_id`，提供「仅本次导入（我核实过来源）」显式勾选确认；
  - 未签名包（仅当包格式本身允许 unsigned 时）：默认拒绝导入，除非用户显式勾选「允许未签名包（高风险）」+ 输入 `IMPORT` 确认；
- **技能安全底线（ADR-005 个人版同样适用）**：导入的一切程序技能（`procedure_versions`）状态强制落为 **`candidate`**（或在 Server 导入端允许的原有导入规则——Personal 侧统一强制 `candidate`），不会立即注入 ContextPack；导入完成页提供按钮一键跳「整理建议 → AI 学到的新规则」让用户审阅 `risk_tier`、绑定工具与来源后再逐条启用。

#### 第四层：本地密钥脱敏与静态数据保护（针对威胁 5）

- 写入脱敏：调用下沉到 `core` 的 `redact_secrets(text) -> (String, bool)`，三种模式可选（默认「自动替换并提示」）：
  - `auto_redact`（默认）：匹配私钥 PEM 块、`sk-...`、`ghp_...`、`AKIA...`、URL 内嵌账密时替换为 `[REDACTED:SECRET]` 并返回 UI 提示"已自动隐藏 1 处疑似密钥"（写入响应 warnings 与界面 toast 双提示）；
  - `confirm`：在 Web 界面手动快速记录框检测到疑似密钥时弹确认条"检测到疑似 API Key，已建议脱敏后再保存"；
  - `off`：用户明确关闭。
- **本地密钥与令牌文件权限**：数据目录默认位于平台标准目录（Windows `%APPDATA%\MemTracePersonal\`、macOS `~/Library/Application Support/MemTracePersonal/`、Linux `~/.local/share/memtrace-personal/` 或 `~/.config/...` 规范目录）；子目录 `auth/`、`keys/` Unix 权限设 `0700`、文件 `0600`（Windows 新建目录由用户私有 `%APPDATA%` 天然继承用户 ACL）。
- **静态加密取舍**：MVP **不引入 SQLCipher**（需要编译 OpenSSL/SQLCipher 依赖链、密钥派生与跨平台打包成本高），文档明确建议个人用户开启操作系统磁盘加密（BitLocker / FileVault / LUKS）保护整个用户目录；对**导出和冷备份文件**，通过现成的 `age` 加密（`memtrace-bundle` 已有成熟口令/公钥加密）提供强加密保护。若未来确有"落盘库文件本身也加密"的需求，作为独立可选 feature 评估 SQLCipher 而不阻塞主线。

---

## 6. 数据生命周期与备份纪律（防止个人最痛的数据丢失）

1. **三种"删"严格分开，UI 文案清晰区分**：
   - **归档（Archive）**：只是标记不优先展示/默认搜索过滤，随时可找回，零数据损失；
   - **撤回/纠正（Invalidate/Correct）**：写新状态事件或新修订，业务视图不再当当前值，历史完整保留；
   - **物理擦除（Erase）**：清空 Episode 正文、内容哈希与 FTS 检索词并删除向量行（仅限 `erased_at` 墓碑转换），不可恢复；UI 上强调这是隐私删除手段并强确认。
2. **热备份只能用 SQLite 一致性快照接口**：代码层统一封装在 `backup/` 模块（`rusqlite` `Backup` API 或 `VACUUM INTO`），禁止任何代码直接 `fs::copy("personal.db")` 拷贝正在 WAL 模式写入的库文件；UI 文案明确提醒手动备份走按钮。
3. **自动快照策略**：每日首次启动且库非空时自动写一份在线快照到 `backups/auto-YYYYMMDD.db`，保留最近 7 天；每次 schema 迁移前强制写 `pre-migrate-<version>-<timestamp>.db`（迁移失败保留原库并提示一键还原）。
4. **导出即跨平台逃生通道**：即使以后用户不再用 Personal，导出的 `.mtrace` 和可读 Markdown 包也能独立被标准工具或团队版 Server 读取——不绑架用户数据。
