# MemTrace

面向 AI Agent 的**记忆与上下文数据库**：包含完整架构设计方案，以及已按方案实现并通过本地实测的 **Rust 引擎与服务**。

MemTrace 让智能体随时间/使用持续积累并演化记忆：原生支持**情景（Episodic）、语义（Semantic）、程序性（Procedural）**三类长期记忆与工作上下文，内置**双时态时序知识图谱**、**记忆固化**与**分级自治冲突消解**、**MCP 原生工具接口**；支持**跨智能体实时挂载与离线迁移**；支持**单节点（Docker Compose / systemd）**与**单地域 3 AZ 高可用分布式**部署形态。

> **当前交付状态（重要）**：本仓库同时交付经确认的架构方案、6 篇 ADR、Draft 2020-12 JSON Schema 契约、DDL 与测试夹具，以及 **Rust workspace 完整实现**（`memtrace-core` / `memtrace-store` / `memtrace-mtrace` / `memtrace-server`，单二进制 `memtrace`）。
> 本地已实测通过：release 构建、`clippy -D warnings`、**42/42** Rust 测试（真实源码编译 `pgvector 1.0.0` + `pg_textsearch 1.7.0` 的 PG 17.10 / 18.7 集成、`proptest` 参考模型、真实 `rmcp` stdio/Streamable HTTP 双时代客户端往返、跨 Agent 挂载与 `.mtrace`/OCI 迁移、大空间部分索引 worker 闭环）、CLI 10/10 端到端、容器故障注入账本一致性、Python/TS SDK 各 3/3 测试、Phase 0 本地向量/BM25/RLS 过滤召回门禁全部通过、根 `Dockerfile` 完整多阶段构建与 `docker compose up -d --build` 真实起栈、CNPG v1.31 operand 真实 bootstrap 与 19/19 admission webhook dry-run、`cargo-deny` 与严格 `tsc`、官方 MCP conformance 通用场景实测。
> **生产多 AZ 物理环境验收项**（1 亿向量 SLA、物理 3 AZ 同步复制 RPO≈0/RTO<60s、真实宿主 OAuth 登录联调、第三方红队等）**未声称已达成**，逐条见 [`docs/implementation-status.md`](docs/implementation-status.md)。

## 1. 已确认的核心决策（8 项）

以下决策已经用户逐项确认，构成整个架构不可擅自更改的前提：

| # | 维度 | 决策 |
|---|---|---|
| 1 | 存储内核路线 | **Rust 认知与数据库引擎 + 统一 PostgreSQL 事务底座**（复用 PG 事务/WAL/同步复制/PITR + `pgvector` + `pg_textsearch`；不从零自研 Raft+LSM 内核，不拼装多套图/向量/搜索库） |
| 2 | 单节点形态 | **Docker Compose / systemd**（1 个 Rust 服务 + 1 个定制 PG 实例；不为“零子进程”另写嵌入式存储后端） |
| 3 | 参数态范围 | **非参数化外部记忆为主**（不迁移跨模型 KV-Cache，不做 LoRA 训练流水线；推理侧 prefix cache 自然受益） |
| 4 | 规模与高可用 | **中大型单地域 3 AZ**（目标约 1 亿向量行含多表示、数十万空间、单空间百万级事实/事件、数千聚合读 QPS；跨地域异步灾备而非跨洋同步强写） |
| 5 | 迁移/挂载形态 | **首期四种全覆盖**：实时远程挂载、快照克隆/Fork、私有叠加 Overlay、离线 `.mtrace` 导出导入（均已实现） |
| 6 | 自我与身份 | 默认 **`provenance_preserve`**（保留 `experiencer_id`，A 的经历不被 B 误认成自己的）；另提供显式授权的 **`persona_transfer`** |
| 7 | 冲突自治度 | **分级自治**：明确用户纠错、作用域共存、权威接替自动原子处理；同权冲突置 `disputed`；程序性规则/技能晋升走验证与可配置审批 |
| 8 | 技能可移植 | **能力声明 + 挂载时 `tool_manifest` 绑定检查**：未绑定/超权步骤禁用；**DB 从不执行脚本** |

## 2. 一句话回答“用 Rust 实现怎么样”

**非常适合用 Rust 写核心引擎、双时态/分支事务模型、检索规划与 ContextPack、巩固/冲突/技能状态机、`.mtrace` 迁移与 MCP 服务；不建议首期用 Rust 从零自研存储内核。** Rust 提供无 GC 停顿的低尾延迟、内存安全、单二进制交付和官方 MCP SDK（`rmcp`）；事务持久化、索引 WAL 与流复制交给 PostgreSQL 底座，把工程投入集中在记忆模型与演化语义差异化上。详见设计文档[第 3 章](docs/architecture/memtrace-design.md)。

## 3. 架构概览

```text
Agent Hosts（MCP 2026-07-28 / 2025 系列、SDK、可选生命周期 Hooks）
        │ stdio / Streamable HTTP / REST / OCI（gRPC 为远期可选形态，未实现）
        ▼
Stateless Rust Gateways（OAuth 2.1 RS JWT / API Key / HMAC 票据 / 七种细粒度 scope）
        │
Rust Cognitive & DB Engine（同一二进制：serve / worker / mcp / control 子命令）
  ├─ 双时态区间代数 + 不可变修订 + 分支事件流（Fork / Overlay / 三方合并 / rebase / revert）
  ├─ 分级自治冲突引擎 + 程序性生命周期（封闭 AST/工作流 + 工具绑定 + 晋升治理）
  ├─ 混合检索（向量 / BM25 / 图 / 时序 / 程序触发）+ ContextPack token 预算编译
  └─ 事务外 LLM 抽取提案（推理缓存，绝不执行 LLM SQL/Shell）+ 巩固 + `.mtrace`（签名 / OCI / staging 原子导入）
        │ 分片本地短事务（write_epoch 围栏、SKIP LOCKED、空间路由状态机）   │ 内容寻址 Blob（本地卷）
        ▼                                                    ▼
PostgreSQL HA Shard Groups（唯一规范事务真源）                  本地数据卷（外部 S3 网关未接入）
  memtrace-meta（3 实例跨 AZ）：ShardMap 与全局策略
  Data Shards（初期 4 组 × (1 主 + 2 同步备) = 12 实例跨 3 AZ → 扩 8/16 组）
```

