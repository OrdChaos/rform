import { FormEvent, useEffect, useRef, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Check, Copy, KeyRound, LogOut, Plus, ShieldCheck, X } from 'lucide-react';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, setCsrfToken } from '../lib/api';
import { copyToClipboard, formatTime } from '../lib/format';
import type {
  ApiTokenRecord,
  ApiTokensResponse,
  FormGroupListResponse,
  FormsIndexResponse,
  PasswordChangeResponse,
  SecuritySettingsResponse,
  SubmissionTokenRecord,
  SubmissionTokensResponse,
} from '../lib/types';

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
  const copyTimer = useRef<number | null>(null);
  const tokenReqRef = useRef(0);
  const tokensAbortRef = useRef<AbortController | null>(null);

  // Admin login Cap security settings
  const [secSettings, setSecSettings] = useState<SecuritySettingsResponse | null>(null);
  const [secLoading, setSecLoading] = useState(true);
  const [secSaving, setSecSaving] = useState(false);
  const [secError, setSecError] = useState('');

  // Short-lived scoped submission admin tokens (`rform_sub_*`)
  const [subTokens, setSubTokens] = useState<SubmissionTokenRecord[]>([]);
  const [subTokensLoading, setSubTokensLoading] = useState(true);
  const [subTokenName, setSubTokenName] = useState('');
  const [subScopeKind, setSubScopeKind] = useState<'form' | 'group'>('form');
  const [subFormId, setSubFormId] = useState('');
  const [subGroupId, setSubGroupId] = useState('');
  const [subScopes, setSubScopes] = useState<string[]>([
    'submissions:admin_submit',
    'submissions:admin_fields',
  ]);
  const [subTtlSeconds, setSubTtlSeconds] = useState('3600');
  const [newSubToken, setNewSubToken] = useState('');
  const [subTokenCopied, setSubTokenCopied] = useState(false);
  const [subTokenBusy, setSubTokenBusy] = useState(false);
  const [subRevokingId, setSubRevokingId] = useState('');
  const [subTokenError, setSubTokenError] = useState('');
  const [formsList, setFormsList] = useState<{ id: string; name: string; slug: string }[]>([]);
  const [groupsList, setGroupsList] = useState<{ id: string; name: string; slug: string }[]>([]);

  useEffect(() => {
    return () => {
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      tokensAbortRef.current?.abort();
    };
  }, []);

  const loadTokens = async () => {
    const reqId = ++tokenReqRef.current;
    tokensAbortRef.current?.abort();
    const controller = new AbortController();
    tokensAbortRef.current = controller;
    try {
      const res = await apiFetch<ApiTokensResponse>('/api/admin/tokens', {
        signal: controller.signal,
      });
      if (controller.signal.aborted || reqId !== tokenReqRef.current) return;
      setTokens(res.tokens);
      setTokenError('');
    } catch (err) {
      if (controller.signal.aborted || reqId !== tokenReqRef.current) return;
      setTokenError(err instanceof ApiError ? err.message : '读取 Token 失败');
    } finally {
      if (!controller.signal.aborted && reqId === tokenReqRef.current) {
        setTokensLoading(false);
      }
    }
  };

  const loadSecurityAndSubmissionTokens = async () => {
    try {
      const [sec, subRes, formsRes, groupsRes] = await Promise.all([
        apiFetch<SecuritySettingsResponse>('/api/admin/security-settings'),
        apiFetch<SubmissionTokensResponse>('/api/admin/submission-tokens'),
        apiFetch<FormsIndexResponse>('/api/admin/forms?include_grouped=true&page=1'),
        apiFetch<FormGroupListResponse>('/api/admin/form-groups?page=1'),
      ]);
      setSecSettings(sec);
      setSecError('');
      setSubTokens(subRes.tokens);
      setSubTokenError('');
      const fList = formsRes.forms.map((f) => ({ id: f.id, name: f.name, slug: f.slug }));
      const gList = groupsRes.groups.map((g) => ({ id: g.id, name: g.name, slug: g.slug }));
      setFormsList(fList);
      setGroupsList(gList);
      if (!subFormId && fList.length > 0) setSubFormId(fList[0].id);
      if (!subGroupId && gList.length > 0) setSubGroupId(gList[0].id);
    } catch (err) {
      const msg = err instanceof ApiError ? err.message : '加载安全配置失败';
      setSecError(msg);
      setSubTokenError(msg);
    } finally {
      setSecLoading(false);
      setSubTokensLoading(false);
    }
  };

  useEffect(() => {
    void loadTokens();
    void loadSecurityAndSubmissionTokens();
  }, []);

  const handleToggleLoginCap = async (nextEnabled: boolean) => {
    setSecError('');
    setSecSaving(true);
    try {
      const res = await apiFetch<SecuritySettingsResponse>('/api/admin/security-settings', {
        method: 'PUT',
        body: { admin_login_cap_enabled: nextEnabled },
      });
      setSecSettings(res);
      notify(nextEnabled ? '已开启管理员登录 Cap 验证' : '已关闭管理员登录 Cap 验证');
    } catch (err) {
      setSecError(err instanceof ApiError ? err.message : '更新登录 Cap 设置失败');
    } finally {
      setSecSaving(false);
    }
  };

  const toggleSubScope = (scope: string, checked: boolean) => {
    setSubScopes((prev) => {
      if (checked) return Array.from(new Set([...prev, scope]));
      return prev.filter((s) => s !== scope);
    });
  };

  const handleCreateSubToken = async (e: FormEvent) => {
    e.preventDefault();
    setSubTokenError('');
    setSubTokenBusy(true);
    try {
      const res = await apiFetch<{ token: string; record: SubmissionTokenRecord }>(
        '/api/admin/submission-tokens',
        {
          method: 'POST',
          body: {
            name: subTokenName,
            form_id: subScopeKind === 'form' ? subFormId : null,
            group_id: subScopeKind === 'group' ? subGroupId : null,
            scopes: subScopes.length > 0 ? subScopes : ['submissions:admin_submit'],
            ttl_seconds: Number(subTtlSeconds) || 3600,
          },
        }
      );
      setNewSubToken(res.token);
      setSubTokenCopied(false);
      setSubTokenName('');
      const refreshed = await apiFetch<SubmissionTokensResponse>('/api/admin/submission-tokens');
      setSubTokens(refreshed.tokens);
      notify('短期提交管理员凭证已创建，仅显示这一次');
    } catch (err) {
      setSubTokenError(err instanceof ApiError ? err.message : '创建短期提交凭证失败');
    } finally {
      setSubTokenBusy(false);
    }
  };

  const handleRevokeSubToken = async (id: string) => {
    if (!window.confirm('确定吊销这个短期提交管理员凭证？')) return;
    setSubRevokingId(id);
    try {
      await apiFetch(`/api/admin/submission-tokens/${encodeURIComponent(id)}`, {
        method: 'DELETE',
      });
      const refreshed = await apiFetch<SubmissionTokensResponse>('/api/admin/submission-tokens');
      setSubTokens(refreshed.tokens);
      notify('短期提交凭证已吊销');
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '吊销失败', 'danger');
    } finally {
      setSubRevokingId('');
    }
  };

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
    const parsedDays = expiresDays === '' ? null : Number(expiresDays);
    if (
      parsedDays === null &&
      !window.confirm(
        '该 Token 将永不过期。一旦泄露会长期有效，且无法自动失效。确定继续创建吗？'
      )
    ) {
      return;
    }
    setTokenBusy(true);
    try {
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
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => {
        copyTimer.current = null;
        setTokenCopied(false);
      }, 1800);
    } else {
      notify('复制失败，请手动选择 Token 文本复制', 'danger');
    }
  };

  const handleRevokeToken = async (id: string) => {
    if (!window.confirm('确定吊销这个 API Token？外部客户端将立即失去访问权限。')) return;
    setRevokingId(id);
    try {
      await apiFetch(`/api/admin/tokens/${encodeURIComponent(id)}`, { method: 'DELETE' });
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
      const res = await apiFetch<PasswordChangeResponse>('/api/admin/account/password', {
        method: 'POST',
        body: {
          current_password: currentPassword,
          new_password: newPassword,
          confirm_password: confirmPassword,
        },
      });
      // The server rotates both the session cookie and the CSRF token.
      setCsrfToken(res.csrf);
      setCurrentPassword('');
      setNewPassword('');
      setConfirmPassword('');
      if (session) {
        setSession({ ...session, csrf: res.csrf, active_sessions: res.active_sessions });
      }
      notify(`密码已更新，活跃会话数：${res.active_sessions}`);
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
            <h2 className="card-title">管理员登录 Cap 验证</h2>
            <p className="card-desc">
              开启后，管理员登录接口（<code>POST /api/admin/login</code>）将先验证 Cap 再校验密码；仅支持 Cap。
            </p>
          </div>
        </div>
        <div className="card-body form-stack">
          {secError && <div className="alert alert-danger">{secError}</div>}
          {secLoading ? (
            <div className="skeleton-stack">
              <div className="skeleton-bar skeleton-bar-mid" />
            </div>
          ) : secSettings ? (
            <>
              <div className="filter-controls">
                <span className={secSettings.cap_configured ? 'badge badge-success' : 'badge badge-warn'}>
                  {secSettings.cap_configured ? 'Cap 服务端已就绪' : 'Cap 服务端未配置或异常'}
                </span>
                {secSettings.sitekey && (
                  <span className="badge mono">sitekey: {secSettings.sitekey}</span>
                )}
                {secSettings.env_override === 'forced_disabled' && (
                  <span className="badge badge-warn">
                    环境变量 ADMIN_LOGIN_CAP_ENABLED=false 强制关闭中
                  </span>
                )}
              </div>
              {secSettings.cap_config_error && (
                <div className="alert alert-warn" role="alert">
                  Cap 配置诊断：{secSettings.cap_config_error}
                </div>
              )}
              <label className="checkbox-row">
                <input
                  type="checkbox"
                  checked={secSettings.admin_login_cap_enabled}
                  disabled={
                    secSaving ||
                    secSettings.env_override === 'forced_disabled' ||
                    (!secSettings.admin_login_cap_enabled && !secSettings.cap_configured)
                  }
                  onChange={(e) => void handleToggleLoginCap(e.target.checked)}
                />
                <span>
                  <ShieldCheck size={14} style={{ verticalAlign: 'text-bottom', marginRight: 4 }} />
                  要求管理员登录通过 Cap 验证
                </span>
              </label>
              <span className="field-hint">
                紧急恢复：若因 Cap 服务不可用导致无法登录，可设置环境变量{' '}
                <code>ADMIN_LOGIN_CAP_ENABLED=false</code> 重启服务，或运行{' '}
                <code>rform-cli disable-login-cap</code>。
              </span>
            </>
          ) : null}
        </div>
      </section>

      <section className="card">
        <div className="card-header">
          <div>
            <h2 className="card-title">短期提交管理员凭证（<code>rform_sub_*</code>）</h2>
            <p className="card-desc">
              仅用于公开提交接口（<code>POST /api/forms/&#123;slug&#125;/submit</code>）识别管理员身份（<code>auth.is_admin</code>）及写入 <code>admin_only</code> 字段；严格绑定单个表单或表单组、短期过期、可吊销，且<strong>不能</strong>用于 <code>/api/admin/*</code> 管理接口。
            </p>
          </div>
        </div>
        <div className="card-body form-stack">
          {subTokenError && <div className="alert alert-danger">{subTokenError}</div>}
          {newSubToken && (
            <div className="token-reveal">
              <div className="token-reveal-head">
                <strong>新短期提交凭证已生成（仅显示一次，请立即保存）</strong>
                <div className="row-actions">
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={async () => {
                      if (await copyToClipboard(newSubToken)) {
                        setSubTokenCopied(true);
                        notify('短期提交凭证已复制');
                      }
                    }}
                  >
                    {subTokenCopied ? <Check size={13} /> : <Copy size={13} />}
                    <span>{subTokenCopied ? '已复制' : '复制凭证'}</span>
                  </button>
                  <button
                    type="button"
                    className="btn btn-icon btn-ghost"
                    aria-label="关闭提示"
                    onClick={() => setNewSubToken('')}
                  >
                    <X size={14} />
                  </button>
                </div>
              </div>
              <pre className="code-block">{newSubToken}</pre>
            </div>
          )}

          <form className="form-stack" onSubmit={(e) => void handleCreateSubToken(e)}>
            <div className="form-grid">
              <div className="field">
                <label htmlFor="sub-token-name">凭证名称</label>
                <input
                  id="sub-token-name"
                  className="input"
                  required
                  maxLength={100}
                  value={subTokenName}
                  placeholder="例如：前端站点管理员临时提交凭证"
                  onChange={(e) => setSubTokenName(e.target.value)}
                />
              </div>
              <div className="field">
                <label htmlFor="sub-token-ttl">有效期（最长 24 小时）</label>
                <select
                  id="sub-token-ttl"
                  className="select"
                  value={subTtlSeconds}
                  onChange={(e) => setSubTtlSeconds(e.target.value)}
                >
                  <option value="300">5 分钟</option>
                  <option value="1800">30 分钟</option>
                  <option value="3600">1 小时（推荐）</option>
                  <option value="21600">6 小时</option>
                  <option value="86400">24 小时（上限）</option>
                </select>
              </div>
              <div className="field">
                <label htmlFor="sub-scope-kind">绑定作用域</label>
                <select
                  id="sub-scope-kind"
                  className="select"
                  value={subScopeKind}
                  onChange={(e) => setSubScopeKind(e.target.value as 'form' | 'group')}
                >
                  <option value="form">单个表单</option>
                  <option value="group">整个表单组</option>
                </select>
              </div>
              {subScopeKind === 'form' ? (
                <div className="field">
                  <label htmlFor="sub-form-id">目标表单</label>
                  <select
                    id="sub-form-id"
                    className="select"
                    required
                    value={subFormId}
                    onChange={(e) => setSubFormId(e.target.value)}
                  >
                    <option value="">请选择表单...</option>
                    {formsList.map((f) => (
                      <option key={f.id} value={f.id}>
                        {f.name} ({f.slug})
                      </option>
                    ))}
                  </select>
                </div>
              ) : (
                <div className="field">
                  <label htmlFor="sub-group-id">目标表单组</label>
                  <select
                    id="sub-group-id"
                    className="select"
                    required
                    value={subGroupId}
                    onChange={(e) => setSubGroupId(e.target.value)}
                  >
                    <option value="">请选择表单组...</option>
                    {groupsList.map((g) => (
                      <option key={g.id} value={g.id}>
                        {g.name} ({g.slug})
                      </option>
                    ))}
                  </select>
                </div>
              )}
              <div className="field field-full">
                <label>权限范围</label>
                <div className="filter-controls">
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={subScopes.includes('submissions:admin_submit')}
                      onChange={(e) => toggleSubScope('submissions:admin_submit', e.target.checked)}
                    />
                    <span>管理员身份提交（<code>submissions:admin_submit</code>）</span>
                  </label>
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={subScopes.includes('submissions:admin_fields')}
                      onChange={(e) => toggleSubScope('submissions:admin_fields', e.target.checked)}
                    />
                    <span>允许写入 admin_only 字段（<code>submissions:admin_fields</code>）</span>
                  </label>
                </div>
              </div>
            </div>
            <div>
              <button
                type="submit"
                className="btn btn-primary"
                disabled={
                  subTokenBusy ||
                  subScopes.length === 0 ||
                  (subScopeKind === 'form' ? !subFormId : !subGroupId)
                }
              >
                <Plus size={14} />
                <span>{subTokenBusy ? '创建中...' : '创建短期提交凭证'}</span>
              </button>
            </div>
          </form>
        </div>

        {subTokensLoading ? (
          <div className="skeleton-stack">
            <div className="skeleton-bar skeleton-bar-mid" />
          </div>
        ) : subTokens.length === 0 ? (
          <div className="empty-state">
            <p className="empty-title">暂无短期提交管理员凭证</p>
            <p className="empty-desc">
              需要从外部前端以管理员身份提交表单或写入 <code>admin_only</code> 字段时，可按表单/表单组签发短期凭证。
            </p>
          </div>
        ) : (
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>名称</th>
                  <th>作用域</th>
                  <th>权限</th>
                  <th>过期时间</th>
                  <th>状态</th>
                  <th className="col-actions">操作</th>
                </tr>
              </thead>
              <tbody>
                {subTokens.map((t) => (
                  <tr key={t.id}>
                    <td className="cell-primary">{t.name}</td>
                    <td className="mono text-muted">
                      {t.form_id ? `form:${t.form_id.slice(0, 8)}` : t.group_id ? `group:${t.group_id.slice(0, 8)}` : '—'}
                    </td>
                    <td>
                      <div className="filter-controls">
                        {t.scopes.map((s) => (
                          <span key={s} className="badge mono">
                            {s}
                          </span>
                        ))}
                      </div>
                    </td>
                    <td className="mono text-muted">{formatTime(t.expires_at)}</td>
                    <td>
                      {t.revoked ? (
                        <span className="badge badge-danger">已吊销</span>
                      ) : t.expired ? (
                        <span className="badge badge-warn">已过期</span>
                      ) : (
                        <span className="badge badge-success">有效</span>
                      )}
                    </td>
                    <td className="col-actions">
                      {!t.revoked && (
                        <button
                          type="button"
                          className="btn btn-sm btn-danger"
                          disabled={subRevokingId === t.id}
                          onClick={() => void handleRevokeSubToken(t.id)}
                        >
                          {subRevokingId === t.id ? '吊销中' : '吊销'}
                        </button>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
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
                  autoComplete="off"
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
            {expiresDays === '' && (
              <div className="alert alert-warn" role="alert">
                你选择了「永不过期」：该 Token 一旦泄露将长期有效，请仅在受控环境使用，并在泄露时手动吊销。
              </div>
            )}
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
                          <span
                            className="badge badge-warn"
                            title="此 Token 永不过期，泄露后长期有效，请定期轮换或吊销"
                          >
                            永不过期
                          </span>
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
