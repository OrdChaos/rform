import { FormEvent, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { KeyRound, LogOut } from 'lucide-react';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch } from '../lib/api';

export function AccountPage() {
  const { session, setSession, logoutAll, notify } = useAuth();
  const navigate = useNavigate();

  const [currentPassword, setCurrentPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');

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
    </div>
  );
}
