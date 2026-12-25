# MemTrace v1 契约测试夹具与规则说明

本目录是 MemTrace 逻辑迁移格式（`.mtrace` v1）与 MCP 工具的**可执行规范样例**。未来 Rust 实现应当把这些文件作为 Golden Conformance Tests：不需要调用任何 Python 代码，只需按本文规则读取夹具并得到相同判定与错误码。

## 1. 目录与文件索引

- Schema 文件（位于 [`../jsonschema/`](../jsonschema/)，均声明 `$schema: https://json-schema.org/draft/2020-12/schema`，含 HTTPS 规范 `$id`，跨文件 `$ref` 通过 `$id` 离线解析）：
  - [`common.schema.json`](../jsonschema/common.schema.json)：`$defs` 公共 ID/时间/枚举类型。
  - [`mtrace-manifest.schema.json`](../jsonschema/mtrace-manifest.schema.json)：`.mtrace` 根清单。
  - [`mtrace-records.schema.json`](../jsonschema/mtrace-records.schema.json)：`$defs` 下 14 种记录类型 + 条件 AST / 工作流嵌套结构。
  - [`mcp-tools.schema.json`](../jsonschema/mcp-tools.schema.json)：`x-memtrace-tools` 字段提供 12 个工具名到输入/输出 `$defs` 指针的映射（24 个定义）。
- [`canonical-vectors.json`](canonical-vectors.json)：RFC 8785 JCS 规范化字符串与 SHA-256 测试向量。
- `bundle-valid/`：一个完整、内部一致、带真实 Ed25519 签名的迷你 `.mtrace` 包（目录形态）。
  - [`bundle-valid/mtrace-manifest.json`](bundle-valid/mtrace-manifest.json)
  - `bundle-valid/records/*.jsonl`：14 个记录文件（每种记录 Schema 至少一条实例）。
  - `bundle-valid/blobs/sha256/<hex>`：内容寻址 Blob（`SKILL.md`、参考文件、JSON 工具轨迹 Blob）。
  - `bundle-valid/checksums.sha256`：对存储文件原始字节的标准 `sha256sum` 风格清单（含 `mtrace-manifest.json`）。
  - `bundle-valid/signatures/manifest.sig`：对 `JCS(manifest)` UTF-8 字节的 Ed25519 分离签名。
- [`mcp-tools-valid.json`](mcp-tools-valid.json)：全部 12 个 MCP 工具的 `{tool, input, output}` 正例。
- [`schema-invalid-cases.json`](schema-invalid-cases.json)：14 个负例，每个给出已通过校验的 `base` 和 RFC 6902 `patch`。校验方式：**先验证 `base` 通过对应 Schema，再应用 `patch` 并验证结果失败**。
- [`domain-scenarios.json`](domain-scenarios.json)：领域层正反场景、期望结果与信任策略固定密钥。

## 2. 本次交付已实际运行的验证结果

验证环境（2026-12-24，Windows 本机）：

- Python `3.13.13`，`jsonschema 4.26.0`（`Draft202012Validator` + `FormatChecker()` **开启 `format` 断言**），`referencing.Registry` 离线解析全部 `$id`；解析 JSON 时用 `parse_constant` 拒绝 `NaN/Infinity`。
- Node `v24.9.0`（内置 `crypto` Ed25519 签名/验签与独立 JCS 实现）。
- PostgreSQL 验证在一次性容器 `postgres:17`（PostgreSQL `17.10`）+ `pgvector 0.8.7` + `pg_textsearch 1.4.0` + `pgcrypto` + `btree_gist` 上执行 [`../../migrations/0001_initial_draft.sql`](../../migrations/0001_initial_draft.sql)；`pglast 8.9` 另做全文件语法解析。临时容器、镜像文件与临时脚本均已清理。

通过的检查汇总：

