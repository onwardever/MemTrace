# MemTrace 实现与验证状态（如实版）

> 日期：2026-12-24。本文档区分三类事实：
> 1. **已在本地真实执行并通过**的构建、测试、端到端、混沌、SDK 与基准验证（附精确数字与原始报告路径）；
> 2. **已实现但未做生产规模标定**的参数/策略（如 HNSW 建图参数、扩展适配边界）；
> 3. **需要外部物理环境或第三方流程才能验收、当前未验证**的项目（多 AZ 故障切换、1 亿向量 SLA、真实宿主 OAuth 联调、渗透红队等）。

## 1. 代码结构与功能映射

Rust workspace（`Cargo.toml`，edition 2021，Apache-2.0，`rmcp = 3.17.0` 精确钉版）包含 4 个 crate：

| Crate | 主要职责与关键文件 |
|---|---|
| `crates/memtrace-core` | 纯领域逻辑与契约，无 I/O：`types.rs`（7 种 scope：`memory:read/write/policy/export/grant/erase/admin` 等全部枚举）、`temporal.rs`（双时态区间代数、`known_at`/as-of 查询、Fork/Overlay 分支可见性求解）、`conflict.rs`（分级自治冲突矩阵：权威保持/同侪 `disputed`/作用域共存/明确纠错）、`policy.rs`（程序性规则与上下文决策、封闭 AST/工作流规则）、`workflow.rs`（6 类扁平工作流步骤与封闭 6 类条件算子校验）、`hash.rs`（RFC 8785 JCS 规范化与 SHA-256）、`signing.rs`（Ed25519 签名/验签与 `key_id` 指纹）、`schemas.rs`（JSON Schema Draft 2020-12 + Format 校验）、`domain.rs`、`error.rs`（`MT-*` 错误码与 `retryable` 标记）。 |
| `crates/memtrace-store` | PostgreSQL 持久化与认知引擎（`sqlx`，全部参数化 SQL，无字符串拼接用户输入）：`pool.rs`（连接池、`0001`–`0006` 迁移（含 `all_migrations_applied` 预检与非超级用户已迁移库运行期零 DDL）、`pg_advisory_xact_lock` 保护下并发安全预建 `memtrace_app NOBYPASSRLS` 与 `memtrace_migrator` 角色、HMAC 票据 GUC 事务注入、`SET ROLE memtrace_app`）、`authz.rs`（HMAC 短时效票据签发/校验、`scope`/`space_ids`/`exp`/`jti`）、`spaces.rs`（MemorySpace CRUD 与 ACL/grants）、`facts.rs`/`fact_view.rs`（不可变断言修订、双时态闭合与有效区间、槽位冲突）、`branch.rs`（Fork/Overlay 分支、只追加 `branch_assertion_events`、三方合并/rebase/revert、`branch_episodes` 分支 Episode 隔离与 `memtrace_visible_episode_ids`）、`engine.rs`（`commit_batch` 统一事务入口：幂等键、分支头 CAS/行锁串行化、`space_seq` 连续分配、`write_epoch` 写围栏 `MTX-WRITE-FENCED`）、`ops.rs`（冲突消解闭环 `conflict_sets`、纠错 `correct`、遗忘/擦除墓碑防复活，领域矩阵在 core `conflict.rs`）、`proc.rs`（程序性记忆/技能生命周期 `candidate → active / deprecated / archived` 状态迁移、工具绑定四态 `unverified / needs_binding / incompatible / compatible`、晋升审批、反馈去重、上下文注入门控）、`recall.rs`（向量/BM25/图/时序/程序混合召回、融合排序、≤4096 向量小空间精确向量阈值、大空间 `relaxed_order` + `hnsw_ef_search`（默认 256）与幂等投递 `build_space_hnsw_partial` 部分索引任务、ContextPack token 预算编译与 `[经历来源]` 来源横幅）、`context_block.rs`（工作记忆 context blocks）、`mount.rs`（实时挂载、`provenance_preserve` 默认与显式授权 `persona_transfer`、四种挂载模式、`MountProfile` 生成 `/mcp/mounts/mprof_...` URL 与挂载 scope 收窄、`mount_id` 句柄归属防劫持）、`sharding.rs`（`ShardPoolRouter` 分片路由池、`resolve_space_routing`、跨后端 `write_epoch` 围栏、迁移状态写围栏、离线分片熔断与只读降级、严格/因果一致性令牌水位线等待，配合 `pool.rs`/`spaces.rs`/`rebalance.rs` 的 `run_space_tx` 空间数据面路由与跨分片在线搬迁执行器）、`embed.rs`（默认离线确定性 `LocalFeatureHashEmbedder` 及外部 embedding 接口；向量复用元数据校验）、`llm.rs`（事务外 LLM 抽取提案接口、加密推理缓存、离线/mock 提供方与 `llm_extract_calls` 计数）、`commits.rs`（导出 commit/增量水位与签名账本）、`consolidate_sched.rs`（周期自动固化投递与水位推进、模型切换分页重嵌与旧 profile 向量清理）、`rebalance.rs`（跨分片空间在线搬迁执行器）。 |
| `crates/memtrace-mtrace` | `.mtrace` v1 迁移与互通：`crypto.rs`（JCS、SHA-256、Ed25519、`age` 加密）、`bundle.rs`/`verify.rs`（manifest/记录 Schema + 14 类 `$defs` + `MT-*` 领域规则验证、`checksums.sha256`、信任策略：pinned key / 签名要求 / `persona_transfer` 授权与 `identity_mapping`）、`archive.rs`（tar 打包解包、zip/tar 路径穿越防护）、`transfer.rs`（staging 表暂存校验、断点/增量 `from_commit_id` 幂等、单事务原子发布、并发轮询只见 `{0,N}`、向量 `reuse_vectors` 维度/模型指纹匹配直接复用或 `reembed_only` 重嵌且不触发 LLM 抽取）、`oci.rs`（OCI image-spec layout 与 OCI Distribution Registry HTTP push/pull 实测）、`parquet_io.rs`（列式交换支持）、`adapters.rs`（Mem0 items 与 Graphiti payload 导入适配器，显式记录 `origin_meta` 与语义折损说明）。 |
| `crates/memtrace-server` | 服务与二进制 `memtrace`：`cli.rs`（`serve`、`worker`、`mcp`、`migrate`、`doctor`、`transfer export\|import\|plan`、`space create\|list\|export\|import`、`mount create\|list\|revoke`、`token issue\|revoke`、`keygen`、`bench`）、`http.rs`（`/mcp` 与 `/mcp/mounts/{mprof_id}` Streamable HTTP、`/v1/tools/{tool_name}` REST 桥、空间/授权/context-blocks/worker/routing/导出下载 REST、`/healthz`、`/readyz`、`/metrics`、`/.well-known/oauth-protected-resource` RFC 9728 PRM）、`mcp_handler.rs`（12 个 `memtrace_*` 工具、MCP `2026-07-28` Discover 无状态与 `2025-11-25` Initialize 会话双时代、协议参数错误 `-32602` 与工具执行错误 `isError:true` 边界、`resources/list\|read` 与 `skill://` 回退、原生 `prompts/list\|get` 与 SEP-2640 `skills/list\|get` 扩展 `io.modelcontextprotocol/skills` 及 `skill://spaces/{sid}/{name}/SKILL.md`）、`authn.rs`（本地 Bearer Token / `api_tokens` 配置 / `v1.` HMAC 票据 / DB API Key / JWT RS256 验签与 `sub` 净化与 scope 校验 / 401 `WWW-Authenticate` 与 PRM）、`stdio.rs`（原生 MCP stdio 纯净 JSONL 服务与 `--proxy` 转发到远程 HTTP MCP）、`doctor.rs`（17 项自检）、`bench.rs`（Phase 0 向量/BM25/RLS/HNSW/WAND 基准）、`metrics.rs`。 |

数据库迁移：

- `migrations/0001_initial_draft.sql`：44 张业务/控制表、`memtrace_private.key_store` 私有密钥与 HMAC 票据函数、RLS 策略、守卫触发器、`memtrace_erase_episode`、`memtrace_visible_assertions`、`memtrace_next_space_seq` 等。
- `migrations/0002_runtime_extensions.sql`：运行时增量视图/索引/函数扩展。
- `migrations/0003_security_and_branch_episodes.sql`（本次实现期新增，幂等）：补齐安全 RLS/REVOKE、向量 UPSERT 权限、`idempotency_keys` UPDATE 权限、`branch_episodes` 表与 `memtrace_visible_episode_ids` 函数及存量回填（保证私有 Overlay/分支中产生的 Episode 仅在对应分支可见，不泄漏到主干）。

契约文件 `spec/jsonschema/mcp-tools.schema.json` 增补了 `remember`/`correct` 的可选 `mount_id`、`mount_profile_id`、`branch_id` 与 `recall`/`context` 的可选 `causal_token`（保持 `additionalProperties:false`），核心契约测试全部通过。

## 2. 已在本地真实执行并通过的验证（2026-12-24 至 2026-12-25）

### 2.1 构建与工具实跑检查

