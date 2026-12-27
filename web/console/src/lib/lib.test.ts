import { describe, expect, it } from 'vitest';
import { buildQuery, compactObject, parseApiError } from '../api/client';
import { isImeComposing } from './keyboard';
import { buildQuoteSegments } from './quote';
import { compareFrameItems, diffLines } from './diff';
import { correctActionSpec, missingScopes } from './permissions';
import { bytesToBase64Url, computeOidcRedirectUri, generatePkcePair } from '../auth/oidc';
import type { ContextItem } from '../api/types';

describe('api client helpers', () => {
  it('compactObject strips only undefined and keeps false, zero and empty strings', () => {
    expect(compactObject({ a: undefined, b: false, c: 0, d: '' })).toEqual({ b: false, c: 0, d: '' });
  });

  it('buildQuery encodes values and skips empty optional params while keeping false/0', () => {
    expect(buildQuery({ q: '住在上海', limit: 50, include_disputed: false, skip: '', nope: undefined })).toBe(
      `?q=${encodeURIComponent('住在上海')}&limit=50&include_disputed=false`,
    );
  });

  it('parseApiError reads map_store_error four-field envelope', () => {
    const e = parseApiError(409, JSON.stringify({
      error: 'MTX-VERSION-CONFLICT',
      message: 'expected version mismatch',
      public_message: '数据已被他人修改',
      latest: { version: 3 },
    }));
    expect(e.code).toBe('MTX-VERSION-CONFLICT');
    expect(e.httpStatus).toBe(409);
    expect(e.publicMessage).toBe('数据已被他人修改');
    expect(e.latest).toEqual({ version: 3 });
  });

  it('parseApiError handles non-JSON and unauthorized bodies', () => {
    const e1 = parseApiError(502, '<html>bad gateway</html>');
    expect(e1.httpStatus).toBe(502);
    expect(e1.publicMessage).toContain('bad gateway');
    const e2 = parseApiError(401, JSON.stringify({ error: 'unauthorized', message: 'bad token' }));
    expect(e2.code).toBe('unauthorized');
  });

  it('parses POLICY error code even when returned as HTTP 409', () => {
    const e = parseApiError(409, JSON.stringify({
      error: 'POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED',
      message: 'consent required',
      public_message: 'persona_transfer requires explicit authorization',
      latest: null,
    }));
    expect(e.code).toBe('POLICY_PERSONA_TRANSFER_CONSENT_REQUIRED');
    expect(e.httpStatus).toBe(409);
  });
});

describe('permissions', () => {
  it('computes missing scopes', () => {
    expect(missingScopes(['memory:read', 'memory:write'], ['memory:write', 'memory:policy'])).toEqual(['memory:policy']);
  });

  it('maps correct action scope needs accurately per target_kind and mode', () => {
    expect(correctActionSpec('assertion', 'correct').requiredTokenScopes).toEqual(['memory:write']);
    expect(correctActionSpec('procedure', 'restore').requiredTokenScopes).toEqual(['memory:write', 'memory:policy']);
    expect(correctActionSpec('episode', 'erase').level).toBe('L3');
    expect(correctActionSpec('episode', 'erase').requiredTokenScopes).toEqual(['memory:erase']);
  });
});

describe('quote byte-span highlight', () => {
  it('slices multibyte UTF-8 by byte offsets correctly', () => {
    const text = '我之前在杭州住了两年，上周已经搬到了上海。';
    const enc = new TextEncoder();
    const quoteStart = enc.encode(text.slice(0, text.indexOf('上海'))).length;
    const quoteEnd = quoteStart + enc.encode('上海').length;
    const seg = buildQuoteSegments(text, { spanStart: quoteStart, spanEnd: quoteEnd, quote: '上海' });
    expect(seg.matchedBy).toBe('byte_span');
    expect(seg.hit).toBe('上海');
    expect(seg.before + seg.hit + seg.after).toBe(text);
  });

  it('falls back to quote text search when span offsets are mid-character or mismatched', () => {
    const text = ' moved to 上海 yesterday';
    const seg = buildQuoteSegments(text, { spanStart: 8, spanEnd: 9, quote: '上海' });
    expect(seg.matchedBy).toBe('text_search');
    expect(seg.hit).toBe('上海');
  });

  it('returns full text without crashing when quote absent', () => {
    const seg = buildQuoteSegments('hello world', {});
    expect(seg.matchedBy).toBe('none');
    expect(seg.before).toBe('hello world');
  });
});

describe('diff and compare frames', () => {
  it('diffLines marks added and deleted lines', () => {
    const d = diffLines('a\nold\nc', 'a\nnew\nc\nd');
    expect(d.filter((x) => x.type === 'del').map((x) => x.text)).toEqual(['old']);
    expect(d.filter((x) => x.type === 'add').map((x) => x.text)).toEqual(['new', 'd']);
  });

  it('compareFrameItems groups only-left, only-right and shared items by uri', () => {
    const item = (uri: string, score: number): ContextItem => ({ uri, space_id: 's1', item_kind: 'semantic', text: uri, score });
    const res = compareFrameItems([item('u1', 0.9), item('u2', 0.5)], [item('u1', 0.8), item('u3', 0.4)]);
    expect(res.summary).toEqual({ leftCount: 2, rightCount: 2, sharedCount: 1, onlyLeftCount: 1, onlyRightCount: 1 });
    expect(res.shared[0].scoreChanged).toBe(true);
    expect(res.onlyInLeft[0].uri).toBe('u2');
    expect(res.onlyInRight[0].uri).toBe('u3');
  });
});

describe('IME guard and PKCE helpers', () => {
  it('detects IME composing state via nativeEvent or keyCode 229', () => {
    expect(isImeComposing({ nativeEvent: { isComposing: true } })).toBe(true);
    expect(isImeComposing({ keyCode: 229 })).toBe(true);
    expect(isImeComposing({ nativeEvent: { isComposing: false, keyCode: 13 } })).toBe(false);
  });

  it('encodes base64url without padding and computes redirect URI under /console', async () => {
    expect(bytesToBase64Url(new Uint8Array([251, 255, 191]))).toBe('-_-_');
    const pair = await generatePkcePair();
    expect(pair.verifier.length).toBeGreaterThanOrEqual(43);
    expect(pair.challenge).not.toContain('=');
    expect(computeOidcRedirectUri('/console/auth/callback', 'https://m.example.com')).toBe('https://m.example.com/console/auth/callback');
    expect(computeOidcRedirectUri('/', 'http://localhost:5173')).toBe('http://localhost:5173/auth/callback');
  });
});