| 检查项 | 结果 |
|---|---|
| 4 个 Schema 元模式校验（`check_schema`） | 4/4 通过 |
| JCS 测试向量 Python 独立实现 vs Node 独立实现逐字节一致 | 6/6 通过（含 UTF-16 代理项键顺序、数字样式字符串键、控制字符与 U+2028） |
| `bundle-valid` 文件路径、字节数、SHA-256、JSONL 行数、`checksums.sha256` | 17 个 manifest 跟踪文件全部一致 |
| 公钥 `key_id == "sha256:" + sha256(SPKI DER)`、pinned trust policy | 通过；非 pinned key 与 unsigned 包按策略拒绝 |
| Ed25519 验签（正例 1 + 篡改 manifest 1 + 篡改签名 1） | 结果严格为 `[true, false, false]` |
| Bundle JSONL 记录 Schema + 领域规则正例校验 | 68 条全部 0 错误，覆盖 14/14 记录 `$defs` |
| 跨记录不变量（slot 元数据一致、分支历史区间不重叠） | 通过 |
| 12 个 MCP 工具输入与输出正例 | 12/12 工具、24/24 `$defs` 通过 |
| Schema 负例（base 通过 → patch 后失败） | 14/14 通过 |
| 领域边界负例（base 和 patch **Schema 都通过**，领域校验返回唯一预期 `MT-*` 错误码） | 9/9 通过 |
| 线格式分支区间历史 + 双时态点查询 | 6/6 期望一致 |
| 谓词冲突关系矩阵 / 身份渲染 / 增量 ID 映射 / 向量复用与重嵌 / 反馈去重 / 三方合并 / 清洗 / 策略与信任门 | 全部与期望精确一致 |
| 核心 PG DDL 在全新 PG 17.10 实例执行与行为测试 | `COMMIT` 成功，37/37 行为测试通过，`pglast` 解析 111 条顶层语句 |

## 3. 哈希、JCS 与签名的精确规则

### 3.1 JCS 规则

- 仅对 **`mtrace-manifest.json` 解析后的对象**做 RFC 8785 JCS 用于签名；manifest 中的数字**只能是安全整数**（`abs(n) <= 9007199254740991`），禁止浮点进入签名输入。
- 键排序按 **UTF-16 code units** 字典序（Python 等价 `key.encode('utf-16-be')` 字节序；Node 字符串默认 `<`/`sort()` 顺序）。
- 对象必须手动拼接为 `JSON.stringify(key) + ':' + value` 形式，**不能先构造 JS 普通对象再 `JSON.stringify(obj)`**（否则数字样式键如 `"10"` 会被 JS 引擎按整数下标排到 `"2"` 前，违反 JCS）。
- 记录里的浮点业务字段（`confidence` 等）不进入 JCS；它们的完整性由所属 JSONL 文件的原始字节 SHA-256 保护。

### 3.2 公式汇总

- `sha_tag(bytes)` = 字符串 `"sha256:" + lowercase_hex(SHA256(bytes))`。
- `scope_hash` = `sha_tag(JCS(assertion.scope))`（`MT-HASH-SCOPE-001`）。
- `embedding fingerprint_sha256` = `sha_tag(JCS(["memtrace-embed-fp-v1", provider, model_name, model_revision_digest, dim, distance_metric, normalization, text_preprocessing_id]))`。
- Ed25519 签名输入 = `JCS(manifest)` 的 UTF-8 字节；签名对象 `key_id` = `"sha256:" + lowercase_hex(SHA256(SPKI_DER_bytes))`（PEM 去头尾和空白后 base64 解码即 SPKI DER）。
- `checksums.sha256` 中的 `mtrace-manifest.json` 哈希针对**磁盘上实际 manifest 文件字节**，不是 JCS 字节（职责分离：验签用规范 JCS，防文件字节损坏用 sha256sum 清单）。
- `evidenceLink` 的 `span_start/span_end` 是原始 Episode 正文的 **UTF-8 字节偏移**（半开区间 `[start, end)`），不是 Unicode 字符下标；验证方式是对 `inline_text.encode('utf-8')[start:end]` 求 `sha_tag` 并与 `quote_sha256` 比较。

### 3.3 信任门（`import_trust_gate`）

1. `signature.type == "none"`：仅当调用方显式 `allow_unsigned=True` 时返回 `ACCEPT_UNSIGNED`，否则 `(False, "POLICY_UNSIGNED_REJECTED")`。
2. 已签名但 `key_id` 不在调用方 pinned key allowlist：返回 `(False, "POLICY_SIGNER_NOT_TRUSTED")`（即使包内自带公钥能自圆其说地验签通过也不信任）。
3. 指纹在 pinned 集合且 Ed25519 对 `JCS(manifest)` 验签为真：返回 `(True, "ACCEPT_TRUSTED_SIGNATURE")`。

## 4. 向前兼容与 Schema/领域分层原则

