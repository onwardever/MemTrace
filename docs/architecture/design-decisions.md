# 核心设计决策与选型原则

本文属 Diátaxis 原理解释（Explanation）类文档，汇总 MemTrace 的核心工程取舍与不变量。完整论证见 [memtrace-design.md](memtrace-design.md)，逐条背景与备选方案见下方 ADR。

## 已确认的 8 项核心决策

以下决策已经用户逐项确认，构成整个架构不可擅自更改的前提：

| # | 维度 | 决策 |
|---|---|---|
| 1 | 存储内核路线 | **Rust 认知与数据库引擎 + 统一 PostgreSQL 事务底座**（复用 PG 事务/WAL/同步复制/PITR + `pgvector` + `pg_textsearch`；不从零自研 Raft+LSM 内核，不拼装多套图/向量/搜索库） |
| 2 | 单节点形态 | **Docker Compose / systemd**（1 个 Rust 服务 + 1 个定制 PG 实例；不为“零子进程”另写嵌入式存储后端） |
| 3 | 参数态范围 | **非参数化外部记忆为主**（不迁移跨模型 KV-Cache，不做 LoRA 训练流水线；推理侧 prefix cache 自然受益） |
| 4 | 规模与高可用 | **中大型单地域 3 AZ**（目标约 1 亿向量行含多表示、数十万空间、单空间百万级事实/事件、数千聚合读 QPS；跨地域异步灾备而非跨洋同步强写） |
| 5 | 迁移/挂载形态 | **首期四种全覆盖**：实时远程挂载、快照克隆/Fork、私有叠加 Overlay、离线 `.mtrace` 导出导入（均已实现） |
| 6 | 自我与身份 | 默认 **`provenance_preserve`**（保留 `experiencer_id`，A 的经历不被 B 误认成自己的）；另提供显式授权的 **`persona_transfer`** |
| 7 | 冲突自治度 | **分级自治**：明确用户纠错、作用域共存、权威接替自动原子处理；同权冲突置 `disputed`；程序性规则/技能晋升走验证与可配置审批 |
| 8 | 技能可移植 | **能力声明 + 挂载时 `tool_manifest` 绑定检查**：未绑定/超权步骤禁用；**DB 从不执行脚本** |

## 为什么用 Rust 实现引擎

**非常适合用 Rust 写核心引擎、双时态/分支事务模型、检索规划与 ContextPack、巩固/冲突/技能状态机、`.mtrace` 迁移与 MCP 服务；不建议首期用 Rust 从零自研存储内核。** Rust 提供无 GC 停顿的低尾延迟、内存安全、单二进制交付和官方 MCP SDK（`rmcp`）；事务持久化、索引 WAL 与流复制交给 PostgreSQL 底座，把工程投入集中在记忆模型与演化语义差异化上。详见设计文档[第 3 章](memtrace-design.md)。

## 三条架构硬不变量

三条硬不变量：

1. **一个规范事务真源**：图、双时态版本、分支可见事件、证据、ACL、向量与 BM25 索引默认在同一个 PG 分片事务提交、同一 WAL 流复制与 PITR 恢复。
2. **热路径与认知路径分离**：写入与检索默认零 LLM；LLM 只在事务外产出领域提案 JSON，由受信 Rust 代码执行参数化命令，绝不执行 LLM 生成的 SQL/Shell。
3. **不可变修订 + 完整来源 + 四身份分离**：区分 `owner_principal_id`（所有者）、`subject_ids`（关于谁）、`experiencer_id`（谁的经历）与仅从 Token 推导的当前调用者。

## 架构决策记录 ADR

  - [ADR-001：Rust 引擎 + 统一 PostgreSQL 底座](adrs/ADR-001-rust-engine-unified-postgres.md)
  - [ADR-002：不可变修订 + 双时态区间 + 追加式分支事件模型](adrs/ADR-002-bitemporal-immutable-branch-model.md)
  - [ADR-003：以 MemorySpace 为分片原子单位与 `write_epoch` 在线迁移围栏](adrs/ADR-003-space-sharding-epoch-fencing.md)
  - [ADR-004：MCP 无状态双挂载（MountProfile URL + 显式 `mount_id`）](adrs/ADR-004-mcp-stateless-dual-mount.md)
  - [ADR-005：程序性记忆类型边界、能力绑定与分级晋升](adrs/ADR-005-procedural-boundary-and-promotion.md)
  - [ADR-006：`.mtrace` v1 逻辑格式、信任签名与原子 staging 导入](adrs/ADR-006-mtrace-logical-bundle-atomic-import.md)
