# Runbook: 合规擦除、法务保留与审计

## 擦除流程
- 擦除情景记忆：`memtrace_correct` `target_kind="episode", mode="erase", item_id=<episode_id>, reason=<合规工单号>`。
- 调用者必须具备 token `memory:erase` 与空间 `space_grants` 中的 `memory:erase`（双重门禁）。
- 底层执行 `SECURITY DEFINER` 函数 `memtrace_erase_episode`：检查空间 `legal_hold`（法务保留为真时拒绝擦除，错误码 `MTX-LEGAL-HOLD`），清空 `content/blob_sha256/blob_bytes/content_sha256`、将 `search_body` 置空、写入 `erased_at`。
- 同事务删除向量行并推进 `spaces.acl_epoch`；检索路径通过 `erased_at IS NULL` 与 `memtrace_visible_episode_ids` 双重排除已擦除记录。
- `resources/read` 读取已擦除 Episode 返回 JSON-RPC `-32602`（绝不返回空 `contents`）。

## 撤销来源（非物理删除）
- 用户撤回某个来源授权而非删除原数据：`memtrace_correct` `target_kind="source", mode="invalidate", selector={"source_episode_id": ...}`，在当前分支上补偿撤回由该来源推导且无其他独立根证据支撑的语义断言。

## 审计链
- `audit_log` 对 `memtrace_app` 只授予 `INSERT`（禁止 SELECT/UPDATE/DELETE），追加通过 `memtrace_append_audit`（`SECURITY DEFINER`）计算链式 HMAC，防篡改。
- 定期由离线安全任务用独立密钥验证 `audit_log` HMAC 链连续性；发现断链立即吊销受影响空间 API Key（`token revoke --key-id <uuid>`）并轮换 `api_tokens`/`local_bearer_token`。
