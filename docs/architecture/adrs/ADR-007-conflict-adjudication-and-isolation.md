# ADR-007：冲突裁决回执账本（adjudications）、幂等/状态 CAS 与消解算子隔离契约

- 状态：已采纳
- 日期：2026-12-31
- 关联：[ADR-002](ADR-002-bitemporal-immutable-branch-model.md)、[ADR-004](ADR-004-mcp-stateless-dual-mount.md)、[ADR-005](ADR-005-procedural-boundary-and-promotion.md)、[`memory-evolution-2026-plan.md`](../memory-evolution-2026-plan.md)

## 背景

MemTrace 的冲突消解发生在两个位置：

1. 写入事实时的**自动策略消解**：Server `write_fact_in_tx` 调用 `memtrace_core::conflict::resolve_conflict`（并叠加导入/写入 `conflict_policy` 覆盖）；个人版 `remember kind="fact"` 对 `one_per_scope` 谓词执行槽位冲突判定与 `conflict_sets` 开立。
2. 显式的**冲突集人工/代理裁决**：`memtrace_conflict action="resolve"`（`accept_a` / `accept_b` / `keep_scoped_both` / `accept_edit` / `defer`）。

此前系统缺少不可篡改的裁决回执账本：调用方无法证明某次裁决在何种输入状态与策略版本下作出、无法防止同键不同决策的重放混同，也没有对冲突成员集合的乐观并发 CAS 保护。

## 决策（TOKI 对齐）

### 1. Append-only `adjudications` 账本（PG `0010` 迁移；个人版 `user_version` 4）

字段（Server `jsonb` / 个人版 TEXT JSON 对应一致语义）：

- `adjudication_id`（UUID 主键）、`space_id`、`adjudication_key`（空间内唯一）、`kind`（`auto_policy` 或 `conflict_resolution`）、`subject_id`（`auto_policy` 为断言 UUID；`conflict_resolution` 为 `conflict_id` 字符串）。
- `input_state_hash`（SHA-256 规范 JSON 摘要，前缀 `sha256:`）：记录裁决输入状态的指纹。
- `request_hash`（SHA-256）：绑定本次裁决请求负载（`resolution`、`chosen_revision_id`、`edited_content` 的规范化哈希），用于识别同幂等键异负载。
- `policy_version`（常量 `memtrace-conflict-policy-v1`，来自 `memtrace_core::adjudication::CONFLICT_POLICY_VERSION`）。
- `verdict` / `verdict_json`（存储可直接返回给 MCP 的裁决结果 JSON 结构）、`actor_principal_id`、`commit_id`（可空）、`created_at`。

**强制不可变**：

- PG：触发器 `trg_adjudications_guard` 拒绝一切 `UPDATE`/`DELETE`（`55000`），同时 `memtrace_app` **只有 `SELECT, INSERT` 权限**（无 UPDATE/DELETE 表权限）、RLS 启用且 `FORCE ROW LEVEL SECURITY`（`p_tenant_ticket` 票据隔离）。
- 个人版：SQLite 触发器 `trg_adjudications_no_update` 与 `trg_adjudications_no_delete` 直接 `RAISE(ABORT)`。
- 新增裁决记录均在产生裁决的业务事务内**同事务写入**（`auto_policy` 用 `ON CONFLICT DO NOTHING` 幂等去重；`conflict_resolution` 显式插入）。

### 2. `adjudication_key` 幂等回放与 `input_state_hash` 状态 CAS

- **`adjudication_key` 取值**：调用方传 `idempotency_key` 时取 `key:<idempotency_key>`；未传时取确定性键 `conflict:<conflict_id>`。
- **幂等回放**：事务内先查 `(space_id, adjudication_key)` 既有行：
  - `request_hash` 与本次请求一致 → 直接返回账本中存储的 `verdict`（在返回副本的 `conflicts[0]` 上标 `replayed: true`），**不重复执行业务写入、不新增账本行**；返回的 `adjudication_id` 与首次完全一致。即使冲突集已变为 `resolved` 状态也能正确回放（回放查询在 `cur_status != 'open'` 早退之前执行）。
  - `request_hash` 不一致且调用方显式传了 `idempotency_key` → 拒绝并报错码 `MTX-IDEMPOTENCY-KEY-REUSED`（HTTP 409），**零状态变更**。
  - 未传 `idempotency_key`（确定性 `conflict:<cid>` 键）且冲突集已非 `open` → 保持原有非报错兼容行为（返回当前 `status` 与 `resolved`），不新增账本行。
- **状态 CAS（`expected_input_state_hash`）**：
  - `memtrace_conflict` `list` 与 `get` 在每条冲突记录上返回 `input_state_hash`（由两端共享查询语义 `conflict_state_hash_tx` / `conflict_state_hash_local` 计算，基于排序后的成员 `(revision_id, stance, assertion_id)` 三元组 + 当前 `status` + `space_id`/`conflict_id` + `policy_version`）。
  - `resolve` 接受可选 `expected_input_state_hash`：在 `run_space_tx`（PG `FOR UPDATE` 锁冲突集行）或 `db.write` 事务内重算当前哈希，不一致立即以 `MTX-ADJUDICATION-STALE` 拒绝（在 CAS 早退前只做了只读查询，**零部分写入**）。
  - `defer` 是非裁决性延迟操作：不写 `adjudications` 行、不做 CAS 拦截，维持原返回语义。

