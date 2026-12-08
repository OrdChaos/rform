import { useCallback, useEffect, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { RefreshCw, RotateCw } from 'lucide-react';
import { Pagination } from '../components/Pagination';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, getCached, invalidateCache, setCached } from '../lib/api';
import { formatTime, outboxBadgeClass, outboxStatusLabel } from '../lib/format';
import type { OutboxRow, Pagination as PaginationMeta } from '../lib/types';

interface OutboxResponse {
  rows: OutboxRow[];
  pagination: PaginationMeta;
}

export function OutboxPage() {
  const [searchParams, setSearchParams] = useSearchParams();
  const { notify } = useAuth();
  const page = Math.max(1, Number(searchParams.get('page') ?? '1') || 1);
  const cacheKey = `outbox:${page}`;
  const cached = getCached<OutboxResponse>(cacheKey);

  const [data, setData] = useState<OutboxResponse | null>(cached ?? null);
  const [loading, setLoading] = useState(!cached);
  const [refreshing, setRefreshing] = useState(false);
  const [retryingId, setRetryingId] = useState('');
  const [error, setError] = useState('');

  const load = useCallback(
    async (background = false) => {
      if (background) setRefreshing(true);
      else setLoading(true);
      setError('');
      try {
        const res = await apiFetch<OutboxResponse>(
          `/api/admin/outbox${page > 1 ? `?page=${page}` : ''}`
        );
        setData(res);
        setCached(cacheKey, res);
      } catch (err) {
        setError(err instanceof Error ? err.message : '加载邮件队列失败');
      } finally {
        setLoading(false);
        setRefreshing(false);
      }
    },
    [page, cacheKey]
  );

  useEffect(() => {
    void load(Boolean(getCached(cacheKey)));
  }, [load, cacheKey]);

  const setPage = (nextPage: number) => {
    const next = new URLSearchParams();
    if (nextPage > 1) next.set('page', String(nextPage));
    setSearchParams(next);
  };

  const handleRetry = async (rowId: string) => {
    setRetryingId(rowId);
    try {
      await apiFetch(`/api/admin/outbox/${rowId}/retry`, { method: 'POST' });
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
          <p className="page-subtitle">查看表单提交通知邮件的投递状态与重试失败任务</p>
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
            <p className="empty-desc">配置通知邮箱后，新提交触发的通知邮件会记录在此。</p>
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
                      <Link to={`/admin/submissions/${row.submission_id}`}>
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

        {data && <Pagination pagination={data.pagination} onPageChange={setPage} />}
      </div>
    </div>
  );
}
