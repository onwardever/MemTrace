# Runbook: 备份、PITR 与空间级 `.mtrace` 恢复

## 适用拓扑
- 单机 Compose / systemd：`postgres` 数据卷（Compose 中 `memtrace-pgdata`）+ `/var/lib/memtrace/data`（blobs 与签名/信任配置）。
- CNPG：通过 CNPG `ScheduledBackup` 或 `barman-cloud` 连续 WAL 归档 + 对象存储快照（镜像 `Dockerfile.cnpg` 已内置 `barman-cloud` 全套工具与 `boto3`）。
- Patroni：基于 `pg_basebackup` + `barman-cloud`（或 WAL-G / pgBackRest）连续归档到 S3/MinIO。

## 两级恢复粒度
1. **集群级 PITR（整集群灾难恢复）**
   - RPO：连续 WAL 归档 + `archive_timeout` 下秒级~分钟级（已提交事务的 RPO 取决于故障时最后一个尚未上传的 WAL 段；本机 MinIO 实测归档追平 <2.3s）；RTO 取决于数据卷大小、WAL 回放时长与恢复后校验，**本机实测 PITR RTO 8.295s**（小数据集基准，不可外推为大卷 SLA）。
   - 步骤：隔离故障集群写流量 → 在干净实例/新卷用 `barman-cloud-restore` 下载基础备份 → 配置 `restore_command`（`barman-cloud-wal-restore`）与 `recovery_target_time`（`recovery_target_action = 'promote'`）回放 → **务必在恢复实例显式设置 `archive_mode = 'off'` 并移除 `standby.signal`、保留 `recovery.signal`**，防止恢复实例往源归档目录写回 → 启动 PG 并确认 `pg_is_in_recovery() = false` → 运行 `memtrace doctor --database-url ...` 确认扩展、RLS、HNSW、BM25 与 HMAC 票据校验全部 OK → 校验 `space_seq` 连续性 → 网关逐步放量。
2. **空间/智能体级恢复（单空间误删、跨集群迁移）**
   - 使用 `.mtrace` 签名包：`memtrace transfer export --space-id <UUID> --out backup.mtrace --signing-key-file keys/ed25519-private.pem`。
   - 跨集群/异构恢复时导入默认创建新空间（`conflict_policy: into_new_space`），不覆盖现存空间。
   - 导入后程序技能绝不直接落 `active`：`active` 等中间态技能落 `candidate` 待 `memtrace_conflict` `approve` 显式晋升；源 `quarantined`/`rejected`/`deprecated` 保留原状态；派生来源含已擦除/缺失 Episode 的技能落 `quarantined` 不可直接晋升。
   - 恢复后验证：`memtrace doctor`、抽检 `memtrace_recall`、核对导出 `manifest.files` 哈希与签名 `key_id` 信任钉扎。

## 密钥与加密
- `memtrace_private.key_store` 的 HMAC 密钥必须随备份一致保护（丢失后旧 HMAC 票据全部失效属预期，新票据重新签发）。集群级 PITR 物理恢复会原样带回 `key_store` 中的密钥，因此恢复后 HMAC 签发/验签与 RLS 实时探针可直接全过（已实测验证）。
- `.mtrace` 敏感包使用 `age` 口令/收件人加密；签名私钥与 age 口令独立保管，不进 Git。

## S3 / MinIO + `barman-cloud` PITR 可复现演练（本机实测通过）

一键脚本：`scripts/pitr_s3_test.py`（宿主机 Python 3 + Docker CLI 即可运行，脚本内部调用列表参数子进程，不依赖 `psql` 或本地 `psycopg2`；默认结束时清理全部测试容器与网络，`--keep` 可保留现场排查）。

```bash
# 前置镜像（本地构建一次即可）：
#   memtrace/pg-cnpg:18（Dockerfile.cnpg，PG 18 + vector/pg_textsearch + barman-cloud）
#   ghcr.io/rustfs/rustfs:1.1.0（默认 S3 后端：MinIO CE 公共镜像已改为需登录拉取，脚本默认改用公开 GHCR 的 RustFS S3 兼容存储；
#   如自有 MinIO 仓库账号，可传 --s3-image <你的镜像> 覆盖）
#   一份新构建的 target/release/memtrace（放在命名卷 release/memtrace 下，或用默认 memtrace/server:0.1.0 镜像内二进制）
python scripts/pitr_s3_test.py
# 报告输出到 benchmarks/pitr-s3-local.json；自定义参数见 --help
```

脚本实际执行的等价核心命令序列（全部来自已跑通路径）：

