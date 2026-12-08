import { BrowserRouter, Navigate, Route, Routes, useLocation } from 'react-router-dom';
import { Layout } from './components/Layout';
import { AuthProvider, useAuth } from './context/AuthContext';
import { AccountPage } from './pages/AccountPage';
import { AuditPage } from './pages/AuditPage';
import { FormEditorPage } from './pages/FormEditorPage';
import { FormsPage } from './pages/FormsPage';
import { HooksPage } from './pages/HooksPage';
import { LoginPage } from './pages/LoginPage';
import { LookupPage } from './pages/LookupPage';
import { OutboxPage } from './pages/OutboxPage';
import { SubmissionDetailPage } from './pages/SubmissionDetailPage';
import { SubmissionsPage } from './pages/SubmissionsPage';

function RequireAuth({ children }: { children: React.ReactNode }) {
  const { session, loading } = useAuth();
  const location = useLocation();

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
    return <Navigate to="/admin/login" replace state={{ from: location.pathname + location.search }} />;
  }

  return <>{children}</>;
}

export function App() {
  return (
    <AuthProvider>
      <BrowserRouter>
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
            <Route path="submissions" element={<LookupPage />} />
            <Route path="submissions/:id" element={<SubmissionDetailPage />} />
            <Route path="hooks" element={<HooksPage />} />
            <Route path="outbox" element={<OutboxPage />} />
            <Route path="audit" element={<AuditPage />} />
            <Route path="account" element={<AccountPage />} />
          </Route>
          <Route path="*" element={<Navigate to="/admin/forms" replace />} />
        </Routes>
      </BrowserRouter>
    </AuthProvider>
  );
}
