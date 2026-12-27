# 02 桌面端 vs 页面端：管理客户端形态中立选型决策报告

- 日期：2026-12-26
- 状态：决策方案（供评审拍板；不含产品代码实现）
- 前置阅读：[01 竞品深度调研报告](./01-memory-admin-clients-survey.md)
- 后续文档：
  - [03 信息架构与核心页面线框](./03-information-architecture-and-wireframes.md)
  - [04 后端 API 缺口、安全权限与路线图](./04-backend-api-security-and-roadmap.md)

---

## 1. 先把"桌面 vs 页面"这个伪二元问题拆清楚

直接问"桌面端好还是网页端好"，很容易把 6 件互相独立的事情揉在一起吵。结合竞品调研中核实的事实，一个管理客户端实际由以下 **6 个独立维度**决定：

| 决策轴 | 选项范围 | 关键事实（来自文档 01 已核实的竞品证据） |
| --- | --- | --- |
| ① **界面渲染技术栈** | Web 技术（HTML/CSS/JS 或 TS）/ 原生控件（Java SWT、Qt、WinUI 等） | pgAdmin 桌面、RedisInsight 桌面、Attu 桌面、Prisma Studio 内嵌 VS Code 面板**全部用 Web 技术渲染界面**，只有 DBeaver 桌面主体用 Eclipse SWT/Java 原生控件。"桌面端"≠"原生控件开发" |
| ② **进程投递与宿主壳** | 后端进程内嵌伺服静态页 / 独立 Web 静态服务器 / Electron 壳 / Tauri 壳 / 纯原生桌面二进制 | 这决定用户是"打开浏览器输网址"还是"双击一个 .exe"，以及前端静态资源由谁发出来 |
| ③ **数据连接路径** | 走 MemTrace 领域 HTTP/MCP API（引擎内）/ 走自建中间 BFF / 客户端直连 PostgreSQL 5432 发 SQL | **这是安全性与数据一致性的真正分水岭**，比桌面还是网页重要得多 |
| ④ **身份认证与凭证存放** | 复用 OAuth JWT / API Key（无自建用户库）/ 控制台自建账号密码 Session 库 / OS 钥匙串存 token | 桌面壳存 OS 钥匙串最方便；纯网页存内存最安全防 XSS 长期窃取；自建用户库（如 Mem0 `mem0_app`、Attu `attu.db`）则要多养一套密码重置与会话管理 |
| ⑤ **多用户协作与可分享性** | 浏览器即开 + URL 深链分享 / 每人各自装客户端 + 导配置或协议唤起 | 多人远程排查同一个"为什么没召回"问题时，发一个带 `space_id`、`as_of`、query 参数的链接让同事点开看到同一屏，效率差距巨大 |
| ⑥ **与生态宿主集成** | 标准浏览器页（极易嵌入 VS Code Webview、MCP Apps iframe、公司门户）/ 深度依赖 Electron 或 Tauri 原生 API 的桌面程序 | 用纯 Web 标准写的 UI 才能平滑进入 Claude/ChatGPT/VS Code 对话流（MCP Apps） |

**用户已确认的裁决边界（本轮不再重开）**：
- 按证据与权重**中立裁决**，不预设内嵌 Web 或桌面前提；
- MVP 首要角色是 **Agent 开发者调试联调**（查记了什么、为什么召回/没召回、A/B 挂载后 B 视角、双时态回溯与分支对比）；
- **不做 SQL 编辑器**，数据修改只走领域 API；
- 支持单节点部署与分布式高可用部署，满足高性能与高可用。

---

## 2. 进入裁决的五个候选形态（A–E）

为了把问题考全，我们既不偷偷排除"传统桌面直连数据库"（放进来让它用分数说话），也不把"内嵌 Web"和"独立 Web"混为一谈。共 5 个候选：

### A. 内嵌进 Rust `serve` 二进制的纯静态 Web SPA（同源同端口）

- **前端**：一套纯静态构建的 Web SPA（React/Vite + TypeScript，详见文档 04 前端选型对比；无 SSR、无 Next.js 服务端代理）。
- **投递**：构建产物通过 `rust-embed`（或 `include_dir`）编译进 `memtrace` Rust 二进制，由现有 axum HTTP 服务在 **`/console`** 路径伺服静态文件；API 请求走**相对路径**同源调用 `/v1/*`、`/mcp`、`/mcp/mounts/{id}`。
- **后端依赖**：零新增容器、零新增进程、零 Node 运行时（仅在 CI/开发构建前端时需要 Node）。默认监听 `127.0.0.1:8765`（`crates/memtrace-server/src/config.rs:79`），打开 `http://127.0.0.1:8765/console` 即用。
- **鉴权**：复用现有 Bearer / OAuth 2.1 JWT / `mtk_` API Key；控制台不建自己的用户表。同源下可用严格 CSP `connect-src 'self'`，天然无跨域 CORS、无 Cookie 跨站问题。

```mermaid
flowchart LR
    subgraph Dev["开发者本机 / 单节点"]
        Browser["浏览器<br/>http://127.0.0.1:8765/console"]
        subgraph Bin["memtrace serve 单一 Rust 进程（:8765）"]
            Static["/console 内嵌静态 SPA<br/>（编译期内嵌，离线可用）"]
            API["/v1/* REST + /mcp MCP<br/>Authn + 领域引擎 + Schema 校验"]
        end
        PG[("PostgreSQL<br/>RLS + authz_ticket")]
        Browser -->|GET 静态 HTML/JS| Static
        Browser -->|同源 fetch 带 Bearer| API
        API --> PG
    end
```

### B. 独立部署的纯静态 Web SPA（与 A 同一份构建产物）

- **前端与代码**：与 A **完全相同**的 React/Vite SPA 构建产物（`dist/`），只是不由 Rust 二进制伺服，而是放到独立的 nginx、对象存储 + CDN、公司统一门户静态目录或单独的静态容器里。
- **投递与连接**：用户访问 `https://ui.example.com/`（或 `https://portal.corp/memtrace/`），页面里的 JS 跨域请求 `https://api.example.com/v1/...`。
- **额外要求**：
  - MemTrace 后端必须为控制台来源配置**精确的 CORS 白名单**（当前后端默认围绕 `/mcp` 的 `allowed_hosts` 防 DNS rebinding 设计，跨源浏览器 `fetch` 需要单独放开 CORS 响应头，且默认关闭）；
  - 必须保证 UI 域名与 API 域名的 HTTPS/内网协议匹配——如果 UI 是公网 HTTPS 而 API 是内网 `http://`，会被 Chrome 的 **Mixed Content** 与 **Private Network Access** 策略拦截（文档 01 中 C3 Ratel 纯前端直连模式的同款风险）。

