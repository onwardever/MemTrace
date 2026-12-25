# Runbook: 备份、PITR 与空间级 `.mtrace` 恢复

## 适用拓扑
- 单机 Compose / systemd：`postgres` 数据卷（Compose 中 `memtrace-pgdata`）+ `/var/lib/memtrace/data`（blobs 与签名/信任配置）。
- CNPG：通过 CNPG `ScheduledBackup` 或 `barman-cloud` 连续 WAL 归档 + 对象存储快照。
- Patroni：基于 `pg_basebackup` + WAL-G/pgBackRest 连续归档。

## 两级恢复粒度
1. **集群级 PITR（整集群灾难恢复）**
   - RPO：连续 WAL 归档下秒级~分钟级；RTO：取决于卷大小与 WAL 回放时长（演练实测并记录）。
   - 步骤：隔离故障集群写流量 → 在干净实例/新卷执行 base backup 恢复 → `restore_command` 回放到目标时间点（`recovery_target_time`）→ 启动 PG → 运行 `memtrace doctor --database-url ...` 确认扩展、RLS、HNSW 与票据校验全部 OK → 校验 `space_seq` 连续性 → 网关逐步放量。
2. **空间/智能体级恢复（单空间误删、跨集群迁移）**
   - 使用 `.mtrace` 签名包：`memtrace transfer export --space-id <UUID> --out backup.mtrace --signing-key-file keys/ed25519-private.pem`。
   - 跨集群/异构恢复时导入默认创建新空间（`conflict_policy: into_new_space`），不覆盖现存空间。
   - 导入后导入技能默认全部降为 `candidate`，须管理员通过 `memtrace_conflict` `approve` 或 `set_procedure_status` 显式晋升。
   - 恢复后验证：`memtrace doctor`、抽检 `memtrace_recall`、核对导出 `manifest.files` 哈希与签名 `key_id` 信任钉扎。

## 密钥与加密
- `memtrace_private.key_store` 的 HMAC 密钥必须随备份一致保护（丢失后旧 HMAC 票据全部失效属预期，新票据重新签发）。
- `.mtrace` 敏感包使用 `age` 口令/收件人加密；签名私钥与 age 口令独立保管，不进 Git。

## 定期演练
- 每月至少一次干净环境 PITR 演练与 `.mtrace` 导出→新库导入演练，记录实测 RTO/RPO 并归档到变更单。
