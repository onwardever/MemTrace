# Personal 版阶段实施记录归档（MP0–MP4）

> 本文归档 2026-12-26 至 2026-12-27 各阶段（MP0–MP4）开发时的原始实施记录与当次测试快照。部分数字（如当时的主工作区 91/92/93 项测试计数）和“未执行 git commit”等状态描述属于历史时点记录；仓库现已提交并推送至 GitHub `onwardever/MemTrace`，当前最新测试计数见根 [`README.md`](../../README.md) 与 [`../benchmarks-and-verification.md`](../benchmarks-and-verification.md)。

## 各阶段原始记录

- 实施进度：
  - **MP4（代码实现完成；本机/容器内可验证项全部通过）**：
    - **`serve` 库化与共享生命周期**：`serve_runner.rs` 提供 `start_local_server`/`RunningLocalServer`（`shutdown()` 停 HTTP accept → 停 jobs worker → `PRAGMA wal_checkpoint(TRUNCATE)` → 释放引擎与 `session.lock`），CLI `serve` 与 Tauri 薄壳共用同一入口（默认数据目录 `default_data_dir` 也统一，桌面支持 `--data-dir`/`MEMTRACE_HOME`）；`db.rs` 新增 `DbHandle::checkpoint_wal_truncate()`。
    - **Tauri 2 桌面薄壳（`desktop/src-tauri`）**：独立 Cargo 工作区（根 `exclude`），`path` 依赖 `memtrace-personal`，`frontendDist` 复用 `web/personal/dist`（零 UI 分叉），进程内绑定 `127.0.0.1:0` 随机回环端口并在主线程建窗加载 `#t=` 配对链接（自动配对抹 hash），导航白名单仅当前实例 `http://127.0.0.1:<port>` 与 `about:blank`，`tauri-plugin-single-instance` + `desktop.lock` OS 锁单实例，`capabilities` 仅 `core:default`，关闭窗口异步优雅停机后退出（`windows_subsystem="windows"` 无控制台黑框）。Linux Xvfb 真实 WebView GUI 冒烟 `scripts/desktop-gui-smoke.py` 在最终 Personal 内核上复测通过：键盘输入 + Ctrl+Enter 落 SQLite（`episodes` 计数为 1）、二启退出码 0 且窗口数 1、`WM_DELETE_WINDOW` 优雅退出码 0、WAL 0 字节、`desktop.lock`/`session.lock` 可重新锁定（并修复脚本 X11 查窗与主线程写 `desktop-window.json` 之间的毫秒级竞态，改为条件轮询）；截图人工复核中文界面与「已记住这条内容」正常显示。
    - **三平台发布 CI 与脚本**：`.github/workflows/personal-release.yml`（`portable-cli` 四 runner：Windows x64、macOS arm64 `macos-15`、macOS Intel x64 `macos-15-intel`、Linux x64 `ubuntu-22.04`；`tauri-desktop` 三 runner：Windows NSIS、macOS arm64 `.dmg`、Linux `.deb`+`.AppImage`；统一绝对 `CARGO_TARGET_DIR` 与 `--locked`；`publish` 按 tag `v*` 或手动确认 `publish_release=true` 触发上传并附未签名说明）。`scripts/personal-release-bundle.py` 生成**无空格 ASCII 规范文件名**（避免 GitHub Release 把空格改写为 `.` 导致下载后 `SHA256SUMS.txt` 校验失配）、Tauri job `--no-cli` 只打桌面包避免与便携 CLI 同名冲突、`sum` 模式只收 `memtrace-personal*` 白名单文件（GUI 冒烟截图单独作为 CI workflow artifact）；真实 Linux release 二进制 `--smoke` 打包与真实 `sha256sum -c` 演练通过，模拟三平台带空格原始产物汇总与截图排除演练通过。`scripts/personal-stdio-smoke.py` 跨平台冒烟（12 工具、纯 JSON stdout、只读拒写且 DB 哈希不变、`doctor`）在 release 二进制实测通过。
    - **运维恢复、升级与维护命令**：新增 CLI `rebuild-indexes`（核对 `search_docs` + 清孤儿 + FTS5 官方 `rebuild` + `quick_check`）与 `reembed --offline-hash` / OpenAI 参数（验证连通与维度 + 切换 profile + 同步跑 jobs 至空闲 + checkpoint，汇总 `ok` 严格包含 `jobs_failed_total==0`）；`operations-and-recovery.md` 覆盖数据目录/备份/损坏自救/找回配对/升级回滚/双向迁移/密钥隐私 7 大节，`release-notes-template.md` 含精确产物命名表、未签名放行说明与 FAQ。`scripts/verify-personal-ops-manual.py` 严格照手册在隔离临时目录实测 **9/9 全过**（含恢复到新目录并读回全部快照前数据、`MTX-DATABASE-IN-USE` 占用拒绝、`pre-restore-*` 安全备份、`rebuild-indexes` 与 `reembed` 实测、三次密钥轮换 `key_id` 互不相同与 `trust --remove` 生效），手册全部命令 `--flag` 与二进制 `--help` 自动比对零漂移。
    - **MP4 实测抓出并修复的真实缺陷（均已回归验证）**：① 早期 10 万导出/导入在 builder 内 `Value` 树与 Parquet 多缓冲深拷贝 OOM（137），已全链路流式化 + Parquet 分批 ZSTD 压缩（`Cargo.lock` 外部包 0 新增）+ 导入事务轻量化与阶段 `malloc_trim`；② SQLite 默认 `mmap_size=0` + 2MiB 页缓存引发 `pread` 系统调用风暴（实测 10 万进程 46 秒内新增 2,570 万次 `read()`），开启 `mmap_size=4GiB` 后读系统调用降两个数量级以上；③ 检索候选先行 + 窄列 `json_each` 有效性核验 + 带扫描序号 `seq` 的有界 Top-2000 堆（快慢路径严格同序由差分测试保证），非 `dense` 查询不再预先计算嵌入向量（纯 BM25 在 OpenAI provider 下也不发 HTTP 嵌入调用）；④ **重嵌分页截断真实产品缺陷**：原 `jobs` 先 SQL `LIMIT 2000` 再在 Rust 过滤已嵌项，导致超过 2000 条的库在嵌完前 2000 条后误判完成（3000 条实测只产出 2000 条向量却显示成功），已改为 SQL 内 `NOT EXISTS` 过滤缺失向量后再限量并补 2300 条分页回归测试；⑤ `jobs` `UNIQUE(space_id, kind, dedupe_key)` 导致同 profile 第二次 `reembed` 撞唯一约束报错，已改为原位重入队（幂等安全）；⑥ `reembed` CLI `ok` 原漏查 `failed` 任务数，现严格要求 `jobs_failed_total==0`；⑦ 发布 CI 子工作区默认 target 路径与根路径不一致、`CARGO_TARGET_DIR` 相对路径在 `cd desktop` 下歧义、Tauri 产物名带空格会被 GitHub Release 改名等隐患在本地审查与演练中提前修复。
    - **MP4 正式性能与内存标定（最终冻结代码、2GB / 零 swap / 4 核硬隔离容器实测，详见 [04-performance-benchmark-report.md](./04-performance-benchmark-report.md) 与 `benchmarks/personal-perf-mp4.json`）**：**1 万 / 10 万 / 20 万三档全部 `rc=0` 完整完成含向量导出与两阶段导入，`oom_kill` 增量全为 0**（对比优化前基线 10 万导出 OOM 失败；三档 `vector_mode` 均为 `reuse_vectors`）。`remember` 吞吐分别为 **1178.1 / 924.7 / 977.6 ops/s**（P95 均在 4–6 ms 量级，远低于 50ms 目标）；冷启动到 `/healthz` 分别为 **9.26 / 15.87 / 14.82 ms**（目标 <1.5s）。`.mtrace` 含向量签名包大小 **22.83 / 203.12 / 403.64 MB**（1 万档较基线 88.4MB 缩小约 74%），三段导出+预检+导入总耗时 **3.32 / 34.13 / 82.81 s**。运行结束进程真匿名内存（`smaps_rollup Anonymous`，不含可回收 mmap 文件页）仅 **61.3 / 44.0 / 63.9 MB**（不随规模线性膨胀）。检索延迟呈清晰规模曲线：dense P95 从 1 万档 **24.34ms** 经 sweep 2万/3万/4万（恰 5 万情景向量）/5万档的 **40.39 / 60.32 / 69.42 / 80.33ms**，到 10 万档 **154.34ms**、20 万档 **353.45ms**；据此给出**实测甜点容量阈值**（取最大实测达标点不外推）：工具层 `recall(dense)` P95 ≤ 80ms 覆盖到 **恰 5 万条情景向量档（N=4 万，P95=69.42ms）**，全通道 `recall` P95 ≤ 200ms 覆盖到 **N=5 万档（P95=188.07ms）**；10 万档 BM25（P95=191.32ms）与工具层 dense（P95=154.34ms）如实标注超出 30ms/80ms 设计目标，未引入 `sqlite-vec` 等未验证扩展。含模型 HTTP 服务延迟对比采用回环 mock OpenAI `/v1/embeddings`（明确非真实神经模型推理算力，3000 条重嵌 `vector_rows=3000` 全覆盖）：注入 0/15/30ms 时全通道 MCP recall P50 分别为 **8.864 / 24.409 / 39.528 ms**（每次全通道 recall 精确调用 1.0 次嵌入 HTTP）。
    - **MP4 门禁实测结果（最终冻结代码上执行）**：个人子工作区 clippy `--all-targets --locked --offline -D warnings` **0 警告**、`cargo test --locked` **42 通过 / 0 失败**（L4 2 项在未开启 `MEMTRACE_PG_INTEROP` 时按设计 early-return 跳过，显式开启见下）、`cargo tree` 确认无 `sqlx`/`memtrace-store`/`memtrace-mtrace`/`memtrace-server`、个人 `cargo-deny` 四项全 `ok`；Server 主工作区 clippy `--workspace --all-targets` **0 警告**、`cargo test --workspace --locked` **93 通过 / 0 失败（25 个测试目标）**（MP3 的 92 + 新增低内存校验差分测试 1）、主工作区 `cargo-deny` 四项全 `ok`；主 `Cargo.lock` 外部 **505** 包与 HEAD 0 增删 0 版本变化、桌面 `Cargo.lock` 外部 **652** 包 0 增删、`migrations/` 与 `transfer.rs` **0 字节 diff**；**L4 金标对拍复跑全过**（B-1～B-8、C-1/C-2，`2 passed; 0 failed`；C-2 精确为 `30/30` 命中、Top-5 总交集 `127` 均值 `4.23`；未修改 Server `transfer.rs` 原生接受 Personal 流式/ZSTD Parquet 导出包，含向量复用 `min_cos=1.000000`）；前端 `web/personal` `tsc` 0 错 + Vitest **40/40**、`web/console` `tsc` 0 错 + Vitest **28/28**；`python scripts/validate-deployments.py` 全过（其 `parquet` 安全钉版断言改为结构化 TOML 解析 `version=="57.3.3"` 且 `default-features=false`，并新增锁文件 `thrift>=0.23` 断言，安全约束不放宽）。
  - **MP3（已完成，2026-12-27）**：
    - **`.mtrace` 14 类导出器与写盘前双自验**（`transfer_keys.rs`、`mtrace_export.rs`）：显式 14 类字段映射（`predicate_id→name`、`sensitivity`/`epistemic_origin`/`rule`/`stats`/`object` 规范化、证据 span 擦除/UTF-8/哈希三重安全脱钩、`branch` 头提交对齐、`origin_namespace` 默认 `memtrace-personal:<tenant_id>`），首次导出自动生成 Ed25519 PEM 密钥（`keys/ed25519-private.pem` Unix 0600）并把自身公钥加入受信列表；向量仅在 `include_vectors=true` 且当前 `dim==1024` 时写入 `vectors/vectors.parquet`（`source_item_kind` 用契约枚举 `assertion_revision`/`episode`，`rep_kind` 严格对齐 Server PG 约束 `fact_text`/`episode_summary`），非 1024 或无可复用向量时输出 `vector_export_mode="reembed_on_target"`；打包严格 `tar → 可选 zstd → 可选 age（口令或接收者公钥）`，与 Server `unpack_package_bytes` 解包顺序严格对称；写盘前逐条 `SchemaRegistry::validate_record_by_type` 且整包 `verify_package_files`（含签名与域规则）自验，失败绝不产文件。`tags`/`collections` 属本地组织维度不写入 14 类契约记录（导出报告明示）。
    - **两阶段 `.mtrace` 导入与信任模型**（`mtrace_import.rs`）：支持目录包 / tar / zstd / age 组合解包（严格成员路径白名单、防炸弹与 16MiB 单行上限）。阶段一 `plan_import_from_bytes` / `plan_import_from_path` 只写 `import_plans` 表与 `import_staging/<plan_id>/`（`.tmp` 后 rename），**0 业务表写入**；默认拒绝未受信签名者（`POLICY_SIGNER_NOT_TRUSTED`）与未签名包（`POLICY_UNSIGNED_REJECTED`，`allow_unsigned=true` 才放行），`POLICY_SIGNER_NOT_TRUSTED` 前先做密码学验签区分伪造签名（`MTX-SIGNATURE-INVALID`）与真实未受信；`plan_hash` 绑定 14 类记录闭包、UUID 映射 `id_map`、30 分钟 `expires_at`、目标 profile 指纹、`trust_snapshot` 信任快照与 `staging_digest` 全目录摘要。阶段二 `execute_import_plan` 核对 `plan_hash`、状态、有效期、重读 staging 核对 `staging_digest`（即使攻击者重算包内 manifest 与 `checksums.sha256` 也能拦截）、按 plan 信任快照复验签名与闭包、校验并落盘全部 `blobs/sha256/<hex>`，随后在**单个写 Actor 事务**内落库：默认 `into_new_space` 完整导入 `space_commits` 与 `branch_history_entry`（`branch_assertion_events` 全量历史重放，保双时态回放），`merge_into_space` 在导入 commit 上重放最新状态；外部技能一律 `status='candidate'`、`activation` 降为 `user_approval`；`context_blocks` 落 `owner_only`；`origin_identity_map` 保留本层与上游来源映射链且逐源 1:1 校验；向量按「`dim` 与 `fingerprint_sha256` 双匹配」复用，未复用项离线哈希模型同步重嵌、OpenAI 模型入后台 jobs。已完成计划重放直接返回原 receipt（`idempotent_replay:true`）不依赖 staging 且业务行零增长。MCP 工具 `memtrace_transfer` 实装 `export_plan`/`export`/`import_plan`/`import` 四动作。
    - **在线备份、恢复排他锁与 Markdown 可读导出**（`backup.rs`、`db.rs`）：每个 `DbHandle` 持 `<data>/session.lock` 共享事务锁，`serve` 与多 `mcp --stdio` 可共存；`acquire_exclusive_session_lock`（`locking_mode=EXCLUSIVE` + `BEGIN EXCLUSIVE`）检测任何存活句柄即报 `MTX-DATABASE-IN-USE`。在线快照走 SQLite Online Backup API 写 `.partial` 后原子 rename 生成 `backups/backup-YYYYMMDD-HHMMSS-xxxx.db`，`quick_check` 后按 `backup_keep_count` 轮换且绝不删 `pre-migrate-*`/`pre-restore-*`；恢复先校验源备份 → 当前库备为 `pre-restore-<ts>.db` → 临时文件原子替换 `memory.db` → 重开 WAL 复检。`doctor --restore-check <备份.db>` 只读检查 `integrity_check`/`foreign_key_check`/`user_version`/表计数不改写运行库；`export-markdown` 生成月度 `index.md`、带 YAML frontmatter 的非擦除 `.md`、只含墓碑说明的 `tombstones/` 与 `episodes.jsonl` 目录及 `.tar`。
    - **4 类宿主配置生成、`.bak` 代写与真实 stdio 自检**（`mcp_config_gen.rs`、`papi_mp3.rs`）：Claude Code / Cursor / Claude Desktop 用 `mcpServers`，VS Code 用 `servers`（且条目含 `"type":"stdio"`），Claude Code 附 `claude mcp add --scope user ...` 命令；`command` 为规范化绝对路径，`args` 为 `["mcp","--stdio","--data-dir",dir]`（可叠加 `--read-only`）。代写先深合并（保留其他服务器与未知字段，非 JSON 在写盘前报错且原文件 0 改动），先复制 `.bak-<timestamp>` 再 `.tmp` rename；stdio 自检用真实生成后的 `command/args` spawn 子进程（HTTP 接口只使用服务端 `current_exe()`，不接受客户端传路径），完成 `initialize`→`initialized`→`tools/list`(12)→`tools/call memtrace_recall` 并超时强杀回收，stderr 持续排空并脱敏。
    - **前端 P-05「挂给本机 AI」与 P-06「备份与迁移」完整页及空间联动**：`MountAiPage.tsx`（四张宿主卡、stdio/HTTP 切换、只读挂载开关、配置 JSON 着色预览、复制配置/`claude` 命令、本机配置检测、stdio 真实自检结果卡、折叠「高级操作」自定义路径确认后自动 `.bak` 写入与备份路径展示）；`BackupMigratePage.tsx`（快照创建/列表/下载/完整性检查、保留份数设置、Markdown 导出卡、左栏导出向量策略提示与签名指纹复制/age 口令加密/zstd 与导出摘要卡、右栏文件上传或本地路径导入、age 口令、未受信签名者信任确认卡、未签名显式放行卡、预检报告卡、导入执行与回执卡，一键「在时间线中查看这个空间」）；时间线与搜索页支持 `space_id`/`spaceFilter` 空间筛选。产品代码 `dangerouslySetInnerHTML` 保持 **0** 使用。
  - **MP3 门禁、L4 金标对拍与真实浏览器实测结果（2026-12-27）**：
    - **PG↔SQLite `.mtrace` L4 金标对拍**（`crates/memtrace-personal/tests/pg_personal_interop.rs` 黑盒驱动未修改的 Server 二进制 HTTP/CLI + Personal 引擎，Server 导入代码零改动、`migrations/` 0 字节改动）：单命令 `python scripts/test-personal-interop.py`（支持 builder 容器与原生 Linux 两种模式，读取 `docker-compose.yml` 的 `memtrace/pg:18` 镜像与启动参数，起带 `--label memtrace.test=personal-interop` 的一次性临时 PG，随机端口发布到 `127.0.0.1`，`try/finally`+信号处理 `docker rm -fv` 清理，前后核验用户 `memtrace-postgres`/`memtrace-server` 容器 ID 与状态不变，并强制核对 `L4 GOLD MATRIX SUMMARY` 与 `2 passed; 0 failed` 防静默 skip）。实测 **B-1～B-8 与 C-1/C-2 全部通过**（`2 passed; 0 failed`）：B-1 PG→Personal 投影集合完全相等、切片哈希/闭包/1:1 映射/技能 `candidate`/blob/墓碑全过（facts=6, eps=23, erased=2, 映射 145 行含上游链）；B-2 Personal 纠正 2 事实 + 3 新中文/emoji/注入串情景 + 冲突 + 擦除 → 未改 Server 原生导入 → 重导出规范化投影完全相等（facts=6, eps=29，特殊字符逐字保留，擦除密钥 0 泄漏，来源 `origin_namespace` 可追溯）；B-3 age 口令双向加解密往返与错口令双端拒绝且 0 空间新增；B-4 1024 同指纹向量双向 `reuse_vectors`（`reembed_items=0`）且向量余弦 min=1.000000；B-5 同 1024 维不同指纹 `reembed_only` 且 mock 推理调用数净增（+7）；B-6 384↔1024 跨维双向拒绝复用重嵌、重嵌完成前 `dim<>384` 行数为 0 且 BM25 正常、重嵌后 dense 命中（Server 端同步重嵌按 Server 原生契约针对 `assertion_revision` 事实，episode 向量属 Server worker 职责）；B-7 `bitemporal_pg` 3 版本 6 组 `(valid_at, known_at)` 在 PG 源↔Personal 导入空间全历史回放、Personal↔Personal 再导入、以及导入后与 Server（Server 原生导入按设计把分支事件折叠为一次最新状态发布，故与 Server 比较导入提交后水位线的有效区间切片，不改 Server 语义）三向一致；B-8 两端幂等重放、`plan_hash` 错误报 `MTX-IMPORT-PLAN-STALE`、staging TOCTOU 篡改拒绝且 0 写入、未受信签名者在 Personal/Server HTTP/Server CLI 三处全拒、有效签名但含悬空 `revision_link`（行 Schema 合法、`MT-LINK-REF-001` 跨记录域规则）包双端拒绝且 0 业务写入。C-1 共享 `assemble_context_pack` 在 3 档预算 × 2 档 persona 下 `text` 字节、`trace_items`、`trace_hash` 全等且边界标签转义无注入；C-2 15 簇 90 文档 30 查询跨库 `bm25` Top-5 标准答案双端命中 **30/30**、Top-5 文档 token 总交集 **127**（均值 4.23 ≥ 3）。
    - **四栏与全套门禁**：个人子工作区 clippy `--all-targets --locked -D warnings` **0 警告**、`cargo test --locked` **34 项本地测试真实执行全过 / 0 失败**（3 lib 单测 + 31 集成测试；另 1 项 10 万向量性能基准 `#[ignore]`；L4 2 项未设 `MEMTRACE_PG_INTEROP=1` 时按设计 early-return 跳过，显式开启已实测全过）、`cargo-deny` 四项全 `ok`、`cargo tree` 确认无 `sqlx`/`memtrace-store`/`memtrace-mtrace`/`memtrace-server`；Server 主工作区 clippy `--workspace --all-targets --locked -D warnings` **0 警告**、`cargo test --workspace --locked` **24 个测试目标 92 通过 / 0 失败**（91 基线 + `schemas.rs` 新增 1 个 UTF-8 切片 panic 回归单测）、`cargo-deny` 四项全 `ok`、主 `Cargo.lock` 外部 505 包与 HEAD 完全一致（0 增删、checksum/source 零变化）、`migrations/` 0 字节 diff、`python scripts/validate-deployments.py` 全过（含新增 `personal-pg-interop` CI job 的 YAML/LF 校验）。前端 `web/personal` `tsc` 0 错、Vitest **40/40**（新增 `mp3.test.tsx` 16 项）、构建 JS gzip **74.27 kB** / CSS gzip **5.35 kB**；`web/console` typecheck + Vitest **28/28** + 构建 JS gzip **146.7 KiB** 全过。
    - **真实浏览器 E2E（独立 Linux 容器内仅拷贝单文件二进制运行，脱离源码目录，透明 TCP 转发保持 `Host` 端口一致）**：`#t=` 配对成功并抹除 hash；恶意 `<img src=x onerror=...>` 在时间线按纯文本显示。P-05：四宿主卡片与 `mcpServers`/`servers` 徽标正确、JSON 预览展开正常、stdio 真实自检显示「自检通过：你的 AI 将能用这 12 个工具读写本记忆库（耗时 0.22s）」；自定义路径指向**容器内临时测试 JSON**（预置 `other-tool` 与未知顶层键）完成「为我自动写入配置 → 确认框核对目标路径与 `.bak` 说明 → 确认写入并自动备份」，文件层核实 `.bak` 为写入前原文、`other-tool` 与未知键完整保留、`mcpServers.memtrace` 正确写入，**全程未触碰任何真实用户配置文件**。P-06：在线快照创建 → 列表出现 → 完整性检查显示 `integrity_check=ok · 外键违规 0` → Markdown 导出成功（3 有效情景）→ 导出 `.mtrace` 显示签名指纹/包哈希/向量策略/记录计数 → 右栏本地路径导入另一未受信个人库包 → 弹签名者信任确认卡 → 信任并重新预检 → 预检报告（复用 2 条/重嵌 0 条）出现且 **DB 层核实业务空间/情景/修订计数零增加** → 确认导入 → 完成卡出现 → 点击「在时间线中查看这个空间」自动切回时间线、空间下拉框选中该导入空间 ID 且仅显示导入的 2 条外部记忆。E2E 测试标签、临时容器、测试下载文件均已清理，用户 `memtrace-server` 与 `memtrace-postgres` 保持原容器 ID 运行 healthy。
    - **MP3 过程中抓出并修复的真实产品缺陷**：① `memtrace-core/src/schemas.rs` 的 `collect_errors` 用字节下标 `&kind[..kind.len().min(120)]` 截断 Debug 串，中文错误详情导致 UTF-8 边界 panic，已改为 `chars().take(120)` 并加回归单测；② `memtrace-personal/src/engine.rs` 的 `uuid_hex_simple()` 误用 `Uuid::now_v7().simple()` 前 8/6 位 hex 作为随机后缀（UUIDv7 前缀是毫秒时间戳：前 8 位 hex 在约 65.5 秒内恒定、前 6 位约 4.6 小时内恒定），导致纯中文规则（slug 为空时取前 8 位）在 65 秒内连写必撞 `procedures(space_id, name)` UNIQUE 约束、同长前缀英文规则在 4.6 小时内撞名，以及自动 fork 分支名约 65 秒内撞名；已改为 `Uuid::new_v4()` 随机后缀（规则 10–12 位随机 hex、自动分支 12 位随机 hex 带重试）并补「连续 3 条纯中文规则 + 3 次自动 fork 全部成功、600 次 slug 生成零碰撞」回归测试；③ 导出 episode 向量 `rep_kind` 由非契约值改为 Server PG CHECK 约束与原生写入一致的 `episode_summary`，保证含 episode 向量的包能被未修改 Server 的 `reuse_vectors` 分支直接接收。
  - **MP2（已完成，2026-12-27）**：
    - **本机安全配对与 HTTP 安全中间件**（`auth_session.rs`、`http_api.rs`）：一次性 `#t=` ticket（10 分钟 TTL、连续失败 10 次锁定 60 秒）换取 `HttpOnly; SameSite=Strict` 会话 Cookie（`mt_personal_session`），支持 `serve` 启动自动铸票打印配对链接、`--pair-ticket`/`--no-browser` 与运行中「生成新窗口配对链接」；`/papi/auth/invite` 同时接受已配对会话 Cookie 或本机 `server_token` Bearer 凭据（均须通过 `x-memtrace-local: 1` 自定义头与 Origin/`Sec-Fetch-Site` 检查），`memtrace-personal auth-url` 子命令据此从正在运行的实例换取一次性配对链接并以 JSON 输出（内置 HTTP 客户端强制 `.no_proxy()`，不受系统代理环境变量干扰）；`security_mw` 强制 Host/端口精确匹配（防 DNS rebinding）、Origin 与 `Sec-Fetch-Site` 校验、`x-memtrace-local: 1` 自定义头、Cookie 会话鉴权、`--read-only` 写拦截、`/mcp` Bearer 或会话 Cookie 双鉴权、HTML 严格 CSP、API `Cache-Control: no-store`；`build.rs` 内嵌 `web/personal/dist` 并提供 SPA fallback，单二进制分发无需外置静态目录。
    - **完整 `/papi/*` 接口**（`papi.rs`、`papi_ops.rs`）：时间线游标分页、快速记录（写入前可选 `redact_secrets` 密钥脱敏）、搜索与后端预切 `segments` 高亮（避免 UTF-8 字节偏移与 JS 字符下标错位）、四通道消融探针与 ContextPack 预算解释、详情证据/修订/双时态历史、整理建议聚合与冲突合并改写/提案裁决、嵌入模型探测与验证后切换后台重嵌、脱敏开关、doctor 自检。
    - **前端 `web/shared-ui` 与 `web/personal`**：抽取引用高亮/diff/文本片段到 `web/shared-ui`（`web/console` 原文件改为 re-export，构建与测试无回归）；新建 `web/personal`（React 18 + Vite 5 + Tailwind 独立 npm 包），包含时间线首页+快速记录（Ctrl/⌘+Enter）、搜索+安全 `<mark>` 高亮+折叠召回探针、详情溯源抽屉（双时态/证据/修订）、整理建议（冲突双卡合并改写、提案采纳/忽略）、设置（模型探测切换、脱敏开关、自检）、全局「记忆探针」抽屉与深色模式；「挂给本机 AI」与「备份与迁移」两页按 MP2 范围提供引导与手动配置片段预览（一键代写 `.bak` 与 `.mtrace` 双向导入导出在 MP3 交付）。
    - **本人记忆归属语义修正**：`PersonalAuth::local_owner` 的 `agent_id` 统一为 `local:owner`（与 `principal_id` 一致），本人写入的记忆在探针中不再被误加 `[经历来源: ...;非当前智能体亲历]` 前缀；其他 peer agent 写入的记忆仍按 `experiencer_id` 正确标注非亲历来源。
  - **MP2 门禁与真实浏览器实测结果（2026-12-27）**：个人子工作区 clippy `--all-targets --locked -D warnings` 0 警告、`cargo test --locked` **17 通过 / 0 失败**（MP1 的 11 项 + 新增 `tests/papi_security.rs` 6 项：安全矩阵、配对限流锁定、业务端到端、`--read-only` 拒写、Bearer 邀请铸票安全边界、真实 `serve`+`auth-url` 子进程端到端含恶意 `HTTP_PROXY` 直连验证；另 1 项 10 万向量基准 `#[ignore]`）、`cargo deny` 四项全 `ok`、`cargo tree` 确认无 `sqlx`/`memtrace-store`/`memtrace-mtrace`/`memtrace-server`；Server 主工作区 `cargo test --workspace --locked` **91 通过 / 0 失败**（24 个测试目标）、clippy 0 警告、`cargo deny` 四项全 `ok`、主 `Cargo.lock` 外部 505 包与 HEAD 完全一致、`migrations/` 0 字节 diff；`scripts/validate-deployments.py` 中两处静态字符串断言已随 MP0 模块下沉同步改为校验「`memtrace-core` 函数定义 + `store`/`mtrace` 调用接线」，脚本全部通过；前端 `web/personal` `tsc` 0 错、Vitest **24/24**、生产构建 JS gzip **60.75 KiB** / CSS gzip **4.76 KiB**，`web/console` Vitest **28/28**、生产构建 JS gzip **146.7 KiB**（预算 ≤350 KiB）。真实浏览器 E2E（Docker 内 `serve` 绑回环 + 透明 TCP 转发保持 `Host` 端口一致）覆盖：`#t=` 自动配对并立即抹除 hash、同标签页 `hashchange` 新配对链接自动配对、XSS 字符串按纯文本渲染不执行、快速记录与成功提示、详情抽屉双时态与证据 Tab、搜索「超时」命中与探针分词/四通道计数/ContextPack 预算展示、冲突合并改写后提示「已处理该建议」且建议清空/角标消失、设置页 7 项自检全部「正常」。E2E 过程中发现并修复 3 个真实 UX 缺陷：`key={listVersion}` 重挂载吞掉操作提示、同标签 hash-only 导航不触发配对、子页面请求 401 未切回配对页（新增全局 `setAuthRequiredHandler`）。**测试环境注意**：在容器内跑 HTTP/OCI 集成测试时不要全局 `export HTTP_PROXY/HTTPS_PROXY`，否则本机回环或 zot 请求会被送往代理返回 `502`（代理仅在 `cargo-deny` 单条命令上按需传入）。
  - **MP1（已完成，2026-12-27）**：新增 `crates/memtrace-personal`（独立子 Cargo 工作区，含 `memtrace-personal` 二进制 CLI：`init`/`serve`/`mcp --stdio`/`doctor`/`auth-url` 及 `export`/`import` MP3 占位）。实现 SQLite 迁移器与迁移前快照、全部 `STRICT` 表与 14 个不可变/审计/Episode 擦除墓碑/`legal_hold` 触发器、FTS5 `unicode61` 外部内容索引（零分配向量余弦扫描与按 profile 过滤防向量空间混查）、`valid_at`+`known_at` 双时态回放与 fork 祖先链继承、单写 Actor + 只读连接池、12 个同名 MCP 工具（对齐共享 JSON Schema 输入/输出校验、GAP-09 冲突规则与 `skill://`/`memtrace://` 资源/prompts）、离线哈希向量与 OpenAI 兼容 HTTP 嵌入 provider 及后台 `jobs` worker、`rmcp` stdio 与本机 streamable HTTP `/mcp`。
  - **MP1 安全与 Cargo 工程实测修正（重要）**：原计划推荐的 `rusqlite 0.32`（`libsqlite3-sys 0.30.1`）被 `cargo deny` 检出安全漏洞 **RUSTSEC-2026-0459（CVE-2026-119375，SQLite <3.54 页缓存未初始化内存泄露风险）**；同时 bundled SQLite 的 FTS5 默认编译启用，`rusqlite` 并没有 `fts5` Cargo feature（写 `fts5` 会解析失败）。修复版 `libsqlite3-sys ^0.39`（SQLite ≥3.54）与主工作区 `sqlx 0.8.6` 的 `libsqlite3-sys ^0.30.1` 因 Cargo `links = "sqlite3"` 在同一 lockfile 解析图内唯一而硬冲突，故将 `crates/memtrace-personal` 设为 monorepo 内**独立子工作区**（根 `[workspace] exclude` + 子目录独立 `Cargo.lock`，通过相对 path 复用 `memtrace-core`/`memtrace-bundle`），升级 `rusqlite = "=0.41.1"`（捆绑 `libsqlite3-sys 0.39.1`、**SQLite 3.54.1**），不添加任何漏洞 ignore 即通过 `cargo deny`。Server 主工作区 `Cargo.lock` 保持与 MP0 完全一致（外部 505 包零变化）。
  - **MP1 门禁与实测结果**：个人子工作区 clippy `--all-targets --locked -D warnings` 0 警告、测试 **11 通过 / 0 失败**（另 1 项 10 万向量性能基准 `#[ignore]` 可单独运行）、`cargo deny` 四项全 `ok`；`cargo tree` 确认个人子工作区无 `sqlx`/`memtrace-store`/`memtrace-mtrace`/`memtrace-server`；协议测试覆盖 3 种协议版本握手、`tools/list` 恒 12 工具、未知参数 `-32602`、擦除后资源读取 `-32602`、`--read-only` 拒绝写、stdin EOF 干净退出以及 `rmcp` 官方客户端经 HTTP `/mcp` Bearer 鉴权端到端调用；真实编译二进制在干净临时目录连续 5 轮完成 `init`→stdio 记/搜/ContextPack→EOF 退出→`doctor` 自检全通过；主工作区 91 项测试全过、clippy 0 警告、`cargo deny` 全过。性能实测（WSL2 Docker 环境，本地 crate 按 `-O3` 测）：2,000 次完整写入 2.61 秒，2,000 条记忆全链路 recall P50 27ms（max 39ms），10 万条 1024 维向量流式扫描 P50 164ms（主要开销在 SQLite 游标逐行解码而非向量内积计算，详见 03 §5 说明）。
  - **MP0（已完成，2026-12-27）**：`core` 新增 `search_text`/`embed`/`embed_hash`/`procedure`/`context_pack` 5 个纯模块；新建纯 crate `memtrace-bundle`；store 原路径 `pub use` 兼容、`recall.rs` 改调共享 RRF/组装；`mtrace` 保留原 `MResult` 薄包装且 `export_space_to_bundle` 调共享 `fold_branch_history`。实测门禁：Rust 全量测试 **91 通过 / 0 失败**（原基线 65 + 新增 26）、`clippy -D warnings` 0 警告、`cargo deny` 四项全过、前端 tsc + Vitest 28 项 + 生产构建通过、`validate-deployments.py` 通过、`migrations/` 零改动、`memtrace-mtrace` 23 个基线公开函数签名机器比对 100% 一致、`Cargo.lock` 第三方外部包（505 个）零增删零版本变化（仅新增内部成员 `memtrace-bundle` 条目）。
