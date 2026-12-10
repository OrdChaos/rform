import { FormEvent, useEffect, useState } from 'react';
import { Navigate, useLocation, useNavigate } from 'react-router-dom';
import { BrandIcon } from '../components/BrandIcon';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch } from '../lib/api';
import { safeAdminRedirect } from '../lib/format';
import type { AuthSession, LoginConfigResponse } from '../lib/types';

export function LoginPage() {
  const { session, setSession } = useAuth();
  const navigate = useNavigate();
  const location = useLocation();
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [challengeToken, setChallengeToken] = useState('');
  const [loginConfig, setLoginConfig] = useState<LoginConfigResponse | null>(null);
  const [needCaptcha, setNeedCaptcha] = useState(false);
  const [error, setError] = useState('');
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    let active = true;
    apiFetch<LoginConfigResponse>('/api/admin/login-config', { skipAuthRedirect: true })
      .then((cfg) => {
        if (!active) return;
        setLoginConfig(cfg);
        if (cfg.cap_enabled) setNeedCaptcha(true);
      })
      .catch(() => {
        // Non-fatal: login endpoint still enforces server-side Cap policy.
      });
    return () => {
      active = false;
    };
  }, []);

  if (session) {
    const dest = safeAdminRedirect((location.state as { from?: unknown } | null)?.from);
    return <Navigate to={dest} replace />;
  }

  const capRequired = Boolean(loginConfig?.cap_enabled || needCaptcha);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setError('');
    setSubmitting(true);
    try {
      const payload: Record<string, string> = { email, password };
      if (challengeToken.trim()) {
        payload.challenge_token = challengeToken.trim();
      }
      const data = await apiFetch<AuthSession>('/api/admin/login', {
        method: 'POST',
        body: payload,
        skipAuthRedirect: true,
      });
      setSession(data);
      const dest = safeAdminRedirect((location.state as { from?: unknown } | null)?.from);
      navigate(dest, { replace: true });
    } catch (err) {
      if (err instanceof ApiError) {
        if (err.status === 403 || err.status === 503) {
          setNeedCaptcha(true);
        }
        setError(err.message);
      } else {
        setError('登录失败，请稍后重试');
      }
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
          {capRequired && loginConfig && !loginConfig.cap_configured && (
            <div className="alert alert-warn" role="alert">
              管理员登录 Cap 已开启，但服务端 Cap 配置异常：
              {loginConfig.cap_config_error ?? '缺少 CAP_SITEKEY / CAP_SECRET'}。
              可通过环境变量 <code>ADMIN_LOGIN_CAP_ENABLED=false</code> 或运行{' '}
              <code>rform-cli disable-login-cap</code> 紧急关闭。
            </div>
          )}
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
          {capRequired && (
            <div className="field">
              <label htmlFor="login-cap-token">Cap 验证 Token</label>
              <input
                id="login-cap-token"
                type="text"
                className="input mono"
                required
                autoComplete="off"
                placeholder="输入 Cap challenge token"
                value={challengeToken}
                onChange={(e) => setChallengeToken(e.target.value)}
              />
              <span className="field-hint">
                已启用 Cap 登录保护
                {loginConfig?.sitekey ? ` · sitekey: ${loginConfig.sitekey}` : ''}
                {loginConfig?.cap_endpoint ? ` · endpoint: ${loginConfig.cap_endpoint}` : ''}
              </span>
            </div>
          )}
          <button type="submit" className="btn btn-primary btn-block" disabled={submitting}>
            {submitting ? '正在登录...' : '登录'}
          </button>
        </form>
      </div>
    </div>
  );
}