| 项目 | 命令 / 方式 | 实测结果 |
|---|---|---|
| Release 构建 | Linux Rust 1.100.1 容器内 `cargo build --release --workspace` | **通过（EXIT 0）**（最后一次源码改动后已重跑并通过） |
| Clippy 严格门禁 | `cargo clippy --workspace --all-targets -- -D warnings` | **通过（0 warnings，EXIT 0）** |
| 根 `Dockerfile` 完整构建 | `docker build -f Dockerfile -t memtrace/server:0.1.0 .`（多阶段 + BuildKit 缓存挂载） | **完整构建成功（EXIT 0）**，产出运行镜像约 **192MB**，非 root uid 10001 |
| 三个 Dockerfile 静态检查 | `docker build --check` 分别检查根 `Dockerfile`、`Dockerfile.postgres`、`Dockerfile.cnpg` | 均 **`Check complete, no warnings found.`（EXIT 0）** |
| CNPG operand 镜像构建 | `docker build -f deploy/docker/Dockerfile.cnpg -t memtrace/pg-cnpg:18 .` | **构建成功（EXIT 0，约 54s）**；验证镜像内 uid=26、`barman-cloud-backup` 与 PG 工具在 `PATH`、`vector.so`/`pg_textsearch.so` 与 PG 18.6 精确头文件 ABI 匹配 |
| `cargo-deny` 全量实跑 | `cargo-deny 0.22.3` 执行 `cargo-deny check advisories licenses bans sources` | **四项全部 EXIT 0**：`advisories` 0 errors / 0 warnings、`licenses` 0 errors / 0 warnings（`license-not-encountered` 清零）、`sources` 0 errors / 0 warnings、`bans` 0 errors / 0 `wildcard` 告警（35 条均为传递依赖 `multiple-versions` warn）。首轮联网审计抓出 `RUSTSEC-2026-0435`（`thrift 0.17.0` 无界分配 DoS）与 `RUSTSEC-2026-0595`（`parquet 56.2.1` 加密 Bloom filter 明文写），已将 `parquet` 升级到 **`57.3.3`**（连带 `thrift 0.23.0`、`ordered-float 3.9.2`）修复，Parquet 导入导出测试复跑通过；`Cargo.toml` 三个内部 path 依赖补 `version = "0.1.0"` 消除全部 `version="*"` 通配声明。`[advisories]` 使用 `version=2`（无废弃 `vulnerability` 键）、`unmaintained="workspace"`、`unsound="all"`，仅保留两条带理由注释的 `ignore`：`RUSTSEC-2026-0543`（`chrono` unmaintained，advisory 明示 `No safe upgrade is available`）与 `RUSTSEC-2026-0620`（`curve25519-dalek 4.1.3` 仅在 nightly rustc + `avx512ifma/avx512vl` 后端触发，`serial`/`simd` 不受影响；本仓库 stable 1.100.1 默认后端，CI `security-audit` 显式断言非 nightly 且无 `avx512` `RUSTFLAGS`） |
| TypeScript 严格类型检查 | `tsc 5.9.3 --noEmit --strict --target es2022 --module nodenext --moduleResolution nodenext` | **通过（0 错误）**。发现并修复了真实包声明解析问题：`.mjs` 在 NodeNext 下查找 `.d.mts` 而非 `.d.ts`（原 `.d.ts` 导致消费者 `TS7016`）；现提供 `sdk/typescript/memtrace.d.mts` 并让 `package.json` `types`/`exports.types` 指向它（保留 `memtrace.d.ts`） |
| JS 语法检查 | `node --check sdk/typescript/memtrace.mjs`、`node --check sdk/typescript/test/memtrace.test.mjs` | 通过 |

### 2.2 Rust 测试套件（真实 PG17 + PG18 集成）

镜像 `memtrace/pg:17`（PG **17.10**）与 `memtrace/pg:18`（PG **18.7**）均由 `deploy/docker/Dockerfile.postgres` 从源码编译 `pgvector 1.0.0` 与 `pg_textsearch 1.7.0`（启用 `pgcrypto`、`btree_gist`，预加载 `pg_textsearch,pg_stat_statements`）。

在 Batch A（`parquet 57.3.3` 与部分 HNSW 在线护栏）基础上叠加 Batch B 外部模型 provider、LLM 抽取容错与 `channels` 召回消融改动后，顺序执行 `cargo test --workspace --no-fail-fast -- --test-threads=4`、`cargo clippy --workspace --all-targets -- -D warnings`（0 warnings）与 `cargo build --release --workspace`：Batch B 冻结版本全量测试 **50 passed / 0 failed**；随后 **Batch C** 新增 8 项单测/集成测试并修复 6 个 `.rs` 缺陷后重跑同一验证链，当前全量测试为 **58 passed / 0 failed**（core 18 + store 单元 2 + server 38 其中 lib 单测 2 与集成 36），`BUILD_RC=0`、`CLIPPY_RC=0`、`TEST_RC=0`、`DENY_RC=0`（cargo-deny 四项全过），`validate-deployments.py` 全过（含 Batch C 静态标记断言），且 `find crates -name "*.rs" -newer target/release/memtrace` 为空证明测试/二进制与最终源码一致。Batch B 还修复了一个跨库集群级并发缺陷：`0001` 迁移 SQL 内含 `CREATE ROLE`，而 PG advisory lock 的锁标签包含 `dbid`（数据库 OID），原先在不同业务库连接上取的 `pg_advisory_xact_lock` 互不排除，且 `CREATE ROLE` 事务提交前对其他会话不可见——全新集群并发建库迁移曾偶发 `pg_authid_rolname_index` `23505`（本轮在重建的全新 PG 容器上实测复现）；现改为在共享维护库 `postgres` 的独立专用连接上取会话级 `pg_advisory_lock(1295986767)`，先在自动提交中预建角色再跑迁移，并加 `23505` 等冲突有界重试与连接关闭兜底释放。在全新 PG 集群（初始角色数 0）实测 **12 个并发进程同时 `memtrace migrate` 到 12 个新库全部成功（12/12，终态恰好 2 个角色）**。

- `memtrace-core`（18 项）：`conformance.rs` 8 项（JCS 6 组向量、Ed25519、`.mtrace`/MCP Schema 与 `MT-*` 领域正负例、显式时间锚点门控同侪接替）、`properties.rs` 6 项 `proptest` 参考模型属性测试、`unit_rules.rs` 4 项。
- `memtrace-server`（32 项，8 个测试文件，动态 `CREATE DATABASE` 全新库）：
  - `mcp_protocol.rs`（5 项）：真实 `rmcp` 客户端 `2026-07-28` Discover 与 `2025-11-25` Initialize 双时代往返、`-32602` vs `isError:true`、`resources`/`skill://`、原生 Prompts 与 SEP-2640 Skills 扩展、401 PRM 与 JWT RS256、原生 `mcp --stdio` 子进程纯净 JSON 与 `--proxy`、RLS/HMAC 伪造与过期失败关闭。
  - `pg_core_flows.rs`（6 项）：PG17/PG18 全新库迁移与 `doctor` 17 项全绿、双时态追溯修正与 `known_at`、Fork/Overlay/合并/rebase/revert、不可信来源隔离、跨 Agent 四种挂载与 `provenance_preserve`/`persona_transfer`/`mount_id` 防劫持/MountProfile URL 收窄。
  - `pg_concurrency.rs`（4 项）：并发读只见 `{0,N}` 原子可见、24 并发同幂等键恰好 1 次副作用、`space_seq` 回滚无空洞、双 worker `SKIP LOCKED` + `job_effects` 幂等。
  - `pg_conflict_and_workflow.rs`（3 项）：权威保持/同侪 `disputed` 与消解闭环、技能四态工具绑定与晋升审批/反馈去重、增量导出与分支导入等。
  - `pg_sharding_consistency.rs`（2 项）：跨 PG17/PG18 真实后端 `ShardPoolRouter` 路由池、`write_epoch` 写围栏 `MTX-WRITE-FENCED`、离线分片熔断、迁移状态围栏、严格/因果令牌水位线。
  - `pg_transfer.rs`（3 项）：fixture 68 记录 Ed25519 签名导入、原生签名/`age` 加密导出导入、OCI layout 与真实 `zot` Registry HTTP push/pull、向量复用与重嵌（`llm_extract_calls=0`）等。
  - `pg_llm_and_channels.rs`（5 项，Batch B 新增）：`recall` `channels` 参数隔离（`bm25` 模式零 Embedding 调用计数验证、纯通道 `channel_ranks` 输出、空/非法 `channels` Schema 拒绝、回环 URL 防查询串伪装与按模型派生 `model_profile_id`）；真实 HTTP 模拟上游乱序返回 `data[].index`（验证排序对齐输入 + L2 归一化）与条数/维度不匹配拒绝；`sync="extracted"` 下模拟脏 LLM 输出（大小写/连字符谓词规范化、纯中文别名映射、非法/空谓词与缺值提案跳过、负极性与 `planned` 模态保留、`valid_from` 时间生效）及**抽取器返回 0 提案时 job 也标记 `succeeded` 不残留 `queued`**；`kind="rule"` 候选规则写入 `search_documents` BM25 索引与晋升后 `recall` procedural 可召回且未晋升不可信规则被门控排除；批内后续慢 job 在每次执行前按 `lease_owner` 刷新租约，不被其他 worker 因整批租约过期而重复领取（`job_lease_seconds` 默认 180s 可配）。
  - `pg_large_space_hnsw.rs`（4 项，含本轮在线护栏扩展）：在 >4,096 向量空间验证生产 `recall` 的大空间分支（事务内设置 `hnsw.iterative_scan=relaxed_order` 与 `ef_search` 且在 `memtrace_app` RLS 角色下可用、事务结束后 GUC 不泄漏到后续事务保持 `strict_order`）；召回后 `jobs` 表幂等出现 `build_space_hnsw_partial` 任务，`process_jobs_once` worker 以**在线方式**创建 `WHERE space_id` 部分 HNSW 索引（父 `indisvalid=true`、4 个分区子索引 `relkind='i'` 且 `indisvalid`/`indisready`/`indpred` 就绪、`checkpoint.result.online=true`），参数化稠密查询返回目标修订。其余 3 项分别验证：**在线构建期并发 INSERT 不被阻塞**（12 轮并发写入在 10s 超时门限内全部提交成功且落库计数精确等于 240 行）；**配额熔断回退**（`max_partial_hnsw_indexes=1` 时第二个大空间任务成功返回 `skipped="quota_exceeded"` 不建空壳、不进入死信，原空间索引保留，超限空间 `recall` 回退共享索引仍返回目标事实）；**孤儿索引回收**（`cleanup_orphan_partial_hnsw_indexes()` 只删除不在 `spaces` 表中的孤儿空间部分索引与未挂载残留子索引，保留存活空间部分索引，重复执行为空集 no-op）。测试还验证了优化器在小表上合理选 B-tree 主键扫描、不强行假断言固定计划。
- **跨库角色创建并发修复演进**：早先版本仅在业务库事务内取 `pg_advisory_xact_lock` 包裹 `DO $$ CREATE ROLE`（且 `run_migrations` 在锁外先行执行），在不同数据库上锁标签含 `dbid` 互不排除、未提交角色对其他事务不可见，全新集群多库并发 `Store::connect`/`migrate` 仍偶发 `pg_authid` `23505`；Batch B 改为连接集群共享 `postgres` 维护库的专用会话锁 + 锁内自动提交预建角色后再执行迁移，并配 `23505` 重试（见上段 12 并发实测）。当前全量测试 50/50 通过。

### 2.3 CLI 端到端冒烟（release 二进制真实子进程）

