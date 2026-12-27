import type { ReactNode } from 'react';
import { normalizeSegments, type TextSegment } from '../../../shared-ui/highlight';
import { modalityLabel, statusLabel } from '../format';

export function SegmentedText({ segments, fallback }: { segments?: TextSegment[]; fallback?: string }) {
  const segs = segments && segments.length > 0 ? segments : normalizeSegments([{ text: fallback ?? '', highlight: false }]);
  return (
    <span>
      {segs.map((s, i) =>
        s.highlight ? (
          <mark key={i} className="rounded bg-amber-200 px-0.5 text-slate-900 dark:bg-amber-400" data-testid="search-highlight">
            {s.text}
          </mark>
        ) : (
          <span key={i}>{s.text}</span>
        ),
      )}
    </span>
  );
}

export function KindBadge({ label, kind }: { label?: string; kind?: string }) {
  const cls = kind === 'semantic'
    ? 'bg-indigo-50 text-indigo-700 dark:bg-indigo-950 dark:text-indigo-300'
    : kind === 'procedural'
      ? 'bg-emerald-50 text-emerald-700 dark:bg-emerald-950 dark:text-emerald-300'
      : 'bg-sky-50 text-sky-700 dark:bg-sky-950 dark:text-sky-300';
  return <span className={`chip ${cls}`}>{label || kind || '记忆'}</span>;
}

export function StatusBadge({ status }: { status?: string | null }) {
  if (!status) return null;
  const cls = status === 'contested' || status === 'disputed'
    ? 'bg-amber-100 text-amber-800 dark:bg-amber-900/50 dark:text-amber-200'
    : status === 'active' || status === 'committed' || status === 'applied'
      ? 'bg-emerald-100 text-emerald-800 dark:bg-emerald-900/40 dark:text-emerald-200'
      : 'bg-slate-100 text-slate-600 dark:bg-slate-800 dark:text-slate-300';
  return <span className={`chip ${cls}`} data-testid="status-badge">{statusLabel(status)}</span>;
}

export function ModalityBadge({ modality }: { modality?: string | null }) {
  if (!modality || modality === 'actual') return null;
  const warn = modality === 'planned' || modality === 'hypothetical';
  return (
    <span className={`chip ${warn ? 'bg-purple-100 text-purple-700 dark:bg-purple-900/40 dark:text-purple-200' : 'bg-slate-100 text-slate-600 dark:bg-slate-800 dark:text-slate-300'}`}>
      {modalityLabel(modality)}
    </span>
  );
}

export function ChannelChips({ ranks }: { ranks?: Record<string, number> }) {
  if (!ranks || Object.keys(ranks).length === 0) return null;
  const keys = Object.keys(ranks).sort();
  return (
    <span className="inline-flex flex-wrap gap-1" data-testid="channel-chips">
      {keys.map((k) => (
        <span key={k} className="chip bg-cyan-50 font-mono text-[11px] text-cyan-700 dark:bg-cyan-950 dark:text-cyan-300">
          {k} #{ranks[k]}
        </span>
      ))}
    </span>
  );
}

export function EmptyState({ title, hint, action }: { title: string; hint?: string; action?: ReactNode }) {
  return (
    <div className="card flex flex-col items-center justify-center px-6 py-12 text-center">
      <div className="text-base font-medium text-slate-700 dark:text-slate-200">{title}</div>
      {hint ? <p className="mt-2 max-w-md text-sm text-slate-500 dark:text-slate-400">{hint}</p> : null}
      {action ? <div className="mt-4">{action}</div> : null}
    </div>
  );
}
