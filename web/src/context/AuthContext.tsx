import React, {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useRef,
  useState,
} from 'react';
import { ApiError, apiFetch, invalidateCache, setCsrfToken, setUnauthorizedHandler } from '../lib/api';
import type { AuthSession } from '../lib/types';

export interface ToastItem {
  id: number;
  kind: 'success' | 'danger' | 'info';
  message: string;
}

interface AuthContextValue {
  session: AuthSession | null;
  loading: boolean;
  /** Set when the session could not be refreshed for a non-401 reason. */
  authError: string;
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
  const [authError, setAuthError] = useState('');
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const toastTimers = useRef<Set<number>>(new Set());

  const setSession = useCallback((next: AuthSession | null) => {
    setSessionState(next);
    setAuthError('');
    setCsrfToken(next?.csrf ?? '');
  }, []);

  // Clear pending toast timers on unmount so they cannot fire on a dead tree.
  useEffect(() => {
    const timers = toastTimers.current;
    return () => {
      for (const timer of timers) window.clearTimeout(timer);
      timers.clear();
    };
  }, []);

  const notify = useCallback((message: string, kind: ToastItem['kind'] = 'success') => {
    const id = toastSeq++;
    setToasts((prev) => [...prev.slice(-3), { id, kind, message }]);
    const timer = window.setTimeout(() => {
      toastTimers.current.delete(timer);
      setToasts((prev) => prev.filter((item) => item.id !== id));
    }, 3400);
    toastTimers.current.add(timer);
  }, []);

  const refreshSession = useCallback(async () => {
    try {
      const data = await apiFetch<AuthSession>('/api/admin/me', { skipAuthRedirect: true });
      setSession(data);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        // Only an explicit unauthorized response clears the session.
        invalidateCache();
        setSession(null);
      } else {
        // Network/timeout/5xx: keep any existing session and surface a retry.
        setAuthError(err instanceof Error ? err.message : '无法连接服务器，请稍后重试');
      }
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
    } catch {
      // Logout must always complete locally even if the request fails.
    } finally {
      invalidateCache();
      setSession(null);
    }
  }, [setSession]);

  const logoutAll = useCallback(async () => {
    try {
      await apiFetch('/api/admin/logout-all', { method: 'POST' });
    } catch {
      // Logout must always complete locally even if the request fails.
    } finally {
      invalidateCache();
      setSession(null);
    }
  }, [setSession]);

  return (
    <AuthContext.Provider
      value={{
        session,
        loading,
        authError,
        setSession,
        refreshSession,
        logout,
        logoutAll,
        toasts,
        notify,
      }}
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
