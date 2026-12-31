# 跨智能体记忆挂载与离线迁移指南

本文是面向实际操作目标的操作指南（Diátaxis How-to）。所有 REST 与 MCP 工具示例均在真实启动的 MemTrace 服务（PostgreSQL 17/18）上执行验证过。参数完整定义以 [`spec/jsonschema/mcp-tools.schema.json`](../../spec/jsonschema/mcp-tools.schema.json) 和 [API 参考](../reference/mcp-and-rest.md) 为准；配置项含义见 [配置参考](../reference/configuration.md)。

## 场景 A：把智能体 A 的记忆直接挂给智能体 B（实时挂载，不搬数据）

实时挂载（Mount）让 Agent B 通过专属 MCP URL 直接读取（或按模式写入）Agent A 的 MemorySpace，同时保留来源标识，适合两个智能体在线协作。

### 1. 给 Agent B 授予源空间访问权限

跨主体访问前，由源空间属主授权。REST 接口（需属主令牌）：

```bash
curl -fsS -X POST http://127.0.0.1:8765/v1/spaces/<space_id>/grants \
  -H "Authorization: Bearer $OWNER_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"principal":"agent-b","scopes":["memory:read"]}'
```

`principal` 必须与 Agent B 调用时 Bearer Token 映射的 principal 一致（例如 API Key 对应的 `principal_id` 或 OAuth JWT 主体），否则服务端会返回权限拒绝。仅开放只读挂载授 `memory:read` 即可。

### 2. 创建挂载档案 MountProfile

调用 MCP 工具 `memtrace_mount`（也可走 REST 包装 `POST /v1/tools/memtrace_mount`，请求体与工具参数完全一致）：

```bash
curl -fsS -X POST http://127.0.0.1:8765/v1/tools/memtrace_mount \
  -H "Authorization: Bearer $OWNER_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{
    "action": "create",
    "name": "agent-b-mount",
    "space_refs": [{"space_id": "<agent_a_space_id>", "mode": "live_ro"}]
  }'
```

返回示例（实测结构）：

```json
{
  "endpoint_url": "http://127.0.0.1:8765/mcp/mounts/mprof_...",
  "mount_profile_id": "mprof_...",
  "mcp_config": {
    "mcpServers": {
      "agent-b-mount": {
        "type": "http",
        "url": "http://127.0.0.1:8765/mcp/mounts/mprof_..."
      }
    }
  },
  "mounts": [
    {"mount_id": "mh_...", "space_id": "<agent_a_space_id>", "branch_id": "...", "mode": "live_ro", "expires_at": "..."}
  ]
}
```

把返回的 `mcp_config` 合并到 Agent B 宿主（Claude Code / Cursor 等）的 MCP 配置中，并在该服务器条目补上 Agent B 自己的请求头 `headers: {"Authorization": "Bearer <B_TOKEN>"}`；本地 stdio 宿主（只支持 `command`/`args`）可用 `memtrace mcp --stdio --proxy <endpoint_url> --bearer <B_TOKEN>` 桥接（现成模板见 [`claude-code-mcp-stdio-proxy.example.json`](../../deploy/examples/claude-code-mcp-stdio-proxy.example.json)）。

挂载 URL 本身带有 `mount_profile_id` 绑定；普通 `/mcp` 或 REST 调用也可显式传 `mount_id` 或 `mount_profile_id` 指定挂载（服务端校验 `mounts.owner_principal_id`，防止挂载句柄被其他主体劫持）。

### 3. 选择挂载模式与身份策略

`space_refs[].mode` 支持 5 种模式（`common.schema.json` 的 `mountMode` 枚举）：

