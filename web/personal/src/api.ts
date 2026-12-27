import type {
  BackupCreateResponse, BackupListResponse, DoctorCheck, ExportMtraceResponse, ImportPlanResponse,
  ImportReceiptResponse, ItemDetail, MarkdownExportResponse, McpApplyResult, McpConfigAllResponse,
  McpHostPreview, ProbeData, ReembedProgressResponse, RestoreCheckReport, SearchResultItem, SelfCheckResult,
  SigningKeyInfo, SpaceInfo, StatusInfo, SuggestionItem, TimelineItem,
} from './types';
import { base64EncodeUtf8, parseDownloadFilename } from './transferUtils';

export class AuthRequiredError extends Error {
  constructor(message = '尚未完成本机配对或会话已过期') {
    super(message);
    this.name = 'AuthRequiredError';
  }
}

export class ApiError extends Error {
  status: number;
  code?: string;
  details?: Record<string, unknown>;
  constructor(status: number, message: string, code?: string, details?: Record<string, unknown>) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
    this.details = details;
  }
}

let authRequiredHandler: (() => void) | null = null;

export function setAuthRequiredHandler(fn: (() => void) | null): void {
  authRequiredHandler = fn;
}

export async function apiFetch<T>(path: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers);
  headers.set('x-memtrace-local', '1');
  if (init?.body && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json');
  }
  const resp = await fetch(path, {
    ...init,
    headers,
    credentials: 'same-origin',
  });
  const text = await resp.text();
  let data: unknown = {};
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = { error: text.slice(0, 200) };
    }
  }
  if (resp.status === 401) {
    if (path !== '/papi/auth/pair') {
      authRequiredHandler?.();
    }
    throw new AuthRequiredError();
  }
  if (!resp.ok) {
    const obj = data as { error?: string; code?: string };
    throw new ApiError(resp.status, obj.error || `HTTP ${resp.status}`, obj.code, obj as Record<string, unknown>);
  }
  return data as T;
}

export function apiErrorText(e: unknown): string {
  if (e instanceof AuthRequiredError) return e.message;
  if (e instanceof ApiError) return e.message;
  if (e instanceof Error) return e.message;
  return String(e);
}

export async function pairWithTicket(ticket: string): Promise<void> {
  await apiFetch<{ ok: boolean }>('/papi/auth/pair', {
    method: 'POST',
    body: JSON.stringify({ ticket }),
  });
}

export function fetchSession(): Promise<{ authenticated: boolean; read_only: boolean; default_space_id: string; bundle_present: boolean }> {
  return apiFetch('/papi/auth/session');
}

export function fetchStatus(): Promise<StatusInfo> {
  return apiFetch('/papi/status');
}

export function fetchTimeline(opts: { kind?: string; cursor?: string; limit?: number; space_id?: string }): Promise<{ items: TimelineItem[]; next_cursor?: string | null }> {
  const q = new URLSearchParams();
  if (opts.kind && opts.kind !== 'all') q.set('kind', opts.kind);
  if (opts.cursor) q.set('cursor', opts.cursor);
  if (opts.limit) q.set('limit', String(opts.limit));
  if (opts.space_id) q.set('space_id', opts.space_id);
  return apiFetch(`/papi/timeline?${q.toString()}`);
}

export function rememberText(input: { kind: string; content: string; source_kind?: string; fact?: Record<string, unknown> }): Promise<{ status: string; episode_id?: string; warnings?: string[] }> {
  return apiFetch('/papi/remember', { method: 'POST', body: JSON.stringify(input) });
}

export function searchMemories(body: Record<string, unknown>): Promise<{ results: SearchResultItem[]; elapsed_ms: number; total: number }> {
  return apiFetch('/papi/search', { method: 'POST', body: JSON.stringify(body) });
}

export function runProbe(body: { query: string; token_budget?: number }): Promise<ProbeData> {
  return apiFetch('/papi/lab/probe', { method: 'POST', body: JSON.stringify(body) });
}

export function fetchDetail(kind: string, id: string): Promise<ItemDetail> {
  return apiFetch(`/papi/items/${encodeURIComponent(kind)}/${encodeURIComponent(id)}`);
}

export function correctItem(body: { target_kind: string; item_id: string; mode: string; reason: string; content?: string }): Promise<{ status: string }> {
  return apiFetch('/papi/items/correct', { method: 'POST', body: JSON.stringify(body) });
}

export function eraseItem(body: { item_kind: string; item_id: string; reason: string; confirm: boolean }): Promise<{ status: string }> {
  return apiFetch('/papi/items/erase', { method: 'POST', body: JSON.stringify(body) });
}

export function fetchSuggestions(): Promise<{ items: SuggestionItem[] }> {
  return apiFetch('/papi/suggestions');
}

export function decideSuggestion(body: Record<string, unknown>): Promise<{ status?: string; resolved?: boolean }> {
  return apiFetch('/papi/suggestions/decide', { method: 'POST', body: JSON.stringify(body) });
}

export function fetchSettings(): Promise<{ redact_secrets: boolean; default_budget: number; read_only: boolean; backup_keep_count?: number }> {
  return apiFetch('/papi/settings');
}

export function updateSettings(body: { redact_secrets?: boolean; default_budget?: number; backup_keep_count?: number }): Promise<{ redact_secrets: boolean; default_budget: number; backup_keep_count?: number }> {
  return apiFetch('/papi/settings', { method: 'POST', body: JSON.stringify(body) });
}

export function probeLocalModels(): Promise<{ providers: { name: string; base_url: string; reachable: boolean; models: string[] }[] }> {
  return apiFetch('/papi/embeddings/probe', { method: 'POST', body: '{}' });
}

