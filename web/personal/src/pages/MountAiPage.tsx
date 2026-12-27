import { useCallback, useEffect, useRef, useState } from 'react';
import {
  apiErrorText, applyMcpConfig, fetchMcpConfig, fetchMcpConfigAll, runStdioSelfCheck,
} from '../api';
import type { McpApplyResult, McpConfigStatus, McpHostPreview, SelfCheckResult } from '../types';
import { copyTextSafe } from '../transferUtils';
import { JsonCode } from '../components/JsonCode';

export function McpConfigStatusView({ status }: { status: McpConfigStatus }) {
  if (status.parse_error) {
    return (
      <div className="rounded-lg bg-amber-50 px-3 py-2 text-xs text-amber-800 dark:bg-amber-950 dark:text-amber-200" data-testid="mcp-status">
        配置文件已存在，但 JSON 解析失败：{status.parse_error}。自动代写已锁定保护，请先手动修复 JSON 或备份后重建。
      </div>
    );
  }
  if (status.already_configured) {
    return (
      <div className="rounded-lg bg-emerald-50 px-3 py-2 text-xs text-emerald-700 dark:bg-emerald-950 dark:text-emerald-300" data-testid="mcp-status">
        ✓ 已检测到 memtrace 配置（匹配键：{status.memtrace_keys.join(', ') || 'memtrace'}）
        {status.other_server_count > 0 ? ` · 另保留 ${status.other_server_count} 个其他 MCP 服务器` : ''}
      </div>
    );
  }
  return (
    <div className="rounded-lg bg-slate-100 px-3 py-2 text-xs text-slate-600 dark:bg-slate-800 dark:text-slate-300" data-testid="mcp-status">
      {status.file_exists ? `配置文件存在，含 ${status.other_server_count} 个其他 MCP 服务器；尚未写入 memtrace 条目（自动写入会完整保留它们）。` : '目标配置文件尚未创建（首次自动写入时会新建该 JSON 文件）。'}
    </div>
  );
}

export function SelfCheckResultView({ result }: { result: SelfCheckResult }) {
  return (
    <div
      className={`rounded-lg p-3 text-xs ${result.ok ? 'bg-emerald-50 text-emerald-800 dark:bg-emerald-950 dark:text-emerald-200' : 'bg-rose-50 text-rose-700 dark:bg-rose-950 dark:text-rose-200'}`}
      data-testid="stdio-selfcheck-result"
    >
      <div className="font-medium">{result.message}</div>
      {result.command ? (
        <div className="mt-1.5 break-all font-mono text-[11px] opacity-80">执行：{result.command} {(result.args ?? []).join(' ')}</div>
      ) : null}
      {result.detail && !result.ok ? <div className="mt-1">原因：{result.detail}</div> : null}
      {result.stderr_tail ? (
        <pre className="mt-2 max-h-32 overflow-auto whitespace-pre-wrap break-all rounded bg-black/5 p-2 font-mono text-[11px] dark:bg-black/20">子进程 stderr 末尾（已脱敏）：{result.stderr_tail}</pre>
      ) : null}
    </div>
  );
}

export interface HostCardViewProps {
  preview: McpHostPreview;
  showPreview: boolean;
  showToken: boolean;
  customPath: string;
  confirmWrite: boolean;
  copied: string | null;
  busyKey: string | null;
  applyResult: McpApplyResult | null;
  applyErr: string;
  selfCheck: SelfCheckResult | null;
  onTogglePreview: () => void;
  onToggleToken: () => void;
  onCustomPathChange: (v: string) => void;
  onRefreshStatus: () => void;
  onCopy: (kind: 'config' | 'cli' | 'token') => void;
  onOpenConfirmWrite: () => void;
  onCancelWrite: () => void;
  onConfirmWrite: () => void;
  onSelfCheck: () => void;
}

