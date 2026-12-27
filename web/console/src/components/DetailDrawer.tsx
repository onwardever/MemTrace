import React, { createContext, useContext, useMemo, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link, useParams, useSearchParams } from 'react-router-dom';
import { ExternalLink } from 'lucide-react';
import { apiFetch, callTool } from '../api/client';
import type {
  AssertionDetail,
  AssertionRevision,
  EpisodeDetail,
  ProcedureDetail,
  ProvenanceRecord,
} from '../api/types';
import { useAuthStore } from '../auth/store';
import { buildQuoteSegments } from '../lib/quote';
import { displayObjectValue, formatDateTime, formatInterval, shortId } from '../lib/format';
import { diffLines, stringifyValue } from '../lib/diff';
import { correctActionSpec, missingScopes } from '../lib/permissions';
import { useBranches, useSpaceAccess } from '../app/hooks';
import { useUiStore } from '../app/uiStore';
import { Badge, Button, EmptyState, ErrorState, Input, Modal, Spinner, Tabs } from './ui';
import { StatusBadge } from './StatusBadge';
import { ConfirmDialog } from './ConfirmDialog';
import { QuoteHighlight } from './QuoteHighlight';
import { toast } from './Toast';

export type OpenDetailTarget = {
  spaceId: string;
  kind: 'episode' | 'assertion' | 'procedure';
  id: string;
  revId?: string;
};

const DetailNavContext = createContext<(t: OpenDetailTarget) => void>(() => {});

export function useOpenDetail() {
  return useContext(DetailNavContext);
}

export function DetailNavProvider({ children }: { children: React.ReactNode }) {
  const [, setSearchParams] = useSearchParams();
  const open = useMemo(
    () => (t: OpenDetailTarget) => {
      setSearchParams(
        (prev) => {
          const next = new URLSearchParams(prev);
          next.set('item', t.id);
          next.set('itemKind', t.kind);
          next.set('itemSpace', t.spaceId);
          if (t.revId) next.set('rev', t.revId);
          else next.delete('rev');
          return next;
        },
        { replace: false },
      );
    },
    [setSearchParams],
  );
  return <DetailNavContext.Provider value={open}>{children}</DetailNavContext.Provider>;
}

export function DetailDrawerHost() {
  const params = useParams<{ spaceId?: string }>();
  const [searchParams, setSearchParams] = useSearchParams();
  const itemId = searchParams.get('item');
  const itemKindRaw = searchParams.get('itemKind');
  const itemSpace = searchParams.get('itemSpace') ?? params.spaceId;
  const revId = searchParams.get('rev') ?? undefined;
  const kind = itemKindRaw === 'episode' || itemKindRaw === 'assertion' || itemKindRaw === 'procedure' ? itemKindRaw : null;

  const close = () => {
    setSearchParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        next.delete('item');
        next.delete('itemKind');
        next.delete('itemSpace');
        next.delete('rev');
        return next;
      },
      { replace: true },
    );
  };

  const title = kind === 'episode' ? '情景 Episode 详情' : kind === 'assertion' ? '语义断言详情与溯源' : '程序技能详情';

  return (
    <Modal open={Boolean(itemId && kind && itemSpace)} drawer onClose={close} title={title}>
      {itemId && kind && itemSpace && (
        <div key={`${itemSpace}:${kind}:${itemId}:${revId ?? ''}`}>
          <DetailBody spaceId={itemSpace} itemId={itemId} kind={kind} initialRevId={revId} />
        </div>
      )}
    </Modal>
  );
}

function FieldGrid({ rows }: { rows: [string, React.ReactNode][] }) {
  return (
    <div className="grid grid-cols-[112px_1fr] gap-x-3 gap-y-1.5 text-xs">
      {rows.map(([k, v]) => (
        <React.Fragment key={k}>
          <span className="text-slate-500 dark:text-slate-400">{k}</span>
          <span className="break-words text-slate-800 dark:text-slate-200">{v}</span>
        </React.Fragment>
      ))}
    </div>
  );
}

type CorrectMode = 'invalidate' | 'supersede' | 'correct' | 'erase' | 'restore';

type PendingAction = {
  targetKind: 'assertion' | 'episode' | 'procedure';
  mode: CorrectMode;
  itemId: string;
  expectedRevisionId?: string;
  defaultValueText?: string;
  entityValued?: boolean;
  currentLabel: string;
  spaceId: string;
};

