import { FormEvent, useEffect, useState } from 'react';
import { Navigate, useLocation, useNavigate } from 'react-router-dom';
import { BrandIcon } from '../components/BrandIcon';
import { CapWidget } from '../components/CapWidget';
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
  const [capResetSeq, setCapResetSeq] = useState(0);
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
        if (cfg.cap_enabled) {
          setNeedCaptcha(true);
          // If the user navigated here client-side after logout from an
          // authenticated page (which intentionally omits the CSP nonce),
          // reload once to obtain a fresh nonce-bearing document for Cap.
          if (cfg.cap_configured && !window.CAP_SCRIPT_NONCE) {
            const guardKey = 'rform_cap_nonce_reloaded';
            if (!sessionStorage.getItem(guardKey)) {
              sessionStorage.setItem(guardKey, '1');
              window.location.reload();
              return;
            }
          } else {
            sessionStorage.removeItem('rform_cap_nonce_reloaded');
          }
        }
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
  const capEndpoint = loginConfig?.cap_endpoint?.trim() ?? '';
  const capConfigured = Boolean(loginConfig ? loginConfig.cap_configured && capEndpoint : true);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setError('');
    if (capRequired && !challengeToken.trim()) {
      setError('请先完成 Cap 人机验证');
      return;
    }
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
      // Clear login-only Cap CSP nonce globals immediately upon entering the
      // authenticated admin session so they do not linger in `window`.
      delete window.CAP_SCRIPT_NONCE;
      delete window.CAP_CSS_NONCE;
      sessionStorage.removeItem('rform_cap_nonce_reloaded');
      setSession(data);
      const dest = safeAdminRedirect((location.state as { from?: unknown } | null)?.from);
      navigate(dest, { replace: true });
    } catch (err) {
      if (capRequired) {
        // Cap tokens are single-use; reset the widget so the admin can re-verify cleanly.
        setChallengeToken('');
        setCapResetSeq((seq) => seq + 1);
      }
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
              管理员登录 Cap 已开启，但服务端 Cap 配置异常（详情请查看服务端日志）。可通过环境变量{' '}
              <code>ADMIN_LOGIN_CAP_ENABLED=false</code> 或运行{' '}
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
          {capRequired && capConfigured && capEndpoint && (
            <div className="field">
              <label>人机验证</label>
              <CapWidget
                apiEndpoint={capEndpoint}
                resetSeq={capResetSeq}
                onVerify={(token) => {
                  setChallengeToken(token);
                  setError('');
                }}
                onReset={() => setChallengeToken('')}
                onError={(msg) => {
                  setChallengeToken('');
                  setError(`Cap 验证失败：${msg}`);
                }}
              />
            </div>
          )}
          <button
            type="submit"
            className="btn btn-primary btn-block"
            disabled={submitting || (capRequired && (!capConfigured || !challengeToken))}
          >
            {submitting ? '正在登录...' : '登录'}
          </button>
        </form>
      </div>
    </div>
  );
}
