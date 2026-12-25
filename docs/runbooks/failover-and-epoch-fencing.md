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

## Patroni 三节点同步 HA 本机切换实测（含 HAProxy 读写路由）

部署与参数细节见 `deploy/patroni/README.md`，可复现脚本为 `scripts/patroni_ha_test.py`（原始报告 `benchmarks/patroni-ha-local.json`，`overall_ok=true`）：

- 拓扑：`memtrace-pg18` 派生的 `memtrace/patroni:18` 三节点（`ttl=20`、`loop_wait=5`、`retry_timeout=5`、`synchronous_mode=true`、`synchronous_commit=on`、`use_pg_rewind=true`、`use_slots=true`），3 节点 etcd v3.5.15，HAProxy `5000`（`/primary`）与 `5001`（`/replica`），映射宿主 `127.0.0.1:15432`/`15433`。
- 故障前：`patroni-1` leader、`patroni-3` 同步备（`synchronous_standby_names='"patroni-3"'`）、`patroni-2` 普通流复制备；HAProxy RW `pg_is_in_recovery()=false`、RO `pg_is_in_recovery()=true`；预加载 `pg_textsearch,pg_stat_statements` 与 4 个扩展完好。
- 故障注入：`docker stop -t 0 memtrace-patroni-1` 硬停当前主。
- 实测结果：
  - 新主由同步备 `patroni-3` 当选，新同步备切换为 `patroni-2`；
  - **经 HAProxy 恢复可提交写 RTO = 22.479 s**（窗口内 24 次失败写重试尝试）；
  - **RPO = 0**：故障前已确认提交的 40 行全部保留（0 丢失），切换期间及切换后写入的预期 61 行全部落库，并在 RO 复核一致；
  - 4 个扩展与预加载库在切换后完好；
  - 旧主 `docker start` 后经 `pg_rewind` 对齐，**4.833 s** 内重新加入集群并恢复三节点全部 streaming/leader 健康态。
- **边界**：单 Docker 宿主机容器级演练，RPO 按已确认提交丢失计数，未模拟物理多 AZ 断电/断网与跨可用区网络分区；跨 AZ 物理演练与 etcd 网络分区下的 fencing 仍需在目标机房/云环境执行。
