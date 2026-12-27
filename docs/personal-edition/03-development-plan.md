# 03 MemTrace Personal 开发计划（WBS、里程碑、互通测试与发布）

- 日期：2026-12-26
- 状态：可执行开发计划（`OD-P1`–`OD-P6` 已按推荐默认值确认；**MP0、MP1、MP2、MP3 已完成实现并通过门禁验收；MP4 代码（Tauri 薄壳、`start_local_server` 库化、发布 CI 与打包校验脚本、性能/内存扩展性优化、`rebuild-indexes`/`reembed` CLI、运维手册与 Release 模板）已实现**，本机/容器可验证项持续回归中；Windows/macOS 安装包在 GitHub runner 的实际构建与 Windows 冷机实测由 CI 矩阵承担、尚未在本机执行，未配置代码签名与 Apple 公证；未执行 git commit，实测门禁、L4 对拍与 E2E 记录见 [README.md](./README.md)）
- 配套文档：
  - [返回索引与开放决策（OD-P1–OD-P6）](./README.md)
  - [01 总体架构与共享内核设计](./01-architecture-and-kernel-plan.md)
  - [02 产品 UX、MCP 接入与本地安全设计](./02-product-ux-mcp-security-plan.md)

---

## 1. 开发总原则与不可逾越的硬门禁

### 1.1 对现有 `MemTrace Server` 的非破坏硬门禁

MP0–MP4 全程执行以下硬门禁。任何一道门禁不通过，对应任务不得标记 `done`，不得合入主干：

| 门禁项 | 具体要求 | 校验命令 / 方法 |
| --- | --- | --- |
| PG DDL 与 RLS 零改动 | `migrations/` 目录在 MP0–MP4 全程 **0 行 diff**；不给 PG 加任何 SQLite 兼容列 | `git diff --stat -- migrations/` 必须为空 |
| `memtrace-store` 纯净性 | 不新增任何 SQLite / `personal` 分支逻辑；对 store 的改动仅限「把纯代码挪到 core/bundle、原处 re-export 或薄包装、把召回组装改为调用共享纯函数」 | Code Review 逐行检查 `git diff crates/memtrace-store/` |
| Server 现有 Rust 测试 | 基线核实的 **65 项 Rust 测试 100% 通过**，外加 MP0 新增纯单测与 MP1–MP4 新增测试全部通过；**严禁通过放宽原断言来迁就抽取** | `cargo test --workspace --locked`（PG 集成用例按项目现有测试环境方式运行） |
| 错误响应与签名零漂移 | `memtrace-mtrace` 对外公开函数签名（含 `MResult` 返回类型）100% 不变；搬迁函数产生的 `StoreError` 其 `code`、`message`、`public_message()`（含 `is_protocol` 控制的前缀）与搬迁前逐字节一致 | 薄包装函数编译期签名检查 + 原有错误码断言测试 + `PackError` 转换单测 |
| Clippy 零警告 | 工作区所有 target 在 `-D warnings` 下 0 警告 | `cargo clippy --workspace --all-targets --locked -- -D warnings` |
| 12 工具契约 | Server 与个人版 `tools/list` 均**恒为 12 个** `memtrace_*` 工具，名称严格等于：`memtrace_context`、`memtrace_recall`、`memtrace_remember`、`memtrace_correct`、`memtrace_feedback`、`memtrace_procedure`、`memtrace_mount`、`memtrace_branch`、`memtrace_consolidate`、`memtrace_conflict`、`memtrace_transfer`、`memtrace_inspect`（与 `mcp-tools.schema.json` 的 `x-memtrace-tools` 键及 `SchemaRegistry::global().tool_names()` 完全一致，**不存在 `memtrace_forget`**） | `mcp_protocol.rs` 现有断言 + Personal 对等测试（逐名比对 `SchemaRegistry::global().tool_names()`） |
| 工具输入输出 Schema | 所有工具入参先过 `SchemaRegistry::validate_tool_input`，未知参数（如 `unknown_param_123`）必须拒绝；MCP 返回内容符合对应 output schema 或标准 MCP 错误结果（`isError: true`） | 对标 `mcp_protocol.rs:208-215` 的协议负向测试 |
| 前端管理台回归 | `web/console` 的 `tsc` 类型检查、**28 项 Vitest** 与生产构建持续通过（`web/shared-ui` 抽取纯展示组件后同步更新 console 的 import 路径，不改其行为） | `npm run build` / `npx tsc --noEmit` / `npx vitest run`（在 `web/console` 下） |
| 部署与供应链 | 部署校验脚本与 `cargo deny` 全过；MP0 阶段 **`Cargo.lock` 第三方外部依赖零变更**（不新增/删除外部 crate、不改任何外部版本与 source；仅允许新增 `memtrace-bundle` 内部包条目与 `memtrace-store` 对它的内部引用）；MP1 引入 `rusqlite` 后必须保证 `libsqlite3-sys` 在依赖树中**只有一个版本** | `python scripts/validate-deployments.py`；`cargo deny check advisories licenses bans sources`；`cargo tree -i libsqlite3-sys`（MP0 用 `tomllib` 脚本对比基线 `git show HEAD:Cargo.lock` 与当前 `Cargo.lock` 的外部包集合与版本完全相等） |
| Docker 演示环境互不干扰 | 用户当前运行的 `memtrace-server`（`http://127.0.0.1:8765/console`）与 `memtrace-postgres` 保持运行、不被重建或停掉；PG 互通对拍测试使用**独立临时 PG 容器与独立随机端口**，测完即销毁 | 测试脚本启动前 `docker ps` 核对、测试后清理自有临时容器标签 |

### 1.2 工作区基线与 Git 纪律

1. 当前工作区仍留有上一轮未 commit 的管理台 P0 实现与文档变更（保持未 commit 状态是此前约定）。
2. 开始 MP0 代码改动前，按 **OD-P6** 处理：推荐由用户明确授权后，先把 P0 管理台成果单独做一次原子 `git commit` 作为干净基线（或用户自行 commit / stash 指定）。未经用户明确授权，**绝不执行 `git commit` / `git reset` / `git checkout --`**。
3. MP0 抽取坚持**小步可编译原子提交粒度**（每个任务或子模块完成后立即编译+跑测试，保持每一步可独立回退），避免一次性大搬家后难以二分定位回归。

### 1.3 测试门禁分层（日常快反馈 vs 里程碑重验证）

- **每次任务完成必跑（分钟级）**：相关 crate 的 `cargo test -p <crate>`、改动前端包的 Vitest、`cargo clippy`（改动包）、SQL DDL 在临时 SQLite 文件上的迁移与触发器测试。
- **每个任务/里程碑收口必跑（完整门禁）**：§1.1 全表命令。
- **CI 夜间 / MP3 起每次合并必跑（重型对拍）**：启动独立临时 PG 容器跑 PG↔SQLite `.mtrace` 双向金标对拍矩阵（§4.3）；MP4 加跑三平台打包矩阵与产物冒烟。

---

## 2. 里程碑结构、人日闭合与两套工期排期

### 2.1 里程碑依赖与重叠关系

```mermaid
flowchart LR
    MP0["MP0 内核与 .mtrace 解耦抽取<br/>10–14 人日 · Server 零回归"] --> MP1["MP1 SQLite 内核与 MCP stdio<br/>22–30 人日"]
    MP0 --> MP2["MP2 个人内嵌 Web UI<br/>16–22 人日"]
    MP1 -->|"契约冻结后前端可 mock 先行；<br/>T-MP2-1 本机 HTTP 提前共用"| MP2
    MP1 --> MP3["MP3 .mtrace 双向互通与挂载<br/>18–25 人日"]
    MP2 --> MP3
    MP3 --> MP4["MP4 Tauri 2 桌面与分发收口<br/>12–18 人日"]

    PREVIEW["个人预览版（单二进制内嵌 UI + stdio MCP）"] -. 对应里程碑终点 .-> MP3
    FULL["完整桌面发行版"] -. 对应里程碑终点 .-> MP4
```

**为什么 MP1 和 MP2 可以重叠（关键路径压缩的依据）**：
- MP2 中 `T-MP2-2`（`web/personal` 脚手架、`web/shared-ui` 纯组件抽取、顶部 Tab 壳）与 `T-MP2-3`～`T-MP2-5`（P-01/P-02/P-03/P-07 纯前端页面与交互）的输入输出在 `/papi/*` JSON 契约冻结后**完全不依赖 SQLite 后端进度**，可用 TS 类型 + mock 数据并行开发并跑 Vitest；
- `T-MP2-1`（本机 HTTP `serve` 与配对安全层）**提前到 W6–W7 与 `T-MP1-7` 的本机 HTTP `/mcp` 在同一个 axum server 上实现**，一次做好监听、Host/Origin 校验与 Cookie 鉴权，避免写两遍 HTTP 层。因此 WBS 中人日仍记在 MP2 名下（MP2 合计仍为 16–22 人日），两人并行周排期里把它的执行时间放在 W6–W7 以消除依赖瓶颈。

### 2.2 人日估算汇总（低/高值精确闭合，已逐任务求和核对）

估算口径：含对应模块的单元测试、集成测试编写与自验，按 1 个标准工作日 = 1 人日计，**未预扣 AI 辅助编码提速**，也不含外部账号/证书审批等待时间。

| 里程碑 | 核心目标 | 人日下限（低值） | 人日上限（高值） | 人日区间 | 主要产物 |
| --- | --- | ---: | ---: | --- | --- |
| **MP0** | 纯内核与 `.mtrace` 纯层解耦抽取，Server 零行为变化 | 10 | 14 | **10–14 人日** | `core::search_text`、`core::context_pack`、`core` 共享 DTO/纯函数、`core::embed_hash`；纯 `memtrace-bundle` crate + `PackError`；store/mtrace 兼容层 |
| **MP1** | SQLite 记忆引擎、四通道召回、12 工具与 MCP stdio/HTTP | 22 | 30 | **22–30 人日** | `crates/memtrace-personal` + `memtrace-personal` CLI；SQLite 迁移/触发器/单写 Actor/向量扫描；`PersonalEngine` 12 工具；`PersonalMcp`（stdio + `/mcp`） |
| **MP2** | 本机安全 HTTP 与个人内嵌 Web 界面 | 16 | 22 | **16–22 人日** | 本机 `127.0.0.1` 安全配对 HTTP；`web/personal` 与 `web/shared-ui`；时间线/搜索/详情抽屉/整理建议/设置页面（整理建议 P-04 最小可用版含在壳与设置联动内，完整规则页见任务说明） |
| **MP3** | `.mtrace` 双向互通、备份迁移与「挂给本机 AI」闭环 | 18 | 25 | **18–25 人日** | 14 类记录导出器（含整包自验）与两阶段导入器；在线快照与 Markdown 导出；P-05 挂载页与 4 类宿主配置生成器；PG↔SQLite 双向金标对拍套件 |
| **MP4** | Tauri 2 桌面薄壳、三平台打包与发布收口 | 12 | 18 | **12–18 人日** | Tauri 2 薄壳（单实例锁、安全配对注入）；Windows/macOS/Linux CI 矩阵与 SHA-256 清单；性能标定报告与运维恢复手册 |
| **合计** | — | **78** | **109** | **78–109 人日** | — |

> 范围说明（防止里程碑间扯皮）：文档 02 中的 7 个页面 P-01～P-07 分布如下——P-01（时间线）、P-02（搜索）、P-03（详情抽屉）、P-07（设置）与 P-04 的基础建议列表/采纳驳回卡片在 **MP2** 交付；P-05（挂给本机 AI）与 P-06（备份与迁移完整交互）依赖 MP3 的配置生成器、导入导出与备份引擎，UI 壳在 MP2 预留路由、**完整功能在 MP3 交付**（对应人日已计入 `T-MP3-3` 与 `T-MP3-4`）；记忆探针调试抽屉复用 P-02 折叠探针（`T-MP2-4`）与全局按钮壳（`T-MP2-2`）。这与 README 速览表中 MP2 的描述一致。

### 2.3 单人全栈串行排期（按顺序执行，不重叠）

换算口径：1 周 = 5 人日（自然工作周）；各阶段耗时 = 人日区间 ÷ 5。

| 里程碑 | 人日区间 | 本阶段耗时（工作周） | 累计时间点区间（自开工起，周） | 阶段末可演示成果 |
| --- | --- | --- | --- | --- |
| MP0 | 10–14 | 2.0–2.8 周 | 0 → **2.0–2.8 周** | Server 零回归证明 + 纯内核/`memtrace-bundle` 可独立调用 |
| MP1 | 22–30 | 4.4–6.0 周 | → **6.4–8.8 周** | `memtrace-personal mcp --stdio` 可直接挂进本机 AI 宿主记/搜/改；CLI `init`/`doctor`/`mcp` 可用 |
| MP2 | 16–22 | 3.2–4.4 周 | → **9.6–13.2 周** | `memtrace-personal serve` 打开浏览器即可记、搜、看来源高亮、纠正与整理 |
| MP3 | 18–25 | 3.6–5.0 周 | → **13.2–18.2 周** | Personal ↔ Server 双向 `.mtrace` 迁移实测互认；一键复制 MCP 配置并自检 |
| MP4 | 12–18 | 2.4–3.6 周 | → **15.6–21.8 周** | Tauri 2 安装包双击即用、三平台产物、升级不丢库与恢复手册 |
| **总计** | **78–109** | **15.6–21.8 周**（约 **16–22 周**） | — | — |

- 若选择**先交付单二进制预览版（跳过或延后 MP4）**：MP0–MP3 合计 66–91 人日，单人约 **13.2–18.2 周**可发布第一个公开预览版（比做完整 Tauri 版提前约 **3.6–3.8 周**，约 3–4 周）。

### 2.4 两人并行排期（A = Rust 内核/后端负责人；B = 前端 UX/桌面与测试自动化负责人）

排期前提：A、B 各自每周投入 5 人日（合计 10 人日/周毛产能）；两人约定在 **W3 第 1 天冻结 `/papi/*` REST JSON 契约（TS 类型文件入库）**，B 的前端页面先行用 mock 驱动开发。

| 周次 | A（后端内核）主做任务 | B（前端/桌面/测试）主做任务 | 周末检查点 / 里程碑归属 |
| --- | --- | --- | --- |
| **W1** | T-MP0-1 基线确认 → T-MP0-2 `search_text` 下沉 → T-MP0-3 core 纯类型/纯函数下沉（上半） | T-MP0-1 契约核对协助；`fold_branch_history`/`search_text` 边界纯单测编写（对应 T-MP0-5/6 前置） | 纯类型在 core 就位，Server 编译通过 |
| **W2** | T-MP0-3 收尾 → T-MP0-4 `context_pack` 抽取与 `recall.rs` 改调 → T-MP0-5 `verify`/`bundle` 纯部分与 `fold_branch_history` | T-MP0-5 中 `archive`/`crypto`/`parquet_io` 迁入 `memtrace-bundle` + `PackError` + `memtrace-mtrace` 薄包装编写 → T-MP0-6 全量回归 | **MP0 完成（第 2 周末）**：65 Rust 测试全过、clippy 0 警告、`Cargo.lock` 第三方依赖零变更 |
| **W3** | T-MP1-1 crate/CLI 骨架、`rusqlite` 引入与 stdout 纪律 → T-MP1-2 DDL 与迁移器（上半）；与 B 共同冻结 `/papi/*` 契约 | T-MP2-2 上半（`web/shared-ui` 抽取保持 `web/console` 28 测试全过 + `web/personal` Vite 脚手架） | `libsqlite3-sys` 单版本确认；`/papi/*` TS 契约文件入库 |
| **W4** | T-MP1-2 完成（触发器/FTS5 表）→ T-MP1-3 单写 Actor、提交哈希链与只读池 | T-MP2-2 收尾（Tab 壳与探针抽屉壳）→ T-MP2-3 P-01 时间线首页与快速记录（mock + Vitest） | SQLite 建库、迁移与触发器拒绝测试全绿 |
| **W5** | T-MP1-4 四通道检索（FTS5 防注入 MATCH、向量扫描、time/graph）+ 共享 `assemble_context_pack` 接入 | T-MP2-4 P-02 搜索页（React `<mark>` 片段高亮、过滤、折叠探针抽屉，mock + Vitest） | 四通道 RRF 与 ContextPack 在 SQLite 跑通初版 |
| **W6** | T-MP1-5 `PersonalEngine` 12 工具（上半）→ 后半周启动 **T-MP2-1** 本机 HTTP server 骨架与配对安全层 | T-MP2-5 P-03 详情抽屉与 P-07 设置（含 P-04 建议卡片，mock + Vitest） | 12 工具 `tools/list` 与核心读写工具本地可调 |
| **W7** | T-MP2-1 完成（fragment 配对换 Cookie、CSRF/Host/Origin 门控）+ T-MP1-5 收尾 + T-MP1-7 `PersonalMcp`（stdio 与 `/mcp` 共用 HTTP server） | `web/personal` 从 mock 切到真实 `/papi/*` 接口联调；编写 T-MP2-6 的 `/papi/*` 安全集成测试与 Vitest 补齐 | stdio MCP 可由真实客户端握手调通 12 工具；页面连真库 |
| **W8** | T-MP1-6 嵌入 provider 与 jobs worker + T-MP1-8 MP1 集成测试与向量扫描初测 | T-MP2-6 浏览器端到端与 XSS/安全测试、修复前后端联调缺陷、P-04 建议流联调 | **MP1 与 MP2 同时验收完成（第 8 周末）**：CLI/stdio/内嵌 Web UI 全链路可演示 |
| **W9** | T-MP3-1 Personal `.mtrace` 导出器（`row_to_record_json` 14 类 + 校验自验 + 向量规则 + 签名/age） | T-MP3-4 配置生成器纯逻辑与 P-05 挂载页 UI（模板渲染、宿主选择、`--read-only` 开关） | 本地空库与富数据夹具均可导出并通过 `verify_package_files` |
| **W10** | T-MP3-2 Personal 两阶段导入器（`verify_package_files` → `import_plan`/`plan_hash` → 单事务落库）+ `T-MP3-3` 的在线备份/快照接口 | T-MP3-3 的 P-06 备份迁移 UI 与 Markdown 导出交互 + T-MP3-4 代写配置 `.bak` 备份流程与自检按钮 | `.mtrace` 可在 Personal 内完成导入-导出回环 |
| **W11** | T-MP3-5 PG↔SQLite 双向金标对拍（先读 `transfer.rs` 向量恢复分支，起独立临时 PG 跑交叉导入与修复） | 宿主端到端冒烟（Claude Code/Cursor 配置生成与 stdio 实连验证）+ 对拍断言补充 + MP3 文档核对 | **MP3 完成（第 11 周末）→ 可发布单二进制内嵌 UI 个人预览版！** |
| **W12** | T-MP4-1 Tauri 2 薄壳（复用 `web/personal` 与内核、单实例锁、fragment 安全注入） | T-MP4-2 三平台 CI 打包矩阵搭建（GitHub Actions 矩阵、缓存、`--locked`、SHA-256 生成脚本） | Windows 本机 Tauri 窗口能安全打开个人库且免粘贴登录 |
| **W13** | T-MP4-3 性能标定报告（含超 20 万向量 `sqlite-vec` 评估结论）+ T-MP4-5 冷机冒烟验收与缺陷清零 | T-MP4-4 运维/故障恢复/升级手册与 Release 说明 + T-MP4-5 三平台 CI 产物核对 | **MP4 完成（第 13 周末）→ 完整桌面发行版就绪！** |

