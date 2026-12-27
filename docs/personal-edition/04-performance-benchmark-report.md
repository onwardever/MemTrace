# MemTrace Personal MP4 性能标定与容量边界报告

- 生成方式：本报告由仓库脚本 `scripts/render-personal-perf-report.py` 读取原始 JSON `benchmarks/personal-perf-mp4.json` 直接计算生成，所有实测表格、差值百分比与目标达成判定均来自该 JSON，未手工誊抄数字。
- 原始基准报告生成时间（UTC）：`2026-12-27T07:06:07Z`。
- 复现编排脚本：`scripts/bench-personal-isolated.py`（宿主编排，Docker 硬内存隔离）+ `scripts/personal_perf_container_worker.py`（容器内执行器）+ `crates/memtrace-personal/examples/personal_bench.rs`（Rust 基准实现）。
- 消融对照原始留档：`benchmarks/personal-perf-mp4-pre-mmap-trial.json`（未开启 SQLite `mmap` 的中间版在 2GB 硬隔离下的实测记录，用于 §4 消融分析）。

## 1. 执行摘要

- **2GB 硬内存隔离下 1 万 / 10 万 / 20 万三档全部完整跑通**：每档都在独立 `memory=2g`、`memory-swap=2g`（**零 swap**）、`cpus=4` 的独立临时 Docker 容器中作为独立进程运行，三档 `rc` 均为 0，`oom_kill` 增量均为 **0**（三档默认开启 `include_vectors=true` 的 Ed25519 签名包导出与两阶段导入）。正式跑完后临时容器已由编排器 `finally` 自动 `docker rm -fv` 清理。

关键量化结论（对比同一台机器上的 MP4 优化前基线）：

- **写入吞吐**：1 万档 `remember` 实测 **1178.1 ops/s**（基线 1072.0 ops/s，+9.9%）。
- **查询延迟（1 万档，独立 2GB/4 核容器内）**：BM25 P50/P95 **9.13/22.65 ms**（基线 26.56/39.56 ms）；Dense P50/P95 **18.23/24.34 ms**（基线 51.89/60.58 ms）；全通道 recall P50/P95 **27.02/41.75 ms**（基线 70.42/84.89 ms）。纯 episode 向量 BLOB 扫描中位数 **10.89 ms**（基线 21.57 ms）。
- **`.mtrace` 包体缩小**：1 万档默认含向量导出包 **22.83 MB**（基线约 88.4 MB，缩小 74.2%）；导出打包 + 预检 + 正式导入三段总耗时 **3.32 秒**。
- **匿名内存与规模几乎无关**：进程真匿名内存（`smaps_rollup` 的 `Anonymous`）在 1/10/20 万档运行结束后分别为 **61.3 / 44.0 / 63.9 MB**；开启 SQLite mmap 后 `VmRSS`/`VmHWM` 中包含大量**可即时回收的干净文件映射页**，不能按匿名堆内存解读（口径见 §3）。

### OD-P3 / §5 设计目标逐项对照（严格按实测判定）

| 指标 | 设计目标 | MP4 实测值 | 判定 |
| --- | --- | --- | --- |
| 快速记录写入 `remember`（单条 Episode，N=10 万档） | P95 < 50 ms | 5.18 ms | 达标 |
| 全文检索 `bm25`（N=10 万档） | P95 < 30 ms | 191.32 ms | 超出目标 |
| 向量检索 `recall`（dense 工具层，N=10 万档：125,000 情景向量） | P95 < 80 ms | 154.34 ms | 超出目标 |
| 端到端全通道 `recall`（不含模型 HTTP，N=10 万档） | P95 < 200 ms | 325.35 ms | 超出目标 |
| `context` 上下文包组装（不含模型 HTTP，N=10 万档） | P95 < 200 ms | 392.22 ms | 超出目标 |
| 冷启动到 `/healthz` 可服务（N=10 万档） | < 1.5 s（1500 ms） | 15.87 ms | 达标 |
| 向量检索 `recall`（dense 工具层，恰 5 万条情景向量档 N=4 万） | P95 < 40 ms（5 万目标） | 69.42 ms | 超出目标 |
| 1 万规模 `.mtrace` 导出（含打包与整包自验） | 导出 < 10 s | 0.69 s（691.1 ms） | 达标 |
| 1 万规模导入落库（正式执行阶段） | 导入落库 < 30 s | 2.14 s（2142.6 ms） | 达标 |

