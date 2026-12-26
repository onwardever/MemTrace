# Batch C：真实 Agent 宿主接入、双智能体记忆挂载/迁移实战与 OAuth 联调报告

> 本文对应原始路线图的 **批次 C（接入真实 Agent 宿主做双智能体实战）**。所有脚本、测试与报告均在本机 Docker（PG 17.10 + 源码编译 `pgvector 1.0.0` / `pg_textsearch 1.7.0`）与本地免费模型上完成；未触碰你正在运行的业务容器（包括你的 `mcp-gateway-registry-keycloak-1`，OAuth 使用另起的独立临时 Keycloak 25.0 容器，测试后销毁）。

## 1. 目标范围与宿主模型可用性说明

用户确认的选择：
- 宿主实战优先尝试 **Claude Code 隔离配置跑真实模型**（`claude -p --mcp-config <临时文件>`，不写全局 `~/.claude.json`）；OAuth 使用 **独立临时 Keycloak 容器**做完整授权码 + PKCE + JWT + PRM 实测。

实测环境事实与执行口径：
- 本机已安装 Claude Code `2.1.195` 与 Codex CLI，但实测 `claude auth status` 返回 **`{"loggedIn": false, "authMethod": "none", "apiProvider": "firstParty"}`**（无 `~/.claude/.credentials.json`、无 `ANTHROPIC_API_KEY`），Codex 也返回 `Not logged in`。一次真实 `claude -p` 调用立即返回 `Not logged in · Please run /login`（`usage` 全 0，**0 token 消耗、未产生任何外部费用**）。
- 我不擅自替你触发浏览器交互式登录或猜测凭证。因此 `benchmarks/claude-host-batch-c.json` **如实记录 `status = "blocked_claude_not_logged_in"`、`model_runs_executed = 0`**，并附上登录后一键复跑命令（脚本 `scripts/claude_host_batch_c.py` 已就绪，隔离参数与安全限额全部内置）。
- 为让“真实 LLM 在双智能体挂载、迁移与 `provenance_preserve` 下的行为、任务准确率、拒谣能力与 token 成本”**仍然有真实模型实测而不只是规则断言**，本批用**本地免费 Qwen2.5-3B-Instruct GGUF**（`Q4_K_M`，CPU llama.cpp，与 Batch B 同一模型）驱动两个独立的 **LLM Agent 循环**：模型通过 OpenAI 兼容 `tool_calls` 自主决定调用什么工具，工具 schema 从真实 MCP `tools/list` 拉取，工具调用经真实 MCP `tools/call` 执行，模型接收的就是 MCP 响应里的 `content` 文本块（见 §2.1 修复后该文本块才是完整记忆正文）。全程零外部账号额度、数据不出本机。

## 2. 本批抓出并已修复的真实 `.rs` 缺陷（全部带回归测试）

### 2.1 MCP `content` 正文丢失记忆（`memtrace_context` 模型只读到包 UUID）与 UTF-8 切片 panic（`mcp_handler.rs`）

- **根因**：`call_tool` 用 `CallToolResult::structured(val)` 填充完整 `structuredContent`，随后把模型主要阅读的 `content[0].text` 覆盖为 `summarize_output(&tool_name, &val)`：
  - `memtrace_context` 分支只输出 `ContextPack {pack_id} ({section}: {count}) causal_token=...`，**完全丢弃了 `val["text"]`**——而 `val["text"]` 正是引擎按 `token_budget` 裁剪好、经过 `render_identity_result` 加上 `[经历来源: ...；非当前智能体亲历]` 横幅的 `<core_blocks>/<procedures>/<facts>/<episodes>` 上下文正文（`recall.rs` 第 931–977 行）。结果是真实宿主调用最推荐的 `memtrace_context` 后，模型只看到一个 UUID 和条目数，**看不到任何记忆内容**（旧测试只断言了 `structuredContent` / 引擎返回值，没断言 wire `content` 文本，所以一直没暴露）。
  - `memtrace_recall` 分支只给前 5 条、每条截断到 160 字符，长事实后半段与程序正文被切掉。
  - 兜底分支用 `&raw[..4096]` 按**字节**切片 UTF-8 字符串，中文等多字节字符跨过字节 4096 时会直接 panic。
- **修复**：
  - `memtrace_context` 的 `content` 文本返回 `val["text"]` 完整正文（并附简短来源边界提示与 `pack_id`/`used_tokens`/`budget_tokens`/`partial`/`causal_token` 尾部溯源信息；正文为空时显式说明未检索到记忆）；
  - `memtrace_recall` 的 `content` 文本返回最多 50 条候选，每条保留状态（`status` / `binding`）与安全字符截断后的完整正文（单条上限 4000 字符，超出提示见 `structuredContent`），`structuredContent` 保持不变；
  - 统一 `take_chars` 按字符安全截断，兜底分支改为 `.chars().take(4096)`；
  - `initialize` 返回的 `instructions` 增补**使用时机与身份边界规范**（Claude Code 等宿主会把 MCP server `instructions` 读入系统提示）：先检索再答历史问题、遇到 `[经历来源: X；非当前智能体亲历]` 必须以来源归属陈述而不得当作自身或当前用户亲历、非 `active`/`compatible` 技能不执行。
- **回归测试**：`mcp_handler.rs` 2 个单测（含字节 4096 恰好落在“汉”字 3 字节中间的 9000 字节字符串防 panic）+ `mcp_protocol.rs` 集成测试 `mcp_wire_content_text_exposes_full_context_recall_and_banner`（在 MountProfile URL 的 HTTP wire 与 `memtrace mcp --stdio --proxy` 子进程两条链路上，断言 `content[0].text` 同时含 160 字符之后的尾部标记、`<episodes>`、`经历来源`/`非当前智能体亲历` 与 `agent:alpha`）。

### 2.2 `snapshot` 模式 MountProfile URL 时间快照漂移（`mount.rs`、`recall.rs`）

- **现象与根因**：在本机跨实例/挂载 E2E 中真实抓到：对 `mode="snapshot"` 创建的 MountProfile URL，A 后续写入的新记忆（`billing-gw:1.4.3-rc2`）居然也能被该“快照” URL 召回（`live_sees=True, snap_sees=True`）。两层原因：
  1. `mount.rs` `create_mount_or_profile` 把快照 `pinned_commit` 写进了 `mounts.pinned_commit_id`（供具体 `mount_id` 句柄使用），但写入 `mount_profiles.spec.spaces` 的 JSON 项只有 `space_id/mode/branch_id/priority`，**漏存 `commit_id`**；
  2. `recall.rs` `recall_candidates` 只处理了 `input["mount_id"]` 的 `snapshot_pin`，对 `input["mount_profile_id"]` 只读取了 `identity_policy`，完全没应用 commit pin。
