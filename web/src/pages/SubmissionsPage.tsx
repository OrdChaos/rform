import { FormEvent, useCallback, useEffect, useMemo, useState } from 'react';
import { Link, useParams, useSearchParams } from 'react-router-dom';
import { Download, RefreshCw, Search, Settings2 } from 'lucide-react';
import { Pagination } from '../components/Pagination';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, getCached, invalidateCache, setCached } from '../lib/api';
import {
  formatTime,
  HOOK_STATUS_OPTIONS,
  hookStatusBadgeClass,
  hookStatusLabel,
  statusBadgeClass,
  statusLabel,
} from '../lib/format';
import type { SubmissionsListResponse } from '../lib/types';

export function SubmissionsPage() {
  const { id } = useParams<{ id: string }>();
  const [searchParams, setSearchParams] = useSearchParams();
  const { notify } = useAuth();

  const statusFilter = searchParams.get('status') ?? '';
  const hookStatusFilter = searchParams.get('hook_status') ?? '';
  const qParam = searchParams.get('q') ?? '';
  const pageParam = Math.max(1, Number(searchParams.get('page') ?? '1') || 1);

  const [searchInput, setSearchInput] = useState(qParam);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [bulkAction, setBulkAction] = useState('read');
  const [bulkBusy, setBulkBusy] = useState(false);

  const queryString = useMemo(() => {
    const p = new URLSearchParams();
    if (statusFilter) p.set('status', statusFilter);
    if (hookStatusFilter) p.set('hook_status', hookStatusFilter);
    if (qParam) p.set('q', qParam);
    if (pageParam > 1) p.set('page', String(pageParam));
    return p.toString();
  }, [statusFilter, hookStatusFilter, qParam, pageParam]);

  const cacheKey = `subs:${id}:${queryString}`;
  const cached = getCached<SubmissionsListResponse>(cacheKey);
  const [data, setData] = useState<SubmissionsListResponse | null>(cached ?? null);
  const [loading, setLoading] = useState(!cached);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState('');

  useEffect(() => {
    setSearchInput(qParam);
  }, [qParam]);

  useEffect(() => {
    const staticBulkActions = new Set(['hook_approve', 'hook_reject', 'hook_retry', 'delete']);
    if (
      data?.statuses &&
      data.statuses.length > 0 &&
      !staticBulkActions.has(bulkAction) &&
      !data.statuses.some((s) => s.key === bulkAction)
    ) {
      setBulkAction(data.statuses[0].key);
    }
  }, [data, bulkAction]);

  const load = useCallback(
    async (background = false) => {
      if (!id) return;
      if (background) setRefreshing(true);
      else setLoading(true);
      setError('');
      try {
        const url = `/api/admin/forms/${id}/submissions${queryString ? `?${queryString}` : ''}`;
        const res = await apiFetch<SubmissionsListResponse>(url);
        setData(res);
        setCached(cacheKey, res);
      } catch (err) {
        setError(err instanceof Error ? err.message : '加载提交列表失败');
      } finally {
        setLoading(false);
        setRefreshing(false);
      }
    },
    [id, queryString, cacheKey]
  );

  useEffect(() => {
    setSelected(new Set());
    void load(Boolean(getCached(cacheKey)));
  }, [load, cacheKey]);

  const updateParams = (patch: Record<string, string | null>) => {
    const next = new URLSearchParams(searchParams);
    for (const [k, v] of Object.entries(patch)) {
      if (!v) next.delete(k);
      else next.set(k, v);
    }
    if (!('page' in patch)) next.delete('page');
    setSearchParams(next);
  };

  const handleSearch = (e: FormEvent) => {
    e.preventDefault();
    updateParams({ q: searchInput.trim() || null });
  };

  const rows = data?.submissions ?? [];
  const statusOptions = data?.statuses ?? [];
  const allChecked = rows.length > 0 && rows.every((r) => selected.has(r.id));

  const toggleAll = () => {
    if (allChecked) {
      setSelected(new Set());
    } else {
      setSelected(new Set(rows.map((r) => r.id)));
    }
  };

  const toggleOne = (rowId: string) => {
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(rowId)) next.delete(rowId);
      else next.add(rowId);
      return next;
    });
  };

  const handleBulk = async () => {
    if (!id || selected.size === 0) return;
    if (bulkAction === 'delete' && !window.confirm(`确定彻底删除已选中的 ${selected.size} 条提交记录？`)) {
      return;
    }
    setBulkBusy(true);
    try {
      await apiFetch(`/api/admin/forms/${id}/submissions/bulk`, {
        method: 'POST',
        body: { action: bulkAction, ids: Array.from(selected) },
      });
      setSelected(new Set());
      invalidateCache(`subs:${id}:`);
      invalidateCache('forms:');
      notify('批量操作已执行');
      await load(true);
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '批量操作失败', 'danger');
    } finally {
      setBulkBusy(false);
    }
  };

  const exportQuery = new URLSearchParams();
  if (statusFilter) exportQuery.set('status', statusFilter);
  if (hookStatusFilter) exportQuery.set('hook_status', hookStatusFilter);
  const exportBase = `/api/admin/forms/${id}/submissions/export`;
  const csvHref = `${exportBase}?format=csv${exportQuery.toString() ? `&${exportQuery.toString()}` : ''}`;
  const jsonHref = `${exportBase}?format=json${exportQuery.toString() ? `&${exportQuery.toString()}` : ''}`;

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <div className="breadcrumb">
            <Link to="/admin/forms">表单</Link>
            <span>/</span>
            <span>{data?.form.name ?? '收件箱'}</span>
          </div>
          <h1 className="page-title">
            <span>{data?.form.name ?? '提交记录'}</span>
            {data?.form.slug && <code>{data.form.slug}</code>}
          </h1>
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
          <a href={csvHref} className="btn">
            <Download size={14} />
            <span>导出 CSV</span>
          </a>
          <a href={jsonHref} className="btn">
            <Download size={14} />
            <span>JSON</span>
          </a>
          {id && (
            <Link to={`/admin/forms/${id}`} className="btn">
              <Settings2 size={14} />
              <span>配置</span>
            </Link>
          )}
        </div>
      </div>

      {error && <div className="alert alert-danger">{error}</div>}

      <div className="card">
        <div className="toolbar">
          <div className="toolbar-row">
            <div className="filter-pills" role="tablist" aria-label="状态筛选">
              <button
                type="button"
                className={`pill${statusFilter === '' ? ' active' : ''}`}
                onClick={() => updateParams({ status: null })}
              >
                全部
              </button>
              {statusOptions.map((opt) => (
                <button
                  key={opt.key}
                  type="button"
                  className={`pill${statusFilter === opt.key ? ' active' : ''}`}
                  onClick={() => updateParams({ status: opt.key })}
                >
                  {opt.label}
                </button>
              ))}
            </div>

            <form className="filter-controls" onSubmit={handleSearch}>
              <select
                className="select select-sm select-compact"
                aria-label="审核状态筛选"
                value={hookStatusFilter}
                onChange={(e) => updateParams({ hook_status: e.target.value || null })}
              >
                <option value="">全部审核状态</option>
                <option value="none">未配置 Hook</option>
                {HOOK_STATUS_OPTIONS.filter((o) => o.value !== 'skipped').map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>

              <div className="input-action-row">
                <input
                  className="input input-sm input-search"
                  placeholder="搜索内容、ID、IP 或备注..."
                  value={searchInput}
                  onChange={(e) => setSearchInput(e.target.value)}
                />
                <button type="submit" className="btn btn-sm">
                  <Search size={13} />
                  <span>筛选</span>
                </button>
              </div>
            </form>
          </div>
        </div>

        <div className="bulk-bar">
          <span className="bulk-count">已选 {selected.size} 项</span>
          <select
            className="select select-sm select-compact"
            aria-label="批量操作"
            value={bulkAction}
            onChange={(e) => setBulkAction(e.target.value)}
          >
            {statusOptions.map((opt) => (
              <option key={opt.key} value={opt.key}>
                标记为{opt.label}
              </option>
            ))}
            <option value="hook_approve">审核：批量通过</option>
            <option value="hook_reject">审核：批量拒绝</option>
            <option value="hook_retry">审核：批量重试 Hook</option>
            <option value="delete">彻底删除</option>
          </select>
          <button
            type="button"
            className={bulkAction === 'delete' ? 'btn btn-sm btn-danger' : 'btn btn-sm btn-primary'}
            disabled={selected.size === 0 || bulkBusy}
            onClick={() => void handleBulk()}
          >
            {bulkBusy ? '执行中...' : '应用到已选'}
          </button>
        </div>

        {loading ? (
          <div className="skeleton-stack">
            <div className="skeleton-bar" />
            <div className="skeleton-bar skeleton-bar-mid" />
            <div className="skeleton-bar skeleton-bar-short" />
          </div>
        ) : rows.length === 0 ? (
          <div className="empty-state">
            <p className="empty-title">暂无匹配的提交记录</p>
            <p className="empty-desc">尝试切换筛选条件，或等待前端站点提交新数据。</p>
          </div>
        ) : (
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th className="col-check">
                    <input
                      type="checkbox"
                      aria-label="全选本页"
                      checked={allChecked}
                      onChange={toggleAll}
                    />
                  </th>
                  <th>内容摘要</th>
                  <th>状态</th>
                  <th>Hook 审核</th>
                  <th>来源 IP</th>
                  <th>提交时间</th>
                  <th className="col-actions">操作</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((row) => (
                  <tr key={row.id}>
                    <td className="col-check">
                      <input
                        type="checkbox"
                        aria-label={`选择 ${row.id}`}
                        checked={selected.has(row.id)}
                        onChange={() => toggleOne(row.id)}
                      />
                    </td>
                    <td>
                      <div className="cell-summary">
                        <Link to={`/admin/submissions/${row.id}`} className="cell-primary">
                          {row.summary}
                        </Link>
                      </div>
                      <div className="cell-sub mono">{row.id.slice(0, 8)}</div>
                    </td>
                    <td>
                      <span className={statusBadgeClass(row.status)}>
                        {row.status_label || statusLabel(row.status)}
                      </span>
                    </td>
                    <td>
                      <span className={hookStatusBadgeClass(row.hook_status)}>
                        {hookStatusLabel(row.hook_status)}
                      </span>
                    </td>
                    <td className="mono text-muted">{row.ip ?? '—'}</td>
                    <td className="mono text-muted">{formatTime(row.created_at)}</td>
                    <td className="col-actions">
                      <Link to={`/admin/submissions/${row.id}`} className="btn btn-sm">
                        查看
                      </Link>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        {data && (
          <Pagination
            pagination={data.pagination}
            onPageChange={(nextPage) => updateParams({ page: String(nextPage) })}
          />
        )}
      </div>
    </div>
  );
}