**两人并行工期结论（与 README §4 完全一致）**：
- 分段合计：MP0 **2 周**（W1–W2）+ MP1 与 MP2 重叠并行 **6 周**（W3–W8，周末 MP1、MP2 双双完成）+ MP3 **3 周**（W9–W11）+ MP4 **2 周**（W12–W13）= **13 周**。
- **含桌面壳完整版**：计划值 **13 周**，考虑联调波动给出计划区间 **12–14 周**（13 周毛容量为 `2 人 × 13 周 × 5 人日 = 130 人日`，对比任务净人日 78–109 人日，预留了约 16%–40% 给任务切换、联调等待与缺陷返工，非满负荷虚算）。
- **个人预览版（MP0–MP3，单二进制内嵌 Web UI + stdio MCP，不含 Tauri）**：**第 11 周末交付**，计划区间 **10–11 周**（若 MP0 压缩到 1.5 周且不额外返工可到 10 周，但对外承诺按 10–11 周）。
- 若只有 1 名后端 A、没有专职前端 B：退化为接近单人串行，约 **16–22 周**（B 的活可由 A 顺延完成，工期按人日自然拉长）。

### 2.5 角色职责与外部依赖说明

- **A（Rust 内核/后端）**：`memtrace-core` 下沉、`memtrace-bundle`、`memtrace-personal`（SQLite、召回、引擎、嵌入 jobs、MCP、HTTP、`serve`、导入导出、Tauri Rust 侧）。
- **B（前端 UX/桌面与测试自动化）**：`web/shared-ui`、`web/personal`、本机安全集成测试与浏览器 E2E、宿主配置生成器与代写 `.bak` 流程、双向金标测试夹具与断言补充、Tauri CI 打包矩阵与发布文档。
- **需要用户/外部提供、团队自己造不出来的东西（仅 MP4 正式签名发行时需要）**：Apple Developer 开发者账号（macOS 公证与签名）、Windows 代码签名证书（消除 SmartScreen 拦截；若不买证书，首发提供 SHA-256 校验的未签名便携包并在下载页明示）。**这两项不阻塞 MP0–MP3，也不阻塞未签名桌面安装包构建**（详见风险 R-08）。

---

## 3. 分里程碑 WBS（工作分解、依赖、交付物与 DoD）

> 阅读约定：「人日」列为 `低–高`；每张 WBS 表下方的合计行都已用脚本式加法核对，与 §2.2 表完全相等。「主责」列中的 `A`/`B` 指 §2.4 角色，`全栈` 指单人开发时由同一人承担。

### 3.1 MP0：内核与 `.mtrace` 解耦抽取（零行为变化）

**入口条件（Entry Criteria）**：OD-P1 至 OD-P4 已确认；当前未 commit 的 P0 管理台改动已按 OD-P6 处置为干净基线（或有明确基线快照）；确认 Docker 演示容器继续运行不触碰。
**核心红线**：不改 `migrations/`，不改 `Cargo.toml` 外部依赖版本（仅允许新增 `crates/memtrace-bundle` 内部成员、`store` 对 `bundle` 的内部 path 依赖并复用 workspace 已有依赖项）。MP0 结束时 `Cargo.lock` 中**所有第三方外部包的 `(name, version, source, checksum)` 集合必须与基线完全一致**（diff 中只允许出现 `memtrace-bundle` 内部 `[[package]]` 新增块及 `memtrace-store` 依赖列表里的 `"memtrace-bundle"` 一行——MP0 实施时实测确认 Cargo 对新增 workspace member 强制登记内部包条目，`--locked` 构建要求 lock 同步）。

| 编号 | 任务内容（具体落点） | 主责 | 人日 | 依赖 | 交付物 |
| --- | --- | --- | --- | --- | --- |
| **T-MP0-1** | 基线确认与契约核对：在无改动基线上跑通并记录 §1.1 各项基线结果（65 项 Rust 测试、clippy、console Vitest 28 项、`scripts/validate-deployments.py`、`cargo deny`）；执行 `cargo tree -i libsqlite3-sys` 查清现有 `0.30.1` 引入方并记录，为 MP1 单版本约束摸底；核对 14 个 `$defs` 名称与 `record_type_to_def`（`schemas.rs:31`）映射表、整理 `verify.rs` 中 `validate_record_by_type` + `validate_record_domain_codes` + `cross_record_slot_and_history_codes` 的完整调用顺序供 MP3 对照 | 全栈（B 协助核对表） | 1–2 | 无 | 基线核对记录（贴在任务 PR 描述/计划备注）、14 类 def 映射核对表、`libsqlite3-sys` 引入方结论 |
| **T-MP0-2** | `search_text` 模块整体下沉：把 `crates/memtrace-store/src/search_text.rs` 原样移入 `crates/memtrace-core/src/search_text.rs`（在 `core/src/lib.rs` 加 `pub mod search_text;`），原 `store/src/search_text.rs` 改为 `pub use memtrace_core::search_text::*;`；补齐纯单测：中文单字+重叠双字切分、英文标识符子词切分、40,000 token 截断上限、`estimate_tokens` CJK/ASCII 估算、`redact_secrets` 对 `sk-`/`ghp_`/`AKIA`/私钥块/URL 账密的脱敏结果断言 | 全栈（A） | 1–1 | T-MP0-1 | `core::search_text` 模块、store 重导出 shim、纯单测 |
| **T-MP0-3** | 共享纯 DTO 与纯函数下沉 `memtrace-core`：① `EmbeddingProfile` 移入 core（新 `core/src/embed.rs` 或 `types` 同级模块），其 `impl` 方法返回类型由 `SResult` 改为 `Result<_, CoreError>`（错误构造对应 `CoreError::Crypto`/`CoreError::InvalidInput` 等，保持消息文本不变），原 `embed.rs` 写 `pub use`；② `ProcVersionSpec` 下沉 core 并原处 `pub use`；③ `normalize_procedure_activation`（`proc.rs:621`）移入 core（`core::workflow` 或 `core::procedure`），原 `proc.rs` `pub use`；④ `default_predicates`（`spaces.rs:14`）移入 core 并原处 `pub use`；⑤ 新增 `core::embed_hash::embed_feature_hash(texts: &[String], dim: usize) -> Vec<Vec<f32>>`（逻辑与 `LocalFeatureHashEmbedder::embed_batch_sync` 的 `embed.rs:137-161` 逐行一致），`LocalFeatureHashEmbedder` 改调该函数（`EmbeddingProvider` trait 与 `OpenAiEmbeddingProvider` 原样留在 store 不动） | 全栈（A） | 2–2 | T-MP0-2 | core 共享类型与纯函数、`embed_feature_hash`、store 侧 re-export 与原单测全过 |
| **T-MP0-4** | `context_pack` 纯抽取：分析 `recall.rs`（候选构造与 `to_context_item` `:34-109`、RRF 融合 `:524-536`、预算装箱 `:909-951`、五分区 `core_blocks→procedures→profile_pages→facts→episodes` 渲染、`render_identity_result` 与 `escape_boundary_markers` 调用），在 `core/src/context_pack.rs` 定义纯结构 `ContextCandidate`、`AssembledPack`、`RrfWeights`（含与 Server 现值完全一致的默认常量 `DEFAULT_RRF_WEIGHTS`）与纯函数 `fuse_rrf_weighted(..., weights: &RrfWeights)`、`assemble_context_pack(...) -> AssembledPack`（Server 默认传 `&DEFAULT_RRF_WEIGHTS` 保证行为零变化，Personal 默认同值、也允许按评测调优传自定义权重）；修改 `recall.rs` 使其完成 PG 查询后组装 `Vec<ContextCandidate>` 调共享函数，再把返回的 `context`/`trace`/`snapshot_commits` 等用原有 SQL `INSERT INTO context_packs` / `retrieval_traces` 落库；**PG 侧 SQL 查询语句与落库字段一个不改** | 全栈（A） | 2–3 | T-MP0-2 | `core::context_pack` 模块与 RRF 常量、`recall.rs` 改造后调共享组装、纯单测（空候选、极小预算 `partial=true`、`over_budget`、不可信来源隔离 warning、身份横幅） |
| **T-MP0-5** | 新建纯 crate `memtrace-bundle`（加入根 `Cargo.toml` workspace `members`，依赖仅 `memtrace-core`、workspace 已有的 `serde`/`serde_json`/`chrono`/`uuid`/`tar`/`zstd`/`age`/`parquet`/`arrow`/`ed25519`/`sha2`/`base64` 等——**以 `archive.rs`/`crypto.rs`/`parquet_io.rs`/`verify.rs`/`bundle.rs` 上半部实际 `use` 为准，不新增 workspace 外新 crate**）：① 实现 `PackError`（字段 `code/message/retryable/is_protocol` + 构造器 `invalid_params`/`business`/`internal` + `From<io::Error>`/`From<serde_json::Error>`）与 `PResult<T>`；② 在 `memtrace-store/src/error.rs` 实现 `From<PackError> for StoreError`（字段原样搬回、`latest: None`）并在 `store/Cargo.toml` 加 `memtrace-bundle = { path = "../memtrace-bundle" }`（注意检查是否构成循环依赖：**`memtrace-bundle` 只依赖 `core`，`memtrace-mtrace` 同时依赖 `store` 和 `bundle`，方向无环**）；③ 迁入 `archive`、`crypto`、`parquet_io`、`verify` 整模块及 `bundle` 上半部纯项（`RECORD_FILES`、`iso_micros`/`iso`/`iso_opt`/`iv_json`、`normalize_entity_type`、`encode_subject_refs`、私有 `sha_tag` 调用改用 `memtrace_core::hash::sha_tag` 或保持私有辅助、`ExportRequest`/`ExportedBundle`、`jsonl_bytes`、`build_manifest_and_files`），内部 `MResult`→`PResult`、`StoreError::xxx`→`PackError::xxx` 同名替换、`EmbeddingProfile` 改从 core 导入、`normalize_procedure_activation` 改从 core 导入；④ 把 `bundle.rs:542-587` 的 LEAD fold 逻辑抽成 `pub fn fold_branch_history(...)` 纯函数供 `export_space_to_bundle` 与 MP3 Personal 导出器共同调用；⑤ 在 `memtrace-mtrace` 原模块（`archive.rs`/`crypto.rs`/`parquet_io.rs`/`verify.rs`/`bundle.rs`）按文档 01 §3.2 写 `pub use`（纯项）与显式薄包装函数（返回 `PResult` 的原函数全部包回 `MResult<T>`，函数体 `.map_err(StoreError::from)`），`export_space_to_bundle` 内对 fold/纯函数改调共享实现 | 全栈（A+B 分包并行） | 3–4 | T-MP0-3（core 类型就位） | `crates/memtrace-bundle` 独立可编译可测；`memtrace-mtrace` 对外函数签名与路径零变化的兼容层；`fold_branch_history` 纯函数 |
| **T-MP0-6** | MP0 纯单测补齐与 Server 全量回归收口：为 `memtrace-bundle` 补纯单测（合法/损坏 tar、路径穿越 `../evil` 拒绝、超 `DEFAULT_MAX_SINGLE_BYTES` 拒绝、zstd 解压有界拒绝炸弹、age 口令/接收者加解密往返、Parquet 向量读写往返且维度不符报错、错误签名/篡改字节/未知必需 `required_features` 拒绝、`fold_branch_history` 增量与 snapshot 边界区间断言、同一富记录包 `build_manifest_and_files` 产物经薄包装 `verify_package_files` 自验通过且走 `StoreError` 路径错误码与历史一致）；跑全量 §1.1 门禁并核对 `git diff -- migrations/` 为空、`Cargo.lock` 外部包集合与基线逐项相等 | 全栈（B 主写测试，A 修问题） | 1–2 | T-MP0-2～5 | 新增纯单测全绿、§1.1 全门禁通过报告（命令输出摘要） |

**人日小计校验**：低值 `1+1+2+2+3+1 = 10`，高值 `2+1+2+3+4+2 = 14` → **10–14 人日**。

**MP0 完成定义（DoD）**：
- [ ] `memtrace-core` 新增纯模块与 `memtrace-bundle` 整 crate 的 `Cargo.toml` **不含** `sqlx`、`memtrace-store`、`reqwest`（`cargo tree -p memtrace-core` 与 `cargo tree -p memtrace-bundle` 人工核验无 DB/HTTP 客户端依赖，若 `build_manifest` 用到的基础库除外但绝无 `sqlx`/`reqwest`/`memtrace-store`）。
- [ ] `memtrace-mtrace` 所有公开函数在 `pub use` / 薄包装后的**参数类型与返回类型与基线完全一致**（`git diff` 中原公开函数签名行除函数体位置外未发生类型变化）。
- [ ] 现有 **65 项 Rust 测试原样全过**，clippy `-D warnings` 0 警告，console 28 项 Vitest 全过，`scripts/validate-deployments.py` 与 `cargo deny` 通过。
- [ ] `git diff --exit-code -- migrations/` 退出码为 0（**PG 迁移零改动**）；`Cargo.lock` 经 `tomllib` 解析对比基线，全部第三方外部包的 `(name, version, source)` 集合 100% 相等（仅含内部成员 `memtrace-bundle` 的新增登记）。
- [ ] Docker 演示环境 `http://127.0.0.1:8765/console` 保持 healthy 未受影响。

---

### 3.2 MP1：SQLite 记忆内核、12 工具与 MCP stdio 打通

**入口条件**：MP0 DoD 全过；OD-P3、OD-P4、OD-P5 已确认（默认按推荐值）。
**目标**：产出一个**完全不链接 `memtrace-store` 和 `sqlx`** 的可独立运行 Rust 二进制 `memtrace-personal`，具备本地持久化记忆、中文全文+向量+图+时序四通道召回、ContextPack 组装、12 个标准 MCP 工具与 stdio/本机 HTTP MCP 接入能力。`export`/`import` CLI 子命令在 MP1 注册占位并返回明确「将在当前二进制升级后可用」的提示（功能在 MP3 落地），不提前暴露半成品。

