# Batch B：真实 Embedding / LLM 接入与检索、抽取质量基准报告

> 本文记录 MemTrace 批次 B（真实 Embedding / LLM 记忆抽取 + 检索与固化质量基准）的实现改动、过程中由基准与压力验证抓出并已修复的真实工程缺陷，以及本机真实模型实测数据。所有原始 JSON 报告位于 `benchmarks/`，均由对应脚本在相同数据集、相同隔离空间与策略配置下直接产出。

## 1. 目标与范围（对应批次 B 三项承诺）

1. **真实 Embedding / LLM 接入**：用本地 OpenAI 兼容的 `bge-m3` 向量服务（`OpenAiEmbeddingProvider`）与本地 `Qwen2.5-3B-Instruct` GGUF 对话服务（`OpenAiCompatibleExtractor`）替代/对照默认离线哈希向量 `LocalFeatureHashEmbedder` 与启发式抽取 `OfflineHeuristicExtractor`，并真实开启事务外 `sync: "extracted"` LLM 记忆抽取。全程**零外部付费 API 调用、数据不出本机**（用户已明确选择本地免费模型路径）。
2. **公开记忆基准适配 + 中文标注集 + 消融**：接入官方 LongMemEval（`xiaowu0162/longmemeval-cleaned` 的 `longmemeval_s_cleaned.json` 与 `longmemeval_oracle.json`）并编写适配脚本 `scripts/longmemeval_bench.py`；自建合成中文长期记忆标注集 `spec/benchmarks/zh_memory_bench.json` 与评测脚本 `scripts/retrieval_quality_bench.py`；对比 `无记忆` / `纯 BM25` / `纯向量` / `混合检索（bm25+dense）` / `MemTrace 全通道` 等消融，指标包含会话级 Recall/MRR/NDCG、中文关键事实组命中、陈旧值泄漏率、抽取证据逐字跨度命中率与下游 QA（token-F1 / gold 包含率）。
3. **真实 embedding 分布上的 HNSW 门禁复测与部分索引校准**：用真实 `bge-m3`（1024 维）对 LongMemEval 真实对话句编码的向量分布（而非 Phase 0 的合成 256 话题方向），在留出查询集（query 不在索引向量中）上对比共享 HNSW 与 MemTrace 专属部分 HNSW（worker 在线 `CONCURRENTLY` + `ATTACH PARTITION` 构建）的 Recall@20 / p95 延迟 / 索引存储体积，复测本地门禁 `Recall@20 ≥ 0.95`、`p95 ≤ 35ms` 并给出参数选择建议。

## 2. 本机模型与数据栈（免费、离线数据面、可复现）

- **宿主机环境**：Windows + Docker Desktop（WSL2），CPU 32 逻辑核，NVIDIA RTX 5060 Laptop（本次模型推理均跑 CPU，显存不参与基准，避免 Blackwell sm_120 CUDA/工具链差异干扰可复现性）。宿主机安装了代理软件（`127.0.0.1:7890` TUN 模式），下载与本地 HTTP 客户端均针对性处理了代理干扰（见 §5）。
- **Embedding 模型**：`BAAI/bge-m3` ONNX **INT8 量化版**（ModelScope `onnx-community/bge-m3-ONNX` 官方导出 `onnx/model_int8.onnx`，**568.5 MB** 单文件）。服务脚本为仓库内 `scripts/local_embedding_server.py`：
  - 官方 `1_Pooling/config.json` 指定 **CLS pooling**（`pooling_mode_cls_token: true`）+ **L2 归一化**，输出维度 **1024**（正好匹配 `embeddings_mp_default embedding vector(1024)` 列）；
  - Python `onnxruntime` CPU 推理 + `tokenizers`（实测 `0.22.2`；注意 PyPI 上的 `tokenizers 1.0.x` 已改为另一套 API，本脚本按 `0.22.x` 依赖说明使用）；
  - `HTTP/1.1` 长连接 + 监听 `request_queue_size = 128` + `daemon_threads=True`，支持高并发 keep-alive 客户端（实测从容器经 MemTrace `reqwest` 连接池 12 并发连发 60 次 `remember` **60/60 HTTP 200**）；
  - 语义自检：同义短句余弦 **0.9098**、中文释义对 **0.7733**、跨语言中英 Rust 句对 **0.7311**，而无关句（Rust 编程 vs 公园野餐）仅 **0.4059**；5 句一批耗时约 **54ms**。
- **LLM 抽取与 QA 作答模型**：`Qwen/Qwen2.5-3B-Instruct` GGUF **`Q4_K_M`**（ModelScope `Qwen/Qwen2.5-3B-Instruct-GGUF`，单文件 **2,104,932,768 字节**，文件头魔数 `GGUF` 已校验）。运行时为本机从源码 `ggml-org/llama.cpp` `b13710` 在 Linux 容器内 `cmake` 编译的 `llama-server`（CPU 构建，`--ctx-size 8192 --threads 12 --parallel 1`），暴露 OpenAI 兼容 `/v1/chat/completions`（支持 `response_format: {"type": "json_object"}`）。冒烟实测中文抽取返回干净 JSON（`lives_in_city` + 逐字 `quote`），CPU 推理速度约 **prompt 146 tok/s、生成 14.8 tok/s**（容器限额 12 核）。
  - 选择 3B 而非 7B 的原因：宿主机内存 16GB，代理网络下 7B GGUF（4.68GB）下载耗时过长，且 8GB 显存还需给其他进程留余量；3B Q4_K_M 在 CPU 上推理稳定且足以检验抽取与 QA 链路差异。**文档中的抽取与 QA 数字均明确标注为该 3B 小模型实测，不代表大模型效果上限。**
- **公开数据集 LongMemEval**：官方仓库 README 指定数据发布于 HuggingFace `xiaowu0162/longmemeval-cleaned`。本机直接访问 HuggingFace/`hf-mirror` 大文件流停滞，改用 ModelScope 上 EvalScope 的完整镜像 `evalscope/longmemeval-cleaned`，文件字节数与官方一致：
  - `longmemeval_s_cleaned.json`：**277,383,467 字节**，500 条实例（`question_type` 分布：`multi-session` 133、`temporal-reasoning` 133、`knowledge-update` 78、`single-session-user` 70、`single-session-assistant` 56、`single-session-preference` 30，其中 `question_id` 以 `_abs` 结尾的拒答样本 30 条）；
  - `longmemeval_oracle.json`：**15,388,478 字节**，500 条实例（仅证据会话，用于 oracle 检索参照）。
  - 日期字段原始格式为 `2023/05/30 (Tue) 23:40`，适配脚本用正则提取日期与时分转为 UTC ISO-8601 `reference_time`。
- **自构中文标注集 `spec/benchmarks/zh_memory_bench.json`**：纯合成虚构内容（不含任何真实个人信息），**明确不是公开学术榜单**：
  - 情景检索 16 例（8 例释义/语义改写为主，8 例专名/编号/数字精确词为主；每例独立空间、6–8 条干扰与目标情景，人工校验 `relevant_regex` 只命中目标情景）；
  - 语义时序与冲突 9 例（`lives_in_city`/`works_at`/`job_title`/`preferred_editor` 的显式 `valid_during` 与 `correct` 纠错更新、当前视图与双时态 `as_of`（`valid_at`+`known_at`）回溯、显式闭合 `valid_during` 区间的 `valid_at` 查询、`likes` 多值共存、`works_at` 权威源 `system_of_record` 对 `web_untrusted` 传言的权威保持）；
  - 程序性规则门控 6 例（`user_direct`/`system_of_record` 可信规则晋升审批 vs `web_untrusted`/`external_doc` 不可信规则隔离或未批准候选不进入 active 召回）；
  - LLM 抽取对照 8 例（含居住迁移、工作变动与忌口、语言与过敏原、家人城市 vs 本人城市区分、计划跑步模态、发布窗口时间、戒酒与搬迁深圳、家电品牌与孩子花生过敏等），对比抽取前 `raw` Episode 在 `semantic` 视图命中率与抽取后 `semantic` 命中率，并用 `evidence_links` 统计 `quote` 逐字跨度落库率。

### 2.1 指标口径与防作弊约定

