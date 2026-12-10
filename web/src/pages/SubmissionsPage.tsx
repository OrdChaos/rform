import { FormEvent, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Link, useParams, useSearchParams } from 'react-router-dom';
import { Download, RefreshCw, Search, Settings2, Trash2 } from 'lucide-react';
import { Pagination, PaginationFallback } from '../components/Pagination';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, getCached, invalidateCache, setCached } from '../lib/api';
import {
  downloadBlob,
  formatTime,
  parsePageParam,
  safeFilenamePart,
  statusBadgeClass,
  statusLabel,
} from '../lib/format';
import type { SubmissionsListResponse } from '../lib/types';

type ExportFormat = 'csv' | 'json';

export function SubmissionsPage() {
  const { id } = useParams<{ id: string }>();
  return <SubmissionsList key={id ?? 'missing'} id={id} />;
}

function SubmissionsList({ id }: { id: string | undefined }) {
  const [searchParams, setSearchParams] = useSearchParams();
  const { notify } = useAuth();
  const reqRef = useRef(0);

  const statusFilter = searchParams.get('status') ?? '';
  const deletedOnly = searchParams.get('deleted_only') === 'true';
  const qParam = searchParams.get('q') ?? '';
  const pageParam = parsePageParam(searchParams.get('page'));

  const [searchInput, setSearchInput] = useState(qParam);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [bulkAction, setBulkAction] = useState(deletedOnly ? 'restore' : 'archived');
  const [bulkBusy, setBulkBusy] = useState(false);
  const [exporting, setExporting] = useState<ExportFormat | ''>('');

  const queryString = useMemo(() => {
    const p = new URLSearchParams();
    if (statusFilter) p.set('status', statusFilter);
    if (deletedOnly) p.set('deleted_only', 'true');
    if (qParam) p.set('q', qParam);
    if (pageParam > 1) p.set('page', String(pageParam));
    return p.toString();
  }, [statusFilter, deletedOnly, qParam, pageParam]);

  const cacheKey = `subs:${id ?? ''}:${queryString}`;
  const [data, setData] = useState<SubmissionsListResponse | null>(() =>
    getCached<SubmissionsListResponse>(cacheKey) ?? null
  );
  const [loading, setLoading] = useState(!getCached<SubmissionsListResponse>(cacheKey));
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState('');

  useEffect(() => {
    setSearchInput(qParam);
  }, [qParam]);

  useEffect(() => {
    setSelected(new Set());
    setBulkAction(deletedOnly ? 'restore' : 'archived');
    setExporting('');
  }, [id, deletedOnly]);

  useEffect(() => {
    if (deletedOnly) {
      if (!['restore', 'purge'].includes(bulkAction)) {
        setBulkAction('restore');
      }
      return;
    }
    const staticBulkActions = new Set(['soft_delete']);
    if (
      data?.statuses &&
      data.statuses.length > 0 &&
      !staticBulkActions.has(bulkAction) &&
      !data.statuses.some((s) => s.key === bulkAction)
    ) {
      setBulkAction('archived');
    }
  }, [data, bulkAction, deletedOnly]);

  const load = useCallback(
    async (background = false, signal?: AbortSignal) => {
      if (!id) return;
      const reqId = ++reqRef.current;
      if (background) setRefreshing(true);
      else setLoading(true);
      setError('');
      try {
        const url = `/api/admin/forms/${encodeURIComponent(id)}/submissions${
          queryString ? `?${queryString}` : ''
        }`;
        const res = await apiFetch<SubmissionsListResponse>(url, { signal });
        if (signal?.aborted || reqId !== reqRef.current) return;
        setData(res);
        setCached(cacheKey, res);
      } catch (err) {
        if (signal?.aborted || reqId !== reqRef.current) return;
        setError(err instanceof Error ? err.message : '加载提交列表失败');
      } finally {
        if (reqId === reqRef.current && !signal?.aborted) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [id, queryString, cacheKey]
  );

  useEffect(() => {
    const controller = new AbortController();
    const cached = getCached<SubmissionsListResponse>(cacheKey);
    setData(cached ?? null);
    setSelected(new Set());
    setError('');
    setLoading(!cached);
    void load(Boolean(cached), controller.signal);
    return () => controller.abort();
  }, [load, cacheKey]);

  useEffect(() => {
    if (!data) return;
    const totalPages = Math.max(1, Math.trunc(data.pagination.total_pages) || 1);
    if (pageParam <= totalPages) return;
    const next = new URLSearchParams(searchParams);
    if (totalPages > 1) next.set('page', String(totalPages));
    else next.delete('page');
    setSearchParams(next, { replace: true });
  }, [data, pageParam, searchParams, setSearchParams]);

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
  const hasExportFilters = Boolean(qParam.trim() || statusFilter);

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
    let confirmFlag = false;
    if (bulkAction === 'soft_delete') {
      if (!window.confirm(`确定将选中的 ${selected.size} 条提交移入回收站（软删除）？`)) {
        return;
      }
    } else if (bulkAction === 'purge') {
      const entered = window.prompt(
        `危险操作：彻底物理清理已选中的 ${selected.size} 条提交记录及关联事件/邮件/投递日志，不可恢复。\n请输入 PURGE 以确认：`
      );
      if (entered !== 'PURGE') {
        if (entered !== null) notify('输入不匹配，已取消清理', 'info');
        return;
      }
      confirmFlag = true;
    }
    setBulkBusy(true);
    try {
      await apiFetch(`/api/admin/forms/${encodeURIComponent(id)}/submissions/bulk`, {
        method: 'POST',
        body: { action: bulkAction, ids: Array.from(selected), confirm: confirmFlag },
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

  const buildExportPath = (format: ExportFormat): string | null => {
    if (!id) return null;
    const params = new URLSearchParams();
    params.set('format', format);
    if (statusFilter) params.set('status', statusFilter);
    if (qParam.trim()) params.set('q', qParam.trim());
    return `/api/admin/forms/${encodeURIComponent(id)}/submissions/export?${params.toString()}`;
  };

  const handleExport = async (format: ExportFormat) => {
    const path = buildExportPath(format);
    if (!path || exporting) return;
    setExporting(format);
    try {
      const res = await apiFetch(path, { raw: true });
      const blob = await res.blob();
      const slug = safeFilenamePart(data?.form.slug ?? '', '');
      const base = slug || `form-${(id ?? '').slice(0, 8)}`;
      downloadBlob(blob, `${base}-submissions.${format}`);
      notify(hasExportFilters ? '已导出当前筛选结果' : '已导出提交记录');
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '导出失败，请稍后重试', 'danger');
    } finally {
      setExporting('');
    }
  };

  const exportLabel = (format: ExportFormat) => {
    const name = format === 'csv' ? 'CSV' : 'JSON';
    if (exporting === format) return '导出中...';
    return hasExportFilters ? `导出筛选结果 ${name}` : `导出 ${name}`;
  };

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
          {!deletedOnly && (
            <>
              <button
                type="button"
                className="btn"
                disabled={exporting !== '' || !id}
                onClick={() => void handleExport('csv')}
              >
                <Download size={14} />
                <span>{exportLabel('csv')}</span>
              </button>
              <button
                type="button"
                className="btn"
                disabled={exporting !== '' || !id}
                onClick={() => void handleExport('json')}
              >
                <Download size={14} />
                <span>{exportLabel('json')}</span>
              </button>
            </>
          )}
          {id && (
            <Link to={`/admin/forms/${encodeURIComponent(id)}`} className="btn">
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
                role="tab"
                aria-selected={!deletedOnly && statusFilter === ''}
                className={`pill${!deletedOnly && statusFilter === '' ? ' active' : ''}`}
                onClick={() => updateParams({ status: null, deleted_only: null })}
              >
                全部
              </button>
              {statusOptions.map((opt) => (
                <button
                  key={opt.key}
                  type="button"
                  role="tab"
                  aria-selected={!deletedOnly && statusFilter === opt.key}
                  className={`pill${!deletedOnly && statusFilter === opt.key ? ' active' : ''}`}
                  onClick={() => updateParams({ status: opt.key, deleted_only: null })}
                >
                  {opt.label}
                </button>
              ))}
              <button
                type="button"
                role="tab"
                aria-selected={deletedOnly}
                className={`pill${deletedOnly ? ' active' : ''}`}
                onClick={() => updateParams({ status: null, deleted_only: 'true' })}
              >
                <Trash2 size={12} /> 回收站
                {data && data.deleted_count > 0 ? ` (${data.deleted_count})` : ''}
              </button>
            </div>

            <form className="filter-controls" onSubmit={handleSearch}>
              <div className="input-action-row">
                <input
                  className="input input-sm input-search"
                  aria-label="搜索提交内容"
                  autoComplete="off"
                  maxLength={200}
                  placeholder="搜索内容、ID、IP 或备注..."
                  value={searchInput}
                  onChange={(e) => setSearchInput(e.target.value)}
                />
                <button type="submit" className="btn btn-sm">
                  <Search size={13} />
                  <span>筛选</span>
                </button>
                {(hasExportFilters || searchInput.trim() !== '') && (
                  <button
                    type="button"
                    className="btn btn-sm btn-ghost"
                    onClick={() => {
                      setSearchInput('');
                      updateParams({ status: null, q: null });
                    }}
                  >
                    清空
                  </button>
                )}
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
            {deletedOnly ? (
              <>
                <option value="restore">恢复记录</option>
                <option value="purge">彻底物理清理（危险）</option>
              </>
            ) : (
              <>
                {statusOptions.map((opt) => (
                  <option key={opt.key} value={opt.key}>
                    设为状态：{opt.label}
                  </option>
                ))}
                <option value="soft_delete">移入回收站（软删除）</option>
              </>
            )}
          </select>
          <button
            type="button"
            className={
              bulkAction === 'purge' || bulkAction === 'soft_delete'
                ? 'btn btn-sm btn-danger'
                : 'btn btn-sm btn-primary'
            }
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
            <p className="empty-title">{deletedOnly ? '回收站为空' : '暂无匹配的提交记录'}</p>
            <p className="empty-desc">
              {deletedOnly
                ? '软删除的提交记录会暂存在此处，直到被恢复或超过宽限期被清理。'
                : '尝试切换筛选条件，或等待前端站点提交新数据。'}
            </p>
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
                  <th>来源 IP</th>
                  <th>{deletedOnly ? '删除时间' : '提交时间'}</th>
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
                        <Link
                          to={`/admin/submissions/${encodeURIComponent(row.id)}`}
                          className="cell-primary"
                        >
                          {row.summary}
                        </Link>
                      </div>
                      <div className="cell-sub mono">{row.id.slice(0, 8)}</div>
                    </td>
                    <td>
                      <span className={statusBadgeClass(row.status)}>
                        {row.status_label || statusLabel(row.status)}
                      </span>
                      {row.deleted_at && (
                        <>
                          {' '}
                          <span className="badge badge-danger">已软删除</span>
                        </>
                      )}
                    </td>
                    <td className="mono text-muted">{row.ip ?? '—'}</td>
                    <td className="mono text-muted">
                      {formatTime(deletedOnly ? row.deleted_at : row.created_at)}
                    </td>
                    <td className="col-actions">
                      <Link
                        to={`/admin/submissions/${encodeURIComponent(row.id)}`}
                        className="btn btn-sm"
                      >
                        查看
                      </Link>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        {data ? (
          <Pagination
            pagination={data.pagination}
            onPageChange={(nextPage) =>
              updateParams({ page: nextPage > 1 ? String(nextPage) : null })
            }
          />
        ) : error ? (
          <PaginationFallback
            page={pageParam}
            onPageChange={(nextPage) =>
              updateParams({ page: nextPage > 1 ? String(nextPage) : null })
            }
          />
        ) : null}
      </div>
    </div>
  );
}
