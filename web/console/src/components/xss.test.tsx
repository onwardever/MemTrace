import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { QuoteHighlight } from './QuoteHighlight';
import { buildQuoteSegments } from '../lib/quote';
import { parseMemoryUri } from '../lib/uri';

describe('XSS safe quote highlight', () => {
  it('escapes script and onerror payloads inside memory text instead of emitting HTML elements', () => {
    const payload = '前文 <img src=x onerror="window.__xss=1"> 正常句尾 <script>alert(1)</script>';
    const seg = buildQuoteSegments(payload, { quote: '正常句尾' });
    const html = renderToStaticMarkup(<QuoteHighlight seg={seg} />);
    expect(html).not.toContain('<img src=x');
    expect(html).not.toContain('<script>alert(1)</script>');
    expect(html).toContain('&lt;img');
    expect(html).toContain('<mark');
    expect(html).toContain('正常句尾');
  });
});

describe('parseMemoryUri', () => {
  it('parses engine contextItem uri formats', () => {
    expect(parseMemoryUri('memtrace://spaces/s1/revisions/r1')).toEqual({ spaceId: 's1', itemKind: 'assertion', id: 'r1' });
    expect(parseMemoryUri('memtrace://spaces/s1/episodes/e1')).toEqual({ spaceId: 's1', itemKind: 'episode', id: 'e1' });
    expect(parseMemoryUri('memtrace://spaces/s1/procedure_versions/p1')).toEqual({ spaceId: 's1', itemKind: 'procedure', id: 'p1' });
    expect(parseMemoryUri('memtrace://spaces/s1/context_blocks/b1')).toBeNull();
  });
});
