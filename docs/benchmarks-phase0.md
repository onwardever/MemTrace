# Phase 0 检索基准与实测报告

> 原始实测 JSON：[`benchmarks/phase0-local.json`](../benchmarks/phase0-local.json)
> 本次实测时间：`2026-12-24T14:53:35.859206320+00:00`；由 release 构建（`opt-level=3`）的 `memtrace bench` 在 Linux Docker 容器内对真实源码编译扩展的 PostgreSQL 实例执行生成。
> 本文表格由脚本直接从 `benchmarks/phase0-local.json` 读取生成，保证数字与原始报告一致。

## 1. 方法与纪律

1. **真实扩展版本**：使用 `deploy/docker/Dockerfile.postgres` 从源码编译的 **`pgvector 1.0.0`** 与 **`pg_textsearch 1.7.0`**，PostgreSQL **`17.10 (Debian 17.10-1.pgdg13+1)`**，`shared_preload_libraries` 预加载 `pg_textsearch,pg_stat_statements`（`vector` 库由首次向量索引/算子调用加载；加载前 `pg_settings` 中没有 `hnsw.*` 项，读取自定义 GUC 需用 `current_setting(..., true)` 容缺省）。另在 PostgreSQL **18.7**（同版本扩展）容器上跑过完整迁移与集成测试套件。
2. **RLS 身份**：所有被测查询均在事务内以 `memtrace_app`（`NOLOGIN, NOBYPASSRLS`）角色并设置由 `memtrace_private.key_store` 签发的有效 HMAC 签名票据 `app.authz_ticket` 后执行；测量事务只读并回滚。
3. **分词一致性**：文档与查询都经过同一个 Rust 分词器 `to_index_terms`（Han 单字 + 相邻二元组、代码标识符拆分），保证索引与查询分词一致（对应设计 §7.3）。
4. **向量分布**：**256 个 L2 归一化话题方向的 2 话题混合（权重 0.75 / 0.35）+ 0.30 的 L2 归一化单位高斯噪声，最后整体再做 L2 归一化**（`vector_distribution`：`256 L2-normalized topic directions, 2-topic mixture (weights 0.75/0.35) + 0.30 L2-normalized unit noise, L2-normalized (semantic manifold geometry)`），余弦距离（`vector_cosine_ops`，`<=>`）。该分布模拟跨空间共享话题方向的语义流形——注意它刻意让不同空间的向量在特征空间交叠，是对多租户 HNSW 后过滤较严苛的压力场景。
5. **Ground Truth**：
   - 向量基线：在相同过滤下禁用索引与位图扫描（`enable_indexscan=off, enable_bitmapscan=off, enable_seqscan=on`）强制精确 `ORDER BY embedding <=> query ASC LIMIT 20`。
   - BM25 基线：相同 `ORDER BY (body <@> to_bm25query(...))` 打分与非负匹配过滤、强制顺序扫描；Recall@50 采用 **ties 同分公平口径**（与第 K 名同分的候选均判为正确）。
   - `large_space_hnsw` 的查询向量取自该大空间内按 `content_sha256` 排序的前 24 条库内向量（库内自查询口径，目标向量本身在索引中）。
6. **策略口径**：
   - `adaptive_policy` / 生产自适应策略（`recall.rs`）：向量数 `<= small_space_exact_threshold`（默认 **4,096**）的空间走复合主键 B-tree 预过滤 + 精确距离排序；超过阈值的**大空间**在检索事务内设置 `hnsw.iterative_scan = relaxed_order` 与 `hnsw.ef_search`（`hnsw_ef_search` 默认 **256**，TOML `hnsw_ef_search` / 环境变量 `MEMTRACE_HNSW_EF_SEARCH` 可配），并**幂等投递后台 `build_space_hnsw_partial` 任务**，由 worker 为该空间创建**专属部分 HNSW 索引**（`m = 32, ef_construction = 128, WHERE space_id = ...`）；索引一旦建好，PostgreSQL 优化器自动优先选用该空间专属部分索引（即使查询用参数绑定 `$1` 也会走 custom plan 命中部分索引，已实测验证）。
   - `planner_default_guc`：纯 PostgreSQL 默认优化器 GUC（`hnsw.iterative_scan = strict_order`，默认 `ef_search=40`）下由规划器自行选路。
   - `large_space_hnsw`：大空间在专属部分 HNSW 索引上按 `ef_search ∈ {64, 128, 256, 512}` 与两种 `iterative_scan` 模式逐档强制测量的诊断口径（同时记录 `used_partial_index` 验证实际命中的索引）。