- 方案来源：用户在「个人记忆跑在个人电脑上，本项目是否过重？单开项目还是做个人形态？」讨论中选择 **C 方案：独立轻量交付的个人产品形态 + 与现有 `MemTrace Server` 共享纯记忆内核与 `.mtrace` 迁移契约**。

## 原索引页方案概览与详细说明（历史原稿）

## 1. 文档导航与阅读顺序

| 序号 | 文档 | 核心内容 | 建议阅读人 |
| --- | --- | --- | --- |
| 01 | [总体架构与共享内核设计](./01-architecture-and-kernel-plan.md) | 现有 crate 可复用度实证（哪些零改直接用、哪些只需非破坏下沉）、`memtrace-core` / 新增 `memtrace-bundle` / 新增 `memtrace-personal` 边界、`.mtrace` 字节级互通与错误类型孤儿规则解耦、SQLite 数据模型（含触发器保护不可变与擦除墓碑）、中文 FTS5 `unicode61` 同源检索、向量余弦扫描方案与性能估算、SQLite 线程/并发模型 | 后端 / 架构负责人 |
| 02 | [产品 UX、MCP 接入与本地安全设计](./02-product-ux-mcp-security-plan.md) | 个人版产品定位与边界（个人给多个本地 AI 工具共用长期记忆库，非通用笔记 App）、典型用户旅程、信息架构与核心页面 ASCII 线框（快速记录+时间线、搜索与轻量 trace、详情溯源抽屉、整理建议、一键挂给本机 AI、备份与 `.mtrace` 迁移、折叠的 ContextPack 调试台）、stdio 零 Token MCP 挂载与 12 工具对齐、本机安全模型（回环绑定、本地 token 文件权限、密钥自动脱敏）、WAL 在线备份纪律 | 产品 / 前端 / 桌面开发 |
| 03 | [开发计划（WBS、里程碑、互通测试与发布）](./03-development-plan.md) | 分阶段里程碑 **MP0–MP4**、任务分解到人日（1 人全栈与 2 人并行两套工期估算）、每阶段可演示场景与完成定义（DoD）、非破坏性约束（Server 侧零回归保证）、测试金字塔与 **PG↔SQLite `.mtrace` 双向金标对拍测试矩阵**、打包签名分发（Windows/macOS/Linux）、风险登记册与回退预案 | 项目负责人 / 全体实施者 |
| 附 1 | [运维、故障恢复与升级手册](./operations-and-recovery.md) | 数据目录与文件构成、在线快照/冷备份纪律、损坏自救与两种恢复路径、FTS 重建与向量重嵌、配对链接找回、升级与回滚、个人↔Server 迁移与密钥轮换；含照做验证脚本 | 个人用户 / 排障 AI 助手 |
| 附 2 | [Release Notes 模板与 FAQ](./release-notes-template.md) | 发布产物精确命名表、SHA-256 校验命令、未签名/未公证状态下的系统放行说明、常见问答 | 发布维护者 / 个人用户 |
| 附 3 | [MP4 性能标定与容量边界报告](./04-performance-benchmark-report.md) | 1/10/20 万实测吞吐与延迟、内存（匿名 vs 可回收文件 mmap 页分离）、导出导入耗时、向量扫描拐点与推荐容量阈值、含 HTTP 嵌入延迟对比与复现方法 | 架构 / 性能评估 / 用户 |

