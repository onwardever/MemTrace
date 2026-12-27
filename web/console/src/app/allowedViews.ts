export type ConsoleViewId =
  | 'overview'
  | 'lab'
  | 'episodes'
  | 'assertions'
  | 'procedures'
  | 'blocks'
  | 'jobs'
  | 'proposals';

export const ALL_CONSOLE_VIEWS: ConsoleViewId[] = [
  'overview',
  'lab',
  'episodes',
  'assertions',
  'procedures',
  'blocks',
  'jobs',
  'proposals',
];

export interface HostConsoleOptions {
  allowedViews?: string[];
  chrome?: {
    navigation?: boolean;
    modeSwitcher?: boolean;
    createSpace?: boolean;
  };
}

declare global {
  interface Window {
    __MEMTRACE_CONSOLE_OPTIONS__?: HostConsoleOptions;
  }
}

export function getHostOptions(): HostConsoleOptions {
  if (typeof window !== 'undefined' && window.__MEMTRACE_CONSOLE_OPTIONS__) return window.__MEMTRACE_CONSOLE_OPTIONS__;
  return {};
}

export function filterAllowedViews(all: readonly ConsoleViewId[], allowed?: readonly string[]): ConsoleViewId[] {
  if (!allowed) return [...all];
  const set = new Set(allowed);
  return all.filter((v) => set.has(v));
}

export function resolveViewForPath(view: string, allowed: readonly ConsoleViewId[]): ConsoleViewId | null {
  if (allowed.length === 0) return null;
  return (allowed as readonly string[]).includes(view) ? (view as ConsoleViewId) : allowed[0];
}