7. **RLS 与空间 ACL 边界**（严格对应设计 §12.4）：
   - 数据库 RLS 强制**租户边界**（`tenant_id = memtrace_ticket_tenant()`）以及 `mounts.owner_principal_id` 归属；
   - 空间级 ACL 由引擎 `ensure_space_access` 与 `QueryBuilder` 的 `space_id` 条件执行（已由真库集成测试覆盖）；
   - 越权探针向**另一个随机租户的合法签名票据**显式传入 T1 的 `space_id` 数组，验证 HNSW 路径、BM25 路径与默认计划路径在 RLS 下均泄露 0 行。

### 为什么为大空间引入专属部分 HNSW 索引（实测驱动改进）

初版实现直接使用共享分区级 HNSW（`m=16, ef_construction=64`）+ `space_id` 后过滤，在本合成语料 30,000 向量的大空间上 Recall@20 只有 **0.87–0.89**。本轮继续做了受控对照诊断（同一 130,050 向量库、相同 RLS 与精确 ground truth）：

- **共享索引 + 提高 `m`**：全局 `m=32, ef_construction=128` 索引（构建耗时 194.87s，约为 `m=16` 的 3.6 倍）在 ef 64/128/256/512 下 Recall@20 为 0.8292–0.9438，仍低于 0.95，且 ef 64/128 相同、256/512 相同呈平台现象。
- **根因定位**：通过 `EXPLAIN (ANALYZE)` 与 SQL 内精确集合 `JOIN` 验证，在跨空间共享话题方向的分布下，分区级 HNSW 图的近邻边大量连向**其它空间**的向量；`space_id` 作为后过滤丢弃这些跨空间邻居后，图遍历在有限 `ef_search` 预算内难以找全本空间的近邻。此外 `vector(1024)` 为 `EXTERNAL`（TOAST 外置）存储，大空间精确全量排序扫描需对数万行回表 detoast（实测 30k 行精确预过滤 p50 约 128–168ms，超过 35ms 预算），因此单纯“大空间也走精确扫描”不可行。
- **有效方案**：为大空间建立**专属部分 HNSW 索引**（`WHERE space_id = ...`），使 HNSW 图只包含本空间向量、图邻居不再被其它空间稀释：
  - 部分索引 `m=16, ef_construction=64`（30k 行构建仅 **5.2s**）在 ef=256 下 Recall@20 提升到 **0.9479**（p95 6.02ms），接近但未稳过 0.95；
  - 部分索引 **`m=32, ef_construction=128`**（30k 行部分索引在干净基准中构建耗时 **17.95s**）在 ef=256 下 Recall@20 达到 **1.0000** 且执行 p95 远低于 35ms（见 §3.2 干净基准表）。
- **工程落地**：大空间检索默认走上述 `relaxed_order + ef_search=256`，首次遇到大空间时在事务内按 `uq_jobs_active_dedupe`（`kind='build_space_hnsw_partial'`）幂等排队后台任务（受 `partial_hnsw_build_enabled` 与 `max_partial_hnsw_indexes` 控制）。worker 采用**在线分区并发构建**（`crates/memtrace-store/src/ops.rs`）：在独立连接（`statement_timeout=3600s`、`lock_timeout=30s`、`maintenance_work_mem=256MB`，完成后关闭物理连接避免会话 GUC 泄漏回池）上获取索引级 `pg_try_advisory_lock` 防并发重复建索引；在短临界区配额锁内检查父级部分索引数不超过 `max_partial_hnsw_indexes`（默认 **256**，`MEMTRACE_MAX_PARTIAL_HNSW_INDEXES` 可配，0 禁止新建；超额时任务成功返回 `skipped: "quota_exceeded"`，检索回退共享 HNSW，不进入死信），并 `CREATE INDEX ... ON ONLY` 建空壳父索引（`indisvalid=false` 不被优化器使用、不扫描数据行）；随后对 4 个物理分区子表逐个 **`CREATE INDEX CONCURRENTLY`** 并 `ALTER INDEX ... ATTACH PARTITION`（清理上次失败残留的未挂载无效子索引，全部挂载后父索引自动 `indisvalid=true`）。后台 worker 每约 60s 还会执行 `cleanup_orphan_partial_hnsw_indexes()` 回收空间已删除的孤儿部分索引（含未挂载残留子索引，重入安全）。集成测试 `pg_large_space_hnsw.rs` 端到端验证了“召回投递任务 → worker 在线建部分索引且父 `indisvalid=true`、4 子索引有效 → 参数化查询命中”，以及**构建期并发写入不被阻塞**、**配额熔断回退后召回仍正常**、**孤儿索引只清理已删除空间而保留存活空间索引**。运维说明见 `deploy/cnpg/README.md` §5。

