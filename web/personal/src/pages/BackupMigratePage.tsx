import { useEffect, useState } from 'react';
import {
  apiErrorDetails, apiErrorText, createBackup, downloadAuthedFile, executeImportMtrace,
  exportMarkdownReadable, exportMtracePackage, fetchBackups, fetchReembedProgress, fetchSettings,
  fetchSigningKey, fetchSpaces, planImportMtraceBytes, planImportMtraceJson, restoreCheckBackup,
  updateSettings,
} from '../api';
import type {
  BackupItem, ExportMtraceResponse, ImportPlanResponse, ImportReceiptResponse,
  MarkdownExportResponse, ReembedProgressResponse, RestoreCheckReport, SigningKeyInfo, SpaceInfo, StatusInfo,
} from '../types';
import { buildImportOptionsForApi, formatBytes, summarizePlanCounts } from '../transferUtils';

const KIND_LABEL: Record<string, string> = {
  snapshot: '一致性快照',
  pre_migrate: '升级前快照',
  pre_restore: '恢复前备份',
  other: '数据库文件',
};

export function BackupListView({
  backups, onDownload, onCheck, checks, checkingName,
}: {
  backups: BackupItem[];
  onDownload?: (name: string) => void;
  onCheck?: (name: string) => void;
  checks?: Record<string, RestoreCheckReport | string>;
  checkingName?: string | null;
}) {
  if (backups.length === 0) {
    return <p className="text-xs text-slate-400" data-testid="backup-empty">还没有本机快照。点击上方「立即创建一致性快照」生成第一份安全备份。</p>;
  }
  return (
    <div className="divide-y divide-slate-100 dark:divide-slate-800" data-testid="backup-list">
      {backups.map((b) => {
        const chk = checks?.[b.file_name];
        return (
          <div key={b.file_name} className="py-3 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
              <div className="min-w-0">
                <div className="flex flex-wrap items-center gap-2">
                  <code className="font-mono text-slate-800 dark:text-slate-100 break-all">{b.file_name}</code>
                  <span className={`chip ${b.kind === 'snapshot' ? 'bg-indigo-50 text-indigo-700 dark:bg-indigo-950 dark:text-indigo-300' : 'bg-slate-100 text-slate-600 dark:bg-slate-800 dark:text-slate-300'}`}>{KIND_LABEL[b.kind] || b.kind}</span>
                </div>
                <div className="mt-1 text-[11px] text-slate-400">{formatBytes(b.size_bytes)} · 修改时间 {b.modified_at.slice(0, 19).replace('T', ' ')}</div>
              </div>
              <div className="flex shrink-0 gap-2">
                {onCheck ? (
                  <button type="button" className="btn-secondary text-xs" disabled={checkingName === b.file_name} onClick={() => onCheck(b.file_name)}>
                    {checkingName === b.file_name ? '检查中…' : '完整性检查'}
                  </button>
                ) : null}
                {onDownload ? <button type="button" className="btn-secondary text-xs" onClick={() => onDownload(b.file_name)}>下载</button> : null}
              </div>
            </div>
            {typeof chk === 'string' ? (
              <div className="rounded bg-rose-50 px-2.5 py-1.5 text-[11px] text-rose-700 dark:bg-rose-950 dark:text-rose-200">{chk}</div>
            ) : chk ? (
              <div className={`rounded px-2.5 py-1.5 text-[11px] ${chk.ok ? 'bg-emerald-50 text-emerald-700 dark:bg-emerald-950 dark:text-emerald-200' : 'bg-rose-50 text-rose-700 dark:bg-rose-950 dark:text-rose-200'}`} data-testid="restore-check-result">
                {chk.ok ? '✓ 完整性检查通过（可安全用于恢复演练）' : '✗ 完整性检查未通过，请勿用于恢复'} · integrity_check={chk.integrity_check} · 非擦除情景 {chk.counts?.non_erased_episodes ?? 0} 条 · 外键违规 {chk.foreign_key_violations}
              </div>
            ) : null}
          </div>
        );
      })}
    </div>
  );
}

export function MarkdownExportView({ result, onDownload }: { result: MarkdownExportResponse; onDownload?: () => void }) {
  return (
    <div className="rounded-lg bg-slate-50 p-3 text-xs dark:bg-slate-800/60 space-y-2" data-testid="markdown-export-result">
      <div className="font-medium text-slate-800 dark:text-slate-100">Markdown 可读副本已生成</div>
      <div className="text-slate-600 dark:text-slate-300">有效情景 {result.non_erased_count} 条 · 擦除墓碑 {result.tombstone_count} 个（不含正文） · 共 {result.file_count} 个文件</div>
      <div className="break-all font-mono text-[11px] text-slate-500">导出目录：{result.export_dir}</div>
      <p className="text-[11px] text-slate-500">{result.note}</p>
      {onDownload ? <button type="button" className="btn-secondary text-xs" onClick={onDownload}>下载 Markdown 归档（.tar）</button> : null}
    </div>
  );
}