脚本 `scripts/smoke_cli_e2e.py`，原始报告 [`benchmarks/cli-e2e.json`](../benchmarks/cli-e2e.json)：**10/10 全过，`overall_ok=true`**。本轮先删掉 `mt_smoke` 数据库再运行，验证了 `memtrace migrate` 新增的**目标库不存在时自动在维护库 `postgres` 创建数据库再迁移**能力（`PgConnectOptions` 解析连接参数、参数化查询 `pg_database`、双引号转义库名后 `CREATE DATABASE`）。10 项：`keygen`、`migrate`+`doctor`（17 项）、`space create/list`、后台 `serve` 健康检查、`token issue`+REST Bearer、`mount create/list/revoke`、签名 `transfer export`、`transfer import`（pinned 公钥验证后召回命中）、`mcp --stdio` 本地与 `--proxy`。

### 2.4 混沌 / 故障注入账本一致性（终版二进制实测）

脚本 `scripts/chaos_ledger_test.py --cleanup`，原始报告 [`benchmarks/chaos-local.json`](../benchmarks/chaos-local.json)。仅操作隔离容器 `memtrace-chaos-pg` 与 `memtrace-chaos-server`（测试后已由脚本清理），未触碰宿主机其他容器。

| 故障阶段 | 故障动作 | 逻辑操作数 | 故障期传输/超时错误 | 对账后未决数 | 幂等精确一次效果 | 恢复/检测耗时 |
|---|---|---:|---:|---:|---|---|
| PG 故障 | `docker kill`（SIGKILL）PostgreSQL 后重启 | 2,049 | 12 | **0** | `distinct_episode_ids=2049 == db_episode_rows=2049`（true） | 中断检测 5.4s |
| Server 故障 | SIGKILL `memtrace` 进程后重新拉起 `serve` | 1,749 | 36 | **0** | `distinct_episode_ids=1749 == db_episode_rows=1749`（true） | 服务恢复 **3.51 s** |

`space_seq` 跨两阶段：`min=1, max=3799, count=3799, duplicates=0, contiguous=true`；`overall_ok=true`。

### 2.5 Python / TypeScript SDK 实测（对最终 Compose 服务）

- Python SDK（`sdk/python/memtrace_sdk/`）：对最终 Compose `memtrace-server`（映射 `127.0.0.1:8765`）运行 `unittest`：**3/3 通过**。
- TS SDK（`sdk/typescript/memtrace.mjs`）：对同一最终 Compose 服务运行 `node --test`：**3/3 通过**。
- 覆盖：正常 `remember`/`recall`/`context`/`before_turn`/`after_turn`、挂载生命周期与撤销、401/400/409 错误映射，以及本地 TCP 代理吞掉第一次已完成响应后自动重试且召回唯一 Episode 恰好 1 条。
- 本轮修复了测试可移植性问题：两个测试的丢包代理原先硬编码上游端口 `18766`，当 `MEMTRACE_TEST_URL` 指向其他端口时代理转发失败；现统一从 `MEMTRACE_TEST_URL` 解析上游 host 与 port（默认值不变）。

### 2.6 本地检索质量与擦除评测脚本

脚本 `scripts/eval_harness.py`，原始报告 [`benchmarks/eval-local.json`](../benchmarks/eval-local.json)（对最终 Compose 服务实测）：8 条不含预埋锚点的自然查询 `episodic_recall_at_5 = 1.0`、`episodic_mrr = 1.0`（全部 rank 1），`context_budget_compliance = true`，`episode_erase_applied = true`。为自包含冒烟评测，非公开学术榜单成绩。

### 2.7 Phase 0 pgvector / pg_textsearch 过滤召回基准（本地门禁全部通过）

完整方法与逐桶精确表格见 [`docs/benchmarks-phase0.md`](benchmarks-phase0.md)（表格由脚本直接从 [`benchmarks/phase0-local.json`](../benchmarks/phase0-local.json) 生成）。本次干净全新库复跑（PG 17.10、源码编译 `pgvector 1.0.0` / `pg_textsearch 1.7.0`、1024 维共 130,050 条向量）关键结果：

- **多空间自适应向量**：1% / 0.1% / 0.01% / 0.001% 四个空间比例桶 Recall@20 全部 **1.0**，自适应最大 p95 **7.12 ms**（门禁 ≥0.95 / ≤35ms 通过）。
- **小空间（50 向量）**：Recall@3 = **1.0**，非 HNSW 精确计划（`true`）。
- **大空间专属部分 HNSW**（30,000 向量单空间，部分索引 `m=32, ef_construction=128, WHERE space_id=...`，构建耗时 **17.95s**）：在全部 `ef_search ∈ {64,128,256,512}` 下 Recall@20 均为 **0.9979**；生产默认 `relaxed_order + ef_search=256` 下 Recall@20 = **0.9979**、p95 = **12.43 ms**，且 `used_partial_index=true`（确认参数化查询优化器选中专属部分索引）。
- **自适应 BM25**（B-tree `(tenant_id, space_id)` 预过滤 + BM25 精确排序）：4 桶 ties 公平 Recall@50 全部 **1.0**，最大 p95 **17.78 ms**（门禁 ≥0.95 / ≤40ms 通过），`pg_textsearch` 在此路径下无需切换 Tantivy。强制纯全局 WAND 后过滤召回同样 1.0 但最大 p95 为 122.28 ms（高选择率桶慢于预过滤路径，列为诊断项）。
- **跨租户 RLS**：显式向异租户票据传 T1 `space_id` 数组，HNSW/BM25/默认三路径泄露行数均为 **0**（`rls_tenant_isolation_pass=true`）。
- **汇总标志**：`vector_recall_gate_local_pass = true`，`bm25_recall_gate_local_pass = true`。

**机制改进说明（由真实基准失败驱动）**：初版共享分区 HNSW（`m=16`）在该跨空间共享话题分布的大空间上 Recall 仅约 0.87；本轮受控对照进一步确认共享图邻居被其它空间点占据导致后过滤稀释，而 30k 向量精确扫描因 `vector` TOAST 外置存储开销大（p50 >120ms），单提 `m` 的全局 HNSW 也仅 0.83–0.94。改为**大空间专属部分 HNSW 索引（由召回幂等触发后台 worker 构建）**后，Recall 提升至 **0.9979** 且 p95 仅 **12.43 ms**。

### 2.8 Docker Compose 完整构建与真实起栈

原始报告 [`benchmarks/compose-local.json`](../benchmarks/compose-local.json)（`overall_ok = true`）：

- 真实执行 `docker compose up -d --build`（先根 `Dockerfile` 独立完整构建通过，再对 Compose 两个服务执行 `--build`）：`memtrace/pg:18` 与 `memtrace/server:0.1.0` 均由 Compose 声明构建成功，`postgres` 与 `memtrace` 容器均 **healthy**。
- `memtrace` 容器运行用户 uid = **10001**（非 root）；`docker port memtrace-postgres` 输出为空（**PostgreSQL 未向宿主机暴露任何端口**）；`/healthz`=200、`/readyz`=200；REST 建空间（201）、写入 Episode（200）、召回命中唯一锚点（`true`）、MCP `initialize`（200）全部通过。
- 本轮 Compose 实测抓出并修复的两个真实部署阻断 bug：
  1. `.dockerignore` 排除了 `deploy/docker/vendor/*.tar.gz`，导致 Compose 构建 `Dockerfile.postgres` 时 `COPY` vendor 源码包失败——已取消该排除（两 tar 包共约 2.8MB，支持离线可复现构建）。
  2. `docker-compose.yml` 把卷挂在旧路径 `/var/lib/postgresql/data`，而 **PostgreSQL 18 官方镜像**改为 `pg_ctlcluster` 布局（数据目录 `/var/lib/postgresql/18/docker`）并拒绝在 `/data` 存在挂载点时启动——已改为官方要求的 `/var/lib/postgresql`，并加入静态校验断言。
  - 另在根 `Dockerfile`、`Dockerfile.postgres` 与 `docker-compose.yml` 增加了 apt 超时/重试与可选 `DEBIAN_MIRROR`/`RUST_CRATES_SPARSE_MIRROR` 构建参数透传（默认空保持官方源；根 `Dockerfile` 用 BuildKit 缓存挂载加速重复构建）。

### 2.9 CNPG operand 镜像与 Kubernetes 实测

原始报告 [`benchmarks/cnpg-local.json`](../benchmarks/cnpg-local.json) 与 [`deploy/cnpg/README.md`](../deploy/cnpg/README.md)：

