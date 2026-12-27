export interface ParsedMemoryUri {
  spaceId: string;
  itemKind: 'episode' | 'assertion' | 'procedure';
  id: string;
}

export function parseMemoryUri(uri?: string | null): ParsedMemoryUri | null {
  if (!uri || !uri.startsWith('memtrace://spaces/')) return null;
  const parts = uri.slice('memtrace://spaces/'.length).split('/');
  if (parts.length !== 3) return null;
  const [spaceId, seg, id] = parts;
  if (!spaceId || !id) return null;
  if (seg === 'revisions' || seg === 'items') return { spaceId, itemKind: 'assertion', id };
  if (seg === 'episodes') return { spaceId, itemKind: 'episode', id };
  if (seg === 'procedure_versions') return { spaceId, itemKind: 'procedure', id };
  return null;
}