export function rebuildEmbeddings(body: Record<string, unknown>): Promise<{ status: string; job_id?: string; message?: string }> {
  return apiFetch('/papi/embeddings/rebuild', { method: 'POST', body: JSON.stringify(body) });
}

export function runDoctorChecks(): Promise<{ checks: DoctorCheck[] }> {
  return apiFetch('/papi/doctor', { method: 'POST', body: '{}' });
}

export function invitePairingLink(): Promise<{ url: string; expires_in_secs: number }> {
  return apiFetch('/papi/auth/invite', { method: 'POST', body: '{}' });
}

export function apiErrorDetails(e: unknown): Record<string, unknown> | undefined {
  return e instanceof ApiError ? e.details : undefined;
}

export function fetchSpaces(): Promise<{ spaces: SpaceInfo[]; default_space_id: string }> {
  return apiFetch('/papi/spaces');
}

export function fetchMcpConfigAll(opts?: { mode?: string; read_only?: boolean; config_path?: string }): Promise<McpConfigAllResponse> {
  const q = new URLSearchParams();
  if (opts?.mode) q.set('mode', opts.mode);
  if (opts?.read_only !== undefined) q.set('read_only', String(opts.read_only));
  if (opts?.config_path) q.set('config_path', opts.config_path);
  return apiFetch(`/papi/mcp-config?${q.toString()}`);
}

export function fetchMcpConfig(host: string, opts?: { mode?: string; read_only?: boolean; config_path?: string }): Promise<McpHostPreview> {
  const q = new URLSearchParams({ host });
  if (opts?.mode) q.set('mode', opts.mode);
  if (opts?.read_only !== undefined) q.set('read_only', String(opts.read_only));
  if (opts?.config_path) q.set('config_path', opts.config_path);
  return apiFetch(`/papi/mcp-config?${q.toString()}`);
}

export function applyMcpConfig(body: { host: string; mode?: string; read_only?: boolean; config_path?: string }): Promise<McpApplyResult> {
  return apiFetch('/papi/mcp-config/apply', { method: 'POST', body: JSON.stringify(body) });
}

export function runStdioSelfCheck(readOnly?: boolean): Promise<SelfCheckResult> {
  return apiFetch('/papi/mcp-config/self-check', { method: 'POST', body: JSON.stringify(readOnly === undefined ? {} : { read_only: readOnly }) });
}

export function fetchBackups(): Promise<BackupListResponse> {
  return apiFetch('/papi/backups');
}

export function createBackup(): Promise<BackupCreateResponse> {
  return apiFetch('/papi/backups', { method: 'POST', body: '{}' });
}

export function restoreCheckBackup(fileName: string): Promise<RestoreCheckReport> {
  return apiFetch('/papi/backups/restore-check', { method: 'POST', body: JSON.stringify({ file_name: fileName }) });
}

export function exportMarkdownReadable(): Promise<MarkdownExportResponse> {
  return apiFetch('/papi/export/markdown', { method: 'POST', body: '{}' });
}

export function fetchSigningKey(): Promise<SigningKeyInfo> {
  return apiFetch('/papi/transfer/signing-key');
}

export function exportMtracePackage(body: Record<string, unknown>): Promise<ExportMtraceResponse> {
  return apiFetch('/papi/transfer/export', { method: 'POST', body: JSON.stringify(body) });
}

export function planImportMtraceBytes(bytes: Uint8Array, options: Record<string, unknown>): Promise<ImportPlanResponse> {
  const optsB64 = base64EncodeUtf8(JSON.stringify(options ?? {}));
  const bodyBlob = new Blob([bytes as BlobPart], { type: 'application/octet-stream' });
  return apiFetch('/papi/transfer/import/plan', {
    method: 'POST',
    headers: { 'Content-Type': 'application/octet-stream', 'x-memtrace-import-options-b64': optsB64 },
    body: bodyBlob,
  });
}

export function planImportMtraceJson(body: Record<string, unknown>): Promise<ImportPlanResponse> {
  return apiFetch('/papi/transfer/import/plan', { method: 'POST', body: JSON.stringify(body) });
}

export function executeImportMtrace(body: { import_plan_id: string; plan_hash: string; dry_run?: boolean }): Promise<ImportReceiptResponse> {
  return apiFetch('/papi/transfer/import/execute', { method: 'POST', body: JSON.stringify(body) });
}

export function fetchReembedProgress(spaceId: string): Promise<ReembedProgressResponse> {
  return apiFetch(`/papi/transfer/reembed-progress?space_id=${encodeURIComponent(spaceId)}`);
}

export async function downloadAuthedFile(path: string, fallbackName: string): Promise<string> {
  const headers = new Headers();
  headers.set('x-memtrace-local', '1');
  const resp = await fetch(path, { method: 'GET', headers, credentials: 'same-origin' });
  if (resp.status === 401) {
    authRequiredHandler?.();
    throw new AuthRequiredError();
  }
  if (!resp.ok) {
    let msg = `HTTP ${resp.status}`;
    try {
      const j = (await resp.json()) as { error?: string };
      if (j.error) msg = j.error;
    } catch {
      // keep status message
    }
    throw new ApiError(resp.status, msg);
  }
  const filename = parseDownloadFilename(resp.headers.get('Content-Disposition'), fallbackName);
  const blob = await resp.blob();
  if (typeof document !== 'undefined' && typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function') {
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    a.rel = 'noopener';
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    window.setTimeout(() => URL.revokeObjectURL(url), 10000);
  }
  return filename;
}
