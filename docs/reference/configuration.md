# 配置参考

本文是 MemTrace Server（`memtrace` 二进制）的配置参考文档（Diátaxis Reference）。所有环境变量名与 TOML 键均核对自 `crates/memtrace-server/src/config.rs`、`cli.rs` 与 `crates/memtrace-mtrace/src/transfer.rs`。个人版 `memtrace-personal` 的配置请见 [个人版运维手册](../personal-edition/operations-and-recovery.md)。

## 加载顺序与配置文件

1. **TOML 配置文件**：通过全局参数 `--config <path>` 或环境变量 `MEMTRACE_CONFIG=<path>` 指定；都未指定时直接以 `MemTraceConfig::default()` 为底（不会隐式读取固定路径）。示例文件见 [`deploy/systemd/config.toml.example`](../../deploy/systemd/config.toml.example)。
2. **环境变量覆盖**：`apply_env_overrides()` 用 `MEMTRACE_*` 环境变量覆盖同名 TOML 字段；布尔环境变量按 `1`/`true`（部分允许 `yes`/`on`）解析，`0`/`false` 解析为 `false`。
3. **CLI 参数优先级细节**（`load_cfg` 真实顺序）：
   - 当使用 TOML 文件时，`from_toml_file` 内部已执行一次环境变量覆盖；随后 `load_cfg` 写入 CLI `--database-url`，然后再执行一次 `apply_env_overrides()`。因此 **`database_url` 的最终生效优先级为：`DATABASE_URL` 环境变量 > CLI `--database-url` > TOML `database_url` > 默认值**（命令行显式传 `--database-url` 时若同时存在 `DATABASE_URL` 环境变量，需留意环境变量会覆盖 CLI 值）。
   - `serve --listen <addr>` 在 `load_cfg` 之后应用，**优先于** `MEMTRACE_LISTEN`；若 `public_base_url` 仍是默认值 `http://127.0.0.1:8765`，`serve` 会按最终监听地址自动改写 `public_base_url` 为 `http://<listen>`。
   - `serve --no-worker` 在配置之后强制关闭内嵌后台 worker；`memtrace worker` 子命令强制以独立 worker 模式运行（`enable_worker = true`）。
4. **`_FILE` 密钥文件读取**：以下 `_FILE` 变量读取文件内容、`trim` 去首尾空白，非空才生效；文件不存在或读取失败只记录 `warn` 并回退其他配置源（适配 K8s 可选 Secret 挂载）。

| 直接值环境变量 | 对应 `_FILE` 环境变量 | 说明 |
|---|---|---|
| `DATABASE_URL` | `DATABASE_URL_FILE` | 主连接串（`admin_pool` 与控制面默认使用） |
| `MEMTRACE_APP_DATABASE_URL` | `MEMTRACE_APP_DATABASE_URL_FILE` | 可选独立 `app_pool` 连接串（连接后每连接 `SET ROLE memtrace_app`）；不填时回退 `DATABASE_URL` |
| `MEMTRACE_BEARER_TOKEN` | `MEMTRACE_BEARER_TOKEN_FILE` | 本地属主 Bearer Token（映射为 `local:owner`） |
| `MEMTRACE_AGE_PASSPHRASE` | `MEMTRACE_AGE_PASSPHRASE_FILE` | `.mtrace` `age` 口令加解密口令 |

## 核心服务与鉴权配置

`default_tenant_id` 默认为 `00000000-0000-0000-0000-000000000001`（`Uuid::from_u128(1)`）。