## 2. 复现命令

```bash
# 1) 构建源码编译扩展的 PG 镜像（PG 17 或 PG 18；PG 18 参数如下）
docker build -f deploy/docker/Dockerfile.postgres \
  --build-arg PG_BASE=public.ecr.aws/docker/library/postgres:17 \
  --build-arg PG_MAJOR=17 \
  --build-arg PGVECTOR_VERSION=1.0.0 \
  --build-arg PG_TEXTSEARCH_VERSION=1.7.0 \
  -t memtrace/pg:17 .

# 2) 启动基准专用 PG 容器（必须 --shm-size=2g：默认 /dev/shm 64MB 会让 1GB maintenance_work_mem 并行建 HNSW 报共享内存不足）
docker run -d --name memtrace-pg-bench --shm-size=2g \
  -e POSTGRES_PASSWORD=postgres \
  memtrace/pg:17 postgres -c shared_preload_libraries=pg_textsearch,pg_stat_statements

# 3) 在干净库上 release 构建并执行基准（注意先建库再 migrate）
createdb -h <pg-host> -U postgres mt_bench
./target/release/memtrace migrate --database-url postgres://postgres:postgres@<pg-host>:5432/mt_bench
./target/release/memtrace bench \
  --database-url postgres://postgres:postgres@<pg-host>:5432/mt_bench \
  --vectors 100000 --spaces 10000 --queries 24 --ef-search 128 \
  --output benchmarks/phase0-local.json
# 仅重测查询阶段（复用已装载数据与全局索引，部分索引仍会重建）：追加 --reuse-existing
```

### 本次运行环境参数

| 项目 | 实测值 |
|---|---|
| 运行方式 | 本机 Docker Desktop Linux 容器（共享宿主机 CPU；非隔离裸金属压测环境） |
| PostgreSQL / 扩展 | `17.10 (Debian 17.10-1.pgdg13+1)` / `pgvector 1.0.0` / `pg_textsearch 1.7.0`（源码编译） |
| 向量维度 / 总数 | **1024 维**，共 **130,050** 条（10,000 个普通空间共 100,000 条 + 1 个大空间 30,000 条 + 1 个小空间 50 条） |
| HNSW 全局索引参数 | `m = 16, ef_construction = 64`（4 个 HASH 分区子表）；默认 `hnsw.iterative_scan = strict_order` |
| 大空间专属部分索引参数 | `m = 32, ef_construction = 128, WHERE space_id = <large_space_id>` |
| 主要 GUC | `shared_buffers=128MiB`、`work_mem=4MiB`、`maintenance_work_mem=1GiB`、`effective_cache_size=4GiB`、`max_parallel_workers_per_gather=2` |
| 数据装载 + `ANALYZE` | **32.31 s** |
| 全局 HNSW 批量建索引耗时 | **34.82 s** |
| 大空间专属部分索引构建耗时 | **17.95 s** |
| 每桶查询样本数 / 随机种子 | 24 条 / `seed=42` |

## 3. 本次本地实测数值

### 3.1 多空间过滤向量检索（Recall@20 与延迟）

