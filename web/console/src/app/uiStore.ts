import { create } from 'zustand';

export type WorkMode = 'debug' | 'govern' | 'ops';
export type ThemeMode = 'light' | 'dark' | 'auto';

const THEME_KEY = 'memtrace.console.theme';

function initialTheme(): ThemeMode {
  try {
    const v = window.localStorage.getItem(THEME_KEY);
    if (v === 'light' || v === 'dark' || v === 'auto') return v;
  } catch {
    // ignore
  }
  return 'auto';
}

function applyThemeClass(theme: ThemeMode) {
  const dark = theme === 'dark' || (theme === 'auto' && window.matchMedia?.('(prefers-color-scheme: dark)').matches);
  document.documentElement.classList.toggle('dark', dark);
}

interface UiState {
  mode: WorkMode;
  theme: ThemeMode;
  selectedBranchBySpace: Record<string, string | undefined>;
  setMode: (m: WorkMode) => void;
  setTheme: (t: ThemeMode) => void;
  setSpaceBranch: (spaceId: string, branchId: string | undefined) => void;
}

export const useUiStore = create<UiState>((set) => ({
  mode: 'debug',
  theme: initialTheme(),
  selectedBranchBySpace: {},
  setMode: (mode) => set({ mode }),
  setTheme: (theme) => {
    try {
      window.localStorage.setItem(THEME_KEY, theme);
    } catch {
      // ignore
    }
    applyThemeClass(theme);
    set({ theme });
  },
  setSpaceBranch: (spaceId, branchId) => set((s) => ({ selectedBranchBySpace: { ...s.selectedBranchBySpace, [spaceId]: branchId } })),
}));

export function initThemeListener() {
  applyThemeClass(useUiStore.getState().theme);
  window.matchMedia?.('(prefers-color-scheme: dark)').addEventListener('change', () => {
    if (useUiStore.getState().theme === 'auto') applyThemeClass('auto');
  });
}
