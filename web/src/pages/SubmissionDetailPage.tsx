import { FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import { Link, useNavigate, useParams } from 'react-router-dom';
import { CheckCircle2, RotateCw, Save, Trash2, XCircle } from 'lucide-react';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, getCached, invalidateCache, setCached } from '../lib/api';
import {
  formatTime,
  hookStatusBadgeClass,
  hookStatusLabel,
  statusBadgeClass,
  statusLabel,
} from '../lib/format';
import type { AdminFieldItem, SubmissionDetailResponse } from '../lib/types';

function toAdminFieldMap(fields: AdminFieldItem[] | undefined): Record<string, unknown> {
  return Object.fromEntries((fields ?? []).map((field) => [field.name, field.value]));
}

/**
 * Route-param wrapper: remounting on `id` guarantees that no detail, notes,
 * status or payload from submission A can ever be shown/patched for B.
 */
export function SubmissionDetailPage() {
  const { id } = useParams<{ id: string }>();
  return <SubmissionDetail key={id ?? 'missing'} id={id} />;
}

function SubmissionDetail({ id }: { id: string | undefined }) {
  const navigate = useNavigate();
  const { notify } = useAuth();
  const reqRef = useRef(0);

  const cacheKey = id ? `sub:${id}` : '';
  const cached = cacheKey ? getCached<SubmissionDetailResponse>(cacheKey) : undefined;
  const [detail, setDetail] = useState<SubmissionDetailResponse | null>(cached ?? null);
  const [loading, setLoading] = useState(!cached);
  const [error, setError] = useState('');

  const [status, setStatus] = useState(cached?.submission.status ?? 'new');
  const [notes, setNotes] = useState(cached?.submission.notes ?? '');
  const [adminFieldValues, setAdminFieldValues] = useState<Record<string, unknown>>(() =>
    toAdminFieldMap(cached?.admin_fields)
  );
  const [saving, setSaving] = useState(false);
  const [hookBusy, setHookBusy] = useState(false);
  const [deleting, setDeleting] = useState(false);

  const applyDetail = useCallback((res: SubmissionDetailResponse) => {
    setDetail(res);
    setStatus(res.submission.status);
    setNotes(res.submission.notes);
    setAdminFieldValues(toAdminFieldMap(res.admin_fields));
    setCached(`sub:${res.submission.id}`, res);
  }, []);

  const load = useCallback(
    async (submissionId: string, signal?: AbortSignal) => {
      const reqId = ++reqRef.current;
      setError('');
      try {
        const res = await apiFetch<SubmissionDetailResponse>(
          `/api/admin/submissions/${encodeURIComponent(submissionId)}`,
          { signal }
        );
        if (signal?.aborted || reqId !== reqRef.current) return;
        applyDetail(res);
      } catch (err) {
        if (signal?.aborted || reqId !== reqRef.current) return;
        setError(err instanceof Error ? err.message : '加载提交详情失败');
      } finally {
        if (reqId === reqRef.current && !signal?.aborted) setLoading(false);
      }
    },
    [applyDetail]
  );

  useEffect(() => {
    if (!id) {
      setLoading(false);
      return;
    }
    const controller = new AbortController();
    void load(id, controller.signal);
    return () => controller.abort();
  }, [id, load]);

  const retry = () => {
    if (!id) return;
    setLoading(!detail);
    void load(id);
  };

  // Only allow mutating the record that is actually loaded for this route.
  const ready = Boolean(id) && detail?.submission.id === id;

  const handleSave = async (e: FormEvent, goBack = false) => {
    e.preventDefault();
    if (!id || !detail || !ready) return;
    setSaving(true);
    try {
      const hasAdminFields = (detail.admin_fields ?? []).length > 0;
      const body: Record<string, unknown> = { status, notes };
      if (hasAdminFields) {
        body.payload = adminFieldValues;
      }
      const res = await apiFetch<SubmissionDetailResponse>(
        `/api/admin/submissions/${encodeURIComponent(id)}`,
        { method: 'PATCH', body }
      );
      applyDetail(res);
      invalidateCache(`subs:${detail.form.id}:`);
      invalidateCache('forms:');
      notify('已保存状态与备注');
      if (goBack) {
        navigate(`/admin/forms/${encodeURIComponent(detail.form.id)}/submissions`);
      }
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '保存失败', 'danger');
    } finally {
      setSaving(false);
    }
  };

  const handleHookDecision = async (decision: 'approve' | 'reject' | 'retry') => {
    if (!id || !detail || !ready) return;
    setHookBusy(true);
    try {
      const res = await apiFetch<SubmissionDetailResponse>(
        `/api/admin/submissions/${encodeURIComponent(id)}/hook`,
        { method: 'POST', body: { decision } }
      );
      applyDetail(res);
      invalidateCache(`subs:${detail.form.id}:`);
      invalidateCache('forms:');
      invalidateCache('hooks:');
      notify(
        decision === 'approve'
          ? '已人工标记通过'
          : decision === 'reject'
            ? '已人工标记拒绝'
            : '已重新加入 Hook 执行队列'
      );
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '审核操作失败', 'danger');
    } finally {
      setHookBusy(false);
    }
  };

  const handleDelete = async () => {
    if (!id || !detail || !ready) return;
    if (!window.confirm('确定彻底删除这条提交记录？此操作不可恢复。')) return;
    setDeleting(true);
    try {
      await apiFetch(`/api/admin/submissions/${encodeURIComponent(id)}`, { method: 'DELETE' });
      invalidateCache(`sub:${id}`);
      invalidateCache(`subs:${detail.form.id}:`);
      invalidateCache('forms:');
      notify('提交记录已删除');
      navigate(`/admin/forms/${encodeURIComponent(detail.form.id)}/submissions`, {
        replace: true,
      });
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '删除失败', 'danger');
    } finally {
      setDeleting(false);
    }
  };

  if (loading && !detail) {
    return (
      <div className="card">
        <div className="skeleton-stack">
          <div className="skeleton-bar skeleton-bar-short" />
          <div className="skeleton-bar" />
          <div className="skeleton-bar skeleton-bar-mid" />
        </div>
      </div>
    );
  }

  if (!detail) {
    return (
      <div className="form-stack">
        <div className="alert alert-danger">{error || '提交记录不存在'}</div>
        <div className="page-actions">
          <button type="button" className="btn btn-primary" onClick={retry}>
            重试
          </button>
          <Link to="/admin/forms" className="btn">
            返回表单列表
          </Link>
        </div>
      </div>
    );
  }

  const { submission, form, payload_rows, hook_jobs, has_enabled_hooks } = detail;

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <div className="breadcrumb">
            <Link to="/admin/forms">表单</Link>
            <span>/</span>
            <Link to={`/admin/forms/${encodeURIComponent(form.id)}/submissions`}>
              {form.name}
            </Link>
            <span>/</span>
            <span className="mono">{submission.id.slice(0, 8)}</span>
          </div>
          <h1 className="page-title">
            <span>提交详情</span>
            <span className={statusBadgeClass(submission.status)}>
              {submission.status_label || statusLabel(submission.status)}
            </span>
            <span className={hookStatusBadgeClass(submission.hook_status)}>
              {hookStatusLabel(submission.hook_status)}
            </span>
          </h1>
        </div>
        <div className="page-actions">
          <Link to={`/admin/forms/${encodeURIComponent(form.id)}/submissions`} className="btn">
            返回收件箱
          </Link>
        </div>
      </div>

      {error && <div className="alert alert-danger">{error}</div>}

      {!ready && (
        <div className="alert alert-warn">
          当前记录的 ID 与路由不一致，已禁用保存操作。请重新加载页面。
        </div>
      )}

      <div className="detail-grid">
        <div className="detail-col">
          <section className="card">
            <div className="card-header">
              <h2 className="card-title">提交内容</h2>
            </div>
            <div className="kv-list">
              {payload_rows.length === 0 ? (
                <div className="empty-state">
                  <p className="empty-desc">无结构化字段内容</p>
                </div>
              ) : (
                payload_rows.map((row) => (
                  <div key={row.name} className="kv-row">
                    <div className="kv-key">
                      <div className="kv-key-head">
                        <span>{row.label}</span>
                        {row.admin_only && <span className="badge">仅管理员</span>}
                      </div>
                      <div className="mono">{row.name}</div>
                    </div>
                    <div className="kv-val">{row.value}</div>
                  </div>
                ))
              )}
            </div>
          </section>

          <details className="collapsible">
            <summary>查看原始 JSON 载荷</summary>
            <div className="collapsible-body">
              <pre className="code-block">{JSON.stringify(submission.payload, null, 2)}</pre>
            </div>
          </details>
        </div>

        <div className="detail-col">
          <section className="card">
            <div className="card-header">
              <h2 className="card-title">处理状态与备注</h2>
            </div>
            <form className="card-body form-stack" onSubmit={(e) => void handleSave(e, false)}>
              {(detail.admin_fields ?? []).length > 0 && (
                <div className="admin-fields">
                  <div className="admin-fields-title">管理员字段</div>
                  {(detail.admin_fields ?? []).map((field) => (
                    <div className="field" key={field.name}>
                      {field.kind === 'checkbox' ? (
                        <label className="checkbox-row" htmlFor={`admin-${field.name}`}>
                          <input
                            id={`admin-${field.name}`}
                            type="checkbox"
                            checked={Boolean(adminFieldValues[field.name])}
                            onChange={(e) =>
                              setAdminFieldValues((prev) => ({
                                ...prev,
                                [field.name]: e.target.checked,
                              }))
                            }
                          />
                          <span>
                            {field.label}
                            {field.required ? ' *' : ''}
                          </span>
                        </label>
                      ) : (
                        <>
                          <label htmlFor={`admin-${field.name}`}>
                            {field.label}
                            {field.required ? ' *' : ''}
                          </label>
                          {field.kind === 'select' ? (
                            <select
                              id={`admin-${field.name}`}
                              className="select"
                              value={String(adminFieldValues[field.name] ?? '')}
                              onChange={(e) =>
                                setAdminFieldValues((prev) => ({
                                  ...prev,
                                  [field.name]: e.target.value,
                                }))
                              }
                            >
                              <option value="">—</option>
                              {field.options.map((option) => (
                                <option key={option} value={option}>
                                  {option}
                                </option>
                              ))}
                            </select>
                          ) : field.kind === 'textarea' ? (
                            <textarea
                              id={`admin-${field.name}`}
                              className="textarea"
                              rows={3}
                              maxLength={field.max_length}
                              value={String(adminFieldValues[field.name] ?? '')}
                              onChange={(e) =>
                                setAdminFieldValues((prev) => ({
                                  ...prev,
                                  [field.name]: e.target.value,
                                }))
                              }
                            />
                          ) : (
                            <input
                              id={`admin-${field.name}`}
                              className="input"
                              type={
                                field.kind === 'email'
                                  ? 'email'
                                  : field.kind === 'url'
                                    ? 'url'
                                    : 'text'
                              }
                              maxLength={field.max_length}
                              value={String(adminFieldValues[field.name] ?? '')}
                              onChange={(e) =>
                                setAdminFieldValues((prev) => ({
                                  ...prev,
                                  [field.name]: e.target.value,
                                }))
                              }
                            />
                          )}
                        </>
                      )}
                    </div>
                  ))}
                </div>
              )}
              <div className="field">
                <label htmlFor="sub-status">状态</label>
                <select
                  id="sub-status"
                  className="select"
                  value={status}
                  onChange={(e) => setStatus(e.target.value)}
                >
                  {(detail.statuses ?? []).map((opt) => (
                    <option key={opt.key} value={opt.key}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </div>
              <div className="field">
                <label htmlFor="sub-notes">内部备注</label>
                <textarea
                  id="sub-notes"
                  className="textarea"
                  rows={4}
                  value={notes}
                  placeholder="仅管理员可见的处理备注..."
                  onChange={(e) => setNotes(e.target.value)}
                />
              </div>
              <div className="page-actions">
                <button type="submit" className="btn btn-primary" disabled={saving || !ready}>
                  <Save size={14} />
                  <span>{saving ? '保存中...' : '保存'}</span>
                </button>
                <button
                  type="button"
                  className="btn"
                  disabled={saving || !ready}
                  onClick={(e) => void handleSave(e, true)}
                >
                  保存并返回
                </button>
              </div>
            </form>
          </section>

          {(has_enabled_hooks || hook_jobs.length > 0 || submission.hook_status !== 'none') && (
            <section className="card">
              <div className="card-header">
                <h2 className="card-title">异步 Hook 审核</h2>
                <span className={hookStatusBadgeClass(submission.hook_status)}>
                  {hookStatusLabel(submission.hook_status)}
                </span>
              </div>
              <div className="card-body form-stack">
                <div className="page-actions">
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={hookBusy || !ready}
                    onClick={() => void handleHookDecision('approve')}
                  >
                    <CheckCircle2 size={14} />
                    <span>人工通过</span>
                  </button>
                  <button
                    type="button"
                    className="btn btn-sm btn-danger"
                    disabled={hookBusy || !ready}
                    onClick={() => void handleHookDecision('reject')}
                  >
                    <XCircle size={14} />
                    <span>人工拒绝</span>
                  </button>
                  {has_enabled_hooks && (
                    <button
                      type="button"
                      className="btn btn-sm"
                      disabled={hookBusy || !ready}
                      onClick={() => void handleHookDecision('retry')}
                    >
                      <RotateCw size={14} />
                      <span>重试 Hook</span>
                    </button>
                  )}
                </div>

                {hook_jobs.length > 0 && (
                  <div className="form-stack">
                    {hook_jobs.map((job) => (
                      <div key={job.id} className="job-item">
                        <div className="job-head">
                          <span className="mono cell-primary">{job.hook_id}</span>
                          <span className={hookStatusBadgeClass(job.status)}>
                            {hookStatusLabel(job.status)}
                          </span>
                        </div>
                        <div className="cell-sub">
                          类型：{job.hook_type} · 尝试 {job.attempts} 次 · 更新于 {formatTime(job.updated_at)}
                        </div>
                        {job.reason && <div className="cell-sub">理由：{job.reason}</div>}
                        {job.labels && <div className="cell-sub">标签：{job.labels}</div>}
                        {job.last_error && <div className="cell-error">{job.last_error}</div>}
                      </div>
                    ))}
                  </div>
                )}
              </div>
            </section>
          )}

          <section className="card">
            <div className="card-header">
              <h2 className="card-title">元数据</h2>
            </div>
            <div className="card-body">
              <div className="meta-list">
                <div className="meta-row">
                  <span className="meta-label">提交 ID</span>
                  <span className="meta-value mono">{submission.id}</span>
                </div>
                <div className="meta-row">
                  <span className="meta-label">提交时间</span>
                  <span className="meta-value mono">{formatTime(submission.created_at)}</span>
                </div>
                <div className="meta-row">
                  <span className="meta-label">更新时间</span>
                  <span className="meta-value mono">{formatTime(submission.updated_at)}</span>
                </div>
                <div className="meta-row">
                  <span className="meta-label">来源 IP</span>
                  <span className="meta-value mono">{submission.ip ?? '—'}</span>
                </div>
                <div className="meta-row">
                  <span className="meta-label">User-Agent</span>
                  <span className="meta-value">{submission.user_agent ?? '—'}</span>
                </div>
              </div>
            </div>
            <div className="card-footer">
              <span className="text-muted">危险操作</span>
              <button
                type="button"
                className="btn btn-sm btn-danger"
                disabled={deleting || !ready}
                onClick={() => void handleDelete()}
              >
                <Trash2 size={13} />
                <span>{deleting ? '删除中...' : '删除记录'}</span>
              </button>
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}
