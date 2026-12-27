export interface QuoteSegments {
  before: string;
  hit: string;
  after: string;
  matchedBy: 'byte_span' | 'text_search' | 'none';
}

export function buildQuoteSegments(
  fullText: string,
  opts: { spanStart?: number | null; spanEnd?: number | null; quote?: string | null },
): QuoteSegments {
  const { spanStart, spanEnd, quote } = opts;
  const cleanQuote = quote && quote.length > 0 ? quote : null;
  const fallbackByQuote = (): QuoteSegments | null => {
    if (!cleanQuote) return null;
    const idx = fullText.indexOf(cleanQuote);
    if (idx < 0) return null;
    return {
      before: fullText.slice(0, idx),
      hit: fullText.slice(idx, idx + cleanQuote.length),
      after: fullText.slice(idx + cleanQuote.length),
      matchedBy: 'text_search',
    };
  };

  if (spanStart !== null && spanStart !== undefined && spanEnd !== null && spanEnd !== undefined && spanEnd > spanStart && spanStart >= 0) {
    const bytes = new TextEncoder().encode(fullText);
    if (spanEnd <= bytes.length) {
      const before = new TextDecoder('utf-8', { fatal: false }).decode(bytes.subarray(0, spanStart));
      const hit = new TextDecoder('utf-8', { fatal: false }).decode(bytes.subarray(spanStart, spanEnd));
      const after = new TextDecoder('utf-8', { fatal: false }).decode(bytes.subarray(spanEnd));
      const brokenBoundary = hit.includes('�') || before.endsWith('�') || after.startsWith('�');
      const mismatchQuote = cleanQuote !== null && !hit.includes(cleanQuote);
      if (brokenBoundary || mismatchQuote) {
        const fb = fallbackByQuote();
        if (fb) return fb;
      }
      return { before, hit, after, matchedBy: 'byte_span' };
    }
  }

  const fb = fallbackByQuote();
  if (fb) return fb;
  return { before: fullText, hit: '', after: '', matchedBy: 'none' };
}