### C. Tauri 2 轻量桌面壳（包装同一个 Web SPA）

- **前端与代码**：复用与 A/B **同一个 React SPA 代码库**（>95% 代码共享），通过 Tauri 2 壳运行在各操作系统自带 WebView 中（Windows：WebView2；macOS：WKWebView；Linux：WebKitGTK）。
- **Rust 侧壳能力**：提供 OS 原生钥匙串插件（keyring）、原生文件打开/保存对话框（拖拽 `.mtrace`）、可选 sidecar 拉起本地 `memtrace serve` 子进程、原生菜单与快捷键。
- **投递**：每个开发者安装桌面安装包（Windows `.msi`/`.exe`、macOS `.dmg`、Linux `.AppImage`/`.deb`）。桌面端可像 pgAdmin 桌面 / Attu `AUTH_MODE=none` 那样对本地单用户连接免登。
- **跨域注意**：Tauri WebView 页面 origin 在 Windows 上是 `http://tauri.localhost`、在 macOS/Linux 上是 `tauri://localhost`（若配置自定义协议）。当它直接 `fetch` 远端 `https://memtrace...` 时属于跨域请求，仍需 API 端 CORS 放行这两个 origin；或者由 Tauri Rust 主进程做 IPC HTTP 转发（此时前端不跨域，但**后端/壳必须严格限制目标地址白名单防 SSRF 滥用**）。

```mermaid
flowchart LR
    subgraph Desktop["开发者电脑（桌面应用）"]
        WV["系统 WebView<br/>加载同一套 React SPA"]
        subgraph TauriCore["Tauri Rust 主进程"]
            IPC["受控 IPC 命令<br/>keychain / 文件对话框 / 可选 HTTP 白名单转发"]
        end
        WV <-->|invoke IPC| IPC
    end
    LocalSrv["本机 memtrace serve<br/>127.0.0.1:8765"]
    RemoteSrv["远端/分布式 MemTrace 集群<br/>https://api.example.com"]
    WV -->|直连 HTTP（需 CORS 放行 tauri origin）| RemoteSrv
    IPC -->|Rust reqwest 代理白名单域名| RemoteSrv
    IPC --> LocalSrv
```

### D. Electron 桌面壳（包装同一个 Web SPA）

- **前端与代码**：同样复用 React SPA，跑在 Electron 自带的 Chromium 渲染进程里，配 Node.js 主进程与 preload 桥（可配 `keytar`、`better-sqlite3` 存本地连接，如 RedisInsight、Attu、pgAdmin 桌面模式）。
- **特点**：安装包自带完整 Chromium 与 Node 运行时，跨操作系统渲染一致性最好、周边包生态最老；代价是安装包体积大（常见 80–180MB）、内存占用高、需要维护三平台原生模块编译与代码签名、Renderer 进程一旦 XSS 若 `contextIsolation` 配置不慎可能升级为本地代码执行（RCE）。

### E. DBeaver 式原生桌面 C/S 客户端，直连 PostgreSQL 5432（对照候选）

- **形态**：类似 DBeaver / pgAdmin 早期 Qt 版 / DataGrip 那样，在开发者机器上跑一个原生桌面程序，让用户填 **PostgreSQL 主机、端口、数据库名、数据库用户名和密码**，通过 PG 驱动直连数据库执行 SQL/读表。
- **为什么必须把它放进候选而不是口头略过**：用户原始诉求提到"类似于关系型数据库的各种管理客户端"。如果团队里有人心里想的是"像 DBeaver 一样输 5432 账号密码连进去看表"，把 E 放进矩阵量化打分，就能用透明的分数和下面第 6 节的硬性架构证据说明：**MemTrace 不能按传统关系型客户端那样直连 PG 改表**。

### 2.1 分布式高可用部署下的拓扑（候选 A 为例）

在分布式部署（多副本 `memtrace serve` 无状态水平扩展，前置负载均衡 / Ingress；PG 主备或 CNPG/Patroni 高可用；可选 PgBouncer `session` 池模式）下，方案 A 的拓扑非常干净：

```mermaid
flowchart TB
    subgraph Clients["使用者入口"]
        U1["开发者浏览器 A"]
        U2["团队同事浏览器 B"]
        Ag["外部 Agent MCP Client"]
    end
    LB["负载均衡 / K8s Ingress / 内网反向代理<br/>HTTPS 终止；/console 可按源 IP 限制内网可见"]
    subgraph Replicas["MemTrace API 无状态多副本（任意副本均可返回 UI 与 API）"]
        P1["Pod 1: memtrace serve<br/>内嵌 /console + /v1 + /mcp"]
        P2["Pod 2: memtrace serve<br/>内嵌 /console + /v1 + /mcp"]
        P3["Pod N: memtrace serve<br/>内嵌 /console + /v1 + /mcp"]
    end
    IdP["企业 OIDC / OAuth 2.1 Provider<br/>（签发 JWT，JWKS 验签）"]
    subgraph DB["数据层高可用（ADR-003 write_epoch / region_epoch 围栏）"]
        PB["PgBouncer（pool_mode=session）<br/>或引擎直连"]
        PG[("PostgreSQL 主库（写）<br/>RLS + app.authz_ticket")]
        RO[("PostgreSQL 只读副本（可选读扩展）")]
        PB --> PG
        PG --> RO
    end
    U1 & U2 -->|HTTPS /console| LB
    Ag -->|HTTPS /mcp 或 /mcp/mounts/*| LB
    LB --> P1 & P2 & P3
    P1 & P2 & P3 -->|验签 JWT / 校验 API Key| IdP
    P1 & P2 & P3 --> PB
```

**高可用与高性能关键点**：
- **UI 无状态且完全冗余**：每个 API Pod 自带相同的 `/console` 静态资源，不需要单独的"UI 服务 Deployment"（少一套 Deployment、Service、Ingress、HPA、镜像同步与灰度发布）。任何一个 Pod 存活，`/console` 就能打开。
- **身份认证无会话粘性**：沿用现有 `NeverSessionManager` 的 MCP 无状态配置与无状态 JWT/Bearer 校验（[ADR-004](../architecture/adrs/ADR-004-mcp-stateless-dual-mount.md)），浏览器请求不带服务端内存 Session，**负载均衡不需要开启会话粘滞（sticky session）**，Pod 重启或滚动升级时用户页面无感继续请求。
- **写一致性不由 UI 绕过**：无论桌面壳还是网页，写请求最终都落到引擎的 `run_in_tenant_tx`、RLS 票据与分支提交逻辑（含 `write_epoch` 围栏），不会因为换了一个 UI 壳就产生脑裂写。