| 模式 | 语义 | 对源记忆的影响 | 典型用途 |
|---|---|---|---|
| `live_ro` | 实时跟随源分支，只读 | 只读不写源空间 | Agent B 实时查阅 Agent A 的经验积累 |
| `live_rw` | 实时跟随源分支，可读写（需相应权限） | 写入落到目标空间分支 | 多智能体共享同一工作记忆空间 |
| `snapshot` | 固定于创建/指定 `commit_id` 快照水位 | 源后续写入不可见 | 可复现评测、基线对照实验 |
| `fork` | 写时复制（COW）私有派生分支 | 源空间不受影响 | Agent B 在 A 的经验上演化自己的私有分支 |
| `overlay` | 私有叠加层（Overlay） | 源空间不受影响 | 在共享基线之上叠加私有修订并视需要合并 |

默认 `identity_policy = "provenance_preserve"`：召回结果会标明他者经历来源（`[经历来源: ...；非当前智能体亲历]` 横幅），Agent A 的经历不会被误标为 Agent B 或当前用户的亲历。只有在确有业务授权且调用主体持有 `persona_transfer` 授权时才可设 `identity_policy = "persona_transfer"`（否则返回 `POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED`）。挂载默认 TTL 86400 秒（`ttl_seconds` 可调），过期可用 `action="revoke"` 撤销挂载句柄。

## 场景 B：把记忆迁移到另一个实例或个人版（离线 `.mtrace` 签名包）

`.mtrace` 包把分支历史、断言、证据、ACL 与可选向量打包为带 Ed25519 签名（可选 `age` 加密）的自包含归档，适合跨机器、跨网络隔离域、Server 与 Personal 之间搬迁记忆。

### 1. 生成签名密钥并配置两侧信任

在 A 侧（或运维机）生成 Ed25519 密钥对：

```bash
memtrace keygen --out-dir ./keys
# 输出 JSON 含 key_id（形如 sha256:<hex>）、private_key_file、public_key_file、public_key_pem
```

- **A 侧（导出方）**：把私钥文件挂载给容器或放在本机，配置环境变量 `MEMTRACE_SIGNING_KEY_FILE=/etc/memtrace/keys/ed25519-private.pem`（或 TOML `signing_private_key_file` / `signing_private_key_pem`）。A 会用它签发导出包。
- **B 侧（导入方）**：只需信任 A 的公钥，不需要 A 的私钥：
  - 配置 `MEMTRACE_PINNED_SIGNER_KEY_IDS=sha256:<A的key_id>`（多个用逗号分隔），或
  - 配置 `MEMTRACE_TRUSTED_PUBLIC_KEYS_FILE=/path/to/trusted_public_keys.pem`（文件中所有 `-----BEGIN PUBLIC KEY-----` 公钥块都会被提取并自动转为 pin 的 `key_id`），或 TOML `trusted_public_keys_pem` 数组。
  - 保持默认 `allow_unsigned_import = false`（`MEMTRACE_ALLOW_UNSIGNED_IMPORT=false`）：未签名或签名者未 pin 的包一律拒绝。

### 2. 在 A 导出签名包

通过 MCP/REST 工具 `memtrace_transfer`：

```bash
curl -fsS -X POST http://127.0.0.1:8765/v1/tools/memtrace_transfer \
  -H "Authorization: Bearer $A_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"action":"export","space_id":"<space_id>","package_kind":"snapshot","include_vectors":true}'
```

实测返回包含：

- `status`（导出结果状态字段）；
- `download_url`（形如 `http://<A地址>/v1/exports/<uuid>.mtrace`）；
- `manifest`（清单摘要，含 signer/key_id 等信息）与导出统计 `report`。

也可下载到本地文件后通过 `file://` 或本地路径传给 B（前提是路径对执行 `import_plan` 的服务进程可见）。`package_kind` 支持 `snapshot`、`incremental`（需 `from_commit_id`/`commit_id` 水位语义）、`filtered_subset`、`redacted_skill_pack`、`dr_clone`；精确约束以 Schema 与领域规则为准。

### 3. 在 B 两阶段导入（预检 → 执行）

**第一阶段 `import_plan`（只写 staging 与计划表，0 业务表变更）**：