### 3. 隐私不变量：回执绝不内嵌正文

`conflict_resolution` 的 `verdict` 只包含 `conflict_id`、`status`、`adjudication_id`、`input_state_hash`、`policy_version` 和可选 `revision_id`，**绝不写入 `edited_content` 正文文本**。因此后续对 Episode 或断言执行跨分支隐私 `erase`（D2/提案 A 派生闭包）时，裁决回执不会成为正文副本残留源。`accept_edit` 的新正文只进入正常的 `assertion_revisions` 与派生索引链路，受既有擦除闭包治理。`auto_policy` 回执的 `verdict` 同样只记录动作枚举名、`reason_code`、状态与断言 ID（不内嵌 `object_value` 值文本——注意 `auto_policy` 输入哈希是对含对象的规范 JSON 做 SHA-256 单向摘要，不回存原文）。

### 4. 四类消解算子及其隔离前提契约

| 算子类别 | 代表操作 | 隔离与一致性前提（必须满足） |
| --- | --- | --- |
| 1. 后继取代 / 选择接受（指针切换型） | `accept_a`、`accept_b`、`supersede` | 必须在目标分支写事务内执行；PG 通过 `run_space_tx` 串行化分支头并对 `conflict_sets` 行 `FOR UPDATE`，个人版通过单写连接事务 `db.write` 串行化。不可变 `assertion_revisions` 不原地改写，只追加 `branch_assertion_events`（`active`/`superseded`）与 `space_commits`，因此 `as_of` 历史回放语义保留（D2）。 |
| 2. 纠错重写（新建修订 + 旧成员撤回型） | `accept_edit`、`correct` | 新修订（`epistemic_origin='corrected'`）与旧争议成员的 `retracted`/`superseded` 事件必须**同一外层事务原子提交**：Server 外层 `run_space_tx` 包裹内部 `write_fact_in_tx` 与第二次 `commit_batch`（两个 `space_commits` 批次在同一 PG 事务提交或整体回滚，不存在“只提交了一半 resolve”的可见中间态）；个人版在同一 `db.write` 事务内完成全部 INSERT 与 `commit_on_branch`。CAS 与幂等预检在任何写入前完成。 |
| 3. 作用域共存（多值/分维并存型） | `keep_scoped_both` | 不关闭任何一方（`active` 保留）。前提：同槽位共存仅在后续查询具备 `scope`/`predicates` 或 `include_disputed` 语义可区分时不造成未声明歧义；对 `one_per_scope` 强制共存会扩大后续自动消解的 `existing` 候选集，因此共存后的成员状态必须纳入 `input_state_hash` 参与后续 CAS。 |
| 4. 延迟 / 生命周期状态变更（非覆盖或状态迁移型） | `defer`、`invalidate`、`restore`（以及隐私 `erase` 区分） | `defer` 不转移冲突集状态、不算裁决、不写回执。`invalidate`/`restore` 属分支/谱系状态迁移（保留 `as_of` 历史可见性，受 ADR-002 分支事件与权限约束），与跨分支全局隐私 `erase`（墓碑单向不可逆，且触发提案 A 派生闭包）严格分离；裁决账本只追加记录，永不随分支回滚或合并被改写。 |

补充：跨分片/多后端部署下，`adjudications` 与业务事实位于**同一空间分片库与同一 `run_space_tx` 事务**，`adjudication_key` 的唯一约束（`(tenant_id, space_id, adjudication_key)`）保证并发重试只有一个事务能提交插入，其余并发请求在事务重读或唯一冲突回滚后重试即读到已提交回执。

## 备选方案与否决理由

- **把裁决记录写进 `audit_log`**：否决——Server `audit_log` 对 `memtrace_app` 是 INSERT-only 且 `REVOKE SELECT`（审计与安全专用），无法支撑 `idempotency_key` 查重回放与 CAS 状态校验；且 `audit_log` 仅链式哈希存 `request_hash` 不存可回放的结构化裁决结果。
- **复用 `idempotency_keys` 表存裁决**：否决——`idempotency_keys` 有 24 小时 TTL 过期语义，而裁决回执是需要长期审计与永久幂等保证的事实账本（TOKI 长期回执日志）。

## 验证

- 纯哈希与规范化单测：`crates/memtrace-core/src/adjudication.rs`（键序无关稳定性、成员顺序无关/状态敏感、幂等键负载绑定）。
- Server PG 集成测试：`crates/memtrace-server/tests/pg_adjudications_toki.rs`（真实 PG 上验证幂等回放、CAS 陈旧零写入、`accept_edit` 明文零回执残留、触发器拒绝 superuser UPDATE/DELETE、`memtrace_app` 权限与 RLS 断言）。
- 个人版集成测试：`crates/memtrace-personal/tests/adjudications_toki.rs`（同上业务断言 + SQLite 触发器 ABORT 断言）。