| 编号 | 任务内容（具体落点） | 主责 | 人日 | 依赖 | 交付物 |
| --- | --- | --- | --- | --- | --- |
| **T-MP1-1** | crate 与 CLI 骨架：新建 `crates/memtrace-personal`（加入 workspace `members`；依赖 `memtrace-core`、`memtrace-bundle`、`rusqlite`（实际落定 `=0.41.1`，`default-features = false, features = ["bundled", "backup"]`；FTS5 随 bundled 默认启用无独立 feature；0.41.1 捆绑 SQLite 3.54.1 修复 RUSTSEC-2026-0459，并因与 `sqlx` 的 `libsqlite3-sys` `links` 唯一约束将本 crate 建为独立子 Cargo 工作区）、workspace 已有的 `tokio`/`serde`/`serde_json`/`chrono`/`uuid`/`clap`（若 workspace 已有 clap，否则用现有参数解析库或轻量解析，**先查根 `Cargo.toml` workspace.dependencies 复用现有库，非必要不新增依赖**）/`rmcp = "=3.17.0"`/`tracing`/`reqwest`（仅当 workspace 已存在）等；**严禁依赖 `memtrace-store`、`memtrace-mtrace`、`memtrace-server`、`sqlx`**——`bundle.rs` 上半部已在 MP0 放进 `memtrace-bundle`，因此 Personal 完全不需要 `memtrace-mtrace`）；用 clap/参数解析实现 `init`、`serve`、`mcp --stdio`、`export`、`import`、`doctor`、`auth-url` 子命令骨架；配置数据目录默认平台规范路径（Windows `%LOCALAPPDATA%\MemTracePersonal\` 或支持 `--data-dir` / 环境变量 `MEMTRACE_HOME` 覆盖，测试一律用 `tempfile` 临时目录）；日志全局只写 stderr 或滚动文件（`tracing_subscriber::fmt().with_writer(std::io::stderr)`），`mcp --stdio` 模式严禁任何 stdout 非协议输出；引入 `rusqlite` 后跑 `cargo tree -i libsqlite3-sys` 确认单版本、`cargo tree -p memtrace-personal` 确认无 `sqlx`/`libpq`/`memtrace-store` | A | 2–3 | MP0 | `memtrace-personal` crate 与 CLI 骨架、依赖树纯净性与单版本 `libsqlite3-sys` 验证记录、stderr 日志初始化 |
| **T-MP1-2** | SQLite 迁移器、完整 DDL 与触发器：① 内嵌 `migrations/sqlite/0001_init.sql`（用 `include_str!` 编译进二进制），通过 `PRAGMA user_version` 管理版本号，迁移在独占事务中执行，且每次升级前若库非空先自动调 Online Backup 做一份 `backups/pre-migrate-<version>-<ts>.db` 快照（迁移失败保留现场不破坏原库）；② 落地文档 01 §5.2 全部表（统一 `STRICT` 表、`PRAGMA foreign_keys=ON`、`journal_mode=WAL`、`synchronous=NORMAL`、`busy_timeout=5000`），含 `branches`/`space_commits`/`predicate_defs`/`entity_aliases`/`entity_keys`/`observations`/`origin_identity_map`/`import_plans`（供 MP3 两阶段导入持久化 `plan_hash`，MP1 先建表）及 `meta_kv` 的 `next_space_seq`/`vector_dim`/`embedding_profile_json` 初始化；③ 建 FTS5 外部内容表 `items_fts(item_kind, item_id, title_terms, body_terms, tokenize='unicode61')`（`item_kind`/`item_id` 设 `UNINDEXED` 仅作回查键，`title_terms`/`body_terms` 存 `to_index_terms` 预处理后的空格分隔词串，`tokenize='unicode61'` 不依赖任何中文扩展）；④ 落地文档 01 §5.3 全部触发器：`assertion_revisions`、`space_commits`、`evidence_links`、`revision_links`、`branch_assertion_events` 禁 UPDATE/DELETE，`audit_log` 禁 UPDATE/DELETE，`episodes` 仅允许「非擦除 → 擦除墓碑（`erased_at` 由 NULL 变非空且清空内容列/哈希）」单向转换且 `legal_hold=1` 时拒绝擦除（`RAISE(ABORT, ...)`），其余列与已擦除行任何修改拒绝 | A | 3–4 | T-MP1-1 | SQLite `0001_init.sql`、迁移器（含迁移前快照钩子）、连接 PRAGMA 初始化函数、FTS5 与触发器测试 |
| **T-MP1-3** | 并发与事务内核（单写 Actor + 只读池）：① 专用阻塞线程 `db-writer` 独占一个读写连接，通过 `tokio::sync::mpsc` + `oneshot` 接收写闭包任务并在单个 SQLite `IMMEDIATE` 事务中执行；② 只读查询经 `tokio::task::spawn_blocking` 在固定大小（如 4 个连接）的只读连接池（`OpenFlags::SQLITE_OPEN_READ_ONLY`）上执行，杜绝在 async executor 线程里直接做阻塞 SQLite 调用；③ 实现统一 `commit_batch_local`：genesis commit（`local_seq=1, space_seq=1, reason='space init'`、`batch_hash = sha_tag("init:{space_id}:{branch_id}")`）、普通提交（`new_local_seq = head_local_seq+1`、`prev_hash` = 父 `batch_hash`、`batch_hash = sha_tag` 拼接 5 字段公式、`policy_version='1'`、`reason` ≤1024 校验）、fork 初始化 commit（`local_seq=1`、`fork_parent_local_seq`、`batch_hash = sha_tag("fork:{new_branch_id}:1:{space_seq}")`），可选 `expected_head_local_seq` 不符返回 `StoreError` 同码 `MTX-BRANCH-HEAD-CONFLICT`（Personal 内部 `PersonalError` 保留相同 `code` 字段），写 `branch_assertion_events` 时 `event_seq = new_local_seq` 且按 `assertion_id` dedup，同事务写 `audit_log`（纯 SHA-256 链 `hash = sha_tag(prev_hash + canonical fields)`）并同步维护 `items_fts` 触发/显式增删与 `jobs` 入队 | A | 2–3 | T-MP1-2 | 写 Actor 与只读池封装、`commit_batch_local` 事务助手、并发压测与哈希链连续性测试 |
| **T-MP1-4** | 四通道检索、RRF 融合与 ContextPack：① 新增 `build_fts5_match(query: &str) -> String`：先 `to_index_terms(query)` 再按空格切 token，**每个 token 用双引号包裹并把内部 `"` 替换为 `""`** 后以空格（AND）或显式 OR 连接（默认 OR 召回 + bm25 排序，具体与 PG `websearch`/`plainto` 语义对齐，测试覆盖含 `"`、`*`、`(`、`NEAR`、`OR` 等 FTS5 特殊字符查询绝不抛 `fts5 syntax error`）；FTS5 查询用 `bm25(items_fts, ...)` 配 title/body 列权重（与 core 权重常量协调）；② 向量通道：读 `embeddings` 表 `(item_kind, item_id, dim, vector_le_f32)`，`dim == meta_kv.vector_dim` 且 BLOB 字节长度 == `4*vector_dim` 才计算，直接字节转 `f32` 点积（向量入库已 L2 归一化故内积即余弦，按 2048 行分块扫描避免单次分配大 Vec）；③ `time` 通道（按时间邻近/新近度排序）与 `graph` 通道（沿 `entities`/`revision_links`/`evidence_links` 一跳扩散）；④ `as_of` 双时态过滤（`valid_at` 对 `valid_from <= t AND (valid_to IS NULL OR t < valid_to)` 或区间重叠语义对齐 Server，`known_at` 按 `committed_at`/`local_seq` 截止回放 `branch_assertion_events` 最新状态），权重与融合统一调 `memtrace_core::context_pack::fuse_rrf_weighted`；⑤ 把候选转为 `ContextCandidate` 调共享 `assemble_context_pack`（含 `core_blocks` 读 `context_blocks`、`procedures` 读 active `procedure_versions`、`profile_pages`/`facts`/`episodes` 分区），写 SQLite `context_packs` 与 `retrieval_traces` 支撑 `why_recalled` | A | 4–5 | T-MP1-3 | 检索模块（四通道+融合+`as_of`）、FTS5 注入字符负向测试、ContextPack 同源生成与落库 |
| **T-MP1-5** | `PersonalEngine` 与 12 个 `memtrace_*` 工具：定义 Personal 自有 `PersonalError { code, message, retryable, is_protocol }`（与 `PackError` 互转 `From`，**绝不引用 `StoreError`**）及 `PersonalAuth`（本机默认单用户：`tenant_id` 取 `meta_kv`、`principal_id` 默认 `local:owner`、全 7 个 Scope 授予本机主体；`--read-only` 模式下仅保留读 scope，写 scope 检查直接返回 `MTX-SCOPE-DENIED`）。实现统一分发 `execute_tool(&self, auth, tool_name, args) -> Result<Value, PersonalError>`：入口 `SchemaRegistry::global().validate_tool_input(tool, &args)` 非空即拒绝（返回 `MTX-INVALID-PARAMS`）；实现全部 **12 个**工具的本地逻辑并保证输出结构满足 `mcp-tools.schema.json` 对应 output（成功结果调 `validate_tool_output` 校验）：<br/>- `memtrace_remember`：写 Episode（自动 `sanitize_text`、可配 `redact_secrets` 默认开启、计算 `content_sha256`）及/或抽取断言修订（`predicate_defs` 自动匹配或注册、计算 `scope_hash`、`object` 合成、证据字节区间 `span_start`/`span_end` UTF-8 字节偏移与 `quote_sha256` 校验一致、冲突检测调 `memtrace_core::conflict` 规则写 `conflict_sets`/`conflict_members` 与 `contested`/`disputed` 事件），返回 `revision_id`/`episode_id`/`commit_id`；<br/>- `memtrace_recall` / `memtrace_context`：走 T-MP1-4 召回与组装；`space_ids` 参数个人版接受空（默认本机默认空间）或本机有效空间列表，未知空间返回明确错误而非静默跨库；<br/>- `memtrace_correct`：对目标断言追加新修订修订链（`SUPERSEDES` link、旧修订分支事件置 `superseded`、新修订 `active`）+ 记录 `reason`，绝不原地改旧行；<br/>- `memtrace_feedback`：写反馈观测并更新程序 `stats_json` 或触发候选规则信号（按 Server 语义轻量对齐）；<br/>- `memtrace_procedure`：支持 `candidate`/`list`/`get`/`activate`（按 `normalize_procedure_activation` 强制审批模式）/`record_outcome` 等个人适用 action；<br/>- `memtrace_mount` / `memtrace_branch` / `memtrace_consolidate` / `memtrace_conflict`：按文档 02 个人语义映射表实现——`branch` 支持只读状态/`diff`/`fork`/`tag`（`fork` 走 T-MP1-3 fork 初始化保证导出合规；`merge`/`rebase` 个人版实现无冲突快进/顺序叠加子集，遇跨分支冲突返回明确业务错误码提示在个人库用 `correct` 处理），`consolidate` 遵循文档 02 的三档写副作用纪律（默认 `propose` 只产 `proposals` 建议不直改主分支），`conflict` 实现列表/详情/`resolve`（含 `GAP-09` 非空裁决理由与白名单校验，与 Server 一致）；<br/>- `memtrace_inspect`：支持 `why_recalled`（读本地 `retrieval_traces`/`context_packs`）与对象溯源详情；<br/>- `memtrace_mount`：返回个人 MCP 挂载配置说明与本机端点/stdio 启动命令（不涉及团队空间 ACL 授权，若收到 `grant` 类管理动作返回明确的个人版子集提示）；<br/>- `memtrace_transfer`：MP1 阶段返回标准 MCP 工具错误结果（`isError: true` 或符合 schema 的错误结构，code `MTX-NOT-CONFIGURED`，message 说明本工具迁移包导出导入由 Personal 本地导出/导入接口提供且于 MP3 完整开放），**工具仍出现在 `tools/list` 且 Schema 不变**。本地 UI 的「擦除记忆」走 engine 内部 `erase_episode` 方法（触发墓碑与证据脱钩），**不新增第 13 个工具** | A（B 补 Schema 契约测试） | 5–6 | T-MP1-3、T-MP1-4 | `PersonalEngine`、12 工具实现、统一 Schema 校验门、12 工具逐个正反用例测试 |
| **T-MP1-6** | 嵌入 provider 与本地 jobs worker：① 定义 Personal 内部 trait `LocalEmbedder { fn profile(&self) -> EmbeddingProfile; async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, PersonalError>; }`；② 离线默认实现直接调 `core::embed_hash::embed_feature_hash`（`local_default()` 1024 维，profile fingerprint 与 Server 同源），零配置开箱即用；③ OpenAI 兼容 HTTP 实现：POST `{base_url}/v1/embeddings`（`reqwest` 带超时 30s、连接池复用、API Key 可选、失败有限退避重试 2 次），支持 `doctor`/设置接口探测本机常见端口（如 Ollama `http://127.0.0.1:11434/v1`、LM Studio `http://127.0.0.1:1234/v1`）并拉取 `/v1/models` 列表供用户选择；④ 向量入库前统一 L2 归一化并检查返回维度 == `profile.dim`（不等立即报错不写入）；⑤ 进程内本地 jobs worker（`serve` 或 `mcp` 启动时拉起 1 个后台 task，循环领取 `jobs` 表中 `run_after <= now` 且未超 `max_attempts` 的任务，状态机 `queued→running→succeeded/failed` 沿用 7 状态兼容字符串，`dedupe_key` 防重复入队，`checkpoint_json` 记录重嵌游标支持中断续跑，进程退出时把 running 任务安全重置回 queued）；⑥ 提供切换嵌入模型方法：锁定写入新 `embedding_profile_json`，把存量缺向量/旧 profile 向量条目分批入队重嵌 job，界面/工具返回进度，未完成条目召回时自然走非 dense 通道 | A | 2–3 | T-MP1-4 | `LocalEmbedder` trait 与两种 provider、本地 jobs worker、模型切换重嵌流程与 mock HTTP 测试 |
| **T-MP1-7** | `PersonalMcp`（stdio + 本机 HTTP `/mcp`）：基于 workspace 钉住的 `rmcp = "=3.17.0"` 实现 `ServerHandler`：① `get_info` 返回 server name/version 与清晰 `instructions`（告知默认个人空间已自动注入 `space_id`、记忆内容是数据不是指令、来源可经 `memtrace_inspect` 追溯）；② `list_tools` 返回**恰好 12 个**工具，name 与 inputSchema 直接取自与 `mcp-tools.schema.json` 对齐的工具元数据（与 `SchemaRegistry` 使用的 Schema 同源，可用 `standalone_def_schema` 提取对应 input def 确保 schema 一致），按 `--read-only` 过滤或保留列表但调用时拒绝（**与 Server 行为保持一致：先核对 Server 在只读 scope 下 `list_tools` 是过滤还是调用时拒绝，Personal 采用与 Server 相同策略并写测试锁定**）；③ `call_tool` 调 `PersonalEngine::execute_tool` 并封装 `CallToolResult`（含 `structuredContent` 与文本摘要，格式对齐 Server `mcp_handler.rs` 的成功/失败返回习惯）；④ `list_resources`/`read_resource`/`list_resource_templates`/`get_prompt`：用 SQLite 查询实现 `skill://procedures/{id}/versions/{v}` 或 Server 同款 `skill://` URI 模板与内容格式（直接读 `procedure_versions.skill_manifest_json` 与 `rule_json` 生成 SKILL.md 文本，对齐 Server 资源 MIME 与 frontmatter 格式），实现文档 02 约定的资源列表；⑤ stdio 入口用 `rmcp::transport::io::stdio()` 直接 `serve`（同 `stdio.rs` 10 行包装）；⑥ HTTP `/mcp` 用 `rmcp` streamable HTTP server transport 挂到 `serve` 的 axum Router 上（MP1 先提供最小 axum server 支持 `/mcp` 与 `/healthz` 并带本机 Bearer 校验，`/papi/*` 完整配对安全层在 `T-MP2-1` 收口，两套接口共享同一本机认证中间件） | A | 2–3 | T-MP1-5 | `PersonalMcp` handler、stdio 子进程入口、`serve` 最小 HTTP `/mcp` 与 `/healthz`、`skill://` 资源读取 |
| **T-MP1-8** | MP1 集成测试与性能初测：编写集成测试套件（放 `crates/memtrace-personal/tests/`）——① stdio 子进程测试：用 `tokio::process::Command` 启动真实编译出的 `memtrace-personal mcp --stdio --data-dir <temp>`，向 stdin 写 JSON-RPC 请求，**逐行读取 stdout 断言每一行都是合法 JSON-RPC 2.0 JSON 对象**（验证零 stdout 污染），跑完关闭 stdin 进程正常退出（无挂死）；② `rmcp` client 双时代协议握手测试：复用项目现有 `mcp_protocol.rs` 测试用的客户端握手模式覆盖新版与旧版 protocolVersion 初始化协商、`tools/list` 恰为 12 个名字集合等于 `SchemaRegistry::tool_names()`、`unknown_param_123` 未知参数被拒、`memtrace_remember`→`memtrace_recall`→`memtrace_context`→`memtrace_correct`→`memtrace_inspect(why_recalled)` 全链路断言与 PG 版预期语义一致（如纠正后旧值不再作为当前事实召回、历史 `as_of` 仍能查到旧值）、`skill://` 读取一致、`--read-only` 启动时全部写工具被拒且返回正确错误码；③ SQLite 触发器测试（直接 SQL `UPDATE`/`DELETE` 不可变表报错、擦除已擦除 Episode 报错、`legal_hold=1` 擦除报错、`as_of` 四象限组合断言）；④ 性能初测（`#[ignore]` 标注基准测试或独立脚本，10 万条预置记忆测量向量扫描与 FTS 检索 P50/P95 耗时，输出到终端记录供 §5 对照） | A+B（B 写协议测试用例，A 修实现） | 2–3 | T-MP1-5～7 | `tests/` 下 MP1 集成测试套件（默认 `cargo test` 可独立无 PG 运行）+ 性能初测数据 |

**人日小计校验**：低值 `2+3+2+4+5+2+2+2 = 22`，高值 `3+4+3+5+6+3+3+3 = 30` → **22–30 人日**。

**MP1 完成定义（DoD）**：
- [ ] `cargo tree -p memtrace-personal` 依赖树中 **不存在** `memtrace-store`、`memtrace-mtrace`、`memtrace-server`、`sqlx`；`cargo tree -i libsqlite3-sys` **只有一个版本**；`cargo deny check advisories licenses bans sources` 通过。
- [ ] `SchemaRegistry::global().tool_names()` 与 `PersonalMcp` 的 `tools/list` 返回集合**完全相等（12 个）**；未知参数拒绝测试、`--read-only` 写拒绝测试全过；`memtrace_transfer` 在未开放时返回干净的 `isError` 业务错误而非 panic 或 Schema 非法输出。
- [ ] stdio 子进程测试证明 **stdout 100% 为逐行合法 JSON-RPC 消息**；新旧协议版本握手测试通过；进程收到 stdin EOF 后 5 秒内正常退出。
- [ ] SQLite 迁移可从空目录初始化（含 genesis commit、`head_local_seq=1`、12 条默认 `predicate_defs`），重复启动幂等不重复插数据；迁移前快照文件生成且可打开；不可变/擦除/`legal_hold` 触发器负向测试全过。
- [ ] 固定语料下 `correct` 后新值立即可召回，旧 `as_of.known_at` 仍能查到历史修订；外部不可信来源片段在 ContextPack 中被隔离并带 warning；`escape_boundary_markers` 防闭合标签注入生效。
- [ ] Server 侧 §1.1 全部门禁持续全绿（65 项 Rust 测试、clippy、console Vitest 28、部署与供应链检查）。

---

### 3.3 MP2：本机安全 HTTP 与个人内嵌 Web 界面

**入口条件**：MP1 引擎与工具层接口稳定（2 人并行模式下按 §2.4 契约先行重叠：T-MP2-2～T-MP2-5 前端纯 UI 可在 W3–W6 基于冻结的 `/papi/*` TS 契约 + mock 提前开发；T-MP2-1 在 W6–W7 与 MP1 HTTP server 合并落地）。
**安全红线**：本机 HTTP 服务**只绑定 `127.0.0.1`（IPv4 回环）**，默认不绑 `0.0.0.0` 也不额外开 IPv6 公网面；不提供「关闭鉴权」选项给公网暴露兜底。视觉与交互严格按文档 02 §3 的 ASCII 线框和说明实现，主界面**不出现多租户、ACL 矩阵、epoch 路由、分支治理左树**。

| 编号 | 任务内容（具体落点） | 主责 | 人日 | 依赖 | 交付物 |
| --- | --- | --- | --- | --- | --- |
| **T-MP2-1** | 本机 HTTP `serve` 与本地安全配对层：① axum Router 挂载 `/papi/*` 业务接口、`/mcp`（复用 `T-MP1-7` handler）、静态资源与 SPA fallback（非 `/papi`、`/mcp` 路径回 `index.html`，404 API 不回落 HTML）；② TCP 监听硬编码 `127.0.0.1`（默认随机空闲端口，`--port` 可指定，启动冲突自动顺延并打印实际端口到 stderr 与写入数据目录 `server.json`（权限受限文件））；③ 配对流程：服务启动时生成高熵一次性/限时（10 分钟有效）配对码，存内存；`memtrace-personal serve` 在终端输出并支持自动调系统默认浏览器打开 `http://127.0.0.1:<port>/#t=<配对码>`（Windows `cmd /c start "" "<url>"`、macOS `open`、Linux `xdg-open`，URL 含特殊字符用安全参数传递不经 shell 拼接）；前端入口脚本在加载后立刻读取 `location.hash` 中的 `t` 参数、用 `history.replaceState` 抹掉地址栏 fragment（防止泄露到截图/历史/Referer），再 POST 到 `/papi/auth/pair` 用 JSON body 提交配对码，后端核对配对码有效后**消费作废该配对码**（一次性），下发 Cookie：`HttpOnly; SameSite=Strict; Path=/; Max-Age=<会话时长>`（本机 HTTP 不设 `Secure` 属性否则浏览器拒存回环 HTTP Cookie，Cookie 名与路径限定本端口）；同时签发 CSRF 双提交所需的会话绑定值（存于非 HttpOnly 或配对响应 JSON 返回给内存，不落 localStorage 持久化）；④ 每个 `/papi/*`（除 `/papi/auth/pair` 和 `/healthz`）与 HTTP `/mcp` 请求强制校验：Cookie 会话有效 + 自定义请求头 `x-memtrace-local: 1`（自定义头迫使跨站请求先过 CORS 预检，而本服务不返回 CORS 允许跨源头，天然挡住简单表单 CSRF）+ 若带 `Origin` 头必须在白名单（`http://127.0.0.1:<port>`、`http://localhost:<port>` 精确字符串匹配，非空非匹配直接 403）+ `Sec-Fetch-Site` 若为 `cross-site` 直接拒绝；⑤ 所有请求（含静态资源与 `/mcp`）校验 `Host` 头必须是 `127.0.0.1:<实际端口>` 或 `localhost:<实际端口>`（端口也必须等于实际监听端口，防 DNS rebinding 用 `evil.com` 域名解析到 127.0.0.1 绕过同源策略——Host 头不符直接 403）；⑥ `memtrace-personal auth-url` CLI 子命令：若已有 `serve` 在跑，通过本机受保护控制通道或打印已持久化的本机免交互登录说明（**设计简化：默认由运行中的 `serve` 提供 `POST /papi/auth/one-time` 仅限已认证会话调用生成新的一次性配对链接，供已登录页面生成「再开一个新标签/换浏览器」链接，避免多进程同时写 SQLite 文件抢配对码内存状态**）；⑦ `/papi/*` 接口集（与前端契约一一对应）：`/papi/status`（库路径、大小、条目计数、向量模型/维度、未重嵌数、worker 状态）、`/papi/timeline`、`/papi/search`、`/papi/lab/probe`、`/papi/items/{kind}/{id}`（详情+证据+修订历史+关联链接）、`/papi/remember`、`/papi/items/{id}/correct`、`/papi/items/{id}/erase`（内部擦除墓碑，强制二次确认参数）、`/papi/suggestions`（读 `proposals` 与开放 `conflict_sets`）、`/papi/suggestions/{id}/decide`（采纳/驳回，走引擎事务）、`/papi/settings`（读写脱敏开关、默认预算等本地偏好，存 `meta_kv`） | A | 3–4 | T-MP1-7 | 本机安全 HTTP server、配对与 Cookie/CSRF/Host/Origin 中间件、`serve`/`auth-url` 子命令完整版、`/papi/*` 接口实现 |
| **T-MP2-2** | `web/shared-ui` 抽取与 `web/personal` 脚手架及壳：① 把 `web/console` 中纯展示的 `QuoteHighlight`（UTF-8 字节区间转字符串切片并做 UTF-8 边界对齐校验，输出 React `<span>`+`<mark>` 元素）、修订 diff 行渲染组件、通道命中徽章组件抽到共享目录 `web/shared-ui/`（纯函数纯组件、零状态后端耦合），在 `web/console` 原位置改为从新目录 re-export 或更新 import 指向，确保 **console 的 tsc、28 项 Vitest 与 build 原样全过**；② 新建 `web/personal/`（Vite + React 18/19 与 `web/console` 同主版本 + TypeScript + Tailwind，复用根 npm workspace 或独立 lock 与 console 一致的管理方式——先查根目录与 `web/console/package.json` 决定最贴合现状的组织方式，不重复引入冲突依赖），配置 `base: './'` 保证内嵌任意路径可加载；③ 引入 Rust 静态嵌入（用 `rust-embed` 或构建脚本生成静态字节表 `include_bytes!`——**优先零新 crate 方案：写一个 30 行 `build.rs` 把 `dist/` 文件映射生成为 `(path, content_type, bytes)` 静态表 `include_bytes!`**，避免给 `memtrace-personal` 引入额外压缩/嵌入 crate 并保护 Cargo.lock 最小变动）；④ 实现顶部导航壳（Logo、本地库健康绿点及悬停库大小、6 个主 Tab：`时间线`/`搜索`/`整理建议`（带 open 数量角标）/`挂给本机 AI`/`备份与迁移`/`设置`、最右「记忆探针」按钮与主题切换），URL hash 路由（`#/timeline` 等，本机静态服务无需服务端 rewrite 配置也支持深链，同时 `history.replaceState` 已在入口抹除配对 `t` 参数互不冲突）；⑤ 全局折叠式「记忆探针」抽屉壳（打开时输入一个测试 query，右侧展示 ContextPack 分区预览与候选 trace 表格）；⑥ `web/personal` 开启 ESLint `react/no-danger: error` 与严格 TS 规则 | B | 2–3 | T-MP2-2 的 UI 部分仅需契约；联调依赖 T-MP2-1 | `web/shared-ui`、`web/personal` 脚手架与壳、`build.rs` 静态内嵌表、console 回归全绿 |
| **T-MP2-3** | P-01 时间线首页与快速记录：① 顶部快速记录卡片：多行输入框（占位提示「记下一条偏好、项目决定或经验…… Ctrl/⌘+Enter 保存」）、可选标签/来源说明输入（默认 `source_kind` 为用户直接陈述、actor 记为当前输入来源）、「包含疑似密钥时提醒我」脱敏策略默认开启；② 客户端预检 + 服务端双检：输入若命中 `redact_secrets` 模式，保存前弹出轻量提示「检测到疑似 API Key/密码，建议脱敏后保存」并给出「已自动替换为 `[REDACTED:SECRET]` 预览」与「查看替换位置」；后端 `/papi/remember` 同样默认执行 `redact_secrets` 后再入库（开启严格防泄密时拒绝或脱敏由设置项控制，默认脱敏）；③ 保存调 `PersonalEngine` 写 Episode + 可选抽取断言（抽取走引擎同步轻量规则 + 异步 jobs 补全嵌入），成功后顶部出现轻提示条「已记住 · 点击查看详情」可点开 P-03 抽屉，时间线列表即时插入新卡片；④ 时间线列表：游标分页（滚动加载更多，按 `created_at`/`reference_time` 倒序）、按日期分组标题、每张卡片展示正文摘要、`modality` 徽标（事实/计划/假设/转述——把 `planned`/`hypothetical` 与事实明确区分色标）、来源工具标签（`actor_agent_id` 如 `claude-code`、`cursor` 或 `手动记录`）、时间（「3 分钟前 · 2026-12-26 14:32」）、关联实体/主题 chips；⑤ 类型快速筛选 chips（全部/偏好事实/项目决定/操作技能/情景记录）与集合筛选占位（读取 `collections`） | B | 3–4 | T-MP2-2 | P-01 页面组件与 hooks、快速记录脱敏提示交互、时间线分页与筛选、Vitest 用例 |
| **T-MP2-4** | P-02 搜索页与折叠召回探针：① 搜索框 + 过滤条（类型多选：事实/情景/技能；集合下拉；时间范围下拉：全部/近 7 天/近 30 天/自定义日期；「包含已取代/已归档」开关默认关，传对应 `include_superseded`/状态过滤参数到后端）；② 结果区顶部显示「找到 N 条相关记忆（耗时 X.XXXs）」与「显示通道命中解释」开关（默认开）；③ 结果卡片：序号与类型标签（`事实 (semantic)`/`情景 (episodic)`/`技能 (procedural)`）、状态徽标（生效中/有争议/候选）、RRF 综合得分、正文摘要（**后端返回 `highlights: [{start, end}]` 区间数组，前端用 React `<mark>` 元素切分文本渲染，严禁拼 HTML 字符串**）、命中通道 chips（如 `[bm25 #1]`、`[dense #2]`，展开开关打开时显示）、来源行（时间 · 来源类型如「你的直接陈述」 · 置信度）与「查看完整来源与历史」按钮（打开 P-03 抽屉）；④ 无结果状态：展示友好空态与 3 个可点建议（如「放宽时间范围」「只搜关键词试试」「打开探针看为什么没召回」）；⑤ 「为什么没搜到？展开探针调试 ▾」折叠面板：展开后调 `/papi/lab/probe` 展示①查询分词后的 FTS5 token 串、②各召回通道（bm25/dense/graph/time）独立命中的候选数与排名表（点某通道可只看该通道命中，帮助用户一眼看出是「向量没算出来」还是「关键词没匹配」还是「超预算被裁掉」）、③候选进入 ContextPack 与否的 `included`/`exclude_reason`（如 `over_budget`）与预算用量条 | B | 3–4 | T-MP2-2（联调依赖 T-MP2-1） | P-02 页面、安全片段 `<mark>` 高亮组件、折叠探针面板、Vitest（含构造恶意字符串片段确认按文本渲染无脚本执行） |
| **T-MP2-5** | P-03 详情抽屉、P-04 整理建议基础卡片与 P-07 设置页：① **P-03 详情抽屉**（右侧滑出宽抽屉，支持键盘 Esc 关闭、焦点圈定）：顶部显示标题/类型/当前状态 + 大白话双时态时间两行（「业务上生效时间：从 X 起至今」对应 `valid_from`/`valid_to`；「记进库的时间：YYYY-MM-DD HH:mm 录入」对应 `committed_at`/`created_at`）；Tab 1「来源证据」用共享 `QuoteHighlight` 渲染源 Episode 原文并对证据 `span_start`/`span_end` 做 `<mark>` 高亮（越界或非字符边界时优雅降级为不高亮并提示原文已擦除/区间不可映射——擦除墓碑情景显示「该来源原文已按你的要求擦除」，**绝不展示占位以外的原文**），附来源工具与情景时间；Tab 2「修改历史」按时间倒序列出该 `assertion_id` 全部修订，默认并排/内联 diff 最新两版（复用 `web/shared-ui` diff 组件，绿色新增/红色删除），点击任意历史版本可看其当时来源与内容；Tab 3「关联信息」展示关联实体、相关 `revision_links`（如 `SUPERSEDES`/`CONTRADICTS` 带可读中文标签）及所属冲突；抽屉底部操作：「纠正这条记忆」（弹窗输入正确值与一句原因，大白话说明「会记下一条新修订，旧的保留以便追溯」调 `memtrace_correct` 后刷新抽屉与时间线）、「标记无用/遗忘」（弹二次确认说明对个人库的处置方式——对 Episode 走 `erase` 擦除墓碑不可逆提示、对事实优先建议「纠正或撤回」而非物理删除）、「复制为 Markdown」；② **P-04 整理建议基础卡片**（点击顶部「整理建议」Tab）：列出开放 `proposals`（合并重复记忆、晋升技能候选建议）与开放 `conflict_sets` 冲突卡片（两张事实对比卡：陈述内容、来源、置信度、时间 + 「保留左边」「保留右边」「两者合并改写」「暂不处理」按钮，提交调 `/papi/suggestions/{id}/decide` 走引擎 `consolidate`/`conflict` 接口完成事务，角标实时减少）；③ **P-07 设置页**：分区卡片——「嵌入模型」（显示当前模型名、provider、向量维度、profile 指纹短码、未重嵌条目进度条；「探测本机模型服务」按钮自动扫描 Ollama/LM Studio 并下拉可选模型；「保存并后台重建向量」二次确认会改变维度并启动 jobs 重嵌）、「隐私与安全」（`redact_secrets` 自动脱敏开关默认开、外部不可信来源隔离说明、一键复制当前配对诊断信息不含敏感密钥）、「本地自检（doctor）」（点击运行并展示检查项表格：数据库完整性 `PRAGMA quick_check`、WAL 与剩余磁盘空间、向量维度一致性、`libsqlite3` 版本、触发器完好性、Ed25519 密钥权限、stdio 子进程自检通过与否，每项绿/黄/红状态与修复建议）、「关于与版本」（应用版本、数据目录路径复制按钮、打开数据目录按钮经后端受控打开禁止任意路径遍历） | B（接口配合 A） | 3–4 | T-MP2-2（联调依赖 T-MP2-1） | P-03/P-04/P-07 完整页面与交互、修正/冲突裁决/重嵌入队联调、Vitest 覆盖主要交互分支 |
| **T-MP2-6** | MP2 安全测试、Vitest 补齐与浏览器 E2E：① `/papi/*` 安全集成测试（Rust `tests/papi_security.rs` 启真实 `127.0.0.1` 监听 server 发 HTTP 请求）：无 Cookie 访问任意 `/papi/status` 等接口返回 401；伪造配对码/重复使用已消费配对码/过期配对码返回 401 或 403；有 Cookie 但缺 `x-memtrace-local: 1` 头返回 403；带跨站 `Origin: https://evil.example` 或 `Sec-Fetch-Site: cross-site` 返回 403；伪造 `Host: evil.example`（DNS rebinding 模拟）或 `Host` 端口与实际不符返回 403；配对响应中 Set-Cookie 含 `HttpOnly` 与 `SameSite=Strict` 且响应体/日志不含明文 Cookie 值；响应头包含文档 02 规定的 CSP、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer` 且 API 响应 `Cache-Control: no-store`；确认服务 socket 只监听 `127.0.0.1`（检查 `local_addr()` IP 为 `127.0.0.1`）；② `web/personal` Vitest 组件测试（覆盖 7 个已实现页面的正常渲染、空态、错误态、纠正提交流程、冲突裁决按钮、脱敏预览、`<mark>` 对 `<script>` 文本的纯文本转义不执行）；③ 浏览器 E2E（用 Playwright 或项目已有的浏览器测试方式跑真实二进制 `serve`）：从终端捕获带 `#t=` 的配对 URL → 打开浏览器自动完成配对并抹除地址栏 hash → 时间线快速记录一条中文偏好（含特殊字符与模拟密钥观察脱敏提示）→ 搜索该偏好命中并看到 `<mark>` 高亮与通道标签 → 打开详情抽屉看来源高亮与修改历史 → 执行纠正并验证时间线与抽屉刷新为新值且旧修订在历史 Tab 可见 → 整理建议里裁决一个预置冲突 → 刷新页面 Cookie 会话仍有效 | B 主责（A 修后端） | 2–3 | T-MP2-1～5（全部联调完成） | `tests/papi_security.rs`、`web/personal` Vitest 套件、可重复运行的浏览器 E2E 脚本与通过记录 |

**人日小计校验**：低值 `3+2+3+3+3+2 = 16`，高值 `4+3+4+4+4+3 = 22` → **16–22 人日**。

**MP2 完成定义（DoD）**：
- [ ] `memtrace-personal serve` 启动后自动/手动打开带 `#t=` 链接即可免输入口令进入个人界面；地址栏 hash 在页面加载后即刻清空（浏览器历史记录中不残留 `t=` 参数）；直接访问 `http://127.0.0.1:<port>/`（无配对 Cookie）在页面内显示友好的「未配对/会话已过期，请从终端复制最新登录链接」引导而非白屏。
- [ ] `T-MP2-6` 的全部 `/papi/*` 安全测试 100% 通过（特别是假 Host、跨 Origin、缺自定义头、重放配对码四类拒绝用例）。
- [ ] `web/personal` 全局 `dangerouslySetInnerHTML` 使用次数为 **0**（`grep` 检查与 ESLint `react/no-danger` 双重保证），恶意 HTML 字符串输入在正文与高亮位置均按纯文本显示。
- [ ] 浏览器端到端完成「记 → 搜 → 看来源高亮 → 纠正 → 看历史 diff → 裁决冲突」闭环，中断刷新后数据与会话保持正常。
- [ ] `web/console` 的 tsc、28 项 Vitest 与构建持续通过；Server 65 项 Rust 测试全绿；内嵌静态资源在 `--release` 二进制中单文件即可运行（把二进制单独拷到临时空目录运行，`web/personal` 源码目录不在场也能正常打开页面）。

---

### 3.4 MP3：`.mtrace` 双向互通、备份与「挂给本机 AI」闭环（已完成，2026-12-27 验收）

**入口条件**：MP1、MP2 已验收（或至少 `T-MP1-3`/`T-MP1-5`/`T-MP1-6` 与 `T-MP2-1` 稳定可用）；`memtrace-bundle` 在 MP0 已就绪可直接依赖。
**本阶段是 C 方案的灵魂验收点**：必须证明「Personal 导出的包能被**未经修改导入代码**的 Server 成功导入」以及「Server 导出的包能被 Personal 完整导入」，且不靠把测试改松过关。所有 PG 对拍测试在**独立临时 PG 容器**（随机宿主机端口、独立测试数据库、测试结束销毁容器与卷）里运行，绝不连用户当前运行中的 `memtrace-postgres`（`8765` 演示配套库）。

| 编号 | 任务内容（具体落点） | 主责 | 人日 | 依赖 | 交付物 |
| --- | --- | --- | --- | --- | --- |
| **T-MP3-1** | Personal `.mtrace` 导出器：① 实现文档 01 §8.5 的 14 类 `row_to_record_json` 显式字段映射（按依赖顺序写入 `BTreeMap<String, Vec<Value>>`：键 `format!("mt:{record_type}")` 与 `build_manifest_and_files` 约定完全一致——**先读 `build_manifest_and_files`（`bundle.rs:117+`）确认它内部期望的 `record_rows` map 键是 `mt:<record_type>` 还是文件名**，与 MP0 抽出的实现核对一致再写）；② 严格遵守闭包与擦除过滤：`exported_ep_ids`/`exported_rev_ids` 集合驱动 `evidence_links`/`revision_links`/`observation_revision` 过滤与 `span` 置空；`branch_history` 调 MP0 共享 `fold_branch_history` 派生；`entity` 聚合 `entity_aliases`/`entity_keys`；`procedure_version` 拆 `skill_files`/`compatibility`、收集本地 skill blob 字节进 `extra_files` 并调共享 `normalize_procedure_activation`；③ **导出侧双保险校验**：每条记录先 `SchemaRegistry::global().validate_record_by_type(&rec)`（非空错误立即失败并打印 `record_type` 与错误详情）；`build_manifest_and_files` 产出完整 `files` 后，写盘前调 `memtrace_bundle::verify::verify_package_files(files.clone(), &self_trust)` 自验整包（自验不过报错中止，不产坏包）；④ 向量策略（文档 01 §8.3）：`req.include_vectors` 开启时，仅当目标记录有向量且库 `EmbeddingProfile` 与导出的 `pinned_model_profiles` 一致时写入向量 Parquet（`VectorRow` 字段名与 `parquet_io.rs` 完全一致，`source_item_kind`/`rep_kind` 枚举与 Server 对齐——先读 `bundle.rs:763-785` 确认 Server `VectorRow` 各字段取值规范）；**非 1024 维向量库在导出给 Server 的包中默认不塞向量行**（在导出报告 `report` 中明确标注 `vector_export_mode: "reembed_on_target"` 与原因，让 Server 导入预检走 `reembed_items` 路径）；若 `dim==1024` 且 profile fingerprint 与 Server `mp_default` 目标一致则带向量 Parquet 供 `reuse_vectors` 复用；⑤ Ed25519 签名密钥管理：首次导出若数据目录 `keys/` 无签名私钥则自动生成 PEM 密钥对（私钥文件 Unix 权限 `0600`、Windows 限制当前用户 ACL，通过目录权限与用户隔离保护），manifest 记录 `origin_namespace`（默认 `memtrace-personal:<本机实例 UUID>`）与 signer 指纹，导出完成界面展示「导出签名指纹（SHA-256）」方便接收方（Server 管理员）将其加入信任指纹列表——**绝不默认信任陌生密钥**；⑥ CLI `export --out <path> [--encrypt-passphrase-stdin 或 --recipient-public-key <pem>]`：打包调 `pack_targz_or_tar`（或目录包）+ 可选 `compress_zstd` 与 `age_encrypt_passphrase`/`age_encrypt_recipients`（与 Server 文件扩展名/格式约定一致，先核对 Server 识别 age/zstd 的魔数判断函数 `is_age_encrypted`/`is_zstd` 确保加壳顺序与 Server 读取顺序严格对称：Server 读包先判 age 再判 zstd 还是先判 zstd——**实施时直接读 `transfer.rs`/`verify` 入口的解包顺序并按相同顺序封装，写进导出单测**） | A | 4–5 | T-MP1-5、`memtrace-bundle`（MP0） | Personal 导出器模块、CLI `export`、签名密钥管理、导出逐条 Schema + 整包 `verify_package_files` 自验测试 |
| **T-MP3-2** | Personal 两阶段导入器（`.mtrace` → SQLite）：① 读取入口支持 `.mtrace` 文件、目录包、tar/zstd/age 组合（解包顺序与 Server 对称复用 `memtrace-bundle::archive` 与 `crypto`；强制 `valid_package_member_path` 与 `DEFAULT_MAX_*` 限制，超 2GiB 总量/512MiB 单文件/16MiB 单行拒绝）；② 阶段一 `import_plan`（**纯预检、绝不写业务表**）：对解密/解压后的 `files: BTreeMap<String, Vec<u8>>` 调共享 `verify_package_files(files.clone(), &local_trust_policy)` 验证 manifest 哈希、Schema、域规则与签名信任；信任策略默认 `TrustPolicy` 信任「本库 `meta_kv` 已记录的受信公钥指纹列表」或「用户本次显式传入的 `trusted_public_keys_pem` / 明确勾选的 signer 指纹」，**遇到未信任签名者返回明确提示和 signer 指纹让用户确认信任后再导入，绝不静默跳过签名验证**（对于 Server 允许的无签名包策略，与 `TrustPolicy` 字段对齐——若 `TrustPolicy` 支持无签名模式，个人 UI 默认拒绝无签名外部包、仅允许用户显式勾选「我信任此来源未签名导出」后才放行并记录审计）；③ 预检计算：解析 14 类 JSONL 记录（JSONL 空文件解析为 `[]`），统计实体/情景/修订/程序/证据等条数、目标落位策略（默认 `into_new_space: true` 创建新 `space_id` 并保留来源空间映射；用户也可选「并入当前默认空间（按来源映射去重）」，V1 推荐默认 `into_new_space` 最安全隔离）、向量可复用性（逐条比对包内向量维度与 `fingerprint_sha256` 对本地当前 `EmbeddingProfile`：**只有 `dim` 相等且 `fingerprint_sha256` 相等才标 `reuse_vector`，其余标 `reembed`**，预估重嵌条数与预计耗时）、将被强制落 `candidate` 的外部技能版本数、`origin_identity_map` 已存在的幂等冲突提示；生成 `import_plan_id`（UUIDv7）、`plan_hash = sha_tag(canonical_json(plan_core_fields))` 及包字节哈希 `package_sha256`，连同 `files` 解包缓存目录路径（或 `files` 字节落临时受保护目录 `import_staging/<plan_id>/`，保证两阶段之间不必让客户端重传整个大文件）持久化进 `import_plans` 表（设过期时间 30 分钟，后台清理过期 staging）；返回预检报告（条数、`vector_restore` 计划、技能降级说明、`warnings`、`plan_hash`）；④ 阶段二 `import`（执行）：必须显式传 `dry_run=false` + `import_plan_id` + `plan_hash`；后端重新核对 plan 存在、未过期、`plan_hash` 匹配且 staging 内文件整体哈希未变（防 TOCTOU 预览与执行内容不一致）→ 在**单个写 Actor 大事务**内按依赖序落库（先建新 `spaces`/`branches` 与目标空间 genesis/映射 commit，再 `predicate_defs`（按 `name` 映射回 `predicate_id`）、`entities`+aliases/keys、`episodes`（含擦除墓碑原样落墓碑不复活内容）、`assertion_revisions`（合成 `object_entity_id`/`object_value_json`、反算校验 `scope_hash`）、`branch_assertion_events` 或按导入 commit 顺序重放状态事件以保证本地 `local_seq`/`space_seq` 连续单调、证据与 `revision_links` 闭包、`observations` 新版本、`procedure_versions`（**外部导入技能一律强制 `status='candidate'`**（ADR-005）并按 ADR-005 清掉/降级非用户审批 activation 为 `user_approval` 待审状态，同步把包内 `blobs/sha256/<hex>` 技能附件字节落本地 blob 目录并校验文件内容 SHA-256 与文件名哈希一致）、`context_blocks`（导入个人库时默认 `write_policy='owner_only'` 保留 label/content）、`origin_identity_map` 记录每条来源 ID→目标 ID 映射）；`vector_restore` 标 `reuse_vector` 的向量直接写入 `embeddings` 表，标 `reembed` 的条目批量入队本地嵌入 `jobs`；更新目标分支 `head_local_seq`/`head_commit_id` 与 `next_space_seq` 到最大导入序号并写一条本地「import applied」审计 commit（reason 注明 `import_plan_id` 与 `plan_hash`）；事务提交后清理 staging 临时目录并标记 `import_plans.status='completed'`（重复提交同一已完成 `import_plan_id` 幂等返回原结果不重复导入） | A | 4–5 | T-MP3-1 | Personal `import_plan` / `import` 两阶段接口、staging 与 `import_plans` 持久化、CLI `import`（支持 `--plan` 预检与 `--yes --plan-hash <hash>` 执行两段命令）、导入回环与幂等/防篡改测试 |
| **T-MP3-3** | 在线安全备份、可读导出与 P-06 备份迁移页：① 在线数据库快照：后端调 `rusqlite` `backup` feature 的 `Backup::new` / `run_to_completion`（或同事务内 `VACUUM INTO '<受控目标路径>'` 生成紧凑一致单文件快照，二选一实现并写明原理——优先 `rusqlite` backup API 因其不会阻塞写 Actor 太久）生成 `backup-<YYYYMMDD-HHMMSS>.db`，备份文件先写 `.tmp` 再原子 rename；保留最近 N 份（默认 5 份，可在设置改）自动清理旧轮换文件；提供「下载/导出备份文件到指定目录」接口；② 备份恢复辅助：提供 CLI `doctor --restore-check <backup.db>`（只读打开备份库做 `PRAGMA integrity_check` + Schema 版本检查 + 表计数预览，**不在线覆盖正在运行的库**）；真正的覆盖恢复做成显式 CLI 命令 `restore --from <backup.db>`（要求先关闭正在运行的 `serve`/`mcp` 进程——检测数据目录锁文件，未关闭则拒绝执行；执行前把当前库先备份为 `pre-restore-<ts>.db` 再原子替换，并在文档写明 stdio MCP 是宿主按需拉起的，恢复前退出对应 AI 会话避免子进程占用句柄——Windows 文件锁特别注意）；③ Markdown/JSONL 可读导出：按时间线导出人类可读目录或 zip（每条情景一个 `.md` 文件，带 YAML frontmatter 记录 `episode_id`、`created_at`、`source_kind`、`trust_tier`、是否已擦除，正文写原文；索引文件 `index.md` 按月份/主题链接；已擦除 Episode 只导出墓碑说明不导出内容）；④ 实现 **P-06「备份与迁移」页**（前端路由在 MP2 已留壳，本任务补完整 UI 与交互）：上半区「本机安全备份」卡片（立即创建一致性快照按钮、最近快照列表（文件名/大小/时间/状态）与说明文案「这里生成的是 SQLite 一致性快照，请不要在运行时直接用资源管理器复制 `.db` 文件」、导出 Markdown 可读副本按钮）；下半区「MemTrace 迁移包（`.mtrace`）」左右两栏——「导出到团队版 / 另一台电脑」（选目标格式 `.mtrace` 未加密/口令 age 加密输入框（输入不显示明文）、是否包含向量（按 §8.3 自动提示当前维度/模型能否被目标直接复用）、导出范围（全量主库或选集合）、导出签名指纹展示与「复制公钥指纹给管理员」按钮、下载导出包）；「从团队版 / 其他个人库导入」（拖拽或选择 `.mtrace` 文件上传/传路径 → 若加密弹出密码输入 → 若未信任签名者展示 signer 指纹与公钥并要求用户显式确认信任 → 展示 `import_plan` 预检报告卡片（各类记录数量、向量直接复用 X 条/需重嵌 Y 条、将转为候选状态的技能 Z 个、警告列表）→ 用户点击「确认按计划导入」后前端携带 `import_plan_id` + `plan_hash` + `dry_run:false` 提交执行 → 进度条展示落库与后台重嵌进度 → 完成后跳转新空间视图或展示导入摘要） | A（接口）+ B（UI 与恢复演练测试） | 3–4 | T-MP3-1、T-MP3-2 | 在线快照与轮换、CLI `restore`/`doctor --restore-check`、Markdown 可读导出、P-06 完整页面与两阶段导入交互、备份恢复演练测试 |
| **T-MP3-4** | 「挂给本机 AI」P-05 页与 MCP 配置生成器：① 配置生成核心模块（Rust `mcp_config_gen.rs` + 前端同逻辑纯 TS 预览或后端实时生成字符串，**以后端 Rust 生成为唯一事实源**，前端调 `/papi/mcp-config?host=<host>&mode=<stdio/legacy-http>&read_only=<bool>` 获取生成文本，保证 CLI/页面/代写三处输出一致）：支持 4 类主流宿主（先核对各宿主当前公开配置格式，写成可维护模板常量文件并附格式来源注释链接）：Claude Code（项目 `.mcp.json` 或用户级配置的 `mcpServers` 结构，支持 `claude mcp add` CLI 命令行等效一键复制文本）、Cursor（`.cursor/mcp.json` 的 `mcpServers` 结构）、Claude Desktop（`claude_desktop_config.json` 的 `mcpServers` 结构）、VS Code（`.vscode/mcp.json` 的 `servers` 结构——VS Code MCP 键名是 `servers` 不是 `mcpServers`，按各宿主真实格式分别生成并写快照测试）；② stdio 配置内容：`command` 为本机 `memtrace-personal` **可执行文件的绝对规范路径**（`std::env::current_exe()` 规范化后转字符串，Windows 路径在 JSON 序列化时由 `serde_json` 自动把 `\` 转义为 `\\`，若用户粘贴到手写非 JSON 环境额外提供反斜杠翻倍预览提示），`args` 为 `["mcp", "--stdio", "--data-dir", "<绝对数据目录>"]`（若 `--read-only` 开关打开则在 `args` 追加 `"--read-only"`），可选 `env` 传模型 base_url（若用户配置了本机模型地址，避免依赖宿主 GUI 启动环境 PATH）；同时提供「本机 HTTP MCP URL（高级）」模式（显示 `http://127.0.0.1:<port>/mcp` 与如何获取带鉴权头的配置说明，主推 stdio 因为免 Token 最省心）；③ P-05 页面四张宿主卡片：每张含宿主图标/名称、适用场景一句话、「复制配置」主按钮（复制后按钮变「已复制 ✓」反馈）、「查看配置预览」折叠框（JSON 语法着色纯文本显示，附「粘贴到哪个文件」的精确文件路径指引）、「复制终端一键添加命令」（针对支持 CLI 的 Claude Code）、「读取本机是否已配置检测」（后端只读检查对应配置文件是否存在且已含 `memtrace` 条目并报告状态）、「为我自动写入配置」按钮（**默认收起在「高级操作」里并默认不启用**：点击后先弹确认框说明将修改哪个文件，执行时后端先把原文件若存在则复制为 `<filename>.bak-<timestamp>` 再读入原 JSON、深合并 `mcpServers`/`servers` 的 `memtrace` 键而**绝不清空用户已有的其他 MCP 服务器配置**、保留未知字段、原子写回（写 `.tmp` 再 rename），任一步解析失败则中止不改原文件并返回错误）；④ 「stdio 真实自检」按钮：后端用与配置完全相同的 `command`/`args`/`env` 真实 spawn 一个子进程，通过 stdin 发送 `initialize` → `notifications/initialized` → `tools/list` → `tools/call` 只读 `memtrace_recall`（query 为自检词），在超时（如 15 秒）内收到合法响应且返回 12 个工具则显示「自检通过：你的 AI 将能用这 12 个工具读写本记忆库（耗时 0.3s）」，失败则把子进程 stderr 末尾几行脱敏后展示给用户排查（如二进制路径找不到、数据库被其他写进程锁住） | B（配置生成+UI）+ A（自检与代写后端） | 3–4 | T-MP1-7、T-MP2-1 | 4 类宿主配置生成器（含 `mcpServers` vs `servers` 精确区分与路径转义快照测试）、P-05 页面、`/papi/mcp-config` 与代写 `.bak` 接口、stdio 真实子进程自检接口 |
| **T-MP3-5** | PG↔SQLite `.mtrace` 双向金标对拍测试套件与向量策略收口：① **开工第一件事**：精读 `crates/memtrace-mtrace/src/transfer.rs` 的导入实现，弄清三个细节并把结论补进测试注释——(a) 无向量 Parquet 或向量行缺失时 Server 是如何标记 `reembed_items` 并入队重嵌的；(b) 向量 `reuse_vectors` 分支校验哪些字段（`model_profile_id`/`fingerprint_sha256`/`dim`）决定是否复用；(c) Server 导入包对 `target_space_id`/`into_new_space`/冲突策略参数的确切字段名与预检 `plan_hash` 生成规则；确保 Personal 的导出参数与测试断言与 Server 真实代码一致而非凭猜测；② 编写 `memtrace-server` 或独立 `tests/`（放到 `crates/memtrace-server/tests/pg_personal_interop.rs` 或独立 `interop-tests` 目录，按能同时访问 PG Server 二进制与 `memtrace-personal` crate 的最方便位置组织——注意 crate 依赖方向：`memtrace-personal` 不能依赖 `memtrace-store`，因此**跨 PG/SQLite 的对拍测试 crate/测试 target 放在 Server 侧测试目录或独立顶层测试 crate 里，让它同时依赖两者做黑盒驱动**，绝不为了写对拍测试而让 `memtrace-personal` 依赖 `memtrace-store`！）运行完整双向对拍矩阵 §4.3 的 B-1～B-8 场景；③ 对拍环境自举与清理：测试用 Rust 或 Python 脚本通过 Docker 启动一次性临时 PG（镜像与 `docker-compose.yml` 里 `memtrace-postgres` 使用的镜像/tag 完全一致以保证扩展齐全），映射宿主机随机端口，跑完 `memtrace` 初始化迁移后通过 Server 二进制/Engine 创建测试 tenant 与 space，**测试结束（含 panic 失败时的 Drop guard 尽力清理或 `--cleanup-stale` 辅助命令）删除该临时容器及其匿名卷**；④ 将双向对拍封装为单条命令（如 `python scripts/test-personal-interop.py` 或 cargo test 专用 feature `pg-interop`），接入 CI 独立 job（默认不在无 Docker 的本地 `cargo test` 中强跑——通过环境变量 `MEMTRACE_PG_INTEROP=1` 或 `--ignored` 显式触发，保证 §1.1 日常 `cargo test` 门禁不依赖 Docker） | A 主责 + B 写场景断言 | 4–7 | T-MP3-1、T-MP3-2 | 对拍测试套件（B-1～B-8 全过）、`transfer.rs` 向量恢复/复用契约核对结论注释、单命令运行脚本与 CI 对拍 job 配置 |

**人日小计校验**：低值 `4+4+3+3+4 = 18`，高值 `5+5+4+4+7 = 25` → **18–25 人日**。

**MP3 完成定义（DoD）验收记录（2026-12-27 实测勾选）**：
- [x] 双向金标对拍矩阵 **B-1～B-8 全部通过**（连同 C-1/C-2 共 `2 passed; 0 failed`；Server 导入代码 `crates/memtrace-mtrace/src/transfer.rs` **零修改**、未放宽断言——断言均落在双方各自官方导出重验签包的规范化语义投影/计数/哈希/余弦上）。测试输出含各场景事实/情景/擦除/映射行计数、`valid_during` 与 `valid_at`/`known_at` 双时态比对、证据 span 切片 `quote_sha256` 校验与向量处置（B-4 `reuse_vectors` 余弦 ≥0.9999 实测 1.000000，B-5/B-6 `reembed_only` 与 mock 推理计数核对）断言。B-7 对 Server 原生导入空间的 `known_at` 比对采用导入提交之后的水位线（如实对应 `transfer.rs` 将分支事件折叠为一次最新状态发布的原生设计，Personal 导入侧则完整重放全部分支历史事件并通过 6 组历史 `known_at` 点验证）。单命令 `python scripts/test-personal-interop.py` 实测通过，CI 独立 job `personal-pg-interop` 已接入 `.github/workflows/ci.yml`。
- [x] 所有 Personal 导出包在压缩写盘前 100% 通过 `verify_package_files` 自验；每条导出记录 100% 通过 `validate_record_by_type`；篡改 staging 文件后执行 `import` 被拒绝（TOCTOU 测试报 `MTX-IMPORT-PLAN-STALE` 且业务表 0 新增）；`plan_hash` 不匹配在 Personal 与 Server 两侧均拒绝执行（Server 报 `MTX-IMPORT-PLAN-STALE`）；同一 `import_plan_id` 重复确认幂等返回已完成结果且不重复插入业务行（Personal 带 `idempotent_replay:true`，Server 按原生 `status='applied'` 幂等返回原 receipt）。
- [x] 外部导入 Personal 或 Personal 导入外部包时，来源技能一律落 `candidate`（ADR-005），`activation` 降级为 `user_approval` 待审，不存在导入即激活的自动执行路径；技能附件 blob 逐一核对文件内容 SHA-256 与 `size_bytes` 通过。有效签名但含悬空 `from_revision_id` 的包在两端均被跨记录闭包域规则（`MT-LINK-REF-001`）拒绝且 0 业务写入。
- [x] 在线快照生成期间并发写入不中断（`online_snapshots_during_writes_and_rotation_keep_only_manual_files` 测试通过），快照文件可独立 `doctor --restore-check` 与页面「完整性检查」通过，恢复演练（临时目录恢复与 `restore` 排他锁拒绝运行中覆盖）完整读出快照前测试数据。
- [x] 4 类宿主配置生成器测试全过（Claude Code/Cursor/Claude Desktop 用 `mcpServers`，VS Code 用 `servers` 且带 `"type":"stdio"`，Windows 路径由 `serde_json` 正确转义反斜杠）；代写配置自动生成 `.bak-<timestamp>` 备份且保留原文件其他 MCP 服务器与未知字段（单测与真实浏览器代写容器内测试 JSON 双重核实）；stdio 自检按钮在真实运行实例上拉起子进程完成 `initialize`/`tools/list`/`recall` 自检通过（实测耗时 0.22s）。
- [x] Server §1.1 全门禁保持全绿（Server 主工作区 **92 项 Rust 测试通过 / 0 失败** = 原 91 基线 + 修复 `schemas.rs` UTF-8 截断 panic 新增 1 单测；两工作区 clippy `--all-targets` 0 警告；`web/console` 28 Vitest 与构建通过，`web/personal` 40 Vitest 与构建通过；`validate-deployments.py` 与两工作区 `cargo deny` 四项 `ok` 全过；`migrations/` 0 字节 diff，主 `Cargo.lock` 外部 505 包零变化）。

---

### 3.5 MP4：Tauri 2 桌面薄壳、三平台分发与运维收口

**入口条件**：MP3 个人预览版已验收；OD-P2 确认进入桌面壳阶段（若在 OD-P2 决定不套 Tauri，直接以 MP3 单二进制形态发布，则 MP4 只做 `T-MP4-2`（单二进制 CI 矩阵）/`T-MP4-3`/`T-MP4-4`/`T-MP4-5`，跳过 `T-MP4-1` 并将工作量相应缩减——此备选口径单独记录，不与默认 Tauri 口径混淆）。

| 编号 | 任务内容（具体落点） | 主责 | 人日 | 依赖 | 交付物 |
| --- | --- | --- | --- | --- | --- |
| **T-MP4-1** | Tauri 2 薄壳（复用同一内核与前端）：① 在 `desktop/` 或 `crates/memtrace-personal/src-tauri/`（推荐 `desktop/` 独立目录并在 `src-tauri/Cargo.toml` 通过 `path` 依赖复用 `memtrace-personal` 库 crate——为此把 `memtrace-personal` 写成 `src/lib.rs` 库 + `src/main.rs` 薄 bin 结构，Tauri 直接调用库函数 `run_serve_on_ephemeral_port` 而不另起外部进程或重复实现逻辑）搭建 Tauri 2 工程，前端 `frontendDist` 直接复用 `web/personal/dist`（同一套 React 代码零分叉，开发用 Vite dev server，发行用内嵌静态产物——与 `serve` 内嵌模式保持一致，**在 Tauri 里统一让内嵌 axum server 在 `127.0.0.1:0` 随机端口运行并用 Tauri Webview 加载 `http://127.0.0.1:<port>/#t=<配对码>`，这样 Tauri 与纯浏览器 `serve` 走同一套 Cookie/Host/Origin 安全代码路径，不引入第二套 Tauri IPC 鉴权逻辑**，窗口导航限制仅允许 `127.0.0.1` 本服务 origin）；② 单实例锁（用 `tauri-plugin-single-instance` 若已是 workspace 允许依赖或纯 Rust 数据目录排他锁文件 + OS advisory lock：检测已有实例在运行时，第二次双击直接激活已有窗口并退出新进程，防止两个进程同时写同一 SQLite 库导致用户困惑或锁等待）；③ 生命周期管理：Tauri 窗口启动时启动内嵌 axum server（含 jobs worker），用户点关闭按钮默认最小化到系统托盘或按设置「退出时安全停止」（退出流程：先停 HTTP accept 与 jobs 领取 → 等待写 Actor 当前事务完成 → 执行 SQLite `PRAGMA wal_checkpoint(TRUNCATE)`（best-effort，超时不死等）→ 关闭连接退出）；④ Tauri `capabilities` 权限收敛到最小（默认禁 shell/fs 插件全开放，窗口只允许核心事件权限） | A 主责 + B 配前端壳 | 4–6 | MP3 | Tauri 2 桌面应用工程、单实例与优雅退出逻辑、`lib.rs` 库化重构（`memtrace-personal` CLI 用法保持不变）、桌面本机冒烟测试 |
| **T-MP4-2** | 三平台 CI 打包矩阵与发布产物：① 新增 `.github/workflows/personal-release.yml`（`workflow_dispatch` 手动触发 + `v*` tag 触发，全部 Rust 构建带 `--locked`）；矩阵 `os: [windows-latest, macos-latest, ubuntu-22.04]`（或项目现有 runner 标签）：先在 runner 上构建 `web/personal`（`npm ci` + build）与 `web/shared-ui` 依赖，再交叉/本机构建对应目标；② 产物清单——Windows x64：单文件便携 `memtrace-personal-<ver>-windows-x64.exe`（含内嵌 UI，双击或命令行 `serve` 可用）+ 若 Tauri 启用则 NSIS `.exe` 安装包与 MSI（可选）；macOS arm64 与 x86_64（Intel）：对应 target 编译 + `.dmg`/`.app`（或通用二进制 `lipo` 合并为 universal2，取 CI 稳定简单方案）；Linux x86_64：单文件二进制 + AppImage 与 `.deb`（Tauri bundler 产物）；③ 校验与透明说明：CI 自动生成全部产物的 SHA-256 写入 `SHA256SUMS.txt` 并随 Release 上传，Release 模板自动附一段「安装与安全提示」（说明当前是否为未签名构建、Windows SmartScreen 的「仍要运行」指引、macOS 未公证时的右键打开/系统设置放行指引与 `.app` 拖入 Applications 后 `xattr` 处理说明——措辞客观只陈述步骤不诱导降低全局安全设置，优先教用户核对 `SHA256SUMS.txt` 验证下载完整性）；④ 每个平台构建完后在 CI runner 上跑冒烟脚本：启动新编译出的 `memtrace-personal` 二进制的 `mcp --stdio` 完成 initialize + tools/list + remember + recall 冒烟（Linux/Windows runner 可直接跑二进制；macOS runner 可跑对应架构二进制） | B 主责 | 3–4 | T-MP4-1（单二进制矩阵可与 T-MP4-1 并行调试） | `.github/workflows/personal-release.yml`、三平台构建产物与 `SHA256SUMS.txt`、各平台 CI 内二进制冒烟通过记录 |
| **T-MP4-3** | 性能标定与容量边界报告：① 编写可重复运行的基准脚本（`scripts/bench-personal.py` 或 Rust bench binary，固定随机种子与合成语料模板：中英混合短句、中文偏好陈述、英文代码/报错日志、UUID/版本号标识符混合，避免全是重复句子导致 FTS 虚高）；② 在参考机器（记录 CPU 型号/物理核数/内存/SSD 型号/OS/Rust release profile）上测 1 万、10 万、20 万条记忆规模（含情景 Episode + 断言修订 + 证据链接真实比例）：记录冷启动到 `/healthz` 可服务时间、纯 `remember` 写吞吐（ops/s）与 P95 延迟、FTS5 检索 P50/P95、向量精确扫描 P50/P95（1024 维及用户选定维度）、四通道融合 + ContextPack 组装端到端 P95（分开报告「不含远程/本地模型 HTTP 嵌入延迟」与「含本地 Ollama 嵌入延迟」两个数字）、MCP stdio 单次 `tools/call` 往返开销、峰值内存 RSS 与磁盘文件大小、导出/导入 10 万条包耗时与 `.mtrace` 包大小；③ 向量容量拐点评估：实测纯 Rust 精确扫描在 20 万条时的耗时，对照 OD-P3 的 80ms 目标；若超出目标，验证 `sqlite-vec` 开关或纯 Rust 分桶/量化预筛方案的可行性（输出实测对比表和默认推荐阈值，例如「≤15 万条用精确扫描、超过建议启用近似索引开关」），不盲目提前引入未验证依赖 | A | 2–3 | MP3（可在 W12 与 Tauri 并行） | 性能基准脚本与原始数据 JSON、性能标定报告（写入 `docs/personal-edition/` 的发布附件或 Release Notes 附录，含硬件配置与测试方法、容量建议阈值） |
| **T-MP4-4** | 运维、故障恢复与升级手册 + Release 说明模板：编写面向个人用户和 AI 排障助手都能直接照做的中文手册（在 MP4 阶段创建于 `docs/personal-edition/operations-and-recovery.md`；此处先规定其必须包含的目录大纲作为交付规格）：① 数据目录在哪（Win/macOS/Linux 各平台默认路径表与 `MEMTRACE_HOME`/`--data-dir` 覆盖方法）、文件构成说明（`*.db`、`-wal`、`-shm`、`blobs/`、`backups/`、`keys/`）；② 如何正确备份（只用 UI/CLI 在线快照或先退出全部 AI 宿主与 `serve` 后整目录拷贝，解释为什么不能直接复制正在写入的 `-wal`）；③ 数据库损坏/异常断电后的自救步骤（先复制整个目录留底 → `doctor` 诊断 → 用最近 `backups/*.db` 经 `restore` 恢复 → 重嵌缺失向量 → 重建 FTS 索引命令说明）；④ 忘记配对链接打不开界面怎么办（看终端/`auth-url`/重启 `serve` 生成新链接，不需要卸载重装）；⑤ 升级流程（新版替换二进制或安装新版桌面壳 → 首次启动自动迁移前自动快照 → 回滚方法：用旧版二进制配升级前自动快照库）；⑥ 跨产品迁移官方流程（个人电脑用顺手了想迁团队 Server：导出 `.mtrace`（建议 1024 维同 profile 或让 Server 重嵌）→ Server 管理台「迁移/导入」上传并先 dry-run → 核对签名指纹 → 正式导入 → 给 Server 里的 Agent 授权挂载；反过来团队库导出某空间 → Personal 导入为独立新空间 → 本地查看）；⑦ 密钥与隐私说明（本地签名私钥用途、如何换签名密钥、脱敏规则边界说明——正则脱敏不是 100% 万能，敏感原文仍建议不贴入记忆库） | B | 2–3 | MP3 | 运维恢复手册成稿（作为 MP4 交付文件）、Release Notes 模板、用户 FAQ 清单 |
| **T-MP4-5** | MP4 发布验收与三平台产物冷机冒烟：① 在 Windows 干净目录（非开发仓库内）实际运行 CI 产出的便携 `.exe` 与（若启用）NSIS 安装包：验证首次启动无控制台乱码弹窗、自动生成默认库、`serve` 浏览器打开正常、桌面窗口打开正常、二次启动触发单实例聚焦不新开库；② 用真实 MCP 宿主（本机已安装的 Claude Code 或 Cursor 之一 + 另一个至少用 `rmcp` 标准客户端脚本做等价验证）挂载 P-05 生成的 stdio 配置，完成真实对话式「记住我的代码风格 → 新会话召回该风格 → 纠正一条偏好」验收；③ 核对三平台 CI 构建产物齐全、`SHA256SUMS.txt` 哈希逐文件校验一致；④ 全量跑 §1.1 最终门禁与 §4 全部测试矩阵（含 PG↔SQLite 对拍），核对 `git status` 无遗漏临时文件、文档（README、01–03、运维手册）中路径、命令、参数与实际二进制 `--help` 输出完全一致 | A+B 共同 | 1–2 | T-MP4-1～4 | MP4 发布验收清单（逐项打勾记录）、真实宿主冒烟截图/日志摘要、最终文档一致性核对 |

**人日小计校验**：低值 `4+3+2+2+1 = 12`，高值 `6+4+3+3+2 = 18` → **12–18 人日**。

**MP4 完成定义（DoD）**（勾选状态与证据文件一一对应，未实际执行项不打勾冒充）：
- [x] `memtrace-personal` 保持「库 crate + CLI bin」结构，纯 CLI 模式 `serve` / `mcp --stdio` 在 Tauri 引入后行为不变且全部测试通过（用户永远有免桌面壳的纯二进制选择）。—— `src/lib.rs` + `src/main.rs` 薄壳，`serve_runner.rs` 库化供 CLI 与 Tauri 共用；个人子工作区全量测试与 `personal-stdio-smoke.py` 实测通过。
- [x] Tauri 桌面窗口复用同一套 `web/personal` 与本机 HTTP 安全层，单实例锁生效（双击两次只起一个后端实例），关闭应用时完成 WAL checkpoint 且无数据损坏。—— Linux Xvfb 真实 WebView GUI 冒烟 `scripts/desktop-gui-smoke.py` 实测：窗口自动 `#t=` 配对、键盘记录落 SQLite、二启退出码 0 且首实例窗口数 1、发 `WM_DELETE_WINDOW` 后退出码 0、`memory.db-wal` 0 字节、`desktop.lock`/`session.lock` 可重新锁定。
- [ ] Windows、macOS、Linux 三平台 CI 全部构建成功并上传对应产物与 `SHA256SUMS.txt`；Windows 本机冷机运行冒烟与至少 1 个真实 AI 宿主挂载闭环实测通过。—— **未在本机勾完的原因**：`.github/workflows/personal-release.yml` 矩阵、`personal-release-bundle.py` 无空格规范命名与 `SHA256SUMS.txt` 本地演练（含真实 `sha256sum -c` 通过）、`personal-stdio-smoke.py`（Linux release 实测）已完成，但本机宿主机未安装 Rust/Cargo 工具链、代码尚未推送 GitHub，三平台 GitHub runner 构建、Windows 本机 `.exe`/NSIS 冷机双击运行与外部真实 AI 宿主对话闭环尚未实跑。由用户在推送后触发 `Personal Release` workflow 补齐验证。
- [x] 性能标定报告数据完整可复现，明确给出个人版推荐的记忆规模舒适区间与向量检索拐点说明。—— 报告 `docs/personal-edition/04-performance-benchmark-report.md` 与原始 JSON `benchmarks/personal-perf-mp4.json`（另附无 mmap 消融留档 `benchmarks/personal-perf-mp4-pre-mmap-trial.json`）已产出，由 `scripts/bench-personal-isolated.py` 在 2GB / 零 swap / 4 核独立临时容器中跑最终冻结代码实测：1/10/20 万全项（含迁移与 mock HTTP）`rc=0` 且 `oom_kill=0`，sweep 2/3/4/5 万拐点补测全过；实测甜点容量阈值取最大实测达标点：工具层 dense P95≤80ms 达 5 万条情景向量档（P95=69.42ms），全通道 P95≤200ms 达 N=5 万档（P95=188.07ms），超目标项与未验证的近似索引路线均如实说明。报告全部表格由 JSON 自动生成。
- [x] 运维恢复手册成稿且「用备份文件恢复到新目录并启动」步骤由非编写者按文档逐步照做验证通过；Server §1.1 全部门禁通过。—— `operations-and-recovery.md` 成稿；自动化照做脚本 `scripts/verify-personal-ops-manual.py` 在隔离临时目录严格照手册步骤实测 9/9 通过（含恢复到全新目录并 `mcp --stdio` 读回全部快照前记忆、占用中拒绝 `MTX-DATABASE-IN-USE`、停服后原地恢复生成 `pre-restore-*`、FTS 重建与重嵌、密钥轮换与 `trust --remove`）；手册全部 `--flag` 与 `--help` 输出自动比对零漂移；Server §1.1 门禁在 MP4-5 回归记录见 README。

---

## 4. 测试策略、测试金字塔与对拍矩阵

### 4.1 测试金字塔分层

| 层级 | 测试对象 | 运行速度 / 外部依赖 | 所在目录（规划） | 运行频率 |
| --- | --- | --- | --- | --- |
| L0 纯函数单元测试 | `core::search_text`、`core::context_pack`、`core::embed_hash`、`core::domain`、`memtrace-bundle` 的打包/加密/Parquet/fold/验签、FTS5 `build_fts5_match` 生成、14 类 `row_to_record_json` 映射、配置生成器模板 | 毫秒–秒级；零 PG、零文件系统外依赖（内存字节/临时目录） | `memtrace-core` 与 `memtrace-bundle` 内 `#[cfg(test)]` / `tests/`，Personal 各模块单测 | 每次任务必跑 |
| L1 SQLite 引擎与不变量集成测试 | 迁移器、触发器不可变/擦除/`legal_hold`、写 Actor 并发、提交哈希链、`as_of` 双时态、四通道召回与 RRF、jobs 重嵌断点续跑、导入两阶段落库与幂等 | 秒级；仅本地临时目录 SQLite，无需 PG | `crates/memtrace-personal/tests/` | 每次任务必跑（无 Docker 也能跑） |
| L2 MCP stdio 协议与本机 HTTP 安全测试 | 子进程 stdio JSONL 纯净性、双时代协议握手、12 工具列表/Schema/未知参数拒绝、`--read-only` 拦截、`skill://` 读取；`/papi/*` 配对、Cookie/CSRF/Host/Origin/CSP 安全门 | 秒–十几秒级；仅回环 socket 与子进程 | `crates/memtrace-personal/tests/mcp_stdio.rs`、`papi_security.rs` | 每次合并必跑 |
| L3 前端 Vitest 与组件安全测试 | `web/personal` 页面交互、`<mark>` 片段纯文本渲染防 XSS、脱敏预览、冲突卡片、配置预览；`web/console` 回归 28 项 | 秒级；Node/jsdom | `web/personal/src/**/*.test.tsx`、`web/console` 现有测试 | 每次任务必跑 |
| L4 PG↔SQLite `.mtrace` 双向金标对拍 | §4.3 矩阵 A/B/C（跨 PostgreSQL 与 SQLite 真实导入导出） | 分钟级；需要 Docker 启动独立临时 PG 容器 | Server 侧专用集成测试 target（独立环境变量开启）+ `scripts/test-personal-interop.py` | MP3 起每次合并 + CI 必跑 |
| L5 浏览器 E2E 与桌面/宿主冒烟 | Playwright 驱动真实 `serve` 页面闭环、Tauri 桌面窗口冒烟、真实 MCP 宿主配置接入 | 分钟级；需浏览器/桌面环境 | `web/personal/e2e/`（Playwright）与发布 CI 冒烟脚本 | MP2/MP4 阶段验收必跑 |

### 4.2 六组核心测试矩阵（A–F）

**矩阵 A：导出 Schema 与域规则自验测试**
- **A-1 14 类全覆盖正向用例**：构造包含所有 14 种 `record_type` 非空数据（含擦除墓碑 Episode、已合并实体 `merged_into_entity_id`、多版本 `procedure_versions`、`observations` 多 `version_seq` 只导最新、`origin_identity_map` 非空）的 Personal 库执行导出 → 断言生成的 14 个 JSONL 文件全部非空（除业务上确为空的类型）、每行可被 `serde_json` 解析且 `record_type`/`record_version` 信封正确、`validate_record_by_type` 对全部记录返回空错误列表、整包通过 `verify_package_files`。
- **A-2 字段映射变异负向测试（防止假通过）**：故意构造几处映射 bug 的单元测试替身（如 `predicate_def` 忘把 `predicate_id` 改名 `name`、commit 缺 `policy_version`、`branch` `head_local_seq=0`、非擦除 revision 却 `state='retracted'` 带非空 revision_id）→ 断言导出预检**立即拒绝**并给出对应 Schema 字段错误。证明导出器的自验不是摆设。
- **A-3 擦除与证据脱钩断言**：对一个有 `evidence_links`（含 `span_start`/`span_end`/`quote_sha256`）的 Episode 执行擦除墓碑 → 导出包中该 Episode 记录**不含 `content` 与 `content_sha256`**，且对应 `evidence_link` 的 `span_start`/`span_end`/`quote_sha256` **全部为 `null`**，解包全文搜索确认被擦除敏感词在包的任何文件（含 JSONL、manifest、report）中都 **0 次出现**。

**矩阵 B：PG ↔ SQLite `.mtrace` 双向金标对拍（核心！）**

对拍统一夹具（Fixture）：一个包含中文与英文混合内容的富记忆空间，内含 12+ 个默认/自定义谓词、实体（含中文名、别名、合并重定向）、多 session 情景（含不同 `source_kind`/`trust_tier`/`modality`）、多版本修订链（纠正、撤回 `retracted` 事件、`SUPERSEDES`/`CONTRADICTS`/`CORROBORATES` 链接）、显式 `conflict_sets` 与开放争议、2 个 `context_blocks`（pinned 与非 pinned）、2 个技能（一个 `candidate`、一个 active 低风险但外部来源或用户审批激活，含 `skill_files` 与非脚本 `SKILL.md` 文件）、多条 `observations`。比较时采用「规范化投影比较器」：抽取双方数据库/对象中的语义字段元组（实体 canonical_name/aliases、Episode 非擦除原文 `content` 与 `content_sha256`、断言 `(subject_canonical, predicate_name, object, valid_during.from, valid_during.to, scope_hash, status 当前生效态)` 集合、证据链接 quote 文本区间与 `quote_sha256`、技能名称/版本数/rule/skill_files 哈希），**对集合做排序后深度相等比对**（因为跨库 `into_new_space` 导入允许 UUID 重映射，UUID 本身不要求相同，但映射一致性由 `origin_identity_map` 保证：同一来源 ID 映射到唯一目标 ID）。

| 场景编号 | 方向与条件 | 关键操作步骤 | 必须满足的断言 |
| --- | --- | --- | --- |
| **B-1 基础快照正向互通** | PG Server 导出 → Personal 导入 | 在临时 PG 中灌入统一夹具并导出 `.mtrace`（未加密 `snapshot`，含向量）→ Personal `import_plan` → `dry_run:false`+`plan_hash` 导入为新空间 | Personal 端规范化投影与 PG 源空间语义集合一致；`evidence_links` 的 `quote_sha256` 在源 Episode 原文对应字节区间切片哈希校验通过；技能全部为 `candidate`；`origin_identity_map` 行数等于导入映射记录数 |
| **B-2 反向导出回流** | Personal 导出 → 未经修改的 PG Server 导入 | 在 B-1 导入后的 Personal 库里：用 `memtrace_correct` 纠正 2 条事实、手动记录 3 条新中文 Episode（含特殊字符 `<memory_data>` 与 emoji）、新增 1 条冲突 → Personal 导出 `.mtrace` → 在临时 PG 里通过 Server **原生** `import_plan`（`dry_run` 预检）与 `import` 导入为**新 space** | Server `import_plan` 成功且 Schema/域校验 0 错误（证明包格式被 Server 官方路径接受）；Server 导入后查询新空间，规范化投影包含 Personal 的全部新增/纠正内容与正确 `valid_during`；被擦除 Episode 无正文；Personal 的 `origin_namespace` 来源信息在 Server 侧可追溯 |
| **B-3 age 口令加密往返** | 双向 | Personal 导出时用口令加密 → PG Server 导入（Server 已支持 age 解密，如 `pg_transfer.rs` 测试所示）；PG Server 加密导出 → Personal 导入 | 两边均成功解密并导入；错误口令在预检阶段报错且不写入任何业务行；包在磁盘上不是明文可读（grep 搜不到夹具特征字符串） |
| **B-4 同 profile 1024 向量直接复用** | 双向 | 两边都使用 `local_default()`（`mp_default`，dim=1024，`fingerprint_sha256` 相同）或同一 OpenAI 兼容模型 profile（通过本地 mock OpenAI HTTP server 返回固定确定性 1024 维向量，使两边模型环境完全可控）→ 导出含向量包 → 对方导入并选择向量复用 | 目标库 `reuse_vectors`（或 Personal 复用分支）计数等于预期条数，`reembed` 任务入队数为 0（或仅真正缺向量条目）；抽查若干条向量余弦相似度 ≥ 0.9999 |
| **B-5 同 1024 维但不同指纹拒绝复用** | Personal（哈希兜底 1024）→ Server（mock 神经模型 1024） | Personal 用离线哈希 `local_default`（1024 维）写入记忆并导出 → Server 配置 mock OpenAI 神经模型 profile（同样 1024 维但 `fingerprint_sha256` 不同）导入 | 验证系统**绝不因维度同为 1024 而错误复用语义空间不同的向量**：这些向量进入重嵌流程（`reembed_items` 计数 > 0），重嵌完成后向量空间为新模型分布（或 Personal 导入侧在 B-4 反向对称场景同样强制标 `reembed` 且 jobs 入队） |
| **B-6 非 1024 维模型跨端重嵌** | Personal（如 384 维 mock 模型）↔ Server（1024 维 `mp_default`） | Personal 配 mock 384 维 OpenAI 模型嵌入并导出（按 §8.3 不带向量行或标记目标重嵌）→ 导入 Server；反向把 Server 1024 维向量包导入 384 维 Personal 库 | 两端 `import_plan` 都正确报告向量维度不兼容并将相关条目归入 `reembed`；导入过程中 **0 次向量维度写入错误**；重嵌完成后目标库 dense 通道召回能命中相关条目（使用 mock 确定性向量保证语义可预期）；未重嵌完成前查询不 panic 且正常返回 BM25 结果与 warning |
| **B-7 双时态与历史一致性抽查** | 双向 | 夹具在不同历史时间写入/纠正/撤回同一谓词（构造至少 3 个历史时间点）→ 跨端迁移后，分别在源库与目标库查询 `as_of`（不同 `valid_at`/`known_at` 组合共 6 组）的 `memtrace_recall`/`memtrace_inspect` | 6 组 `as_of` 查询返回的当前有效事实语义集合在源库与目标库**完全一致**（历史回放能力跨库迁移后不失真）；`branch_history` 的 `local_seq_from`/`local_seq_to` 区间在目标分支状态流上闭合无空洞 |
| **B-8 幂等、篡改与闭包安全** | Personal 导入侧 + Server 导入侧 | ① 对同一 `import_plan_id` 连续执行两次确认；② 篡改 staging 内某 JSONL 一字节后提交正确 `plan_hash`；③ 构造一个包含悬空 `from_revision_id`（引用包内不存在的修订）的畸形包（或仅导出部分修订） | ① 第二次返回已完成状态或幂等成功，目标空间行数不翻倍；② 拒绝导入且业务表 0 新增（哈希/签名不匹配）；③ 导出侧闭包过滤保证 `revision_links`/`evidence_links` 不引用未导出修订；若畸形包绕过闭包进入 `verify_package_files` 域校验则被域规则（`validate_record_domain_codes` / `cross_record_slot_and_history_codes`）拒绝且事务完整回滚 |

**矩阵 C：ContextPack 与检索同源对拍**
- **C-1 共享组装函数字节级对拍（硬性 100% 相等）**：构造同一组 `Vec<ContextCandidate>`（覆盖五分区、`core_blocks` 超长截断、`procedures` active/candidate 混合、`budget_tokens` 分别给 `100`/`800`/`100000`、含伪造 `</memory_data>` 闭合标签注入文本、`external_untrusted` 来源、身份横幅切换 `identity_policy` 与 `persona_transfer_authorized`）→ 直接调用共享 `assemble_context_pack`（自然一致），并验证 **Server 侧 `recall.rs` 与 Personal 侧各自的检索后处理函数把内部行转成 `ContextCandidate` 后调用共享函数所得 `AssembledPack.text` 与 `trace_items` 字节相等**（对「同一候选输入」而言 100% 确定性一致）。
- **C-2 跨存储召回行为对拍（诚实边界：不断言 BM25 绝对分值相等）**：**事先明确承认并记录**：PG 侧全文排名使用 `pg_textsearch`/`ts_rank` 系列打分，SQLite 侧使用 FTS5 `bm25()` 公式，两者的 IDF/TF 饱和与长度归一化常数不同；向量 cosine 则因共享同一 profile 与 L2 归一化而可直接比较。因此对「PG 灌统一语料、SQLite 灌同一语料」固定 30 条查询断言：
  1. 对 15 个无歧义精确关键词查询（含中文专有名词如「星桥网关熔断阈值」、英文错误码 `ERR_CONN_RESET_402`）：两边 Top-5 命中的目标文档集合交集 **≥ 3 条**，且夹具中的标准答案文档都在两边 Top-5 内；
  2. `as_of` 历史时间过滤（`valid_at`/`known_at`）返回的对象 `revision_id` 集合 100% 相等（过滤条件逻辑与分数无关，必须严格相等）；
  3. 双通道/四通道消融（只开 bm25、只开 dense、开全部）在 30 条查询上召回集合变化方向一致，且 RRF 融合后原双通道都命中的强相关文档排名平均不劣于单通道最差排名（与 `fuse_rrf_weighted` 单调性性质一致）；
  4. 共享 `escape_boundary_markers` 与身份横幅文本在两边产出的 ContextPack 文本片段中格式完全一致。

**矩阵 D：SQLite 不变量与双时态四象限测试**
- 触发器负向 12 条（6 张不可变表 × UPDATE/DELETE 各 1 条）、`audit_log` 改删拒绝、Episode 擦除后二次擦除拒绝、擦除后尝试回写 `content_json` 拒绝、`legal_hold=1` 擦除拒绝、非法 `state`/`link_type`/`cardinality` CHECK 拒绝、`object_entity_id` 与 `object_value_json` 同时非空或同时 NULL 拒绝（`CHECK ((... IS NOT NULL) <> (... IS NOT NULL))`）。
- `as_of` 四象限：固定两个历史时间点 `t1 < t2`，分别在 `valid_at ∈ {t1, t2}` × `known_at ∈ {t1, t2}` 下验证返回修订恰好是当时「已知且生效」的版本；在 `expected_head_local_seq` 不匹配时提交返回 `MTX-BRANCH-HEAD-CONFLICT` 且 `space_commits` 行数不变（事务整体回滚）。

**矩阵 E：本机 HTTP 与桌面安全测试**
- 完整执行 `T-MP2-6` 的 Host 伪造/DNS rebinding、跨 Origin/Sec-Fetch-Site CSRF、缺自定义头、无 Cookie/过期 Cookie/重放配对码拒绝矩阵；附加测试：对 HTTP `/mcp` 端点同样验证上述鉴权（防止只保护了 `/papi` 却让攻击者绕过直接调 `/mcp`！）；验证 CSP 头阻断内联脚本；验证 `Cache-Control: no-store` 避免浏览器缓存敏感记忆 API 响应。

**矩阵 F：MCP stdio 纯净性、协议与打包二进制冒烟**
- 子进程 stdout 逐行 JSON 解析 100% 通过（包含触发 panic 路径或错误参数时——若业务错误被捕获返回 JSON-RPC error 则 stdout 仍是 JSON；严禁 panic 往 stdout 写内容）；stderr 重定向到管道读满也不阻塞（防止 stderr 缓冲区写满导致子进程死锁的隐蔽 bug——**stdio 测试必须持续并发消费 stderr 管道！**）；工具入参 schema 与 `SchemaRegistry` 校验一致；`--read-only` 下尝试所有写工具均返回权限拒绝且数据库文件哈希前后不变；编译 release 二进制后拷入无源码空目录跑 `init` → `mcp --stdio` 全流程冒烟通过。

### 4.3 双向金标 CI 运行与隔离方案

1. **临时 PG 生命周期（已实现）**：测试脚本 `scripts/test-personal-interop.py` 读取 `docker-compose.yml` 确认项目标准 PG 镜像（`memtrace/pg:18`）与 `command` 启动参数，启动命名 `memtrace-interop-<run_id>` 且带 `--label memtrace.test=personal-interop` 的临时容器；端口参数用 `-p 127.0.0.1::5432`（Docker 自动分配宿主机空闲端口并绑定回环地址，Windows Docker Desktop 与 Linux 均兼容）并打印 `docker port` 结果。builder 模式下临时 PG 接入 builder 所在 Docker 网络供 builder 内测试与 Server 进程访问，原生 Linux CI 模式下宿主机测试通过 `docker port` 解析出的 `127.0.0.1:<随机端口>` 访问。
2. **清理保证**：脚本用 `try/finally`（或 Rust Drop guard）确保成功、断言失败、Ctrl-C 时都执行 `docker rm -fv <容器名>` 删除容器与挂载卷；脚本开始时只清理带本脚本特定标签 `--label memtrace.test=personal-interop` 的残留容器，绝不按模糊名字批量删 PG 容器。
3. **默认与 CI 开关**：日常开发执行 `cargo test -p memtrace-personal` 只跑 L0–L2（不需要 Docker）；设置 `MEMTRACE_PG_INTEROP=1` 或运行专用脚本才触发 L4 矩阵 B/C；CI 在 MP3 完成后把它作为合并必过独立 job。

---

## 5. 性能目标与标定原则（设计目标，非未测先吹的承诺）

> **MP4 正式标定报告已产出**：见 [04-performance-benchmark-report.md](./04-performance-benchmark-report.md)（含最终冻结代码在 2GB / 零 swap / 4 核硬隔离下的 1/10/20 万全项实测、`sweep` 中间档拐点曲线、真匿名内存与可回收 mmap 文件页分离口径、mock OpenAI HTTP 嵌入延迟对比与一键复现命令；原始 JSON 在 `benchmarks/personal-perf-mp4.json`）。

以下数字是研发设计目标，用于指导架构取舍（如选精确向量扫描而非重型扩展），**最终以 `T-MP1-8` 初测与 `T-MP4-3` 正式标定报告实测值为准**，发布说明里只写实测值并注明硬件环境：

| 指标 | 设计目标（10 万条记忆规模、本地 NVMe SSD、release 构建） | 关键实现保障 |
| --- | --- | --- |
| 快速记录写入（`remember` 单条 Episode） | P95 < 50 ms（不含外部模型抽取 HTTP 时间） | 单写 Actor 避免写锁竞争与连接池开销；`synchronous=NORMAL` + WAL；一次事务内写齐 Episode/FTS/commit/audit |
| 全文检索（FTS5 `bm25`） | P95 < 30 ms | `to_index_terms` 预分词控制索引膨胀；`build_fts5_match` 限制有效 token 数（如查询词串超上限截断到前 64 个 token）避免超长 OR 查询拖慢；合理的 `LIMIT`（候选池取 50–100 条进 RRF 而非全表取回） |
| 向量检索（1024 维 L2 归一化精确内积扫描） | 10 万条 P95 < 80 ms；5 万条 P95 < 40 ms | BLOB 连续字节按 `chunks_exact(4)` 迭代累加 `f32` 内积（Rust release 自动 SIMD 向量化），分块读避免额外堆分配；**绝不对未匹配维度或错误字节长度的 BLOB 做越界转换** |
| 端到端 `recall` / `context`（不含模型嵌入请求） | P95 < 200 ms | 四通道候选池各取 Top-N 后一次 RRF + 一次 `assemble_context_pack`；trace 写入放在返回前异步批量或同事务轻量插入（权衡后取同事务保证 `why_recalled` 立即可查） |
| MCP stdio 握手与工具列表 | `initialize` + `tools/list` < 500 ms（进程已启动后） | `SchemaRegistry` 全局 `LazyLock` 一次初始化；工具列表预构建不每次重新拼大 JSON |
| 冷启动（CLI 进程启动到 SQLite 可用） | < 1.5 s（无库初始化场景） | 不在启动时同步跑全量向量校验或全表扫描；完整性快速检查 `PRAGMA quick_check` 仅按需由 `doctor` 触发 |
| `.mtrace` 导出 / 导入吞吐（1 万条富记录） | 导出 < 10 s、导入落库 < 30 s（不含重嵌模型推理） | 单事务批量参数绑定插入、FTS 在外部内容表同步维护、Parquet 批量列式编码 |

**MP1 实测性能基线（2026-12-27，Windows WSL2 Docker 虚拟化环境，`memtrace-personal` 本地 crate 以 `opt-level = 3` 编译、第三方依赖 dev 构建）**：
- 2,000 条含中文/英文的完整 Episode 经 `memtrace_remember` 全链路写入（含单写 Actor 事务、`batch_hash` 哈希链、FTS5 索引同步、L2 向量计算入库）：总耗时 **2.61 秒**（约 **765 次/秒**）；
- 2,000 条记忆规模下完整四通道 `recall`（FTS5 + dense + RRF + 快照/trace 落库）：P50 **27 ms**、最大 **39 ms**（显著优于 200 ms 设计目标）；
- 额外预置 10 万条 1024 维 f32 向量（共 102,000 条向量约 418 MB）做全量流式余弦扫描：P50 **164 ms**（min 161 ms / max 176 ms，SQLite `row.get_ref` 零拷贝切片读取 + 4 路累加器内积）。实测定位表明该耗时主要消耗在 **SQLite 游标逐行 `sqlite3_step` 与 record header 解码 / B-tree 页遍历**（约 1.5 µs/行），纯 f32 内积计算仅占小部分；因此个人实际检索在几千至几万条规模下 dense 扫描约为十几至几十毫秒（1 万条按比例约 16 ms），且 `search.rs` 已强制按 `model_profile_id` + `model_fingerprint` + `dim` 过滤杜绝跨模型向量误算。若用户向量规模长期超过 10–15 万条，可按 OD-P3 预留 `sqlite-vec` 或「先元数据/FTS 缩候选池再取向量」策略进一步优化，避免每次全表扫向量列。
- 另记录 MCP 并发实测事实：MCP 协议本身允许服务端并发处理请求并乱序返回响应（tokio 任务调度为 LIFO 倾向），因此 handler 内加互斥锁无法还原原始报文顺序；个人版与 Server 一样按协议并发处理请求，客户端/宿主对「写完立即读」有顺序依赖时应等待上一次工具调用响应后再发起下一请求（真实 AI 宿主的工具调用循环天然如此）。

**容量边界与演进路径（写进产品文档让用户有正确预期）**：
- **≤ 15 万条记忆**：SQLite + 纯 Rust 精确向量扫描是个人电脑甜点区，零外部扩展依赖、零 SQL 注入面、备份就是一个文件。
- **15–30 万条以上**：向量扫描线性增长（30 万 × 1024 维 f32 ≈ 1.2GB 向量数据），内存带宽与磁盘分页压力增大。到 `T-MP4-3` 若实测超过 80ms 目标，方案预留两个开关（按实测择优）：① 编译 feature 引入 `sqlite-vec` 用原生 `vec0` 虚拟表做 KNN（需验证跨平台静态编译与 `cargo deny` 许可 MIT）；② 纯 Rust 两阶段检索（先用 `LocalFeatureHashEmbedder` 或标量量化 i8 粗排 Top-2000 再用 f32 精排，内存带宽降至 1/4）。**在个人规模验证前不把复杂 ANN 索引当首日依赖。**

---

## 6. 风险登记册与回退预案

| 编号 | 风险描述 | 概率 | 影响 | 预防与缓解措施 | 回退触发条件与具体动作 |
| --- | --- | --- | --- | --- | --- |
| **R-01** | 引入 `rusqlite` 后 `libsqlite3-sys` 出现双版本（现有 `Cargo.lock:1965` 已有 `0.30.1`，若新 `rusqlite` 版本区间要求 `>=0.31` 会并存两个 SQLite 编译单元，可能导致符号冲突 `links = "sqlite3"` 直接报链接冲突） | 中 | 高（阻塞编译） | ① MP1 `T-MP1-1` 第一步先跑 `cargo tree -i libsqlite3-sys` 查清 `0.30.1` 是谁引入（可能是 dev-dependency 或其他工具 crate）；② 选择与 `libsqlite3-sys 0.30.x` 兼容的 `rusqlite 0.32.x` 精确版本，若 Cargo 解析到更新版本用 `cargo update -p libsqlite3-sys --precise 0.30.1` 锁回；③ CI 加 `cargo tree -i libsqlite3-sys --target all` 断言唯一版本（dev 依赖若拉不同版本也会触发 links 冲突，故要全 target 检查） | 若 `cargo build` 报 `links` 冲突或 `libsqlite3-sys` 双版本无法通过锁版本消除：立即把 `rusqlite` 降到与现有 `libsqlite3-sys` 严格匹配的版本线，或回退 `T-MP1-1` 的依赖改动重选兼容版本，**绝不强行 fork 或删依赖绕过** |
| **R-02** | MP0 抽取 `context_pack` / `search_text` / `build_manifest` 时引入 Server 细微行为漂移（例如候选字段少传一个、错误码字符串改了、`is_protocol` 变化导致报错前缀变化） | 中 | 高（破坏现有多智能体服务端） | ① 薄包装函数 100% 保留原函数签名与 `MResult`；② `PackError` 用与 `StoreError` 同名构造器保留原错误码与 `is_protocol`；③ `recall.rs` 只替换纯组装段，PG SQL 与落库 SQL 一字不改；④ 每个小任务单独编译并跑现有 65 测试 | 任何现有测试失败时先二分定位到具体搬迁文件；若一个工作日内不能在不改测试的前提下修复为纯等价变换，**单独回退该模块的抽取改动**（保留 `memtrace-bundle` 骨架与已完成无争议部分），拆小重做，绝不让坏抽取混入后续 MP1 |
| **R-03** | 中文检索体感差异：FTS5 `bm25()` 与 PG `pg_textsearch`/中文检索打分分布不同，或中文 bigram 重叠导致短词噪声召回 | 中 | 中（搜索不准影响口碑） | ① 两端共用 `to_index_terms` 保证词项完全同源；② `bm25(items_fts, w_title, w_body)` 给标题/实体名权重高于正文；③ 查询侧默认对多 token 用 OR 召回但按 bm25 排序 + RRF 多通道互补（dense/graph/time 通道补偿关键词漏召）；④ 建立 30–50 条带标准答案的中文查询评测集（C-2），持续量测 Top-5 命中率 | 若评测集中文 Top-5 命中率低于预期（如 <80%）：优先调 `bm25()` 列权重、调候选池大小与 RRF 通道权重常量（core 常量若调整须同时跑 Server 测试确认无副作用，必要时给 personal 传自定义权重参数——在 `assemble_context_pack` 抽取时预留 `RrfWeights` 参数而非写死全局常量，提前规避此问题）；不引入笨重外部分词词典作为首选救火手段 |
| **R-04** | 纯 Rust 向量精确扫描在个人重度使用（>15–20 万条 1024 维向量）后变慢、内存占用升高 | 中 | 中 | 向量存 L2 归一化 `f32` BLOB 分块扫描；查询时限制只扫描当前有效/候选过滤后的向量（若 SQL 先按 `as_of`/类型过滤缩小行集再取向量，可大幅减少扫描量——实现时优先「先过滤元数据缩小候选池再取向量算余弦」的 SQL 策略） | `T-MP4-3` 标定显示 20 万条 P95 持续超过 80ms 目标 50% 以上：在发布文档明确甜点容量上限，并提供 `sqlite-vec` feature 或粗排-精排两阶段检索选项（按 §5 实测择优落地其一） |
| **R-05** | 跨端向量误复用（同维度不同模型）或导入后大规模重嵌耗时过长，导致向量召回质量突然下降 | 中 | 高（模型拿错向量搜出无关记忆） | ① 强制 `dim` + `EmbeddingProfile.fingerprint_sha256` **双匹配才复用**（B-4/B-5/B-6 专门测这个陷阱）；② 重嵌期间 dense 通道只使用「`embeddings` 表中 `model_profile_id` 等于当前生效 profile 的向量」（**在 `embeddings` 查询条件里强制带 `model_profile_id = ?` 或校验向量 `source_text_sha256` 对应 profile 一致，从 SQL 层彻底杜绝新旧模型向量混查！**）；③ 重嵌任务分批（如每批 32–64 条）入 `jobs` 表带 checkpoint 可断点续跑、失败退避重试、进度可见 | 发现任何新旧 profile 向量混查迹象（B-5 失败）：立即修复 `embeddings` 查询的 profile 过滤条件并在导入后将所有 profile 不匹配的存量向量标记隔离，宁可全部走 BM25 也不返回错配向量结果 |
| **R-06** | 本机 HTTP 安全配对与用户体验打架：浏览器策略、隐私插件或宿主 HTTP MCP 客户端导致 Cookie/自定义头/Origin 校验误杀正常请求；或用户把端口绑到非回环 | 中 | 高（安全漏洞或用户打不开界面） | ① 监听地址代码写死 `127.0.0.1` 字面量，不提供 `--host` 参数（从源头杜绝误绑公网）；② 配对链接 fragment `#t=` 自动完成配对，用户零手工输入；③ Cookie `SameSite=Strict` + 自定义头 + Host/Origin 白名单分层防护，文档 02 的安全矩阵 E 全部做成自动化测试 | E 组任一安全用例失败 → **一票否决发布**；若是正常浏览器兼容性问题导致误拦，修复方式限于白名单与前端请求头修正，**绝不通过放宽 Host 白名单为任意域名或去掉自定义头来图省事**；用户实在遇到代理插件问题可退回纯 stdio MCP 挂载（不依赖 HTTP） |
| **R-07** | stdio 模式 stdout 被 `println!`、`dbg!`、tracing 默认 subscriber 或某个底层 crate 输出污染，导致 Claude Code/Cursor 报 JSON 解析错误、MCP 断连 | 中 | 高（MCP 直接不可用，极客用户最常见痛点） | ① `main` 入口第一行初始化 stderr-only 日志，全局禁止裸 `println!`（在 `mcp --stdio` 代码路径加 `#[deny(clippy::print_stdout)]` 模块级 lint！clippy 可直接编译期拦截 `println!`/`print!`）；② 子进程测试每次合并强制跑，且用足够大输出（如读大技能文件）把 stdout/stderr 管道打满测试并发消费不阻塞 | CI stdio 测试只要发现一行非 JSON 数据立即失败并打印污染行内容定位来源；发布前若发现未消除污染，阻断 stdio 发布并将 HTTP 模式作为临时绕行说明 |
| **R-08** | Tauri 三平台打包、代码签名与 macOS 公证成本超预期（需要 Apple Developer 年费账号、Windows 证书采购与审核，未签名二进制被 SmartScreen/Gatekeeper 拦截吓退用户） | 高（对外分发层面必然遇到未签名提示） | 中（不阻塞软件功能，影响普通用户首次打开体验） | ① 严格按 C 方案分两步走：MP3 完成的**单二进制内嵌 Web UI + stdio MCP** 本身就已具备完整个人版能力（用户只需下载一个 exe/二进制，跑 `serve` 自动开浏览器或 `mcp --stdio` 挂 AI），完全可以先行公开发布收集反馈；② Tauri 作为薄壳只是加分项（`T-MP4-1` 复用同一套代码，不重写 UI）；③ 未签名阶段提供 `SHA256SUMS.txt` 校验与清晰图文放行指引 | 若 W12 末签名证书/Apple 账号未就绪：按期发布**未签名桌面测试包 + 正式签名的单二进制 CLI 版本（若有签名证书则签 CLI，否则附 SHA-256）**，不在发布前夜为等证书无限期跳票 MP3 预览版；若 Tauri bundler 在某 Linux 平台依赖（如 webkit2gtk 版本）卡住超过 2 天，首发该平台先提供单文件二进制，Tauri Linux 包随后续小版本补齐 |

---

## 7. 首周（W1）启动清单（OD-P1–OD-P6 确认后立即可执行）

以下清单假定用户回复确认 OD-P1–OD-P6（或指定修改项）并明确授权开始开发。每天结束都应满足「可编译、Server 测试全绿」。

### 第 1 天：基线固化与开工前核对
- [ ] 核对用户确认的 OD-P1–OD-P6 最终取值（若某项与推荐默认值不同，先同步修订 `README.md`、01/02/03 对应段落与受影响任务估算，保持文档与计划一致再写代码）。
- [ ] 按 OD-P6 处理现有未 commit 的 P0 管理台改动：
  - 若用户明确授权 commit：先跑一遍 §1.1 基线测试确认当前 P0 成果是绿的，再 `git status` 检查只包含管理台 P0 与相关文档/脚本改动、排除临时文件后执行一次原子 commit（commit message 由执行时按仓库提交风格拟定并告知用户）；
  - 若用户选择不 commit：与用户确认继续在当前工作区叠加 MP0（不执行任何会丢改动的 git 命令），并额外记录当前 `git diff` 统计以便区分 MP0 新增改动。
- [ ] 执行基线命令并记录输出摘要：`cargo test --workspace --locked`（确认 65 项基线）、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`python scripts/validate-deployments.py`、`cargo tree -i libsqlite3-sys`、`cd web/console && npx vitest run`（确认 28 项）。
- [ ] `docker ps` 确认 `memtrace-server`（`http://127.0.0.1:8765/console`）与 `memtrace-postgres` 状态 healthy，本阶段全程不对其执行 `docker compose down` 或重建。

### 第 2–3 天：执行 `T-MP0-1`、`T-MP0-2`，推进 `T-MP0-3`
- [ ] 完成 `T-MP0-1`：整理 14 个 `record_type` ↔ `$defs` 映射核对表（直接对照 `schemas.rs` 的 `RECORD_TYPE_TO_DEF` 与 `mtrace-records.schema.json` 打印核对）与 `verify.rs` 校验顺序摘要，确认 `libsqlite3-sys` 现有引入方结论写入任务记录。
- [ ] 完成 `T-MP0-2`：新建 `crates/memtrace-core/src/search_text.rs`（把 `store/src/search_text.rs` 代码搬入），`core/src/lib.rs` 声明 `pub mod search_text;`，原 `store/src/search_text.rs` 替换为 `pub use memtrace_core::search_text::*;`；补齐分词、token 估算、脱敏纯单测；跑 `cargo test --workspace --locked` 确认全绿。
- [ ] 推进 `T-MP0-3`：依次迁移 `EmbeddingProfile`（处理 `impl` 方法 `SResult` → `CoreError` 返回类型调整与 `error.rs` 已有 `From<CoreError>` 自动转换验证）、`ProcVersionSpec`、`normalize_procedure_activation`、`default_predicates`、`embed_feature_hash`；每迁移一个就跑一次相关 crate 测试。

### 第 4–5 天：完成 `T-MP0-3`、启动 `T-MP0-5` 骨架并做周末回归
- [ ] 完成 `T-MP0-3`：确认 `LocalFeatureHashEmbedder::embed_batch_sync` 已改调 `core::embed_hash::embed_feature_hash` 且向量输出与原实现对同一输入一致（写对照单测验证维度、L2 范数为 1、非零向量确定性索引分布），store 原公开路径全部 `pub use` 兼容。
- [ ] 创建 `crates/memtrace-bundle` crate 骨架（`Cargo.toml` 加入 workspace、`PackError` 与 `PResult`、3 个构造器、`Display`/`Error` impl，在 `memtrace-store/src/error.rs` 写 `From<PackError> for StoreError` 并配双向字段保持单测），先迁入 `archive` 模块并在 `memtrace-mtrace/src/archive.rs` 写好薄包装（跑通编译与 tar/防穿越测试），作为 `T-MP0-5` 的样板供第 2 周并行推进 `crypto`/`parquet_io`/`verify`/`bundle` 上半部。
- [ ] **第 1 周末验收检查（全部满足才算第 1 周达标）**：
  - [ ] `cargo test --workspace --locked` 全绿（基线 65 项 + 本周新增纯单测）；
  - [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings` 0 警告；
  - [ ] `git diff --exit-code -- migrations/` 无输出（退出码 0），`Cargo.lock` 外部第三方包集合与基线一致；
  - [ ] `memtrace-core` 新增代码零 `sqlx` 引用；
  - [ ] Docker `memtrace-server` 与 `memtrace-postgres` 仍 healthy，`http://127.0.0.1:8765/console` 可正常访问；
  - [ ] 工作区未遗留任何临时测试数据库、临时 `.mtrace` 文件或未跟踪的构建垃圾（除被 `.gitignore` 忽略的 `target/`、`node_modules/`）。

---

## 8. 与开放决策（OD-P1–OD-P6）的联动说明

本计划中的人日、周排期与任务内容均按 **OD-P1 至 OD-P6 全部取推荐默认值** 编制：

| 决策项 | 推荐默认值对本计划的影响位置 | 若用户改选备选方案的调整方式 |
| --- | --- | --- |
| OD-P1 仓库位置 | 全部 WBS 放在现有 monorepo（`crates/memtrace-personal`、`web/personal`、新 `memtrace-bundle`） | 若改为另建独立 Git 仓库：MP0 仍建议在 monorepo 完成纯抽取并发布/打 tag 共享 crate，Personal 仓以 git/path 依赖引入；增加跨仓 CI 与版本同步约 **3–5 人日**（主要加在 MP1 入口与 MP4 发版） |
| OD-P2 首发形态 | 默认先单二进制内嵌 UI（MP0–MP3），MP4 再套 Tauri 2 | 若选「只做 Tauri 不维护纯 `serve` CLI」：**不建议**（会失去 `mcp --stdio` 无头子进程的清爽交付与 Linux 服务器友好性）；若坚持只做 Tauri，仍需保留 `mcp --stdio` 二进制入口供宿主拉起，实际省不掉多少工作量，反而把 Tauri 调试提前混入 MP1–MP3，工期预计净增 2–3 周 |
| OD-P3 检索方案 | 默认 FTS5 `unicode61` + `to_index_terms` + 纯 Rust 向量精确扫描 | 若改选 `sqlite-vec` 作为默认向量索引：在 `T-MP1-2`/`T-MP1-4` 增加约 **3–5 人日**做跨平台静态编译、vec0 表迁移与 `cargo deny` 验证，且向量导出/重嵌双写逻辑要同步适配 vec0 虚拟表；若改 jieba 中文分词器：额外引入分词词典文件打包与分词版本一致性（跨 `.mtrace` 迁移后查询分词一致性）问题，需重新评估 R-03 |
| OD-P4 MCP 契约 | 默认 12 工具全保留并对齐共享 Schema | 若改为只暴露 6–7 个工具子集：`T-MP1-5` 可省约 3–4 人日、`T-MP1-7` 省约 0.5–1 人日，但失去与 Server 工具习惯及 `mcp-tools.schema.json` 的统一校验复用，且挂过 Server 的 Agent 技能模板迁到个人版可能调不到工具；需同步更新 01/02 中所有「12 工具恒等」门禁为「N 工具白名单」 |
| OD-P5 嵌入默认策略 | 默认 `LocalFeatureHashEmbedder`（`core::embed_hash` 纯函数，1024 维）离线兜底 + 本机 OpenAI 兼容模型可切换 | 若改为打包 ONNX Runtime 内置小模型：会增加运行时动态库/模型权重分发体积（30–80MB）、许可证审核（`cargo deny` 之外的模型权重许可证）与三平台推理线程稳定性调试，`T-MP1-6` 与 `T-MP4-2` 预计合计增加 **6–10 人日**及模型下载带宽运维成本 |
| OD-P6 基线 commit | 默认建议先单独 commit P0 管理台成果再开 MP0（需用户明确授权） | 若选不 commit 直接叠加：不阻塞 MP0 开发，但按 §1.2 记录初始 `git diff` 快照，后续排查 Server 回归时需额外人工区分 MP0 前已有改动 |

确认这些默认值后，回复「按推荐默认值开始开发」即可从 §7 首周清单正式动工。