| 纯向量扫描对照档 | 实际情景向量行数 | 纯 episode BLOB 扫描中位 ms | 工具层 `recall`（仅 dense）P50 / P95 ms |
| --- | --- | --- | --- |
| N=4 万档（sweep，恰 5 万情景向量） | 50,000 | 39.65 | 61.81 / 69.42 |
| N=10 万档（主档） | 125,000 | 97.94 | 145.76 / 154.34 |

> 说明：严格按项目计划 §5「设计目标用于指导取舍，最终以 T-MP4-3 标定报告实测值为准」的原则，超出设计目标的项如实标为「超出目标」，绝不改口径粉饰。OD-P3 中「10 万条 / 5 万条」未区分主条目数还是向量行数，因此上表同时给出工具层 `recall(dense)` P95 与纯向量 BLOB 扫描中位数两种口径的实测对照。

## 2. 硬件、容器与编译环境

| 项目 | 实测/配置值 |
| --- | --- |
| CPU 型号 | Intel(R) Core(TM) i9-14900HX |
| 容器 CPU 配额（cgroup `cpu.max`） | 400000 100000（对应 `--cpus=4`） |
| 容器内可见逻辑 CPU 数 | 32 |
| VM/宿主总内存可见值（`MemTotal`） | 7798.0 MB（Docker Desktop WSL2 VM 总内存上限约 7.6 GiB） |
| cgroup `memory.max` / `memory.swap.max` | 2147483648 / 0（硬内存上限 2 GiB，且 **0 swap**） |
| 临时库所在文件系统 | overlay |
| 内核 | 6.6.114.1-microsoft-standard-WSL2 |
| libc | glibc 2.36 |
| rustc | rustc 1.100.1 (20ddd0171 2026-11-25) |
| Rust release profile | release: opt-level=3, lto='thin', codegen-units=16 (crates/memtrace-personal/Cargo.toml) |
| `memtrace-personal` release 二进制大小 | 32.19 MB（Linux ELF） |
| 容器镜像 | memtrace-rust-dev:local |

### 为什么强制在独立内存隔离容器中测量（真实运维背景）

测试过程中曾发生一次真实环境事故：早期无独立内存限制的 10 万导出/导入基准把 Docker Desktop 的 WSL2 VM（总内存约 7.6 GiB，机器上另有 20 多个常驻容器占用约 4–5.5 GiB）内存耗尽，导致 Docker Desktop 卡死；通过 `wsl.exe --shutdown` 恢复后，用户 `memtrace-server` 与 `memtrace-postgres` 容器自动拉起且 healthy、容器 ID 未变。

此后所有大规模基准一律在独立临时容器 `mt-perf-isolated`（`--memory=2g --memory-swap=2g --cpus=4`，标签 `memtrace.test=personal-perf`）内运行：零 swap 使超出 2 GiB 硬上限立即由 cgroup OOM 处理并通过 `memory.events` 的 `oom_kill` 增量记录，绝不会再次拖垮整个 WSL VM；基准二进制通过 `docker cp` 在 builder 与隔离容器间传递；每个规模独立 `docker exec` 进程运行，宿主编排器用 `try/finally` 无条件清理临时容器。测试期间确实抓到过 20 万早期版本的内部 `oom_kill`（记录在开发过程中，未发生任何宿主机/Docker Desktop 卡死），最终版通过内存治理实现了三档零 OOM。

## 3. 测试方法学与内存统计口径

