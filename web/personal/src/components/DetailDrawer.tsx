import { useEffect, useMemo, useState } from 'react';
import { buildQuoteSegments } from '../../../shared-ui/quote';
import { QuoteHighlight } from '../../../shared-ui/QuoteHighlight';
import { diffLines } from '../../../shared-ui/diff';
import { correctItem, eraseItem, fetchDetail, apiErrorText } from '../api';
import { formatDateTime, statusLabel, sourceLabel } from '../format';
import type { ItemDetail } from '../types';
import { ModalityBadge, StatusBadge } from './common';

export type DetailTarget = { kind: string; id: string } | null;

export function DetailDrawerView({
  detail,
  tab,
  onTabChange,
  readOnly,
  onAction,
}: {
  detail: ItemDetail;
  tab: 'source' | 'history' | 'links';
  onTabChange: (t: 'source' | 'history' | 'links') => void;
  readOnly?: boolean;
  onAction?: (action: 'correct' | 'erase') => void;
}) {
  const isFact = detail.kind === 'fact';
  const revisions = detail.revisions ?? [];
  const latestRev = revisions[0];
  const prevRev = revisions.length > 1 ? revisions[revisions.length - 1] : undefined;
  const diff = useMemo(() => diffLines(prevRev?.text ?? '', latestRev?.text ?? ''), [prevRev?.text, latestRev?.text]);
  const validFrom = latestRev?.valid_from ?? detail.occurred_from ?? detail.reference_time ?? detail.created_at;
  const validTo = latestRev?.valid_to ?? detail.valid_to;

  return (
    <div className="space-y-4 text-sm">
      <div className="flex flex-wrap items-center gap-2">
        <StatusBadge status={latestRev?.status ?? (detail.erased ? '已擦除' : detail.status)} />
        <ModalityBadge modality={detail.modality} />
        {detail.trust_tier === 'external_untrusted' ? <span className="chip bg-rose-100 text-rose-700">外部不可信</span> : null}
      </div>

      <div className="rounded-lg bg-slate-50 p-3 text-xs text-slate-600 dark:bg-slate-950 dark:text-slate-300">
        <div>业务上生效时间：{validFrom ? `从 ${formatDateTime(validFrom)} 起` : '未标注'}{validTo ? ` 至 ${formatDateTime(validTo)}` : ' 至今'}</div>
        <div className="mt-1">记进库的时间：{formatDateTime(detail.created_at)} 录入</div>
      </div>

      <div className="flex gap-2 border-b border-slate-200 dark:border-slate-800">
        {([['source', '来源证据'], ['history', '修改历史'], ['links', '关联信息']] as const).map(([key, label]) => (
          <button
            key={key}
            type="button"
            onClick={() => onTabChange(key)}
            className={`px-3 py-2 text-xs font-medium border-b-2 ${tab === key ? 'border-indigo-600 text-indigo-600 dark:text-indigo-400' : 'border-transparent text-slate-500 hover:text-slate-800 dark:hover:text-slate-200'}`}
          >
            {label}
          </button>
        ))}
      </div>

      {tab === 'source' ? (
        <div className="space-y-3">
          {isFact ? (
            <div className="rounded-lg border border-slate-200 p-3 dark:border-slate-800">
              <div className="text-xs text-slate-500">当前值（{detail.predicate_id}，主体 {detail.subject_name}）</div>
              <div className="mt-1 text-base font-medium">{latestRev?.text ?? ''}</div>
            </div>
          ) : null}
          {detail.kind === 'procedural' ? (
            <div className="rounded-lg border border-slate-200 p-3 dark:border-slate-800">
              <div className="font-medium">{detail.name}</div>
              <p className="mt-2 text-slate-600 dark:text-slate-300">{detail.display_description}</p>
              {detail.rule ? <pre className="mt-3 overflow-auto rounded bg-slate-50 p-2 text-xs dark:bg-slate-950">{JSON.stringify(detail.rule, null, 2)}</pre> : null}
            </div>
          ) : null}
          {detail.kind === 'episode' || detail.erased ? (
            <div className="rounded-lg border border-slate-200 p-3 dark:border-slate-800">
              {detail.erased ? (
                <div className="text-amber-700 dark:text-amber-300">该原始情景已按你的要求安全擦除，正文不可恢复。</div>
              ) : (
                <div className="whitespace-pre-wrap break-words leading-relaxed">{detail.text}</div>
              )}
            </div>
          ) : null}
          {(detail.evidence ?? []).map((ev, i) => (
            <div key={i} className="rounded-lg border border-slate-200 p-3 dark:border-slate-800">
              <div className="mb-2 flex items-center justify-between text-xs text-slate-500">
                <span>来源情景 · {formatDateTime(ev.created_at)}</span>
                <span>证据 #{i + 1}</span>
              </div>
              {ev.erased ? (
                <div className="text-xs text-slate-400">（该来源原文已擦除）</div>
              ) : ev.text ? (
                <div className="leading-relaxed">
                  <QuoteHighlight seg={buildQuoteSegments(ev.text, { spanStart: ev.span_start, spanEnd: ev.span_end, quote: undefined })} />
                </div>
              ) : null}
            </div>
          ))}
          {isFact && (detail.evidence ?? []).length === 0 ? <div className="text-xs text-slate-400">暂无直接证据链接</div> : null}
        </div>
      ) : null}

      {tab === 'history' ? (
        <div className="space-y-3">
          {revisions.length === 0 ? <div className="text-xs text-slate-400">该条目没有多版本修订历史</div> : null}
          {revisions.length > 0 ? (
            <div className="rounded-lg border border-slate-200 p-3 dark:border-slate-800">
              <div className="mb-2 text-xs text-slate-500">最新版本与上一版本对比</div>
              <div className="space-y-0.5 font-mono text-xs">
                {diff.map((d, i) => (
                  <div key={i} className={d.type === 'add' ? 'bg-emerald-50 text-emerald-800 dark:bg-emerald-950/50 dark:text-emerald-300' : d.type === 'del' ? 'bg-rose-50 text-rose-700 line-through dark:bg-rose-950/50 dark:text-rose-300' : 'text-slate-600 dark:text-slate-300'}>
                    <span className="mr-2 select-none">{d.type === 'add' ? '+' : d.type === 'del' ? '-' : ' '}</span>
                    <span className="whitespace-pre-wrap break-all">{d.text}</span>
                  </div>
                ))}
              </div>
            </div>
          ) : null}
          {revisions.map((r, i) => (
            <div key={r.revision_id} className="rounded-lg border border-slate-200 p-2.5 text-xs dark:border-slate-800">
              <div className="flex items-center justify-between text-slate-500">
                <span>{i === 0 ? '当前版本' : `历史版本 #${i}`} · {formatDateTime(r.created_at)}</span>
                <span>{statusLabel(r.status)} · 置信 {r.confidence?.toFixed(2) ?? '—'}</span>
              </div>
              <div className="mt-1 text-sm text-slate-800 dark:text-slate-100">{r.text}</div>
            </div>
          ))}
        </div>
      ) : null}

      {tab === 'links' ? (
        <div className="space-y-2 text-xs">
          <div className="text-slate-500">来源类型：{sourceLabel(detail.source_kind, detail.trust_tier)}</div>
          {(detail.links ?? []).length === 0 ? <div className="text-slate-400">暂无关联关系链接</div> : null}
          {(detail.links ?? []).map((l, i) => (
            <div key={i} className="rounded border border-slate-200 p-2 font-mono dark:border-slate-800">
              {l.link_type}: {l.from_revision_id.slice(0, 8)} → {l.to_revision_id.slice(0, 8)}
            </div>
          ))}
        </div>
      ) : null}

      {onAction && !readOnly && !detail.erased ? (
        <div className="flex flex-wrap gap-2 border-t border-slate-200 pt-3 dark:border-slate-800">
          {isFact ? (
            <button type="button" className="btn-primary text-xs" onClick={() => onAction('correct')}>纠正这条记忆</button>
          ) : null}
          <button type="button" className="btn-secondary text-xs text-rose-600 hover:bg-rose-50 dark:text-rose-400" onClick={() => onAction('erase')}>
            {detail.kind === 'episode' ? '遗忘/擦除原文…' : '撤回这条事实…'}
          </button>
        </div>
      ) : null}
    </div>
  );
}

