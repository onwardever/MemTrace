# Runbook: 分片扩容、搬迁与再平衡

## 数据模型与放置映射
- `spaces.placement_shard_group` 标识放置分片组。
- `shard_map (tenant_id, placement_shard_group, shard_group_id, write_epoch, state)` 将租户放置组映射到物理 `shard_groups`（`rw_host/rw_port/ro_host/ro_port`）。
- `ShardPoolRouter` 按 `(tenant_id, placement_shard_group)` 解析后端并缓存远端 `PgPool`（`SET ROLE memtrace_app`），本地组直连本地池。

## 分片搬迁标准流程（控制面协调）
1. **准备目标分片组**：在新物理后端建同名库、跑 `memtrace migrate`（或基线快照恢复），在 `shard_groups` 注册新后端（初始 `state='active'`），在 `shard_map` 中为新放置组预置映射。
2. **写排空**：将 `space_routing.state` 更新为 `'migrating'`。此时所有新写被 `commit_batch` 以 `MTX-WRITE-FENCED` 拦截；`eventual` 读仍可读旧快照，`strict` 读返回 `MTX-CONSISTENCY-UNAVAILABLE`（客户端可退避到 `eventual` 或稍后重试）。
3. **数据拷贝与校验**：复制空间数据（优先用 `.mtrace` 签名包或 `pg_dump --table` 带 FK 顺序导出/逻辑复制）到新后端。
4. **切流与 epoch 递增**：在元数据库事务中更新 `shard_map.shard_group_id`（指向新后端）→ `space_routing.write_epoch = write_epoch + 1`、`spaces.write_epoch` 同步 → `space_routing.state = 'active'`。旧 `write_epoch` 缓存租约全部失效（`MTX-EPOCH-FENCED`）。
5. **验证与回滚**：在新分片抽检 `recall` 与写入；若切流后异常，回退 `shard_map` 映射并再次递增 `write_epoch` 后恢复 `active`。

## 向量表分区
- 默认 `embeddings_mp_default` 按 `HASH(space_id)` 分 4 个分区（`embeddings_mp_default_p0..p3`）便于草案审阅。
- 生产大容量分片建议在基线模板中按 `modulus=32` 或更大预建哈希分区，使用 `CREATE INDEX CONCURRENTLY` 逐分区构建 HNSW 后再 `ALTER TABLE ... ATTACH PARTITION`（避免在线长锁）。
