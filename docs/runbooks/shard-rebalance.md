# Runbook: 分片扩容、搬迁与再平衡

## 数据模型与放置映射

- `spaces.placement_shard_group` 标识放置分片组；`spaces` 在 meta 库保留全局目录行，在目标分片库物化空间骨架行（含 `branches`/`branch_lineage`/`space_routing`）。
- `shard_groups`（`rw_host/rw_port/ro_host/ro_port`，扩展列 `database_name` 与可选 `app_database_url`）描述物理分片库；`app_database_url` 可写完整连接串（支持 Pooler/独立凭据，标记 `#[serde(skip)]` 不会经 `/v1/routing` 泄漏）。
- `shard_map (tenant_id, placement_shard_group, shard_group_id, write_epoch, state)` 将租户放置组映射到物理 `shard_groups`。
- `Store::run_space_tx(space_id, ...)` / `resolve_space_app_pool` 按空间路由到所属分片库的事务池（`SET ROLE memtrace_app` + 该空间 `write_epoch` 校验与 HMAC 票据注入）；远端分片池首次初始化自动检查迁移状态并同步 meta 的 `memtrace_private.key_store` HMAC 密钥，保证跨库票据验签一致。
- 控制面表 `spaces`（全局目录）、`space_grants`、`mounts`、`mount_profiles` 留在 meta 库（不随空间数据搬到分片库，避免误清 ACL 或跨库外键耦合）；业务表 `jobs` 留在各自空间所在分片库，由后台 worker 遍历所有分片 admin 池分别消费。

## 内置自动跨分片搬迁执行器（推荐）

入口：

- 领域方法：`Engine::rebalance_space(&auth, space_id, target_shard_group_id)`（`crates/memtrace-store/src/rebalance.rs`）；
- REST：`POST /v1/spaces/{space_id}/rebalance`，JSON `{"target_shard_group_id": <shard_group_id>}`，要求 Bearer 主体在该空间具备 `memory:policy` scope；
- CLI：`memtrace space rebalance --space-id <uuid> --target-shard-group <shard_group_id> --database-url "$ADMIN_URL"`。

执行器自动完成以下原子/可恢复步骤（无需外部控制面代拷数据）：

1. **前置检查与写围栏**：校验 `Policy` 权限、目标分片组存在且 `state='active'`、源分片非同一目标；在源分片库与 meta 库将 `space_routing.state` 置为 `'migrating'`（新写立即被 `MTX-WRITE-FENCED` 拦截）。
2. **最小 FK 环延迟拓扑排序**：自动发现源库所有带 `space_id` 的顶层用户表（排除控制面表 `mounts`/`space_grants` 与实例级身份序列审计表 `audit_log`）；仅对**真正处于 FK 环上且引用列可空**的外键（如 `spaces.default_branch_id`、`procedures.current_version_id`）做单约束粒度延迟，绝不延迟 `assertion_revisions.slot_id` 等触发器要求非空的槽位列；自引用 FK 按父先子后行级 DFS 排序。
3. **非破坏分批幂等拷贝**：显式排除生成列（`valid_during`、`occurred_during`、`search_tsv` 等 `attgenerated`），用 `jsonb_populate_recordset` 每批 400 行 `INSERT ... ON CONFLICT DO NOTHING`；同事务第二遍按 PK 恢复延迟 FK 列并同步 `branches` 头水位/状态、`spaces.change_seq`/`last_commit_at`。**绝不 DELETE 任何源表、绝不做预清理 DELETE**（append-only 表保持只追加语义）。
4. **切流前 100% PK 存在性校验**：核对源端所有行的主键在目标端全部存在；任一缺失立即把源/元库 `space_routing.state` 恢复为 `'active'` 并中止返回错误（源库数据未被删改，可直接排查后重跑，重跑因 `ON CONFLICT DO NOTHING` 幂等）。
5. **切流与写围栏自愈**：在 meta 事务分配新放置组并递增 `spaces.placement_shard_group` 与 `write_epoch`、更新 `shard_map`/`space_routing` 恢复 `'active'`，同步目标分片 `space_routing.state='active'` 与新 `write_epoch`，源分片 `space_routing.state='read_only'`，递增池缓存代数 `invalidate_all_space_pool_caches()`。持有旧路由缓存的 Engine 遇到源分片 `read_only` 围栏时自动失效池缓存并重试一次；SDK 对带幂等键的写遇到陈旧 `read_only` 围栏自动重试（`migrating` 围栏不重试写）。

运维建议：

- 若需限定影响窗口，先暂停新空间迁入与大批量导入任务；搬迁期间读请求在 `eventual` 一致性下可读源快照，`strict` 读按围栏返回可重试/一致性错误（客户端退避）。
- 搬迁完成后在目标库复核：`memtrace doctor`、按空间统计 `assertion_revisions`/`episodes` 行数与 `recall` 抽检。源分片旧副本保留 `read_only` 供观察期核对，确认无误后可由运维按离线备份策略清理（执行器不会自动删源数据）。

## 手工备用流程（执行器不可用或灾难恢复时）

1. **准备目标分片组**：目标库运行 `memtrace migrate`（迁移版本与源库一致），在 `shard_groups` 注册目标库（含正确 `database_name`/`app_database_url`），确保目标库已授 `memtrace_service` `CONNECT` 权限（迁移 `0006` 自动授予）并同步 `key_store`。
2. **写排空**：将 `space_routing.state` 更新为 `'migrating'`。
3. **离线导出/导入**：用 `.mtrace` 签名包（`memtrace transfer export` → `import_plan`/`import`）或 PG 逻辑备份导入目标分片库（保留 UUID 时注意冲突映射，推荐 `.mtrace` 业务包语义导入）。
4. **切流**：更新 `shard_map.shard_group_id`、`spaces.placement_shard_group` 与 `write_epoch`，设置 `space_routing.state='active'`，并清理空间池缓存。

## 向量表分区

- 默认 `embeddings_mp_default` 按 `HASH` 分为 4 个子分区（`embeddings_mp_default_p0..p3`）；跨分片拷贝经父表写入自动路由到目标库分区。
- 生产大容量分片建议在基线模板中按更大 `modulus` 预建哈希分区，使用 `CREATE INDEX CONCURRENTLY` 逐分区构建 HNSW 后再 `ALTER TABLE ... ATTACH PARTITION`（见 `deploy/cnpg/README.md` 部分 HNSW 在线构建与孤儿回收说明）。