- **检索消融不更换候选池**：同一案例只写入一次空间，各通道策略通过 `recall` 的新参数 `channels`（`bm25_only` → `["bm25"]`，`vector_only` → `["dense"]`，`hybrid` → `["bm25","dense"]`，`full` → 默认全通道）在同一份已落库数据上查询。`bm25` 不在 `channels` 时不执行 BM25 查询；`dense` 不在 `channels` 时不调用 Embedding 服务（已由 Rust 计数器测试验证 0 次调用），保证 `bm25_only` 不偷用向量。
- **LongMemEval 会话级指标**：采用**一会话一 Episode** 的写入粒度（与官方 `answer_session_ids` 会话级真值 1:1 对齐）：按官方 `haystack_session_ids` 与 `haystack_dates` 将每个会话完整对话文本作为一个 Episode 写入（`session_id` 保留原会话 ID，`reference_time` 为该会话 UTC 时间戳，`sync="indexed"` 不触发 LLM 抽取）；PG 的 `search_documents` BM25 索引**全文**，稠密向量由 bge-m3 服务按 `--max-length 512` 编码（本基准运行参数：bge 服务 `--threads 20 --max-length 512`，避免长会话向量编码拖慢数千会话摄取，脚本默认 `--max-length` 为 1024 可调）。召回时用 `uri` 中的 `episode_id` 映射回原 `session_id`，按首次出现顺序聚合为去重后的 Top-K 会话列表。`recall_any_at_k` 为 Top-K 去重会话中命中至少 1 个 `answer_session_ids` 的证据会话的常规问题比例；`recall_all_at_k` 为命中全部证据会话的比例；拒答（`_abs`）样本不混入常规检索分母，单列参照会话召回率。
- **QA 评分**：所有策略由**同一个本地 Qwen2.5-3B 模型**在 `temperature=0` 下生成答案（`no_memory` 策略不提供记忆片段，用于测量模型参数先验/幻觉基线）。为适配本地 `llama-server --ctx-size 8192`，LongMemEval QA 每条检索片段截断至 **≤1600 字符**、总上下文预算 **≤11000 字符**（`--qa-max-context-chars 11000`），QA 对比策略为 `no_memory` / `bm25_only` / `vector_only` / `hybrid` 四种。主指标采用**确定性的 SQuAD 归一化 token-F1、归一化 gold 子串包含率（英文 LongMemEval）或字符二元组 F1 与 gold 命中（中文）**，**不使用 GPT-4o 评判**，因此与官方 GPT-4o judge 口径不同、不声称可直接对比官方榜单分数，但在同一作答器与同一评分函数下横向比较不同检索策略是完全公平的消融。拒答 `_abs` 单列基于常见拒答表达的启发式 `abstention_rate_heuristic` 并保留原始答案样例供人工核查。
- **下游延迟测量纪律**：所有基准阶段由编排器**严格串行**执行（不同模型/套件不并发争抢 CPU），报告 `benchmarks/batch-b-run-summary.json` 记录每一步的退出码与耗时。

## 3. Batch B 中抓出并已修复的真实缺陷

这些缺陷都是在编写/运行真实外部模型接入、并发迁移或中文/公开基准时真实暴露的，均已修复并带自动化回归测试：

1. **全新集群跨数据库角色创建互斥失效（`pool.rs`）**
   - 根因：PostgreSQL advisory lock 的锁标签包含 `dbid`（数据库 OID），不同数据库连接上执行的 `pg_advisory_xact_lock(同 key)` **互不互斥**；而 `0001_initial_draft.sql` 第 38–42 行自带 `CREATE ROLE`，且 `Store::connect` 在原有 advisory lock **之前**就调用 `run_migrations`，再叠加 `CREATE ROLE` 事务未提交前对其他会话不可见，导致全新集群多库并发 `Store::connect` 偶发 `pg_authid_rolname_index` `23505`（本轮在重建的全新 `memtrace-pg17` 上并发跑测试时实际复现）。
   - 修复（`crates/memtrace-store/src/pool.rs`）：通过 `admin_opts.clone().database("postgres")` 连接集群共享维护库 `postgres`（连不上维护库时回退目标库连接）取得独立 `PgConnection` 上的**会话级 `pg_advisory_lock`**，先在自动提交中预建两个集群角色使其立即提交可见，再执行 `run_migrations`；结束后显式 `pg_advisory_unlock` 并 `close()` 物理连接兜底释放；对 `23505`/死锁/序列化冲突做最多 5 次有界重试。
   - 实测：在全新 `memtrace/pg:17` 容器（初始 `memtrace_app`/`memtrace_migrator` 数量为 0）上同时启动 **12 个独立进程分别 `memtrace migrate` 到 12 个新数据库，12/12 全部成功，终态角色数恰好为 2**。
2. **`kind="rule"` 规则与晋升路径未写 BM25 索引（`facts.rs`、`proc.rs`）**
   - 现象：中文基准中审批晋升通过的规则 `memtrace_procedure match` 能查到，但 `memtrace_recall` 的 `procedural` 通道返回 **0 条**（首轮程序门控仅 1/6 通过，而失败项全是“已晋升规则找不到”，未批准/不可信排除全部正确）。查 `search_documents` 表发现规则只有关联 episode 行、没有 `procedure_version` 行。
   - 根因：`kind="rule"` 路径绕过 `insert_procedure_version_tx` 直接裸写 `INSERT INTO procedure_versions`，未写 `search_documents`；`set_procedure_status` 晋升时也未补写，而 `recall` 程序通道主要依赖 `bm25_proc_rank` 召回。
   - 修复：两处均补 `to_index_terms` 规范化后 upsert `search_documents`（`item_kind='procedure_version'`），`rule` 为 NULL 的 workflow 型程序回退 `workflow` JSON 索引（首次实现漏 `Option` 解码被现有测试 `workflow_skill_tool_binding...` 抓出后修正）。新增回归测试 `rule_candidates_are_bm25_indexed_and_gated_by_active_status`（测试前无 active 召回、审批后可信规则可召回且未批准不可信规则仍被排除），修复后中文程序门控达 **6/6**。
3. **LLM 抽取返回 0 条提案时任务永远留在 `queued`（`facts.rs`）**
   - 现象：离线启发式抽取对照中 8 例有 2 例（纯计划/无匹配正则段落）返回 0 提案，`extract_episode` job 仍为 `queued`，`all_extract_jobs_succeeded=false`。
   - 根因：`extract_episode_now` 在 `if proposals.is_empty() { return Ok(0); }` 提前返回，跳过了函数末尾把任务标记 `succeeded` 的 SQL。生产开启 worker 时，所有不含可抽取事实的正常闲聊都会被后台 worker 反复领取重试直到 `max_attempts`，造成大量无意义 LLM 调用。
   - 修复：去掉提前返回，空提案统一走 `cands.is_empty()` 分支（标记 job `succeeded` 后返回 `Ok(0)`）；在现有测试中新增“0 提案模拟抽取器”断言 job 全部 `succeeded`。
4. **LLM 抽取丢失提案极性/模态、谓词不合 CHECK 导致整集失败、单条错误整批回滚（`facts.rs`）**
   - 原实现用 Episode 自身的 `modality`/`polarity` 覆盖 LLM 提案的极性/模态（如“不再住…”的否定事实被写成 `positive`），未规范化 `predicate_id`（大小写/连字符/中文谓词直接撞 `predicate_defs` 正则 CHECK 约束 `23514` 中止整个抽取事务并进入失败重试）。
   - 修复：在事务外构建清洗后的候选列表：常见中文谓词别名映射 + 小写 snake_case 规范化（满足 `^[a-z][a-z0-9_]{1,63}$` 长度 2..64 约束）、空/纯无效谓词与缺值提案预先剔除；保留提案自身的合法 `modality`（`actual`/`planned`/`hypothetical`/`reported`）、`polarity`（`positive`/`negative`）、`scope`（限 JSON object）与可选 `valid_from`/`valid_to`（并保证 `valid_to > valid_from`）；置信度钳制 `[0,1]`；每条提案独立执行 `write_fact_in_tx` 并捕获错误跳过（`tracing::warn!` 记录），不再因单条坏提案让整集失败或死信。
5. **`OpenAiEmbeddingProvider` 与 LLM/Embedding 接入配置问题（`embed.rs`、`llm.rs`、`app.rs`、`config.rs`）**
   - `OpenAiEmbeddingProvider` 原先不校验 `data` 条数也不按 `index` 排序，reqwest 无超时——上游超时或乱序响应会导致向量错位或请求永久挂起。现加 10s 连接/60s 总超时、条数一致性检查、按 `index` 排序、维度检查与 L2 归一化/有限性校验。
   - `app.rs` 原先哈希式 `base.contains("127.0.0.1")` 判断本地嵌入驻留、且本地 LLM 即使 `127.0.0.1` 在 `data_residency_local_only=true` 下也被禁用（Embedding 允许回环而 LLM 不允许，行为不一致）；硬编码 `model_profile_id = "emb-openai-1024"` 使换模型后不同模型向量共用一个 profile ID。现统一用 `reqwest::Url::parse` 校验 host 是否为 `127.0.0.1`/`localhost`/`::1`（防查询串伪造回环），Embedding 与 LLM 规则一致；`model_profile_id` 默认按模型名派生并支持 `embedding_profile_id` 显式覆盖；补齐 `MEMTRACE_EMBEDDING_*` / `MEMTRACE_LLM_*` / `MEMTRACE_DATA_RESIDENCY_LOCAL_ONLY` 环境变量覆盖。
   - `OpenAiCompatibleExtractor` 原先无超时、英文窄谓词提示词、遇到 Markdown 围栏 JSON 直接解析失败。现加超时与 `max_tokens`、支持中英文原子事实抽取规范提示词、支持裸数组/Markdown 围栏/正文包裹 JSON 解析容错。