---

## 3. 评估维度与权重设定

权重设定直接对齐用户确认的优先级（**Agent 开发者调试联调第一、只走领域 API 与数据一致性第二、单节点/分布式部署轻量第三**），合计 100%：

| 维度编号 | 维度名称 | 权重 | 为什么给这个权重 |
| --- | --- | --- | --- |
| **D1** | **开发者调试工作流覆盖与交互效率** | **25%** | MVP 首要核心角色是 Agent 开发者调试：对象树、网格筛选、ContextPack 三栏实验室、通道消融对比帧、双时态回放、分支 diff、B 视角模拟、深链定位。明确**不把 SQL 编辑器计入加分**。 |
| **D2** | **安全与数据一致性模型** | **20%** | 必须只走领域 API 不破坏不可变修订与 RLS 票据；凭证暴露面（XSS/RCE/CSRF/SSRF）；能否复用 OAuth/RLS 而不建脆弱的后门通道。 |
| **D3** | **单节点与分布式部署运维成本** | **20%** | 用户明确要求单节点可部署、分布式高可用且高性能。零额外容器/Node 依赖、版本原子一致、离线内网可交付、升级不分叉，是硬指标。 |
| **D4** | **远程可达、多人协作与可分享性** | **15%** | 记忆库常常是团队共享或预发/线上排查现场。浏览器即开、`https://...` 深链直接发给同事复现现场的能力非常关键。 |
| **D5** | **本地离线调试手感与凭证/文件便利** | **10%** | 这一项是桌面壳的主场：OS 钥匙串存多环境凭证、原生文件对话框拖拽 `.mtrace`、全局快捷键、独立窗口存在。基准给 10%（下文专门做权重提升敏感性测试看桌面何时反超）。 |
| **D6** | **演进红利（MCP Apps / VS Code Webview / 云控制台复用）** | **10%** | MemTrace 原生以 MCP 为一等接口，未来把调试/溯源卡片嵌进对话宿主、或嵌入 VS Code 扩展、或做团队云版控制台，都是高概率演进方向。 |

---

## 4. 打分标尺（Rubric）与逐项打分理由

评分采用 **1–5 整数分**（2 分与 4 分表示介于相邻锚点之间的中间水平）。所有打分均依据文档 01 的竞品实证与 MemTrace 当前源码事实。

### 4.1 各维度打分标尺

| 维度 | 1 分（很差） | 3 分（中等/有明显妥协） | 5 分（优秀） |
| --- | --- | --- | --- |
| **D1 调试工作流与效率** | 只有通用 SQL/原始表网格，无法表达 ContextPack trace、通道融合、分支事件等概念，或需大量定制插件 | 能实现领域可视化界面，但本地调试链路或日常使用有明显摩擦（如需手动维护额外服务、深链跳转体验受限） | 完整实现全部领域调试视图（树+网格+三栏实验室+对比帧+双时态+分支 diff+B 视角），且**本地与远端调试都打开即用**、深链直达 |
| **D2 安全与一致性** | 直连 PG 绕过引擎与 RLS 票据，或给客户端发放高权限数据库账号，或默认开放高危写接口 | 只走领域 API，但因跨域配置、桌面渲染进程权限、IPC 转发或本地存储 token 方式引入额外可控风险面 | 只走领域 API + 完整 RLS/Scope 强制；同源或严格沙箱；Bearer 内存持有无 Cookie CSRF；CSP 可收紧至 `default-src 'self'`；不持库凭证 |
| **D3 部署运维成本** | 需为每个客户端配置复杂数据库网络穿透、PG 驱动与插件，或需维护重型运行时集群 | 需额外部署/分发组件（独立静态站+反代 CORS，或三平台桌面安装包签名分发），存在客户端版本碎片化 | **单一 Rust 二进制内嵌交付**，0 新容器、0 Node 运行时，离线内网可用，前后端版本原子一致，K8s 多副本天然一致 |
| **D4 远程协作与分享** | 分享现场只能靠导出 SQL 或截图，且同事也要有相同直连网络/客户端环境 | 多人可各自使用，但分享界面状态依赖自定义协议注册、导文件或手工重填筛选条件 | 浏览器输网址即开；**完整 URL 深链**（空间/分支/记忆 ID/`as_of`/query 参数）一键分享给同事打开同一屏；权限各自独立 |
| **D5 本地手感与文件/钥匙串** | 无本地文件交互、无安全凭证持久化手段，所有操作极不便 | 浏览器沙箱内能完成基本文件上传下载（上传控件/带 Bearer fetch 下载），但刷新丢 token、不能用 OS 原生钥匙串与系统级拖拽 | 原生 OS 钥匙串安全保存多环境凭证、系统级文件/文件夹拖拽、原生保存对话框、全局快捷键、离线壳秒开 |
| **D6 生态嵌入演进红利** | 技术栈与 Web 完全不通，无法嵌入 MCP Apps iframe、VS Code Webview 或现代 Web 门户 | 前端主体可复用，但部分功能依赖特定壳的原生 IPC/Node API，嵌入第三方纯 Web 宿主时需额外写适配层剥离 | **纯 Web 标准实现、零原生壳依赖**，同一组件树可直接嵌入浏览器、VS Code Webview、企业门户 iframe 及经改造的 MCP App 单文件卡片 |

### 4.2 逐项打分与打分理由（可复核）

| 候选 | D1 (25%) | D2 (20%) | D3 (20%) | D4 (15%) | D5 (10%) | D6 (10%) |
| --- | :---: | :---: | :---: | :---: | :---: | :---: |
| **A 内嵌静态 Web SPA（`/console`）** | **5** | **5** | **5** | **5** | **3** | **5** |
| **B 独立静态 Web SPA（跨域连 API）** | **4** | **4** | **3** | **5** | **3** | **5** |
| **C Tauri 2 桌面壳** | **5** | **4** | **3** | **3** | **5** | **4** |
| **D Electron 桌面壳** | **5** | **3** | **2** | **3** | **5** | **4** |
| **E 原生桌面直连 PG 5432** | **2** | **1** | **2** | **2** | **4** | **1** |