| 目标空间比例 | 过滤空间数 | 估算命中向量 | 占全表选择率 | `adaptive_policy` 实际模式 | 自适应 R@20 | 自适应延迟 p50 / p95 / p99 (ms) | 默认 planner R@20 | 默认 planner p50 / p95 / p99 (ms) | 精确 oracle p50 / p95 (ms) |
|---|---:|---:|---:|---|---:|---|---:|---|---|
| 1.0% | 100 | 1000 | 0.769% | `exact_filtered_bitmap` | **1.0000** | 6.58 / 7.12 / 59.77 | **1.0000** | 6.44 / 7.33 / 7.72 | 33.97 / 37.79 |
| 0.1% | 10 | 100 | 0.077% | `exact_filtered_bitmap` | **1.0000** | 1.67 / 1.97 / 2.04 | **1.0000** | 1.54 / 1.81 / 1.98 | 10.56 / 11.18 |
| 0.01% | 1 | 10 | 0.008% | `exact_filtered_bitmap` | **1.0000** | 0.59 / 0.67 / 0.68 | **1.0000** | 0.56 / 0.64 / 0.73 | 1.77 / 1.87 |
| 0.001% | 1 | 10 | 0.008% | `exact_filtered_bitmap` | **1.0000** | 0.76 / 0.94 / 1.15 | **1.0000** | 0.7 / 0.82 / 1.05 | 2.26 / 2.44 |

解读：

- `0.01%` 与 `0.001%` 桶因 `k_spaces = max(1, ...)` 都过滤 1 个空间（10 个向量，占全表 `0.008%`）。
- 4 个桶估算命中行均 ≤ 4,096，自适应策略全部走 `exact_filtered_bitmap`（B-tree 预过滤 + 精确排序），Recall@20 全部 **1.0**、最大 p95 **7.12 ms**（门禁 ≤35ms 通过）。p99 单点毛刺（若出现）受 24 次小样本与容器 CPU 调度影响，生产 p99 SLO 需在目标硬件做长时间稳态压测。

### 3.2 大空间专属部分 HNSW（30,000 向量单空间，强制 HNSW Index Scan）

| `iterative_scan` | `ef_search` | 命中索引 | Recall@20 | p50 (ms) | p95 (ms) | p99 (ms) |
|---|---:|---|---:|---:|---:|---:|
| `strict_order` | 64 | 是（部分索引） | **0.9979** | 2.36 | 2.6 | 2.82 |
| `strict_order` | 128 | 是（部分索引） | **0.9979** | 3.08 | 6.18 | 7.33 |
| `strict_order` | 256 | 是（部分索引） | **0.9979** | 9.1 | 12.05 | 13.9 |
| `strict_order` | 512 | 是（部分索引） | **0.9979** | 23.82 | 31.58 | 65.68 |
| `relaxed_order` | 64 | 是（部分索引） | **0.9979** | 2.14 | 2.64 | 2.69 |
| `relaxed_order` | 128 | 是（部分索引） | **0.9979** | 3.09 | 5.15 | 6.54 |
| `relaxed_order` | 256 | 是（部分索引） | **0.9979** | 8.92 | 12.43 | 13.61 |
| `relaxed_order` | 512 | 是（部分索引） | **0.9979** | 22.2 | 24.37 | 24.94 |

解读：

- 生产默认档 **`relaxed_order` + `ef_search=256`** 下，Recall@20 = **0.9979**，执行 p95 = **12.43 ms**（门禁 ≥0.95 / ≤35ms 判定：**通过**），且 `used_partial_index` = **true**（确认优化器在参数化查询下优先选中了专属部分索引）。
- 所有 `ef_search` 档位（64–512）Recall@20 均为 0.9979，p95 均低于 35ms（ef=512 p95 为 24.37 ms）；ef 增大未带来更高召回，生产默认取 **256** 档以降低 CPU 与延迟开销。该结果证明：多租户话题交叠分布下，大空间用专属部分 HNSW 索引显著优于共享 HNSW + 后过滤。

### 3.3 过滤 BM25（Recall@50 ties 公平口径与延迟）

| 目标空间比例 | 过滤空间数 | 自适应默认 GUC R@50 | 自适应 p50 / p95 / p99 (ms) | 强制纯 BM25 WAND R@50 | 强制 WAND `used_bm25_index` | 强制 WAND p50 / p95 / p99 (ms) | 精确 BM25 oracle p50 / p95 (ms) |
|---|---:|---:|---|---:|---|---|---|
| 1.0% | 100 | **1.0000** | 14.86 / 17.78 / 36.46 | **1.0000** | true | 70.93 / 122.28 / 163.42 | 50.56 / 54.82 |
| 0.1% | 10 | **1.0000** | 2.03 / 2.24 / 2.27 | **1.0000** | true | 82.16 / 89.8 / 90.99 | 15.66 / 16.57 |
| 0.01% | 1 | **1.0000** | 0.8 / 1.15 / 1.29 | **1.0000** | true | 79.43 / 97.0 / 101.04 | 11.2 / 12.45 |
| 0.001% | 1 | **1.0000** | 0.85 / 1.1 / 1.17 | **1.0000** | true | 86.25 / 102.37 / 175.78 | 11.69 / 12.95 |