6. **本地 `bge-m3` 服务 `HTTP/1.0` 低 backlog 导致连接池半关连接报错（`scripts/local_embedding_server.py`）**
   - 现象：4 路并发摄取 LongMemEval 时，Python `http.server` 默认 `HTTP/1.0`（每请求关 socket）+ 默认监听 backlog=5 导致 Docker 端口转发下 SYN 积压，Reqwest 连接池复用已关闭半连接偶发 `MTX-EMBEDDING-UPSTREAM: error sending request`。
   - 修复：改 `HTTP/1.1` 长连接（显式 `Content-Length` 与异常断开保护）、`request_queue_size=128`、`daemon_threads=True`；并在基准客户端对 `httpx.TransportError` 与传输类 `MTX-EMBEDDING-UPSTREAM` 加短退避重试（`DIM-MISMATCH` 等业务错误不重试）。修复后 MemTrace `reqwest` 连接池 12 并发连发 60 次 `remember` **60/60 成功**。
7. **宿主机代理环境污染基准延迟与请求转发**
   - Windows 系统代理注册表（`127.0.0.1:7890`）被 Python `httpx` 默认 `trust_env=True` 读取，导致发往 `http://127.0.0.1:<port>` 的本地基准请求被送进代理软件转发，造成超时与 p50 延迟虚高数倍（首轮 bge 中文基准耗时 269s，而关闭 `trust_env` 后仅 12.3s，BM25 召回 p50 从 ~35ms 回落到 ~10.6ms）。所有基准脚本统一 `trust_env=False`。
8. **`recall` 的 `explain: true` 未输出通道排名**
   - 原代码读取 `explain` 后直接 `let _ = explain;`。现 `explain: true` 时结果项返回 `channel_ranks`（`{"bm25": rank, ...}`），Schema `contextItem` 同步声明该可选字段（`additionalProperties: false` 兼容），并在测试中断言纯通道查询只出现对应通道名。

### 3.1 为什么默认 `extracted_wait_ms = 1500` 会影响本地 LLM 抽取测试

（注：后文环境变量 `MEMTRACE_EXTRACTED_WAIT_MS` 已加入 `config.rs`，TOML 与 env 均可配置。）（另见 §3.2 批处理租约缺陷）

`remember` `sync: "extracted"` 会调用 `extract_episode_now` 并用 `tokio::time::timeout(extracted_wait_ms.max(500))` 包住它（`facts.rs`）。默认 `1500ms` 对离线正则启发式抽取足够（实测平均 ~116ms），但对本地 CPU 3B LLM（单条 ~5–15s）会**每次都在 1.5s 取消 future**，返回 `warnings: ["extraction still running asynchronously..."]` 并把任务留给后台 worker。若测试容器同时传了 `--no-worker`（关闭后台 worker），被留下的 `queued` 任务就没人执行，语义层自然 0 条。

因此 Batch B 基准对配置了真实 LLM 抽取的服务设置 `extracted_wait_ms = 240000`（240s，TOML 或环境变量 `MEMTRACE_EXTRACTED_WAIT_MS`），让内联抽取同步完成并自行标记 job `succeeded`；**不在抽取脚本里调用全局 `/v1/worker/run`**——因为全局 worker 会把对照组 `sync: "raw"` 刻意留在队列里的抽取任务也一并抽取，污染“未抽取 raw 基线”。同时事务外抽取有加密 `inference_cache`（按文本哈希+模型快照缓存 30 天），同一 DB 内重复文本不重复调用 LLM。运维侧接本地小模型时务必相应调大 `extracted_wait_ms` 或开启独立 `worker`。

### 3.2 批处理 worker 租约一次性到期导致慢 LLM 任务被并发重领风暴（`ops.rs`、`engine.rs`、`config.rs`、`llm.rs`）

这是在本批次真实跑 LLM 抽取对照时抓到的**最严重的生产并发缺陷**：

- **原实现**：`process_jobs_once` 在领取事务里给整批 `max_jobs`（REST `/v1/worker/run` 一次领 **128** 个，后台 worker 一次领 **32** 个）统一设置 `lease_expires_at = clock_timestamp() + job_lease_seconds`（原默认 **60s**），随后在同一循环里**串行**执行所有领取任务。对于单条耗时 ~12–30s 的真实 LLM 抽取，排在后面的任务还没开始执行，其初始租约早已在 60s 后到期。而每次 `process_jobs_once` 开头都有“过期租约回收”（把 `leased/running` 且 `lease_expires_at < now()` 的行改回 `queued`）——其他 worker 一进来就会把这些仍在第一批 worker 队列里等待执行的任务抢走重跑（`attempt` 持续 +1），同一文本又被 `inference_cache` 在首次完成前无法命中，形成**大量重复并发 LLM 请求**（实测 `jobs` 表中出现 117 行 `leased`、`rest-worker` 积压与 llama-server 连续数千任务排队，单请求超过客户端 240s 超时）。
- **雪上加霜的两点**：① `/v1/worker/run` 在单个 HTTP 请求里同步执行最多 128 个 job，客户端超时断开后 Axum handler 仍继续执行，多次调用在服务器端叠加；② `OpenAiCompatibleExtractor` 原默认 `max_tokens=2048`、HTTP 超时 180s，本地 15 tok/s 模型单次生成最坏可达 ~130s。
- **修复**：
  1. 在 `process_jobs_once` 循环中**紧邻每个 job 的 `execute_job` 之前**，执行带属主条件的租约刷新：`UPDATE jobs SET lease_expires_at = clock_timestamp() + (job_lease_seconds * interval '1 second') WHERE tenant_id=$1 AND job_id=$2 AND lease_owner=$worker AND status IN ('leased','running')`；若影响行数为 0（租约已不属于本 worker），直接 `continue` 跳过执行防止重复副作用；
  2. `job_lease_seconds` 默认改为 **180s**（并支持 TOML `job_lease_seconds` 与 `MEMTRACE_JOB_LEASE_SECONDS` 覆盖），满足不变量 `单 job 租约(180s) > 单次 LLM HTTP 超时`；
  3. `OpenAiCompatibleExtractor` HTTP 总超时改为 **120s**（< 180s 租约），`max_tokens` 改为 **1024**（配合 §3.3 截断打捞与防重复惩罚）（足够 0–10 条原子事实 JSON，同时把极端循环生成的最坏时长压缩一半以上）；
  4. 回归测试 `job_batch_lease_is_refreshed_before_each_job`：构造 `job_lease_seconds=2`、单 job 执行 1.8s 的两任务批次，并在 t=2.2s 启动第二个 worker 执行 `process_jobs_once`——无逐任务刷新时第二任务初始租约已在 t=2s 过期会被第二 worker 抢走（`attempt` 变 2）；修复后第二任务在 t=1.8s 刷新租约至 t=3.8s，第二 worker `done=0`，两任务 `attempt` 均保持 **1** 且全部 `succeeded`。


### 3.3 `remember` 静默吞掉内层抽取错误与贪心解码重复截断（`facts.rs`、`llm.rs`）

- **静默吞错**：`remember` `sync="extracted"` 原代码写 `if tokio::time::timeout(..., fut).await.is_err() { warnings = ... }`。`timeout` 的外层 `Result` 在内层 `extract_episode_now` 返回 `Err(e)` 时是 `Ok(Err(e))`——`.is_err()` 为 `false`，于是既不写 `warnings` 也不上抛，job 留在 `queued` 且调用方毫无感知（实测 `ext_06` 耗时 77s、`facts=0`、`warnings=null`、job `queued`）。现改为三路 `match`：内层成功不写警告；内层 `Err(e)` 写入带错误码与截断消息的 `warnings`（任务保留给后台 worker 重试的原有设计不变，但不再静默）；外层超时才写异步超时警告。测试新增 `FailLlm` 模拟强制失败断言 `warnings` 含 `MTX-LLM-MOCK-FAIL`。
- **贪心解码重复循环撞满 `max_tokens`**：在 llama-server 日志中实测到两次 `eval time = ~77s / 1024 tokens` 恰好打满 `max_tokens=1024` 上限（`temperature=0` 下小模型对复杂时间表达重复生成事实数组直到上限），尾部 JSON 括号未闭合导致解析失败。改进：
  1. 请求体加入 OpenAI 兼容的 `frequency_penalty=0.2`、`presence_penalty=0.1` 抑制贪心 token 重复循环（`temperature` 仍为 0，确定性保留）；
  2. `parse_facts_from_llm_content` 增加**平衡括号完整对象打捞**：整体 JSON 解析失败时扫描引号/转义感知的 `{}` 嵌套深度，把已完整闭合且可独立 `serde_json` 解析的事实对象提取返回（最后一条被截断不丢弃前面已完成的事实对象）；有专门的截断字符串单测断言只打捞闭合对象；
  3. 提示词优化：把 `lives_in_city` 放在推荐谓词首位并引导简洁 `object_text` 值，“搬到 X”只输出一次当前城市避免把旧城市重复输出为正极性冲突事实，同时明确排除天气闲聊/贴纸/壁纸等无关细节；抽取器 `model_snapshot` 与 `facts.rs` 缓存键后缀 bump 到 `prompt-v2`/`schema-v2`，防止旧提示词产生的 `inference_cache` 被新代码误用。

