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
} from '../lib/types';

type ScopeTargetKind = 'global' | 'form' | 'group';

const ADMIN_SCOPE_OPTIONS: { scope: string; label: string }[] = [
  { scope: 'admin:forms:read', label: '表单读取' },
  { scope: 'admin:forms:write', label: '表单写入/建表' },
  { scope: 'admin:groups:read', label: '表单组读取' },
  { scope: 'admin:groups:write', label: '表单组写入' },
  { scope: 'admin:submissions:read', label: '提交读取' },
  { scope: 'admin:submissions:write', label: '提交管理' },
  { scope: 'admin:webhooks:read', label: 'Webhook 读取' },
  { scope: 'admin:webhooks:write', label: 'Webhook 管理' },
  { scope: 'admin:outbox:read', label: '发件箱读取' },
  { scope: 'admin:outbox:write', label: '发件箱重试' },
  { scope: 'admin:audit:read', label: '审计日志读取' },
  { scope: 'admin:settings:read', label: '安全设置读取' },
];

export function AccountPage() {
  const { session, setSession, logoutAll, notify } = useAuth();
  const navigate = useNavigate();

  const [currentPassword, setCurrentPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');

  // Unified admin API tokens
  const [tokens, setTokens] = useState<ApiTokenRecord[]>([]);
  const [tokensLoading, setTokensLoading] = useState(true);
  const [tokenName, setTokenName] = useState('');
  const [tokenScopes, setTokenScopes] = useState<string[]>(['results:read']);
  const [scopeKind, setScopeKind] = useState<ScopeTargetKind>('global');
  const [selectedFormId, setSelectedFormId] = useState('');
  const [selectedGroupId, setSelectedGroupId] = useState('');
  const [expiresDays, setExpiresDays] = useState<string>('90');
  const [ttlSeconds, setTtlSeconds] = useState<string>('3600');
  const [newToken, setNewToken] = useState('');
  const [tokenCopied, setTokenCopied] = useState(false);
  const [tokenBusy, setTokenBusy] = useState(false);
  const [revokingId, setRevokingId] = useState('');
  const [tokenError, setTokenError] = useState('');
  const copyTimer = useRef<number | null>(null);
  const tokenReqRef = useRef(0);
  const tokensAbortRef = useRef<AbortController | null>(null);

  // Admin login Cap security settings & scope pickers
  const [secSettings, setSecSettings] = useState<SecuritySettingsResponse | null>(null);
  const [secLoading, setSecLoading] = useState(true);
  const [secSaving, setSecSaving] = useState(false);
  const [secError, setSecError] = useState('');
  const [formsList, setFormsList] = useState<{ id: string; name: string; slug: string }[]>([]);
  const [groupsList, setGroupsList] = useState<{ id: string; name: string; slug: string }[]>([]);

  const hasWriteScope =
    tokenScopes.includes('submissions:admin_submit') ||
    tokenScopes.includes('submissions:admin_fields');
  const hasAdminScopes = tokenScopes.some((scope) => scope.startsWith('admin:'));
  const hasAdminWriteScope = tokenScopes.some(
    (scope) => scope.startsWith('admin:') && scope.endsWith(':write')
  );

  useEffect(() => {
    return () => {
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      tokensAbortRef.current?.abort();
    };
  }, []);

  useEffect(() => {
    if (hasAdminScopes && scopeKind !== 'global') setScopeKind('global');
  }, [hasAdminScopes, scopeKind]);


  // Write scopes must always bind to a single form or form group.
  useEffect(() => {
    if (hasWriteScope && scopeKind === 'global') {
      setScopeKind(groupsList.length > 0 ? 'group' : 'form');
    }
  }, [hasWriteScope, scopeKind, groupsList.length]);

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

  const loadSecurityAndTargets = async () => {
    try {
      const [sec, formsRes, groupsRes] = await Promise.all([
        apiFetch<SecuritySettingsResponse>('/api/admin/security-settings'),
        apiFetch<FormsIndexResponse>('/api/admin/forms?include_grouped=true&page=1'),
        apiFetch<FormGroupListResponse>('/api/admin/form-groups?page=1'),
      ]);
      setSecSettings(sec);
      setSecError('');
      const fList = formsRes.forms.map((f) => ({ id: f.id, name: f.name, slug: f.slug }));
      const gList = groupsRes.groups.map((g) => ({ id: g.id, name: g.name, slug: g.slug }));
      setFormsList(fList);
      setGroupsList(gList);
      if (!selectedFormId && fList.length > 0) setSelectedFormId(fList[0].id);
      if (!selectedGroupId && gList.length > 0) setSelectedGroupId(gList[0].id);
    } catch (err) {
      setSecError(err instanceof ApiError ? err.message : '加载安全配置失败');
    } finally {
      setSecLoading(false);
    }
  };

  useEffect(() => {
    void loadTokens();
    void loadSecurityAndTargets();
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

  const toggleReadScope = (checked: boolean) => {
    setTokenScopes((prev) => {
      const base = prev.filter((s) => !s.startsWith('admin:'));
      if (checked) return Array.from(new Set([...base, 'results:read']));
      return base.filter((s) => s !== 'results:read' && s !== 'results:admin_fields');
    });
  };

  const toggleReadAdminFieldsScope = (checked: boolean) => {
    setTokenScopes((prev) => {
      const base = prev.filter((s) => !s.startsWith('admin:'));
      if (checked) {
        return Array.from(new Set([...base, 'results:read', 'results:admin_fields']));
      }
      return base.filter((s) => s !== 'results:admin_fields');
    });
  };

  const toggleSubmitScope = (checked: boolean) => {
    setTokenScopes((prev) => {
      const base = prev.filter((s) => !s.startsWith('admin:'));
      if (checked) return Array.from(new Set([...base, 'submissions:admin_submit']));
      return base.filter(
        (s) => s !== 'submissions:admin_submit' && s !== 'submissions:admin_fields'
      );
    });
  };

  const toggleSubmitAdminFieldsScope = (checked: boolean) => {
    setTokenScopes((prev) => {
      const base = prev.filter((s) => !s.startsWith('admin:'));
      if (checked) {
        return Array.from(
          new Set([...base, 'submissions:admin_submit', 'submissions:admin_fields'])
        );
      }
      return base.filter((s) => s !== 'submissions:admin_fields');
    });
  };

  const toggleAdminScope = (scope: string, checked: boolean) => {
    setTokenScopes((prev) => {
      if (!checked) {
        const isRead = scope.endsWith(':read');
        return prev.filter((s) => {
          if (s === scope) return false;
          if (isRead && s === scope.replace(':read', ':write')) return false;
          return true;
        });
      }
      const base = prev.filter((s) => s.startsWith('admin:'));
      const next = new Set([...base, scope]);
      if (scope.endsWith(':write')) next.add(scope.replace(':write', ':read'));
      return Array.from(next);
    });
  };

  const handleCreateToken = async (e: FormEvent) => {
    e.preventDefault();
    setTokenError('');
    const parsedDays = !hasWriteScope && expiresDays !== '' ? Number(expiresDays) : null;
    const parsedTtl = hasWriteScope ? Number(ttlSeconds) || 3600 : null;
    if (!hasWriteScope && parsedDays === null) {
      const message = hasAdminWriteScope
        ? '该管理员写权限 Token 将永久有效。泄露后可直接修改表单和管理数据，且不会自动失效。确定继续创建吗？'
        : '该只读 Token 将永不过期。一旦泄露会长期有效，且无法自动失效。确定继续创建吗？';
      if (!window.confirm(message)) return;
    }
    setTokenBusy(true);
    try {
      const res = await apiFetch<{ token: string; record: ApiTokenRecord }>('/api/admin/tokens', {
        method: 'POST',
        body: {
          name: tokenName,
          scopes: tokenScopes.length > 0 ? tokenScopes : ['results:read'],
          form_id: !hasAdminScopes && scopeKind === 'form' ? selectedFormId : null,
          group_id: !hasAdminScopes && scopeKind === 'group' ? selectedGroupId : null,
          expires_days: parsedDays,
          ttl_seconds: parsedTtl,
        },
      });
      setNewToken(res.token);
      setTokenCopied(false);
      setTokenName('');
      await loadTokens();
      notify('凭证已创建，仅显示这一次');
    } catch (err) {
      setTokenError(err instanceof ApiError ? err.message : '创建凭证失败');
    } finally {
      setTokenBusy(false);
    }
  };

  const handleCopyNewToken = async () => {
    if (!newToken) return;
    if (await copyToClipboard(newToken)) {
      setTokenCopied(true);
      notify('凭证已复制到剪贴板');
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => {
        copyTimer.current = null;
        setTokenCopied(false);
      }, 1800);
    } else {
      notify('复制失败，请手动选择凭证文本复制', 'danger');
    }
  };

  const handleRevokeToken = async (id: string) => {
    if (!window.confirm('确定吊销这个管理员 API 凭证？外部客户端将立即失去对应权限。')) return;
    setRevokingId(id);
    try {
      await apiFetch(`/api/admin/tokens/${encodeURIComponent(id)}`, { method: 'DELETE' });
      await loadTokens();
      notify('凭证已吊销');
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '吊销凭证失败', 'danger');
    } finally {
      setRevokingId('');
    }
  };

  const formatTargetScope = (token: ApiTokenRecord): string => {
    if (token.form_id) {
      const match = formsList.find((f) => f.id === token.form_id);
      return match ? `表单: ${match.slug}` : `form:${token.form_id.slice(0, 8)}`;
    }
    if (token.group_id) {
      const match = groupsList.find((g) => g.id === token.group_id);
      return match ? `表单组: ${match.slug}` : `group:${token.group_id.slice(0, 8)}`;
    }
    return '全局（只读）';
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
      // The server rotates both the session cookie and the CSRF token,
      // and revokes all public login tokens (`origin = "login"`).
      setCsrfToken(res.csrf);
      setCurrentPassword('');
      setNewPassword('');
      setConfirmPassword('');
      if (session) {
        setSession({ ...session, csrf: res.csrf, active_sessions: res.active_sessions });
      }
      await loadTokens();
      notify(`密码已更新，活跃会话数：${res.active_sessions}`);
    } catch (err) {
      setError(err instanceof ApiError ? err.message : '修改密码失败');
    } finally {
      setSaving(false);
    }
  };

  const handleLogoutAll = async () => {
    if (
      !window.confirm(
        '确定注销所有设备上的管理员会话及外部登录凭证？当前页面也会退出登录。'
      )
    ) {
      return;
    }
    await logoutAll();
    navigate('/admin/login', { replace: true });
  };

  const createDisabled =
    tokenBusy ||
    tokenScopes.length === 0 ||
    (scopeKind === 'form' && !selectedFormId) ||
    (scopeKind === 'group' && !selectedGroupId);

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <h1 className="page-title">账号与安全</h1>
          <p className="page-subtitle">管理管理员密码、活跃会话、登录 Cap 防护与统一外部 API 凭证</p>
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
              新密码至少 12 位；修改成功后将自动吊销其他浏览器会话及所有通过外部登录签发的凭证（手动创建的长期只读 Token 不受影响，如有泄露请单独吊销）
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
              开启后，管理后台登录（<code>POST /api/admin/login</code>）与外部公开登录（<code>POST /api/auth/token</code>）均会先验证 Cap 再校验密码。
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
            <h2 className="card-title">管理员外部 API 凭证</h2>
            <p className="card-desc">
              统一管理公开结果、管理员身份提交及后台管理接口的 Bearer Token。公开 API scope 与管理员权限 scope 不能混用；勾选管理员权限后可直接调用 <code>/api/admin/*</code>，请按最小权限申请。
            </p>
          </div>
        </div>
        <div className="card-body form-stack">
          {tokenError && <div className="alert alert-danger">{tokenError}</div>}
          {newToken && (
            <div className="token-reveal">
              <div className="token-reveal-head">
                <strong>新凭证已生成（仅显示一次，请立即保存）</strong>
                <div className="row-actions">
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => void handleCopyNewToken()}
                  >
                    {tokenCopied ? <Check size={13} /> : <Copy size={13} />}
                    <span>{tokenCopied ? '已复制' : '复制凭证'}</span>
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

          <form className="form-stack" onSubmit={(e) => void handleCreateToken(e)}>
            <div className="form-grid">
              <div className="field">
                <label htmlFor="token-name">凭证名称</label>
                <input
                  id="token-name"
                  className="input"
                  required
                  maxLength={100}
                  autoComplete="off"
                  value={tokenName}
                  placeholder="例如：博客评论管理员 / 展示墙同步脚本"
                  onChange={(e) => setTokenName(e.target.value)}
                />
              </div>

              {hasWriteScope ? (
                <div className="field">
                  <label htmlFor="token-ttl">有效期（含写入权限最长 24 小时）</label>
                  <select
                    id="token-ttl"
                    className="select"
                    value={ttlSeconds}
                    onChange={(e) => setTtlSeconds(e.target.value)}
                  >
                    <option value="300">5 分钟</option>
                    <option value="1800">30 分钟</option>
                    <option value="3600">1 小时（推荐）</option>
                    <option value="21600">6 小时</option>
                    <option value="86400">24 小时（上限）</option>
                  </select>
                </div>
              ) : (
                <div className="field">
                  <label htmlFor="token-expires">
                    {hasAdminWriteScope ? '有效期（管理员写入最长 365 天，可选永久）' : '有效期'}
                  </label>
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
              )}

              <div className="field">
                <label htmlFor="token-scope-kind">绑定作用域</label>
                <select
                  id="token-scope-kind"
                  className="select"
                  disabled={hasAdminScopes}
                  value={scopeKind}
                  onChange={(e) => setScopeKind(e.target.value as ScopeTargetKind)}
                >
                  {!hasWriteScope && <option value="global">全部表单（仅限只读）</option>}
                  <option value="form">单个表单</option>
                  <option value="group">整个表单组</option>
                </select>
              </div>

              {scopeKind === 'form' && (
                <div className="field">
                  <label htmlFor="token-form-id">目标表单</label>
                  <select
                    id="token-form-id"
                    className="select"
                    required
                    value={selectedFormId}
                    onChange={(e) => setSelectedFormId(e.target.value)}
                  >
                    <option value="">请选择表单...</option>
                    {formsList.map((f) => (
                      <option key={f.id} value={f.id}>
                        {f.name} ({f.slug})
                      </option>
                    ))}
                  </select>
                </div>
              )}

              {scopeKind === 'group' && (
                <div className="field">
                  <label htmlFor="token-group-id">目标表单组</label>
                  <select
                    id="token-group-id"
                    className="select"
                    required
                    value={selectedGroupId}
                    onChange={(e) => setSelectedGroupId(e.target.value)}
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
                <label>权限范围（同一把凭证可同时勾选读与写权限）</label>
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
                      onChange={(e) => toggleReadAdminFieldsScope(e.target.checked)}
                    />
                    <span>读取非公开字段（<code>results:admin_fields</code>）</span>
                  </label>
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={tokenScopes.includes('submissions:admin_submit')}
                      onChange={(e) => toggleSubmitScope(e.target.checked)}
                    />
                    <span>管理员身份提交（<code>submissions:admin_submit</code>）</span>
                  </label>
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={tokenScopes.includes('submissions:admin_fields')}
                      onChange={(e) => toggleSubmitAdminFieldsScope(e.target.checked)}
                    />
                    <span>写入 admin_only 字段（<code>submissions:admin_fields</code>）</span>
                  </label>
                </div>
              </div>
              <div className="field field-full">
                <label>管理员权限（勾选后可直接调用 /api/admin/*，与公开 API 权限二选一）</label>
                <div className="filter-controls">
                  {ADMIN_SCOPE_OPTIONS.map((option) => (
                    <label className="checkbox-row" key={option.scope}>
                      <input
                        type="checkbox"
                        checked={tokenScopes.includes(option.scope)}
                        onChange={(e) => toggleAdminScope(option.scope, e.target.checked)}
                      />
                      <span>
                        {option.label}（<code>{option.scope}</code>）
                      </span>
                    </label>
                  ))}
                </div>
                {hasAdminScopes && (
                  <span className="field-hint">
                    管理员权限为全局权限，不能绑定单个表单或表单组；写权限会自动勾选对应读权限；可选择永久有效，但泄露后风险极高。所有 API Token 均禁止执行 Token 管理、密码/会话或安全设置修改操作。
                  </span>
                )}
              </div>
            </div>

            {!hasWriteScope && expiresDays === '' && (
              <div className="alert alert-warn" role="alert">
                {hasAdminWriteScope
                  ? '你选择了永久管理员写权限：该 Token 泄露后可直接修改表单和管理数据，风险极高。请仅在受控环境使用。'
                  : '你选择了「永不过期」：该 Token 一旦泄露将长期有效，请仅在受控环境使用，并在泄露时手动吊销。'}
              </div>
            )}

            <div>
              <button type="submit" className="btn btn-primary" disabled={createDisabled}>
                <Plus size={14} />
                <span>{tokenBusy ? '创建中...' : '创建凭证'}</span>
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
            <p className="empty-title">暂无外部 API 凭证</p>
            <p className="empty-desc">
              如需从外部服务读取非公开状态/字段或以管理员身份提交，可在此创建或通过 <code>POST /api/auth/token</code> 签发。
            </p>
          </div>
        ) : (
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>名称</th>
                  <th>来源</th>
                  <th>作用域</th>
                  <th>权限</th>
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
                        <span className={token.origin === 'login' ? 'badge badge-info' : 'badge'}>
                          {token.origin === 'login' ? '外部登录' : '手动签发'}
                        </span>
                      </td>
                      <td className="mono text-muted">{formatTargetScope(token)}</td>
                      <td>
                        <div className="filter-controls">
                          {token.scopes.map((scope) => (
                            <span key={scope} className="badge mono">
                              {scope}
                            </span>
                          ))}
                        </div>
                      </td>
                      <td className="mono text-muted">{formatTime(token.last_used_at)}</td>
                      <td>
                        {token.revoked ? (
                          <span className="badge badge-danger">已吊销</span>
                        ) : isExpired ? (
                          <span className="badge badge-warn">已过期</span>
                        ) : token.expires_at ? (
                          <span className="badge badge-success" title={formatTime(token.expires_at)}>
                            有效 · 至 {formatTime(token.expires_at).slice(0, 16)}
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