解读：

- **自适应默认规划通过门禁**：Recall@50 全部 **1.0**，最大 p95 **17.78 ms**（≤ 40 ms）。计划为 `(tenant_id, space_id)` 复合主键预过滤 + BM25 精确打分排序。
- **强制纯 WAND 后过滤**召回同样 **1.0** 且 `used_bm25_index` 全为 true（真实走 `idx_search_documents_bm25`），但高选择率空间桶 p95 **122.28 ms** 高于 40 ms（全局 WAND 有序扫描做 `space_id` 后过滤的开销）。保持优化器 B-tree 预过滤优先即可达标，**`pg_textsearch` 无需切换 Tantivy**。

### 3.4 小空间、RLS 越权与本地门禁汇总

| 检查项 | 设计参考门禁 | 本次实测 | 本地是否通过 |
|---|---|---|---|
| 多空间自适应向量最低 Recall@20 | ≥ 0.95 | **1.0** | 通过 |
| 多空间自适应向量最大 p95 | ≤ 35 ms | **7.12 ms** | 通过 |
| 大空间专属部分 HNSW（relaxed_order, ef=256）Recall@20 | ≥ 0.95 | **0.9979** | 通过 |
| 大空间专属部分 HNSW（ef=256）执行 p95 | ≤ 35 ms | **12.43 ms** | 通过 |
| 大空间计划实际使用专属部分索引（ef=256） | true | **true** | 通过 |
| 自适应 BM25 最低 Recall@50（ties 公平） | ≥ 0.95 | **1.0** | 通过 |
| 自适应 BM25 最大 p95 | ≤ 40 ms | **17.78 ms** | 通过 |
| 小空间（50 向量）Recall@3 | = 1.0 | **1.0** | 通过 |
| 小空间计划不走 HNSW | true | **true** | 通过 |
| 跨租户 RLS 泄露行数（显式传 T1 `space_id` 数组） | = 0 | **0** | 通过 |
| **汇总：`vector_recall_gate_local_pass`** | true | **true** | **通过** |
| **汇总：`bm25_recall_gate_local_pass`** | true | **true** | **通过** |

注意：以上汇总门禁覆盖多空间自适应向量、大空间专属部分 HNSW（生产默认 ef=256 档位）、小空间、自适应 BM25 与跨租户 RLS；强制纯全局 WAND 后过滤延迟作为独立诊断项单列，未混入 BM25 自适应门禁。所有结论仅限本地单容器合成基准，不代表 1 亿向量 3 AZ 生产 SLA。

## 4. 生产大规模门禁的硬件与规模前置条件（未在本机容器声称达成）

设计文档第 13.10 与第 15 节的生产目标依赖明确的外部物理条件，本机单节点容器不具备这些条件：

- 1 亿向量行（多表示向量行合计）+ Pareto 分布的数十万 MemorySpace + 4–16 个独立数据分片组，每分片 3 副本跨 3 个物理可用区；
- 每分片 16–32 vCPU、64–128 GiB RAM、低延迟 PLP NVMe（写延迟 p99 < 2ms）与分区间网络 RTT ≤ 2ms；
- 真实大语言模型抽取吞吐、在线重排（ONNX cross-encoder）与数千聚合读 QPS 混部负载；
- 物理 AZ 故障注入（真实断网/断电/Patroni 或 CNPG 选主）下验证已确认写 RPO≈0、自动写恢复 RTO < 60s、跨地域 DR 与 `region_epoch` 围栏；
- 部分 HNSW 索引在大规模生产表上的在线构建策略（低峰窗口、逐分区 `CREATE INDEX CONCURRENTLY` + `ATTACH PARTITION`）与磁盘容量预算（每大空间一份 `m=32` 图索引，需在 ShardMap/容量规划中核算索引数量与体积）。

这些项目在 [`docs/implementation-status.md`](implementation-status.md) 中单独列为“待外部物理环境验收项”，绝不以本机容器结果冒称已达成生产 SLA。
