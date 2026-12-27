# MemTrace

面向 AI Agent 的**记忆与上下文数据库**：包含完整架构设计方案，以及已按方案实现并通过本地实测的 **Rust 引擎与服务**。

MemTrace 让智能体随时间/使用持续积累并演化记忆：原生支持**情景（Episodic）、语义（Semantic）、程序性（Procedural）**三类长期记忆与工作上下文，内置**双时态时序知识图谱**、**记忆固化**与**分级自治冲突消解**、**MCP 原生工具接口**；支持**跨智能体实时挂载与离线迁移**；支持**单节点（Docker Compose / systemd）**与**单地域 3 AZ 高可用分布式**部署形态。

> **当前交付状态（重要）**：本仓库同时交付经确认的架构方案、6 篇 ADR、Draft 2020-12 JSON Schema 契约、DDL 与测试夹具，以及 **Rust workspace 完整实现**（`memtrace-core` / `memtrace-store` / `memtrace-mtrace` / `memtrace-server`，单二进制 `memtrace`）。
> 本地已实测通过（最新 2026-12-27 P0/P1 收口）：主工作区 release/debug 编译、`clippy -D warnings` 0 告警、**111/111** Rust 测试（PG 17.10/18.7 真库集成、双时态/分支/冲突/巩固/技能晋升门控、跨 Agent 四种挂载与 MountProfile URL、`.mtrace`/Parquet/OCI zot 与 MinIO S3 SigV4 共享存储迁移、跨 PG17/PG18 不同库名分片数据面与在线搬迁往返、后台任务租约心跳与围栏、周期自动固化与模型切换分页重嵌、抽取任意主语/别名图谱/候选池水合、大空间部分 HNSW 在线构建配额与孤儿回收）；个人版独立工作区 **42/42**（1 项性能门禁忽略）及 L4 PG↔Personal 金标互拍 **B-1..B-8、C-1/C-2 全过**；Python SDK **7/7**、TypeScript SDK **7/7**（含真实服务丢响应幂等重试恰好 1 条记录）；根 `Dockerfile` 构建与 Compose 起栈、Compose 双实例签名互信跨容器互迁、CNPG v1.31 生产清单 **20/20** server-side dry-run 与 3 实例跨模拟 zone 切换（`delete pod`/`kill -9` 两轮确认写 RPO=0、0 重复、SDK 内部重试全部收敛，非物理多 AZ）、非超级用户 `memtrace_service` doctor **17/17**、Patroni 三节点硬杀主 RTO 22.479s / RPO=0、MinIO WAL PITR RTO 8.295s、`cargo-deny` 两工作区四项检查 EXIT 0 与严格 `tsc`、官方 MCP conformance 通用场景实测。历史阶段报告见 [`docs/implementation-status.md`](docs/implementation-status.md)。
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
        │ 分片本地短事务（write_epoch 围栏、SKIP LOCKED、空间路由状态机）   │ 内容寻址 Blob（本地卷 + OCI）
        ▼                                                    ▼
PostgreSQL HA Shard Groups（唯一规范事务真源）                  迁移对象共享：S3/MinIO 或 PG transfer_blobs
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
- **挂载特定智能体的记忆（MountProfile URL）**：先调用 MCP 工具 `memtrace_mount`（`action="create"`，`space_refs` 指定源空间与 `live_ro`/`snapshot`/`fork`/`overlay` 模式）创建挂载档案，返回的 `endpoint_url` 形如 `http://<host>:8765/mcp/mounts/mprof_<opaque>`，同时直接返回可用的 `mcp_config` JSON 模板；该 URL 绑定源空间/分支、模式与 scope 收窄（`live_ro` 实时跟随源分支演化，`snapshot` 固定于创建时 `commit_id` 水位不随后续写入漂移，`fork` 为 COW 私有分支），也可在普通工具调用里显式传 `mount_id` 或 `mount_profile_id`（服务端校验 `mounts.owner_principal_id` 防跨主体劫持）。跨智能体挂载时先由源空间属主给目标 principal 授予对应 `memory:read` 空间权限。
- **stdio 宿主（Claude Code / Claude Desktop / Codex / Cursor 等本地拉起）**：命令 `memtrace`，参数 `["mcp","--stdio","--proxy","http://127.0.0.1:8765/mcp/mounts/<mprof_id>"]` 并以环境变量 `MEMTRACE_BEARER_TOKEN` 传令牌（或 `--bearer <token>`；无需在宿主侧配置数据库连接），也可 `["mcp","--stdio","--mount","<mprof_id>","--principal","<主体>"]` 配合 `DATABASE_URL` 直连数据库。Windows 宿主挂 Linux 容器内二进制可用 `docker exec -i` 桥接（示例见 `deploy/examples/`）。宿主配置示例：`deploy/examples/claude-code-mcp-http.example.json`、`claude-code-mcp-stdio-proxy.example.json`、`docker-stdio-bridge-mcp.example.json`、`codex-mcp-config.example.toml`。
- **离线/跨实例迁移**：Agent A 通过 MCP `memtrace_transfer`（`action="export"`）或 CLI `memtrace transfer export` 导出带 Ed25519 签名与可选 `age` 加密的 `.mtrace` 包（也可推送 OCI Registry），客户端带 Bearer 下载包后，Agent B 侧用 `memtrace transfer import` 或 MCP `memtrace_transfer` 两阶段（`import_plan` 的 `upload_url` 用本地 `file://` 路径 → `import` 带 `import_plan_id`+`plan_hash`）在 pinned 公钥验证后原子导入（按 `fingerprint_sha256` 命中 `reuse_vectors` 向量复用或重嵌）。`upload_url` 支持 `file://`、本实例 `/v1/exports/...`（自动走共享对象存储内部解析，无需跨 Pod 磁盘共享）与带可选 `upload_bearer_token` 的 HTTP(S) URL（默认仅 https 或 loopback http，私网 http 需 `MEMTRACE_TRANSFER_ALLOW_PRIVATE_HTTP`/`ALLOWED_HTTP_HOSTS` 且 DNS 全为私网/环回地址，云元数据硬阻断）。多副本迁移暂存包/计划/导出默认共享在 PG `transfer_blobs`（本地盘仅缓存、计划有内存字节/条目/TTL 上限与默认 1800s 计划有效期），配 `MEMTRACE_S3_*` 即切换 S3/MinIO（SigV4）。跨两台默认 Compose 实例互信互迁可用 `python scripts/setup_compose_transfer_trust.py pair` 生成签名、pin 公钥与私网 HTTP 授权的 `compose.override.yml`（脚本默认严格拒绝未签名导入）。注意：跨信任实例导入的程序性技能默认落为 `candidate` 候选、不自动进入 active 召回，须目标侧重新审批激活（安全设计）。

### 4.3 Python / TypeScript SDK