```bash
# 1) 源库配置（initdb --data-checksums 后追加到 postgresql.conf）
# shared_preload_libraries = 'pg_textsearch,pg_stat_statements'
# wal_level = 'replica', track_commit_timestamp = 'on'
# archive_mode = 'on', archive_timeout = '5s'
# archive_command = '/usr/local/bin/barman-cloud-wal-archive --cloud-provider aws-s3 --endpoint-url http://minio:9000 --addressing-style path s3://mt-pitr-bucket memtrace_src %p'

# 2) MemTrace 迁移与源库自检（客户端环境执行，glibc 需匹配二进制）
DATABASE_URL='postgres://postgres@<src>:5432/memtrace' memtrace migrate
DATABASE_URL='postgres://postgres@<src>:5432/memtrace' memtrace doctor

# 3) 基础备份 + WAL 归档列表
/usr/local/bin/barman-cloud-backup --cloud-provider aws-s3 --endpoint-url http://minio:9000 \
  --addressing-style path --aws-region us-east-1 -h /tmp -p 5432 -U postgres -d postgres \
  --immediate-checkpoint -z s3://mt-pitr-bucket memtrace_src
/usr/local/bin/barman-cloud-backup-list --cloud-provider aws-s3 --endpoint-url http://minio:9000 \
  --addressing-style path --format json s3://mt-pitr-bucket memtrace_src   # JSON 键为 backups_list

# 4) 独立恢复目录还原与在线 WAL 回放（%f/%p 由 PG restore_command 传入）
/usr/local/bin/barman-cloud-restore --cloud-provider aws-s3 --endpoint-url http://minio:9000 \
  --addressing-style path --aws-region us-east-1 s3://mt-pitr-bucket memtrace_src <backup_id> /tmp/restored_pg
# 追加覆盖到 postgresql.auto.conf（postgresql.auto.conf 最后读取，覆盖 barman 默认值与 postgresql.conf）：
# archive_mode = 'off'
# restore_command = '/usr/local/bin/barman-cloud-wal-restore --cloud-provider aws-s3 --endpoint-url http://minio:9000 --addressing-style path --spool-dir /tmp/wal_spool s3://mt-pitr-bucket memtrace_src %f %p'
# recovery_target_time = '<目标 UTC 时间，如 2026-12-25 07:00:00.333905+00:00>'
# recovery_target_action = 'promote'
# 然后 rm -f standby.signal && touch recovery.signal && pg_ctl start
```

最近一次本机端到端实测结果（原始报告 [`benchmarks/pitr-s3-local.json`](../../benchmarks/pitr-s3-local.json)，**`overall_ok = true`**）：

| 指标 | 实测值 |
|---|---|
| PostgreSQL 版本 / 预加载库 | `18.6 (Debian 18.6-1.pgdg11+2)` / `pg_textsearch,pg_stat_statements` |
| 扩展版本（源与恢复一致） | `vector 1.0.0`、`pg_textsearch 1.7.0`、`pgcrypto 1.4`、`btree_gist 1.8` |
| 源库恢复前 `memtrace doctor` | **17/17 全过**（`ok=true`） |
| 基础备份上传耗时（`barman-cloud-backup`） | **6.827 s**（`backup_id = 20261225T065951`） |
| 目标点之前 WAL 归档追平耗时（`failed_count=0`） | 2.294 s |
| 目标时间戳（`recovery_target_time`） | `2026-12-25 07:00:00.333905+00:00` |
| 基础备份下载耗时（`barman-cloud-restore`） | 0.53 s |
| `pg_ctl` 启动至回放完成并晋升可查询 | 7.514 s |
| **集群 PITR 总 RTO**（从恢复下载开始到晋升可读写探针成功） | **8.295 s** |
| 恢复后行计数核对 | T1=2、T2=2、**T3（目标时间之后插入）= 0**；源库 T3 仍为 2（证明 T3 确实存在过、PITR 按目标时间精确排除了它） |
| 恢复实例状态与安全设置 | `pg_is_in_recovery = false`（已晋升新时间线）、`archive_mode = off`（绝不写回源归档）、`data_checksums = on` |
| **恢复后 `memtrace doctor`** | **17/17 全过（EXIT 0，`ok=true`，耗时 0.166s）**——覆盖 RLS 强制策略覆盖检查、RLS 实时行隔离探针、HMAC 票据签发/篡改拒绝/过期拒绝/伪造拒绝、HNSW 索引 `indisvalid & indisready`、BM25 索引、`key_store` 不可读等 |
| MinIO S3 对象统计 | 共 7 个对象（WAL 5 个、基础备份 2 个），总字节 71,660,702 |

**排错注意（均在本演练中真实遇到并解决）**：
- `initdb --auth-host=trust` 只在 `pg_hba.conf` 生成回环地址（`127.0.0.1/32`、`::1/128`）trust 规则；跨容器桥接网络连接需另加 `host all all 0.0.0.0/0 trust`（仅限隔离演练网段，生产用 `scram-sha-256`）。
- `barman-cloud-backup-list --format json` 的列表键名是 `backups_list`；barman 元数据 JSON 内的 `server_name` 字段恒为字面量 `"cloud"`，但 S3 对象前缀实际使用命令行传入的位置参数 `server_name`（`base`/`wals` 子目录都由该参数拼接），因此备份、WAL 归档、列表、恢复与 WAL 恢复必须使用同一个位置参数与 `s3://` 基础 URL。
- boto3 直连 MinIO 时应显式指定 `Config(s3={'addressing_style': 'path'})`，避免默认 virtual-hosted 寻址去解析 `bucket.minio` 造成 DNS 重试延迟。
- 自建演练探针表不要建在 `public` schema（除非同步配齐 RLS 与策略），否则会触发 `memtrace doctor` 的 public 表 RLS 强制覆盖检查如实报红。

**边界声明**：本演练在单台 Docker 宿主机上完成（本地 MinIO 容器 + 隔离桥接网络），数据集为小型测试库（S3 总对象约 68.3 MiB）。它验证了工具链、WAL 连续归档、目标时间点恢复精度、晋升隔离与 MemTrace 17 项自检在恢复库上的完整可用性，但**不代表**异地/多云对象存储持久性 SLA、跨地域容灾网络分区 RPO、或 TB 级大卷的恢复 RTO。

## 定期演练
- 每月至少一次干净环境 PITR 演练（可直接运行 `python scripts/pitr_s3_test.py` 或在 `.github/workflows/ha-pitr.yml` 手动触发）与 `.mtrace` 导出→新库导入演练，记录实测 RTO/RPO 并归档到变更单。
