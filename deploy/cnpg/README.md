# MemTrace CloudNativePG (CNPG) 部署说明

本目录清单面向 CloudNativePG v1.28+（已在隔离 Kind v1.33.1 + CNPG v1.31.0 operator 上用真实 admission webhook 做 `kubectl apply --dry-run=server` **20/20** 全过验证；并在同隔离 Kind 的 3 节点模拟 zone 上完成 `memtrace-meta` 3 实例 CNPG 跨 zone 故障切换实测 RPO=0/0 重复，原始报告 `benchmarks/cnpg-kind-az-failover.json`。物理多 AZ 云断电/断网演练仍需在目标云集群执行）。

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

## 3. 创建 Secrets（最小权限，不随默认 kustomization 提交真实口令）

`Cluster` 启用 `enableSuperuserAccess: true` 与 `superuserSecret: memtrace-superuser` 仅供 **bootstrap Job 的一次性迁移与角色密码设置**（以及 CNPG 自身管理）使用；**网关和 worker Deployment 只挂载非超级用户 Secret `memtrace-service-db`**，不挂载超级用户凭据。

口令建议使用 hex 字母数字串（`openssl rand -hex 24`），可直接安全拼入 `postgresql://` URL：

```bash
kubectl create namespace memtrace 2>/dev/null || true
# 未设置 metadata.namespace，默认应用到当前 kubeconfig namespace；生产建议先 kubectl config set-context --current --namespace=memtrace
kubectl create secret generic memtrace-superuser   --type=kubernetes.io/basic-auth   --from-literal=username=postgres   --from-literal=password="$(openssl rand -hex 24)"
kubectl create secret generic memtrace-owner-secret   --type=kubernetes.io/basic-auth   --from-literal=username=memtrace_owner   --from-literal=password="$(openssl rand -hex 24)"
# 网关/worker 运行时唯一数据库账号（非超级用户，BYPASSRLS 供 admin_pool 控制面使用；app_pool SET ROLE memtrace_app 强制 RLS）
kubectl create secret generic memtrace-service-db   --type=kubernetes.io/basic-auth   --from-literal=username=memtrace_service   --from-literal=password="$(openssl rand -hex 24)"
kubectl create secret generic memtrace-api   --from-literal=bearer-token="$(openssl rand -hex 32)"
# 或参考 secrets.example.yaml 修改后 kubectl apply -f

# 可选：签名私钥与互信公钥（离线迁移默认拒绝未签名、未 pin 的包；没有该 Secret 也能正常读写，只是导出未签名）
# kubectl create secret generic memtrace-signing-key #   --from-file=ed25519-private.pem=./signing.pem #   --from-file=trusted_public_keys.pem=./trusted_public_keys.pem
# 可选：使用外部 S3 兼容对象存储存放迁移暂存包/导出包/blob（不创建该 Secret 时默认使用 meta 库 transfer_blobs 共享表，跨 pod 已可用）
# kubectl create secret generic memtrace-s3 #   --from-literal=endpoint='https://s3.example.com' #   --from-literal=bucket='memtrace-prod' #   --from-literal=access_key='...' #   --from-literal=secret_key='...'
```

### 两条经真实 CNPG bootstrap 验证的坑（已在清单与校验脚本中防回归）

