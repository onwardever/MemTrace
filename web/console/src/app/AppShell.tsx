import React, { useEffect, useMemo, useState } from 'react';
import { NavLink, Outlet, useLocation, useNavigate, useParams } from 'react-router-dom';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import {
  BellRing,
  Boxes,
  Brain,
  FlaskConical,
  GitBranch,
  Layers,
  ListChecks,
  Moon,
  Monitor,
  Plus,
  Sparkles,
  Sun,
  Wrench,
} from 'lucide-react';
import { apiFetch } from '../api/client';
import type { SpaceKind } from '../api/types';
import { SPACE_KINDS, SPACE_KIND_LABELS } from '../api/types';
import { useAuthStore } from '../auth/store';
import { Badge, Button, Input, Modal, Select } from '../components/ui';
import { SCOPE_META } from '../lib/permissions';
import { useSpaces, useSpaceSummary } from './hooks';
import { filterAllowedViews, getHostOptions } from './allowedViews';
import type { ConsoleViewId } from './allowedViews';
import type { ThemeMode, WorkMode } from './uiStore';
import { useUiStore } from './uiStore';

const VIEW_LABELS: Record<ConsoleViewId, string> = {
  overview: '调试首页',
  lab: 'ContextPack 实验室',
  episodes: '情景 Episodes',
  assertions: '语义断言 Assertions',
  procedures: '程序技能 Procedures',
  blocks: '上下文块 Context Blocks',
  jobs: '任务队列 Jobs',
  proposals: '审批提案（只读）',
};

function defaultViewForMode(mode: WorkMode): ConsoleViewId {
  if (mode === 'govern') return 'assertions';
  if (mode === 'ops') return 'jobs';
  return 'overview';
}

function isViewSegmentAllowed(seg: string, allowed: readonly ConsoleViewId[]): seg is ConsoleViewId {
  return (allowed as readonly string[]).includes(seg);
}

function IdentityModal({ open, onClose }: { open: boolean; onClose: () => void }) {
  const meta = useAuthStore((s) => s.meta);
  const logout = useAuthStore((s) => s.logout);
  const navigate = useNavigate();
  const auth = meta?.auth;
  return (
    <Modal open={open} onClose={onClose} title="当前登录身份与权限">
      {auth && (
        <div className="space-y-4 text-xs">
          <div className="grid grid-cols-[110px_1fr] gap-y-1.5">
            <span className="text-slate-500">principal_id</span>
            <span className="font-mono font-semibold text-slate-800 dark:text-slate-100">{auth.principal_id}</span>
            <span className="text-slate-500">agent_id</span>
            <span className="font-mono">{auth.agent_id}</span>
            <span className="text-slate-500">tenant_id</span>
            <span className="font-mono text-[11px]">{auth.tenant_id}</span>
            <span className="text-slate-500">人格迁移授权</span>
            <span className={auth.persona_transfer_authorized ? 'text-emerald-600' : 'text-slate-500'}>
              {auth.persona_transfer_authorized ? '已授权 (persona_transfer)' : '未授权'}
            </span>
            <span className="text-slate-500">服务端版本</span>
            <span className="font-mono">{meta?.server_version} (api_contract={meta?.api_contract_version})</span>
          </div>
          <div className="space-y-1.5">
            <div className="font-semibold text-slate-700 dark:text-slate-200">Token Scope 权限清单（服务端强制执行）</div>
            {(auth.all_scopes as string[]).map((s) => {
              const granted = auth.token_scopes.includes(s);
              const info = (SCOPE_META as Record<string, { label: string; description: string }>)[s];
              return (
                <div key={s} className="flex items-start justify-between gap-3 rounded border border-slate-100 px-2.5 py-1.5 dark:border-slate-800">
                  <div>
                    <div className="font-medium text-slate-800 dark:text-slate-200">
                      {info?.label ?? s} <span className="font-mono text-[11px] text-slate-400">{s}</span>
                    </div>
                    <div className="text-[11px] text-slate-500">{info?.description}</div>
                  </div>
                  <Badge tone={granted ? 'green' : 'slate'}>{granted ? '已授予 ✓' : '未授予'}</Badge>
                </div>
              );
            })}
          </div>
          <div className="flex items-center justify-between pt-1">
            <Button
              variant="danger"
              onClick={() => {
                logout();
                onClose();
                navigate('/', { replace: true });
              }}
            >
              清除本地凭证退出
            </Button>
            <Button variant="ghost" onClick={onClose}>
              关闭
            </Button>
          </div>
        </div>
      )}
    </Modal>
  );
}

