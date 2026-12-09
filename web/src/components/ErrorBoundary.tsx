import { Component, type ErrorInfo, type ReactNode } from 'react';
import { BrandIcon } from './BrandIcon';

interface Props {
  children: ReactNode;
}

interface State {
  hasError: boolean;
  message: string;
}

/**
 * Last-resort UI boundary. Catches render/lifecycle errors from the routed app
 * and offers recovery actions instead of a blank white screen.
 */
export class ErrorBoundary extends Component<Props, State> {
  state: State = { hasError: false, message: '' };

  static getDerivedStateFromError(error: unknown): State {
    return {
      hasError: true,
      message: error instanceof Error ? error.message : String(error),
    };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error('Uncaught UI error', error, info.componentStack);
  }

  private handleReload = () => {
    window.location.reload();
  };

  private handleBackToForms = () => {
    window.location.assign('/admin/forms');
  };

  render() {
    if (this.state.hasError) {
      return (
        <div className="auth-shell">
          <div className="auth-card">
            <div className="auth-header">
              <div className="brand-link">
                <BrandIcon />
                <span>rform</span>
              </div>
              <h1 className="auth-title">页面出现异常</h1>
              <p className="auth-sub">界面渲染失败，管理员数据未受影响。请重新加载页面。</p>
            </div>
            <div className="alert alert-danger">
              错误信息：{this.state.message || '未知错误'}
            </div>
            <div className="page-actions">
              <button type="button" className="btn btn-primary" onClick={this.handleReload}>
                重新加载
              </button>
              <button type="button" className="btn" onClick={this.handleBackToForms}>
                返回表单列表
              </button>
            </div>
          </div>
        </div>
      );
    }
    return this.props.children;
  }
}
