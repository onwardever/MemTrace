import { useMemo, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useParams, useSearchParams } from 'react-router-dom';
import { Play, Plus, RotateCw } from 'lucide-react';
import { apiFetch, buildQuery, callTool } from '../api/client';
import type { CommitRecord, ContextBlockItem, JobItem, ProposalItem, SpaceSummary } from '../api/types';
import { useAuthStore } from '../auth/store';
import { useBranches, useSpaceAccess } from '../app/hooks';
import { formatDateTime, shortId } from '../lib/format';
import { ScopeBanner } from '../components/ScopeBanner';
import { StatusBadge } from '../components/StatusBadge';
import { ConfirmDialog } from '../components/ConfirmDialog';
import { useSpaces } from '../app/hooks';
import { Badge, Button, Card, EmptyState, ErrorState, Input, Modal, Select, Spinner, Textarea } from '../components/ui';
import { toast } from '../components/Toast';
import { useOpenDetail } from '../components/DetailDrawer';

function usePageSpace() {
  const { spaceId = '' } = useParams<{ spaceId: string }>();
  const spacesQ = useSpaces();
  const space = spacesQ.data?.spaces.find((s) => s.space_id === spaceId) ?? null;
  const accessQ = useSpaceAccess(spaceId);
  const branchesQ = useBranches(spaceId);
  const branchLabel = branchesQ.data?.branches.find((b) => b.branch_id === branchesQ.data.default_branch_id)?.name ?? 'main';
  return { spaceId, space, accessQ, branchLabel };
}

export function ContextBlocksPage() {
  const { spaceId, space, accessQ, branchLabel } = usePageSpace();
  const [editTarget, setEditTarget] = useState<ContextBlockItem | 'new' | null>(null);
  const blocksQ = useQuery({
    queryKey: ['context-blocks', spaceId],
    enabled: Boolean(spaceId),
    queryFn: ({ signal }) => apiFetch<{ blocks: ContextBlockItem[] }>(`/v1/context-blocks?space_id=${spaceId}`, { signal }),
  });

  const canWrite = (accessQ.data?.effective_scopes ?? []).includes('memory:write');

  return (
    <div>
      <ScopeBanner space={space} branchLabel={branchLabel} effectiveScopes={accessQ.data?.effective_scopes} />
      <Card
        title="上下文块 Context Blocks（核心记忆块）"
        actions={
          <Button size="sm" variant="primary" disabled={!canWrite} onClick={() => setEditTarget('new')} title={canWrite ? '新建上下文块' : '需要 memory:write 空间权限'}>
            <Plus className="h-3.5 w-3.5" /> 新建块
          </Button>
        }
      >
        <p className="mb-3 text-xs text-slate-500">
          上下文块会作为 core_blocks 注入 ContextPack。编辑使用 expected_version 乐观锁（PUT /v1/context-blocks），冲突时后端拒绝并返回 409。
        </p>
        {blocksQ.isLoading && <Spinner />}
        {blocksQ.isError && <ErrorState error={blocksQ.error} onRetry={() => blocksQ.refetch()} />}
        {blocksQ.data && blocksQ.data.blocks.length === 0 && <EmptyState title="暂无上下文块" hint="点击右上角新建块，创建一条核心背景设定。" />}
        {blocksQ.data && blocksQ.data.blocks.length > 0 && (
          <div className="space-y-2">
            {blocksQ.data.blocks.map((b) => (
              <div key={b.block_id} className="rounded-md border border-slate-200 p-3 text-xs dark:border-slate-800">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <span className="font-semibold text-sm">{b.label}</span>
                    <Badge tone="blue">{b.scope}</Badge>
                    {b.pinned && <Badge tone="amber">pinned 置顶</Badge>}
                    <span className="text-slate-400">version {b.version} · token_limit {b.token_limit}</span>
                  </div>
                  <Button size="sm" variant="secondary" disabled={!canWrite} onClick={() => setEditTarget(b)}>
                    编辑（乐观锁 v{b.version}）
                  </Button>
                </div>
                <pre className="mt-2 whitespace-pre-wrap font-sans text-xs text-slate-700 dark:text-slate-200">{b.content}</pre>
                <div className="mt-1 text-[11px] text-slate-400">write_policy: {b.write_policy} · 更新于 {formatDateTime(b.updated_at)}</div>
              </div>
            ))}
          </div>
        )}
      </Card>
      {editTarget && <BlockEditModal spaceId={spaceId} target={editTarget} onClose={() => setEditTarget(null)} />}
    </div>
  );
}

