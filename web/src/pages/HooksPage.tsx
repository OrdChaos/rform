import { useCallback, useEffect, useRef, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { RefreshCw, RotateCw } from 'lucide-react';
import { Pagination, PaginationFallback } from '../components/Pagination';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, getCached, invalidateCache, setCached } from '../lib/api';
import {
  formatTime,
  HOOK_STATUS_OPTIONS,
  hookStatusBadgeClass,
  hookStatusLabel,
  parsePageParam,
} from '../lib/format';
import type { HookQueueRow, Pagination as PaginationMeta } from '../lib/types';

interface HooksResponse {
  rows: HookQueueRow[];
  status_filter: string;
  pagination: PaginationMeta;
}

export function HooksPage() {
  const [searchParams, setSearchParams] = useSearchParams();
  const { notify } = useAuth();
  const statusFilter = searchParams.get('status') ?? '';
  const page = parsePageParam(searchParams.get('page'));
  const reqRef = useRef(0);

  const qs = new URLSearchParams();
  if (statusFilter) qs.set('status', statusFilter);
  if (page > 1) qs.set('page', String(page));
  const queryString = qs.toString();
  const cacheKey = `hooks:${queryString}`;

  const [data, setData] = useState<HooksResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [retryingId, setRetryingId] = useState('');
  const [error, setError] = useState('');

  const load = useCallback(
    async (background = false, signal?: AbortSignal) => {
      const reqId = ++reqRef.current;
      if (background) setRefreshing(true);
      else setLoading(true);
      setError('');
      try {
        const res = await apiFetch<HooksResponse>(
          `/api/admin/hooks${queryString ? `?${queryString}` : ''}`,
          { signal }
        );
        if (signal?.aborted || reqId !== reqRef.current) return;
        setData(res);
        setCached(cacheKey, res);
      } catch (err) {
        if (signal?.aborted || reqId !== reqRef.current) return;
        setError(err instanceof Error ? err.message : '加载 Hook 任务失败');
      } finally {
        if (reqId === reqRef.current && !signal?.aborted) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [cacheKey, queryString]
  );

  useEffect(() => {
    const controller = new AbortController();
    const cached = getCached<HooksResponse>(cacheKey);
    setData(cached ?? null);
    setError('');
    setLoading(!cached);
    void load(Boolean(cached), controller.signal);
    return () => controller.abort();
  }, [load, cacheKey]);

  // Clamp an out-of-range `?page=` once the server reports the real page count.
  useEffect(() => {
    if (!data) return;
    const totalPages = Math.max(1, Math.trunc(data.pagination.total_pages) || 1);
    if (page <= totalPages) return;
    const next = new URLSearchParams(searchParams);
    if (totalPages > 1) next.set('page', String(totalPages));
    else next.delete('page');
    setSearchParams(next, { replace: true });
  }, [data, page, searchParams, setSearchParams]);

  const setFilter = (nextStatus: string) => {
    const next = new URLSearchParams();
    if (nextStatus) next.set('status', nextStatus);
    setSearchParams(next);
  };

  const setPage = (nextPage: number) => {
    const next = new URLSearchParams(searchParams);
    if (nextPage <= 1) next.delete('page');
    else next.set('page', String(nextPage));
    setSearchParams(next);
  };

  const handleRetry = async (jobId: string) => {
    setRetryingId(jobId);
    try {
      await apiFetch(`/api/admin/hooks/${encodeURIComponent(jobId)}/retry`, {
        method: 'POST',
      });
      invalidateCache('hooks:');
      notify('已重新加入执行队列');
      await load(true);
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '重试失败', 'danger');
    } finally {
      setRetryingId('');
    }
  };

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <h1 className="page-title">Hook 任务</h1>
          <p className="page-subtitle">监控异步 LLM 审核与 Webhook 投递状态，支持单条重试</p>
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
        </div>
      </div>

      {error && <div className="alert alert-danger">{error}</div>}

      <div className="card">
        <div className="toolbar">
          <div className="filter-pills">
            <button
              type="button"
              className={`pill${statusFilter === '' ? ' active' : ''}`}
              onClick={() => setFilter('')}
            >
              全部
            </button>
            {HOOK_STATUS_OPTIONS.map((opt) => (
              <button
                key={opt.value}
                type="button"
                className={`pill${statusFilter === opt.value ? ' active' : ''}`}
                onClick={() => setFilter(opt.value)}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>

        {loading ? (
          <div className="skeleton-stack">
            <div className="skeleton-bar" />
            <div className="skeleton-bar skeleton-bar-mid" />
          </div>
        ) : !data || data.rows.length === 0 ? (
          <div className="empty-state">
            <p className="empty-title">暂无 Hook 任务记录</p>
            <p className="empty-desc">表单配置并触发异步 Hook 后，执行状态会显示在这里。</p>
          </div>
        ) : (
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>表单 / 提交</th>
                  <th>Hook</th>
                  <th>状态</th>
                  <th>尝试</th>
                  <th>详情 / 错误</th>
                  <th>更新时间</th>
                  <th className="col-actions">操作</th>
                </tr>
              </thead>
              <tbody>
                {data.rows.map((row) => (
                  <tr key={row.id}>
                    <td>
                      <div className="cell-primary">{row.form_name}</div>
                      <div className="cell-sub mono">
                        <Link
                          to={`/admin/submissions/${encodeURIComponent(row.submission_id)}`}
                        >
                          {row.submission_id.slice(0, 8)}
                        </Link>
                      </div>
                    </td>
                    <td>
                      <div className="mono cell-primary">{row.hook_id}</div>
                      <div className="cell-sub">{row.hook_type}</div>
                    </td>
                    <td>
                      <span className={hookStatusBadgeClass(row.status)}>
                        {hookStatusLabel(row.status)}
                      </span>
                    </td>
                    <td className="mono">{row.attempts}</td>
                    <td>
                      {row.last_error ? (
                        <div className="cell-error">{row.last_error}</div>
                      ) : row.reason ? (
                        <div className="cell-sub">{row.reason}</div>
                      ) : (
                        <span className="text-muted">—</span>
                      )}
                    </td>
                    <td className="mono text-muted">{formatTime(row.updated_at)}</td>
                    <td className="col-actions">
                      {row.can_retry && (
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={retryingId === row.id}
                          onClick={() => void handleRetry(row.id)}
                        >
                          <RotateCw size={13} />
                          <span>{retryingId === row.id ? '重试中' : '重试'}</span>
                        </button>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        {data ? (
          <Pagination pagination={data.pagination} onPageChange={setPage} />
        ) : error ? (
          <PaginationFallback page={page} onPageChange={setPage} />
        ) : null}
      </div>
    </div>
  );
}