export function ExportSummaryView({ result, onDownload, onCopyKeyId }: { result: ExportMtraceResponse; onDownload?: () => void; onCopyKeyId?: () => void }) {
  const counts = summarizePlanCounts(result.record_counts);
  return (
    <div className="rounded-lg border border-emerald-200 bg-emerald-50/60 p-3 space-y-3 text-xs dark:border-emerald-800 dark:bg-emerald-950/30" data-testid="export-summary">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="font-semibold text-emerald-800 dark:text-emerald-200">迁移包已生成并通过写盘前自验</span>
        <span className="text-emerald-700 dark:text-emerald-300">{formatBytes(result.size_bytes)}</span>
      </div>
      <div className="font-mono text-[11px] break-all text-slate-700 dark:text-slate-200">{result.file_name}</div>
      <div className="text-[11px] text-slate-600 dark:text-slate-300 break-all">包 SHA-256：<code className="font-mono">{result.package_sha256}</code></div>
      <div className="rounded bg-white/80 p-2 dark:bg-slate-900/70">
        <div className="text-[11px] font-medium text-slate-700 dark:text-slate-200">导出签名指纹（key_id）</div>
        <div className="font-mono text-[11px] break-all mt-0.5">{result.signer_key_id || '未签名导出'}</div>
        {result.signer_key_id && onCopyKeyId ? <button type="button" className="btn-secondary text-[11px] mt-2" onClick={onCopyKeyId}>复制公钥指纹给管理员</button> : null}
      </div>
      <div className="text-[11px] text-slate-700 dark:text-slate-200">向量策略：{result.vector_note || result.vector_export_mode}</div>
      <div className="flex flex-wrap gap-1.5">
        {counts.map((c) => <span key={c.key} className="chip bg-white text-slate-700 border border-slate-200 dark:bg-slate-900 dark:text-slate-200 dark:border-slate-700">{c.label} {c.count}</span>)}
      </div>
      {result.warnings.length > 0 ? (
        <ul className="list-disc pl-4 text-[11px] text-amber-700 dark:text-amber-300 space-y-0.5">
          {result.warnings.map((w, i) => <li key={i}>{w}</li>)}
        </ul>
      ) : null}
      <div className="text-[11px] text-slate-500">{result.note}</div>
      {onDownload ? <button type="button" className="btn-primary text-xs" onClick={onDownload}>下载迁移包</button> : null}
    </div>
  );
}

export function TrustPromptView({
  signerKeyId, signerPem, rememberSigner, busy, onRememberChange, onTrust, onCancel,
}: {
  signerKeyId: string;
  signerPem: string;
  rememberSigner: boolean;
  busy: boolean;
  onRememberChange?: (v: boolean) => void;
  onTrust?: () => void;
  onCancel?: () => void;
}) {
  return (
    <div className="rounded-lg border border-amber-300 bg-amber-50 p-4 space-y-3 text-xs dark:border-amber-700 dark:bg-amber-950/40" data-testid="trust-prompt">
      <div className="font-semibold text-amber-900 dark:text-amber-100">包签名有效，但签名者尚未在本机受信</div>
      <p className="leading-relaxed text-amber-800 dark:text-amber-200">
        为避免冒名导入，本库不会自动信任陌生签名密钥。请通过可信渠道（当面、已验证的团队服务器配置等）核对下方指纹；确认一致后再选择信任。
      </p>
      <div>
        <div className="text-amber-900 dark:text-amber-100 font-medium mb-1">签名者指纹（key_id）</div>
        <code className="block break-all font-mono bg-white/80 p-2 rounded dark:bg-slate-900/70">{signerKeyId}</code>
      </div>
      {signerPem ? (
        <details className="text-amber-900 dark:text-amber-200">
          <summary className="cursor-pointer">查看签名公钥 PEM</summary>
          <pre className="mt-1 overflow-auto rounded bg-white/80 p-2 font-mono text-[10px] dark:bg-slate-900/70">{signerPem}</pre>
        </details>
      ) : null}
      {onRememberChange ? (
        <label className="flex items-center gap-1.5 cursor-pointer text-amber-900 dark:text-amber-100">
          <input type="checkbox" checked={rememberSigner} onChange={(e) => onRememberChange(e.target.checked)} />
          记住此签名者（以后来自该密钥的包预检时默认信任）
        </label>
      ) : null}
      {onTrust ? (
        <div className="flex flex-wrap gap-2 pt-1">
          <button type="button" className="btn-primary text-xs" disabled={busy || !signerKeyId} onClick={onTrust}>{busy ? '重新预检中…' : '信任此签名者并重新预检'}</button>
          {onCancel ? <button type="button" className="btn-secondary text-xs" onClick={onCancel}>不信任，取消</button> : null}
        </div>
      ) : null}
    </div>
  );
}