- **隔离环境纪律**：在隔离的 Kind **v1.33.1** 集群（集群名 `memtrace-verify`，测试时独立 kubeconfig，**未修改用户 `~/.kube/config`**，未 apply 到用户既有 `toolradar` Kind 集群）中安装官方 **CNPG v1.31.0** operator 并等待 admission webhook 就绪。大 CRD 客户端 `kubectl apply` 会因 `last-applied-configuration` 注解超 256KB 报错，改用官方 `--server-side --force-conflicts` 后成功安装。
- **生产 `deploy/cnpg/` server-side dry-run**：19 个资源（5 Cluster、5 Pooler、5 PDB、2 Deployment、2 Service、1 HPA）在真实 CNPG v1.31.0 admission webhook 下 `kubectl apply --dry-run=server -k deploy/cnpg/` **全部通过，0 错误 0 警告**。
- **operand 镜像真实 bootstrap**：`memtrace/pg-cnpg:18` 导入 Kind 节点 containerd 后应用 1 实例测试 Cluster（存储 1Gi，`dataDurability` 默认/无强制 standby 阻塞以便单实例起库），CNPG 最终报告 **`Cluster in healthy state`**（`readyInstances=1`，PG `18.6 (Debian 18.6-1.pgdg11+2)`）。业务库 `memtrace` 中扩展为 `{"btree_gist": "1.8", "pg_textsearch": "1.7.0", "pgcrypto": "1.4", "plpgsql": "1.0", "vector": "1.0.0"}`，`SHOW shared_preload_libraries` 为 `pg_textsearch`，`memtrace_app` `rolbypassrls=false`。
- **MemTrace 引擎对 CNPG 实例实测**：把 release `memtrace` 二进制拷入同 glibc（Debian bookworm）的 Kind 节点直连 CNPG `memtrace-cnpg-smoke-rw` ClusterIP：执行 `memtrace migrate`（`ok=true`）与 `memtrace doctor`（**17/17 项 `ok=true`，`ok=true`**，覆盖 RLS 强制与实时行隔离探针、HMAC 票据防篡改/过期、密钥表不可读、HNSW/BM25 索引就绪、`pg_textsearch` 预加载）。
- **真实运行抓出并已修复的 CNPG 配置缺陷**（全部写入 `scripts/validate-deployments.py` 静态断言）：
  1. `PodDisruptionBudget` 写成 `apiVersion: v1`（应为 `policy/v1`）且 shard PDB selector 匹配了 Pod 上不存在的 `app.kubernetes.io/part-of` 标签（且跨 4 集群共用一个 `minAvailable` 语义错误）——改为每集群独立 `policy/v1` PDB、selector 用 CNPG 真实标签 `cnpg.io/cluster`。
  2. `superuserSecret` 未配 `enableSuperuserAccess: true`（CNPG 默认关闭并清空 `postgres` 密码）——已显式开启并加断言。
  3. 网关 `DATABASE_URL` 引用未定义的 `$(DB_PASSWORD)`、worker `DATABASE_URL` 完全没带密码——改为 `POSTGRES_PASSWORD`（从 `memtrace-superuser` Secret `password` 键读取）置于 `DATABASE_URL` 之前并用 `$(POSTGRES_PASSWORD)` 展开（网关与 worker 均修复并加断言）。
  4. `Pooler.spec.pgbouncer.parameters` 混入 PostgreSQL GUC（`shared_preload_libraries`/`max_connections`/`hnsw.ef_search`）——已移除（PgBouncer 参数不识别 PG GUC）。
  5. `imageName: memtrace/pg:18` 为 uid 999、无 barman-cloud 的普通 Debian 镜像，不满足 CNPG operand 要求——新增 `Dockerfile.cnpg` 并改用 `memtrace/pg-cnpg:18`（tag `18` 符合 CNPG 自动识别主版本规则）。
  6. `shared_preload_libraries` 写在 `postgresql.parameters` 被 CNPG webhook 拒绝（`Can't set fixed configuration parameter`）——移到 CRD 专用数组字段 `spec.postgresql.shared_preload_libraries: ["pg_textsearch"]`。
  7. 3 副本 HA Cluster 未配同步复制（CNPG webhook 明确警告主故障可能丢未复制已确认写）——补 `spec.postgresql.synchronous = {method: any, number: 1, dataDurability: required, failoverQuorum: true}`（对生产 3 副本目标 RPO=0；单实例 smoke 用无强制同步配置以独立启动）。
  8. `CREATE EXTENSION` 写在 `postInitSQL`（CNPG 在 `postgres` 维护库执行）导致业务库缺扩展；以及 `postInitSQL` 使用 `DO $$ ... $$` 被 Kubernetes 容器 `args` 变量展开把 `$$` 折叠成 `$` 触发 SQL `42601` 使 init 容器 `CrashLoopBackOff`——分别改为 `postInitApplicationSQL` 放扩展、`postInitSQL` 用无美元引号的纯 `CREATE ROLE` 语句。两条均已写入 `deploy/cnpg/README.md` 与静态断言。
  - 另将 `monitoring.enablePodMonitor: true`（CNPG 已标废弃）移除以消除 webhook 弃用警告。由于 bullseye 已过 LTS，`Dockerfile.cnpg` 的 PGDG 源配置支持自动回退 `apt-archive.postgresql.org` 且 Debian 源在未指定 `DEBIAN_MIRROR` 时对 bullseye 自动切官方 `archive.debian.org`，也可通过参数指定高速归档镜像。

### 2.10 官方 MCP conformance runner 实测（0.2.0）

原始报告 [`benchmarks/mcp-conformance.json`](../benchmarks/mcp-conformance.json)，runner 为官方 npm 包 `@modelcontextprotocol/conformance@0.2.0`（Node v24.9.0），对运行中的最终 Compose 服务实测（通过本地代理注入 Bearer 头并透传 `Host`/`Origin` 等头以真实检验鉴权与 DNS rebinding 防护）：

- **18 个场景分类结果**：
  - `pass`：**13 个**（包括 `tools-list` 两版本、`caching` 8/8、`dns-rebinding-protection` 两版本、`sep-2164-resource-not-found` 4/4 全 SUCCESS、`sep-2640-skills-enumeration` 在播种 active 技能非空目录下 **32/32 全 SUCCESS**、`sep-2640-skills-directory` 在 `directoryRead=false` 下按规范 SKIP 且提交能力检查 SUCCESS、`sep-2640-skills-manifest` **6/6 全 SUCCESS**、`server-initialize`、`resources-list`、`prompts-list`、`ping` 等）；
  - `fixture_assumption_limited_only`：**4 个**（`json-schema-2020-12` 两版本只失败于找不到固定参考工具 `json_schema_2020_12_tool`，其 `wire-schema-valid` 检查 SUCCESS；`http-header-validation` 13 SUCCESS / 1 FAILURE，失败项 `sep-2243-server-accepts-whitespace-header-value` 以空 `arguments:{}` 调 `tools[0]`（此处为必填 `action` 的 `memtrace_branch`）触发参数 schema 校验；`server-stateless` 21 SUCCESS / 5 SKIPPED / 4 FAILURE，4 个 FAILURE 在官方 `checks.json` 中均标 `untestable: true` 并注明缺少 `test_missing_capability`/`test_streaming_elicitation`/`test_logging_tool` 诊断夹具工具）；
  - `not_applicable_info_or_skip`：**1 个**（`server-session-lifecycle` 返回 `INFO`：`Server did not return an MCP-Session-Id header; session lifecycle does not apply.` 我们的服务无状态、按规范不发 Session-Id，runner 自动跳过）。
- **检查项汇总**：`{"SUCCESS": 106, "FAILURE": 7, "SKIPPED": 11, "INFO": 2}`——**非夹具类协议失败为 0，WARNING 为 0**（7 条 FAILURE 全为上表所列官方参考夹具/固定调用假设项，其中 4 条官方自己标 `untestable`）。
- **补充直接验证（报告 `supplementary_verifications` 字段）**：
  - 真实 `tools/list` 返回的 **12 个 `inputSchema` 全部通过 Python `jsonschema` 的 `Draft202012Validator.check_schema` 元模式校验**；
  - 带合法参数的 `Mcp-Name: "  memtrace_recall  "` 探针在 `2026-07-28` 与 `2025-11-25` 下均 **HTTP 200、无 JSON-RPC error、`isError=false`**（证实 SEP-2243 的 OWS 空格剥离有效，官方 whitespace 项失败仅因空参数调用假设）。
- **协议改进与 runner 环境说明**：本轮据官方 runner 反馈修复了 `resources/read` 错误 `data.uri`、`skills/list` 与 `skills/get`/`SKILL.md` 的 frontmatter 一致性（统一 `name`/`description`）、`resources/list` 技能条目 `name`/`description` 对齐（消除全部 WARNING）。runner 在部分 Windows Node 调用结束时打印 libuv `UV_HANDLE_CLOSING` 断言（退出码 `0xC0000409`），发生在 `checks.json` 完整写出之后，本报告以 `checks.json` 实际检查项为准。MCP 双时代协议往返另由仓库内 `rmcp` 3.17.0 客户端集成测试（Rust 测试 `mcp_protocol.rs`）交叉覆盖。**不声称**官方需要固定 `test_*` 参考工具的完整场景集在本生产域工具服务上 100% 通过（也不在生产工具列表里注入测试专用工具）。

### 2.11 部署配置静态与语法验证

`python scripts/validate-deployments.py` 输出 `ALL DEPLOYMENT VALIDATIONS PASSED`。除两套 Compose `docker compose config --quiet`、CNPG/Patroni/systemd/PgBouncer TOML/INI/YAML 检查外，包含真实环境抓出的 CNPG 断言、根 Compose PG18 `/var/lib/postgresql` 挂载断言、Patroni `pg_hba` 位置与 `haproxy -c` 实测检查、`Dockerfile.patroni` 断言，以及本轮新增的 `parquet 57.3.3` 钉版与 `Cargo.lock` 一致性、`Cargo.toml` 无 `version="*"`、`deny.toml` `[advisories]` `version=2` 无 `vulnerability` 键且 `ignore` 恰为两条文档化项、无 copyleft 许可证放行、Patroni 原生 `PATRONI_*` 密码/用户名 env 且无错误 `*_AUTHENTICATION_*` 名、`ops.rs` 在线 HNSW 护栏关键 SQL/锁标记、`max_partial_hnsw_indexes` 默认值、Python 脚本 `ast.parse` 语法与 CI workflow LF/YAML 检查。

### 2.12 Patroni 三节点同步 HA 实起与硬杀主切换（2026-12-25）

新增 `deploy/patroni/Dockerfile.patroni`（基于 `memtrace/pg:18` 安装 `patroni[etcd3,psycopg3]==4.1.6` venv，烘焙 `post_bootstrap.sh` 0755 权限），实起 `deploy/patroni/docker-compose.patroni.yml`（3 Patroni 容器 `memtrace-patroni-1/2/3` + 3 etcd v3.5.15 + HAProxy 2.9，`synchronous_mode=true`、`synchronous_commit=on`、`use_pg_rewind=true`、`use_slots=true`）。按 Patroni 4.1.6 源码核对修正了认证 env 名（`_get_auth` 生成扁平 `PATRONI_RESTAPI_USERNAME/PASSWORD`、`PATRONI_SUPERUSER_PASSWORD`、`PATRONI_REPLICATION_PASSWORD`，不带 `_AUTHENTICATION_` 段；YAML 不写 `${...}` 避免 env 映射改写小写占位符；`pg_hba` 放在 `postgresql` 段；HAProxy 用 `resolvers dockerdns` 与 `init-addr last,libc,none`）。

脚本 `scripts/patroni_ha_test.py`（内置最长 240s 冷启动 1 主 2 流复制 + HAProxy RW/RO 就绪等待循环；`--cleanup` 自动 `down -v --remove-orphans`），原始报告 [`benchmarks/patroni-ha-local.json`](../benchmarks/patroni-ha-local.json)，**`overall_ok = true`**：

| 指标 | 实测值 |
|---|---|
| 冷启动至 1 leader + 2 streaming 副本 + HAProxy RW/RO 就绪 | 124.217 s |
| 故障前拓扑 | leader `patroni-1`、`sync_standby` `patroni-3`（`synchronous_standby_names='"patroni-3"'`）、`replica` `patroni-2`；RW `pg_is_in_recovery=false`、RO `true`；预加载 `pg_textsearch,pg_stat_statements`、4 扩展在位 |
| 故障动作 | `docker stop -t 0 memtrace-patroni-1` 硬停主库 |
| 新主与新同步备 | `patroni-3` 当选 leader，新同步备 `patroni-2` |
| 经 HAProxy 恢复可提交写 RTO | **22.479 s**（切换窗口 24 次失败写尝试） |
| 已确认写 RPO | **0 行丢失**（40 条预写同步提交全保留，切换后预期 61 行全部落库并在 RO 复核一致） |
| 旧主重加入 | `docker start` 后 `pg_rewind` 对齐，**4.833 s** 恢复三节点全部 streaming/leader 健康态；扩展完好 |

