import { useCallback, useEffect, useState } from 'react';
import { apiErrorText, fetchSpaces, fetchTimeline, rememberText } from '../api';
import { actorLabel, formatDateTime, formatRelativeTime, sourceLabel } from '../format';
import type { SpaceInfo, TimelineItem } from '../types';
import type { DetailTarget } from '../components/DetailDrawer';
import { KindBadge, ModalityBadge, StatusBadge } from '../components/common';

export function groupByDate(items: TimelineItem[]): { date: string; items: TimelineItem[] }[] {
  const map = new Map<string, TimelineItem[]>();
  for (const it of items) {
    const raw = it.created_at || '';
    const key = raw.length >= 10 ? raw.slice(0, 10) : '未知日期';
    const arr = map.get(key) ?? [];
    arr.push(it);
    map.set(key, arr);
  }
  return Array.from(map.entries()).map(([date, list]) => ({ date, items: list }));
}

export function TimelineListView({ items, onOpen }: { items: TimelineItem[]; onOpen: (t: DetailTarget) => void }) {
  const groups = groupByDate(items);
  return (
    <div className="space-y-5" data-testid="timeline-list">
      {groups.map((g) => (
        <div key={g.date}>
          <div className="mb-2 text-xs font-semibold text-slate-500 dark:text-slate-400">{g.date}</div>
          <div className="space-y-2.5">
            {g.items.map((it) => (
              <button
                key={`${it.item_kind}-${it.id}`}
                type="button"
                onClick={() => onOpen({ kind: it.item_kind, id: it.id })}
                className="card block w-full p-4 text-left transition hover:border-indigo-300 hover:shadow-md dark:hover:border-indigo-700"
              >
                <div className="mb-2 flex flex-wrap items-center gap-2">
                  <KindBadge label={it.kind_label || (it.item_kind === 'semantic' ? '事实' : '情景')} kind={it.item_kind} />
                  <ModalityBadge modality={it.modality} />
                  {it.status && it.status !== 'recorded' ? <StatusBadge status={it.status} /> : null}
                  <span className="ml-auto text-xs text-slate-400">{formatRelativeTime(it.created_at)}</span>
                </div>
                <div className="whitespace-pre-wrap break-words text-sm leading-relaxed text-slate-800 dark:text-slate-100">{it.text}</div>
                <div className="mt-2.5 flex flex-wrap items-center justify-between text-xs text-slate-500 dark:text-slate-400">
                  <span>来源：{sourceLabel(it.source_kind, it.trust_tier)} · 写入：{actorLabel(it.actor_id)}</span>
                  <span>{formatDateTime(it.created_at)}</span>
                </div>
              </button>
            ))}
          </div>
        </div>
      ))}
    </div>
  );
}