**逐项理由明细**：

- **A 内嵌静态 Web SPA**
  - D1 = 5：同一套现代 Web UI 可实现全部领域调试视图；本地 `http://127.0.0.1:8765/console` 随服务启动即可打开，调试刚改的本地代码只需重启本机 `serve` 而不用另外同步前端站点；深链与命令面板齐全。
  - D2 = 5：同源调用 `/v1` 与 `/mcp`；CSP 可收紧为 `default-src 'self'; connect-src 'self'`；无跨域 CORS 误配面；Bearer 在 JS 内存中持有（非 Cookie）天然免疫经典 CSRF；所有写走领域 API，不可变修订和 RLS 完整保留。
  - D3 = 5：`rust-embed` 编进现有二进制，0 新增容器、0 运行时 Node 依赖，断网内网照样用；CI 一次构建前后端原子发布；K8s 多副本无状态天然一致（竞品 Qdrant `/dashboard`、MemOS `/ui/` 实证）。
  - D4 = 5：团队任何人浏览器打开内网地址即可用各自 Bearer/SSO 登录，URL 深链直接分享某次 ContextPack trace 或某个 `as_of` 视图。
  - D5 = 3：浏览器能上传文件、能 `fetch` 带 Bearer 拉 Blob 下载，但没有原生 OS 钥匙串 API（刷新后内存 token 丢失需重输或重走 OIDC 跳转），原生拖拽文件夹能力受浏览器限制。
  - D6 = 5：纯 Web 标准代码，零 Electron/Tauri API 依赖；最易嵌入 VS Code Webview、公司门户，未来用官方 `convert-web-app` 思路把局部组件改造成 MCP App 卡片也最顺畅。

- **B 独立静态 Web SPA**
  - D1 = 4：UI 交互能力与 A 一模一样，但调试本地后端时必须额外启动并维护一个静态 dev server / nginx，并配置它指向哪个后端地址；首次使用多一步配置 API Base URL。
  - D2 = 4：同样只走领域 API、不破坏一致性；但引入了跨域面——后端要配 CORS `allowed_origins` 白名单，若运维图省事配 `*` 或错误放行子域会扩大 XSS 影响面；同时容易遇到 HTTPS 页面调内网 HTTP API 被 Mixed Content 拦截。
  - D3 = 3：需额外维护静态站点容器/nginx/对象存储与 CDN、Ingress 路由或双域名证书、CORS 白名单同步，以及前端版本与后端版本兼容矩阵（不再像 A 那样天然原子一致）。
  - D4 = 5：浏览器即开、深链分享能力与 A 相同。
  - D5 = 3：与 A 相同的浏览器沙箱边界。
  - D6 = 5：与 A 相同的纯 Web 标准代码。

- **C Tauri 2 桌面壳**
  - D1 = 5：复用同一 React SPA，调试视图完整度不打折；支持多窗口同时开两个环境并排看，桌面窗口独立存在手感好。
  - D2 = 4：数据仍走领域 API 保证一致性；扣分在跨域/IPC 桥：若直连 API 需对 `tauri.localhost` / `tauri://localhost` 开 CORS；若用 Rust IPC 代理 HTTP 请求，必须严格做目标主机白名单，否则桌面壳就成了本机内网 SSRF 跳板；另 Tauri 有文件系统/shell 插件权限需最小化配置。
  - D3 = 3：服务端部署零改动（加分），但**每个用户机器都要安装、升级、签名分发客户端**；macOS 需 Apple 开发者证书公证、Windows 需代码签名证书防 SmartScreen 拦截；Linux 不同发行版 WebKitGTK 依赖处理有维护成本；客户端版本容易碎片化（用户开着旧版客户端连新版服务端）。
  - D4 = 3：同事各自装客户端连同一套远端库可以协作，但分享一个现场不能用普通 `https://` 链接直接点开（得靠 `memtrace://` 自定义协议注册与唤起，跨平台注册稳定性一般，或导出配置片段）。
  - D5 = 5：桌面主场——原生 OS Keychain（`keyring` crate）存凭证、系统文件对话框与拖拽 `.mtrace`、全局快捷键、独立窗口全部拉满。
  - D6 = 4：React 组件主体可复用，但只要代码里调了 Tauri `invoke()` 或原生文件 API，嵌入纯 Web 宿主（VS Code Webview / MCP Apps）时就必须维护适配层条件分支。

- **D Electron 桌面壳**
  - D1 = 5：与 C 一样，复用 React SPA，UI 交互能力完整且自带 Chromium 开发者工具。
  - D2 = 3：只走领域 API 即可保证数据一致性；但 Electron 默认安全模型更敏感：Renderer 里跑 JS，如果 `contextIsolation` / `sandbox` / `nodeIntegration` 任一配置不当，一条记忆正文里的 XSS 就可能通过 preload 桥读到本地文件甚至执行系统命令（文档 01 CloudBeaver/行业通病的放大版）；项目依赖链（npm 包）数量庞大。
  - D3 = 2：安装包普遍 80–180MB（对比 Tauri 几 MB–十几 MB），需打包分发三平台二进制、维护自动更新服务器、三平台代码签名与公证；服务端虽不改，但客户端发布基础设施本身是一套重型工程（参考 RedisInsight 三平台打包与 `better-sqlite3`/`keytar` 原生编译，E2）。
  - D4 = 3：与 C 相同的协议唤起/客户端分发分享限制。
  - D5 = 5：与 C 一样具备原生文件、钥匙串、快捷键等完整桌面能力（`keytar` 生态成熟）。
  - D6 = 4：与 C 同理，React 主体可复用，但 Electron `ipcRenderer` / preload 调用需隔离适配才能进纯 Web 宿主。

