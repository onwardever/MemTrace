export function formatDateTime(iso?: string | null): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function formatRelativeTime(iso?: string | null, nowMs?: number): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const now = nowMs ?? Date.now();
  const diffSec = Math.round((now - d.getTime()) / 1000);
  if (diffSec < 0) return `刚刚（${formatDateTime(iso)}）`;
  if (diffSec < 60) return `${diffSec} 秒前`;
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)} 分钟前`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)} 小时前`;
  if (diffSec < 86400 * 7) return `${Math.floor(diffSec / 86400)} 天前`;
  return formatDateTime(iso);
}

export function modalityLabel(m?: string | null): string {
  switch (m) {
    case 'actual': return '实际发生';
    case 'planned': return '计划/打算';
    case 'hypothetical': return '假设情景';
    case 'reported': return '他人转述';
    case 'rule': return '规则候选';
    default: return m || '记录';
  }
}

export function statusLabel(s?: string | null): string {
  switch (s) {
    case 'active': return '生效中';
    case 'corroborated': return '已佐证';
    case 'contested': return '有争议';
    case 'disputed': return '有争议';
    case 'superseded': return '已被取代';
    case 'retracted': return '已撤回';
    case 'candidate': return '候选';
    case 'deprecated': return '已停用';
    case 'recorded': return '已记录';
    default: return s || '';
  }
}

export function sourceLabel(sourceKind?: string | null, trustTier?: string | null): string {
  if (trustTier === 'external_untrusted') return '外部不可信来源';
  switch (sourceKind) {
    case 'user_direct': return '你的直接陈述';
    case 'peer_agent': return '其他智能体陈述';
    case 'tool_verified': return '工具验证';
    case 'system_of_record': return '业务系统';
    case 'assistant_inferred': return '助手归纳';
    case 'assertion': return '结构化事实';
    default: return sourceKind || '记录';
  }
}

export function actorLabel(actor?: string | null): string {
  if (!actor) return '本机';
  if (actor === 'local:owner') return '手动记录';
  return actor.replace(/^agent:/, '');
}

export function factRevisionTexts(revisions: { text: string }[] | undefined): { before: string; after: string } {
  if (!revisions || revisions.length === 0) return { before: '', after: '' };
  const latest = revisions[0].text;
  const prev = revisions.length > 1 ? revisions[revisions.length - 1].text : '';
  return { before: prev, after: latest };
}
