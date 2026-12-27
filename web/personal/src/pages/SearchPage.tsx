import { useState } from 'react';
import { apiErrorText, runProbe, searchMemories } from '../api';
import { formatDateTime } from '../format';
import type { ProbeData, SearchResultItem } from '../types';
import type { DetailTarget } from '../components/DetailDrawer';
import { ChannelChips, KindBadge, SegmentedText, StatusBadge } from '../components/common';
import { ProbePanelView } from '../components/ProbePanel';

export function targetForSearchItem(item: SearchResultItem): DetailTarget {
  const lastSeg = item.uri ? item.uri.split('/').filter(Boolean).pop() : undefined;
  if (item.item_kind === 'episodic') return lastSeg ? { kind: 'episode', id: lastSeg } : null;
  if (item.item_kind === 'semantic' || item.item_kind === 'observation') {
    return item.revision_id ? { kind: 'semantic', id: item.revision_id } : (lastSeg ? { kind: 'semantic', id: lastSeg } : null);
  }
  if (item.item_kind === 'procedural') {
    return item.procedure_version_id ? { kind: 'procedural', id: item.procedure_version_id } : (lastSeg ? { kind: 'procedural', id: lastSeg } : null);
  }
  return lastSeg ? { kind: 'episode', id: lastSeg } : null;
}

export function SearchResultsView({
  results,
  elapsedMs,
  showChannels,
  onToggleChannels,
  onOpen,
}: {
  results: SearchResultItem[];
  elapsedMs: number;
  showChannels: boolean;
  onToggleChannels: (v: boolean) => void;
  onOpen: (t: DetailTarget) => void;
}) {
  return (
    <div className="space-y-3" data-testid="search-results">
      <div className="flex flex-wrap items-center justify-between text-xs text-slate-500 dark:text-slate-400">
        <span>找到 {results.length} 条相关记忆（{(elapsedMs / 1000).toFixed(3)}s）</span>
        <label className="inline-flex items-center gap-1.5 cursor-pointer">
          <input type="checkbox" checked={showChannels} onChange={(e) => onToggleChannels(e.target.checked)} />
          显示通道命中解释
        </label>
      </div>
      {results.map((item, idx) => {
        const t = targetForSearchItem(item);
        return (
          <article key={item.uri || idx} className="card p-4" data-testid="search-result-card">
            <div className="mb-2 flex flex-wrap items-center gap-2">
              <span className="font-mono text-xs text-slate-400">#{idx + 1}</span>
              <KindBadge label={item.kind_label || item.item_kind} kind={item.item_kind} />
              {item.status && item.status !== 'active' ? <StatusBadge status={item.status} /> : null}
              {item.score !== undefined ? <span className="font-mono text-xs text-slate-400">得分 {item.score.toFixed(3)}</span> : null}
              <span className="ml-auto">{showChannels ? <ChannelChips ranks={item.channel_ranks} /> : null}</span>
            </div>
            <div className="text-sm leading-relaxed text-slate-900 dark:text-slate-100">
              <SegmentedText segments={item.segments} fallback={item.text} />
            </div>
            <div className="mt-3 flex flex-wrap items-center justify-between text-xs text-slate-500 dark:text-slate-400">
              <span>
                来源{item.source_created_at ? `：${formatDateTime(item.source_created_at)}` : ''}
                {item.confidence !== undefined ? ` · 置信 ${item.confidence.toFixed(2)}` : ''}
              </span>
              {t ? <button type="button" className="text-indigo-600 hover:underline dark:text-indigo-400" onClick={() => onOpen(t)}>查看完整来源与历史 →</button> : null}
            </div>
          </article>
        );
      })}
    </div>
  );
}

