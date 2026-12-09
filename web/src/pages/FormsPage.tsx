import { FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import { Link } from 'react-router-dom';
import { Inbox, Plus, RefreshCw, Search, Settings2 } from 'lucide-react';
import { Pagination } from '../components/Pagination';
import { apiFetch } from '../lib/api';
import { formatTime } from '../lib/format';
import type { FormsIndexResponse, FormSummary } from '../lib/types';

export function FormsPage() {
  const [forms, setForms] = useState<FormSummary[]>([]);
  const [summary, setSummary] = useState<FormsIndexResponse['summary']>({
    total_forms: 0,
    total_submissions: 0,
    total_unread: 0,
    total_review: 0,
  });
  const [pagination, setPagination] = useState<FormsIndexResponse['pagination']>({
    page: 1,
    total_pages: 1,
    total_count: 0,
    page_size: 50,
  });
  const [page, setPage] = useState(1);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState('');
  const [query, setQuery] = useState('');
  const [input, setInput] = useState('');
  const reqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  const load = useCallback(async (targetPage: number, search: string, background = false) => {
    const reqId = ++reqRef.current;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    if (background) setRefreshing(true);
    else setLoading(true);
    setError('');
    try {
      const params = new URLSearchParams({ page: String(targetPage) });
      if (search) params.set('q', search);
      const res = await apiFetch<FormsIndexResponse>(
        `/api/admin/forms?${params.toString()}`,
        { signal: controller.signal }
      );
      if (controller.signal.aborted || reqId !== reqRef.current) return;
      setForms(res.forms);
      setPagination(res.pagination);
      setSummary(res.summary);
      setPage(res.pagination.page);
    } catch (err) {
      if (controller.signal.aborted || reqId !== reqRef.current) return;
      setError(err instanceof Error ? err.message : '加载表单列表失败');
    } finally {
      if (reqId === reqRef.current && !controller.signal.aborted) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, []);

  useEffect(() => {
    void load(1, '', false);
    return () => {
      abortRef.current?.abort();
    };
  }, [load]);

  const handleSearch = (e: FormEvent) => {
    e.preventDefault();
    const next = input.trim();
    setQuery(next);
    setPage(1);
    void load(1, next, true);
  };

  const handleClearSearch = () => {
    setInput('');
    setQuery('');
    setPage(1);
    void load(1, '', true);
  };

  const handlePage = (nextPage: number) => {
    setPage(nextPage);
    void load(nextPage, query, true);
  };

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <h1 className="page-title">表单</h1>
          <p className="page-subtitle">管理站点公开表单、字段校验与异步审核规则</p>
        </div>
        <div className="page-actions">
          <button
            type="button"
            className="btn"
            disabled={refreshing}
            onClick={() => void load(page, query, true)}
          >
            <RefreshCw size={14} />
            <span>{refreshing ? '刷新中' : '刷新'}</span>
          </button>
          <Link to="/admin/forms/new" className="btn btn-primary">
            <Plus size={15} />
            <span>新建表单</span>
          </Link>
        </div>
      </div>

      {summary.total_forms > 0 && (
        <div className="stat-strip">
          <div className="stat-card">
            <div className="stat-label">{query ? '筛选结果' : '表单总数'}</div>
            <div className="stat-value">{summary.total_forms}</div>
          </div>
          <div className="stat-card">
            <div className="stat-label">{query ? '筛选提交 / 未读' : '累计提交 / 未读'}</div>
            <div className="stat-value">
              {summary.total_submissions} / {summary.total_unread}
            </div>
          </div>
          <div className="stat-card">
            <div className="stat-label">{query ? '筛选待复核 / 异常' : '待人工复核 / 异常'}</div>
            <div className="stat-value">{summary.total_review}</div>
          </div>
        </div>
      )}

      {error && <div className="alert alert-danger">{error}</div>}

      <div className="card">
        {!loading && (summary.total_forms > 0 || query !== '') && (
          <div className="toolbar">
            <div className="toolbar-row">
              <form className="input-action-row" onSubmit={handleSearch}>
                <input
                  className="input input-sm input-search"
                  aria-label="筛选表单"
                  autoComplete="off"
                  placeholder="按名称、Slug 或简介筛选..."
                  value={input}
                  onChange={(e) => setInput(e.target.value)}
                />
                <button type="submit" className="btn btn-sm">
                  <Search size={13} />
                  <span>筛选</span>
                </button>
                {query !== '' && (
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={handleClearSearch}
                  >
                    清空
                  </button>
                )}
              </form>
              <span className="text-muted">
                共 {pagination.total_count} 个表单
                {query ? `（筛选：${query}）` : ''}
              </span>
            </div>
          </div>
        )}
        {loading ? (
          <div className="skeleton-stack">
            <div className="skeleton-bar" />
            <div className="skeleton-bar skeleton-bar-mid" />
            <div className="skeleton-bar skeleton-bar-short" />
          </div>
        ) : pagination.total_count === 0 && !query ? (
          <div className="empty-state">
            <p className="empty-title">还没有任何表单</p>
            <p className="empty-desc">创建第一个表单以获取公开提交 API 与前端接入代码。</p>
            <Link to="/admin/forms/new" className="btn btn-primary">
              <Plus size={15} />
              <span>新建表单</span>
            </Link>
          </div>
        ) : forms.length === 0 ? (
          <div className="empty-state">
            <p className="empty-title">没有匹配的表单</p>
            <p className="empty-desc">调整筛选关键字，或清空筛选查看全部表单。</p>
            <button type="button" className="btn" onClick={handleClearSearch}>
              清空筛选
            </button>
          </div>
        ) : (
          <>
            <div className="table-wrap">
              <table className="table">
                <thead>
                  <tr>
                    <th>表单</th>
                    <th>状态</th>
                    <th>提交 / 未读</th>
                    <th>待复核</th>
                    <th>创建时间</th>
                    <th className="col-actions">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {forms.map((form) => (
                    <tr key={form.id}>
                      <td>
                        <div className="cell-primary">
                          <Link
                            to={`/admin/forms/${encodeURIComponent(form.id)}/submissions`}
                          >
                            {form.name}
                          </Link>
                        </div>
                        <div className="cell-sub mono">
                          /api/forms/{form.slug}/submit
                          {form.enabled_hooks_count > 0
                            ? ` · ${form.enabled_hooks_count} Hooks`
                            : ''}
                        </div>
                      </td>
                      <td>
                        <span className={form.is_active ? 'badge badge-success' : 'badge'}>
                          {form.is_active ? '启用中' : '已停用'}
                        </span>
                      </td>
                      <td>
                        <span>{form.total_count}</span>
                        {form.unread_count > 0 && (
                          <>
                            {' '}
                            <span className="badge badge-accent">
                              {form.unread_count} 未读
                            </span>
                          </>
                        )}
                      </td>
                      <td>
                        {form.review_count > 0 ? (
                          <Link
                            to={`/admin/forms/${encodeURIComponent(form.id)}/submissions?hook_status=needs_review`}
                            className="badge badge-warn"
                          >
                            {form.review_count} 待处理
                          </Link>
                        ) : (
                          <span className="text-muted">0</span>
                        )}
                      </td>
                      <td className="mono text-muted">{formatTime(form.created_at)}</td>
                      <td className="col-actions">
                        <div className="row-actions">
                          <Link
                            to={`/admin/forms/${encodeURIComponent(form.id)}/submissions`}
                            className="btn btn-sm"
                          >
                            <Inbox size={13} />
                            <span>收件箱</span>
                          </Link>
                          <Link
                            to={`/admin/forms/${encodeURIComponent(form.id)}`}
                            className="btn btn-sm"
                          >
                            <Settings2 size={13} />
                            <span>配置</span>
                          </Link>
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <Pagination pagination={pagination} onPageChange={handlePage} />
          </>
        )}
      </div>
    </div>
  );
}