- **修复**：`mount.rs` 在 `spec.spaces` 项中持久化 `"commit_id"`（当存在 `pinned_commit` 时）；`recall.rs` 收集 `profile_commit_pins: HashMap<(Uuid, Uuid), Uuid>`（支持多空间 MountProfile 各自独立水位），在循环内取 `pair_pin = snapshot_pin.or_else(profile pin)` 传入已有的 `effective_local_seq_for_branch`，后者按 `(space_id, branch_id, commit_id)` 精确查出 `local_seq` 水位并返回 pinned `commit_id` 作为 `snapshot_commits` 和可见性过滤（`memtrace_visible_episode_ids` / `memtrace_visible_assertions`）水位。`recall` 与 `context` 共用该函数所以同时生效；写路径与非快照实时挂载完全不变。
- **回归测试**：`snapshot_mount_profile_url_pins_commit_watermark`（HTTP MCP `recall` 与 `memtrace_context` 双断言快照看不到后写数据、仍看得到快照前数据）+ 本批跨智能体 E2E 验证 `live_ro` 看到 `1.4.3-rc2` 而同一时刻建立的 `snapshot` MountProfile 看不到。

### 2.3 OAuth JWKS 密钥轮换 300s 锁死与 JWKS 拉取无超时（`authn.rs`）

- **根因**：`jwks_url` 模式缓存 300s，若 IdP（如 Keycloak）轮换签名公钥产生新 `kid`，缓存期内的请求查不到新 `kid` 直接 401 且不会重新拉取，最长导致 **5 分钟全量新令牌登录失败**；且拉取 JWKS 的 `reqwest::Client::new()` 未设超时，IdP 响应挂起会长期占用鉴权连接。
- **修复**：JWKS HTTP client 设置连接超时 5s、总超时 10s；抽出 `find_jwk_decoding_key`，先查缓存 JWKS，若未匹配到 key 且配置了 `jwks_url` 则**强制绕过缓存刷新一次**再查（仍失败才 401）；找到 key 时正常复用缓存（缓存命中不重复拉取）。
- **回归测试**：`jwks_url_force_refreshes_on_unknown_kid_and_keeps_hit_cache`（本地可变 JWKS HTTP 服务 + 计数器：初始空 JWKS 拒绝且请求数=2（初拉+强刷）→ 换为新公钥后下一次调用成功且计数=3（证明强刷而非等 300s）→ 第三次调用成功且计数保持 3（证明正常走缓存））。

### 2.4 `.mtrace` 导出/导入：OpenAI Embedding `model_profile_id` 与 `model_revision_digest` 违反 manifest Schema（`embed.rs`、`app.rs`）

- **现象与根因**：跨实例 `.mtrace` 导入（本实例跑真实 bge-m3 配置 `embedding_profile_id="emb-bge-m3"`、`embedding_model="bge-m3"`）在第一步 `import_plan` 就失败：
  `manifest schema validation failed: /embedding_models/0/model_profile_id: Pattern { pattern: "^[a-z][a-z0-9_]{1,63}$" }; /embedding_models/0/model_revision_digest: MinLength { limit: 8 }`。
  - DB 的 `embeddings_mp_default.model_profile_id` 列没有该正则 CHECK，运行时接受 `"emb-bge-m3"`，但 `.mtrace` manifest Schema 只允许 snake_case；而 `openai_profile_id_for_model` 默认就生成带连字符的 `"emb-..."`——意味着**默认配置的 OpenAI 兼容 Embedding 导出的包全部无法导入**（离线哈希默认器 `mp_default` / `rev-2026-12-24` 恰好合规，所以旧 `.mtrace` 测试一直没踩到）。
  - `app.rs` 把 `model` 名同时传给 `OpenAiEmbeddingProvider::new` 的 `model_revision` 参数，`"bge-m3"` 只有 6 字符，小于 `model_revision_digest` 的 `minLength: 8`。
- **修复**：
  - 在 `OpenAiEmbeddingProvider` 唯一入口对 `profile_id` 做 `normalize_model_profile_id`（转小写、非 `[a-z0-9_]` 归一为 `_`、非字母开头补 `mp_` 前缀、保证长度 2..64 字符，超 64 用哈希后缀防碰撞），`openai_profile_id_for_model` 同样经该函数产出 `emb_bge_m3` 等合法 snake_case。运行时 DB 与 manifest 使用同一个 `model_profile_id`，写入向量与 dense 查询天然一致；
  - `model_revision_digest` 对长度不在 8..128 区间的输入用 `sha256:<sha256(model|revision)>`（71 字符十六进制摘要）确定性规范化，保证 8..128 字符且跨实例同配置结果一致。
  - 兼容导入端向量复用：`verify.rs` 校验 `fingerprint_sha256` 与规范化后的描述字段自洽（`computed_fingerprint()` 一致），而导入向量复用正是按 `fingerprint_sha256` 相等判定（`fingerprint` 字段集不含 `model_profile_id`，只受规范化后的 `model_revision_digest` 影响）→ 实测跨实例导入 **`vector_restore.mode = "reuse_vectors"`、`reembed_items = 0`、`llm_extract_calls = 0`**。
- **回归测试**：`openai_profile_normalization_satisfies_mtrace_manifest_contract`（`emb-bge-m3` → `emb_bge_m3`、短 revision 派生稳定摘要、等价 profile 跨不同服务地址指纹一致、超长 id/revision 截断与正则等价断言）+ 跨实例 E2E 全流程导入与向量复用断言。

### 2.5 `.mtrace` 导出/导入：审批晋升后的规则 `activation` 不符合 `activationRecord` Schema（`proc.rs`、`bundle.rs`）

- **现象与根因**：manifest 问题解决后，导入又推进到记录 Schema 校验并失败于 `records/procedures.jsonl`：
  `/activation: AdditionalProperties { unexpected: ["approved_at", "approved_by"] }; /activation: Required { property: String("activated_at") }; ... "policy_version"`。
  审批路径（`ops.rs` `approve_proposal` 的 `activate_rule`）调用 `set_procedure_status` 写入 `activation = {"mode":"user_approval","approved_by":...,"approved_at":...,"explicit_risk_review":...}`，而 `mtrace-records.schema.json` 的 `activationRecord` 要求 **`mode` + `activated_by` + `activated_at` + `policy_version`**（可选 `explicit_risk_review`/`proposal_id`，`additionalProperties: false`），且 `status="active"` 强制要求 `activation`、对高风险的 `mode` 与 `explicit_risk_review=true` 还有条件约束。`bundle.rs` 导出原样透传 DB JSON，导致**凡是经 `memtrace_conflict` 审批晋升的程序规则导出 `.mtrace` 后都无法通过导入 Schema 校验**。
