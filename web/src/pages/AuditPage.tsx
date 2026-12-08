import { useCallback, useEffect, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { RefreshCw } from 'lucide-react';
import { Pagination } from '../components/Pagination';
import { apiFetch, getCached, setCached } from '../lib/api';
import { formatTime } from '../lib/format';
import type { AuditLogRow, Pagination as PaginationMeta } from '../lib/types';

interface AuditResponse {
  logs: AuditLogRow[];
  pagination: PaginationMeta;
}

export function AuditPage() {
  const [searchParams, setSearchParams] = useSearchParams();
  const page = Math.max(1, Number(searchParams.get('page') ?? '1') || 1);
  const cacheKey = `audit:${page}`;
  const cached = getCached<AuditResponse>(cacheKey);

  const [data, setData] = useState<AuditResponse | null>(cached ?? null);
  const [loading, setLoading] = useState(!cached);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState('');

  const load = useCallback(
    async (background = false) => {
      if (background) setRefreshing(true);
      else setLoading(true);
      setError('');
      try {
        const res = await apiFetch<AuditResponse>(
          `/api/admin/audit${page > 1 ? `?page=${page}` : ''}`
        );
        setData(res);
        setCached(cacheKey, res);
      } catch (err) {
        setError(err instanceof Error ? err.message : '加载审计日志失败');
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
                      {log.target_url ? (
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

        {data && <Pagination pagination={data.pagination} onPageChange={setPage} />}
      </div>
    </div>
  );
}
