import { useCallback, useEffect, useState } from 'react';
import {
  apiErrorText,
  fetchStatus,
  probeLocalModels,
  rebuildEmbeddings,
  runDoctorChecks,
  updateSettings,
} from '../api';
import type { DoctorCheck, StatusInfo } from '../types';

export function DoctorChecksView({ checks }: { checks: DoctorCheck[] }) {
  return (
    <div className="divide-y divide-slate-100 dark:divide-slate-800" data-testid="doctor-checks">
      {checks.map((c, i) => (
        <div key={i} className="flex items-start justify-between gap-3 py-2.5 text-xs">
          <div>
            <div className="font-medium text-slate-700 dark:text-slate-200">{c.name}</div>
            <div className="mt-0.5 text-slate-500 dark:text-slate-400">{c.detail}</div>
          </div>
          <span className={`chip ${c.status === 'ok' ? 'bg-emerald-100 text-emerald-700 dark:bg-emerald-900/40 dark:text-emerald-300' : c.status === 'warn' ? 'bg-amber-100 text-amber-800 dark:bg-amber-900/40 dark:text-amber-200' : 'bg-rose-100 text-rose-700'}`}>
            {c.status === 'ok' ? '正常' : c.status === 'warn' ? '提示' : '异常'}
          </span>
        </div>
      ))}
    </div>
  );
}

export function SettingsView({
  status,
  redactOn,
  onToggleRedact,
  onProbeModels,
  probeResult,
  onRebuild,
  onUseOffline,
  onRunDoctor,
  doctorChecks,
  busy,
  message,
}: {
  status: StatusInfo | null;
  redactOn: boolean;
  onToggleRedact: (v: boolean) => void;
  onProbeModels: () => void;
  probeResult: { providers: { name: string; base_url: string; reachable: boolean; models: string[] }[] } | null;
  onRebuild: (baseUrl: string, model: string, dim: number) => void;
  onUseOffline: () => void;
  onRunDoctor: () => void;
  doctorChecks: DoctorCheck[] | null;
  busy: boolean;
  message?: string;
}) {
  const [baseUrl, setBaseUrl] = useState('http://127.0.0.1:11434/v1');
  const [model, setModel] = useState('bge-m3');
  const [dim, setDim] = useState('1024');
  const prof = status?.embedding_profile;

  return (
    <div className="space-y-4" data-testid="settings-view">
      <section className="card p-5">
        <h3 className="text-sm font-semibold">嵌入与向量检索模型</h3>
        <p className="mt-1 text-xs text-slate-500 dark:text-slate-400">
          默认使用零配置离线哈希向量（开箱即用、维度 1024）。连接本机 Ollama / LM Studio 的嵌入模型可获得更强语义召回；换模型后系统会在后台自动重嵌，重嵌期间不会混用旧向量。
        </p>
        {prof ? (
          <div className="mt-3 grid grid-cols-2 gap-2 rounded-lg bg-slate-50 p-3 text-xs dark:bg-slate-950 md:grid-cols-4">
            <div><span className="text-slate-400">当前模型：</span>{prof.model_name || '—'}</div>
            <div><span className="text-slate-400">维度：</span>{prof.dim ?? '—'}</div>
            <div><span className="text-slate-400">向量条目：</span>{status?.vector_count ?? 0}</div>
            <div><span className="text-slate-400">队列任务：</span>{status?.active_jobs ?? 0}（缺向量约 {status?.missing_vectors_estimate ?? 0}）</div>
          </div>
        ) : null}
        <div className="mt-3">
          <button type="button" className="btn-secondary text-xs" disabled={busy} onClick={onProbeModels}>探测本机模型服务（Ollama / LM Studio）</button>
        </div>
        {probeResult ? (
          <div className="mt-3 space-y-1.5 text-xs">
            {probeResult.providers.map((p) => (
              <div key={p.name} className="flex items-center justify-between rounded border border-slate-100 px-3 py-2 dark:border-slate-800">
                <span>{p.name}（<span className="font-mono">{p.base_url}</span>）</span>
                <span className={p.reachable ? 'text-emerald-600' : 'text-slate-400'}>{p.reachable ? `可达 · ${p.models.length} 个模型` : '未检测到服务'}</span>
              </div>
            ))}
          </div>
        ) : null}
        <div className="mt-4 grid grid-cols-1 gap-3 md:grid-cols-3">
          <div>
            <label className="field-label text-xs text-slate-500">服务地址</label>
            <input className="input" value={baseUrl} onChange={(e) => setBaseUrl(e.target.value)} />
          </div>
          <div>
            <label className="field-label text-xs text-slate-500">模型名</label>
            <input className="input" value={model} onChange={(e) => setModel(e.target.value)} list="local-model-options" />
            <datalist id="local-model-options">
              {(probeResult?.providers ?? []).flatMap((p) => p.models).map((m) => <option key={m} value={m} />)}
            </datalist>
          </div>
          <div>
            <label className="field-label text-xs text-slate-500">向量维度</label>
            <input className="input" type="number" value={dim} onChange={(e) => setDim(e.target.value)} />
          </div>
        </div>
        <div className="mt-3 flex flex-wrap gap-2">
          <button type="button" className="btn-primary text-xs" disabled={busy || !model.trim()} onClick={() => onRebuild(baseUrl, model.trim(), Number(dim) || 1024)}>验证并切换、后台重嵌</button>
          <button type="button" className="btn-secondary text-xs" disabled={busy} onClick={onUseOffline}>切回离线哈希模型并重建</button>
        </div>
        {message ? <div className="mt-3 rounded bg-indigo-50 p-2.5 text-xs text-indigo-700 dark:bg-indigo-950 dark:text-indigo-300">{message}</div> : null}
      </section>

      <section className="card p-5">
        <h3 className="text-sm font-semibold">隐私与安全</h3>
        <label className="mt-3 flex items-start gap-2 text-sm cursor-pointer">
          <input type="checkbox" className="mt-1" checked={redactOn} onChange={(e) => onToggleRedact(e.target.checked)} />
          <span>
            写入前自动脱敏疑似密钥（API Key、Token、私钥、带密码 URL）
            <span className="mt-0.5 block text-xs text-slate-400">将敏感片段替换为 [REDACTED:SECRET] 后再写入数据库，防止意外粘贴泄露。</span>
          </span>
        </label>
      </section>

      <section className="card p-5">
        <div className="flex items-center justify-between">
          <h3 className="text-sm font-semibold">本地自检（doctor）</h3>
          <button type="button" className="btn-secondary text-xs" disabled={busy} onClick={onRunDoctor}>立即运行自检</button>
        </div>
        {doctorChecks ? <div className="mt-3"><DoctorChecksView checks={doctorChecks} /></div> : <p className="mt-2 text-xs text-slate-400">点击按钮检查数据库完整性、触发器保护、索引与向量一致性。</p>}
      </section>
    </div>
  );
}