export function HostCardView(p: HostCardViewProps) {
  const c = p.preview;
  const effPath = p.customPath.trim() || c.target_file_path;
  const isHttp = c.mode === 'http';
  const statusBusy = p.busyKey === `status:${c.host}`;
  const applyBusy = p.busyKey === `apply:${c.host}`;
  const scBusy = p.busyKey === 'selfcheck';
  return (
    <article className="card p-4 space-y-3" data-testid={`host-card-${c.host}`}>
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-sm font-semibold text-slate-900 dark:text-slate-100">{c.host_display_name}</h3>
        <span
          className={`chip font-mono ${c.merge_key === 'servers' ? 'bg-purple-100 text-purple-800 dark:bg-purple-950 dark:text-purple-200' : 'bg-sky-50 text-sky-700 dark:bg-sky-950 dark:text-sky-200'}`}
          title={c.uses_servers_key_not_mcpservers ? '该宿主配置键名是 servers（不是 mcpServers）' : '该宿主使用 mcpServers 键'}
        >
          {c.merge_key}
        </span>
        <span className="chip bg-slate-100 text-slate-600 dark:bg-slate-800 dark:text-slate-300">{isHttp ? 'HTTP' : 'stdio'}</span>
      </div>
      <p className="text-xs leading-relaxed text-slate-600 dark:text-slate-300">{c.scenario}</p>

      <div className="flex flex-wrap gap-2">
        <button type="button" className="btn-primary text-xs" onClick={() => p.onCopy('config')}>
          {p.copied === 'config' ? '已复制 ✓' : '复制配置'}
        </button>
        {c.supports_cli_add && c.cli_command ? (
          <button type="button" className="btn-secondary text-xs" onClick={() => p.onCopy('cli')}>
            {p.copied === 'cli' ? '已复制 ✓' : '复制终端一键添加命令'}
          </button>
        ) : null}
        <button type="button" className="btn-secondary text-xs" onClick={() => p.onRefreshStatus()} disabled={statusBusy}>
          {statusBusy ? '读取中…' : '读取本机是否已配置'}
        </button>
        <button type="button" className="btn-secondary text-xs" onClick={p.onTogglePreview} aria-expanded={p.showPreview}>
          {p.showPreview ? '收起配置预览 ▴' : '查看配置预览 ▾'}
        </button>
        <button type="button" className="btn-secondary text-xs" onClick={p.onSelfCheck} disabled={scBusy}>
          {scBusy ? '自检中（真实拉起子进程）…' : 'stdio 真实自检'}
        </button>
      </div>

      {isHttp ? (
        <div className="rounded-lg border border-slate-200 bg-slate-50 p-3 text-xs dark:border-slate-700 dark:bg-slate-800/50">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-slate-500 dark:text-slate-400">HTTP MCP URL：</span>
            <code className="font-mono text-slate-800 dark:text-slate-100">{c.mcp_http_url}</code>
            <button type="button" className="btn-secondary text-[11px]" onClick={p.onToggleToken}>{p.showToken ? '隐藏 Token' : '显示 Token'}</button>
            <button type="button" className="btn-secondary text-[11px]" onClick={() => p.onCopy('token')}>{p.copied === 'token' ? '已复制 ✓' : '复制 Token'}</button>
          </div>
          <p className="mt-1.5 text-[11px] text-slate-500 dark:text-slate-400">{c.http_auth_hint}</p>
          {p.showToken ? <div className="mt-1 break-all font-mono text-[11px]">Bearer Token：{c.bearer_token}</div> : null}
        </div>
      ) : null}

      {c.supports_cli_add && c.cli_command ? (
        <div className="rounded-lg bg-slate-50 px-3 py-2 text-[11px] text-slate-600 dark:bg-slate-950 dark:text-slate-300">
          <span className="font-medium">终端添加命令预览：</span>
          <code className="ml-1 break-all font-mono">{c.cli_command}</code>
        </div>
      ) : null}

      <McpConfigStatusView status={c.status} />

      {p.showPreview ? (
        <div className="space-y-2">
          <JsonCode text={c.config_text} />
          <div className="text-xs text-slate-600 dark:text-slate-300"><strong>粘贴位置指引：</strong>{c.placement_hint}</div>
          <div className="text-[11px] text-slate-400 break-all">默认目标文件：{c.target_file_path}</div>
          <div className="text-[11px] text-slate-400">格式来源：{c.format_source_url}</div>
        </div>
      ) : null}

      {p.selfCheck ? <SelfCheckResultView result={p.selfCheck} /> : null}

      <details className="rounded-lg border border-slate-200 p-3 text-xs dark:border-slate-700">
        <summary className="cursor-pointer font-medium text-slate-700 dark:text-slate-200">高级操作（自定义目标文件 / 自动写入配置）</summary>
        <div className="mt-3 space-y-3">
          <div>
            <label className="mb-1 block text-slate-500 dark:text-slate-400">自定义配置文件路径（.json，可选；留空使用默认路径）</label>
            <input
              className="input font-mono text-xs"
              value={p.customPath}
              placeholder={c.target_file_path}
              onChange={(e) => p.onCustomPathChange(e.target.value)}
            />
          </div>
          {!isHttp ? (
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="text-[11px] text-slate-500 dark:text-slate-400">将写入 <code className="font-mono break-all">{effPath}</code>；已存在的其他 MCP 服务器和未知字段都会保留。</div>
              <button
                type="button"
                className="btn-secondary text-xs"
                disabled={applyBusy || Boolean(c.status.parse_error)}
                onClick={p.onOpenConfirmWrite}
              >
                {applyBusy ? '写入中…' : '为我自动写入配置'}
              </button>
            </div>
          ) : (
            <p className="text-[11px] text-slate-500">HTTP 模式配置请复制上方片段手动粘贴到对应文件；自动代写仅支持免 Token 的 stdio 模式。</p>
          )}

          {p.confirmWrite ? (
            <div className="rounded-lg border border-amber-300 bg-amber-50 p-3 space-y-2 dark:border-amber-700 dark:bg-amber-950/50" data-testid="confirm-write-box">
              <div className="font-medium text-amber-900 dark:text-amber-100">确认修改本机配置文件？</div>
              <div className="text-amber-800 dark:text-amber-200 break-all">目标文件：<code className="font-mono">{effPath}</code></div>
              <ul className="list-disc pl-4 text-[11px] text-amber-800 dark:text-amber-200 space-y-0.5">
                <li>若原文件存在，先原样备份为 <code className="font-mono">&lt;文件名&gt;.bak-时间戳</code>。</li>
                <li>只合并 <code className="font-mono">{c.merge_key}.memtrace</code> 一项，绝不清空其他 MCP 服务器配置。</li>
                <li>若原文件不是合法 JSON，会在写盘前直接中止且不产生任何改动。</li>
              </ul>
              <div className="flex gap-2 pt-1">
                <button type="button" className="btn-primary text-xs" disabled={applyBusy} onClick={p.onConfirmWrite}>{applyBusy ? '正在备份并写入…' : '确认写入并自动备份'}</button>
                <button type="button" className="btn-secondary text-xs" onClick={p.onCancelWrite}>取消</button>
              </div>
            </div>
          ) : null}

          {p.applyErr ? <div className="rounded-lg bg-rose-50 p-2.5 text-rose-700 dark:bg-rose-950 dark:text-rose-200" data-testid="apply-error">{p.applyErr}</div> : null}
          {p.applyResult ? (
            <div className="rounded-lg bg-emerald-50 p-2.5 text-emerald-800 dark:bg-emerald-950 dark:text-emerald-200" data-testid="apply-result">
              <div>{p.applyResult.message}</div>
              {p.applyResult.backup_path ? <div className="mt-1 break-all font-mono text-[11px]">备份文件：{p.applyResult.backup_path}</div> : null}
            </div>
          ) : null}
        </div>
      </details>
    </article>
  );
}