1. **`postInitSQL` 在 `postgres` 维护库执行，`postInitApplicationSQL` 才在业务库执行**：`CREATE EXTENSION`（vector/pg_textsearch 等）必须放在 `postInitApplicationSQL`，否则业务库里没有扩展；全局角色 `memtrace_app` 放在 `postInitSQL`。
2. **禁止在 initdb SQL 中使用 `$$` 美元引号**：Kubernetes 展开容器 `args` 时会把 `$$` 折叠成单个 `$`（实测 `DO $$` 变成 `DO $` 触发 SQL `42601` 语法错误）。同理 `bootstrap-job.yaml` 中需要 shell 变量的地方使用 `$$VAR`（K8s 折叠成 `$VAR` 后交给 shell）。**`psql -c` 不做 `:'var'` 变量插值**（真实执行 `-c "ALTER ROLE ... PASSWORD :'svc_pw'"` 会报 `ERROR: syntax error at or near ":"`）：必须使用 stdin heredoc（`psql ... -v svc_pw=... <<'ROLESQL' ... ROLESQL`，heredoc 结束标记在 YAML block 去掉公共缩进后须顶格），门禁脚本已强制断言这两项。另注意 **Pooler 名称不能与 Cluster 自带 `-rw`/`-ro` Service 同名**，因此分片 Pooler 命名为 `memtrace-shard-N-pooler-rw/ro`。
3. **CNPG `initdb` 默认收回业务库 `PUBLIC` 的 `CONNECT` 权限**：非属主 `memtrace_service` 即使已授表权限，直连也会报启动阶段 `FATAL: permission denied for database ... User does not have CONNECT privilege`。迁移 **`0006_non_superuser_connect_grants.sql`** 自动对每个被迁移库执行 `GRANT CONNECT ON DATABASE <db> TO memtrace_service`，`bootstrap-job.yaml` 种子循环也显式补授 `CONNECT`。非超级用户 `memtrace_service` 在已迁移库上连接 `Store::connect` 只做纯 `SELECT` 版本检查（零 DDL 权限需求），`run_doctor` **17/17** 已在 CNPG 非超级用户身份实测通过。
4. **只保留显式 `minAvailable` 的 7 个 PDB**：5 个 `Cluster` 显式设置 `enablePDB: false`（CNPG v1.31 CRD 字段名为大写 `PDB`），避免 CNPG 默认自建 `minAvailable:1`/`primary` PDB 与自定义 PDB 重叠产生 `MultiplePodDisruptionBudgets` 歧义（已在集群实测开启时只有 `memtrace-meta-pdb` 一个 PG 业务 PDB 生效，控制器自动清理其默认 PDB）。

## 4. 部署与引导初始化

```bash
# 先安装 CNPG operator（大 CRD 建议 --server-side 避免 last-applied 注解超 256KB）
kubectl apply --server-side --force-conflicts -f https://github.com/cloudnative-pg/cloudnative-pg/releases/download/v1.31.0/cnpg-1.31.0.yaml
kubectl -n cnpg-system rollout status deployment/cnpg-controller-manager --timeout=5m

kubectl apply -k deploy/cnpg/
# 等待一次性引导 Job 完成（自动重试等待 5 个 PG 集群起库并跑完迁移/种子）
kubectl wait --for=condition=complete job/memtrace-bootstrap --timeout=15m
kubectl logs job/memtrace-bootstrap
# 重新执行引导（例如密码轮换后）：
# kubectl delete job memtrace-bootstrap --ignore-not-found && kubectl apply -k deploy/cnpg/
```

部署内容：

- `memtrace-meta`：3 实例元数据/控制面集群（`memtrace_meta` 库，`Pooler` session 池模式），`spec.affinity` 开启跨 `zone` 反亲和，PDB `minAvailable: 2`；
- `memtrace-shard-0..3`：4 组各 3 实例数据分片集群（`memtrace_s0..s3` 库），各自跨 `zone` 反亲和与独立 PDB；
- 同步复制：每个 Cluster 配 `postgresql.synchronous = {method: any, number: 1, dataDurability: required, failoverQuorum: true}`（至少 1 同步备确认、目标已确认写 RPO=0；同步备不足时阻塞写保护持久性，可按运维偏好改为 `preferred` 自行权衡风险）；
- **网关 Deployment**（`serve --no-worker`，3 副本 + HPA）：
  - 非超级用户 `memtrace-service-db` Secret 连接 `memtrace-meta-rw`（`admin_pool` 以 `memtrace_service` 连接，`app_pool` 每连接 `SET ROLE memtrace_app` + HMAC 票据 RLS，运行期零 DDL 权限）；
  - `topologySpreadConstraints` 对 `topology.kubernetes.io/zone` 使用 **`whenUnsatisfiable: DoNotSchedule`**（压力下调度不挤进同一 AZ），外加 `hostname` 软分散，独立 PDB `memtrace-gateway-pdb`（`minAvailable: 2`）；
  - `readOnlyRootFilesystem: true` + `/tmp` 和 `/var/lib/memtrace` 本地缓存 `emptyDir`（共享迁移状态在 PG `transfer_blobs` 或可选 S3，**不依赖 pod 本地盘跨副本共享**）；
  - 网关与 worker 均带 `wait-for-migrations` initContainer（非超级用户循环探活 `memtrace doctor`，直到 `memtrace-bootstrap` 完成迁移、授予 `memtrace_service` 密码与 `CONNECT` 后才启动主容器，避免全新 `kubectl apply -k` 时应用 Pod 抢跑迁移产生 CrashLoopBackOff）；
