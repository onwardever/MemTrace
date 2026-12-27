import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { buildQuoteSegments } from '../../shared-ui/quote';
import { QuoteHighlight } from '../../shared-ui/QuoteHighlight';
import { diffLines } from '../../shared-ui/diff';
import { SegmentedText } from './components/common';
import { ProbePanelView } from './components/ProbePanel';
import { DetailDrawerView } from './components/DetailDrawer';
import { TimelineListView } from './pages/TimelinePage';
import { SearchResultsView, targetForSearchItem } from './pages/SearchPage';
import { SuggestionsView } from './pages/SuggestionsPage';
import { DoctorChecksView } from './pages/SettingsPage';
import { PairingGate } from './App';

describe('XSS-safe highlighters and diff rendering', () => {
  it('renders React <mark> for segments and escapes malicious script strings', () => {
    const html = renderToStaticMarkup(
      <SegmentedText segments={[
        { text: '前缀 <script>alert(1)</script> ', highlight: false },
        { text: '<mark onmouseover="x">危险</mark>', highlight: true },
      ]} />,
    );
    expect(html).toContain('<mark');
    expect(html).toContain('data-testid="search-highlight"');
    expect(html).not.toContain('<script>');
    expect(html).toContain('&lt;script&gt;');
    expect(html).not.toContain('<mark onmouseover=');
  });

  it('shared QuoteHighlight maps UTF-8 byte spans correctly for Chinese text', () => {
    const full = '前缀：星桥网关熔断阈值是 0.8。';
    const start = new TextEncoder().encode('前缀：').length;
    const end = start + new TextEncoder().encode('星桥网关').length;
    const seg = buildQuoteSegments(full, { spanStart: start, spanEnd: end });
    const html = renderToStaticMarkup(<QuoteHighlight seg={seg} />);
    expect(seg.matchedBy).toBe('byte_span');
    expect(html).toContain('>星桥网关</mark>');
  });

  it('diffLines computes additions and deletions', () => {
    const d = diffLines('杭州', '上海');
    expect(d.some((x) => x.type === 'del' && x.text === '杭州')).toBe(true);
    expect(d.some((x) => x.type === 'add' && x.text === '上海')).toBe(true);
  });
});

