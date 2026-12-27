import { useCallback, useEffect, useMemo, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { HashRouter, Navigate, Route, Routes, useParams } from 'react-router-dom';
import { apiFetch, ApiError } from '../api/client';
import type { MetaResponse } from '../api/types';
import { useAuthStore } from '../auth/store';
import { computeOidcRedirectUri } from '../auth/oidc';
import { Button, ErrorState, Input, Select, Spinner } from '../components/ui';
import { ToastViewport, toast } from '../components/Toast';
import { DetailDrawerHost, DetailNavProvider } from '../components/DetailDrawer';
import { LoginPage, OidcCallbackScreen } from '../pages/LoginPage';
import { AppShell } from './AppShell';
import { useSpaces } from './hooks';
import { filterAllowedViews, getHostOptions, resolveViewForPath } from './allowedViews';
import type { ConsoleViewId } from './allowedViews';
import { OverviewPage } from '../pages/OverviewPage';
import { ObjectsPage } from '../pages/ObjectsPage';
import { ContextLabPage } from '../pages/ContextLabPage';
import { ContextBlocksPage, JobsPage, ProposalsPage } from '../pages/SecondaryPages';

function isCallbackPath(pathname: string): boolean {
  return pathname.endsWith('/auth/callback');
}

function cleanConsoleHomePath(): string {
  const redirect = computeOidcRedirectUri(window.location.pathname, window.location.origin);
  return redirect.replace(/\/auth\/callback$/, '') || '/console';
}

export function App() {
  const token = useAuthStore((s) => s.token);
  const meta = useAuthStore((s) => s.meta);
  const login = useAuthStore((s) => s.login);
  const logout = useAuthStore((s) => s.logout);
  const [callbackDone, setCallbackDone] = useState(false);
  const queryClient = useQueryClient();

  const onCallbackToken = useCallback(
    (accessToken: string) => {
      void (async () => {
        try {
          const m = await apiFetch<MetaResponse>('/v1/console/meta', { tokenOverride: accessToken, skipAuthRedirect: true });
          login(accessToken, m, false);
          window.history.replaceState(null, '', `${cleanConsoleHomePath()}#/`);
          queryClient.clear();
          setCallbackDone(true);
          toast('SSO 登录成功', 'success');
        } catch (err) {
          toast(err instanceof Error ? err.message : String(err), 'error');
          logout();
          window.history.replaceState(null, '', `${cleanConsoleHomePath()}#/`);
          setCallbackDone(true);
        }
      })();
    },
    [login, logout, queryClient],
  );

  if (isCallbackPath(window.location.pathname) && !callbackDone) {
    return (
      <>
        <OidcCallbackScreen onToken={onCallbackToken} />
        <ToastViewport />
      </>
    );
  }

  if (!token) {
    return (
      <>
        <LoginPage />
        <ToastViewport />
      </>
    );
  }

  if (!meta) {
    return (
      <>
        <MetaBootstrap />
        <ToastViewport />
      </>
    );
  }

  return (
    <HashRouter>
      <DetailNavProvider>
        <Routes>
          <Route element={<AppShell />}>
            <Route path="/" element={<RootRedirect />} />
            <Route path="/spaces/:spaceId" element={<SpaceDefaultRedirect />} />
            <Route path="/spaces/:spaceId/overview" element={<ViewGuard view="overview"><OverviewPage /></ViewGuard>} />
            <Route path="/spaces/:spaceId/lab" element={<ViewGuard view="lab"><ContextLabPage /></ViewGuard>} />
            <Route path="/spaces/:spaceId/episodes" element={<ViewGuard view="episodes"><ObjectsPage kind="episodes" /></ViewGuard>} />
            <Route path="/spaces/:spaceId/assertions" element={<ViewGuard view="assertions"><ObjectsPage kind="assertions" /></ViewGuard>} />
            <Route path="/spaces/:spaceId/procedures" element={<ViewGuard view="procedures"><ObjectsPage kind="procedures" /></ViewGuard>} />
            <Route path="/spaces/:spaceId/blocks" element={<ViewGuard view="blocks"><ContextBlocksPage /></ViewGuard>} />
            <Route path="/spaces/:spaceId/jobs" element={<ViewGuard view="jobs"><JobsPage /></ViewGuard>} />
            <Route path="/spaces/:spaceId/proposals" element={<ViewGuard view="proposals"><ProposalsPage /></ViewGuard>} />
            <Route path="*" element={<RootRedirect />} />
          </Route>
        </Routes>
        <DetailDrawerHost />
      </DetailNavProvider>
      <ToastViewport />
    </HashRouter>
  );
}

function MetaBootstrap() {
  const token = useAuthStore((s) => s.token);
  const setMeta = useAuthStore((s) => s.setMeta);
  const logout = useAuthStore((s) => s.logout);
  const metaQ = useQuery({
    queryKey: ['console-meta-bootstrap', token],
    enabled: Boolean(token),
    retry: false,
    queryFn: () => apiFetch<MetaResponse>('/v1/console/meta', { skipAuthRedirect: true }),
  });

  useEffect(() => {
    if (metaQ.data) setMeta(metaQ.data);
  }, [metaQ.data, setMeta]);

  if (metaQ.isLoading || metaQ.data) {
    return (
      <div className="flex min-h-screen items-center justify-center bg-slate-50 dark:bg-slate-950">
        <Spinner label="正在验证会话并加载控制台元数据…" />
      </div>
    );
  }

  const status = metaQ.error instanceof ApiError ? metaQ.error.httpStatus : 0;
  return (
    <div className="flex min-h-screen items-center justify-center bg-slate-50 p-6 dark:bg-slate-950">
      <div className="w-full max-w-lg rounded-xl border border-slate-200 bg-white p-6 dark:border-slate-800 dark:bg-slate-900">
        <ErrorState error={metaQ.error} onRetry={() => metaQ.refetch()} />
        {status === 401 && (
          <p className="mt-3 text-xs text-slate-500">本地会话中的凭证已失效，可点击下方清除凭证后重新登录。</p>
        )}
        <div className="mt-4 flex justify-end">
          <Button variant="secondary" onClick={logout}>
            清除本地凭证并重新登录
          </Button>
        </div>
      </div>
    </div>
  );
}

function useAllowedViews(): ConsoleViewId[] {
  const host = getHostOptions();
  return useMemo(
    () => filterAllowedViews(
      ['overview', 'lab', 'episodes', 'assertions', 'procedures', 'blocks', 'jobs', 'proposals'] as const,
      host.allowedViews,
    ),
    [host.allowedViews],
  );
}

function ViewGuard({ view, children }: { view: ConsoleViewId; children: React.ReactNode }) {
  const { spaceId } = useParams<{ spaceId: string }>();
  const allowed = useAllowedViews();
  const resolved = resolveViewForPath(view, allowed);
  if (!resolved) return <div className="p-6 text-sm">无可用视图（allowedViews 为空，fail-closed）。</div>;
  if (resolved !== view) return <Navigate to={`/spaces/${spaceId}/${resolved}`} replace />;
  return <>{children}</>;
}

function SpaceDefaultRedirect() {
  const { spaceId } = useParams<{ spaceId: string }>();
  const allowed = useAllowedViews();
  const target = resolveViewForPath('overview', allowed);
  if (!target) return <div className="p-6 text-sm">无可用视图（fail-closed）。</div>;
  return <Navigate to={`/spaces/${spaceId}/${target}`} replace />;
}

function RootRedirect() {
  const spacesQ = useSpaces();
  const allowed = useAllowedViews();
  const targetView = resolveViewForPath('overview', allowed);

  if (!targetView) return <div className="p-6 text-sm">无可用视图（allowedViews 为空，fail-closed）。</div>;
  if (spacesQ.isLoading) return <Spinner label="正在加载可访问空间…" />;
  if (spacesQ.isError) return <ErrorState error={spacesQ.error} onRetry={() => spacesQ.refetch()} />;
  const spaces = spacesQ.data?.spaces ?? [];
  if (spaces.length === 0) return <NoSpacesLanding />;
  return <Navigate to={`/spaces/${spaces[0].space_id}/${targetView}`} replace />;
}

function NoSpacesLanding() {
  const [kind, setKind] = useState('agent_experience');
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<unknown>(null);
  const queryClient = useQueryClient();

  const createFirst = async () => {
    setBusy(true);
    setErr(null);
    try {
      await apiFetch('/v1/spaces', { method: 'POST', body: { space_kind: kind } });
      await queryClient.invalidateQueries({ queryKey: ['spaces'] });
      toast('首个空间已创建', 'success');
    } catch (e) {
      setErr(e);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="mx-auto mt-12 max-w-lg rounded-xl border border-slate-200 bg-white p-6 shadow-sm dark:border-slate-800 dark:bg-slate-900">
      <h2 className="text-base font-bold">当前身份下还没有可见的记忆空间</h2>
      <p className="mt-2 text-xs leading-relaxed text-slate-500">
        空间按 ACL 与 RLS 隔离。你可以新建一个空间开始调试，或请空间属主为你的 principal 授予 memory:read 权限。
      </p>
      <div className="mt-4 flex items-center gap-2">
        <Select value={kind} onChange={(e) => setKind(e.target.value)} className="flex-1 text-xs" aria-label="空间类型">
          {['agent_experience', 'user_profile', 'domain_knowledge', 'project_context', 'skill_library', 'shared_brain'].map((k) => (
            <option key={k} value={k}>{k}</option>
          ))}
        </Select>
        <Button variant="primary" loading={busy} onClick={createFirst}>
          创建空间
        </Button>
      </div>
      {err != null && <div className="mt-3"><ErrorState compact error={err} /></div>}
      <div className="mt-4">
        <Input value={`当前身份: ${useAuthStore.getState().meta?.auth.principal_id ?? ''}`} readOnly className="text-xs" />
      </div>
    </div>
  );
}