function ActionDialog({
  action,
  onClose,
  onSuccess,
}: {
  action: PendingAction | null;
  onClose: () => void;
  onSuccess: (result?: Record<string, unknown>) => void;
}) {
  const accessQ = useSpaceAccess(action?.spaceId || undefined);
  const effectiveSpaceScopes = accessQ.data?.effective_scopes;
  const tokenScopes = useAuthStore((s) => s.meta?.auth.token_scopes) ?? [];
  const [reason, setReason] = useState('console manual governance');
  const [valueText, setValueText] = useState(action?.defaultValueText ?? '');
  const [entityIdText, setEntityIdText] = useState('');
  const [asJson, setAsJson] = useState(false);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [submitErr, setSubmitErr] = useState<unknown>(null);
  const queryClient = useQueryClient();

  const needsReplacement = Boolean(action && action.targetKind === 'assertion' && (action.mode === 'correct' || action.mode === 'supersede'));

  const payload = useMemo(() => {
    if (!action) return {};
    const p: Record<string, unknown> = {
      target_kind: action.targetKind,
      mode: action.mode,
      space_id: action.spaceId,
      item_id: action.itemId,
      reason: reason.trim() || 'console manual governance',
    };
    if (action.expectedRevisionId) p.expected_revision_id = action.expectedRevisionId;
    if (needsReplacement) {
      const repl: Record<string, unknown> = {};
      if (action.entityValued) {
        if (entityIdText.trim()) repl.object_entity_id = entityIdText.trim();
      } else {
        let val: unknown = valueText;
        if (asJson) {
          try {
            val = JSON.parse(valueText);
          } catch {
            val = valueText;
          }
        }
        repl.object_value = val;
      }
      repl.content = `corrected ${action.currentLabel} -> ${action.entityValued ? entityIdText.trim() : valueText}`.slice(0, 1000);
      p.replacement = repl;
    }
    return p;
  }, [action, reason, valueText, entityIdText, asJson, needsReplacement]);

  const mutation = useMutation({
    mutationFn: async (body: Record<string, unknown>) => callTool<Record<string, unknown>>('memtrace_correct', body),
    onSuccess: (res) => {
      setConfirmOpen(false);
      void queryClient.invalidateQueries();
      toast(`修正已生效（status=${String(res.status ?? 'applied')}${res.commit_id ? `，commit ${shortId(String(res.commit_id), 8)}` : ''}）`, 'success');
      onSuccess(res);
      onClose();
    },
    onError: (err) => {
      setConfirmOpen(false);
      setSubmitErr(err);
    },
  });

  if (!action) return null;
  const spec = correctActionSpec(action.targetKind, action.mode);
  const missingTok = missingScopes(tokenScopes, spec.requiredTokenScopes);
  const missingSpace = effectiveSpaceScopes ? missingScopes(effectiveSpaceScopes, spec.requiredSpaceScopes) : [];
  const precheckLoading = accessQ.isLoading;
  const precheckBlocked = precheckLoading || missingTok.length > 0 || missingSpace.length > 0;

  return (
    <>
      <Modal open={!confirmOpen} onClose={() => !mutation.isPending && onClose()} title={`${spec.label} · 参数填写`}>
        <div className="space-y-3 text-xs">
          <div className="rounded-md border border-slate-200 bg-slate-50 p-3 leading-relaxed dark:border-slate-700 dark:bg-slate-800/60">
            {spec.summary}
          </div>
          <FieldGrid
            rows={[
              ['target_kind / mode', <span className="font-mono">{action.targetKind} / {action.mode}</span>],
              ['目标标识 item_id', <span className="font-mono text-[11px]">{action.itemId}</span>],
              ['目标空间', <span className="font-mono text-[11px]">{action.spaceId}</span>],
              ...(action.expectedRevisionId
                ? ([['乐观锁 expected_rev', <span key="er" className="font-mono text-[11px]">{action.expectedRevisionId}</span>]] as [string, React.ReactNode][])
                : []),
              ['当前空间有效权限', effectiveSpaceScopes ? effectiveSpaceScopes.join(', ') : accessQ.isLoading ? '加载中…' : '未知'],
            ]}
          />
          {needsReplacement &&
            (action.entityValued ? (
              <div>
                <label className="field-label">新客体实体 ID (replacement.object_entity_id，UUID)</label>
                <Input value={entityIdText} onChange={(e) => setEntityIdText(e.target.value)} placeholder="UUID 格式实体 ID" className="font-mono text-xs" />
              </div>
            ) : (
              <div className="space-y-2">
                <div className="flex items-center justify-between">
                  <label className="field-label mb-0">新值 (replacement.object_value)</label>
                  <label className="flex items-center gap-1 text-[11px] text-slate-600 dark:text-slate-300">
                    <input type="checkbox" checked={asJson} onChange={(e) => setAsJson(e.target.checked)} />
                    按 JSON 解析（数字/布尔/对象）
                  </label>
                </div>
                <Input value={valueText} onChange={(e) => setValueText(e.target.value)} />
              </div>
            ))}
          <div>
            <label className="field-label">修正原因 (reason，必填写入审计)</label>
            <Input value={reason} onChange={(e) => setReason(e.target.value)} placeholder="说明为何修改（写入 commit 与审计记录）" />
          </div>
          {submitErr != null && (
            <div className="space-y-1.5">
              {submitErr instanceof Error && submitErr.message.includes('expected revision') && (
                <p className="rounded bg-amber-50 p-2 text-[11px] text-amber-900 dark:bg-amber-950/30 dark:text-amber-200">
                  这是乐观锁保护（409）：说明在你查看期间该断言已有更新的修订。本次未写入任何数据。请以「当前分支最新修订」为基线重试。
                </p>
              )}
              <ErrorState compact error={submitErr} />
            </div>
          )}
          <div className="flex justify-end gap-2 pt-1">
            <Button variant="ghost" onClick={onClose}>取消</Button>
            <Button
              variant={spec.level === 'L3' ? 'danger' : 'primary'}
              disabled={!reason.trim() || precheckBlocked || (needsReplacement && action.entityValued && !entityIdText.trim())}
              onClick={() => setConfirmOpen(true)}
            >
              下一步：核对参数并执行
            </Button>
          </div>
          {missingTok.length > 0 && <p className="text-[11px] text-red-600">Token 缺少 Scope：{missingTok.join(', ')}（服务端同样会拒绝）</p>}
          {missingSpace.length > 0 && <p className="text-[11px] text-red-600">当前身份在该空间缺少有效权限：{missingSpace.join(', ')}</p>}
        </div>
      </Modal>

      <ConfirmDialog
        open={confirmOpen}
        level={spec.level}
        title={spec.label}
        consequences={[
          spec.summary,
          action.targetKind === 'assertion'
            ? '断言修订本身不可变：本次不会执行 UPDATE 改值，而是追加新修订或新分支事件。'
            : action.targetKind === 'procedure'
              ? '程序生命周期状态属于 procedure_versions.status 状态字段更新；状态为非 active 时不会注入激活策略上下文。'
              : 'Episode 正文清除后仅在审计与元数据中保留墓碑记录；若设置了 legal_hold，数据库将拒绝擦除（MTX-LEGAL-HOLD）。',
        ]}
        paramsPreview={payload}
        requiredTokenScopes={spec.requiredTokenScopes}
        currentTokenScopes={tokenScopes}
        confirmKeyword={action.targetKind === 'episode' && action.mode === 'erase' ? action.itemId.slice(-6) : undefined}
        confirmLabel={spec.level === 'L3' ? '确认执行高风险操作' : '确认执行'}
        busy={mutation.isPending}
        onConfirm={() => {
          setSubmitErr(null);
          mutation.mutate(payload);
        }}
        onClose={() => setConfirmOpen(false)}
      />
    </>
  );
}