- **`dataset`**：Seeded in batched writer transactions (500 episodes/batch) with production tables, upsert_search_doc FTS maintenance, local feature-hash 1024-d vectors and branch_assertion_events. For target N the seeder also inserts 1 evidence episode per fact (N/4 facts) -> actual episode vector rows = 1.25*N and fact vector rows = 0.25*N; exact SQL COUNTs recorded per scale.
- **`remember_write`**：2000 sequential real execute_tool('memtrace_remember', kind=episode) calls measured individually after seeding.
- **`query_modes`**：memtrace_recall channels=['bm25'], ['dense'], all channels (local-deterministic offline embedder, 0 external model HTTP calls), and memtrace_context token_budget=2000; 2 warmup + N measured samples. Query embedding vector is computed only when 'dense' is among requested channels (pure bm25 calls do not invoke embedder).
- **`export_import`**：Default PersonalExportOptions (include_vectors=true, Ed25519 signed) -> pack_export_files(use_zstd=false) -> plan_import_from_bytes (signer key_id pinned) -> execute_import_plan into a separate fresh target engine in-process; stage durations, package bytes and process RSS sampled. Enabled for size <= export_import_max_size.
- **`cold_start_and_stdio`**：Online backup snapshot copied to fresh dirs; real memtrace-personal binary `serve` cold start to /healthz HTTP 200 and MCP stdio initialize + 200 tools/call memtrace_recall round-trips measured.
- **`memory_metrics`**：process_peak_rss_hwm_mb is bench process VmHWM (includes resident file-backed mmap pages once mmap_size is enabled); process_anon_mb_end and export_import anon_mb_* read /proc/self/smaps_rollup Anonymous (true heap/anon memory); cgroup_anon_mb_end and cgroup_file_cache_mb_end read cgroup v2 memory.stat; cgroup_memory_peak_mb is cgroup v2 memory.peak (includes reclaimable page cache) under hard 2GB cap with 0 swap; oom_kill_delta from cgroup memory.events.
- **原子阶段检查点**：`personal_bench` 在每个主要阶段（预置、真实 `remember`、检索、子步骤剖析、快照、冷启动/stdio、导出打包、预检、执行完成）原子写检查点 JSON 与 `last_completed_stage`；即便某档在后续阶段被外部终止或 OOM Kill，检查点文件仍保留前面所有阶段的实测指标与准确停止位置（这也是定位早期 20 万 OOM 阶段的工具保障）。
- **开启 mmap 后的内存口径**：MP4 为 `open_rw_conn`/`open_ro_conn` 开启 `PRAGMA mmap_size=4294967296`（4 GiB 虚拟地址窗口）和 `cache_size`（writer 32 MiB、reader 8 MiB）。mmap 驻留页计入进程 `VmRSS`/`VmHWM`，但它们是 `Private_Clean`/`Shared_Clean` **文件映射干净页**（`file_dirty=0`），内核在内存压力下可零成本立即回收，不是不可回收的匿名堆内存。因此本报告同时给出 `VmRSS`/`VmHWM`、`smaps_rollup` 的 `Anonymous` 与 cgroup `memory.stat` 的 `anon`/`file`；判断内存安全性看 **Anonymous / cgroup `anon`**，看压力看 `memory.events`。正式三档实测 `oom=0`、`oom_kill=0`；`memory.events` 的 `max` 计数非零只代表 cgroup 触及 2GB 硬上限时内核执行了常规页缓存回收，属正常内存压力管理而非 OOM。

## 4. 根因链与消融对照

### 4.1 四层根因与修复对应关系

1. **导出/导入 `serde_json::Value` 树与字节深拷贝链**：原路径全量解析成 `Vec<Value>` 记录树（内存放大约 10–15 倍），`DomainContext::from_records` 又 `r.clone()` 深拷贝第二棵完整 `Value` 树，导入侧还有 `verified.clone()`/`files.clone()`；`plan_doc` 内含数十万键值对 `id_map` 且在执行事务尾被再次 `clone()`。
   - 修复：导出 `JsonlSink` 直接 `serde_json::to_writer` 落字节缓冲（失败回滚截断）；`verify_package_files_low_memory` 两遍流式校验只构造 `domain.rs` 实际读取字段的精简投影；去掉导出前重复的独立 `validate_jsonl_sinks`（最终包字节仍由 `verify_package_files_low_memory` 做全量逐行 Schema + 域 + 哈希 + 签名自验，不削弱校验）；导入预检写盘 `import_staging` 后立即 `drop(files)`，后续全程从 staging 磁盘 `BufReader` 逐行流式读 JSONL、从 `File` 逐行流式读 Parquet 向量；`src_commits` 改为窄字段结构体逐行提取并立即丢弃行 `Value`；事务开始即将 `id_map` 从 `plan_doc` 剥离成紧凑 `BTreeMap` 并 `malloc_trim`（完成写回 `plan_json` 不再携带 `id_map`——映射已全部关系化存入 `origin_identity_map`，完成幂等回放只读 `receipt`），逐条几十万次 `SELECT` 核对改为单条 `json_each` 聚合匹配计数核对（PK 唯一保证计数相等当且仅当全匹配，不等时回退原逐条诊断报错）。