| 环境变量 | 对应 TOML 键 | 默认值 | 说明 |
|---|---|---|---|
| `DATABASE_URL`（或 `_FILE`） | `database_url` | `postgres://postgres:postgres@127.0.0.1:5432/memtrace` | 主 PG DSN；`memtrace migrate` 目标库不存在时自动在维护库建库 |
| `MEMTRACE_APP_DATABASE_URL`（或 `_FILE`） | `app_database_url` | `null`（同主 DSN） | 生产建议填非超级用户 `memtrace_service` DSN |
| `MEMTRACE_LISTEN` | `listen` | `127.0.0.1:8765` | HTTP 监听地址；被 `serve --listen` 覆盖 |
| `MEMTRACE_PUBLIC_BASE_URL` | `public_base_url` | `http://127.0.0.1:8765` | 对外基础 URL（用于导出 `download_url`、PRM、挂载 `endpoint_url`） |
| `MEMTRACE_BEARER_TOKEN`（或 `_FILE`） | `local_bearer_token` | `null` | 设置后作为本地属主令牌（全 scope） |
| `MEMTRACE_ALLOW_ANONYMOUS` | `allow_loopback_anonymous` | `false` | 注意命名：控制的是**回环匿名访问开关** `allow_loopback_anonymous`；生产保持 `false` |
| `MEMTRACE_DATA_DIR` | `data_dir` | `./data` | 本地数据/缓存目录（`exports`、`imports`、`blobs` 子目录） |
| `MEMTRACE_EXTRACTED_WAIT_MS` | `extracted_wait_ms` | `1500` | `remember` 传 `sync="extracted"` 时事务外同步等待抽取的最大毫秒数 |
| `MEMTRACE_JOB_LEASE_SECONDS` | `job_lease_seconds` | `180` | 后台任务租约秒数（执行中有心跳续租，`ops.rs` 按 `lease/3` 间隔续期） |
| —（无环境变量） | `max_connections` | `16` | 连接池大小（clamp 2–64）；仅 TOML |
| —（无环境变量） | `statement_timeout_ms` | `15000` | PG `statement_timeout` 毫秒数；仅 TOML |
| —（无环境变量） | `enable_worker` | `true` | `config.rs` **未提供** `MEMTRACE_ENABLE_WORKER` 环境变量；用 TOML、`serve --no-worker` 或 `worker` 子命令控制 |
| —（无环境变量） | `worker_poll_ms` | `400` | 内嵌/独立 worker 轮询间隔毫秒数；仅 TOML |

### 7 种授权 Scope

API Key / JWT 权限判定使用 7 种细粒度 scope（`ScopeName`）：

- `memory:read`、`memory:write`、`memory:policy`、`memory:export`、`memory:grant`、`memory:erase`、`memory:admin`

常见鉴权方式：本地 `MEMTRACE_BEARER_TOKEN`（映射 `local:owner`）、数据库 `api_keys`（`memtrace token issue` 签发）、OAuth 2.1 RS256 JWT（TOML `[jwt]` 配置 JWKS/Issuer/Audience）。CLI 直连数据库子命令（`cli_auth`）以 `local:owner` 全 scope 身份运行，应仅限可信运维环境执行。

## 检索、HNSW 与分片配置

| 环境变量 | 对应 TOML 键 | 默认值 | 说明 |
|---|---|---|---|
| `MEMTRACE_HNSW_EF_SEARCH` | `hnsw_ef_search` | `256` | 大空间向量检索 `hnsw.ef_search`（范围 32–2000），配合 `relaxed_order` 迭代扫描 |
| `MEMTRACE_MAX_PARTIAL_HNSW_INDEXES` | `max_partial_hnsw_indexes` | `256` | 每库专属部分 HNSW 索引配额上限；`0` 表示禁止新建部分索引 |
| `MEMTRACE_RECALL_CANDIDATE_POOL_LIMIT` | `recall_candidate_pool_limit` | `5000` | 召回语义事实预取池上限（1–200000）；预取池外 BM25/dense/图命中会按 ID 二次 hydrate，不被静默丢弃 |

补充说明：

- 小空间精确向量阈值 `small_space_exact_threshold` 是 `EngineConfig` 内置默认 **4096**（向量数 ≤ 阈值时使用精确距离排序并确认非 HNSW 近似计划），当前不在 `MemTraceConfig` TOML/env 中暴露。
- 超过小空间阈值的空间由后台投递 `build_space_hnsw_partial`（父空壳 + 逐分区 `CREATE INDEX CONCURRENTLY` + `ATTACH PARTITION` 在线构建，配额满返回成功跳过，孤儿索引约每 60s 自动回收）。

## 记忆固化配置（周期自动固化）

后台周期循环（约每 60s 检查一次）自动扫描各分片库到期空间并投递 `consolidate` 任务；执行成功后才推进 `consolidation_state.last_space_seq` 水位。