三条硬不变量：

1. **一个规范事务真源**：图、双时态版本、分支可见事件、证据、ACL、向量与 BM25 索引默认在同一个 PG 分片事务提交、同一 WAL 流复制与 PITR 恢复。
2. **热路径与认知路径分离**：写入与检索默认零 LLM；LLM 只在事务外产出领域提案 JSON，由受信 Rust 代码执行参数化命令，绝不执行 LLM 生成的 SQL/Shell。
3. **不可变修订 + 完整来源 + 四身份分离**：区分 `owner_principal_id`（所有者）、`subject_ids`（关于谁）、`experiencer_id`（谁的经历）与仅从 Token 推导的当前调用者。

## 4. 快速启动与运行

### 4.1 Docker Compose（单机最快方式）

前置：Docker 与 Docker Compose v2。默认 Compose 使用源码编译扩展的 PG 18 镜像（`pgvector 1.0.0` + `pg_textsearch 1.7.0`），PostgreSQL **不向宿主机映射端口**（卷挂载在 PG 18 要求的 `/var/lib/postgresql`），只开放 `127.0.0.1:8765` 给 MemTrace。容器以非 root 用户（uid `10001`）运行。

```bash
cat > .env <<'EOF'
POSTGRES_PASSWORD=change-me-strong-pg-password
MEMTRACE_BEARER_TOKEN=change-me-local-owner-token-at-least-32-chars
MEMTRACE_PUBLIC_BASE_URL=http://127.0.0.1:8765
# 可选：国内/受限网络加速镜像源（默认留空走官方源）
# DEBIAN_MIRROR=http://mirrors.ustc.edu.cn
# RUST_CRATES_SPARSE_MIRROR=https://rsproxy.cn/index/
EOF

docker compose up -d --build
docker compose ps                 # postgres 与 memtrace 均 healthy
curl -fsS http://127.0.0.1:8765/healthz
curl -fsS http://127.0.0.1:8765/readyz
```

连接 MCP（Streamable HTTP，端点 `http://127.0.0.1:8765/mcp`，Header `Authorization: Bearer <MEMTRACE_BEARER_TOKEN>`，`MEMTRACE_BEARER_TOKEN` 映射为本地 `local:owner` 全 scope 身份，`allow_loopback_anonymous` 默认为 `false`；请求头 `Accept` 需包含 `application/json, text/event-stream`）：

```bash
# 初始化探测（2025-11-25 initialize 握手）
curl -sS http://127.0.0.1:8765/mcp \
  -H "Authorization: Bearer $MEMTRACE_BEARER_TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"curl-demo","version":"0"}}}'

# 创建空间（REST）
curl -sS -X POST http://127.0.0.1:8765/v1/spaces \
  -H "Authorization: Bearer $MEMTRACE_BEARER_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"space_kind":"agent_experience"}'
```

### 4.2 本地源码构建与 CLI

前置：Rust ≥ 1.88（本机实测 1.100.1），以及预加载 `pg_textsearch` 的 PostgreSQL（用 `deploy/docker/Dockerfile.postgres` 构建；扩展版本 `pgvector 1.0.0`、`pg_textsearch 1.7.0`）。

```bash
cargo build --release --workspace
BIN=./target/release/memtrace   # Windows 下为 ./target/release/memtrace.exe

export DATABASE_URL="postgresql://postgres:<password>@127.0.0.1:5432/memtrace"
export MEMTRACE_BEARER_TOKEN="local-dev-owner-token-0123456789abcdef"

$BIN migrate                     # 目标库不存在时自动在维护库建库后迁移（参数化/安全引用库名）
$BIN doctor                     # 17 项自检（扩展、RLS、角色、函数、触发器等）
$BIN serve --listen 127.0.0.1:8765
# 其他常用子命令：
# $BIN worker --database-url "$DATABASE_URL"   # 独立后台 worker；serve 默认已内嵌 worker（--no-worker 可关闭）
# $BIN mcp --stdio                                      # 本地直连 PG 的原生 MCP stdio
# $BIN mcp --stdio --proxy http://127.0.0.1:8765/mcp --bearer "$MEMTRACE_BEARER_TOKEN"
# $BIN keygen --out-dir ./keys
# $BIN token issue --principal agent-b --scopes memory:read,memory:write --space-ids <uuid>
# $BIN space create|list|export|import ...
# $BIN mount create|list|revoke ...
# $BIN transfer export|import|plan ...
# $BIN bench --database-url "$DATABASE_URL" --vectors 100000 --spaces 10000 --queries 24
```

客户端挂载方式：

- **远程直连 MCP**：Streamable HTTP URL `http://127.0.0.1:8765/mcp`（Bearer token）。
- **挂载特定智能体的记忆（MountProfile URL）**：先调用 `memtrace_mount_create` 创建挂载档案，返回的 `endpoint_url` 形如 `http://<host>:8765/mcp/mounts/mprof_<opaque>`，该 URL 绑定源空间/分支、模式（实时/Fork/Overlay/导入）与 scope 收窄；也可在普通工具调用里显式传 `mount_id` 或 `mount_profile_id`（服务端校验 `mounts.owner_principal_id` 防跨主体劫持）。
- **stdio 宿主（Claude Desktop / Cursor 等本地拉起）**：命令 `memtrace`，参数 `["mcp","--stdio","--proxy","http://127.0.0.1:8765/mcp","--bearer","<token>"]`（无需在宿主侧配置数据库连接），或直接 `["mcp","--stdio"]` 配合 `DATABASE_URL` 环境变量直连数据库。
- **离线迁移**：Agent A 用 `memtrace transfer export`（或 `memtrace_space_export` / `transfer_export`）导出带 Ed25519 签名与可选 `age` 加密的 `.mtrace` 包（也可推送 OCI Registry），Agent B 侧用 `transfer import` 以 pinned `key_id` 公钥验证后原子导入（可选 `reuse_vectors` 复用向量或 `reembed_only` 重嵌）。

