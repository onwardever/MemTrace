import { useEffect, useRef, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Eye, EyeOff, KeyRound, LogIn, ShieldCheck } from 'lucide-react';
import { apiFetch, ApiError } from '../api/client';
import type { MetaResponse, PublicConfig } from '../api/types';
import { useAuthStore } from '../auth/store';
import { completeOidcCallback, startOidcLogin } from '../auth/oidc';
import { Button, Input, Spinner } from '../components/ui';

export function LoginPage() {
  const [tokenInput, setTokenInput] = useState('');
  const [showToken, setShowToken] = useState(false);
  const [remember, setRemember] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const expiredNotice = useAuthStore((s) => s.expiredNotice);
  const login = useAuthStore((s) => s.login);

  const publicCfg = useQuery({
    queryKey: ['console-public-config'],
    queryFn: () => apiFetch<PublicConfig>('/v1/console/public-config', { skipAuthRedirect: true }),
    retry: false,
  });

  const doLogin = async () => {
    const trimmed = tokenInput.trim();
    if (!trimmed) {
      setError('请输入 Bearer Token 或 API Key（例如 mtk_ 开头的 API Key）');
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const meta = await apiFetch<MetaResponse>('/v1/console/meta', { tokenOverride: trimmed, skipAuthRedirect: true });
      login(trimmed, meta, remember);
      setTokenInput('');
    } catch (err) {
      if (err instanceof ApiError) setError(err.publicMessage);
      else setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const oidc = publicCfg.data?.oidc;
  const oidcEnabled = Boolean(oidc && oidc.enabled);

  return (
    <div className="flex min-h-screen items-center justify-center bg-slate-50 px-4 dark:bg-slate-950">
      <div className="w-full max-w-md rounded-2xl border border-slate-200 bg-white p-7 shadow-lg dark:border-slate-800 dark:bg-slate-900">
        <div className="mb-6 flex items-center gap-3">
          <div className="flex h-11 w-11 items-center justify-center rounded-xl bg-blue-600 text-white shadow-sm">
            <ShieldCheck className="h-6 w-6" />
          </div>
          <div>
            <h1 className="text-lg font-bold text-slate-900 dark:text-slate-50">MemTrace 记忆库控制台</h1>
            <p className="text-xs text-slate-500 dark:text-slate-400">面向 Agent 开发者的记忆调试与上下文工作台</p>
          </div>
        </div>

        {expiredNotice && (
          <div role="alert" className="mb-4 rounded-md border border-amber-300 bg-amber-50 p-3 text-xs text-amber-900 dark:border-amber-800 dark:bg-amber-950/40 dark:text-amber-200">
            {expiredNotice}
          </div>
        )}

        <div className="space-y-3">
          <label className="field-label" htmlFor="login-token-input">
            API Token / Bearer Token
          </label>
          <div className="relative">
            <Input
              id="login-token-input"
              type={showToken ? 'text' : 'password'}
              autoComplete="off"
              spellCheck={false}
              value={tokenInput}
              onChange={(e) => setTokenInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !(e.nativeEvent as KeyboardEvent).isComposing) {
                  e.preventDefault();
                  void doLogin();
                }
              }}
              placeholder="mtk_… 或配置的本地 Token"
              className="pr-10 font-mono text-xs"
            />
            <button
              type="button"
              aria-label={showToken ? '隐藏 Token' : '显示 Token'}
              onClick={() => setShowToken((s) => !s)}
              className="absolute right-2.5 top-2 text-slate-400 hover:text-slate-600"
            >
              {showToken ? <EyeOff className="h-4 w-4" /> : <Eye className="h-4 w-4" />}
            </button>
          </div>
          <label className="flex items-center gap-2 text-xs text-slate-600 dark:text-slate-300">
            <input type="checkbox" checked={remember} onChange={(e) => setRemember(e.target.checked)} />
            在本标签页会话中保持登录（存 sessionStorage，关闭标签页即清除；绝不写入 localStorage）
          </label>
          <p className="text-[11px] leading-relaxed text-slate-500 dark:text-slate-400">
            未勾选时 Token 仅保存在当前页面内存中，刷新页面需重新粘贴。Token 仅作为 Authorization: Bearer 请求头发送给本服务 API，不写入 URL。
          </p>

          {error && (
            <div role="alert" className="rounded-md border border-red-200 bg-red-50 p-2.5 text-xs text-red-700 dark:border-red-800 dark:bg-red-950/40 dark:text-red-200">
              {error}
            </div>
          )}

          <Button variant="primary" className="w-full" loading={busy} onClick={doLogin}>
            <KeyRound className="h-4 w-4" />
            验证 Token 并进入控制台
          </Button>
        </div>

        {oidcEnabled && oidc && (
          <div className="mt-6 border-t border-slate-100 pt-5 dark:border-slate-800">
            <Button
              variant="secondary"
              className="w-full"
              disabled={busy}
              onClick={async () => {
                setBusy(true);
                setError(null);
                try {
                  await startOidcLogin(oidc);
                } catch (err) {
                  setError(err instanceof Error ? err.message : String(err));
                  setBusy(false);
                }
              }}
            >
              <LogIn className="h-4 w-4" />
              使用企业 SSO（OIDC PKCE）登录
            </Button>
            <p className="mt-2 text-center text-[11px] text-slate-400">
              Issuer: {oidc.issuer}
            </p>
          </div>
        )}

        <div className="mt-6 rounded-md bg-slate-50 p-3 text-[11px] leading-relaxed text-slate-500 dark:bg-slate-950 dark:text-slate-400">
          <p className="font-medium text-slate-600 dark:text-slate-300">如何获取 Token？</p>
          <p className="mt-1">使用 CLI 签发短期最小权限 API Key：<code className="font-mono">memtrace token issue --principal usr:alice --scopes memory:read,memory:write</code>，或填写服务端配置的本地 Bearer Token。</p>
        </div>
      </div>
    </div>
  );
}

export function OidcCallbackScreen({ onToken }: { onToken: (token: string) => void }) {
  const [error, setError] = useState<string | null>(null);
  const startedRef = useRef(false);

  useEffect(() => {
    if (startedRef.current) return;
    startedRef.current = true;
    let cancelled = false;
    completeOidcCallback(window.location.search)
      .then((token) => {
        if (!cancelled) onToken(token);
      })
      .catch((err) => {
        if (!cancelled) setError(err instanceof Error ? err.message : String(err));
      });
    return () => {
      cancelled = true;
    };
  }, [onToken]);

  return (
    <div className="flex min-h-screen items-center justify-center bg-slate-50 p-6 dark:bg-slate-950">
      <div className="w-full max-w-md rounded-xl border border-slate-200 bg-white p-6 dark:border-slate-800 dark:bg-slate-900">
        {error ? (
          <>
            <h2 className="text-base font-semibold text-red-600">企业 SSO 登录未完成</h2>
            <p className="mt-2 text-sm text-slate-600 dark:text-slate-300">{error}</p>
            <div className="mt-4">
              <Button variant="primary" onClick={() => window.location.replace('/console')}>
                返回控制台登录页
              </Button>
            </div>
          </>
        ) : (
          <Spinner label="正在用授权码换取访问令牌（PKCE 校验中）…" />
        )}
      </div>
    </div>
  );
}