| 环境变量 | 对应 `EngineConfig` 字段 | 默认值 | 说明 |
|---|---|---|---|
| `MEMTRACE_CONSOLIDATE_INTERVAL_SECONDS` | `consolidate_interval_seconds` | `3600` | 同一空间两次自动固化的最小间隔秒数；设为 **`0`（或负数）禁用**自动投递 |
| `MEMTRACE_CONSOLIDATE_MIN_NEW_CHANGES` | `consolidate_min_new_changes` | `10` | 距上次固化水位至少新增多少 `change_seq` 才投递（最小 1） |
| `MEMTRACE_CONSOLIDATE_AUTO_MODE` | `consolidate_auto_mode` | `propose` | `propose`（只产 pending 提案，需审批后才生效）或 `commit`（直接写 active 观察/画像） |

手动触发仍可用 MCP `memtrace_consolidate`（Schema 必填 `target`（如 `"space"`）与 `mode`（`dry_run`/`propose`/`commit`），`target="space"` 时需传 `space_id`，可选 `min_root_verified`、`kinds`）。

## Embedding 与 LLM 配置

未配置 `embedding_base_url` 或未通过驻留检查时，默认使用离线确定性向量 `LocalFeatureHashEmbedder`（1024 维）与启发式抽取 `OfflineHeuristicExtractor`（零外部依赖、可复现，非语义效果上限）。

| TOML 配置键 | 对应环境变量 | 说明 |
|---|---|---|
| `embedding_base_url` | `MEMTRACE_EMBEDDING_BASE_URL`（未设置时回退 `OPENAI_BASE_URL`） | OpenAI 兼容向量服务根路径（含 `/v1`），例如本地 `http://127.0.0.1:18771/v1` |
| `embedding_model` | `MEMTRACE_EMBEDDING_MODEL` | 模型名，如 `bge-m3`、`bge-large-zh-v1.5`、`multilingual-e5-large`（须输出 **1024 维**以匹配 `embeddings_mp_default vector(1024)`） |
| `embedding_profile_id` | `MEMTRACE_EMBEDDING_PROFILE_ID` | 可选；不填时按模型名派生（如 `emb-bge-m3`），避免不同模型向量在同一 `model_profile_id` 下串扰。写入向量库前经 `normalize_model_profile_id` 统一规范为小写 `^[a-z][a-z0-9_]{1,63}$`（连字符/点转为 `_`，如 `emb_bge_m3`），保证 `.mtrace` manifest 合法 |
| `embedding_api_key` | `MEMTRACE_EMBEDDING_API_KEY`（回退 `OPENAI_API_KEY`） | 外部服务 Bearer Key；本地服务可留空 |
| `llm_base_url` | `MEMTRACE_LLM_BASE_URL` | OpenAI 兼容对话服务根路径（含 `/v1`），如本地 llama.cpp `http://127.0.0.1:18772/v1` |
| `llm_model` | `MEMTRACE_LLM_MODEL` | 抽取模型名（仅设 `llm_base_url` 不设模型时默认 `local-model`） |
| `llm_api_key` | `MEMTRACE_LLM_API_KEY`（回退 `OPENAI_API_KEY`） | 外部 LLM Key；本地服务可留空 |
| `data_residency_local_only` | `MEMTRACE_DATA_RESIDENCY_LOCAL_ONLY` | 默认 `true` 时**仅放行解析后 host 为回环地址**（`127.0.0.1`/`localhost`/`::1`）的 Embedding 与 LLM 端点（按 URL host 解析而非子串匹配，防查询串伪装回环），非回环外部服务回退本地离线实现；设为 `false` 才允许访问外部 API |

Provider 与抽取工程细节（参数以 `crates/memtrace-store/src/embed.rs`、`llm.rs`、`facts.rs` 实现为准）：

