import { useEffect, useState } from 'react';
import type { ScopeName } from '../api/types';
import { ApiError } from '../api/client';
import { missingScopes, SCOPE_META } from '../lib/permissions';
import { Button, ErrorState, Modal } from './ui';

export function ConfirmDialog({
  open,
  level = 'L2',
  title,
  consequences,
  paramsPreview,
  requiredTokenScopes = [],
  currentTokenScopes = [],
  confirmKeyword,
  confirmLabel = '确认执行',
  busy = false,
  error = null,
  onConfirm,
  onClose,
}: {
  open: boolean;
  level?: 'L1' | 'L2' | 'L3';
  title: string;
  consequences: string[];
  paramsPreview?: Record<string, unknown>;
  requiredTokenScopes?: ScopeName[];
  currentTokenScopes?: string[];
  confirmKeyword?: string;
  confirmLabel?: string;
  busy?: boolean;
  error?: unknown;
  onConfirm: () => void;
  onClose: () => void;
}) {
  const [typed, setTyped] = useState('');
  useEffect(() => {
    if (open) setTyped('');
  }, [open]);

  const missing = missingScopes(currentTokenScopes, requiredTokenScopes);
  const keywordOk = !confirmKeyword || typed.trim() === confirmKeyword;
  const canSubmit = missing.length === 0 && keywordOk && !busy;

  const levelStyle =
    level === 'L3'
      ? 'border-red-300 bg-red-50 text-red-900 dark:border-red-800 dark:bg-red-950/40 dark:text-red-200'
      : level === 'L2'
        ? 'border-amber-200 bg-amber-50 text-amber-900 dark:border-amber-800 dark:bg-amber-950/30 dark:text-amber-200'
        : 'border-slate-200 bg-slate-50 text-slate-800 dark:border-slate-700 dark:bg-slate-800/50 dark:text-slate-200';

  return (
    <Modal open={open} onClose={busy ? () => {} : onClose} title={`${level === 'L3' ? '高风险确认' : level === 'L2' ? '操作确认' : '确认'} · ${title}`}>
      <div className="space-y-3">
        <div className={`rounded-md border p-3 text-xs leading-relaxed ${levelStyle}`}>
          <div className="mb-1 font-semibold">
            {level === 'L3' ? '该操作具有高影响或不可逆后果，请仔细核对以下行为：' : '引擎将执行以下具体行为（非原地改行 / 非 SQL 修改）：'}
          </div>
          <ul className="list-disc space-y-1 pl-4">
            {consequences.map((c, i) => (
              <li key={i}>{c}</li>
            ))}
          </ul>
        </div>

        {requiredTokenScopes.length > 0 && (
          <div className="flex flex-wrap items-center gap-1.5 text-xs text-slate-600 dark:text-slate-300">
            <span>所需 Token Scope:</span>
            {requiredTokenScopes.map((s) => (
              <span
                key={s}
                title={SCOPE_META[s]?.description}
                className={`rounded px-1.5 py-0.5 font-mono text-[11px] ${
                  currentTokenScopes.includes(s)
                    ? 'bg-emerald-100 text-emerald-800 dark:bg-emerald-900/50 dark:text-emerald-200'
                    : 'bg-red-100 text-red-800 dark:bg-red-900/50 dark:text-red-200'
                }`}
              >
                {s} {currentTokenScopes.includes(s) ? '✓' : '✗'}
              </span>
            ))}
          </div>
        )}
        {missing.length > 0 && (
          <ErrorState compact error={new Error(`当前 Token 缺少所需权限: ${missing.join(', ')}。按钮已禁用，服务端同样会拒绝无权限调用。`)} />
        )}

        {paramsPreview && (
          <div>
            <div className="mb-1 text-xs font-medium text-slate-600 dark:text-slate-300">精确调用参数预览</div>
            <pre className="mono-block max-h-44 overflow-auto">{JSON.stringify(paramsPreview, null, 2)}</pre>
          </div>
        )}

        {confirmKeyword && (
          <div>
            <label className="field-label" htmlFor="confirm-keyword-input">
              为防止误操作，请输入确认口令：<span className="font-mono font-bold select-all">{confirmKeyword}</span>
            </label>
            <input
              id="confirm-keyword-input"
              type="text"
              autoComplete="off"
              value={typed}
              onChange={(e) => setTyped(e.target.value)}
              className="w-full rounded-md border border-slate-300 bg-white px-3 py-2 font-mono text-sm dark:border-slate-700 dark:bg-slate-800"
              placeholder={confirmKeyword}
            />
          </div>
        )}

        {error !== null && error !== undefined && <ErrorState compact error={error} />}

        <div className="flex items-center justify-end gap-2 pt-1">
          <Button variant="ghost" onClick={onClose} disabled={busy}>
            取消
          </Button>
          <Button variant={level === 'L3' ? 'danger' : 'primary'} onClick={onConfirm} disabled={!canSubmit} loading={busy}>
            {confirmLabel}
          </Button>
        </div>
        {error instanceof ApiError && error.code === 'MTX-LEGAL-HOLD' && (
          <p className="text-xs text-red-700 dark:text-red-300">后端已因法律保留（legal_hold）拒绝本次擦除，数据未被修改。</p>
        )}
      </div>
    </Modal>
  );
}
