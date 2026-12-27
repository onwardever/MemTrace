import { useCallback, useEffect, useState } from 'react';
import { apiErrorText, decideSuggestion, fetchSuggestions } from '../api';
import type { SuggestionItem } from '../types';
import { EmptyState } from '../components/common';

export function SuggestionsView({
  items,
  onDecide,
  busyId,
}: {
  items: SuggestionItem[];
  onDecide: (item: SuggestionItem, action: string, extra?: Record<string, unknown>) => void;
  busyId?: string | null;
}) {
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editText, setEditText] = useState('');

  if (items.length === 0) {
    return <EmptyState title="目前没有待处理的整理建议" hint="当不同来源的记忆发生冲突或发现重复条目时，会在这里给你对比卡片。" />;
  }

  return (
    <div className="space-y-4" data-testid="suggestions-list">
      {items.map((it) => {
        const busy = busyId === it.id;
        return (
          <div key={it.id} className="card p-4" data-testid={`suggestion-${it.kind}`}>
            <div className="flex items-center justify-between">
              <h3 className="text-sm font-semibold text-slate-900 dark:text-slate-100">{it.title}</h3>
              <span className={`chip ${it.kind === 'conflict' ? 'bg-amber-100 text-amber-800 dark:bg-amber-900/40 dark:text-amber-200' : 'bg-indigo-100 text-indigo-700 dark:bg-indigo-900/40 dark:text-indigo-200'}`}>
                {it.kind === 'conflict' ? '事实冲突' : '整理提案'}
              </span>
            </div>
            {it.subtitle ? <p className="mt-1 text-xs text-slate-400">{it.subtitle}</p> : null}

            {it.kind === 'conflict' ? (
              <div className="mt-3 grid grid-cols-1 gap-3 md:grid-cols-2">
                <div className="rounded-lg border border-indigo-200 bg-indigo-50/40 p-3 dark:border-indigo-900 dark:bg-indigo-950/20">
                  <div className="text-xs font-medium text-indigo-700 dark:text-indigo-300">{it.left_label || '说法 A'}</div>
                  <div className="mt-1.5 text-sm text-slate-900 dark:text-slate-100">{it.left_text}</div>
                </div>
                <div className="rounded-lg border border-slate-200 bg-slate-50/60 p-3 dark:border-slate-800 dark:bg-slate-950/40">
                  <div className="text-xs font-medium text-slate-600 dark:text-slate-300">{it.right_label || '说法 B'}</div>
                  <div className="mt-1.5 text-sm text-slate-900 dark:text-slate-100">{it.right_text}</div>
                </div>
              </div>
            ) : (
              <div className="mt-3 rounded-lg bg-slate-50 p-3 text-sm text-slate-800 dark:bg-slate-950 dark:text-slate-100">{it.text}</div>
            )}

            {editingId === it.id ? (
              <div className="mt-3 rounded-lg border border-slate-200 p-3 dark:border-slate-700">
                <input className="input" placeholder="输入核实后的统一表述…" value={editText} onChange={(e) => setEditText(e.target.value)} />
                <div className="mt-2 flex gap-2">
                  <button type="button" className="btn-primary text-xs" disabled={busy || !editText.trim()} onClick={() => { onDecide(it, 'merge', { edited_content: editText.trim() }); setEditingId(null); }}>确认改写</button>
                  <button type="button" className="btn-secondary text-xs" onClick={() => setEditingId(null)}>取消</button>
                </div>
              </div>
            ) : (
              <div className="mt-3 flex flex-wrap gap-2">
                {it.kind === 'conflict' ? (
                  <>
                    <button type="button" className="btn-primary text-xs" disabled={busy} onClick={() => onDecide(it, 'accept_left')}>采纳左边（新说法）</button>
                    <button type="button" className="btn-secondary text-xs" disabled={busy} onClick={() => onDecide(it, 'accept_right')}>采纳右边（现有）</button>
                    <button type="button" className="btn-secondary text-xs" disabled={busy} onClick={() => { setEditingId(it.id); setEditText(it.left_text || ''); }}>合并改写…</button>
                    <button type="button" className="btn-secondary text-xs" disabled={busy} onClick={() => onDecide(it, 'defer')}>暂不处理</button>
                  </>
                ) : (
                  <>
                    <button type="button" className="btn-primary text-xs" disabled={busy} onClick={() => onDecide(it, 'approve')}>采纳建议</button>
                    <button type="button" className="btn-secondary text-xs" disabled={busy} onClick={() => onDecide(it, 'reject')}>忽略</button>
                  </>
                )}
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
}

export function SuggestionsPage({ onChanged }: { onChanged: () => void }) {
  const [items, setItems] = useState<SuggestionItem[]>([]);
  const [loading, setLoading] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [err, setErr] = useState('');
  const [toast, setToast] = useState('');

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const r = await fetchSuggestions();
      setItems(r.items);
    } catch (e) {
      setErr(apiErrorText(e));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => { void load(); }, [load]);

  async function handleDecide(it: SuggestionItem, action: string, extra?: Record<string, unknown>) {
    setBusyId(it.id);
    setErr('');
    try {
      await decideSuggestion({ kind: it.kind, id: it.id, action, ...extra });
      setToast(action === 'defer' ? '已保留原状' : '已处理该建议');
      await load();
      onChanged();
    } catch (e) {
      setErr(apiErrorText(e));
    } finally {
      setBusyId(null);
    }
  }

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <p className="text-sm text-slate-500 dark:text-slate-400">冲突与整理建议默认只在确认后才会修改主记忆库。</p>
        <button type="button" className="btn-secondary text-xs" disabled={loading} onClick={() => void load()}>刷新</button>
      </div>
      {err ? <div className="rounded-lg bg-rose-50 p-3 text-xs text-rose-700">{err}</div> : null}
      {toast ? <div className="rounded-lg bg-emerald-50 p-2.5 text-xs text-emerald-700 dark:bg-emerald-950 dark:text-emerald-300">{toast}</div> : null}
      <SuggestionsView items={items} onDecide={handleDecide} busyId={busyId} />
    </div>
  );
}
