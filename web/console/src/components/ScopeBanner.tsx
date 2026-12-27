import { useState } from 'react';
import { Check, Copy } from 'lucide-react';
import { useAuthStore } from '../auth/store';
import type { SpaceItem } from '../api/types';
import { SPACE_KIND_LABELS } from '../api/types';
import { Badge, Button, SimpleTooltip } from './ui';

export function ScopeBanner({
  space,
  branchLabel,
  timeSliceText,
  effectiveScopes,
  extra,
  right,
}: {
  space?: SpaceItem | null;
  branchLabel?: string;
  timeSliceText?: string;
  effectiveScopes?: string[];
  extra?: React.ReactNode;
  right?: React.ReactNode;
}) {
  const meta = useAuthStore((s) => s.meta);
  const [copied, setCopied] = useState(false);

  const copyLink = async () => {
    try {
      await navigator.clipboard.writeText(window.location.href);
      setCopied(true);
      setTimeout(() => setCopied(false), 1600);
    } catch {
      const ta = document.createElement('textarea');
      ta.value = window.location.href;
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      document.body.removeChild(ta);
      setCopied(true);
      setTimeout(() => setCopied(false), 1600);
    }
  };

  return (
    <div className="mb-3 flex flex-wrap items-center justify-between gap-2 rounded-md border border-slate-200 bg-slate-50/90 px-3 py-2 text-xs dark:border-slate-800 dark:bg-slate-900/80">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-slate-700 dark:text-slate-300">
        <span className="font-medium text-slate-500 dark:text-slate-400">作用域</span>
        <span className="font-semibold text-slate-900 dark:text-slate-100">
          {space ? `${space.owner_principal_id} · ${SPACE_KIND_LABELS[space.space_kind] ?? space.space_kind}` : '未选择空间'}
        </span>
        {space && (
          <SimpleTooltip content={`space_id: ${space.space_id}`}>
            <span className="font-mono text-[11px] text-slate-500">#{space.space_id.slice(0, 8)}</span>
          </SimpleTooltip>
        )}
        {branchLabel && (
          <span>
            分支 <span className="font-mono font-medium text-blue-700 dark:text-blue-300">{branchLabel}</span>
          </span>
        )}
        {timeSliceText && <Badge tone="purple">{timeSliceText}</Badge>}
        {meta?.auth.principal_id && (
          <span>
            身份 <span className="font-mono text-slate-800 dark:text-slate-200">{meta.auth.principal_id}</span>
          </span>
        )}
        {effectiveScopes && effectiveScopes.length > 0 && (
          <SimpleTooltip content={effectiveScopes.join(', ')}>
            <span className="text-slate-500">有效权限: {effectiveScopes.map((s) => s.replace('memory:', '')).join(', ')}</span>
          </SimpleTooltip>
        )}
        {extra}
      </div>
      <div className="flex items-center gap-2">
        {right}
        <Button size="sm" variant="ghost" onClick={copyLink} title="复制包含当前筛选与时间参数的 URL 深链">
          {copied ? <Check className="h-3.5 w-3.5 text-emerald-600" /> : <Copy className="h-3.5 w-3.5" />}
          {copied ? '已复制' : '复制深链'}
        </Button>
      </div>
    </div>
  );
}