- **E 原生桌面直连 PG 5432**
  - D1 = 2：传统 SQL 网格查普通表很强，但 **MemTrace 的核心调试对象在关系表里根本不是"一行一行平铺就能看懂的"**：ContextPack 预算是按 token 排序贪心裁剪后的 `sections` 序列、`why_recalled` 在 `retrieval_traces` JSON 里、`provenance` 要跨 Episode 按字节区间切 quote、`context` 组装还有程序绑定与横幅逻辑。靠 SQL 网格拼这些，等于让开发者人肉重跑引擎算法，极易得出错误结论。即便像 DBeaver 那样写 Java/Eclipse 插件定制，也要完全重写一套 RCP 视图插件，工作量巨大且非 SQL 交互受限。
  - D2 = 1：存在根本性安全与一致性冲突（详见第 6 节）——RLS 需要引擎私钥签发的 `app.authz_ticket`；`audit_log` 对 `memtrace_app` 禁止 SELECT；直连 SQL 绕过引擎的 `correct`/`erase`/审批激活状态机、`acl_epoch` 递增、向量清理和审计写入。要在桌面客户端跑通这些，等于把引擎私钥和业务逻辑塞进每个客户端，或者给所有用户发超级数据库账号。
  - D3 = 2：生产 PG 在私网/内网分片集群里，每个开发者都要打通到 5432 的网络（VPN/堡垒机 SSH 隧道）并分发数据库账号密码；还要安装 PG 驱动、配置连接串与 SSL 根证书；多节点分片下用户还得自己知道该连哪个分片主库。
  - D4 = 2：无法分享一个可点击的现场链接给同事，最多贴一段 SQL 文本，而对方有没有权限、连的是不是同一个环境/分支/时间点全凭口头说明。
  - D5 = 4：作为本地桌面程序，本地 SQL/CSV 文件导入导出、OS KeyStore 存数据库密码、桌面快捷键都是传统强项（给 4 分，因为"离线"对必须在线连 PG 的它并无意义）。
  - D6 = 1：Java/SWT 或 Qt/C++ 桌面技术栈与 MCP Apps 的 HTML iframe、VS Code Webview、企业 Web 门户完全无法复用；DBeaver 自己为了上 Web 都得另做一套 Java 服务 + React 的 CloudBeaver（E2 实证），说明这条路无法平滑演进。

---

## 5. 加权总分计算结果（Python 精确核算）

各候选加权得分 $\text{Score}(X) = \sum_{i=1}^{6} w_i \cdot s_{X,i}$：

| 候选 | D1×0.25 | D2×0.20 | D3×0.20 | D4×0.15 | D5×0.10 | D6×0.10 | **加权总分** | **排名** |
| --- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **A 内嵌静态 Web SPA** | 1.25 | 1.00 | 1.00 | 0.75 | 0.30 | 0.50 | **4.80** | **1** |
| **C Tauri 2 桌面壳** | 1.25 | 0.80 | 0.60 | 0.45 | 0.50 | 0.40 | **4.00** | **2** |
| **B 独立静态 Web SPA** | 1.00 | 0.80 | 0.60 | 0.75 | 0.30 | 0.50 | **3.95** | **3** |
| **D Electron 桌面壳** | 1.25 | 0.60 | 0.40 | 0.45 | 0.50 | 0.40 | **3.60** | **4** |
| **E 原生桌面直连 PG** | 0.50 | 0.20 | 0.40 | 0.30 | 0.40 | 0.10 | **1.90** | **5** |

计算已通过 Python 脚本逐项浮点求和复核（脚本内联执行，未在仓库生成任何临时文件）。

---

## 6. 帕累托关系、敏感性分析与反脆弱性检验

"加权总分第一"还不够，因为权重是人定的、单项分数也可能有主观偏差。因此做三层检验：**帕累托支配关系、单项权重盈亏平衡点、场景化权重组合**。

### 6.1 帕累托支配关系（不依赖权重的强弱关系）

- **B 在基准评分下被 A 帕累托支配**：对比 B 与 A 的 6 个维度得分：
  - D1：B=4 < A=5；D2：B=4 < A=5；D3：B=3 < A=5；D4：B=5 = A=5；D5：B=3 = A=3；D6：B=5 = A=5。
  - **没有任何一个维度 B 优于 A**（无论权重怎么取非负值，B 的加权分都不可能超过 A）。
  - **这不意味着 B 没有存在价值，而是说明 B 与 A 的关系搞对了就是"同一份产物的免费备选"**：因为 A 和 B 用的是完全相同的静态构建产物，A 能做的界面 B 都能做；A 比 B 多出来的分数全部来自"由后端同源伺服"带来的免跨域、免独立部署收益。所以正确策略不是"A 和 B 二选一花两份钱"，而是**"主用 A 内嵌伺服；同一份 `dist/` 产物天然支持 B 独立静态托管，供有特殊门户/CDN 拓扑的用户自行选用"**。

- **D 在基准评分下被 C 帕累托支配**：D1（5=5）、D2（3<4）、D3（2<3）、D4（3=3）、D5（5=5）、D6（4=4）。
  - 原因：在都能包装同一 Web SPA 的前提下，Tauri 用系统 WebView 与 Rust 主进程，比 Electron 自带完整 Chromium + Node 攻击面和发布包更小。
  - **诚实的反方补充（D 何时会反超 C）**：D 对 C 有一个真实优势——**跨操作系统渲染引擎一致性**。Tauri 在 Linux 上依赖发行版的 WebKitGTK（不同版本对现代 CSS/Canvas/WebGL 支持有差异），在受控企业 Windows 上若 WebView2 Runtime 被卸载或禁装也会受影响；Electron 自带固定版本 Chromium 在哪台机器上都长一个样。如果目标用户群是"大量离线国产 Linux / 老旧未更新 Windows 桌面机器"，需要增加一个独立维度"D7 跨 OS WebView 渲染一致性"（C 打 3、D 打 5）并赋 ≥20% 权重，D 才可能反超 C。一般开发者群体（macOS + 现代 Windows 10/11 + 主流开发版 Linux）遇不到这种阻塞，因此本报告不因此推翻 C 优于 D 的结论。

### 6.2 单项权重敏感性：桌面壳（C）何时能靠 D5 反超内嵌 Web（A）？

A 唯一明显弱于 C 的维度是 **D5（本地离线手感与凭证/文件便利）**。我们保持其余 5 个维度的**相对权重比例不变**（即其他权重之和缩放为 $1-w_5$），只改变 D5 的权重 $w_5$，求 C 总分严格大于 A 的临界点。

计算过程（解析解，精确到分数）：

- A 在其余 5 维上的原始加权分之和为 $4.80 - 0.10\times 3 = 4.50$，占其余权重和 $0.90$ 的加权均值为 $\frac{4.50}{0.90} = 5.0$。故 $A(w_5) = 5(1-w_5) + 3w_5 = 5 - 2w_5$。
- C 在其余 5 维上的原始加权分之和为 $4.00 - 0.10\times 5 = 3.50$，加权均值为 $\frac{3.50}{0.90} = \frac{35}{9}$。故 $C(w_5) = \frac{35}{9}(1-w_5) + 5w_5 = \frac{35}{9} + \frac{10}{9}w_5$。
- 令 $A(w_5) = C(w_5)$：
  $$5 - 2w_5 = \frac{35}{9} + \frac{10}{9}w_5 \;\Longrightarrow\; \frac{10}{9} = \frac{28}{9}w_5 \;\Longrightarrow\; w_5^* = \frac{10}{28} = \frac{5}{14} \approx 35.714\%$$