export function UnsignedPromptView({
  allowUnsigned, busy, onAllowChange, onResubmit, onCancel,
}: {
  allowUnsigned: boolean;
  busy: boolean;
  onAllowChange?: (v: boolean) => void;
  onResubmit?: () => void;
  onCancel?: () => void;
}) {
  return (
    <div className="rounded-lg border border-rose-300 bg-rose-50 p-4 space-y-3 text-xs dark:border-rose-800 dark:bg-rose-950/40" data-testid="unsigned-prompt">
      <div className="font-semibold text-rose-800 dark:text-rose-200">这是一个未签名的 .mtrace 迁移包</div>
      <p className="text-rose-700 dark:text-rose-200">本库默认拒绝未签名外部包，防止来源不明或被篡改的包写入记忆。只有确认包来自可信电脑/服务器时才继续。</p>
      {onAllowChange ? (
        <label className="flex items-center gap-2 font-medium text-rose-800 dark:text-rose-100 cursor-pointer">
          <input type="checkbox" checked={allowUnsigned} onChange={(e) => onAllowChange(e.target.checked)} />
          我信任此来源的未签名导出，确认承担风险
        </label>
      ) : null}
      {onResubmit ? (
        <div className="flex gap-2">
          <button type="button" className="btn-primary text-xs" disabled={!allowUnsigned || busy} onClick={onResubmit}>按显式允许未签名重新预检</button>
          {onCancel ? <button type="button" className="btn-secondary text-xs" onClick={onCancel}>取消导入</button> : null}
        </div>
      ) : null}
    </div>
  );
}

export function PlanReportView({
  plan, executing, onExecute, onCancel,
}: {
  plan: ImportPlanResponse;
  executing: boolean;
  onExecute?: () => void;
  onCancel?: () => void;
}) {
  const r = plan.report;
  const counts = summarizePlanCounts(r.record_counts);
  const vr = r.vector_restore;
  const reuseN = vr?.reuse_items ?? 0;
  const reembedN = vr?.reembed_items ?? 0;
  return (
    <div className="rounded-lg border border-indigo-200 bg-indigo-50/50 p-4 space-y-3 text-xs dark:border-indigo-800 dark:bg-indigo-950/30" data-testid="import-plan-report">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="font-semibold text-indigo-900 dark:text-indigo-100">预检报告（未写入任何业务记忆）</span>
        <span className="chip bg-indigo-100 text-indigo-800 dark:bg-indigo-900 dark:text-indigo-200">{r.conflict_policy === 'into_new_space' ? '导入为独立新空间' : '并入现有空间'}</span>
      </div>
      <div className="text-[11px] text-slate-600 dark:text-slate-300 space-y-1">
        <div>落位目标空间 ID：<code className="font-mono">{plan.report.target_space_id}</code></div>
        <div>来源 origin_namespace：<code className="font-mono break-all">{r.origin_namespace}</code></div>
        <div>签名者：<code className="font-mono break-all">{r.signer?.type === 'ed25519' ? r.signer.key_id : '无签名（已获显式允许）'}</code></div>
        {r.expires_at ? <div>预检有效期至：<code className="font-mono">{r.expires_at.slice(0, 19).replace('T', ' ')}</code>（超时需重新预检）</div> : null}
      </div>

      <div>
        <div className="mb-1.5 font-medium text-slate-700 dark:text-slate-200">包内记录统计</div>
        {counts.length === 0 ? <div className="text-slate-400">无业务记录</div> : (
          <div className="flex flex-wrap gap-1.5">
            {counts.map((c) => <span key={c.key} className="chip bg-white text-slate-700 border border-slate-200 dark:bg-slate-900 dark:text-slate-200 dark:border-slate-700">{c.label} <strong className="ml-0.5">{c.count}</strong></span>)}
          </div>
        )}
      </div>

      <div className="rounded bg-white p-3 dark:bg-slate-900/80 space-y-1">
        <div className="font-medium text-slate-800 dark:text-slate-100">向量恢复方案</div>
        <div className="flex flex-wrap gap-3 text-emerald-700 dark:text-emerald-300">
          <span>直接复用向量：<strong>{reuseN}</strong> 条</span>
          <span className="text-amber-700 dark:text-amber-300">需重嵌：<strong>{reembedN}</strong> 条</span>
        </div>
        <p className="text-[11px] text-slate-500">重嵌期间不会混用不同模型或维度的向量，关键词与图检索始终可用。</p>
      </div>

      {(r.skills_to_candidate ?? 0) > 0 ? (
        <div className="rounded bg-amber-50 p-2.5 text-amber-800 dark:bg-amber-950 dark:text-amber-200">
          按安全策略（ADR-005），包内 {r.skills_to_candidate} 个技能版本将全部落为 <strong>candidate（候选）</strong>，不会导入即自动执行；需你在「整理建议」中审批后才会激活。
        </div>
      ) : null}

      {(r.warnings ?? []).length > 0 ? (
        <ul className="list-disc pl-4 space-y-0.5 text-amber-700 dark:text-amber-300">
          {(r.warnings ?? []).map((w, i) => <li key={i}>{w}</li>)}
        </ul>
      ) : null}

      {onExecute ? (
        <div className="flex flex-wrap gap-2 pt-1">
          <button type="button" className="btn-primary text-xs" disabled={executing} onClick={onExecute} data-testid="confirm-import-btn">
            {executing ? '原子事务写入中，请稍候…' : '确认按计划导入（dry_run=false）'}
          </button>
          {onCancel ? <button type="button" className="btn-secondary text-xs" disabled={executing} onClick={onCancel}>取消</button> : null}
        </div>
      ) : null}
      <div className="text-[11px] text-slate-400 break-all">plan_hash：<code className="font-mono">{plan.plan_hash}</code></div>
    </div>
  );
}

