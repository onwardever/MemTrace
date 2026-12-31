# MemTrace

[![CI](https://github.com/onwardever/MemTrace/actions/workflows/ci.yml/badge.svg)](https://github.com/onwardever/MemTrace/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org/)
[![MCP](https://img.shields.io/badge/MCP-compatible-6E56CF.svg)](https://modelcontextprotocol.io/)

面向 AI 智能体的记忆与上下文数据库：双时态记忆演化、MCP 挂载迁移与高可用存储。

MemTrace 让智能体随时间与使用持续积累并演化记忆。它原生支持**情景（Episodic）、语义（Semantic）、程序性（Procedural）**三类长期记忆与工作上下文，内置**双时态时序知识图谱**、**记忆固化**与**分级自治冲突消解**，并通过原生 **MCP** 工具接口、挂载专属 URL（MountProfile）与带签名的 `.mtrace` 离线包实现**跨智能体实时挂载与离线迁移**。

本项目同时提供两种产品形态：**MemTrace Server**（Rust 引擎 + PostgreSQL/pgvector/pg_textsearch，支持单机 Compose/systemd 与分布式 CNPG/Patroni 部署）和 **MemTrace Personal**（本地 SQLite 单二进制与 Tauri 桌面端，面向个人电脑轻量运行），两者共享纯记忆内核与 `.mtrace` 迁移契约，可以互相挂载或搬迁记忆。

**快速入口**：[安装](#安装) · [使用](#使用) · [产品形态](#产品形态) · [挂载与迁移指南](docs/guides/mount-and-migrate.md) · [文档中心](docs/README.md) · [参与贡献](CONTRIBUTING.md)

## 目录

- [背景](#背景)
- [安全](#安全)
- [安装](#安装)
- [使用](#使用)
- [核心特性](#核心特性)
- [产品形态](#产品形态)
- [架构概览](#架构概览)
- [配置](#配置)
- [部署与运维](#部署与运维)
- [验证状态与边界](#验证状态与边界)
- [路线图](#路线图)
- [仓库结构](#仓库结构)
- [文档导航](#文档导航)
- [API](#api)
- [维护者](#维护者)
- [致谢](#致谢)
- [参与贡献](#参与贡献)
- [许可](#许可)

## 背景

通用向量库只存“文本 + 向量”，缺少记忆演化需要的时间语义、来源追溯、冲突裁决和技能生命周期。本项目以 Apache-2.0 开源，`MemTrace` 当前为工作代号（正式对外发布前建议核查商标及 crates.io / npm / PyPI 包名可用性）。MemTrace 的核心立场是：

- **事务真源统一**：图、双时态版本、分支事件、证据、ACL、向量与 BM25 索引在同一 PostgreSQL 事务提交，复用 PG 的 WAL、同步复制、PITR 与 RLS，不从零自研分布式存储内核（Rust 评估与 8 项核心设计决策见 [`docs/architecture/design-decisions.md`](docs/architecture/design-decisions.md)）。
- **热路径与认知路径分离**：默认写入与检索**零 LLM 依赖**（内置离线哈希向量与启发式抽取即可跑通）；接入 LLM 时只在事务外生成结构化事实提案，由受信 Rust 代码执行参数化写入，绝不执行 LLM 生成的 SQL 或 Shell。
- **记忆属于谁必须清晰**：区分所有者 `owner_principal_id`、记忆所关于的 `subject_ids`、经历者 `experiencer_id` 与当前调用方；默认 `provenance_preserve`（挂载他人记忆时显式标注非当前智能体亲历），避免把 A 的经历误当成 B 的亲身经历。

## 安全

- **行级安全与最小权限**：运行期使用 `NOBYPASSRLS` 角色 `memtrace_app` 配合事务级 HMAC 票据（`app.authz_ticket`）与 7 种细粒度 scope（`memory:read`/`write`/`policy`/`export`/`grant`/`erase`/`admin`）；部署支持非超级用户 `memtrace_service` 运行，`memtrace_app` 无法读取 `api_keys`、`shard_groups` 与私有 `key_store`。
- **密钥脱敏与私有签名密钥**：写入文本在入库前经 `sanitize_text` 与 `redact_secrets` 处理；HMAC 密钥存于撤销了 `PUBLIC` 与 `memtrace_app` 权限的 `memtrace_private.key_store`；支持 `_FILE` 环境变量与 `LoadCredential` 方式挂载密钥，避免明文进入命令行。
- **离线迁移默认拒绝未签名/未受信包**：`allow_unsigned_import` 默认 `false`，B 侧 pin 签名者 `key_id` 公钥指纹；导入分预检（staging 0 业务写入）与原子发布两阶段，`plan_hash` 绑定记录闭包与 staging 摘要。跨信任边界导入的程序性技能一律先落 `candidate` 候选，须目标侧审批后才激活。
- **迁移 URL 与模型端点防护**：云元数据 `169.254.*` / `metadata.google.internal` 硬阻断；私网 HTTP 迁移下载需显式授权且 DNS 解析全部落在私网/回环地址。`data_residency_local_only` 默认 `true`，只允许回环地址的 Embedding/LLM 端点。
- **非 root 容器与最小暴露**：Server 镜像以 uid `10001` 非 root 运行，支持只读根文件系统；默认 Compose 中 PostgreSQL **不向宿主机映射端口**，只开放 `127.0.0.1:8765`。
- **连接池兼容约束**：因引擎使用会话级 `SET ROLE` 与事务 GUC，PgBouncer 必须使用 `pool_mode = session`（见 [`deploy/pgbouncer/pgbouncer.ini`](deploy/pgbouncer/pgbouncer.ini)）。
- **报告安全问题**：请勿在公开 Issue 披露漏洞细节，请使用 GitHub 私有安全报告入口 https://github.com/onwardever/MemTrace/security/advisories/new 。

## 安装

### 依赖要求

按所选安装方式准备依赖（Windows 用户可用 PowerShell 执行 Docker 命令，shell 脚本片段可在 Git Bash / WSL 中运行；若系统没有 `python3` 命令但有 `python`，文档中的 `python3` 命令可替换为 `python`）：

- **Docker Compose 方式（推荐）**：Docker Engine 或 Docker Desktop，以及 Docker Compose v2；构建镜像需要联网拉取基础镜像与 Rust crate（脚本已提供可选镜像加速参数）。首次源码编译 `pgvector` / `pg_textsearch` 与 Rust 服务需要数分钟。
- **源码构建方式**：Rust **≥ 1.88**（`cargo --version` 确认），以及预加载 `pg_textsearch`、带 `vector` / `pgcrypto` / `btree_gist` 扩展的 PostgreSQL 17 或 18。PostgreSQL 镜像可由 `deploy/docker/Dockerfile.postgres` 构建。
- **辅助脚本与测试**：Python ≥ 3.10（部署校验脚本需 `pyyaml`）、Node.js ≥ 20（TypeScript SDK 与前端）。

### Docker Compose 快速部署

由于许可证与仓库体积约束，PG 扩展源码压缩包**不随 Git 仓库提交**，因此**全新克隆后第一步必须先拉取源码 tarball**（`fetch-vendor.sh` 会校验固定 SHA-256）：

```bash
# 1. 克隆并拉取 PG 扩展源码包（Git Bash / WSL / Linux / macOS）
git clone https://github.com/onwardever/MemTrace.git
cd MemTrace
bash scripts/fetch-vendor.sh

# 2. 配置环境变量（不要提交 .env；PostgreSQL 密码与属主令牌请换成强随机值）
cat > .env <<EOF
POSTGRES_PASSWORD=$(openssl rand -hex 24)
MEMTRACE_BEARER_TOKEN=$(openssl rand -hex 32)
MEMTRACE_PUBLIC_BASE_URL=http://127.0.0.1:8765
EOF

# 3. 构建并启动（首次会编译 PG 扩展与 Rust 二进制；已在本机 build 过镜像时可改用 docker compose up -d 复用镜像）
docker compose up -d --build
docker compose ps

# 4. 健康检查（/readyz 就绪后才代表数据库可用）
curl -fsS http://127.0.0.1:8765/healthz
curl -fsS http://127.0.0.1:8765/readyz
```

若本机没有 `bash` 拉取脚本环境，也可手动下载 [`scripts/fetch-vendor.sh`](scripts/fetch-vendor.sh) 顶部列出的两个固定版本 tarball（校验脚本内 SHA-256）放入 `deploy/docker/vendor/`。受限网络可在 `.env` 中配置 `DEBIAN_MIRROR` 与 `RUST_CRATES_SPARSE_MIRROR` 加速构建。

启动后默认端点：

- MCP Streamable HTTP：`http://127.0.0.1:8765/mcp`（请求头 `Authorization: Bearer <你的 MEMTRACE_BEARER_TOKEN>`）
- REST API：`http://127.0.0.1:8765/v1/...`
- Web 管理控制台：`http://127.0.0.1:8765/console`
- 指标与健康：`/metrics`、`/healthz`、`/readyz`

### 从源码构建与 CLI

在能连接 PostgreSQL（已预加载 `pg_textsearch`）的环境中执行。不打包前端时也能正常编译并提供全部 MCP/REST API（控制台页面会提示尚未打包）；如需把完整 Web 管理界面内嵌进二进制，先执行第 0 步的前端构建：

```bash
# 0. 可选但推荐：构建内嵌 Web 控制台前端（需要 Node >= 20）
(cd web/console && npm ci --no-audit --no-fund && npm run build)

# 1. 构建 Rust 服务
cargo build --release --workspace
BIN=./target/release/memtrace   # Windows 下为 ./target/release/memtrace.exe

export DATABASE_URL="postgresql://postgres:<password>@127.0.0.1:5432/memtrace"
export MEMTRACE_BEARER_TOKEN="local-dev-owner-token-0123456789abcdef"

$BIN migrate                   # 目标库不存在时自动建库，再执行迁移（0001–0007）
$BIN doctor                    # 17 项自检（扩展、预加载、RLS、角色、HMAC 票据、索引、隔离探针等）
$BIN serve --listen 127.0.0.1:8765
```

## 使用

以下 REST、MCP、Python 与 TypeScript 片段均已在真实启动的 `memtrace serve` 上实测通过。默认嵌入与抽取器为离线确定性实现，不配置外部模型也能直接跑通。

### 通过 REST 写入与召回

REST 工具入口 `POST /v1/tools/<工具名>` 直接接收同名 MCP 工具的参数 JSON（MCP 包装不套 `params` 外层）：

```bash
# 若当前 shell 尚未加载「安装」节生成的 .env，先加载它（已加载可跳过）
set -a && . ./.env && set +a
export MEMTRACE_BASE="http://127.0.0.1:8765"
export TOKEN="$MEMTRACE_BEARER_TOKEN"

# 1. 创建空间（返回 201，响应含 space_id 与 branch_id）
curl -fsS -X POST "$MEMTRACE_BASE/v1/spaces" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"space_kind":"agent_experience"}'

# 2. 把上一步返回的 space_id 填入 SPACE_ID，写入一条情景记忆（sync="raw" 立即同步提交）
export SPACE_ID="<上一步返回的 space_id>"
curl -fsS -X POST "$MEMTRACE_BASE/v1/tools/memtrace_remember" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @- <<JSON
{"kind":"episode","space_id":"$SPACE_ID","content":"我偏好使用 Rust 编写高并发服务，项目锚点 QWERTY_ANCHOR_42","sync":"raw","idempotency_key":"qs-remember-1"}
JSON

# 3. 召回（channels 限定 bm25 时走词法索引、结果稳定可预期；不传 channels 则默认多通道混合融合）
curl -fsS -X POST "$MEMTRACE_BASE/v1/tools/memtrace_recall" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  --data-binary @- <<JSON
{"query":"QWERTY_ANCHOR_42","space_ids":["$SPACE_ID"],"memory_types":["episodic"],"channels":["bm25"],"top_k":5}
JSON
```

第 3 步返回的 `results` 数组中包含一条 `text` 含 `QWERTY_ANCHOR_42` 的记忆候选。若重复执行同一 `idempotency_key` 且请求体完全相同，服务端幂等返回 `deduplicated: true` 不会重复入库；测新数据请更换幂等键。

> **跨平台提示**：含中文的请求体请像上面一样用 stdin heredoc（`--data-binary @-`）传给 curl，而**不要**写成 `curl -d "{...中文...}"` 命令行参数——Windows 原生 `curl.exe` 会把 argv 中的非 ASCII 字符按系统代码页（如 GBK）编码，导致服务端收到非 UTF-8 JSON 并报 `400 invalid json`。注意 `<<JSON` 不带引号以便 `$SPACE_ID` 变量展开，结束标记 `JSON` 必须顶格无缩进。

### 通过 MCP 接入 AI 宿主

**Streamable HTTP（远程直连）**：Claude Code / 支持 HTTP MCP 的客户端可直接使用如下配置（把 Token 换成你的 `MEMTRACE_BEARER_TOKEN`）：

```json
{
  "mcpServers": {
    "memtrace": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {
        "Authorization": "Bearer local-dev-owner-token-0123456789abcdef"
      }
    }
  }
}
```

更多现成模板：[`deploy/examples/claude-code-mcp-http.example.json`](deploy/examples/claude-code-mcp-http.example.json)、[`deploy/examples/codex-mcp-config.example.toml`](deploy/examples/codex-mcp-config.example.toml)。

**stdio（本地宿主拉起子进程）**：支持 `command`/`args` 的宿主使用 `memtrace mcp --stdio --proxy` 连接远端 HTTP（宿主侧无需数据库连接，模板见 [`claude-code-mcp-stdio-proxy.example.json`](deploy/examples/claude-code-mcp-stdio-proxy.example.json)）：

```json
{
  "mcpServers": {
    "memtrace": {
      "command": "memtrace",
      "args": ["mcp", "--stdio", "--proxy", "http://127.0.0.1:8765/mcp", "--bearer", "local-dev-owner-token-0123456789abcdef"]
    }
  }
}
```

也可直接用 `curl` 验证 MCP 端点（服务端为无状态 Streamable HTTP，不签发会话头，`Accept` 需同时声明两种类型）：

```bash
curl -fsS http://127.0.0.1:8765/mcp \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"curl-demo","version":"0.1.0"}}}'
```

### 挂载特定智能体的记忆

把一个已积累记忆的空间挂给另一个智能体时，创建挂载档案并拿到专属 MCP URL（`memtrace_mount` 返回中直接带有可复制的 `mcp_config`）：

```bash
curl -fsS -X POST "$MEMTRACE_BASE/v1/tools/memtrace_mount" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"action\":\"create\",\"name\":\"agent-b-mount\",\"space_refs\":[{\"space_id\":\"$SPACE_ID\",\"mode\":\"live_ro\"}]}"
```

将返回的 `endpoint_url`（形如 `.../mcp/mounts/mprof_...`）配给 Agent B 的 MCP 客户端，并填 **Agent B 自己**的 Bearer Token；跨主体挂载前先由源空间属主给 B 的 principal 授予源空间 `memory:read` 权限。`live_ro` 实时只读跟随源分支演化；也支持 `live_rw`、`snapshot`（固定快照水位）、`fork`（写时复制私有分支）与 `overlay`（私有叠加）。完整步骤与身份溯源策略见 [挂载与离线迁移指南](docs/guides/mount-and-migrate.md)。

### 离线迁移 .mtrace 包

跨实例或 Server↔个人版搬迁记忆的标准流程（细节与实测示例见 [迁移指南](docs/guides/mount-and-migrate.md)）：

1. 导出方用 `memtrace keygen --out-dir ./keys` 生成 Ed25519 密钥并配置 `MEMTRACE_SIGNING_KEY_FILE` 签名；导入方在 `MEMTRACE_PINNED_SIGNER_KEY_IDS` 中 pin 导出方的 `key_id`（默认拒绝未签名包）。
2. 导出方调用 `memtrace_transfer`（`action="export"`、`space_id`），拿到 `download_url`。
3. 导入方调用 `memtrace_transfer`（`action="import_plan"`、`upload_url`，跨实例 HTTP 拉取时附 `upload_bearer_token`），返回 `import_plan_id` 与 `plan_hash`（此阶段不碰业务数据）。
4. 确认预检报告后调用 `memtrace_transfer`（`action="import"`、`import_plan_id`、`plan_hash`、`dry_run=false`），原子发布到新空间（默认 `conflict_policy="into_new_space"`）。

相同模型指纹的向量直接复用（`reuse_vectors`），否则在目标侧自动重嵌且不重新调用 LLM 抽取。两台默认 Compose 实例互信互迁可用 `python scripts/setup_compose_transfer_trust.py pair` 自动生成签名与互 pin 的 override 配置。

### Python SDK

安装与最小用法（`sdk/python`）：

```bash
pip install -e sdk/python
```

```python
from memtrace_sdk import MemTraceClient

client = MemTraceClient("http://127.0.0.1:8765", api_key="local-dev-owner-token-0123456789abcdef")
space_id = client.create_space("agent_experience")["space_id"]
saved = client.remember("我的主力编辑器是 Neovim，项目代号 BlueFalcon", kind="episode", space_id=space_id, sync="raw")
assert saved["status"] == "committed"
hits = client.recall("BlueFalcon", space_ids=[space_id], memory_types=["episodic"], top_k=5)
assert any("BlueFalcon" in item["text"] for item in hits["results"])
```

SDK 对单次调用自动生成幂等键并在重试间复用，自动重试 HTTP 429/502/503/504（尊重 `Retry-After`）、`retryable=true`、`MTX-CAUSAL-LAG` 以及陈旧 `read_only` 写围栏，同时对 `migrating` 写围栏与非幂等调用快速失败。

### TypeScript SDK

Node ≥ 20（原生 `fetch`，零第三方运行时依赖）。在仓库根目录执行 `node --input-type=module` 运行下面代码：

```javascript
import { MemTraceClient } from "./sdk/typescript/memtrace.mjs";

const client = new MemTraceClient({ baseUrl: "http://127.0.0.1:8765", apiKey: "local-dev-owner-token-0123456789abcdef" });
const { space_id } = await client.createSpace("agent_experience");
const saved = await client.remember("我的部署区域是法兰克福，标记 TS_DEMO_REGION_9", { kind: "episode", spaceId: space_id, sync: "raw" });
if (saved.status !== "committed") throw new Error("unexpected status " + saved.status);
const hits = await client.recall("TS_DEMO_REGION_9", { spaceIds: [space_id], memoryTypes: ["episodic"], topK: 5 });
console.log("命中数:", hits.results.length);
```

包名为 `@memtrace/sdk`，类型声明见 `sdk/typescript/memtrace.d.mts` / `memtrace.d.ts`（已通过 `tsc 5.9.3 --strict` 检查）。

### 管理控制台登录

打开 `http://127.0.0.1:8765/console`（会 302 跳转到 `/console/`）。登录页支持两种方式：

- **Token 登录（默认，最快）**：粘贴 `.env` 中的 `MEMTRACE_BEARER_TOKEN`（属主全 scope），或用 `memtrace token issue --principal agent-ops --scopes memory:read,memory:write` 签发的细粒度 API Key。登录后页面右上角展示当前 Token 的 scope 数量，超出 Token 权限的操作按钮会被禁用或隐藏。Token 只保存在当前标签页的 `sessionStorage`，关闭标签页即清除，绝不写入 `localStorage`。
- **OIDC 登录（可选）**：配置 `console.oidc_public_client_id`（或环境变量 `MEMTRACE_CONSOLE_OIDC_CLIENT_ID`）后走 OIDC Authorization Code + PKCE 流程，适合对接 Keycloak 等外部身份提供方。

控制台可浏览时间线与 Episode 详情、语义断言、程序性技能、分支、巩固提案审批、冲突集裁决、后台任务状态并运行自检。关闭控制台静态页服务可设 `MEMTRACE_CONSOLE_ENABLED=false`。

### 常用 CLI 子命令

```bash
BIN=./target/release/memtrace
$BIN migrate --database-url "$DATABASE_URL"
$BIN doctor --database-url "$DATABASE_URL"
$BIN keygen --out-dir ./keys
$BIN token issue --principal agent-b --scopes memory:read,memory:write --space-ids <uuid>
$BIN space create --kind agent_experience
$BIN space rebalance --space-id <uuid> --target-shard-group 2 --database-url "$DATABASE_URL"
$BIN mount create --help
$BIN transfer export --help
$BIN mcp --stdio --proxy http://127.0.0.1:8765/mcp --bearer "$MEMTRACE_BEARER_TOKEN"
$BIN worker --database-url "$DATABASE_URL"      # 独立后台 worker（serve 默认已内嵌，--no-worker 可关）
```

每个子命令均可加 `--help` 查看全部参数（精确签名以 `crates/memtrace-server/src/cli.rs` 与 [CLI 参考](docs/reference/mcp-and-rest.md) 为准）。

## 核心特性

- **三类长期记忆 + 工作上下文**：情景 Episode、语义断言修订、程序性规则/技能（含工具绑定四态与晋升门控）以及 `context_blocks` 工作记忆块，统一以 MemorySpace 为隔离与授权单元。
- **双时态时序知识图谱**：区分 `valid_from/valid_to`（有效时间）与 `known_at`（系统认知时间），不可变断言修订、`as_of` 双时点回放、`entity_aliases` 别名图匹配与确定性 1–2 跳扩展。
- **记忆固化（Consolidation）**：支持手动 `dry_run`/`propose`/`commit` 与可配置的**周期自动固化**（水位门控与多 worker 幂等去重），从情景与反馈中提炼观察、画像页与候选技能；支持**模型切换分页重嵌**（后台自动检测缺失向量、分批续跑、完成后清理旧 profile 向量）。
- **分级自治冲突消解**：明确用户纠错、权威源接替与作用域共存自动原子处理；同权冲突标记 `disputed`；`memtrace_conflict` 提供可解释的成员 A/B 展示与 `accept_a`/`accept_b`/`keep_scoped_both`/`accept_edit`/`defer` 裁决及提案审批闭环。
- **MCP 原生工具与双挂载**：12 个严格 JSON Schema 校验的 `memtrace_*` 工具，同时支持 `/mcp` 直连与 `/mcp/mounts/<mprof_id>` 挂载专属 URL（stdio / Streamable HTTP 双传输）。
- **分支与 Fork/Overlay 演化**：支持分支 `fork`/`tag`/`diff`/`merge`/`revert`/`rebase` 与 `branch_episodes` 隔离，让实验性记忆演化不影响主分支。
- **混合检索与预算 ContextPack**：向量（小空间精确余弦、大空间 `relaxed_order` + 配额部分 HNSW）、BM25（`pg_textsearch`）、图谱邻居与时序通道 RRF 融合；ContextPack 按 `token_budget` 编译并保留溯源与防注入边界标记。默认候选预取池有上限，但池外 BM25/向量/图命中会批量二次 hydrate 不静默丢失。

## 产品形态

| 维度 | Server 单机（Compose / systemd） | Server 分布式（CNPG / Patroni） | Personal 个人版（CLI / 本地 HTTP / 桌面） |
|---|---|---|---|
| 最适合 | 单机部署、团队试用、个人服务器、本地开发 | 多智能体/多租户生产共享、跨副本挂载、高可用 | 个人电脑本机私有记忆、挂给本机 Claude/Cursor 等宿主 |
| 存储底座 | 1 个定制 PG（PG17/18 + pgvector + pg_textsearch）+ 1 个 Rust 服务 | 1 组 meta 集群（3 实例）+ 数据分片组（CNPG 为 4 组 × 3 实例）+ 无状态网关与独立 worker | 本地 SQLite（WAL + FTS5 + 向量扫描），零 PostgreSQL 依赖 |
| 最小启动 | `bash scripts/fetch-vendor.sh && docker compose up -d --build` | `kubectl apply -k deploy/cnpg/`（见部署文档） | 单二进制 `memtrace-personal serve` 或桌面 App |
| 鉴权与安全 | Bearer Token / API Key / JWT；RLS + HMAC 票据 | 非超级用户 `memtrace_service` + `memtrace_app` RLS、PDB 与跨 zone `DoNotSchedule` | 本机回环绑定、`#t=` 一次性配对链接换 `HttpOnly` 会话、Host/Origin/CSRF 防护、`--read-only` 模式 |
| 管理界面 | 内嵌 `/console` Web 控制台 | 各网关共享同一内嵌 `/console` Web 控制台 | 内嵌个人版 Web UI（时间线、整理建议、挂载配置生成、备份迁移）+ Tauri 桌面壳 |
| 文档入口 | [Compose/systemd 说明](deploy/systemd/README.md) | [CNPG README](deploy/cnpg/README.md)、[Patroni README](deploy/patroni/README.md) | [个人版文档索引](docs/personal-edition/README.md) |

## 架构概览

```text
Agent Hosts（Claude Code / Cursor / Codex / 自研宿主，MCP 或 Python/TS SDK）
        │ stdio / Streamable HTTP / REST / 专属 MountProfile URL（gRPC 未实现）
        ▼
Stateless Rust Gateways（Bearer / API Key / OAuth 2.1 RS256 JWT / HMAC 票据 / 7 种 scope）
        │
Rust Cognitive & DB Engine（单二进制 serve / worker / mcp / 运维子命令）
  ├─ 双时态断言与分支事件流（Fork / Overlay / 合并 / rebase / revert）
  ├─ 分级自治冲突消解 + 程序性生命周期与工具绑定门控
  ├─ 混合检索（向量 / BM25 / 图谱 / 时序）+ 预算 ContextPack 编译
  └─ 事务外 LLM 抽取提案（不执行 LLM SQL/Shell）+ 周期固化 + 模型切换重嵌 + .mtrace（签名 / OCI）
        │ 按空间路由分片短事务（write_epoch 围栏、租约心跳 jobs）   │ 迁移共享对象（PG transfer_blobs 或 S3/MinIO）
        ▼                                                         ▼
PostgreSQL HA Shard Groups（规范事务真源）                        跨 Pod 暂存/导出与 Blob 传输存储
  memtrace-meta（3 实例）：全局目录、ACL、Mount 句柄与路由元数据
  Data Shards：空间数据表与 jobs（默认本地单库，也可横向扩到多组 × 3 同步副本）
```

个人版（`crates/memtrace-personal`）则在进程内直连本地 SQLite，通过共享的 `memtrace-core` / `memtrace-bundle` 与 Server 使用同一套领域规则、ContextPack 组装和 `.mtrace` 验证逻辑。三条核心架构不变量（单一规范事务真源、热路径零 LLM、不可变修订与四身份分离）与 8 项设计决策详见 [核心设计决策文档](docs/architecture/design-decisions.md) 与 [完整架构设计](docs/architecture/memtrace-design.md)。

## 配置

最常用的环境变量如下；完整 49 个环境变量、`_FILE` 密钥文件变体、TOML 键、加载优先级和默认值请查 **[配置参考](docs/reference/configuration.md)**，可复制的 TOML 样例见 [`deploy/systemd/config.toml.example`](deploy/systemd/config.toml.example)。

| 环境变量 | 默认值 | 说明 |
|---|---|---|
| `DATABASE_URL` / `DATABASE_URL_FILE` | `postgres://postgres:postgres@127.0.0.1:5432/memtrace` | 主连接串；`_FILE` 从文件读取密钥类配置 |
| `MEMTRACE_APP_DATABASE_URL` | 同 `DATABASE_URL` | 可选专用 `app_pool` DSN（生产建议 `memtrace_service`） |
| `MEMTRACE_BEARER_TOKEN` | 未设置 | 本地属主令牌（映射 `local:owner` 全 scope） |
| `MEMTRACE_LISTEN` | `127.0.0.1:8765` | HTTP 监听地址（`serve --listen` 优先） |
| `MEMTRACE_PUBLIC_BASE_URL` | `http://127.0.0.1:8765` | 对外 URL（挂载 `endpoint_url`、导出 `download_url` 基础地址） |
| `MEMTRACE_EMBEDDING_BASE_URL` / `MODEL` | 离线内置哈希向量 | OpenAI 兼容 `/v1` 向量服务（需 1024 维；默认仅允许回环地址） |
| `MEMTRACE_LLM_BASE_URL` / `MODEL` | 离线启发式抽取 | OpenAI 兼容 `/v1` 对话服务（抽取用，支持 `subject_text`） |
| `MEMTRACE_CONSOLIDATE_INTERVAL_SECONDS` | `3600` | 周期自动固化最小间隔秒数，`0` 禁用 |
| `MEMTRACE_CONSOLIDATE_AUTO_MODE` | `propose` | 自动固化 `propose`（产待审批提案）或 `commit` |
| `MEMTRACE_S3_ENDPOINT` / `BUCKET` / `ACCESS_KEY` / `SECRET_KEY` | 未配置（用 PG `transfer_blobs`） | 配置完整后迁移共享对象切到 S3/MinIO |

## 部署与运维

- **单节点 Compose**：根 [`docker-compose.yml`](docker-compose.yml)，默认 `postgres` 不映射宿主机端口、`memtrace` 只绑 `127.0.0.1:8765`。详细排障见上文「安装」。
- **裸机 / VM systemd**：[`deploy/systemd/README.md`](deploy/systemd/README.md)（网关 `memtrace.service` + 独立 worker `memtrace-worker.service`、权限、`LoadCredential`/`_FILE`、重启而非 SIGHUP）。
- **Kubernetes CloudNativePG（推荐生产形态）**：[`deploy/cnpg/README.md`](deploy/cnpg/README.md)。含 5 个 3 实例同步复制 Cluster（`synchronous` `dataDurability: required`、`failoverQuorum: true`）、`enablePDB: false` + 7 个显式 PDB、跨 zone `DoNotSchedule`、`bootstrap-job.yaml` 自动迁移/授权/分片种子、非超级用户 Secret 与 `wait-for-migrations` initContainer。
- **Patroni（裸机/VM/Compose）**：[`deploy/patroni/README.md`](deploy/patroni/README.md)（3 Patroni + 3 etcd + HAProxy，本机硬杀主 RTO 22.479s / RPO=0）。
- **PgBouncer**：[`deploy/pgbouncer/pgbouncer.ini`](deploy/pgbouncer/pgbouncer.ini)，必须 `pool_mode = session`。
- **运维 Runbooks**：
  - [分片在线搬迁与再平衡](docs/runbooks/shard-rebalance.md)：内置 `Engine::rebalance_space` 执行器，或 REST `POST /v1/spaces/{space_id}/rebalance` / CLI `memtrace space rebalance`。
  - [故障切换与 `write_epoch` 围栏](docs/runbooks/failover-and-epoch-fencing.md)
  - [备份恢复与 PITR](docs/runbooks/backup-restore.md)
  - [擦除与审计事件响应](docs/runbooks/incident-erasure-audit.md)

## 验证状态与边界

所有列出的数字均来自真实执行并落盘的报告。详细测试演进记录见 [`docs/benchmarks-and-verification.md`](docs/benchmarks-and-verification.md) 与 [`docs/implementation-status.md`](docs/implementation-status.md)，GitHub Actions 实时运行状态见 https://github.com/onwardever/MemTrace/actions 。

| 验证范围 | 已实测结果 | 证据 / 复现入口 |
|---|---|---|
| 主 Rust 工作区 | clippy `-D warnings` **0 告警**；`cargo test --workspace` **113 passed / 0 failed**（29 单测 + 84 集成，PG17/18 真库、zot OCI、MinIO S3） | `crates/*/tests/`、`scripts/verify-all.sh` |
| 个人版工作区与互拍 | 个人子区 clippy 0 告警、**46 passed / 0 failed**（1 项性能门禁忽略）；PG↔Personal L4 互拍 **B-1..B-8、C-1/C-2 全过** | [`personal-perf-mp4.json`](benchmarks/personal-perf-mp4.json)、`scripts/test-personal-interop.py` |
| S3 共享迁移存储（跨 Pod） | PG `transfer_blobs` 共享存储与 S3 SigV4 对象存储均实测通过；S3 测试与 PITR 同时兼容 MinIO（本机历史实测）与 **RustFS 1.1.0**（公开 GHCR 镜像，CI 默认使用） | `pg_transfer_shared.rs`、`benchmarks/pitr-s3-rustfs-local.json` |
| 供应链与静态门禁 | 两工作区 `cargo-deny`（advisories/licenses/bans/sources）均 EXIT 0；部署配置门禁与文档链接门禁全过 | `scripts/validate-deployments.py`、`scripts/validate_docs.py` |
| SDK 与幂等重试 | Python SDK **7/7**、TypeScript SDK **7/7**（含丢首包响应后同幂等键重试恰好 1 条记录） | `sdk/python/tests/`、`sdk/typescript/test/` |
| 单机混沌与 CLI | 容器 kill 账本对账 **0 未决、`space_seq` 连续**；CLI 进程级冒烟 **10/10**；MCP conformance 非夹具假设失败为 **0** | [`chaos-local.json`](benchmarks/chaos-local.json)、[`cli-e2e.json`](benchmarks/cli-e2e.json)、[`mcp-conformance.json`](benchmarks/mcp-conformance.json) |
| CNPG 清单与模拟 zone 切换 | 真实 CNPG v1.31 webhook dry-run **20/20**；3 实例在 3 个模拟 zone 两轮切换（`delete pod` / `kill -9`）确认写 **RPO=0、0 重复、SDK 内部重试全部收敛**，非超级用户 `doctor` **17/17** | [`cnpg-kind-az-failover.json`](benchmarks/cnpg-kind-az-failover.json)、`scripts/cnpg_kind_failover_test.py` |
| Patroni 同步 HA 与 PITR | 本机 3 节点硬杀主经 HAProxy 写 **RTO 22.479s / RPO 0 丢失**；MinIO S3 WAL PITR **总 RTO 8.295s**，RustFS 1.1.0 S3 WAL PITR **总 RTO 9.707s**，恢复后 `doctor` 均 **17/17** | [`patroni-ha-local.json`](benchmarks/patroni-ha-local.json)、[`pitr-s3-local.json`](benchmarks/pitr-s3-local.json)、[`pitr-s3-rustfs-local.json`](benchmarks/pitr-s3-rustfs-local.json) |

**明确未达成 / 未实现的边界（不冒称达成）**：

1. **物理多 AZ 与规模 SLO**：上述 CNPG 与 Patroni 切换均在单台 Docker 宿主机上完成，**未在物理多 AZ 云集群做跨机房断电/断网/网络分区演练与 5 集群×3 副本全拓扑 apply**；1 亿向量 SLO、24h 同步复制 soak、大数据量 `<5s` 搬迁写暂停与跨地域 DR `region_epoch` 切换未标定。
2. **商业宿主模型会话与 OAuth 跳转**：Keycloak OAuth 2.1 PKCE/JWKS 服务端链路已实测通过，但 Claude Code / Codex 客户端内置 `mcp login` 跳转未联调；本机 Claude Code 未登录（`loggedIn=false`），故未执行 Claude/GPT 商业模型推理会话（复跑脚本 [`scripts/claude_host_batch_c.py`](scripts/claude_host_batch_c.py) 就绪）。
3. **未实现的外部形态**：gRPC 服务端（当前对外为 MCP stdio/HTTP 与 REST）、运行时 Episode 通用 Blob 的外部 S3 网关（运行时 Blob 为本地卷 + OCI；迁移包/暂存对象已支持 S3 与 PG 共享表）、自建 OAuth 授权服务器（对接外部 IdP），以及第三方渗透/投毒红队。详见 [`implementation-status.md` 第 4 节](docs/implementation-status.md)。

## 路线图

| 阶段 | 交付重点 | 当前代码与验证状态 |
|---|---|---|
| Phase 0 | 契约收敛、`proptest` 参考模型、PG17/18 扩展源码镜像、`rmcp` 双协议、过滤召回基准 | 已完成并通过本地基准门禁（向量/BM25/RLS 门禁全过，见 [`benchmarks-phase0.md`](docs/benchmarks-phase0.md)） |
| Phase 1 | 单节点全功能 Beta：三类记忆、双时态/分支、分级冲突、混合检索与 ContextPack、12 个 MCP 工具、挂载与迁移闭环 | 代码与真库测试全部落地；剩余外部宿主 OAuth 登录跳转联调与长稳 soak |
| Phase 2 | 分布式 3 AZ RC：CNPG/Patroni、`write_epoch` 围栏、`causal_token`、跨分片在线搬迁、OCI、跨地域 DR、技能演化闭环、Mem0/Graphiti 适配器 | 路由/围栏/因果令牌/内置跨分片搬迁执行器/迁移/OCI/技能生命周期代码与测试已完成；CNPG 清单 **20/20** dry-run、3 实例模拟 zone 切换与 Patroni 本机硬杀切换已实测；剩余物理多 AZ 全拓扑演练、跨地域 DR 与 `<5s` 写暂停标定 |
| Phase 3 | 1 亿规模调优与 GA、安全红队、多语言 SDK 与宿主 Hooks、公开评测 | Python/TS SDK 已交付；1 亿规模调优、外部红队与 LongMemEval 全量 500 题/BEAM 榜单评测待外部资源执行 |

## 仓库结构

```text
.
├── README.md                       # 项目门面与快速上手（遵循 Standard README 章节规范）
├── CONTRIBUTING.md                 # 贡献、测试拓扑、依赖钉版与文档撰写规范
├── Cargo.toml / crates/
│   ├── memtrace-core/              # 纯领域逻辑与契约（无 I/O，主工作区）
│   ├── memtrace-bundle/            # 共享 .mtrace 打包/校验纯 crate（主工作区）
│   ├── memtrace-store/             # PG 持久化、双时态/分支、冲突、召回、固化、分片与搬迁执行器
│   ├── memtrace-mtrace/            # .mtrace 导出/导入/信任/OCI/适配器与 SigV4 S3 迁移存储
│   ├── memtrace-server/            # memtrace 二进制、HTTP/MCP/控制台/CLI/doctor/集成测试
│   └── memtrace-personal/          # Personal 个人版独立子工作区（SQLite，含 memtrace-personal 二进制）
├── desktop/                        # Tauri 2 个人桌面薄壳（独立 Cargo 工作区）
├── web/                            # console（管理控制台前端）、personal（个人版 UI）与 shared-ui
├── migrations/                     # SQL 迁移 0001–0007（已发布迁移只读不可改，新变更走递增编号）
├── spec/                           # JSON Schema Draft 2020-12 契约、测试夹具与中文基准标注集
├── deploy/                         # docker（扩展/工具镜像）、cnpg、patroni、pgbouncer、systemd、宿主配置示例
├── sdk/                            # Python（memtrace_sdk）与 TypeScript（@memtrace/sdk）客户端
├── scripts/                        # 验证、互拍、基准、HA/PITR 演练与部署/文档门禁脚本
├── benchmarks/                     # 真实运行落盘的原始 JSON 报告
└── docs/                           # 文档中心、参考、操作指南、架构/ADR、Runbook、个人版与调研报告
```

模块与文件的逐项映射见 [`docs/implementation-status.md`](docs/implementation-status.md) 第 1 节，文档导航见 [`docs/README.md`](docs/README.md)。

## 文档导航

| 我想…… | 去哪里看 |
|---|---|
| 浏览全部文档目录 | [文档中心 `docs/README.md`](docs/README.md) |
| 学习跨智能体挂载与离线迁移的完整步骤 | [挂载与离线迁移指南](docs/guides/mount-and-migrate.md) |
| 查 MCP 工具参数枚举、REST 路径与 CLI 子命令 | [MCP 与 REST API 参考](docs/reference/mcp-and-rest.md) |
| 查环境变量、TOML 键、默认值与优先级 | [配置参考](docs/reference/configuration.md) |
| 理解架构设计与取舍（为什么用 PG、为什么用 Rust） | [完整架构设计](docs/architecture/memtrace-design.md)、[核心设计决策](docs/architecture/design-decisions.md) |
| 查阅架构决策记录 ADR | [ADR-001](docs/architecture/adrs/ADR-001-rust-engine-unified-postgres.md)、[ADR-002](docs/architecture/adrs/ADR-002-bitemporal-immutable-branch-model.md)、[ADR-003](docs/architecture/adrs/ADR-003-space-sharding-epoch-fencing.md)、[ADR-004](docs/architecture/adrs/ADR-004-mcp-stateless-dual-mount.md)、[ADR-005](docs/architecture/adrs/ADR-005-procedural-boundary-and-promotion.md)、[ADR-006](docs/architecture/adrs/ADR-006-mtrace-logical-bundle-atomic-import.md) |
| 查阅 Schema 契约与夹具说明 | [`mcp-tools.schema.json`](spec/jsonschema/mcp-tools.schema.json)、[`mtrace-manifest.schema.json`](spec/jsonschema/mtrace-manifest.schema.json)、[`mtrace-records.schema.json`](spec/jsonschema/mtrace-records.schema.json)、[`common.schema.json`](spec/jsonschema/common.schema.json)、[夹具说明](spec/examples/README.md) |
| 了解管理客户端的调研与形态选型 | [管理客户端调研索引](docs/research/README.md) |
| 了解个人版设计、性能、运维与桌面发布 | [个人版文档索引](docs/personal-edition/README.md)、[个人版运维手册](docs/personal-edition/operations-and-recovery.md)、[个人版性能报告](docs/personal-edition/04-performance-benchmark-report.md) |
| 核对每条验证数字与未验证边界 | [实现与验证状态](docs/implementation-status.md)、[验证记录汇总](docs/benchmarks-and-verification.md)、[基准专题](docs/benchmarks-phase0.md)、[模型消融专题](docs/benchmarks-batch-b.md)、[宿主挂载实战](docs/host-mount-batch-c.md) |
| 查阅参考过的规范与论文链接 | [参考资料索引](docs/references.md) |

## API

MemTrace 提供三层对外接口：

1. **MCP（主接口）**：Streamable HTTP `/mcp`、挂载专属 `/mcp/mounts/{mprof_id}`、stdio（`memtrace mcp --stdio`）。共 **12 个工具**：`memtrace_context`、`memtrace_recall`、`memtrace_remember`、`memtrace_correct`、`memtrace_feedback`、`memtrace_procedure`、`memtrace_mount`、`memtrace_branch`、`memtrace_consolidate`、`memtrace_conflict`、`memtrace_inspect`、`memtrace_transfer`。同时提供 Resources、Prompts 与 Skills 扩展。
2. **REST（管理与工具直通）**：`/v1/tools/{tool_name}` 直通任意工具参数 JSON；另有空间、授权、再均衡、上下文块、任务触发、路由查询与导出下载路由（`/v1/spaces`、`/v1/spaces/{space_id}/grants`、`/v1/spaces/{space_id}/rebalance`、`/v1/context-blocks`、`/v1/worker/run`、`/v1/routing/{space_id}`、`/v1/exports/{name}`）以及控制台 `/v1/console/*` 数据 API。
3. **SDK 与 CLI**：Python `MemTraceClient`、TypeScript `MemTraceClient` 与覆盖完整运维流程的 `memtrace` 命令行。

每个工具的必填字段、参数枚举、权限要求、端点路径与 CLI 签名集中收录在 **[MCP 与 REST API 参考](docs/reference/mcp-and-rest.md)**；机器可校验的机器契约定义在 [`spec/jsonschema/`](spec/jsonschema/) 的 4 份 Draft 2020-12 Schema 中（链接见上方文档导航表）。

## 维护者

- 项目维护者：[`onwardever`](https://github.com/onwardever)（问题与讨论请通过 [GitHub Issues](https://github.com/onwardever/MemTrace/issues) 联系，便于公开沉淀上下文）。

## 致谢

MemTrace 站在多个优秀开源项目与学术工作的肩膀上：

- **存储与底座**：PostgreSQL、[`pgvector`](https://github.com/pgvector/pgvector)、[`pg_textsearch`](https://github.com/timescale/pg_textsearch)、[CloudNativePG](https://cloudnative-pg.github.io/docs/1.28/)、[Patroni](https://github.com/patroni/patroni)、[`barman-cloud`](https://github.com/EnterpriseDB/barman)。
- **Rust 与协议工程**：[Tokio](https://tokio.rs/)、[axum](https://github.com/tokio-rs/axum)、[sqlx](https://github.com/launchbadge/sqlx)、官方 Rust MCP SDK [`rmcp`](https://github.com/modelcontextprotocol/rust-sdk)、[`age`](https://age-encryption.org/)、[Apache Parquet](https://parquet.apache.org/)。
- **记忆领域启发**：Graphiti / Zep、Mem0、Hindsight、MemOS、EverMemOS、OpenViking、Letta 等记忆系统的实践与公开讨论（完整论文与一手链接见 [参考资料索引](docs/references.md)）。MemTrace 在此基础上聚焦双时态分支演化、分级冲突与可迁移 MCP 挂载语义。依赖许可证白名单与供应链审计策略由 [`deny.toml`](deny.toml) 和 `cargo-deny` 四项检查保障。

## 参与贡献

欢迎贡献代码、文档、测试用例与 Bug 反馈！我们接受 Pull Request；提问与讨论请前往 https://github.com/onwardever/MemTrace/issues 。

提交 PR 前请先阅读 **[`CONTRIBUTING.md`](CONTRIBUTING.md)**（包含隔离测试容器拓扑说明、依赖钉版约束和 Diátaxis/Standard README 文档撰写规范），并在本地通过核心检查：

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast -- --test-threads=4
python3 scripts/validate_docs.py
python3 scripts/validate-deployments.py
```

## 许可

MemTrace 自有代码以 **Apache-2.0**（Apache License, Version 2.0）开源，版权所有者为 **MemTrace contributors**。完整许可证全文见 [`LICENSE`](LICENSE)。