2. **向量 Parquet 缓冲放大与 512 MiB 单文件上限**：原导出 `vout` + `c5` + `SharedBuf` + 收尾 `.clone()` 造成多份 ~600MB 缓冲叠加，且未压缩 Parquet 超过 512 MiB 单文件上限会触发 `MTX-PKG-SIZE`。
   - 修复：`ParquetVectorBatchWriter` 每 1024 行一个 RowGroup 流式写出、启用标准 **Parquet ZSTD 列压缩**（`zstd` crate 本就在 `memtrace-bundle` 直接依赖与锁文件中，启用 `parquet/zstd` 后根 `Cargo.lock` 外部 505 包与 HEAD 0 增删）、收尾 `Arc::try_unwrap` 零拷贝取缓冲；单分片未压缩向量值达 128 MiB 自动分片为 `vectors/vectors-0000N.parquet`（单分片时仍为 `vectors/vectors.parquet`），两端导入器均自动通配读取 `vectors/*.parquet`（L4 B-4/B-5 已实测向量互通通过）。
3. **glibc 多 arena 内存驻留**：函数作用域结束才释放的大 `Vec`/`Value` 集合与交错小对象分配使已释放内存滞留在 glibc arena 中（10 万档导出后匿名内存一度驻留 1.6GB）。
   - 修复：在 `build_export_rows` 与导入各子阶段按最后使用点显式 `drop`/`{}` 收敛，并在导出/预检/执行的阶段边界调用一次 `malloc_trim(0)`（仅 Linux glibc；查询热路径不调用）释放空闲 arena 页给 OS。§5.5 实测显示 `malloc_trim` 前后匿名内存从 838.9→216.2 MB（10 万档）、1657.6→418.5 MB（20 万档）台阶式回落。
4. **检索全量物化与 SQLite `pread` 系统调用风暴**：默认 `mmap_size=0` + 2 MiB 页缓存下，10 万稠密扫描在 46 秒内发起 2,570 万次额外 `read()` syscall（累计 9,431 万次、`rchar` 375.8 GB，真实磁盘读仅 271 MB）。此外候选核验 SQL 中混入宽时间范围条件使优化器误选 `idx_episodes_space_time` 全扫 12.5 万行。
   - 修复：开启 `mmap_size=4 GiB`（文件干净页可即时回收）与适度 `cache_size`；候选先行 + 窄列 `json_each(?1) CROSS JOIN` 常量 SQL 走 PK/索引等值查找、`latest_state` 相关子查询倒序 `LIMIT 1` 走复合索引；稠密候选改为带扫描序号 `seq` 的有界 Top-2000 堆（与全量稳定排序取前 K 严格同序，不收集 6 万条 `dot>0.05` 行）；完整详情仅对最终入选候选加载一次；非 `dense` 通道请求不再预先计算查询嵌入向量。快慢路径严格一致由差分测试 `recall_fast_equivalence.rs` 验证。

### 4.2 1 万规模三方消融对照表

| 指标 | 优化前基线 | 无 mmap 中间版（流式导出/导入+候选先行，2GB/4 核） | 最终版（2GB/4 核） | 最终版 vs 优化前基线 |
| --- | --- | --- | --- | --- |
| remember 吞吐 ops/s | 1072.0 | 1159.5 | 1178.1 | +9.9% |
| remember P50 ms | 0.33 | 0.33 | 0.30 | -9.1% |
| remember P95 ms | 5.10 | 5.04 | 5.04 | -1.2% |
| BM25 P50 ms | 26.56 | 37.21 | 9.13 | -65.6% |
| BM25 P95 ms | 39.56 | 55.47 | 22.65 | -42.7% |
| Dense P50 ms | 51.89 | 66.46 | 18.23 | -64.9% |
| Dense P95 ms | 60.58 | 87.17 | 24.34 | -59.8% |
| 全通道 recall P50 ms | 70.42 | 94.39 | 27.02 | -61.6% |
| 全通道 recall P95 ms | 84.89 | 128.48 | 41.75 | -50.8% |
| Context P50 ms | 63.47 | 90.69 | 35.31 | -44.4% |
| Context P95 ms | 79.05 | 114.26 | 49.33 | -37.6% |
| 纯 episode BLOB 扫描 ms | 21.57 | 18.05 | 10.89 | -49.5% |
| .mtrace 包大小 MB | 88.40 | 22.83 | 22.83 | -74.2% |

