import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { useParams, useSearchParams } from 'react-router-dom';
import { FlaskConical, GitCompare, Play, Trash2 } from 'lucide-react';
import { ApiError, callTool } from '../api/client';
import type { ContextItem, ContextOutput, MountListItem, RecallOutput, TraceData, TraceItem } from '../api/types';
import { CHANNELS, MEMORY_TYPES } from '../api/types';
import type { Channel, MemoryType } from '../api/types';
import { useSpaces } from '../app/hooks';
import { useSpaceAccess } from '../app/hooks';
import { useLabStore } from '../app/labStore';
import type { LabFrame } from '../app/labStore';
import { isImeComposing } from '../lib/keyboard';
import {
  buildToolInput,
  labParamsToSearch,
  ranksForItem,
  searchToLabParams,
  summarizeTrace,
} from '../lib/labCore';
import type { LabParams } from '../lib/labCore';
import { compareFrameItems, extractFrameItems } from '../lib/diff';
import { formatScore, shortId } from '../lib/format';
import { parseMemoryUri } from '../lib/uri';
import { ScopeBanner } from '../components/ScopeBanner';
import { StatusBadge } from '../components/StatusBadge';
import { ChannelRanks, ContextItemBadges, ScoreText } from '../components/MemoryBadges';
import { useOpenDetail } from '../components/DetailDrawer';
import { toast } from '../components/Toast';
import { Badge, Button, Card, EmptyState, ErrorState, Input, Modal, Select, Tabs, Textarea } from '../components/ui';

function presetLabel(channels: Channel[]): string {
  const s = [...channels].sort().join(',');
  if (s === 'bm25,dense,graph,time') return 'full';
  if (s === 'bm25') return 'bm25_only';
  if (s === 'dense') return 'vector_only';
  if (s === 'bm25,dense') return 'hybrid';
  if (s === 'time') return 'time_only';
  return 'custom';
}

const PRESETS: { key: string; label: string; channels: Channel[] }[] = [
  { key: 'full', label: 'full 全通道', channels: [...CHANNELS] },
  { key: 'bm25_only', label: 'bm25_only', channels: ['bm25'] },
  { key: 'vector_only', label: 'vector_only', channels: ['dense'] },
  { key: 'hybrid', label: 'hybrid', channels: ['bm25', 'dense'] },
  { key: 'time_only', label: 'time_only', channels: ['time'] },
];

function frameUsedTokens(f: LabFrame): number | undefined {
  return f.mode === 'context' ? f.context?.used_tokens : undefined;
}

function formatErrorMessage(err: unknown): string {
  if (err instanceof ApiError) return `[HTTP ${err.httpStatus} · ${err.code}] ${err.publicMessage}`;
  return err instanceof Error ? err.message : String(err);
}