function BlockEditModal({ spaceId, target, onClose }: { spaceId: string; target: ContextBlockItem | 'new'; onClose: () => void }) {
  const tokenScopesForBlock = useAuthStore((s) => s.meta?.auth.token_scopes) ?? [];
  const isNew = target === 'new';
  const [label, setLabel] = useState(isNew ? 'notes' : target.label);
  const [content, setContent] = useState(isNew ? '' : target.content);
  const [tokenLimit, setTokenLimit] = useState(isNew ? 2000 : target.token_limit);
  const [scope, setScope] = useState(isNew ? 'space' : target.scope);
  const [sessionId, setSessionId] = useState(isNew ? '' : target.session_id ?? '');
  const [pinned, setPinned] = useState(isNew ? false : target.pinned);
  const [writePolicy, setWritePolicy] = useState(isNew ? 'agents_with_grant' : target.write_policy);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [err, setErr] = useState<unknown>(null);
  const queryClient = useQueryClient();

  const body: Record<string, unknown> = {
    space_id: spaceId,
    ...(isNew ? {} : { block_id: target.block_id }),
    scope,
    ...(scope === 'session' && sessionId.trim() ? { session_id: sessionId.trim() } : {}),
    label: label.trim() || 'notes',
    content,
    token_limit: tokenLimit,
    pinned,
    write_policy: writePolicy,
    ...(isNew ? {} : { expected_version: target.version }),
  };

  const mut = useMutation({
    mutationFn: () => apiFetch('/v1/context-blocks', { method: 'PUT', body }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ['context-blocks', spaceId] });
      setConfirmOpen(false);
      onClose();
      toast(isNew ? '上下文块已创建' : '上下文块已更新（version +1）', 'success');
    },
    onError: (e) => {
      setConfirmOpen(false);
      setErr(e);
    },
  });

  return (
    <>
      <Modal open={!confirmOpen} onClose={() => !mut.isPending && onClose()} title={isNew ? '新建上下文块' : `编辑上下文块（基于 version ${target.version}）`}>
        <div className="space-y-3 text-xs">
          <div className="grid grid-cols-2 gap-2">
            <div>
              <label className="field-label">标签 label</label>
              <Input value={label} onChange={(e) => setLabel(e.target.value)} />
            </div>
            <div>
              <label className="field-label">token_limit</label>
              <Input type="number" min={1} value={tokenLimit} onChange={(e) => setTokenLimit(Math.max(1, Number(e.target.value) || 1))} />
            </div>
            <div>
              <label className="field-label">作用范围 scope</label>
              <Select value={scope} onChange={(e) => setScope(e.target.value)} className="w-full">
                <option value="space">space</option>
                <option value="branch">branch</option>
                <option value="session">session</option>
              </Select>
            </div>
            {scope === 'session' && (
              <div>
                <label className="field-label">session_id</label>
                <Input value={sessionId} onChange={(e) => setSessionId(e.target.value)} />
              </div>
            )}
            <div>
              <label className="field-label">write_policy</label>
              <Select value={writePolicy} onChange={(e) => setWritePolicy(e.target.value)} className="w-full">
                <option value="agents_with_grant">agents_with_grant</option>
                <option value="owner_only">owner_only</option>
                <option value="consolidator_read_only">consolidator_read_only</option>
              </Select>
            </div>
          </div>
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={pinned} onChange={(e) => setPinned(e.target.checked)} />
            置顶 pinned
          </label>
          <div>
            <label className="field-label">内容 content</label>
            <Textarea rows={6} value={content} onChange={(e) => setContent(e.target.value)} />
          </div>
          {err != null && <ErrorState compact error={err} />}
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={onClose}>取消</Button>
            <Button variant="primary" onClick={() => setConfirmOpen(true)} disabled={!content.trim()}>下一步确认</Button>
          </div>
        </div>
      </Modal>
      <ConfirmDialog
        open={confirmOpen}
        level="L1"
        title={isNew ? '创建上下文块' : '更新上下文块'}
        consequences={[
          isNew ? '将新建一条 context_blocks 记录（version=1），并可在 ContextPack 的 core_blocks 分区注入。' : `将携带 expected_version=${isNew ? '-' : target.version} 提交更新；若期间已被他人修改，将返回版本冲突（409）而不是覆盖他人修改。`,
        ]}
        paramsPreview={{ ...body, content: `${content.slice(0, 120)}${content.length > 120 ? '…' : ''}` }}
        requiredTokenScopes={['memory:write']}
        currentTokenScopes={tokenScopesForBlock}
        busy={mut.isPending}
        onConfirm={() => {
          setErr(null);
          mut.mutate();
        }}
        onClose={() => setConfirmOpen(false)}
      />
    </>
  );
}