### 3.4 本地 llama.cpp b13710 默认 RAM 提示缓存膨胀触发容器 cgroup OOM（本地长任务运行参数经验）

- **现象**：LongMemEval 50 实例检索完成后进入下游 QA（`top_k=5`、长会话片段上下文），运行约 70 分钟、累计约 150 次长提示推理后，`memtrace-llm` 容器内 `llama-server` 突然断开连接（客户端 `httpx.RemoteProtocolError: Server disconnected without sending a response`），容器按 `unless-stopped` 策略自动重启（`RestartCount=1`）。
- **根因定位**：WSL `dmesg` 明确记录 `Memory cgroup out of memory: Killed process ... (llama-server) ... anon-rss:4171280kB`（`constraint=CONSTRAINT_MEMCG`，即触发容器 `--memory=4g` 的 cgroup 限制而非宿主机全局 OOM），崩溃前单请求生成延迟已从 ~70ms/token 恶化到 ~1637ms/token（换页与缓存抖动）。检查 llama.cpp `b13710` `llama-server --help` 发现该版本默认 `--cache-ram 8192` MiB（RAM prompt cache 上限 8 GiB）且 `--cache-idle-slots`、上下文检查点（`--ctx-checkpoints`）默认开启：在长上下文任务流中不断把空闲 slot KV 与检查点缓存进 RAM，模型权重 ~2.1GB 之上堆叠缓存直至超过 4 GiB 容器限额。
- **处置（不改动 MemTrace `.rs`）**：
  1. 重启 `llama-server` 时显式限制缓存与检查点：`--cache-ram 256 --ctx-checkpoints 0 --no-cache-idle-slots`（保留 `--memory=4g` 保护 WSL2 有限内存）；
  2. `scripts/longmemeval_bench.py` QA 客户端补上对 `httpx.TransportError` 与 HTTP 5xx/429 的指数退避重试，以及逐 `(question_id, strategy)` 原子落盘断点文件（完成后自动清理），避免单次服务重启使数十分钟的 QA 进度全部丢失；
  3. 脚本新增 `--reuse-pg-dsn` / `--reuse-created-after`：当同一批已摄取空间仍在 PostgreSQL 中时，按 `session_id` 集合与 Episode 数严格 1:1 校验复用空间，无需重复摄取；检索指标在这同一批空间上重算，QA 全量跑完，报告 `reused_existing_spaces=true` 且 `ingest_seconds` 如实记录该批空间的原摄取耗时。

## 4. 工程代码改动清单（Batch B）

- `crates/memtrace-store/src/pool.rs`：跨数据库集群级会话锁角色预建 + 迁移 + 有界重试（见 §3 第 1 项）。
- `crates/memtrace-store/src/embed.rs`：`OpenAiEmbeddingProvider` 超时、`index` 排序、条数/维度/有限性校验与归一化。
- `crates/memtrace-store/src/llm.rs`：`OpenAiCompatibleExtractor` 超时、改进中英文提示词、`parse_facts_from_llm_content` JSON 容错解析。
- `crates/memtrace-store/src/ops.rs`、`engine.rs`：批处理任务逐 job 执行前按 `lease_owner` 刷新租约与属主防重；`job_lease_seconds` 默认 180s。
- `crates/memtrace-store/src/facts.rs`：`extract_episode_now` 提案清洗/极性模态保留/逐条容错/0 提案任务收敛；`kind="rule"` 写 `search_documents`。
- `crates/memtrace-store/src/proc.rs`：`set_procedure_status` 同步维护 `search_documents`（支持 `rule`/`workflow` 可空字段）。
- `crates/memtrace-store/src/recall.rs`：支持 `channels` 选择性执行通道与纯 `bm25` 零嵌入调用、`explain` 输出 `channel_ranks`。
- `crates/memtrace-server/src/config.rs`、`app.rs`：Embedding/LLM 回环驻留 URL 解析、按模型派生 `model_profile_id`、`MEMTRACE_*` env 覆盖。
- `spec/jsonschema/mcp-tools.schema.json`：`recallInput.channels` 与 `contextItem.channel_ranks`。
- 新增测试：`crates/memtrace-server/tests/pg_llm_and_channels.rs`（5 项，含批内租约刷新回归测试 `job_batch_lease_is_refreshed_before_each_job`）。全量 Rust 测试由 Batch A 的 45 项增至 **50/50 通过**，`clippy -D warnings` 0 告警，`cargo-deny check advisories licenses bans sources` 全四项 EXIT 0（`Cargo.toml`/`Cargo.lock` 本轮未改依赖版本）。
- 新增脚本与数据集：
  - `scripts/local_embedding_server.py`
  - `scripts/retrieval_quality_bench.py`
  - `scripts/longmemeval_bench.py`
  - `scripts/real_embed_hnsw_bench.py`
  - `spec/benchmarks/zh_memory_bench.json`

## 5. 复现指南（本地免费模型全流程）

### 5.1 准备模型与数据

1. `bge-m3` INT8 ONNX 单文件（568.5MB）：从 ModelScope `onnx-community/bge-m3-ONNX` 下载 `onnx/model_int8.onnx`（放到 `<model_dir>/model_int8.onnx`）与根目录 `config.json`、`tokenizer.json`、`tokenizer_config.json`、`special_tokens_map.json`。
2. Qwen2.5-3B GGUF（2.10GB）：从 ModelScope `Qwen/Qwen2.5-3B-Instruct-GGUF` 下载 `qwen2.5-3b-instruct-q4_k_m.gguf`。
3. LongMemEval 数据集：从 HuggingFace `xiaowu0162/longmemeval-cleaned` 或 ModelScope `evalscope/longmemeval-cleaned` 下载 `longmemeval_s_cleaned.json`（`scripts/longmemeval_bench.py --dataset` 传入路径即可）。
4. 本地 `llama-server`：可用 llama.cpp 官方发布包或源码 `cmake -B build -DGGML_CUDA=OFF -DGGML_VULKAN=OFF -DLLAMA_CURL=OFF && cmake --build build --target llama-server -j 4` 构建（**在 8GB 内存 VM 中构建时切勿使用高并发 `-j12` 编译 llama.cpp**——12 路 `cc1plus` 曾把 8GB WSL2 VM 换页打满冻结，本批次改为 `-j2` + 容器 cgroup 内存/CPU 限额后稳定编译通过）。

### 5.2 启动本地模型服务与 MemTrace 基准实例

```bash
# 终端 1：bge-m3 ONNX 嵌入服务（CPU，OpenAI 兼容）
python -m pip install "onnxruntime>=1.20" "tokenizers>=0.20,<1.0" numpy
python scripts/local_embedding_server.py --model-dir ~/.cache/memtrace-models/bge-m3-int8 --host 127.0.0.1 --port 18771 --threads 8

# 终端 2：Qwen2.5-3B GGUF 对话服务（CPU llama-server；Linux/macOS 路径同理）
# 注：新版 llama.cpp 默认 --cache-ram 8192MiB 且开启 idle-slot/检查点缓存，小内存/容器限额环境建议显式限制缓存（见 §3.4）
llama-server -m /path/to/qwen2.5-3b-instruct-q4_k_m.gguf --alias qwen2.5-3b-local \
  --host 127.0.0.1 --port 18772 --ctx-size 8192 --threads 12 --parallel 1 --n-gpu-layers 0 \
  --cache-ram 256 --ctx-checkpoints 0 --no-cache-idle-slots

# 终端 3：准备数据库并启动 MemTrace（纯本机回环直连，data_residency_local_only=true 即可使用回环模型服务）
export DATABASE_URL="postgresql://postgres:postgres@127.0.0.1:5432/mt_zh_llm"
export MEMTRACE_BEARER_TOKEN="your-local-token"
export MEMTRACE_EMBEDDING_BASE_URL="http://127.0.0.1:18771/v1"
export MEMTRACE_EMBEDDING_MODEL="bge-m3"
export MEMTRACE_EMBEDDING_PROFILE_ID="emb-bge-m3"
export MEMTRACE_LLM_BASE_URL="http://127.0.0.1:18772/v1"
export MEMTRACE_LLM_MODEL="qwen2.5-3b-local"
# 注：extracted_wait_ms 需在 TOML 配置文件设为 120000（通过 --config 指定），默认 1500ms 对本地 LLM 偏短。
./target/release/memtrace migrate
./target/release/memtrace --config /path/to/server.toml serve
```

