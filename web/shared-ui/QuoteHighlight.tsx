import type { QuoteSegments } from './quote';

export function QuoteHighlight({ seg, before, after }: { seg: QuoteSegments; before?: string; after?: string }) {
  return (
    <span>
      <span>{before ?? seg.before}</span>
      {seg.hit ? (
        <mark data-testid="quote-highlight" className="rounded bg-amber-200 px-0.5 font-semibold text-slate-900 dark:bg-amber-400 dark:text-slate-950">
          {seg.hit}
        </mark>
      ) : null}
      <span>{after ?? seg.after}</span>
    </span>
  );
}