export function DetailDrawer({
  target,
  readOnly,
  onClose,
  onChanged,
}: {
  target: DetailTarget;
  readOnly?: boolean;
  onClose: () => void;
  onChanged: () => void;
}) {
  const [detail, setDetail] = useState<ItemDetail | null>(null);
  const [err, setErr] = useState('');
  const [tab, setTab] = useState<'source' | 'history' | 'links'>('source');
  const [modal, setModal] = useState<'correct' | 'erase' | null>(null);
  const [inputText, setInputText] = useState('');
  const [reason, setReason] = useState('');
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    setDetail(null);
    setErr('');
    setTab('source');
    setModal(null);
    if (!target) return;
    let alive = true;
    fetchDetail(target.kind, target.id)
      .then((d) => { if (alive) setDetail(d); })
      .catch((e) => { if (alive) setErr(apiErrorText(e)); });
    return () => { alive = false; };
  }, [target?.kind, target?.id]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') onClose(); };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onClose]);

  if (!target) return null;

  async function submitModal() {
    if (!target || !detail || !modal) return;
    setBusy(true);
    setErr('');
    try {
      if (modal === 'correct') {
        await correctItem({
          target_kind: 'assertion',
          mode: 'correct',
          item_id: detail.id,
          reason: reason.trim() || '用户在详情页纠正',
          content: inputText,
        });
      } else {
        await eraseItem({
          item_kind: detail.kind === 'episode' ? 'episode' : detail.kind,
          item_id: detail.id,
          reason: reason.trim() || '用户在详情页操作遗忘',
          confirm: true,
        });
      }
      setModal(null);
      setInputText('');
      setReason('');
      const d = await fetchDetail(target.kind, target.id);
      setDetail(d);
      onChanged();
    } catch (e) {
      setErr(apiErrorText(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="fixed inset-0 z-40 flex justify-end bg-slate-900/30" onClick={onClose} data-testid="detail-backdrop">
      <aside
        className="h-full w-full max-w-xl overflow-y-auto bg-white p-5 shadow-drawer dark:bg-slate-900"
        onClick={(e) => e.stopPropagation()}
        aria-label="记忆详情"
      >
        <div className="mb-4 flex items-center justify-between">
          <h2 className="text-base font-semibold">记忆详情与来源</h2>
          <button type="button" className="btn-secondary text-xs" onClick={onClose}>关闭 (Esc)</button>
        </div>
        {err ? <div className="mb-3 rounded-lg bg-rose-50 p-2.5 text-xs text-rose-700 dark:bg-rose-950 dark:text-rose-200">{err}</div> : null}
        {!detail && !err ? <div className="text-sm text-slate-400">加载中…</div> : null}
        {detail ? (
          <DetailDrawerView detail={detail} tab={tab} onTabChange={setTab} readOnly={readOnly} onAction={(a) => { setInputText(''); setReason(''); setModal(a); }} />
        ) : null}

        {modal ? (
          <div className="mt-4 rounded-xl border border-indigo-200 bg-indigo-50/50 p-4 dark:border-indigo-800 dark:bg-indigo-950/30">
            <div className="text-sm font-semibold">{modal === 'correct' ? '纠正这条记忆' : detail?.kind === 'episode' ? '擦除情景原文（不可恢复）' : '撤回这条事实'}</div>
            <p className="mt-1 text-xs text-slate-600 dark:text-slate-300">
              {modal === 'correct'
                ? '会记下一条新修订，旧版本仍保留在「修改历史」中供追溯；以后检索默认使用新值。'
                : detail?.kind === 'episode'
                  ? '原文内容会被立即清空并写入擦除墓碑，无法恢复。请输入一句原因确认操作。'
                  : '将这条事实标记为已撤回（不再出现在默认检索中），历史记录保留。'}
            </p>
            {modal === 'correct' ? (
              <textarea className="input mt-3" rows={3} placeholder="输入正确的记忆内容…" value={inputText} onChange={(e) => setInputText(e.target.value)} />
            ) : null}
            <input className="input mt-2" placeholder={modal === 'correct' ? '修改原因（可选）' : '操作原因（必填，如：隐私清理）'} value={reason} onChange={(e) => setReason(e.target.value)} />
            <div className="mt-3 flex gap-2">
              <button type="button" className="btn-primary text-xs" disabled={busy || (modal === 'correct' ? !inputText.trim() : !reason.trim())} onClick={submitModal}>
                {busy ? '处理中…' : '确认执行'}
              </button>
              <button type="button" className="btn-secondary text-xs" onClick={() => setModal(null)}>取消</button>
            </div>
          </div>
        ) : null}
      </aside>
    </div>
  );
}