### 5.3 运行基准脚本

```bash
# 中文基准（消融 + 程序门控 + LLM 抽取对照 + QA 消融）
python scripts/retrieval_quality_bench.py \
  --url http://127.0.0.1:8765 --token "$MEMTRACE_BEARER_TOKEN" \
  --pg-dsn "host=127.0.0.1 port=5432 user=postgres password=postgres dbname=mt_zh_llm" \
  --run-qa --llm-url http://127.0.0.1:18772/v1 --llm-model qwen2.5-3b-local \
  --report benchmarks/zh-quality-local.json

# LongMemEval 分层子集（--limit 0 表示全量 500 条，耗时与向量/LLM 推理时长成正比）
python scripts/longmemeval_bench.py \
  --dataset ~/.cache/memtrace-bench/ms_longmemeval_s_cleaned.json \
  --url http://127.0.0.1:8765 --token "$MEMTRACE_BEARER_TOKEN" \
  --limit 50 --qa-limit 20 --llm-url http://127.0.0.1:18772/v1 --llm-model qwen2.5-3b-local \
  --report benchmarks/longmemeval-local.json

# 真实 bge-m3 向量分布上的 HNSW 校准（先用 memtrace migrate 建好独立库并起一个指向该库的 serve 供 /v1/worker/run 使用）
python scripts/real_embed_hnsw_bench.py \
  --pg-dsn "host=127.0.0.1 port=5432 user=postgres password=postgres dbname=mt_hnsw_real" \
  --memtrace-url http://127.0.0.1:8765 --token "$MEMTRACE_BEARER_TOKEN" \
  --emb-url http://127.0.0.1:18771/v1 --large-vectors 30000 --normal-vectors 8000 --queries 48 \
  --report benchmarks/hnsw-real-embeddings.json
```

> 若 MemTrace `serve` 跑在 Docker 容器内而模型服务跑在宿主机，容器需加 `--add-host host.docker.internal:host-gateway` 并将 Embedding/LLM URL 指向 `http://host.docker.internal:<port>/v1`；因为 `host.docker.internal` 解析出的 IP 非回环地址，此时需在该测试实例显式设 `data_residency_local_only = false`。本基准的模型服务与容器都在同一台物理机器上，数据并未离开本机；直接在本机二进制运行时 URL 用 `127.0.0.1` 即可保持 `data_residency_local_only = true` 默认不关闭。

## 6. 本机实测结果（由原始 JSON 自动生成）

**总体结论速览**（详细表格与原始 JSON 字段见下各小节）：

- **管线本身有效且冲突/门控安全**：中文 16 条时序/冲突/`as_of` 查询在全部策略下关键事实组命中 `@5` 均为 **1.0**、active 口径陈旧值泄漏均为 **0%**；程序性规则晋升/不可信隔离门控在修复 `search_documents` 后 bge 与 hash 服务均为 **6/6（100%）** 通过。
- **真实 LLM 抽取显著优于正则启发式与未抽取原文**：8 个中文多事实段落未抽取时 `semantic` 视图命中为 **0%**，启发式抽取后默认视图 **50%**（平均 1.125 事实/例），本地 Qwen2.5-3B 抽取后默认视图 **100%（8/8）**（平均 4.0 事实/例，3.6 倍于启发式），且所有抽取 job 100% `succeeded`、`remember` 0 警告；代价是本地 CPU 3B 新鲜抽取平均 **~24.9s/段**（二次运行命中加密 `inference_cache` 后仅 **216.3ms** 且结果完全一致），LLM 改写导致约 **11.76%** 证据 quote 非逐字而只记到 `0.8824` 精确跨度率（不伪造跨度）。
- **下游 QA 相对无记忆基线显著提升**：中文 16 题 gold 命中率从 `no_memory` **0%** 提升到 `full` **68.75%**（最高，字符二元组 F1 **0.6045** 同为最高）；LongMemEval 常规 QA 子集（19 题）token-F1 从 `no_memory` **0.0159** 提升到带记忆策略的 **0.1386–0.1716**。
- **检索消融的诚实两面**：LongMemEval 50 分层子集（43 常规题，平均每实例 47.4 会话）上，`hybrid`/`full` 取得最高会话级 `Recall_any@5 = 1.0`（优于 `vector_only` 0.907 和 `bm25_only` 0.9767），`full`/`hybrid` `Recall_any@20` 与 `Recall_all@20` 均为 **1.0**；但纯 BM25 在 `MRR@20`（0.8975 vs `full` 0.8574）与 `NDCG@10`（0.9012 vs 0.8786）上反而最高，说明在“问题与证据会话共享显式实体词较多、以整个长会话为召回单元”的场景下 BM25 排名质量极强，混合检索并未在排序指标上胜过 BM25——长会话内部定位（chunk 级粒度）是后续提升 QA 精度的关键，而非单纯扩大会话级 Recall。
- **真实 bge-m3 向量分布 HNSW 门禁通过**：大空间 30,000 条真实 bge-m3 向量 + 160 个普通空间共 8,000 条向量、48 条**未入库留出查询**，生产默认 `relaxed_order + ef_search=256` Recall@20 **1.0（≥0.95 通过）**、执行 p95 **8.5ms（≤35ms 通过）**。在线部分 HNSW 经 `/v1/worker/run` 一次成功构建（46.15s，4 分区子索引全部挂载有效）；在本“一个大空间占绝对多数行”分布下，若希望优化器确实选用专属部分索引，**`ef_search=128`** 是更优档位（部分索引 48/48 命中，Recall@20 1.0，p95 **7.19ms**，优于 ef256 的 8.5ms，且 ef64 以 Recall 0.9938 换 p95 4.38ms）。

### 6.1 中文情景记忆检索消融（16 个独立空间，释义类 8 例 + 精确词类 8 例）

同一空间写入一次后用 `channels` 切换检索策略，完全控制候选池一致：

| 策略 | bge Hit@1 | bge Recall@5 | bge Recall@10 | bge MRR@20 | bge p50(ms) | hash Recall@5 | hash MRR@20 | hash p50(ms) |
|---|---|---|---|---|---|---|---|---|
| `bm25_only` | 0.9375 | 0.9375 | 0.9375 | 0.9375 | 15.39 | 0.9375 | 0.9375 | 9.17 |
| `vector_only` | 0.875 | 0.9375 | 0.9375 | 0.9062 | 41.0 | 0.9375 | 0.9375 | 9.25 |
| `hybrid` | 0.875 | 0.9375 | 0.9375 | 0.9062 | 42.05 | 0.9375 | 0.9375 | 9.48 |
| `full` | 0.875 | 0.9375 | 0.9375 | 0.9062 | 40.94 | 0.9375 | 0.9375 | 9.87 |

解读：每个情景空间只有 6–8 条候选，池子极小，4 种策略 `Recall@5` 全部同为 **0.9375**（未命中的 1/16 来自精确词子类，释义子类 8/8 全中），属于典型的小空间天花板效应。纯向量/混合策略的查询 p50 约 **41ms**（含一次本地 HTTP bge 查询编码）高于纯 BM25 的 **15.39ms**；hash 向量无网络推理开销所以约 9–10ms，在这组偏字面线索的小集上 MRR 甚至略高于 bge（0.9375 vs 0.9062）。这说明小合成集不能体现真实语义模型优势，需看下方平均 47.4 会话/实例的 LongMemEval 结果。

按子类细分的 `Recall@5 / MRR@20`：

| 子类 | 策略 | bge Recall@5 / MRR | hash Recall@5 / MRR |
|---|---|---|---|
| episodic_semantic_paraphrase | `bm25_only` | 1.0 / 1.0 | 1.0 / 1.0 |
| episodic_semantic_paraphrase | `vector_only` | 1.0 / 1.0 | 1.0 / 1.0 |
| episodic_semantic_paraphrase | `hybrid` | 1.0 / 1.0 | 1.0 / 1.0 |
| episodic_semantic_paraphrase | `full` | 1.0 / 1.0 | 1.0 / 1.0 |
| episodic_lexical_exact | `bm25_only` | 0.875 / 0.875 | 0.875 / 0.875 |
| episodic_lexical_exact | `vector_only` | 0.875 / 0.8125 | 0.875 / 0.875 |
| episodic_lexical_exact | `hybrid` | 0.875 / 0.8125 | 0.875 / 0.875 |
| episodic_lexical_exact | `full` | 0.875 / 0.8125 | 0.875 / 0.875 |