- Python：`sdk/python/`（`pip install -e sdk/python`），`from memtrace_sdk import MemTraceClient`。测试：先启动本地 `memtrace serve`，再运行 `python -m unittest discover -s sdk/python/tests -v`（测试读取环境变量 `MEMTRACE_TEST_URL`（默认 `http://127.0.0.1:18766`）与 `MEMTRACE_TEST_TOKEN`（默认 `sdk-owner-token-abcdef1234567890`），客户端用法 `MemTraceClient(base_url, api_key=...)`）。
- TypeScript（Node ≥ 20，零第三方运行时依赖，原生 `fetch`）：`sdk/typescript/memtrace.mjs`（包名 `@memtrace/sdk`，ESM 类型声明 `memtrace.d.mts` 与 `memtrace.d.ts`——`.mjs` 在 NodeNext 解析下匹配 `.d.mts`，已用 `tsc 5.9.3 --noEmit --strict` 实测通过）。测试：同样先启动本地 `memtrace serve`，再运行 `node --test sdk/typescript/test/memtrace.test.mjs`（读取相同的 `MEMTRACE_TEST_URL` / `MEMTRACE_TEST_TOKEN` 环境变量，用法 `new MemTraceClient({ baseUrl, apiKey })`）。

### 4.4 接入真实 Embedding 与 LLM（本地或 OpenAI 兼容服务）

MemTrace 默认零外部依赖使用离线哈希向量 `LocalFeatureHashEmbedder` 与启发式抽取器 `OfflineHeuristicExtractor`（机制可复现，非语义效果上限）。接入真实模型走 `OpenAiEmbeddingProvider` 与 `OpenAiCompatibleExtractor`（均通过 OpenAI 兼容 HTTP `/v1` 接口）：

| TOML 配置键 | 对应环境变量 | 说明 |
|---|---|---|
| `embedding_base_url` | `MEMTRACE_EMBEDDING_BASE_URL`（未设置时回退 `OPENAI_BASE_URL`） | OpenAI 兼容向量服务根路径（含 `/v1`），例如本地 `http://127.0.0.1:18771/v1` |
| `embedding_model` | `MEMTRACE_EMBEDDING_MODEL` | 模型名，如 `bge-m3`、`bge-large-zh-v1.5`、`multilingual-e5-large`（须输出 **1024 维**以匹配 `embeddings_mp_default vector(1024)`） |
| `embedding_profile_id` | `MEMTRACE_EMBEDDING_PROFILE_ID` | 可选；不填时按模型名派生（如 `emb-bge-m3`），避免不同模型向量在同一 `model_profile_id` 下串扰 |
| `embedding_api_key` | `MEMTRACE_EMBEDDING_API_KEY`（回退 `OPENAI_API_KEY`） | 外部服务 Bearer Key；本地服务可留空 |
| `llm_base_url` | `MEMTRACE_LLM_BASE_URL` | OpenAI 兼容对话服务根路径（含 `/v1`），如本地 llama.cpp `http://127.0.0.1:18772/v1` |
| `llm_model` | `MEMTRACE_LLM_MODEL` | 抽取模型名（仅设 `llm_base_url` 不设模型时默认 `local-model`） |
| `llm_api_key` | `MEMTRACE_LLM_API_KEY`（回退 `OPENAI_API_KEY`） | 外部 LLM Key；本地服务可留空 |
| `data_residency_local_only` | `MEMTRACE_DATA_RESIDENCY_LOCAL_ONLY` | 默认 `true` 时**仅放行解析后 host 为回环地址**（`127.0.0.1`/`localhost`/`::1`）的 Embedding 与 LLM 端点（URL 按 `Url` host 解析而非子串匹配，防止查询串伪装回环），非回环外部服务回退本地离线实现；设为 `false` 才允许访问外部 API |

Provider 与抽取工程细节：
- `OpenAiEmbeddingProvider` 自带连接超时 10s、总超时 60s，按响应 `data[].index` 排序对齐输入顺序、校验返回条数与维度并做 L2 归一化检查（非有限/零向量拒绝）。
- `OpenAiCompatibleExtractor` 带 10s 连接超时 / 180s 总超时、`temperature=0`、`response_format={"type":"json_object"}`，支持剥离 Markdown 代码围栏或正文包裹提取 JSON；提示词引导中文/英文原子事实、规范 snake_case `predicate_id`、逐字 `quote`、`modality`/`polarity` 与可选时间区间，并明确排除密钥口令类敏感信息。
- `extract_episode_now`（`facts.rs`）在事务外先调 LLM 再落库（缓存加密存储）：对 LLM 返回的 `predicate_id` 做常见中文别名映射与 snake_case 规范化/长度校验，**保留提案自身的 `modality`（planned/actual 等）与 `polarity`（positive/negative）**、可选 `valid_from`/`valid_to`，并对每条提案独立容错（单条无效提案只跳过计数并告警，不再整集回滚进死信；可处理的有效事实全部提交并标记任务 `succeeded`）。
- `remember` 使用 `sync: "extracted"` 触发事务外同步抽取；`extracted_wait_ms`（默认 1500ms，TOML `extracted_wait_ms` 或环境变量 `MEMTRACE_EXTRACTED_WAIT_MS`）是同步等待上限——本地小参数 LLM 推理较慢时应调大到如 `120000`–`240000`（120–240s），避免超时中断后落入异步任务。后台批处理任务的 `job_lease_seconds`（默认 180s，TOML/env `MEMTRACE_JOB_LEASE_SECONDS`）会在每个 job 即将执行前按 `lease_owner` 逐条刷新，避免慢 LLM job 在批次内排队过期被其他 worker 重复领取。

附带的本地 Embedding 服务脚本 `scripts/local_embedding_server.py` 用 `onnxruntime` CPU 跑 `BAAI/bge-m3` ONNX（支持官方单文件 `model_int8.onnx` 量化模型，568MB、CPU 推理快），做官方配置的 **CLS pooling + L2 归一化**，暴露 OpenAI 兼容 `/v1/embeddings`：

```bash
python -m pip install "onnxruntime>=1.20" "tokenizers>=0.20,<1.0" numpy
python scripts/local_embedding_server.py --model-dir ~/.cache/memtrace-models/bge-m3-int8 --port 18771
# MemTrace 本地接入（数据不出本机，保持 data_residency_local_only=true）：
export MEMTRACE_EMBEDDING_BASE_URL=http://127.0.0.1:18771/v1
export MEMTRACE_EMBEDDING_MODEL=bge-m3
export MEMTRACE_LLM_BASE_URL=http://127.0.0.1:18772/v1   # 可选：本地 OpenAI 兼容 LLM（如 llama.cpp llama-server）
```

### 4.5 其他部署形态