详见 `deploy/patroni/README.md` 与 `docs/runbooks/failover-and-epoch-fencing.md`。边界：单 Docker 宿主机容器级演练，非物理 3 AZ 断电断网或跨机网络分区。

### 2.13 S3（MinIO）连续 WAL 归档 + `barman-cloud` PITR 实测（2026-12-25）

脚本 `scripts/pitr_s3_test.py`（默认自动清理容器与网络，支持 `--keep` 保留现场），原始报告 [`benchmarks/pitr-s3-local.json`](../benchmarks/pitr-s3-local.json)，**`overall_ok = true`**，退出码 **0**：

- 环境：隔离 Docker 桥接网络上的本地 MinIO 容器 + 源 PG 18.6 容器（`memtrace/pg-cnpg:18`，`archive_mode=on`、`archive_timeout=5s`、`barman-cloud-wal-archive` 上传 S3）+ 独立恢复 PG 18.6 容器（`barman-cloud-restore` + `barman-cloud-wal-restore`）+ glibc 匹配的客户端容器运行新构建的 release `memtrace` 二进制。源库 `memtrace migrate`（自动建库）与 `doctor` **17/17** 通过。
- 实测时间线：T1 两行 → 基础备份（`backup_id=20261225T065951`，上传 **6.827 s**）→ T2 两行 → 记录服务端 UTC 目标时间 `2026-12-25 07:00:00.333905+00:00` → T3 两行 → 等待 WAL 归档追平（2.294 s，`failed_count=0`）。
- 恢复结果：下载基础备份 **0.53 s**，`pg_ctl` 启动回放至晋升可查询 **7.514 s**，**集群 PITR 总 RTO = 8.295 s**。PG 日志明确记录 `recovery stopping before commit of transaction ... time ...` 精确停在 T3 提交之前。恢复库行数为 **T1=2、T2=2、T3=0**，源库 T3 仍为 **2**（证明 T3 确实存在、PITR 按目标时间精确排除）；恢复实例 `pg_is_in_recovery=false`、`archive_mode=off`（绝不写回源 S3 归档）、`data_checksums=on`。
- **恢复后 `memtrace doctor` 17/17 全过（EXIT 0，`ok=true`，0.166s）**：`key_store` 中 HMAC 密钥随物理恢复完整保留，HMAC 签发/验签/防篡改/过期与 RLS 实时行隔离、HNSW/BM25 索引有效性检查全部通过。MinIO 桶内共 7 个对象（5 WAL + 2 基础备份，71,660,702 字节）。
- 排错记录（已写入 `docs/runbooks/backup-restore.md`）：`initdb --auth-host=trust` 只放行回环地址需补桥接网段规则；`barman-cloud-backup-list --format json` 键名为 `backups_list`（元数据内 `server_name` 标签 `"cloud"` 不影响以位置参数 `memtrace_src` 拼接的 S3 前缀）；boto3 需显式 `addressing_style='path'`；探针表放在非 `public` 的 `pitr_drill` schema 以免触发 `doctor` 对 `public` 表 RLS 强制覆盖检查。
- 边界：本地 MinIO 小数据集（约 68.3 MiB）单宿主演练，不代表异地云对象存储持久性 SLA、跨地域 DR 网络分区 RPO 或 TB 级大卷 RTO。

### 2.14 Batch B：真实本地 Embedding / LLM 接入与质量基准（摘要）

Batch B 采用**全本地免费模型**（用户明确选择）：本地 OpenAI 兼容 `bge-m3` INT8 ONNX 嵌入服务（`scripts/local_embedding_server.py`，CLS pooling + L2 归一化 1024 维，`HTTP/1.1` 长连接高 backlog）与本地源码编译 llama.cpp `b13710` `llama-server` 跑 `Qwen2.5-3B-Instruct Q4_K_M` GGUF（OpenAI 兼容 `/v1/chat/completions`，CPU 推理），接入 `OpenAiEmbeddingProvider` 与 `OpenAiCompatibleExtractor` 实测事务外 `sync="extracted"` 抽取与下游 QA；公开数据集采用官方 LongMemEval `s_cleaned`/`oracle`（经 ModelScope `evalscope/longmemeval-cleaned` 镜像获取，字节数与官方一致），另附自构中文合成标注集 `spec/benchmarks/zh_memory_bench.json` 做消融对照。

本批次由基准与并发验证抓出并修复了多类真实工程缺陷（含 worker 批处理租约一次性过期导致慢 LLM job 被重复领取的风暴问题）：跨数据库 advisory lock `dbid` 隔离导致的角色创建 `23505` 竞态（改 `postgres` 维护库会话锁 + 提交后建角色 + 重试，新集群 12 进程并发 `migrate` 12/12 通过）；`kind="rule"`/`set_procedure_status` 漏写 `search_documents` 导致 `recall` procedural 找不到已晋升规则；`extract_episode_now` 0 提案提前返回未标 `succeeded` 致任务反复重抽、覆盖 LLM 提案极性/模态、谓词未规范化撞 CHECK、单条失败整集回滚；`OpenAiEmbeddingProvider` 无超时/未按 `index` 排序/条数未校验；`app.rs` 回环判断子串可伪造且本地 LLM 在驻留模式下被禁；本地嵌入服务 `HTTP/1.0` backlog=5 与宿主机 `httpx` 代理污染（测试侧）。同时补齐了 `recall` `channels` 通道消融参数与 `explain` 的真实 `channel_ranks` 输出。全量 Rust 测试 **50/50 通过**，`clippy -D warnings` 0 告警，`cargo-deny` 四项全过。

**完整的模型配置、指标口径、防作弊约定、全部实测数据表、原始 JSON 文件映射与边界声明见 [`docs/benchmarks-batch-b.md`](benchmarks-batch-b.md)**（避免多处手工同步数字造成不一致）。

### 2.15 Batch C：真实宿主接入、双智能体记忆挂载/迁移实战与 OAuth Keycloak 联调

Batch C 按用户确认优先尝试 Claude Code 隔离配置（`--mcp-config`）跑真实模型、并用独立临时 Keycloak 容器测 OAuth。实测发现本机 Claude Code（`2.1.195`）与 Codex **均未登录**（`claude auth status` `loggedIn=false`、Codex `Not logged in`），一次试跑返回 `Not logged in`（0 token 消耗），因此未擅自触发交互登录、未产生外部模型调用：`benchmarks/claude-host-batch-c.json` 如实记录阻塞状态与登录后一键复跑步骤（`scripts/claude_host_batch_c.py` 已内置 `--strict-mcp-config`、`--setting-sources ""`、`--no-session-persistence`、`--tools ""`、`--permission-mode dontAsk` 等隔离参数）。

在模型行为侧，本批用**本地免费 Qwen2.5-3B GGUF** 驱动真实 LLM 工具调用循环（工具 schema 取自真实 MCP `tools/list`，调用走真实 MCP `tools/call` 包括 Streamable HTTP MountProfile URL 与持久化 stdio `--proxy` 子进程），跑通 Agent A 写入与 Agent B 在 `no_memory` / HTTP 挂载 / stdio 挂载 / 原始全量塞入 / 跨实例迁移挂载等条件下的独立问题对照（`benchmarks/local-llm-dual-agent-host.json` 与补充引导/缩放实验 `local-llm-host-supplement.json`）。确定性协议与迁移层 E2E 全部 `rc=0`（`benchmarks/host-dual-agent-local.json`、`benchmarks/oauth-keycloak-local.json`）。

本批由真实挂载与迁移链路抓出并修复 **6 个 `.rs` 缺陷**（详见 [`docs/host-mount-batch-c.md`](host-mount-batch-c.md)）：
1. **MCP `content` 正文缺失**：`memtrace_context` 发给宿主的文本只有 `ContextPack <uuid>` 计数摘要而丢掉渲染好的 `val["text"]` 正文（模型读不到记忆）；`memtrace_recall` 只截前 5×160 字符。现 `content` 输出完整正文（含溯源横幅）与尾部溯源元数据，并给 MCP `instructions` 补入身份边界规范。
2. **UTF-8 字节切片 panic 隐患**：`summarize_output` 兜底 `&raw[..4096]` 改为 `.chars()` 安全截断。
3. **`snapshot` MountProfile URL 快照漂移**：`mount.rs` 未把 `pinned_commit` 存入 `spec.spaces`，`recall.rs` 也只对 `mount_id` 做 pin。现持久化 `commit_id` 并在 `recall_candidates` 按 `(space_id, branch_id)` 应用 pinned commit 水位，`recall`/`context` 均生效。
4. **JWKS 轮换锁死与拉取无超时**：缓存未命中 `kid` 时强制刷新一次 JWKS（`jwks_url` 配置时），正常命中复用缓存；JWKS client 加 5s/10s 超时。
5. **OpenAI Embedding 导出的 `.mtrace` 违反 manifest Schema**：`model_profile_id`（连字符，默认 `emb-...` 亦含连字符）违反 `^[a-z][a-z0-9_]{1,63}$`、`model_revision_digest`（如模型名 `bge-m3` 仅 6 字符）短于 8 字符。现 `OpenAiEmbeddingProvider` 入口统一规范化（DB 与 manifest 同一 profile id、写入与召回一致；短/超长 revision 派生稳定 `sha256:` 摘要），跨实例导入实测命中 `reuse_vectors`（重嵌 0、LLM 调用 0）。
6. **审批晋升规则导出的 `.mtrace` `activation` 违反 `activationRecord` Schema**：审批写入 `approved_by`/`approved_at` 且缺 `policy_version`，导出透传后被导入 Schema 拒绝。新增共用 `normalize_procedure_activation` 在 `set_procedure_status` 写库前与 `bundle.rs` 导出时统一规范化为 `activated_by`/`activated_at`/`policy_version` 并满足风险条件约束。

另实测确认并文档化：跨实例导入的程序技能默认落为 **`candidate`**（不进入 active 召回、防外部包盲激活技能），需目标侧重新审批，而 Episode/语义事实立即可挂载检索；本地文件后端 `download_url` 指向需 Bearer 的接口，内部下载器不持有调用方原始 token，故直接传给 `import_plan` 会实测 `401`（应客户端带 Bearer 下载后走本地 `file://`/CLI 导入或预签名对象存储 URL）；Keycloak 25 的 `sub` 来自内建 `basic` scope（自建 realm 切勿覆盖 `clientScopes` 默认值），`memory:*` 须放 `optionalClientScopes` 才能被 `scope` 请求参数收窄下授权，授权分享还需 `memory:grant` scope。