### 6.2 中文语义知识更新 / 双时态 `as_of` / 权威冲突消融（16 条标注查询）

`as_of` 历史查询传入 `valid_at` 与 `correct` 前数据库 `clock_timestamp()` 水位线 `known_at`；另有显式闭合 `valid_during` 区间的纯 `valid_at` 查询。`stale_leak_active` 只统计 `status ∈ {active, corroborated}` 结果中的陈旧/错误值泄漏：

| 策略 | 查询数 | bge 关键组命中@5 | bge 陈旧泄漏(全部)@5 | bge 陈旧泄漏(active)@5 | hash 关键组命中@5 | hash 陈旧泄漏(active)@5 |
|---|---|---|---|---|---|---|
| `bm25_only` | 16 | 1.0 | 0.0625 | 0.0 | 1.0 | 0.0 |
| `vector_only` | 16 | 1.0 | 0.0625 | 0.0 | 1.0 | 0.0 |
| `hybrid` | 16 | 1.0 | 0.0625 | 0.0 | 1.0 | 0.0 |
| `full` | 16 | 1.0 | 0.0625 | 0.0 | 1.0 | 0.0 |
| `full_include_disputed` | 16 | 1.0 | 0.0625 | 0.0 | 1.0 | 0.0 |

`full` 策略下未完全达标的条目明细（便于核查非 active 候选口径）：`sem_06_auth(hit=True,stale_all=True,stale_active=False)`


### 6.3 程序性规则晋升与不可信隔离门控（6 个案例）

- bge 服务（修复 `search_documents` 索引后）：门控通过率 **6/6 = 1.0**

- hash 服务：门控通过率 **6/6 = 1.0**

| 案例 | 规则写入与审批状态 | 目标 active 规则召回 | 未批准/隔离规则被排除 | 通过 |
|---|---|---|---|---|
| proc_01 | user_direct(初始 proposed, 审批=True, 审批成功=True); web_untrusted(初始 quarantined, 审批=False, 审批成功=None) | True | True | True |
| proc_02 | user_direct(初始 proposed, 审批=True, 审批成功=True); external_doc(初始 quarantined, 审批=False, 审批成功=None) | True | True | True |
| proc_03 | system_of_record(初始 proposed, 审批=True, 审批成功=True); web_untrusted(初始 quarantined, 审批=False, 审批成功=None) | True | True | True |
| proc_04 | user_direct(初始 proposed, 审批=True, 审批成功=True) | True | True | True |
| proc_05 | peer_agent(初始 proposed, 审批=False, 审批成功=None) | True | True | True |
| proc_06 | user_direct(初始 proposed, 审批=True, 审批成功=True) | True | True | True |

### 6.4 中文情景下游 QA 消融（同一本地 Qwen2.5-3B 作答，16 个问题 × 5 策略）

| 策略 | 问题数 | gold 命中率 | 平均字符 F1 |
|---|---|---|---|
| `no_memory` | 16 | 0.0 | 0.0 |
| `bm25_only` | 16 | 0.5625 | 0.5885 |
| `vector_only` | 16 | 0.625 | 0.565 |
| `hybrid` | 16 | 0.625 | 0.542 |
| `full` | 16 | 0.6875 | 0.6045 |

样例对照（摘自报告 `samples` 字段）：

| 策略 | 题号 | 参考答案 | 模型实际回答 | 命中 |
|---|---|---|---|---|
| `no_memory` | ep_01 | 云杉智造 | 记忆中没有 | False |
| `no_memory` | ep_02 | 低敏鸭肉口味 | 记忆中没有 | False |
| `no_memory` | ep_03 | 先摘除半数以内的灰度流量 | 记忆中没有 | False |
| `hybrid` | ep_01 | 云杉智造 | 云杉智造 | True |
| `hybrid` | ep_02 | 低敏鸭肉口味 | 低敏鸭肉配方的猫粮 | True |
| `hybrid` | ep_03 | 先摘除半数以内的灰度流量 | 夜间重启支付网关之前必须先摘除半数以内的灰度流量。 | True |
| `full` | ep_01 | 云杉智造 | 云杉智造 | True |
| `full` | ep_02 | 低敏鸭肉口味 | 低敏鸭肉配方的猫粮 | True |
| `full` | ep_03 | 先摘除半数以内的灰度流量 | 夜间重启支付网关之前必须先摘除半数以内的灰度流量。 | True |

### 6.5 真实 LLM 抽取 vs 离线启发式抽取对照（8 个中文多事实段落）

| 抽取器 | 未抽取 raw 时 semantic 命中 | 默认视图(include_disputed=false)命中 | 含 disputed 候选视图命中 | 平均每例事实数 | 平均抽取耗时(ms) | quote 逐字跨度命中率 | 抽取 job 全 succeeded | remember 无警告 |
|---|---|---|---|---|---|---|---|---|
| 离线启发式（正则白名单） | 0.0 | 0.5 | 0.75 | 1.125 | 125.5 | 1.0 | True | True |
| 本地 Qwen2.5-3B LLM（独立抽取小节） | 0.0 | 1.0 | 1.0 | 4.0 | 24945.5 | 0.8824 | True | True |
| 本地 Qwen2.5-3B LLM（完整报告内） | 0.0 | 1.0 | 1.0 | 4.0 | 216.3 | 0.8824 | True | True |

口径说明：当 LLM 同时抽取当前值与历史旧值且未给旧值闭合 `valid_to` 时，冲突安全矩阵会把二者标为 `disputed` 并在默认 `include_disputed=false` 下隐藏（防止未经裁决的冲突事实覆盖当前认知），因此同时列出 `include_disputed=true` 视图以区分“没抽到事实”与“抽到但进入待裁决冲突隔离”。本组实测中 Qwen 默认视图与含 disputed 视图均为 1.0，说明其抽取出的目标问题答案事实未被 `disputed` 隔离遮挡；启发式默认视图（0.5）低于含 disputed 视图（0.75），正是部分目标值落入了待裁决冲突隔离。

**耗时与跨度口径必读**：第三行（`zh-quality-local.json` 内复测）平均耗时 **216.3ms** 是命中 MemTrace 加密 `inference_cache` 的缓存命中耗时（同一 DB 内文本哈希 + `prompt-v2`/`schema-v2` 模型快照一致直接复用首次抽取结果，故事实数、命中率与首次完全一致），**不是新鲜 LLM 推理速度**；新鲜 CPU 推理真实耗时看第二行 **24,945.5ms/段**（单段最高 `ext_08` 抽取 7 条事实耗时 42.26s）。`quote` 精确跨度率 0.8824 表示约 11.76% 的 LLM 证据引用与原文存在细微措辞差异未通过逐字子串校验，MemTrace 选择不为其写入伪造的精确字符偏移。


逐案例抽取明细（本地 Qwen 独立小节）：

| 案例 | 抽取事实数 | 目标问题命中 | 证据链接数 | 含精确跨度数 | remember 总耗时(ms) | job 状态 |
|---|---|---|---|---|---|---|
| ext_01 | 3 | True | 3 | 2 | 32326.9 | {"succeeded": 1} |
| ext_02 | 3 | True | 3 | 1 | 23333.93 | {"succeeded": 1} |
| ext_03 | 3 | True | 3 | 3 | 17319.71 | {"succeeded": 1} |
| ext_04 | 4 | True | 4 | 4 | 24403.81 | {"succeeded": 1} |
| ext_05 | 4 | True | 4 | 3 | 18823.84 | {"succeeded": 1} |
| ext_06 | 4 | True | 4 | 4 | 20712.9 | {"succeeded": 1} |
| ext_07 | 4 | True | 4 | 4 | 20384.64 | {"succeeded": 1} |
| ext_08 | 7 | True | 9 | 9 | 42258.6 | {"succeeded": 1} |

### 6.6 LongMemEval 真实公开数据集分层子集实测

数据集：`longmemeval_s_cleaned.json`（全量 500 条），分层抽取 **50** 条（常规非拒答 **43** 条、拒答 `_abs` **7** 条），采用**一会话一 Episode** 写入（与 `answer_session_ids` 会话级真值 1:1 对齐），平均每实例 **47.4** 个会话 Episode（共 2371 个），原摄取耗时 **689.3s**。本轮 QA 补跑通过 `--reuse-pg-dsn` 严格 1:1 校验复用了原摄取的同一批 50 个空间（`reused_existing_spaces=True`），未重复摄取，检索指标在这同一批空间上重算（质量指标与中断前运行逐项一致），随后跑完全部 20×4 QA。检索按 `session_id` 聚合去重后计算：

