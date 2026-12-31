# 记忆演化前沿提案 A–H 实施计划与跟踪

本文跟踪 2026 年 12 月前沿记忆调研转化出的 8 个工程提案（A–H）的落地范围、关键选型决定与验证状态。架构不变量（单一规范事务真源、热路径零 LLM、不可变修订与四身份分离、ADR-005 程序性安全门）在所有提案中保持不变。

## 已确认的选型决定（D1–D5）

| 编号 | 决定 | 选型结果 |
| --- | --- | --- |
| D1 | MCP 工具数量 | **严守固定 12 个工具**（ADR-004）：目录浏览经 `memtrace_context` 参数扩展、前瞻承诺经现有工具 `action`/`target_kind` 扩展，Anthropic Memory Tool 以客户端 SDK Handler 提供。 |
| D2 | 擦除与失效语义 | **`erase` 跨分支全局隐私擦除**（含派生闭包，所有分支与 `as_of` 回放均不可读）；**`invalidate`/`supersede`/`correct` 保留分支与时间旅行语义**（`as_of` 可回放旧状态）。 |
| D3 | 轻量策略经验 | **独立轻量记忆子类型 `lesson`/`strategy`**：注入独立 `<lessons>` 段（非 `<procedures>` 执行段），继承来源信任级与效用反馈，不进工具绑定门。 |
| D4 | 物理擦除深度 | **第一期做可验证逻辑擦除**：派生闭包原子撤回、同事务清向量与全文索引、画像页过滤重算、无引用 CAS blob 回收与擦除验证凭证，并如实披露 WAL/历史备份介质边界；crypto-shredding 留作后续可选专项。 |
| D5 | 评测路线 | **自研中文分层双时态 + 操作级幻觉 + 派生残留 + 投毒存活金标集为主**，LongMemEval / HaluMem 公开集作外部参照，不以 LoCoMo 单总分为唯一目标。 |

## 提案清单与状态

| 提案 | 范围摘要 | 状态 |
| --- | --- | --- |
| **A（P0）派生谱系撤销闭包与可验证擦除** | PG 迁移 `0007` 收紧 `memtrace_visible_assertions`、`memtrace_erase_episode` 事务内清向量、新增 `memtrace_purge_revision_index`；Server 与个人版 `erase` 统一派生断言撤回、派生技能退休、画像页幸存证据重算、过期提案拒绝与审批守门、无引用 CAS blob 回收；`doctor --verify-erasure` 与 `memtrace_inspect kind=verify_erasure`；个人版 `tool_correct` 与 Schema/权限对齐（`assertion` 5 模式、`procedure` 映射、`source` 三模式、`episode` 仅 `erase`，`conflict` 归 `memtrace_conflict`）；`.mtrace` 导入技能状态防洗白（`imported_procedure_status`）。 | 已完成（clippy 0 告警、两工作区全量测试通过、release CLI E2E 10/10、L4 B-1..B-8 与 C-1/C-2 实测全过） |
| **B 渐进式披露目录与增量笔记** | 复用 `collections`/`context_blocks`（`pinned`/`version`）提供目录索引与主题视图（`memtrace_context` 参数扩展）；bullet 增量维护；Python/TS Anthropic `memory_20250818` Handler SDK。 | 待实施 |
| **C 检索对齐与实体/保留期/敏感度** | 个人版图检索与 Server 对齐（别名、排除已合并实体、主宾实体与 1–2 跳）；实体匹配信号与 MAC 可逆合并；`retention_until` 与 `sensitivity` 检索生效；轻量访问强化。 | 待实施 |
| **D TOKI 裁决回执日志** | append-only `adjudications` 表（`adjudication_key` 幂等回放、输入状态哈希 CAS、策略版本）与隔离前提声明。 | 待实施 |
| **E 轻量策略/教训层与睡眠蒸馏** | `lesson`/`strategy` 子类型与 `<lessons>` 段、高显著性 replay 优先级、跨轨迹成败对比蒸馏、增量合并与效用退役。 | 待实施 |
| **F 前瞻承诺账本** | `commitments` 状态机与封闭 AST `trigger_spec`、L0/L1 预计算链接零推理检索融合、完成后自动失效（0 误 boost）。 | 待实施 |
| **G VMG 安全治理补齐** | 自强化写入冷却、受保护字段写入门、`source_class` 四分类导出、AMSB 跨会话投毒存活基准。 | 待实施 |
| **H 评测体系升级** | 分层 `current_value`/`lookback` 双时态、HaluMem 式操作级归因、Memory Control 派生残留、纵向持续学习曲线基准与中文金标集。 | 待实施 |

## 通用约束

- 新 PG 迁移只增不改（当前至 `0007`），同步注册 `ALL_MIGRATIONS`；个人版 DDL/Schema 同步更新，`user_version` 升级前自动快照逻辑保持有效。
- 所有工具的输出继续严格通过 `outputSchema` 校验（`additionalProperties: false`），`content` 文本块经共享 `mcp_summary` 自包含可读结果。
- 离线蒸馏、画像重算、实体合并候选与承诺预链接一律走后台 `jobs`，绝不进入 `recall`/`context` 在线热路径。