> 口径注脚：优化前基线测于同一台机器 builder 容器（当时无独立 2GB/4 核限制、样本数 60）；无 mmap 中间版与最终正式版均测于同一台机器独立临时容器（`memory=2g`、`memory-swap=2g`、`cpus=4`；最终版样本数 60 与基线一致，无 mmap 中间版样本数 80）。无 mmap 中间版 1 万跑通但同轮 10 万在 2GB cgroup 下 `rc=137` OOM（见 `benchmarks/personal-perf-mp4-pre-mmap-trial.json`）。

## 5. 正式实测总表（最终代码冻结版，2GB / 0 swap / 4 核硬隔离）

### 5.1 写入与检索延迟表（`execute_tool` 端到端，含本地离线嵌入计算，不含外部模型 HTTP）

| 目标规模 N | 实际情景向量行 / 事实向量行 | remember 吞吐 ops/s（P50/P95 ms） | BM25 P50/P95 ms | Dense P50/P95 ms | 全通道 recall P50/P95 ms | Context P50/P95 ms | 纯 episode 向量 BLOB 扫描中位 ms |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 10,000 | 12,500 / 2,500 | 1178.1（0.30/5.04） | 9.13/22.65 | 18.23/24.34 | 27.02/41.75 | 35.31/49.33 | 10.89 |
| 100,000 | 125,000 / 25,000 | 924.7（0.31/5.18） | 75.20/191.32 | 145.76/154.34 | 211.45/325.35 | 273.55/392.22 | 97.94 |
| 200,000 | 250,000 / 50,000 | 977.6（0.32/5.14） | 154.35/385.18 | 302.79/353.45 | 422.65/642.67 | 534.25/792.50 | 177.56 |

### 5.2 内存、冷启动与 MCP stdio 表

| 目标规模 | 进程匿名内存结束 MB | 进程 RSS HWM MB（含 mmap 文件页） | cgroup 匿名/文件缓存 MB（结束时） | cgroup 峰值 MB（2GB 上限） | oom_kill 增量 | DB 文件 MB | 冷启动到 `/healthz` ms | stdio bm25 P50/P95 ms | stdio 子进程观测峰值 RSS MB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 10,000 | 61.3 | 238.2 | 72.3 / 677.0 | 811.4 | 0 | 118.5 | 9.26 | 10.47/23.76 | 146.4 |
| 100,000 | 44.0 | 1843.9 | 55.1 / 1648.8 | 2048.0 | 0 | 1034.9 | 15.87 | 76.61/192.04 | 999.7 |
| 200,000 | 63.9 | 2300.8 | 74.9 / 1631.2 | 2048.2 | 0 | 2053.6 | 14.82 | 160.42/388.00 | 1893.5 |

### 5.3 `.mtrace` 导出与两阶段导入（默认 `include_vectors=true`、Ed25519 签名，外层 tar 未压 zstd）

| 目标规模 | 包大小 MB | 导出+打包 ms | 预检 `plan` ms | 执行导入 ms | 三段合计 s | 向量恢复策略 | 匿名内存 MB（导出前→导出后→导入后） |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 10,000 | 22.83 | 691 | 490 | 2143 | 3.32 | reuse_vectors（ok=True） | 43.5 → 62.3 → 61.3 |
| 100,000 | 203.12 | 10469 | 4632 | 19030 | 34.13 | reuse_vectors（ok=True） | 40.8 → 532.3 → 97.4 |
| 200,000 | 403.64 | 28930 | 9359 | 44520 | 82.81 | reuse_vectors（ok=True） | 42.8 → 1180.7 → 63.9 |

> 库文件大于包体的原因：SQLite 内向量为未压缩 f32 BLOB（每向量 4 KB），导出 Parquet 用 ZSTD 压缩列（离线哈希向量约 95% 分量为 0，压缩率极高），同时 JSONL 文本在包内按行紧凑存储。三档 `vector_mode` 均为 `reuse_vectors`（1024 维且模型指纹一致，向量 0 重嵌直接复用，同时仍在目标库重算了触发器与映射）。