- **worker Deployment**（`worker`，2 副本）：非超级用户连接、zone `DoNotSchedule` + hostname `podAntiAffinity`、PDB `minAvailable: 1`；**worker 循环遍历 `shard_groups`/`shard_map` 指向的所有活跃分片库逐个消费各自库内的 `jobs` 表**（`SKIP LOCKED` + 租约心跳 + 条件回写），不会只消费 meta 库任务。

### 分片路由种子与跨分片空间放置/搬迁（数据面已接入 Engine）

`memtrace-bootstrap` Job 在 meta 库幂等写入 `shard_groups`（group_id 1 = 本地 `memtrace_meta`，2..5 = 四个分片 `memtrace_s0..s3`，含 `database_name` 明确库名）和 `shard_map`（默认租户 `00000000-0000-0000-0000-000000000001` 的 `placement_shard_group=0` 映射到本地组 1，`1..4` 分别映射到分片组 2..5）：

- 默认 `create_space`（`placement_shard_group=0`）落在本地 meta 库，行为与单节点完全一致；
- 新空间指定 `policy_config.placement_shard_group` 为 `1..4` 时直接建在对应远端分片库（自动迁移 schema、物化空间骨架、同步 HMAC 票据密钥）；
- 正常 `memtrace_*` 业务读写事务通过 `Store::run_space_tx(space_id, ...)` 按空间路由到所属分片库执行；ACL 授权与 Mount 句柄控制面留在 meta 库。
- 跨分片在线搬迁使用内置执行器（写排空 `migrating` 围栏 → 最小可空 FK 延迟拓扑拷贝（不动不可变行、不 DELETE append-only 表）→ 源/目标 PK 存在性 100% 校验 → `shard_map`/`write_epoch` 切流 → 源分片 `read_only` 围栏 + 客户端/SDK 自愈重试）：

  ```bash
  # REST（需要 memory:policy 权限）：
  curl -X POST https://<gateway>/v1/spaces/<space_id>/rebalance     -H "Authorization: Bearer $POLICY_TOKEN" -H "Content-Type: application/json"     -d '{"target_shard_group_id": 2}'
  # 或 CLI（在集群内运维 Pod / 本地带数据库网络访问执行）：
  memtrace space rebalance --space-id <space_id> --target-shard-group 2 --database-url "$ADMIN_URL"
  ```

- 多实例/多副本 `.mtrace` 迁移暂存包、导出包与 blob 默认共享存放在 meta PG 的 `transfer_blobs` 表（本地磁盘仅作缓存，plan 完成后即释放内存缓存），因此 `import_plan` 落在 pod A、`import` 落在 pod B、下载 `/v1/exports/...` 落在非导出 pod 均正常；配置 `memtrace-s3` Secret 时切换为 S3 兼容对象存储。

### 验证状态与边界

