export interface JsonTokenSpan {
  text: string;
  cls: string;
}

export function tokenizeJsonForDisplay(text: string): JsonTokenSpan[] {
  const plainCls = 'text-slate-700 dark:text-slate-200';
  if (text.length > 200_000) return [{ text: text.slice(0, 200_000), cls: plainCls }];
  const re = /("(?:\\.|[^"\\])*")(\s*:)?|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|\b(true|false|null)\b/g;
  const out: JsonTokenSpan[] = [];
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    if (m.index > last) out.push({ text: text.slice(last, m.index), cls: plainCls });
    if (m[1] !== undefined) {
      out.push({ text: m[1], cls: m[2] !== undefined ? 'text-sky-700 dark:text-sky-300' : 'text-emerald-700 dark:text-emerald-300' });
      if (m[2] !== undefined) out.push({ text: m[2], cls: plainCls });
    } else if (m[3] !== undefined) {
      out.push({ text: m[3], cls: 'text-amber-700 dark:text-amber-300' });
    } else if (m[4] !== undefined) {
      out.push({ text: m[4], cls: 'text-rose-600 dark:text-rose-300' });
    }
    last = re.lastIndex;
  }
  if (last < text.length) out.push({ text: text.slice(last), cls: plainCls });
  return out;
}

export function JsonCode({ text }: { text: string }) {
  const tokens = tokenizeJsonForDisplay(text);
  return (
    <pre className="max-h-80 overflow-auto rounded-lg bg-slate-50 p-3 font-mono text-xs leading-relaxed dark:bg-slate-950" data-testid="json-code">
      {tokens.map((t, i) => (
        <span key={i} className={t.cls}>{t.text}</span>
      ))}
    </pre>
  );
}