### 2.16 P0/P1 目标收口、迁移共享存储、跨分片数据面与 CNPG 跨 zone 故障切换（2026-12-27）

针对全量目标审计列出的缺口，本轮逐项补齐并用真实环境验证（未跳过门控测试；所有改动保持未 commit，HEAD 未移动）：

- **程序性巩固与提案审批原子化**：`approve_proposal` 改为单个 `run_space_tx` 事务内 `SELECT ... FOR UPDATE` 至最终条件 `UPDATE proposals ... status='pending'`，支持 `activate_rule`、`branch_merge`、`observation`、`profile_page`、`promote_procedure`（校验真实 `COUNT(DISTINCT task_run_id)` helpful 根数门槛 `min_root_verified`，不达标报 `MTX-PROC-PROMOTE-GATE` 且保持 pending/candidate）与 `procedure_candidate_draft`（落真实 `candidate` 版本并回传 `procedure_version_id`）；未知 kind 报 `MTX-PROPOSAL-UNSUPPORTED` 回滚且绝不置 `applied`。`consolidate` 支持 `mode=propose|commit` 与 `min_root_verified`（`propose` 只产 pending 提案，`commit` 直接写 active observation/画像）。
- **后台任务租约围栏与多库消费**：`process_jobs_once_on_pool` 支持任意分片库池；执行期心跳续租（`lease/3` 间隔、带 `lease_owner` 条件）、完成回写与 `job_effects` 插入同事务条件提交（丢失租约的旧 worker 回滚不污染），失败回写同样带 `lease_owner`/`status` 条件。`http.rs` 后台循环遍历本地 + 所有远端活跃分片 admin 池消费各自库 `jobs` 表（单池错误隔离 warn 不中断）。`jobs_lease_heartbeat_and_lost_lease_fencing` 实测通过。
- **同名实体并发防重与缓存安全**：`resolve_or_create_entity_by_name` 事务内 `pg_advisory_xact_lock` 按规范化小写名串行化并 double-check，未提交实体不提前写缓存；24 并发大小写/空白变体收敛 1 个 `entity_id` 与回滚缓存测试通过（`pg_p0_regressions.rs` 6/6）。
- **离线迁移共享存储与缓存/URL/信任治理**：
  - `VerifiedPackage.files` 改 `Arc<BTreeMap>`（消除验证后整包深拷贝）；`plan_files_cache` 改有界 LRU/TTL/字节预算缓存，execute 成功后立即从内存移除；计划有效期（默认 1800s，可配）服务端强校验（过期标 `expired` 并报 `MTX-IMPORT-PLAN-EXPIRED`，已 `applied` 幂等回放不受限）。
  - `transfer_blobs`（PG 共享表）+ 手写 AWS SigV4 `S3Client`（`memtrace-mtrace/src/s3_store.rs`）双后端：导出/导入暂存/blob 写共享后端 + 本地 best-effort 缓存，跨 Pod 下载 `/v1/exports/{name}` 与 `import` 回源共享存储；`upload_url` 支持可选 `upload_bearer_token`，命中本实例 `public_base_url/v1/exports/` 前缀时直接内部共享存储解析不经过 HTTP 自拉。MinIO 实测全过（`pg_transfer_shared.rs` 5/5）。
  - 迁移 HTTP 下载安全策略独立于全局 endpoint 校验：默认仅 https 与 loopback http 放行；`transfer_allow_private_http` / `transfer_allowed_http_hosts` 开启私网 http 时 DNS 解析全部 IP 必须是 loopback/私网（`10/8`、`172.16/12`、`192.168/16`、ULA），云元数据 `169.254.*`/`fe80:*` 硬阻断（纯函数单测 + 两套隔离 Compose 跨容器互迁实测全通，互信配置生成脚本 `scripts/setup_compose_transfer_trust.py`）。
  - 非超级用户运行与密钥文件：`DATABASE_URL_FILE`/`MEMTRACE_APP_DATABASE_URL_FILE`/`MEMTRACE_BEARER_TOKEN_FILE`/`MEMTRACE_AGE_PASSPHRASE_FILE`/`MEMTRACE_SIGNING_KEY_FILE`/`MEMTRACE_TRUSTED_PUBLIC_KEYS_FILE` 等 `_FILE` 与信任环境变量接通 `config.rs`/`app.rs`/`cli.rs`（`MEMTRACE_CONFIG` 指定 TOML）；`memtrace migrate` 完成后应用直连 `memtrace_service`（`NOLOGIN BYPASSRLS` 角色，成员属 `NOBYPASSRLS memtrace_app`）实测 `Store::connect` 零 DDL、`doctor` **17/17**。
- **分片数据面真正接入 Engine 与跨分片搬迁**：
  - `run_space_tx` / `run_in_tenant_tx` / `run_tx_on_pool` 独立展开避免 HRTB `Send` 缺陷；约 90 处空间数据事务切到 `run_space_tx` 按空间路由分片 `app_pool`，非事务空间查询走 `resolve_space_admin_pool`；远端分片池自动检查迁移、`key_store` HMAC 同步，骨架空间同步写入分片库；ACL/`mounts`/`mount_profiles` 留 meta 库（解耦跨库 `branches` FK）。
  - 内置 `Engine::rebalance_space` 跨分片在线搬迁执行器 + REST `POST /v1/spaces/{space_id}/rebalance` + CLI `memtrace space rebalance`（`memory:policy` 权限门）；PG17↔PG18 **不同库名**跨后端往返搬迁实测通过（含向量、事实、分支水位与迁回验证），既有 38 项分片/核心回归全过。
  - 跨分片空间 job（周期固化/重嵌）随空间所在库投递与消费，续跑 `reembed_space` 投到空间所属分片 admin 池。
- **记忆固化补齐（自动周期固化 + 模型切换分页重嵌）**：`consolidate_sched.rs` 实现 `enqueue_periodic_consolidation`（按 `interval` 桶 `dedupe_key` 配合 `uq_jobs_active_dedupe` 多 worker 去重，`last_space_seq` 水位与 `min_new_changes` 门控，执行成功才推进 `consolidation_state`；支持 `propose`/`commit`）与 `enqueue_profile_reembed_jobs` + `run_reembed_space`（当前 `model_profile_id` 缺失事实/情景向量分批 `batch_size` 嵌入、单任务 `max_items_per_job` 切片续跑投递 `has_more` 续任务、完成后可选清理旧 profile 向量）。后台约 60s 周期块自动调用；环境变量 `MEMTRACE_CONSOLIDATE_INTERVAL_SECONDS`（默认 3600，`0` 禁用）、`MEMTRACE_CONSOLIDATE_MIN_NEW_CHANGES`（默认 10）、`MEMTRACE_CONSOLIDATE_AUTO_MODE`（默认 `propose`）、`MEMTRACE_RECALL_CANDIDATE_POOL_LIMIT`（默认 5000）。
- **知识图谱与召回补齐**：LLM 抽取支持可选 `subject_text`（`OpenAiCompatibleExtractor` prompt-v3 与解析，缺省/空白回退 `experiencer_id`，断言主语实体与 statement 同步使用实际主语，不再硬编码 `experiencer_id`）；图通道同时匹配 `entities.canonical_name` 与 `entity_aliases.normalized_alias`（排除已合并实体），跳数扩展 `ORDER BY revision_id` 确定性 + `visited_ents` 防回环 + 直接按边取邻接实体不再受预取池截断；`recall_candidates` 预取改 `query_visible_facts_limited`（有界 `recall_candidate_pool_limit`），BM25/dense/图通道命中池外事实统一经 `query_visible_facts_by_ids`（带相同 `memtrace_visible_assertions`、分支水位、`predicates`、`subject_ids` 过滤）批量 hydrate 进 RRF，不丢通道候选也不绕过过滤。`pg_memory_evolution.rs` 5/5 实测通过（PG17+PG18）。
- **SDK 自动重试与幂等重放**：Python/TS SDK 单次 `call_tool` 生成一次幂等键并在重试间复用；自动重试覆盖 HTTP 429/502/503/504（尊重 `Retry-After` 有界上限）、`payload.retryable=true`、`MTX-CAUSAL-LAG` 与（带幂等键写的）陈旧 `read_only` 写围栏，`migrating` 写围栏与非幂等操作不写重试。服务端瞬时数据库 SQLSTATE（`08000/08001/08003/08006/08007/08P01/57P01/57P02/57P03/53300`）标 `retryable=true` 并映射 HTTP 503 + `Retry-After: 1`（单测覆盖 `08004` 认证拒绝与 `23505` 等不误标）。
- **systemd 与配置样例**：移除无 handler 的 `ExecReload`（SIGHUP 会杀进程），`systemd-analyze verify` RC=0；unit 加 `UMask=0077` 与 worker `TimeoutStopSec`，`config.toml.example`/`memtrace.env.example` 修正并通过 TOML/INI 门禁，`deploy/systemd/README.md` 说明非超级用户与 `_FILE`/`LoadCredential` 用法。
- **CNPG 生产清单硬化与真实 Kind 验证**（原始报告 [`benchmarks/cnpg-kind-az-failover.json`](../benchmarks/cnpg-kind-az-failover.json)）：
  - 5 个 Cluster 均 `enablePDB: false`（只保留显式 7 个 PDB：5 个 PG PDB `minAvailable:2` + 网关 `minAvailable:2` + worker `minAvailable:1`，避免多 PDB 歧义）；网关/worker 非超级用户 `memtrace-service-db` Secret（`POSTGRES_USERNAME/PASSWORD` 在 `DATABASE_URL` 前展开）、zone `DoNotSchedule`、worker 反亲和、`readOnlyRootFilesystem: true` + `/tmp`、`/var/lib/memtrace` emptyDir、可选签名 Secret/S3 env、以及 `wait-for-migrations` initContainer；Pooler 不与 Cluster Service 同名；新增 `bootstrap-job.yaml` 迁移 5 库、设置 `memtrace_service` 登录密码与授权（stdin heredoc 展开 `:'svc_pw'`）并幂等写入 `shard_groups`/`shard_map` 种子。
  - **真实 server-side dry-run**：隔离 Kind v1.33.1 + CNPG v1.31.0 webhook 下 `kubectl apply --dry-run=server -k deploy/cnpg/` **20/20 通过（RC=0）**（5 Cluster、3 Pooler、7 PDB、2 Deployment、1 Service、1 HPA、1 Job），修复了 dry-run 抓出的 `volumes[].secret` 字段应为 `secretName` 的真实错误；引导脚本 `sh -n` 与在全新迁移库上的事务内回滚 SQL 实测通过。
  - **真实 CNPG 3 实例跨 zone 故障切换（模拟 zone，非物理 3 AZ）**：3 节点打 `az-a/az-b/az-c` 标签，`memtrace-meta` 3 实例分布在 3 个不同 zone（`quorum:streaming` 同步复制），非超级用户应用 `doctor` **17/17**；两轮实测：R1 `kubectl delete pod` 跨 zone `az-b→az-c` 新主 Ready **19.388 s**、确认写 **884** 笔、客户端写最大间隔 **21.231 s**、RPO 丢失 **0**、重复 **0**、SDK 内部重试耗尽 **0**；R2 主库 `kill -9` 硬崩溃跨 zone `az-c→az-b` 新主 Ready **43.311 s**、确认写 **998** 笔、客户端写最大间隔 **38.934 s**、RPO **0**、重复 **0**、SDK 内部重试耗尽 **0**；两轮均恢复 3 实例 Ready 与 2 路 `quorum:streaming`。复跑脚本 `scripts/cnpg_kind_failover_test.py`（默认自动删除自建 Kind 集群，独立临时 kubeconfig，不触碰现有集群与 `~/.kube/config`）。
