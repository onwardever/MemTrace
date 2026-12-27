import type { Channel, ContextItem, MemoryType, TraceData, TraceItem } from '../api/types';
import { CHANNELS } from '../api/types';

export interface LabParams {
  mode: 'context' | 'recall';
  query: string;
  channels: Channel[];
  tokenBudget: number;
  topK: number;
  memoryTypes: MemoryType[];
  asOfEnabled: boolean;
  validAtLocal: string;
  knownAtLocal: string;
  mountKind: 'none' | 'mount_id' | 'mount_profile_id';
  mountId: string;
  mountProfileId: string;
  includeDisputed: boolean;
  includeProvenance: boolean;
  toolManifestText: string;
}

export function defaultLabParams(): LabParams {
  return {
    mode: 'context',
    query: '',
    channels: ['bm25', 'dense', 'time', 'graph'],
    tokenBudget: 2000,
    topK: 20,
    memoryTypes: ['episodic', 'semantic', 'procedural'],
    asOfEnabled: false,
    validAtLocal: '',
    knownAtLocal: '',
    mountKind: 'none',
    mountId: '',
    mountProfileId: '',
    includeDisputed: false,
    includeProvenance: true,
    toolManifestText: '',
  };
}

export function labParamsToSearch(p: LabParams): URLSearchParams {
  const sp = new URLSearchParams();
  sp.set('q', p.query);
  sp.set('mode', p.mode);
  const def = ['bm25', 'dense', 'time', 'graph'];
  if (p.channels.join(',') !== def.join(',')) sp.set('channels', p.channels.join(','));
  if (p.tokenBudget !== 2000) sp.set('budget', String(p.tokenBudget));
  if (p.topK !== 20) sp.set('top_k', String(p.topK));
  if (p.memoryTypes.join(',') !== 'episodic,semantic,procedural') sp.set('mt', p.memoryTypes.join(','));
  if (p.asOfEnabled) {
    sp.set('as_of', '1');
    if (p.validAtLocal) sp.set('valid_at', p.validAtLocal);
    if (p.knownAtLocal) sp.set('known_at', p.knownAtLocal);
  }
  if (p.mountKind === 'mount_id' && p.mountId) sp.set('mount_id', p.mountId);
  if (p.mountKind === 'mount_profile_id' && p.mountProfileId) sp.set('mount_profile_id', p.mountProfileId);
  if (p.includeDisputed) sp.set('include_disputed', '1');
  if (!p.includeProvenance) sp.set('prov', '0');
  return sp;
}

