import { FormEvent, useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { KeyRound, LogOut } from 'lucide-react';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch } from '../lib/api';
import { formatTime } from '../lib/format';
import type { ApiTokenRecord, ApiTokensResponse } from '../lib/types';

export function AccountPage() {
  const { session, setSession, logoutAll, notify } = useAuth();
  const navigate = useNavigate();

  const [currentPassword, setCurrentPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');


  const [tokens, setTokens] = useState<ApiTokenRecord[]>([]);
  const [tokenName, setTokenName] = useState('');
  const [tokenScopes, setTokenScopes] = useState<string[]>(['results:read', 'results:admin_fields']);
  const [newToken, setNewToken] = useState('');
  const [tokenBusy, setTokenBusy] = useState(false);
  const [tokenError, setTokenError] = useState('');

  const loadTokens = async () => {
    try {
      const res = await apiFetch<ApiTokensResponse>('/api/admin/tokens');
      setTokens(res.tokens);
    } catch (err) {
      setTokenError(err instanceof ApiError ? err.message : '读取 Token 失败');
    }
  };

  useEffect(() => {
    void loadTokens();
  }, []);

  const handleCreateToken = async (e: FormEvent) => {
    e.preventDefault();
    setTokenError('');
    setTokenBusy(true);
    try {
      const res = await apiFetch<{ token: string; record: ApiTokenRecord }>('/api/admin/tokens', {
        method: 'POST',
        body: { name: tokenName, scopes: tokenScopes, expires_days: 90 },
      });
      setNewToken(res.token);
      setTokenName('');
      await loadTokens();
      notify('Token 已创建，仅显示这一次');
    } catch (err) {
      setTokenError(err instanceof ApiError ? err.message : '创建 Token 失败');
    } finally {
      setTokenBusy(false);
    }
  };

  const handleRevokeToken = async (id: string) => {
    if (!window.confirm('确定吊销这个 API Token？外部客户端将立即失去访问权限。')) return;
    try {
      await apiFetch(`/api/admin/tokens/${id}`, { method: 'DELETE' });
      await loadTokens();
      notify('Token 已吊销');
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '吊销 Token 失败', 'danger');
    }
  };

  const handlePasswordSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setError('');
    setSaving(true);
    try {
      const res = await apiFetch<{ ok: boolean; active_sessions: number }>(
        '/api/admin/account/password',
        {
          method: 'POST',
          body: {
            current_password: currentPassword,
            new_password: newPassword,
            confirm_password: confirmPassword,
          },
        }
      );
      setCurrentPassword('');
      setNewPassword('');
      setConfirmPassword('');
      if (session) {
        setSession({ ...session, active_sessions: res.active_sessions });
      }
      notify('密码已更新，其他设备会话已吊销');
    } catch (err) {
      setError(err instanceof ApiError ? err.message : '修改密码失败');
    } finally {
      setSaving(false);
    }
  };

  const handleLogoutAll = async () => {
    if (!window.confirm('确定注销所有设备上的管理员会话？当前页面也会退出登录。')) {
      return;
    }
    await logoutAll();
    navigate('/admin/login', { replace: true });
  };

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <h1 className="page-title">账号与安全</h1>
          <p className="page-subtitle">管理当前管理员密码与活跃会话</p>
        </div>
      </div>

      <section className="card">
        <div className="card-header">
          <div>
            <h2 className="card-title">当前会话</h2>
            <p className="card-desc">
              账号：{session?.admin.email} · 活跃会话数：{session?.active_sessions ?? 1}
            </p>
          </div>
          <button type="button" className="btn btn-danger" onClick={() => void handleLogoutAll()}>
            <LogOut size={14} />
            <span>注销所有设备</span>
          </button>
        </div>
      </section>

      <section className="card">
        <div className="card-header">
          <div>
            <h2 className="card-title">修改密码</h2>
            <p className="card-desc">新密码至少 12 位；修改成功后将自动吊销其他设备会话</p>
          </div>
        </div>
        <div className="card-body">
          <form className="form-stack" onSubmit={handlePasswordSubmit}>
            {error && <div className="alert alert-danger">{error}</div>}
            <div className="form-grid">
              <div className="field field-full">
                <label htmlFor="cur-pw">当前密码</label>
                <input
                  id="cur-pw"
                  type="password"
                  className="input"
                  required
                  autoComplete="current-password"
                  value={currentPassword}
                  onChange={(e) => setCurrentPassword(e.target.value)}
                />
              </div>
              <div className="field">
                <label htmlFor="new-pw">新密码（至少 12 位）</label>
                <input
                  id="new-pw"
                  type="password"
                  className="input"
                  required
                  minLength={12}
                  autoComplete="new-password"
                  value={newPassword}
                  onChange={(e) => setNewPassword(e.target.value)}
                />
              </div>
              <div className="field">
                <label htmlFor="confirm-pw">确认新密码</label>
                <input
                  id="confirm-pw"
                  type="password"
                  className="input"
                  required
                  minLength={12}
                  autoComplete="new-password"
                  value={confirmPassword}
                  onChange={(e) => setConfirmPassword(e.target.value)}
                />
              </div>
            </div>
            <div>
              <button type="submit" className="btn btn-primary" disabled={saving}>
                <KeyRound size={14} />
                <span>{saving ? '更新中...' : '更新密码'}</span>
              </button>
            </div>
          </form>
        </div>
      </section>

      <section className="card">
        <div className="card-header">
          <div>
            <h2 className="card-title">外部 API Token</h2>
            <p className="card-desc">
              用于默认管理面板之外的只读结果 API。Token 只显示一次，不随浏览器 Session 发送。
            </p>
          </div>
        </div>
        <div className="card-body form-stack">
          {tokenError && <div className="alert alert-danger">{tokenError}</div>}
          {newToken && (
            <div className="alert alert-success">
              <div>新 Token（仅显示一次）：</div>
              <pre className="code-block">{newToken}</pre>
            </div>
          )}
          <form className="form-stack" onSubmit={handleCreateToken}>
            <div className="form-grid">
              <div className="field">
                <label htmlFor="token-name">名称</label>
                <input
                  id="token-name"
                  className="input"
                  required
                  value={tokenName}
                  placeholder="例如：外部公开结果"
                  onChange={(e) => setTokenName(e.target.value)}
                />
              </div>
              <div className="field">
                <label>权限</label>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={tokenScopes.includes('results:read')}
                    onChange={(e) =>
                      setTokenScopes((prev) =>
                        e.target.checked
                          ? [...new Set([...prev, 'results:read'])]
                          : prev.filter((s) => s !== 'results:read')
                      )
                    }
                  />
                  <span>读取全部状态（results:read）</span>
                </label>
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={tokenScopes.includes('results:admin_fields')}
                    onChange={(e) =>
                      setTokenScopes((prev) =>
                        e.target.checked
                          ? [...new Set([...prev, 'results:admin_fields'])]
                          : prev.filter((s) => s !== 'results:admin_fields')
                      )
                    }
                  />
                  <span>读取管理员字段（results:admin_fields）</span>
                </label>
              </div>
            </div>
            <div>
              <button type="submit" className="btn btn-primary" disabled={tokenBusy}>
                {tokenBusy ? '创建中...' : '创建 Token'}
              </button>
            </div>
          </form>

          <div className="table-wrap">
            <table>
              <thead><tr><th>名称</th><th>权限</th><th>创建</th><th>最近使用</th><th>状态</th><th></th></tr></thead>
              <tbody>
                {tokens.map((token) => (
                  <tr key={token.id}>
                    <td>{token.name}</td>
                    <td className="mono">{token.scopes.join(', ')}</td>
                    <td className="muted">{formatTime(token.created_at)}</td>
                    <td className="muted">{formatTime(token.last_used_at)}</td>
                    <td>{token.revoked ? '已吊销' : token.expires_at ? `到期 ${formatTime(token.expires_at)}` : '有效'}</td>
                    <td>
                      {!token.revoked && (
                        <button type="button" className="btn btn-sm btn-danger" onClick={() => void handleRevokeToken(token.id)}>
                          吊销
                        </button>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      </section>
      </div>
  );
}
