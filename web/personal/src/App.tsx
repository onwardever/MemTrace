import { useCallback, useEffect, useState } from 'react';
import {
  apiErrorText,
  AuthRequiredError,
  fetchSession,
  setAuthRequiredHandler,
  fetchStatus,
  invitePairingLink,
  pairWithTicket,
  runProbe,
} from './api';
import { extractTicketFromHash, extractTicketFromUserInput, stripTicketFromBrowserLocation } from './pairing';
import type { ProbeData, StatusInfo } from './types';
import { ProbePanelView } from './components/ProbePanel';
import { DetailDrawer, type DetailTarget } from './components/DetailDrawer';
import { TimelinePage } from './pages/TimelinePage';
import { SearchPage } from './pages/SearchPage';
import { SuggestionsPage } from './pages/SuggestionsPage';
import { SettingsPage } from './pages/SettingsPage';
import { MountAiPage } from './pages/MountAiPage';
import { BackupMigratePage } from './pages/BackupMigratePage';

export function PairingGate({ initialError, onSubmitTicket }: { initialError?: string; onSubmitTicket: (ticket: string) => Promise<void> }) {
  const [input, setInput] = useState('');
  const [err, setErr] = useState(initialError || '');
  const [busy, setBusy] = useState(false);

  async function submit() {
    const t = extractTicketFromUserInput(input);
    if (!t) {
      setErr('请粘贴完整的配对链接（包含 #t=...）或终端输出的配对码');
      return;
    }
    setBusy(true);
    setErr('');
    try {
      await onSubmitTicket(t);
    } catch (e) {
      setErr(apiErrorText(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="flex min-h-screen items-center justify-center bg-slate-50 px-4 dark:bg-slate-950" data-testid="pairing-gate">
      <div className="card w-full max-w-lg p-6">
        <h1 className="text-lg font-semibold text-slate-900 dark:text-slate-100">连接你的个人记忆库</h1>
        <p className="mt-2 text-sm leading-relaxed text-slate-600 dark:text-slate-300">
          为保护本机隐私，网页界面需要一次性本机配对。请从运行 <code className="rounded bg-slate-100 px-1 dark:bg-slate-800">memtrace-personal serve</code> 的终端窗口复制形如 <code className="rounded bg-slate-100 px-1 dark:bg-slate-800">http://127.0.0.1:端口/#t=...</code> 的完整链接。
        </p>
        <p className="mt-2 text-xs text-slate-500 dark:text-slate-400">直接把完整链接粘贴到下面框里也可以（我们会自动提取配对码并立即清除地址栏痕迹）。配对码 10 分钟内一次性有效。</p>
        <textarea className="input mt-4 font-mono text-xs" rows={3} placeholder="粘贴配对链接或配对码…" value={input} onChange={(e) => setInput(e.target.value)} />
        {err ? <div className="mt-3 rounded-lg bg-rose-50 p-2.5 text-xs text-rose-700 dark:bg-rose-950 dark:text-rose-200">{err}</div> : null}
        <button type="button" className="btn-primary mt-4 w-full" disabled={busy || !input.trim()} onClick={submit}>{busy ? '配对中…' : '完成配对并进入'}</button>
      </div>
    </div>
  );
}

type TabKey = 'timeline' | 'search' | 'suggestions' | 'ai' | 'backup' | 'settings';

export function App({ initialTicket }: { initialTicket: string | null }) {
  const [phase, setPhase] = useState<'checking' | 'ready' | 'unpaired'>('checking');
  const [gateErr, setGateErr] = useState('');
  const [tab, setTab] = useState<TabKey>('timeline');
  const [status, setStatus] = useState<StatusInfo | null>(null);
  const [dark, setDark] = useState(false);
  const [detailTarget, setDetailTarget] = useState<DetailTarget>(null);
  const [probeOpen, setProbeOpen] = useState(false);
  const [probeQuery, setProbeQuery] = useState('');
  const [probeData, setProbeData] = useState<ProbeData | null>(null);
  const [probeBusy, setProbeBusy] = useState(false);
  const [inviteMsg, setInviteMsg] = useState('');
  const [spaceFilter, setSpaceFilter] = useState('');

  const refreshStatus = useCallback(async () => {
    try {
      setStatus(await fetchStatus());
    } catch (e) {
      if (e instanceof AuthRequiredError) setPhase('unpaired');
    }
  }, []);

  useEffect(() => {
    let alive = true;
    async function boot() {
      try {
        if (initialTicket) {
          await pairWithTicket(initialTicket);
        }
        const s = await fetchSession();
        if (!alive) return;
        if (s.authenticated) {
          setPhase('ready');
          void refreshStatus();
        } else {
          setPhase('unpaired');
          if (initialTicket) setGateErr('链接中的配对码已失效或已被使用，请使用下方输入框粘贴最新配对链接');
        }
      } catch (e) {
        if (!alive) return;
        setPhase('unpaired');
        if (initialTicket) setGateErr(apiErrorText(e));
      }
    }
    void boot();
    return () => { alive = false; };
  }, [initialTicket, refreshStatus]);

  useEffect(() => {
    setAuthRequiredHandler(() => setPhase('unpaired'));
    return () => setAuthRequiredHandler(null);
  }, []);

  useEffect(() => {
    const onHashChange = () => {
      const t = extractTicketFromHash(window.location.hash);
      if (!t) return;
      stripTicketFromBrowserLocation();
      void (async () => {
        try {
          await pairWithTicket(t);
          setPhase('ready');
          setGateErr('');
          void refreshStatus();
        } catch (e) {
          setPhase('unpaired');
          setGateErr(apiErrorText(e));
        }
      })();
    };
    window.addEventListener('hashchange', onHashChange);
    return () => window.removeEventListener('hashchange', onHashChange);
  }, [refreshStatus]);

  useEffect(() => {
    document.documentElement.classList.toggle('dark', dark);
  }, [dark]);

  useEffect(() => {
    if (phase !== 'ready') return;
    const id = window.setInterval(() => { void refreshStatus(); }, 15000);
    return () => window.clearInterval(id);
  }, [phase, refreshStatus]);

  const onDataChanged = useCallback(() => {
    void refreshStatus();
  }, [refreshStatus]);

  if (phase === 'checking') {
    return <div className="flex min-h-screen items-center justify-center text-sm text-slate-500">正在连接本地记忆库…</div>;
  }

  if (phase === 'unpaired') {
    return (
      <PairingGate
        initialError={gateErr}
        onSubmitTicket={async (ticket) => {
          await pairWithTicket(ticket);
          setPhase('ready');
          void refreshStatus();
        }}
      />
    );
  }

  const tabs: { key: TabKey; label: string; badge?: number }[] = [
    { key: 'timeline', label: '时间线' },
    { key: 'search', label: '搜索' },
    { key: 'suggestions', label: '整理建议', badge: status?.suggestions_badge },
    { key: 'ai', label: '挂给本机 AI' },
    { key: 'backup', label: '备份与迁移' },
    { key: 'settings', label: '设置' },
  ];

  return (
    <div className="min-h-screen">
      <header className="sticky top-0 z-30 border-b border-slate-200 bg-white/95 backdrop-blur dark:border-slate-800 dark:bg-slate-900/95">
        <div className="mx-auto flex max-w-5xl flex-wrap items-center gap-3 px-4 py-3">
          <div className="flex items-center gap-2 font-semibold text-slate-900 dark:text-white" title={`SQLite ${status?.sqlite_version ?? ''} · ${status?.episodes ?? 0} 情景 / ${status?.revisions ?? 0} 修订`}>
            <span className="text-indigo-600">◆</span> MemTrace 个人记忆
          </div>
          <span className={`chip ${status?.read_only ? 'bg-amber-100 text-amber-800' : 'bg-emerald-50 text-emerald-700 dark:bg-emerald-950 dark:text-emerald-300'}`} title={`本地库正常 · SQLite ${status?.sqlite_version ?? ''}`}>
            ● {status?.read_only ? '只读模式' : '本地库正常'}
          </span>
          <nav className="flex flex-wrap items-center gap-1 text-sm">
            {tabs.map((t) => (
              <button
                key={t.key}
                type="button"
                onClick={() => setTab(t.key)}
                className={`rounded-lg px-3 py-1.5 text-xs font-medium transition ${tab === t.key ? 'bg-indigo-600 text-white' : 'text-slate-600 hover:bg-slate-100 dark:text-slate-300 dark:hover:bg-slate-800'}`}
              >
                {t.label}
                {t.badge && t.badge > 0 ? <span className="ml-1.5 inline-block rounded-full bg-rose-500 px-1.5 text-[10px] text-white">{t.badge}</span> : null}
              </button>
            ))}
          </nav>
          <div className="ml-auto flex items-center gap-2">
            <button type="button" className="btn-secondary text-xs" onClick={() => setProbeOpen(true)}>记忆探针</button>
            <button type="button" className="btn-secondary text-xs" onClick={() => setDark((d) => !d)}>{dark ? '浅色' : '深色'}</button>
          </div>
        </div>
      </header>

      <main className="mx-auto max-w-4xl px-4 py-6">
        {tab === 'timeline' ? <div><TimelinePage onOpenDetail={setDetailTarget} onChanged={onDataChanged} readOnly={Boolean(status?.read_only)} spaceFilter={spaceFilter} onSpaceFilterChange={setSpaceFilter} /></div> : null}
        {tab === 'search' ? <SearchPage onOpenDetail={setDetailTarget} spaceId={spaceFilter || undefined} onClearSpace={() => setSpaceFilter('')} /> : null}
        {tab === 'suggestions' ? <SuggestionsPage onChanged={onDataChanged} /> : null}
        {tab === 'settings' ? <SettingsPage /> : null}
        {tab === 'ai' ? <MountAiPage readOnly={Boolean(status?.read_only)} /> : null}
        {tab === 'backup' ? <BackupMigratePage status={status} onOpenSpace={(sid) => { setSpaceFilter(sid); setTab('timeline'); }} /> : null}

        <div className="mt-8 flex items-center justify-between text-xs text-slate-400">
          <span>本机单用户 · 免云端 · 数据保存在你的电脑上</span>
          <button type="button" className="hover:underline" onClick={async () => {
            try {
              const r = await invitePairingLink();
              setInviteMsg(`新配对链接（10 分钟有效）：${r.url}（可在其他浏览器窗口粘贴打开）`);
            } catch (e) { setInviteMsg(apiErrorText(e)); }
          }}>生成新窗口配对链接</button>
        </div>
        {inviteMsg ? <div className="mt-2 break-all rounded bg-slate-100 p-2 font-mono text-[11px] text-slate-700 dark:bg-slate-800 dark:text-slate-200">{inviteMsg}</div> : null}
      </main>

      <DetailDrawer target={detailTarget} readOnly={status?.read_only} onClose={() => setDetailTarget(null)} onChanged={onDataChanged} />

      {probeOpen ? (
        <div className="fixed inset-0 z-40 flex justify-end bg-slate-900/30" onClick={() => setProbeOpen(false)}>
          <aside className="h-full w-full max-w-2xl overflow-y-auto bg-slate-50 p-5 shadow-drawer dark:bg-slate-950" onClick={(e) => e.stopPropagation()}>
            <div className="mb-4 flex items-center justify-between">
              <h2 className="text-base font-semibold">记忆探针（召回与 ContextPack 调试台）</h2>
              <button type="button" className="btn-secondary text-xs" onClick={() => setProbeOpen(false)}>关闭</button>
            </div>
            <div className="mb-4 flex gap-2">
              <input className="input" placeholder="输入要测试的查询，看看召回通道与预算裁剪过程…" value={probeQuery} onChange={(e) => setProbeQuery(e.target.value)} />
              <button type="button" className="btn-primary shrink-0 text-xs" disabled={probeBusy || !probeQuery.trim()} onClick={async () => {
                setProbeBusy(true);
                try { setProbeData(await runProbe({ query: probeQuery, token_budget: 2000 })); } catch { setProbeData(null); } finally { setProbeBusy(false); }
              }}>{probeBusy ? '运行中…' : '运行探针'}</button>
            </div>
            {probeData ? <ProbePanelView data={probeData} /> : <p className="text-xs text-slate-400">输入查询后点击「运行探针」查看详细召回链路。</p>}
          </aside>
        </div>
      ) : null}
    </div>
  );
}