### 5.4 10 万档检索子步骤毫秒中位数剖析（子步骤归因实测）

| 子步骤 | 中位数 ms |
| --- | --- |
| 单次完整 `recall_search` 总耗时（默认全通道） | 222.18 |
| `recall_search` 仅 `bm25` 通道总耗时 | 76.83 |
| `recall_search` 仅 `dense` 通道总耗时 | 150.51 |
| FTS5 现行 MATCH 表达式情景 SQL（LIMIT 500） | 35.66 |
| FTS5 裁剪方案 v1（去孤立单字/短数字）情景 SQL | 35.38 |
| FTS5 裁剪方案 v2（仅二元字/长词）情景 SQL | 28.27 |
| 现行表达式 Top-20 基准耗时 | 34.49 |
| FTS5 现行 MATCH 表达式事实 SQL（LIMIT 500） | 17.80 |
| 窄列 `json_each` 事实候选核验 500 | 0.05 |
| 事实详情加载（FTS 后 500 候选核验） | 0.11 |
| 事实稠密有界堆 Top-2000 扫描（含内积与进堆分配） | 29.97 |
| 窄列 `json_each` 事实核验 2000 | 6.15 |
| 情景稠密有界堆 Top-2000 扫描（含内积与进堆分配） | 92.14 |
| 窄列 `json_each` 情景核验 2000 | 2.87 |
| 情景窄列核验 500（v1 候选集） | 0.73 |
| 情景窄列核验 500（v2 候选集） | 0.71 |
| 时间通道 SQL + 窄列核验合计 | 8.23 |

补充计数/Top-20 重合度指标（均值）：`fts_ep_ids_cur` = 500，`fts_ep_ids_v1` = 500，`fts_ep_ids_v2` = 400，`fts_ep_top20_overlap_vs_cur_v1` = 13，`fts_ep_top20_overlap_vs_cur_v2` = 12，`fts_facts_limit_ids` = 100。

> 关于 FTS 裁剪候选 v1/v2：上表显示裁剪单字/短数字后 SQL 仅从约 35ms 降到 28–35ms（主要瓶颈是高频长词/二元词如 `配置`/`worker`/`timeout` 仍匹配数万行倒排表，FTS5 需解码全部匹配倒排位置列表），而 Top-20 结果重合度从 20 降到 12–13。为守住检索质量与跨端 BM25 一致性（L4 C-2 实测 30/30 命中、Top-5 总交集 127 与 MP3 完全一致），本版**保留原 `build_fts5_match` 表达式不改**，并将 10 万 BM25 延迟如实记录为超出 30ms 设计目标。

### 5.5 导出阶段匿名内存分子阶段快照（MB，`smaps_rollup Anonymous`）

| 目标规模 | `after_build_rows`（导出收集峰值） | `after_build_rows_trim` | `after_build_bundle` | `after_self_verify` | `after_final_trim` |
| --- | --- | --- | --- | --- | --- |
| 10,000 | 58.1 | 30.0 | 30.0 | 70.7 | 31.7 |
| 100,000 | 838.7 | 216.1 | 216.1 | 559.6 | 218.0 |
| 200,000 | 1657.7 | 418.8 | 418.8 | 1043.2 | 420.7 |

## 6. 向量精确扫描拐点与推荐容量阈值（OD-P3 / R-04）

> 数据来源：主档来自 §5 全项正式运行（样本 60）；`补测 sweep` 档在相同 2GB/0 swap/4 核独立临时容器中用同一最终 release 二进制以 `--profile-only` 模式独立进程运行（跳过导出导入与快照冷启动复制，专注预置后检索延迟，样本 60）。

| 来源 | 目标规模 N | 实际 episode 向量行数 | episode+facts 向量总行数 | Dense P50/P95/P99 ms | 纯 episode BLOB 扫描 ms | 全通道 recall P50/P95 ms |
| --- | --- | --- | --- | --- | --- | --- |
| 主档 | 10,000 | 12,500 | 15,000 | 18.23/24.34/25.14 | 10.89 | 27.02/41.75 |
| 补测 sweep | 20,000 | 25,000 | 30,000 | 33.86/40.39/41.05 | 19.12 | 51.59/78.11 |
| 补测 sweep | 30,000 | 37,500 | 45,000 | 49.62/60.32/62.88 | 29.77 | 71.03/109.91 |
| 补测 sweep | 40,000 | 50,000 | 60,000 | 61.81/69.42/72.24 | 39.65 | 91.93/142.60 |
| 补测 sweep | 50,000 | 62,500 | 75,000 | 73.00/80.33/82.63 | 51.74 | 124.07/188.07 |
| 主档 | 100,000 | 125,000 | 150,000 | 145.76/154.34/156.59 | 97.94 | 211.45/325.35 |
| 主档 | 200,000 | 250,000 | 300,000 | 302.79/353.45/373.32 | 177.56 | 422.65/642.67 |