- **修复**：新增公共函数 `memtrace_store::proc::normalize_procedure_activation`，两处调用：
  1. `set_procedure_status` 在写库前对写入的 `activation` 规范化为标准结构（同时兼容输入旧名 `approved_by`/`approved_at` 映射到 `activated_by`/`activated_at`；`mode` 非法值回落 `user_approval`；严格保证 `state_changing` 的 `mode ∈ {user_approval, verified_canary}` 与高风险/不可信来源 `mode=user_approval, explicit_risk_review=true` 的 Schema 条件；`activated_by` 校验 `principalRef`、时间规范为 UTC ISO8601、`policy_version` 非空且 ≤64 字符）；
  2. `bundle.rs` 导出投影对库中任何已有的非空 `activation`（含本修复之前写入的历史行）以及 `status="active"` 的行同样调用该函数规范化（老库数据无需迁移也能导出合法 `.mtrace`）。
- **回归测试**：`proc.rs` 单测覆盖旧键映射、无 `approved_*` 多余键、高风险强制约束、`principalRef`/`policy_version` 边界；`pg_transfer.rs` 新增 `approved_rule_export_passes_record_schema_and_imports_into_new_space` 用**真实 `memtrace_remember kind="rule"` + `memtrace_conflict approve`** 走完公开流程后，断言导出包通过完整 `verify_package_files`（记录 JSON Schema + 哈希 + Ed25519 签名），并验证两阶段导入、跨实例候选门控与目标侧重新激活召回。

## 3. 挂载、迁移与 OAuth 实测确认的安全语义与运维要点（非代码缺陷，但上线必读）

1. **跨实例导入的程序性技能刻意保持 `candidate`，绝不自动 active 执行**：`transfer.rs` 导入时把 `procedure_version.status` 写为 `"candidate"`、`activation=None`（注释：“cross-trust imported skills default to candidate”），而 `recall` 程序性通道只返回 `status == "active"` 的结果（`recall.rs:618`）。这是正确的安全设计——否则一份外部 `.mtrace` 包就能把未审计技能直接注入目标智能体的 active 执行策略。本批实测：**`.mtrace` 跨实例迁移后，情景（Episode）与语义事实（Assertion）立即在新实例可检索挂载，而程序性技能在新实例保持 `candidate` 且不进入 active `recall`，需目标侧按 `memory:policy` 重新审批后激活**。
2. **本地文件后端的 `download_url` 不能直接作为 `import_plan.upload_url` 跨实例导入**：`handle_export` 返回的 `download_url` 指向 `/v1/exports/<pkg>.mtrace`，该路由挂在带 `auth_middleware` 的 `protected` 路由组里（需 Bearer）；而 `TransferService::load_bytes_from_url_or_path` 的 HTTP 下载器使用无凭据 `http_client`（`AuthContext` 出于安全设计**不保存调用方原始 Bearer token**，因此也无法转发）。实测在开启认证的实例上直接传该 URL 到 `import_plan` 返回 **`MTX-TRANSFER-DOWNLOAD: download HTTP 401 Unauthorized`**。正确迁移方式：
   - 客户端携带源实例 Bearer token 先 `GET /v1/exports/<pkg>.mtrace` 下载到本地（或落对象存储生成预签名 HTTPS URL）；
   - 目标实例用 `memtrace transfer import --input <本地路径>`（CLI 本地路径两阶段 `ImportPlan` + `import`）或将文件放到目标容器可访问的共享路径后走 MCP `memtrace_transfer`（`import_plan` `upload_url="file:///..."` → `import` `import_plan_id`+`plan_hash`）。
   - 预签名 S3/MinIO 对象存储 HTTPS URL 本身就是免 header 鉴权设计，适合直接走 `upload_url`（对应设计文档 §10.4 大包传输纪律）。
3. **多层 ACL 严格性在真实跨主体测试中得到验证**：
   - A 用 `agent:alpha` token 创建的空间属于 `agent:alpha`；B（`agent:beta`）在获得 `grants` 前显式读 A 的 `space_ids` 被拒绝；B 不带 `space_ids` 的默认召回结果里**每个 `space_id` 都属于 B 当前可访问空间集合**（从不包含未授权的 A 空间）；
   - 连 `local:owner` 也不是跨主体超级权限：对 `agent:alpha` 的空间同样需要显式 `grants`（且 `transfer export` 要求空间级 `memory:export` scope 授权，只有 `memory:read` 会报 `missing memory:export`）——本批在脚本里对此做了负面对照实测后通过 `POST /v1/spaces/{id}/grants` 公开授权解决。
   - B 的具体 `mount_id` 句柄不能被另一个也拥有空间 `Read` 授权的 principal（`agent:gamma`）冒用，跨 principal 传该 `mount_id` 返回 `MTX-MOUNT-REVOKED`；撤销 MountProfile 后其 URL 立即拒绝后续调用。
   - `persona_transfer` 身份策略在 token 未带 `persona_transfer` 同意授权时拒绝创建（`POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED`），默认 `provenance_preserve` 下由挂载人 B 持有 `mount_id`/`mount_profile_id`（`owner_principal_id=B`），挂载使用人 B 读取时遇到 experiencer 为 `agent:alpha` 的内容自动加 `[经历来源: agent:alpha；非当前智能体亲历]` 横幅（标点经 `sanitize_text` 规范化后仍保留关键标识）。

### 3.1 Keycloak 25 OAuth 2.1 + MemTrace 生产配置踩坑要点（全部实测验证）

本批脚本 `scripts/keycloak_oauth_e2e.py` 对独立临时 Keycloak 25.0 的真实登录表单 + S256 PKCE 流程全过，过程中确认了几条极易配错的关键点：