- **个人记忆形态（`memtrace-personal`，独立于 Server 主工作区）**：`crates/memtrace-personal/`（本地 SQLite 存储、`age` 加密备份/恢复、`.mtrace` 签名导出导入、stdio/Streamable HTTP MCP 与本地 HTTP 管理面、内嵌控制台）与 `desktop/`（桌面客户端壳）。面向个人电脑轻量单用户运行、无需 PostgreSQL 或集群；与 PG Server 通过 `.mtrace` L4 金标互拍（B-1..B-8、C-1/C-2 全过，复跑 `python scripts/test-personal-interop.py`），可在个人使用与企业/团队空间间迁移记忆。个人版详细手册与打包脚本见 `docs/` 下个人版文档与 `scripts/personal-*`。
- **systemd 裸机**：`deploy/systemd/memtrace.service`（网关）+ `memtrace-worker.service`（巩固/异步任务 worker）+ `config.toml.example` / `memtrace.env.example`。
- **PgBouncer**：`deploy/pgbouncer/pgbouncer.ini`（`pool_mode = session`——因为引擎在会话内执行 `SET ROLE memtrace_app` 与事务级 HMAC 票据 GUC，不能用 transaction pooling 跨事务复用会话状态）。
- **CloudNativePG（Kubernetes）**：`deploy/cnpg/`（含 `README.md`、`secrets.example.yaml`、4+1 个 3 实例 `Cluster`、显式 7 个 PDB（Cluster `enablePDB: false` 避免默认 PDB 重叠）、3 个 Pooler、`bootstrap-job.yaml` 迁移/角色密码与 `shard_groups`/`shard_map` 种子引导、带 `wait-for-migrations` initContainer 与非超级用户 `memtrace-service-db` 的网关/worker/HPA）与 CNPG 专用 operand 镜像 `deploy/docker/Dockerfile.cnpg`（见 `deploy/cnpg/README.md`）。跨分片数据面已接入 Engine（`run_space_tx` 路由、远端自动迁移与 HMAC 密钥同步、多库 jobs 消费），跨分片在线搬迁内置 `Engine::rebalance_space` 及 REST `POST /v1/spaces/{space_id}/rebalance`、CLI `memtrace space rebalance`（详见 `docs/runbooks/shard-rebalance.md`）。
- **Patroni（裸机/VM 或 Compose）**：`deploy/patroni/`（`Dockerfile.patroni` 预构建 Patroni 4.1.6 镜像、`patroni.yml`、`docker-compose.patroni.yml`、`haproxy.cfg`、`post_bootstrap.sh`、`README.md`）；三节点同步复制经 HAProxy 杀主切换已本机实测通过（见 §6.1 与 `scripts/patroni_ha_test.py`）。
- **运维手册**：`docs/runbooks/`（备份恢复 PITR、故障切换与 `write_epoch` 围栏、擦除与审计事件响应、分片再均衡迁移）。

## 5. 仓库文件导航

### Rust 实现与测试

- `Cargo.toml` / `Cargo.lock` / `deny.toml`：5 个 crate 的主 workspace（`core`/`bundle`/`store`/`mtrace`/`server`；另有独立 workspace `crates/memtrace-personal`）（`rust-version = "1.88"`、`license = "Apache-2.0"`），`rmcp` 精确钉版 `=3.17.0`，内部 path 依赖均显式声明 `version = "0.1.0"`（零 `version="*"` 通配告警）；`parquet` 升至 `57.3.3`（连带 `thrift 0.23.0`，修复 `RUSTSEC-2026-0595` 与 `RUSTSEC-2026-0435`）；根目录 `LICENSE` 为 Apache-2.0 全文；`deny.toml` 为 `cargo-deny` 0.22.3 兼容的 `version=2` 许可证白名单（`allow` 显式列出实际用到的宽松许可证，未列出的 GPL/AGPL/SSPL/`BUSL-1.1`/LGPL 一律拒绝），`[advisories]` 启用 `version=2`（无已废弃 `vulnerability` 键）、`unmaintained = "workspace"`、`unsound = "all"`，仅保留两条有据可查的 `ignore`（见文件内逐条注释：`RUSTSEC-2026-0543` 上游无修复版本；`RUSTSEC-2026-0620` 仅影响 nightly rustc + `avx512ifma/avx512vl` 后端，本项目 stable rustc 默认 `simd/serial` 不触发，CI `security-audit` 有显式前置断言）。
- `crates/memtrace-core`：纯领域类型、双时态区间代数、分级冲突策略、封闭条件 AST 与工作流校验、JCS/SHA-256/Ed25519、JSON Schema 契约与错误码；测试 `tests/{conformance,properties,unit_rules}.rs`（含 `proptest`）。
- `crates/memtrace-store`：PG 连接池与迁移（`pool.rs`，角色创建用集群级 `pg_advisory_xact_lock` 防并发竞态）、HMAC 票据（`authz.rs`）、空间与 ACL（`spaces.rs`）、不可变断言与双时态（`facts.rs`/`fact_view.rs`）、分支 Fork/Overlay/合并/rebase/revert（`branch.rs`）、统一事务 `commit_batch`（`engine.rs`）、冲突消解、擦除与后台任务执行（`ops.rs`：含 `build_space_hnsw_partial` 在线部分索引构建与配额熔断、孤儿索引回收 `cleanup_orphan_partial_hnsw_indexes`）、技能生命周期与工具绑定（`proc.rs`）、混合检索与 ContextPack（`recall.rs`：≤4096 向量小空间精确预过滤；大空间 `relaxed_order` + 可配 `hnsw_ef_search`（默认 256）+ 按 `max_partial_hnsw_indexes != 0` 幂等投递后台 `build_space_hnsw_partial` 专属部分 HNSW 索引任务）、`mount.rs`、`sharding.rs`、`llm.rs`、`embed.rs`、`commits.rs`、`consolidate_sched.rs`（周期自动固化与分页重嵌）、`rebalance.rs`（跨分片在线搬迁）。
- `crates/memtrace-mtrace`：`.mtrace` 签名/JCS/Schema/领域验证、`age` 加密、staging 原子导入与增量幂等、向量复用/重嵌、OCI layout 与 Registry HTTP、Parquet、Mem0/Graphiti 适配器、`s3_store.rs`（SigV4 S3/MinIO 与 PG `transfer_blobs` 共享迁移存储）。
- `crates/memtrace-server`：`memtrace` 二进制 CLI、`http.rs`（MCP Streamable HTTP + REST + PRM + metrics + 后台 worker 定期孤儿索引回收）、`mcp_handler.rs`（12 工具 + Resources/Prompts/SEP-2640 Skills + 双挂载）、`authn.rs`（本地令牌/API Key/HMAC 票据/JWT RS256）、`stdio.rs`（stdio 服务与 `--proxy`）、`doctor.rs`（17 项自检）、`bench.rs`；集成测试在 `crates/memtrace-server/tests/`（12 个测试文件 58 项，含 `pg_large_space_hnsw.rs` 4 项、`pg_llm_and_channels.rs` 5 项、`pg_p0_regressions.rs` 6 项、`pg_memory_evolution.rs` 5 项、`pg_transfer_shared.rs` 5 项等）；主工作区当前全量 **111 项**（27 单测 + 84 集成）全过，个人版独立工作区 **42 项**通过（1 项性能门禁忽略）。
- `migrations/0001_initial_draft.sql`、`migrations/0002_runtime_extensions.sql`、`migrations/0003_security_and_branch_episodes.sql`（安全 RLS 补丁、`branch_episodes` 与分支可见 Episode 函数）。

### 部署与运维

