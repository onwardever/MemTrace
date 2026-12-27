import { useEffect, useMemo, useState } from 'react';
import { useQuery, keepPreviousData } from '@tanstack/react-query';
import { useParams, useSearchParams } from 'react-router-dom';
import { RotateCw, Search } from 'lucide-react';
import { apiFetch, buildQuery } from '../api/client';
import type { AssertionRow, EpisodeSummary, ProcedureRow } from '../api/types';
import { useBranches, useSpaceAccess } from '../app/hooks';
import { useUiStore } from '../app/uiStore';
import { isImeComposing } from '../lib/keyboard';
import { displayObjectValue, formatDateTime, formatInterval } from '../lib/format';
import { ScopeBanner } from '../components/ScopeBanner';
import { StatusBadge } from '../components/StatusBadge';
import { useOpenDetail } from '../components/DetailDrawer';
import { Badge, Button, Card, EmptyState, ErrorState, Input, Select, Spinner } from '../components/ui';
import { useSpaces } from '../app/hooks';

type Kind = 'episodes' | 'assertions' | 'procedures';

const ASSERT_STATE_TABS: { key: string; label: string; param: string }[] = [
  { key: 'live', label: '当前相关（不含已撤回）', param: '' },
  { key: 'active', label: '生效中 active', param: 'active,corroborated' },
  { key: 'disputed', label: '争议/冲突', param: 'contested,disputed' },
  { key: 'candidate', label: '候选 candidate', param: 'candidate' },
  { key: 'superseded', label: '已被取代 superseded', param: 'superseded' },
];