```bash
curl -fsS -X POST http://127.0.0.1:8765/v1/tools/memtrace_transfer \
  -H "Authorization: Bearer $B_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{
    "action": "import_plan",
    "upload_url": "<上一步返回的 download_url，或 file:///绝对路径>",
    "upload_bearer_token": "<跨实例 HTTP 下载时的 A 令牌；本地 file:// 可省略>",
    "conflict_policy": "into_new_space"
  }'
```

实测成功返回 `status = "planned"`，以及 `import_plan_id` 和 `plan_hash`。预检会执行 Schema、领域规则、签名与 `pinned_signer_key_ids` 信任校验、向量维度/模型指纹评估（相同模型指纹直接 `reuse_vectors` 复用，否则目标侧重嵌，不触发 LLM 重新抽取）。

**第二阶段 `import`（原子发布）**：

```bash
curl -fsS -X POST http://127.0.0.1:8765/v1/tools/memtrace_transfer \
  -H "Authorization: Bearer $B_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{
    "action": "import",
    "import_plan_id": "<上一步的 import_plan_id>",
    "plan_hash": "<上一步的 plan_hash>",
    "dry_run": false
  }'
```

实测返回 `status = "completed"`。完成后即可在 B 侧对导入后的空间执行 `memtrace_recall` 检索到 A 的记忆。

`conflict_policy` 可选：`into_new_space`（默认，迁入新空间避免覆盖现有数据）、`into_new_branch`、`skip`、`keep_scoped_both`、`supersede_by_policy`、`fail_on_conflict`。`dry_run: true` 只预演发布结果不写业务数据。

### 4. 安全门控与常见问题

- **为什么导入的技能没有直接生效？** 跨信任边界导入的程序性技能绝不自动进入 `active` 召回（防投毒设计）。状态按统一规则落位：源为 `candidate`/`validating`/`shadow`/`active` 的落为 `candidate`；源本身已是 `quarantined`/`rejected`/`deprecated` 的**保留原状态**（不会把隔离/拒绝/废弃洗成候选）；声明了派生来源 Episode 而在目标库含已擦除墓碑或缺失来源的技能强制落 `quarantined`（不可经提案激活）。只有 `candidate` 经下方审批通过后才进入 `active`：
  - 对 `import_plan`/`consolidate` 产生的 `proposals` 提案：调用 `memtrace_conflict`，传 `action="approve"`、`proposal_id`（及 `space_id`），调用方需具备 `memory:policy` scope；拒绝传 `action="reject"`。
  - 对程序性技能：提案（`activate_rule`/`promote_procedure` 等）同样通过 `memtrace_conflict` `action="approve"` 审批激活，审批时会核对工具绑定与根验证来源门控；`memtrace_procedure` 工具本身的 MCP `action` 只用于查询与运行反馈（`match`/`get`/`check_binding`/`report_run`）。同一套提案审批逻辑在单个事务内完成，重复审批已解决提案会返回冲突错误而非重复执行副作用。
- **计划过期（`MTX-IMPORT-PLAN-EXPIRED`）**：`import_plan` 默认有效期 **1800 秒（30 分钟）**（`TransferConfig.plan_ttl_seconds` 默认值），过期后 `import_plans.status` 变为 `expired`，需重新发起 `import_plan`。已经成功 `applied` 的幂等回放不受 TTL 限制，重复执行返回原回执而不重复导入。
- **跨 Pod 下载失败或找不到本地导出文件？** 多副本部署时迁移暂存包、导出包与 blob 默认共享存放在 meta PG 的 `transfer_blobs` 表（或配置了 `MEMTRACE_S3_*` 时的 S3 桶），本地磁盘只作缓存。导出下载接口 `/v1/exports/{name}` 会查共享存储；`import_plan` 在缓存未命中时也会回源共享存储，不要求 `import_plan` 与 `import` 落在同一个 Pod。
- **内存占用控制**：验证后的包文件用 `Arc` 共享避免深拷贝；`plan_files_cache` 有界缓存默认上限为 **256 MiB / 64 个计划 / TTL 1800 秒**（`TransferConfig` 默认值），超预算 LRU/过期淘汰，单包超预算不驻留内存，`import` 成功应用后立即释放缓存。