- `Dockerfile`（多阶段 Rust 构建、BuildKit 缓存挂载、非 root 运行，支持可选 `DEBIAN_MIRROR` / `RUST_CRATES_SPARSE_MIRROR` 参数）、`.dockerignore`（保留 PG 构建必需的 `deploy/docker/vendor/*.tar.gz`）、`docker-compose.yml`（PG 不暴露宿主机端口、PG18 卷挂载 `/var/lib/postgresql`、透传可选构建镜像源参数）。
- `deploy/docker/Dockerfile.postgres`（源码编译 `pgvector` + `pg_textsearch` 的 PG 镜像）、`Dockerfile.cnpg`（基于 CNPG operand 基底、同镜像头文件原位编译扩展）、`Dockerfile.rust-dev` 与 `scripts/fetch-vendor.sh`。
- `deploy/systemd/`、`deploy/cnpg/`、`deploy/patroni/`、`deploy/pgbouncer/`、`docs/runbooks/`。

### SDK、脚本与实测报告

- `sdk/python/`（`memtrace-sdk`）、`sdk/typescript/`（`@memtrace/sdk`）。
- `scripts/`：`verify-all.sh`（一键构建/clippy/测试/CLI 自动建库 migrate/doctor/keygen 冒烟，支持 `SKIP_DEPLOY_VALIDATE=1` 在构建容器内运行）、`smoke_cli_e2e.py`、`chaos_ledger_test.py`、`eval_harness.py`、`validate-deployments.py`、`patroni_ha_test.py`（Patroni 三节点杀主切换实测）、`pitr_s3_test.py`（MinIO S3 WAL 归档 + `barman-cloud` PITR 实测）、`local_embedding_server.py`（本地 `bge-m3` ONNX CPU OpenAI 兼容嵌入服务，CLS pooling + L2 归一化、HTTP/1.1 长连接高 backlog）、`retrieval_quality_bench.py`（中文长期记忆检索/时序冲突/程序晋升门控/LLM 抽取与下游 QA 消融）、`longmemeval_bench.py`（公开 LongMemEval 数据集适配、分层子集会话级检索消融与本地模型 QA）、`real_embed_hnsw_bench.py`（真实 bge-m3 向量分布上的共享/部分 HNSW Recall@20 门禁与参数 Pareto 校准）、`keycloak_oauth_e2e.py`（OAuth 2.1 授权码 + S256 PKCE + RS256 JWT + PRM 与跨用户挂载 E2E）、`dual_agent_host_e2e.py`（双智能体挂载/时序演化/权限门控/跨实例 `.mtrace` 迁移 E2E）、`local_llm_dual_agent_host.py`（本地真实 Qwen 双 Agent MCP 工具调用循环 × 5 条件对照）、`local_llm_host_supplement.py`（宿主引导词消融、裁剪工具 schema 对照与 `/tokenize` 上下文缩放曲线）、`claude_host_batch_c.py`（Claude Code 隔离真实模型实战脚本，支持 `--preflight-only`）、`test-personal-interop.py`（PG↔Personal L4 金标互拍编排）、`setup_compose_transfer_trust.py`（Compose 双实例签名互信配置生成）、`cnpg_kind_failover_test.py`（隔离 Kind CNPG 跨 zone 故障切换门禁，自动清理自建集群）。
- `spec/benchmarks/zh_memory_bench.json`：自构合成中文长期记忆标注集（虚构无隐私，明确非公开学术榜单；覆盖释义情景检索、精确词情景检索、跨时 `as_of` 知识更新、多值共存、权威源保持、程序性规则候选→审批晋升→active 召回门控与不可信来源隔离、LLM 抽取事实问答）。
- `.github/workflows/`：`ci.yml`（`rust-checks`：PG17/PG18 源码扩展镜像构建 + Rust build/clippy/全量测试/CLI E2E + SDK Python/TS 测试 + `tsc --strict` + 部署校验；`security-audit`：`cargo-deny check advisories licenses bans sources` + `RUSTSEC-2026-0620` 稳定版/非 AVX-512 前置断言）、`ha-pitr.yml`（手动 `workflow_dispatch` 与每周定时触发 Patroni HA 与 MinIO S3 PITR 重型演练）。**说明**：CI YAML 与全部内嵌 bash 已通过本地 PyYAML 解析与 `bash -n` 校验、关键命令已在本机等价环境实跑；推送到 GitHub 远端（https://github.com/onwardever/MemTrace）后的云端 runner 实际运行状态以 GitHub Actions 运行记录为准（不在本地预先冒称云端已通过）。
- `benchmarks/`（真实运行产出的原始 JSON）：`phase0-local.json`、`chaos-local.json`、`cli-e2e.json`、`eval-local.json`、`compose-local.json`、`cnpg-local.json`、`mcp-conformance.json`、`patroni-ha-local.json`、`pitr-s3-local.json`、`cnpg-kind-az-failover.json`（CNPG 跨 zone 故障切换与 20/20 dry-run），Batch B 报告（`zh-*`、`longmemeval-local.json`、`hnsw-real-embeddings.json`、`batch-b-run-summary.json`），以及 Batch C 报告：`oauth-keycloak-local.json`、`host-dual-agent-local.json`、`local-llm-dual-agent-host.json`、`local-llm-host-supplement.json`、`claude-host-batch-c.json`（如实记录本机 Claude 未登录预检结果）。
- 实现与验证状态文档：[`docs/implementation-status.md`](docs/implementation-status.md)、[`docs/benchmarks-phase0.md`](docs/benchmarks-phase0.md)、[`docs/benchmarks-batch-b.md`](docs/benchmarks-batch-b.md)（真实 bge-m3 + 本地 Qwen2.5-3B 抽取/QA 消融与真实向量 HNSW 校准）、[`docs/host-mount-batch-c.md`](docs/host-mount-batch-c.md)（Batch C 真实宿主/双智能体挂载迁移实战、OAuth Keycloak 联调与 6 项 `.rs` 缺陷修复）。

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
| [`spec/jsonschema/mcp-tools.schema.json`](spec/jsonschema/mcp-tools.schema.json) | `.../mcp/v1/mcp-tools.schema.json`：`x-memtrace-tools` 映射 **12 个 `memtrace_*` 工具**到 24 组输入/输出 `$defs`（均 `additionalProperties:false`；非 dry-run 导入强制 `import_plan_id` + `plan_hash`；实现期增补 `mount_id`/`mount_profile_id`/`branch_id`/`causal_token` 可选参数；`recallInput` 另支持可选 `channels`（`bm25`/`dense`/`time`/`graph`，至少 1 项）做通道选择/消融，`explain: true` 时结果返回 `channel_ranks` 实际命中通道排名） |

### 测试夹具与规则说明

- **[`spec/examples/README.md`](spec/examples/README.md)** — 夹具索引、验证统计、JCS/哈希/签名精确公式、Schema 与领域分层原则、14 种记录映射与 `LEAD` 折叠公式、全部 `MT-*` 领域规则编号、分支可见性求解伪代码与最小 Python 复跑片段。
- [`spec/examples/canonical-vectors.json`](spec/examples/canonical-vectors.json) — 6 组 RFC 8785 JCS 规范化与 SHA-256 测试向量（覆盖 UTF-16 代理项排序与数字样式键陷阱）。
- [`spec/examples/bundle-valid/mtrace-manifest.json`](spec/examples/bundle-valid/mtrace-manifest.json)（目录 `spec/examples/bundle-valid/`）— 真实迷你 `.mtrace` 包：14 个记录 JSONL（68 条记录）、3 个内容寻址 Blob、`checksums.sha256` 与真实 **Ed25519 分离签名**。
- [`spec/examples/mcp-tools-valid.json`](spec/examples/mcp-tools-valid.json) — 12 个 MCP 工具输入/输出正例。
- [`spec/examples/schema-invalid-cases.json`](spec/examples/schema-invalid-cases.json) — 14 个 Schema 负例（`base` + RFC 6902 `patch`）。
- [`spec/examples/domain-scenarios.json`](spec/examples/domain-scenarios.json) — 9 个“Schema 通过但领域规则拒绝”边界负例（精确到 `MT-*` 错误码）与全部正向领域场景（双时态/分支真值、冲突矩阵、身份渲染、增量映射、向量复用/重嵌、合并、清洗、信任门等）。

