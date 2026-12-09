import { FormEvent, useState } from 'react';
import { Navigate, useLocation, useNavigate } from 'react-router-dom';
import { BrandIcon } from '../components/BrandIcon';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch } from '../lib/api';
import { safeAdminRedirect } from '../lib/format';
import type { AuthSession } from '../lib/types';

export function LoginPage() {
  const { session, setSession } = useAuth();
  const navigate = useNavigate();
  const location = useLocation();
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [error, setError] = useState('');
  const [submitting, setSubmitting] = useState(false);

  if (session) {
    const dest = safeAdminRedirect((location.state as { from?: unknown } | null)?.from);
    return <Navigate to={dest} replace />;
  }

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setError('');
    setSubmitting(true);
    try {
      const data = await apiFetch<AuthSession>('/api/admin/login', {
        method: 'POST',
        body: { email, password },
        skipAuthRedirect: true,
      });
      setSession(data);
      const dest = safeAdminRedirect((location.state as { from?: unknown } | null)?.from);
      navigate(dest, { replace: true });
    } catch (err) {
      setError(err instanceof ApiError ? err.message : '登录失败，请稍后重试');
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="auth-shell">
      <div className="auth-card">
        <div className="auth-header">
          <div className="brand-link">
            <BrandIcon />
            <span>rform</span>
          </div>
          <h1 className="auth-title">管理员登录</h1>
          <p className="auth-sub">登录以管理表单配置、提交记录与异步队列</p>
        </div>

        <form className="form-stack" onSubmit={handleSubmit}>
          {error && <div className="alert alert-danger">{error}</div>}
          <div className="field">
            <label htmlFor="login-email">管理员邮箱</label>
            <input
              id="login-email"
              type="email"
              className="input"
              required
              autoComplete="username"
              autoFocus
              value={email}
              onChange={(e) => setEmail(e.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="login-password">密码</label>
            <input
              id="login-password"
              type="password"
              className="input"
              required
              autoComplete="current-password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          </div>
          <button type="submit" className="btn btn-primary btn-block" disabled={submitting}>
            {submitting ? '正在登录...' : '登录'}
          </button>
        </form>
      </div>
    </div>
  );
}
