const B64_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';

export function bytesToBase64(bytes: Uint8Array): string {
  let out = '';
  let i = 0;
  while (i + 3 <= bytes.length) {
    const n = (bytes[i] << 16) | (bytes[i + 1] << 8) | bytes[i + 2];
    out += B64_ALPHABET[(n >> 18) & 63] + B64_ALPHABET[(n >> 12) & 63] + B64_ALPHABET[(n >> 6) & 63] + B64_ALPHABET[n & 63];
    i += 3;
  }
  const rem = bytes.length - i;
  if (rem === 1) {
    const n = bytes[i] << 16;
    out += B64_ALPHABET[(n >> 18) & 63] + B64_ALPHABET[(n >> 12) & 63] + '==';
  } else if (rem === 2) {
    const n = (bytes[i] << 16) | (bytes[i + 1] << 8);
    out += B64_ALPHABET[(n >> 18) & 63] + B64_ALPHABET[(n >> 12) & 63] + B64_ALPHABET[(n >> 6) & 63] + '=';
  }
  return out;
}

export function base64ToBytes(b64: string): Uint8Array {
  const clean = b64.replace(/\s+/g, '');
  if (clean.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(clean)) {
    throw new Error('invalid base64 string');
  }
  const lookup = new Map<string, number>();
  for (let i = 0; i < B64_ALPHABET.length; i++) lookup.set(B64_ALPHABET[i], i);
  const pad = clean.endsWith('==') ? 2 : clean.endsWith('=') ? 1 : 0;
  const outLen = (clean.length / 4) * 3 - pad;
  const out = new Uint8Array(outLen);
  let o = 0;
  for (let i = 0; i < clean.length; i += 4) {
    const c0 = lookup.get(clean[i]) ?? 0;
    const c1 = lookup.get(clean[i + 1]) ?? 0;
    const c2 = clean[i + 2] === '=' ? 0 : (lookup.get(clean[i + 2]) ?? 0);
    const c3 = clean[i + 3] === '=' ? 0 : (lookup.get(clean[i + 3]) ?? 0);
    const n = (c0 << 18) | (c1 << 12) | (c2 << 6) | c3;
    if (o < outLen) out[o++] = (n >> 16) & 255;
    if (o < outLen) out[o++] = (n >> 8) & 255;
    if (o < outLen) out[o++] = n & 255;
  }
  return out;
}

export function base64EncodeUtf8(text: string): string {
  return bytesToBase64(new TextEncoder().encode(text));
}

export function base64DecodeUtf8(b64: string): string {
  return new TextDecoder().decode(base64ToBytes(b64));
}

export function formatBytes(n: number | null | undefined): string {
  if (n === null || n === undefined || !Number.isFinite(n) || n < 0) return '0 B';
  const units = ['B', 'KiB', 'MiB', 'GiB'];
  let v = n;
  let u = 0;
  while (v >= 1024 && u < units.length - 1) {
    v /= 1024;
    u += 1;
  }
  return `${v.toFixed(u > 0 && v < 10 ? 1 : 0)} ${units[u]}`;
}

export function parseDownloadFilename(contentDisposition: string | null | undefined, fallback: string): string {
  const cleanFallback = (fallback.split(/[\\/]/).pop() || 'download').trim() || 'download';
  if (!contentDisposition) return cleanFallback;
  const mStar = /filename\*\s*=\s*([^;]+)/i.exec(contentDisposition);
  const mQuoted = /filename\s*=\s*"([^"]+)"/i.exec(contentDisposition) || /filename\s*=\s*'([^']+)'/i.exec(contentDisposition);
  const mBare = /filename\s*=\s*([^;]+)/i.exec(contentDisposition);
  let raw = mStar ? mStar[1].trim() : mQuoted ? mQuoted[1] : mBare ? mBare[1].trim() : '';
  raw = raw.replace(/^UTF-8''/i, '').replace(/^"|"$/g, '').trim();
  if (!raw) return cleanFallback;
  try {
    raw = decodeURIComponent(raw);
  } catch {
    // Keep raw filename if percent-encoding is malformed.
  }
  const base = (raw.split(/[\\/]/).pop() || '').trim();
  return base || cleanFallback;
}

export const RECORD_TYPE_LABELS: readonly (readonly [string, string])[] = [
  ['space', '空间'],
  ['branch', '分支'],
  ['commit', '提交'],
  ['predicate_def', '谓词定义'],
  ['entity', '实体'],
  ['episode', '情景'],
  ['assertion_revision', '断言修订'],
  ['evidence_link', '证据链接'],
  ['revision_link', '修订关系'],
  ['branch_history_entry', '历史状态区间'],
  ['observation_revision', '观察修订'],
  ['procedure_version', '技能/规则版本'],
  ['context_block', '核心设定块'],
  ['origin_identity_map_entry', '来源映射'],
];

export function summarizePlanCounts(counts?: Record<string, number> | null): { key: string; label: string; count: number }[] {
  const out: { key: string; label: string; count: number }[] = [];
  for (const [key, label] of RECORD_TYPE_LABELS) {
    const c = counts?.[key] ?? 0;
    if (c > 0) out.push({ key, label, count: c });
  }
  return out;
}

export function vectorExportHint(dim: number | null | undefined, includeVectors: boolean): string {
  if (!includeVectors) {
    return '未勾选包含向量：导出包不携带向量数据，目标端会对迁移的记忆条目重新计算嵌入。';
  }
  if (dim === 1024) {
    return '当前模型为 1024 维：导出携带当前模型的向量；目标端模型指纹一致时可 0 重嵌直接复用，模型不同则自动走重嵌，绝不混用向量空间。';
  }
  if (typeof dim === 'number' && dim > 0) {
    return `当前模型维度为 ${dim} 维（团队版固定向量列为 1024 维）：按互通契约不导出维度不兼容的向量行，目标端会自动重嵌恢复语义检索。`;
  }
  return '模型维度未知：目标端将按维度与模型指纹兼容性检查结果决定向量复用或重嵌。';
}

export function buildImportOptionsForApi(input: {
  conflictPolicy: string;
  targetSpaceId: string;
  passphrase: string;
  trustedKeyIds?: string[];
  allowUnsigned?: boolean;
  rememberSigner?: boolean;
}): Record<string, unknown> {
  const opts: Record<string, unknown> = {
    conflict_policy: input.conflictPolicy === 'into_new_space' ? 'into_new_space' : 'merge_into_space',
  };
  if (input.conflictPolicy !== 'into_new_space' && input.targetSpaceId.trim()) {
    opts.target_space_id = input.targetSpaceId.trim();
  }
  if (input.passphrase) {
    opts.passphrase = input.passphrase;
  }
  if (input.trustedKeyIds && input.trustedKeyIds.length > 0) {
    opts.trusted_key_ids = input.trustedKeyIds;
  }
  if (input.allowUnsigned) {
    opts.allow_unsigned = true;
  }
  if (input.rememberSigner) {
    opts.remember_signer = true;
  }
  return opts;
}

export async function copyTextSafe(text: string): Promise<boolean> {
  if (typeof navigator !== 'undefined' && navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Fall through to legacy textarea copy.
    }
  }
  if (typeof document === 'undefined') return false;
  try {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.setAttribute('readonly', 'true');
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    const ok = typeof document.execCommand === 'function' ? document.execCommand('copy') : false;
    document.body.removeChild(ta);
    return ok;
  } catch {
    return false;
  }
}