## 6. 已执行验证与未验证边界

> 详细逐项证据、文件映射和复现命令见 [`docs/implementation-status.md`](docs/implementation-status.md)。

### 6.1 Rust 实现期已真实执行并通过的验证（2026-12-24 至 2026-12-25）

- **构建与工具实跑**：Linux Rust 容器内 `cargo build --release --workspace` 通过；`cargo clippy --workspace --all-targets -- -D warnings` 0 告警通过；3 个 Dockerfile（根 `Dockerfile`、`Dockerfile.postgres`、`Dockerfile.cnpg`）`docker build --check` 均 0 告警通过。`cargo-deny 0.22.3` 实跑完整 **`cargo-deny check advisories licenses bans sources`（EXIT 0）**：`advisories ok: 0 errors, 0 warnings`、`licenses ok: 0 errors, 0 warnings`、`sources ok: 0 errors, 0 warnings`、`bans ok: 0 errors, 0 wildcard warnings`（35 条均为传递依赖 `multiple-versions` 提示，`wildcard = 0`，`version="*"` 内部依赖已全部改为显式 `version = "0.1.0"`，未使用的许可证条目已清理使 `license-not-encountered` 告警归零）。安全修复明细：首次联网审计检出 `RUSTSEC-2026-0435`（`thrift 0.17` 无界分配 DoS）与 `RUSTSEC-2026-0595`（`parquet 56` 加密 Bloom filter 明文写），已将 `parquet` 升级到 **`57.3.3`**（连带 `thrift 0.23.0`）并复测 Parquet 导入导出测试全过；其余两条 advisory 仅在文档化的非触发前提或上游无修复条件下 `ignore`（`RUSTSEC-2026-0620` 仅影响 nightly `avx512ifma/avx512vl` 后端，`RUSTSEC-2026-0543` 为上游标注 `No safe upgrade` 的 `chrono` 无人维护提示），CI `security-audit` job 固化全量审计与稳定版/非 AVX-512 前置断言。TypeScript `5.9.3` 严格模式 `tsc --noEmit --strict`（NodeNext/ES2022）对 `memtrace.d.mts`/`memtrace.d.ts` 类型检查通过（期间发现并修复了 `.mjs` 需要 `.d.mts` 声明文件的解析问题）。
- **Rust 测试 58/58 通过（0 failed）**（Batch B 时为 50/50，Batch C 新增 8 项单测/集成测试后升至 58/58）：重跑 `cargo test --workspace --no-fail-fast -- --test-threads=4`、`cargo clippy --workspace --all-targets -- -D warnings`（0 告警）与 `cargo build --release --workspace`（四项 RC 均为 0），于 `memtrace/pg:17`（PG **17.10**）与 `memtrace/pg:18`（PG **18.7**）真实容器上执行（两镜像均**源码编译 `pgvector 1.0.0` + `pg_textsearch 1.7.0`**）：
  - core 18 项（JCS、Ed25519、Schema/领域正负例、双时态/冲突/显式时间锚点门控、6 组 `proptest` 参考模型属性测试）；
  - store 单元测试 2 项 + server 38 项（2 项 lib 单测 + 36 项真库集成：含 PG17/18 迁移与 `doctor`、双时态 `as_of` 回溯、Fork/Overlay/三方合并/rebase/revert 与分支隔离、不可信规则隔离与晋升审批、跨 Agent 四种挂载与 `mount_id`/MountProfile URL 门控、`.mtrace` 签名/`age`/Parquet/OCI `zot` push/pull/`reuse_vectors` 向量复用与审批后规则跨实例导入、并发原子可见 `{0,N}`、24 并发幂等、`SKIP LOCKED` 幂等、分片路由 `write_epoch`/因果令牌围栏、`rmcp` 双协议版本往返、SEP-2640 Skills、JWT RS256/PRM、原生 stdio 与 `--proxy`、跨租户 `42501`、在线部分 HNSW 护栏、`channels` 消融与 `channel_ranks`、批内租约逐条刷新，以及 **Batch C 新增测试**：MCP wire `content` 正文/横幅双通道断言、JWKS `kid` 轮换强刷与缓存命中、snapshot MountProfile URL 水位固定、UTF-8 字符截断防 panic、`memtrace_context`/`recall` 文本包含完整正文、OpenAI profile/revision 满足 manifest Schema、审批 `activation` 规范化与记录 Schema+签名+导入验证）。
  - **Batch B 抓出并修复的真实缺陷**（详见 `docs/implementation-status.md` 与 `docs/benchmarks-batch-b.md`）：跨库角色并发锁 `dbid` 命名空间隔离缺陷；`rule` 漏写 `search_documents`；0 提案 job 不收敛 `succeeded`；抽取提案极性/模态覆盖与谓词清洗；批处理 worker 租约过期重领风暴（逐 job 刷新租约、默认 180s）；`Ok(Err)` 静默吞错；贪心重复截断与完整对象打捞；Embedding `index` 乱序/超时/条数维度校验；回环驻留 URL 解析安全。
  - **Batch C 抓出并修复的真实缺陷**（详见 [`docs/host-mount-batch-c.md`](docs/host-mount-batch-c.md)）：`memtrace_context` 的 MCP `content` 只有 UUID 摘要不含记忆正文（模型拿不到记忆）；`summarize_output` UTF-8 字节切片 panic 隐患；`snapshot` MountProfile URL 未固定 commit 水位导致看到后续写入；JWKS 缓存遇密钥轮换 `kid` 最长 300s 拒绝新 token 且拉取无超时；OpenAI Embedding `model_profile_id`（连字符）与 `model_revision_digest`（过短）导致导出的 `.mtrace` 无法通过导入 manifest Schema（现规范化为 snake_case 与稳定摘要，跨实例实测 `reuse_vectors` 零重嵌）；审批晋升规则的 `activation` 字段命名（`approved_*` 缺 `policy_version`）不符合 `activationRecord` 导出 Schema（现写库与导出双层规范化为 `activated_*`/`policy_version`）。