### 4.3 Python / TypeScript SDK

- Python：`sdk/python/`（`pip install -e sdk/python`），`from memtrace_sdk import MemTraceClient`。测试：先启动本地 `memtrace serve`，再运行 `python -m unittest discover -s sdk/python/tests -v`（测试读取环境变量 `MEMTRACE_TEST_URL`（默认 `http://127.0.0.1:18766`）与 `MEMTRACE_TEST_TOKEN`（默认 `sdk-owner-token-abcdef1234567890`），客户端用法 `MemTraceClient(base_url, api_key=...)`）。
- TypeScript（Node ≥ 20，零第三方运行时依赖，原生 `fetch`）：`sdk/typescript/memtrace.mjs`（包名 `@memtrace/sdk`，ESM 类型声明 `memtrace.d.mts` 与 `memtrace.d.ts`——`.mjs` 在 NodeNext 解析下匹配 `.d.mts`，已用 `tsc 5.9.3 --noEmit --strict` 实测通过）。测试：同样先启动本地 `memtrace serve`，再运行 `node --test sdk/typescript/test/memtrace.test.mjs`（读取相同的 `MEMTRACE_TEST_URL` / `MEMTRACE_TEST_TOKEN` 环境变量，用法 `new MemTraceClient({ baseUrl, apiKey })`）。

### 4.4 其他部署形态

- **systemd 裸机**：`deploy/systemd/memtrace.service`（网关）+ `memtrace-worker.service`（巩固/异步任务 worker）+ `config.toml.example` / `memtrace.env.example`。
- **PgBouncer**：`deploy/pgbouncer/pgbouncer.ini`（`pool_mode = session`——因为引擎在会话内执行 `SET ROLE memtrace_app` 与事务级 HMAC 票据 GUC，不能用 transaction pooling 跨事务复用会话状态）。
- **CloudNativePG（Kubernetes）**：`deploy/cnpg/`（含 `README.md`、`secrets.example.yaml`、4+1 个 3 实例 `Cluster`、每集群独立 PDB、`Pooler` 与网关/worker/HPA）与 CNPG 专用 operand 镜像 `deploy/docker/Dockerfile.cnpg`（见 `deploy/cnpg/README.md`）。
- **Patroni（裸机/VM 或 Compose）**：`deploy/patroni/`（`patroni.yml`、`docker-compose.patroni.yml`、`haproxy.cfg`、`post_bootstrap.sh`）。
- **运维手册**：`docs/runbooks/`（备份恢复 PITR、故障切换与 `write_epoch` 围栏、擦除与审计事件响应、分片再均衡迁移）。

## 5. 仓库文件导航

### Rust 实现与测试

- `Cargo.toml` / `Cargo.lock` / `deny.toml`：4 个 crate 的 workspace（`rust-version = "1.88"`、`license = "Apache-2.0"`），`rmcp` 精确钉版 `=3.17.0`；根目录 `LICENSE` 为 Apache-2.0 全文；`deny.toml` 为 `cargo-deny` 0.22.3 兼容的 `version=2` 许可证白名单（`allow` 显式列出 MIT/Apache-2.0/`MIT-0`/`CDLA-Permissive-2.0` 等，未列出的 GPL/AGPL/SSPL/`BUSL-1.1`/LGPL 一律拒绝）。
- `crates/memtrace-core`：纯领域类型、双时态区间代数、分级冲突策略、封闭条件 AST 与工作流校验、JCS/SHA-256/Ed25519、JSON Schema 契约与错误码；测试 `tests/{conformance,properties,unit_rules}.rs`（含 `proptest`）。
- `crates/memtrace-store`：PG 连接池与迁移（`pool.rs`，角色创建用集群级 `pg_advisory_xact_lock` 防并发竞态）、HMAC 票据（`authz.rs`）、空间与 ACL（`spaces.rs`）、不可变断言与双时态（`facts.rs`/`fact_view.rs`）、分支 Fork/Overlay/合并/rebase/revert（`branch.rs`）、统一事务 `commit_batch`（`engine.rs`）、冲突消解、擦除与后台任务执行（`ops.rs`：含 `build_space_hnsw_partial` worker 处理器）、技能生命周期与工具绑定（`proc.rs`）、混合检索与 ContextPack（`recall.rs`：≤4096 向量小空间精确预过滤；大空间 `relaxed_order` + 可配 `hnsw_ef_search`（默认 256）+ 幂等投递后台 `build_space_hnsw_partial` 专属部分 HNSW 索引任务）、`mount.rs`、`sharding.rs`、`llm.rs`、`embed.rs`、`commits.rs`。
- `crates/memtrace-mtrace`：`.mtrace` 签名/JCS/Schema/领域验证、`age` 加密、staging 原子导入与增量幂等、向量复用/重嵌、OCI layout 与 Registry HTTP、Parquet、Mem0/Graphiti 适配器。
- `crates/memtrace-server`：`memtrace` 二进制 CLI、`http.rs`（MCP Streamable HTTP + REST + PRM + metrics）、`mcp_handler.rs`（12 工具 + Resources/Prompts/SEP-2640 Skills + 双挂载）、`authn.rs`（本地令牌/API Key/HMAC 票据/JWT RS256）、`stdio.rs`（stdio 服务与 `--proxy`）、`doctor.rs`（17 项自检）、`bench.rs`；集成测试在 `crates/memtrace-server/tests/`（7 个测试文件 24 项，含 `pg_large_space_hnsw.rs`）。
- `migrations/0001_initial_draft.sql`、`migrations/0002_runtime_extensions.sql`、`migrations/0003_security_and_branch_episodes.sql`（安全 RLS 补丁、`branch_episodes` 与分支可见 Episode 函数）。

### 部署与运维

