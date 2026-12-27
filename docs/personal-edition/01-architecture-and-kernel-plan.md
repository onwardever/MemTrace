# 01 MemTrace Personal 总体架构与共享内核设计

- 日期：2026-12-26
- 状态：设计方案（对应已选定的 C 方案；MP0/MP1 内核与架构部分已实现，实现进度与实测结果见 [README.md](./README.md)）
- 配套文档：
  - [02 产品 UX、MCP 接入与本地安全设计](./02-product-ux-mcp-security-plan.md)
  - [03 开发计划](./03-development-plan.md)
  - [返回索引](./README.md)

---

## 1. 架构总原则（不可妥协的四条边界）

1. **物理分离交付，拒绝 `personal_mode` 大开关**：
   - `MemTrace Personal` 编译产出**独立的二进制/安装包 `memtrace-personal`**，不链接 `memtrace-store`（PG 存储 crate）、不链接 `memtrace-server`，运行时不需要 PostgreSQL、Docker、RLS 票据或 OAuth 配置。
   - 现有 `memtrace-server` + `memtrace-store` 继续作为多智能体/团队服务端独立演进，**绝不在 `memtrace-store` 里为 SQLite 写 `if personal` SQL 双方言分支**。
2. **纯内核同源（同一份 Rust 代码保证同一语义）**：
   - 身份横幅、边界转义、冲突与时序规则、中文预分词、token 估算、ContextPack 预算装箱与 trace 生成、`.mtrace` 打包/清单/签名/验签/向量 Parquet——这些纯逻辑只维护一份（在 `memtrace-core` 与新增纯 crate `memtrace-bundle` 中），PG Server 和 SQLite Personal 都调用它们。
3. **`.mtrace` 字节级互通与双向金标测试兜底**：
   - Personal 导出的 `.mtrace` 必须能被 **未经修改导入逻辑的** `MemTrace Server` 导入；Server 导出的 `.mtrace` 也必须能被 Personal 完整导入（来源哈希、修订数、`valid_during` 区间、证据 quote 一致，技能按 ADR-005 落 `candidate`）。
   - 这不是口头承诺，而是写进 CI 的**双向金标对拍测试**（见文档 03 §4.3）。
4. **对 Server 的非破坏抽取原则**：
   - 从 `memtrace-store` / `memtrace-mtrace` 往外挪纯函数和纯类型时，**原模块保留兼容层**：纯类型/常量/纯值函数用 `pub use` 重导出，返回 `PResult` 的打包/加密/验签函数在 `memtrace-mtrace` 保留一行式薄包装函数把错误 `.map_err(StoreError::from)` 转回原 `MResult`（原因见 §3.1–3.2），使现有调用路径、函数签名与错误响应全部不变；
   - 抽取完成后必须保持 `cargo build --locked` 与现有 **65 项 Rust 测试 100% 通过、12 工具断言不变、Clippy `-D warnings` 0 警告**。MP0 不引入任何新外部第三方依赖，因此 `Cargo.lock` 中**第三方 crate 的 `(name, version, source)` 集合必须 100% 不变**（仅允许新增内部 workspace 成员 `memtrace-bundle` 自身的 `[[package]]` 条目及 `memtrace-store` 对它的内部依赖引用——Cargo 对新增 workspace 成员必然登记内部包条目，`--locked` 下缺该条目会报错；`rusqlite` 在 MP1 才引入）。

---

## 2. 现有代码可复用度实证审计（基于源码逐文件核查）

下面这张表是本方案一切拆分结论的依据（全部已打开源码核实过）：

| 现有位置 | 是否含 DB/网络 I/O | 具体内容 | 对个人版的处置方案 |
| --- | --- | --- | --- |
| `crates/memtrace-core`（10 个模块：`conflict`, `domain`, `error`, `hash`, `policy`, `schemas`, `signing`, `temporal`, `types`, `workflow`） | **否**（lib.rs 注释明示零 DB/网络依赖） | 冲突判定、时序规则、`render_identity_result`（来源横幅/人称策略，`policy.rs:37`）、`escape_boundary_markers`（防注入边界转义，`policy.rs:145`）、`sanitize_text`、SchemaRegistry（内置 `mcp-tools.schema.json` 校验）、Ed25519 签名验签、哈希 | **原样直接依赖复用，零改动** |
| `crates/memtrace-store/src/search_text.rs` | **否**（纯函数 + `regex`） | `to_index_terms`（`search_text.rs:14`：汉字段提取**单字 + 重叠双字**并以空格分隔，ASCII 字母数字及 `_-.` 标识符整词及子词切分，上限 40,000 token）、`estimate_tokens`（`:58` CJK 按字、ASCII 按约 4 字符估算）、`redact_secrets`（`:101` 私钥/`sk-`/`ghp_`/`AKIA`/URL 内嵌账密正则脱敏成 `[REDACTED:SECRET]`） | **整个纯模块下沉到 `memtrace-core/src/search_text.rs`**；原文件改为 `pub use memtrace_core::search_text::*;` → Server 所有现有调用行不变；Personal 直接 `use memtrace_core::search_text::*` |
| `crates/memtrace-store/src/recall.rs` 中的组装与融合片段 | 混合文件中的**纯片段** | `Candidate`/`to_context_item`（`recall.rs:34-109` 生成 `memtrace://spaces/{sid}/revisions/...` 等 `uri` 和 `contextItem` 字段）、RRF 融合权重公式（`:524-536`：`w / (60 + rank)`，事实权重 `bm25:1.15, dense:1.0, graph:0.7, time:0.9`；情景权重 `bm25:1.0, dense:1.1`）、预算贪心装箱循环（`:909-951`：按 `core_blocks→procedures→profile_pages→facts→episodes` 顺序，`cost = estimate_tokens(line) + 8`，超预算置 `partial=true` 并记 `exclude_reason="over_budget"`） | 抽取到 **`memtrace-core/src/context_pack.rs`**：`ContextCandidate` 纯结构 + `assemble_context_pack()` 纯函数（输出 `context` JSON、`trace_items`、`item_refs`、`text`、`used_tokens`、`partial`、`warnings`）与 `fuse_rrf_weighted()`；`memtrace-store` 改为调用它后再执行原有的两条 `INSERT INTO context_packs / retrieval_traces` SQL。**个人版调同一函数**，仅把 `trace` 写进 SQLite |
| `crates/memtrace-store/src/embed.rs` 的 `EmbeddingProfile`、`LocalFeatureHashEmbedder` 核心算法与 `proc.rs` 的 `ProcVersionSpec` | **纯类型与纯算法**（无 sqlx 字段依赖；`LocalFeatureHashEmbedder::embed_batch_sync`（`embed.rs:135-162`）只用 `to_index_terms` + `Sha256` 分桶 + L2 归一化） | `EmbeddingProfile`（`embed.rs:11` 纯 serde 字段；注意其 `impl` 方法如 `computed_fingerprint` 返回 `SResult<String>`，默认 `local_default()` 在 `:43-57` 为 **dim=1024** 的 `mp_default`/`memtrace-subword-hash-v1`）；`ProcVersionSpec` 技能规格 DTO | ① `EmbeddingProfile` 类型与 impl 下沉 core，impl 内返回类型 `SResult` 改为 `Result<_, CoreError>`（Server 调用点 `?` 自动走已有 `impl From<CoreError> for StoreError`（`error.rs:66`），调用代码 0 行改），原 `embed.rs` 写 `pub use`；② 把 `embed_batch_sync` 核心计算抽成 core 纯函数 `core::embed_hash::embed_feature_hash(texts: &[String], dim: usize) -> Vec<Vec<f32>>`（同一份哈希分桶与归一化代码），`LocalFeatureHashEmbedder` 与 `EmbeddingProvider` trait、`OpenAiEmbeddingProvider` 留在 `memtrace-store` 并改调该纯函数 → Personal 离线兜底直接调 core 同一纯函数，无需依赖 store/reqwest trait；③ `ProcVersionSpec` 下沉 core 并原处 `pub use` |
| `crates/memtrace-mtrace/src/archive.rs` | **无 `sqlx`/`use memtrace_store`，但签名经 `MResult` 间接耦合 `StoreError`** | tar 打包/读取、zstd 压缩解压（有界解压上限）、age 识别、`valid_package_member_path` 路径遍历校验、`DEFAULT_MAX_*` 防 zip 炸弹常量（单文件 ≤512MiB、总量 ≤2GiB、行 ≤16MiB）、原子写 blob；函数签名写 `MResult<T>`（`lib.rs:15` 别名到 `StoreError`） | 迁入新的纯 crate **`memtrace-bundle`**，文件内 `MResult` → `PResult`、`StoreError::*` 构造器 → `PackError::*` 同名构造器；原 `memtrace-mtrace::archive` 留薄包装保 `MResult` 签名（见 §3.2） |
| `crates/memtrace-mtrace/src/crypto.rs` | 同上（仅 `MResult` 别名耦合） | age 口令加密/解密、age 接收者公钥加密/身份私钥解密 | 迁入 `memtrace-bundle`（`MResult` → `PResult`），原处留薄包装 |
| `crates/memtrace-mtrace/src/parquet_io.rs` | 同上（仅 `MResult` 别名耦合） | `VectorRow` 结构与 `write_vectors_parquet` / `read_vectors_parquet`（向量 Parquet 字节编解码） | `VectorRow` 直接 `pub use`；两个函数迁入 `memtrace-bundle`（`MResult` → `PResult`），原处留薄包装 |
| `crates/memtrace-mtrace/src/bundle.rs` 上半部、`verify.rs` 及两个纯辅助函数 | `bundle.rs:284+` 有 PG SQL；上半部与 `verify.rs` 为纯逻辑 | `RECORD_FILES`（14 项，`bundle.rs:19-34`）、`iso_micros`/`iso`/`iso_opt`（`:36-46`）、`iv_json`（`:63`）、`normalize_entity_type`（`:51`）、`encode_subject_refs`（`:84`）、`ExportRequest`/`ExportedBundle`（`:68-81`）、`jsonl_bytes`（`:104`）、`build_manifest_and_files`（`:117`）；`verify.rs` 的 `TrustPolicy`、`VerifiedPackage`、`SUPPORTED_REQUIRED_FEATURES`、`verify_package_files`；另 `bundle.rs:726` 调用的 `memtrace_store::proc::normalize_procedure_activation`（`proc.rs:621`）经核实也是纯函数（仅用 `serde_json` 与 `memtrace_core::types::is_valid_principal_ref`） | ① `normalize_procedure_activation` 与 `spaces.rs:14` 的纯种子函数 `default_predicates()` 下沉到 `memtrace-core`（原处 `pub use`）；② `bundle.rs` 上半部纯项与 `verify.rs` 整模块迁入 `memtrace-bundle`（`verify.rs` 的 `EmbeddingProfile` 改从 core 导入，`MResult` → `PResult`）；③ `export_space_to_bundle`、`transfer.rs`、`oci.rs`、`adapters.rs` 全部留在 `memtrace-mtrace` 不动（个人版不使用 OCI registry 与 PG transfer） |
| `crates/memtrace-mtrace/src/lib.rs` 与 `transfer.rs`/`adapters.rs`/`bundle.rs:284+`/`oci.rs` | **深度耦合 `memtrace-store`、sqlx、reqwest** | `lib.rs:15` 定义 `pub type MResult<T> = Result<T, memtrace_store::StoreError>;`；PG 两阶段导入 `transfer.rs`（含 PG 表写入与 staging）、PG 导出查询、OCI registry HTTP 推送 | **留在 `memtrace-mtrace` 仅供 Server 使用**。原 `memtrace-mtrace` 对搬走的纯模块做 `pub use memtrace_bundle::...` 转发，保证 Server 外部调用路径不炸 |
| `crates/memtrace-server/src/stdio.rs` | 10 行 stdio 包装 | `run_stdio_local`：`MemTraceMcp::new(...).serve(rmcp::transport::io::stdio()).await` | 个人版写同样简洁的 stdio 入口绑定自己的 `PersonalMcp` handler |
| `crates/memtrace-server/src/mcp_handler.rs`（`MemTraceMcp`） | 工具调用本身走 engine，周边资源列表有 PG SQL | 工具调用统一走 `self.state.engine.execute_tool(&eff_auth, tool, &input)`（`mcp_handler.rs:166`）；但 `skill://`、URI 资源列表、prompts 等周边有约 10 处直接 `sqlx::query` 查 PG（`:246,341-548`） | **个人版不复用 `MemTraceMcp` 结构体本身**，新写轻量 `PersonalMcp`（同样基于 workspace 钉住的 `rmcp = "=3.17.0"` + 共享 `SchemaRegistry` 校验 + 相同 12 工具 schema + 相同 `skill://` URI 字符串格式） |

