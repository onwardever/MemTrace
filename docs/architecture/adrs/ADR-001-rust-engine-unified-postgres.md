# ADR-001：Rust 认知与事务引擎 + 统一 PostgreSQL 事务底座

- 状态：Accepted（用户确认）
- 日期：2026-12-24

## 背景

MemTrace 需要同时提供：原生情景/语义/程序性记忆、双时态时序知识图谱、巩固与冲突消解、MCP 原生接口、记忆挂载与迁移、单节点与 3 AZ 高可用部署，并满足高性能和高可用。需要决定用 Rust 做到哪一层，以及存储底座是统一单库还是多专用数据库拼装。

## 决策

1. **全部上层数据库逻辑用 Rust 实现**：领域类型与 JSON Schema、双时态区间代数、谓词本体与冲突策略、不可变修订与分支状态机、混合检索规划、ContextPack 编译器、巩固/技能生命周期、`.mtrace` 导入导出、迁移/挂载控制面与 MCP 网关。
2. **规范数据只写入 PostgreSQL**：以 PostgreSQL 17/18（生产默认 PG 18 指定补丁）作为唯一规范事务真源。使用：
   - `pgvector`（PostgreSQL License）提供向量列与 HNSW；
   - `pg_textsearch`（PostgreSQL License，非 AGPL 的 ParadeDB `pg_search`）提供真 BM25；
   - 关系表 + B-tree/GIN/GiST 覆盖索引表达图邻接、双时态与证据；
   - 同事务写 `change_log`、任务队列、幂等表与审计表。
3. **规范索引与事务同源**：默认配置下事实、分支头事件、向量索引与 BM25 索引在同一 PG 事务提交、同一 WAL 流复制和 PITR 中恢复；不存在跨图库/向量库/ES 的最终一致同步缝隙。派生缓存（进程内 `moka`）可丢弃；若选择 Tantivy 外部全文索引适配器，则其定位明确为可重建派生视图，返回前统一回 PG 水化并复核双时态与 ACL。
4. **单机与集群同一套 SQL 语义**：
   - 单机：Docker Compose（Rust 服务 + 1 个定制 PG 实例）或 systemd 本机服务，不引入零子进程的第二套 KV/嵌入式存储内核。
   - 集群：按 `MemorySpace` 分片到多组独立 PG HA 集群（详见 ADR-003）。
5. **非参数化外部记忆为真源**：不管理跨模型 KV-Cache，不做 LoRA 训练流水线；推理侧 prefix/KV cache 由推理引擎自然加速，不作为记忆持久真源。

## 备选方案与否决理由

| 备选 | 否决理由（基于官方文档/源码核查） |
|---|---|
| Neo4j + Qdrant/Milvus + Elasticsearch + MongoDB | Neo4j Community 官方手册不含 clustering/failover/备份（Enterprise 才含）；FalkorDB SSPL、Memgraph BSL；跨库分布式事务/同步缝隙与 3–4 倍 HA/备份运维面 |
| SurrealDB | 官方部署文档写明自助多节点 HA 使用 SurrealDS（Enterprise），主项目 BSL 1.1 限制作为 Database Service |
| HelixDB | Apache-2.0 Rust 图+向量+BM25 概念接近，但官方文档写明开源本地服务无认证/TLS、仅单 writer fencing；Cloud 单 writer + 固定 2 readers，故障切换写最长等 90s 且可能 `write_outcome_unknown`；索引格式单向升级 |
| YugabyteDB 分布式 YSQL | 官方 pgvector 文档写明过滤在 `ybhnsw` 扫描后、不支持并发建向量索引、不支持部分向量索引、向量索引不支持 xCluster DR/PITR、向量索引文件不受静态加密保护 |
| Kuzu / LadybugDB 嵌入式图库 | Kuzu 2025-10 已归档；Ladybug 是 MIT 嵌入式 C++（`lbug` 包含约 19.8 万行 C++），无分布式 HA，破坏纯 Rust 编译链简洁性 |
| 自研 openraft 多 Raft KV + redb/fjall + Qdrant Edge | redb/fjall 本身成熟宽松许可，但 Qdrant Edge 官方标注 beta、无副本、需手动同步 `optimize()`；自研 MVCC/图索引/ANN 崩溃一致性与在线迁移工程量放大 2–3 倍，需 Jepsen 级验证，留作后续独立路线 |