export function TimelinePage({
  onOpenDetail,
  onChanged,
  readOnly,
  spaceFilter,
  onSpaceFilterChange,
}: {
  onOpenDetail: (t: DetailTarget) => void;
  onChanged: () => void;
  readOnly: boolean;
  spaceFilter?: string;
  onSpaceFilterChange?: (v: string) => void;
}) {
  const [internalSpace, setInternalSpace] = useState('');
  const effSpace = spaceFilter !== undefined ? spaceFilter : internalSpace;
  const [spaces, setSpaces] = useState<SpaceInfo[]>([]);
  const [content, setContent] = useState('');
  const [items, setItems] = useState<TimelineItem[]>([]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [filter, setFilter] = useState('all');
  const [loading, setLoading] = useState(false);
  const [msg, setMsg] = useState('');
  const [warn, setWarn] = useState('');
  const [err, setErr] = useState('');

  const load = useCallback(async (cursor?: string) => {
    setLoading(true);
    setErr('');
    try {
      const r = await fetchTimeline({ kind: filter, cursor, limit: 30, space_id: effSpace || undefined });
      setItems((prev) => (cursor ? [...prev, ...r.items] : r.items));
      setNextCursor(r.next_cursor ?? null);
    } catch (e) {
      setErr(apiErrorText(e));
    } finally {
      setLoading(false);
    }
  }, [filter, effSpace]);

  useEffect(() => { void load(); }, [load]);
  useEffect(() => {
    let alive = true;
    fetchSpaces().then((r) => { if (alive) setSpaces(r.spaces); }).catch(() => {});
    return () => { alive = false; };
  }, []);

  async function save() {
    if (!content.trim() || readOnly) return;
    setErr(''); setMsg(''); setWarn('');
    try {
      const r = await rememberText({ kind: 'episode', content: content.trim() });
      setContent('');
      if (r.warnings && r.warnings.length > 0) setWarn(r.warnings.join('；'));
      else setMsg('已记住这条内容');
      await load();
      onChanged();
    } catch (e) {
      setErr(apiErrorText(e));
    }
  }

  return (
    <div className="space-y-5">
      <section className="card p-4">
        <div className="flex items-center justify-between">
          <h2 className="text-sm font-semibold">快速记录</h2>
          <span className="text-xs text-slate-400">快捷键 Ctrl / ⌘ + Enter 保存</span>
        </div>
        <textarea
          className="input mt-3"
          rows={3}
          placeholder="记下一条偏好、项目决定、排障经验……（检测到疑似密钥会自动脱敏提示）"
          value={content}
          disabled={readOnly}
          onChange={(e) => setContent(e.target.value)}
          onKeyDown={(e) => { if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') void save(); }}
        />
        <div className="mt-3 flex items-center justify-between">
          <div className="text-xs">
            {warn ? <span className="text-amber-700 dark:text-amber-300">脱敏提示：{warn}</span> : null}
            {msg ? <span className="text-emerald-600 dark:text-emerald-400">{msg}</span> : null}
          </div>
          <button type="button" className="btn-primary" disabled={!content.trim() || readOnly} onClick={save}>
            记下来
          </button>
        </div>
      </section>

      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap gap-2">
          {[['all', '全部'], ['episode', '情景记录'], ['fact', '语义事实'], ['rule', '程序规则']].map(([k, label]) => (
            <button
              key={k}
              type="button"
              onClick={() => setFilter(k)}
              className={`chip px-3 py-1 text-xs ${filter === k ? 'bg-indigo-600 text-white' : 'bg-white text-slate-600 border border-slate-200 dark:bg-slate-900 dark:text-slate-300 dark:border-slate-700'}`}
            >
              {label}
            </button>
          ))}
        </div>
        <div className="flex items-center gap-2">
          {spaces.length > 0 ? (
            <select
              className="input w-auto py-1 text-xs"
              value={effSpace}
              aria-label="按空间筛选时间线"
              data-testid="timeline-space-filter"
              onChange={(e) => { setInternalSpace(e.target.value); onSpaceFilterChange?.(e.target.value); }}
            >
              <option value="">全部空间</option>
              {spaces.map((s) => <option key={s.space_id} value={s.space_id}>{s.name}</option>)}
            </select>
          ) : null}
          <button type="button" className="btn-secondary text-xs" onClick={() => void load()}>刷新</button>
        </div>
      </div>

      {err ? <div className="rounded-lg bg-rose-50 p-3 text-sm text-rose-700 dark:bg-rose-950 dark:text-rose-200">{err}</div> : null}
      {!loading && items.length === 0 ? (
        <div className="card p-10 text-center text-sm text-slate-500">还没有记忆。在上方快速记录第一条，或者让你的 AI 工具通过 MCP 写入。</div>
      ) : null}
      <TimelineListView items={items} onOpen={onOpenDetail} />
      {nextCursor ? (
        <div className="text-center">
          <button type="button" className="btn-secondary" disabled={loading} onClick={() => void load(nextCursor)}>加载更早的记忆</button>
        </div>
      ) : null}
    </div>
  );
}
