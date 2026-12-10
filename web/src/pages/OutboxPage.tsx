import { useCallback, useEffect, useRef, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { RefreshCw, RotateCw } from 'lucide-react';
import { Pagination, PaginationFallback } from '../components/Pagination';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, getCached, invalidateCache, setCached } from '../lib/api';
import { formatTime, outboxBadgeClass, outboxStatusLabel, parsePageParam } from '../lib/format';
import type { OutboxRow, Pagination as PaginationMeta } from '../lib/types';

interface OutboxResponse {
  rows: OutboxRow[];
  pagination: PaginationMeta;
}

export function OutboxPage() {
  const [searchParams, setSearchParams] = useSearchParams();
  const { notify } = useAuth();
  const page = parsePageParam(searchParams.get('page'));
  const cacheKey = `outbox:${page}`;
  const reqRef = useRef(0);

  const [data, setData] = useState<OutboxResponse | null>(null);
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
        const res = await apiFetch<OutboxResponse>(
          `/api/admin/outbox${page > 1 ? `?page=${page}` : ''}`,
          { signal }
        );
        if (signal?.aborted || reqId !== reqRef.current) return;
        setData(res);
        setCached(cacheKey, res);
      } catch (err) {
        if (signal?.aborted || reqId !== reqRef.current) return;
        setError(err instanceof Error ? err.message : '加载邮件队列失败');
      } finally {
        if (reqId === reqRef.current && !signal?.aborted) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [page, cacheKey]
  );

  useEffect(() => {
    const controller = new AbortController();
    const cached = getCached<OutboxResponse>(cacheKey);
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

  const setPage = (nextPage: number) => {
    const next = new URLSearchParams();
    if (nextPage > 1) next.set('page', String(nextPage));
    setSearchParams(next);
  };

  const handleRetry = async (rowId: string) => {
    setRetryingId(rowId);
    try {
      await apiFetch(`/api/admin/outbox/${encodeURIComponent(rowId)}/retry`, {
        method: 'POST',
      });
      invalidateCache('outbox:');
      notify('已重新加入发送队列');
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
          <h1 className="page-title">邮件队列</h1>
          <p className="page-subtitle">查看 Webhook send_email 动作入队的邮件投递状态与重试失败任务</p>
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
        {loading ? (
          <div className="skeleton-stack">
            <div className="skeleton-bar" />
            <div className="skeleton-bar skeleton-bar-mid" />
          </div>
        ) : !data || data.rows.length === 0 ? (
          <div className="empty-state">
            <p className="empty-title">邮件队列为空</p>
            <p className="empty-desc">在 Webhook 流水线中配置通用 send_email 动作后，出站邮件会记录在此。</p>
          </div>
        ) : (
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>提交</th>
                  <th>收件人</th>
                  <th>状态</th>
                  <th>尝试</th>
                  <th>错误信息</th>
                  <th>创建时间</th>
                  <th className="col-actions">操作</th>
                </tr>
              </thead>
              <tbody>
                {data.rows.map((row) => (
                  <tr key={row.id}>
                    <td className="mono">
                      <Link
                        to={`/admin/submissions/${encodeURIComponent(row.submission_id)}`}
                      >
                        {row.submission_id.slice(0, 8)}
                      </Link>
                    </td>
                    <td>{row.recipients}</td>
                    <td>
                      <span className={outboxBadgeClass(row.status)}>
                        {outboxStatusLabel(row.status)}
                      </span>
                    </td>
                    <td className="mono">{row.attempts}</td>
                    <td>
                      {row.last_error ? (
                        <div className="cell-error">{row.last_error}</div>
                      ) : (
                        <span className="text-muted">—</span>
                      )}
                    </td>
                    <td className="mono text-muted">{formatTime(row.created_at)}</td>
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