export function SearchPage({ onOpenDetail, spaceId, onClearSpace }: { onOpenDetail: (t: DetailTarget) => void; spaceId?: string; onClearSpace?: () => void }) {
  const [query, setQuery] = useState('');
  const [types, setTypes] = useState<string[]>(['fact', 'episode']);
  const [includeDisputed, setIncludeDisputed] = useState(false);
  const [showChannels, setShowChannels] = useState(true);
  const [results, setResults] = useState<SearchResultItem[]>([]);
  const [elapsedMs, setElapsedMs] = useState(0);
  const [searched, setSearched] = useState(false);
  const [loading, setLoading] = useState(false);
  const [err, setErr] = useState('');
  const [probeOpen, setProbeOpen] = useState(false);
  const [probe, setProbe] = useState<ProbeData | null>(null);
  const [probeLoading, setProbeLoading] = useState(false);

  function toggleType(t: string) {
    setTypes((prev) => (prev.includes(t) ? prev.filter((x) => x !== t) : [...prev, t]));
  }

  async function runSearch() {
    if (!query.trim()) return;
    setLoading(true);
    setErr('');
    try {
      const r = await searchMemories({ query: query.trim(), types, include_disputed: includeDisputed, top_k: 20, ...(spaceId ? { space_id: spaceId } : {}) });
      setResults(r.results);
      setElapsedMs(r.elapsed_ms);
      setSearched(true);
    } catch (e) {
      setErr(apiErrorText(e));
    } finally {
      setLoading(false);
    }
  }

  async function toggleProbe() {
    const next = !probeOpen;
    setProbeOpen(next);
    if (next && query.trim()) {
      setProbeLoading(true);
      try {
        setProbe(await runProbe({ query: query.trim(), token_budget: 2000 }));
      } catch (e) {
        setErr(apiErrorText(e));
      } finally {
        setProbeLoading(false);
      }
    }
  }

  return (
    <div className="space-y-4">
      {spaceId ? (
        <div className="flex items-center justify-between rounded-lg bg-indigo-50 px-3 py-2 text-xs text-indigo-700 dark:bg-indigo-950 dark:text-indigo-200">
          <span>当前仅在选定空间内搜索（不影响其他空间数据）</span>
          {onClearSpace ? <button type="button" className="underline" onClick={onClearSpace}>清除空间筛选</button> : null}
        </div>
      ) : null}
      <section className="card p-4">
        <div className="flex gap-2">
          <input
            className="input"
            placeholder="搜索你的记忆：比如「我的订单错误码规范是什么？」"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => { if (e.key === 'Enter') void runSearch(); }}
            autoFocus
          />
          <button type="button" className="btn-primary shrink-0" disabled={loading || !query.trim()} onClick={runSearch}>
            {loading ? '检索中…' : '搜索'}
          </button>
        </div>
        <div className="mt-3 flex flex-wrap items-center gap-4 text-xs text-slate-600 dark:text-slate-300">
          <span className="text-slate-400">类型:</span>
          {[['fact', '事实'], ['episode', '情景'], ['skill', '技能']].map(([k, label]) => (
            <label key={k} className="inline-flex items-center gap-1 cursor-pointer">
              <input type="checkbox" checked={types.includes(k)} onChange={() => toggleType(k)} /> {label}
            </label>
          ))}
          <label className="inline-flex items-center gap-1 cursor-pointer ml-auto">
            <input type="checkbox" checked={includeDisputed} onChange={(e) => setIncludeDisputed(e.target.checked)} /> 包含争议条目
          </label>
        </div>
      </section>

      {err ? <div className="rounded-lg bg-rose-50 p-3 text-sm text-rose-700 dark:bg-rose-950 dark:text-rose-200">{err}</div> : null}

      {searched ? (
        <div className="flex items-center justify-between">
          <div />
          <button type="button" className="text-xs text-indigo-600 hover:underline dark:text-indigo-400" onClick={toggleProbe}>
            {probeOpen ? '收起探针调试 ▴' : '为什么没搜到？展开探针调试 ▾'}
          </button>
        </div>
      ) : null}

      {probeOpen ? (probeLoading ? <div className="card p-4 text-xs text-slate-400">探针运行中…</div> : probe ? <ProbePanelView data={probe} /> : null) : null}

      {searched && !loading && results.length === 0 && !probeOpen ? (
        <div className="card p-6 text-center text-sm text-slate-500">
          没有找到匹配的记忆。试试缩短关键词，或点击上方「展开探针调试」查看各召回通道情况。
        </div>
      ) : null}

      <SearchResultsView results={results} elapsedMs={elapsedMs} showChannels={showChannels} onToggleChannels={setShowChannels} onOpen={onOpenDetail} />
    </div>
  );
}
