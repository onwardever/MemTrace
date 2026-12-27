import { describe, expect, it } from 'vitest';
import { ALL_CONSOLE_VIEWS, filterAllowedViews, resolveViewForPath } from './allowedViews';

describe('host allowedViews filtering', () => {
  it('returns all canonical views when allowedViews is undefined', () => {
    expect(filterAllowedViews(ALL_CONSOLE_VIEWS, undefined)).toEqual(ALL_CONSOLE_VIEWS);
  });

  it('preserves canonical order and ignores unknown view ids', () => {
    expect(filterAllowedViews(ALL_CONSOLE_VIEWS, ['lab', 'overview', 'not-a-view'])).toEqual(['overview', 'lab']);
  });

  it('fails closed on empty allowedViews (no fallback to full navigation)', () => {
    const allowed = filterAllowedViews(ALL_CONSOLE_VIEWS, []);
    expect(allowed).toEqual([]);
    expect(resolveViewForPath('overview', allowed)).toBeNull();
  });

  it('rewrites disallowed deep-linked view to first allowed view', () => {
    const allowed = filterAllowedViews(ALL_CONSOLE_VIEWS, ['lab', 'episodes']);
    expect(resolveViewForPath('proposals', allowed)).toBe('lab');
    expect(resolveViewForPath('episodes', allowed)).toBe('episodes');
  });
});
