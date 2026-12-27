export { diffLines, stringifyValue } from '../../../shared-ui/diff';
export type { DiffLine, DiffLineType } from '../../../shared-ui/diff';
import type { ContextItem, ContextOutput, RecallOutput } from '../api/types';

export interface ProbeFramePayload {
  kind: 'context' | 'recall';
  context?: ContextOutput;
  recall?: RecallOutput;
}

export function extractFrameItems(payload: ProbeFramePayload): ContextItem[] {
  if (payload.kind === 'recall') return payload.recall?.results ?? [];
  return (payload.context?.sections ?? []).flatMap((s) => s.items);
}

export interface SharedFrameItem {
  key: string;
  left: ContextItem;
  right: ContextItem;
  scoreChanged: boolean;
  rankChanged: boolean;
}

export interface FrameItemsComparison {
  onlyInLeft: ContextItem[];
  onlyInRight: ContextItem[];
  shared: SharedFrameItem[];
  summary: {
    leftCount: number;
    rightCount: number;
    sharedCount: number;
    onlyLeftCount: number;
    onlyRightCount: number;
  };
}

function itemKey(it: ContextItem): string {
  return it.uri || `${it.space_id}:${it.item_kind}:${it.revision_id ?? it.procedure_version_id ?? it.text}`;
}

export function compareFrameItems(left: ContextItem[], right: ContextItem[]): FrameItemsComparison {
  const leftMap = new Map<string, ContextItem>();
  const rightMap = new Map<string, ContextItem>();
  for (const it of left) leftMap.set(itemKey(it), it);
  for (const it of right) rightMap.set(itemKey(it), it);

  const onlyInLeft: ContextItem[] = [];
  const onlyInRight: ContextItem[] = [];
  const shared: SharedFrameItem[] = [];

  for (const [k, l] of leftMap) {
    const r = rightMap.get(k);
    if (!r) {
      onlyInLeft.push(l);
      continue;
    }
    const scoreChanged = (l.score ?? 0) !== (r.score ?? 0);
    const lRanks = JSON.stringify(l.channel_ranks ?? {});
    const rRanks = JSON.stringify(r.channel_ranks ?? {});
    shared.push({ key: k, left: l, right: r, scoreChanged, rankChanged: lRanks !== rRanks });
  }
  for (const [k, r] of rightMap) {
    if (!leftMap.has(k)) onlyInRight.push(r);
  }

  return {
    onlyInLeft,
    onlyInRight,
    shared,
    summary: {
      leftCount: left.length,
      rightCount: right.length,
      sharedCount: shared.length,
      onlyLeftCount: onlyInLeft.length,
      onlyRightCount: onlyInRight.length,
    },
  };
}