export function ObjectsPage({ kind }: { kind: Kind }) {
  const { spaceId = '' } = useParams<{ spaceId: string }>();
  const [searchParams, setSearchParams] = useSearchParams();
  const spacesQ = useSpaces();
  const space = spacesQ.data?.spaces.find((s) => s.space_id === spaceId) ?? null;
  const accessQ = useSpaceAccess(spaceId);
  const branchesQ = useBranches(spaceId);
  const selectedBranch = useUiStore((s) => s.selectedBranchBySpace[spaceId]);
  const setSpaceBranch = useUiStore((s) => s.setSpaceBranch);
  const branchId = selectedBranch ?? branchesQ.data?.default_branch_id ?? undefined;
  const branchLabel = branchesQ.data?.branches.find((b) => b.branch_id === branchId)?.name ?? (branchId ? branchId.slice(0, 8) : undefined);

  const openDetail = useOpenDetail();

  const [draftQ, setDraftQ] = useState('');
  const [q, setQ] = useState('');
  const [extraFilters, setExtraFilters] = useState<Record<string, string>>({});
  const [draftFilters, setDraftFilters] = useState<Record<string, string>>({});
  const [includeErased, setIncludeErased] = useState(true);
  const [limit, setLimit] = useState(50);
  const [cursors, setCursors] = useState<(string | undefined)[]>([undefined]);
  const [pageIdx, setPageIdx] = useState(0);

  const stateParam = kind === 'assertions' ? searchParams.get('state') ?? '' : '';
  const currentCursor = cursors[pageIdx];

  const filterKey = useMemo(
    () => JSON.stringify({ kind, spaceId, branchId, q, extraFilters, includeErased, stateParam, limit }),
    [kind, spaceId, branchId, q, extraFilters, includeErased, stateParam, limit],
  );
  useEffect(() => {
    setCursors([undefined]);
    setPageIdx(0);
  }, [filterKey]);

  const apiQueryString = useMemo(
    () =>
      buildQuery({
        limit,
        cursor: currentCursor ?? undefined,
        q: q || undefined,
        branch_id: kind === 'assertions' ? branchId : undefined,
        state: kind === 'assertions' && stateParam ? stateParam : undefined,
        include_erased: kind === 'episodes' ? includeErased : undefined,
        ...extraFilters,
      }),
    [limit, currentCursor, q, branchId, kind, stateParam, includeErased, extraFilters],
  );

  const listQ = useQuery({
    queryKey: ['object-list', filterKey, currentCursor ?? null],
    enabled: Boolean(spaceId),
    placeholderData: keepPreviousData,
    queryFn: ({ signal }) =>
      apiFetch<{ items: (EpisodeSummary | AssertionRow | ProcedureRow)[]; next_cursor?: string | null }>(
        `/v1/spaces/${spaceId}/${kind}${apiQueryString}`,
        { signal },
      ),
  });

  const title = kind === 'episodes' ? '情景 Episodes' : kind === 'assertions' ? '语义断言 Assertions' : '程序技能 Procedures';

  const applyFilters = () => {
    setQ(draftQ.trim());
    const clean: Record<string, string> = {};
    for (const [k, v] of Object.entries(draftFilters)) {
      if (v.trim()) clean[k] = v.trim();
    }
    setExtraFilters(clean);
  };

  const resetFilters = () => {
    setDraftQ('');
    setQ('');
    setDraftFilters({});
    setExtraFilters({});
    setIncludeErased(true);
  };

  const setStateParam = (param: string) => {
    const next = new URLSearchParams(searchParams);
    if (param) next.set('state', param);
    else next.delete('state');
    setSearchParams(next, { replace: true });
  };

  return (
    <div>
      <ScopeBanner
        space={space}
        branchLabel={branchLabel}
        effectiveScopes={accessQ.data?.effective_scopes}
        right={
          <div className="flex items-center gap-2">
            <span className="text-[11px] text-slate-500">分支视图</span>
            <Select
              aria-label="选择分支视图"
              className="py-0.5 text-xs"
              value={branchId ?? ''}
              onChange={(e) => setSpaceBranch(spaceId, e.target.value || undefined)}
            >
              {(branchesQ.data?.branches ?? []).map((b) => (
                <option key={b.branch_id} value={b.branch_id}>
                  {b.name} {b.branch_id === branchesQ.data?.default_branch_id ? '(default)' : ''} · #{b.head_local_seq}
                </option>
              ))}
            </Select>
          </div>
        }
      />

      <Card title={title} actions={<Button size="sm" variant="ghost" onClick={() => listQ.refetch()}><RotateCw className="h-3.5 w-3.5" /> 刷新</Button>}>
        <div className="mb-4 space-y-3">
          {kind === 'assertions' && (
            <div className="flex flex-wrap gap-1.5" role="group" aria-label="断言状态快速筛选">
              {ASSERT_STATE_TABS.map((t) => {
                const active = stateParam === t.param;
                return (
                  <button
                    key={t.key}
                    type="button"
                    onClick={() => setStateParam(t.param)}
                    className={`rounded-full border px-3 py-1 text-xs transition-colors ${
                      active
                        ? 'border-blue-600 bg-blue-600 text-white'
                        : 'border-slate-200 bg-white text-slate-600 hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-800 dark:text-slate-300'
                    }`}
                  >
                    {t.label}
                  </button>
                );
              })}
            </div>
          )}

          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2 lg:grid-cols-4">
            <div className="lg:col-span-2">
              <Input
                placeholder={kind === 'episodes' ? '按情景正文关键词过滤…' : kind === 'assertions' ? '按值、主语或客体实体名称过滤…' : '按技能名称或描述关键词过滤…'}
                value={draftQ}
                onChange={(e) => setDraftQ(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !isImeComposing(e)) {
                    e.preventDefault();
                    applyFilters();
                  }
                }}
                aria-label="关键词过滤"
              />
            </div>
            {kind === 'episodes' && (
              <>
                <Select value={draftFilters.source_kind ?? ''} onChange={(e) => setDraftFilters((f) => ({ ...f, source_kind: e.target.value }))} aria-label="来源过滤">
                  <option value="">全部 source_kind</option>
                  {['user_direct', 'tool_verified', 'system_of_record', 'assistant_inferred', 'peer_agent', 'external_doc', 'web_untrusted'].map((v) => (
                    <option key={v} value={v}>{v}</option>
                  ))}
                </Select>
                <Select value={draftFilters.trust_tier ?? ''} onChange={(e) => setDraftFilters((f) => ({ ...f, trust_tier: e.target.value }))} aria-label="信任等级过滤">
                  <option value="">全部 trust_tier</option>
                  {['owner_verified', 'authoritative_system', 'trusted_first_party', 'verified_tool', 'peer_agent', 'external_untrusted'].map((v) => (
                    <option key={v} value={v}>{v}</option>
                  ))}
                </Select>
              </>
            )}
            {kind === 'assertions' && (
              <>
                <Input
                  placeholder="谓词 predicate_id（精确）"
                  value={draftFilters.predicate_id ?? ''}
                  onChange={(e) => setDraftFilters((f) => ({ ...f, predicate_id: e.target.value }))}
                  className="font-mono text-xs"
                />
                <Select value={draftFilters.modality ?? ''} onChange={(e) => setDraftFilters((f) => ({ ...f, modality: e.target.value }))} aria-label="模态过滤">
                  <option value="">全部模态 modality</option>
                  {['actual', 'planned', 'hypothetical', 'reported'].map((v) => (
                    <option key={v} value={v}>{v}</option>
                  ))}
                </Select>
              </>
            )}
            {kind === 'procedures' && (
              <>
                <Select value={draftFilters.status ?? ''} onChange={(e) => setDraftFilters((f) => ({ ...f, status: e.target.value }))} aria-label="程序状态过滤">
                  <option value="">全部程序状态</option>
                  {['candidate', 'validating', 'shadow', 'active', 'deprecated', 'rejected', 'quarantined'].map((v) => (
                    <option key={v} value={v}>{v}</option>
                  ))}
                </Select>
                <Select value={draftFilters.kind ?? ''} onChange={(e) => setDraftFilters((f) => ({ ...f, kind: e.target.value }))} aria-label="程序类型过滤">
                  <option value="">全部 kind</option>
                  {['case', 'rule', 'workflow', 'skill_package'].map((v) => (
                    <option key={v} value={v}>{v}</option>
                  ))}
                </Select>
              </>
            )}
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-500">
            <div className="flex flex-wrap items-center gap-3">
              {kind === 'episodes' && (
                <label className="flex items-center gap-1.5">
                  <input type="checkbox" checked={includeErased} onChange={(e) => setIncludeErased(e.target.checked)} />
                  显示已擦除墓碑 (include_erased)
                </label>
              )}
              {kind === 'assertions' && (
                <span className="text-[11px]">说明：「分支有效状态」取分支当前投影事件 state；已撤回 (retracted) 断言当前修订指针为 NULL，可在修订历史追溯。</span>
              )}
            </div>
            <div className="flex items-center gap-2">
              <Button size="sm" variant="ghost" onClick={resetFilters}>重置</Button>
              <Button size="sm" variant="primary" onClick={applyFilters}>
                <Search className="h-3.5 w-3.5" /> 应用筛选
              </Button>
            </div>
          </div>
        </div>

        {listQ.isLoading && <Spinner label="正在加载列表…" />}
        {listQ.isError && <ErrorState error={listQ.error} onRetry={() => listQ.refetch()} />}
        {listQ.isFetching && !listQ.isLoading && <div className="mb-2 text-xs text-blue-500">正在更新筛选结果（旧请求已自动中止）…</div>}

        {listQ.data && (
          <>
            {listQ.data.items.length === 0 ? (
              <EmptyState
                title="当前筛选条件下没有记录"
                hint="这不代表权限外的空间数据——RLS 与空间权限已在服务端过滤。可尝试重置筛选或切换分支。"
                action={<Button size="sm" variant="secondary" onClick={resetFilters}>清除筛选条件</Button>}
              />
            ) : (
              <div className="max-h-[62vh] overflow-auto rounded-md border border-slate-200 dark:border-slate-800">
                {kind === 'episodes' && (
                  <table className="w-full border-collapse text-sm">
                    <thead>
                      <tr>
                        <th className="grid-th">发生时间</th>
                        <th className="grid-th">内容摘要</th>
                        <th className="grid-th">actor / experiencer</th>
                        <th className="grid-th">来源与信任</th>
                        <th className="grid-th">敏感度</th>
                      </tr>
                    </thead>
                    <tbody>
                      {(listQ.data.items as EpisodeSummary[]).map((ep) => (
                        <tr
                          key={ep.episode_id}
                          onClick={() => openDetail({ spaceId, kind: 'episode', id: ep.episode_id })}
                          className={`cursor-pointer transition-colors hover:bg-blue-50/60 dark:hover:bg-blue-950/20 ${ep.erased_at ? 'opacity-65' : ''}`}
                        >
                          <td className="grid-td whitespace-nowrap text-xs font-mono">
                            {formatDateTime(ep.occurred_from)}
                            <div className="text-[10px] text-slate-400">{ep.time_precision}{ep.modality !== 'actual' ? ` · ${ep.modality}` : ''}</div>
                          </td>
                          <td className="grid-td max-w-md">
                            {ep.erased_at ? (
                              <span className="text-xs italic text-slate-500">已擦除墓碑（erased_at: {formatDateTime(ep.erased_at)}）</span>
                            ) : (
                              <span className="line-clamp-2 text-xs leading-relaxed">{ep.preview_text ?? '（非文本或空内容）'}</span>
                            )}
                            {ep.session_id && <div className="mt-0.5 font-mono text-[10px] text-slate-400">session: {ep.session_id}</div>}
                          </td>
                          <td className="grid-td text-xs font-mono">
                            <div>{ep.actor_id}</div>
                            {ep.experiencer_id !== ep.actor_id && <div className="text-blue-600 dark:text-blue-400">亲历: {ep.experiencer_id}</div>}
                          </td>
                          <td className="grid-td">
                            <div className="flex flex-col gap-1">
                              <Badge tone="blue">{ep.source_kind}</Badge>
                              <Badge tone={ep.trust_tier === 'external_untrusted' ? 'red' : 'slate'}>{ep.trust_tier}</Badge>
                            </div>
                          </td>
                          <td className="grid-td">
                            <div className="flex flex-col gap-1">
                              <Badge tone={ep.sensitivity === 'pii' || ep.sensitivity === 'confidential' ? 'amber' : 'slate'}>{ep.sensitivity}</Badge>
                              {ep.legal_hold && <Badge tone="red">legal_hold</Badge>}
                            </div>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                )}

                {kind === 'assertions' && (
                  <table className="w-full border-collapse text-sm">
                    <thead>
                      <tr>
                        <th className="grid-th">主语实体</th>
                        <th className="grid-th">谓词</th>
                        <th className="grid-th">客体/值</th>
                        <th className="grid-th">分支有效状态</th>
                        <th className="grid-th">有效区间 valid_during</th>
                        <th className="grid-th">置信度</th>
                        <th className="grid-th">证据</th>
                      </tr>
                    </thead>
                    <tbody>
                      {(listQ.data.items as AssertionRow[]).map((r) => (
                        <tr
                          key={r.revision_id}
                          onClick={() => openDetail({ spaceId, kind: 'assertion', id: r.assertion_id, revId: r.revision_id })}
                          className="cursor-pointer transition-colors hover:bg-blue-50/60 dark:hover:bg-blue-950/20"
                        >
                          <td className="grid-td">
                            <div className="font-medium">{r.subject_name ?? shortOrId(r.subject_entity_id)}</div>
                            {r.subject_type && <div className="text-[10px] text-slate-400">{r.subject_type}</div>}
                          </td>
                          <td className="grid-td font-mono text-xs text-blue-700 dark:text-blue-300">{r.predicate_id}</td>
                          <td className="grid-td max-w-xs">
                            <div className="font-semibold text-slate-900 dark:text-white">{displayObjectValue(r.object_value, r.object_entity_id, r.object_name)}</div>
                            <div className="mt-0.5 flex flex-wrap gap-1">
                              {r.modality && r.modality !== 'actual' && <Badge tone="purple">{r.modality}</Badge>}
                              {r.polarity === 'negative' && <Badge tone="amber">否定</Badge>}
                              <span className="text-[10px] text-slate-400">{r.epistemic_origin}</span>
                            </div>
                          </td>
                          <td className="grid-td" title={`initial_status: ${r.initial_status}`}>
                            <StatusBadge value={r.effective_state} />
                          </td>
                          <td className="grid-td whitespace-nowrap text-[11px] text-slate-600 dark:text-slate-300">
                            {formatInterval(r.valid_from, r.valid_to)}
                          </td>
                          <td className="grid-td font-mono text-xs">{r.confidence.toFixed(2)}</td>
                          <td className="grid-td text-xs font-mono">
                            <span className="text-emerald-600">+{r.supports_count ?? 0}</span>
                            {' / '}
                            <span className={r.contradicts_count ? 'text-red-600 font-semibold' : 'text-slate-400'}>!{r.contradicts_count ?? 0}</span>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                )}

                {kind === 'procedures' && (
                  <table className="w-full border-collapse text-sm">
                    <thead>
                      <tr>
                        <th className="grid-th">技能名称 / 描述</th>
                        <th className="grid-th">类型</th>
                        <th className="grid-th">状态</th>
                        <th className="grid-th">风险等级</th>
                        <th className="grid-th">统计 (✓/✗)</th>
                      </tr>
                    </thead>
                    <tbody>
                      {(listQ.data.items as ProcedureRow[]).map((p) => (
                        <tr
                          key={p.procedure_version_id}
                          onClick={() => openDetail({ spaceId, kind: 'procedure', id: p.procedure_id })}
                          className="cursor-pointer transition-colors hover:bg-blue-50/60 dark:hover:bg-blue-950/20"
                        >
                          <td className="grid-td max-w-sm">
                            <div className="font-mono font-semibold text-slate-900 dark:text-white">{p.name} <span className="text-xs font-normal text-slate-400">v{p.version_seq}</span></div>
                            <div className="mt-0.5 line-clamp-2 text-xs text-slate-500">{p.display_description}</div>
                          </td>
                          <td className="grid-td"><StatusBadge value={p.kind} /></td>
                          <td className="grid-td">
                            <StatusBadge value={p.status} />
                            {p.status !== 'active' && <div className="mt-0.5 text-[10px] text-slate-400">非 active 不注入</div>}
                          </td>
                          <td className="grid-td"><StatusBadge value={p.risk_tier} /></td>
                          <td className="grid-td font-mono text-xs">
                            <span className="text-emerald-600">{p.stats?.helpful_root_count ?? 0}</span> /{' '}
                            <span className="text-red-500">{p.stats?.harmful_root_count ?? 0}</span>
                            <div className="text-[10px] text-slate-400">runs {p.stats?.verified_runs ?? 0}</div>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                )}
              </div>
            )}

            <div className="mt-3 flex flex-wrap items-center justify-between gap-2 text-xs text-slate-500">
              <div className="flex items-center gap-3">
                <span>第 {pageIdx + 1} 页 · 本页 {listQ.data.items.length} 条</span>
                <span className="text-slate-400">{listQ.data.next_cursor ? '还有下一页（游标分页不预计算全表总数）' : '已到最后一页'}</span>
              </div>
              <div className="flex items-center gap-2">
                <span>每页</span>
                <Select value={limit} onChange={(e) => setLimit(Number(e.target.value))} className="py-0.5 text-xs">
                  {[20, 50, 100].map((n) => (
                    <option key={n} value={n}>{n}</option>
                  ))}
                </Select>
                <Button size="sm" variant="secondary" disabled={pageIdx === 0} onClick={() => setPageIdx((i) => Math.max(0, i - 1))}>
                  上一页
                </Button>
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={!listQ.data.next_cursor}
                  onClick={() => {
                    if (listQ.data?.next_cursor) {
                      setCursors((prev) => {
                        const next = prev.slice(0, pageIdx + 1);
                        next.push(listQ.data!.next_cursor ?? undefined);
                        return next;
                      });
                      setPageIdx((i) => i + 1);
                    }
                  }}
                >
                  下一页
                </Button>
              </div>
            </div>
          </>
        )}
      </Card>
    </div>
  );
}

function shortOrId(id: string) {
  return id.length > 10 ? `${id.slice(0, 8)}…` : id;
}
