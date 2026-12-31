# ADR-005：程序性记忆的类型边界、能力绑定与分级晋升治理

- 状态：Accepted
- 日期：2026-12-24

## 背景

用户要求原生支持程序性记忆，并能在 Agent A 学到经验后挂到 Agent B 上。风险在于：

- 外部网页/邮件中的提示词注入一旦写入长期“规则/技能”并自动激活，会造成跨会话持久化投毒（OWASP LLM01:2026 第 9 条明确要求把记忆写入视为特权操作）。
- SkillsBench 显示精选聚焦技能平均提升通过率 +16.6pp，但自生成/过大技能包不保证有效；ACE 显示整体重写上下文会导致 context collapse。
- Agent B 的工具名称、参数 Schema、权限和环境可能与 A 不同；直接照搬文本或把 Python/JS 状态机回调随记忆迁移有 RCE 风险（memorywire 用 `pytransitions` 演示了动态回调键风险）。

## 决策

1. **数据与指令的类型边界是安全边界**：
   - 不可信来源（`web_untrusted` / `external_untrusted`）产生的 Episode 和抽取事实只能进入 `episodic` / `semantic` 数据层；即使抽取器提炼出“规则”外形，也只能落为 `candidate` 或 `quarantined` 状态，**不能自动成为 active 程序性策略**。
   - ContextPack 明确分离 `procedures`（active 策略/技能指引，附来源与绑定状态）与事实/情景 `memory_data`（带来源信任标签的参考资料）。只有 active 且符合来源/授权策略的程序性记忆进入策略段；`quarantined/rejected/candidate` 一律默认不注入活跃上下文。
2. **四种统一程序形态**：Case（轨迹示例）、Rule（条件/指令或禁忌/适用边界/理由/目标角色/根任务去重计数）、Workflow（声明式 DAG/状态机）、Skill Package（兼容 Agent Skills 的 `SKILL.md` + 资源清单投影，且内含 `references/memtrace-workflow.json` 实现精确流程无损往返）。区分 `target_role`（`orchestrator / executor / any`），吸收 LEGOMem 编排层与执行层记忆位置不同的结论。
3. **封闭声明式执行语义，DB 从不执行脚本**：
   - Workflow 为**扁平步骤图**（`entry_step` + `steps[]`，步骤间以 `step_id` 引用，禁止任意深度嵌套对象），步骤类型白名单：`tool_call / branch / bounded_loop / verify / human_approval / end`。
   - 条件表达式为封闭 AST（`lit / var / eq..gte / in / not / all / any`），每个 AST 节点 `additionalProperties:false` 且 `op` 为常量白名单；Schema 直接拒绝 `exec_shell`、动态 import、字符串 `eval` 等未知算子（已有 Schema 负例验证）。
   - 领域层补充工作流静态校验：步骤引用闭合、能力已声明、至少一个可达 `end`、AST 深度 ≤16 且节点数 ≤500；以及保守终止规则 `MT-WF-CYCLE-001`：**每个含环的强连通分量（或自环）必须包含一个 `bounded_loop` 节点，且 `max_iterations ≤ 20`**。该保守近似比单纯“每条简单环含 loop”略严，但极易在 Rust 中实现且可静态证明循环受预算上界约束。
   - `scripts/` 附件仅作为带 SHA-256 的惰性字节对象存储，DB 永不运行。`SKILL.md` frontmatter 的 `allowed-tools` 按官方规范只是实验性提示，不是授权。
4. **能力声明 + 挂载时绑定检查（已确认方案）**：
   - 每个流程声明 `required_capabilities`：逻辑能力名、预期操作类别（`read / state_change / external_comm`）、输入 JSON Schema；步骤只依赖逻辑能力，目标工具映射存 `tool_binding`。
   - 挂载或组装上下文时由客户端/适配器提供目标 `tool_manifest`（不依赖已弃用的 MCP Roots/Sampling 去查询宿主工具）。映射结果四态：`compatible / needs_binding / incompatible / unverified`；未绑定、缺能力或权限不足步骤禁用，ContextPack 明确标注不可按原样调用。
   - 候选流程匹配还检查 `target_role` 与调用方角色匹配。
