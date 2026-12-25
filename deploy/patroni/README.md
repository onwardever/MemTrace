# Patroni + etcd + HAProxy 三节点同步高可用部署与故障演练

本目录提供基于 Patroni 4.1.6 + etcd v3.5.15（3 节点 DCS）+ HAProxy 2.9（读写/只读分离入口）+ PostgreSQL 18（源码编译 `pgvector 1.0.0`、`pg_textsearch 1.7.0`）的三节点同步复制方案，可单机 Docker 编排，也可拆分为多机部署（把 `etcd3.hosts`、`connect_address` 与 HAProxy 后端指向对应主机/DNS 即可）。

## 1. 文件说明

- `Dockerfile.patroni`：以本地 `memtrace/pg:18`（PG 18 + `pgvector` + `pg_textsearch`）为基础，安装隔离 venv `/opt/patroni-venv`（`patroni[etcd3,psycopg3]==4.1.6`），烘焙 `post_bootstrap.sh`（权限 `0755`，避免 Windows 挂载丢执行位），默认以 `postgres` 用户运行 `patroni /etc/patroni/patroni.yml`。
- `patroni.yml`：DCS `scope: memtrace-pg18`、`ttl: 20`、`loop_wait: 5`、`retry_timeout: 5`、`synchronous_mode: true`、`synchronous_commit: on`、`use_pg_rewind: true`、`use_slots: true`；预加载 `pg_textsearch,pg_stat_statements`。
- `post_bootstrap.sh`：初始化完成后通过本地 Unix socket `/tmp`（`local all all trust`）在 `postgres` 库创建 `memtrace` 数据库，并在 `memtrace` 库内安装 `vector`、`pgcrypto`、`btree_gist`、`pg_textsearch` 扩展与 `memtrace_app NOBYPASSRLS`、`memtrace_migrator BYPASSRLS` 角色。使用 socket trust 使初始化阶段不依赖 TCP 密码注入；Patroni 自身健康检查连接使用环境变量注入的密码。
- `haproxy.cfg`：端口 `5000`（`memtrace_rw`）按 Patroni REST `/primary` 健康检查路由主库；端口 `5001`（`memtrace_ro`）按 `/replica` 路由流复制备库；内置 Docker DNS `127.0.0.11` resolver 与 `default-server ... init-addr last,libc,none`，配合 `shutdown-sessions`（HAProxy 不支持 `on-marked-down failover`）。

## 2. 环境变量约定（Patroni 4.1 原生名，已按源码核对）

Patroni 4.1 的用户名/密码环境变量由 `_get_auth` 扁平映射生成，**正确名称不带 `_AUTHENTICATION_` 段**：

- REST API 认证：`PATRONI_RESTAPI_USERNAME`、`PATRONI_RESTAPI_PASSWORD`
- 超级用户：`PATRONI_SUPERUSER_PASSWORD`
- 复制用户：`PATRONI_REPLICATION_PASSWORD`

同时生效的原生连接环境变量：`PATRONI_NAME`、`PATRONI_RESTAPI_CONNECT_ADDRESS`、`PATRONI_POSTGRESQL_CONNECT_ADDRESS`。

注意：
1. 不要在 YAML 中写 `${PATRONI_NAME}` 占位符——Patroni 的环境变量键映射会把 `${PATRONI_NAME}` 段名改写为小写导致无法替换；本目录 `patroni.yml` 刻意不包含 `${...}` 占位符，也不写死 `name`/`connect_address`/`authentication` 密码键，全部由上述原生 env 注入（Patroni 读取密码后会从进程 `os.environ` 中 `pop` 移除）。
2. Compose 文件读取的宿主侧变量为 `PATRONI_REST_PASSWORD`、`POSTGRES_SUPERUSER_PASSWORD`、`POSTGRES_REPLICATION_PASSWORD`（`docker compose config` 已静态校验）。

## 3. 构建与启动

前置：先生成源码扩展包并构建基础 PG 镜像 `memtrace/pg:18`：