function DetailBody({
  spaceId,
  itemId,
  kind,
  initialRevId,
}: {
  spaceId: string;
  itemId: string;
  kind: 'episode' | 'assertion' | 'procedure';
  initialRevId?: string;
}) {
  const selectedBranch = useUiStore((s) => s.selectedBranchBySpace[spaceId]);
  const branchesQ = useBranches(spaceId);
  const branchId = selectedBranch ?? branchesQ.data?.default_branch_id ?? undefined;

  const episodeQ = useQuery({
    queryKey: ['console-episode', spaceId, itemId],
    enabled: kind === 'episode',
    queryFn: ({ signal }) => apiFetch<EpisodeDetail>(`/v1/spaces/${spaceId}/episodes/${itemId}`, { signal }),
  });
  const assertionQ = useQuery({
    queryKey: ['console-assertion', spaceId, itemId, branchId],
    enabled: kind === 'assertion',
    queryFn: ({ signal }) =>
      apiFetch<AssertionDetail>(`/v1/spaces/${spaceId}/assertions/${itemId}${branchId ? `?branch_id=${branchId}` : ''}`, { signal }),
  });
  const procedureQ = useQuery({
    queryKey: ['console-procedure', spaceId, itemId],
    enabled: kind === 'procedure',
    queryFn: ({ signal }) => apiFetch<ProcedureDetail>(`/v1/spaces/${spaceId}/procedures/${itemId}`, { signal }),
  });

  const q = kind === 'episode' ? episodeQ : kind === 'assertion' ? assertionQ : procedureQ;
  if (q.isLoading) return <Spinner label="正在加载详情…" />;
  if (q.isError) return <ErrorState error={q.error} onRetry={() => q.refetch()} />;

  return (
    <div>
      {kind === 'episode' && episodeQ.data && <EpisodeBody ep={episodeQ.data} />}
      {kind === 'assertion' && assertionQ.data && <AssertionBody detail={assertionQ.data} spaceId={spaceId} initialRevId={initialRevId} />}
      {kind === 'procedure' && procedureQ.data && <ProcedureBody detail={procedureQ.data} spaceId={spaceId} />}
    </div>
  );
}