- **大空间部分 HNSW 生产护栏落地**（`crates/memtrace-store/src/ops.rs`）：worker 不再对分区父表直接 `CREATE INDEX` 阻塞写，而是采用**父空壳 `ON ONLY` + 逐分区 `CREATE INDEX CONCURRENTLY` + `ALTER INDEX ... ATTACH PARTITION`** 在线构建；带索引级 `pg_try_advisory_lock` 防并发重复建索引与短临界区配额锁；配额上限 `max_partial_hnsw_indexes`（默认 **256**，env `MEMTRACE_MAX_PARTIAL_HNSW_INDEXES`，0 禁建且召回不投递）超额时返回 `skipped: "quota_exceeded"` 成功状态让检索回退共享索引；后台 worker 每约 60s 调用 `cleanup_orphan_partial_hnsw_indexes()` 自动回收孤儿索引（含未挂载残留子索引）。详见 `deploy/cnpg/README.md` §5。
- **Patroni 三节点同步 HA 杀主切换实测通过**（`scripts/patroni_ha_test.py`，原始报告 [`benchmarks/patroni-ha-local.json`](benchmarks/patroni-ha-local.json)，`overall_ok=true`）：新构建 `Dockerfile.patroni`（Patroni 4.1.6 + `memtrace/pg:18`）起 3 Patroni + 3 etcd + HAProxy，冷启动至 1 主 2 流复制且 HAProxy RW/RO 就绪 124.217s；对主容器 `docker stop -t 0` 硬杀后，同步备 `patroni-3` 晋升为新主，**经 HAProxy 恢复可提交写 RTO = 22.479s，已确认写 RPO = 0 行丢失**（40 行同步预写全保留，预期 61 行全部落库并在 RO 复核一致，4 个扩展与 `pg_textsearch` 预加载完好）；旧主 `docker start` 经 `pg_rewind` 后 **4.833s** 重加入流复制，三节点全部恢复健康。边界：单 Docker 宿主机容器演练，非物理多 AZ 断电断网（详见 `deploy/patroni/README.md` 与 `docs/runbooks/failover-and-epoch-fencing.md`）。
- **S3（MinIO）WAL 归档 + `barman-cloud` PITR 实测通过**（`scripts/pitr_s3_test.py`，原始报告 [`benchmarks/pitr-s3-local.json`](benchmarks/pitr-s3-local.json)，`overall_ok=true`）：在隔离网络起本地 MinIO 与两台独立 PG 18（`memtrace/pg-cnpg:18`）容器，源库 `memtrace migrate` + `doctor` 17/17 后做基础备份（上传 **6.827s**）、连续 WAL 归档（`failed_count=0`，追平等待 **2.294s**），按目标时间戳 `2026-12-25 07:00:00.333905+00:00` 在独立容器恢复并回放：下载 **0.53s**、启动回放晋升 **7.514s**、**集群 PITR 总 RTO = 8.295s**；恢复库 **T1=2、T2=2、目标点后 T3=0**（源库 T3 仍为 2），已晋升（`pg_is_in_recovery=false`）、`archive_mode=off`（不写回源归档），**恢复后 `memtrace doctor` 17/17 全过（EXIT 0）**。边界：本地 MinIO 小数据集演练，非异地对象存储 SLA 或 TB 级大卷 RTO（实测命令与排错要点见 `docs/runbooks/backup-restore.md`）。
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
- **P0/P1 收口全量回归与 SDK 实测（2026-12-27）**：主工作区 `cargo test --workspace` **111 passed / 0 failed**（27 单测 + 84 集成），`memtrace-personal` 独立工作区 **42 passed / 0 failed**（1 项性能门禁忽略），两工作区 `cargo clippy --all-targets -- -D warnings` 均 0 告警、`cargo-deny check advisories licenses bans sources` 均 EXIT 0；L4 PG↔Personal 金标互拍 **B-1..B-8、C-1/C-2 全过**。Python SDK **7/7**、TypeScript SDK **7/7** 对独立真实服务端通过（丢响应代理丢首包后同幂等键重试恰好 1 条 episode；另覆盖 503/502、`MTX-CAUSAL-LAG`、陈旧 `read_only` 写围栏与不可重试 403 区分）；TS SDK 对 CNPG 非超级用户 HA 端点也通过。新增记忆演化测试 `pg_memory_evolution.rs` 5/5（周期固化 `propose`/`commit` 与水位/同桶去重、模型切换重嵌分页续跑与旧 profile 向量清理、dense 召回、任意 `subject_text` 主语与 experiencer 回退、`entity_aliases` 图匹配 + 2 跳、候选池限量下 BM25/dense 池外命中 hydrate 且保留过滤）。
- **本地评测冒烟**（`benchmarks/eval-local.json`，对最终 Compose 服务实测）：8 条自然查询 `Recall@5 = 1.0`、`MRR = 1.0`，ContextPack token 预算合规（`true`），Episode 擦除后不可检索（`true`）。非公开学术榜单成绩。
- **Phase 0 本地过滤召回基准已实际运行，且本地向量/BM25/RLS 门禁全部通过**（`benchmarks/phase0-local.json`，完整方法与全量表格见 [`docs/benchmarks-phase0.md`](docs/benchmarks-phase0.md)）：
  - 多空间自适应向量 4 桶 Recall@20 全部 **1.0**、最大 p95 **7.12 ms**；小空间 50 向量 Recall@3 = **1.0** 且非 HNSW 精确计划；
  - 大空间（30,000 向量）在新增**专属部分 HNSW 索引机制**下（`m=32, ef_construction=128, WHERE space_id=...`，部分索引构建耗时 17.95s；生产查询 `relaxed_order` + `ef_search=256`）Recall@20 = **0.9979**、执行 p95 = **12.43 ms**，且确认实际命中部分索引（`used_partial_index=true`）；`vector_recall_gate_local_pass=true`；
  - 自适应 BM25 4 桶 ties 公平 Recall@50 全部 **1.0**、最大 p95 **17.78 ms**，`bm25_recall_gate_local_pass=true`（`pg_textsearch` 在 B-tree 预过滤路径下无需切 Tantivy）；跨租户 RLS 泄露 **0 行**；
  - 诊断边界如实记录：共享 HNSW 在该跨空间共享话题分布下 Recall@20 只有 0.83–0.94（引入专属部分索引后解决）；强制纯全局 WAND 后过滤在 1% 桶 p95 为 122.28 ms（慢于 B-tree 预过滤路径，不采用强制纯 WAND 后过滤）。
- **部署与安全静态/语法验证**：`python scripts/validate-deployments.py` 输出 `ALL DEPLOYMENT VALIDATIONS PASSED`（包含 PG18 卷路径、CNPG PDB/`policy/v1`/选择器/`enableSuperuserAccess`/Pooler GUC/`postInitApplicationSQL`/Secret 模板断言、Patroni `pg_hba` 位置与原生 `PATRONI_*` env 名断言及 `haproxy -c` 实测、本轮新增的 `parquet 57.3.3` 与 `Cargo.lock` 一致性、`deny.toml` `ignore` 精确集合、部分 HNSW 在线护栏标记、脚本 `ast.parse` 与 CI YAML 检查）；3 个 Dockerfile `docker build --check` 均 0 告警。本轮 Python SDK **3/3** 与 TypeScript SDK **3/3** 也在新 release 二进制 `migrate` + `serve` 上重跑通过，`tsc 5.9.3 --noEmit --strict` 通过。

### 6.2 设计期契约与 DDL 验证（历史基线，保留备查）