---

## 3. 关键工程解耦设计（确保代码真的能编译落地）

### 3.1 Rust 孤儿规则（Orphan Rule）与 `StoreError` 解耦方案

这是抽取 `.mtrace` 纯代码时最容易卡壳的编译器障碍，必须提前设计好：

- **现状**：`memtrace-mtrace` 的纯函数（`verify_package_files`、`write_tar_bytes` 等）返回 `MResult<T> = Result<T, memtrace_store::StoreError>`，错误转换还用到 `impl From<sqlx::Error> for StoreError`。如果把纯函数原封不动搬进不依赖 `memtrace-store` 的新 crate `memtrace-bundle`，它们就不能引用 `StoreError`。
- **为什么不用"`StoreError` 下沉到 core"的简单做法**：一旦 `StoreError` 定义在 `memtrace-core`，`memtrace-store` 里原有的 `impl From<sqlx::Error> for StoreError` 会因 `From`（外部 trait）和 `StoreError`（对 `memtrace-store` 而言变成外部类型）都不是本地类型而**触发 E0117 孤儿规则编译失败**。除非给 `memtrace-core` 加可选 `sqlx` 依赖，但这就污染了"纯内核零 DB 依赖"的干净边界。
- **干净解法（零孤儿规则冲突）**：
  1. 在新的纯 crate `memtrace-bundle` 内定义**自有轻量纯错误结构**（字段与 `StoreError` 的可观察行为精确对齐——`error.rs:4-64` 中 `public_message()` 依赖 `is_protocol` 决定是否加 `"CODE: "` 前缀）：
     - `pub struct PackError { pub code: String, pub message: String, pub retryable: bool, pub is_protocol: bool }`（实现 `std::fmt::Display` 为 `"{}: {}"` 与 `std::error::Error`；`pub type PResult<T> = Result<T, PackError>;`）；
     - 提供与 `StoreError` **同名同行为**的三个构造器：`PackError::invalid_params(msg)`（`code="MTX-INVALID-PARAMS", is_protocol=true`）、`PackError::business(code, msg)`（`is_protocol=false`）、`PackError::internal(msg)`（`code="MTX-INTERNAL"`），并实现 `From<std::io::Error>` / `From<serde_json::Error>`（映射 `MTX-INTERNAL` 或与原文件一致的 code）。
     - `memtrace-bundle` 内所有纯函数签名把 `MResult<T>` 改为 `PResult<T>`，函数体里的 `StoreError::xxx` 机械替换为同名 `PackError::xxx`——**原有 `MTX-*` 错误码字符串一字不改**，绝不新造 `PACK-*` 错误码去替换原有 code，从源头保证 Server 错误响应零漂移。
  2. 在 `memtrace-store/src/error.rs` 中新增 **`impl From<memtrace_bundle::PackError> for StoreError`**（此时 `StoreError` 是 `memtrace-store` 的本地类型，**完全符合孤儿规则**）：直接构造 `StoreError { code: e.code, message: e.message, retryable: e.retryable, is_protocol: e.is_protocol, latest: None }`——`code`、`message`、`public_message()` 输出与搬迁前**逐字节一致**，65 项测试中的错误码断言天然全过；
  3. `memtrace-bundle` 添加对 `memtrace-store` 的 `Cargo.toml` 依赖吗？**注意依赖方向**：`memtrace-store` 若写 `impl From<PackError>` 就需要 `memtrace-store` 依赖 `memtrace-bundle`，而 `memtrace-bundle` **绝不依赖** `memtrace-store` → **依赖方向单向无环**：`memtrace-core` ← `memtrace-bundle` ←（`memtrace-store` 和 `memtrace-personal` 都依赖它）。
     - `memtrace-mtrace` 继续依赖 `memtrace-store` + `memtrace-bundle`（它原有的 PG `transfer.rs` 用 `StoreError`，只需在调用 `memtrace-bundle` 纯函数时用 `.map_err(StoreError::from)?` 自动转换即可，函数体内改动最小）。

### 3.2 非破坏性重导出（Re-export）保路径不变

所有搬走的模块，原位置改为**再导出 shim**，保证 Server 现有代码与测试 0 行或极少行改动：

- `crates/memtrace-store/src/search_text.rs` → 内容改为：
  `pub use memtrace_core::search_text::*;`（原 `crate::search_text::{to_index_terms, estimate_tokens, redact_secrets}` 调用点全部照常编译！）
- `crates/memtrace-mtrace` 原模块分两类处理（**关键：不能对返回 `PResult` 的函数直接 `pub use`**，否则 `memtrace_mtrace::archive::read_tar_bytes` 的公开返回类型会从 `MResult` 变成 `Result<_, PackError>`，一旦外部有显式 `MResult<_>` 标注或按 `StoreError` 字段处理的代码就会编译失败）：
  1. **纯类型、常量、纯值函数**（签名不含 `PResult`）：直接 `pub use memtrace_bundle::...` 转发。包括 `RECORD_FILES`、`iso_micros`/`iso`/`iso_opt`（若保留在纯模块）、`ExportRequest`、`ExportedBundle`、`VectorRow`、`TrustPolicy`、`VerifiedPackage`、`SUPPORTED_REQUIRED_FEATURES`、`valid_package_member_path`、`DEFAULT_MAX_*`、`is_age_encrypted`、`is_zstd` 等。
  2. **返回 `PResult` 的原公开函数**：在 `memtrace-mtrace` 原模块保留**显式薄包装函数，签名（参数与 `MResult<T>` 返回值）与原来一字不差**，函数体一行调用 + `.map_err(StoreError::from)`。示例：

     ```rust
     // crates/memtrace-mtrace/src/archive.rs（保留在原位置）
     pub use memtrace_bundle::archive::{
         valid_package_member_path, DEFAULT_MAX_FILES, DEFAULT_MAX_LINE_BYTES,
         DEFAULT_MAX_SINGLE_BYTES, DEFAULT_MAX_TOTAL_BYTES,
     };

     pub fn read_tar_bytes(raw: &[u8]) -> MResult<BTreeMap<String, Vec<u8>>> {
         memtrace_bundle::archive::read_tar_bytes(raw).map_err(StoreError::from)
     }
     // write_tar_bytes / pack_targz_or_tar / compress_zstd / decompress_zstd_bounded /
     // write_dir_package / read_dir_package / write_blob_atomic、
     // crypto.rs 4 个 age 函数、parquet_io.rs 2 个函数、
     // verify.rs 的 verify_package_files、bundle.rs 的 build_manifest_and_files 同理
     ```

  - 这样 `memtrace_mtrace::archive::*`、`memtrace_mtrace::crypto::*`、`memtrace_mtrace::parquet_io::*`、`memtrace_mtrace::verify::*`、`memtrace_mtrace::bundle::{build_manifest_and_files, ...}` 的**路径、参数类型、返回 `MResult` 类型全部 100% 不变**，Server 侧（含 `transfer.rs` 与集成测试）对薄包装层 **0 行改动**；
  - `bundle.rs` 内保留的 `export_space_to_bundle`（PG 查询部分）中原本调用 `build_manifest_and_files(...).await?` / `iv_json` / `iso` 等位置：纯函数直接可用；若 `bundle.rs` 上半部的私有辅助 `iv_json`/`normalize_entity_type`/`encode_subject_refs`/`sha_tag` 挪到 `memtrace-bundle`（`pub` 或 `pub(crate)` 导出），在 `bundle.rs` 顶部 `use memtrace_bundle::bundle::{iv_json, normalize_entity_type, encode_subject_refs};` 引入即可保持下半部 SQL 代码 0 改动。

