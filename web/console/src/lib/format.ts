export function formatDateTime(ts?: string | null): string {
  if (!ts) return '—';
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return ts;
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export function shortId(id?: string | null, n = 8): string {
  if (!id) return '—';
  if (id.length <= n) return id;
  return `${id.slice(0, n)}…`;
}

export function formatInterval(validFrom?: string | null, validTo?: string | null): string {
  const from = validFrom ? formatDateTime(validFrom).slice(0, 16) : '…';
  const to = validTo ? formatDateTime(validTo).slice(0, 16) : '至今';
  return `${from} → ${to}`;
}

export function displayObjectValue(objValue: unknown, objectEntityId?: string | null, objectName?: string | null): string {
  if (objectEntityId) {
    return objectName ? `${objectName}` : `实体 ${shortId(objectEntityId)}`;
  }
  if (objValue === null || objValue === undefined) return '—';
  if (typeof objValue === 'string') return objValue;
  return JSON.stringify(objValue);
}

export function formatScore(score?: number | null): string {
  if (score === undefined || score === null || Number.isNaN(score)) return '—';
  return score.toFixed(3);
}