export function SettingsPage() {
  const [status, setStatus] = useState<StatusInfo | null>(null);
  const [redactOn, setRedactOn] = useState(true);
  const [probeResult, setProbeResult] = useState<{ providers: { name: string; base_url: string; reachable: boolean; models: string[] }[] } | null>(null);
  const [doctorChecks, setDoctorChecks] = useState<DoctorCheck[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState('');

  const load = useCallback(async () => {
    try {
      const st = await fetchStatus();
      setStatus(st);
      setRedactOn(st.redact_secrets);
    } catch (e) {
      setMessage(apiErrorText(e));
    }
  }, []);

  useEffect(() => { void load(); }, [load]);

  return (
    <SettingsView
      status={status}
      redactOn={redactOn}
      busy={busy}
      message={message}
      onToggleRedact={async (v) => {
        setBusy(true);
        try {
          await updateSettings({ redact_secrets: v });
          setRedactOn(v);
        } catch (e) { setMessage(apiErrorText(e)); } finally { setBusy(false); }
      }}
      onProbeModels={async () => {
        setBusy(true);
        try { setProbeResult(await probeLocalModels()); } catch (e) { setMessage(apiErrorText(e)); } finally { setBusy(false); }
      }}
      onRebuild={async (baseUrl, model, dim) => {
        setBusy(true);
        try {
          const r = await rebuildEmbeddings({ base_url: baseUrl, model, dim });
          setMessage(r.message || '已提交重嵌任务');
          await load();
        } catch (e) { setMessage(apiErrorText(e)); } finally { setBusy(false); }
      }}
      onUseOffline={async () => {
        setBusy(true);
        try {
          await rebuildEmbeddings({ use_offline_hash: true });
          setMessage('已切回离线哈希模型并启动后台重嵌');
          await load();
        } catch (e) { setMessage(apiErrorText(e)); } finally { setBusy(false); }
      }}
      onRunDoctor={async () => {
        setBusy(true);
        try { setDoctorChecks((await runDoctorChecks()).checks); } catch (e) { setMessage(apiErrorText(e)); } finally { setBusy(false); }
      }}
      probeResult={probeResult}
      doctorChecks={doctorChecks}
    />
  );
}
