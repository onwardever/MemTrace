import { useState } from 'react';
import { Link, useNavigate, useParams } from 'react-router-dom';
import { ArrowRight, FlaskConical, Plus } from 'lucide-react';
import { callTool } from '../api/client';
import type { ContextOutput } from '../api/types';
import { CHANNELS } from '../api/types';
import type { Channel } from '../api/types';
import { useAuthStore } from '../auth/store';
import { useSpaceAccess, useSpaces, useSpaceSummary } from '../app/hooks';
import { isImeComposing } from '../lib/keyboard';
import { ScopeBanner } from '../components/ScopeBanner';
import { StatusBadge } from '../components/StatusBadge';
import { ConfirmDialog } from '../components/ConfirmDialog';
import { CommitsInlineList } from './SecondaryPages';
import { toast } from '../components/Toast';
import { Badge, Button, Card, ErrorState, Input, Modal, Select, Textarea } from '../components/ui';
import { useQueryClient } from '@tanstack/react-query';

export function OverviewPage() {
  const { spaceId = '' } = useParams<{ spaceId: string }>();
  const navigate = useNavigate();
  const spacesQ = useSpaces();
  const space = spacesQ.data?.spaces.find((s) => s.space_id === spaceId) ?? null;
  const accessQ = useSpaceAccess(spaceId);
  const summaryQ = useSpaceSummary(spaceId);
  const tokenScopes = useAuthStore((s) => s.meta?.auth.token_scopes) ?? [];

  const [query, setQuery] = useState('用户现在住在哪个城市？');
  const [channels, setChannels] = useState<Channel[]>([...CHANNELS]);
  const [budget, setBudget] = useState(2000);
  const [topK, setTopK] = useState(20);
  const [probeBusy, setProbeBusy] = useState(false);
  const [probeErr, setProbeErr] = useState<unknown>(null);
  const [lastProbe, setLastProbe] = useState<ContextOutput | null>(null);
  const [writeOpen, setWriteOpen] = useState(false);

  const toggleChannel = (c: Channel) => {
    setChannels((prev) => {
      if (prev.includes(c)) return prev.length > 1 ? prev.filter((x) => x !== c) : prev;
      return [...prev, c];
    });
  };

  const runProbe = async () => {
    if (!query.trim()) return;
    setProbeBusy(true);
    setProbeErr(null);
    try {
      const out = await callTool<ContextOutput>('memtrace_context', {
        space_ids: [spaceId],
        query: query.trim(),
        token_budget: budget,
        channels,
        top_k: topK,
      });
      setLastProbe(out);
    } catch (err) {
      setProbeErr(err);
    } finally {
      setProbeBusy(false);
    }
  };

  const jobs = summaryQ.data?.jobs_by_status ?? {};
  const attentionCount = (jobs.dead_letter ?? 0) + (jobs.failed ?? 0);

  return (
    <div className="space-y-4">
      <ScopeBanner space={space} effectiveScopes={accessQ.data?.effective_scopes} />

      {space && (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-slate-500 dark:text-slate-400">
          <span>space_id: <span className="font-mono">{space.space_id}</span></span>
          <span>属主: <span className="font-mono">{space.owner_principal_id}</span></span>
          <span>write_epoch: <span className="font-mono">{space.write_epoch}</span></span>
          <span>acl_epoch: <span className="font-mono">{space.acl_epoch}</span></span>
        </div>
      )}

      <Card
        title={<span className="flex items-center gap-2"><FlaskConical className="h-4 w-4 text-blue-600" /> ★ 快速记忆探针（Memory Probe）</span>}
        actions={<Button size="sm" variant="outline" onClick={() => setWriteOpen(true)} disabled={!tokenScopes.includes('memory:write')}><Plus className="h-3.5 w-3.5" /> 写入测试情景</Button>}
      >
        <p className="mb-3 text-xs text-slate-500 dark:text-slate-400">
          不运行 Agent Loop，直接调用 memtrace_context 查看「如果用户说这句话，当前记忆库会组装出什么样的上下文」。
        </p>
        <Textarea
          rows={2}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !isImeComposing(e)) {
              e.preventDefault();
              void runProbe();
            }
          }}
          aria-label="测试查询"
          className="mb-3 text-sm"
        />
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-xs">
            <div className="flex items-center gap-2">
              <span className="text-slate-500">通道:</span>
              {CHANNELS.map((c) => (
                <label key={c} className="flex items-center gap-1 font-mono">
                  <input type="checkbox" checked={channels.includes(c)} onChange={() => toggleChannel(c)} />
                  {c}
                </label>
              ))}
            </div>
            <label className="flex items-center gap-1.5">
              <span className="text-slate-500">token_budget:</span>
              <Input type="number" min={128} max={1000000} value={budget} onChange={(e) => setBudget(Math.max(128, Number(e.target.value) || 128))} className="w-24 py-1 text-xs" />
            </label>
            <label className="flex items-center gap-1.5">
              <span className="text-slate-500">top_k:</span>
              <Input type="number" min={1} max={200} value={topK} onChange={(e) => setTopK(Math.min(200, Math.max(1, Number(e.target.value) || 20)))} className="w-20 py-1 text-xs" />
            </label>
          </div>
          <div className="flex items-center gap-2">
            <Button variant="primary" loading={probeBusy} onClick={runProbe} disabled={!query.trim()}>
              ▶ 运行探针 (⌘↵)
            </Button>
            <Button
              variant="secondary"
              onClick={() => {
                const sp = new URLSearchParams({
                  q: query,
                  budget: String(budget),
                  top_k: String(topK),
                  channels: channels.join(','),
                });
                navigate(`/spaces/${spaceId}/lab?${sp.toString()}`);
              }}
            >
              进入实验室深挖 <ArrowRight className="h-3.5 w-3.5" />
            </Button>
          </div>
        </div>

        {probeErr != null && <div className="mt-3"><ErrorState compact error={probeErr} /></div>}

        {lastProbe && !probeErr && (
          <div className="mt-4 rounded-md border border-slate-200 bg-slate-50/70 p-3 text-xs dark:border-slate-800 dark:bg-slate-900/60">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="font-mono text-slate-600 dark:text-slate-300">pack_id: {lastProbe.pack_id}</span>
              <span className="flex items-center gap-2">
                {lastProbe.partial ? <Badge tone="amber">partial=true 部分裁剪</Badge> : <Badge tone="green">完整装下</Badge>}
                <span className="font-mono font-semibold">{lastProbe.used_tokens} / {lastProbe.budget_tokens} tokens</span>
              </span>
            </div>
            <div className="mt-2 h-2 w-full overflow-hidden rounded-full bg-slate-200 dark:bg-slate-800">
              <div className="h-full bg-blue-600" style={{ width: `${Math.min(100, (lastProbe.used_tokens / Math.max(1, lastProbe.budget_tokens)) * 100)}%` }} />
            </div>
            <div className="mt-2 flex flex-wrap gap-2">
              {lastProbe.sections.map((s) => (
                <StatusBadge key={s.section} value={s.section} prefix={`${s.items.length} 条 `} />
              ))}
              {lastProbe.warnings.length > 0 && <Badge tone="amber">{lastProbe.warnings.length} 条 warnings</Badge>}
            </div>
          </div>
        )}
      </Card>

      <div className="grid grid-cols-2 gap-3 md:grid-cols-4">
        <Link to={`/spaces/${spaceId}/assertions?state=contested,disputed`} className="block rounded-lg border border-slate-200 bg-white p-3 hover:border-amber-300 dark:border-slate-800 dark:bg-slate-900">
          <div className="text-xs text-slate-500">待处理冲突集 open</div>
          <div className={`mt-1 text-2xl font-bold font-mono ${summaryQ.data?.open_conflicts ? 'text-amber-600' : 'text-slate-800 dark:text-slate-100'}`}>{summaryQ.data?.open_conflicts ?? '—'}</div>
        </Link>
        <Link to={`/spaces/${spaceId}/proposals`} className="block rounded-lg border border-slate-200 bg-white p-3 hover:border-blue-300 dark:border-slate-800 dark:bg-slate-900">
          <div className="text-xs text-slate-500">待审批提案 pending</div>
          <div className={`mt-1 text-2xl font-bold font-mono ${summaryQ.data?.pending_proposals ? 'text-blue-600' : 'text-slate-800 dark:text-slate-100'}`}>{summaryQ.data?.pending_proposals ?? '—'}</div>
        </Link>
        <Link to={`/spaces/${spaceId}/jobs`} className="block rounded-lg border border-slate-200 bg-white p-3 hover:border-blue-300 dark:border-slate-800 dark:bg-slate-900">
          <div className="text-xs text-slate-500">排队/运行中任务</div>
          <div className="mt-1 text-2xl font-bold font-mono text-slate-800 dark:text-slate-100">
            {(jobs.queued ?? 0) + (jobs.running ?? 0) + (jobs.leased ?? 0)}
          </div>
        </Link>
        <Link to={`/spaces/${spaceId}/jobs?status=dead_letter`} className="block rounded-lg border border-slate-200 bg-white p-3 hover:border-red-300 dark:border-slate-800 dark:bg-slate-900">
          <div className="text-xs text-slate-500">死信 dead_letter 任务</div>
          <div className={`mt-1 text-2xl font-bold font-mono ${jobs.dead_letter ? 'text-red-600' : 'text-emerald-600'}`}>{jobs.dead_letter ?? 0}</div>
        </Link>
      </div>

      <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
        <Card title="最近提交动态 (space_commits)" actions={<Button size="sm" variant="ghost" onClick={() => navigate(`/spaces/${spaceId}/jobs`)}>查看任务队列</Button>}>
          <CommitsInlineList spaceId={spaceId} limit={7} />
        </Card>
        <Card title="需要关注">
          <div className="space-y-3 text-xs">
            <div className={`rounded-md border p-3 ${(summaryQ.data?.open_conflicts ?? 0) > 0 ? 'border-amber-200 bg-amber-50/60 dark:border-amber-900 dark:bg-amber-950/20' : 'border-slate-200 dark:border-slate-800'}`}>
              <div className="font-semibold text-slate-800 dark:text-slate-100">争议与冲突断言</div>
              <p className="mt-1 text-slate-600 dark:text-slate-300">
                当前空间有 {summaryQ.data?.open_conflicts ?? 0} 个 open 冲突集。默认 ContextPack 不注入 disputed 状态事实（可在实验室勾选 include_disputed 对比）。
              </p>
              <Button size="sm" variant="outline" className="mt-2" onClick={() => navigate(`/spaces/${spaceId}/assertions?state=contested,disputed`)}>
                查看争议/冲突断言 <ArrowRight className="h-3 w-3" />
              </Button>
            </div>
            <div className={`rounded-md border p-3 ${attentionCount > 0 ? 'border-red-200 bg-red-50/50 dark:border-red-900 dark:bg-red-950/20' : 'border-emerald-200 bg-emerald-50/40 dark:border-emerald-900 dark:bg-emerald-950/20'}`}>
              <div className="font-semibold text-slate-800 dark:text-slate-100">后台任务健康</div>
              <p className="mt-1 text-slate-600 dark:text-slate-300">
                {attentionCount > 0 ? `有 ${jobs.dead_letter ?? 0} 个死信任务、${jobs.failed ?? 0} 个失败任务需要检查。` : '当前没有失败或死信任务。若刚写入的记忆暂未提取，可查看任务队列状态。'}
              </p>
            </div>
          </div>
        </Card>
      </div>

      <WriteEpisodeModal spaceId={spaceId} open={writeOpen} onClose={() => setWriteOpen(false)} tokenScopes={tokenScopes} />
    </div>
  );
}