---

## 2. C 方案一句话与三张底牌

> **一句话**：`MemTrace Personal` 作为一个**完全独立编译、独立安装、独立发布**的单文件桌面/命令行应用（自带 SQLite 存储，不装 Docker、不需要 PostgreSQL、不要求 Token 登录）交付给个人电脑用户；它与多智能体版 `MemTrace Server` 之间通过**同一个纯 Rust 记忆内核 crate** 与**同一种字节级兼容的 `.mtrace` 迁移包格式**保持语义一致和双向可迁移，绝不把个人版塞进现有 PG 后端做成 `personal_mode` 开关。

支撑这套方案的三张底牌（均已核对现有源码，非假设）：

1. **纯内核底子比预想更好**：`memtrace-core` 的 lib.rs 明确声明零数据库/网络 I/O（签名、哈希、冲突、时序、策略、工作流、Schema 校验都在里面）；`memtrace-core/src/search_text.rs`（MP0 自 `memtrace-store` 下沉，原路径保留 re-export）的 `to_index_terms`（中文单字+重叠双字分词）与 `estimate_tokens` 也是纯函数，且分词结果用空格分隔，**可以直接作为 SQLite FTS5 `unicode61` 分词器的输入**，中文检索与 PG Server 天然同源。
2. **`.mtrace` 可以字节级同源**：`memtrace-mtrace` 中的 `archive.rs`（tar/zstd/防 zip 炸弹上限/防路径遍历校验）、`crypto.rs`（age 加密）、`parquet_io.rs`（向量 Parquet 编解码）与 `verify.rs` 的 `verify_package_files` 经核实**都不含任何 PG SQL 或数据库连接逻辑**，唯一的耦合是返回类型经 `MResult` 类型别名引用 `StoreError`（以及纯 struct `EmbeddingProfile`）。方案通过下沉 `EmbeddingProfile` 到 core、在新纯 crate `memtrace-bundle` 定义自带错误码的纯错误 `PackError`（保留原 `code` 与 `is_protocol`），并在 `memtrace-mtrace` 原处保留薄包装函数把 `PResult` 转回 `MResult` 后，**原公开函数路径和签名 100% 不变**，而个人版与团队版生成/读取的就是**同一套格式代码写出的 `.mtrace` 包**。此外已核实 `SchemaRegistry::validate_record_by_type`（`schemas.rs:187`）与 `memtrace_core::domain` 跨记录域校验现成可用，Personal 导出器在写盘前直接调用同一个 `verify_package_files` 自验整包。
3. **个人 MCP 体验比团队版更简单**：现有 `stdio.rs` 的 stdio 模式只有 10 行 `rmcp` 管道绑定代码；个人版用 stdio 让本机 AI 宿主（Claude Code、Cursor、Claude Desktop 等）直接以子进程方式拉起 `memtrace-personal mcp --stdio`，**本机管道天然属于当前用户，用户完全不用配置和粘贴 Token**；同时提供本机 Web 界面管理记忆。

