import { create } from 'zustand';
import type { MetaResponse } from '../api/types';

const TOKEN_KEY = 'memtrace.console.token';

function readInitialToken(): string | null {
  try {
    return window.sessionStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

function writeStoredToken(token: string | null) {
  try {
    if (token) window.sessionStorage.setItem(TOKEN_KEY, token);
    else window.sessionStorage.removeItem(TOKEN_KEY);
  } catch {
    // Ignore storage access errors (private browsing etc.); memory token still works.
  }
}

interface AuthState {
  token: string | null;
  rememberInTab: boolean;
  meta: MetaResponse | null;
  expiredNotice: string | null;
  login: (token: string, meta: MetaResponse, rememberInTab: boolean) => void;
  setMeta: (meta: MetaResponse) => void;
  logout: () => void;
  handleUnauthorized: () => void;
}

export const useAuthStore = create<AuthState>((set) => ({
  token: readInitialToken(),
  rememberInTab: false,
  meta: null,
  expiredNotice: null,
  login: (token, meta, rememberInTab) => {
    writeStoredToken(rememberInTab ? token : null);
    set({ token, meta, rememberInTab, expiredNotice: null });
  },
  setMeta: (meta) => set({ meta }),
  logout: () => {
    writeStoredToken(null);
    set({ token: null, meta: null, expiredNotice: null, rememberInTab: false });
  },
  handleUnauthorized: () =>
    set((state) => {
      if (!state.token) return state;
      writeStoredToken(null);
      return {
        token: null,
        meta: null,
        rememberInTab: false,
        expiredNotice: '登录凭证已失效或已过期，请重新登录。当前页面地址已保留，重新登录后将回到原页面。',
      };
    }),
}));