function EpisodeBody({ ep }: { ep: EpisodeDetail }) {
  const [action, setAction] = useState<PendingAction | null>(null);
  const openDetail = useOpenDetail();
  const [showRawJson, setShowRawJson] = useState(false);
  const text = ep.content?.inline_text ?? (ep.content ? JSON.stringify(ep.content.inline_json ?? ep.content, null, 2) : '');
  const spec = correctActionSpec('episode', 'erase');

  return (
    <div className="space-y-4 pb-20">
      {ep.erased_at && (
        <div className="rounded-md border border-slate-300 bg-slate-100 p-3 text-xs text-slate-700 dark:border-slate-700 dark:bg-slate-800 dark:text-slate-200">
          <strong>已擦除墓碑 (erased_at: {formatDateTime(ep.erased_at)})</strong>
          <p className="mt-1">该情景的正文、内容哈希与检索文本已按擦除流程物理清除，向量已移除。以下仅展示保留的元数据供审计追溯。</p>
        </div>
      )}
      {ep.legal_hold && (
        <div className="rounded-md border border-amber-300 bg-amber-50 p-2.5 text-xs text-amber-900 dark:border-amber-800 dark:bg-amber-950/40 dark:text-amber-200">
          该情景处于法律保留状态（legal_hold=true），数据库层禁止物理擦除。
        </div>
      )}

      <div className="flex flex-wrap items-center gap-1.5">
        <StatusBadge value={ep.modality} />
        <Badge tone="blue">{ep.source_kind}</Badge>
        <Badge tone={ep.trust_tier === 'external_untrusted' ? 'red' : 'slate'}>{ep.trust_tier}</Badge>
        <Badge tone={ep.sensitivity === 'pii' || ep.sensitivity === 'confidential' ? 'amber' : 'slate'}>{ep.sensitivity}</Badge>
        {ep.polarity === 'negative' && <Badge tone="amber">negative 极性</Badge>}
      </div>

      <FieldGrid
        rows={[
          ['episode_id', <span className="font-mono text-[11px]">{ep.episode_id}</span>],
          ['actor / experiencer', <span className="font-mono text-[11px]">{ep.actor_id} / {ep.experiencer_id}</span>],
          ['session_id', <span className="font-mono">{ep.session_id ?? '—'}</span>],
          ['发生时间区间', `${formatDateTime(ep.occurred_from)} → ${ep.occurred_to ? formatDateTime(ep.occurred_to) : '开放'}（精度 ${ep.time_precision}）`],
          ['reference_time', formatDateTime(ep.reference_time)],
          ['content_sha256', <span className="font-mono text-[11px]">{ep.content_sha256 ?? '—'}</span>],
        ]}
      />

      <div>
        <div className="mb-1.5 flex items-center justify-between">
          <span className="text-xs font-semibold text-slate-700 dark:text-slate-200">Episode 原文内容</span>
          <Button size="sm" variant="ghost" onClick={() => setShowRawJson((v) => !v)}>
            {showRawJson ? '纯文本视图' : 'JSON 结构视图'}
          </Button>
        </div>
        {showRawJson ? (
          <pre className="mono-block max-h-96 overflow-auto">{JSON.stringify(ep.content, null, 2)}</pre>
        ) : (
          <pre className="mono-block max-h-96 overflow-auto whitespace-pre-wrap">{ep.erased_at ? '（内容已擦除）' : text}</pre>
        )}
      </div>

      {ep.refs && ep.refs.evidence_count > 0 && (
        <div>
          <div className="mb-1.5 text-xs font-semibold text-slate-700 dark:text-slate-200">被哪些断言修订引用（{ep.refs.evidence_count}）</div>
          <div className="flex flex-wrap gap-1.5">
            {ep.refs.revision_ids.map((rid) => (
              <Button key={rid} size="sm" variant="outline" onClick={() => openDetail({ spaceId: ep.space_id, kind: 'assertion', id: rid })}>
                <ExternalLink className="h-3 w-3" /> revision #{shortId(rid, 8)}
              </Button>
            ))}
          </div>
        </div>
      )}

      <div className="fixed bottom-0 right-0 z-10 flex w-full max-w-3xl flex-wrap items-center justify-between gap-2 border-t border-slate-200 bg-white/95 px-4 py-3 backdrop-blur dark:border-slate-800 dark:bg-slate-900/95">
        <span className="text-[11px] text-slate-500">情景为原始经历记录，不支持原地改写值；如需修正请处理其派生的语义断言。</span>
        <Button
          variant="danger"
          size="sm"
          disabled={ep.legal_hold}
          onClick={() => setAction({ targetKind: 'episode', mode: 'erase', itemId: ep.episode_id, spaceId: ep.space_id, currentLabel: ep.episode_id })}
        >
          {spec.label}
        </Button>
      </div>

      {action && <ActionDialog action={action} onClose={() => setAction(null)} onSuccess={() => {}} />}
    </div>
  );
}