---

## 3. 与 `MemTrace Server` 的边界一览

| 维度 | `MemTrace Server`（现有项目，保持不变） | `MemTrace Personal`（本方案新增个人版） |
| --- | --- | --- |
| 目标用户 | 多智能体团队、企业平台、多租户/跨环境记忆基础设施 | 个人开发者 / 极客在本机给多个 AI 工具共用的长期记忆库 |
| 运行环境 | Linux 服务器 / Docker / K8s（支持 HA 分片集群） | 个人 Windows / macOS / Linux 桌面（单二进制/安装包，免 Docker） |
| 存储 | PostgreSQL 17/18 + `pgvector` + `pg_textsearch` + RLS | **SQLite（WAL 模式，FTS5 内置编译）**，单文件库 + 向量 Blob |
| 身份与权限 | OAuth 2.1 / OIDC JWT / API Key + 7 种 Scope + RLS 票据 + 空间 ACL | **单用户本机信任**：stdio 子进程免 Token；本机 HTTP 仅绑 `127.0.0.1` 并自动鉴权；个人 UI 首次打开一次性 `#t=` 链接自动配对（无账号密码） |
| 多租户 / 空间 | 多 `tenant_id` × 多空间 × 空间 ACL × 分支合并治理 | **单主库 + 轻量"集合/主题"组织**；底层保留兼容所需的轻量 `space_id`/`branch_id`/`space_commits` 字段以保 `.mtrace` 与双时态同源，**个人 UI 不展示多租户与多分支治理** |
| MCP 接口 | 固定 12 个 `memtrace_*` 工具 + Skills/双挂载 URL | **同样沿用 12 个 `memtrace_*` 工具名与共享 JSON Schema 校验**（`branch`/`mount`/`transfer` 提供个人语义子集并明确降级行为），stdio 为主、本机 HTTP 为辅 |
| 信息架构首页 | 左树空间对象导航 + 治理模式/运维模式 | **快速记录框 + 时间线 + 一键搜索 + 本机 AI 挂载状态卡**；分支/epoch/ACL 不出现在主界面 |
| 迁移互通 | 读/写 `.mtrace`（签名清单、Parquet 向量、age 加密、两阶段原子导入、技能落 `candidate`） | **读写同一格式 `.mtrace`**：Personal 导出 → Server 导入；Server 导出 → Personal 导入，走双向金标测试保证；个人另提供普通文件夹/Markdown/JSON 备份 |