以下验证在 Rust 实现编写前的设计阶段执行，环境为一次性容器 `postgres:17`（PostgreSQL **17.10**）离线装入预编译 **`pgvector 0.8.7`**、**`pg_textsearch 1.4.0`**（预加载）、`pgcrypto`、`btree_gist`：

- `migrations/0001_initial_draft.sql` 在全新数据库完整执行并 `COMMIT`；`pglast 8.9` 解析 **111 条顶层 SQL 语句**全部通过。
- **37/37 DDL 行为断言通过**：HMAC 票据 RLS（伪造/过期 MAC 失败关闭、跨租户写 `42501`、私有密钥表不可读）、挂载句柄归属 RLS 隔离、槽位触发器反例、双时态×分支/Fork/Overlay/撤回、程序性晋升 `CHECK` 与审批放行、审计防篡改（`55000`）、`memory:erase` 权限与墓碑防复活、staging 原子发布并发只见 `{0,5}`、24 并发 `space_seq` 连续、`SKIP LOCKED` 不相交、真实 BM25 索引 + RLS、分区子 HNSW 有效、小空间精确计划与大空间 HNSW 计划、37 张表 RLS 覆盖。
- **Schema / JCS / 密码学 / 领域规则双语言校验**：4 个 Schema `check_schema`（开启 `FormatChecker()`）通过；JCS 向量 Python 与 Node 双实现 6/6 逐字节一致；`bundle-valid` 17 个文件哈希与真实 Ed25519 验签正例通过、篡改失败（`[true,false,false]`）；68 条记录 Schema + 领域 0 错误（覆盖 14/14 `$defs`）；12/12 MCP 工具与 24/24 输入输出 `$defs` 通过；14/14 Schema 负例与 9/9 `MT-*` 领域边界负例通过；6/6 线格式双时态/分支查询与 PG 语义一致。
- 注意：实现期代码已全部迁移到源码编译的 `pgvector 1.0.0` / `pg_textsearch 1.7.0`（见 6.1），两组版本号对应不同验证阶段。

### 6.3 尚未在外部物理环境验证 / 未实现项（不声称达成）

1. **1 亿向量行 Pareto 规模与数千聚合读 QPS 的生产 SLO、24h soak、搬迁 `<5s` 写暂停实测**：跨分片在线搬迁执行器已内置并在 PG17↔PG18 不同库名往返实测通过，`<5s` 写暂停与 1 亿向量 SLO 仍为待目标硬件标定的门禁目标，24h 连续 soak 未执行，均不冒称达成。
2. **物理 3 AZ 故障切换与多 AZ Kubernetes 生产 apply**：CNPG 生产清单（5 Cluster `enablePDB: false` + 显式 7 PDB + 3 Pooler + 网关/worker/HPA + bootstrap Job）已做**真实 CNPG v1.31 admission webhook 的 20/20 `dry-run=server`**（RC=0）；`memtrace-meta` 3 实例已在隔离 Kind 3 节点（zone 标签 `az-a/az-b/az-c` 模拟）完成两轮跨 zone 切换（`delete pod` 新主 Ready 19.388s / 客户端写最大间隔 21.231s；`kill -9` 新主 Ready 43.311s / 客户端写最大间隔 38.934s；两轮确认写 RPO **0 丢失**、**0 重复**、SDK 内部重试全部收敛，恢复 2 路 `quorum:streaming`，报告 `benchmarks/cnpg-kind-az-failover.json`，非超级用户 doctor 17/17）；Patroni 三节点同步集群（3 etcd + HAProxy）已本机 Docker 硬杀主切换（经 HAProxy 写 RTO **22.479 s**、RPO **0 丢失**，报告 `benchmarks/patroni-ha-local.json`）。但上述均在**单台 Docker 宿主机**上完成，**未**在物理多 AZ 云集群 apply 完整 5 集群×3 副本拓扑，也未做跨 AZ 断电断网、云 AZ 失效与网络分区演练（物理多 AZ 下的 RPO≈0 / RTO<60s SLA 仍需在目标云/机房实测）。
3. **跨地域 DR `region_epoch` 切换演练与生产级规模 PITR/索引构建计时**：本地 MinIO 小数据集 PITR（RTO 8.295s）与 ~6k 向量在线部分 HNSW 构建已实测通过；但**跨地域异步 DR 切换与网络分区**未演练，TB 级大卷/百万级以上分区部分索引的生产恢复窗口与 `max_partial_hnsw_indexes` 容量预算需在目标数据规模下标定。
4. **真实第三方 Agent 宿主的“模型推理会话”与客户端内置 OAuth 登录跳转**：外部 IdP 侧完整链路已在独立临时 Keycloak 25 容器上实测通过（OAuth 2.1 授权码 + S256 PKCE 登录换 token、错误 verifier 拒绝、RS256 JWT 在线 JWKS 验证、`iss`/`aud`/scope 下授权门控、RFC 9728 PRM、两个不同 OAuth 用户跨主体 MountProfile 挂载与溯源横幅、stdio `--proxy` 携带 OAuth JWT、撤销即时生效，报告 `benchmarks/oauth-keycloak-local.json`）；本地真实 Qwen2.5-3B 已作为真实 LLM 循环驱动双智能体 MCP 挂载/迁移对照。**仍未做**：Claude Code / Codex 客户端内置 `mcp login` 浏览器跳转与动态客户端注册（DCR）联调；且本机 Claude Code 与 Codex 当前均未登录（`claude auth status` `loggedIn=false`），因此**未执行 Claude/GPT 模型的真实宿主推理会话**（`benchmarks/claude-host-batch-c.json` 如实记录阻塞状态，脚本 `scripts/claude_host_batch_c.py` 就绪待登录后直接运行）。
5. **第三方渗透测试与自适应记忆投毒红队**、**MCP conformance 完整参考夹具套件（`test_*` 等固定工具）全量通过声明**：未执行或未声称通过（官方 runner 的通用协议检查与失败原因分类已实测记录于 `benchmarks/mcp-conformance.json`）。`cargo-deny check advisories licenses bans sources` 已实跑 EXIT 0（见 6.1），GitHub Actions 云端 runner 的实际触发与通过状态以远端 Actions 运行记录为准（不在本地预先冒称云端已通过；CI YAML、内嵌 `bash -n` 与各项本地命令级验证均已通过）。
6. **未实现的外部形态**：gRPC 服务端（架构图保留为远期可选，当前对外为 MCP stdio/Streamable HTTP 与 REST）、运行时 Episode 通用 Blob 的外部 S3 存储网关（运行时 Blob 当前为本地卷内容寻址 + OCI Registry HTTP；`.mtrace` 迁移包/暂存/导入导出 blob 已支持 S3/MinIO SigV4 与 PG `transfer_blobs` 共享后端）、自建 OAuth Authorization Server 登录页/授权码端点（对接外部 IdP）、商业托管 LLM/Embedding/reranker 的付费 API 在线对照（用户选择本地免费模型）、LongMemEval 全量 500 题与官方 GPT-4o judge 榜单分数及 BEAM 基准（LongMemEval 50 条分层子集与确定性 token-F1 已测，见 Batch B）。
7. **线上 PG 扩展 minor 版本漂移防护**：`Dockerfile.postgres` / `Dockerfile.cnpg` 已钉住 `pgvector 1.0.0` / `pg_textsearch 1.7.0` 源码编译并对 `server-dev` 小版本做精确匹配；长期运维升级 PG 小版本时需同步重建镜像。