- **顶层 `.mtrace` 兼容**：manifest 和顶层 record 对象允许未知可选字段（不设置 `additionalProperties:false`），reader 忽略不认识的字段；不认识的 `manifest.required_features` 必须拒绝。安全关键的嵌套条件 AST 和 Workflow 步骤采用封闭 Schema（`additionalProperties:false` + 固定 `op/type` 枚举），未知算子/步骤立即拒绝。
- **Schema 层负责**：类型、必填/互斥字段（含 Episode 非擦除必须有 `content`+`content_sha256`、擦除时二者均不得出现；分支历史撤回行 `revision_id` 必须为 null、非撤回必须 UUID；`persona_transfer` 必须带 `identity_mapping`；非 dry-run 导入必须带 `import_plan_id`/`plan_hash`）、正则格式、数值范围、枚举、封闭 AST/步骤类型、`additionalProperties`（MCP 工具输入输出）。
- **领域层负责**：跨字段大小比较（区间起点 < 终点）、跨记录引用与一致性（`assertion_id` 归属、槽位元数据一致）、哈希重算（`scope_hash`、证据字节片段）、图拓扑（环/终止可达性）、AST 预算深度、包内文件与技能清单的交叉核对、权限与状态晋升策略。下面规则表给出了明确编号，避免把领域规则误当成 Schema 能表达的约束。

## 5. `record_type` 与 Schema `$defs` 映射

| 文件 | `record_type` | `$defs` 名 |
|---|---|---|
| `spaces.jsonl` | `space` | `spaceRecord` |
| `branches.jsonl` | `branch` | `branchRecord` |
| `commits.jsonl` | `commit` | `commitRecord` |
| `predicates.jsonl` | `predicate_def` | `predicateDef` |
| `entities.jsonl` | `entity` | `entityRecord` |
| `episodes.jsonl` | `episode` | `episodeRecord` |
| `assertions_revisions.jsonl` | `assertion_revision` | `assertionRevision` |
| `evidence_links.jsonl` | `evidence_link` | `evidenceLink` |
| `revision_links.jsonl` | `revision_link` | `revisionLink` |
| `branch_history.jsonl` | `branch_history_entry` | `branchHistoryEntry` |
| `observations.jsonl` | `observation_revision` | `observationRevision` |
| `procedures.jsonl` | `procedure_version` | `procedureVersion` |
| `context_blocks.jsonl` | `context_block` | `contextBlock` |
| `origin_identity_map.jsonl` | `origin_identity_map_entry` | `originIdentityMapEntry` |

SQL 字段对照（与 [`../../migrations/0001_initial_draft.sql`](../../migrations/0001_initial_draft.sql) 一致）：

- `predicateDef.name` ↔ `predicate_defs.predicate_id`；`assertionRevision.status` ↔ `assertion_revisions.initial_status`。
- `episode.content` 为 `{"inline_text"|"inline_json": ...}` 时存入 `episodes.content jsonb`（保留外层 wrapper），`episodes.blob_sha256` 为 NULL；为 `blob_sha256` 时存 `episodes.blob_sha256` 与 `blob_bytes`，`episodes.content` 为 NULL。
- 内部存储是只追加事件表 `branch_assertion_events`（`event_seq` = 分支 `local_seq`，撤回行 `revision_id=NULL`）；线格式 `branch_history.jsonl` 是**分支本地覆盖的闭区间段**（不含继承行的重复拷贝）。导出折叠 SQL（窗口按 `(tenant_id, space_id, branch_id, assertion_id ORDER BY event_seq)`）：
  - `local_seq_from = event_seq`
  - `local_seq_to = LEAD(event_seq)`（最后一条为 NULL；取下一事件序号而非 `+1`，允许不同断言共享分支 commit 序号）
  - `tx_from = tx_from`，`tx_to = LEAD(tx_from)`（最后一条为 NULL）
  - `assertion_id` 原样保留（撤回行 `revision_id` 为 NULL，`assertion_id` 非空）。
  - 导入展开：每个区间段还原为一条 `(event_seq = local_seq_from, ...)` 事件。线格式查询规则与内部 SQL 函数 `memtrace_visible_assertions` 等价（见下）。

## 6. 领域规则目录（`MT-*`）

### 6.1 记录与包完整性规则

