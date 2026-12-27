# MemTrace 记忆库管理客户端：调研与设计方案索引

- 日期：2026-12-26
- 状态：调研与方案已由用户确认；**P0 开发者调试核心 MVP 已完成开发并通过全部测试与浏览器端到端验收**（实施与验证细节见 [05 实施报告](./05-p0-implementation-report.md)；变更保留在工作区未 commit）
- 关联项目设计基线：[MemTrace 架构设计](../architecture/memtrace-design.md) 与 [ADR-001](../architecture/adrs/ADR-001-rust-engine-unified-postgres.md)–[ADR-006](../architecture/adrs/ADR-006-mtrace-logical-bundle-atomic-import.md)

---

## 1. 阅读顺序与文档导航

| 序号 | 文档 | 内容 | 适合谁先看 |
| --- | --- | --- | --- |
| 01 | [竞品深度调研报告与产品矩阵](./01-memory-admin-clients-survey.md) | 17 个产品/项目 + MCP Apps（SEP-1865）正式规范的深度卡片、两张 17 行横向对比大矩阵、3 个公开站点浏览器只读走查实录、许可证红线、8 条跨行业共性规律 | 想了解业界怎么做、为什么这样选的人 |
| 02 | [桌面 vs 页面中立选型决策报告](./02-form-factor-decision-desktop-vs-web.md) | 拆解 6 个独立决策轴；A 内嵌 Web / B 独立 Web / C Tauri 桌面 / D Electron / E 原生桌面直连 PG 五候选架构与 Mermaid 拓扑；6 维加权 Rubric 与逐项理由、Python 验算总分、帕累托关系、盈亏平衡解析解与场景敏感性分析；4 条硬架构证据否决直连 PG | **做形态决策的人优先看这篇** |
| 03 | [信息架构与核心页面线框](./03-information-architecture-and-wireframes.md) | 面向「Agent 开发者调试」：调试/治理/运维三模式、关系型概念映射表、左树与深链规范、10 个核心页面的 ASCII 精细线框与字段级接口映射、5 个端到端调试故事板、14 条源码级陷阱红线表（D1–D14） | 产品、设计与前端/全栈开发 |
| 04 | [后端 API 缺口、安全权限与路线图](./04-backend-api-security-and-roadmap.md) | 现有 HTTP 路由与 12 工具/`inspect` 精确契约盘点；`GAP-01`–`GAP-10` 接口缺口契约与连接池（RLS 业务池 vs `admin_pool` 白名单）规范；Token/OIDC PKCE 登录与角色映射；CSP/XSS/CSRF/CORS/SSRF 安全规范；单节点与分布式高可用接入；P0/P1/P2 人日估算与 OD-1–OD-5 待拍板项 | **后端、安全与项目排期负责人优先看这篇** |
| 05 | [P0 实施与验证报告](./05-p0-implementation-report.md) | P0 实际交付清单（零新增 Rust crate 依赖）、新增的只读 REST 契约、65 项 Rust 测试与 28 项 Vitest 实测数字、真实浏览器端到端实操记录（含乐观锁/溯源/双对比帧/XSS/只读门控）与测试中抓到修复的 4 个真实问题 | **审阅本次开发成果与下一步 P1 范围看这篇** |

---

## 2. 一页速览核心结论

### 2.1 桌面端还是页面端？

- **主推荐：页面端（Web），且是内嵌进 Rust `memtrace serve` 二进制的纯静态 Web SPA（`/console` 路径、与 API 同源同端口）**，不是另起一个 Next.js 前端服务，也不是 Electron 壳。
- **加权结果**（开发者调试 25%、安全一致性 20%、部署运维 20%、远程协作 15%、本地文件/钥匙串便利 10%、生态嵌入 10%）：
  - A 内嵌静态 Web SPA：**4.80**（第 1）
  - C Tauri 2 桌面壳：**4.00**（第 2）
  - B 独立静态 Web SPA：**3.95**（第 3；与 A 同一份构建产物，被 A 帕累托支配，作为 A 免费附带的部署方式）
  - D Electron 桌面壳：**3.60**（第 4；被 C 帕累托支配，仅作 WebView 兼容兜底）
  - E 原生桌面直连 PG 5432：**1.90**（第 5；且因 RLS 票据私钥不可下发、`audit_log` REVOKE、引擎侧向量/epoch 清理与分片写入围栏共 4 个硬性障碍一票否决）
