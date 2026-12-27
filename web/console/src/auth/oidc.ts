import type { OidcPublicConfig } from '../api/types';

const PKCE_STORAGE_KEY = 'memtrace.console.pkce';

export function bytesToBase64Url(bytes: Uint8Array): string {
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  const b64 = globalThis.btoa(bin);
  return b64.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '');
}

export async function generatePkcePair(): Promise<{ verifier: string; challenge: string }> {
  const raw = new Uint8Array(32);
  globalThis.crypto.getRandomValues(raw);
  const verifier = bytesToBase64Url(raw);
  const digest = await globalThis.crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier));
  const challenge = bytesToBase64Url(new Uint8Array(digest));
  return { verifier, challenge };
}

export function computeOidcRedirectUri(pathname: string, origin: string): string {
  const idx = pathname.indexOf('/console');
  const base = idx >= 0 ? pathname.slice(0, idx + '/console'.length) : '';
  return `${origin}${base}/auth/callback`;
}

interface OidcDiscovery {
  authorization_endpoint: string;
  token_endpoint: string;
}

interface PkceSession {
  verifier: string;
  state: string;
  tokenEndpoint: string;
  redirectUri: string;
  clientId: string;
  createdAt: number;
}

async function discover(issuer: string): Promise<OidcDiscovery> {
  const wellKnown = `${issuer.replace(/\/+$/, '')}/.well-known/openid-configuration`;
  const res = await fetch(wellKnown, { credentials: 'omit' });
  if (!res.ok) throw new Error(`OIDC 发现文档拉取失败 (HTTP ${res.status})`);
  const doc = (await res.json()) as Partial<OidcDiscovery>;
  if (!doc.authorization_endpoint || !doc.token_endpoint) throw new Error('OIDC 发现文档缺少端点信息');
  return { authorization_endpoint: doc.authorization_endpoint, token_endpoint: doc.token_endpoint };
}

export async function startOidcLogin(oidc: OidcPublicConfig): Promise<void> {
  const endpoints = await discover(oidc.issuer);
  const { verifier, challenge } = await generatePkcePair();
  const stateBytes = new Uint8Array(24);
  globalThis.crypto.getRandomValues(stateBytes);
  const state = bytesToBase64Url(stateBytes);
  const redirectUri = computeOidcRedirectUri(window.location.pathname, window.location.origin);
  const session: PkceSession = {
    verifier,
    state,
    tokenEndpoint: endpoints.token_endpoint,
    redirectUri,
    clientId: oidc.client_id,
    createdAt: Date.now(),
  };
  window.sessionStorage.setItem(PKCE_STORAGE_KEY, JSON.stringify(session));

  const u = new URL(endpoints.authorization_endpoint);
  u.searchParams.set('response_type', 'code');
  u.searchParams.set('client_id', oidc.client_id);
  u.searchParams.set('redirect_uri', redirectUri);
  u.searchParams.set('scope', oidc.scopes || 'openid profile');
  u.searchParams.set('state', state);
  u.searchParams.set('code_challenge', challenge);
  u.searchParams.set('code_challenge_method', 'S256');
  window.location.assign(u.toString());
}

export async function completeOidcCallback(search: string): Promise<string> {
  const params = new URLSearchParams(search);
  const err = params.get('error');
  if (err) throw new Error(`OIDC 授权失败: ${params.get('error_description') || err}`);
  const code = params.get('code');
  const state = params.get('state');
  if (!code || !state) throw new Error('回调参数缺少 code 或 state');

  const raw = window.sessionStorage.getItem(PKCE_STORAGE_KEY);
  window.sessionStorage.removeItem(PKCE_STORAGE_KEY);
  if (!raw) throw new Error('未找到 PKCE 会话（可能已超时或跨浏览器打开），请重新发起登录');
  const session = JSON.parse(raw) as PkceSession;
  if (session.state !== state) throw new Error('PKCE state 校验不一致，已拒绝登录');
  if (Date.now() - session.createdAt > 10 * 60 * 1000) throw new Error('PKCE 登录会话已过期（超过 10 分钟），请重试');

  const body = new URLSearchParams({
    grant_type: 'authorization_code',
    client_id: session.clientId,
    code,
    redirect_uri: session.redirectUri,
    code_verifier: session.verifier,
  });
  const res = await fetch(session.tokenEndpoint, {
    method: 'POST',
    headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    body: body.toString(),
    credentials: 'omit',
  });
  if (!res.ok) {
    const txt = await res.text().catch(() => '');
    throw new Error(`令牌交换失败 (HTTP ${res.status}): ${txt.slice(0, 200)}`);
  }
  const data = (await res.json()) as { access_token?: string };
  if (!data.access_token) throw new Error('令牌响应中缺少 access_token');
  return data.access_token;
}