interface CardUiState {
  showPreview: boolean;
  customPath: string;
  confirmWrite: boolean;
  copied: string | null;
}

const DEFAULT_CARD_UI: CardUiState = { showPreview: false, customPath: '', confirmWrite: false, copied: null };

export function MountAiPage({ readOnly = false }: { readOnly?: boolean }) {
  const [mode, setMode] = useState<'stdio' | 'http'>('stdio');
  const [readOnlyCfg, setReadOnlyCfg] = useState(readOnly);
  const [cards, setCards] = useState<McpHostPreview[]>([]);
  const [httpUrl, setHttpUrl] = useState('');
  const [loading, setLoading] = useState(false);
  const [pageErr, setPageErr] = useState('');
  const [showToken, setShowToken] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);

  const [uiByHost, setUiByHost] = useState<Record<string, CardUiState>>({});
  const [applyMap, setApplyMap] = useState<Record<string, McpApplyResult | null>>({});
  const [applyErrMap, setApplyErrMap] = useState<Record<string, string>>({});
  const [selfCheckMap, setSelfCheckMap] = useState<Record<string, SelfCheckResult | null>>({});

  const timersRef = useRef<number[]>([]);
  useEffect(() => () => { timersRef.current.forEach((t) => window.clearTimeout(t)); }, []);
  useEffect(() => { setReadOnlyCfg(readOnly); }, [readOnly]);

  const patchUi = useCallback((host: string, patch: Partial<CardUiState>) => {
    setUiByHost((prev) => ({ ...prev, [host]: { ...(prev[host] ?? DEFAULT_CARD_UI), ...patch } }));
  }, []);

  const loadAll = useCallback(async () => {
    setLoading(true);
    setPageErr('');
    try {
      const r = await fetchMcpConfigAll({ mode, read_only: readOnlyCfg });
      setCards(r.hosts);
      setHttpUrl(r.mcp_http_url);
    } catch (e) {
      setPageErr(apiErrorText(e));
    } finally {
      setLoading(false);
    }
  }, [mode, readOnlyCfg]);

  useEffect(() => { void loadAll(); }, [loadAll]);

  async function refreshOne(host: string) {
    const ui = uiByHost[host] ?? DEFAULT_CARD_UI;
    setBusyKey(`status:${host}`);
    setPageErr('');
    try {
      const fresh = await fetchMcpConfig(host, {
        mode, read_only: readOnlyCfg,
        config_path: ui.customPath.trim() || undefined,
      });
      setCards((prev) => prev.map((c) => (c.host === host ? fresh : c)));
    } catch (e) {
      setPageErr(apiErrorText(e));
    } finally {
      setBusyKey(null);
    }
  }

  async function handleCopy(host: string, kind: 'config' | 'cli' | 'token') {
    const c = cards.find((x) => x.host === host);
    if (!c) return;
    const text = kind === 'config' ? c.config_text : kind === 'cli' ? (c.cli_command ?? '') : c.bearer_token;
    const ok = await copyTextSafe(text);
    if (ok) {
      patchUi(host, { copied: kind });
      const t = window.setTimeout(() => patchUi(host, { copied: null }), 2000);
      timersRef.current.push(t);
    } else {
      setPageErr('浏览器拒绝自动复制到剪贴板，请展开「查看配置预览」手动全选复制。');
    }
  }

  async function handleConfirmWrite(host: string) {
    const ui = uiByHost[host] ?? DEFAULT_CARD_UI;
    setBusyKey(`apply:${host}`);
    setApplyErrMap((m) => ({ ...m, [host]: '' }));
    try {
      const r = await applyMcpConfig({
        host, mode: 'stdio', read_only: readOnlyCfg,
        config_path: ui.customPath.trim() || undefined,
      });
      setApplyMap((m) => ({ ...m, [host]: r }));
      patchUi(host, { confirmWrite: false });
      await refreshOne(host);
    } catch (e) {
      setApplyErrMap((m) => ({ ...m, [host]: apiErrorText(e) }));
    } finally {
      setBusyKey(null);
    }
  }

  async function handleSelfCheck() {
    setBusyKey('selfcheck');
    try {
      const r = await runStdioSelfCheck(readOnlyCfg);
      setSelfCheckMap(Object.fromEntries(cards.map((c) => [c.host, r])));
    } catch (e) {
      setPageErr(apiErrorText(e));
    } finally {
      setBusyKey(null);
    }
  }

  const selfCheckResultShared = Object.values(selfCheckMap).find((x) => x) ?? null;

  return (
    <div className="space-y-5" data-testid="mount-ai-page">
      <section className="card p-5 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="text-base font-semibold">挂给本机 AI（MCP 一键接入）</h2>
          <div className="flex rounded-lg border border-slate-200 p-0.5 text-xs dark:border-slate-700">
            <button
              type="button"
              className={`rounded-md px-3 py-1.5 font-medium ${mode === 'stdio' ? 'bg-indigo-600 text-white' : 'text-slate-600 dark:text-slate-300'}`}
              onClick={() => setMode('stdio')}
            >
              stdio（推荐 · 免 Token）
            </button>
            <button
              type="button"
              className={`rounded-md px-3 py-1.5 font-medium ${mode === 'http' ? 'bg-indigo-600 text-white' : 'text-slate-600 dark:text-slate-300'}`}
              onClick={() => setMode('http')}
            >
              本机 HTTP（高级 · 带 Token）
            </button>
          </div>
        </div>
        <p className="text-sm leading-relaxed text-slate-600 dark:text-slate-300">
          本机 AI 宿主通过 stdio 直接拉起个人版子进程，<strong>天然属于当前系统用户，无需配置或粘贴 Token</strong>，也不用开放网络端口。
          {httpUrl && mode === 'http' ? <span className="block mt-1 text-xs text-slate-500">当前常驻 HTTP 地址（需 <code className="font-mono">serve</code> 在运行）：{httpUrl}</span> : null}
        </p>
        <div className="flex flex-wrap items-center justify-between gap-3">
          <label className="inline-flex items-center gap-1.5 text-xs text-slate-600 dark:text-slate-300 cursor-pointer">
            <input type="checkbox" checked={readOnlyCfg} onChange={(e) => setReadOnlyCfg(e.target.checked)} />
            以只读模式挂载给 AI（只允许召回查询，拒绝一切写入）
          </label>
          <div className="flex gap-2">
            <button type="button" className="btn-secondary text-xs" disabled={busyKey === 'selfcheck'} onClick={() => void handleSelfCheck()}>
              {busyKey === 'selfcheck' ? '自检运行中…' : '一键测试本机 stdio 挂载（真实子进程自检）'}
            </button>
            <button type="button" className="btn-secondary text-xs" disabled={loading} onClick={() => void loadAll()}>{loading ? '刷新中…' : '刷新'}</button>
          </div>
        </div>
        {selfCheckResultShared ? <SelfCheckResultView result={selfCheckResultShared} /> : null}
      </section>

      {pageErr ? <div className="rounded-lg bg-rose-50 p-3 text-sm text-rose-700 dark:bg-rose-950 dark:text-rose-200">{pageErr}</div> : null}

      <div className="grid gap-4 lg:grid-cols-2">
        {cards.map((c) => {
          const ui = uiByHost[c.host] ?? DEFAULT_CARD_UI;
          return (
            <HostCardView
              key={c.host}
              preview={c}
              showPreview={ui.showPreview}
              showToken={showToken}
              customPath={ui.customPath}
              confirmWrite={ui.confirmWrite}
              copied={ui.copied}
              busyKey={busyKey}
              applyResult={applyMap[c.host] ?? null}
              applyErr={applyErrMap[c.host] ?? ''}
              selfCheck={null}
              onTogglePreview={() => patchUi(c.host, { showPreview: !ui.showPreview })}
              onToggleToken={() => setShowToken((v) => !v)}
              onCustomPathChange={(v) => patchUi(c.host, { customPath: v })}
              onRefreshStatus={() => { void refreshOne(c.host); }}
              onCopy={(kind) => { void handleCopy(c.host, kind); }}
              onOpenConfirmWrite={() => patchUi(c.host, { confirmWrite: true })}
              onCancelWrite={() => patchUi(c.host, { confirmWrite: false })}
              onConfirmWrite={() => { void handleConfirmWrite(c.host); }}
              onSelfCheck={() => { void handleSelfCheck(); }}
            />
          );
        })}
      </div>
    </div>
  );
}