- **本轮全量验证数字（全部真实执行）**：
  - 主工作区 `cargo clippy --workspace --all-targets -- -D warnings` 0 告警；`cargo test --workspace --no-fail-fast` **111 passed / 0 failed / 0 ignored**（27 单测 + 84 集成，含 `pg_p0_regressions.rs` 6 项与新增 `pg_memory_evolution.rs` 5 项，PG17/PG18 真库、真实 zot OCI Registry 与真实 MinIO S3）。
  - 独立个人版工作区 `crates/memtrace-personal`：clippy 0 告警，`cargo test --workspace` **42 passed / 0 failed**（1 项性能门禁忽略）；L4 PG↔Personal 金标互拍 `python scripts/test-personal-interop.py` **B-1..B-8、C-1/C-2 全部 PASS**（脚本顺带修复了对参数化 `docker-compose.yml` 镜像 `${PG_IMAGE:-...}` 字面量的解析）。
  - `cargo-deny check advisories licenses bans sources` 两工作区均 RC=0；`python scripts/validate-deployments.py` `ALL DEPLOYMENT VALIDATIONS PASSED`。
  - SDK 对专用真实服务容器 E2E：Python `unittest` **7/7**、TypeScript `node --test` **7/7**（含丢响应代理丢首包后同幂等键重试恰好 1 条 episode 的断言）；TS SDK 对 CNPG HA 非超级用户端点同样通过。
- **仍未在外部环境完成的项目（明确边界）**：物理跨机房/多 AZ 云集群断电断网故障切换与 5 集群×3 副本全拓扑 apply（本地仅单机 Docker 模拟 zone 与单 meta 集群 3 实例切换）、24h 同步复制 soak、大数据量 `<5s` 搬迁写暂停与 1 亿向量 SLO、Claude Code 宿主推理 Batch C（实测 `claude auth status` 仍 `loggedIn=false`，`scripts/claude_host_batch_c.py` 就绪）。

## 3. 关键架构不变量的落地方式

- **单一规范事务真源**：向量、BM25 文档、双时态断言修订、分支事件、Episode、程序性版本、ACL/grants、审计、`idempotency_keys` 与 `jobs` 均在同一 PostgreSQL 事务提交；LLM 抽取在事务外生成提案 JSON，由 Rust 参数化命令写入，绝不执行 LLM 生成的 SQL/Shell。
- **RLS 分层职责（设计 §12.4）**：业务查询连接以 `SET ROLE memtrace_app`（`NOLOGIN NOBYPASSRLS`）执行并设置 `app.authz_ticket`（由 `memtrace_private.key_store` 中私钥 HMAC 签名，客户端伪造裸 GUC 无效）。DB RLS 管**租户边界**（`tenant_id = memtrace_ticket_tenant()`）和 `mounts.owner_principal_id` 归属；空间级 ACL 由引擎 `ensure_space_access` 和 SQL `space_id` 过滤强制。因事务/会话内需 `SET ROLE` 与 `set_config(..., true)` 配合，`deploy/pgbouncer/pgbouncer.ini` 采用 **`pool_mode = session`**（不使用 transaction pooling 以免跨事务串角色/票据）。
- **不可变修订 + 分支事件**：修改断言产生新 revision 并闭合旧 revision 的事务时间区间（不原地改历史）；分支只追加 `branch_assertion_events` 与 `branch_episodes`，读取由 `memtrace_visible_assertions` / `memtrace_visible_episode_ids` 统一求解。
- **并发与连续性**：`branches` 行锁（`SELECT ... FOR UPDATE`）串行化同分支写，内部调用 `expected_head_local_seq=None` 避免伪冲突，显式外部 CAS 冲突返回 `MTX-BRANCH-HEAD-CONFLICT`（`retryable=true`）；`space_seq` 在提交事务内由 `memtrace_next_space_seq` 连续分配，回滚不留已提交空洞（混沌实测 4,667 连续）。
- **分片与迁移安全**：写事务检查 `space_routing.state == 'active'` 与 `write_epoch` 匹配，否则返回不可重试 `MTX-WRITE-FENCED`；`causal_token` 编码 `(shard, seq/lsn 水位)` 供读后写因果一致性等待。
- **召回通道选择与可解释输出**：`recallInput` 新增可选 `channels`（`["bm25","dense","time","graph"]`，`minItems:1`、枚举唯一，默认全通道）用于通道消融与按需检索；当 `dense` 不在 `channels` 内时不调用 Embedding 服务（纯 BM25 检索零向量推理开销），`bm25`/`time`/`graph` 同理跳过对应通道 SQL 与融合；`explain: true` 时 `contextItem` 返回实际命中通道的 `channel_ranks` 排名对象（补充了原先 `explain` 参数读了但未输出的缺口），Schema `additionalProperties:false` 同步声明 `channels` 与 `channel_ranks` 并由集成测试覆盖。
- **大空间向量检索的两级路径与部分 HNSW 在线生产护栏**：向量数 ≤ `small_space_exact_threshold`（默认 4,096）的空间走 B-tree 预过滤精确距离排序；超过阈值的大空间走 `hnsw.iterative_scan=relaxed_order` 与可配 `hnsw_ef_search`（默认 256，可通过 TOML `hnsw_ef_search` 或环境变量 `MEMTRACE_HNSW_EF_SEARCH` 调整，合法范围钳制在 32..2000），并按空间幂等触发后台 `build_space_hnsw_partial` 任务创建 `m=32, ef_construction=128` 的专属部分 HNSW 索引，消除多租户交叠数据在共享 HNSW 图上的跨空间邻居稀释。部分索引生产护栏（`ops.rs`）：① 逐分区 `CREATE INDEX CONCURRENTLY` + `ALTER INDEX ... ATTACH PARTITION` 在线构建（父空壳 `ON ONLY` 不扫数据、`indisvalid=false` 期间不被优化器误用，全部子索引挂载后自动 `indisvalid=true`；残留未挂载无效子索引先 `DROP INDEX CONCURRENTLY` 清理，已存在有效未挂载子索引直接复用挂载，崩溃可恢复）；② 索引级 `pg_try_advisory_lock` 会话锁防并发重复构建（争用时返回 `skipped="in_progress"` 成功结束），配额计数 + `ON ONLY` 空壳创建包在短临界区 `pg_advisory_lock` 中防止并发超额；③ `max_partial_hnsw_indexes`（默认 256，TOML `max_partial_hnsw_indexes` / env `MEMTRACE_MAX_PARTIAL_HNSW_INDEXES`，0 禁建且召回侧不投递）上限熔断返回成功 `skipped="quota_exceeded"`，检索回退共享索引；④ 后台 worker 每约 60s（以及公开方法 `Engine::cleanup_orphan_partial_hnsw_indexes()`）自动回收 `spaces` 行不存在的孤儿部分索引（父索引普通 `DROP` 仅毫秒级目录操作并 `lock_timeout='5s'` 防锁队列堆积，未挂载残留子索引用 `DROP INDEX CONCURRENTLY` 清理）。

## 4. 未在外部物理环境验证 / 未实现项（明确不声称已达成）

以下项目**未在外部生产级环境验证或未实现**，需要相应外部资源或后续工程立项：