function AssertionBody({ detail, spaceId, initialRevId }: { detail: AssertionDetail; spaceId: string; initialRevId?: string }) {
  const [tab, setTab] = useState('evidence');
  const initialRev = detail.revisions.find((r) => r.revision_id === initialRevId)?.revision_id ?? detail.current_revision_id ?? detail.revisions[0]?.revision_id;
  const [activeRevId, setActiveRevId] = useState<string>(initialRev ?? '');
  const [baseRevId, setBaseRevId] = useState<string>(detail.revisions[1]?.revision_id ?? detail.revisions[0]?.revision_id ?? '');
  const [action, setAction] = useState<PendingAction | null>(null);

  const activeRev: AssertionRevision | undefined = detail.revisions.find((r) => r.revision_id === activeRevId) ?? detail.revisions[0];
  const baseRev = detail.revisions.find((r) => r.revision_id === baseRevId) ?? detail.revisions[1] ?? detail.revisions[0];

  return (
    <div className="space-y-4 pb-24">
      <div className="flex flex-wrap items-center gap-1.5">
        <StatusBadge value={detail.effective_state} prefix="分支状态: " />
        {activeRev && <StatusBadge value={activeRev.initial_status} prefix="修订初始: " />}
        {activeRev && <Badge tone="purple">{activeRev.epistemic_origin}</Badge>}
        {activeRev?.modality && activeRev.modality !== 'actual' && <Badge tone="purple">{activeRev.modality}</Badge>}
        {activeRev?.polarity === 'negative' && <Badge tone="amber">否定极性</Badge>}
      </div>

      <FieldGrid
        rows={[
          ['主语实体', `${activeRev?.subject_name ?? '实体'} (${shortId(activeRev?.subject_entity_id, 8)})`],
          ['谓词 predicate', <span className="font-mono font-semibold">{detail.predicate_id}</span>],
          ['客体/值', <span className="font-semibold">{displayObjectValue(activeRev?.object_value, activeRev?.object_entity_id, activeRev?.object_name)}</span>],
          ['有效区间 valid_during', formatInterval(activeRev?.valid_from, activeRev?.valid_to)],
          ['置信度 confidence', activeRev ? activeRev.confidence.toFixed(2) : '—'],
          ['assertion_id', <span className="font-mono text-[11px]">{detail.assertion_id}</span>],
          ['选中 revision_id', <span className="font-mono text-[11px]">{activeRev?.revision_id}</span>],
        ]}
      />
      <p className="text-[11px] leading-relaxed text-slate-500 dark:text-slate-400">
        提示：provenance 表明事实的来源出处，并不保证来源内容本身必然正确；请结合信任分级、置信度与原始片段综合判断。
      </p>

      <Tabs
        value={tab}
        onChange={setTab}
        items={[
          { value: 'evidence', label: '溯源证据 Evidence' },
          { value: 'revisions', label: `修订链 Revisions (${detail.revisions.length})` },
          { value: 'refs', label: `引用与冲突 (${detail.links.length})` },
          { value: 'json', label: '原始 JSON' },
        ]}
      />

      {tab === 'evidence' && <AssertionEvidencePanel spaceId={spaceId} revId={activeRev?.revision_id ?? ''} />}
      {tab === 'revisions' && (
        <div className="space-y-3">
          <div className="space-y-2">
            {detail.revisions.map((r) => {
              const isActive = r.revision_id === activeRev?.revision_id;
              return (
                <div
                  key={r.revision_id}
                  className={`rounded-md border p-2.5 text-xs transition-colors ${
                    isActive ? 'border-blue-400 bg-blue-50/60 dark:border-blue-700 dark:bg-blue-950/30' : 'border-slate-200 dark:border-slate-800'
                  }`}
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-2">
                      <input
                        type="radio"
                        name="activeRevForEvidence"
                        checked={isActive}
                        onChange={() => setActiveRevId(r.revision_id)}
                        aria-label={`选择修订 ${shortId(r.revision_id)}`}
                      />
                      <span className="font-semibold">{displayObjectValue(r.object_value, r.object_entity_id, r.object_name)}</span>
                      <StatusBadge value={r.initial_status} prefix="初始: " />
                    </div>
                    <span className="text-slate-500">{formatDateTime(r.created_at)}</span>
                  </div>
                  <div className="mt-1 flex flex-wrap items-center justify-between gap-2 pl-5 text-[11px] text-slate-500">
                    <span className="font-mono">rev {shortId(r.revision_id, 12)} · valid {formatInterval(r.valid_from, r.valid_to)}</span>
                    <label className="flex items-center gap-1">
                      设为对比基准
                      <input type="radio" name="baseRevForDiff" checked={baseRev?.revision_id === r.revision_id} onChange={() => setBaseRevId(r.revision_id)} />
                    </label>
                  </div>
                </div>
              );
            })}
          </div>

          {baseRev && activeRev && (
            <div className="rounded-md border border-slate-200 dark:border-slate-800">
              <div className="border-b border-slate-200 bg-slate-50 px-3 py-2 text-xs font-semibold dark:border-slate-800 dark:bg-slate-800/60">
                值对比：基准 {stringifyValue(baseRev.object_value)} → 选中 {stringifyValue(activeRev.object_value)}
              </div>
              <div className="max-h-64 overflow-auto p-2 font-mono text-xs">
                {diffLines(stringifyValue(baseRev.object_value), stringifyValue(activeRev.object_value)).map((l, i) => (
                  <div
                    key={i}
                    className={
                      l.type === 'add'
                        ? 'bg-emerald-100 text-emerald-900 dark:bg-emerald-950/60 dark:text-emerald-200'
                        : l.type === 'del'
                          ? 'bg-red-100 text-red-900 line-through dark:bg-red-950/60 dark:text-red-200'
                          : 'text-slate-600 dark:text-slate-300'
                    }
                  >
                    {l.type === 'add' ? '+ ' : l.type === 'del' ? '- ' : '  '}
                    {l.text}
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      )}
      {tab === 'refs' && (
        <div className="space-y-3 text-xs">
          {detail.conflict_memberships.length > 0 && (
            <div className="rounded-md border border-amber-200 bg-amber-50 p-2.5 dark:border-amber-800 dark:bg-amber-950/30">
              <div className="mb-1.5 font-semibold text-amber-900 dark:text-amber-200">所属冲突集（conflict_sets）</div>
              <div className="space-y-1">
                {detail.conflict_memberships.map((c, i) => (
                  <div key={i} className="flex items-center gap-2 text-xs">
                    <StatusBadge value={c.status} />
                    <Badge tone="blue">{c.stance}</Badge>
                    <span className="font-mono text-[11px]">{shortId(c.conflict_id, 12)}</span>
                    <span className="text-slate-500">{c.policy_reason_code}</span>
                  </div>
                ))}
              </div>
            </div>
          )}
          <div>
            <div className="mb-1.5 font-semibold">修订关系链（revision_links）</div>
            {detail.links.length === 0 && <div className="text-slate-500">暂无显式修订关系记录</div>}
            <div className="space-y-1.5">
              {detail.links.map((l, i) => (
                <div key={i} className="rounded border border-slate-200 p-2 dark:border-slate-800">
                  <Badge tone="purple">{l.link_type}</Badge>
                  <div className="mt-1 font-mono text-[11px] text-slate-600 dark:text-slate-300">
                    {shortId(l.from_revision_id, 10)} → {shortId(l.to_revision_id, 10)}
                  </div>
                  <div className="text-[11px] text-slate-400">by {l.created_by} · {formatDateTime(l.created_at)}</div>
                </div>
              ))}
            </div>
          </div>
        </div>
      )}
      {tab === 'json' && <pre className="mono-block max-h-[50vh] overflow-auto">{JSON.stringify(detail, null, 2)}</pre>}

      <AssertionActionFooter detail={detail} spaceId={spaceId} activeRev={activeRev} onAction={setAction} />

      {action && (
        <ActionDialog
          action={action}
          onClose={() => setAction(null)}
          onSuccess={(res) => {
            const newRev = typeof res?.revision_id === 'string' ? res.revision_id : undefined;
            if (newRev) setActiveRevId(newRev);
          }}
        />
      )}
    </div>
  );
}

function AssertionActionFooter({
  detail,
  spaceId,
  activeRev,
  onAction,
}: {
  detail: AssertionDetail;
  spaceId: string;
  activeRev?: AssertionRevision;
  onAction: (a: PendingAction) => void;
}) {
  const accessQ = useSpaceAccess(spaceId);
  const tokenScopes = useAuthStore((s) => s.meta?.auth.token_scopes) ?? [];
  const eff = accessQ.data?.effective_scopes;

  const gate = (mode: 'correct' | 'invalidate' | 'restore'): { disabled: boolean; reason?: string } => {
    const spec = correctActionSpec('assertion', mode);
    const missT = missingScopes(tokenScopes, spec.requiredTokenScopes);
    const missS = eff ? missingScopes(eff, spec.requiredSpaceScopes) : [];
    const dis = accessQ.isLoading || missT.length > 0 || missS.length > 0;
    const reasons: string[] = [];
    if (missT.length) reasons.push(`Token 缺少 Scope: ${missT.join(', ')}`);
    if (missS.length) reasons.push(`空间有效权限缺少: ${missS.join(', ')}`);
    if (accessQ.isLoading) reasons.push('正在检查空间权限…');
    return { disabled: dis, reason: reasons.length ? `${reasons.join('；')}（服务端同样会拒绝）` : undefined };
  };

  const gc = gate('correct');
  const gi = gate('invalidate');
  const gr = gate('restore');

  return (
    <div className="fixed bottom-0 right-0 z-10 flex w-full max-w-3xl flex-wrap items-center justify-end gap-2 border-t border-slate-200 bg-white/95 px-4 py-3 backdrop-blur dark:border-slate-800 dark:bg-slate-900/95">
      <span className="mr-auto text-[11px] text-slate-500">操作对象：当前分支断言 · 无原地改值</span>
      <Button
        size="sm"
        variant="primary"
        disabled={gc.disabled || !activeRev}
        title={gc.reason ?? '发起纠正：生成新的不可变修订（expected_revision_id 锁定当前分支最新修订）'}
        onClick={() =>
          activeRev &&
          onAction({
            targetKind: 'assertion',
            mode: 'correct',
            itemId: detail.current_revision_id ?? activeRev.revision_id,
            expectedRevisionId: detail.current_revision_id ?? activeRev.revision_id,
            defaultValueText: typeof activeRev.object_value === 'string' ? activeRev.object_value : stringifyValue(activeRev.object_value),
            entityValued: Boolean(activeRev.object_entity_id),
            currentLabel: detail.predicate_id,
            spaceId,
          })
        }
      >
        发起纠正 correct
      </Button>
      <Button
        size="sm"
        variant="secondary"
        disabled={gi.disabled}
        title={gi.reason ?? '将分支上的当前断言指针置为撤回（追加事件与 commit）'}
        onClick={() => onAction({ targetKind: 'assertion', mode: 'invalidate', itemId: detail.assertion_id, currentLabel: detail.predicate_id, spaceId })}
      >
        撤回/失效
      </Button>
      <Button
        size="sm"
        variant="secondary"
        disabled={gr.disabled}
        title={gr.reason ?? '将该断言最新修订恢复为 active'}
        onClick={() => onAction({ targetKind: 'assertion', mode: 'restore', itemId: detail.assertion_id, currentLabel: detail.predicate_id, spaceId })}
      >
        恢复 active
      </Button>
    </div>
  );
}

function AssertionEvidencePanel({ spaceId, revId }: { spaceId: string; revId: string }) {
  const provQ = useQuery({
    queryKey: ['provenance', spaceId, revId],
    enabled: Boolean(spaceId && revId),
    queryFn: ({ signal }) =>
      callTool<{ kind: string; records: ProvenanceRecord[] }>(
        'memtrace_inspect',
        { kind: 'provenance', space_id: spaceId, revision_id: revId, limit: 50 },
        { signal },
      ),
    select: (r) => r.records ?? [],
  });

  if (provQ.isLoading) return <Spinner label="查询溯源证据…" />;
  if (provQ.isError) return <ErrorState error={provQ.error} onRetry={() => provQ.refetch()} />;
  const records = provQ.data ?? [];
  if (records.length === 0) return <EmptyState title="暂无该修订的直接证据链接记录" hint="该修订可能由导入、规则派生或无显式 evidence_links 的方式写入。" />;
  return (
    <div className="space-y-3">
      {records.map((rec, i) => (
        <EvidenceCard key={`${rec.episode_id}:${i}`} spaceId={spaceId} rec={rec} />
      ))}
    </div>
  );
}

export function EvidenceCard({ spaceId, rec }: { spaceId: string; rec: ProvenanceRecord }) {
  const [expanded, setExpanded] = useState(false);
  const openDetail = useOpenDetail();
  const epQ = useQuery({
    queryKey: ['console-episode', spaceId, rec.episode_id],
    queryFn: ({ signal }) => apiFetch<EpisodeDetail>(`/v1/spaces/${spaceId}/episodes/${rec.episode_id}`, { signal }),
  });

  const ep = epQ.data;
  const fullText = ep?.content?.inline_text ?? '';
  const seg = fullText ? buildQuoteSegments(fullText, { spanStart: rec.span_start, spanEnd: rec.span_end, quote: rec.quote }) : null;

  let displayBefore = seg?.before ?? '';
  let displayAfter = seg?.after ?? '';
  if (!expanded && seg && fullText.length > 360 && seg.matchedBy !== 'none') {
    displayBefore = displayBefore.length > 140 ? '…' + displayBefore.slice(-140) : displayBefore;
    displayAfter = displayAfter.length > 140 ? displayAfter.slice(0, 140) + '…' : displayAfter;
  }

  return (
    <div className="rounded-md border border-slate-200 bg-white p-3 dark:border-slate-800 dark:bg-slate-900/70">
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
        <div className="flex flex-wrap items-center gap-1.5">
          <StatusBadge value={rec.role} />
          <Badge tone={rec.trust_tier === 'external_untrusted' ? 'red' : 'slate'}>{rec.trust_tier}</Badge>
          <span className="text-slate-500">experiencer: <span className="font-mono">{rec.experiencer_id}</span></span>
        </div>
        <span className="font-mono text-[11px] text-slate-400">ep #{shortId(rec.episode_id, 10)}</span>
      </div>

      <div className="mt-2">
        {epQ.isLoading && <div className="text-xs text-slate-400">加载源 Episode 原文…</div>}
        {epQ.isError && <ErrorState compact error={epQ.error} />}
        {ep && ep.erased_at && <div className="text-xs text-slate-500">源 Episode 正文已被擦除，无法展示原文片段（{formatDateTime(ep.erased_at)}）。</div>}
        {ep && !ep.erased_at && ep.content?.inline_text === undefined && (
          <div>
            <p className="mb-1 text-[11px] text-slate-500">该证据源为结构化 JSON 情景（非 inline_text），inspect 不提供字节区间文本切片：</p>
            <pre className="mono-block max-h-44 overflow-auto">{JSON.stringify(ep.content, null, 2)}</pre>
          </div>
        )}
        {ep && seg && seg.matchedBy !== 'none' && (
          <div>
            <p className="whitespace-pre-wrap break-words rounded bg-slate-50 p-2.5 text-xs leading-relaxed text-slate-800 dark:bg-slate-950 dark:text-slate-200">
              <QuoteHighlight seg={seg} before={displayBefore} after={displayAfter} />
            </p>
            <div className="mt-1 flex flex-wrap items-center justify-between text-[11px] text-slate-500">
              <span>
                {seg.matchedBy === 'byte_span' ? `字节偏移 [${rec.span_start}..${rec.span_end})` : '按文本匹配高亮'}
                {rec.quote_sha256 ? ` · quote_sha256: ${shortId(rec.quote_sha256, 18)}` : ''}
              </span>
              <button type="button" className="text-blue-600 hover:underline dark:text-blue-400" onClick={() => setExpanded((v) => !v)}>
                {expanded ? '收起上下文' : '展开完整原文'}
              </button>
            </div>
          </div>
        )}
      </div>

      <div className="mt-2 flex items-center justify-end gap-3">
        <Link to={`/spaces/${spaceId}/lab?q=${encodeURIComponent(seg?.hit || rec.quote || '')}`} className="text-xs text-blue-600 hover:underline dark:text-blue-400">
          在实验室用此片段探针
        </Link>
        <Button size="sm" variant="ghost" onClick={() => openDetail({ spaceId, kind: 'episode', id: rec.episode_id })}>
          查看 Episode 详情
        </Button>
      </div>
    </div>
  );
}

function ProcedureBody({ detail, spaceId }: { detail: ProcedureDetail; spaceId: string }) {
  const [verId, setVerId] = useState<string>(detail.current?.procedure_version_id ?? detail.version_details[0]?.procedure_version_id ?? '');
  const [action, setAction] = useState<PendingAction | null>(null);
  const ver = detail.version_details.find((v) => v.procedure_version_id === verId) ?? detail.current ?? detail.version_details[0];

  if (!ver) return <EmptyState title="该程序暂无版本记录" />;
  const skillUri = `skill://spaces/${spaceId}/${detail.name}/SKILL.md`;
  const skillVersionedUri = `skill://spaces/${spaceId}/skills/${detail.name}/versions/${ver.version_seq}/SKILL.md`;

  return (
    <div className="space-y-4 pb-24">
      <div className="flex flex-wrap items-center gap-1.5">
        <StatusBadge value={ver.status} prefix="状态: " />
        <StatusBadge value={ver.kind} />
        <StatusBadge value={ver.risk_tier} prefix="风险: " />
        <Badge tone="slate">target_role: {ver.target_role}</Badge>
      </div>
      {ver.status !== 'active' && (
        <div className="rounded-md border border-amber-200 bg-amber-50 p-2.5 text-xs text-amber-900 dark:border-amber-800 dark:bg-amber-950/40 dark:text-amber-200">
          当前版本状态为 {ver.status}（非 active），不会被注入激活策略上下文（引擎 notes 明确提示）。
        </div>
      )}
      <FieldGrid
        rows={[
          ['名称 name', <span className="font-mono font-semibold">{detail.name}</span>],
          ['版本', <span className="font-mono">v{ver.version_seq} ({shortId(ver.procedure_version_id, 10)})</span>],
          ['创建者', ver.created_by],
          ['有效区间', formatInterval(ver.valid_from, ver.valid_to)],
          ['运行统计 stats', `verified_runs=${ver.stats?.verified_runs ?? 0}, helpful=${ver.stats?.helpful_root_count ?? 0}, harmful=${ver.stats?.harmful_root_count ?? 0}, exposure=${ver.stats?.exposure_count ?? 0}`],
        ]}
      />
      <p className="text-xs text-slate-600 dark:text-slate-300">{ver.display_description}</p>

      {detail.version_details.length > 1 && (
        <div>
          <label className="field-label">查看版本</label>
          <select
            className="w-full rounded-md border border-slate-300 bg-white px-2 py-1.5 text-xs dark:border-slate-700 dark:bg-slate-900"
            value={ver.procedure_version_id}
            onChange={(e) => setVerId(e.target.value)}
          >
            {detail.version_details.map((v) => (
              <option key={v.procedure_version_id} value={v.procedure_version_id}>
                v{v.version_seq} · {v.status} · {shortId(v.procedure_version_id, 8)}
              </option>
            ))}
          </select>
        </div>
      )}

      <div>
        <div className="mb-1 text-xs font-semibold">规则 / 工作流 / 技能定义</div>
        <pre className="mono-block max-h-64 overflow-auto">{JSON.stringify({ rule: ver.rule, workflow: ver.workflow, skill_manifest: ver.skill_manifest }, null, 2)}</pre>
      </div>

      <div className="space-y-1 text-xs text-slate-500">
        <div>派生来源修订 IDs: {(ver.derived_from_revision_ids ?? []).length} 个</div>
        <div>派生来源 Episode IDs: {(ver.derived_from_episode_ids ?? []).length} 个</div>
        <div className="font-mono text-[11px] break-all">当前资源 URI: {skillUri}</div>
        <div className="font-mono text-[11px] break-all">不可变版本 URI: {skillVersionedUri}</div>
      </div>

      {detail.related_proposals.length > 0 && (
        <div className="rounded border border-amber-200 bg-amber-50/60 p-2.5 text-xs dark:border-amber-800 dark:bg-amber-950/20">
          <div className="font-semibold text-amber-900 dark:text-amber-200">关联的待审批提案 ({detail.related_proposals.length})</div>
          {detail.related_proposals.map((p) => (
            <div key={p.proposal_id} className="mt-1 flex items-center gap-2 font-mono text-[11px]">
              <Badge tone="purple">{p.kind}</Badge> {shortId(p.proposal_id, 12)}
            </div>
          ))}
        </div>
      )}

      <div className="fixed bottom-0 right-0 z-10 flex w-full max-w-3xl flex-wrap items-center justify-end gap-2 border-t border-slate-200 bg-white/95 px-4 py-3 backdrop-blur dark:border-slate-800 dark:bg-slate-900/95">
        <span className="mr-auto text-[11px] text-slate-500">程序状态调整需要 memory:policy（并写 commit 与审计）</span>
        <Button
          size="sm"
          variant="secondary"
          onClick={() => setAction({ targetKind: 'procedure', mode: 'invalidate', itemId: ver.procedure_version_id, currentLabel: `${detail.name} v${ver.version_seq}`, spaceId })}
        >
          置为废弃 deprecated
        </Button>
        <Button
          size="sm"
          variant="primary"
          onClick={() => setAction({ targetKind: 'procedure', mode: 'restore', itemId: ver.procedure_version_id, currentLabel: `${detail.name} v${ver.version_seq}`, spaceId })}
        >
          恢复激活 active
        </Button>
      </div>

      {action && <ActionDialog action={action} onClose={() => setAction(null)} onSuccess={() => {}} />}
    </div>
  );
}