- `Dockerfile`（多阶段 Rust 构建、BuildKit 缓存挂载、非 root 运行，支持可选 `DEBIAN_MIRROR` / `RUST_CRATES_SPARSE_MIRROR` 参数）、`.dockerignore`（保留 PG 构建必需的 `deploy/docker/vendor/*.tar.gz`）、`docker-compose.yml`（PG 不暴露宿主机端口、PG18 卷挂载 `/var/lib/postgresql`、透传可选构建镜像源参数）。
- `deploy/docker/Dockerfile.postgres`（源码编译 `pgvector` + `pg_textsearch` 的 PG 镜像）、`Dockerfile.cnpg`（基于 CNPG operand 基底、同镜像头文件原位编译扩展）、`Dockerfile.rust-dev` 与 `scripts/fetch-vendor.sh`。
- `deploy/systemd/`、`deploy/cnpg/`、`deploy/patroni/`、`deploy/pgbouncer/`、`docs/runbooks/`。

### SDK、脚本与实测报告

- `sdk/python/`（`memtrace-sdk`）、`sdk/typescript/`（`@memtrace/sdk`）。
- `scripts/`：`verify-all.sh`（一键构建/clippy/测试/CLI 冒烟）、`smoke_cli_e2e.py`、`chaos_ledger_test.py`、`eval_harness.py`、`validate-deployments.py`。
- `benchmarks/`（真实运行产出的原始 JSON）：`phase0-local.json`、`chaos-local.json`、`cli-e2e.json`、`eval-local.json`、`compose-local.json`、`cnpg-local.json`、`mcp-conformance.json`。
- 实现与验证状态文档：[`docs/implementation-status.md`](docs/implementation-status.md)、[`docs/benchmarks-phase0.md`](docs/benchmarks-phase0.md)。

### 主设计文档与决策记录

- **[`docs/architecture/memtrace-design.md`](docs/architecture/memtrace-design.md)** — 完整架构设计方案（16 章：竞品与底座调研、Rust 评估、数据模型、双时态分支语义、索引与 Blob、写入/固化/冲突/技能演化、检索与 ContextPack、MCP 12 工具与双挂载、`.mtrace` 规范、安全与投毒防御、单机与分布式 HA 容量/SLO、验证记录、Phase 0–3 路线图与一手参考链接全集）。
- ADR（背景 / 决策 / 备选否决理由 / 后果与真库证据）：
  - [ADR-001：Rust 引擎 + 统一 PostgreSQL 底座](docs/architecture/adrs/ADR-001-rust-engine-unified-postgres.md)
  - [ADR-002：不可变修订 + 双时态区间 + 追加式分支事件模型](docs/architecture/adrs/ADR-002-bitemporal-immutable-branch-model.md)
  - [ADR-003：以 MemorySpace 为分片原子单位与 `write_epoch` 在线迁移围栏](docs/architecture/adrs/ADR-003-space-sharding-epoch-fencing.md)
  - [ADR-004：MCP 无状态双挂载（MountProfile URL + 显式 `mount_id`）](docs/architecture/adrs/ADR-004-mcp-stateless-dual-mount.md)
  - [ADR-005：程序性记忆类型边界、能力绑定与分级晋升](docs/architecture/adrs/ADR-005-procedural-boundary-and-promotion.md)
  - [ADR-006：`.mtrace` v1 逻辑格式、信任签名与原子 staging 导入](docs/architecture/adrs/ADR-006-mtrace-logical-bundle-atomic-import.md)

### JSON Schema 契约（Draft 2020-12）

| 文件 | `$id` 与内容 |
|---|---|
| [`spec/jsonschema/common.schema.json`](spec/jsonschema/common.schema.json) | `https://schemas.memtrace.dev/common/v1/common.schema.json`：公共 UUID/时间/主体引用（禁 `.` 保证票据分隔安全）/SHA-256 摘要/全部共享枚举 |
| [`spec/jsonschema/mtrace-manifest.schema.json`](spec/jsonschema/mtrace-manifest.schema.json) | `.../mtrace/v1/mtrace-manifest.schema.json`：`.mtrace` 根清单（`required_features` 兼容机制、`persona_transfer` 必带 `identity_mapping`、增量必带 `from_commit_id` 与 `commit_delta`、JCS 安全整数上界、Ed25519 条件必填） |
| [`spec/jsonschema/mtrace-records.schema.json`](spec/jsonschema/mtrace-records.schema.json) | `.../mtrace/v1/mtrace-records.schema.json`：14 种记录 `$defs` + 封闭 `conditionAst`（6 类算子）与 `workflowSpec`/`workflowStep`（6 类扁平步骤）+ `active` 晋升条件约束 |
| [`spec/jsonschema/mcp-tools.schema.json`](spec/jsonschema/mcp-tools.schema.json) | `.../mcp/v1/mcp-tools.schema.json`：`x-memtrace-tools` 映射 **12 个 `memtrace_*` 工具**到 24 组输入/输出 `$defs`（均 `additionalProperties:false`；非 dry-run 导入强制 `import_plan_id` + `plan_hash`；实现期增补 `mount_id`/`mount_profile_id`/`branch_id`/`causal_token` 可选参数） |

### 测试夹具与规则说明

- **[`spec/examples/README.md`](spec/examples/README.md)** — 夹具索引、验证统计、JCS/哈希/签名精确公式、Schema 与领域分层原则、14 种记录映射与 `LEAD` 折叠公式、全部 `MT-*` 领域规则编号、分支可见性求解伪代码与最小 Python 复跑片段。
- [`spec/examples/canonical-vectors.json`](spec/examples/canonical-vectors.json) — 6 组 RFC 8785 JCS 规范化与 SHA-256 测试向量（覆盖 UTF-16 代理项排序与数字样式键陷阱）。
- [`spec/examples/bundle-valid/mtrace-manifest.json`](spec/examples/bundle-valid/mtrace-manifest.json)（目录 `spec/examples/bundle-valid/`）— 真实迷你 `.mtrace` 包：14 个记录 JSONL（68 条记录）、3 个内容寻址 Blob、`checksums.sha256` 与真实 **Ed25519 分离签名**。
- [`spec/examples/mcp-tools-valid.json`](spec/examples/mcp-tools-valid.json) — 12 个 MCP 工具输入/输出正例。
- [`spec/examples/schema-invalid-cases.json`](spec/examples/schema-invalid-cases.json) — 14 个 Schema 负例（`base` + RFC 6902 `patch`）。
- [`spec/examples/domain-scenarios.json`](spec/examples/domain-scenarios.json) — 9 个“Schema 通过但领域规则拒绝”边界负例（精确到 `MT-*` 错误码）与全部正向领域场景（双时态/分支真值、冲突矩阵、身份渲染、增量映射、向量复用/重嵌、合并、清洗、信任门等）。

