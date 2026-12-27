import type { ScopeName } from '../api/types';
import { ALL_SCOPES } from '../api/types';

export const SCOPE_META: Record<ScopeName, { label: string; description: string }> = {
  'memory:read': { label: '读取记忆', description: '查看空间、检索召回、运行 ContextPack 探针与溯源查询' },
  'memory:write': { label: '写入与修正', description: '写入情景/事实、纠正或失效断言、编辑上下文块、普通挂载' },
  'memory:policy': { label: '策略与审批', description: '审批技能晋升/规则激活提案、修改程序状态、触发固化/任务处理' },
  'memory:export': { label: '导出迁移包', description: '导出 .mtrace 包与下载导出文件' },
  'memory:grant': { label: '空间授权', description: '向其他 principal 授予空间访问 Scope' },
  'memory:erase': { label: '物理擦除', description: '擦除 Episode 正文与向量（留审计墓碑，不可逆）' },
  'memory:admin': { label: '系统管理', description: '查看审计日志与管理元数据' },
};

export function missingScopes(have: readonly string[], required: readonly ScopeName[]): ScopeName[] {
  return required.filter((r) => !have.includes(r));
}

export interface CorrectActionSpec {
  mode: 'invalidate' | 'supersede' | 'correct' | 'erase' | 'restore';
  label: string;
  level: 'L2' | 'L3';
  requiredTokenScopes: ScopeName[];
  requiredSpaceScopes: ScopeName[];
  summary: string;
}

export function correctActionSpec(
  targetKind: 'assertion' | 'episode' | 'procedure',
  mode: CorrectActionSpec['mode'],
): CorrectActionSpec {
  if (targetKind === 'episode') {
    return {
      mode: 'erase',
      label: '物理擦除 (erase)',
      level: 'L3',
      requiredTokenScopes: ['memory:erase'],
      requiredSpaceScopes: ['memory:erase'],
      summary:
        '将调用引擎擦除流程清空该 Episode 的正文、content_sha256 与检索文本（写入 erased_at 墓碑），删除对应向量项并递增 acl_epoch，同时写入新 commit 与审计记录。已擦除内容不可恢复，历史元数据保留。',
    };
  }
  if (targetKind === 'procedure') {
    const map: Record<string, { label: string; summary: string }> = {
      invalidate: {
        label: '置为废弃 (deprecated)',
        summary: '将该 procedure_version 状态更新为 deprecated（不再作为激活技能注入），并写入新 commit 与审计记录。',
      },
      supersede: {
        label: '标记取代 (deprecated)',
        summary: '将该 procedure_version 状态更新为 deprecated（supersede 对程序的引擎映射）。',
      },
      restore: {
        label: '恢复激活 (active)',
        summary:
          '将该 procedure_version 状态更新为 active。激活后它将进入可注入 Agent 上下文的程序集合，会直接影响使用该记忆库的程序行为。',
      },
      correct: {
        label: '隔离为 quarantined',
        summary: '引擎将 correct 模式映射为程序状态 quarantined（隔离，不再注入），并写入新 commit 与审计记录。',
      },
      erase: {
        label: '拒绝 (rejected)',
        summary: '将程序版本状态映射为 rejected（逻辑状态拒绝，并非物理删除），需 memory:erase 权限。',
      },
    };
    const info = map[mode] ?? map.invalidate;
    const requiredTokenScopes: ScopeName[] = mode === 'erase' ? ['memory:erase'] : ['memory:write', 'memory:policy'];
    return {
      mode,
      label: info.label,
      level: mode === 'restore' || mode === 'erase' ? 'L3' : 'L2',
      requiredTokenScopes,
      requiredSpaceScopes: mode === 'erase' ? ['memory:erase'] : ['memory:write'],
      summary: info.summary,
    };
  }
  switch (mode) {
    case 'invalidate':
      return {
        mode,
        label: '置为失效 / 撤回',
        level: 'L2',
        requiredTokenScopes: ['memory:write'],
        requiredSpaceScopes: ['memory:write'],
        summary:
          '在目标分支追加 branch_assertion_events 事件，将该断言当前指针置为 retracted（撤回）并写入新 commit；历史修订本身不可变，as_of 历史查询仍可追溯。',
      };
    case 'restore':
      return {
        mode,
        label: '恢复为 active',
        level: 'L2',
        requiredTokenScopes: ['memory:write'],
        requiredSpaceScopes: ['memory:write'],
        summary: '将该断言最新修订重新标记为 active 并追加分支状态事件与 commit，使其在当前时间切片下重新生效。',
      };
    case 'supersede':
      return {
        mode,
        label: '取代 (supersede)',
        level: 'L2',
        requiredTokenScopes: ['memory:write'],
        requiredSpaceScopes: ['memory:write'],
        summary: '基于当前值生成一条新的 corrected 修订并关联到同一 assertion_id，更新分支当前指针指向新修订，旧修订保留在历史中。',
      };
    default:
      return {
        mode: 'correct',
        label: '发起纠正 (correct)',
        level: 'L2',
        requiredTokenScopes: ['memory:write'],
        requiredSpaceScopes: ['memory:write'],
        summary: '写入一条新的不可变修订（epistemic_origin = corrected，信任级别 owner_verified）并提交到当前分支，历史值不会被原地修改。',
      };
  }
}

export function allScopeLabels(): string[] {
  return ALL_SCOPES.map((s) => SCOPE_META[s].label);
}