## 后果

### 正面

- 事务性正确性建立在 PostgreSQL 数十年验证的 WAL、MVCC、约束、触发器和流复制之上；单机与集群行为一致。
- 依赖许可证干净（PostgreSQL/pgvector/pg_textsearch/CNPG），核心与分布式 HA 可按 Apache-2.0 开放且商用。
- Rust 发挥内存安全、无 GC 尾延迟、单二进制交付和官方 `rmcp` 生态优势，同时避免陷入存储内核泥潭。

### 代价与约束

- 存储进程是 PG 而非纯 Rust 单二进制数据库内核；单机交付接受 Compose 或 systemd。
- 单空间写吞吐受该空间所在分片组 primary 限制（符合“MemorySpace 内强事务”边界；超大空间走独立分片组隔离）。
- 自定义扩展 `pg_textsearch` 需要 `shared_preload_libraries`，因此自托管推荐统一构建定制 PG 镜像；使用不支持该扩展的云托管 PG 时启用内置 `tsvector`/GIN 回退或 Tantivy 派生索引。

### 真库验证发现（已写入设计与测试门禁）

1. **扩展二进制必须与服务器小版本严格匹配**：实测把针对 PG `17.12+` 预编译的 `pg_textsearch` `.so` 装到 PG `17.10` 容器时，启动报 `undefined symbol: heap_datum_check` 失败；换用与 `17.10` 兼容的预编译版本后正常加载。因此生产镜像必须在同一 Dockerfile 内基于精确 `postgresql-server-dev-<major.minor>` 源码编译扩展（或严格匹配发行版包），不能随意拼装预编译 zip。
2. **`pgvector` 过滤计划行为（PG 17.10 + pgvector 0.8.7 实测）**：子分区 HNSW 索引在父表非分区过滤查询上被正常选用（Merge Append 子 HNSW Index Scan）；当 `space_id` 选择率高、候选少且 PK 前缀为 `(tenant_id, space_id, ...)` 时，优化器在默认 GUC 下自动选择 B-tree/精确扫描加精确距离排序（100% 召回）；30,000 行大空间在相同复合 PK 下自动选择 HNSW Index Scan。**不要为了“强制走 HNSW”全局设 `enable_seqscan=off`**——这只会把优化器推向另一种 B-tree 路径。应在 Phase 0 用 pgvector 1.0.x（默认迭代扫描开启）按目标规模标定阈值与 `hnsw.ef_search`/`max_scan_tuples` 预算，并在批量灌入后执行 `ANALYZE`。
3. **`pg_textsearch` 要点**：部分索引和动态 SQL 显式传 `to_bm25query(text, index_name)`；RLS 不过滤 BM25 语料统计（存在聚合词频统计侧信道），高隔离租户使用独立数据库/索引；分区表 BM25 IDF 按叶子分区局部计算，因此搜索文档表不与向量一样细分为大量哈希桶；生产用 `compaction='manual'` 配合外部限预算维护调度，热备查询开启 `hot_standby_feedback=on`。

## 参考

- [pgvector](https://github.com/pgvector/pgvector) / [pg_textsearch](https://github.com/timescale/pg_textsearch) / [CNPG](https://cloudnative-pg.github.io/docs/1.28/)
- [YugabyteDB pgvector 限制](https://docs.yugabyte.com/stable/additional-features/pg-extensions/extension-pgvector/)
- [SurrealDB 部署模型](https://surrealdb.com/docs/operate/self-hosted/deployment-models) / [HelixDB 本地服务](https://docs.helix-db.com/database/helix-db/start-here/local-development/local-server)
- [Hindsight 存储说明](https://hindsight.ai/oss/developer/storage)（独立佐证单 PG 多模态事务底座路线）