## 6. 已执行验证与未验证边界

> 详细逐项证据、文件映射和复现命令见 [`docs/implementation-status.md`](docs/implementation-status.md)。

### 6.1 Rust 实现期已真实执行并通过的验证（2026-12-24）

- **构建与工具实跑**：Linux Rust 容器内 `cargo build --release --workspace` 通过；`cargo clippy --workspace --all-targets -- -D warnings` 0 告警通过；3 个 Dockerfile（根 `Dockerfile`、`Dockerfile.postgres`、`Dockerfile.cnpg`）`docker build --check` 均 0 告警通过。`cargo-deny 0.22.3` 实跑 `cargo-deny check licenses bans sources` 输出 **`bans ok, licenses ok, sources ok`（EXIT 0）**（`deny.toml` 已迁移到新版 `version=2` 白名单格式并补入 `MIT-0`、`CDLA-Permissive-2.0`；`advisories` 漏洞库联网检查未跑）。TypeScript `5.9.3` 严格模式 `tsc --noEmit --strict`（NodeNext/ES2022）对 `memtrace.d.mts`/`memtrace.d.ts` 与消费者示例类型检查通过（期间发现并修复了 `.mjs` 需要 `.d.mts` 声明文件的解析问题）。
- **Rust 测试 42/42 通过**：在 `memtrace/pg:17`（PG **17.10**）与 `memtrace/pg:18`（PG **18.7**）真实容器上执行（两镜像均**源码编译 `pgvector 1.0.0` + `pg_textsearch 1.7.0`**）：
  - core 18 项（JCS、Ed25519、Schema/领域正负例、双时态/冲突/显式时间锚点门控、6 组 `proptest` 参考模型属性测试）；
  - server 24 项真库集成（含 PG17/18 迁移与 17 项 `doctor`、双时态追溯修正 `known_at`、Fork/Overlay/三方合并/rebase/revert 与分支 Episode 隔离、不可信规则隔离、分级冲突消解闭环、技能四态绑定与晋升审批、跨 Agent 四种挂载与身份/`mount_id`/MountProfile URL 门控、`.mtrace` 签名/`age`/OCI + 真实 `zot` push/pull/向量复用与重嵌零 LLM 抽取、并发原子可见 `{0,N}`、24 并发幂等、`space_seq` 连续、`SKIP LOCKED`/`job_effects` 幂等、跨 PG17+PG18 后端 `ShardPoolRouter` 与 `write_epoch`/因果令牌围栏、真实 `rmcp` 客户端 `2026-07-28` Discover 与 `2025-11-25` Initialize 双时代往返、Prompts 与 SEP-2640 Skills、JWT RS256/PRM、原生 stdio 纯净 JSON 与 `--proxy`、HMAC 伪造/过期拒绝与跨租户 `42501`，以及新增 `pg_large_space_hnsw.rs` 验证大空间 `relaxed_order`/`ef_search` 设置不泄漏、召回幂等投递部分索引任务、worker 建部分索引、参数化查询命中部分索引）。
  - **测试抓出并已修复的真实并发缺陷**：全新 PG 集群上多个实例并发 `Store::connect` 时角色检查与 `CREATE ROLE` 存在 TOCTOU 竞态（实测 3/5 并发启动报 `pg_authid` `23505`）；现已在 `pool.rs` 用集群级 `pg_advisory_xact_lock` 包裹角色幂等创建，42 项测试全过。
- **CLI 进程级 E2E 10/10**（`benchmarks/cli-e2e.json`，`overall_ok=true`）：在全新数据库 `mt_smoke`（`migrate` 自动建库）上通过 `keygen`、`migrate`+`doctor`（17 项）、`space`、`serve`、`token`、`mount`、`transfer export/import`（pinned 公钥验签后召回命中）、`mcp --stdio` 本地与 `--proxy`。
- **容器级混沌账本测试通过**（`benchmarks/chaos-local.json`，`overall_ok=true`）：PostgreSQL SIGKILL 重启阶段 **2,049** 个逻辑幂等操作、Server SIGKILL 重启阶段（服务恢复 **3.51s**）**1,749** 个逻辑幂等操作；故障期传输/超时错误经同幂等键重试对账后 **0 未决**，DB Episode 行数与逻辑键 distinct 数严格相等，`space_seq` 为 `1..3799` 无重复、无空洞（`contiguous=true`）。**注意：这是单机容器 kill 测试，不等同于物理 3 AZ 同步复制断电断网演练。**
- **Docker Compose 真实构建与起栈**（`benchmarks/compose-local.json`，`overall_ok=true`）：执行真实 `docker compose up -d --build`（`postgres` 与 `memtrace` 两镜像均由 Compose `build` 声明构建）后两服务均 `healthy`；网关容器非 root uid **`10001`**；PostgreSQL **无宿主端口映射**；`/healthz` 与 `/readyz` 200；REST 建空间、写入 Episode、召回命中锚点与 MCP `initialize` 全部实测通过。期间修复了 `.dockerignore` 排除 vendor 源码包导致 Compose `postgres` 构建失败的问题，以及 PG 18 要求卷挂载 `/var/lib/postgresql`（挂载 `/data` 会被 PG18 entrypoint 拒绝启动）的问题。
- **CNPG operand 与 Kubernetes 真实验证**（`benchmarks/cnpg-local.json`）：
  - 新增 `deploy/docker/Dockerfile.cnpg`（在 CNPG operand 基底内同小版本 headers 原位编译 `pgvector 1.0.0` + `pg_textsearch 1.7.0`，uid=26、自带 barman-cloud、PG 工具在 `PATH`）本地构建成功并在隔离 Kind v1.33.1 集群（独立 kubeconfig、不触碰用户 `toolradar` 集群）+ CNPG operator **v1.31.0** 下真实 bootstrap 单实例 Cluster 到 **`Cluster in healthy state`**（`readyInstances=1`）。
  - 业务库 `memtrace` 内 `vector`/`pgcrypto`/`btree_gist`/`pg_textsearch` 全部就位、`shared_preload_libraries` 含 `pg_textsearch`、角色 `memtrace_app` `NOBYPASSRLS`；在该 CNPG 实例上运行 release `memtrace migrate` 与 `memtrace doctor`：**`doctor` 17/17 全过（`ok=true`）**（含 RLS 实时探针、HMAC 防伪造/过期、索引有效性、预加载检查）。
  - 生产 `deploy/cnpg/` 清单（5 个 3 实例同步复制 Cluster + 5 个 Pooler + 5 个独立 `policy/v1` PDB + 网关/worker Deployment、Service、HPA，共 19 个资源）在真实 CNPG v1.31 admission webhook 下执行 `kubectl apply --dry-run=server -k deploy/cnpg/` **19/19 全部通过（0 错误 0 警告）**。通过真实运行修复了以下 9 类 CNPG 配置问题（`apiVersion: v1` PDB 错误、选择器不匹配 CNPG 标签、缺 `enableSuperuserAccess` 致密码被清空、`DATABASE_URL` 引用未定义 `DB_PASSWORD`、Pooler 混入 PG GUC、普通 Debian 镜像非 CNPG operand、`shared_preload_libraries` 写错位置、扩展写进 `postgres` 维护库而非业务库、`postInitSQL` 含 `$$` 被 K8s 参数展开折叠为 `$`），并补充了 `deploy/cnpg/README.md` 与 `secrets.example.yaml`。
