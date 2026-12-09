import { useCallback, useEffect, useState } from 'react';
import { Link } from 'react-router-dom';
import { Inbox, Plus, RefreshCw, Settings2 } from 'lucide-react';
import { apiFetch, getCached, setCached } from '../lib/api';
import { formatTime } from '../lib/format';
import type { FormSummary } from '../lib/types';

const CACHE_KEY = 'forms:index';
const INITIAL_VISIBLE = 200;

export function FormsPage() {
  const cached = getCached<FormSummary[]>(CACHE_KEY);
  const [forms, setForms] = useState<FormSummary[]>(cached ?? []);
  const [loading, setLoading] = useState(!cached);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState('');
  const [filter, setFilter] = useState('');
  const [visibleCount, setVisibleCount] = useState(INITIAL_VISIBLE);

  useEffect(() => {
    setVisibleCount(INITIAL_VISIBLE);
  }, [filter]);

  const load = useCallback(async (background = false) => {
    if (background) setRefreshing(true);
    else setLoading(true);
    setError('');
    try {
      const res = await apiFetch<{ forms: FormSummary[] }>('/api/admin/forms');
      setForms(res.forms);
      setCached(CACHE_KEY, res.forms);
    } catch (err) {
      setError(err instanceof Error ? err.message : '加载表单列表失败');
    } finally {
      setLoading(false);
      setRefreshing(false);
    }
  }, []);

  useEffect(() => {
    void load(Boolean(cached));
  }, [load]);

  const totalSubmissions = forms.reduce((acc, f) => acc + f.total_count, 0);
  const totalUnread = forms.reduce((acc, f) => acc + f.unread_count, 0);
  const totalReview = forms.reduce((acc, f) => acc + f.review_count, 0);

  const normalizedFilter = filter.trim().toLowerCase();
  const filteredForms = normalizedFilter
    ? forms.filter((form) =>
        [form.name, form.slug, form.description].some((value) =>
          value.toLowerCase().includes(normalizedFilter)
        )
      )
    : forms;
  const visibleForms = filteredForms.slice(0, visibleCount);
  const remaining = filteredForms.length - visibleForms.length;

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
            onClick={() => void load(true)}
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

      {forms.length > 0 && (
        <div className="stat-strip">
          <div className="stat-card">
            <div className="stat-label">表单总数</div>
            <div className="stat-value">{forms.length}</div>
          </div>
          <div className="stat-card">
            <div className="stat-label">累计提交 / 未读</div>
            <div className="stat-value">
              {totalSubmissions} / {totalUnread}
            </div>
          </div>
          <div className="stat-card">
            <div className="stat-label">待人工复核 / 异常</div>
            <div className="stat-value">{totalReview}</div>
          </div>
        </div>
      )}

      {error && <div className="alert alert-danger">{error}</div>}

      <div className="card">
        {!loading && forms.length > 0 && (
          <div className="toolbar">
            <div className="toolbar-row">
              <div className="input-action-row">
                <input
                  className="input input-sm input-search"
                  aria-label="筛选表单"
                  autoComplete="off"
                  placeholder="按名称、Slug 或简介筛选..."
                  value={filter}
                  onChange={(e) => setFilter(e.target.value)}
                />
              </div>
              <span className="text-muted">
                显示 {visibleForms.length} / {filteredForms.length} 个表单
                {forms.length > INITIAL_VISIBLE ? `（共 ${forms.length} 个）` : ''}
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
        ) : forms.length === 0 ? (
          <div className="empty-state">
            <p className="empty-title">还没有任何表单</p>
            <p className="empty-desc">创建第一个表单以获取公开提交 API 与前端接入代码。</p>
            <Link to="/admin/forms/new" className="btn btn-primary">
              <Plus size={15} />
              <span>新建表单</span>
            </Link>
          </div>
        ) : filteredForms.length === 0 ? (
          <div className="empty-state">
            <p className="empty-title">没有匹配的表单</p>
            <p className="empty-desc">调整筛选关键字，或清空筛选查看全部表单。</p>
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
                  {visibleForms.map((form) => (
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
                          {form.enabled_hooks_count > 0 ? ` · ${form.enabled_hooks_count} Hooks` : ''}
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
                            <span className="badge badge-accent">{form.unread_count} 未读</span>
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
            {remaining > 0 && (
              <div className="card-footer">
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => setVisibleCount((prev) => prev + INITIAL_VISIBLE)}
                >
                  显示更多（剩余 {remaining} 个）
                </button>
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
}