export function ImportReceiptView({
  receipt, progress, onOpenSpace,
}: {
  receipt: ImportReceiptResponse;
  progress?: ReembedProgressResponse | null;
  onOpenSpace?: (spaceId: string) => void;
}) {
  const r = receipt.report;
  const ins = r.inserted ?? {};
  const labelMap: Record<string, string> = {
    spaces: '空间', entities: '实体', episodes: '情景', assertion_revisions: '断言修订',
    evidence_links: '证据链接', revision_links: '修订关系', branch_assertion_events: '状态事件',
    procedures: '技能', procedure_versions: '技能版本', context_blocks: '设定块', observations: '观察',
  };
  const vr = r.vector_restore;
  const pct = progress && progress.items_total > 0
    ? Math.max(0, Math.min(100, Math.round((progress.vectors_current_profile / progress.items_total) * 100)))
    : 100;
  return (
    <div className="rounded-lg border border-emerald-300 bg-emerald-50 p-4 space-y-3 text-xs dark:border-emerald-800 dark:bg-emerald-950/40" data-testid="import-receipt">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="font-semibold text-emerald-900 dark:text-emerald-100">{r.idempotent_replay ? '该预检计划此前已完成（幂等返回，未重复插入）' : '记忆导入完成'}</span>
        <span className="chip bg-emerald-100 text-emerald-800 dark:bg-emerald-900 dark:text-emerald-200">技能状态：{r.skills_imported_status ?? 'candidate'}</span>
      </div>
      <div className="text-[11px] text-slate-700 dark:text-slate-200 space-y-1">
        <div>目标空间 ID：<code className="font-mono break-all">{r.target_space_id}</code></div>
        <div>来源身份映射：<strong>{r.origin_identity_map_rows ?? 0}</strong> 行（一致性核对：{r.origin_identity_map_verified ? '通过' : '未确认'}）</div>
      </div>
      <div className="flex flex-wrap gap-1.5">
        {Object.entries(ins).filter(([, n]) => n > 0).map(([k, n]) => (
          <span key={k} className="chip bg-white text-slate-700 dark:bg-slate-900 dark:text-slate-200">新增{labelMap[k] || k} {n}</span>
        ))}
      </div>
      {vr ? (
        <div className="rounded bg-white p-2.5 text-slate-700 dark:bg-slate-900/70 dark:text-slate-200 space-y-1">
          <div>向量：直接复用 <strong>{vr.reused_vectors ?? vr.reuse_items ?? 0}</strong> 条 · 导入内即时计算 <strong>{vr.reembedded_sync ?? 0}</strong> 条 · 入队后台重嵌 <strong>{vr.enqueued_jobs ?? 0}</strong> 条</div>
        </div>
      ) : null}
      {progress ? (
        <div className="space-y-1" data-testid="reembed-progress">
          <div className="flex justify-between text-[11px]">
            <span>目标空间向量进度：{progress.vectors_current_profile} / {progress.items_total}</span>
            <span className={progress.jobs_pending_total === 0 ? 'text-emerald-700 dark:text-emerald-300' : 'text-amber-700 dark:text-amber-300'}>
              {progress.jobs_pending_total === 0 ? '向量已全部就绪' : `待处理任务 ${progress.jobs_pending_total} 个（自动后台重嵌中）`}
            </span>
          </div>
          <div className="h-1.5 w-full overflow-hidden rounded-full bg-slate-200 dark:bg-slate-800">
            <div className="h-full bg-emerald-500 transition-all" style={{ width: `${pct}%` }} />
          </div>
        </div>
      ) : null}
      {onOpenSpace ? (
        <button type="button" className="btn-primary text-xs" onClick={() => onOpenSpace(r.target_space_id)} data-testid="open-imported-space">
          在时间线中查看这个空间
        </button>
      ) : null}
    </div>
  );
}