- **官方 MCP conformance runner 实测**（`benchmarks/mcp-conformance.json`，对运行中的 Compose 服务运行官方 `@modelcontextprotocol/conformance` **0.2.0** runner）：
  - 共运行 18 个通用/协议/扩展场景：按结果分类 **`pass` 13 个**、**`fixture_assumption_limited_only`（仅官方参考夹具假设限制，无真实协议缺陷）4 个**、**`not_applicable_info_or_skip`（无状态服务 session 生命周期 N/A）1 个**，**非夹具失败场景数为 0**；检查项汇总 `SUCCESS=106`、`WARNING=0`、`SKIPPED=11`、`INFO=2`（7 条 `FAILURE` 全部为官方 runner 自带夹具假设项，详见下文边界）。
  - 通过实测修复了 3 处协议/元数据细节：`resources/read` 不存在资源的错误 `data.uri`（`-32602`）补齐 SHOULD 字段、`skills/list` 与 `skills/get`/`SKILL.md` frontmatter 不一致（多余 `metadata` 字段）统一一致、`resources/list` 中 `skill://` 条目的 `name`/`description` 与 frontmatter 对齐。播种 active 技能后 `sep-2640-skills-enumeration` **32/32 全 SUCCESS**，`caching` 8/8、`tools-list`、`dns-rebinding-protection` 均全过。
  - 补充直接验证：**12/12 工具 `inputSchema` 通过 JSON Schema Draft 2020-12 元模式校验**；带合法参数的 `Mcp-Name: "  memtrace_recall  "` 首尾空格探针在两个协议版本下均返回 200 非错误结果（证明官方 whitespace 子项失败仅因其以空 `{}` 调用必填参数的 `tools[0]`）。官方剩余 4 个夹具假设场景（`json-schema-2020-12` 找固定 `json_schema_2020_12_tool`、`http-header-validation` 用 `{}` 调 `tools[0]`、`server-stateless` 需要 `test_missing_capability` 等 4 个诊断工具）**未声称全过**，也不在生产工具列表中混入测试工具。
- **SDK 实测**：Python SDK **3/3**、TypeScript SDK **3/3** 对最终 Compose 运行容器通过（含“吞掉首次已完成响应后自动重试且召回不重复”的幂等验证、`before_turn`/`after_turn`、挂载生命周期与 401/400/409 错误映射）。顺带把两个测试里写死上游端口 `18766` 的丢包代理改为从 `MEMTRACE_TEST_URL` 解析主机端口，使测试可对任意端口运行。TS 包通过 `node --check` 与 `tsc --strict`。
- **本地评测冒烟**（`benchmarks/eval-local.json`，对最终 Compose 服务实测）：8 条自然查询 `Recall@5 = 1.0`、`MRR = 1.0`，ContextPack token 预算合规（`true`），Episode 擦除后不可检索（`true`）。非公开学术榜单成绩。
- **Phase 0 本地过滤召回基准已实际运行，且本地向量/BM25/RLS 门禁全部通过**（`benchmarks/phase0-local.json`，完整方法与全量表格见 [`docs/benchmarks-phase0.md`](docs/benchmarks-phase0.md)）：
  - 多空间自适应向量 4 桶 Recall@20 全部 **1.0**、最大 p95 **7.12 ms**；小空间 50 向量 Recall@3 = **1.0** 且非 HNSW 精确计划；
  - 大空间（30,000 向量）在新增**专属部分 HNSW 索引机制**下（`m=32, ef_construction=128, WHERE space_id=...`，部分索引构建耗时 17.95s；生产查询 `relaxed_order` + `ef_search=256`）Recall@20 = **0.9979**、执行 p95 = **12.43 ms**，且确认实际命中部分索引（`used_partial_index=true`）；`vector_recall_gate_local_pass=true`；
  - 自适应 BM25 4 桶 ties 公平 Recall@50 全部 **1.0**、最大 p95 **17.78 ms**，`bm25_recall_gate_local_pass=true`（`pg_textsearch` 在 B-tree 预过滤路径下无需切 Tantivy）；跨租户 RLS 泄露 **0 行**；
  - 诊断边界如实记录：共享 HNSW 在该跨空间共享话题分布下 Recall@20 只有 0.83–0.94（引入专属部分索引后解决）；强制纯全局 WAND 后过滤在 1% 桶 p95 为 122.28 ms（慢于 B-tree 预过滤路径，不采用强制纯 WAND 后过滤）。