### 3.3 ContextPack 与 RRF 融合抽取后的效果

抽取后，`assemble_context_pack` 是纯函数：

- **输入**：候选列表 `Vec<ContextCandidate>`（每项含 `id`、`item_kind`、`section`（五分区之一）、`space_id`、`text`、`score`、`channels: BTreeMap<String,i64>`、`revision_id`、`procedure_version_id`、`status`、`trust_tier`、`modality`、`polarity`、`confidence`、`valid_interval`、`experiencer_id`、`binding_status`）、`query`、`budget_tokens`、`identity_policy`、`persona_transfer_authorized`、`accessor_agent_id`。
- **输出纯结构 `AssembledPack`**：`text`（含 `<memory_context>`、`<core_blocks>` 等分区与 `escape_boundary_markers` 转义）、`sections`（`{section, items}` JSON 结构）、`snapshot_commits`（由调用方传入 `snapshots`）、`used_tokens`、`budget_tokens`、`partial`、`warnings`、`item_refs`、`trace_items`（P0 已验证过的含 `id`/`uri`/`item_kind`/`section`/`included`/`exclude_reason`/`score`/`channels` 的数组）。
- **PG Server 侧**：`tool_context` 只做：① RLS 内跑 SQL 得到候选 + 拼 `snapshot_commits` → ② 调 `assemble_context_pack` → ③ `run_in_tenant_tx` 执行原有的两条 `INSERT`（`context_packs` 与 `retrieval_traces`）。
- **SQLite Personal 侧**：做：① SQLite 内跑四通道检索与 RRF 得到同一结构的候选 + 本地分支 `snapshot_commits` → ② **调同一个 `assemble_context_pack`** → ③ SQLite 事务里写入本地 `context_packs` 与 `retrieval_traces`。
- **验证手段**：同一组固定候选 fixture + 相同 `budget_tokens` 分别喂给共享函数（天然一致），并保留 Server 原有全部 ContextPack 集成测试（如 `pg_core_flows.rs`、`pg_llm_and_channels.rs` 里 `core_blocks`、超预算、`partial`、外部不可信隔离 warning、身份横幅的断言全部原样跑过）。

---

## 4. 目标 Crate 与代码仓库布局（OD-P1 推荐默认值）

全部在现有 monorepo 内组织，但**编译单元与二进制产物完全独立**：

