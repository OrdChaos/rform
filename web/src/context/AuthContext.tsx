import React, { createContext, useCallback, useContext, useEffect, useState } from 'react';
import { apiFetch, invalidateCache, setCsrfToken, setUnauthorizedHandler } from '../lib/api';
import type { AuthSession } from '../lib/types';

export interface ToastItem {
  id: number;
  kind: 'success' | 'danger' | 'info';
  message: string;
}

interface AuthContextValue {
  session: AuthSession | null;
  loading: boolean;
  setSession: (s: AuthSession | null) => void;
  refreshSession: () => Promise<void>;
  logout: () => Promise<void>;
  logoutAll: () => Promise<void>;
  toasts: ToastItem[];
  notify: (message: string, kind?: ToastItem['kind']) => void;
}

const AuthContext = createContext<AuthContextValue | null>(null);

let toastSeq = 1;

export function AuthProvider({ children }: { children: React.ReactNode }) {
  const [session, setSessionState] = useState<AuthSession | null>(null);
  const [loading, setLoading] = useState(true);
  const [toasts, setToasts] = useState<ToastItem[]>([]);

  const setSession = useCallback((next: AuthSession | null) => {
    setSessionState(next);
    setCsrfToken(next?.csrf ?? '');
  }, []);

  const notify = useCallback((message: string, kind: ToastItem['kind'] = 'success') => {
    const id = toastSeq++;
    setToasts((prev) => [...prev.slice(-3), { id, kind, message }]);
    window.setTimeout(() => {
      setToasts((prev) => prev.filter((item) => item.id !== id));
    }, 3400);
  }, []);

  const refreshSession = useCallback(async () => {
    try {
      const data = await apiFetch<AuthSession>('/api/admin/me', { skipAuthRedirect: true });
      setSession(data);
    } catch {
      setSession(null);
    } finally {
      setLoading(false);
    }
  }, [setSession]);

  useEffect(() => {
    setUnauthorizedHandler(() => {
      setSession(null);
    });
    void refreshSession();
  }, [refreshSession, setSession]);

  const logout = useCallback(async () => {
    try {
      await apiFetch('/api/admin/logout', { method: 'POST' });
    } finally {
      invalidateCache();
      setSession(null);
    }
  }, [setSession]);

  const logoutAll = useCallback(async () => {
    try {
      await apiFetch('/api/admin/logout-all', { method: 'POST' });
    } finally {
      invalidateCache();
      setSession(null);
    }
  }, [setSession]);

  return (
    <AuthContext.Provider
      value={{ session, loading, setSession, refreshSession, logout, logoutAll, toasts, notify }}
    >
      {children}
    </AuthContext.Provider>
  );
}

export function useAuth(): AuthContextValue {
  const ctx = useContext(AuthContext);
  if (!ctx) {
    throw new Error('useAuth must be used inside AuthProvider');
  }
  return ctx;
}
