import { FormEvent, useState } from 'react';
import { Link, useNavigate } from 'react-router-dom';
import { Search } from 'lucide-react';
import { ApiError, apiFetch } from '../lib/api';
import {
  formatTime,
  hookStatusBadgeClass,
  hookStatusLabel,
  statusBadgeClass,
  statusLabel,
} from '../lib/format';
import type { LookupMatch } from '../lib/types';

export function LookupPage() {
  const navigate = useNavigate();
  const [query, setQuery] = useState('');
  const [searching, setSearching] = useState(false);
  const [error, setError] = useState('');
  const [searched, setSearched] = useState(false);
  const [matches, setMatches] = useState<LookupMatch[]>([]);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    const trimmed = query.trim();
    if (!trimmed) return;
    setSearching(true);
    setError('');
    setSearched(true);
    try {
      const res = await apiFetch<{ exact: string | null; matches: LookupMatch[] }>(
        `/api/admin/submissions?q=${encodeURIComponent(trimmed)}`
      );
      if (res.exact) {
        navigate(`/admin/submissions/${encodeURIComponent(res.exact)}`);
        return;
      }
      setMatches(res.matches);
      if (res.matches.length === 0) {
        setError('没有找到匹配的提交记录');
      }
    } catch (err) {
      setMatches([]);
      setError(err instanceof ApiError ? err.message : '查找失败');
    } finally {
      setSearching(false);
    }
  };

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <h1 className="page-title">查找提交</h1>
          <p className="page-subtitle">输入完整提交 UUID 或至少 8 位前缀快速定位</p>
        </div>
      </div>

      <div className="card">
        <div className="card-body">
          <form className="form-stack" onSubmit={handleSubmit}>
            <div className="field">
              <label htmlFor="lookup-q">提交 ID / 前缀</label>
              <div className="input-action-row">
                <input
                  id="lookup-q"
                  className="input mono"
                  autoComplete="off"
                  placeholder="例如：8f3a1c2d 或完整 UUID"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                />
                <button type="submit" className="btn btn-primary" disabled={searching}>
                  <Search size={14} />
                  <span>{searching ? '查找中...' : '查找'}</span>
                </button>
              </div>
            </div>
            {error && <div className="alert alert-danger">{error}</div>}
          </form>
        </div>

        {searched && matches.length > 0 && (
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>提交 ID</th>
                  <th>状态</th>
                  <th>Hook 审核</th>
                  <th>提交时间</th>
                  <th className="col-actions">操作</th>
                </tr>
              </thead>
              <tbody>
                {matches.map((item) => (
                  <tr key={item.id}>
                    <td className="mono">
                      <Link to={`/admin/submissions/${encodeURIComponent(item.id)}`}>{item.id}</Link>
                    </td>
                    <td>
                      <span className={statusBadgeClass(item.status)}>
                        {statusLabel(item.status)}
                      </span>
                    </td>
                    <td>
                      <span className={hookStatusBadgeClass(item.hook_status)}>
                        {hookStatusLabel(item.hook_status)}
                      </span>
                    </td>
                    <td className="mono text-muted">{formatTime(item.created_at)}</td>
                    <td className="col-actions">
                      <Link
                        to={`/admin/submissions/${encodeURIComponent(item.id)}`}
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
      </div>
    </div>
  );
}