5. **分级晋升与根证据效用反馈**：
   - 状态机：`candidate → validating → shadow → active → deprecated`（支持回滚 active），隔离态 `quarantined / rejected`。
   - 晋升证据来自正/负轨迹对比（成功骨架、失败触发器、对比差异条件，参数化变量而非死记路径），经离线回放与可选宿主沙箱/灰度配对验证（no-skill vs skill，留出集）。
   - **双层约束 active 合法性**（Schema `allOf` 条件 + PG `CHECK` 约束同步实现）：
     - 任何 `active` 状态必须有 `activation` 记录；
     - `state_changing` active 要求 `activation.mode ∈ {user_approval, verified_canary}`；
     - `external_comm` 或 `privileged` active 要求 `mode='user_approval'` 且 `explicit_risk_review=true`；
     - `origin_trust_tier='external_untrusted'` 即使想 active 也强制 `mode='user_approval'` 且 `explicit_risk_review=true`（同时在产品/导入策略中默认跨信任域技能导入先落 `candidate`；OWASP 审批界面须展示原始动作 diff）。
   - **`.mtrace` 导入技能状态防洗白规则**（统一由 `memtrace_core::erasure::imported_procedure_status` 在 Server 与个人版执行）：导入技能绝不直接落 `active`；源状态为 `quarantined`/`rejected`/`deprecated` 时**保留原状态**（绝不把隔离/拒绝/废弃洗成可审批 `candidate`）；源为 `candidate`/`validating`/`shadow`/`active` 时落 `candidate`；凡声明了非空 `derived_from_episode_ids` 而映射后在目标库中并非全部为未擦除存活 Episode 的技能，强制落 `quarantined`（提案晋升/激活路径不接受 `quarantined`）。
   - 技能包通过普通 MCP 工具与官方 Skills 扩展双通道分发；Skills 清单要求完整文件 SHA-256 与字节数，URI 固定不可变版本（内容变更生成新 URI，符合规范“manifest 变化撤销旧审批”）。
   - 效用反馈按 `(procedure_version_id, task_run_id)` 去重（PG 唯一约束 + 契约测试），防止同一任务反复自评刷票；效用用 Beta 后验/Wilson 下界与探索项，曝光计数不直接当效用。降权/废弃不删历史修订。

## 备选方案与否决理由

- **纯文本 SKILL.md 原样下发让模型自己适配**：跨工具 Schema 失败率高，无法预检权限与流程级效果归因；因此把文本 SKILL.md 作为投影之一而非唯一真源。
- **导入时 LLM 自动改写流程后直接上线**：缺少沙箱与配对验证会把 A 环境的过拟合/恶意步骤传给 B（负迁移风险）；本期按已确认决策做绑定检查与禁用提示，沙箱自动改写仅作为后续可选模块。
- **动态 Python FSM / 任意 JS 表达式**：存在动态 import 回调 RCE 与不可静态审计风险，明确拒绝。

## 验证证据

- Schema 层：`mtrace-records.schema.json` 条件测试通过（14 个 Schema 负例中包含 untrusted 自动 active、缺 `explicit_risk_review`、未知危险 AST 算子、`eval` 字段、条件 AST 结构越界）。
- PG 层：DDL `procedure_versions` 对应 `CHECK` 约束在真实 PG 17.10 上实测：非授权自动 active 与缺显式风险复核被 `23514` 拒绝，显式审批放行，`quarantined` 可正常存储；`procedure_feedback` 对 `(procedure_version_id, task_run_id)` 唯一约束防刷票。
- 领域层：深层 AST（深度 25）通过 Schema 但被 `MT-AST-LIMIT-001` 拒绝；无 `bounded_loop` 环工作流通过 Schema 但被 `MT-WF-CYCLE-001` 拒绝；Skill Package 的 `SKILL.md` frontmatter 名称与 description 及所有文件 SHA-256/字节大小与包内 Blob 逐一核对通过。