- **桌面壳何时反超**：只有当「本地文件拖拽 / OS 钥匙串便利」（D5）权重从 10% 提升到 **超过 35.71%（$5/14$）**（保持其余维度相对比例），C Tauri 才反超 A。因此保留同一 Web 代码未来套 **Tauri 2**（而非 Electron）作为 P2 条件触发选项，不在 MVP 重资产做桌面端。

### 2.2 产品形态核心特征

- **面向 Agent 开发者调试第一**：默认进调试模式，首页就是「记忆探针」，头号王牌页面是 **ContextPack 实验室**（三栏：参数与通道消融 → ContextPack 实际注入文本/结构化 sections → `why_recalled` 预算与排除原因 trace），支持多策略**对比帧**留存与并排 diff。
- **只做领域可视化，不做 SQL 编辑器**：全站无 SQL 输入框、无单元格原地改值；所有修改走 `correct` / `conflict` / `procedure` / `branch` / `mount` / `transfer` 等领域 API，弹窗写明引擎真实后果（区分有预演与无预演操作）。
- **差异化能力做成一等界面**：
  - 双时态 `valid_at` × `known_at` 回放与 `branch_assertion_events` 有效状态展示；
  - 跨 Agent 挂载 **A/B 视角模拟器**（`live_ro` vs `snapshot`、A 身份 vs B 真实 Token、`provenance_preserve` 来源横幅与 Batch C 实测宿主提示锚定建议）；
  - 证据链 `provenance` 字节区间 `quote` 安全 `<mark>` 高亮与 References 引用面板；
  - `.mtrace` 四步安全导入向导（向量复用/重嵌预检、技能默认落 `candidate` 提示、`dry_run:false` + `import_plan_id` + `plan_hash` 两阶段原子导入）。

### 2.3 安全与后端改动要点

- **认证不自建用户库**：复用现有 Bearer / `mtk_` API Key / OAuth JWT（支持企业 OIDC 授权码 + PKCE，纯前端无后端 Session）；权限映射现有 7 种 `ScopeName` + 空间 ACL + RLS 双重强制。
- **业务读一律走 RLS 业务事务**：新增分页列表、详情、提案/冲突成员、子图查询全部在 `run_in_tenant_tx` 中执行；`admin_pool` 仅允许极少数白名单例外（如审计表 `audit_log` 因 `REVOKE SELECT` 必须走管理员池，此时强制 `memory:admin` + 硬编码 `tenant_id = auth.tenant_id` + 只读超时事务）。
- **P0 关键后端补齐**：三类对象游标分页与详情（GAP-01）、`inspect` 补充 `author_principal_id`/`object_value` 等遗漏字段与 `rollback_impact` 补 LIMIT（GAP-04）、提案 `proposals` 列表与冲突 `members` 详情（GAP-03，建议提前到 P0）、`/v1/console/meta` 与空间列表字段收敛（GAP-08）、现有写工具防呆修正（GAP-09）。
- **分期估算（人日）**：
  - **P0 开发者调试核心 MVP**：42–59 人日（前后端各 1 人并行约 5–6.5 周；可选 P0a 精简版 26–34 人日约 3–4 周先出界面）；
  - **P1 挂载、治理与迁移闭环**：47–64 人日（并行约 5.5–7 周）；
  - **P2 运维审计 / SSE / Tauri 壳 / MCP Apps**：按需独立挑选（推荐运维+SSE 包 14–21 人日，全选 30–45 人日）。

---

## 3. 下一步如何推进

1. **已完成**：用户已确认 OD-1 至 OD-5 推荐默认项，P0（内嵌 `/console` 纯静态 SPA、Token + OIDC PKCE 登录、P01 首页、P02 三类网格、P03 溯源抽屉与 `correct`、P04 ContextPack 实验室含双对比帧 Diff、GAP-09 安全加固）已开发完成并通过全部自动化测试和真实浏览器端到端验收（详见 [05 实施与验证报告](./05-p0-implementation-report.md)）。
2. **审阅入口**：直接阅读 [05 实施报告](./05-p0-implementation-report.md) 查看交付清单、验证数字与浏览器实测结果；启动方式见 [`web/console/README.md`](../../web/console/README.md)。所有改动留在工作区，未执行 `git commit`。
3. **P1 候选范围**：P06 挂载与 B 视角模拟器、P07 冲突与提案审批台完整交互、P08 分支 Git 工作台、P05 双时态图谱画布、P09 `.mtrace` 迁移向导（接口契约见文档 04 的 P1 `GAP` 部分，工作量估算见文档 05 第 6 节）。待你确认后再启动开发。