- 静态验证：`python scripts/validate-deployments.py` 覆盖上述拓扑/PDB/非超级用户 Secret/只读根文件系统/`enablePDB: false`/引导脚本语法断言。
- **真实 CNPG v1.31.0 server-side dry-run（已实测）**：在隔离 Kind v1.33.1 安装 CNPG v1.31.0 operator（webhook 就绪）后执行 `kubectl apply --dry-run=server -k deploy/cnpg/`，**20 个资源全部通过，RC=0**（5 Cluster、3 Pooler、7 PDB、2 Deployment、1 Service、1 HPA、1 Job）。该实测曾抓到并修复 `volumes[].secret.name`（应为 `secretName`）schema 错误。
- **真实 CNPG 3 实例跨 zone 故障切换实测（已实测，单 Docker 宿主机模拟 zone）**：3 Kind 节点分别打 `topology.kubernetes.io/zone=az-a/az-b/az-c` 标签，`memtrace-meta` 3 实例按硬反亲和落在 3 个不同 zone（主在 `az-b`，备在 `az-c`/`az-a`，同步复制为 `quorum:streaming`），应用以非超级用户 `memtrace_service` + `readOnlyRootFilesystem` 运行 2 副本。原始报告 [`benchmarks/cnpg-kind-az-failover.json`](../../benchmarks/cnpg-kind-az-failover.json)：
  - Round 1 `kubectl delete pod <primary>`：主库跨 zone `az-b → az-c`，新主 Ready **19.388 s**，恢复 3 实例 Ready **42.738 s**；并发 SDK 确认写 **884** 笔，客户端相邻确认写最大间隔 **21.231 s**，**已确认写 RPO 丢失 = 0、重复 marker = 0、SDK 内部重试耗尽事件 = 0**。
  - Round 2 主库 `kill -9` 硬崩溃：主库跨 zone `az-c → az-b`，新主 Ready **43.311 s**，恢复 3 实例 Ready **51.706 s**；确认写 **998** 笔，客户端最大写间隔 **38.934 s**，**RPO = 0、重复 = 0、SDK 内部重试耗尽 = 0**。两轮恢复后均为 2 路 `quorum:streaming` 同步流复制；非超级用户 `doctor` **17/17**；Python/TypeScript SDK E2E 均通过。过程中把 PostgreSQL 瞬时错误 SQLSTATE（`08000/08001/08003/08006/08007/08P01/57P01/57P02/57P03/53300`）归类为 `retryable=true` 并返回 HTTP 503 + `Retry-After: 1`（此前 Round 1 有 2 笔因 `MTX-DATABASE` 400 不可重试靠外部幂等重放补回且同样 0 丢失/0 重复）。
- 复跑演练（自动建/删独立临时 Kind 集群、独立 kubeconfig，不触碰现有集群与 `~/.kube/config`）：
  ```bash
  python scripts/cnpg_kind_failover_test.py --kind-bin <kind路径> --kubectl-bin kubectl \
    --node-image memtrace-kindest-node:v1.33.1 --server-image memtrace/server:0.1.0 --cnpg-manifest <cnpg-1.31.0.yaml路径>
  ```
- **生产物理 3 AZ 边界**：上述 zone 是单 Docker 宿主机上的节点标签模拟，**不等于物理跨机房断电/断网/云 AZ 失效与 5 集群×3 副本全拓扑生产 apply 验收**；物理多 AZ 下的 SLA 仍需在目标云/机房集群实测。

## 5. 在线大空间部分 HNSW 索引说明（运维注意）

MemTrace 对超过 `small_space_exact_threshold`（默认 4096）的空间会在后台投递 `build_space_hnsw_partial` 任务（受 `max_partial_hnsw_indexes` 与 `partial_hnsw_build_enabled` 控制）以消除共享 HNSW 上的跨空间图稀释。PG 对分区父表本身不允许 `CREATE INDEX CONCURRENTLY`，因此 worker 采用**在线分区子索引并发构建**（`crates/memtrace-store/src/ops.rs`）：