### 拐点定量估算（相邻实测点线性插值，供容量规划参考）

- **工具层 `recall(dense)` P95 = 80 ms**：相邻实测点 50,000 条（69.42 ms）→ 62,500 条（80.33 ms）之间，线性插值约 **62,122 条 episode 向量**。
- **工具层 `recall(dense)` P95 = 40 ms**：相邻实测点 12,500 条（24.34 ms）→ 25,000 条（40.39 ms）之间，线性插值约 **24,696 条 episode 向量**。
- 说明：工具层 `recall` 除向量扫描外还含本地查询向量计算、参数/Schema 校验、JSON 序列化与结果组装；纯 SQL BLOB 扫描中位数单列于上表供区分存储扫描与工具封装开销。

### 默认推荐容量阈值（取最大实测达标点，不做超实测外推承诺）

- 本版**未引入** `sqlite-vec` 或任何新外部 crate：保持单文件静态部署、零 SQLite 扩展依赖、根 `Cargo.lock` 外部 505 包不变的安全基线。
- **向量 dense 甜点区（工具层 `recall(dense)` P95 ≤ 80 ms）**：实测最大达标点为 **50,000 条情景向量**——在本基准配比下折合约 N ≈ 40,000 条目标主条目；若个人库以纯情景为主（1 主条目 ≈ 1 情景向量），约对应 **50,000 条主记忆**量级（即 **4–5 万条主记忆以内**为 dense 亚 80ms 实测舒适区）。
- **日常混合检索舒适区（全通道 `recall` P95 ≤ 200 ms）**：实测最大达标点对应 **62,500 条情景向量**（本基准配比约折合 N ≈ 50,000 条主条目，纯情景库约 62,500 条情景）。
- **超出上述甜点区后的务实路径**：① 用 `space_id` 把不同项目/主题分空间存放（空间字段已在索引前缀内，向量检索可按空间缩小范围；注意默认全空间检索仍会扫描当前空间向量）；② 超 10 万条后优先使用 `bm25`/图通道或带 `as_of`/`time` 过滤收敛候选；③ 若业务确需全库 >15 万向量的纯 dense 亚 80ms，可在后续小版本按 OD-P3/R-04 预留开关落地 `sqlite-vec`（需跨平台静态编译与许可复核）或「i8 标量量化 Top-2000 粗排 + f32 精排」纯 Rust 两阶段方案（内存带宽降 4 倍，零扩展依赖）。本版如实给出实测上限，不把未验证的近似索引包装成已完成。

## 7. 含嵌入模型 HTTP 服务延迟的对比（回环 Mock OpenAI 端点）

- Mock 端点说明：Mock OpenAI-compatible loopback HTTP endpoint (/v1/embeddings) returning deterministic 1024-dim vectors with injected artificial delay; measures HTTP + JSON + client pipeline overhead and sensitivity to model-serving latency, NOT real neural model inference FLOP time.
- 实验设置：库内预置 **3000 条情景**，先通过真实 `reembed` CLI 切换到该 mock OpenAI 兼容端点并完成全量重嵌（实测写入新 profile 向量 **`vector_rows` = 3000 条**，与预置情景数完全一致——此断言同时验证了超过 2000 条的分页重嵌修复），然后用真实 `mcp --stdio` MCP 客户端发起 `tools/call` 测量端到端往返延迟（每模式样本 60 次，`remember` 20 次）。Mock 预生成 256 个 L2 归一化随机 1024 维向量按文本哈希返回，标准 JSON 响应平均 **21.27 KB**（与真实 1024 维浮点 JSON 载荷量级一致），HTTP 服务端开启 `TCP_NODELAY` 消除 Nagle 停顿伪影。