export function BackupMigratePage({
  status, readOnly, onOpenSpace,
}: {
  status: StatusInfo | null;
  readOnly?: boolean;
  onOpenSpace?: (spaceId: string) => void;
}) {
  const isRo = Boolean(readOnly || status?.read_only);
  const [backups, setBackups] = useState<BackupItem[]>([]);
  const [keepCount, setKeepCount] = useState(5);
  const [keepInput, setKeepInput] = useState('5');
  const [checks, setChecks] = useState<Record<string, RestoreCheckReport | string>>({});
  const [checkingName, setCheckingName] = useState<string | null>(null);
  const [mdResult, setMdResult] = useState<MarkdownExportResponse | null>(null);

  const [spaces, setSpaces] = useState<SpaceInfo[]>([]);
  const [defaultSid, setDefaultSid] = useState('');
  const [signer, setSigner] = useState<SigningKeyInfo | null>(null);
  const [signerErr, setSignerErr] = useState('');

  // Export form
  const [exportSpaceId, setExportSpaceId] = useState('');
  const [includeVectors, setIncludeVectors] = useState(true);
  const [encMode, setEncMode] = useState<'none' | 'age'>('none');
  const [passphrase, setPassphrase] = useState('');
  const [useZstd, setUseZstd] = useState(false);
  const [exportBusy, setExportBusy] = useState(false);
  const [exportResult, setExportResult] = useState<ExportMtraceResponse | null>(null);

  // Import form
  const [importFile, setImportFile] = useState<File | null>(null);
  const [importLocalPath, setImportLocalPath] = useState('');
  const [importConflict, setImportConflict] = useState<'into_new_space' | 'merge_into_space'>('into_new_space');
  const [importTargetSid, setImportTargetSid] = useState('');
  const [importPass, setImportPass] = useState('');
  const [plan, setPlan] = useState<ImportPlanResponse | null>(null);
  const [receipt, setReceipt] = useState<ImportReceiptResponse | null>(null);
  const [progress, setProgress] = useState<ReembedProgressResponse | null>(null);
  const [planBusy, setPlanBusy] = useState(false);
  const [execBusy, setExecBusy] = useState(false);
  const [trustInfo, setTrustInfo] = useState<{ keyId: string; pem: string } | null>(null);
  const [rememberSigner, setRememberSigner] = useState(false);
  const [unsignedPrompt, setUnsignedPrompt] = useState(false);
  const [allowUnsigned, setAllowUnsigned] = useState(false);
  const [importErrCode, setImportErrCode] = useState('');

  const [msg, setMsg] = useState('');
  const [err, setErr] = useState('');

  async function refreshBackups() {
    const r = await fetchBackups();
    setBackups(r.backups);
    setKeepCount(r.keep_count);
    setKeepInput(String(r.keep_count));
  }

  useEffect(() => {
    let alive = true;
    void refreshBackups().catch((e) => { if (alive) setErr(apiErrorText(e)); });
    void fetchSpaces().then((r) => {
      if (!alive) return;
      setSpaces(r.spaces);
      setDefaultSid(r.default_space_id);
      setExportSpaceId((prev) => prev || r.default_space_id);
      setImportTargetSid((prev) => prev || r.default_space_id);
    }).catch(() => {});
    void fetchSigningKey().then((k) => { if (alive) setSigner(k); }).catch((e) => { if (alive) setSignerErr(apiErrorText(e)); });
    void fetchSettings().then((s) => {
      if (alive && typeof s.backup_keep_count === 'number') {
        setKeepCount(s.backup_keep_count);
        setKeepInput(String(s.backup_keep_count));
      }
    }).catch(() => {});
    return () => { alive = false; };
  }, []);

  // Poll reembed progress for imported space until jobs finish (or max 240 polls).
  useEffect(() => {
    if (!receipt) return;
    const sid = receipt.report.target_space_id;
    let stopped = false;
    let timer: number | undefined;
    let polls = 0;
    const tick = async () => {
      try {
        const p = await fetchReembedProgress(sid);
        if (stopped) return;
        setProgress(p);
        polls += 1;
        if (p.jobs_pending_total === 0 || polls > 240) return;
      } catch {
        return;
      }
      if (!stopped) timer = window.setTimeout(() => { void tick(); }, 1500);
    };
    void tick();
    return () => { stopped = true; if (timer !== undefined) window.clearTimeout(timer); };
  }, [receipt]);

  async function handleCreateSnapshot() {
    setErr(''); setMsg('');
    try {
      const r = await createBackup();
      setBackups(r.backups);
      setMsg(`已创建一致性快照 ${r.snapshot.file_name}（quick_check: ${r.snapshot.quick_check}）`);
    } catch (e) {
      setErr(apiErrorText(e));
    }
  }

  async function handleSaveKeepCount() {
    const n = Number(keepInput);
    if (!Number.isInteger(n) || n < 1 || n > 50) {
      setErr('快照保留份数需为 1–50 之间的整数');
      return;
    }
    setErr(''); setMsg('');
    try {
      await updateSettings({ backup_keep_count: n });
      await refreshBackups();
      setMsg(`手动一致性快照保留份数已设为 ${n} 份`);
    } catch (e) {
      setErr(apiErrorText(e));
    }
  }

  async function handleCheckBackup(name: string) {
    setCheckingName(name);
    try {
      const r = await restoreCheckBackup(name);
      setChecks((prev) => ({ ...prev, [name]: r }));
    } catch (e) {
      setChecks((prev) => ({ ...prev, [name]: apiErrorText(e) }));
    } finally {
      setCheckingName(null);
    }
  }

  async function handleDownloadBackup(name: string) {
    setErr('');
    try {
      await downloadAuthedFile(`/papi/backups/download?name=${encodeURIComponent(name)}`, name);
    } catch (e) {
      setErr(apiErrorText(e));
    }
  }

  async function handleMarkdownExport() {
    setErr(''); setMsg('');
    try {
      const r = await exportMarkdownReadable();
      setMdResult(r);
      await downloadAuthedFile(`/papi/exports/download?name=${encodeURIComponent(r.archive_name)}`, r.archive_name);
    } catch (e) {
      setErr(apiErrorText(e));
    }
  }

  async function handleExportMtrace() {
    setErr(''); setMsg('');
    if (encMode === 'age' && !passphrase) {
      setErr('选择了 age 口令加密，请先输入加密口令（口令不会以明文显示）');
      return;
    }
    setExportBusy(true);
    try {
      const r = await exportMtracePackage({
        space_id: exportSpaceId || defaultSid || undefined,
        include_vectors: includeVectors,
        sign: true,
        use_zstd: useZstd,
        encrypt_passphrase: encMode === 'age' ? passphrase : undefined,
      });
      setExportResult(r);
      setPassphrase('');
      try {
        await downloadAuthedFile(`/papi/exports/download?name=${encodeURIComponent(r.file_name)}`, r.file_name);
      } catch {
        setMsg('导出已完成；若浏览器未自动下载，请点击下方「下载迁移包」按钮手动保存。');
      }
    } catch (e) {
      setErr(apiErrorText(e));
    } finally {
      setExportBusy(false);
    }
  }

  function baseImportOpts(): Record<string, unknown> {
    return buildImportOptionsForApi({
      conflictPolicy: importConflict,
      targetSpaceId: importTargetSid || defaultSid,
      passphrase: importPass,
      allowUnsigned: false,
      rememberSigner: false,
    });
  }

  async function runPreflight(extra: Record<string, unknown> = {}) {
    setPlan(null);
    setReceipt(null);
    setProgress(null);
    setErr('');
    setImportErrCode('');
    if (!importLocalPath.trim() && !importFile) {
      setErr('请先选择要导入的 .mtrace 文件（或在高级选项中填写本机文件路径）');
      return;
    }
    setPlanBusy(true);
    try {
      const opts = { ...baseImportOpts(), ...extra };
      const r = importLocalPath.trim()
        ? await planImportMtraceJson({ file_path: importLocalPath.trim(), ...opts })
        : planBytesHelper(importFile as File, opts);
      const res = await Promise.resolve(r);
      setTrustInfo(null);
      setUnsignedPrompt(false);
      setAllowUnsigned(false);
      setImportPass('');
      setPlan(res);
    } catch (e) {
      const code = (e as { code?: string })?.code;
      const details = apiErrorDetails(e);
      setPlan(null);
      if (code === 'POLICY_SIGNER_NOT_TRUSTED') {
        setTrustInfo({
          keyId: String(details?.signer_key_id ?? ''),
          pem: String(details?.signer_public_key_pem ?? ''),
        });
        setUnsignedPrompt(false);
      } else if (code === 'POLICY_UNSIGNED_REJECTED') {
        setUnsignedPrompt(true);
        setTrustInfo(null);
      } else {
        setImportErrCode(code || '');
        setErr(apiErrorText(e));
      }
    } finally {
      setPlanBusy(false);
    }
  }


  async function handleExecuteImport() {
    if (!plan) return;
    setExecBusy(true);
    setErr('');
    setImportErrCode('');
    try {
      const r = await executeImportMtrace({
        import_plan_id: plan.import_plan_id, plan_hash: plan.plan_hash, dry_run: false,
      });
      setPlan(null);
      setReceipt(r);
      try {
        const spacesR = await fetchSpaces();
        setSpaces(spacesR.spaces);
      } catch {
        // ignore space list refresh failure
      }
    } catch (e) {
      setImportErrCode((e as { code?: string })?.code || '');
      setErr(apiErrorText(e));
    } finally {
      setExecBusy(false);
    }
  }

  const dimNow = status?.embedding_profile?.dim ?? 1024;

  return (
    <div className="space-y-6" data-testid="backup-migrate-page">
      {msg ? <div className="rounded-lg bg-emerald-50 p-3 text-xs text-emerald-700 dark:bg-emerald-950 dark:text-emerald-300">{msg}</div> : null}
      {err ? (
        <div className="rounded-lg bg-rose-50 p-3 text-xs text-rose-700 dark:bg-rose-950 dark:text-rose-200" data-testid="backup-page-error">
          {importErrCode ? <span className="mr-2 font-mono font-semibold">[{importErrCode}]</span> : null}
          {err}
        </div>
      ) : null}

      <section className="card p-5 space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 className="text-base font-semibold">本机安全备份</h2>
            <p className="mt-1 text-xs text-slate-500 dark:text-slate-400">快照生成采用 SQLite Online Backup API，生成期间读写不中断。恢复前会自动先把当前库备份为 pre-restore 快照。</p>
          </div>
          <button type="button" className="btn-primary text-xs" disabled={isRo} onClick={() => void handleCreateSnapshot()}>立即创建一致性快照</button>
        </div>
        <div className="rounded-lg bg-amber-50 px-3 py-2 text-xs text-amber-800 dark:bg-amber-950 dark:text-amber-200">
          这里生成的是 SQLite 一致性快照，<strong>请不要在运行时直接用资源管理器复制 .db 文件</strong>（可能遗漏 -wal 日志导致拷贝不完整）。整库覆盖恢复请关闭所有 AI 会话后使用命令行 <code className="font-mono">memtrace-personal restore --from &lt;快照.db&gt;</code>（运行中程序会自动拒绝恢复以保护数据）。
        </div>

        <div className="flex flex-wrap items-center gap-2 text-xs">
          <span className="text-slate-600 dark:text-slate-300">手动快照自动轮换保留最近</span>
          <input type="number" min={1} max={50} className="input w-20 py-1 text-xs" value={keepInput} onChange={(e) => setKeepInput(e.target.value)} />
          <span className="text-slate-600 dark:text-slate-300">份（当前 {keepCount} 份）</span>
          <button type="button" className="btn-secondary text-xs" disabled={isRo} onClick={() => void handleSaveKeepCount()}>保存</button>
          <span className="ml-auto" />
          <button type="button" className="btn-secondary text-xs" disabled={isRo} onClick={() => void handleMarkdownExport()}>导出 Markdown 可读副本</button>
        </div>

        <BackupListView backups={backups} onDownload={(n) => { void handleDownloadBackup(n); }} onCheck={(n) => { void handleCheckBackup(n); }} checks={checks} checkingName={checkingName} />
        {mdResult ? <MarkdownExportView result={mdResult} onDownload={() => { void downloadAuthedFile(`/papi/exports/download?name=${encodeURIComponent(mdResult.archive_name)}`, mdResult.archive_name); }} /> : null}
      </section>

      <div>
        <h2 className="text-base font-semibold mb-1">MemTrace 迁移包（.mtrace）</h2>
        <p className="text-xs text-slate-500 dark:text-slate-400 mb-3">与团队版 Server 和另一台个人电脑双向互通：带 Ed25519 签名、严格 Schema/域规则校验、技能安全降级（candidate）与双时态历史。</p>
        <div className="grid gap-5 lg:grid-cols-2 items-start">
          <section className="card p-5 space-y-4" data-testid="export-card">
            <h3 className="text-sm font-semibold">导出到团队版 / 另一台电脑</h3>
            <div>
              <label className="mb-1 block text-xs text-slate-600 dark:text-slate-300">导出空间范围</label>
              <select className="input text-xs" value={exportSpaceId} onChange={(e) => setExportSpaceId(e.target.value)}>
                {spaces.map((s) => <option key={s.space_id} value={s.space_id}>{s.name}（情景 {s.episode_count} · 修订 {s.revision_count}）</option>)}
              </select>
              <p className="mt-1 text-[11px] text-slate-400">tags/collections 属于本地组织维度，不写入 .mtrace 契约记录流。</p>
            </div>

            <label className="flex items-start gap-2 text-xs text-slate-700 dark:text-slate-200 cursor-pointer">
              <input type="checkbox" className="mt-0.5" checked={includeVectors} onChange={(e) => setIncludeVectors(e.target.checked)} />
              <span>
                导出向量数据
                <span className="mt-1 block text-[11px] text-slate-500 dark:text-slate-400">{dimNow ? vectorHintLocal(dimNow, includeVectors) : ''}</span>
              </span>
            </label>

            <div className="space-y-2">
              <div className="text-xs text-slate-700 dark:text-slate-200">加密方式</div>
              <div className="flex gap-4 text-xs text-slate-600 dark:text-slate-300">
                <label className="inline-flex items-center gap-1 cursor-pointer">
                  <input type="radio" name="mt-enc" checked={encMode === 'none'} onChange={() => setEncMode('none')} /> 不加密（适合可信本地/U盘传输）
                </label>
                <label className="inline-flex items-center gap-1 cursor-pointer">
                  <input type="radio" name="mt-enc" checked={encMode === 'age'} onChange={() => setEncMode('age')} /> age 口令加密
                </label>
              </div>
              {encMode === 'age' ? (
                <input type="password" className="input text-xs" value={passphrase} placeholder="输入加密口令（输入不显示明文；遗忘无法恢复）" autoComplete="new-password" onChange={(e) => setPassphrase(e.target.value)} />
              ) : null}
              <label className="flex items-center gap-1.5 text-xs text-slate-500 cursor-pointer">
                <input type="checkbox" checked={useZstd} onChange={(e) => setUseZstd(e.target.checked)} /> 额外使用 zstd 压缩（团队版与个人版均可自动识别）
              </label>
            </div>

            <div className="rounded bg-slate-50 p-3 text-xs dark:bg-slate-950/60">
              <div className="text-slate-500 dark:text-slate-400 mb-1">本库导出签名指纹（接收方需信任此指纹）</div>
              <code className="block break-all font-mono text-[11px] text-slate-800 dark:text-slate-100">{signer?.key_id || signerErr || '生成中…'}</code>
              {signer ? (
                <button type="button" className="btn-secondary text-[11px] mt-2" onClick={() => { void navigator.clipboard?.writeText(signer.key_id); }}>复制公钥指纹给管理员</button>
              ) : null}
            </div>

            <button type="button" className="btn-primary w-full text-xs" disabled={isRo || exportBusy} onClick={() => void handleExportMtrace()}>
              {exportBusy ? '正在导出并自验整包…' : '导出并下载迁移包'}
            </button>
            {exportResult ? (
              <ExportSummaryView
                result={exportResult}
                onDownload={() => { void downloadAuthedFile(`/papi/exports/download?name=${encodeURIComponent(exportResult.file_name)}`, exportResult.file_name); }}
                onCopyKeyId={() => { void navigator.clipboard?.writeText(exportResult.signer_key_id); }}
              />
            ) : null}
          </section>

          <section className="card p-5 space-y-4" data-testid="import-card">
            <h3 className="text-sm font-semibold">从团队版 / 其他个人库导入</h3>
            <div>
              <label className="mb-1 block text-xs text-slate-600 dark:text-slate-300">选择 .mtrace 迁移包文件</label>
              <input type="file" accept=".mtrace,.zst,.age,.tar" className="block w-full text-xs text-slate-600 file:mr-3 file:rounded-lg file:border-0 file:bg-indigo-50 file:px-3 file:py-2 file:text-xs file:text-indigo-700 dark:text-slate-300 dark:file:bg-indigo-950 dark:file:text-indigo-200" onChange={(e) => setImportFile(e.target.files?.[0] ?? null)} />
              {importFile ? <div className="mt-1 text-[11px] text-slate-500">已选：{importFile.name}（{formatBytes(importFile.size)}）</div> : null}
            </div>

            <details className="rounded-lg border border-slate-200 p-2.5 text-xs dark:border-slate-700">
              <summary className="cursor-pointer text-slate-600 dark:text-slate-300">高级：直接填写服务器本地文件路径导入（不经过浏览器上传）</summary>
              <input className="input mt-2 text-xs font-mono" value={importLocalPath} placeholder="例如 /path/to/exported.mtrace（填写后优先使用路径，忽略上方文件）" onChange={(e) => setImportLocalPath(e.target.value)} />
            </details>

            <div>
              <label className="mb-1 block text-xs text-slate-600 dark:text-slate-300">落位策略</label>
              <select className="input text-xs" value={importConflict} onChange={(e) => setImportConflict(e.target.value as 'into_new_space' | 'merge_into_space')}>
                <option value="into_new_space">导入为独立新空间（默认推荐，最安全隔离）</option>
                <option value="merge_into_space">并入现有空间（按来源映射去重）</option>
              </select>
              {importConflict === 'merge_into_space' ? (
                <select className="input mt-2 text-xs" value={importTargetSid} onChange={(e) => setImportTargetSid(e.target.value)}>
                  {spaces.map((s) => <option key={s.space_id} value={s.space_id}>并入：{s.name}</option>)}
                </select>
              ) : null}
            </div>

            <div>
              <label className="mb-1 block text-xs text-slate-600 dark:text-slate-300">age 解密口令（加密包必填；未加密包留空即可）</label>
              <input type="password" className="input text-xs" value={importPass} autoComplete="off" placeholder="加密包口令，预检完成后立即从页面内存清除" onChange={(e) => setImportPass(e.target.value)} />
            </div>

            <button type="button" className="btn-primary w-full text-xs" disabled={isRo || planBusy || execBusy} onClick={() => { void runPreflight(); }}>
              {planBusy ? '正在解密与校验预检（不写业务库）…' : '1. 预检导入计划（不写业务库）'}
            </button>

            {trustInfo ? (
              <TrustPromptView
                signerKeyId={trustInfo.keyId}
                signerPem={trustInfo.pem}
                rememberSigner={rememberSigner}
                busy={planBusy}
                onRememberChange={setRememberSigner}
                onTrust={() => {
                  const nextExtra: Record<string, unknown> = { trusted_key_ids: [trustInfo.keyId] };
                  if (rememberSigner) nextExtra.remember_signer = true;
                  void runPreflight(nextExtra);
                }}
                onCancel={() => setTrustInfo(null)}
              />
            ) : null}

            {unsignedPrompt ? (
              <UnsignedPromptView
                allowUnsigned={allowUnsigned}
                busy={planBusy}
                onAllowChange={setAllowUnsigned}
                onResubmit={() => { if (allowUnsigned) void runPreflight({ allow_unsigned: true }); }}
                onCancel={() => setUnsignedPrompt(false)}
              />
            ) : null}

            {plan ? (
              <PlanReportView plan={plan} executing={execBusy} onExecute={() => { void handleExecuteImport(); }} onCancel={() => setPlan(null)} />
            ) : null}

            {receipt ? (
              <ImportReceiptView receipt={receipt} progress={progress} onOpenSpace={onOpenSpace} />
            ) : null}
          </section>
        </div>
      </div>
    </div>
  );
}

function vectorHintLocal(dim: number, includeVectors: boolean): string {
  if (!includeVectors) return '未包含向量；目标端将对迁移的记忆重算嵌入。';
  if (dim === 1024) return '1024 维向量：模型指纹一致的目标端可直接复用（0 重嵌），不同指纹自动重嵌。';
  return `当前 ${dim} 维非团队版固定 1024 维：不导出向量行，目标端自动重嵌恢复向量。`;
}

function planBytesHelper(file: File, opts: Record<string, unknown>): Promise<ImportPlanResponse> {
  return file.arrayBuffer().then((buf) => planImportMtraceBytes(new Uint8Array(buf), opts));
}