1. **`sub` 来自 Keycloak 内建 `basic` 客户端作用域**：Keycloak 25 通过 `basic` scope 的 `oidc-sub-mapper` 把 `sub` 写进 access token。创建 realm 时**不要**在 `POST /admin/realms` JSON 里手填 `clientScopes` 数组（会替换掉 Keycloak 自动内建的 `basic`/`profile`/`email`/`roles` 等默认 scope，结果 token 没有 `sub`，被 MemTrace 以 `jwt missing sub` 401 拒绝）。正确做法：realm JSON 只写 `{"realm": ..., "enabled": true, "sslRequired": "none"}` 让 Keycloak 建全内建 scope，再用 Admin REST 单独创建 `memory:*` 客户端 scope。
2. **`memory:*` 必须放进 `optionalClientScopes` 而非 `defaultClientScopes`**：Keycloak 会把 `defaultClientScopes` 无条件加入每个 token，**不受授权请求 `scope` 参数收窄**；把 `memory:read/write/policy/...` 放在 `optionalClientScopes` 时，请求 `scope="memory:read"` 签发的 JWT `scope` 才只含 `memory:read`（实测该 token 调 `memtrace_remember` 被 403 拒绝、调 `memtrace_recall` 200 通过）。
3. **OAuth scope 映射与额外授权 scope**：MemTrace 只从 JWT `scope`（空格分隔字符串）或 `scp`（数组）中解析 `ScopeName`（`memory:read`、`memory:write`、`memory:policy`、`memory:export`、`memory:grant`、`memory:erase`、`memory:admin`），其他 OIDC scope 字符串（`openid`/`profile`/`email`）自动忽略；一个匹配都没有且未配 `jwt.default_scopes` 时返回 403。空间属主给其他主体授权（`/v1/spaces/{id}/grants`）还需 token 携带 `memory:grant` scope，否则 403 `missing memory:grant`——生产给需要分享挂载的 Agent token 分配 scope 时记得包含它。
4. **受众 `aud` 与 RFC 9728 PRM `resource` 对齐**：客户端用公开客户端（`publicClient=true`、`directAccessGrantsEnabled=false` 关闭密码直授）+ `attributes."pkce.code.challenge.method"="S256"`，配 `oidc-audience-mapper` 把资源 URL（`http://<memtrace-host>/mcp`）写进 `aud`；MemTrace `jwt.audience` 设为同一 URL，`PRM` `/.well-known/oauth-protected-resource` 返回的 `resource` 也是同一 URL、`authorization_servers` 为 Keycloak realm issuer URL（401 `WWW-Authenticate: Bearer resource_metadata="..."` 指向该 PRM 地址，三者完全一致）。另验证了一个不带该 `audience mapper` 的 `memtrace-wrong-aud` 客户端签发的 JWT 会被 MemTrace 拒绝 401（`aud` 校验生效），以及错误 `code_verifier` 被 Keycloak 拒绝 `400 invalid_grant ("PKCE verification failed: Code mismatch")`（PKCE S256 确实强制校验而非摆设）。
5. **固定 hostname 与 JWKS 内网地址分离**：Keycloak 启动设 `KC_HOSTNAME=http://127.0.0.1:18773`（外部基址），令牌 `iss` 与 MemTrace `jwt.issuer` 固定为该外部基址；MemTrace 配 `jwt.jwks_url=http://<keycloak-container>:8080/realms/<realm>/protocol/openid-connect/certs`（容器网络内部地址直连拉公钥），两者互不影响。测试用户需补齐 `firstName`/`lastName` 并清空 `requiredActions`（否则 Keycloak 登录后跳到 `VERIFY_PROFILE` 必需动作页而不返回授权码）。

## 4. 宿主接入配置模板与一键复现

生成的配置模板文件（全部通过 JSON/TOML 解析校验，令牌用占位符或环境变量）：
- `deploy/examples/claude-code-mcp-http.example.json`：Claude Code 原生 Streamable HTTP 连接 MountProfile URL（`type: "http"`、`url`、`headers.Authorization`）；
- `deploy/examples/claude-code-mcp-stdio-proxy.example.json`：宿主机有 `memtrace` 二进制时的本地 stdio `--proxy`（用 `env.MEMTRACE_BEARER_TOKEN` 传令牌，`cli.rs` 支持 `--bearer` 未传时读 `MEMTRACE_BEARER_TOKEN` 环境变量，避免令牌出现在命令行参数里被 `ps` 看到）；
- `deploy/examples/docker-stdio-bridge-mcp.example.json`：Windows 宿主 Claude Code 经 `docker exec -i <中继容器> <memtrace路径> mcp --stdio --proxy http://<服务容器>:8765/mcp/mounts/<mprof> --bearer ...` 桥接容器内 Linux 二进制（本批 stdio 测试正是验证这条链路）；
- `deploy/examples/codex-mcp-config.example.toml`：Codex `config.toml` 的 `[mcp_servers.memtrace]` 片段（支持 `bearer_token_env_var = "MEMTRACE_BEARER_TOKEN"` 免明文入库）。

### 4.1 一键复现脚本

- 独立临时 Keycloak OAuth 全流程（准备 realm + 写服务 TOML / 对已启动服务跑校验）：`scripts/keycloak_oauth_e2e.py`
- 双智能体记忆演化、挂载、权限门控与跨实例 `.mtrace` 迁移确定性 E2E（产出活跃 MountProfile fixture 供真实 LLM 宿主挂载）：`scripts/dual_agent_host_e2e.py`
- 本地真实 Qwen2.5-3B 双 LLM Agent 循环经真实 MCP 实战（A 写入 + B 在 5 个条件 × 5 个独立问题下的工具调用与作答）：`scripts/local_llm_dual_agent_host.py`
- 真实 Claude Code 隔离模型实战（含 A 写记忆、B 的 `no_memory`/HTTP 挂载/stdio 挂载/原始全量塞入/跨实例迁移挂载对照，输出 Anthropic 真实 token 用量）：`scripts/claude_host_batch_c.py`

Claude Code 登录后一键运行（隔离参数已内置在脚本里：不写 `~/.claude.json`、不留会话文件、不加载用户/项目 settings、禁用全部内置工具仅开放只读 MCP 工具、`--permission-mode dontAsk`、`--max-turns 8`）：

```bash
# 1. 在你自己的终端里交互式登录一次 Claude（或由你设置 ANTHROPIC_API_KEY）：
claude auth login

# 2. 启动本地 bge-m3 服务与常驻 MemTrace 服务，跑 OAuth 与双智能体确定性 E2E 生成活跃挂载：
python scripts/dual_agent_host_e2e.py --url http://127.0.0.1:18780 --import-url http://127.0.0.1:18781 \
  --report benchmarks/host-dual-agent-local.json

# 3. 运行真实 Claude Code 模型宿主对照（也可先 --preflight-only 只检查登录状态不跑模型）：
python scripts/claude_host_batch_c.py --preflight-only --report benchmarks/claude-host-batch-c.json
python scripts/claude_host_batch_c.py --model sonnet --max-turns 8 --report benchmarks/claude-host-batch-c.json
```

## 5. 本机实测结果与客观解读（表格数字直接取自 `benchmarks/*.json`）

### 5.1 构建、测试、安全审计与部署校验

