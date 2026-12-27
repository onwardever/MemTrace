import { describe, expect, it } from 'vitest';
import { buildToolInput, defaultLabParams, ranksForItem, searchToLabParams, summarizeTrace } from './labCore';
import type { TraceData } from '../api/types';

describe('ContextPack lab input builder', () => {
  it('uses space_ids (not space_id) and passes channels/top_k for context mode', () => {
    const p = { ...defaultLabParams(), query: '住在哪里？' };
    const input = buildToolInput(p, 'space-123');
    expect(input.space_ids).toEqual(['space-123']);
    expect(input.space_id).toBeUndefined();
    expect(input.channels).toEqual(['bm25', 'dense', 'time', 'graph']);
    expect(input.top_k).toBe(20);
    expect(input.token_budget).toBe(2000);
    expect(input.as_of).toBeUndefined();
  });

  it('excludes tool_manifest in recall mode and includes it in context mode', () => {
    const p = { ...defaultLabParams(), query: 'test', toolManifestText: '[{"name":"search_orders"}]' };
    const ctxInput = buildToolInput(p, 's1');
    expect(ctxInput.tool_manifest).toEqual([{ name: 'search_orders' }]);

    const recInput = buildToolInput({ ...p, mode: 'recall' }, 's1');
    expect(recInput.tool_manifest).toBeUndefined();
    expect(recInput.explain).toBe(true);
  });

  it('builds as_of with only provided fields and converts local time to ISO', () => {
    const p = {
      ...defaultLabParams(),
      query: 't',
      asOfEnabled: true,
      validAtLocal: '2026-11-01T00:00',
      knownAtLocal: '',
    };
    const input = buildToolInput(p, 's1');
    const asOf = input.as_of as Record<string, string>;
    expect(asOf.valid_at).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/);
    expect(asOf.known_at).toBeUndefined();
  });

  it('never silently falls back to space_ids when mount is selected but missing id', () => {
    const p = { ...defaultLabParams(), query: 't', mountKind: 'mount_id' as const, mountId: '' };
    expect(() => buildToolInput(p, 's1')).toThrow(/mount_id/);
  });

  it('throws validation error for empty channels or empty query', () => {
    expect(() => buildToolInput({ ...defaultLabParams(), query: '  ' }, 's1')).toThrow();
    expect(() => buildToolInput({ ...defaultLabParams(), query: 'ok', channels: [] }, 's1')).toThrow();
  });

  it('round-trips params through URL search params', () => {
    const p = { ...defaultLabParams(), query: '住在哪里', channels: ['bm25' as const], tokenBudget: 1200, includeDisputed: true };
    const sp = new URLSearchParams(`mode=recall&${new URLSearchParams({ q: p.query, channels: 'bm25', budget: '1200', include_disputed: '1' })}`);
    const parsed = searchToLabParams(sp);
    expect(parsed.query).toBe('住在哪里');
    expect(parsed.channels).toEqual(['bm25']);
    expect(parsed.tokenBudget).toBe(1200);
    expect(parsed.includeDisputed).toBe(true);
  });
});

describe('trace summary and rank correlation', () => {
  it('summarizes included/excluded and groups exclude_reason', () => {
    const trace: TraceData = {
      items: [
        { id: '1', uri: 'u1', included: true },
        { id: '2', uri: 'u2', included: false, exclude_reason: 'over_budget' },
        { id: '3', uri: 'u3', included: false, exclude_reason: 'over_budget' },
        { id: '4', uri: 'u4', included: false },
      ],
    };
    const s = summarizeTrace(trace)!;
    expect(s.includedCount).toBe(1);
    expect(s.excludedCount).toBe(3);
    expect(s.byReason).toEqual({ over_budget: 2, filtered: 1 });
  });

  it('correlates channel_ranks for context items from trace channels', () => {
    const trace: TraceData = { items: [{ uri: 'u1', included: true, channels: { bm25: 2, dense: 1 } }] };
    const item = { uri: 'u1', space_id: 's', item_kind: 'semantic', text: 'x' };
    expect(ranksForItem(item, trace)).toEqual({ bm25: 2, dense: 1 });
  });
});