---

## 4. 开发计划速览（详见文档 03）

按 **4 个代码里程碑 + 1 个分发收口里程碑（MP0–MP4）** 推进，每期结束都有可独立演示的成果：

| 里程碑 | 核心目标 | 主要交付 | 人日估算（单人全栈串行 / 两人并行参考周期） |
| --- | --- | --- | --- |
| **MP0 内核与 `.mtrace` 解耦抽取（零行为变化）** | 把纯函数/纯类型从 store/mtrace 非破坏下沉，PG Server 零回归 | `core::search_text`、`core::context_pack` 纯组装、共享 DTO/纯函数与 `core::embed_hash`；纯 `memtrace-bundle` crate（`PackError` + 薄包装兼容层） | **10–14 人日**（单人 2.0–2.8 周；2 人并行 2 周，W1–W2） |
| **MP1 SQLite 记忆内核与 MCP stdio 打通** | Personal 具备可离线运行的记忆读写检索核心与 MCP 服务 | SQLite Schema + 不可变/擦除触发器 + 单写 Actor 并发模型 + FTS5 BM25 + 向量余弦检索 + RRF 融合 + 共享 ContextPack 组装；12 个同名 MCP 工具实现（个人语义子集）+ stdio/HTTP MCP | **22–30 人日**（单人 4.4–6.0 周；2 人并行与 MP2 重叠，W3–W8 内完成） |
| **MP2 个人 Web 界面（内嵌）与产品化 UX**（已完成） | 个人用户打开页面即可记、搜、看来源、整理 | 本机安全配对 HTTP；`web/personal` Vite+React+TS 内嵌个人界面（时间线首页、搜索、详情溯源抽屉、基础整理建议卡片、ContextPack 折叠探针）；写入 `redact_secrets` 脱敏开关 | **16–22 人日**（单人 3.2–4.4 周；2 人并行 mock 先行，W3–W8 与 MP1 同步收口） |
| **MP3 `.mtrace` 双向互通、备份与「挂给本机 AI」闭环**（已完成） | 个人库与 Server 双向迁移互认，本机宿主一键接入 | `memtrace-bundle` 导入/导出在 Personal 落地（14 类字段映射、写盘前整包自验、两阶段 `plan_hash`、技能落 `candidate`、age 加密）；SQLite 在线安全备份与 P-06 页；MCP 配置生成器与 P-05「挂给本机 AI」页（Claude Code / Cursor / Claude Desktop / VS Code）+ stdio 子进程自检；**PG↔SQLite 双向金标对拍测试** | **18–25 人日**（单人 3.6–5.0 周；2 人并行 3 周，W9–W11） |
| **MP4 桌面化与分发收口（Tauri 2 / 安装包）**（代码完成） | 普通个人用户双击安装即用、一键复制 MCP 配置 | Tauri 2 薄壳复用同一 `memtrace-personal` 内核与同一套前端/安全配对（单实例锁）；Windows/macOS/Linux CI 打包矩阵、`SHA256SUMS.txt` 校验清单、`doctor` 与升级数据迁移保护；性能基线标定与运维恢复手册 | **12–18 人日**（单人 2.4–3.6 周；2 人并行 2 周，W12–W13） |