export function JobsPage() {
  const { spaceId, space, accessQ, branchLabel } = usePageSpace();
  const [searchParams, setSearchParams] = useSearchParams();
  const statusFilter = searchParams.get('status') ?? '';
  const jobsQ = useQuery({
    queryKey: ['jobs-list', spaceId, statusFilter],
    enabled: Boolean(spaceId),
    queryFn: ({ signal }) =>
      apiFetch<{ items: JobItem[]; next_cursor?: string | null; counts_by_status: Record<string, number> }>(
        `/v1/spaces/${spaceId}/jobs${buildQuery({ status: statusFilter || undefined, limit: 100 })}`,
        { signal },
      ),
  });
  const summaryQ = useQuery({
    queryKey: ['space-summary', spaceId],
    enabled: Boolean(spaceId),
    queryFn: ({ signal }) => apiFetch<SpaceSummary>(`/v1/spaces/${spaceId}/summary`, { signal }),
  });
  const [runConfirm, setRunConfirm] = useState(false);
  const [runErr, setRunErr] = useState<unknown>(null);
  const tokenScopes = useAuthStore((s) => s.meta?.auth.token_scopes) ?? [];
  const canRun = tokenScopes.includes('memory:admin') || tokenScopes.includes('memory:policy');
  const queryClient = useQueryClient();

  const runMut = useMutation({
    mutationFn: () => apiFetch<{ processed: number }>('/v1/worker/run', { method: 'POST' }),
    onSuccess: (res) => {
      setRunConfirm(false);
      toast(`后台任务批次处理完成：processed = ${res.processed}`, 'success');
      void queryClient.invalidateQueries({ queryKey: ['jobs-list'] });
      void queryClient.invalidateQueries({ queryKey: ['space-summary'] });
    },
    onError: (e) => {
      setRunConfirm(false);
      setRunErr(e);
    },
  });

  const counts = jobsQ.data?.counts_by_status ?? summaryQ.data?.jobs_by_status ?? {};
  const statuses = ['queued', 'leased', 'running', 'succeeded', 'failed', 'dead_letter', 'cancelled'];

  return (
    <div>
      <ScopeBanner space={space} branchLabel={branchLabel} effectiveScopes={accessQ.data?.effective_scopes} />
      <Card
        title="后台任务队列 Jobs（RLS 空间内）"
        actions={
          <>
            <Button size="sm" variant="ghost" onClick={() => jobsQ.refetch()}><RotateCw className="h-3.5 w-3.5" /> 刷新</Button>
            <Button size="sm" variant="primary" disabled={!canRun} onClick={() => setRunConfirm(true)} title={canRun ? '同步处理最多 128 个后台任务' : '需要 memory:admin 或 memory:policy Scope'}>
              <Play className="h-3.5 w-3.5" /> 手动处理一批任务
            </Button>
          </>
        }
      >
        {runErr ? <div className="mb-3"><ErrorState compact error={runErr} /></div> : null}
        <div className="mb-4 grid grid-cols-2 gap-2 sm:grid-cols-4 lg:grid-cols-7">
          {statuses.map((st) => {
            const n = counts[st] ?? 0;
            const active = statusFilter === st;
            return (
              <button
                key={st}
                type="button"
                onClick={() => {
                  const next = new URLSearchParams(searchParams);
                  if (st === statusFilter) next.delete('status');
                  else next.set('status', st);
                  setSearchParams(next);
                }}
                className={`rounded-md border p-2 text-center transition-colors ${
                  active ? 'border-blue-500 bg-blue-50 dark:bg-blue-950/40' : 'border-slate-200 hover:bg-slate-50 dark:border-slate-800 dark:hover:bg-slate-800/60'
                }`}
              >
                <div className={`text-lg font-bold font-mono ${st === 'dead_letter' && n > 0 ? 'text-red-600' : 'text-slate-800 dark:text-slate-100'}`}>{n}</div>
                <div className="text-[11px] text-slate-500">{st}</div>
              </button>
            );
          })}
        </div>

        {jobsQ.isLoading && <Spinner />}
        {jobsQ.isError && <ErrorState error={jobsQ.error} onRetry={() => jobsQ.refetch()} />}
        {jobsQ.data && jobsQ.data.items.length === 0 && <EmptyState title="没有匹配的后台任务" hint="可点击上方状态卡片切换过滤条件或清除筛选。" />}
        {jobsQ.data && jobsQ.data.items.length > 0 && (
          <div className="overflow-auto rounded-md border border-slate-200 dark:border-slate-800">
            <table className="w-full border-collapse text-sm">
              <thead>
                <tr>
                  <th className="grid-th">job_id</th>
                  <th className="grid-th">kind</th>
                  <th className="grid-th">status</th>
                  <th className="grid-th">重试 attempt</th>
                  <th className="grid-th">run_after / lease 到期</th>
                  <th className="grid-th">checkpoint</th>
                </tr>
              </thead>
              <tbody>
                {jobsQ.data.items.map((j) => (
                  <tr key={j.job_id} className="hover:bg-slate-50 dark:hover:bg-slate-800/40">
                    <td className="grid-td font-mono text-xs">{shortId(j.job_id, 10)}</td>
                    <td className="grid-td font-mono text-xs">{j.kind}</td>
                    <td className="grid-td"><StatusBadge value={j.status} /></td>
                    <td className="grid-td font-mono text-xs">{j.attempt} / {j.max_attempts}</td>
                    <td className="grid-td text-[11px] text-slate-500">
                      <div>{formatDateTime(j.run_after)}</div>
                      {j.lease_expires_at && <div>lease → {formatDateTime(j.lease_expires_at)}</div>}
                    </td>
                    <td className="grid-td max-w-xs truncate font-mono text-[11px]" title={JSON.stringify(j.checkpoint)}>
                      {JSON.stringify(j.checkpoint).slice(0, 80)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Card>

      <ConfirmDialog
        open={runConfirm}
        level="L2"
        title="手动触发一批后台任务处理"
        consequences={[
          '将调用 POST /v1/worker/run，在当前服务实例同步执行 engine.process_jobs_once("rest-worker", 128)，单次最多处理 128 个任务。',
          '大批量任务可能产生短时 CPU 与外部模型推理调用开销；处理结果会实时返回 processed 数量。',
        ]}
        paramsPreview={{ endpoint: '/v1/worker/run', max_batch: 128 }}
        requiredTokenScopes={[]}
        currentTokenScopes={tokenScopes}
        busy={runMut.isPending}
        onConfirm={() => {
          setRunErr(null);
          runMut.mutate();
        }}
        onClose={() => setRunConfirm(false)}
      />
    </div>
  );
}

export function ProposalsPage() {
  const { spaceId, space, accessQ, branchLabel } = usePageSpace();
  const [status, setStatus] = useState('pending');
  const [kind, setKind] = useState('');
  const [selected, setSelected] = useState<ProposalItem | null>(null);
  const openDetail = useOpenDetail();

  const propsQ = useQuery({
    queryKey: ['proposals-list', spaceId, status, kind],
    enabled: Boolean(spaceId),
    queryFn: ({ signal }) =>
      apiFetch<{ items: ProposalItem[]; next_cursor?: string | null }>(
        `/v1/spaces/${spaceId}/proposals${buildQuery({ status, kind: kind || undefined, limit: 100 })}`,
        { signal },
      ),
  });

  return (
    <div>
      <ScopeBanner space={space} branchLabel={branchLabel} effectiveScopes={accessQ.data?.effective_scopes} />
      <Card
        title="审批提案 Proposals（proposals 表只读视图）"
        actions={
          <Select value={kind} onChange={(e) => setKind(e.target.value)} className="text-xs" aria-label="提案类型">
            <option value="">全部 kind</option>
            {['activate_rule', 'promote_procedure', 'procedure_candidate_draft', 'branch_merge', 'observation', 'profile_page'].map((k) => (
              <option key={k} value={k}>{k}</option>
            ))}
          </Select>
        }
      >
        <div className="mb-3 flex flex-wrap items-center gap-1.5">
          {[
            { v: 'pending', l: '待审批 pending' },
            { v: 'approved', l: '已批准 approved' },
            { v: 'applied', l: '已执行 applied' },
            { v: 'rejected', l: '已拒绝 rejected' },
            { v: 'all', l: '全部状态' },
          ].map((t) => (
            <Button key={t.v} size="sm" variant={status === t.v ? 'primary' : 'secondary'} onClick={() => setStatus(t.v)}>
              {t.l}
            </Button>
          ))}
        </div>
        <p className="mb-3 rounded bg-slate-50 p-2.5 text-xs text-slate-500 dark:bg-slate-800/60 dark:text-slate-400">
          注：现有 memtrace_conflict(action="list") 只查冲突集 conflict_sets 而不列 proposals，本页使用控制台新增的 RLS 只读接口。P0 提供提案详情审阅与关联对象跳转；交互式批准/拒绝审批抽屉在 P1 审批台完整开放（引擎接口 memtrace_conflict approve/reject 已存在）。
        </p>

        {propsQ.isLoading && <Spinner />}
        {propsQ.isError && <ErrorState error={propsQ.error} onRetry={() => propsQ.refetch()} />}
        {propsQ.data && propsQ.data.items.length === 0 && <EmptyState title="该状态下没有提案" hint="规则写入或合并冲突产生提案后会在此出现（status='pending'）。" />}
        {propsQ.data && propsQ.data.items.length > 0 && (
          <div className="space-y-2">
            {propsQ.data.items.map((p) => (
              <div
                key={p.proposal_id}
                onClick={() => setSelected(p)}
                className="cursor-pointer rounded-md border border-slate-200 p-3 text-xs hover:border-blue-300 hover:bg-blue-50/30 dark:border-slate-800 dark:hover:bg-blue-950/10"
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <Badge tone="purple">{p.kind}</Badge>
                    <StatusBadge value={p.status} />
                    <span className="font-mono text-[11px] text-slate-400">{shortId(p.proposal_id, 14)}</span>
                  </div>
                  <span className="text-slate-500">{formatDateTime(p.created_at)} · by {p.created_by}</span>
                </div>
                <pre className="mt-1.5 truncate font-mono text-[11px] text-slate-600 dark:text-slate-300">{JSON.stringify(p.payload).slice(0, 140)}</pre>
              </div>
            ))}
          </div>
        )}
      </Card>

      <Modal open={Boolean(selected)} onClose={() => setSelected(null)} title="提案详情（只读）" wide>
        {selected && (
          <div className="space-y-3 text-xs">
            <div className="flex flex-wrap gap-2">
              <Badge tone="purple">{selected.kind}</Badge>
              <StatusBadge value={selected.status} />
              <span className="font-mono text-slate-500">{selected.proposal_id}</span>
            </div>
            <div>
              <div className="mb-1 font-semibold">payload</div>
              <pre className="mono-block max-h-64 overflow-auto">{JSON.stringify(selected.payload, null, 2)}</pre>
            </div>
            {selected.diff != null && Object.keys(selected.diff as object).length > 0 && (
              <div>
                <div className="mb-1 font-semibold">diff</div>
                <pre className="mono-block max-h-64 overflow-auto">{JSON.stringify(selected.diff, null, 2)}</pre>
              </div>
            )}
            <div className="flex justify-end gap-2">
              {typeof selected.payload.procedure_id === 'string' && (
                <Button
                  size="sm"
                  variant="secondary"
                  onClick={() => {
                    const pid = selected.payload.procedure_id as string;
                    setSelected(null);
                    openDetail({ spaceId, kind: 'procedure', id: pid });
                  }}
                >
                  查看关联程序详情
                </Button>
              )}
              <Button size="sm" onClick={() => setSelected(null)}>关闭</Button>
            </div>
          </div>
        )}
      </Modal>
    </div>
  );
}

export function CommitsInlineList({ spaceId, limit = 5 }: { spaceId: string; limit?: number }) {
  const commitsQ = useQuery({
    queryKey: ['inspect-history', spaceId, limit],
    enabled: Boolean(spaceId),
    queryFn: ({ signal }) =>
      callTool<{ kind: string; records: CommitRecord[] }>(
        'memtrace_inspect',
        { kind: 'history', space_id: spaceId, limit },
        { signal },
      ),
    select: (r) => r.records ?? [],
  });
  const items = commitsQ.data ?? [];
  const memo = useMemo(() => items, [items]);
  if (commitsQ.isLoading) return <Spinner />;
  if (commitsQ.isError) return <ErrorState compact error={commitsQ.error} />;
  if (memo.length === 0) return <div className="text-xs text-slate-400">暂无提交记录</div>;
  return (
    <div className="space-y-2">
      {memo.map((c) => (
        <div key={c.commit_id} className="flex items-start justify-between gap-3 rounded border border-slate-100 px-3 py-2 text-xs dark:border-slate-800">
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-mono font-bold text-blue-600 dark:text-blue-400">#{c.local_seq}</span>
              <span className="truncate font-medium text-slate-800 dark:text-slate-100">{c.reason || '(no reason)'}</span>
            </div>
            <div className="mt-0.5 font-mono text-[11px] text-slate-400">
              {c.author_principal_id ?? 'unknown'} · commit {shortId(c.commit_id, 10)}
            </div>
          </div>
          <span className="shrink-0 text-[11px] text-slate-500">{formatDateTime(c.committed_at)}</span>
        </div>
      ))}
    </div>
  );
}
