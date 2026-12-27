import type { Tone } from './ui';
import { Badge } from './ui';

const LABELS: Record<string, string> = {
  active: '生效',
  corroborated: '多方印证',
  contested: '争议中',
  disputed: '冲突',
  superseded: '已取代',
  retracted: '已撤回',
  candidate: '候选',
  validating: '验证中',
  shadow: '影子运行',
  deprecated: '已废弃',
  rejected: '已拒绝',
  quarantined: '已隔离',
  open: '待处理',
  resolved: '已解决',
  pending: '待审批',
  approved: '已批准',
  applied: '已应用',
  expired: '已过期',
  compatible: '绑定兼容',
  needs_binding: '需绑定工具',
  incompatible: '绑定不兼容',
  unverified: '未验证',
  read_only: '只读',
  state_changing: '改变状态',
  external_comm: '外部通信',
  privileged: '特权',
  queued: '排队中',
  leased: '已租出',
  running: '运行中',
  succeeded: '成功',
  failed: '失败',
  dead_letter: '死信',
  cancelled: '已取消',
  case: '案例',
  rule: '规则',
  workflow: '工作流',
  skill_package: '技能包',
  episodic: '情景',
  semantic: '语义',
  procedural: '程序',
  context_block: '上下文块',
  observation: '观察',
  profile_page: '画像页',
  core_blocks: '核心块',
  procedures: '程序',
  profile_pages: '画像页',
  facts: '事实',
  episodes: '情景',
  supports: '支持证据',
  contradicts: '反驳证据',
};

const TONES: Record<string, Tone> = {
  active: 'green',
  corroborated: 'emerald',
  succeeded: 'green',
  resolved: 'green',
  applied: 'green',
  compatible: 'green',
  supports: 'green',
  candidate: 'blue',
  pending: 'blue',
  queued: 'blue',
  leased: 'blue',
  running: 'blue',
  planned: 'blue',
  case: 'cyan',
  rule: 'purple',
  workflow: 'blue',
  skill_package: 'purple',
  contested: 'amber',
  failed: 'amber',
  needs_binding: 'amber',
  state_changing: 'amber',
  open: 'amber',
  shadow: 'purple',
  validating: 'cyan',
  external_comm: 'amber',
  disputed: 'red',
  dead_letter: 'red',
  rejected: 'red',
  quarantined: 'red',
  incompatible: 'red',
  privileged: 'red',
  contradicts: 'red',
  superseded: 'slate',
  retracted: 'slate',
  deprecated: 'slate',
  cancelled: 'slate',
  expired: 'slate',
  unverified: 'slate',
  read_only: 'slate',
};

export function StatusBadge({ value, prefix, showRaw = true, className = '' }: { value?: string | null; prefix?: string; showRaw?: boolean; className?: string }) {
  if (!value) return null;
  const label = LABELS[value];
  const tone = TONES[value] ?? 'slate';
  const text = label ? (showRaw ? `${label}` : label) : value;
  return (
    <Badge tone={tone} className={className} title={value}>
      {prefix && <span className="opacity-75">{prefix}</span>}
      <span>{text}</span>
      {label && showRaw && <span className="font-mono text-[10px] opacity-70">({value})</span>}
    </Badge>
  );
}