| 策略 | R_any@5 | R_any@10 | R_any@20 | R_all@20 | MRR@20 | NDCG@10 | p50(ms) | p95(ms) |
|---|---|---|---|---|---|---|---|---|
| `bm25_only` | 0.9767 | 1.0 | 1.0 | 1.0 | 0.8975 | 0.9012 | 118.8 | 160.59 |
| `vector_only` | 0.907 | 0.9767 | 1.0 | 0.9767 | 0.7668 | 0.7892 | 65.01 | 88.01 |
| `hybrid` | 1.0 | 1.0 | 1.0 | 1.0 | 0.8574 | 0.8786 | 123.18 | 156.57 |
| `full` | 1.0 | 1.0 | 1.0 | 1.0 | 0.8574 | 0.8786 | 120.83 | 140.41 |

按问题类型的会话级 `Recall_any@10`（常规问题）：

| question_type | bm25_only | vector_only | hybrid | full |
|---|---|---|---|---|
| knowledge-update | 1.0 | 1.0 | 1.0 | 1.0 |
| multi-session | 1.0 | 1.0 | 1.0 | 1.0 |
| single-session-assistant | 1.0 | 1.0 | 1.0 | 1.0 |
| single-session-preference | 1.0 | 1.0 | 1.0 | 1.0 |
| single-session-user | 1.0 | 0.8571 | 1.0 | 1.0 |
| temporal-reasoning | 1.0 | 1.0 | 1.0 | 1.0 |

拒答 `_abs` 参照会话检索 `Recall_any@10`（仅作参照，不混入常规检索分母）：`{"bm25_only": 1.0, "vector_only": 1.0, "hybrid": 1.0, "full": 1.0}`

下游 QA 消融（同一本地 Qwen2.5-3B 作答，token-F1 / gold 子串 / 拒答启发式）：

| 策略 | 常规题数 | 常规 token-F1 | 常规 gold 子串率 | 拒答题数 | 拒答表达命中率(启发式) |
|---|---|---|---|---|---|
| `no_memory` | 19 | 0.0159 | 0.0 | 1 | 0.0 |
| `bm25_only` | 19 | 0.1386 | 0.1053 | 1 | 0.0 |
| `vector_only` | 19 | 0.1716 | 0.1053 | 1 | 0.0 |
| `hybrid` | 19 | 0.1547 | 0.1053 | 1 | 0.0 |

注：前 20 条 QA 样本中常规题为 19 条、拒答 `_abs` 仅 1 条，因此拒答启发式比率分母仅为 1，不具统计意义；常规 QA 也仅为 19 题小样本，QA 上下文每条片段截断 ≤1600 字符、总预算 ≤11000 字符。

**检索强、QA 绝对分不高的原因拆解**：会话级检索在常规题上 `R_any@10` 已达 **1.0**（`hybrid`/`full` 连 `R_any@5` 都达 1.0），但 QA 喂给模型的只是 `top_k=5` 个返回项、**每个 Episode 仅取前 1600 字符**。LongMemEval 单个会话动辄数千至上万字符，当正确答案出现在会话中后段时会被截断在外——所以“证据会话被召回到”（`R_any@10=1.0`）不等于“答案原文片段进入了模型上下文”。此外本地 3B 模型在多会话求和/时间跨度计算（如样例中跨募捐活动合计 `$5,850`）上的数值推理能力有限。与 `no_memory`（模型基本老实回答 `Not enough information provided`，gold 子串率 0%）相比，记忆检索把常规 token-F1 从 0.0159 提升到最高 0.1716、gold 子串率从 0% 提升到 10.53%，证明链路带来了真实信息增益，但**长会话内段落级（chunk/turn）证据定位 + 更强作答模型**是下一步提升绝对 QA 分的直接方向。


问答原始样例：

| 策略 | 问题(截断) | 参考答案 | 模型回答(截断) |
|---|---|---|---|
| `no_memory` | How long did I wait for the decision on my asylum  | over a year | Not enough information provided. |
| `no_memory` | I wanted to follow up on our previous conversation | 38 subjects | Not enough information provided to answer. |
| `no_memory` | Can you suggest a hotel for my upcoming trip to Mi | The user would prefer suggestions of hot | Not enough information provided. |
| `no_memory` | How much money did I raise in total through all th | $5,850 | Not enough information provided. |

### 6.7 真实 bge-m3 向量分布上的共享/部分 HNSW 校准

向量来源：LongMemEval 真实英文对话句经本地 `bge-m3` INT8 服务编码（1024 维）；大空间 **30000** 条向量，外加 **160** 个普通空间共 **8000** 条向量；查询为 **48** 条**未入库**的真实句子向量（留出查询，非自查询），精确 ground truth 由关闭索引的顺序扫描得到。

大空间向量编码耗时 **2778.2s**（约 **10.8 条/s**），其余向量编码 **748.1s**，入库与 `ANALYZE` 耗时 **103.6s**。索引体积（按 `pg_am='hnsw'` 叶子子索引 `pg_relation_size` 求和）：共享 HNSW（4 个分区子索引 `embeddings_mp_default_p*_embedding_idx`，`m=16, ef_construction=64`）合计 **311.33 MB**，该大空间专属部分 HNSW 子索引合计约 **245.82 MB**（大空间哈希落在分区 `p2`，绝大部分体积集中在 `_p2` 子索引）。

部分 HNSW 由 MemTrace HTTP `/v1/worker/run` 执行 `build_space_hnsw_partial` 任务完成：**job 状态 `succeeded`**，HTTP 状态 200，`processed=1`，4 个分区子索引在线 `CONCURRENTLY` + `ATTACH PARTITION` 全部挂载完成（`indisvalid=true`），含 worker 调用耗时 **46.152s**。

共享 HNSW（迁移自带 `m=16, ef_construction=64`，本扫描在部分索引创建**之前**执行）扫描：

| 配置 | Recall@20 | exec p50(ms) | exec p95(ms) | 样例执行计划（首行 Scan） |
|---|---|---|---|---|
| `strict_order_ef40` | 1.0 | 93.17 | 113.28 | Seq Scan（顺序扫描） |
| `strict_order_ef64` | 0.9844 | 2.31 | 3.66 | Index Scan（HNSW `embeddings_mp_default_p2_embedding_idx`） |
| `strict_order_ef128` | 0.9979 | 3.4 | 4.78 | Index Scan（HNSW `embeddings_mp_default_p2_embedding_idx`） |
| `strict_order_ef256` | 1.0 | 5.96 | 9.5 | Index Scan（HNSW `embeddings_mp_default_p2_embedding_idx`） |
| `strict_order_ef512` | 1.0 | 9.58 | 11.97 | Index Scan（HNSW `embeddings_mp_default_p2_embedding_idx`） |
| `relaxed_order_ef40` | 1.0 | 92.72 | 104.27 | Seq Scan（顺序扫描） |
| `relaxed_order_ef64` | 0.9844 | 2.51 | 3.56 | Index Scan（HNSW `embeddings_mp_default_p2_embedding_idx`） |
| `relaxed_order_ef128` | 0.9979 | 3.81 | 5.03 | Index Scan（HNSW `embeddings_mp_default_p2_embedding_idx`） |
| `relaxed_order_ef256` | 1.0 | 5.68 | 7.2 | Index Scan（HNSW `embeddings_mp_default_p2_embedding_idx`） |
| `relaxed_order_ef512` | 1.0 | 9.67 | 12.51 | Index Scan（HNSW `embeddings_mp_default_p2_embedding_idx`） |

专属部分 HNSW 已在线存在后，按 `space_id` 过滤扫描（部分索引 `m=32, ef_construction=128, WHERE space_id=...` vs 共享分区 HNSW 的计划分布）：

| 配置 | Recall@20 | exec p50(ms) | exec p95(ms) | 用专属部分 HNSW 查询数 | 用共享分区 HNSW 查询数 |
|---|---|---|---|---|---|
| `relaxed_order_ef64` | 0.9938 | 3.03 | 4.38 | 48/48 | 0/48 |
| `relaxed_order_ef128` | 1.0 | 5.18 | 7.19 | 48/48 | 0/48 |
| `relaxed_order_ef256` | 1.0 | 5.92 | 8.5 | 0/48 | 48/48 |
| `relaxed_order_ef512` | 1.0 | 10.17 | 13.7 | 0/48 | 48/48 |
| `strict_order_ef64` | 0.9938 | 3.69 | 5.37 | 48/48 | 0/48 |
| `strict_order_ef128` | 1.0 | 6.24 | 9.53 | 48/48 | 0/48 |
| `strict_order_ef256` | 1.0 | 7.7 | 9.94 | 0/48 | 48/48 |
| `strict_order_ef512` | 1.0 | 11.06 | 21.51 | 0/48 | 48/48 |