- **部署配置静态/语法验证**：`python scripts/validate-deployments.py` 输出 `ALL DEPLOYMENT VALIDATIONS PASSED`（并加入了 PG18 卷路径、CNPG PDB/`policy/v1`/PDB 选择器/`enableSuperuserAccess`/Pooler GUC 白名单/`postInitApplicationSQL`/无 `$$`/`POSTGRES_PASSWORD` 展开顺序/`Dockerfile.cnpg`/Secret 模板等断言）；3 个 Dockerfile `docker build --check` 均 0 告警。

### 6.2 设计期契约与 DDL 验证（历史基线，保留备查）

以下验证在 Rust 实现编写前的设计阶段执行，环境为一次性容器 `postgres:17`（PostgreSQL **17.10**）离线装入预编译 **`pgvector 0.8.7`**、**`pg_textsearch 1.4.0`**（预加载）、`pgcrypto`、`btree_gist`：

- `migrations/0001_initial_draft.sql` 在全新数据库完整执行并 `COMMIT`；`pglast 8.9` 解析 **111 条顶层 SQL 语句**全部通过。
- **37/37 DDL 行为断言通过**：HMAC 票据 RLS（伪造/过期 MAC 失败关闭、跨租户写 `42501`、私有密钥表不可读）、挂载句柄归属 RLS 隔离、槽位触发器反例、双时态×分支/Fork/Overlay/撤回、程序性晋升 `CHECK` 与审批放行、审计防篡改（`55000`）、`memory:erase` 权限与墓碑防复活、staging 原子发布并发只见 `{0,5}`、24 并发 `space_seq` 连续、`SKIP LOCKED` 不相交、真实 BM25 索引 + RLS、分区子 HNSW 有效、小空间精确计划与大空间 HNSW 计划、37 张表 RLS 覆盖。
- **Schema / JCS / 密码学 / 领域规则双语言校验**：4 个 Schema `check_schema`（开启 `FormatChecker()`）通过；JCS 向量 Python 与 Node 双实现 6/6 逐字节一致；`bundle-valid` 17 个文件哈希与真实 Ed25519 验签正例通过、篡改失败（`[true,false,false]`）；68 条记录 Schema + 领域 0 错误（覆盖 14/14 `$defs`）；12/12 MCP 工具与 24/24 输入输出 `$defs` 通过；14/14 Schema 负例与 9/9 `MT-*` 领域边界负例通过；6/6 线格式双时态/分支查询与 PG 语义一致。
- 注意：实现期代码已全部迁移到源码编译的 `pgvector 1.0.0` / `pg_textsearch 1.7.0`（见 6.1），两组版本号对应不同验证阶段。

### 6.3 尚未在外部物理环境验证 / 未实现项（不声称达成）

1. **1 亿向量行 Pareto 规模与数千聚合读 QPS 的生产 SLO**、24h 同步复制 soak、在线迁移 `<5s` 写暂停实测：均为目标硬件上的门禁目标，未在本机达成或冒称达成。
2. **物理 3 AZ 故障切换与多 AZ Kubernetes 生产 apply**：CNPG 生产 3-AZ 清单做了**真实 CNPG v1.31 admission webhook 的 19/19 `dry-run=server`**，operand 镜像做了**单实例真实 bootstrap + doctor 17/17**；但**未**在真实多 AZ 云集群 apply 完整 5 集群×3 副本拓扑，也未做 AZ 断电断网选主演练（因此物理 RPO≈0 / RTO<60s 未实测）。Patroni 配置仅过 `docker compose config` 等静态检查，未实起 3 节点 Patroni 集群做选主测试。
3. **跨地域 DR `region_epoch` 切换演练与生产 PITR 恢复计时**、部分 HNSW 索引在超大生产表上的在线构建窗口/`CONCURRENTLY` 分区挂载与索引容量预算演练：未实测。
4. **真实第三方宿主 OAuth 登录全流程**（Claude Code / Codex / Kimi Code / Cursor 等）：本地已测 JWT RS256 验签、401 PRM challenge、MountProfile URL scope 收窄与双挂载；MemTrace 是 OAuth 2.1 Resource Server，完整授权码 + PKCE 登录需对接外部 Authorization Server / IdP。
5. **第三方渗透测试与自适应记忆投毒红队**、**`cargo-deny check advisories` 联网漏洞库实跑**、**MCP conformance 完整参考夹具套件（`test_*` 等固定工具）全量通过声明**：未执行或未声称通过（官方 runner 的通用协议检查与失败原因分类已实测记录于 `benchmarks/mcp-conformance.json`）。
6. **未实现的外部形态**：gRPC 服务端（架构图保留为远期可选，当前对外为 MCP stdio/Streamable HTTP 与 REST）、S3/MinIO 外部 Blob 网关（当前为本地卷内容寻址 Blob + OCI Registry HTTP 实测）、自建 OAuth Authorization Server 登录页/授权码端点（对接外部 IdP）、生产托管 LLM/Embedding/reranker 的在线吞吐与 LongMemEval/BEAM 公开榜单评测。
7. **线上 PG 扩展 minor 版本漂移防护**：`Dockerfile.postgres` / `Dockerfile.cnpg` 已钉住 `pgvector 1.0.0` / `pg_textsearch 1.7.0` 源码编译并对 `server-dev` 小版本做精确匹配；长期运维升级 PG 小版本时需同步重建镜像。

## 7. 路线图与当前代码对应关系

原估算按 5–6 名资深工程师全职排期；当前仓库已由本轮开发把 Phase 0/1 的软件主体与 Phase 2 的核心机制提前落成代码，剩余工作主要是外部物理环境验收与生产参数标定：