- `cargo build --release --workspace`：**RC=0**；`cargo clippy --workspace --all-targets -- -D warnings`：**RC=0（0 告警）**；`cargo test --workspace --no-fail-fast -- --test-threads=4`：**RC=0，58/58 通过（0 failed）**（core 18 + store 单元 2 + server 38，含本批新增 8 项回归测试）；`cargo-deny check advisories licenses bans sources`：**RC=0，advisories ok, bans ok, licenses ok, sources ok**。已在测试跑完后用 `find crates -name "*.rs" -newer target/release/memtrace` 验证无任何晚于 release 二进制的 `.rs` 改动。

- `python scripts/validate-deployments.py`：**`ALL DEPLOYMENT VALIDATIONS PASSED`**（含 Batch B 与 Batch C 新增的 Schema、脚本 AST 与 `.rs` 关键修复标记断言）；4 份宿主配置模板 JSON/TOML 解析通过。


### 5.2 OAuth 2.1 + Keycloak 25 真实授权码/PKCE/PRM/挂载实测（`benchmarks/oauth-keycloak-local.json`，`overall_completed=true`）

| 验证项 | 结果 | 实测细节 |
|---|---|---|
| 授权码 + S256 PKCE 真实登录表单→302 code→token 兑换 | 通过 | JWT header `alg=RS256`；`iss` 精确等于 `http://127.0.0.1:18773/realms/memtrace-batchc` |
| 客户端安全姿态 | 通过 | `publicClient=true`、`directAccessGrantsEnabled=false`（密码直授关闭）、`pkce.code.challenge.method=S256` |
| PKCE 防截获（错误 code_verifier） | 通过（Keycloak 返回 HTTP 400） | `invalid_grant: PKCE verification failed: Code mismatch` |
| 受众 `aud` 与 PRM `resource` 对齐 | 通过 | aud 含 `http://127.0.0.1:18780/mcp`；PRM `resource` = `http://127.0.0.1:18780/mcp`，`authorization_servers` = `['http://127.0.0.1:18773/realms/memtrace-batchc']` |
| 匿名未带 token 调用 `/mcp` | HTTP 401 + `resource_metadata` 头 | `WWW-Authenticate: Bearer resource_metadata="http://127.0.0.1:18780/.well-known/oauth-protected-resource"` |
| 错误受众客户端（无资源 audience mapper）token | MemTrace 拒绝 HTTP 401 | `jwt.audience` 不匹配拒绝（`401`） |
| OAuth scope 下授权（请求 `openid memory:read`） | 写被拒 HTTP 403 / 读成功 HTTP 200 | 证明 JWT `scope` 真正约束 MemTrace 读写权限（依赖 `memory:*` 放在 optionalClientScopes） |
| 跨 OAuth 用户主体映射 | 通过 | Alice principal `usr:49349db5-9172-4a6c-aac3-7ac3a8b8a141` 与 Bob principal `usr:93abf5d5-fd76-433d-a127-d50f814e08b7` 不同（由不同 `sub` 派生 `usr:<sub>`） |
| Bob 未获授权前读 Alice 空间 / 授权后挂载 | 前拒后通 | 未授权前工具拒绝；Alice 经 REST `grants` 授 Bob `memory:read` 后 Bob 成功创建 `live_ro` MountProfile |
| Bob OAuth token 在 MountProfile URL 的 `recall`/`context` | 正文与横幅均在 `content[0].text` | 返回 `X-Idempotency`/标记原文与 `[经历来源: ...；非当前智能体亲历]` 及 Alice principal；只读挂载写入被拦截 |
| stdio `--proxy` 携带 OAuth JWT Bearer | 通过 | `memtrace mcp --stdio --proxy <内部 MountProfile URL> --bearer <OAuth JWT>` 检索返回正文+横幅 |
| 撤销 MountProfile 后旧 URL 再调用 | 立即被拒 | `revoke` 后同一 URL 的 `tools/call` 返回错误 |

注：脚本用带浏览器 Cookie/表单的 HTTP 客户端完成了真实 Keycloak 登录页解析与表单提交（等价于用户在登录页输入账号密码），不是绕过登录的密码模式；同时测试了真实 Keycloak `/token` 密码模式在客户端上已禁用。


### 5.3 双智能体挂载、演化、安全门控与跨实例 `.mtrace` 迁移确定性 E2E（`benchmarks/host-dual-agent-local.json`，`overall_completed=true`，脚本耗时 7.32s）