1. **1 亿向量行 Pareto 规模与数千聚合读 QPS 的生产 SLA**：未做 1 亿行、跨 4–16 分片组、数千 QPS 混部压测；本地 130,050 行容器基准不能外推为生产 p95/p99 SLO。大空间专属部分索引在数十万空间的规模下会带来每个大空间一份索引对象的存储/规划开销，需在目标规模下做容量核算与阈值标定。
2. **物理 3 AZ 同步复制下的 AZ 级断电/断网故障切换**：Patroni 三节点（3 etcd + HAProxy）已在本机 Docker 实起并完成硬杀主切换（RTO 22.479s、RPO=0，见 §2.12）；但 Patroni 与 CNPG 验证均基于**单台 Docker 宿主机**，**未在物理多 AZ 云集群 apply 5 集群×3 副本拓扑、未做跨 AZ 断电断网与 etcd DCS 网络分区演练**。因此“物理多 AZ 已确认写 RPO≈0 且自动写恢复 RTO < 60s”仍需在目标云/机房实测。
3. **跨地域异步 DR 与 `region_epoch` 切换演练、生产级大卷 PITR 计时**：本地 MinIO 小数据集 PITR 已实测 RTO 8.295s 且恢复后 doctor 17/17（见 §2.13）；**跨地域异步复制/备份复制、网络分区下的 `region_epoch` 切换与 DR RPO 未演练**，TB 级大卷在生产对象存储带宽下的 PITR RTO 也未标定。
4. **24h 同步复制 soak 压测与在线迁移 `<5s` 写暂停 SLO**：未执行 24 小时连续压测；分片 `state` 围栏与 `write_epoch` 切换已通过集成测试，迁移写暂停时长未在大数据量下标定。部分 HNSW 索引在线构建（逐分区 `CREATE INDEX CONCURRENTLY` + `ATTACH PARTITION` + 配额/孤儿回收）已实现并在 4.3k–6k 向量空间测试通过（含并发写不阻塞断言）；但在百万级行大分区上的构建窗口时长与 `max_partial_hnsw_indexes`（默认 256）对应的磁盘/规划器容量预算未在目标生产规模标定。
5. **真实第三方 Agent 宿主推理会话与客户端内置 OAuth 登录跳转**：外部 IdP 侧完整链路已在独立临时 Keycloak 25 容器实测通过（OAuth 2.1 授权码 + S256 PKCE 登录、错误 verifier 拒绝、RS256 JWT 在线 JWKS 验签与 `iss`/`aud` 校验、`scope` 下授权门控、RFC 9728 PRM、两个 OAuth 用户跨主体挂载、stdio `--proxy` 带 OAuth JWT、撤销即时生效，见 `benchmarks/oauth-keycloak-local.json`）；本地真实 Qwen2.5-3B 已作为 LLM 循环走通双智能体 MCP 挂载/迁移实战。未做项：Claude Code / Codex 客户端内置 `mcp login` 浏览器跳转与动态客户端注册（DCR）联调；且本机 Claude Code 与 Codex 当前均未登录（`loggedIn=false`），因此**未执行 Claude/GPT 模型的宿主推理会话**（`benchmarks/claude-host-batch-c.json` 如实记录）。MemTrace 是 OAuth 2.1 Resource Server，**不自建完整 OAuth Authorization Server 登录/授权端点**，生产对接外部 IdP。
6. **第三方渗透测试与自适应记忆投毒红队**：代码有来源信任分层、不可信隔离、技能封闭 AST 与工具绑定、权限与审计，但未做独立红队或渗透审计。
7. **外部托管商业 Embedding/LLM API、cross-encoder 重排与公开榜单官方口径**：默认离线 `LocalFeatureHashEmbedder` 与离线 LLM 提案器保证零外部依赖可复现。Batch B 已补测**本地 ONNX `bge-m3` INT8 嵌入 + 本地 `Qwen2.5-3B` GGUF LLM** 的抽取/检索/程序门控/QA 消融、真实 `bge-m3` 分布 HNSW 参数校准，以及 **LongMemEval `s_cleaned` 50 条分层子集**（`longmemeval-local.json`；早期 `eval-local.json` 仅为 8 查询自包含冒烟，详见 [`docs/benchmarks-batch-b.md`](benchmarks-batch-b.md)）。**仍未验证**：OpenAI 等外部托管付费 API 的在线吞吐与效果对照、生产 cross-encoder 重排模型、LongMemEval 全量 500 题与官方 GPT-4o judge 榜单分数、BEAM 基准。
8. **gRPC 外部 API 与 S3/MinIO 外部对象存储后端**：当前对外接口为 MCP（stdio + Streamable HTTP）与 REST；Blob 为本地卷内容寻址存储 + OCI Registry HTTP push/pull。**gRPC 服务端未实现**；`.mtrace` 对象存储网关未实现。
9. **安全与工具链边界**：`cargo-deny check advisories licenses bans sources` 已全部实跑通过（EXIT 0，advisories 0 error/0 warning，wildcard 0 告警）；`deny.toml` 的 `bans.multiple-versions` 保留 `warn`（35 条均为第三方 crate 自身传递依赖的多版本并存，非本工作区直接声明，升级为 warn 仍不影响退出码）；2 条 advisory `ignore`（`RUSTSEC-2026-0543`、`RUSTSEC-2026-0620`）有明确非触发前提/无上游修复依据并在 CI 做前置断言，若未来升级到受影响特性或修改 `RUSTFLAGS` 需重新评估。第三方渗透测试与自适应记忆投毒独立红队未执行。
10. **MCP 官方完整参考夹具场景集**：官方 runner 的通用协议/Schema/HTTP/Skills 扩展场景已实测（0 非夹具失败），但**未声称**需要固定 `test_simple_text`、`json_schema_2020_12_tool` 等参考测试工具的完整套件在本领域服务器上全过。另本地 Node v24 on Windows 的 runner 退出时存在 libuv 句柄断言（不影响已写出的 `checks.json`），Linux CI 环境建议复跑确认干净退出码。
11. **PG 小版本升级与依赖安全基线维护**：`pgvector`/`pg_textsearch` 源码编译针对构建时精确 `server-dev` 小版本头文件，升级 PG 镜像小版本时需同步重建扩展镜像并重跑 Phase 0 门禁。

## 5. 关于扩展版本的两段验证记录（避免混淆）

- README 设计阶段记录过：在 `postgres:17`（17.10）上用 ABI 兼容的预编译 `pgvector 0.8.7` / `pg_textsearch 1.4.0` 对 DDL 草案做过 37/37 行为断言。那是**设计期契约与 DDL 验证**。
- 本次 Rust 实现期全部 Rust 测试、基准与 SDK/CLI/混沌测试，均使用 `deploy/docker/Dockerfile.postgres` **从源码针对精确 server-dev 头文件编译**的 **`pgvector 1.0.0` + `pg_textsearch 1.7.0`**，在 PG **17.10** 与 PG **18.7** 双版本上运行。两组数字对应不同阶段与环境，互不替代。

## 6. 本地复现入口

- 一键 Rust 构建 + clippy + 测试 + CLI 冒烟脚本：`scripts/verify-all.sh`（在可访问 PG17/PG18 测试库的 Linux Rust 容器内运行；环境变量 `MEMTRACE_TEST_PG17_HOST`、`MEMTRACE_TEST_PG18_HOST` 可覆盖默认主机名）。第 4 步直接利用 `memtrace migrate` 自动建库，不再依赖容器内 `psql` 或 `docker` 命令；构建容器内无 Docker CLI/PyYAML 时可传 `SKIP_DEPLOY_VALIDATE=1` 跳过第 5 步，单独在宿主运行第 5 步。
- CLI 进程级 E2E：`python3 scripts/smoke_cli_e2e.py`（参数见脚本 `--help`；本轮用最新 release 二进制重跑 **10/10 全过**）。
- 混沌账本测试：`python3 scripts/chaos_ledger_test.py --report benchmarks/chaos-local.json --cleanup`（需要本机 Docker，只创建/清理 `memtrace-chaos-*` 容器）。
- 检索质量与擦除冒烟：`python3 scripts/eval_harness.py`。
- 部署与安全静态验证（需本机 Python `yaml` 与 Docker Compose v2）：`python scripts/validate-deployments.py`。
- 依赖安全审计（在 `memtrace-dev` 等带 cargo-deny 0.22.3 的 Linux 环境）：`cargo-deny check advisories licenses bans sources`（已实测 EXIT 0）。
- Patroni 三节点 HA 杀主切换：`deploy/patroni/README.md` 步骤构建 `memtrace/pg:18` 与 `memtrace/patroni:18` 后，`docker compose -f deploy/patroni/docker-compose.patroni.yml up -d --no-build`，再运行 `python scripts/patroni_ha_test.py --cleanup`（脚本自动等冷启动流复制就绪并输出报告，结束后清理栈）。
- S3/MinIO PITR 演练：`python scripts/pitr_s3_test.py`（默认自动清理其创建的 `memtrace-pitr-*` 容器与网络，产出 `benchmarks/pitr-s3-local.json`）。
- 大空间部分 HNSW 索引相关测试单独运行：`cargo test -p memtrace-server --test pg_large_space_hnsw -- --nocapture`（4 项，需 PG17 测试容器）。
- CI 配置：`.github/workflows/ci.yml`（`push`/`pull_request`/`workflow_dispatch` 触发）与 `.github/workflows/ha-pitr.yml`（手动 + 每周日 UTC 03:17 定时触发 Patroni 与 PITR 演练）。两个文件的 YAML、LF 换行及全部 18 个内嵌 `run` 脚本的 `bash -n` 已在本地校验通过；其中 Rust build/clippy/test、`smoke_cli_e2e.py`、`migrate`/`doctor`/`serve` 与 Python/TS SDK 测试、`tsc 5.9.3 --strict`、`validate-deployments.py`、`fetch-vendor.sh` 缓存校验等核心命令均已在本机真实执行通过；推送至 GitHub 远端（https://github.com/onwardever/MemTrace）后的 GitHub-hosted runner 实际运行状态以远端 Actions 运行记录为准（不在本地预先冒称云端已通过）。
- 单机 Compose 与本地二进制启动步骤见根目录 [`README.md`](../README.md) 的「快速启动与运行」章节。

## 7. 验证环境外部事件与恢复记录（如实备注）

本轮验收过程中，宿主机 **C: 盘一度被占满至 100%（仅剩约 30MB）**，Docker Desktop 的数据 VHDX（`C:\Users\...\AppData\Local\Docker\wsl\disk\docker_data.vhdx`）读块返回 I/O error，内核对所有容器进程（含 `dockerd`/`containerd` 及用户容器）触发 SIGBUS（signal 7）并使 Docker API 无响应。该事故与 MemTrace 代码无关（当时正进行 PG 基准/容器运行，磁盘耗尽为宿主机累积镜像、VHDX 与缓存共同作用）。

处置与恢复事实（已核对）：

- 仅清理了**纯包管理缓存**（`pip` 缓存约 3.6GB、`npm` 缓存、`uv` 的 `cache` 子目录——均未触碰 `uv` 解释器目录、项目文件、镜像或数据卷），随后 C: 可用空间恢复到 **>60GB**（后续又清理了部分陈旧临时构建文件/缓存）。
- 重启 `docker-desktop` WSL 后 Docker 引擎恢复；对因崩溃元数据丢失的 `agora-*` 7 个容器，仅在其自身项目目录用其原 `docker-compose.yml` 以 `docker compose up -d --no-build` 重建（复用原有镜像与既有命名卷 `agora_postgres_data`/`agora_redis_data`/`agora_workspace_data`，未删除或重建其卷），恢复后全部 healthy。
- 两个 Kind 集群（我们的 `memtrace-verify` 与用户的 `toolradar`）容器重启后 IP 发生互换导致 kubelet kubeconfig 指向旧 IP，已通过将节点内 kubeconfig `server` 指向本机 `https://127.0.0.1:6443` 并重启 kubelet/静态控制面进程修复，**两个 Kind 节点最终均为 `Ready`**；结束时用户原有的 **21 个容器全部在运行**。
- 我们自建的测试容器（Compose 栈、Kind `memtrace-verify`、PG/zot/build 测试容器）在收尾阶段按清单清理，用户原有容器与数据卷未删除；本地保留编译好的 PG/扩展镜像以便用户直接使用 Compose（详见最终交付说明）。


