# ADR-006：`.mtrace` v1 逻辑格式、信任签名与原子 staging 导入

- 状态：Accepted
- 日期：2026-12-24

## 背景

记忆迁移需要跨机器、跨版本、跨存储甚至离线隔离网络进行，且不能重建记忆时再次付出昂贵的 LLM 抽取成本或丢失双时态/分支/证据。Mem0 在 2026-12 仍有“版本化、与向量库无关的导入导出框架”开放 issue（[#8221](https://github.com/mem0ai/mem0/issues/8221)）；MemOS `GeneralMemCube` 源码要求 `config.model_schema` 完全相等再走后端私有目录 `dump/load`，无法跨后端通用迁移。

## 决策

### 1. 逻辑记录格式与打包

- 格式与存储引擎解耦：JSONL UTF-8 记录（可外层 zstd 压缩；仓库测试夹具为便于审阅存未压缩 `.jsonl`，manifest 的 `uncompressed_bytes` 在未压缩存储时等于文件字节数）+ Parquet（Arrow）向量 + 内容寻址 Blob（`blobs/sha256/<hex>`）+ `mtrace-manifest.json` + `checksums.sha256` + `signatures/`。
- 本地载体为流式 POSIX tar（扩展名 `.mtrace`）或目录；可映射为 **OCI 1.1 Artifact** 推送到 Harbor/ECR/GHCR（config media type `application/vnd.memtrace.config.v1+json`，records/vectors/blobs 为 layers，复用 `blobs/sha256` 去重与断点拉取、`oras` 与 cosign 生态）。
- 反归档攻击：读取端按 manifest 白名单流式读取，**绝不解压落盘到任意路径**；拒绝绝对路径、反斜杠、盘符冒号、空段、`.`/`..` 段；限制文件数、单文件与总解压字节、记录大小。Schema 的 path pattern 拦截首段点后缀穿越（如 `records/../../x`），内层 `..`（如 `records/sub/../../x`）由领域规则 `MT-PKG-PATH-001` 拦截（契约测试专门区分这两层）。
- **向前兼容与 `required_features`**：`.mtrace` manifest 和顶层 record 对象不设置 `additionalProperties:false`，未知可选字段由旧 reader 忽略；任何破坏性或语义必需扩展必须列入 manifest `required_features`，reader 遇到不认识的 `required_features` 必须拒绝。安全关键嵌套结构（条件 AST、Workflow 步骤）例外采用封闭 Schema，未知算子/步骤类型一律拒绝。

### 2. JCS 与哈希边界（避免跨语言浮点/数字格式歧义）

- 签名对象：`mtrace-manifest.json` 解析后的 RFC 8785 JCS 规范化 UTF-8 字节（manifest 本身可为可读缩进 JSON；`checksums.sha256` 哈希实际落盘文件字节，签名验证哈希 JCS 字节，两者职责分离）。
- **JCS 数字安全约束**：manifest 内所有整数必须在 IEEE-754 安全范围 `[-2^53+1, 2^53-1]`，Schema 对字节/行数加了 `maximum: 9007199254740991`；**JCS 签名输入禁止浮点数**。记录里的浮点字段（如 `confidence`）通过所属文件原始字节的 SHA-256 保护，不需要对浮点记录重序列化做 JCS。解析 JSON 必须拒绝 `NaN/Infinity` 非 RFC 8259 常量。
- **键排序陷阱**：RFC 8785 要求所有键按 **UTF-16 code units** 字典序排序（非 BMP 代理项区键排在 `U+E000` 前），且 JS 普通对象会把数字下标键自动按数值提前——因此 JS 实现必须手动拼接对象字符串而不能先构造排序对象再 `JSON.stringify(obj)`。本仓库 `canonical-vectors.json` 由 Python 独立序列化与 Node 手动序列化双向比对生成，覆盖 UTF-16 代理项顺序、数字样式字符串键与控制字符转义。
- `scope_hash` = `"sha256:" + hex(SHA256(JCS(scope 对象)))`；`assertionRevision` 的领域校验 `MT-HASH-SCOPE-001` 独立重算。
- 向量模型指纹 `fingerprint_sha256` = `sha_tag(JCS(["memtrace-embed-fp-v1", provider, model_name, model_revision_digest, dim, distance_metric, normalization, text_preprocessing_id]))`。只有指纹完全一致才允许直接复用向量。

### 3. 完整性、签名与信任根

- 每个 `files[]` 项记录相对路径、SHA-256、字节数、行数（记录文件）或 null（blob）；校验器检查唯一路径、文件存在、字节数与 SHA-256 完全一致、JSONL 行数一致。
- `checksums.sha256` 包含 `mtrace-manifest.json` 和全部 `files[]` 文件的实际字节 SHA-256。
- Ed25519 分离签名：`signatures/manifest.sig` 是对 **JCS(manifest)** 字节的签名；`key_id` 为公钥 SPKI DER 的 `"sha256:<hex>"`。
  - `public_key_pem` 嵌入 manifest 仅用于离线验签与计算公钥指纹，**不自动构成信任**。
  - 导入信任策略要求公钥指纹在调用方的 TOFU 已固定指纹集合或组织 allowlist 内，且必须验签通过；策略默认拒绝 `signature.type='none'`（仅在本地显式 `allow_unsigned` 开发开关下可放宽）。嵌入公钥但攻击者自签的包因 `key_id` 不在 pinned 集合被 `POLICY_SIGNER_NOT_TRUSTED` 拒绝（契约测试覆盖）。
- 离线敏感包支持按接收者公钥 HPKE/age 信封加密（`encryption.scheme`），不能只靠 HTTPS 传裸包。

### 4. 导入语义：不重跑 LLM、ID 稳定映射、原子发布

1. 两阶段入口：`import_plan`（默认 `dry_run` 产出持久 `ImportPlan`、统计、实体/本体冲突预览、工具绑定报告、向量策略与 `plan_hash`）→ 人工/策略批准后 `import(action="import", import_plan_id, plan_hash, dry_run=false)`。Schema 强制非 dry-run `import` 必须携带 `import_plan_id` 与 `plan_hash`。
2. 逻辑恢复**绝不调用 LLM 重新抽取**。向量按 `fingerprint_sha256` 与 `vectors_present` 决定：`reuse_vectors` 或 `reembed_only`，两条路径 `llm_extract_calls` 恒为 0（契约测试覆盖模型 revision 不同与向量缺失两种重嵌场景）。
3. ID 重映射与幂等：
   - 导入到 `new_space` 或 `into_new_branch` 时默认生成新的目标 `space_id`/分支 ID（DR 原地恢复除外），避免与既有空间主键冲突。
   - 目标库持久化 `origin_identity_map(tenant_id, origin_namespace, source_space_id, source_id -> target_id)`；同一来源逻辑 ID 在后续增量包、重叠边界记录或崩溃重放中**复用同一 `target_id`**，不会因为重新导入生成重复逻辑实体/事实。
4. 跨信任域技能导入安全：非用户显式 pin/批准的导入技能不落 `active`（源为 `active` 时落 `candidate` 待审批）；但**源为 `quarantined`/`rejected`/`deprecated` 时保留原状态**（不得洗成 `candidate`），且派生来源 Episode 在目标库含已擦除墓碑或缺失的技能强制落 `quarantined`（`imported_procedure_status` 统一裁决，保留来源状态元数据供审查）。
5. **原子 staging 可见性（已用真库证明）**：
   - 记录先分批写入不可变表（`episodes` / `assertion_revisions`）并带 `import_batch_id`，但**不插入 `branch_assertion_events` 可见性事件**。查询只通过 `memtrace_visible_assertions`（按分支事件解析）读取，因此即使 staging 事务已提交，读者也完全看不到未发布数据。
   - 所有批次完成且向量/索引准备达到声明水位后，在一个目标分片本地事务内：验证批次完整、`plan_hash` 与目标分支 `head_local_seq` CAS 未变 → 插入全部目标分支事件（共享该导入 commit 的 `event_seq`）→ 更新 `import_batches.state='published'` 与分支 `head_local_seq` → 写 `change_log` 与审计 → COMMIT。
   - 失败回滚不产生可见部分；已提交 staging 由后台按未引用宽限期 GC。已成功发布需撤销时通过追加补偿 `revert` commit 完成。
6. 冲突策略：`into_new_space / into_new_branch`（默认）/ `skip / keep_scoped_both / supersede_by_policy / fail_on_conflict`。身份策略默认 `provenance_preserve`；`persona_transfer` 在 manifest 中强制要求显式 `identity_mapping` 并在运行时要求明确授权（否则 `POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED`）。导出时对被省略/脱敏内容给出 `redaction_loss_report.json` 与清单计数。

### 5. 外部系统适配边界

对 Mem0/Graphiti/Letta 专库适配器统一返回 `capability matrix + redaction/loss report`，明确区分逻辑可表达字段与目标 API 不支持字段；不承诺把纯文本 API 往返宣称为双时态图无损迁移。首期确认的四种 MemTrace 原生迁移形态（实时挂载、Fork、Overlay、`.mtrace`）全部原生完整实现。

## 真包与真库验证证据

- `spec/examples/bundle-valid/` 是真实可读取的完整 `.mtrace` 目录：17 个 manifest 跟踪文件（14 个 JSONL 记录文件 + 3 个 Blob）路径、字节数、SHA-256、行数与 `checksums.sha256` 全部一致；68 条记录覆盖全部 14 个记录 Schema 并通过所有领域规则。
- Node `crypto.verify` 验证真实 Ed25519 签名通过；篡改 manifest 任一字段或签名最后一个字节均验签失败；`key_id` 与 SPKI SHA-256 一致且通过 pinned trust policy 检查。
- PG 17.10 真库测试：已提交但未挂接分支事件的 staging 修订对分支查询不可见；发布事务中人为在 5 条事件插入之间加 sleep 并并发高频轮询，读者只观测到 `{0, 5}` 两种计数，从未出现 1–4 的部分状态。
