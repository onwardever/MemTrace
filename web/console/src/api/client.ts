import { useAuthStore } from '../auth/store';

export class ApiError extends Error {
  httpStatus: number;
  code: string;
  publicMessage: string;
  latest: unknown;

  constructor(httpStatus: number, code: string, message: string, publicMessage: string, latest: unknown = null) {
    super(message || publicMessage);
    this.name = 'ApiError';
    this.httpStatus = httpStatus;
    this.code = code;
    this.publicMessage = publicMessage || message;
    this.latest = latest;
  }
}

const STATUS_DEFAULT_CODES: Record<number, string> = {
  400: 'HTTP-400',
  401: 'unauthorized',
  403: 'MTX-SPACE-FORBIDDEN',
  404: 'MTX-NOT-FOUND',
  409: 'MTX-VERSION-CONFLICT',
  413: 'HTTP-413',
  500: 'MTX-INTERNAL',
  503: 'HTTP-503',
};

export function parseApiError(status: number, text: string): ApiError {
  const fallbackCode = STATUS_DEFAULT_CODES[status] ?? `HTTP-${status}`;
  let code = fallbackCode;
  let message = '';
  let publicMessage = '';
  let latest: unknown = null;
  const trimmed = (text || '').trim();
  if (trimmed) {
    try {
      const parsed = JSON.parse(trimmed) as Record<string, unknown>;
      if (parsed && typeof parsed === 'object') {
        if (typeof parsed.error === 'string' && parsed.error) code = parsed.error;
        else if (typeof parsed.code === 'string' && parsed.code) code = parsed.code;
        if (typeof parsed.message === 'string') message = parsed.message;
        if (typeof parsed.public_message === 'string' && parsed.public_message) publicMessage = parsed.public_message;
        if (!publicMessage && message) publicMessage = message;
        if (publicMessage === 'row not found' && typeof parsed.message === 'string') publicMessage = parsed.message;
        if (parsed.latest !== undefined) latest = parsed.latest;
      }
    } catch {
      publicMessage = trimmed.slice(0, 240);
      message = publicMessage;
    }
  }
  if (!publicMessage) {
    publicMessage = message || (status === 401 ? '认证失败，请重新登录' : status === 403 ? '当前身份缺少访问该资源的权限' : `请求失败 (HTTP ${status})`);
  }
  return new ApiError(status, code, message || publicMessage, publicMessage, latest);
}

export function compactObject<T extends Record<string, unknown>>(obj: T): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(obj)) {
    if (v !== undefined) out[k] = v;
  }
  return out;
}

export function buildQuery(params: Record<string, string | number | boolean | undefined | null>): string {
  const sp = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v === undefined || v === null || v === '') continue;
    sp.set(k, String(v));
  }
  const s = sp.toString();
  return s ? `?${s}` : '';
}

export interface ApiFetchOptions {
  method?: string;
  body?: unknown;
  signal?: AbortSignal;
  tokenOverride?: string;
  skipAuthRedirect?: boolean;
}

export async function apiFetch<T = unknown>(path: string, opts: ApiFetchOptions = {}): Promise<T> {
  const token = opts.tokenOverride ?? useAuthStore.getState().token;
  const headers = new Headers();
  if (token) headers.set('Authorization', `Bearer ${token}`);
  const init: RequestInit = {
    method: opts.method ?? 'GET',
    headers,
    credentials: 'omit',
    signal: opts.signal,
  };
  if (opts.body !== undefined) {
    headers.set('Content-Type', 'application/json');
    init.body = typeof opts.body === 'string' ? opts.body : JSON.stringify(opts.body);
  }
  let res: Response;
  try {
    res = await fetch(path, init);
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError') throw err;
    throw new ApiError(0, 'NETWORK-ERROR', err instanceof Error ? err.message : String(err), '无法连接到 MemTrace 服务，请检查网络或服务状态');
  }
  if (res.status >= 200 && res.status < 300) {
    const text = await res.text();
    if (!text) return undefined as T;
    try {
      return JSON.parse(text) as T;
    } catch {
      return text as unknown as T;
    }
  }
  const text = await res.text().catch(() => '');
  const apiErr = parseApiError(res.status, text);
  if (res.status === 401 && !opts.skipAuthRedirect) {
    useAuthStore.getState().handleUnauthorized();
  }
  throw apiErr;
}

export async function callTool<T = unknown>(
  toolName: string,
  input: Record<string, unknown>,
  opts?: { signal?: AbortSignal },
): Promise<T> {
  return apiFetch<T>(`/v1/tools/${encodeURIComponent(toolName)}`, {
    method: 'POST',
    body: input,
    signal: opts?.signal,
  });
}
