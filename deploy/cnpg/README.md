# MemTrace CloudNativePG (CNPG) 部署说明

本目录清单面向 CloudNativePG v1.28+（已在隔离 Kind v1.33.1 + CNPG v1.31.0 operator 上用真实 admission webhook 做 `kubectl apply --dry-run=server` 19/19 全过验证；生产多 AZ 故障切换演练仍需在目标云集群执行）。

## 1. 为什么不能用普通 `postgres` 官方镜像

CNPG 要求 operand 镜像满足：

- `postgres` 用户 **uid=26**（CNPG pod 默认 `securityContext.runAsUser=26, fsGroup=26`），而 Debian 官方 `postgres` 镜像 uid=999；
- `PATH` 中直接包含 `initdb/postgres/pg_ctl/pg_controldata/pg_basebackup`；
- 自带 `barman-cloud-*` 工具；
- `shared_preload_libraries` 必须由 CNPG 托管（写在 `spec.postgresql.shared_preload_libraries` 数组字段），写在 `spec.postgresql.parameters` 会被 CNPG admission webhook 拒绝（`Can't set fixed configuration parameter`）。

因此本目录使用 `memtrace/pg-cnpg:18` operand 镜像，由 [`../docker/Dockerfile.cnpg`](../docker/Dockerfile.cnpg) 基于官方 `ghcr.io/cloudnative-pg/postgresql:18` 多阶段**原位源码编译** `pgvector` + `pg_textsearch`（builder 与 runtime 同一基底，保证 glibc 与 `postgresql-server-dev-18` headers 小版本 ABI 完全一致；PGDG 主源不可用时自动回退官方归档站 `apt-archive.postgresql.org`）。

## 2. 构建并分发镜像

```bash
# 1) 预取源码 tarball（若 vendor 目录尚未下载）
bash scripts/fetch-vendor.sh

# 2) CNPG operand 镜像（bullseye 基底默认自动切到官方 archive.debian.org 避免 EOL 池 404）
docker build -f deploy/docker/Dockerfile.cnpg -t memtrace/pg-cnpg:18 .
# 如国内拉取官方归档慢，可指定同内容 Debian 归档镜像加速（本地已实测 54s 构建通过）：
# docker build --build-arg DEBIAN_MIRROR=https://mirrors.nju.edu.cn/debian-archive -f deploy/docker/Dockerfile.cnpg -t memtrace/pg-cnpg:18 .

# 3) 网关 / worker 镜像
docker build -t memtrace/server:0.1.0 .

# 推送到私有 Registry 或加载到本地 kind 集群（本地 kind 验证）：
# docker tag memtrace/pg-cnpg:18 registry.example.com/memtrace/pg-cnpg:18
# docker push registry.example.com/memtrace/pg-cnpg:18
# kind load docker-image memtrace/pg-cnpg:18 memtrace/server:0.1.0 --name <your-kind-cluster>
```

## 3. 创建 Secrets（不随默认 kustomization 提交真实口令）

`Cluster` 启用了 `enableSuperuserAccess: true` 与 `superuserSecret: memtrace-superuser`（CNPG 默认关闭 `superuserSecret` 并会把 `postgres` 口令置 `NULL`，因此必须显式开启），网关/worker 通过 `POSTGRES_PASSWORD` SecretKeyRef 展开拼入 `DATABASE_URL`：

```bash
kubectl create namespace memtrace 2>/dev/null || true
# 以下资源未设置 metadata.namespace，默认应用到当前 kubeconfig namespace；生产建议先 kubectl config set-context --current --namespace=memtrace
kubectl create secret generic memtrace-superuser \
  --type=kubernetes.io/basic-auth \
  --from-literal=username=postgres \
  --from-literal=password='<strong-pg-password>'
kubectl create secret generic memtrace-owner-secret \
  --type=kubernetes.io/basic-auth \
  --from-literal=username=memtrace_owner \
  --from-literal=password='<strong-owner-password>'
kubectl create secret generic memtrace-api \
  --from-literal=bearer-token='<strong-gateway-bearer-token>'
# 或参考 secrets.example.yaml 修改后 kubectl apply -f
```

### 两条经真实 CNPG bootstrap 验证的坑（已在清单与校验脚本中防回归）

1. **`postInitSQL` 在 `postgres` 维护库执行，`postInitApplicationSQL` 才在业务库执行**：`CREATE EXTENSION`（vector/pg_textsearch 等）必须放在 `postInitApplicationSQL`，否则业务库里没有扩展，后续建 HNSW/BM25 索引会失败；全局角色 `memtrace_app` 放在 `postInitSQL`。
2. **禁止在 initdb SQL 中使用 `$$` 美元引号**：Kubernetes 展开容器 `args` 时会把 `$$` 折叠成单个 `$`（实测 `DO $$` 变成 `DO $` 触发 SQL `42601` 语法错误，导致 init 容器 `CrashLoopBackOff`）。因此角色创建使用普通 `CREATE ROLE` 语句（新库 `initdb` 只执行一次），由引擎启动时的 `pg_advisory_xact_lock` 幂等角色保障兜底。

## 4. 部署

```bash
# 先安装 CNPG operator（大 CRD 建议 --server-side 避免 last-applied 注解超 256KB）
kubectl apply --server-side --force-conflicts -f https://github.com/cloudnative-pg/cloudnative-pg/releases/download/v1.31.0/cnpg-1.31.0.yaml
kubectl -n cnpg-system rollout status deployment/cnpg-controller-manager --timeout=5m

kubectl apply -k deploy/cnpg/
```