| 注入模型服务延迟 | 裸 HTTP `/v1/embeddings` keep-alive P50/P95 ms | `recall`（dense）MCP P50/P95 ms | `recall`（全通道）MCP P50/P95 ms | `context` MCP P50/P95 ms | `remember` 情景 MCP P50/P95 ms | 每次全通道 recall HTTP 嵌入次数 |
| --- | --- | --- | --- | --- | --- | --- |
| 0 ms | 0.49/0.64 | 3.59/4.09 | 8.86/12.08 | 11.77/15.66 | 0.59/4.99 | 1.0 |
| 15 ms | 15.84/16.20 | 19.93/20.29 | 24.41/28.07 | 28.06/31.93 | 0.46/0.58 | 1.0 |
| 30 ms | 30.85/31.20 | 35.06/36.03 | 39.53/42.80 | 42.96/45.98 | 0.53/5.93 | 1.0 |

- 注入延迟从 0 ms 增至 15 ms：dense recall P50 净增 **16.34 ms**、全通道 recall P50 净增 **15.54 ms**（与注入值 `15` ms 近似 1:1 线性放大，因为每次查询仅发 **1.0** 次查询向量嵌入 HTTP 请求）。
- 注入延迟从 0 ms 增至 30 ms：dense recall P50 净增 **31.47 ms**、全通道 recall P50 净增 **30.66 ms**（与注入值 `30` ms 近似 1:1 线性放大，因为每次查询仅发 **1.0** 次查询向量嵌入 HTTP 请求）。
- **边界声明**：上表精确测量了「HTTP 传输 + JSON 编解码 + 客户端连接池/异步调度 + 模型服务响应延迟」在 `mcp --stdio` 全链路中的真实开销与对上游延迟的弹性。**Mock 端点不运行神经网络模型**，因此不含真实 Ollama/OpenAI 模型的算力推理耗时曲线（本机无 Ollama 服务，未伪造真实模型推理数字）。接真实模型只需在 `reembed --base-url <端点> --model <模型> --dim <维度>` 指向真实服务后用同样 MCP stdio 客户端复测。

## 8. 复现命令与原始数据文件

```bash
# 1. 编译 release 二进制与基准 example（Linux 环境）
cargo build --manifest-path crates/memtrace-personal/Cargo.toml --release --locked --bin memtrace-personal --example personal_bench

# 2a. Windows + Docker Desktop、从 builder 容器提取二进制跑 2GB 硬隔离正式主基准（本次所用命令）：
python scripts/bench-personal-isolated.py --phase main --samples 60 --export-import-max-size 200000 \
  --builder-container memtrace-mp0-builder --out benchmarks/personal-perf-mp4.json

# 2b. 原生 Linux 且有 cargo（直接指定宿主 release 目录，同样起 2GB 隔离容器）：
python3 scripts/bench-personal-isolated.py --phase main --samples 60 --builder-container "" \
  --bin-dir target/release --out benchmarks/personal-perf-mp4.json

# 3. 补测拐点中间规模（脚本内部对 sweep 自动启用 --profile-only）：
python scripts/bench-personal-isolated.py --phase sweep --sizes 20000,30000,40000,50000 --samples 60 \
  --builder-container memtrace-mp0-builder --out benchmarks/personal-perf-mp4.json
```

注意：`--bin-dir` 必须是 Linux ELF 二进制（Windows `.exe` 不能在 Linux 容器中运行）。另提供 `scripts/bench-personal.py` 本地非隔离编排器，仅建议 1 万以下小规模快速复测，不建议在无 cgroup 隔离的共享工作机上直接跑 10 万/20 万导出导入。

- 原始数据：`benchmarks/personal-perf-mp4.json`（正式主档+sweep+mock HTTP 完整数据）、`benchmarks/personal-perf-mp4-pre-mmap-trial.json`（无 mmap 中间版对照留档）。
- 相关正确性回归测试：`crates/memtrace-bundle/tests/lowmem_verify_tests.rs`（低内存校验器差分等价）、`crates/memtrace-personal/tests/recall_fast_equivalence.rs`（快慢检索路径全序差分等价）、`crates/memtrace-personal/tests/maintenance_and_reembed.rs` 中 `offline_reembed_covers_over_2000_items_and_reenqueue_is_idempotent`（2300 条跨 2000 批界重嵌与重复重入队幂等回归）。