- `OpenAiEmbeddingProvider` 连接超时 **10s**、总超时 **60s**；按响应 `data[].index` 排序对齐输入顺序、校验返回条数与维度（不匹配报 `MTX-EMBEDDING-UPSTREAM` / `MTX-EMBEDDING-DIM-MISMATCH`），并做 L2 归一化（非有限/零向量拒绝）。
- `OpenAiCompatibleExtractor` 连接超时 **10s**、总超时 **120s**（`llm.rs` 实现值），请求带 `temperature=0`、`response_format={"type":"json_object"}`、`max_tokens=1024`；支持剥离 Markdown 代码围栏或正文包裹提取 JSON 与截断前完整对象打捞。提示词引导原子事实、snake_case `predicate_id`、逐字 `quote`、`modality`/`polarity`、可选 `subject_text`（显式第三方主语名；未提供或为说话人“我”时回退情景 `experiencer_id`）与可选时间区间，并排除密钥口令类敏感信息。提示词版本快照标识为 `openai:<model>-prompt-v3`。
- 抽取落库对 `predicate_id` 做规范化与长度校验，保留提案自身的 `modality` 与 `polarity`，可选 `valid_from`/`valid_to`，每条提案独立事务容错（单条失败只跳过计数并 `warn`，有效事实正常提交；0 提案也会将抽取 job 标为 `succeeded`）。
- `remember` 的 `sync` 参数：Schema 枚举为 `raw`、`indexed`、`extracted`（缺省 `"raw"`）。实现中以 `sync == "extracted"` 触发事务外内联抽取并等待至多 `extracted_wait_ms`（本地小参数 LLM 较慢时建议调大到 `120000`–`240000`）；其余取值同步提交 Episode 与全文索引、由任务队列异步抽取（因此返回中也带 `job_id`）。热路径与后台 job 路径都不执行 LLM 生成的 SQL/Shell。

### 附带的本地 bge-m3 ONNX Embedding 服务

脚本 `scripts/local_embedding_server.py` 用 `onnxruntime` CPU 跑 `BAAI/bge-m3` ONNX（支持官方单文件 `model_int8.onnx` 量化模型，568MB），做官方配置的 **CLS pooling + L2 归一化**，暴露 OpenAI 兼容 `/v1/embeddings`：

```bash
python -m pip install "onnxruntime>=1.20" "tokenizers>=0.20,<1.0" numpy
python scripts/local_embedding_server.py --model-dir ~/.cache/memtrace-models/bge-m3-int8 --port 18771
# MemTrace 本地接入（数据不出本机，保持 data_residency_local_only=true）：
export MEMTRACE_EMBEDDING_BASE_URL=http://127.0.0.1:18771/v1
export MEMTRACE_EMBEDDING_MODEL=bge-m3
export MEMTRACE_LLM_BASE_URL=http://127.0.0.1:18772/v1   # 可选：本地 OpenAI 兼容 LLM（如 llama.cpp llama-server）
```

## 迁移、信任与 S3 配置

| 环境变量 | 对应 TOML 键 / 结构 | 默认值 | 说明 |
|---|---|---|---|
| `MEMTRACE_SIGNING_KEY_PEM` | `signing_private_key_pem` | `null` | 含 `PRIVATE KEY` 标记的 PEM 私钥文本（环境变量直传） |
| `MEMTRACE_SIGNING_KEY_FILE` | `signing_private_key_file` | `null` | 签名私钥 PEM 文件路径（优先文件方式，避免进程环境暴露） |
| `MEMTRACE_PINNED_SIGNER_KEY_IDS` | `pinned_signer_key_ids` | `[]` | 逗号分隔的被信任签名者 `key_id`（`sha256:...`） |
| `MEMTRACE_TRUSTED_PUBLIC_KEYS_PEM` | `trusted_public_keys_pem`（字符串形式也可） | `[]` | PEM 公钥文本，提取所有公钥块转为 pin `key_id` |
| `MEMTRACE_TRUSTED_PUBLIC_KEYS_FILE` | —（映射进公钥列表） | 未设置 | 受信公钥 PEM 文件路径，支持多公钥 PEM 串联，自动提取转 `key_id` 加入 pin |
| `MEMTRACE_ALLOW_UNSIGNED_IMPORT` | `allow_unsigned_import` | `false` | 仅测试环境可设为 `true`；生产务必保持 `false` |
| `MEMTRACE_AGE_PASSPHRASE`（或 `_FILE`） | `age_passphrase` | `null` | 可选 `age` 对称口令加密 |
| `MEMTRACE_S3_ENDPOINT` | `s3.endpoint` | 未配置 | S3 兼容端点（如 `https://s3.example.com` 或 MinIO `http://minio:9000`） |
| `MEMTRACE_S3_BUCKET` | `s3.bucket` | 未配置 | 桶名（须与 endpoint/凭据同时非空才启用 S3） |
| `MEMTRACE_S3_REGION` | `s3.region` | `us-east-1` | SigV4 签名 region（MinIO 可保持默认） |
| `MEMTRACE_S3_ACCESS_KEY` | `s3.access_key` | 空 | Access Key |
| `MEMTRACE_S3_SECRET_KEY` | `s3.secret_key` | 空 | Secret Key |
| `MEMTRACE_S3_PREFIX` | `s3.prefix` | `memtrace` | 对象 key 前缀 |
| `MEMTRACE_TRANSFER_ALLOW_PRIVATE_HTTP` | `transfer_allow_private_http` | `false` | 允许解析到纯私网/回环 IP 的内网域名走 HTTP 迁移下载（云元数据仍硬阻断） |
| `MEMTRACE_TRANSFER_ALLOWED_HTTP_HOSTS` | `transfer_allowed_http_hosts` | `[]` | 逗号分隔精确 hostname 白名单（匹配上仍需通过私网 IP 与 link-local 检查） |

