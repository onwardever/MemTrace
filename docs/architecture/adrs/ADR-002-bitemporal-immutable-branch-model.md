# ADR-002：不可变修订 + 双时态区间 + 追加式分支事件模型

- 状态：Accepted
- 日期：2026-12-24

## 背景

记忆演化需要回答四类问题（过去/现在现实状态 × 过去/现在系统认知），并且支持记忆挂载、Fork 独立演化、Overlay 私有叠加与三方合并。传统做法（原地 UPDATE 摘要、`DELETE` 冲突事实、简单把旧边 `t_invalid` 设为新 `t_valid`、Fork 时全量复制图）会导致历史丢失、追溯修正错误、分支漂移与不可复现检索。

## 决策

### 1. 三种正交身份与作用域分离

- `slot_id`：单值谓词在 `(subject_entity_id, predicate_id, scope_hash)` 上的功能槽位，用于冲突域分组；多值断言 `slot_id` 为 `NULL`。
- `assertion_id`：某条具体主张（断言谱系）的逻辑 ID；同一断言因区间收窄/内容更正产生的新 `revision_id` 继承同一 `assertion_id`。不同对象的新主张（如北京住址 → 上海住址）使用新的 `assertion_id`，通过 `SUPERSEDES` 链接并共享 `slot_id`。
- 四个主体字段分离：`owner_principal_id`（所有者）、`subject_ids`（关于谁）、`experiencer_id`（谁的经历）、`accessor_principal_id`（当前调用者，仅从认证 Token 推导）。

### 2. 不可变修订与区间切分

- `assertion_revisions` 不可变（数据库只授予 `SELECT, INSERT`）。修订记录包含有效时间区间 `valid_during = [valid_from, valid_to)` 与创建时初始状态 `initial_status`（线格式字段名 `status`）。
- **关闭有效区间用“同 `assertion_id` 的新修订”表达，且 `status` 仍为 `active`**：
  - 反例（否决）：把旧修订直接标成全局 `superseded` 并在查询时过滤掉，会导致 `valid_at` 落在旧区间内时连当时成立的事实都查不到。
  - 正解：原断言谱系 `A1` 从 R1a `北京 [2025-01, ∞)` 产生新修订 R1b `北京 [2025-01, 2025-06-15)`（仍为 active），同槽位新主张 `A2` 为 `上海 [2025-06-15, ∞)`。旧事务知识状态由分支事件指针历史保留。
- 时间精度显式记录 `time_precision`（`instant/second/minute/hour/day/month/year`）与原时区/原文，不把“2025 年 3 月”伪装成精确午夜。
- 显式记录 `modality`（`actual/planned/hypothetical/reported`）与 `polarity`（`positive/negative`），防止“计划去东京”变成已发生状态。

### 3. 分支采用追加式事件流，线格式采用闭区间段

- 内部表 `branch_assertion_events` 为**只追加**事件：`(branch_id, assertion_id, event_seq, revision_id, state, commit_id, tx_from)`，主键保证同一分支同一断言在同一 `local_seq` 只有一个状态；撤回墓碑为 `state='retracted', revision_id=NULL`。
- 分支 `branches` 记录 `parent_branch_id, fork_parent_local_seq, head_local_seq`；`branch_lineage` 闭包表预存祖先与分叉固定水位（self `depth=0` 水位 NULL 代表查询水位，祖先 `depth>0` 使用固定 `ancestor_asof_local_seq`）。
- 父分支在 Fork 后的新提交**不会自动进入子分支**；只有显式 `rebase` 才更新基线水位（保证分支快照可复现、缓存键精确）。
- Overlay 产品约束默认直接叠在明确 base ref 上（链深 1）；普通分支树深度默认上限 8，超限扁平化为快照分支。
- 线格式 `.mtrace` 的 `branch_history.jsonl` 写**闭区间段**（便于跨语言审阅与批量重放），与内部事件流一一互转：
  - 导出折叠：对 `(branch_id, assertion_id)` 按 `event_seq` 开窗，`local_seq_from = event_seq`、`local_seq_to = LEAD(event_seq)`（下一事件序号，**不是 `local_seq + 1`**，因为中间序号可能属于其他断言的提交），`tx_from = tx_from`、`tx_to = LEAD(tx_from)`，并携带显式 `assertion_id`（即使撤回行 `revision_id=NULL` 也能自包含定位被撤回的断言）。
  - 导入展开：按 `local_seq_from` 将每个区间段还原为一条 `(event_seq = local_seq_from)` 事件；非撤回行领域校验 `rev.assertion_id == entry.assertion_id`（`MT-HIST-ID-001`）。

