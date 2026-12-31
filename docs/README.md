# MemTrace 文档中心

本页是 MemTrace 全部文档的统一入口。信息架构参考 [Diátaxis](https://diataxis.fr/) 框架，按读者当下的目标把文档分为四类——**操作指南（How-to）**、**参考（Reference）**、**原理解释（Explanation）** 与 **验证记录（Verification / 实测证据）**；教程性质的首次上手路径放在根 [README.md](../README.md) 与下方「新手路径」中。不同类型的内容尽量分开放置，避免在同一页里既写逐步操作、又堆参数全表和历史测试日志。

> 文档撰写与维护规范（含 Standard README 对齐要求与链接校验门禁）见 [`CONTRIBUTING.md` 的文档规范章节](../CONTRIBUTING.md)。

## 新手路径（从这里开始）

1. **跑起来并发出第一条记忆**：根 [`README.md`](../README.md) 的「安装」与「使用」——Docker Compose 起栈、健康检查、REST/MCP 写入与召回、Python/TS SDK 最小示例（示例均已在真实服务实测）。
2. **接入你的 AI 宿主（Claude Code / Cursor 等）**：见下方「宿主配置参考」中的 JSON/TOML 示例模板，或调用 `memtrace_mount` 后直接复制返回的 `mcp_config`。
3. **让另一个智能体挂载这份记忆、或把记忆迁移到别的实例**：按操作指南 [`guides/mount-and-migrate.md`](guides/mount-and-migrate.md) 一步步执行（含权限授予、5 种挂载模式、签名互信、两阶段导入与提案审批）。
4. **需要查精确参数、环境变量或设计理由时**：按下面的 Reference / Explanation 分区直接定位，不必通读全文。

## 操作指南（How-to Guides）

面向具体目标的分步操作与排障手册：

| 目标 | 文档 | 主要内容 |
|---|---|---|
| 跨智能体实时挂载记忆 | [`guides/mount-and-migrate.md`](guides/mount-and-migrate.md) | 授权 `memory:read`、`memtrace_mount` 创建 MountProfile、5 种模式（`live_ro`/`live_rw`/`snapshot`/`fork`/`overlay`）与身份策略、挂载 URL 使用 |
| 离线 `.mtrace` 签名迁移 | [`guides/mount-and-migrate.md`](guides/mount-and-migrate.md) | `keygen` 与 pin 公钥、导出 `download_url`、两阶段 `import_plan`/`import`、幂等与 TTL、`upload_url` SSRF 规则、Compose 双实例互信脚本、Server↔Personal 互通 |
| 分片扩容与跨分片在线搬迁 | [`runbooks/shard-rebalance.md`](runbooks/shard-rebalance.md) | `shard_groups`/`shard_map` 模型、内置 `Engine::rebalance_space` 自动搬迁执行器、REST/CLI 入口、失败回退与手工备用流程 |
| 故障切换与 `write_epoch` 围栏运维 | [`runbooks/failover-and-epoch-fencing.md`](runbooks/failover-and-epoch-fencing.md) | 主库故障切换后的围栏状态机、读写一致性水位与客户端恢复步骤 |
| 备份、恢复与 PITR 演练 | [`runbooks/backup-restore.md`](runbooks/backup-restore.md) | `pg_basebackup` / `barman-cloud` + S3 WAL 归档时间点恢复、恢复后 `doctor` 校验、踩坑与排错 |
| 记忆擦除与审计事件响应 | [`runbooks/incident-erasure-audit.md`](runbooks/incident-erasure-audit.md) | `memory:erase` 权限、墓碑防复活、密钥擦除语义与审计追踪流程 |
| Kubernetes CloudNativePG 部署 | [`../deploy/cnpg/README.md`](../deploy/cnpg/README.md) | 定制 operand 镜像、Secrets、3 实例同步复制、PDB/反亲和、引导 Job、非超级用户运行时与 server dry-run/切换演练 |
| 裸机/VM systemd 部署 | [`../deploy/systemd/README.md`](../deploy/systemd/README.md) | unit 安装与权限、`EnvironmentFile`/`_FILE`/`LoadCredential`、无 `ExecReload` 的重启方式、非超级用户运行 |
| Patroni 三节点 HA 部署 | [`../deploy/patroni/README.md`](../deploy/patroni/README.md) | 3 Patroni + 3 etcd + HAProxy Compose 拓扑、同步复制与 HAProxy 路由、硬杀主切换脚本 |
| 个人版备份/恢复/升级与故障自救 | [`personal-edition/operations-and-recovery.md`](personal-edition/operations-and-recovery.md) | SQLite 快照恢复、排他锁占用处理、索引重建、切换模型重嵌、密钥轮换与 `.mtrace` 双向迁移 |

## 参考（Reference）

供查阅精确参数、字段、端点和配置默认值：

| 主题 | 文档 / 文件 | 覆盖内容 |
|---|---|---|
| MCP 与 REST API 参考 | [`reference/mcp-and-rest.md`](reference/mcp-and-rest.md) | 全部端点与鉴权要求、Streamable HTTP 无状态协议细节、12 个 MCP 工具的必填参数与精确枚举、CLI 子命令表、Schema 契约表与测试夹具索引 |
| 渐进式记忆目录与 Anthropic Memory Tool Handler | [`reference/memory-tool-handler.md`](reference/memory-tool-handler.md) | `context` `view=index/topic`、`remember kind="block"` CAS 与幂等、`correct target_kind="context_block"`、Python/TS `memory_20250818` Handler 用法与行为保证 |
| 配置与环境变量参考 | [`reference/configuration.md`](reference/configuration.md) | TOML/env/CLI/`_FILE` 加载优先级、全部 `MEMTRACE_*`/`DATABASE_*` 环境变量与默认值、Embedding/LLM、自动固化、S3 与迁移信任、控制台/OIDC/CORS 配置 |
| 公共类型 Schema | [`../spec/jsonschema/common.schema.json`](../spec/jsonschema/common.schema.json) | UUID、时间戳、主体引用、SHA-256、共享枚举（挂载模式、来源、信任层级等） |
| MCP 工具 Schema | [`../spec/jsonschema/mcp-tools.schema.json`](../spec/jsonschema/mcp-tools.schema.json) | 12 个 `memtrace_*` 工具映射到输入/输出 `$defs`（Draft 2020-12，`additionalProperties: false`） |
| `.mtrace` 清单与记录 Schema | [`../spec/jsonschema/mtrace-manifest.schema.json`](../spec/jsonschema/mtrace-manifest.schema.json)、[`../spec/jsonschema/mtrace-records.schema.json`](../spec/jsonschema/mtrace-records.schema.json) | 根清单（签名/加密/兼容特性）、14 类契约记录与封闭 AST/工作流定义 |
| 契约测试夹具说明 | [`../spec/examples/README.md`](../spec/examples/README.md) | JCS/哈希/签名精确公式、Schema 与领域分层、规则编号、正例与负例夹具索引 |

### 宿主配置参考（可直接复制模板）

位于 [`../deploy/examples/`](../deploy/examples/)：

- [`claude-code-mcp-http.example.json`](../deploy/examples/claude-code-mcp-http.example.json)：Claude Code / 支持 Streamable HTTP 宿主的远程 MCP 配置（带 Bearer 头）。
- [`claude-code-mcp-stdio-proxy.example.json`](../deploy/examples/claude-code-mcp-stdio-proxy.example.json)：本地 stdio 宿主经 `memtrace mcp --stdio --proxy` 桥接远端 HTTP 的配置（不暴露数据库连接给宿主侧）。
- [`codex-mcp-config.example.toml`](../deploy/examples/codex-mcp-config.example.toml)：Codex TOML MCP 配置模板。
- [`docker-stdio-bridge-mcp.example.json`](../deploy/examples/docker-stdio-bridge-mcp.example.json)：Windows/macOS 宿主通过 `docker exec -i` 调用容器内 `memtrace mcp --stdio` 的桥接模板。

## 原理解释（Explanation）

解释架构为什么这样设计、核心模型与关键取舍：

- **完整架构设计文档**：[`architecture/memtrace-design.md`](architecture/memtrace-design.md)（16 章：竞品与存储底座调研、Rust 评估、数据模型、双时态与分支、写入/固化/冲突/技能演化、检索与 ContextPack、MCP 与挂载、`.mtrace` 规范、安全与投毒防御、部署 HA 与 SLO、路线图、一手参考清单）。
- **记忆演化前沿提案 A–H 实施跟踪**：[`architecture/memory-evolution-2026-plan.md`](architecture/memory-evolution-2026-plan.md)（D1–D5 选型决定、派生谱系擦除/渐进式披露/策略经验/前瞻承诺/VMG 治理与评测升级的分阶段实施状态）。
- **核心设计决策与 Rust 选型原则**：[`architecture/design-decisions.md`](architecture/design-decisions.md)（8 项已确认决策、为什么用 Rust 写引擎而不自研存储内核、三条架构硬不变量）。

架构决策记录（ADR，每篇含背景、决策、备选否决理由与后果）：

- [ADR-001：Rust 引擎 + 统一 PostgreSQL 底座](architecture/adrs/ADR-001-rust-engine-unified-postgres.md)
- [ADR-002：不可变修订 + 双时态区间 + 追加式分支事件模型](architecture/adrs/ADR-002-bitemporal-immutable-branch-model.md)
- [ADR-003：以 MemorySpace 为分片原子单位与 `write_epoch` 在线迁移围栏](architecture/adrs/ADR-003-space-sharding-epoch-fencing.md)
- [ADR-004：MCP 无状态双挂载（MountProfile URL + 显式 `mount_id`）](architecture/adrs/ADR-004-mcp-stateless-dual-mount.md)
- [ADR-005：程序性记忆类型边界、能力绑定与分级晋升](architecture/adrs/ADR-005-procedural-boundary-and-promotion.md)
- [ADR-006：`.mtrace` v1 逻辑格式、信任签名与原子 staging 导入](architecture/adrs/ADR-006-mtrace-logical-bundle-atomic-import.md)
- [ADR-007：冲突裁决回执账本（adjudications）、幂等/状态 CAS 与消解算子隔离契约](architecture/adrs/ADR-007-conflict-adjudication-and-isolation.md)

## 个人版（Personal Edition）文档

个人版入口与索引：[`personal-edition/README.md`](personal-edition/README.md)。

- 方案与设计：[`01-architecture-and-kernel-plan.md`](personal-edition/01-architecture-and-kernel-plan.md)、[`02-product-ux-mcp-security-plan.md`](personal-edition/02-product-ux-mcp-security-plan.md)、[`03-development-plan.md`](personal-edition/03-development-plan.md)。
- 实测与运维：[`04-performance-benchmark-report.md`](personal-edition/04-performance-benchmark-report.md)（2GB 硬隔离下 1万/10万/20万记忆性能与内存报告）、[`operations-and-recovery.md`](personal-edition/operations-and-recovery.md)、[`release-notes-template.md`](personal-edition/release-notes-template.md)。
- 阶段记录归档：[`personal-edition/milestone-history.md`](personal-edition/milestone-history.md)（MP0–MP4 开发各阶段原始实施与当次测试快照归档，历史状态描述仅代表当时日期）。

## 管理客户端调研与设计报告

管理客户端（Web Console 与桌面形态选型）的调研过程与落地报告，入口 [`research/README.md`](research/README.md)：

- [`research/01-memory-admin-clients-survey.md`](research/01-memory-admin-clients-survey.md)：开源记忆/向量/关系型管理客户端产品调研。
- [`research/02-form-factor-decision-desktop-vs-web.md`](research/02-form-factor-decision-desktop-vs-web.md)：桌面端与 Web 管理端形态取舍结论。
- [`research/03-information-architecture-and-wireframes.md`](research/03-information-architecture-and-wireframes.md)：管理端信息架构与页面线框。
- [`research/04-backend-api-security-and-roadmap.md`](research/04-backend-api-security-and-roadmap.md)：后端管理 API、安全与演进路线。
- [`research/05-p0-implementation-report.md`](research/05-p0-implementation-report.md)：管理客户端 P0 功能实现报告。

## 验证记录与基准报告（实测证据）

- **实现状态与验证总表**：[`implementation-status.md`](implementation-status.md)（代码结构映射、各阶段真实执行证据、§2.16 P0/P1 收口全过程、§4 明确未验证/未实现边界）。
- **验证记录与基准汇总（含原 README §6 历史明细）**：[`benchmarks-and-verification.md`](benchmarks-and-verification.md)。
- **专题基准与实战报告**：
  - [`benchmarks-phase0.md`](benchmarks-phase0.md)：Phase 0 过滤向量/BM25/RLS 召回基准方法与全量表格。
  - [`benchmarks-batch-b.md`](benchmarks-batch-b.md)：真实本地 bge-m3 + Qwen2.5-3B 的抽取/检索/QA 消融与真实向量 HNSW 参数校准。
  - [`host-mount-batch-c.md`](host-mount-batch-c.md)：真实宿主 MCP 挂载/迁移实战、Keycloak OAuth 2.1 联调与抓出的 6 项 `.rs` 缺陷修复。
- **原始 JSON 产物目录**：[`../benchmarks/`](../benchmarks/)（所有脚本直接落盘的原始结果，如 [`phase0-local.json`](../benchmarks/phase0-local.json)、[`patroni-ha-local.json`](../benchmarks/patroni-ha-local.json)、[`pitr-s3-local.json`](../benchmarks/pitr-s3-local.json)、[`pitr-s3-rustfs-local.json`](../benchmarks/pitr-s3-rustfs-local.json)、[`cnpg-kind-az-failover.json`](../benchmarks/cnpg-kind-az-failover.json)、[`mcp-conformance.json`](../benchmarks/mcp-conformance.json)、[`personal-perf-mp4.json`](../benchmarks/personal-perf-mp4.json) 等）。引用数字时请同时带上测量环境与边界说明，不把单机模拟结果表述成物理多 AZ SLA。

## 参考资料索引

[`references.md`](references.md)：设计参考的 MCP 官方规范、记忆系统竞品与论文（Graphiti/Zep、Mem0、Hindsight、MemOS、EverMemOS、OpenViking、Letta）、程序性记忆与评测基准（ACE、LongMemEval、MemoryAgentBench、BEAM 等）、PostgreSQL 扩展与分布式存储参考资料全集。

## 项目治理与贡献

- 贡献指南、本地测试容器拓扑、供应链安全钉版与文档撰写规范：[`../CONTRIBUTING.md`](../CONTRIBUTING.md)。
- CI 工作流：[`../.github/workflows/ci.yml`](../.github/workflows/ci.yml)（主工作区测试/Clippy/CLI/SDK/部署与文档校验 + 安全审计）、[`../.github/workflows/ha-pitr.yml`](../.github/workflows/ha-pitr.yml)（手动/定时 Patroni HA 与 MinIO PITR 演练）、[`../.github/workflows/personal-release.yml`](../.github/workflows/personal-release.yml)（个人版与桌面三平台发布打包，tag 或手动触发）。
- 许可证：[`../LICENSE`](../LICENSE)（Apache-2.0）。

## 运维与评测脚本索引

以下脚本均可直接在仓库根目录运行（带 `--help` 的脚本可先查看参数说明）：

- `scripts/`：`verify-all.sh`（一键构建/clippy/测试/CLI 自动建库 migrate/doctor/keygen 冒烟，支持 `SKIP_DEPLOY_VALIDATE=1` 在构建容器内运行）、`smoke_cli_e2e.py`、`chaos_ledger_test.py`、`eval_harness.py`、`validate-deployments.py`、`patroni_ha_test.py`（Patroni 三节点杀主切换实测）、`pitr_s3_test.py`（MinIO S3 WAL 归档 + `barman-cloud` PITR 实测）、`local_embedding_server.py`（本地 `bge-m3` ONNX CPU OpenAI 兼容嵌入服务，CLS pooling + L2 归一化、HTTP/1.1 长连接高 backlog）、`retrieval_quality_bench.py`（中文长期记忆检索/时序冲突/程序晋升门控/LLM 抽取与下游 QA 消融）、`longmemeval_bench.py`（公开 LongMemEval 数据集适配、分层子集会话级检索消融与本地模型 QA）、`real_embed_hnsw_bench.py`（真实 bge-m3 向量分布上的共享/部分 HNSW Recall@20 门禁与参数 Pareto 校准）、`keycloak_oauth_e2e.py`（OAuth 2.1 授权码 + S256 PKCE + RS256 JWT + PRM 与跨用户挂载 E2E）、`dual_agent_host_e2e.py`（双智能体挂载/时序演化/权限门控/跨实例 `.mtrace` 迁移 E2E）、`local_llm_dual_agent_host.py`（本地真实 Qwen 双 Agent MCP 工具调用循环 × 5 条件对照）、`local_llm_host_supplement.py`（宿主引导词消融、裁剪工具 schema 对照与 `/tokenize` 上下文缩放曲线）、`claude_host_batch_c.py`（Claude Code 隔离真实模型实战脚本，支持 `--preflight-only`）、`test-personal-interop.py`（PG↔Personal L4 金标互拍编排）、`setup_compose_transfer_trust.py`（Compose 双实例签名互信配置生成）、`cnpg_kind_failover_test.py`（隔离 Kind CNPG 跨 zone 故障切换门禁，自动清理自建集群）。

此外，文档链接与 README 结构门禁脚本为 [`../scripts/validate_docs.py`](../scripts/validate_docs.py)（纯 Python 标准库，无第三方依赖），每次修改文档后都应运行。