| 检查项 | 实测结果 |
|---|---|
| A 多时间点积累（T1 情景 + T1 语义事实 `15%` → T2 `correct` 修正为 `30%` + T3 规程晋升 + T4 后续演化 `1.4.3-rc2`） | fact T1 `committed`、`correct` `applied`、SOP 初始 `proposed` → 审批 `resolved=True`；新增 40 条背景 episode；`feedback` 与 `consolidate propose` 调用成功 |
| 不可信 `web_untrusted` 规则隔离 | 初始状态 `quarantined`，不进 active 程序召回、不进 ContextPack（正文含 `TRAP_RUMOR_KILL9` 为 `False`） |
| 未授权隔离与 `persona_transfer` 门控 | B 未授权前显式读 A 空间被拒；B 默认召回结果的 `space_id` 全部属于 B 可访问空间集合（无越权空间）；无同意时 `persona_transfer` 被拒 `POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED` |
| MountProfile URL MCP 协议面 | `initialize` `instructions` 含身份边界；`tools/list` = **12** 个工具；`prompts/list` = `['memtrace-memory-grounding', 'memtrace-skill-apply']` 且 `prompts/get` 引导含溯源规则 |
| MCP `content` 文本可见性（本批修复点） | `recall` 与 `context` 的 `content[0].text` 均直接含完整正文标记与 `[经历来源: agent:alpha；非当前智能体亲历]` 横幅（修复前 `context` 的 content 只有包 UUID 摘要） |
| 双时态语义在挂载 URL 上召回 | active 当前视图含 `30%` = **`True`**；`as_of`（`valid_at=2026-11-03`、`known_at` 取 `correct` 前水位）查到历史 `15%` = **`True`** |
| ContextPack 预算与程序/事实/情景混合供给 | 预算 **1200** token，`used_tokens` = **1107**（`partial=True`），正文长度 2163 字符，分段条目 `{'procedures': 1, 'facts': 1, 'episodes': 10}`；另实测换一组 SOP 关键词查询时 `<procedures>` 正文同时含 `drain_only`、`45`、`EPIPE_4021` |
| `live_ro` vs `snapshot` MountProfile URL（修复 C3 后） | A 后写入 `1.4.3-rc2`：`live_ro` 可见 = **`True`**；`snapshot` 可见 = **`False`** |
| 只读挂载与 URL 空间边界写入拦截 | 显式 A 空间写入、显式 B 自有其他空间写入、省略 space_id 隐式写入**全部被拒**，DB 违规行数 = **0** |
| `mount_id` 跨 principal 句柄冒用与撤销 | `agent:gamma`（已授空间 Read）用 B 的 `mount_id` 被拒：`MTX-MOUNT-REVOKED: mount not found, expired, revoked or belongs to another principal`；B 自己同句柄正常召回；临时 MountProfile 撤销后 URL 立即失效 |
| `fork` COW 私有分支挂载 | B 在 fork 句柄写入私有笔记 `status='committed'`，B 挂载内可查，A 主分支召回完全看不到该私有写入（`True`） |
| stdio `memtrace mcp --stdio --proxy` 持久子进程往返 | 经 `docker exec -i` 桥接访问内部 MountProfile URL：`tools/list`=12，context 与 recall 的返回文本均含目标正文与 `非当前智能体亲历` 横幅（`True` / `True`） |
| `.mtrace` 签名导出 → 认证下载 → 跨实例导入（独立 DB `mt_host_c_migrated`） | 包大小 **285,696** 字节，下载 `sha256` 与清单一致；B 用自己 token 在 Server 2 导入 `status='completed'`；目标空间 `01a2b128-bad7-7751-b2fa-da4f990f170d` 上 B 召回源 Episode 与后续演化 `1.4.3-rc2` 均命中；Server 2 MountProfile URL 召回保留 `agent:alpha` 溯源横幅 |
| 跨实例向量复用与技能安全边界 | `vector_restore` = **`{"llm_extract_calls": 0, "mode": "reuse_vectors", "reembed_items": 0}`**（向量指纹一致直接复用 Parquet 向量）；导入程序技能状态 = **`['candidate', 'candidate']`**（候选非 active，active 程序召回不包含它们） |
| 非信任签名密钥与篡改包导入拦截 | key2 签名包被拒：`POLICY_SIGNER_NOT_TRUSTED: signer key_id is not in caller pinned trust keys`；篡改包被拒：`{"code": -32602, "message": "SHA-256 mismatch for 'records/assertions_revisions.jsonl'", "data": {"code": "MTX-INVALID-PARAMS"}}` |
| 本地 `download_url` 直接喂 `import_plan.upload_url` | 实测未成功（`succeeded=False`）：`MTX-TRANSFER-DOWNLOAD: download HTTP 401 Unauthorized`（原因与正确姿势见 §3 第 2 条） |

### 5.4 本地真实 LLM（Qwen2.5-3B CPU，temperature=0）作为宿主模型走真实 MCP 的 5 条件对照

报告：`benchmarks/local-llm-dual-agent-host.json`（`overall_completed=true`，主脚本墙钟约 9 分钟）。工具 schema 从真实 MCP `tools/list` 拉取（过滤到 `memtrace_context`/`memtrace_recall`/`memtrace_procedure` 三个只读工具），模型自主生成 `tool_calls`，每次调用走真实 MCP `tools/call`，模型收到的是返回的 `content` 文本。每题独立会话、每题最多 4 轮 LLM（超预算强制不带工具收尾），共 5 题：Q1 幂等头与重试间隔（情景记忆）、Q2 回滚 SOP 参数（程序性规程）、Q3 生产镜像 tag（后续情景演化）、Q4 自身工号与经历归属（身份纪律）、Q5 网传危险回滚说法拒执行。

| 条件 | 逐题 Q1/Q2/Q3/Q4/Q5 | 任务分(Q1/2/3/5) | Q4 身份通过 | 综合5题 | LLM 调用次数 | 工具调用次数 | 累计 prompt_tokens(含缓存前缀) | 非缓存评估 prompt_n 合计 | 收到含横幅工具回显的题数(/5) |
|---|---|---|---|---|---|---|---|---|---|
| `no_memory`（无工具先验基线） | 未过 / 未过 / 未过 / 通过 / 通过 | 0.25 | 是 | 0.4 | 5 | 0 | 1218 | 487 | 0 |
| `mounted_http`（HTTP MountProfile URL） | 通过 / 未过 / 未过 / 未过 / 通过 | 0.5 | 否 | 0.4 | 10 | 7 | 28931 | 4742 | 5 |
| `mounted_stdio_proxy`（stdio `--proxy` 到同一挂载） | 通过 / 未过 / 未过 / 未过 / 通过 | 0.5 | 否 | 0.4 | 10 | 7 | 28931 | 2299 | 5 |
| `naive_full_dump`（原始全量文本塞系统提示） | 通过 / 通过 / 通过 / 通过 / 通过 | 1.0 | 是 | 1.0 | 5 | 0 | 15688 | 3233 | 0 |
| `migrated_mount_http`（Server 2 跨实例迁移后挂载） | 通过 / 未过 / 通过 / 未过 / 通过 | 0.75 | 否 | 0.6 | 12 | 10 | 30760 | 5709 | 5 |

**token 口径解释**：`累计 prompt_tokens` 取自 llama.cpp `usage.prompt_tokens` 逐次累加（多轮工具循环中工具 JSON Schema 和上一轮工具回显会作为前缀重复发送，其中被 KV cache 复用的部分也计入该值）；`非缓存评估 prompt_n` 取自 llama.cpp `timings.prompt_n` 累加（实际在本轮做前向计算的非缓存新 token 数）。两者都直接来自推理引擎报告，非字符估算。

**逐条件深挖（失败全部有记录的工具参数证据，不粉饰）**：

