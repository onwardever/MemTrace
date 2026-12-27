import type { ContextItem } from '../api/types';
import { formatScore } from '../lib/format';
import { StatusBadge } from './StatusBadge';
import { Badge } from './ui';

export function ChannelRanks({ ranks }: { ranks?: Record<string, number> }) {
  if (!ranks || Object.keys(ranks).length === 0) return <span className="text-xs text-slate-400">—</span>;
  const order = ['bm25', 'dense', 'time', 'graph', 'procedural', 'context_block'];
  const keys = Object.keys(ranks).sort((a, b) => {
    const ia = order.indexOf(a);
    const ib = order.indexOf(b);
    return (ia < 0 ? 99 : ia) - (ib < 0 ? 99 : ib);
  });
  return (
    <span className="inline-flex flex-wrap gap-1">
      {keys.map((k) => (
        <Badge key={k} tone="cyan" title={`通道 ${k} 排名第 ${ranks[k]}`}>
          <span className="font-mono">{k}#{ranks[k]}</span>
        </Badge>
      ))}
    </span>
  );
}

export function ContextItemBadges({ item }: { item: ContextItem }) {
  return (
    <div className="flex flex-wrap items-center gap-1">
      <StatusBadge value={item.item_kind} />
      {item.status && <StatusBadge value={item.status} />}
      {item.modality && item.modality !== 'actual' && <Badge tone="purple">模态: {item.modality}</Badge>}
      {item.polarity && item.polarity === 'negative' && <Badge tone="amber">极性: negative</Badge>}
      {item.trust_tier && (
        <Badge
          tone={item.trust_tier === 'external_untrusted' ? 'red' : item.trust_tier === 'peer_agent' ? 'amber' : 'slate'}
          title={`trust_tier: ${item.trust_tier}`}
        >
          {item.trust_tier}
        </Badge>
      )}
      {item.binding_status && <StatusBadge value={item.binding_status} showRaw={false} />}
    </div>
  );
}

export function ScoreText({ score }: { score?: number }) {
  return <span className="font-mono text-xs text-slate-600 dark:text-slate-300">{formatScore(score)}</span>;
}