export function ContextLabPage() {
  const { spaceId = '' } = useParams<{ spaceId: string }>();
  const [searchParams, setSearchParams] = useSearchParams();
  const spacesQ = useSpaces();
  const space = spacesQ.data?.spaces.find((s) => s.space_id === spaceId) ?? null;
  const accessQ = useSpaceAccess(spaceId);

  const [form, setForm] = useState<LabParams>(() => searchToLabParams(new URLSearchParams(window.location.hash.split('?')[1] ?? '')));
  const [paramError, setParamError] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  const abortRef = useRef<AbortController | null>(null);

  const frames = useLabStore((s) => s.framesBySpace[spaceId]) ?? [];
  const activeId = useLabStore((s) => s.activeBySpace[spaceId]);
  const addFrame = useLabStore((s) => s.addFrame);
  const clearFrames = useLabStore((s) => s.clearFrames);
  const setActive = useLabStore((s) => s.setActive);

  const activeFrame = useMemo(() => frames.find((f) => f.id === activeId) ?? frames[frames.length - 1], [frames, activeId]);
  const [selectedItem, setSelectedItem] = useState<ContextItem | null>(null);
  const [selectedTraceItem, setSelectedTraceItem] = useState<TraceItem | null>(null);

  useEffect(() => {
    setSelectedItem(null);
    setSelectedTraceItem(null);
  }, [activeFrame?.id]);

  // Sync lab parameters to URL query (preserving drawer params) for shareable deep links.
  useEffect(() => {
    const next = labParamsToSearch(form);
    if (form.query === '') next.delete('q');
    for (const k of ['item', 'itemKind', 'itemSpace', 'rev']) {
      const v = searchParams.get(k);
      if (v) next.set(k, v);
    }
    if (next.toString() !== searchParams.toString()) {
      setSearchParams(next, { replace: true });
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [form]);

  const mountsQ = useQuery({
    queryKey: ['mount-list-lab'],
    queryFn: ({ signal }) =>
      callTool<{ mounts: MountListItem[] }>('memtrace_mount', { action: 'list' }, { signal }).then((r) => r.mounts ?? []),
    retry: false,
  });

  const runProbe = useCallback(
    async (override?: LabParams) => {
      const p = override ?? form;
      let toolInput: Record<string, unknown>;
      try {
        toolInput = buildToolInput(p, spaceId);
        setParamError(null);
      } catch (e) {
        setParamError(e instanceof Error ? e.message : String(e));
        return;
      }

      abortRef.current?.abort();
      const ac = new AbortController();
      abortRef.current = ac;
      setRunning(true);
      const t0 = performance.now();
      const id = `frame-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
      const snapshotParams: LabParams = {
        ...p,
        channels: [...p.channels],
        memoryTypes: [...p.memoryTypes],
      };

      try {
        if (p.mode === 'context') {
          const ctx = await callTool<ContextOutput>('memtrace_context', toolInput, { signal: ac.signal });
          const traceSpaceId = ctx.snapshot_commits?.[0]?.space_id ?? spaceId;
          let trace: TraceData | null = null;
          let traceError: string | null = null;
          for (let attempt = 0; attempt < 3; attempt++) {
            try {
              const tr = await callTool<{ records: { pack_id: string; trace: TraceData }[] }>(
                'memtrace_inspect',
                { kind: 'why_recalled', space_id: traceSpaceId, pack_id: ctx.pack_id, limit: 5 },
                { signal: ac.signal },
              );
              const rec = (tr.records ?? []).find((r) => r.pack_id === ctx.pack_id);
              if (rec?.trace) {
                trace = rec.trace;
                break;
              }
            } catch (err) {
              if (err instanceof DOMException && err.name === 'AbortError') throw err;
              traceError = formatErrorMessage(err);
              break;
            }
            if (attempt < 2) await new Promise((r) => window.setTimeout(r, 600));
          }
          addFrame(spaceId, {
            id,
            createdAt: Date.now(),
            durationMs: Math.round(performance.now() - t0),
            mode: 'context',
            params: snapshotParams,
            context: ctx,
            trace,
            traceError: trace ? null : traceError ?? 'retrieval_traces 暂未查到该 pack_id（可点右侧「重试拉取 trace」重查）',
          });
        } else {
          const rec = await callTool<RecallOutput>('memtrace_recall', toolInput, { signal: ac.signal });
          addFrame(spaceId, {
            id,
            createdAt: Date.now(),
            durationMs: Math.round(performance.now() - t0),
            mode: 'recall',
            params: snapshotParams,
            recall: rec,
          });
        }
      } catch (err) {
        if (err instanceof DOMException && err.name === 'AbortError') return;
        addFrame(spaceId, {
          id,
          createdAt: Date.now(),
          durationMs: Math.round(performance.now() - t0),
          mode: p.mode,
          params: snapshotParams,
          error: formatErrorMessage(err),
        });
      } finally {
        if (abortRef.current === ac) setRunning(false);
      }
    },
    [form, spaceId, addFrame],
  );

  const runProbeRef = useRef(runProbe);
  runProbeRef.current = runProbe;

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key === 'Enter' && !isImeComposing(e)) {
        e.preventDefault();
        void runProbeRef.current();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const initialRanRef = useRef(false);
  useEffect(() => {
    if (initialRanRef.current) return;
    initialRanRef.current = true;
    const initial = searchToLabParams(new URLSearchParams(window.location.hash.split('?')[1] ?? ''));
    if (initial.query.trim()) {
      setForm(initial);
      void runProbeRef.current(initial);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [spaceId]);

  const retryTrace = async (f: LabFrame) => {
    if (!f.context || !spaceId) return;
    const traceSpaceId = f.context.snapshot_commits?.[0]?.space_id ?? spaceId;
    try {
      const tr = await callTool<{ records: { pack_id: string; trace: TraceData }[] }>('memtrace_inspect', {
        kind: 'why_recalled',
        space_id: traceSpaceId,
        pack_id: f.context.pack_id,
        limit: 5,
      });
      const rec = (tr.records ?? []).find((r) => r.pack_id === f.context!.pack_id);
      if (rec?.trace) {
        const patched: LabFrame = { ...f, trace: rec.trace, traceError: null };
        useLabStore.setState((s) => {
          const list = s.framesBySpace[spaceId] ?? [];
          return { framesBySpace: { ...s.framesBySpace, [spaceId]: list.map((x) => (x.id === f.id ? patched : x)) } };
        });
        toast('已重新拉取到 retrieval_traces', 'success');
      } else {
        toast('该 pack_id 的 trace 仍为空', 'error');
      }
    } catch (e) {
      toast(`拉取 trace 失败：${formatErrorMessage(e)}`, 'error');
    }
  };

  const [viewTab, setViewTab] = useState('sections');
  const [rightTab, setRightTab] = useState('excluded');
  const [compareOpen, setCompareOpen] = useState(false);
  const [leftFrameId, setLeftFrameId] = useState('');
  const [rightFrameId, setRightFrameId] = useState('');

  const openCompare = () => {
    if (frames.length < 2) {
      toast('至少需要两个运行帧才能对比（修改参数后再运行一次即可生成新帧）');
      return;
    }
    const lastTwo = frames.slice(-2);
    setLeftFrameId(lastTwo[0].id);
    setRightFrameId(lastTwo[lastTwo.length - 1].id);
    setCompareOpen(true);
  };

  const timeSliceText = form.asOfEnabled
    ? `as_of: valid=${form.validAtLocal || '当前'} · known=${form.knownAtLocal || '最新'}`
    : undefined;

  return (
    <div className="space-y-3">
      <ScopeBanner space={space} timeSliceText={timeSliceText} effectiveScopes={accessQ.data?.effective_scopes} />

      {/* Frame strip */}
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-slate-200 bg-white px-3 py-2 dark:border-slate-800 dark:bg-slate-900">
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="mr-1 text-xs font-semibold text-slate-500">对比帧:</span>
          {frames.length === 0 && <span className="text-xs text-slate-400">尚无运行帧（每次运行会自动保留为一帧，最多保留最近 12 帧）</span>}
          {frames.map((f) => {
            const active = activeFrame?.id === f.id;
            return (
              <button
                key={f.id}
                type="button"
                data-testid={`frame-chip-${f.label}`}
                onClick={() => setActive(spaceId, f.id)}
                title={`${f.mode} · ${presetLabel(f.params.channels)} · query="${f.params.query}" · 点击切换到该帧`}
                className={`flex items-center gap-1.5 rounded-md border px-2 py-1 text-xs font-medium transition-colors ${
                  active
                    ? 'border-blue-500 bg-blue-50 text-blue-700 dark:bg-blue-950/50 dark:text-blue-300'
                    : 'border-slate-200 text-slate-600 hover:bg-slate-50 dark:border-slate-700 dark:text-slate-300 dark:hover:bg-slate-800'
                }`}
              >
                <span className="font-mono font-bold">{f.label}</span>
                <span className="text-[11px] opacity-80">{f.mode === 'recall' ? 'recall' : presetLabel(f.params.channels)}</span>
                {f.error ? (
                  <Badge tone="red">失败</Badge>
                ) : (
                  typeof frameUsedTokens(f) === 'number' && (
                    <span className="font-mono text-[10px] text-slate-400">{frameUsedTokens(f)}t</span>
                  )
                )}
              </button>
            );
          })}
        </div>
        <div className="flex items-center gap-2">
          <Button size="sm" variant="secondary" onClick={openCompare} data-testid="open-compare-btn" disabled={frames.length < 2}>
            <GitCompare className="h-3.5 w-3.5" /> 并排对比两帧
          </Button>
          <Button size="sm" variant="ghost" disabled={frames.length === 0} onClick={() => clearFrames(spaceId)}>
            <Trash2 className="h-3.5 w-3.5" /> 清空帧
          </Button>
        </div>
      </div>

      <div className="grid grid-cols-1 items-start gap-3 xl:grid-cols-[285px_minmax(0,1fr)_320px]">
        {/* LEFT: Parameters */}
        <Card title={<span className="flex items-center gap-1.5"><FlaskConical className="h-3.5 w-3.5 text-blue-600" /> 探针参数</span>} className="text-xs">
          <div className="space-y-3">
            <div>
              <span className="field-label">模式</span>
              <div className="flex gap-1.5">
                <Button size="sm" variant={form.mode === 'context' ? 'primary' : 'secondary'} className="flex-1" onClick={() => setForm((f) => ({ ...f, mode: 'context' }))}>
                  ContextPack
                </Button>
                <Button size="sm" variant={form.mode === 'recall' ? 'primary' : 'secondary'} className="flex-1" onClick={() => setForm((f) => ({ ...f, mode: 'recall' }))}>
                  纯 Recall
                </Button>
              </div>
            </div>

            <div>
              <label className="field-label" htmlFor="lab-query-input">Query *</label>
              <Textarea
                id="lab-query-input"
                rows={3}
                value={form.query}
                onChange={(e) => setForm((f) => ({ ...f, query: e.target.value }))}
                placeholder="例如：用户现在住在哪个城市？"
                className="text-xs"
              />
            </div>

            <div>
              <span className="field-label">策略预设（一键改 channels）</span>
              <div className="flex flex-wrap gap-1">
                {PRESETS.map((p) => (
                  <button
                    key={p.key}
                    type="button"
                    data-testid={`preset-${p.key.replace('_only', '')}`}
                    onClick={() => setForm((f) => ({ ...f, channels: [...p.channels] }))}
                    className={`rounded border px-1.5 py-0.5 font-mono text-[11px] ${
                      presetLabel(form.channels) === p.key
                        ? 'border-blue-600 bg-blue-50 text-blue-700 dark:bg-blue-950/50 dark:text-blue-300'
                        : 'border-slate-200 text-slate-500 dark:border-slate-700 dark:text-slate-400'
                    }`}
                  >
                    {p.label}
                  </button>
                ))}
              </div>
            </div>

            <div>
              <span className="field-label">检索通道 channels（至少 1 个）</span>
              <div className="grid grid-cols-2 gap-1.5">
                {CHANNELS.map((c) => (
                  <label key={c} className="flex items-center gap-1.5 rounded border border-slate-200 px-2 py-1 font-mono text-xs dark:border-slate-700">
                    <input
                      type="checkbox"
                      checked={form.channels.includes(c)}
                      onChange={() =>
                        setForm((f) => ({
                          ...f,
                          channels: f.channels.includes(c) ? f.channels.filter((x) => x !== c) : [...f.channels, c],
                        }))
                      }
                    />
                    {c}
                  </label>
                ))}
              </div>
            </div>

            <div>
              <span className="field-label">记忆类型 memory_types</span>
              <div className="space-y-1">
                {(['episodic', 'semantic', 'procedural'] as MemoryType[]).map((mt) => (
                  <label key={mt} className="flex items-center gap-1.5 text-xs">
                    <input
                      type="checkbox"
                      checked={form.memoryTypes.includes(mt)}
                      onChange={() =>
                        setForm((f) => ({
                          ...f,
                          memoryTypes: f.memoryTypes.includes(mt) ? f.memoryTypes.filter((x) => x !== mt) : [...f.memoryTypes, mt],
                        }))
                      }
                    />
                    {mt === 'episodic' ? '情景 episodic' : mt === 'semantic' ? '语义事实 semantic' : '程序技能 procedural'}
                  </label>
                ))}
                <details className="text-[11px] text-slate-500">
                  <summary className="cursor-pointer">更多 memory_types 类型</summary>
                  <div className="mt-1 space-y-1 pl-2">
                    {MEMORY_TYPES.filter((m) => !['episodic', 'semantic', 'procedural'].includes(m)).map((mt) => (
                      <label key={mt} className="flex items-center gap-1.5">
                        <input
                          type="checkbox"
                          checked={form.memoryTypes.includes(mt)}
                          onChange={() =>
                            setForm((f) => ({
                              ...f,
                              memoryTypes: f.memoryTypes.includes(mt) ? f.memoryTypes.filter((x) => x !== mt) : [...f.memoryTypes, mt],
                            }))
                          }
                        />
                        {mt}
                      </label>
                    ))}
                  </div>
                </details>
              </div>
            </div>

            {form.mode === 'context' && (
              <div>
                <div className="flex items-center justify-between">
                  <label className="field-label mb-0">token_budget</label>
                  <Input
                    type="number"
                    min={128}
                    max={1000000}
                    value={form.tokenBudget}
                    onChange={(e) => setForm((f) => ({ ...f, tokenBudget: Math.max(128, Number(e.target.value) || 128) }))}
                    className="w-24 py-0.5 text-xs"
                  />
                </div>
                <input
                  type="range"
                  min={256}
                  max={8000}
                  step={128}
                  value={Math.min(8000, form.tokenBudget)}
                  onChange={(e) => setForm((f) => ({ ...f, tokenBudget: Number(e.target.value) }))}
                  className="mt-1.5 w-full"
                  aria-label="预算滑块"
                />
                <div className="flex gap-1">
                  {[512, 2000, 4000, 8000].map((b) => (
                    <button key={b} type="button" onClick={() => setForm((f) => ({ ...f, tokenBudget: b }))} className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] dark:bg-slate-800">
                      {b}
                    </button>
                  ))}
                </div>
              </div>
            )}

            <div className="flex items-center justify-between">
              <label className="field-label mb-0">top_k（候选池大小）</label>
              <Input
                type="number"
                min={1}
                max={200}
                value={form.topK}
                onChange={(e) => setForm((f) => ({ ...f, topK: Math.min(200, Math.max(1, Number(e.target.value) || 1)) }))}
                className="w-20 py-0.5 text-xs"
              />
            </div>

            <div className="space-y-1.5 rounded bg-slate-50 p-2 dark:bg-slate-800/50">
              <label className="flex items-center gap-1.5 text-xs" title="默认关闭。disputed（冲突争议中）事实默认不进入上下文，勾选此开关可对比验证">
                <input type="checkbox" checked={form.includeDisputed} onChange={(e) => setForm((f) => ({ ...f, includeDisputed: e.target.checked }))} />
                包含 disputed 冲突事实
              </label>
              {form.mode === 'context' && (
                <label className="flex items-center gap-1.5 text-xs">
                  <input type="checkbox" checked={form.includeProvenance} onChange={(e) => setForm((f) => ({ ...f, includeProvenance: e.target.checked }))} />
                  include_provenance
                </label>
              )}
            </div>

            <div>
              <label className="field-label">挂载视角（B 视角预览）</label>
              <Select
                value={form.mountKind}
                onChange={(e) => setForm((f) => ({ ...f, mountKind: e.target.value as LabParams['mountKind'] }))}
                className="w-full text-xs"
              >
                <option value="none">本空间直接读取（space_ids）</option>
                <option value="mount_id">按 mount_id（显式挂载句柄）</option>
                <option value="mount_profile_id">按 mount_profile_id（MountProfile）</option>
              </Select>
              {form.mountKind === 'mount_id' && (
                <Select
                  value={form.mountId}
                  onChange={(e) => setForm((f) => ({ ...f, mountId: e.target.value }))}
                  className="mt-1.5 w-full text-xs"
                  aria-label="选择 mount_id"
                >
                  <option value="">选择挂载句柄…</option>
                  {(mountsQ.data ?? []).map((m) => (
                    <option key={m.mount_id} value={m.mount_id}>
                      {m.mode} · {m.mount_id.slice(0, 12)}…（空间 {shortId(m.space_id, 6)}）
                    </option>
                  ))}
                </Select>
              )}
              {form.mountKind === 'mount_profile_id' && (
                <Input
                  value={form.mountProfileId}
                  onChange={(e) => setForm((f) => ({ ...f, mountProfileId: e.target.value }))}
                  placeholder="mprof_…"
                  className="mt-1.5 font-mono text-xs"
                />
              )}
            </div>

            <details className="rounded border border-slate-200 p-2 dark:border-slate-700">
              <summary className="cursor-pointer font-semibold text-slate-600 dark:text-slate-300">高级：双时态 as_of {form.asOfEnabled ? '（已启用）' : ''} 与 tool_manifest</summary>
              <div className="mt-2 space-y-2">
                <label className="flex items-center gap-1.5">
                  <input type="checkbox" checked={form.asOfEnabled} onChange={(e) => setForm((f) => ({ ...f, asOfEnabled: e.target.checked }))} />
                  启用历史时间切片 as_of
                </label>
                {form.asOfEnabled && (
                  <div className="space-y-1.5">
                    <label className="block text-[11px] text-slate-500">valid_at（业务有效时间，本地时区转 UTC）</label>
                    <Input type="datetime-local" value={form.validAtLocal} onChange={(e) => setForm((f) => ({ ...f, validAtLocal: e.target.value }))} className="text-xs" />
                    <label className="block text-[11px] text-slate-500">known_at（认知/事务时间，留空为最新认知）</label>
                    <Input type="datetime-local" value={form.knownAtLocal} onChange={(e) => setForm((f) => ({ ...f, knownAtLocal: e.target.value }))} className="text-xs" />
                  </div>
                )}
                {form.mode === 'context' && (
                  <div>
                    <label className="block text-[11px] text-slate-500">tool_manifest（可选 JSON 数组，用于技能绑定）</label>
                    <Textarea
                      rows={3}
                      value={form.toolManifestText}
                      onChange={(e) => setForm((f) => ({ ...f, toolManifestText: e.target.value }))}
                      placeholder='[{"name":"search_orders"}]'
                      className="font-mono text-[11px]"
                    />
                  </div>
                )}
              </div>
            </details>

            {paramError && <ErrorState compact error={new Error(paramError)} />}

            <Button
              variant="primary"
              className="w-full"
              loading={running}
              onClick={() => void runProbe()}
              data-testid="run-probe-btn"
            >
              <Play className="h-3.5 w-3.5" /> 运行探针 (⌘/Ctrl+↵)
            </Button>
            <p className="text-[11px] leading-relaxed text-slate-400">修改参数不会清除已有帧。改完点「运行探针」生成新帧，再点上方「并排对比两帧」看差异。</p>
          </div>
        </Card>

        {/* MIDDLE: ContextPack / Recall output */}
        <div className="min-w-0 space-y-3">
          {!activeFrame && (
            <Card>
              <EmptyState
                title="输入查询并点击「运行探针」开始调试"
                hint="支持 ContextPack 组装（含预算裁剪与 trace）与纯 Recall 检索（返回通道排名 channel_ranks）。"
                action={<Button variant="primary" size="sm" onClick={() => { setForm((f) => ({ ...f, query: '用户现在住在哪个城市？' })); }}>填入示例问题</Button>}
              />
            </Card>
          )}

          {activeFrame?.error && (
            <Card title={`运行帧 ${activeFrame.label} · 请求失败`}>
              <div className="mb-2 text-xs text-slate-500">入参快照：{JSON.stringify(activeFrame.params)}</div>
              <ErrorState compact error={new Error(activeFrame.error)} />
            </Card>
          )}

          {activeFrame && !activeFrame.error && activeFrame.mode === 'context' && activeFrame.context && (
            <Card
              title={
                <span className="flex flex-wrap items-center gap-2">
                  <span>{activeFrame.label} · ContextPack 输出</span>
                  <span className="font-mono text-[11px] font-normal text-slate-400">pack: {shortId(activeFrame.context.pack_id, 10)}</span>
                </span>
              }
              actions={
                <Button
                  size="sm"
                  variant="ghost"
                  data-testid="copy-context-text-btn"
                  onClick={() => {
                    navigator.clipboard?.writeText(activeFrame.context!.text).then(() => toast('已复制完整注入文本', 'success')).catch(() => {});
                  }}
                >
                  复制 text
                </Button>
              }
            >
              <BudgetHeader ctx={activeFrame.context} durationMs={activeFrame.durationMs} />

              <div className="my-3">
                <Tabs
                  value={viewTab}
                  onChange={setViewTab}
                  items={[
                    { value: 'sections', label: `结构化 sections (${activeFrame.context.sections.reduce((n, s) => n + s.items.length, 0)})` },
                    { value: 'text', label: '注入文本 text' },
                    { value: 'json', label: '原始 JSON' },
                  ]}
                />
              </div>

              {viewTab === 'text' && (
                <div>
                  <p className="mb-2 text-[11px] text-slate-500">以下为引擎渲染好、直接注入模型的完整上下文字符串（原样展示，HTML 已转义）：</p>
                  <pre data-testid="context-text-pre" className="mono-block max-h-[58vh] overflow-auto text-xs leading-6">{activeFrame.context.text}</pre>
                </div>
              )}

              {viewTab === 'json' && (
                <pre className="mono-block max-h-[58vh] overflow-auto">{JSON.stringify(activeFrame.context, null, 2)}</pre>
              )}

              {viewTab === 'sections' && (
                <div className="max-h-[58vh] space-y-4 overflow-y-auto pr-1">
                  {activeFrame.context.sections.length === 0 && (
                    <EmptyState title="本次 ContextPack 未纳入任何条目" hint="可能全部被过滤、处于 disputed 隐藏状态或因预算/记忆类型选择被排除——查看右侧 Trace 面板确认原因。" />
                  )}
                  {activeFrame.context.sections.map((sec) => (
                    <div key={sec.section}>
                      <div className="mb-1.5 flex items-center justify-between">
                        <div className="flex items-center gap-2">
                          <span className="font-mono text-xs font-semibold text-slate-700 dark:text-slate-200">&lt;{sec.section}&gt;</span>
                          <StatusBadge value={sec.section} showRaw={false} />
                          <span className="text-xs text-slate-400">{sec.items.length} 条</span>
                        </div>
                      </div>
                      <div className="space-y-2">
                        {sec.items.map((it, idx) => (
                          <ContextItemCard
                            key={`${it.uri}:${idx}`}
                            item={it}
                            index={idx + 1}
                            trace={activeFrame.trace}
                            selected={selectedItem?.uri === it.uri}
                            onSelect={(item) => {
                              setSelectedItem(item);
                              setSelectedTraceItem(activeFrame.trace?.items?.find((t) => t.uri === item.uri) ?? null);
                            }}
                          />
                        ))}
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </Card>
          )}

          {activeFrame && !activeFrame.error && activeFrame.mode === 'recall' && activeFrame.recall && (
            <Card
              title={
                <span>
                  {activeFrame.label} · Recall 候选结果 ({activeFrame.recall.results.length}){' '}
                  <span className="font-mono text-[11px] font-normal text-slate-400">channels: {activeFrame.params.channels.join(',')}</span>
                </span>
              }
            >
              <div className="mb-3 flex flex-wrap items-center gap-2 text-xs">
                <Badge tone={activeFrame.recall.partial ? 'amber' : 'green'}>partial={String(activeFrame.recall.partial)}</Badge>
                {activeFrame.recall.underfilled !== undefined && <Badge tone="slate">underfilled={String(activeFrame.recall.underfilled)}</Badge>}
                <span className="text-slate-500">耗时 {activeFrame.durationMs} ms</span>
                <span className="text-slate-400">已开启 explain=true（每条结果附带 channel_ranks）</span>
              </div>
              <div className="max-h-[62vh] space-y-2 overflow-y-auto pr-1">
                {activeFrame.recall.results.length === 0 && <EmptyState title="Recall 返回 0 条结果" hint="可尝试勾选 include_disputed、切换通道或检查 as_of 时间切片。" />}
                {activeFrame.recall.results.map((it, i) => (
                  <ContextItemCard
                    key={`${it.uri}:${i}`}
                    item={it}
                    index={i + 1}
                    trace={undefined}
                    selected={selectedItem?.uri === it.uri}
                    onSelect={(item) => {
                      setSelectedItem(item);
                      setSelectedTraceItem(null);
                    }}
                  />
                ))}
              </div>
            </Card>
          )}
        </div>

        {/* RIGHT: Trace & diagnostics */}
        <Card title="召回诊断 Trace 与预算" className="text-xs">
          {(!activeFrame || activeFrame.error) && (
            <p className="text-xs text-slate-500">运行探针后，此处展示 ContextPack 的 included / exclude_reason 预算裁剪 trace 与选中条目详情。</p>
          )}

          {activeFrame && !activeFrame.error && activeFrame.mode === 'recall' && (
            <div className="space-y-3">
              <div className="rounded bg-blue-50/70 p-2.5 text-xs leading-relaxed text-blue-900 dark:bg-blue-950/30 dark:text-blue-200">
                纯 Recall 模式返回排序候选 results 与 channel_ranks，不写入 context_packs / retrieval_traces（不会产生预算裁剪 trace）。点击左侧任一候选可在下方查看详情。
              </div>
              {selectedItem ? <SelectedItemDetail item={selectedItem} traceItem={null} /> : <p className="text-slate-400">尚未选中候选条目。</p>}
            </div>
          )}

          {activeFrame && !activeFrame.error && activeFrame.mode === 'context' && activeFrame.context && (
            <div className="space-y-3">
              <TraceSummaryPanel
                frame={activeFrame}
                onRetryTrace={() => void retryTrace(activeFrame)}
                onSelectTrace={(ti) => {
                  setSelectedTraceItem(ti);
                  const matched = activeFrame.context?.sections.flatMap((s) => s.items).find((it) => it.uri === ti.uri) ?? null;
                  setSelectedItem(matched);
                }}
                selectedTraceItem={selectedTraceItem}
                rightTab={rightTab}
                setRightTab={setRightTab}
              />

              <div className="border-t border-slate-200 pt-3 dark:border-slate-800">
                <div className="mb-2 font-semibold text-slate-700 dark:text-slate-200">选中条目 / Trace 详情</div>
                {selectedItem || selectedTraceItem ? (
                  <SelectedItemDetail item={selectedItem} traceItem={selectedTraceItem} />
                ) : (
                  <p className="text-slate-400">在中间 sections 点击条目，或在上方点击一条 trace 记录查看详情与溯源。</p>
                )}
              </div>
            </div>
          )}
        </Card>
      </div>

      {compareOpen && (
        <CompareModal
          open={compareOpen}
          onClose={() => setCompareOpen(false)}
          frames={frames}
          leftId={leftFrameId}
          rightId={rightFrameId}
          setLeftId={setLeftFrameId}
          setRightId={setRightFrameId}
        />
      )}
    </div>
  );
}

function BudgetHeader({ ctx, durationMs }: { ctx: ContextOutput; durationMs: number }) {
  const pct = Math.min(100, (ctx.used_tokens / Math.max(1, ctx.budget_tokens)) * 100);
  return (
    <div className="rounded-md border border-slate-100 bg-slate-50/80 p-3 dark:border-slate-800 dark:bg-slate-800/30">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
        <span className="font-semibold text-slate-700 dark:text-slate-200">
          token 预算: <span className="font-mono text-sm text-slate-900 dark:text-white">{ctx.used_tokens}</span> / {ctx.budget_tokens}{' '}
          <span className="font-mono text-slate-400">({pct.toFixed(1)}%)</span>
        </span>
        <div className="flex items-center gap-2">
          <Badge tone={ctx.partial ? 'amber' : 'green'}>{ctx.partial ? 'partial=true（部分裁剪）' : '完整组装 (partial=false)'}</Badge>
          <span className="text-[11px] text-slate-400">{durationMs} ms</span>
        </div>
      </div>
      <div className="mt-2 h-2 w-full overflow-hidden rounded-full bg-slate-200 dark:bg-slate-700">
        <div className={`h-full ${ctx.partial ? 'bg-amber-500' : 'bg-blue-600'}`} style={{ width: `${pct}%` }} />
      </div>
      {ctx.partial && (
        <p className="mt-2 text-xs text-amber-700 dark:text-amber-300">
          ⚠ partial=true：引擎未能在 token 预算内装下全部候选，部分候选被排除。右侧 Trace 面板列出排除原因（如 over_budget）。
        </p>
      )}
      {ctx.warnings.length > 0 && (
        <div className="mt-2 space-y-1 rounded border border-amber-200 bg-amber-50 p-2 text-xs text-amber-900 dark:border-amber-800 dark:bg-amber-950/30 dark:text-amber-200">
          <div className="font-semibold">warnings ({ctx.warnings.length})</div>
          {ctx.warnings.map((w, i) => (
            <div key={i} className="font-mono text-[11px]">• {w}</div>
          ))}
        </div>
      )}
      <div className="mt-2 flex flex-wrap items-center justify-between text-[11px] text-slate-500">
        <span>token 口径为引擎估算（非特定模型 tokenizer 精确值）</span>
        <span className="font-mono">causal_token: {shortId(ctx.causal_token, 14)}</span>
      </div>
    </div>
  );
}

function ContextItemCard({
  item,
  index,
  trace,
  selected,
  onSelect,
}: {
  item: ContextItem;
  index: number;
  trace?: TraceData | null;
  selected: boolean;
  onSelect: (item: ContextItem) => void;
}) {
  const openDetail = useOpenDetail();
  const parsed = parseMemoryUri(item.uri);
  const ranks = ranksForItem(item, trace);

  return (
    <div
      onClick={() => onSelect(item)}
      className={`cursor-pointer rounded-md border p-2.5 text-xs transition-colors ${
        selected ? 'border-blue-500 bg-blue-50/40 ring-1 ring-blue-300 dark:border-blue-600 dark:bg-blue-950/20' : 'border-slate-200 hover:border-slate-300 dark:border-slate-800'
      }`}
    >
      <div className="mb-1 flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5">
          <span className="font-mono text-[11px] font-bold text-slate-400">#{index}</span>
          <ContextItemBadges item={item} />
        </div>
        <ScoreText score={item.score} />
      </div>
      <p className="whitespace-pre-wrap break-words leading-relaxed text-slate-800 dark:text-slate-100">{item.text}</p>
      <div className="mt-1.5 flex flex-wrap items-center justify-between gap-2 text-[11px]">
        <ChannelRanks ranks={ranks} />
        <div className="flex items-center gap-2" onClick={(e) => e.stopPropagation()}>
          {item.experiencer_id && <span className="font-mono text-slate-400">exp: {item.experiencer_id}</span>}
          {parsed && (
            <button
              type="button"
              className="text-blue-600 hover:underline dark:text-blue-400"
              onClick={() => openDetail({ spaceId: parsed.spaceId, kind: parsed.itemKind, id: parsed.id, revId: item.revision_id })}
            >
              查看溯源/详情 →
            </button>
          )}
        </div>
      </div>
      {item.citations && item.citations.length > 0 && (
        <div className="mt-1.5 space-y-0.5 border-t border-slate-100 pt-1 text-[11px] text-slate-500 dark:border-slate-800">
          {item.citations.slice(0, 2).map((c, i) => (
            <div key={i} className="flex items-center gap-2 truncate">
              <span className="font-mono text-[10px] text-slate-400">cite {shortId(c.episode_id, 8)}</span>
              {c.quote && <span className="truncate italic">“{c.quote}”</span>}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

function TraceSummaryPanel({
  frame,
  onRetryTrace,
  onSelectTrace,
  selectedTraceItem,
  rightTab,
  setRightTab,
}: {
  frame: LabFrame;
  onRetryTrace: () => void;
  onSelectTrace: (t: TraceItem) => void;
  selectedTraceItem: TraceItem | null;
  rightTab: string;
  setRightTab: (v: string) => void;
}) {
  const summary = summarizeTrace(frame.trace);
  const traceItems = frame.trace?.items ?? [];

  return (
    <div className="space-y-3">
      {!summary && (
        <div className="rounded border border-amber-200 bg-amber-50 p-2.5 text-xs text-amber-900 dark:border-amber-800 dark:bg-amber-950/30 dark:text-amber-200">
          <p>{frame.traceError ?? '未加载到 trace 数据。'}</p>
          <Button size="sm" variant="secondary" className="mt-2" onClick={onRetryTrace}>
            重试拉取 trace
          </Button>
        </div>
      )}

      {summary && (
        <>
          <div className="rounded-md bg-slate-50 p-2.5 dark:bg-slate-800/50">
            <div className="flex items-center justify-between">
              <span className="font-semibold">trace 统计（共 {summary.total} 条候选）</span>
              <span className="text-[11px] text-slate-500">trace token: {String(frame.trace?.used_tokens ?? frame.context?.used_tokens ?? '—')}</span>
            </div>
            <div className="mt-2 flex flex-wrap gap-1.5">
              <Badge tone="green">纳入 {summary.includedCount}</Badge>
              <Badge tone={summary.excludedCount > 0 ? 'red' : 'slate'}>排除 {summary.excludedCount}</Badge>
              {Object.entries(summary.byReason).map(([reason, n]) => (
                <Badge key={reason} tone="amber">{reason}: {n}</Badge>
              ))}
            </div>
          </div>

          <Tabs
            value={rightTab}
            onChange={setRightTab}
            items={[
              { value: 'excluded', label: `排除项 (${summary.excludedCount})` },
              { value: 'all', label: `全部 trace (${traceItems.length})` },
            ]}
          />

          <div className="max-h-72 space-y-1.5 overflow-y-auto pr-1">
            {(rightTab === 'excluded' ? summary.excluded : traceItems).length === 0 && (
              <div className="rounded bg-emerald-50 p-2.5 text-emerald-800 dark:bg-emerald-950/30 dark:text-emerald-200">
                {rightTab === 'excluded' ? '没有条目被排除——所有候选均已纳入 ContextPack。' : 'trace 中没有候选记录。'}
              </div>
            )}
            {(rightTab === 'excluded' ? summary.excluded : traceItems).map((t, idx) => {
              const isSel = selectedTraceItem && selectedTraceItem.uri && selectedTraceItem.uri === t.uri;
              return (
                <div
                  key={`${t.id}:${idx}`}
                  onClick={() => onSelectTrace(t)}
                  className={`cursor-pointer rounded border p-2 text-[11px] ${
                    isSel ? 'border-blue-500 bg-blue-50/60 dark:bg-blue-950/30' : 'border-slate-200 hover:bg-slate-50 dark:border-slate-800 dark:hover:bg-slate-800/50'
                  }`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className={t.included ? 'font-semibold text-emerald-600' : 'font-semibold text-red-600'}>
                      {t.included ? '✓ 纳入' : `✗ 排除 (${t.exclude_reason || 'filtered'})`}
                    </span>
                    <span className="font-mono text-slate-500">score {formatScore(t.score)}</span>
                  </div>
                  <div className="mt-1">
                    <ChannelRanks ranks={t.channels} />
                  </div>
                </div>
              );
            })}
          </div>
        </>
      )}
    </div>
  );
}

function SelectedItemDetail({ item, traceItem }: { item: ContextItem | null; traceItem: TraceItem | null }) {
  const openDetail = useOpenDetail();
  const uri = item?.uri ?? traceItem?.uri;
  const parsed = parseMemoryUri(uri);

  return (
    <div className="space-y-2 text-xs">
      {traceItem && (
        <div className="flex flex-wrap items-center gap-1.5">
          <Badge tone={traceItem.included ? 'green' : 'red'}>{traceItem.included ? '已纳入 included=true' : '被排除 included=false'}</Badge>
          {traceItem.exclude_reason && <Badge tone="amber">reason: {traceItem.exclude_reason}</Badge>}
        </div>
      )}
      {item && <ContextItemBadges item={item} />}
      {item ? (
        <p className="whitespace-pre-wrap rounded bg-slate-50 p-2 leading-relaxed dark:bg-slate-800/60">{item.text}</p>
      ) : (
        <p className="rounded bg-slate-50 p-2 font-mono text-[11px] dark:bg-slate-800/60">
          uri: {traceItem?.uri ?? '—'}
          {'\n'}id: {traceItem?.id ?? '—'}
        </p>
      )}
      {traceItem?.channels && <ChannelRanks ranks={traceItem.channels} />}
      {item?.channel_ranks && <ChannelRanks ranks={item.channel_ranks} />}
      {item?.revision_id && <div className="font-mono text-[11px] text-slate-500">revision_id: {item.revision_id}</div>}
      {parsed ? (
        <Button size="sm" variant="outline" className="w-full" onClick={() => openDetail({ spaceId: parsed.spaceId, kind: parsed.itemKind, id: parsed.id, revId: item?.revision_id })}>
          查看溯源与原文详情 →
        </Button>
      ) : (
        <p className="text-[11px] text-slate-400">该条目的 uri 非标准实体/断言/Episode 类型（如上下文块），无单独详情抽屉。</p>
      )}
    </div>
  );
}

function CompareModal({
  open,
  onClose,
  frames,
  leftId,
  rightId,
  setLeftId,
  setRightId,
}: {
  open: boolean;
  onClose: () => void;
  frames: LabFrame[];
  leftId: string;
  rightId: string;
  setLeftId: (id: string) => void;
  setRightId: (id: string) => void;
}) {
  const openDetail = useOpenDetail();
  const [tab, setTab] = useState('onlyRight');

  const left = frames.find((f) => f.id === leftId) ?? frames[0];
  const right = frames.find((f) => f.id === rightId) ?? frames[frames.length - 1];

  const cmp = useMemo(() => {
    if (!left || !right || left.error || right.error) return null;
    return compareFrameItems(
      extractFrameItems({ kind: left.mode, context: left.context, recall: left.recall }),
      extractFrameItems({ kind: right.mode, context: right.context, recall: right.recall }),
    );
  }, [left, right]);

  const sharedChanged = cmp ? cmp.shared.filter((s) => s.scoreChanged || s.rankChanged) : [];

  const renderCard = (it: ContextItem, toneClass: string) => {
    const parsed = parseMemoryUri(it.uri);
    return (
      <div key={it.uri} className={`rounded-md border p-2.5 text-xs ${toneClass}`}>
        <div className="mb-1 flex items-center justify-between">
          <ContextItemBadges item={it} />
          <ScoreText score={it.score} />
        </div>
        <p className="whitespace-pre-wrap leading-relaxed">{it.text}</p>
        {parsed && (
          <button
            type="button"
            className="mt-1 text-blue-600 hover:underline dark:text-blue-400"
            onClick={() => {
              onClose();
              openDetail({ spaceId: parsed.spaceId, kind: parsed.itemKind, id: parsed.id, revId: it.revision_id });
            }}
          >
            查看溯源 →
          </button>
        )}
      </div>
    );
  };

  return (
    <Modal open={open} onClose={onClose} title="ContextPack / Recall 双帧对比 Diff" wide>
      <div className="space-y-4 text-xs">
        <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
          <div>
            <label className="field-label">左帧（基准 Baseline）</label>
            <Select value={left?.id ?? ''} onChange={(e) => setLeftId(e.target.value)} className="w-full">
              {frames.map((f) => (
                <option key={f.id} value={f.id}>
                  {f.label} · {f.mode} · {presetLabel(f.params.channels)} · budget {f.params.tokenBudget}
                </option>
              ))}
            </Select>
          </div>
          <div>
            <label className="field-label">右帧（对比目标 Target）</label>
            <Select value={right?.id ?? ''} onChange={(e) => setRightId(e.target.value)} className="w-full">
              {frames.map((f) => (
                <option key={f.id} value={f.id}>
                  {f.label} · {f.mode} · {presetLabel(f.params.channels)} · budget {f.params.tokenBudget}
                </option>
              ))}
            </Select>
          </div>
        </div>

        {left && right && (
          <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
            {[left, right].map((f, idx) => (
              <div key={f.id} className="rounded-md border border-slate-200 bg-slate-50 p-2.5 dark:border-slate-700 dark:bg-slate-800/40">
                <div className="font-semibold">{idx === 0 ? '左帧' : '右帧'} {f.label}</div>
                <div className="mt-1 break-words text-slate-600 dark:text-slate-300">query: {f.params.query}</div>
                <div className="mt-0.5 font-mono text-[11px] text-slate-500">
                  channels=[{f.params.channels.join(',')}] · token_budget={f.params.tokenBudget} · include_disputed={String(f.params.includeDisputed)}
                </div>
                {f.error ? (
                  <div className="mt-1 text-red-600">请求失败：{f.error}</div>
                ) : (
                  <div className="mt-1 font-mono">
                    {f.context ? `used ${f.context.used_tokens}/${f.context.budget_tokens} · partial=${f.context.partial}` : `results=${f.recall?.results.length ?? 0}`}
                  </div>
                )}
              </div>
            ))}
          </div>
        )}

        {(left?.error || right?.error || !cmp) ? (
          <div className="rounded-md border border-amber-300 bg-amber-50 p-3 text-amber-900 dark:border-amber-800 dark:bg-amber-950/30 dark:text-amber-200">
            <strong>提示：其中一帧请求失败。</strong>请求失败不等于返回了 0 条记忆，为避免得出“全被删除”的错误结论，本对比器不计算条目的增删差异。请修正失败帧参数后重试。
          </div>
        ) : (
          cmp && (
            <>
              <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
                <div className="rounded border border-slate-200 p-2.5 text-center dark:border-slate-700">
                  <div className="text-lg font-bold font-mono">{cmp.summary.leftCount} → {cmp.summary.rightCount}</div>
                  <div className="text-[11px] text-slate-500">条目数变化</div>
                </div>
                <div className="rounded border border-emerald-200 bg-emerald-50/60 p-2.5 text-center text-emerald-800 dark:border-emerald-800 dark:bg-emerald-950/30 dark:text-emerald-200">
                  <div className="text-lg font-bold font-mono">+{cmp.summary.onlyRightCount}</div>
                  <div className="text-[11px]">新增（仅右帧有）</div>
                </div>
                <div className="rounded border border-red-200 bg-red-50/60 p-2.5 text-center text-red-800 dark:border-red-800 dark:bg-red-950/30 dark:text-red-200">
                  <div className="text-lg font-bold font-mono">-{cmp.summary.onlyLeftCount}</div>
                  <div className="text-[11px]">消失（仅左帧有）</div>
                </div>
                <div className="rounded border border-slate-200 p-2.5 text-center dark:border-slate-700">
                  <div className="text-lg font-bold font-mono">{sharedChanged.length} / {cmp.summary.sharedCount}</div>
                  <div className="text-[11px] text-slate-500">分数变化 / 共同项</div>
                </div>
              </div>

              <Tabs
                value={tab}
                onChange={setTab}
                items={[
                  { value: 'onlyRight', label: `新增（仅右帧有） (${cmp.onlyInRight.length})` },
                  { value: 'onlyLeft', label: `消失（仅左帧有） (${cmp.onlyInLeft.length})` },
                  { value: 'changed', label: `共同但分数/排名变化 (${sharedChanged.length})` },
                ]}
              />

              <div className="max-h-[40vh] space-y-2 overflow-y-auto pr-1">
                {tab === 'onlyRight' &&
                  (cmp.onlyInRight.length > 0 ? cmp.onlyInRight.map((it) => renderCard(it, 'border-emerald-200 bg-emerald-50/30 dark:border-emerald-900')) : (
                    <EmptyState title="右帧相比左帧没有新增条目" />
                  ))}
                {tab === 'onlyLeft' &&
                  (cmp.onlyInLeft.length > 0 ? cmp.onlyInLeft.map((it) => renderCard(it, 'border-red-200 bg-red-50/30 dark:border-red-900')) : (
                    <EmptyState title="右帧相比左帧没有丢失条目" />
                  ))}
                {tab === 'changed' &&
                  (sharedChanged.length > 0 ? (
                    sharedChanged.map((s) => {
                      const parsed = parseMemoryUri(s.right.uri);
                      return (
                        <div key={s.key} className="rounded border border-slate-200 p-2.5 dark:border-slate-700">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <span className="font-mono font-semibold">
                              score: {formatScore(s.left.score)} → {formatScore(s.right.score)}
                            </span>
                            {parsed && (
                              <button
                                type="button"
                                className="text-blue-600 hover:underline"
                                onClick={() => {
                                  onClose();
                                  openDetail({ spaceId: parsed.spaceId, kind: parsed.itemKind, id: parsed.id });
                                }}
                              >
                                查看详情 →
                              </button>
                            )}
                          </div>
                          <p className="mt-1">{s.right.text}</p>
                        </div>
                      );
                    })
                  ) : (
                    <EmptyState title="共同条目的分数均无变化" />
                  ))}
              </div>
            </>
          )
        )}
      </div>
    </Modal>
  );
}