### 5. `upload_url` 传输方式与 SSRF 防护规则

`upload_url` 支持以下形式：

| 形式 | 行为与限制 |
|---|---|
| `file:///path/to/pkg.mtrace` | 从 B 服务进程本地文件系统读取（适合共享卷或本机 CLI 场景） |
| 本实例 `public_base_url + "/v1/exports/..."` | 服务端识别为本实例导出后**直接读共享存储内部解析**，不发 HTTP 回环请求，因此不会因缺少内部 Bearer 自拉失败，跨 Pod 也可用 |
| `https://...` | 走常规外部端点 SSRF 校验（拒绝私网/元数据等未允许目标） |
| `http://...` | 默认**仅允许 loopback**（`localhost`、`127.0.0.1`、`::1`）。内网域名/私网 IP 需设置 `MEMTRACE_TRANSFER_ALLOW_PRIVATE_HTTP=true` 或精确域名白名单 `MEMTRACE_TRANSFER_ALLOWED_HTTP_HOSTS=host1,host2`，且域名 DNS 解析出的**全部 IP** 必须为非 link-local 的 loopback/私网地址（IPv4 `10/8`、`172.16/12`、`192.168/16`，IPv6 ULA `fc00::/7`） |

云元数据与链路本地地址（`169.254.*`、`fe80:*`、`metadata.google.internal`）**无条件硬阻断**（`MTX-SSRF-BLOCKED`）。从 A 拉取受保护导出时通过 `upload_bearer_token` 携带 A 的下载令牌，HTTP GET 会附带 `Authorization: Bearer`。

### 6. Docker Compose 双实例一键互信配置

两台默认 Compose 实例要做双向签名互迁，可用仓库脚本生成各自独立的密钥目录和 `compose.override.yml`（各实例只挂自己的私钥只读目录、只 pin 对方公钥指纹、开启指定私网 HTTP 互拉、强制 `MEMTRACE_ALLOW_UNSIGNED_IMPORT=false`；脚本绝不改写项目 `.env` 或触碰运行中容器）：

```bash
# 本机已有 memtrace 二进制时：
python scripts/setup_compose_transfer_trust.py pair --out-dir ./data/compose-keys/pair1

# 或用容器跑 keygen（支持 {dir} 占位符）：
python scripts/setup_compose_transfer_trust.py pair \
  --out-dir ./data/compose-keys/pair1 \
  --keygen-command 'docker run --rm -v {dir}:/out memtrace/server:0.1.0 keygen --out-dir /out'
```

按脚本输出的提示把生成的 override 文件接入对应实例并重启即可。

### 7. Server 与 Personal 个人版互通

个人版 `memtrace-personal`（SQLite）实现了同名 12 个 MCP 工具与 `.mtrace` 14 类契约记录，支持与 PG Server **双向** `.mtrace` 导出导入：

- 个人版 CLI 命令：`memtrace-personal export`（写盘前 Schema + 签名校验自验）、`memtrace-personal import`（默认预检，`--yes --plan-hash <hash>` 执行）。精确参数以 `memtrace-personal <cmd> --help` 和 [个人版运维手册](../personal-edition/operations-and-recovery.md) 为准。
- 双向迁移只传逻辑记忆与契约记录，不跨 PG/SQLite 共享底层表；UUID 通过 `origin_identity_map` 建立映射。
- 金标互拍验证脚本 `python scripts/test-personal-interop.py` 覆盖 B-1..B-8（全量等价、反向修改回导、age 加解密、向量复用与重嵌、跨维拒绝复用、双时态多时点一致、幂等/TOCTOU/未受信签名者拦截）与 C-1/C-2（ContextPack 字节一致、跨库 BM25 Top-5 重合），可直接复跑验证。个人版 `tags`/`collections` 属本地组织维度，不写入 `.mtrace` 14 类契约记录，导出摘要中会明示。