**结论**：只有当团队把"本地文件拖拽 / OS 钥匙串 / 脱离浏览器手感"（D5）的权重从基准的 **10% 提高到超过 35.71%（$5/14$）**——也就是把它看得几乎和其他五个维度加起来一样重要——单独选 C 的总分（$>4.2857$）才会超过 A。在 $w_5 = 35.71\%$ 处两者打平（均为 $30/7 \approx 4.2857$ 分）。

### 6.3 四种典型场景权重组合下的排名变化

用 Python 实际计算的四种非比例权重情景（每种权重总和均为 100%）：

| 场景 | 权重组合（D1 / D2 / D3 / D4 / D5 / D6） | 排名与总分（从高到低） | 解读 |
| --- | --- | --- | --- |
| **S0 基准场景**（Agent 开发者调试优先，兼顾单/分布式运维） | 25% / 20% / 20% / 15% / 10% / 10% | **A 4.80** > C 4.00 > B 3.95 > D 3.60 > E 1.90 | A 明显领先第二名 0.80 分 |
| **S1 团队内网共享与生产多租户运维**（重安全、重部署轻、重远程分享） | 20% / 25% / 25% / 20% / 5% / 5% | **A 4.90** > B 3.95 > C 3.80 > D 3.30 > E 1.80 | A 优势扩大到 0.95 分；C 被 B 反超，桌面壳在团队生产场景劣势放大 |
| **S2 个人重度本地文件/钥匙串/免开 Web 端口偏好**（极端偏向桌面单机） | 15% / 15% / 15% / 5% / 40% / 10% | **C 4.35** > A 4.20 > D 4.05 > B 3.60 > E 2.55 | **桌面壳唯一反超的场景**：要求"远程分享"权重压到极低（5%）、本地钥匙串/拖拽权重大幅给到 40%（D5=40% > 35.71% 阈值，相互印证） |
| **S3 生态嵌入优先**（重 MCP Apps、VS Code Webview、云控制台复用） | 20% / 20% / 15% / 15% / 5% / 25% | **A 4.90** > B 4.20 > C 3.95 > D 3.60 > E 1.65 | A 依然第一，纯 Web 技术红利放大；B 升到第二但仍被 A 帕累托支配 |

### 6.4 单项分数主观误差反脆弱性检验

假设我们对 A 的打分偏乐观，把 A 在开发者界面手感（D1）和运维便利（D3）两项**各下调 1 分**（A 的 D1：5→4，D3：5→4，即假设 A 的交互流畅度接近独立部署且运维没想象中省事）：

- 新 $A' = 4.80 - 0.25 - 0.20 = \mathbf{4.35}$，**仍然高于 C 的 4.00 与 B 的 3.95**。
- 即便再额外把 A 的 D2（安全）也下调 1 分到 4（比如假设团队一定会给控制台乱配 CORS），新 $A'' = 4.35 - 0.20 = \mathbf{4.15}$，依然高于 C（4.00）。

这说明 **A 的第一名结论对打分主观误差非常稳健**，不是靠在某一两项上多给 1 分凑出来的。

---

## 7. 为什么 E（桌面直连 PostgreSQL 5432）是硬性架构不可行，而不只是"分数低"

即使有人完全不认可上面的权重，E 也有四个**一票否决级的代码与数据库事实障碍**（全部已在 MemTrace 源码与迁移 SQL 中核实）：

1. **RLS 票据密码学障碍（`app.authz_ticket`）**：
   MemTrace 业务连接执行 `SET ROLE memtrace_app`（`NOBYPASSRLS`）后，必须设置由**引擎私钥 HMAC 签发的 `app.authz_ticket` GUC**，RLS 策略通过 `memtrace_ticket_tenant()` / `memtrace_ticket_principal()` 校验票据（含过期与 ACL epoch）。`crates/memtrace-server/src/doctor.rs:110-155` 的自检明确验证了：无有效票据或伪造/他人租户票据时，查询返回 0 行或写入失败。
   桌面客户端直连 PG 时：如果不提供有效票据，行级安全策略直接让它看不到数据；如果要签发票据，就得把**全实例通用的票据 HMAC 签名私钥下发到每一台开发者的桌面机器**——私钥一旦泄露，任何能碰到数据库端口的人都能伪造任意 principal 和任意租户的访问票据，整个多租户隔离瞬间崩塌。
2. **审计表显式 REVOKE 权限**：
   `migrations/0001_initial_draft.sql:1073` 附近对 `audit_log` 只给 `memtrace_app` 授予 `INSERT`，并 `REVOKE SELECT, UPDATE, DELETE`（外加防 UPDATE/DELETE 触发器，抛 `55000`）。这意味着任何以 `memtrace_app` 身份直连数据库的客户端**在数据库层就被拒绝读取审计日志**；想看审计就得用绕过 RLS 的 `admin_pool` 对应的超级账号/管理员账号——把这种账号密码发给每个装客户端的人是严重安全事故。
3. **关键业务不变量不在数据库触发器里，而在 Rust 引擎里**：
   触发器能防 `assertion_revisions` 原地 UPDATE/DELETE、防槽位基数违规，但以下逻辑在引擎 Rust 代码中：
   - `correct(mode="erase")` 在事务内调 `memtrace_erase_episode`、提交带哈希链的 `commit_batch`、写 `append_audit`，随后还要**删 `embeddings_mp_default` 中的向量行并 `UPDATE spaces SET acl_epoch=acl_epoch+1`**（`crates/memtrace-store/src/facts.rs:1051-1069`）。直连 SQL 删改一行内容，向量残留会继续被召回，权限缓存 epoch 不刷新，审计链断裂；
   - `memtrace_conflict` 的 `approve` 提案通过后会联动激活 `procedure_versions` 状态与记录 commit；`mount` 的 `fork`/`overlay` 会按当前分支 `head_local_seq` 做 COW 分支并改写 `owner_principal_id`（`mount.rs:193-226`）；
   - `execute_tool` 对所有输入输出做 JSON Schema 校验、最多 12 次可重试错误退避（`engine.rs:94-145`）。