function WriteEpisodeModal({ spaceId, open, onClose, tokenScopes }: { spaceId: string; open: boolean; onClose: () => void; tokenScopes: string[] }) {
  const [content, setContent] = useState('');
  const [kind, setKind] = useState<'episode' | 'fact'>('episode');
  const [sync, setSync] = useState<'raw' | 'indexed'>('indexed');
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<unknown>(null);
  const queryClient = useQueryClient();

  const payload: Record<string, unknown> = { kind, content: content.trim(), space_id: spaceId, sync };

  const submit = async () => {
    setBusy(true);
    setErr(null);
    try {
      await callTool('memtrace_remember', payload);
      await queryClient.invalidateQueries();
      toast('已写入记忆并提交新 commit', 'success');
      setContent('');
      setConfirmOpen(false);
      onClose();
    } catch (e) {
      setConfirmOpen(false);
      setErr(e);
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <Modal open={open && !confirmOpen} onClose={() => !busy && onClose()} title="写入测试记忆（memtrace_remember）">
        <div className="space-y-3 text-xs">
          <div className="grid grid-cols-2 gap-2">
            <div>
              <label className="field-label">kind</label>
              <Select value={kind} onChange={(e) => setKind(e.target.value as 'episode' | 'fact')} className="w-full">
                <option value="episode">episode（情景原文，立即进入检索）</option>
                <option value="fact">fact（事实陈述）</option>
              </Select>
            </div>
            <div>
              <label className="field-label">sync 同步级别</label>
              <Select value={sync} onChange={(e) => setSync(e.target.value as 'raw' | 'indexed')} className="w-full">
                <option value="indexed">indexed（立即建索引，推荐调试）</option>
                <option value="raw">raw（仅原始写入）</option>
              </Select>
            </div>
          </div>
          <div>
            <label className="field-label">content *</label>
            <Textarea rows={4} value={content} onChange={(e) => setContent(e.target.value)} placeholder="例如：用户上周已经搬到了上海，喜欢喝咖啡。" />
          </div>
          {err != null && <ErrorState compact error={err} />}
          <div className="flex justify-end gap-2">
            <Button variant="ghost" onClick={onClose}>取消</Button>
            <Button variant="primary" disabled={!content.trim()} onClick={() => setConfirmOpen(true)}>下一步确认</Button>
          </div>
        </div>
      </Modal>
      <ConfirmDialog
        open={confirmOpen}
        level="L1"
        title="写入测试记忆"
        consequences={[
          '通过 memtrace_remember 将内容写入目标空间并提交新的 space_commit（不可变追加）。',
          sync === 'indexed' ? 'sync=indexed：同步建立检索索引，写完即可用探针召回验证。' : 'sync=raw：原始写入，后续检索/抽取依引擎异步流程推进。',
          kind === 'fact' ? '注意 kind=fact 会走事实抽取/冲突检测流程，具体字段以引擎解析为准。' : '',
        ].filter(Boolean)}
        paramsPreview={{ ...payload, content: content.slice(0, 80) }}
        requiredTokenScopes={['memory:write']}
        currentTokenScopes={tokenScopes}
        busy={busy}
        onConfirm={submit}
        onClose={() => setConfirmOpen(false)}
      />
    </>
  );
}