- **人日合计**：低值 `10+22+16+18+12 = 78`、高值 `14+30+22+25+18 = 109`，总计 **78–109 人日**（与文档 03 各 WBS 表逐项求和完全一致）。
- **单人全栈串行总计**：按每周 5 人日换算为 **15.6–21.8 周（约 16–22 周）**；若先做 MP0–MP3（66–91 人日）单二进制内嵌 UI 预览版、延后 Tauri，单人约 **13.2–18.2 周**即可交付（比完整桌面版提前约 3–4 周）。
- **两人并行（A=后端内核、B=前端/桌面与测试，重叠排期见文档 03 §2.4）**：W1–W2 做 MP0（2 周）→ W3–W8 重叠完成 MP1 与 MP2（6 周，前端基于冻结的 `/papi/*` 契约 mock 先行，本机 HTTP 层与 `/mcp` 合并建设）→ W9–W11 做 MP3（3 周）→ W12–W13 做 MP4（2 周），完整桌面版自然周期 **13 周（计划区间 12–14 周）**；**个人预览版（MP0–MP3）在第 11 周末交付（计划区间 10–11 周）**。
- 估算口径与团队当前 Rust + React 工程节奏一致，含单元/集成/互通测试编写与代码评审，未预扣 AI 辅助编码提速；13 周两人毛容量 130 人日，已为联调等待与返工预留 16%–40% 缓冲。

---

## 5. 请拍板的开放决策（OD-P1–OD-P6）

每项给了推荐默认值。你可以直接回复「**OD-P1 到 OD-P6 全部按推荐默认值，开始按 MP0 开发**」（或者只确认写方案后先改某几项，暂不开工）。

