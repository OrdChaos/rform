import { useCallback, useEffect, useRef, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { RefreshCw } from 'lucide-react';
import { Pagination, PaginationFallback } from '../components/Pagination';
import { apiFetch, getCached, setCached } from '../lib/api';
import { formatTime, parsePageParam } from '../lib/format';
import type { AuditLogRow, Pagination as PaginationMeta } from '../lib/types';

interface AuditResponse {
  logs: AuditLogRow[];
  pagination: PaginationMeta;
}

// Defense in depth: the server currently only emits these paths, but never
// hand arbitrary server data to a router Link.
const ADMIN_TARGET_RE = /^\/admin\/(forms|form-groups|submissions)\/[A-Za-z0-9-]+$/;

export function AuditPage() {
  const [searchParams, setSearchParams] = useSearchParams();
  const page = parsePageParam(searchParams.get('page'));
  const cacheKey = `audit:${page}`;
  const reqRef = useRef(0);

  const [data, setData] = useState<AuditResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState('');

  const load = useCallback(
    async (background = false, signal?: AbortSignal) => {
      const reqId = ++reqRef.current;
      if (background) setRefreshing(true);
      else setLoading(true);
      setError('');
      try {
        const res = await apiFetch<AuditResponse>(
          `/api/admin/audit${page > 1 ? `?page=${page}` : ''}`,
          { signal }
        );
        if (signal?.aborted || reqId !== reqRef.current) return;
        setData(res);
        setCached(cacheKey, res);
      } catch (err) {
        if (signal?.aborted || reqId !== reqRef.current) return;
        setError(err instanceof Error ? err.message : '加载审计日志失败');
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
    const cached = getCached<AuditResponse>(cacheKey);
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

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <h1 className="page-title">审计日志</h1>
          <p className="page-subtitle">记录登录、表单变更、导出与审核操作历史</p>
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
        ) : !data || data.logs.length === 0 ? (
          <div className="empty-state">
            <p className="empty-title">暂无审计记录</p>
          </div>
        ) : (
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>时间</th>
                  <th>操作者</th>
                  <th>动作</th>
                  <th>对象</th>
                  <th>详情</th>
                </tr>
              </thead>
              <tbody>
                {data.logs.map((log) => (
                  <tr key={log.id}>
                    <td className="mono text-muted">{formatTime(log.created_at)}</td>
                    <td>{log.admin_display}</td>
                    <td>
                      <span className="badge mono">{log.action}</span>
                    </td>
                    <td className="mono">
                      {log.target_url && ADMIN_TARGET_RE.test(log.target_url) ? (
                        <Link to={log.target_url}>
                          {log.target_type}:{log.target_id?.slice(0, 8)}
                        </Link>
                      ) : (
                        <span>
                          {log.target_type}
                          {log.target_id ? `:${log.target_id.slice(0, 8)}` : ''}
                        </span>
                      )}
                    </td>
                    <td className="text-muted">{log.detail ?? '—'}</td>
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