```bash
bash scripts/fetch-vendor.sh
docker build -f deploy/docker/Dockerfile.postgres \
  --build-arg PG_BASE=public.ecr.aws/docker/library/postgres:18 --build-arg PG_MAJOR=18 \
  -t memtrace/pg:18 .

# 构建 Patroni 镜像（默认 PG_BASE=memtrace/pg:18、PATRONI_VERSION=4.1.6）
docker build -f deploy/patroni/Dockerfile.patroni -t memtrace/patroni:18 .
```

启动与停止（在仓库根目录执行）：

```bash
export PATRONI_REST_PASSWORD='PatroniRestPw_7f8e9d6c5b'
export POSTGRES_SUPERUSER_PASSWORD='PatroniSuperPw_1a2b3c4d5e6f'
export POSTGRES_REPLICATION_PASSWORD='PatroniReplPw_9z8y7x6w5v'

docker compose -f deploy/patroni/docker-compose.patroni.yml up -d --build

# 读写入口（主库）：127.0.0.1:15432；只读入口（备库）：127.0.0.1:15433
# 可用 PATRONI_HAPROXY_RW_PORT / PATRONI_HAPROXY_RO_PORT 覆盖宿主端口

docker compose -f deploy/patroni/docker-compose.patroni.yml down -v
```

**冷启动时间说明**：首次启动主库执行 initdb，两个备库各自做 `pg_basebackup` 全量克隆并追平 WAL。在本地单 Docker 宿主机实测，从 `up -d` 到“1 leader + 2 streaming 副本 + HAProxy RW/RO 全部就绪”耗时 **124.217s**（宿主机并发编译期间 CPU 争用偏高）；`scripts/patroni_ha_test.py` 内置最长 240s 的冷启动等待循环，会等 3 节点流复制与 HAProxy 健康检查全部就绪后再开始探针与杀主，因此脚本会在栈 `up` 后立即可直接调用。

## 4. 杀主切换实测（本机 Docker 实测通过）

测试脚本：`scripts/patroni_ha_test.py`（依赖 `psycopg2`，使用 `psycopg2-binary` 或系统包均可）。

```bash
python -m pip install psycopg2-binary
python scripts/patroni_ha_test.py              # 测试完成后保留栈，便于查看
python scripts/patroni_ha_test.py --cleanup    # 测试结束后自动 down -v 清理容器与卷
```

最近一次本机端到端运行结果（原始报告 [`benchmarks/patroni-ha-local.json`](../../benchmarks/patroni-ha-local.json)）：**`overall_ok = true`**。

| 指标 | 实测值 |
|---|---|
| 冷启动至 1 主 2 流复制 + HAProxy RW/RO 就绪 | 124.217 s |
| 故障前拓扑 | leader `patroni-1`；`sync_standby` `patroni-3`；`replica` `patroni-2`（`synchronous_standby_names = '"patroni-3"'`） |
| 故障注入 | 对主容器 `memtrace-patroni-1` 执行 `docker stop -t 0` 硬停 |
| 新主选举 | `patroni-3`（原同步备晋升为新 leader，新同步备切到 `patroni-2`） |
| 经 HAProxy 恢复可提交写 RTO | **22.479 s**（切换窗口内 24 次失败写尝试） |
| 已确认提交丢失（RPO） | **0 行**（40 条故障前同步提交全部保留；切换后 61 行预期数据全部存在） |
| 切换后只读副本同步 | 通过（RO 复核包含全部切换后写入行） |
| 扩展与预加载库 | 完好（`vector`、`pg_textsearch`、`pgcrypto`、`btree_gist` 均在，`pg_textsearch,pg_stat_statements` 预加载正常） |
| 旧主重加入耗时 | **4.833 s**（`docker start` 后 `pg_rewind` 对齐时间线，3 节点全部恢复 streaming/leader 健康态） |

**边界声明**：以上测量在**单台 Docker 宿主机**的 3 个 Patroni 容器、3 个 etcd 容器与 1 个 HAProxy 容器上完成，RPO 口径为“已返回提交成功的同步写事务丢失数”，RTO 口径为“杀主到经 HAProxy 恢复可确认写入”的墙钟时间。这不等同于跨物理 3 可用区断电/断网、跨机架网络隔离或 etcd DCS 网络分区场景；多 AZ 物理隔离演练仍需在目标云/机房环境执行。