| 编号 | 待确认问题 | 推荐默认值 | 备选及影响 |
| --- | --- | --- | --- |
| **OD-P1** | 个人版代码放在哪里、独立到什么程度？ | **放在现有 monorepo 内作为独立 crate `crates/memtrace-personal` 与独立前端目录 `web/personal/`，产出完全独立的 `memtrace-personal` 二进制/桌面应用**；共享部分只通过 `memtrace-core` 与 `memtrace-bundle` 两个纯 crate 引用，绝不 import `memtrace-store` / `memtrace-server`。未来若需拆成独立 Git 仓库，这两个纯 crate 边界可直接随目录迁出 | 直接另建独立 Git 仓库：需用 git/path 依赖共享 crate，跨仓改接口与版本同步更麻烦，不推荐起步就用 |
| **OD-P2** | 个人版首发形态（先做单二进制内嵌 Web UI + MCP stdio，还是直接 Tauri 桌面） | **先做单二进制（内嵌个人 Web UI + stdio/HTTP MCP，`memtrace-personal serve` 一键起本地界面），MP3 预览版完成后在 MP4 再套 Tauri 2 薄壳**（前端代码与 HTTP 安全层 100% 复用，几乎不重写）。先把记忆引擎、中文检索、迁移互通和本机 AI 挂载做扎实 | 一开始就只做 Tauri 桌面 App：用户双击体验最好，但早期把 Tauri 签名/打包/IPC 调试混进内核验证期，首期交付延后 2–3 周 |
| **OD-P3** | SQLite 中文检索与向量检索方案 | **中文全文：复用下沉到 `core` 的 `to_index_terms` 预分词结果写入 FTS5 `unicode61` 虚拟表**（与 PG `simple` 检索同源，零分词器编译坑）；**向量：入库 L2 归一化存 f32 BLOB，MVP 用 Rust 原生精确内积扫描**（10 万条 384 维向量实测目标 P95 < 80ms，零 SQLite 动态扩展依赖）；预留 `sqlite-vec` 开关待超 20 万条再启用 | 直接用 `sqlite-vec` 虚拟表：有原生 vec0 KNN 索引，但静态编译/版本耦合要额外验证；或用 jieba 分词器：中文词粒度更自然但引入词典文件与额外 crate |
| **OD-P4** | 个人版 MCP 工具契约是否对齐 Server 的 12 工具 | **保持与 Server 完全一致的 12 个 `memtrace_*` 工具名、参数 JSON Schema（复用 `SchemaRegistry` 与 `mcp-tools.schema.json`）和 `skill://` URI 格式**。个人版没有团队语义的动作提供明确定义的轻量实现/安全降级（例如 `branch` 支持只读/diff/fork，`merge` 有冲突则返回本地提示），保证用户给 Agent 换用个人版或团队版时不用改工具习惯 | 只暴露 6–7 个个人子集工具：更极简，但部分已有 Agent 技能模板调用 `inspect`/`feedback` 等会缺失；保持 12 个工具对模型 token 开销与 Server 一致（已实测可接受） |
| **OD-P5** | 个人版默认嵌入/抽取模型与向量维度策略 | **离线兜底直接共享下沉后的 `core::embed_hash`（与 `LocalFeatureHashEmbedder` 同一算法）+ OpenAI 兼容接口（一键探测本机 Ollama / LM Studio）**。离线兜底 `local_default()` 本身即 **1024 维**（`mp_default` / `memtrace-subword-hash-v1`）；向量维度由建库时选定模型记录在 `meta_kv`（支持 384/512/768/1024 等，不硬编码只能 1024），检索时只使用当前 profile 的向量、换模型提供后台重建向导，**绝不让不同 profile 向量混查**。跨端迁移时向量复用必须满足「维度相同且 `fingerprint_sha256` 一致」，否则走目标端重嵌 | 打包 ONNX Runtime + 内置下载小模型：开箱纯离线效果最好，但打包体积多 30–80MB 且模型下载/许可要单独处理；可作为后续增强项 |
| **OD-P6** | 本轮方案确认后，是否立即开始开发 MP0，以及是否先提交当前未 commit 的 P0 管理台代码？ | **先把当前未提交的管理台 P0 成果单独整理成一次 git commit（需你明确授权 `git commit`）作为干净基线，再开始 MP0 内核非破坏抽取**——这样抽取若有问题能立即看清 diff 与回退 | 不 commit 直接叠加 MP0：会与管理台改动混在一个工作区，不推荐；或者你先自己 commit |

---

## 6. 当前运行环境说明

你在上一步通过 Docker Compose 启动的 `memtrace-server`（`http://127.0.0.1:8765/console`）与 `memtrace-postgres` 两个容器**保持原样运行中，本方案编写过程没有触碰它们**。

---

## 7. 本地构建与运行个人版（单文件 CLI + Tauri 2 桌面壳）

> 当前同时提供两种交付形态：① **单文件命令行程序**（内嵌 Web 界面，`memtrace-personal serve` 或 `mcp --stdio`）；② **Tauri 2 桌面薄壳**（`desktop/src-tauri`，窗口直接加载进程内 `start_local_server` 起的 `127.0.0.1` 回环服务，与浏览器版共用同一套 HTTP 安全层与 `web/personal/dist` 前端）。`memtrace-personal` 是独立子工作区，`desktop/src-tauri` 也是独立 Cargo 工作区（根 `Cargo.toml` `exclude` 均已声明）；不带 `--manifest-path` 的 `cargo build` 只编译 Server 主工作区。

### 7.1 构建（先构建前端，再编译 Rust，界面才会内嵌进二进制）

在本机装有 Rust（≥1.89）与 Node.js 的环境中：

```bash
(cd web/personal && npm ci && npm run build)
# 方式 A：单文件 CLI（内嵌 Web UI + MCP stdio/HTTP）
cargo build --manifest-path crates/memtrace-personal/Cargo.toml --release --locked
# 方式 B：Tauri 桌面可执行文件（不生成安装包，仅编译桌面壳二进制）
cargo build --manifest-path desktop/src-tauri/Cargo.toml --release --locked
# 方式 C：生成平台桌面安装包（NSIS/MSI、dmg、deb/AppImage 等，由平台与 --bundles 参数决定）
(cd desktop && npx --yes --package @tauri-apps/cli@2.13.1 -- tauri build -- --locked)
```

CLI 默认二进制路径为 `crates/memtrace-personal/target/release/memtrace-personal`（Windows 为 `memtrace-personal.exe`）；若设了环境变量 `CARGO_TARGET_DIR` 则以该目录为准（本仓库 CI 与 Linux 发布构建统一设 `CARGO_TARGET_DIR` 为仓库根 `target`，桌面二进制在 `target/release/memtrace-personal-desktop`）。跳过前端 `npm run build` 时 `build.rs` 仍可编译，但 `serve` 只会提供占位提示页（`/papi/auth/session` 返回 `bundle_present=false`）。Linux 编译/运行 Tauri 桌面需系统安装 WebKitGTK 4.1 开发库（如 Ubuntu 22.04：`libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libayatana-appindicator3-dev librsvg2-dev`）。

在本仓库当前的 Linux 开发构建容器 `memtrace-mp0-builder` 中（容器内已设 `CARGO_TARGET_DIR=/work/target`）：

```bash
docker exec memtrace-mp0-builder bash -lc 'find /work/crates/memtrace-personal -name "*.rs" -exec touch {} + && CARGO_WORK_DIR=/work/crates/memtrace-personal run-cargo.sh build --release --locked'
# 产物在容器内 /work/target/release/memtrace-personal（Linux ELF）
```

截至 2026-12-27，`memtrace-mp0-builder` 容器内已实测编译完成 MP4 最新 release 优化二进制并通过 CLI 端到端冒烟与运维手册照做验证（`init`/`doctor`/`auth-url`/两种 `restore`/`rebuild-indexes`/`reembed`/密钥轮换后 `trust --remove`），路径为 `/work/target/release/memtrace-personal`（约 33 MB，Linux ELF，内嵌最新 MP0–MP3 全套 Web 界面）。注意这是 Linux 容器产物；在 Windows 本机直接双击或挂给 Windows 版 Claude/Cursor 使用时，请在 Windows 本机装有 Rust/Node 的环境中按上面命令编译出 `memtrace-personal.exe`（或安装 Tauri 桌面安装包），也可在 Docker 里运行 Linux 版 `serve`。

### 7.2 启动个人界面与配对登录（CLI 或桌面 App）

- **桌面 App（Tauri 2）**：双击安装后的 `MemTrace Personal` 启动即可，无需手动复制配对链接。桌面壳在 `setup` 中先获取数据目录 `desktop.lock` 的 OS 排他建议锁（`File::try_lock`，进程退出自动释放）并注册 `tauri-plugin-single-instance`（重复双击会把已有窗口聚焦到前台，不会起第二个写库后端），随后在 Tokio 运行时内调用库函数 `start_local_server`（绑定 `127.0.0.1:0` 临时端口，回环不可绑非 `127.0.0.1` 地址），通过 `run_on_main_thread` 在主线程创建 Webview 窗口并直接加载带一次性 `#t=<ticket>` 的本机 URL（自动走与浏览器一致的配对换 Cookie 流程，加载后抹除 hash）。窗口导航白名单只允许当前实例的 `http://127.0.0.1:<port>` 与 `about:blank`；`capabilities` 仅 `core:default`（不开放 shell/fs 插件权限），`windows_subsystem = "windows"` 避免 Windows 下弹出黑色控制台窗口。关闭窗口/退出时会先异步执行 `srv.shutdown().await`（停 HTTP accept → 停 jobs worker → `PRAGMA wal_checkpoint(TRUNCATE)` → 释放引擎与 `session.lock`）再退出进程，并写出 `<data_dir>/desktop-window.json` 诊断元信息。桌面数据目录默认与 CLI 完全相同，也支持启动参数 `--data-dir <目录>` 或环境变量 `MEMTRACE_HOME`。
- **CLI `serve`（适合服务器、终端常驻或调试）**：

```bash
# 默认数据目录可用 --data-dir <目录> 或环境变量 MEMTRACE_HOME 覆盖：
#   Windows: %LOCALAPPDATA%\MemTracePersonal
#   macOS:   ~/Library/Application Support/MemTracePersonal
#   Linux:   ~/.local/share/memtrace-personal
memtrace-personal serve
# 常用可选参数：--listen 127.0.0.1:8766（默认 8766，被占用自动顺延最多 10 个端口）、--no-browser（只打印链接不弹浏览器）、--read-only（只读模式拒写）
```

