export interface TextSegment {
  text: string;
  highlight: boolean;
}

export function normalizeSegments(raw: unknown): TextSegment[] {
  if (!Array.isArray(raw)) return [];
  const out: TextSegment[] = [];
  for (const item of raw) {
    if (item && typeof item === 'object') {
      const t = (item as Record<string, unknown>).text;
      const h = (item as Record<string, unknown>).highlight;
      if (typeof t === 'string' && t.length > 0) {
        out.push({ text: t, highlight: h === true });
      }
    }
  }
  return out;
}

export function segmentsText(segs: TextSegment[]): string {
  return segs.map((s) => s.text).join('');
}