> 计划口径说明：基准脚本原始 `shared_hnsw_sweep` 的 `queries_using_hnsw_plan` 字段按子串 `hnsw`/`idx_embeddings_default` 匹配索引名，漏掉了 PG 分区子索引实际名 `embeddings_mp_default_p2_embedding_idx`（经 `pg_am` 核实为 HNSW），`shared_hnsw_index_bytes` 原读了分区父索引得 0；原始 JSON 保留原始字段不篡改，并在 `post_run_hnsw_index_audit` 记录经核实的索引 AM、叶子体积与部分扫描计划分布（该审计用同种子重取的 48 条留出向量把部分扫描 8 组 Recall **8/8 精确复现**，证明查询向量一致）。可见 `ef256/512` 并非没用向量索引，而是优化器在高 `ef_search` 下改用**共享分区 HNSW**（`embeddings_mp_default_p2_embedding_idx`）替代部分索引，Recall 依然全为 1.0。


**生产默认配置（`relaxed_order` + `ef_search=256`）门禁结论**：Recall@20 = **1.0**（门禁 ≥0.95，通过=`True`），执行 p95 = **8.5 ms**（门禁 ≤35.0 ms，通过=`True`）。

本扫描最优部分索引配置：`relaxed_order_ef128`（Recall@20=1.0，p95=7.19 ms）。

**参数校准解读与存储权衡**：① 共享 HNSW 在 `ef_search=40` 时优化器直接选择顺序扫描（30,000 条空间行占全表约 78.9%，Seq Scan 估价比低 ef 的 HNSW 迭代扫描更便宜），Recall 1.0 但 p50 ~93ms；`ef_search≥64` 起走共享分区 HNSW，`ef256` 已达 Recall 1.0、p95 7.2ms（relaxed）/ 9.5ms（strict）。② 部分 HNSW 在线构建一次成功（46.15s，`CONCURRENTLY` 在线挂载不阻塞写），其索引体积 **245.82 MB** 约为共享 HNSW 全部 4 个叶子子索引总和（311.33 MB）的 **79%**——这符合预期：该单一空间占全表 30,000/38,000 ≈ 78.9% 的向量行，而部分索引 `m=32` 图度又是共享索引 `m=16` 的两倍。因此专属部分索引的收益主要在**图邻居隔离与更高召回稳定性**，而不是节省单一超大空间的索引体积。③ 本实验中 `ef256/512` 优化器选择了共享分区 HNSW（48/48）且同样 Recall=1.0，所以在“一个大空间占绝对主体”负载上默认 `ef_search=256` 表现稳健、保留为默认即可；若希望强制专属部分索引发挥图隔离作用（例如多租户中大量中等规模空间交叠分布时），实测 `ef_search=128` 在部分索引 48/48 命中的同时取得 Recall 1.0 和最低于 ef256 的延迟（p95 7.19ms vs 8.5ms）。

### 6.8 串行编排各步执行汇总（退出码与墙钟耗时）

| 阶段 | 退出码 | 耗时(s) | 原始报告路径 |
|---|---|---|---|
| `zh_bge_noqa` | 0 | 13.3 | benchmarks/zh-emb-bge-local.json |
| `zh_hash_noqa` | 0 | 5.3 | benchmarks/zh-emb-hash-local.json |
| `zh_extract_heuristic` | 0 | 3.7 | benchmarks/zh-extract-heuristic.json |
| `zh_extract_qwen` | 0 | 202.5 | benchmarks/zh-extract-qwen.json |
| `zh_full_qwen_qa` | 0 | 96.9 | benchmarks/zh-quality-local.json |
| `longmemeval` | 0 | 767.9 | benchmarks/longmemeval-local.json |
| `hnsw_real` | 0 | 3740.9 | benchmarks/hnsw-real-embeddings.json |

串行执行汇总 `all_returncode_zero = True`。原始报告均位于 `benchmarks/` 目录并提交入库。


执行溯源说明（与 `batch-b-run-summary.json` 的 `provenance_note` 一致）：
- 5 个 `zh_*` 中文基准步骤均首轮在冻结 release 二进制上 `rc=0` 跑完并落盘。
- `hnsw_real` 在同一冻结二进制上参数不变自然跑完（总墙钟 3740.9s）：其原外层编排器写了 3600s 包装超时，运行中实测 bge 嵌入吞吐 ~11 条/s 推算总耗时将超过 3600s 并在外层超时杀死进程导致近 1 小时嵌入成果丢失，因此只结束父编排进程（`taskkill /F /PID <父PID>` 不带 `/T`），让基准子进程脱离外层超时继续跑到自然退出（实际总耗时 3740.9s，确证了 3600s 会被误杀），由监督进程验证新鲜 JSON 报告完整有效后记为 `rc=0`。基准脚本源码与参数在该运行期间未改（后续仅为未来运行修正了索引名计数与叶子体积查询口径，并写入 `post_run_hnsw_index_audit` 只读审计字段）。
- `longmemeval` 首轮 50 实例摄取耗时 689.3s（2371 个 Episode）并完成检索落盘，首轮 QA 因 llama.cpp 默认 RAM prompt cache 膨胀触发容器 4GiB cgroup OOM 而中断（见 §3.4）。随后脚本新增 `--reuse-pg-dsn` 能力，经严格 `session_id` 集合与 Episode 数 1:1 双射校验复用**完全相同的 50 个空间**（未重复摄取），在这批空间上重算检索（所有质量指标与中断前首轮落盘值**逐项完全一致**，仅客户端墙钟延迟随机器瞬时状态波动），并在加上 `--cache-ram 256 --ctx-checkpoints 0 --no-cache-idle-slots` 的低缓存参数重建的 `llama-server`（全程内存稳定在 ~2.3–2.45 GiB / 4 GiB，未再发生 OOM）上跑完 80/80 次 QA 调用，`overall_completed=true`，最终所有步骤 `all_returncode_zero=true`。**补跑全过程未改动任何 Rust `.rs` 文件或冻结 release 二进制。**


## 7. 局限与边界声明（不冒称外部榜单或生产 SLA）

- **模型规模与后端**：Embedding 为 `bge-m3` **INT8 量化 CPU ONNX**（非 FP16 GPU 原版，量化可能带来轻微向量精度差异）；LLM 为 **Qwen2.5-3B-Instruct Q4_K_M** CPU 小模型，其事实抽取完备度、否定/指代推理能力与下游问答能力显著弱于 7B–72B 级模型或商用 API 模型。中文抽取 hit rate 与 QA F1 反映了“本地 3B 小模型 + MemTrace 管线”的端到端表现，不代表接入强模型后的上限。
- **基准规模**：
  - 中文标注集为**自构小规模合成集**（16 个情景空间、9 个语义案例 16 条查询、6 个程序门控案例、8 个抽取案例），小空间情景检索存在明显天花板效应（多数策略接近 1.0），且非独立第三方标注；不能据此声称“优于某个公开模型”。
  - LongMemEval 为官方 `longmemeval_s_cleaned.json` 的**确定性分层子集**（本报告 50 条：43 常规 + 7 拒答），非全量 500 题（报告给出 `--limit 0` 全量复跑方法）；QA 仅跑了排序后前 20 个实例（**19 道常规题 + 仅 1 道拒答题**，拒答启发式比率分母为 1 无统计意义），且受本地 8192 上下文限制每条片段截断 1600 字符、总预算 11000 字符、`top_k=5`，故 QA 绝对分同时受上下文截断与 3B 作答能力约束；QA 指标为本地模型作答 + 确定性 token-F1/子串口径，**未使用官方 GPT-4o judge**，与论文公开分数不可直接画等号。
  - HNSW 计划选择依赖具体空间/分区行数分布：本实验中 `ef256/512` 优化器选用了共享分区 HNSW 而非专属部分索引（两者均通过门禁）；表中的 `post_run_hnsw_index_audit` 为事后只读计划审计（原始 Recall/时延测量未改动），不代表多空间均匀交叠分布下的索引选择比例。
  - HNSW 真实向量实验在大空间约 3 万向量、总向量数万规模、单 PG 容器上测量，查询为真实留出句子的向量（非合成话题），只能说明在真实 bge-m3 分布下的局部参数趋势，不能外推为 1 亿行或跨分片生产 SLO；`p95_ms` 为 `EXPLAIN ANALYZE` 的 PostgreSQL 执行器时间而非纯网络往返时间（报告中同时说明口径）。
- **仍待外部条件验证**：真实商业 Embedding/LLM API（若后续提供 Key 可直接用 `MEMTRACE_*` 环境变量接入同脚本做 API 对照）、强 LLM（如 32B+）下 LLM 抽取质量与 GPT-4o 官方 judge 口径、真实宿主（Claude Code / Kimi Code / Cursor）挂载实战、物理 3 AZ 与 1 亿规模 SLO（属于后续批次 D 范围）。