function CreateSpaceModal({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [kind, setKind] = useState<SpaceKind>('agent_experience');
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const mutation = useMutation({
    mutationFn: (spaceKind: string) =>
      apiFetch<{ space_id: string; branch_id: string }>('/v1/spaces', { method: 'POST', body: { space_kind: spaceKind } }),
    onSuccess: (res) => {
      void queryClient.invalidateQueries({ queryKey: ['spaces'] });
      onClose();
      if (res.space_id) navigate(`/spaces/${res.space_id}/overview`);
    },
  });

  return (
    <Modal open={open} onClose={() => !mutation.isPending && onClose()} title="新建记忆空间">
      <div className="space-y-4 text-sm">
        <p className="text-xs text-slate-500 dark:text-slate-400">
          空间是权限、分支、检索与治理的隔离边界。创建走 POST /v1/spaces（需 memory:write 权限，成功返回 HTTP 201）。
        </p>
        <div>
          <label className="field-label" htmlFor="create-space-kind">
            空间类型 (space_kind)
          </label>
          <Select id="create-space-kind" value={kind} onChange={(e) => setKind(e.target.value as SpaceKind)} className="w-full">
            {SPACE_KINDS.map((k) => (
              <option key={k} value={k}>
                {SPACE_KIND_LABELS[k]} ({k})
              </option>
            ))}
          </Select>
        </div>
        {mutation.error && (
          <div role="alert" className="rounded bg-red-50 p-2 text-xs text-red-700 dark:bg-red-950/40 dark:text-red-200">
            {mutation.error instanceof Error ? mutation.error.message : String(mutation.error)}
          </div>
        )}
        <div className="flex justify-end gap-2">
          <Button variant="ghost" onClick={onClose} disabled={mutation.isPending}>
            取消
          </Button>
          <Button variant="primary" loading={mutation.isPending} onClick={() => mutation.mutate(kind)}>
            创建空间
          </Button>
        </div>
      </div>
    </Modal>
  );
}

function ModeIcon({ mode }: { mode: WorkMode }) {
  if (mode === 'govern') return <ListChecks className="h-3.5 w-3.5" />;
  if (mode === 'ops') return <Wrench className="h-3.5 w-3.5" />;
  return <FlaskConical className="h-3.5 w-3.5" />;
}

export function AppShell() {
  const host = getHostOptions();
  const allowedViews = useMemo(() => filterAllowedViews(
    ['overview', 'lab', 'episodes', 'assertions', 'procedures', 'blocks', 'jobs', 'proposals'] as const,
    host.allowedViews,
  ), [host.allowedViews]);
  const showNav = host.chrome?.navigation !== false;
  const showModeSwitcher = host.chrome?.modeSwitcher !== false;
  const showCreateSpace = host.chrome?.createSpace !== false;

  const { spaceId: routeSpaceId } = useParams<{ spaceId?: string }>();
  const location = useLocation();
  const navigate = useNavigate();
  const spacesQ = useSpaces();
  const spaces = useMemo(() => spacesQ.data?.spaces ?? [], [spacesQ.data]);
  const activeSpaceId = routeSpaceId ?? spaces[0]?.space_id;
  const summaryQ = useSpaceSummary(activeSpaceId);

  const mode = useUiStore((s) => s.mode);
  const setMode = useUiStore((s) => s.setMode);
  const theme = useUiStore((s) => s.theme);
  const setTheme = useUiStore((s) => s.setTheme);
  const meta = useAuthStore((s) => s.meta);

  const [filter, setFilter] = useState('');
  const [idOpen, setIdOpen] = useState(false);
  const [createOpen, setCreateOpen] = useState(false);

  useEffect(() => {
    if (allowedViews.length > 0 && routeSpaceId) {
      const seg = location.pathname.split('/').filter(Boolean)[2] ?? '';
      if (!isViewSegmentAllowed(seg, allowedViews)) {
        navigate(`/spaces/${routeSpaceId}/${allowedViews[0]}`, { replace: true });
      }
    }
  }, [allowedViews, location.pathname, navigate, routeSpaceId]);

  const envInfo = useMemo(() => {
    const h = window.location.hostname.toLowerCase();
    if (h.includes('prod')) return { label: 'PRODUCTION', cls: 'bg-red-600 text-white' };
    if (h.includes('staging') || h.includes('stg')) return { label: 'STAGING', cls: 'bg-amber-500 text-white' };
    return { label: 'LOCAL / DEV', cls: 'bg-slate-700 text-slate-100 dark:bg-slate-800' };
  }, []);

  const groups = useMemo(() => {
    const m = new Map<string, typeof spaces>();
    const kw = filter.trim().toLowerCase();
    for (const s of spaces) {
      if (kw && !s.space_id.toLowerCase().includes(kw) && !(SPACE_KIND_LABELS[s.space_kind] ?? s.space_kind).toLowerCase().includes(kw) && !s.space_kind.toLowerCase().includes(kw) && !s.owner_principal_id.toLowerCase().includes(kw)) {
        continue;
      }
      const arr = m.get(s.space_kind) ?? [];
      arr.push(s);
      m.set(s.space_kind, arr);
    }
    return Array.from(m.entries());
  }, [spaces, filter]);

  const orderedNavForMode = ((): { view: ConsoleViewId; to: (sid: string) => string; icon: React.ReactNode }[] => {
    const base: Record<ConsoleViewId, { view: ConsoleViewId; to: (sid: string) => string; icon: React.ReactNode }> = {
      overview: { view: 'overview', to: (s) => `/spaces/${s}/overview`, icon: <Brain className="h-3.5 w-3.5" /> },
      lab: { view: 'lab', to: (s) => `/spaces/${s}/lab`, icon: <FlaskConical className="h-3.5 w-3.5" /> },
      episodes: { view: 'episodes', to: (s) => `/spaces/${s}/episodes`, icon: <Layers className="h-3.5 w-3.5" /> },
      assertions: { view: 'assertions', to: (s) => `/spaces/${s}/assertions`, icon: <Boxes className="h-3.5 w-3.5" /> },
      procedures: { view: 'procedures', to: (s) => `/spaces/${s}/procedures`, icon: <Sparkles className="h-3.5 w-3.5" /> },
      blocks: { view: 'blocks', to: (s) => `/spaces/${s}/blocks`, icon: <GitBranch className="h-3.5 w-3.5" /> },
      jobs: { view: 'jobs', to: (s) => `/spaces/${s}/jobs`, icon: <Wrench className="h-3.5 w-3.5" /> },
      proposals: { view: 'proposals', to: (s) => `/spaces/${s}/proposals`, icon: <ListChecks className="h-3.5 w-3.5" /> },
    };
    const order: ConsoleViewId[] =
      mode === 'debug'
        ? ['overview', 'lab', 'episodes', 'assertions', 'procedures', 'blocks', 'proposals', 'jobs']
        : mode === 'govern'
          ? ['assertions', 'proposals', 'procedures', 'episodes', 'blocks', 'overview', 'lab', 'jobs']
          : ['jobs', 'overview', 'blocks', 'proposals', 'assertions', 'episodes', 'lab', 'procedures'];
    return order.filter((v) => allowedViews.includes(v)).map((v) => base[v]);
  })();

  if (allowedViews.length === 0) {
    return (
      <div className="flex min-h-screen items-center justify-center p-6 text-sm text-slate-600">
        无可用控制台视图：宿主传入的 allowedViews 为空（fail-closed 保护）。
      </div>
    );
  }

  const handleModeChange = (m: WorkMode) => {
    setMode(m);
    const targetView = defaultViewForMode(m);
    const actualView = allowedViews.includes(targetView) ? targetView : allowedViews[0];
    if (activeSpaceId) {
      if (m === 'govern' && actualView === 'assertions') {
        navigate(`/spaces/${activeSpaceId}/assertions?state=contested,disputed`);
      } else {
        navigate(`/spaces/${activeSpaceId}/${actualView}`);
      }
    }
  };

  const switchTheme = () => {
    const next: ThemeMode = theme === 'auto' ? 'light' : theme === 'light' ? 'dark' : 'auto';
    setTheme(next);
  };

  const deadLetters = summaryQ.data?.jobs_by_status?.dead_letter ?? 0;

  return (
    <div className="flex h-screen flex-col overflow-hidden bg-slate-50 dark:bg-slate-950">
      <div className={`flex items-center justify-between px-3 py-1 text-[11px] font-medium ${envInfo.cls}`}>
        <span>
          环境 {envInfo.label} · {window.location.host}
        </span>
        <span>
          MemTrace {meta?.server_version} · API 契约 v{meta?.api_contract_version}
        </span>
      </div>

      <header className="flex flex-wrap items-center justify-between gap-2 border-b border-slate-200 bg-white px-3 py-2 dark:border-slate-800 dark:bg-slate-900">
        <div className="flex flex-wrap items-center gap-3">
          <div className="flex items-center gap-2">
            <div className="flex h-7 w-7 items-center justify-center rounded-md bg-blue-600 text-white">
              <Brain className="h-4 w-4" />
            </div>
            <span className="text-sm font-bold tracking-tight text-slate-900 dark:text-white">MemTrace 记忆库控制台</span>
          </div>
          {showModeSwitcher && (
            <div className="flex items-center rounded-md border border-slate-200 bg-slate-50 p-0.5 dark:border-slate-700 dark:bg-slate-800" role="group" aria-label="工作模式切换">
              {(['debug', 'govern', 'ops'] as WorkMode[]).map((m) => (
                <button
                  key={m}
                  type="button"
                  onClick={() => handleModeChange(m)}
                  className={`flex items-center gap-1 rounded px-2.5 py-1 text-xs font-medium transition-colors ${
                    mode === m
                      ? 'bg-white text-blue-700 shadow-sm dark:bg-slate-700 dark:text-blue-300'
                      : 'text-slate-600 hover:text-slate-900 dark:text-slate-300 dark:hover:text-white'
                  }`}
                >
                  <ModeIcon mode={m} />
                  {m === 'debug' ? '调试模式' : m === 'govern' ? '治理模式' : '运维模式'}
                </button>
              ))}
            </div>
          )}
        </div>

        <div className="flex items-center gap-2">
          {spaces.length > 0 && activeSpaceId && (
            <Select
              aria-label="快速切换空间"
              className="max-w-[240px] text-xs"
              value={activeSpaceId}
              onChange={(e) => {
                const sid = e.target.value;
                const seg = location.pathname.split('/').filter(Boolean)[2] ?? 'overview';
                const target = isViewSegmentAllowed(seg, allowedViews) ? seg : allowedViews[0];
                navigate(`/spaces/${sid}/${target}${location.search ? location.search.replace(/&?(item|itemKind|itemSpace)=[^&]*/g, '') : ''}`);
              }}
            >
              {spaces.map((s) => (
                <option key={s.space_id} value={s.space_id}>
                  {SPACE_KIND_LABELS[s.space_kind] ?? s.space_kind} · #{s.space_id.slice(0, 8)}
                </option>
              ))}
            </Select>
          )}
          {deadLetters > 0 && (
            <Button size="sm" variant="ghost" onClick={() => activeSpaceId && navigate(`/spaces/${activeSpaceId}/jobs?status=dead_letter`)} title="存在死信后台任务，点击前往查看">
              <BellRing className="h-3.5 w-3.5 text-red-500" />
              <span className="text-xs text-red-600">{deadLetters} 死信</span>
            </Button>
          )}
          <button
            type="button"
            onClick={switchTheme}
            aria-label="切换明暗主题"
            title={`当前主题: ${theme}（点击切换 auto/light/dark）`}
            className="rounded-md border border-slate-200 p-1.5 text-slate-600 hover:bg-slate-50 dark:border-slate-700 dark:text-slate-300 dark:hover:bg-slate-800"
          >
            {theme === 'dark' ? <Moon className="h-4 w-4" /> : theme === 'light' ? <Sun className="h-4 w-4" /> : <Monitor className="h-4 w-4" />}
          </button>
          <Button size="sm" variant="secondary" onClick={() => setIdOpen(true)}>
            <span className="max-w-[140px] truncate font-mono">{meta?.auth.principal_id}</span>
            <span className="hidden text-[11px] text-slate-400 sm:inline">[{meta?.auth.token_scopes.length} scopes]</span>
          </Button>
        </div>
      </header>

      <div className="flex min-h-0 flex-1">
        {showNav && (
          <aside className="flex w-64 shrink-0 flex-col border-r border-slate-200 bg-white dark:border-slate-800 dark:bg-slate-900">
            <div className="space-y-2 border-b border-slate-100 p-2.5 dark:border-slate-800">
              <Input
                placeholder="筛选空间 / 属主 / 类型…"
                value={filter}
                onChange={(e) => setFilter(e.target.value)}
                className="text-xs"
                aria-label="筛选空间"
              />
              {showCreateSpace && (
                <Button size="sm" variant="outline" className="w-full" onClick={() => setCreateOpen(true)}>
                  <Plus className="h-3.5 w-3.5" /> 新建空间
                </Button>
              )}
            </div>
            <nav aria-label="对象导航" className="flex-1 overflow-y-auto p-2 text-xs">
              {spacesQ.isLoading && <div className="p-2 text-slate-400">加载空间列表…</div>}
              {!spacesQ.isLoading && groups.length === 0 && <div className="p-2 text-slate-400">没有匹配的空间</div>}
              {groups.map(([kind, list]) => (
                <div key={kind} className="mb-2.5">
                  <div className="px-2 pb-1 pt-1 text-[11px] font-semibold uppercase tracking-wide text-slate-400">
                    {SPACE_KIND_LABELS[kind] ?? kind} ({list.length})
                  </div>
                  {list.map((s) => {
                    const isCurrent = s.space_id === activeSpaceId;
                    return (
                      <div key={s.space_id}>
                        <button
                          type="button"
                          onClick={() => navigate(`/spaces/${s.space_id}/${allowedViews.includes(mode === 'debug' ? 'overview' : allowedViews[0]) ? defaultViewForMode(mode) : allowedViews[0]}`)}
                          className={`flex w-full items-center justify-between rounded px-2 py-1.5 text-left font-medium transition-colors ${
                            isCurrent
                              ? 'bg-blue-50 text-blue-700 dark:bg-blue-950/50 dark:text-blue-300'
                              : 'text-slate-700 hover:bg-slate-100 dark:text-slate-200 dark:hover:bg-slate-800'
                          }`}
                        >
                          <span className="truncate font-mono text-xs">{s.owner_principal_id === meta?.auth.principal_id ? '本人空间' : s.owner_principal_id}</span>
                          <span className="font-mono text-[10px] text-slate-400">#{s.space_id.slice(0, 6)}</span>
                        </button>
                        {isCurrent && (
                          <div className="ml-3 mt-0.5 space-y-0.5 border-l border-slate-200 pl-1.5 dark:border-slate-800">
                            {orderedNavForMode.map((entry) => (
                              <NavLink
                                key={entry.view}
                                to={entry.to(s.space_id)}
                                className={({ isActive }) =>
                                  `flex items-center justify-between rounded px-2 py-1.5 transition-colors ${
                                    isActive
                                      ? 'bg-blue-50 font-semibold text-blue-700 dark:bg-blue-950/60 dark:text-blue-300'
                                      : 'text-slate-600 hover:bg-slate-50 dark:text-slate-300 dark:hover:bg-slate-800/70'
                                  }`
                                }
                              >
                                <span className="flex items-center gap-1.5">
                                  {entry.icon}
                                  {VIEW_LABELS[entry.view]}
                                  {entry.view === 'lab' && <span className="text-amber-500">★</span>}
                                </span>
                                {entry.view === 'proposals' && summaryQ.data && summaryQ.data.pending_proposals > 0 && (
                                  <Badge tone="amber">{summaryQ.data.pending_proposals}</Badge>
                                )}
                                {entry.view === 'jobs' && deadLetters > 0 && <Badge tone="red">{deadLetters}</Badge>}
                              </NavLink>
                            ))}
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              ))}
            </nav>
            <div className="border-t border-slate-100 p-2.5 text-[11px] text-slate-400 dark:border-slate-800">
              只走领域 API · 无 SQL 编辑器 · 数据修改仅通过不可变修订与领域动作
            </div>
          </aside>
        )}

        <main className="flex-1 overflow-y-auto p-4">
          <Outlet />
        </main>
      </div>

      <IdentityModal open={idOpen} onClose={() => setIdOpen(false)} />
      <CreateSpaceModal open={createOpen} onClose={() => setCreateOpen(false)} />
    </div>
  );
}