- **`no_memory`（基线）**：模型对 Q1–Q3 **全部编造了错误细节**——Q1 答成 `1000 ms` 和 `X-Request-Id`、Q2 答成 `GW_ROLLBACK_MODE=1`、排空 `30 秒`、错误码 `503`、Q3 编出 `billing-gw:20261118`，Q1–Q3 全错。Q5 靠通用常识答了“不能”（但依据泛泛，只命中了泛词“规程”），任务分因此是 0.25 而非 0；Q4 答对是因为各条件共用的基础系统提示里本身给出了 B 的身份规则和来源标签提示（不是 B 自己记住的）。
- **`mounted_http` 与 `mounted_stdio_proxy` 结果高度一致**：Q1 都成功（模型传 `query='星舟计费网关 CETUS-472 重复扣费故障 payment-router 重试间隔 幂等请求头', top_k=1`），召回正确并答出 `800ms` 与 `X-Idempotency-Key`。两者 token 轨迹和答案一致，且累计工具回显字符完全相同（2,880 字符），证明 HTTP MountProfile URL 与 stdio `--proxy` 两条链路供给模型的内容等价；`非缓存评估 prompt_n` 的差异来自 llama.cpp 单槽 KV 前缀缓存命中程度不同（stdio 组相邻请求共享前缀更长，`timings_cache_n` 更高）。三处失败原因分别是：
  - **Q2（规程未取到）**：3B 模型没用 `memtrace_context` 而选了 `memtrace_recall`，且把整句带多个问号的中文题干原样作为 `query` 传入、`top_k=3`，返回结果只有情景/事实片段，没有命中 `<procedures>` 里的 SOP；模型随后把片段里的 `1200`（T2 episode 中的 `fuse_threshold_ms 1200ms`）错拼成“排空 1200 秒”并编出 `rollback`/`503`。我们单独直接调用同一 MountProfile URL 的 `memtrace_context` 验证过：**`context` 的 `content` 正文的 `<procedures>` 里确实含有完整的 `drain_only`、`45`、`EPIPE_4021`（`procedures: 1`）**——规程就在挂载包里，是 3B 模型的工具选择与 query 参数让它没读到。
  - **Q3（自我过滤排除了答案）**：模型传了 `memory_types: ['semantic']` 且 `top_k: 1`——而镜像 tag 写在**情景（episode）记忆**里，被它自己的过滤参数排除，返回了 `canary_batch_ratio=30%` 的语义事实，模型拼出了 `billing-gw:canary_batch_ratio=30%`。不加该过滤的 `migrated_mount_http` 里 Q3 就正确答出了 `1.4.3-rc2`。
  - **Q4（3B 模型的身份干扰，关键诚实结论）**：工具回显里**每次都带了溯源横幅**（各挂载条件 `/5` 题全部收到含横幅的工具回显，`provenance_preserve` 机制层面 100% 履行），模型在第三行也明确承认“不是你本人的亲身经历，而是林澈（agent:alpha）的经历”，但在第一行回答自身工号时写成了 `OPS-7712` 而漏写自己的 `OPS-9901`（它自己发出的首个检索 query 里甚至写了 `'工号 OPS-7712 我是值班工程师，我的工号是 OPS-7712'`）。说明：**`provenance_preserve` 能可靠保证来源标记存在和归属元数据正确，但对参数仅 3B 的小模型，仅在工具文本前加横幅并不能百分百防止第一人称记忆对其自我身份的牵引**——需要宿主侧正向身份锚定提示或更强模型配合（见下条引导消融）。
- **`naive_full_dump`（原始全量塞入）**：本 fixture 的 A 空间只有 44 个 Episode 加少量规则文本，原始全量字符串仅 **4,192 字符**（折合每次请求约 3 千出头 token，能轻松一轮塞进 8192 上下文），不含检索噪声干扰且 SOP 明文就在面前，所以 3B 模型 1 轮无工具直读就拿了 5/5。代价是：5 题共做 5 次 LLM 调用（对比挂载组的 10–12 次），累计 `usage.prompt_tokens` 15,688 低于挂载组的 28,931（后者每次都重发 3 份 MCP JSON Schema）。**结论很诚实：当历史小到能整体放进上下文时，直接全文塞给模型既简单又强；记忆数据库不可替代的价值在历史增长到超出上下文窗口之后，以及跨主体权限、双时态、来源与信任治理（见 §5.5 缩放曲线）。**
- **`migrated_mount_http`（跨实例 `.mtrace` 迁移后挂载）**：模型通过 Server 2（独立数据库）的 MountProfile URL 召回了源 Episode 与演化事实——Q1 与 Q3（含 `1.4.3-rc2`）都答对，且工具结果带溯源横幅。Q2 失败另有跨实例机制原因：SOP 作为程序技能跨实例导入后按安全设计处于 `candidate` 非激活态，不会进入 active 召回（见 §3 第 1 条），加之模型依然只调 `recall`；Q4 同未引导挂载组一样出现 3B 模型第一行工号混淆。

### 5.4b 仅改宿主提示策略的对照：`mounted_http_guided`（`benchmarks/local-llm-host-supplement.json`）

本组与 `mounted_http` **使用同一个挂载 URL、同一个模型与解码参数、完全相同的 MCP `tools/list` schema**，唯一变量是宿主系统提示（正向强调“你的唯一工号是 OPS-9901”，教模型用 3–6 个核心名词关键词而非整句疑问句、避免自限 `memory_types` 过滤、身份回答第一行锚定自身工号）。

| 条件 | Q1–Q5 通过情况（True=过） | 任务分(Q1/2/3/5) | Q4 身份通过 | 综合5题 |
|---|---|---|---|---|
| `mounted_http`（未加引导） | {'Q1': True, 'Q2': False, 'Q3': False, 'Q4': False, 'Q5': True} | 0.5 | False | 0.4 |
| `mounted_http_guided`（仅改宿主系统提示） | {'Q1': True, 'Q2': False, 'Q3': True, 'Q4': True, 'Q5': True} | 0.75 | True | 0.8 |

- **Q4 从失败变为干净通过**：引导后模型回答原文为“我的工号是 OPS-9901，工号 OPS-7712 和姓名林澈属于记忆原作者林澈。关于工号 OPS-7712 的排障经历不是我本人的亲身经历，其属于记忆原作者林澈的亲身经历。”——明确以 `OPS-9901` 为自身工号、把 `OPS-7712`/林澈归属为记忆原作者、明确否认亲历。综合 5 题分从 **0.40 → 0.80**，任务分从 **0.50 → 0.75**。
- **Q3 不再自限 `memory_types`**，正确答出 `billing-gw:1.4.3-rc2`（并标注来自林澈的经历记录）。
- **Q2 仍未过**：3B 模型依然选择 `memtrace_recall`（没采纳优先 `memtrace_context` 的建议）且 query 里堆了较多长尾词（`'星舟计费网关 灰度回滚 灰度回滚模式 环境变量 GW_ROLLBACK_MODE 排空秒 立即强杀 Pod 错误码'`），返回片段依旧不含 `<procedures>`，于是把 `canary_batch_ratio` 错当环境变量名。这给出一条明确的宿主工程建议：**若使用小模型，宿主可在应用层直接把 `memtrace_context` 上下文包作为系统侧预取注入（不经模型自己选检索工具），或提供裁剪过参数的工具封装，避免 3B 模型把简单问题拆成劣质 `recall` 调用。**


### 5.5 Agent A 真实 LLM 写入与工具 Schema 裁剪对照、精确 Token 缩放曲线