```text
MemTrace/  (现有 monorepo)
├── crates/
│   ├── memtrace-core/          # 【增强纯内核】保持零 sqlx/零网络依赖；新增纯模块：
│   │                           #   search_text.rs (由 store 下沉)、context_pack.rs (纯装箱/RRF/trace)、共享 DTO (EmbeddingProfile/ProcVersionSpec 等)
│   ├── memtrace-bundle/        # 【新增 · 纯迁移包 crate】依赖 memtrace-core + tar/zstd/age/parquet/ed25519-dalek + serde/sha2；
│   │                           #   0 sqlx、0 reqwest、0 memtrace-store；自有纯错误 PackError
│   ├── memtrace-store/         # 【现有 PG 存储，仅供 Server】对下沉模块保留 pub use 重导出兼容；保留 PG SQL 实现
│   ├── memtrace-mtrace/        # 【现有 Server 迁移编排】保留 PG 两阶段导入导出与 OCI HTTP；纯函数改调 memtrace-bundle 并 re-export
│   ├── memtrace-server/        # 【现有团队服务端】CLI `memtrace`，不变的个人版隔离；无新增 personal_mode 分支
│   └── memtrace-personal/      # 【新增 · 个人版独立 crate，产出独立二进制 `memtrace-personal`】
│       ├── Cargo.toml          # 依赖：memtrace-core, memtrace-bundle, rusqlite(bundled,fts5,backup), rmcp(=3.17.0 同 workspace), axum, tokio, reqwest(仅本机模型), serde...
│       │                       # 明确【禁止】依赖：memtrace-store、sqlx、memtrace-server
│       └── src/
│           ├── main.rs         # clap CLI: init / serve / mcp (--stdio) / export / import / doctor
│           ├── db/             # SQLite 连接管理（写 Actor 线程 + 只读池）、迁移迁移器 migrations/*.sql 内嵌、事务助手
│           ├── engine/         # 实现 12 个工具的领域执行器：remember/recall/context/correct/inspect/consolidate/conflict/feedback/procedure/branch/mount/transfer
│           ├── retrieval/      # FTS5 查询构造、向量余弦精确扫描、图邻居扩展（基于 evidence/revision_links）、RRF 通道排名
│           ├── mcp/            # PersonalMcp（rmcp ServerHandler）：12 工具 + skill:// 资源 + 文本回退
│           ├── http/           # 本机 axum HTTP（个人 UI 专用 REST `/papi/*` + 本机 MCP Streamable HTTP `/mcp` + 内嵌 `/` 个人 UI）
│           ├── backup/         # SQLite 在线备份（Backup API / VACUUM INTO）、自动快照轮换、导出导入编排（调 memtrace-bundle）
│           ├── config/         # 个人配置 TOML（db 路径、端口、嵌入/LLM 端点、脱敏开关）与首次初始化
│           └── mcp_config/     # 一键生成各 AI 宿主配置片段（Claude Code / Claude Desktop / Cursor / 通用 JSON）
├── web/
│   ├── console/                # 【现有】团队管理台前端（不动）
│   └── personal/               # 【新增】个人版前端 Vite + React + TS，构建产物内嵌进 `memtrace-personal` 二进制
│       └── src/                # 个人 UX 页面 + 复用/微调后的纯展示小组件（ContextItem 卡、QuoteHighlight、ChannelRanks）
├── scripts/                    # 互通金标测试脚本、宿主 stdio E2E 脚本、打包发布脚本
└── docs/personal-edition/      # 本方案文档目录
```

**Cargo 依赖纪律**：
- `memtrace-personal` 用到的 `tokio`/`axum`/`serde`/`serde_json`/`uuid`/`chrono`/`sha2`/`rmcp`/`reqwest`/`clap`/`tracing` 全部是 workspace 已存在的依赖，版本完全对齐；
- **实际落定版本（MP1 安全修正）：`rusqlite = "=0.41.1"`、`default-features = false`、`features = ["bundled", "backup"]`**：FTS5 在 bundled SQLite 中默认编译启用（实测确认 `rusqlite`/`libsqlite3-sys` 均无 `fts5` Cargo feature，不能写 `fts5`）；原计划的 `0.32`（`libsqlite3-sys 0.30.1`）被 `cargo deny` 检出 **RUSTSEC-2026-0459 / CVE-2026-119375**（SQLite <3.54 在打开页大小不匹配的 `.db`+`-wal` 对时可能泄露页缓存内存），`0.41.1` 捆绑 `libsqlite3-sys 0.39.1`（**SQLite 3.54.1**）彻底修复。又因 `sqlx 0.8.6` 在 lock 解析期要求 `libsqlite3-sys ^0.30.1` 且 Cargo 对 `links = "sqlite3"` 强制整图唯一，**`crates/memtrace-personal` 落地为 monorepo 内独立子 Cargo 工作区**（根 `exclude` + 自带 `Cargo.lock`，通过相对 path 复用 `memtrace-core`/`memtrace-bundle`），个人版依赖树与锁文件中完全不含 `sqlx`、与 Server 的 `libsqlite3-sys` 版本彻底物理隔离，且不添加任何 advisory ignore；
  - `bundled`：通过 `cc` 从源码编译 SQLite amalgamation（项目 builder 镜像和 CI 均已有 `build-essential` C 编译器），用户机器不需要预装 SQLite，且保证包含 FTS5；
  - 不使用 `chrono`/`uuid`/`serde_json` 的 rusqlite feature：我们在 Rust 代码里把时间统一格式化为固定宽度 UTC 字符串、UUID 转 `String`、JSON 序列化为 `String` 绑定，进一步减少依赖面；
  - MP1 引入 `Cargo.lock` 更新时跑 `cargo deny check licenses bans` 确认 MIT 许可与无违规 banned 依赖（`multiple-versions` 当前配置为 `warn` 但我们会主动对齐 `libsqlite3-sys` 版本）。

---

## 5. SQLite 存储层设计（个人语义，与 `.mtrace`/Schema 对齐）

### 5.1 为什么底层保留轻量 `space_id` / `branch_id` / `space_commits` 但 UI 不展示？

- `mcp-tools.schema.json` 里 `contextItem.space_id`（必填 UUID）、`inspectInput.space_id`（必填 UUID）、`as_of`、`.mtrace` 记录 JSON Schema（`mtrace-records.schema.json`）的 `space_id`/`branch_id` 字段都是契约的一部分。若个人版硬把这些字段删掉，将来导出 `.mtrace` 给 Server 或复用 `SchemaRegistry` 校验就会处处特判。
- 因此在 SQLite 底层**保留同名字段与核心表**，但用约定简化：
  - 初始化时自动创建一个默认记忆库 `space`（`space_id` 为随机 UUID，名称如 `"我的记忆库"`）和一条默认主分支 `branch`（名称 `"main"`）；用户日常新增记忆默认落在这里；
  - 界面上的「笔记本 / 主题集合」对应 **`collections` 表**（可多层级，可挂多条目），与团队版的"权限空间"概念解耦；
  - `branch` 底层默认只有 `main` 的线性 `local_seq` 递增，但保留 `space_commits` 和 `branch_assertion_events` 表——**因为 `known_at` 时间旅行、`revisions` 历史、`rollback_impact` 与 `.mtrace` 提交历史都建立在这两张轻表上**。SQLite 存这几张普通 B-tree 表成本极低（百万行也很轻松），不需要 PG 的 plpgsql 和 RLS。

### 5.2 核心表清单与关键字段（SQLite 类型约定）

**类型与时间格式约定**：
- UUID 统一存 `TEXT`（标准连字符小写 36 字符）；
- 时间统一存 **固定宽度 UTC RFC3339 文本** `YYYY-MM-DDTHH:MM:SS.ffffffZ`（定宽格式字符串字典序 == 时间先后序，可直接 `ORDER BY` 和做游标比较；导出 JSON 时原样输出符合 `timestamp` Schema；转换用 `chrono::DateTime::parse_from_rfc3339`）；
- JSON 字段（`scope`、`rule`、`content` 等）存 `TEXT` 标准 JSON 字符串，读写时 `serde_json` 序列化/反序列化；
- 布尔值存 `INTEGER`（0/1）；
- 主键与约束使用 SQLite `STRICT` 表（SQLite 3.37+ 支持 `STRICT` 表，防止把字符串误写进整型列！`rusqlite` bundled SQLite 版本新，支持 `STRICT` 表——建议在迁移里统一使用 `STRICT` 增加类型安全）。

| 表名 | 主键 | 关键列与约束/索引 | 说明 |
| --- | --- | --- | --- |
| `meta_kv` | `key` | `key TEXT PRIMARY KEY, value TEXT NOT NULL` | 存 `schema_version`、`tenant_id`（本地固定命名空间 UUID）、`default_space_id`、`local_principal_id`（默认 `"local:owner"`，通过 `principalRef` 校验）、`vector_dim`、`embedding_model` |
| `spaces` | `space_id` | `space_id, name, owner_principal_id, space_kind, default_branch_id, policy_config_json, created_at`（`space_kind` 保留默认 `'agent_experience'` 等合法枚举以便 `.mtrace` 通过校验） | 轻量兼容命名空间；默认只有 1 行 |
| `predicate_defs` | `(space_id, predicate_id)` | `space_id, predicate_id TEXT NOT NULL CHECK(predicate_id GLOB '[a-z]*')（应用层同时用正则 ^[a-z][a-z0-9_]{1,63}$ 校验）, value_type, cardinality, temporal_kind, conflict_scope_dims_json, authority_policy, mutually_exclusive_with_json, pii_class, ontology_version` | 谓词定义；建库播种与 Server `spaces.rs:14` 相同的 12 个 `default_predicates()`（该纯函数下沉 core 共享）；SQLite 列名用 `predicate_id`，**导出 JSON 键名映射为 `name`**（`bundle.rs:397`） |
| `branches` | `branch_id` | `branch_id, space_id, name, parent_branch_id, fork_parent_local_seq INTEGER, head_local_seq INTEGER NOT NULL DEFAULT 1, head_commit_id, status, created_at`；CHECK：`parent_branch_id IS NULL` 时 `fork_parent_local_seq IS NULL`，否则 `fork_parent_local_seq >= 1`（对齐 `branchRecord` `allOf` 条件）；`UNIQUE(space_id, name)` | 默认 `main` 分支；建库/fork 即写初始化 commit，保证任何已导出分支 `head_local_seq >= 1` 且 `head_commit_id` 非空（`branchRecord` 必填 `minimum:1` + uuid） |
| `space_commits` | `commit_id` | `commit_id, space_id, branch_id, local_seq INTEGER, space_seq INTEGER, parent_commit_id, committed_at, author_principal_id, actor_agent_id, reason, policy_version TEXT NOT NULL DEFAULT '1', prev_hash TEXT, batch_hash TEXT NOT NULL`；`prev_hash`/`batch_hash` CHECK `GLOB 'sha256:*' AND length = 71`；`UNIQUE(space_id, branch_id, local_seq)`；`UNIQUE(space_id, space_seq)` | 只追加提交日志；哈希公式与 `commits.rs:176`/`spaces.rs:94` 逐字一致（见本节下方「初始化与提交序号规则」），确保导出 `commitRecord` 的 `batch_hash`/`prev_hash` 合规 |
| `tags` | `(space_id, tag_name)` | `space_id, tag_name, commit_id, created_by` | 标签快照（对应 `memtrace_branch` 的 tag）；**属本地组织维度，不在 `RECORD_FILES` 14 类内** |
| `entities` | `entity_id` | `entity_id, space_id, entity_type, canonical_name, profile_revision_id, merged_into_entity_id, created_at`；唯一索引 `(space_id, entity_type, canonical_name)` | 实体；导出时 `entity_type` 经共享 `normalize_entity_type` 规范化（`bundle.rs:425`） |
| `entity_aliases` / `entity_keys` | `(space_id, entity_id, normalized_alias)` / `(space_id, entity_id, key_type, normalized_value)` | `entity_aliases(space_id, entity_id, normalized_alias)`；`entity_keys(space_id, entity_id, key_type, normalized_value)` | 与 PG 同名表对应；导出 `entity` 时聚合成 `aliases: [...]` 与 `external_keys: [{key_type, normalized_value}]`（`bundle.rs:410-420`），无数据时输出 `[]`，不可省略键（看 `entity` schema required） |
| `episodes` | `episode_id` | 与 PG 对齐：`episode_id, space_id, session_id, actor_id, experiencer_id, subject_ids_json, source_kind, trust_tier, modality, polarity, reference_time, occurred_from, occurred_to, time_precision, time_zone, time_text, content_json`（存 `{"inline_text":...}` 或 `{"inline_json":...}` 原 JSON 文本）, `content_sha256, blob_sha256, blob_bytes, sensitivity, retention_until, legal_hold INTEGER DEFAULT 0, erased_at, import_batch_id, created_at`；索引 `(space_id, occurred_from DESC)`、`(space_id, session_id)` | 不可变原始情景；导出时 `content_json` 反序列化为 `content`、`occurred_from`/`occurred_to` 合成 `occurred_during`（见 §8.5）；`erased_at` 非空为擦除墓碑 |
| `assertion_revisions` | `revision_id` | `revision_id, assertion_id, space_id, slot_id, subject_entity_id, predicate_id, object_entity_id, object_value_json, scope_json, scope_hash TEXT NOT NULL, valid_from, valid_to, time_precision, time_text, reference_time, modality, polarity, confidence REAL CHECK(confidence BETWEEN 0 AND 1), initial_status, epistemic_origin, source_committed_at, import_batch_id, created_at`；CHECK：`(object_entity_id IS NOT NULL) <> (object_value_json IS NOT NULL)`、`valid_to IS NULL OR valid_to > valid_from`；索引 `(space_id, subject_entity_id, predicate_id, valid_from)`、`(assertion_id, created_at DESC)` | 不可变断言修订；`scope_hash` 用 `memtrace_core::hash::scope_hash` 计算（`sha256:` 前缀 71 字符，Schema 必填）；导出时合成 `object` 枚举对象、`initial_status`→`status`（§8.5） |
| `branch_assertion_events` | `(space_id, branch_id, assertion_id, event_seq)` | `space_id, branch_id, assertion_id, event_seq INTEGER CHECK(event_seq > 0), revision_id, state CHECK(state IN ('active','corroborated','contested','disputed','superseded','retracted','candidate')), commit_id, tx_from`；CHECK `(state='retracted') = (revision_id IS NULL)`（SQLite 写成 `(state = 'retracted' AND revision_id IS NULL) OR (state <> 'retracted' AND revision_id IS NOT NULL)`） | `event_seq` **直接等于本次提交的分支 `local_seq`**（与 `commits.rs:211` 完全一致，不是独立计数器）；同一事务内同一 `assertion_id` 多事件先按 `assertion_id` dedup（`commits.rs:197-202`）；导出时按 `(branch_id, assertion_id)` 分组 LEAD fold 派生 `branch_history_entry` |
| `evidence_links` | `evidence_id` | `evidence_id, space_id, revision_id, episode_id, role CHECK(role IN ('supports','contradicts')), span_start INTEGER, span_end INTEGER, quote_sha256, created_at`；索引 `(space_id, revision_id)`、`(space_id, episode_id)` | 证据溯源链接（UTF-8 字节区间 quote）；导出时须满足两端闭包与擦除置空规则（§8.5） |
| `revision_links` | `(from_revision_id, to_revision_id, link_type)` | `from_revision_id, to_revision_id, link_type CHECK(link_type IN ('SUPERSEDES','CONTRADICTS','CORROBORATES','DERIVED_FROM','DUPLICATE_OF','SPECIALIZES','EXCEPTION_TO')), created_by, created_at, space_id` | `SUPERSEDES`/`CONTRADICTS` 等 7 类关系；导出仅保留两端 `revision_id` 均在已导出集合内的边 |
| `observations` | `(space_id, observation_id, version_seq)` | `space_id, observation_id, version_seq INTEGER CHECK(version_seq >= 1), revision_id, statement, supporting_revision_ids_json, contradicting_revision_ids_json, root_episode_ids_json, root_proof_count INTEGER, confidence REAL, valid_from, valid_to, status CHECK(status IN ('active','weakened','disputed','superseded')), covered_commit_id, created_at` | 对应 PG 物理表 `observations`（`migrations/0002_runtime_extensions.sql:187`）；导出 `observations.jsonl` 时按 `observation_id` 取 `MAX(version_seq)` 最新版（对齐 `bundle.rs:651`），无观察记录时导出空文件 |
| `origin_identity_map` | `(space_id, origin_namespace, source_space_id, source_id)` | `space_id, origin_namespace, source_space_id, source_id, target_id, item_kind, mapped_at` | 对应 PG 物理表 `origin_identity_map`（`0001_initial_draft.sql:1058`）：记录跨库导入时的来源 ID → 目标 ID 映射；导入包时写入，再导出时原样透传，保证"导入后再导出"不丢来源追踪 |
| `procedures` / `procedure_versions` | `procedure_id` / `procedure_version_id` | 字段对齐 PG 同名核心列（`name`, `version_seq`, `display_description`, `kind`, `status` 7 枚举, `risk_tier` 4 枚举, `origin_trust_tier`, `target_role`, `scope_json`, `rule_json`, `workflow_json`, `skill_manifest_json`, `stats_json`, `derived_from_revision_ids_json`, `derived_from_episode_ids_json`, `created_by`, `activation_json`, `valid_from`, `valid_to`, `created_at`） | 保留程序状态与 ADR-005 候选→激活边界；导出 `skill_manifest_json.files` → 记录顶层 `skill_files`，并把对应 blob 写入包内 `blobs/sha256/<hex>`；`activation` 调下沉后的共享 `normalize_procedure_activation`（§8.5） |
| `proposals` | `proposal_id` | `proposal_id, space_id, kind, status, target_branch_id, base_commit_id, payload_json, diff_json, created_by, created_at` | 审批/整理提案（`activate_rule` 等） |
| `conflict_sets` / `conflict_members` | `conflict_id` / `(conflict_id, revision_id)` | 与 PG 核心列对齐（`status` open/resolved/superseded、`policy_reason_code`、`stance` 3 枚举） | 冲突记录；个人 UI 用卡片式对比呈现 |
| `context_blocks` | `block_id` | 与 PG 核心列对齐（`scope`, `label`, `content`, `token_limit`, `pinned`, `version`, `write_policy`, `updated_at`） | 个人 UI 显示为「置顶核心设定」，参与 ContextPack 的 `core_blocks` 分区 |
| `collections`（+ `item_collections`） | `collection_id` / 复合 PK | 与 PG 对应字段对齐（`parent_id`, `name` 等），`item_collections` 记录 `item_kind`+`item_id` 归属 | 个人「主题本/收藏夹」 |
| `embeddings` | `(item_kind, item_id)` | `item_kind TEXT, item_id TEXT, model_profile_id TEXT, dim INTEGER, vector_le_f32 BLOB NOT NULL, source_text_sha256 TEXT NOT NULL, updated_at TEXT` | 存 **L2 归一化后**的 little-endian f32 向量字节；`source_text_sha256` 判断文本未变不重算向量 |
| `context_packs` / `retrieval_traces` | `pack_id` | 与 Server 核心字段对齐（`pack_id`, `space_id`, `requester_principal_id`, `snapshot_commits_json`, `budget_tokens`, `trace_json`） | 支撑 `inspect(kind="why_recalled")` 与调试抽屉同源展示 |
| `jobs`（轻量本地队列） | `job_id` | `job_id, space_id, kind, status`（复用 7 状态字符串便于兼容）`, dedupe_key, run_after, attempt, max_attempts, input_json, checkpoint_json, updated_at`；`UNIQUE(kind, dedupe_key)` | 个人本地异步嵌入/抽取任务；进程内本地 worker 单线程消费，不需要复杂分布式租约（保留 `lease_expires_at` 字段兼容即可） |
| `audit_log`（本地审计） | `audit_seq INTEGER PRIMARY KEY AUTOINCREMENT` | `tenant_id, actor_principal_id, action, space_id, target_type, target_id, decision, request_hash, prev_hash TEXT, hash TEXT, created_at` | 用纯 SHA-256 哈希链（`hash = sha256(prev_hash \| fields)`，零 HMAC 私钥管理负担），只增不改 |

#### 初始化与提交序号规则（与 PG `spaces.rs`/`commits.rs` 精确对齐，确保导出 100% 过 Schema）

1. **主体 ID 合法性**：`author_principal_id`/`owner_principal_id` 默认 `local:owner`（`local_principal_id`），满足 `common.schema.json` 的 `principalRef` 正则 `^[A-Za-z][A-Za-z0-9_:-]{0,127}$`（字母开头、禁含点号，长度 1–128）；`actor_agent_id` 用 `agent:<宿主标识>`（如 `agent:claude-code`）或 NULL。
2. **建库/建空间 genesis commit**（单事务内完成）：
   - 生成 `space_id`、`branch_id`（name=`main`）、`commit_id`（均 UUIDv7），时间戳取同一 `now`；
   - 写 `space_commits`：`local_seq=1, space_seq=1, parent_commit_id=NULL, prev_hash=NULL, reason='space init', policy_version='1'`，`batch_hash = sha_tag(format!("init:{space_id}:{branch_id}"))`（与 `spaces.rs:94` 逐字一致；`sha_tag` 来自 `memtrace_core::hash`，输出 `sha256:<64hex>`）；
   - 写 `branches`：`head_local_seq=1, head_commit_id=commit_id, parent_branch_id=NULL, fork_parent_local_seq=NULL, status='active'`；`spaces.default_branch_id` 指向它；
   - 播种 `default_predicates()` 12 个谓词（`temporal_kind='state'`、`pii_class='none'`、`mutually_exclusive_with_json='[]'`、`ontology_version='1'`）。
3. **每次业务写提交**（单写 Actor 内单事务）：
   - `new_local_seq = branch.head_local_seq + 1`（可选乐观锁 `expected_head_local_seq` 不匹配返回 `MTX-BRANCH-HEAD-CONFLICT`，code 与 `commits.rs:139` 一致）；`space_seq` 从 `meta_kv` 的 `next_space_seq` 原子取出并递增（或用空间内 `MAX(space_seq)+1` 同事务计算）；
   - `parent_commit_id` = 旧 `head_commit_id`；`prev_hash` = 父 commit 的 `batch_hash`；`batch_hash = sha_tag(format!("{payload_seed}|{space_id}|{branch_id}|{new_local_seq}|{space_seq}"))`（`payload_seed` 为该批操作确定性 JCS/规范序列化摘要种子，与 `commits.rs:176` 同构）；`reason` ≤1024 字符、`policy_version='1'`；
   - 更新 `branches.head_local_seq = new_local_seq`、`head_commit_id = commit_id`；`branch_assertion_events` 按 `assertion_id` dedup 后逐条写入 `event_seq = new_local_seq`、`commit_id`、`tx_from = committed_at`。
4. **fork 分支（个人版 `branch(action="fork")` 子集）**：新 `branch_id` 继承 `parent_branch_id` 与 `fork_parent_local_seq = fork_seq`，同事务写入一条 fork 初始化 commit（`local_seq=1`、`parent_commit_id` 指向源分支 fork 点 commit、`prev_hash=NULL`、`reason='branch fork'`、`batch_hash = sha_tag(format!("fork:{new_branch_id}:1:{space_seq}"))`），新分支 `head_local_seq=1, head_commit_id=该 commit`（与 `commits.rs:326-343` 一致；新分支后续 `local_seq` 从 2 起递增）。由此**任何导出分支天然满足 `branchRecord.head_local_seq >= 1` 与 `head_commit_id` uuid 非空**。

### 5.3 用 SQLite 原生触发器保护不变量（替代 PG 触发器 + RLS）

个人版单用户不需要 RLS，但**不可变修订、审计只增与合法擦除**三条底线用 SQLite 原生触发器就能硬保护（SQLite 触发器支持 `BEFORE UPDATE/DELETE` 和 `SELECT RAISE(ABORT, '...')`，`RAISE(ABORT)` 会自动回滚当前语句所在事务）：

1. **不可变表禁改删**：对 `assertion_revisions`、`space_commits`、`evidence_links`、`revision_links`、`space_commits` 创建：
   `CREATE TRIGGER trg_..._no_update BEFORE UPDATE ON ... BEGIN SELECT RAISE(ABORT, 'immutable table'); END;`（`DELETE` 同理禁止）；
2. **审计表只追加**：`audit_log` 同样禁 UPDATE/DELETE；
3. **Episode 仅允许擦除墓碑转换**（与 PG `memtrace_episode_guard` 同规则）：
   创建 `BEFORE UPDATE ON episodes` 触发器，仅当 `OLD.erased_at IS NULL AND NEW.erased_at IS NOT NULL AND NEW.content_json IS NULL AND OLD.legal_hold = 0` 等白名单列保持不变（逐项检查 `OLD.episode_id = NEW.episode_id` 且 `OLD.content_sha256 IS NEW.content_sha256` 等）时放行，否则 `RAISE(ABORT, 'only erasure tombstone transition is allowed on episodes')`；
4. **擦除事务在 Rust 中保证原子性**：在同一 SQLite 事务内执行：① 更新 `episodes` 置擦除墓碑 → ② 删除 `embeddings` 对应向量行 → ③ 删除 `items_fts` 对应检索行 → ④ 插入 `branch_assertion_events`（如涉及）与新 `space_commits` → ⑤ 写 `audit_log`。SQLite 单文件事务 ACID 保证要么全成、要么全滚，不存在 PG 版"事务提交后再删向量"的跨池边界问题——个人版这里反而更干净！

### 5.4 SQLite 迁移器

- 在 `crates/memtrace-personal/migrations/` 放 `0001_initial.sql`、`0002_...sql`（仅包含上述 SQLite DDL，**不含任何 PG 扩展/RLS/plpgsql**），编译时用 `include_str!` 内嵌；
- `meta_kv.schema_version` 记录已执行版本；启动时单事务执行未应用的迁移，写 `PRAGMA user_version` 同步版本号；
- 个人版迁移策略：升级前**自动先做一份在线 SQLite 备份**（到 `backups/pre-migrate-<timestamp>.db`），再执行迁移事务；失败自动保持原库不动并提示恢复备份。

---

## 6. 检索与向量方案（同源中文分词 + 零扩展向量扫描）

### 6.1 中文/英文全文检索：复用 `core::search_text::to_index_terms` + FTS5 `unicode61`

为什么这是当前最稳的选择（相比 jieba 或编译自定义 FTS5 C tokenizer）：
- PG Server 目前的 BM25 就是基于 `to_index_terms` 预分词后写 `simple` 配置：`to_index_terms` 对连续汉字输出**每个单字 + 每个相邻重叠双字**（空格分隔），对英文/代码标识符输出整词（含 `_-.`）及各分隔子词；
- 这些 token **全部由空格分隔且不含空格**，正好能被 SQLite FTS5 默认的 `tokenize='unicode61'` 按空格/标点原样切成相同的 token 单元（CJK 字符在 unicode61 中属于字母/数字字符类不会被拆散——单个汉字与双字词各自作为完整 token 保留）；
- **零分词器 C 代码编译风险、零外部词典文件、个人版与 Server 的索引词元 100% 一致**。

实现结构：
- 建一张**统一 FTS5 外部内容表**（或普通内容表，推荐普通内容表由事务显式维护，逻辑最简单不易出现外部内容表删改同步坑）：
  `CREATE VIRTUAL TABLE items_fts USING fts5(space_id UNINDEXED, item_kind UNINDEXED, item_id UNINDEXED, section_kind UNINDEXED, search_body, tokenize='unicode61');`
  - 列设计把过滤字段放 `UNINDEXED` 普通列（FTS5 支持在 MATCH 查询外直接 `WHERE space_id = ? AND item_kind IN (...)` 过滤 FTS 行）；
  - `search_body` 存 `to_index_terms(正文或陈述文本)`；
  - 每个可检索条目（episode 未擦除、assertion revision、procedure version）一行，以 `item_kind + item_id` 唯一索引管理插入/删除；
- **安全查询构造器 `build_fts5_match(query: &str) -> Option<String>`（纯函数，单元测试覆盖）**：
  - 用 `to_index_terms(query)` 得到查询 token 列表；
  - 每个 token **统一用双引号包裹并转义内部双引号**（`format!("\"{}\"", tok.replace('"', "\"\""))`）变成 FTS5 字面短语字符串，**彻底杜绝用户输入 `OR`、`NEAR`、`"`、`*`、`(` 等 FTS5 语法字符造成的语法错误或 MATCH 注入**；
  - 布尔组合策略：对长度较短的 token 组合用 `OR` 保证召回率（交 RRF 与分数排序），对连续汉字长句可将相邻双字组合做轻度邻近加权（或先用 `OR` + `bm25` 排序，实测排序自然会把包含更多查询 bigram 的文档排前——与 PG 默认 OR/ts_rank 策略对齐）；保留通道消融开关 `bm25`。

### 6.2 向量检索：L2 归一化 + Rust 原生精确内积扫描（MVP 默认）

- **存储**：向量计算后先在 Rust 里做 L2 归一化（`v / ||v||`；若范数为 0 则置均匀微小向量或跳过 dense 标记降级）→ 以 `f32` 小端字节序写入 `embeddings.vector_le_f32 BLOB`；同时记录 `dim`、`model_profile_id`、`source_text_sha256`。
- **检索算法**：
  - 查询向量同样 L2 归一化（内积即余弦相似度）；
  - 候选集限制：先按 `space_id` / 挂载过滤 / `as_of` 时间窗口圈定候选 `item_id` 集合（带 SQLite 索引），按 `item_kind` 分批（如每批 4096 行）从 `embeddings` 流式读 BLOB → 用 `f32::from_le_bytes` 转 slice（无需 unsafe，`chunks_exact(4)` 开销在内存拷贝下极小，或缓存为 `Vec<f32>` 数组块）→ 计算 `sum(a[i]*b[i])`（LLVM `-O3` 自动 SIMD 向量化）→ 维护大小为 `top_k`（默认候选池 20–100）的小顶堆求 Top-K 及名次 `dense_rank`。
- **性能与内存估算（诚实量级）**：
  - 3 万条 × 384 维 f32：原始字节 46 MB（驻内存或分页读盘均快），纯内积扫描量约 1150 万次乘加，桌面 CPU SIMD 下约 **3–10 ms**；
  - 10 万条 × 384 维 f32：原始 154 MB，流式分块读 + 扫描通常约 **15–50 ms**（磁盘冷读会更高，加 SQLite 页缓存与热缓存后目标 P95 < 80 ms 作为验收基线）；
  - 对个人本机"几万到十几万条记忆"的典型规模，精确扫描**没有 ANN 近似漏召回问题**，而且完全不需要分发/签名 `sqlite-vec` C 动态扩展！
- **规模升级路径（预留接口，不在 MVP 提前做）**：
  - 当向量条数超过配置阈值（如 `dense_bruteforce_max_rows = 150_000`）时，`doctor` 提示并支持启用 `sqlite-vec`（静态链接 `sqlite-vec` 源码或预编译签名扩展）作为可选加速后端；`RetrievalChannel` 接口预留 `query_dense(...)` 方法边界，后端切换不影响上层 RRF 与 ContextPack 组装。

### 6.3 其余两个召回通道（`time` 与 `graph`）

对齐 Server 的 4 通道语义（`channels` 数组可控消融）：
- **`time` 通道**：按 `occurred_from` / `reference_time` 或断言 `valid_from` 与查询时间解析（若有显式时间词，复用现有时间解析逻辑；无时间词时按近期加权的时间衰减分或直接按时间近远排序取 rank 列表）生成候选名次，供 RRF 用 `time` 权重融合；
- **`graph` 通道**：从命中的实体（或查询提及的实体名匹配的 `entities.canonical_name` 精确/子串匹配）出发，沿 `assertion_revisions`（`subject_entity_id` ↔ `object_entity_id`）及 `revision_links` 走**一度邻接（必要时二度限边数）**找出关联断言，按跳数与边置信度生成 `graph` 通道名次列表；
- 四通道名次汇总 → 调共享 `memtrace_core::context_pack` 的加权 RRF（权重与 Server 对齐：`bm25:1.15, dense:1.0, graph:0.7, time:0.9` 等，具体以 MP0 抽取出的共享常量为准）→ 产出统一的 `CandidateView` 候选列表。

---

## 7. SQLite 并发、事务与阻塞模型

`rusqlite` 是**同步阻塞 API**，绝不能直接在 Tokio async worker 线程上做长查询（会阻塞 Tokio reactor 拖垮 axum/MCP 并发），也不能跨线程随意共享未同步的 `Connection`。采用简单可靠的双层模型：

1. **写事务：专属单写者 Actor 线程（`std::thread::spawn`）**
   - 启动时打开唯一的可写 `rusqlite::Connection`，设置：
     `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;`
   - 该线程跑一个阻塞消息循环，接收 `enum WriteCmd { RunTx { job: Box<dyn FnOnce(&mut Connection) -> ... + Send>, reply: oneshot::Sender<...> }, Shutdown }` 命令；
   - 所有写操作（`remember` 写入 episode+fact+revision_links+commit+FTS+向量写入+audit、`correct` 新修订+事件+commit、`conflict resolve`、迁移导入整批事务）封装为一个闭包在**同一个 SQLite 事务**中执行 → **单线程串行保证 `local_seq`/`event_seq` 严格递增、绝无写冲突死锁重试风暴**，跨表一致性（FTS 行、向量表、修订表、commit 表）天然同事务原子提交；
   - Tokio 侧只需 `oneshot::Receiver.await`（纯异步等待，不占阻塞线程）。
2. **只读查询：只读连接小池 + `tokio::task::spawn_blocking`**
   - 打开 `N = min(4, 可用CPU)` 个 `SQLITE_OPEN_READ_ONLY` 只读连接（放进小信号量池）；只读连接同样 `busy_timeout=5000`；
   - WAL 模式下只读连接与单写者**互不阻塞**（读者读快照、写者追加 WAL），每次查询通过 `spawn_blocking(move || ...)` 在阻塞线程池执行并安全归还连接；
   - 个人本机场景（几个 AI 工具并发 recall，偶尔 remember）延迟低、吞吐充足，且没有任何 async 持锁跨 await 反模式。
3. **后台任务执行器**：进程内简单 worker（复用 tokio task 轮询 `jobs` 表，通过写 Actor 抢占/标记状态）处理嵌入计算和可选抽取任务；嵌入 HTTP 请求在 actor 外先算好向量（不在持有 SQLite 写事务期间做网络请求！避免长事务拖慢检索），再进写事务一次性落库。

---

## 8. `.mtrace` 互通设计（`memtrace-bundle` 与双向对拍）

### 8.1 导出（Personal → `.mtrace` 包）

1. 按 `ExportRequest`（`package_kind` 支持 `snapshot` 与 `filtered_subset`；个人版先聚焦 `snapshot` 全量/按集合子集导出）从 SQLite 读出：
   - 严格按 `RECORD_FILES` 的 **14 个文件 / 14 种 `record_type`**（已逐一核对：`mtrace-records.schema.json` 里恰好只有这 14 个 `record_type` const，不含 `tag` 或 `collection`）组装 JSON 记录；`tags`/`collections` 属个人本地组织维度，**不写入 `.mtrace` 14 类记录流**（在导出界面摘要中注明，避免误以为遗漏）；字段映射严格按 §8.5 表执行；
   - `embeddings` 向量表映射为 `VectorRow` 并调共享 `write_vectors_parquet` 写成向量 Parquet 文件（**向量 `dim` 与 Server 1024 维嵌入列的关系见 8.3 关键约束说明**）；
2. 调共享 `build_manifest_and_files(...)` 生成 manifest、SHA-256 清单与签名文件（使用个人版本地 Ed25519 签名密钥——存于数据目录 `keys/` 下权限 `0600` 文件，或首次导出时引导用户生成/选择密钥，兼容 Server `keygen` 的 PEM 格式）；
3. 调共享 `pack_targz_or_tar` / `compress_zstd` 打包成 `.mtrace`（或 `.mtrace.tar.zst` 与 Server 命名一致）；
   - 若用户设置口令/接收者公钥，调共享 `age_encrypt_passphrase` / `age_encrypt_recipients` 加密（Server 导入侧已支持 age 解密验证——现有 `pg_transfer.rs` 测试名含 `age` 证明链路已通）；
4. 本地输出文件 + SHA-256 清单展示。

### 8.2 导入（`.mtrace` 包 → Personal）

严格采用与 Server 同语义的两阶段（防止预览与实际写入不一致）：
1. **读取与验证**：`read_tar_bytes` / 目录包读取（复用防路径遍历和 `MAX_*` 字节上限）→ 若 age 加密用口令解密 → **`verify_package_files(files, &TrustPolicy)`** 验证签名信任（`pinned_signer_key_ids` / `trusted_public_keys_pem` / 本地显式信任指纹列表）、每个文件 SHA-256、manifest schema 与记录 schema（复用 `SchemaRegistry`）；
2. **`import_plan`（纯预检不写库）**：校验向量维度与当前库 `vector_dim` 兼容性（决定复用向量还是标记待重嵌）、统计目标 `into_new_space`（导入为新的独立空间记录）/冲突策略下的条目数、统计将被置为 `candidate` 的技能数，返回 `{import_plan_id, plan_hash, manifest 摘要, vector_restore, warnings}`，并将 `plan` 摘要 JSON 持久化到本地临时 plan 表（含 `plan_hash` 与文件 SHA-256，过期清理）；
3. **`import`（两阶段确认）**：必须显式 `dry_run=false` + `import_plan_id` + `plan_hash` 匹配 → 单个 SQLite 写事务内按依赖序写入所有记录（保留原始 `revision_id`/`episode_id`/`commit_id` 或按冲突策略生成映射，保持 `space_commits` 顺序）→ 技能强制落 `candidate`（除 `redacted_skill_pack` 已在来源侧处理外，外部包统一 `candidate`，沿用 ADR-005）→ 更新本地 FTS `items_fts` 与本地 `space_commits` 序号同步。

### 8.3 向量维度与 Server 互通的关键约束（必须提前写明，否则实测会卡）

现有 `MemTrace Server` 的 PG 表 `embeddings_mp_default` 定义是 **`vector(1024)` 固定列维度**（前面代码核实过 `app.rs` 中 OpenAI profile 以 `1024` 构造、`config.toml.example` 注释明确 "dim must be 1024 to fit embeddings_mp_default vector(1024)"）！而 `.mtrace` 向量 Parquet 里携带的是来源维度的向量数据。

因此为避免跨版互通踩坑，方案明确两条规则：

1. **零配置离线兜底天然就是 1024 维**：内置 `local_default()` profile（`mp_default` / `memtrace-subword-hash-v1`）本身就是 `dim = 1024`（`embed.rs:49`），Personal 若不另配模型、直接用离线兜底，向量维度即 1024；同时推荐接 1024 维语义模型（如 `bge-m3` 等）以兼顾语义质量与向量复用。**复用向量的充要条件是「维度 `dim` 相同 AND `EmbeddingProfile.fingerprint_sha256`（模型指纹）一致」——即使都是 1024 维，若一个是哈希特征向量、另一个是神经嵌入模型，语义空间不同，也绝不允许仅凭维度相同复用，必须走重嵌**：
   - 若个人库向量维度 **等于 1024**（且模型指纹/profile 兼容）→ 导出 `.mtrace` 包含原向量 Parquet，Server `import` 可按 `reuse_vectors` 直接复用（Server 现有向量复用测试逻辑），零重嵌！
   - 若个人库用了 **384/512/768 等非 1024 维模型** → 导出时**不导出不可直接写入 Server `vector(1024)` 的向量行**（或按 Server `transfer` 导入对缺失向量记录的标准路径：在预检/导出说明中显式标注 `vector_restore.mode` 将由 Server 端走重嵌 `reembed`），导出 manifest 里明确记录来源嵌入模型名与维度，Server 导入预检报告会把这些条目计入 `reembed_items` 走正常重嵌 job。**绝不把非 1024 维向量硬塞 Parquet 让 Server `import` 报 vector 维度不匹配错误**（MP3 开发前会先读 `memtrace-mtrace/src/transfer.rs` 向量恢复分支确认 Server 对无向量记录的标准重嵌路径，并在双向金标测试里覆盖非 1024 维模型场景！）。
2. **Server → Personal 方向**：Server 导出包向量是 1024 维。若 Personal 当前 `vector_dim = 1024` 且模型 profile 一致 → Personal 直接复用向量（跳过全部重嵌，秒级导入！）；若维度或模型不同 → Personal `import_plan` 报告"向量不可直接复用，将重嵌 N 条"，导入后把对应 `jobs` 入队本地嵌入队列重算，**未重嵌完成前 dense 通道对这部分条目自然无向量可用（回退 BM25/graph/time 并给 `warnings` 提示），绝不拿错维度向量做内积**。

### 8.4 `.mtrace` 之外的普通人备份格式

对个人用户，除了标准 `.mtrace` 互迁移包，Personal 还提供：
- **安全数据库快照 `.db`**：调 SQLite Online Backup API（`rusqlite` 的 `backup` feature）生成一致性单文件快照（**绝不直接在 WAL 写入期间用文件管理器拷 `*.db` 文件**——可能拷到不一致状态，文档与 UI 按钮都明确使用在线备份接口；也可提供 `VACUUM INTO '<path>'` 方式一并压缩整理生成紧凑快照）；
- **可读导出（Markdown/JSONL zip）**：按时间线导出人类可读的 `.md`（带 frontmatter 元数据 `episode_id`/`created_at`/`trust_tier`），方便用户在 Obsidian 或文本编辑器中直接查看记忆内容（导入 MD 仅作为新情景追加，不保证还原全部图谱结构，界面注明与 `.mtrace` 的区别）。

### 8.5 14 类 `RECORD_FILES` ↔ SQLite 来源与精确字段映射表

**为什么不能 `SELECT *` 直接拼 JSON**：
1. `mtrace-records.schema.json` 第 5 行 `$comment` 说明：**顶层记录没有 `additionalProperties: false`（向前兼容未知可选字段），封闭的是嵌套 AST/step 对象**（全文 25 处 `additionalProperties` 均在嵌套定义）。因此多余的内部列不会直接报错，但会污染包内容、放大体积，且 SQLite 列名与契约键名有多处实质差异（如下表），**必须写显式的 `row_to_record_json` 映射函数，绝不能 `SELECT *` 平铺**；
2. 时间格式化必须复用 `memtrace-bundle` 的 `iso`（`SecondsFormat::Secs`，秒级无小数）与 `iso_micros`（`SecondsFormat::Micros`，6 位微秒）把 SQLite 定宽微秒文本解析为 `DateTime<Utc>` 后重排——与 Server `bundle.rs` 输出格式**逐字节相同**（虽然 Schema 的 `timestamp` 接受通用 RFC3339，但统一格式后跨端 diff/对拍更干净）；
3. 导出器在调 `build_manifest_and_files` 前，**对每条 JSON 记录执行 `SchemaRegistry` 对应 `record_type` 子 Schema 校验**（`verify_package_files` 导入侧已做校验，导出侧先自校能把映射 bug 挡在写盘之前，错误信息直接指出哪类记录哪个字段不符）；同时遵守下表闭包与擦除过滤规则（与 `bundle.rs` 一致）。

| # | 包内文件（`record_type`） | SQLite 来源与过滤规则 | 显式字段映射与 Server `bundle.rs` 对齐要点 |
| --- | --- | --- | --- |
| 1 | `spaces.jsonl`（`space`） | `spaces` 目标空间行（1 行） | `space_id`, `owner_principal_id`, `space_kind`, `ontology_version`（默认 `"1"`）, `policy_template` ← 解析 `policy_config_json`（注意 JSON 键是 `policy_template` 不是 `policy_config`）, `created_at` ← `iso(created_at)` |
| 2 | `branches.jsonl`（`branch`） | `branches` 中 `space_id=?` 全部行（按 `created_at, branch_id` 排序；个人主库默认只有 `main`） | `head_commit_id` 非空（genesis/fork 初始化保证；兜底与 `bundle.rs:356` 相同的 `COALESCE(head_commit_id, 首条 commit_id)`）；`fork_parent_local_seq` 根分支为 `null`、fork 分支为整数；`parent_branch_id`, `name`, `status` 原样 |
| 3 | `commits.jsonl`（`commit`） | `space_commits` 中 `space_id=?` 按 `space_seq ASC` 排序 | 键与列同名（`commit_id`, `branch_id`, `local_seq`, `parent_commit_id`, `committed_at`←`iso`）+ `policy_version` + `batch_hash` + `prev_hash`（可空）；`actor_agent_id` 仅在非 NULL 时输出键（对齐 `bundle.rs:385-387`），`reason` ≤1024 |
| 4 | `predicates.jsonl`（`predicate_def`） | `predicate_defs` 中 `space_id=?` 按 `predicate_id` 排序 | **键名转换 `predicate_id` → `name`**（`bundle.rs:397`）；`conflict_scope_dims` ← 解析 `conflict_scope_dims_json`，`mutually_exclusive_with` ← 解析 `mutually_exclusive_with_json`；`value_type`, `cardinality`, `temporal_kind`, `authority_policy`, `pii_class`, `ontology_version` 同名 |
| 5 | `entities.jsonl`（`entity`） | `entities` 中 `space_id=?` 按 `created_at` 排序；联查 `entity_aliases`、`entity_keys` | `entity_type` 经 `normalize_entity_type`；`aliases` ← 该实体 `normalized_alias` 数组；`external_keys` ← `[{key_type, normalized_value}]`；`profile_revision_id`/`merged_into_entity_id` 仅在非 NULL 时输出（`bundle.rs:431-436`） |
| 6 | `episodes.jsonl`（`episode`） | `episodes` 中 `space_id=?` 按 `created_at, episode_id` 排序；统计 `exported_ep_ids` 与 `erased_or_redacted_ep_ids` | `subject_ids` ← 解析 `subject_ids_json` 后调共享 `encode_subject_refs`（UUID 转 `entity:<uuid>` 前缀，非法字符转 `subj:` 清洗，去重保序）；`occurred_during` ← `iv_json(occurred_from, occurred_to)`（**不输出平铺 `occurred_from`/`occurred_to`**）；`legal_hold` 转 JSON bool；`erased_at` ← `iso_opt`；可选键 `session_id`/`time_zone`/`time_text`/`retention_until` 非空才输出；**`erased_at` 为 NULL 时**输出 `content` ← 解析 `content_json`（blob 型则 `{blob_sha256, byte_size}` 并把字节放进 `extra_files["blobs/sha256/<hex>"]`，缺文件报 `MTX-BLOB-MISSING`）与 `content_sha256`；**`erased_at` 非空时不输出 `content` 与 `content_sha256`**（`bundle.rs:486-502`） |
| 7 | `assertions_revisions.jsonl`（`assertion_revision`） | `assertion_revisions` 中 `space_id=?` 按 `created_at` 排序（增量/子集模式只保留 `branch_history` 引用到的 `revision_id`） | `object` ← `object_entity_id` 非空则 `{"kind":"entity","entity_id":...}`，否则 `{"kind":"value","value":<解析 object_value_json>}`（**不平铺两列**）；`scope` ← 解析 `scope_json`；`scope_hash` 原样；`valid_during` ← `iv_json(valid_from, valid_to)`；**`status` ← `initial_status` 列**（`bundle.rs:529`）；`reference_time`/`created_at` ← `iso`，`tx_from` ← `iso_micros(created_at)`；`time_text` 非空才输出 |
| 8 | `evidence_links.jsonl`（`evidence_link`） | `evidence_links` 中 `space_id=?`；**只保留 `revision_id ∈ exported_rev_ids` 且 `episode_id ∈ exported_ep_ids` 的行**（`bundle.rs:613`） | `role` 为 `supports`/`contradicts`；若对应 episode 已擦除或脱敏（`erased_or_redacted_ep_ids`），则 `span_start=null, span_end=null, quote_sha256=null`（**不导出指向已擦除原文的偏移/哈希**），否则输出原值（`span_end` ≥1） |
| 9 | `revision_links.jsonl`（`revision_link`） | `revision_links` 中 `space_id=?`；**只保留 `from_revision_id` 与 `to_revision_id` 都 ∈ `exported_rev_ids` 的边**（闭包过滤，`bundle.rs:640`） | `from_revision_id`, `to_revision_id`, `link_type`（7 枚举大写）, `created_by`（须过 `principalRef`）, `created_at` ← `iso` |
| 10 | `branch_history.jsonl`（`branch_history_entry`） | **派生记录（无物理表）**：由 `branch_assertion_events` 按 `(branch_id, assertion_id)` 分组、组内按 `event_seq`（= `local_seq`）升序排序后 LEAD fold（复刻 `bundle.rs:543-583` 算法为 `memtrace-bundle` 纯函数 `fold_branch_history(events, branch_id, from_ls, to_ls, pkg_kind)`，PG 导出与 Personal 导出共用同一纯 fold 逻辑，从根上消除算法漂移） | 输出 `branch_id`, `assertion_id`, `revision_id`（`state='retracted'` 时必为 `null`，非 `retracted` 必为 uuid，Schema `allOf` 强制）, `state`, `local_seq_from`（=`event_seq`，≥1）, `local_seq_to`（下一 `event_seq` 或 horizon `to_ls+1` 边界裁剪，≥`seq+1` 或 `null`，最小 ≥2 或 `null`）, `tx_from`（`iso_micros`）, `tx_to`（下一事件 `tx_from` 严格大于当前时取 `iso_micros`，否则 `null`） |
| 11 | `observations.jsonl`（`observation_revision`） | `observations` 表按 `observation_id` 分组取 `MAX(version_seq)` 最新版本（SQLite 窗口函数 `ROW_NUMBER() OVER (PARTITION BY observation_id ORDER BY version_seq DESC)=1`，等价 PG `DISTINCT ON`） | `supporting_revision_ids`、`contradicting_revision_ids` 数组**过滤为仅含 ∈ `exported_rev_ids` 的元素**（去重），`root_episode_ids` 原数组（去重），`root_proof_count` ← `root_episode_ids.len()`；`valid_during` ← `iv_json(valid_from, valid_to)`；`confidence`, `status`（4 枚举）, `covered_commit_id`, `created_at` ← `iso`（`bundle.rs:657-666`） |
| 12 | `procedures.jsonl`（`procedure_version`） | `procedure_versions` 中 `space_id=?` 按 `procedure_id, version_seq` 排序 | 标量同名；`scope` ← 解析 `scope_json`，`stats` ← 解析 `stats_json`，`derived_from_revision_ids`/`derived_from_episode_ids` 解析对应 `_json` 数组；`rule`/`workflow` 非 NULL 才输出；`skill_manifest_json` 拆出 `skill_files`（`files` 数组或 `[]`）、可选 `compatibility`，并把 `files` 中存在的 `sha256` blob 字节从本地 `blobs/sha256/` 读入 `extra_files`（缺失时不静默丢脚本内容——记录导出 warning 或按 Server 行为处理）；`valid_during` ← `iv_json`；`activation` 在 `status='active'` 或 `activation_json` 为对象时调共享 `normalize_procedure_activation` 规范化（`bundle.rs:719-727`） |
| 13 | `context_blocks.jsonl`（`context_block`） | `context_blocks` 中 `space_id=?` | `block_id`, `scope`（`session`/`branch`/`space`）, `label`（1–64 字符）, `content`（≤32768）, `token_limit`（1–32768）, `pinned`（bool）, `write_policy`（`owner_only`/`agents_with_grant`/`consolidator_read_only`）, `version`（≥1）, `updated_at` ← `iso`；`session_id` 非 NULL 才输出（注意 Schema `session_id` 允许 `null` 或 string） |
| 14 | `origin_identity_map.jsonl`（`origin_identity_map_entry`） | `origin_identity_map` 中 `space_id=?`（本地原生数据为 0 行时输出空 JSONL 文件，符合 `jsonl_bytes` 空数组返回空字节行为） | `origin_namespace`, `source_space_id`, `source_id`, `target_id`, `item_kind`（`^[a-z][a-z0-9_]{0,63}$`）, `mapped_at` ← `iso`；Personal 导入 `.mtrace` 时把导入包的这些条目连同映射关系写入本表，再导出时无损回流 |

> **导出侧双保险校验（已核实 `schemas.rs` 与 `verify.rs` 现成接口，无需给 core 加任何新方法）**：
> 1. **逐条预检（快速定位字段错误）**：`SchemaRegistry::global().validate_record_by_type(&rec)` 已现成存在（`schemas.rs:187`，内部经 `record_type_to_def` 映射到 `mtrace-records.schema.json` 的 14 个 `$defs`），导出器在 `row_to_record_json` 组装每条记录后立即调用，一旦非空错误列表立即报出 `record_type` 与具体字段路径，便于开发期一眼定位映射漏项；
> 2. **写盘前整包自验（最强兜底）**：`verify.rs` 的 `verify_package_files` 除逐条 `validate_record_by_type` 外，还做 manifest 校验、`memtrace_core::domain` 的 `validate_record_domain_codes` / `cross_record_slot_and_history_codes` 等**跨记录域一致性规则**（如 `branch_history` 与 revision/slot 引用关系）、文件 SHA-256 与 Ed25519 签名验证（`verify.rs:41,148,165-167`）。因此 Personal 导出器在 `build_manifest_and_files` 产出完整 `files: BTreeMap<String, Vec<u8>>` 后、**压缩/写盘前，直接调用同一个 `verify_package_files(files.clone(), &local_self_trust_policy)` 自验整包**（`local_self_trust_policy` 信任本次导出所用的签名公钥）——自验不过则拒绝产出文件。这从机制上保证「Personal 写出来的包，Server 的 `verify_package_files` 必然能过第一关」。

---

## 9. 对 `MemTrace Server` 的非破坏保护承诺（验收硬约束）

MP0 内核抽取期间，对 Server 的改动只允许"搬纯代码 + 留 re-export 兼容 + 换调共享纯函数"，并用以下硬门禁兜底：

1. `memtrace-store` 不新增任何个人版/SQLite 分支；不修改任何现有 PG 表 DDL 与 RLS 策略（`migrations/` 在 MP0 完全不动）；
2. 现有全部 **65 项 Rust 测试**（含 `mcp_protocol.rs` 的 12 工具断言、ContextPack 渲染断言、PG 迁移导入导出测试）原样全过，**不允许为了通过测试而放宽任何原有断言**；
3. `cargo clippy --workspace --all-targets --locked -- -D warnings` 保持 0 警告；
4. 新增纯函数/纯模块配套纯单元测试（`memtrace-core`、`memtrace-bundle` 内）覆盖边界（空候选、预算极小、非 active 程序提示、越界 quote 字节偏移、损坏 tar/超大条目拒绝、错误签名拒绝）；
5. `cargo deny check advisories licenses bans sources` 在引入 `rusqlite` 后仍全部通过（许可证 MIT、无新 banned/wildcard 违规）。
