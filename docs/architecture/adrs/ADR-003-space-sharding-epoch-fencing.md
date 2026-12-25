# ADR-003：以 MemorySpace 为分片原子单位与 `write_epoch` 在线迁移围栏

- 状态：Accepted
- 日期：2026-12-24

## 背景

首期目标为总向量约 1 亿行、数十万记忆空间、单空间百万级事实/事件、聚合读峰值数千 QPS，单地域 3 AZ 高可用。跨多个 Agent 挂载空间检索需要并行扇出，但同一空间内的事实版本、槽位区间、分支历史、证据与技能晋升必须强事务一致。同时希望避免常规 PG 分片扩展的许可证/2PC/重分片复杂度，以及 HPA 扩网关导致数据库连接风暴。

## 决策

1. **按 `MemorySpace`（`space_id`）分片**：每个 MemorySpace 固定映射到一个 PG 分片组（1 主 2 同步副本跨 3 AZ）。单空间内写入与合并提交是该分片组内的**本地 ACID 事务**，稳态热路径零跨库 2PC。
2. **分片组数量**：初期 4 个数据分片组（共 12 个数据 PG 实例）+ 1 个 `memtrace-meta` 元数据 PG HA 组（3 小实例），按负载扩到 8–16 组。主库位置跨 AZ 打散，读副本服务 `eventual` 或满足 `causal_token` LSN 条件的读。
3. **不依赖 Citus 或应用自研 Raft**：K8s 用 CloudNativePG（Apache-2.0）每个分片组一个独立 `Cluster` CR；裸机用 Patroni + DCS + HAProxy。应用自身 ShardMap 存于 `memtrace-meta` PG，不依赖 Patroni 的 etcd。
4. **双水位一致性控制**：
   - 路由缓存：`memtrace_meta` 中的 ShardMap 在网关本地缓存（TTL 2–5s + `LISTEN/NOTIFY` + 重连全量校验）。
   - 权威围栏：每个数据分片本地 `space_routing(tenant_id, space_id, write_epoch, state, region_epoch)` 表是写入权威。写事务用单条 CTE 原子校验 `write_epoch` 与 `state='active'`（不增加网络往返）；旧 epoch 请求写入 0 行并返回结构化 `SHARD_MOVED(new_shard, new_epoch)`，客户端/网关刷新 ShardMap 后携带**同一个 `idempotency_key`** 重试。
5. **两套序号严格分工**：
   - 分支 `local_seq`（`branches.head_local_seq` 原子递增）：用于分支事件 `event_seq`、分支快照与双时态 `known_at` 水位。
   - 空间 `space_seq`（`spaces.change_seq` 通过 `SELECT/UPDATE spaces` 行锁函数 `memtrace_next_space_seq` 递增）：用于 `space_commits.space_seq` 与 `change_log.space_seq`。因为更新 `spaces` 行的事务在提交前一直持有该行排他锁，后续同空间事务必须等其提交/回滚后才能拿到下一个序号，所以**已提交的 `space_seq` 严格连续且无“大序号先提交导致增量漏读”空洞**。真库并发测试已验证。
6. **跨分片读取一致性**：
   - `session_causal`（默认会话级）：返回 `causal_token`，内含各分片观测到的 `pg_lsn` 高水位与 epoch；后续备库读检查 `pg_last_wal_replay_lsn() >= token_lsn`（有界等待如 25ms，未追上回落主库），实现跨挂载空间读己之写与单调读。
   - `per_space_snapshot`：多空间扇出时每个空间读各自合法 MVCC/分支 commit 快照，响应列明每空间精确 `commit_id`，不谎称跨机全局串行化快照。
7. **在线空间迁移（快照 + 连续 `change_log` 追赶 + 单空间写围栏）**：
   - 步骤：预分配 `new_epoch` → 源 MVCC 快照流式 `COPY` 到目标 staging 并记录 `S0` → 按 `(tenant_id, space_id, space_seq > S0)` 持续追赶（无空洞因此可安全按连续水位推进）→ 源短事务置 `space_routing.state='migrating', write_epoch=new_epoch` 阻断旧 epoch 新写 → 应用尾差并核对计数/摘要 → 目标写正式 `space_routing` 和分支头 → `memtrace_meta` CAS 切 ShardMap 并 `NOTIFY` → 客户端重定向重试 → 宽限期后清理源数据。
   - 只有被迁移的那一个空间经历秒级内写暂停（目标 <5s），同分片其他空间完全无感。
8. **跨分片原子导入与三方合并发布**：导入记录先写入带 `import_batch_id` 的不可变修订表但**不建分支事件**；因读者只通过分支事件/可见性函数查询，已提交的 staging 记录也对读者不可见（真库已验证）。最终发布在目标分片一个本地事务内批量插入分支事件并更新批次状态，读者要么看到 0 条要么看到全部（真库用高并发轮询 + 放大插入间隔验证未出现部分可见）。无需跨库 2PC。
9. **高可用复制与防连接风暴**：
   - 每组 3 实例跨 3 AZ，`synchronous_commit=on` + quorum 同步备（`ANY 1`）+ quorum 感知自动选主：任意丢失 1 个 AZ 时，至少一个存活同步备拥有全部已确认提交，**已确认写 RPO≈0**，自动写恢复目标 RTO <60s；丢失 2 个 AZ 按 CP 停写防脑裂。
   - PgBouncer 事务池 + Rust 每分片 `max_in_flight_queries` 有界信号量；网关 HPA 扩容受全局 PG 连接预算公式约束，不会线性放大 `max_connections`。
   - 跨地域默认异步灾备；切换通过严格递增 `region_epoch` fencing 防旧区复活双写，灾难 RPO 诚实等于实际复制滞后量，不宣称跨地域 RPO=0。

## 备选方案与否决理由

- **按实体/边哈希打散到所有分片 + 跨分片 2PC**：一次事实区间接替需跨机 2PC，延迟和故障复杂度爆炸；单空间大图跨分片遍历网络放大。
- **Citus 分布式扩展**：AGPL-3.0 许可证与协调器/扩展部署约束不符合全宽松许可目标；自行实现按空间 ShardMap 路由逻辑简单可控。
- **只靠客户端缓存 ShardMap 切路由、旧分片不设 `write_epoch` 检查**：路由传播窗口内旧主会继续接受写导致双写分裂；`write_epoch` 数据库内围栏是必须的。
- **用序列 `nextval` 直接作为增量 CDC 游标**：并发事务可能高值先提交、低值后提交，增量消费者按最大已见 ID 推进时永久漏掉晚提交低值；改用空间行锁分配 `space_seq` 消除该异常。

## 后果与验证

- 单空间写扩展上限为单个 PG primary（对 LLM 抽取型负载充足；纯结构化高频写超大空间需独立大空间分片组或空间内命令批处理）。
- 已完成的真库验证（PG 17.10）：24 个并发事务在 8 线程池下通过 `memtrace_next_space_seq` 分配 `space_seq` 并提交 `change_log`，序号严格连续无重无空洞；两个并发 `FOR UPDATE SKIP LOCKED` 事务租约认领任务集合不相交；staging 已提交记录在分支事件中不可见、原子发布前后轮询仅观测到 0 或全部 5 条（人为放大事务内插入间隔也未见部分状态）；37 张租户表 RLS 策略全部生效。
