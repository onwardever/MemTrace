# Runbook: 合规擦除、法务保留与审计

## 擦除流程（`erase`：跨分支全局隐私擦除 + 派生谱系闭包）
- 擦除情景记忆：`memtrace_correct` `target_kind="episode", mode="erase", item_id=<episode_id>, reason=<合规工单号>`（`target_kind="source", mode="erase"` 按 `selector` 擦除一批源 Episode 并走同一闭包）。
- 调用者必须具备 token `memory:erase` 与空间 `space_grants` 中的 `memory:erase`（Server 双重门禁；个人版引擎 `require_scope(ScopeName::Erase)` 校验，本地 owner 默认具备）。
- `episode` 目标在 `correctInput` Schema 中仅允许 `mode="erase"`（普通事实更正用 `assertion` 的 `correct/supersede/invalidate`，来源撤销用 `source` 的 `invalidate`）；重复擦除同一已擦除 Episode 返回错误不重复执行。
- 底层在**单个数据库事务**内完成（Server `run_space_tx` + 迁移 `0007` 更新后的 `SECURITY DEFINER` 函数 `memtrace_erase_episode`；个人版 SQLite 单写事务）：
  1. 检查 `legal_hold`（法务保留为真时拒绝整批擦除并回滚，错误码 `MTX-LEGAL-HOLD`），清空 `content`/`content_json`、`blob_sha256`、`blob_bytes`、`content_sha256`、`search_body`、写入 `erased_at` 墓碑（不可变触发器允许的唯一 UPDATE）；删除源 Episode 的 `search_documents`/`search_docs`（含 FTS5 条目）与 `embeddings`/`embeddings_mp_default` 向量行。
  2. **派生断言闭包**：对 `evidence_links` 中 `role='supports'` 关联到被擦除 Episode 的修订，统计目标库仍存活（`erased_at IS NULL`）的独立支撑 Episode 数；为 0 者追加 `branch_assertion_events` `retracted` 事件，且 `memtrace_visible_assertions`（PG 迁移 `0007`）与个人版三个可见性函数统一做全局硬过滤——凡 `supports` 证据已全部被擦除的修订，在**所有分支、所有水位以及 `as_of` 历史回放**中均不可见。仍有其它独立存活证据的修订继续可见。
  3. **派生程序退休**：`derived_from_episode_ids` 与擦除集相交的非终态 `procedure_versions`：`active → deprecated`，`candidate/validating/shadow → quarantined`（不可再经提案激活）。
  4. **画像页与待审批提案清理**：引用受影响修订的 `profile_pages` 立即按“仅当前可见存活证据修订”重算过滤 `content_json` 与 `evidence_revision_ids`（只增版本不删行，空画像页不注入 ContextPack）；引用被擦除 Episode 或无支撑修订的 `status='pending'` 提案直接置为 `rejected`。`approve_proposal` 另加守门：若待审批 `profile_page`/`observation` 提案引用已失去全部存活证据的修订或已擦除源，拒绝应用并保持 `pending`。
  5. 提交后推进 `spaces.acl_epoch` 使缓存失效；个人版在提交后回收不再被任何 Episode 或技能清单引用的本地 CAS `blobs/sha256/<hex>` 文件（文件删除失败仅告警不破坏已提交事务）。
- `resources/read` 读取已擦除 Episode 返回 JSON-RPC `-32602`（绝不返回空 `contents`）；`provenance` 与 `.mtrace`/Markdown 导出仅带墓碑标记不含原文，且 `.mtrace` 导出不包含根证据已全部擦除的 `observations`（导入重放的 `branch_assertion_events` 也包含擦除撤回事件）。
- **可验证遗忘凭证**：`memtrace_inspect` 传 `kind="verify_erasure"`、`space_id=<UUID>`、`item_id=<已擦除 episode UUID>`（不传 `item_id` 时抽查近期已擦除项）返回 `records[].ok`；个人版 CLI 另支持 `memtrace-personal doctor --verify-erasure <episode_uuid>`（`ok=false` 退出码非 0）。检查项：墓碑字段清空、FTS/search 行残留 0、向量行残留 0、无支撑派生断言在各分支可见泄漏数为 0、活跃/候选派生程序数为 0。
- **物理介质边界（如实说明）**：上述机制保证所有运行期查询、MCP 召回、分支回放、导出包与派生视图上**逻辑可验证不可读**。PostgreSQL 堆页死元组、WAL 段、WAL 归档/PITR 历史备份以及个人版 SQLite WAL/freelist 页在物理介质上仍可能保留历史字节直至数据库自动 vacuum/checkpoint 或备份轮换；若法规要求“离线介质级不可恢复”，须配合加密卷销毁/密钥轮换或按条目加密擦除（crypto-shredding），并向审计方如实说明这一点。

## 撤销来源（`invalidate`：业务谱系撤回，保留时间旅行）
- 用户撤回某个来源授权而非要求隐私删除：`memtrace_correct` `target_kind="source", mode="invalidate", selector={"source_episode_id": ...}`（或 `session_id`），在指定分支上追加补偿撤回由该来源推导且无其他独立存活根证据支撑的语义断言，派生程序降为 `deprecated/quarantined`，并重算该分支画像页、拒绝相关待审批提案。
- 与 `erase` 的区别：`invalidate` **不清空源 Episode 正文、不改 `erased_at`**，因此 `as_of` 历史时间旅行回放仍可看到撤回前的状态（保留双时态审计语义）；`erase` 是全局隐私擦除，历史回放同样不可见。`mode="restore"` 可按原修订恢复 `active` 分支指针。

## 审计链
- `audit_log` 对 `memtrace_app` 只授予 `INSERT`（禁止 SELECT/UPDATE/DELETE），追加通过 `memtrace_append_audit`（`SECURITY DEFINER`）计算链式 HMAC，防篡改。
- 定期由离线安全任务用独立密钥验证 `audit_log` HMAC 链连续性；发现断链立即吊销受影响空间 API Key（`token revoke --key-id <uuid>`）并轮换 `api_tokens`/`local_bearer_token`。
