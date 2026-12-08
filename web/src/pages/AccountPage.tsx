import { FormEvent, useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Check, Copy, KeyRound, LogOut, Plus, X } from 'lucide-react';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch } from '../lib/api';
import { copyToClipboard, formatTime } from '../lib/format';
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
  const [tokensLoading, setTokensLoading] = useState(true);
  const [tokenName, setTokenName] = useState('');
  const [tokenScopes, setTokenScopes] = useState<string[]>(['results:read']);
  const [expiresDays, setExpiresDays] = useState<string>('90');
  const [newToken, setNewToken] = useState('');
  const [tokenCopied, setTokenCopied] = useState(false);
  const [tokenBusy, setTokenBusy] = useState(false);
  const [revokingId, setRevokingId] = useState('');
  const [tokenError, setTokenError] = useState('');

  const loadTokens = async () => {
    try {
      const res = await apiFetch<ApiTokensResponse>('/api/admin/tokens');
      setTokens(res.tokens);
    } catch (err) {
      setTokenError(err instanceof ApiError ? err.message : '读取 Token 失败');
    } finally {
      setTokensLoading(false);
    }
  };

  useEffect(() => {
    void loadTokens();
  }, []);

  const toggleReadScope = (checked: boolean) => {
    if (checked) {
      setTokenScopes((prev) => Array.from(new Set([...prev, 'results:read'])));
    } else {
      // `results:admin_fields` requires `results:read`, so uncheck both together.
      setTokenScopes([]);
    }
  };

  const toggleAdminFieldsScope = (checked: boolean) => {
    if (checked) {
      setTokenScopes(['results:read', 'results:admin_fields']);
    } else {
      setTokenScopes((prev) => prev.filter((s) => s !== 'results:admin_fields'));
    }
  };

  const handleCreateToken = async (e: FormEvent) => {
    e.preventDefault();
    setTokenError('');
    setTokenBusy(true);
    try {
      const parsedDays = expiresDays === '' ? null : Number(expiresDays);
      const res = await apiFetch<{ token: string; record: ApiTokenRecord }>('/api/admin/tokens', {
        method: 'POST',
        body: {
          name: tokenName,
          scopes: tokenScopes.length > 0 ? tokenScopes : ['results:read'],
          expires_days: parsedDays,
        },
      });
      setNewToken(res.token);
      setTokenCopied(false);
      setTokenName('');
      await loadTokens();
      notify('Token 已创建，仅显示这一次');
    } catch (err) {
      setTokenError(err instanceof ApiError ? err.message : '创建 Token 失败');
    } finally {
      setTokenBusy(false);
    }
  };

  const handleCopyNewToken = async () => {
    if (!newToken) return;
    if (await copyToClipboard(newToken)) {
      setTokenCopied(true);
      notify('Token 已复制到剪贴板');
      window.setTimeout(() => setTokenCopied(false), 1800);
    }
  };

  const handleRevokeToken = async (id: string) => {
    if (!window.confirm('确定吊销这个 API Token？外部客户端将立即失去访问权限。')) return;
    setRevokingId(id);
    try {
      await apiFetch(`/api/admin/tokens/${id}`, { method: 'DELETE' });
      await loadTokens();
      notify('Token 已吊销');
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '吊销 Token 失败', 'danger');
    } finally {
      setRevokingId('');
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
          <p className="page-subtitle">管理当前管理员密码、活跃会话与外部只读 API Token</p>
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
            <p className="card-desc">
              新密码至少 12 位；修改成功后将自动吊销其他浏览器会话（不影响下方外部 API Token，如有泄露请单独吊销）
            </p>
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
              用于外部站点/脚本调用只读结果 API（<code>GET /api/forms/&#123;slug&#125;/results</code>）。明文 Token 仅在创建时显示一次。
            </p>
          </div>
        </div>
        <div className="card-body form-stack">
          {tokenError && <div className="alert alert-danger">{tokenError}</div>}
          {newToken && (
            <div className="token-reveal">
              <div className="token-reveal-head">
                <strong>新 Token 已生成（仅显示一次，请立即保存）</strong>
                <div className="row-actions">
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => void handleCopyNewToken()}
                  >
                    {tokenCopied ? <Check size={13} /> : <Copy size={13} />}
                    <span>{tokenCopied ? '已复制' : '复制 Token'}</span>
                  </button>
                  <button
                    type="button"
                    className="btn btn-icon btn-ghost"
                    aria-label="关闭提示"
                    onClick={() => setNewToken('')}
                  >
                    <X size={14} />
                  </button>
                </div>
              </div>
              <pre className="code-block">{newToken}</pre>
            </div>
          )}

          <form className="form-stack" onSubmit={handleCreateToken}>
            <div className="form-grid">
              <div className="field">
                <label htmlFor="token-name">Token 名称</label>
                <input
                  id="token-name"
                  className="input"
                  required
                  maxLength={100}
                  value={tokenName}
                  placeholder="例如：官网展示墙 / 内部同步脚本"
                  onChange={(e) => setTokenName(e.target.value)}
                />
              </div>
              <div className="field">
                <label htmlFor="token-expires">有效期</label>
                <select
                  id="token-expires"
                  className="select"
                  value={expiresDays}
                  onChange={(e) => setExpiresDays(e.target.value)}
                >
                  <option value="30">30 天</option>
                  <option value="90">90 天（推荐）</option>
                  <option value="365">365 天</option>
                  <option value="">永不过期</option>
                </select>
              </div>
              <div className="field field-full">
                <label>权限范围</label>
                <div className="filter-controls">
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={tokenScopes.includes('results:read')}
                      onChange={(e) => toggleReadScope(e.target.checked)}
                    />
                    <span>读取全部状态（<code>results:read</code>）</span>
                  </label>
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={tokenScopes.includes('results:admin_fields')}
                      onChange={(e) => toggleAdminFieldsScope(e.target.checked)}
                    />
                    <span>读取管理员字段（<code>results:admin_fields</code>）</span>
                  </label>
                </div>
              </div>
            </div>
            <div>
              <button
                type="submit"
                className="btn btn-primary"
                disabled={tokenBusy || tokenScopes.length === 0}
              >
                <Plus size={14} />
                <span>{tokenBusy ? '创建中...' : '创建 Token'}</span>
              </button>
            </div>
          </form>
        </div>

        {tokensLoading ? (
          <div className="skeleton-stack">
            <div className="skeleton-bar skeleton-bar-mid" />
          </div>
        ) : tokens.length === 0 ? (
          <div className="empty-state">
            <p className="empty-title">暂无外部 API Token</p>
            <p className="empty-desc">如需在外部服务读取非公开状态或管理员字段，可在此创建专用只读 Token。</p>
          </div>
        ) : (
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>名称</th>
                  <th>权限</th>
                  <th>创建时间</th>
                  <th>最近使用</th>
                  <th>状态</th>
                  <th className="col-actions">操作</th>
                </tr>
              </thead>
              <tbody>
                {tokens.map((token) => {
                  const isExpired = Boolean(token.expired);
                  return (
                    <tr key={token.id}>
                      <td className="cell-primary">{token.name}</td>
                      <td>
                        <div className="filter-controls">
                          {token.scopes.map((scope) => (
                            <span key={scope} className="badge mono">
                              {scope}
                            </span>
                          ))}
                        </div>
                      </td>
                      <td className="mono text-muted">{formatTime(token.created_at)}</td>
                      <td className="mono text-muted">{formatTime(token.last_used_at)}</td>
                      <td>
                        {token.revoked ? (
                          <span className="badge badge-danger">已吊销</span>
                        ) : isExpired ? (
                          <span className="badge badge-warn">已过期</span>
                        ) : token.expires_at ? (
                          <span className="badge badge-success" title={formatTime(token.expires_at)}>
                            有效 · 至 {formatTime(token.expires_at).slice(0, 10)}
                          </span>
                        ) : (
                          <span className="badge badge-success">永久有效</span>
                        )}
                      </td>
                      <td className="col-actions">
                        {!token.revoked && (
                          <button
                            type="button"
                            className="btn btn-sm btn-danger"
                            disabled={revokingId === token.id}
                            onClick={() => void handleRevokeToken(token.id)}
                          >
                            {revokingId === token.id ? '吊销中' : '吊销'}
                          </button>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </div>
  );
}
