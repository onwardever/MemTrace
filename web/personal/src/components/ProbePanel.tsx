import type { ProbeData } from '../types';

export function ProbePanelView({ data }: { data: ProbeData }) {
  const used = data.pack.used_tokens || 0;
  const budget = data.pack.budget_tokens || 1;
  const pct = Math.min(100, Math.round((used / Math.max(budget, 1)) * 100));
  const tokens = data.tokens ? data.tokens.split(/\s+/).filter(Boolean) : [];

  return (
    <div className="space-y-4 text-sm" data-testid="probe-panel">
      <div className="card p-3">
        <div className="text-xs font-semibold text-slate-500 dark:text-slate-400">预分词结果（与检索索引同源）</div>
        <div className="mt-2 flex flex-wrap gap-1">
          {tokens.slice(0, 40).map((t, i) => (
            <span key={`${t}-${i}`} className="chip bg-slate-100 font-mono text-[11px] text-slate-700 dark:bg-slate-800 dark:text-slate-200">{t}</span>
          ))}
        </div>
      </div>

      <div className="card p-3">
        <div className="text-xs font-semibold text-slate-500 dark:text-slate-400">各召回通道独立命中（点开看为什么没搜到）</div>
        <div className="mt-3 grid grid-cols-1 gap-3 md:grid-cols-2">
          {data.channels.map((c) => (
            <div key={c.channel} className="rounded-lg border border-slate-200 p-2.5 dark:border-slate-800">
              <div className="flex items-center justify-between text-xs font-semibold">
                <span className="font-mono uppercase text-indigo-600 dark:text-indigo-400">{c.channel}</span>
                <span className="text-slate-500">{c.hits} 条命中</span>
              </div>
              <ul className="mt-2 space-y-1.5">
                {c.top.length === 0 ? <li className="text-xs text-slate-400">该通道无命中</li> : null}
                {c.top.map((t, i) => (
                  <li key={i} className="text-xs text-slate-600 dark:text-slate-300">
                    <span className="mr-1 font-mono text-slate-400">#{i + 1}</span>{t.text}
                  </li>
                ))}
              </ul>
            </div>
          ))}
        </div>
      </div>

      <div className="card p-3">
        <div className="flex items-center justify-between text-xs font-semibold text-slate-600 dark:text-slate-300">
          <span>ContextPack 预算装箱</span>
          <span>已用 {used} / {budget} tokens {data.pack.partial ? '（预算已满，部分候选未入选）' : ''}</span>
        </div>
        <div className="mt-2 h-2 w-full overflow-hidden rounded-full bg-slate-200 dark:bg-slate-800">
          <div className="h-full bg-indigo-500" style={{ width: `${pct}%` }} />
        </div>
        {data.pack.warnings.length > 0 ? (
          <ul className="mt-2 list-disc space-y-1 pl-4 text-xs text-amber-700 dark:text-amber-300">
            {data.pack.warnings.map((w, i) => <li key={i}>{w}</li>)}
          </ul>
        ) : null}
        <div className="mt-3 max-h-56 space-y-1 overflow-auto">
          {data.pack.trace_items.map((it, i) => (
            <div key={i} className="flex items-start justify-between gap-2 rounded border border-slate-100 px-2 py-1 text-xs dark:border-slate-800">
              <div className="min-w-0 flex-1">
                <span className="mr-2 text-slate-500">{it.section || it.item_kind}</span>
                <span className="font-mono text-[11px] text-slate-400">{it.id.slice(0, 8)}</span>
              </div>
              <div className="flex shrink-0 items-center gap-2">
                <span className={`chip ${it.included ? 'bg-emerald-100 text-emerald-700 dark:bg-emerald-900/40 dark:text-emerald-300' : 'bg-rose-100 text-rose-700 dark:bg-rose-900/40 dark:text-rose-300'}`}>
                  {it.included ? '已入选' : `未入选：${it.exclude_reason || 'excluded'}`}
                </span>
              </div>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}