| 规则编号 | 精确语义 |
|---|---|
| `MT-DOM-INT-001` | 半开区间 `[from, to)` 若 `to` 非 null，必须 `to > from`（按 RFC 3339 时刻比较，非字符串字典序） |
| `MT-HASH-SCOPE-001` | `assertionRevision.scope_hash` 必须等于 `sha_tag(JCS(scope))` |
| `MT-HASH-EP-001` | 非擦除 Episode 的 `inline_text` 的 UTF-8 SHA-256 必须等于 `content_sha256`（`sha256:` 前缀形式） |
| `MT-ERASE-001` | 非擦除 Episode 必须有内容和 `content_sha256`；已擦除 Episode 不得携带内容、正文哈希或可搜索正文（Schema 与 SQL 触发器亦双重执行） |
| `MT-PRED-TYPE-001` | `predicate_id` 在包内谓词表中存在；`value_type=entity` 要求 `object.kind=entity` 且目标实体存在，否则 `object.kind=value` 且 `value` JSON 类型匹配 `string/boolean/number/json`；单值 `one_per_scope` 必须有非空 `slot_id`、多值 `many` 的 `slot_id` 必须为 null（槽位基数部分同时归入 `MT-SLOT-CONSISTENCY-001` 语义族） |
| `MT-SLOT-CONSISTENCY-001` | 同一非空 `slot_id` 在所有引用它的修订中必须指向同一 `(subject_entity_id, predicate_id, scope_hash)`；基数与 `slot_id` 存在性匹配（PG 触发器 `memtrace_assertion_slot_guard` 同步执行） |
| `MT-EVID-001` | `span_start/span_end/quote_sha256` 必须三者全 null 或三者全非 null；全非 null 时满足 `0 <= span_start < span_end`，目标 Episode 存在且未擦除、`inline_text` UTF-8 字节切片长度正确且 `sha_tag(slice) == quote_sha256` |
| `MT-LINK-REF-001` | `revision_link` 的 `from/to_revision_id` 均在包内断言修订集合中（SQL 用复合外键强制） |
| `MT-TX-INT-001` | `branch_history_entry` 满足 `local_seq_to` 为 null 或 `> local_seq_from`，`tx_to` 为 null 或 `> tx_from` |
| `MT-HIST-ID-001` | 非撤回 `branch_history_entry` 的 `revision_id` 对应修订存在且其 `assertion_id == entry.assertion_id`；撤回行 `assertion_id` 非空且 `revision_id` 为 null |
| `MT-HIST-OVERLAP-001` | 同一 `(branch_id, assertion_id)` 的分支本地区间段两两不交叠（按 `local_seq_from` 排序后前段 `local_seq_to <=` 后段 `local_seq_from`） |
| `MT-BR-HEAD-001` | `branch.head_commit_id` 对应 commit 属于同一 `branch_id` 且 `commit.local_seq == branch.head_local_seq` |
| `MT-OBS-001` | `root_proof_count` 等于去重后 `root_episode_ids` 个数（不因派生修订条数虚增），`supporting/contradicting_revision_ids` 均存在 |
| `MT-PKG-PATH-001` | 包内相对路径非空、不以 `/` 或 `\` 开头、不含 `\` 或 `:`、按 `/` 分段后首段属于 `{records, vectors, blobs, SKILL_EXPORT}`、无任何空段或 `.`/`..` 段、总长度 ≤1024 |
| `MT-PKG-HASH-001` | Blob 型 Episode 的 `blob_sha256` 文件存在于 `blobs/sha256/<hex>`，文件 SHA-256 与字节数均匹配 |

### 6.2 工作流与 AST 规则

| 规则编号 | 精确语义 |
|---|---|
| `MT-AST-LIMIT-001` | 条件 AST 树深度 `<= 16` 且节点总数 `<= 500`（`lit/var` 为 1 层 1 节点；`not/left/right/args` 递归计深度） |
| `MT-WF-REF-001` | `step_id` 不重复、`entry_step` 存在、所有 `next/on_true/on_false/body_start/loop_exit` 引用的 `step_id` 都存在 |
| `MT-WF-CAP-001` | 每个 `tool_call` 步骤的 `capability` 必须在 `required_capabilities` 中声明 |
| `MT-WF-LOOP-001` | `bounded_loop.max_iterations` 在 `1..20`（Schema 同步约束） |
| `MT-WF-CYCLE-001` | 静态保守终止规则：用 Tarjan 求有向步骤图强连通分量（SCC），**任何有环 SCC（大小 >1）或自环所在的 SCC 必须包含至少一个 `bounded_loop` 类型节点**。这比逐条简单环检查略保守但等价易实现，配合 loop 迭代上界可静态保证终止 |
| `MT-WF-END-001` | 从 `entry_step` 沿合法边 BFS 可达集合中至少包含一个 `type='end'` 的终止步骤 |

### 6.3 双时态与分支可见性求解（线格式区间版本，等价于 SQL 函数）

给定分支 `b` 与查询 `(local_seq = s, valid_at = v)`：

1. 递归计算 `lineage(b)`：
   - 首元素为 `(b, fixed_seq=None, depth=0)`；
   - 若 `b.parent_branch_id` 非空，对父分支 `lineage(parent)` 的每项 `(anc, anc_fixed_seq, d)`：
     - `d == 0`（父分支自身）映射为 `(parent, b.fork_parent_local_seq, depth=1)`；
     - `d > 0`（更老祖先）映射为 `(anc, anc_fixed_seq, d+1)`。
2. 对每个 `(ancestor_branch_id, fixed_seq, depth)`，取有效事件序号 `seq = s`（当 `depth==0`）否则 `seq = fixed_seq`；筛选该祖先分支本地 `branch_history_entry` 中满足 `local_seq_from <= seq` 且（`local_seq_to` 为 null 或 `seq < local_seq_to`）的区间段。
3. 对每个 `assertion_id` 只保留 **`depth` 最小** 的候选（最近分支覆盖优先；同一分支内合法区间不重叠故至多一条命中）。
4. 过滤：候选 `revision_id` 非 null 且区间 `state ∈ {active, corroborated, contested}`（查询显式 `include_disputed=true` 时再加入 `disputed`），连接对应 `assertionRevision`，要求 `valid_during.from <= v` 且（`valid_during.to` 为 null 或 `v < valid_during.to`）。
5. 业务查询再按 `predicate_id` 过滤即得该查询的可见修订集合。

`bundle-valid` 中的关键真值（可直接用于 Rust 单元测试）：

- `B_MAIN` 在 `local_seq=2`（更正后）：
  - `valid_at=2025-03-10` 的 `lives_in` 返回 `[R1B]`（区间已收窄为 `[2025-01-01, 2025-06-15)` 的北京修订）；
  - `valid_at=2025-07-10` 的 `lives_in` 返回 `[R2]`（上海修订）；
  - 但在 `local_seq=1`（更正前记录）查 `valid_at=2025-07-10` 返回 `[R1A]`（当时系统以为开放式北京住址）——证明追溯更正不会篡改过去事务时刻的认知。
- `B_FORK`（固定在 main `local_seq=1`，无本地覆盖）：`local_seq=1, valid_at=2025-07-10` 仍返回开放北京 `[R1A]`，main 后来的更正不渗入固定 Fork。
- `B_OVER`（固定在 main `local_seq=2`）：
  - 查 `preferred_editor` 在 `local_seq=1` 返回 `[R_WORK, R_PERS]`（工作与个人两个不同 `scope` 合法共存）；
  - 在 `local_seq=2`（本地用 Neovim 覆盖 `A_WORK`、以撤回墓碑撤回 `A_PERS`）返回 `[R_WORK_NV]`。

### 6.4 冲突关系矩阵（`conflict_relation(a, b)`，同谓词前提）

按以下顺序判定，返回枚举字符串：

1. `a.assertion_id == b.assertion_id` → `"same_lineage_interval_refinement"`（同一谱系修订/分支覆盖关系，不是两条互斥断言）。
2. 谓词 `cardinality == "many"` → `"coexist_multi"`。
3. 谓词 `conflict_scope_dims` 上两个 `scope` 取值元组不同 → `"coexist_scope"`。
4. 半开有效区间不重叠（`a.to <= b.from` 或 `b.to <= a.from`，含 null 开放端处理） → `"temporal_non_overlap_successor"`。
5. `a.object != b.object` → `"same_slot_same_scope_value_conflict"`；否则 `"duplicate_equivalent"`。

### 6.5 身份渲染、合并、去重、向量与其他领域期望

- **身份渲染 `render_identity`**：
  - `identity_policy=persona_transfer` 且 `persona_transfer_authorized=false` → `{decision: "deny", reason_code: "POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED"}`；
  - `persona_transfer` 且已授权 → `rendered_text = source_text`，`attribution_mode = "persona_projection"`（保留原 `experiencer_id` 在谱系元数据）；
  - `provenance_preserve` 且 `experiencer_id != accessor_agent_id` → 不做易错的自然语言代词改写，直接加确定性来源横幅：`rendered_text = "[经历来源: " + experiencer_id + "；非当前智能体亲历] " + source_text`，`attribution_mode = "source_attributed_quote"`。
- **三方合并 `merge3(base, ours, theirs)`**（针对单个不可交换值/槽位指针）：`ours == theirs` → `"take_ours"`；否则 `ours == base` → `"take_theirs"`；否则 `theirs == base` → `"take_ours"`；三者互异 → `"merge_conflict_proposal"`（生成 ChangeProposal，不静默覆盖）。
- **反馈根去重**：有效计数键为 `(procedure_version_id, task_run_id)`；同一根任务多次 `helpful` 只计 1（PG `UNIQUE(tenant_id, space_id, procedure_version_id, task_run_id)` 强制）。
- **向量恢复**：用目标描述符重新按公式计算 `fingerprint_sha256`（不信任描述符里自报的 stale fingerprint）与源 manifest 模型指纹比较：指纹相同且包内带向量 → `{mode: "reuse_vectors", reembed_items: 0, llm_extract_calls: 0}`；否则 → `{mode: "reembed_only", reembed_items: 逻辑向量单元数, llm_extract_calls: 0}`。任何情况下 `llm_extract_calls == 0`。
- **增量导入 `origin_identity_map`**：持久映射键 `(origin_namespace, source_space_id, source_id)` → `target_id`，跨多次增量任务、重叠批次与同一批重放持久有效。对同一来源逻辑 ID 重放或跨批重叠返回相同 `target_id`；包内预置的映射若不与已有目标冲突可作为优先目标 ID 采用。
- **不可见字符清洗**：去除码点落在区间 `[0x200B,0x200F]`、`[0x2060,0x2060]`、`[0xFE00,0xFE0F]`、`[0xE0000,0xE007F]` 的字符后做 Unicode `NFKC` 规范化；原始未清洗文本仅在受限取证区加密保存，永不直接送入 ContextPack。
- **程序性上下文准入**：
  - `status ∈ {quarantined, rejected}` → 不纳入上下文（`POLICY_PROC_NOT_ACTIVE`）；
  - `status != active`（如 `candidate`） → 默认不纳入活跃策略上下文（`POLICY_CANDIDATE_ONLY_NOT_ACTIVE`）；
  - 非 `read_only` 且调用者无 `memory:policy` scope → 不纳入（`POLICY_SCOPE_REQUIRED`）；
  - 其余 `active` 策略还需工具绑定检查通过或显式标注参考状态后进入 `procedures` 段（`ACTIVE_POLICY_ALLOWED`）。

## 7. 如何用 Python 复跑 Schema 与 RFC 6902 部分

依赖：Python 包 `jsonschema>=4.20`、`referencing`（本仓库没有 `pyproject.toml` 也不要求安装项目依赖；只需本机环境已有这两个包）。关键步骤如下（领域函数按上面第 6 节规则实现即可得到同样结果）：

```python
import json, pathlib
from jsonschema import Draft202012Validator, FormatChecker
from referencing import Registry, Resource

root = pathlib.Path("spec/jsonschema")
files = ["common.schema.json", "mtrace-manifest.schema.json",
         "mtrace-records.schema.json", "mcp-tools.schema.json"]
docs = [json.loads((root / f).read_text(encoding="utf-8")) for f in files]
for d in docs:
    Draft202012Validator.check_schema(d)
reg = Registry().with_resources([(d["$id"], Resource.from_contents(d)) for d in docs])
fc = FormatChecker()

def validator(fn_idx, ptr):
    d = docs[fn_idx]
    schema = d if not ptr else {"$ref": f"{d['$id']}#{ptr}"}
    return Draft202012Validator(schema, registry=reg, format_checker=fc)
```

离线验证时必须通过 `registry` 提供全部 4 个带 HTTPS `$id` 的资源，**不要让校验器为了抓 `$ref` 访问网络**；`FormatChecker` 必须显式传入，否则 Python `jsonschema` 默认只把 `format` 当注解而不强制。
