import { FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import { Link, useNavigate, useSearchParams } from 'react-router-dom';
import { FolderTree, Plus, RefreshCw, X } from 'lucide-react';
import { Pagination, PaginationFallback } from '../components/Pagination';
import { useAuth } from '../context/AuthContext';
import { apiFetch } from '../lib/api';
import { formatTime, parsePageParam } from '../lib/format';
import {
  GROUP_TEMPLATE_EXAMPLE,
  parseGroupTemplate,
  templateToJson,
} from '../lib/groupTemplate';
import type {
  CreateFormGroupResponse,
  FormGroupListResponse,
  GroupTemplate,
} from '../lib/types';

const SLUG_PATTERN = /^[a-z0-9][a-z0-9-]*$/;

export function FormGroupsPage() {
  const navigate = useNavigate();
  const { notify } = useAuth();
  const [searchParams, setSearchParams] = useSearchParams();
  const page = parsePageParam(searchParams.get('page'));

  const [data, setData] = useState<FormGroupListResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState('');
  const reqRef = useRef(0);

  const [showCreate, setShowCreate] = useState(false);
  const [createName, setCreateName] = useState('');
  const [createSlug, setCreateSlug] = useState('');
  const [createTemplate, setCreateTemplate] = useState(() => templateToJson(GROUP_TEMPLATE_EXAMPLE));
  const [createError, setCreateError] = useState('');
  const [creating, setCreating] = useState(false);

  const load = useCallback(
    async (background = false, signal?: AbortSignal) => {
      const reqId = ++reqRef.current;
      if (background) setRefreshing(true);
      else {
        setLoading(true);
        setData(null);
      }
      setError('');
      try {
        const res = await apiFetch<FormGroupListResponse>(
          `/api/admin/form-groups?page=${page}`,
          { signal }
        );
        if (signal?.aborted || reqId !== reqRef.current) return;
        setData(res);
      } catch (err) {
        if (signal?.aborted || reqId !== reqRef.current) return;
        setError(err instanceof Error ? err.message : '加载表单组列表失败');
      } finally {
        if (reqId === reqRef.current && !signal?.aborted) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [page]
  );

  useEffect(() => {
    const controller = new AbortController();
    void load(false, controller.signal);
    return () => controller.abort();
  }, [load]);

  // Keep `?page=` inside the range reported by the server.
  useEffect(() => {
    if (!data) return;
    const totalPages = Math.max(1, Math.trunc(data.pagination.total_pages) || 1);
    if (page <= totalPages) return;
    const next = new URLSearchParams(searchParams);
    if (totalPages > 1) next.set('page', String(totalPages));
    else next.delete('page');
    setSearchParams(next, { replace: true });
  }, [data, page, searchParams, setSearchParams]);

  const openCreate = () => {
    setCreateError('');
    setShowCreate(true);
  };

  const closeCreate = () => {
    if (creating) return;
    setShowCreate(false);
    setCreateError('');
  };

  const handleCreate = async (e: FormEvent) => {
    e.preventDefault();
    const name = createName.trim();
    const slug = createSlug.trim();
    if (!name) {
      setCreateError('请输入表单组名称');
      return;
    }
    if (!SLUG_PATTERN.test(slug) || slug.length > 64) {
      setCreateError('slug 只能包含小写字母、数字和连字符，且必须以字母或数字开头（最长 64 字符）');
      return;
    }

    let template: GroupTemplate;
    try {
      template = parseGroupTemplate(createTemplate);
    } catch (err) {
      setCreateError(err instanceof Error ? err.message : '模板 JSON 无效');
      return;
    }

    setCreating(true);
    setCreateError('');
    try {
      const res = await apiFetch<CreateFormGroupResponse>('/api/admin/form-groups', {
        method: 'POST',
        body: { name, slug, template },
      });
      notify('表单组已创建');
      navigate(`/admin/form-groups/${encodeURIComponent(res.group.id)}`);
    } catch (err) {
      setCreateError(err instanceof Error ? err.message : '创建表单组失败');
    } finally {
      setCreating(false);
    }
  };

  const groups = data?.groups ?? [];

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <h1 className="page-title">表单组</h1>
          <p className="page-subtitle">用一份模板管理一组表单，并集中处理组内收件箱</p>
        </div>
        <div className="page-actions">
          <button
            type="button"
            className="btn"
            disabled={refreshing}
            onClick={() => void load(Boolean(data), undefined)}
          >
            <RefreshCw size={14} />
            <span>{refreshing ? '刷新中' : '刷新'}</span>
          </button>
          <button type="button" className="btn btn-primary" onClick={openCreate}>
            <Plus size={15} />
            <span>新建表单组</span>
          </button>
        </div>
      </div>

      {showCreate && (
        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">新建表单组</h2>
              <p className="card-desc">
                创建后可继续在详情页编辑模板与批量生成表单。模板中每个字段都必须显式设置 sync。
              </p>
            </div>
            <button
              type="button"
              className="btn btn-ghost btn-icon"
              aria-label="关闭新建表单组"
              disabled={creating}
              onClick={closeCreate}
            >
              <X size={16} />
            </button>
          </div>
          <form className="card-body form-stack" onSubmit={(e) => void handleCreate(e)}>
            <div className="form-grid">
              <div className="field">
                <label htmlFor="group-name">名称</label>
                <input
                  id="group-name"
                  className="input"
                  required
                  maxLength={200}
                  value={createName}
                  placeholder="例如：博客评论"
                  onChange={(e) => setCreateName(e.target.value)}
                />
              </div>
              <div className="field">
                <label htmlFor="group-slug">Slug</label>
                <input
                  id="group-slug"
                  className="input mono"
                  required
                  maxLength={64}
                  value={createSlug}
                  placeholder="comments"
                  onChange={(e) => setCreateSlug(e.target.value)}
                />
                <span className="field-hint">仅支持小写字母、数字和连字符</span>
              </div>
            </div>

            <div className="field">
              <label htmlFor="group-template-create">模板 JSON</label>
              <textarea
                id="group-template-create"
                className="textarea textarea-mono template-editor"
                rows={20}
                spellCheck={false}
                value={createTemplate}
                onChange={(e) => setCreateTemplate(e.target.value)}
              />
              <span className="field-hint">
                follow 字段会随后续模板应用更新到现有表单；seedonce 字段只在创建表单时复制一次。
              </span>
            </div>

            {createError && <div className="alert alert-danger">{createError}</div>}

            <div className="page-actions">
              <button type="submit" className="btn btn-primary" disabled={creating}>
                {creating ? '创建中...' : '创建表单组'}
              </button>
              <button type="button" className="btn" disabled={creating} onClick={closeCreate}>
                取消
              </button>
            </div>
          </form>
        </section>
      )}

      {error && <div className="alert alert-danger">{error}</div>}

      <div className="card">
        <div className="card-header">
          <div>
            <h2 className="card-title">全部表单组</h2>
            <p className="card-desc">点击表单组进入模板、表单与收件箱管理</p>
          </div>
          {data && <span className="text-muted">共 {data.pagination.total_count} 个</span>}
        </div>

        {loading ? (
          <div className="skeleton-stack">
            <div className="skeleton-bar" />
            <div className="skeleton-bar skeleton-bar-mid" />
            <div className="skeleton-bar skeleton-bar-short" />
          </div>
        ) : groups.length === 0 ? (
          <div className="empty-state">
            <FolderTree size={30} />
            <p className="empty-title">还没有表单组</p>
            <p className="empty-desc">创建表单组后，可以用一份模板批量生成并维护多个表单。</p>
            <button type="button" className="btn btn-primary" onClick={openCreate}>
              <Plus size={15} />
              <span>新建表单组</span>
            </button>
          </div>
        ) : (
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>名称</th>
                  <th>表单数</th>
                  <th>模板版本</th>
                  <th>更新时间</th>
                  <th className="col-actions">操作</th>
                </tr>
              </thead>
              <tbody>
                {groups.map((group) => (
                  <tr key={group.id}>
                    <td>
                      <div className="cell-primary">
                        <Link to={`/admin/form-groups/${encodeURIComponent(group.id)}`}>
                          {group.name}
                        </Link>
                      </div>
                      <div className="cell-sub mono">{group.slug}</div>
                    </td>
                    <td>{group.form_count}</td>
                    <td>
                      <span className="badge">v{group.template_version}</span>
                    </td>
                    <td className="mono text-muted">{formatTime(group.updated_at)}</td>
                    <td className="col-actions">
                      <Link
                        to={`/admin/form-groups/${encodeURIComponent(group.id)}`}
                        className="btn btn-sm"
                      >
                        管理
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
            onPageChange={(nextPage) => {
              const next = new URLSearchParams(searchParams);
              if (nextPage > 1) next.set('page', String(nextPage));
              else next.delete('page');
              setSearchParams(next);
            }}
          />
        ) : error ? (
          <PaginationFallback
            page={page}
            onPageChange={(nextPage) => {
              const next = new URLSearchParams(searchParams);
              if (nextPage > 1) next.set('page', String(nextPage));
              else next.delete('page');
              setSearchParams(next);
            }}
          />
        ) : null}
      </div>
    </div>
  );
}