迁移暂存/导出/blob 后端规则：

- 完整配置 `endpoint` + `bucket` + `access_key` + `secret_key` 时写 S3（自实现 SigV4 签名，已在真实 MinIO 实测）；否则默认写 meta PG `public.transfer_blobs` 表，跨 Pod 共享。
- 本地磁盘仅作 best-effort 缓存；`import_plan` 计划 TTL 默认 **1800s**、计划内存缓存默认 **256 MiB / 64 条 / TTL 1800s**（`TransferConfig` 默认值，当前不经环境变量覆盖）。

## Web 控制台与 CORS 配置

控制台默认同端口内嵌提供于 `/console`（`MEMTRACE_CONSOLE_ENABLED=true`，资源由构建脚本编译内嵌）。

| 环境变量 | 对应 TOML 键（`[console]` 下） | 默认值 | 说明 |
|---|---|---|---|
| `MEMTRACE_CONSOLE_ENABLED` | `console.enabled` | `true` | `0`/`false`/`no` 关闭，`1`/`true`/`yes` 开启 |
| `MEMTRACE_CONSOLE_STATIC_DIR` | `console.static_dir` | `null`（内嵌资源） | 可选外部静态目录覆盖 |
| `MEMTRACE_CONSOLE_CORS_ORIGINS` | `console.cors_allowed_origins` | `[]`（同源） | 逗号分隔精确 origin 白名单（拒绝通配 `*`，`cfg.validate_console()` 启动校验） |
| `MEMTRACE_CONSOLE_OIDC_CLIENT_ID` | `console.oidc_public_client_id` | 未配置 | 可选 OIDC 公共客户端 ID（SPA Authorization Code + PKCE 登录） |
| `MEMTRACE_CONSOLE_OIDC_SCOPES` | `console.oidc_scopes` | `openid profile` | OIDC scope 字符串 |

控制台登录页支持直接粘贴 Bearer Token（如 `MEMTRACE_BEARER_TOKEN` 或 `memtrace token issue` 签发的 API Key），或配置 OIDC 后走 OIDC 登录；Token 仅保存在浏览器标签页 `sessionStorage`，关闭标签页即清除，绝不写入 `localStorage`。

## 其他全局参数与子命令

- 全局 CLI 参数：`--config <path>`、`--database-url <url>`。
- 子命令：`serve`、`worker`、`mcp`、`migrate`、`doctor`、`transfer`（`export`/`import`/`plan`）、`space`（`create`/`list`/`export`/`import`/`rebalance` 等）、`mount`、`token`、`keygen`、`bench`。查看精确参数请运行 `memtrace <子命令> --help`。
- 后台 worker 日志与 `/metrics` Prometheus 指标可用于观测任务消费、重试与租约失败。