function toLocalInput(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function searchToLabParams(sp: URLSearchParams): LabParams {
  const d = defaultLabParams();
  const q = sp.get('q');
  if (q !== null) d.query = q;
  const mode = sp.get('mode');
  if (mode === 'recall' || mode === 'context') d.mode = mode;
  const ch = sp.get('channels');
  if (ch) {
    const parsed = ch.split(',').filter((c): c is Channel => (CHANNELS as readonly string[]).includes(c));
    if (parsed.length > 0) d.channels = parsed;
  }
  const budget = Number(sp.get('budget'));
  if (Number.isFinite(budget) && budget >= 128) d.tokenBudget = Math.min(1_000_000, Math.floor(budget));
  const topK = Number(sp.get('top_k'));
  if (Number.isFinite(topK) && topK >= 1) d.topK = Math.min(200, Math.floor(topK));
  const mt = sp.get('mt');
  if (mt) {
    const allowed = ['episodic', 'semantic', 'procedural', 'context_block', 'observation', 'profile_page'];
    const arr = mt.split(',').filter((m): m is MemoryType => allowed.includes(m));
    if (arr.length > 0) d.memoryTypes = arr;
  }
  if (sp.get('as_of') === '1' || sp.get('valid_at') || sp.get('known_at')) {
    d.asOfEnabled = true;
    const va = sp.get('valid_at');
    const ka = sp.get('known_at');
    if (va) d.validAtLocal = va.includes('T') && va.endsWith('Z') ? toLocalInput(va) : va;
    if (ka) d.knownAtLocal = ka.includes('T') && ka.endsWith('Z') ? toLocalInput(ka) : ka;
  }
  const mid = sp.get('mount_id');
  const mpid = sp.get('mount_profile_id');
  if (mid) {
    d.mountKind = 'mount_id';
    d.mountId = mid;
  } else if (mpid) {
    d.mountKind = 'mount_profile_id';
    d.mountProfileId = mpid;
  }
  if (sp.get('include_disputed') === '1') d.includeDisputed = true;
  if (sp.get('prov') === '0') d.includeProvenance = false;
  return d;
}

function localToRfc3339(local: string, label: string): string {
  const d = new Date(local);
  if (Number.isNaN(d.getTime())) throw new Error(`${label} 时间格式无效`);
  return d.toISOString();
}

export function buildToolInput(params: LabParams, spaceId: string): Record<string, unknown> {
  const query = params.query.trim();
  if (!query) throw new Error('请输入非空的测试查询 (query)');
  if (params.channels.length === 0) throw new Error('至少勾选一个检索通道 (bm25/dense/time/graph)');
  if (params.memoryTypes.length === 0) throw new Error('至少勾选一种记忆类型 (memory_types)');

  let target: Record<string, unknown>;
  if (params.mountKind === 'mount_id') {
    if (!params.mountId.trim()) throw new Error('选择了按 mount_id 挂载视角，请选择一个有效的 mount_id');
    target = { mount_id: params.mountId.trim() };
  } else if (params.mountKind === 'mount_profile_id') {
    if (!params.mountProfileId.trim()) throw new Error('选择了按 MountProfile 视角，请填写 mount_profile_id');
    target = { mount_profile_id: params.mountProfileId.trim() };
  } else {
    if (!spaceId) throw new Error('未选择目标空间 space_id');
    target = { space_ids: [spaceId] };
  }

  let asOf: Record<string, string> | undefined;
  if (params.asOfEnabled) {
    asOf = {};
    if (params.validAtLocal.trim()) asOf.valid_at = localToRfc3339(params.validAtLocal.trim(), 'valid_at');
    if (params.knownAtLocal.trim()) asOf.known_at = localToRfc3339(params.knownAtLocal.trim(), 'known_at');
    if (Object.keys(asOf).length === 0) asOf = undefined;
  }

  let toolManifest: unknown[] | undefined;
  if (params.mode === 'context' && params.toolManifestText.trim()) {
    let parsed: unknown;
    try {
      parsed = JSON.parse(params.toolManifestText);
    } catch {
      throw new Error('tool_manifest JSON 解析失败，请检查数组格式');
    }
    if (!Array.isArray(parsed)) throw new Error('tool_manifest 必须是 JSON 数组');
    toolManifest = parsed;
  }

  if (params.mode === 'recall') {
    const input: Record<string, unknown> = {
      ...target,
      query,
      channels: params.channels,
      top_k: Math.min(200, Math.max(1, Math.floor(params.topK))),
      memory_types: params.memoryTypes,
      explain: true,
    };
    if (asOf) input.as_of = asOf;
    if (params.includeDisputed) input.include_disputed = true;
    return input;
  }

  const budget = Math.min(1_000_000, Math.max(128, Math.floor(params.tokenBudget)));
  const input: Record<string, unknown> = {
    ...target,
    query,
    token_budget: budget,
    channels: params.channels,
    top_k: Math.min(200, Math.max(1, Math.floor(params.topK))),
    memory_types: params.memoryTypes,
    include_provenance: params.includeProvenance,
  };
  if (asOf) input.as_of = asOf;
  if (params.includeDisputed) input.include_disputed = true;
  if (toolManifest) input.tool_manifest = toolManifest;
  return input;
}

export interface TraceSummary {
  total: number;
  includedCount: number;
  excludedCount: number;
  byReason: Record<string, number>;
  excluded: TraceItem[];
  included: TraceItem[];
}

export function summarizeTrace(trace?: TraceData | null): TraceSummary | null {
  if (!trace || !Array.isArray(trace.items)) return null;
  const included: TraceItem[] = [];
  const excluded: TraceItem[] = [];
  const byReason: Record<string, number> = {};
  for (const it of trace.items) {
    if (it.included) {
      included.push(it);
    } else {
      excluded.push(it);
      const reason = it.exclude_reason || 'filtered';
      byReason[reason] = (byReason[reason] ?? 0) + 1;
    }
  }
  return {
    total: trace.items.length,
    includedCount: included.length,
    excludedCount: excluded.length,
    byReason,
    excluded,
    included,
  };
}

export function ranksForItem(item: ContextItem, trace?: TraceData | null): Record<string, number> | undefined {
  if (item.channel_ranks && Object.keys(item.channel_ranks).length > 0) return item.channel_ranks;
  if (trace && Array.isArray(trace.items)) {
    const found = trace.items.find((t) => t.uri && t.uri === item.uri);
    if (found?.channels) return found.channels;
  }
  return item.channel_ranks;
}