- 强制只绑 `127.0.0.1`（传 `0.0.0.0` 会直接拒绝启动）。
- 启动后 stderr 打印 `http://127.0.0.1:<port>/#t=<一次性ticket>` 配对链接并默认自动打开浏览器；页面兑换成 `HttpOnly; SameSite=Strict` 会话 Cookie 后**立即抹除地址栏 hash**，ticket 10 分钟内一次性有效。
- 已为某实例运行中时，再给另一个浏览器窗口/隐身窗口取新链接（无需复制 `server_token`）：

  ```bash
  memtrace-personal [--data-dir <目录>] auth-url
  # stdout 输出 JSON：{"url": "http://127.0.0.1:<port>/#t=...", "expires_in_secs": 600}
  ```

### 7.3 挂给本机 AI（MCP）

- **stdio（推荐，零 Token）**：Claude Code / Cursor / Claude Desktop 等 MCP 配置示例（默认数据目录直接共用同一库；要指定目录在 `mcp` 前加 `"--data-dir", "你的目录"`）：

  ```json
  {
    "mcpServers": {
      "memtrace-personal": {
        "command": "/absolute/path/to/memtrace-personal",
        "args": ["mcp", "--stdio"]
      }
    }
  }
  ```

  推荐直接在 Web「挂给本机 AI」页复制由后端生成的配置（`command` 自动取当前二进制绝对规范路径，键名自动匹配各宿主），或用页面「为我自动写入配置」安全代写。多个 AI 工具各自拉起 stdio 子进程可共存共享同一个 SQLite WAL 库（单写队列保护），也可以用下方 HTTP 模式共享一个常驻 `serve` 进程。
- **Streamable HTTP `/mcp`**：地址 `http://127.0.0.1:<port>/mcp`，请求头 `Authorization: Bearer <数据目录下 server_token 文件内容>`（文件首次 `serve` 自动生成），浏览器已配对会话 Cookie 也可直接访问 `/mcp`。
- **自检**：命令行 `memtrace-personal doctor`（stdout 输出 JSON 报告，异常时退出码为 1），或 Web「设置 → 立即运行自检」查看 7 项交互式检查。

### 7.4 `.mtrace` 迁移、备份恢复与「挂给本机 AI」用法（MP3 已交付）

#### Web 页面操作（最直观）

- **挂给本机 AI（左侧导航「挂给本机 AI」）**：四张宿主卡（Claude Code / Cursor / Claude Desktop / VS Code）自动按各自真实格式生成配置（VS Code 用 `servers` 键，其余用 `mcpServers`）。可点「查看配置预览」复制 JSON、「stdio 真实自检」让本机真实拉起 MCP 子进程验证 12 个工具可用；要代写配置文件时展开卡片底部「高级操作（自定义目标文件 / 自动写入配置）」，核对目标路径后点击「为我自动写入配置」并二次确认（自动先备份 `.bak-<时间戳>` 再深合并写入，绝不清空已有其他 MCP 服务器）。
- **备份与迁移（左侧导航「备份与迁移」）**：
  - 「本机安全备份」：一键在线一致性快照（读写不中断）、列表内直接做「完整性检查」和下载 `.db`、设置轮换保留份数、导出人类可读 Markdown 目录与 `.tar` 归档（已擦除情景只写墓碑说明不含正文）。
  - 左栏「导出到团队版 / 另一台电脑」：选空间范围、是否含向量（按当前维度自动提示能否被目标复用）、不加密或 age 口令加密、可选 zstd，点击「导出并下载迁移包」生成签名包并显示签名指纹（发给团队 Server 管理员加入信任列表 `pinned_signer_key_ids`）。
  - 右栏「从团队版 / 其他个人库导入」：选择本地 `.mtrace` 文件（或展开高级填写服务器本地路径），支持 age 口令输入；默认导入为**独立新空间**。点击「1. 预检导入计划（不写业务库）」→ 若签名者未受信会弹出签名指纹确认卡，点击「信任此签名者并重新预检」→ 核对预检报告（各类记录数、向量复用/重嵌条数、技能转 `candidate` 提示）→ 点「确认按计划导入」→ 完成后点「在时间线中查看这个空间」直接筛选查看导入结果。

#### 命令行（CLI）对应命令

```bash
# 1. 导出（写盘前已逐条 Schema + 整包低内存流式 verify_package_files_low_memory 自验；--out 省略则写入数据目录 exports/）
memtrace-personal --data-dir <库目录> export --out my-space.mtrace [--space-id <UUID>] [--include-vectors true] [--zstd]
# age 加密（口令从 stdin 读，避免出现在进程 argv 中）：
echo -n '你的强口令' | memtrace-personal --data-dir <库目录> export --out my-space.age --encrypt-passphrase-stdin

# 2. 两段式导入：先预检（默认或显式 --plan；0 业务写入，stdout 返回 import_plan_id / plan_hash / report）
memtrace-personal --data-dir <库目录> import --input my-space.mtrace --plan --trust-key sha256:<对端公钥指纹>
# 信任未受信签名（也可在第 1 步用 --trust-key 单次信任；要持久记住对端可加 --remember-signer）：
memtrace-personal --data-dir <库目录> trust --add sha256:<对端公钥指纹> [--pem-file <公钥.pem>]
memtrace-personal --data-dir <库目录> trust    # 不带参数时列出当前持久受信指纹
# 再按计划哈希执行（--import-plan-id 可省略，自动按 plan_hash 找到对应预检；--yes 必须显式给出）：
memtrace-personal --data-dir <库目录> import --input my-space.mtrace --yes --plan-hash sha256:<预检返回的hash> --trust-key sha256:<对端公钥指纹>
# 加密包导入预检加 --age-passphrase-stdin（从 stdin 读口令）或 --age-passphrase；未签名包默认拒绝，需显式 --allow-unsigned。

# 3. 在线备份检查与覆盖恢复（覆盖恢复前必须先退出所有 memtrace-personal serve 与 mcp --stdio 进程，即先退出对应 AI 会话！）
memtrace-personal --data-dir <库目录> doctor --restore-check <库目录>/backups/backup-xxxx.db
memtrace-personal --data-dir <库目录> restore --from <库目录>/backups/backup-xxxx.db
# 若仍有 serve / mcp 进程占用同一数据目录，restore 会拒绝执行并报 MTX-DATABASE-IN-USE；恢复前会自动把当前库另存为 backups/pre-restore-*.db。

# 4. 人类可读 Markdown 副本
memtrace-personal --data-dir <库目录> export-markdown

# 5. 索引维护与向量重嵌（详见运维手册 §3 步骤 4–5）
memtrace-personal --data-dir <库目录> rebuild-indexes
memtrace-personal --data-dir <库目录> reembed --offline-hash
# 切换 OpenAI 兼容嵌入服务并同步等待重嵌完成：
memtrace-personal --data-dir <库目录> reembed --base-url http://127.0.0.1:11434/v1 --model <模型名> --dim 1024
```

- **MCP `memtrace_transfer` 工具**：12 个工具中的 `memtrace_transfer` 已实现 `export_plan` / `export` / `import_plan` / `import` 四个动作（Schema 与 Server 一致），外部 Agent 可通过 MCP 触发导出、预检与导入。
- **个人版边界说明**：`tags`/`collections` 是个人库本地组织标签，不属于 `.mtrace` 14 类契约记录，不随记录流迁移；个人版聚焦 `.mtrace` 文件/目录包（tar/zstd/age）互通，不包含 Server 的多租户治理与 OCI 布局推拉管理；覆盖恢复仅允许在无进程占用时执行，Web 页面只做在线快照与恢复前完整性检查，不在线覆盖运行中的数据库。
- **MP4 桌面与分发状态**：Tauri 2 薄壳（`desktop/src-tauri`）已实现并在 Linux 容器 Xvfb 环境通过真实 WebView GUI 冒烟（窗口标题、自动 `#t=` 配对、键盘记录落 SQLite、二启单实例不另起后端、`WM_DELETE_WINDOW` 优雅退出码 0、WAL 0 字节、锁文件可重新获取）；`.github/workflows/personal-release.yml` 已配置四 runner 矩阵（`windows-latest`、`macos-15` arm64、`macos-15-intel` x64、`ubuntu-22.04`）便携二进制与三平台 Tauri 桌面包构建、无空格规范命名、`SHA256SUMS.txt` 生成与复核及冒烟脚本。Windows/macOS 安装包在 GitHub runner 上的实际构建、Windows 冷机双击运行与真实外部 AI 宿主对话闭环尚未在本机执行（宿主机未安装 Rust/Cargo 工具链），且当前未配置代码签名证书与 Apple 公证（详见 `release-notes-template.md` 的未签名放行说明）。
- 全部改动仍在工作区中，**未执行 `git commit`**。
