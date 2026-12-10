import { useEffect, useState } from 'react';
import { Link, NavLink, Outlet, useLocation, useNavigate } from 'react-router-dom';
import {
  ClipboardList,
  FileText,
  FolderTree,
  LogOut,
  Mail,
  Menu,
  Search,
  Shield,
  Webhook,
  X,
} from 'lucide-react';
import { useAuth } from '../context/AuthContext';
import { BrandIcon } from './BrandIcon';

export function Layout() {
  const { session, logout, toasts, authError, refreshSession } = useAuth();
  const [drawerOpen, setDrawerOpen] = useState(false);
  const location = useLocation();
  const navigate = useNavigate();

  useEffect(() => {
    setDrawerOpen(false);
  }, [location.pathname]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setDrawerOpen(false);
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const handleLogout = async () => {
    await logout();
    navigate('/admin/login', { replace: true });
  };

  return (
    <div className="app-shell">
      <aside className={`sidebar${drawerOpen ? ' open' : ''}`} aria-label="主导航">
        <div className="sidebar-brand">
          <Link to="/admin/forms" className="brand-link">
            <BrandIcon />
            <span>rform</span>
          </Link>
          <button
            type="button"
            className="btn btn-ghost btn-icon mobile-only-close"
            aria-label="关闭导航"
            onClick={() => setDrawerOpen(false)}
          >
            <X size={16} />
          </button>
        </div>

        <nav className="sidebar-nav">
          <div className="nav-group">
            <div className="nav-group-label">工作台</div>
            <NavLink
              to="/admin/forms"
              className={({ isActive }) =>
                `nav-item${isActive || location.pathname.startsWith('/admin/forms') ? ' active' : ''}`
              }
            >
              <FileText size={16} />
              <span>表单</span>
            </NavLink>
            <NavLink
              to="/admin/form-groups"
              className={({ isActive }) =>
                `nav-item${
                  isActive || location.pathname.startsWith('/admin/form-groups') ? ' active' : ''
                }`
              }
            >
              <FolderTree size={16} />
              <span>表单组</span>
            </NavLink>
            <NavLink
              to="/admin/submissions"
              end
              className={({ isActive }) => `nav-item${isActive ? ' active' : ''}`}
            >
              <Search size={16} />
              <span>查找提交</span>
            </NavLink>
          </div>

          <div className="nav-group">
            <div className="nav-group-label">自动化与日志</div>
            <NavLink
              to="/admin/webhooks"
              className={({ isActive }) => `nav-item${isActive ? ' active' : ''}`}
            >
              <Webhook size={16} />
              <span>Webhook 流水线</span>
            </NavLink>
            <NavLink
              to="/admin/outbox"
              className={({ isActive }) => `nav-item${isActive ? ' active' : ''}`}
            >
              <Mail size={16} />
              <span>邮件队列</span>
            </NavLink>
            <NavLink
              to="/admin/audit"
              className={({ isActive }) => `nav-item${isActive ? ' active' : ''}`}
            >
              <ClipboardList size={16} />
              <span>审计日志</span>
            </NavLink>
          </div>

          <div className="nav-group">
            <div className="nav-group-label">系统</div>
            <NavLink
              to="/admin/account"
              className={({ isActive }) => `nav-item${isActive ? ' active' : ''}`}
            >
              <Shield size={16} />
              <span>账号与安全</span>
            </NavLink>
          </div>
        </nav>

        <div className="sidebar-footer">
          <div className="sidebar-user" title={session?.admin.email}>
            {session?.admin.email}
          </div>
          <button type="button" className="btn btn-sm btn-block" onClick={handleLogout}>
            <LogOut size={14} />
            <span>退出登录</span>
          </button>
        </div>
      </aside>

      <div
        className={`nav-backdrop${drawerOpen ? ' open' : ''}`}
        onClick={() => setDrawerOpen(false)}
      />

      <div className="main-area">
        <header className="mobile-bar">
          <button
            type="button"
            id="nav-toggle"
            className="btn btn-ghost btn-icon"
            aria-label="打开导航"
            onClick={() => setDrawerOpen((v) => !v)}
          >
            <Menu size={18} />
          </button>
          <Link to="/admin/forms" className="brand-link">
            <BrandIcon />
            <span>rform</span>
          </Link>
          <span className="badge">{session?.admin.email.split('@')[0]}</span>
        </header>

        <main className="page-container">
          {authError && (
            <div className="alert alert-warn" role="alert">
              <span>会话状态同步失败：{authError}（当前会话未被清除）</span>
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => void refreshSession()}
              >
                重试
              </button>
            </div>
          )}
          <Outlet />
        </main>
      </div>

      {toasts.length > 0 && (
        <div className="toast-stack" role="status" aria-live="polite">
          {toasts.map((item) => (
            <div key={item.id} className={`toast toast-${item.kind}`}>
              {item.message}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
