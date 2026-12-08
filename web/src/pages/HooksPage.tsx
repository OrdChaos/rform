import { useCallback, useEffect, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { RefreshCw, RotateCw } from 'lucide-react';
import { Pagination } from '../components/Pagination';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, getCached, invalidateCache, setCached } from '../lib/api';
import {
  formatTime,
  HOOK_STATUS_OPTIONS,
  hookStatusBadgeClass,
  hookStatusLabel,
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
  const page = Math.max(1, Number(searchParams.get('page') ?? '1') || 1);

  const qs = new URLSearchParams();
  if (statusFilter) qs.set('status', statusFilter);
  if (page > 1) qs.set('page', String(page));
  const cacheKey = `hooks:${qs.toString()}`;
  const cached = getCached<HooksResponse>(cacheKey);

  const [data, setData] = useState<HooksResponse | null>(cached ?? null);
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
        const res = await apiFetch<HooksResponse>(
          `/api/admin/hooks${qs.toString() ? `?${qs.toString()}` : ''}`
        );
        setData(res);
        setCached(cacheKey, res);
      } catch (err) {
        setError(err instanceof Error ? err.message : '加载 Hook 任务失败');
      } finally {
        setLoading(false);
        setRefreshing(false);
      }
    },
    [cacheKey]
  );

  useEffect(() => {
    void load(Boolean(getCached(cacheKey)));
  }, [load, cacheKey]);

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
      await apiFetch(`/api/admin/hooks/${jobId}/retry`, { method: 'POST' });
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
                        <Link to={`/admin/submissions/${row.submission_id}`}>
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

        {data && <Pagination pagination={data.pagination} onPageChange={setPage} />}
      </div>
    </div>
  );
}