1. 在独立连接上获取该索引级会话 advisory 锁（`pg_try_advisory_lock`，已并发在建则返回 `skipped: "in_progress"` 让任务成功结束）；
2. 通过短临界区全局 advisory 锁保护配额检查与 `CREATE INDEX IF NOT EXISTS ... ON ONLY public.embeddings_mp_default` 空壳创建（空壳 `indisvalid=false`，优化器不会选用，`ON ONLY` 不扫描任何数据行，仅短暂持有 `SHARE UPDATE EXCLUSIVE` 锁）；
3. 对 4 个物理分区子表逐个执行 **`CREATE INDEX CONCURRENTLY`（`m=32, ef_construction=128`, `WHERE space_id='<uuid>'::uuid`）** 后 `ALTER INDEX ... ATTACH PARTITION`；上次失败残留的未挂载无效子索引先 `DROP INDEX CONCURRENTLY IF EXISTS` 再重建；全部 4 个分区挂载后父索引 `indisvalid` 自动变为 `true`；
4. **配额上限熔断**：新建部分索引前统计父级部分 HNSW 索引（`relkind='I'`、`am=hnsw`、`indpred IS NOT NULL`）数量，达到 `max_partial_hnsw_indexes`（默认 **256**，TOML `max_partial_hnsw_indexes` 或环境变量 `MEMTRACE_MAX_PARTIAL_HNSW_INDEXES` 可配，0 表示禁止新建）时任务返回成功但 `checkpoint.result.skipped = "quota_exceeded"`（**不会死信重试风暴**），该空间检索回退共享 HNSW + `relaxed_order`；已存在索引的幂等确认不受配额限制；
5. **孤儿索引自动回收**：后台 worker 约每 60 秒调用 `cleanup_orphan_partial_hnsw_indexes()`，对父索引谓词中的 `space_id` 在 `public.spaces` 已不存在的孤儿索引执行在线回收（先删除父索引外壳以毫秒级目录操作解除全部已挂载子索引，再 `DROP INDEX CONCURRENTLY` 清理未挂载残留子索引；父索引删除设 `lock_timeout='5s'`，拿不到锁就本轮放弃下轮再试，不阻塞锁队列）；同名空间仍可后续重建，重入安全。

会话级 `statement_timeout='3600s'`、`maintenance_work_mem='256MB'` 仅作用于专用连接并在结束时关闭物理连接，不泄漏回连接池。超大空间首次上线仍建议在业务低峰期滚动触发。

## 6. 校验、已实测范围与回退

已在本机隔离 Kind v1.33.1 + CNPG v1.31.0 环境实测：

- **当前**本目录生产清单 **20/20 资源通过真实 CNPG admission webhook 的 `kubectl apply --dry-run=server`**（报告 `benchmarks/cnpg-kind-az-failover.json`；历史首轮 `benchmarks/cnpg-local.json` 时为 19 个资源，后续增补 bootstrap Job、worker PDB 与 Pooler 去同名冲突后为当前 20 个）；
- 使用本目录同款 `Dockerfile.cnpg` 构建的 `memtrace/pg-cnpg:18` operand 镜像完成真实 bootstrap 到 `Cluster Ready=True`，业务库扩展与 `pg_textsearch` 预加载正确；`memtrace-meta` 3 实例在 3 个模拟 zone 完成 `delete pod` 与 `kill -9` 两轮跨 zone 故障切换（见 §4 实测数字），非超级用户 `memtrace_service` `doctor` **17/17** 全过；
- **未执行**：生产 5 集群×3 副本全拓扑在物理多 AZ 云集群的 `apply`、跨机房断电/断网分区与 24h soak 演练。

```bash
kubectl apply --dry-run=server -k deploy/cnpg/   # 服务端 admission dry-run（需 CNPG webhook 就绪）
kubectl get clusters.postgresql.cnpg.io
kubectl delete -k deploy/cnpg/                   # 回退删除工作负载与 Cluster 定义（保留 PVC，需确认后手动清理卷）
```

更多切换与围栏运维步骤见 `docs/runbooks/failover-and-epoch-fencing.md` 与 `docs/runbooks/backup-restore.md`。