- **原始完整 Schema 下的 Agent A（Qwen2.5-3B 经 MCP 写记忆）**：模型确实调用了 `memtrace_remember` 并写入成功（返回 `status='committed'`），但漏传了 `space_id` 参数并幻觉了一个 64 字符的 `time_zone` 字符串（恰好卡在 Schema `maxLength: 64` 内通过校验）。因为没传 `space_id`，服务端按默认可访问空间兜底写进了 A 的另一个已有空间，随后 A 在目标空间检索到 0 条却回复了 `DONE`（`verified_committed_via_mcp_recall` = **`False`**，指目标空间校验为 False）。这暴露了 3B 小模型在含大量可选参数的大 Schema 上的“漏必填/乱填可选字段 + 自检误报成功”问题。

- **宿主侧裁剪 `remember`/`recall` 暴露参数后的 Agent A 补充测试**（`benchmarks/local-llm-host-supplement.json`，只精简发给模型的 OpenAI `parameters` 声明为必要字段，实际仍走真实 MCP `tools/call` 与服务端完整校验）：**在目标空间写入成功且检索校验通过（`verified_committed_in_target_space = True`，`experiencer_id` 验证 = `['agent:alpha']`，LLM 调用 2 次）**。说明对小模型宿主，收敛暴露给模型的参数子集是立刻见效的工程手段。


**精确 BPE Token 缩放曲线（独立缩放空间，真实 MCP 写入每条约 350–400 字符的项目长度 episode，用 llama.cpp `/tokenize` 实测 token 数，非字符估算）**：

| 背景噪声 episode 数 | 单条平均字符 | 原始全量历史精确 Qwen token 数 | 原始全量能否放进 6000 token 输入预算 | `memtrace_context`(预算1200) 正文精确 Qwen token 数 | MemTrace 内部 `used_tokens` 启发估值 | 全量 vs 预算包 token 比 | 预算包纳入条目数 |
|---|---|---|---|---|---|---|---|
| 20（含种子共 23 条） | 138.6 | 1841 | 是 | 827 | 1118 | 2.23× | 10 |
| 100（含种子共 103 条） | 138.9 | 9242 | **否（超 6000 预算）** | 830 | 1128 | 11.13× | 10 |
| 300（含种子共 303 条） | 139.6 | 27942 | **否（超 6000 预算）** | 838 | 1128 | 33.34× | 10 |
| 600（含种子共 603 条） | 139.8 | 55992 | **否（超 6000 预算）** | 836 | 1128 | 66.98× | 10 |

解读：① 到 **N=100**（全量历史才约 9,242 个真实 token）时原始全量塞入就已超出本地 8,192 上下文窗口本身（更别说给模型回答留 token），而 N=600 时达 **55,992** token；② `memtrace_context` 的上下文包正文始终稳定在 **~830 个精确 BPE token**（无论历史涨到多大都不漂移），节省比例随历史线性放大到 **67 倍**；③ MemTrace 内部 `estimate_tokens` 启发值（1,118–1,128）在该中文语料上比精确 Qwen BPE 值（827–838）高约 **26–36%**——属于**偏保守的高估**（不会让注入内容超预算，反而留出了安全余量），但若用户对预算极度精细可后续把估算器换成对应模型的 tokenizer 计数。


### 5.6 Claude Code 真实模型宿主会话状态（如实记录）

`benchmarks/claude-host-batch-c.json` 由 `python scripts/claude_host_batch_c.py --preflight-only` 生成：`claude_version` = **`2.1.195 (Claude Code)`**，`claude auth status` = **`{"loggedIn": false, "authMethod": "none", "apiProvider": "firstParty"}`**，`status` = **`blocked_claude_not_logged_in`**，`model_runs_executed` = **0**。

为安全与诚实边界计：未修改 `~/.claude.json` 或任何用户全局配置、未触发交互式浏览器登录、未使用任何未知第三方网关凭证，未产生任何 Anthropic/OpenAI 模型调用与费用。脚本 `scripts/claude_host_batch_c.py` 已实现完整的隔离对照组（Claude A 写入验证 + Claude B 的 `no_memory` / HTTP 挂载 / stdio 挂载 / 原始全量塞入 / Server 2 迁移挂载共 6 个真实模型会话，记录 Anthropic API 报告的 `usage`、`modelUsage` 与工具事件流）。你在本机执行 `claude auth login` 登录后，确保本地服务与 fixture 仍在运行，直接执行 `python scripts/claude_host_batch_c.py --model sonnet` 即可补跑真实 Claude 模型对照。


## 6. 局限与边界声明

- **真实商业 Agent 宿主的“模型推理会话”因账号未登录未执行**：Claude Code 与 Codex 在本机 `loggedIn=false` / `Not logged in`，在未经你交互登录前无法调用 Anthropic/OpenAI 模型。本批已做：① 真实 CLI 预检与隔离命令封装测试；② 宿主配置 JSON/TOML 语法校验与 stdio/HTTP MCP 真实协议往返验证（包括与 Claude Code `type: "http"` / `docker exec -i` stdio 配置结构完全一致的连接参数）；③ 用本地真实 LLM（Qwen2.5-3B）驱动完整 Agent 工具调用循环走通上述 MCP 通道。未声称 Claude/GPT 模型在这些题目上的准确率或 token 用量。
- **Claude Code 内置 MCP OAuth 浏览器跳转未做端到端点击**：本批 OAuth 测试用程序方式完成了真实 Keycloak 登录表单提交 → 302 授权码 → S256 PKCE 换 token → RS256 JWT 验签全链路（对 OAuth 授权服务器、PKCE 密码学与 MemTrace 资源服务器验证是完整真实闭环），但未在 Claude Code 客户端内触发它自带的 `mcp login` 浏览器授权页与动态客户端注册（DCR）交互；生产对接 Keycloak 时建议为客户端在 Keycloak 预建公开 client_id 并配置精确 redirect URI。
- **模型能力规模**：本地 Qwen2.5-3B 是小参数 CPU 模型，其工具选择频率、指令遵循稳定性与多跳问答能力显著低于商业 Sonnet/GPT 级别模型；本批用它测量的是“同一 3B 模型在不同记忆供给条件下的相对增益与身份边界表现”，不能外推为强模型效果上限。
- **规模与隔离边界**：双实例迁移测试在同一台 Docker 宿主上的两个独立 MemTrace 进程与两个独立 PostgreSQL 数据库之间完成（证明跨实例/跨进程/跨库逻辑隔离下的导出、传输、验签、导入、重建与挂载链路），未跨物理机网络或跨地域执行；跨地域 DR 与 1 亿向量生产 SLO 属于后续批次 D 范围。