| 阶段 | 原估算周期 | 交付重点 | 当前代码状态与剩余硬门禁 |
|---|---|---|---|
| **Phase 0** | 4–6 周 | 规格收敛、`proptest` 参考模型、定制 PG 源码编译扩展镜像（PG17/18）、`rmcp` 双时代、过滤向量/BM25 基准 | **代码与本地基准门禁已完成**（130k 向量下自适应多空间、大空间专属部分索引与小空间路径的本地 Recall/p95 门禁全过）。官方 conformance runner 通用场景已实测（夹具场景按边界记录）。剩余外部项：24h 同步复制杀主 soak、物理 3 AZ RPO/RTO、真实宿主 OAuth 联调 |
| **Phase 1** | 10–12 周 | 单节点全功能 Beta：三类记忆、双时态/分支、分级冲突、混合检索与 ContextPack、12 个 MCP 工具、四种迁移挂载闭环 | **核心代码与真库测试已全部落地并本地通过**；剩余为真实宿主 OAuth 端到端联调、生产 embedding/LLM 接入质量评测与 soak |
| **Phase 2** | 12–14 周 | 分布式 3AZ RC：CNPG/Patroni、`write_epoch` 围栏、`causal_token`、在线迁移、OCI、跨区域 DR 与 `region_epoch`、技能演化闭环、Mem0/Graphiti 适配器 | **路由/围栏/因果令牌/迁移围栏/OCI/技能生命周期/适配器代码与测试已完成**，CNPG 清单已通过真实 webhook dry-run（19/19）且 operand 完成单实例 bootstrap 实测，Patroni 清单过静态检查；剩余为真实多 AZ 集群故障演练、迁移 `<5s` 暂停标定与跨地域 DR 演练 |
| **Phase 3** | 6–8 周 | 1 亿规模调优与 GA 1.0：SLO 达标、渗透/投毒红队、多语言 SDK 与宿主 Hooks、公开评测 | Python/TS SDK 已交付；1 亿规模调优、外部安全红队与公开 LongMemEval/BEAM 评测待外部资源执行 |

## 8. 许可与命名说明

- **自有代码许可证**：Apache-2.0。`Cargo.toml` workspace 声明 `license = "Apache-2.0"`，根目录已放置 **`LICENSE`** 标准 Apache-2.0 全文文件。
- **`deny.toml` 与 `cargo-deny` 实跑**：采用 `cargo-deny` 0.22.3 兼容的 `[licenses] version = 2` 白名单模式（仅放行 `allow` 显式列出的许可证，天然拒绝 GPL/AGPL/SSPL/`BUSL-1.1`/LGPL；`allow` 含 MIT、Apache-2.0、BSD、ISC、Zlib、Unicode、`MPL-2.0`、`BSL-1.0` Boost、`MIT-0`、`CDLA-Permissive-2.0` 等）；`bans` 禁 `paradedb` 依赖并警告多版本/通配符；`sources` 仅放行官方 crates.io 且禁未知 git/私有 registry。`cargo-deny 0.22.3` 已对 `licenses`、`bans`、`sources` 实跑通过（EXIT 0）；`advisories` 在线漏洞库检查未跑（发布 CI 建议单独开启 `cargo-deny check advisories`）。
- **名称**：`MemTrace` 为当前工作代号，正式发布前建议做商标与包注册表（crates.io / npm / PyPI）可用性检索。

## 9. 核心一手参考（完整清单见设计文档第 16 章）

- MCP 规范：[2026-07-28 Changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog)、[Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)、[Security Best Practices](https://modelcontextprotocol.io/specification/2026-07-28/basic/security_best_practices)、[Skills 扩展](https://modelcontextprotocol.io/extensions/skills/overview)、[SEP-3398](https://modelcontextprotocol.io/seps/3398-release-cycle-updates)、[rmcp](https://github.com/modelcontextprotocol/rust-sdk)、[GHSA-33f5-2c5q-wgwj](https://api.osv.dev/v1/vulns/GHSA-33f5-2c5q-wgwj)
- 记忆系统：[Graphiti](https://github.com/getzep/graphiti) / [Zep 论文](https://arxiv.org/html/2501.13956v1)、[Mem0](https://github.com/mem0ai/mem0) / [#8221](https://github.com/mem0ai/mem0/issues/8221)、[Hindsight 存储](https://hindsight.ai/oss/developer/storage)、[MemOS GeneralMemCube](https://github.com/MemTensor/MemOS/blob/main/src/memos/mem_cube/general.py)、[EverMemOS](https://github.com/EverMind-AI/EverMemOS)、[OpenViking](https://github.com/volcengine/OpenViking)、[Letta 文件记忆基准](https://www.letta.com/blog/benchmarking-ai-agent-memory/)
- 程序性记忆与评测：[ACE](https://arxiv.org/html/2510.04618v3)、[SkillsBench](https://arxiv.org/abs/2602.12670)、[Memp](https://arxiv.org/abs/2508.06433)、[LEGOMem](https://arxiv.org/abs/2510.04851)、[ReMe](https://arxiv.org/abs/2512.10696)、[Agent Skills 规范](https://agentskills.io/specification)、[LongMemEval](https://arxiv.org/abs/2410.10813)、[MemoryAgentBench](https://arxiv.org/abs/2507.05257)、[BEAM](https://arxiv.org/abs/2510.27246)、[OWASP LLM01:2026](https://genai.owasp.org/llm2026/llm012026-prompt-injection/)
- 存储底座：[pgvector](https://github.com/pgvector/pgvector)、[pg_textsearch](https://github.com/timescale/pg_textsearch)、[CloudNativePG](https://cloudnative-pg.github.io/docs/1.28/)、[SurrealDB 部署模型](https://surrealdb.com/docs/operate/self-hosted/deployment-models)、[YugabyteDB pgvector 限制](https://docs.yugabyte.com/stable/additional-features/pg-extensions/extension-pgvector/)、[HelixDB 本地服务](https://docs.helix-db.com/database/helix-db/start-here/local-development/local-server)、[Qdrant 水平扩展](https://qdrant.tech/documentation/scaling/horizontal-scaling/)
