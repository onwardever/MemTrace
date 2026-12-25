# Runbook: 主备切换、写 epoch 围栏与脑裂防护

## 多层围栏设计
1. **PostgreSQL 主备层**：
   - CNPG 使用单实例 `rw` Service 指向当前 Primary；池化使用 `Pooler`（`poolMode: session`）。
   - Patroni 使用 HAProxy `memtrace_rw`（健康检查 Patroni REST `:8008/primary`），旧主失去 DCS 锁后在 `ttl` 内自降为只读或停止 PG。
2. **MemTrace 空间路由层**：
   - `space_routing.state` 非 `active`（`migrating` / `read_only`）时，`commit_batch` 立即以 `MTX-WRITE-FENCED`（不可自动重试）拒绝所有写事务。
   - 分片迁移前先将 `space_routing.state` 置为 `migrating`（写排空），再迁移数据并递增 `write_epoch`。
3. **Leader 租约 epoch 围栏（`ShardPoolRouter`）**：
   - 每个分片写所有权持有 `write_epoch`。网关每次执行受管写前调用 `assert_leader_epoch(space_id, lease_epoch)`。
   - 若缓存租约的 `epoch` 低于当前 `space_routing.write_epoch`，返回 `MTX-EPOCH-FENCED` 并附带 `current_write_epoch`；旧主不得重试使用旧 epoch，必须重新向控制面申请租约。

## 切换步骤（CNPG 主备切换后）
1. 确认旧 Primary 已降级且 `memtrace-meta-rw` / `memtrace-shard-*-rw` Service 指向新 Primary。
2. 对受影响空间递增 `write_epoch`（`ShardPoolRouter::bump_write_epoch` 或控制面 SQL 同时更新 `space_routing` 与 `spaces`），使所有旧主缓存租约失效。
3. 重启或滚动更新持有缓存租约的网关实例，使其拉取新 epoch。
4. 运行 `memtrace doctor` 检查 HNSW 索引 `indisvalid & indisready`、RLS 策略与票据函数；抽检写事务无 `MTX-EPOCH-FENCED` 滞留。

## PgBouncer 为什么使用 `session` 池模式
- `Store` 连接初始化在 `app_pool` 会话上执行 `SET ROLE memtrace_app`（角色非超级用户、NOBYPASSRLS）。
- 若使用 `transaction` 池模式，物理连接复用会把上一会话的 `ROLE` 与 `statement_timeout` 带给后续无关会话。
- 数据面鉴权票据 `app.authz_ticket` 始终在事务内以 `set_config(..., true)` 设置，事务结束自动失效；配合 `session` 池模式与 `server_reset_query = DISCARD ALL` 消除角色泄漏。