### 4. 分支可见性求解规则

`memtrace_visible_assertions(tenant from ticket, space_id, branch_id, local_seq, valid_at, include_disputed)`：

1. 对 `branch_lineage` 中该分支的每个 `(ancestor_branch_id, depth)`，有效事件序号上限为：自身 `depth=0` 取 `p_local_seq`，祖先取固定 `ancestor_asof_local_seq`；
2. 收集各祖先层满足 `event_seq <= 上限` 的事件，对每个 `assertion_id` 选 **`depth` 最小（最近层覆盖优先），同层内 `event_seq` 最大** 的一条；
3. 若选中事件 `revision_id IS NULL`（撤回）或状态不在允许集合（默认 `active/corroborated/contested`，`disputed` 需显式开启）则该逻辑断言不可见；
4. 连接不可变修订，过滤 `valid_during @> valid_at`。

### 5. 线格式字段与 SQL 字段映射（显式约定）

| 线格式（JSON） | PostgreSQL DDL | 说明 |
|---|---|---|
| `predicateDef.name` | `predicate_defs.predicate_id` | 如 `lives_in` |
| `assertionRevision.status` | `assertion_revisions.initial_status` | 修订创建时初始状态；分支当前状态由 `branch_assertion_events.state` 决定 |
| `episode.content.inline_text/inline_json` | `episodes.content jsonb`（存同一 wrapper 对象） | `blob_sha256` 为 NULL |
| `episode.content.blob_sha256` + `byte_size` | `episodes.blob_sha256` + `blob_bytes`（`content` 为 NULL） | CHECK 保证 XOR 互斥 |
| `branch_history_entry`（区间段） | `branch_assertion_events`（事件流）经 `LEAD` 折叠/展开 | 见上文公式 |

## 备选方案与否决理由

- **Graphiti 式单边四时间戳 + 重叠直接把旧 `t_invalid` 设为新 `t_valid`**：低可信来源可误杀高可信事实；局部追溯修正会抹掉新区间外的旧有效片段；不区分 `planned` 与 `actual`。
- **原地 UPDATE 断言内容/摘要**：破坏历史重放与快照复现，分支 diff 需维护复杂差分补丁。
- **Git 文件库作为规范存储**：无法支撑高并发小事实事务、字段级 ABAC、双时态 SQL 索引与 GDPR 密码学擦除。保留 Markdown/Git **只读或受控 patch 投影**满足人类审阅。
- **每次 Fork 全量 COPY 行**：几十万空间/百万事实下写放大与导入延迟不可接受；事件流覆盖层使 Fork 只需元数据提交。

## 后果与验证

- 正面：同一套表与函数支持当前状态、历史状态、系统当时认知、Fork 固定继承、Overlay 覆盖与撤回墓碑；合并只比较不可变指针和 `slot_id` 冲突。
- 代价：跨分支可见性 SQL 比普通单表查询复杂；因此 `main` 分支（深度 0）保持单表 `branch_assertion_events` 覆盖索引扫描，应用层以 `(branch_id, local_seq)` 为键缓存解析结果（不可变快照键，天然无脏缓存），Overlay 限制链深。
- **真库验证（PG 17.10 实测通过）**：
  - `main@local_seq=2, valid=2025-03` 返回关闭区间后的北京修订 R1b；`valid=2025-08` 返回上海 R2；`main@local_seq=1, valid=2025-08` 返回更正前的开放式北京修订 R1a。
  - 固定 Fork 在 `seq=1` 仍看到开放北京 R1a；Overlay 子分支本地撤回继承项并新增 Paris 后只看到 Paris，主分支保持不变。
  - 线格式区间求解器在 `spec/examples/bundle-valid` 上同样通过 6 组对应期望（含双作用域共存、Fork 隔离、Overlay 覆盖与撤回墓碑）。