部署内容：

- `memtrace-meta`：3 实例元数据/主连接集群（`memtrace_meta` 库，`Pooler` session 池模式）；
- `memtrace-shard-0..3`：4 组各 3 实例数据分片集群（`memtrace_s0..s3` 库）；
- 同步复制：每个 Cluster 配 `postgresql.synchronous = {method: any, number: 1, dataDurability: required, failoverQuorum: true}`（写入默认要求至少 1 个同步备库确认，目标已确认写 RPO=0；健康备不足时阻塞写以保护持久性，可按运维偏好改为 `preferred` 并自行承担风险权衡）；
- 每集群独立 `policy/v1` PodDisruptionBudget（`minAvailable: 2`，selector 匹配 CNPG 真实 Pod 标签 `cnpg.io/cluster`）；
- 网关 Deployment（`serve --no-worker`，3 副本 + HPA）、独立 worker Deployment（`worker`，2 副本）。网关/worker 默认连接 `memtrace-meta-rw/memtrace_meta`；多分片空间路由 DSN 在 ShardMap/路由配置中维护（参见 `docs/runbooks/shard-rebalance.md` 与设计 §13）。

## 5. 在线大空间部分 HNSW 索引说明（运维注意）

MemTrace 对超过 `small_space_exact_threshold`（默认 4096）的空间会在后台投递 `build_space_hnsw_partial` 任务（受 `max_partial_hnsw_indexes` 与 `partial_hnsw_build_enabled` 控制）以消除共享 HNSW 上的跨空间图稀释。PG 对分区父表本身不允许 `CREATE INDEX CONCURRENTLY`，因此 worker 采用**在线分区子索引并发构建**（`crates/memtrace-store/src/ops.rs`）：

1. 在独立连接上获取该索引级会话 advisory 锁（`pg_try_advisory_lock`，已并发在建则返回 `skipped: "in_progress"` 让任务成功结束）；
2. 通过短临界区全局 advisory 锁保护配额检查与 `CREATE INDEX IF NOT EXISTS ... ON ONLY public.embeddings_mp_default` 空壳创建（空壳 `indisvalid=false`，优化器不会选用，`ON ONLY` 不扫描任何数据行，仅短暂持有 `SHARE UPDATE EXCLUSIVE` 锁）；
3. 对 4 个物理分区子表逐个执行 **`CREATE INDEX CONCURRENTLY`（`m=32, ef_construction=128`, `WHERE space_id='<uuid>'::uuid`）** 后 `ALTER INDEX ... ATTACH PARTITION`；上次失败残留的未挂载无效子索引先 `DROP INDEX CONCURRENTLY IF EXISTS` 再重建；全部 4 个分区挂载后父索引 `indisvalid` 自动变为 `true`；
4. **配额上限熔断**：新建部分索引前统计父级部分 HNSW 索引（`relkind='I'`、`am=hnsw`、`indpred IS NOT NULL`）数量，达到 `max_partial_hnsw_indexes`（默认 **256**，TOML `max_partial_hnsw_indexes` 或环境变量 `MEMTRACE_MAX_PARTIAL_HNSW_INDEXES` 可配，0 表示禁止新建）时任务返回成功但 `checkpoint.result.skipped = "quota_exceeded"`（**不会死信重试风暴**），该空间检索回退共享 HNSW + `relaxed_order`；已存在索引的幂等确认不受配额限制；
5. **孤儿索引自动回收**：后台 worker 约每 60 秒调用 `cleanup_orphan_partial_hnsw_indexes()`，对父索引谓词中的 `space_id` 在 `public.spaces` 已不存在的孤儿索引执行在线回收（先删除父索引外壳以毫秒级目录操作解除全部已挂载子索引，再 `DROP INDEX CONCURRENTLY` 清理未挂载残留子索引；父索引删除设 `lock_timeout='5s'`，拿不到锁就本轮放弃下轮再试，不阻塞锁队列）；同名空间仍可后续重建，重入安全。

会话级 `statement_timeout='3600s'`、`maintenance_work_mem='256MB'` 仅作用于专用连接并在结束时关闭物理连接，不泄漏回连接池。超大空间首次上线仍建议在业务低峰期滚动触发。

## 6. 校验、已实测范围与回退

已在本机隔离 Kind v1.33.1 + CNPG v1.31.0 环境实测（原始报告 `benchmarks/cnpg-local.json`）：

- 本目录生产清单 **19/19 资源通过真实 CNPG admission webhook 的 `kubectl apply --dry-run=server`**（0 错误 0 警告）；
- 使用本目录同款 `Dockerfile.cnpg` 构建的 `memtrace/pg-cnpg:18` operand 镜像完成**单实例真实 bootstrap 到 `Cluster in healthy state`**，业务库扩展与 `pg_textsearch` 预加载正确，release `memtrace migrate` 与 `memtrace doctor` **17/17 全过**；
- **未执行**：生产 5 集群×3 副本拓扑在真实多 AZ 集群的 `apply` 与故障切换（RPO/RTO）演练。

```bash
kubectl apply --dry-run=server -k deploy/cnpg/   # 服务端 admission dry-run（需 CNPG webhook 就绪）
kubectl get clusters.postgresql.cnpg.io
kubectl delete -k deploy/cnpg/                   # 回退删除工作负载与 Cluster 定义（保留 PVC，需确认后手动清理卷）
```

更多切换与围栏运维步骤见 `docs/runbooks/failover-and-epoch-fencing.md` 与 `docs/runbooks/backup-restore.md`。