## 7. 路线图与当前代码对应关系

原估算按 5–6 名资深工程师全职排期；当前仓库已由本轮开发把 Phase 0/1 的软件主体与 Phase 2 的核心机制提前落成代码，剩余工作主要是外部物理环境验收与生产参数标定：

| 阶段 | 原估算周期 | 交付重点 | 当前代码状态与剩余硬门禁 |
|---|---|---|---|
| **Phase 0** | 4–6 周 | 规格收敛、`proptest` 参考模型、定制 PG 源码编译扩展镜像（PG17/18）、`rmcp` 双时代、过滤向量/BM25 基准 | **代码与本地基准门禁已完成**（130k 向量下自适应多空间、大空间专属部分索引与小空间路径的本地 Recall/p95 门禁全过）。官方 conformance runner 通用场景已实测（夹具场景按边界记录）。剩余外部项：24h 同步复制杀主 soak、物理 3 AZ RPO/RTO、真实宿主 OAuth 联调 |
| **Phase 1** | 10–12 周 | 单节点全功能 Beta：三类记忆、双时态/分支、分级冲突、混合检索与 ContextPack、12 个 MCP 工具、四种迁移挂载闭环 | **核心代码与真库测试已全部落地并本地通过**；剩余为真实宿主 OAuth 端到端联调、生产 embedding/LLM 接入质量评测与 soak |
| **Phase 2** | 12–14 周 | 分布式 3AZ RC：CNPG/Patroni、`write_epoch` 围栏、`causal_token`、在线迁移、OCI、跨区域 DR 与 `region_epoch`、技能演化闭环、Mem0/Graphiti 适配器 | **路由/围栏/因果令牌/迁移围栏/OCI/技能生命周期/适配器代码与测试已完成**，CNPG 清单已通过真实 webhook dry-run（19/19）且 operand 完成单实例 bootstrap 实测；Patroni 三节点本机同步 HA 硬杀主切换实测通过（RTO 22.479s / RPO=0）与本地 MinIO S3 PITR 实测通过（RTO 8.295s、doctor 17/17）；剩余为物理多 AZ 集群故障演练、迁移 `<5s` 暂停标定与跨地域 DR 演练 |
| **Phase 3** | 6–8 周 | 1 亿规模调优与 GA 1.0：SLO 达标、渗透/投毒红队、多语言 SDK 与宿主 Hooks、公开评测 | Python/TS SDK 已交付；1 亿规模调优、外部安全红队与公开 LongMemEval/BEAM 评测待外部资源执行 |

## 8. 许可与命名说明

- **自有代码许可证**：Apache-2.0。`Cargo.toml` workspace 声明 `license = "Apache-2.0"`，根目录已放置 **`LICENSE`** 标准 Apache-2.0 全文文件。
- **`deny.toml` 与 `cargo-deny` 实跑**：采用 `cargo-deny` 0.22.3 兼容的 `[licenses] version = 2` 白名单模式（仅放行 `allow` 显式列出的许可证，天然拒绝未列出的 GPL/AGPL/SSPL/`BUSL-1.1`/LGPL；`allow` 为实际用到的 12 项宽松许可证：`MIT`、`Apache-2.0`、`Apache-2.0 WITH LLVM-exception`、`BSD-2-Clause`、`BSD-3-Clause`、`ISC`、`Zlib`、`Unicode-3.0`、`CC0-1.0`、`BSL-1.0`、`MIT-0`、`CDLA-Permissive-2.0`）；`bans` 禁 `paradedb` 依赖并警告多版本/通配符（内部 path 依赖全部显式 `version = "0.1.0"`，通配告警为 0）；`sources` 仅放行官方 crates.io 且禁未知 git/私有 registry；`[advisories]` 启用 `version = 2`、`unmaintained = "workspace"`、`unsound = "all"` 及两条有据可查的窄豁免。`cargo-deny 0.22.3` 已对 **`advisories`、`licenses`、`bans`、`sources` 四项全部实跑通过（EXIT 0）**，CI `security-audit` job 也固化了全量四项审计。
- **名称**：`MemTrace` 为当前工作代号，正式发布前建议做商标与包注册表（crates.io / npm / PyPI）可用性检索。

## 9. 核心一手参考（完整清单见设计文档第 16 章）

- MCP 规范：[2026-07-28 Changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog)、[Tools](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)、[Security Best Practices](https://modelcontextprotocol.io/specification/2026-07-28/basic/security_best_practices)、[Skills 扩展](https://modelcontextprotocol.io/extensions/skills/overview)、[SEP-3398](https://modelcontextprotocol.io/seps/3398-release-cycle-updates)、[rmcp](https://github.com/modelcontextprotocol/rust-sdk)、[GHSA-33f5-2c5q-wgwj](https://api.osv.dev/v1/vulns/GHSA-33f5-2c5q-wgwj)
- 记忆系统：[Graphiti](https://github.com/getzep/graphiti) / [Zep 论文](https://arxiv.org/html/2501.13956v1)、[Mem0](https://github.com/mem0ai/mem0) / [#8221](https://github.com/mem0ai/mem0/issues/8221)、[Hindsight 存储](https://hindsight.ai/oss/developer/storage)、[MemOS GeneralMemCube](https://github.com/MemTensor/MemOS/blob/main/src/memos/mem_cube/general.py)、[EverMemOS](https://github.com/EverMind-AI/EverMemOS)、[OpenViking](https://github.com/volcengine/OpenViking)、[Letta 文件记忆基准](https://www.letta.com/blog/benchmarking-ai-agent-memory/)
- 程序性记忆与评测：[ACE](https://arxiv.org/html/2510.04618v3)、[SkillsBench](https://arxiv.org/abs/2602.12670)、[Memp](https://arxiv.org/abs/2508.06433)、[LEGOMem](https://arxiv.org/abs/2510.04851)、[ReMe](https://arxiv.org/abs/2512.10696)、[Agent Skills 规范](https://agentskills.io/specification)、[LongMemEval](https://arxiv.org/abs/2410.10813)、[MemoryAgentBench](https://arxiv.org/abs/2507.05257)、[BEAM](https://arxiv.org/abs/2510.27246)、[OWASP LLM01:2026](https://genai.owasp.org/llm2026/llm012026-prompt-injection/)
- 存储底座：[pgvector](https://github.com/pgvector/pgvector)、[pg_textsearch](https://github.com/timescale/pg_textsearch)、[CloudNativePG](https://cloudnative-pg.github.io/docs/1.28/)、[SurrealDB 部署模型](https://surrealdb.com/docs/operate/self-hosted/deployment-models)、[YugabyteDB pgvector 限制](https://docs.yugabyte.com/stable/additional-features/pg-extensions/extension-pgvector/)、[HelixDB 本地服务](https://docs.helix-db.com/database/helix-db/start-here/local-development/local-server)、[Qdrant 水平扩展](https://qdrant.tech/documentation/scaling/horizontal-scaling/)
