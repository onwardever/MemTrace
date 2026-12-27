export function extractTicketFromHash(hash: string): string | null {
  if (!hash) return null;
  const clean = hash.startsWith('#') ? hash.slice(1) : hash;
  const qIdx = clean.indexOf('?');
  const search = qIdx >= 0 ? clean.slice(qIdx + 1) : clean;
  const params = new URLSearchParams(search);
  const direct = params.get('t');
  if (direct && direct.trim().length >= 8) return direct.trim();
  if (qIdx < 0 && clean.startsWith('t=')) {
    const v = clean.slice(2);
    if (v.trim().length >= 8) return v.trim();
  }
  return null;
}

export function extractTicketFromUserInput(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith('http://') || trimmed.startsWith('https://')) {
    try {
      const u = new URL(trimmed);
      return extractTicketFromHash(u.hash);
    } catch {
      return null;
    }
  }
  if (trimmed.includes('#')) {
    const idx = trimmed.indexOf('#');
    return extractTicketFromHash(trimmed.slice(idx));
  }
  if (/^[A-Za-z0-9_-]{8,128}$/.test(trimmed)) return trimmed;
  return null;
}

export function clearHashFromLocation(loc: { pathname: string; search: string }): string {
  return `${loc.pathname}${loc.search}`;
}

export function stripTicketFromBrowserLocation(): void {
  if (typeof window === 'undefined') return;
  if (window.location.hash && extractTicketFromHash(window.location.hash)) {
    window.history.replaceState(null, '', clearHashFromLocation(window.location));
  }
}
