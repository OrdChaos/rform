import { Suspense, lazy, useState } from 'react';
import { BrowserRouter, Link, Navigate, Route, Routes, useLocation } from 'react-router-dom';
import { Layout } from './components/Layout';
import { AuthProvider, useAuth } from './context/AuthContext';

const AccountPage = lazy(() => import('./pages/AccountPage').then((m) => ({ default: m.AccountPage })));
const AuditPage = lazy(() => import('./pages/AuditPage').then((m) => ({ default: m.AuditPage })));
const FormEditorPage = lazy(() => import('./pages/FormEditorPage').then((m) => ({ default: m.FormEditorPage })));
const FormGroupPage = lazy(() => import('./pages/FormGroupPage').then((m) => ({ default: m.FormGroupPage })));
const FormGroupsPage = lazy(() => import('./pages/FormGroupsPage').then((m) => ({ default: m.FormGroupsPage })));
const FormsPage = lazy(() => import('./pages/FormsPage').then((m) => ({ default: m.FormsPage })));
const WebhooksPage = lazy(() =>
  import('./pages/WebhooksPage').then((m) => ({ default: m.WebhooksPage })),
);
const LoginPage = lazy(() => import('./pages/LoginPage').then((m) => ({ default: m.LoginPage })));
const LookupPage = lazy(() => import('./pages/LookupPage').then((m) => ({ default: m.LookupPage })));
const OutboxPage = lazy(() => import('./pages/OutboxPage').then((m) => ({ default: m.OutboxPage })));
const SubmissionDetailPage = lazy(() =>
  import('./pages/SubmissionDetailPage').then((m) => ({ default: m.SubmissionDetailPage })),
);
const SubmissionsPage = lazy(() => import('./pages/SubmissionsPage').then((m) => ({ default: m.SubmissionsPage })));

function RouteFallback() {
  return (
    <div className="card">
      <div className="card-body">
        <div className="skeleton-stack">
          <div className="skeleton-bar skeleton-bar-short" />
          <div className="skeleton-bar" />
          <div className="skeleton-bar skeleton-bar-mid" />
        </div>
      </div>
    </div>
  );
}

function RequireAuth({ children }: { children: React.ReactNode }) {
  const { session, loading, authError, refreshSession } = useAuth();
  const location = useLocation();
  const [retrying, setRetrying] = useState(false);

  if (loading) {
    return (
      <div className="auth-shell">
        <div className="auth-card">
          <div className="skeleton-stack">
            <div className="skeleton-bar skeleton-bar-short" />
            <div className="skeleton-bar" />
            <div className="skeleton-bar skeleton-bar-mid" />
          </div>
        </div>
      </div>
    );
  }

  if (!session) {
    if (authError) {
      return (
        <div className="auth-shell">
          <div className="auth-card">
            <h1 className="auth-title">无法确认登录状态</h1>
            <p className="auth-sub">网络或服务器暂时不可用，你的会话没有被清除。</p>
            <div className="alert alert-danger">{authError}</div>
            <div className="page-actions">
              <button
                type="button"
                className="btn btn-primary"
                disabled={retrying}
                onClick={() => {
                  setRetrying(true);
                  void refreshSession().finally(() => setRetrying(false));
                }}
              >
                {retrying ? '重试中...' : '重试'}
              </button>
              <Link to="/admin/login" className="btn">
                前往登录
              </Link>
            </div>
          </div>
        </div>
      );
    }
    return <Navigate to="/admin/login" replace state={{ from: location.pathname + location.search }} />;
  }

  return <>{children}</>;
}

export function App() {
  return (
    <AuthProvider>
      <BrowserRouter>
        <Suspense fallback={<RouteFallback />}>
          <Routes>
            <Route path="/admin/login" element={<LoginPage />} />
            <Route
              path="/admin"
              element={
                <RequireAuth>
                  <Layout />
                </RequireAuth>
              }
            >
              <Route index element={<Navigate to="/admin/forms" replace />} />
              <Route path="forms" element={<FormsPage />} />
              <Route path="forms/new" element={<FormEditorPage />} />
              <Route path="forms/:id" element={<FormEditorPage />} />
              <Route path="forms/:id/submissions" element={<SubmissionsPage />} />
              <Route path="form-groups" element={<FormGroupsPage />} />
              <Route path="form-groups/:id" element={<FormGroupPage />} />
              <Route path="submissions" element={<LookupPage />} />
              <Route path="submissions/:id" element={<SubmissionDetailPage />} />
              <Route path="webhooks" element={<WebhooksPage />} />
              <Route path="outbox" element={<OutboxPage />} />
              <Route path="audit" element={<AuditPage />} />
              <Route path="account" element={<AccountPage />} />
            </Route>
            <Route path="*" element={<Navigate to="/admin/forms" replace />} />
          </Routes>
        </Suspense>
      </BrowserRouter>
    </AuthProvider>
  );
}