4. **分布式分片与 epoch 写入围栏**：
   `spaces` 表有 `placement_shard_group`、`write_epoch`、`region_epoch`、`acl_epoch`（`0001_initial_draft.sql:146-149`），写路径受 `write_epoch` / `region_epoch` 围栏保护（见 [ADR-003](../architecture/adrs/ADR-003-space-sharding-epoch-fencing.md) 与 [故障转移 Runbook](../runbooks/failover-and-epoch-fencing.md)）。普通 PG 直连客户端既不知道分片路由（`/v1/routing/{space_id}` 由引擎给出），也不会维护跨分片提交语义，很容易把写打到旧主库或错误分片节点。

> **一句话总结 E**：用户想要的"像关系型数据库管理客户端一样的体验"，指的是**导航与浏览交互的手感**，而不是"绕开数据库引擎直接用 SQL 改底层表"。DBeaver 连传统数据库时直连 SQL 是因为 SQL 本身就是它的领域 API；对 MemTrace 来说，**领域 API（工具与受控 REST）本身就是它的"SQL"**，客户端必须走这层接口。

---

## 8. 最终推荐结论（明确裁决）

### 8.1 主推荐

> **采用「单一纯静态 React Web SPA 代码库」，MVP（P0）默认投递形态选择候选 A：内嵌进 Rust `memtrace serve` 二进制，在 `/console` 路径与 API 同源同端口伺服。**

具体落地形态：
- 本地开发者：启动 `memtrace serve` 后浏览器打开 **`http://127.0.0.1:8765/console`**；
- 团队/分布式部署：直接访问负载均衡或内网网关后的 **`https://<memtrace-host>/console`**，任意 API Pod 都能伺服页面，静态资源零额外容器；
- **不引入 SQL 编辑器**，左树 + 非 SQL 领域网格/卡片/图谱 + 审批抽屉 + ContextPack 三栏调试台（详细线框见文档 03）。

### 8.2 对 B、C、D、E 的处置策略（不是非黑即白地扔掉）

| 候选 | 处置结论 | 理由与触发条件 |
| --- | --- | --- |
| **A 内嵌静态 Web SPA** | **主推荐，P0 立即实施** | 加权分 4.80 第一；安全、单/分布式运维、远程分享、生态嵌入全面占优；对打分误差不敏感 |
| **B 独立静态 Web SPA** | **作为 A 构建产物的"免费附带投递方式"支持，不单独开发** | A 与 B 产物完全相同。架构上保留 `console.static_dir` 配置项（既可指向外部目录覆盖内嵌资源用于前端热更调试，也可让运维把 `dist/` 交给独立 nginx/门户托管）。仅在确实采用独立静态站时按白名单显式开启 CORS（默认不开） |
| **C Tauri 2 桌面壳** | **不进 P0/P1；列入 P2 条件触发项** | 基准分 4.00 排第二，输给了 A，但它的核心价值真实存在于 D5（钥匙串、文件拖拽、独立桌面窗口）。**触发条件**：上线 A 后收集到明确高频反馈——① 团队有内网安全策略禁止开 Web 控制台但允许本地客户端；② 用户每天都要拖拽大批量 `.mtrace` 包并频繁在多环境凭证间切换、抱怨浏览器刷新重输 token。触发后用 **Tauri 2 包装同一 SPA**（增量成本约 8–12 人日），不重写 UI |
| **D Electron 桌面壳** | **不主动选择，仅作 WebView 兼容性兜底备选** | 基准被 C 帕累托支配（3.60 vs 4.00），包体、内存、RCE 攻击面与签名分发成本更高。只有当未来做桌面壳时遭遇无法绕过的系统 WebView 渲染缺陷（如目标平台 WebKitGTK/WebView2 特定 Canvas 或编辑器严重不兼容）才退回 Electron，并严格执行 `contextIsolation=true`、`nodeIntegration=false`、`sandbox=true` |
| **E 原生桌面直连 PG** | **明确否决，永不提供该模式** | 第 7 节四个硬性架构障碍（RLS 私钥不可下发、`audit_log` 权限隔离、引擎侧不变量与向量/epoch 清理、分片写入围栏）决定了它不安全也不正确 |

### 8.3 三种典型部署场景的用户使用方式

| 场景 | 用户怎么用 | 是否满足单节点 / 分布式、高可用要求 |
| --- | --- | --- |
| **场景 1：本地单开发者调试自己的 Agent** | 本机跑 `memtrace serve`（连同本地 Docker PG 或本机 PG），浏览器开 `http://127.0.0.1:8765/console`，粘贴本地 token（`local_bearer_token` 或 `mtk_` key）即进入调试首页。不额外起任何前端进程 | 单节点零新增进程，离线内网可用，前端版本与本地二进制严格一致 |
| **场景 2：小团队共享内网预发记忆库** | 一台内网服务器 / 虚机跑 `memtrace serve`（或 2 副本 + 单机 PG 主备），团队同事浏览器访问 `http://<内网IP>:8765/console` 或 `https://memtrace-staging.internal/console`，各自用自己的 API Key / OIDC JWT 登录，互相发带 `space_id` 的深链协作排查 | 多人并发共享；权限按各自 token 的 Scope 与空间 ACL 隔离；无需给每人发数据库密码 |
| **场景 3：企业生产多租户分布式集群** | K8s 多副本 `memtrace serve` + 负载均衡/Ingress + OIDC SSO（JWT）+ PG 高可用主备/分片（ADR-003）。运维/开发通过浏览器访问 `https://memtrace.company.internal/console`；通过 Ingress 规则限制 `/console` 路径仅企业内网/VPN 可达（外部 Agent 仍正常访问 `/mcp`）；可通过 `console_enabled` 配置或副本标签只对内部管理网关开放 UI | UI 无状态随 API 多副本冗余，任一 Pod 存活可用；JWT 无状态免会话粘性；写一致性由引擎 epoch fencing 与 RLS 保证 |

---

## 9. 对主推荐（方案 A）的自我反驳与风险缓解

为了不让裁决报告变成单方面推销，以下诚实列出方案 A 的 6 个真实短板、可能遭到的质疑，以及工程上如何消化：