describe('page views render expected UX elements safely', () => {
  it('TimelineListView renders cards with modality labels', () => {
    const html = renderToStaticMarkup(
      <TimelineListView
        items={[{ id: 'e1', item_kind: 'episode', text: '下周打算去云南徒步', modality: 'planned', created_at: '2026-12-27T10:00:00Z', actor_id: 'local:owner' }]}
        onOpen={() => {}}
      />,
    );
    expect(html).toContain('下周打算去云南徒步');
    expect(html).toContain('计划/打算');
    expect(html).toContain('手动记录');
  });

  it('SearchResultsView highlights matched segments and channel ranks', () => {
    const html = renderToStaticMarkup(
      <SearchResultsView
        results={[{
          uri: 'memtrace://spaces/s/episodes/e1', space_id: 's', item_kind: 'episodic', kind_label: '情景',
          text: '业务失败用错误码字符串表示', segments: [{ text: '业务失败用', highlight: false }, { text: '错误码', highlight: true }, { text: '字符串表示', highlight: false }],
          channel_ranks: { bm25: 1 }, score: 0.04,
        }]}
        elapsedMs={12}
        showChannels
        onToggleChannels={() => {}}
        onOpen={() => {}}
      />,
    );
    expect(html).toContain('找到 1 条相关记忆');
    expect(html).toContain('>错误码</mark>');
    expect(html).toContain('bm25 #1');
  });

  it('targetForSearchItem resolves detail targets correctly', () => {
    expect(targetForSearchItem({ uri: 'memtrace://spaces/s/episodes/abc-1', space_id: 's', item_kind: 'episodic', text: '', segments: [] })).toEqual({ kind: 'episode', id: 'abc-1' });
    expect(targetForSearchItem({ uri: 'u', space_id: 's', item_kind: 'semantic', text: '', segments: [], revision_id: 'rev-9' })).toEqual({ kind: 'semantic', id: 'rev-9' });
    expect(targetForSearchItem({ uri: 'u', space_id: 's', item_kind: 'procedural', text: '', segments: [], procedure_version_id: 'pv-3' })).toEqual({ kind: 'procedural', id: 'pv-3' });
  });

  it('DetailDrawerView shows bitemporal plain-Chinese rows and source <mark>', () => {
    const html = renderToStaticMarkup(
      <DetailDrawerView
        tab="source"
        onTabChange={() => {}}
        detail={{
          kind: 'episode', id: 'e1', text: '我住在杭州', created_at: '2026-12-20T10:00:00Z', occurred_from: '2026-12-20T10:00:00Z',
          evidence: [{ episode_id: 'e1', erased: false, created_at: '2026-12-20T10:00:00Z', span_start: 0, span_end: 9, text: '我住在杭州' }],
        }}
      />,
    );
    expect(html).toContain('业务上生效时间');
    expect(html).toContain('记进库的时间');
    expect(html).toContain('来源证据');
  });

  it('DetailDrawerView history tab renders diff lines', () => {
    const html = renderToStaticMarkup(
      <DetailDrawerView
        tab="history"
        onTabChange={() => {}}
        detail={{
          kind: 'fact', id: 'r1', predicate_id: 'lives_in_city',
          revisions: [
            { revision_id: 'r2', text: '上海', created_at: '2026-06-01T00:00:00Z', status: 'active' },
            { revision_id: 'r1', text: '杭州', created_at: '2026-05-01T00:00:00Z', status: 'superseded' },
          ],
        }}
      />,
    );
    expect(html).toContain('修改历史');
    expect(html).toContain('上海');
    expect(html).toContain('杭州');
  });

  it('SuggestionsView renders conflict side-by-side cards and proposal buttons', () => {
    const html = renderToStaticMarkup(
      <SuggestionsView
        items={[
          { kind: 'conflict', id: 'c1', title: '住址冲突', left_text: '南京', right_text: '武汉' },
          { kind: 'proposal', id: 'p1', title: '候选规则', text: '报销前先核对发票' },
        ]}
        onDecide={() => {}}
      />,
    );
    expect(html).toContain('南京');
    expect(html).toContain('武汉');
    expect(html).toContain('采纳左边');
    expect(html).toContain('报销前先核对发票');
  });

  it('PairingGate renders friendly pairing instructions without secret display', () => {
    const html = renderToStaticMarkup(<PairingGate onSubmitTicket={async () => {}} />);
    expect(html).toContain('连接你的个人记忆库');
    expect(html).toContain('memtrace-personal serve');
  });

  it('ProbePanelView shows channels, budget and exclusion reasons', () => {
    const html = renderToStaticMarkup(
      <ProbePanelView data={{
        query: '测试', tokens: '测 测试 试',
        channels: [{ channel: 'bm25', hits: 1, top: [{ uri: 'u', text: '命中' }] }],
        pack: { pack_id: 'p', used_tokens: 120, budget_tokens: 500, partial: false, warnings: [], text: '', trace_items: [{ id: '1234567890', included: false, exclude_reason: 'over_budget', section: 'facts' }] },
      }} />,
    );
    expect(html).toContain('bm25');
    expect(html).toContain('120 / 500');
    expect(html).toContain('未入选：over_budget');
  });

  it('DoctorChecksView renders status pills', () => {
    const html = renderToStaticMarkup(<DoctorChecksView checks={[{ name: '完整性', status: 'ok', detail: 'quick_check ok' }]} />);
    expect(html).toContain('正常');
    expect(html).toContain('quick_check ok');
  });
});

describe('security static guardrails', () => {
  it('no dangerouslySetInnerHTML or direct innerHTML assignment in product code', () => {
    const needle = ['dangerously', 'SetInnerHTML'].join('');
    const innerAssign = ['.innerHTML', ' ='].join('');
    const sources = import.meta.glob(['./**/*.ts', './**/*.tsx', '../../shared-ui/**/*.ts', '../../shared-ui/**/*.tsx'], { query: '?raw', import: 'default', eager: true }) as Record<string, string>;
    let checked = 0;
    for (const [filePath, content] of Object.entries(sources)) {
      if (filePath.includes('.test.')) continue;
      checked++;
      expect(content.includes(needle), `forbidden innerHTML sink in ${filePath}`).toBe(false);
      expect(content.includes(innerAssign), `forbidden innerHTML assignment in ${filePath}`).toBe(false);
    }
    expect(checked).toBeGreaterThanOrEqual(12);
  });
});