1. **质疑：内嵌前端后，改一行 UI 文案都要重新编译发布 Rust 二进制，前后端迭代被绑死。**
   - **事实回应**：在数据库/基础设施类产品里，前后端契约同步发布通常是**优点**而非缺点——它彻底消除了 Cognee 那种"前端缓存包版本和后端 API 对不上"的问题。
   - **工程缓解**：
     - 前端路由与组件按 feature 拆分、支持配置开关，减少小改动的发布焦虑；
     - 提供 `console.static_dir` 运行时外部目录覆盖配置：**仅用于开发环境前端热更调试**（改前端代码时 `vite build --watch` 输出到该目录，刷新浏览器即生效，不用重编 Rust）和特殊受控灰度场景；生产环境默认走 `rust-embed` 内嵌资源；
     - 新增轻量元信息接口 `GET /v1/console/meta` 返回 `server_version`、`api_contract_version` 等字段，前端启动时校验自身兼容的 `api_contract_version`，不一致时给出醒目但可读提示而不是白屏。

2. **质疑：把前端 JS 打包进二进制会让 `memtrace` 二进制变大很多。**
   - **量化估算**：按文档 04 的前端选型（React + Vite + TanStack Table/Query + 按需懒加载图可视化库），首屏必需 JS/CSS 未压缩约 1.5–2.5MB、gzip 后约 **300–450KB**；图谱画布等重依赖做成异步 chunk 后全量产物未压缩约 4–6MB。编译进 Rust 二进制（并预压缩 gzip/brotli）仅增加 **约 1.5–4MB**，相比链接了 `sqlx`、`rmcp`、`tokio`、加密与 JWT 库的 Rust 服务端二进制典型体积（数十 MB）只占很小比例（<5–10%），完全可接受。

3. **质疑：浏览器里 token 存内存，按 F5 刷新就没了，开发者会觉得麻烦。**
   - **回应与缓解**：
     - P0 支持两种输入方式：页面提供"Token 登录"输入框（支持密码管理器填充），同时允许用户勾选"本次标签页会话记住"存 `sessionStorage`（同源隔离、关闭标签页即清除，不写入跨会话持久的 `localStorage`）；
     - 对配置了外部 OIDC（如 Keycloak）的部署，提供「使用 SSO 登录」按钮走标准 OAuth 2.0 Authorization Code + PKCE 流程：token 过期后重定向到 SSO，因 SSO 自身有企业会话 Cookie，用户无感跳回即拿到新 token，无需重输密码；
     - 不为了"记住 token 30 天"去自建 Cookie Session 或把长期 `mtk_` key 明文写进 `localStorage` 冒 XSS 窃取风险。

4. **质疑：本地用浏览器下载 `.mtrace` 包、再把包导入另一台机器，步骤会不会很繁琐？**
   - **事实核对**：现有导出接口 `GET /v1/exports/{name}` 与工具返回的 `download_url` **受 Bearer 鉴权保护**（直接 `<a href>` 不带 Authorization 会返回 401；Batch C 也实测过后端 `import_plan` 直接拉带鉴权的 `download_url` 因下载器不带 token 而 401）。
   - **缓解（写进文档 04 接口缺口）**：
     - 导出：前端用 `fetch(url, {headers: {Authorization: 'Bearer ...'}})` 拿到响应 Blob，再创建临时 `URL.createObjectURL` 触发浏览器原生另存为 `.mtrace` 文件——体验和桌面下载没差别；
     - 导入：新增**浏览器直传接口** `POST /v1/imports/upload`（multipart 或 octet-stream 流式上传到服务端安全临时目录，返回服务端内部文件引用），再调 `import_plan` / `import` 两阶段流程。全程用户只需在网页上"选文件 → 看预检报告 → 点确认导入"，比手动在服务器上拷路径更安全也更省事。

5. **质疑：把 `/console` 挂在 API 同一端口上，会不会增加公网暴露面？**
   - **缓解**：多一层纵深防御——
     - 配置 `console.console_enabled`（布尔开关）：高安全环境可以在对外暴露的网关节点上通过配置或 Ingress 规则**关闭或拦截 `/console` 路径的外部访问**，只允许内网/VPN 访问；
     - 即使 `/console` 静态 HTML/JS 能被下载，它也只是一堆公开前端代码，所有数据接口 `/v1/*` 与 `/mcp` 仍然强制 `auth_middleware` 鉴权与 RLS，不因为拿到了 HTML 就拿到任何数据；
     - 为 `/console` 单独设置严格 CSP、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`、`frame-ancestors 'none'`（防点击劫持）响应头；静态 JS/CSS 带内容哈希设长缓存 `immutable`，`index.html` 设 `no-cache` 保证升级即时生效。

6. **质疑：不给原生桌面客户端，团队里习惯 DBeaver 的人会不会觉得不像数据库工具？**
   - **回应**：文档 03 的信息架构专门把关系型客户端的核心心智移植过来（连接/环境管理 → 数据库对象左树 → 多标签页数据网格 + References 引用面板 + 状态/元数据侧栏 → 提交历史与分支树），并且把 DBeaver 用户最熟悉的快捷键（如 `Ctrl/Cmd+K` 命令面板、`Ctrl/Cmd+Enter` 运行探针、`Ctrl/Cmd+S` 保存上下文块草稿）和"右键对象查看 DDL"对应为"查看原始 JSON / Schema / 领域工具入参"做进来。用户上手后会发现它比 DBeaver 更懂记忆数据——因为它直接展示了 DBeaver 看不出的 `ContextPack` 预算裁剪与通道 trace。

---

## 10. 一页纸结论（给决策会）

- **桌面还是页面？** → **主形态选页面（Web），而且是内嵌进 Rust 主服务的同源静态 Web 页面（`/console`），不是另起一个 Next.js 前端服务，也不是 Electron 壳。**
- **桌面端以后还要不要？** → 前端从一开始就用纯 Web 标准写，**保留随时套 Tauri 2 桌面壳的能力（P2 触发式选项）**；不为 MVP 单独维护桌面工程。
- **为什么不选 DBeaver 式直连数据库？** → 违背 RLS 票据密码学隔离、审计表权限、不可变修订与向量清理一致性、分片 epoch 围栏（第 7 节已用源码证据逐条证实）。
- **加权裁决结果**：A（内嵌静态 Web）**4.80** 分居首，领先 Tauri 壳 C（4.00）0.80 分；C 只有在 D5 权重超过 **35.71%** 或团队极端不重视远程协作与分享时才会反超 A。
- 信息架构与页面细节请看 [03 信息架构与核心页面线框](./03-information-architecture-and-wireframes.md)；接口改动量、安全权限配置与人日计划请看 [04 后端 API 缺口、安全权限与路线图](./04-backend-api-security-and-roadmap.md)。
