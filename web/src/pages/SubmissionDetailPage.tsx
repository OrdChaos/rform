import { FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import { Link, useNavigate, useParams } from 'react-router-dom';
import { Archive, RotateCcw, RotateCw, Save, Trash2 } from 'lucide-react';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, getCached, invalidateCache, setCached } from '../lib/api';
import {
  deliveryStatusBadgeClass,
  deliveryStatusLabel,
  formatTime,
  statusBadgeClass,
  statusLabel,
} from '../lib/format';
import type { AdminFieldItem, SubmissionDetailResponse } from '../lib/types';

function toAdminFieldMap(fields: AdminFieldItem[] | undefined): Record<string, unknown> {
  return Object.fromEntries((fields ?? []).map((field) => [field.name, field.value]));
}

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
  const [adminFieldsDirty, setAdminFieldsDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [archiving, setArchiving] = useState(false);
  const [lifecycleBusy, setLifecycleBusy] = useState(false);
  const [retryingDeliveryId, setRetryingDeliveryId] = useState('');

  const applyDetail = useCallback((res: SubmissionDetailResponse) => {
    setDetail(res);
    setStatus(res.submission.status);
    setNotes(res.submission.notes);
    setAdminFieldValues(toAdminFieldMap(res.admin_fields));
    setAdminFieldsDirty(false);
    setCached(`sub:${res.submission.id}`, res);
  }, []);

  const updateAdminField = (name: string, value: unknown) => {
    setAdminFieldsDirty(true);
    setAdminFieldValues((prev) => ({ ...prev, [name]: value }));
  };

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

  const ready = Boolean(id) && detail?.submission.id === id;

  const handleSave = async (e: FormEvent, goBack = false) => {
    e.preventDefault();
    if (!id || !detail || !ready) return;
    setSaving(true);
    try {
      const hasAdminFields = (detail.admin_fields ?? []).length > 0;
      const body: Record<string, unknown> = {
        status,
        notes,
        version: detail.submission.version,
      };
      if (hasAdminFields && adminFieldsDirty) {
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

  const handleArchive = async () => {
    if (!id || !detail || !ready) return;
    setArchiving(true);
    try {
      const res = await apiFetch<SubmissionDetailResponse>(
        `/api/admin/submissions/${encodeURIComponent(id)}/archive`,
        { method: 'POST' }
      );
      applyDetail(res);
      invalidateCache(`subs:${detail.form.id}:`);
      invalidateCache('forms:');
      notify('提交记录已归档');
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '归档失败', 'danger');
    } finally {
      setArchiving(false);
    }
  };

  const handleSoftDelete = async () => {
    if (!id || !detail || !ready) return;
    if (
      !window.confirm(
        '确定将此提交记录移入回收站（软删除）？它将立即从公开接口与列表中隐藏，后续可在回收站恢复或彻底清理。'
      )
    ) {
      return;
    }
    setLifecycleBusy(true);
    try {
      await apiFetch(`/api/admin/submissions/${encodeURIComponent(id)}`, { method: 'DELETE' });
      invalidateCache(`sub:${id}`);
      invalidateCache(`subs:${detail.form.id}:`);
      invalidateCache('forms:');
      notify('已移入回收站');
      await load(id);
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '软删除失败', 'danger');
    } finally {
      setLifecycleBusy(false);
    }
  };

  const handleRestore = async () => {
    if (!id || !detail || !ready) return;
    setLifecycleBusy(true);
    try {
      const res = await apiFetch<SubmissionDetailResponse>(
        `/api/admin/submissions/${encodeURIComponent(id)}/restore`,
        { method: 'POST' }
      );
      applyDetail(res);
      invalidateCache(`subs:${detail.form.id}:`);
      invalidateCache('forms:');
      notify('提交记录已恢复');
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '恢复失败', 'danger');
    } finally {
      setLifecycleBusy(false);
    }
  };

  const handlePurge = async () => {
    if (!id || !detail || !ready) return;
    const entered = window.prompt(
      '危险操作：彻底物理删除这条提交记录及其关联的事件、邮件队列与 Webhook 投递日志，不可恢复。\n\n请输入 DELETE 以二次确认：'
    );
    if (entered !== 'DELETE') {
      if (entered !== null) notify('输入不匹配，已取消彻底删除', 'info');
      return;
    }
    setLifecycleBusy(true);
    try {
      await apiFetch(`/api/admin/submissions/${encodeURIComponent(id)}/purge?confirm=true`, {
        method: 'DELETE',
      });
      invalidateCache(`sub:${id}`);
      invalidateCache(`subs:${detail.form.id}:`);
      invalidateCache('forms:');
      notify('提交记录已彻底清理');
      navigate(`/admin/forms/${encodeURIComponent(detail.form.id)}/submissions`, {
        replace: true,
      });
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '彻底删除失败', 'danger');
    } finally {
      setLifecycleBusy(false);
    }
  };

  const handleRetryDelivery = async (deliveryId: string) => {
    setRetryingDeliveryId(deliveryId);
    try {
      await apiFetch(`/api/admin/webhook-deliveries/${encodeURIComponent(deliveryId)}/retry`, {
        method: 'POST',
      });
      notify('已重新加入 Webhook 投递队列');
      if (id) await load(id);
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '重试失败', 'danger');
    } finally {
      setRetryingDeliveryId('');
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

  const { submission, form, payload_rows, webhook_deliveries } = detail;
  const isDeleted = Boolean(submission.deleted_at);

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
            {isDeleted && <span className="badge badge-danger">回收站（已软删除）</span>}
          </h1>
        </div>
        <div className="page-actions">
          {!isDeleted && submission.status !== 'archived' && (
            <button
              type="button"
              className="btn"
              disabled={archiving || !ready}
              onClick={() => void handleArchive()}
            >
              <Archive size={14} />
              <span>{archiving ? '归档中...' : '归档'}</span>
            </button>
          )}
          <Link to={`/admin/forms/${encodeURIComponent(form.id)}/submissions`} className="btn">
            返回收件箱
          </Link>
        </div>
      </div>

      {error && <div className="alert alert-danger">{error}</div>}

      {isDeleted && (
        <div className="alert alert-warn">
          <span>
            该记录已于 {formatTime(submission.deleted_at)} 移入回收站，当前对公开与常规列表不可见。
          </span>
          <div className="page-actions">
            <button
              type="button"
              className="btn btn-sm btn-primary"
              disabled={lifecycleBusy}
              onClick={() => void handleRestore()}
            >
              <RotateCcw size={13} />
              <span>恢复记录</span>
            </button>
            <button
              type="button"
              className="btn btn-sm btn-danger"
              disabled={lifecycleBusy}
              onClick={() => void handlePurge()}
            >
              <Trash2 size={13} />
              <span>彻底物理清理</span>
            </button>
          </div>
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
              <h2 className="card-title">业务状态与备注</h2>
              <span className="badge mono">v{submission.version}</span>
            </div>
            <form className="card-body form-stack" onSubmit={(e) => void handleSave(e, false)}>
              <fieldset className="readonly-fieldset" disabled={isDeleted}>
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
                              onChange={(e) => updateAdminField(field.name, e.target.checked)}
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
                                onChange={(e) => updateAdminField(field.name, e.target.value)}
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
                                onChange={(e) => updateAdminField(field.name, e.target.value)}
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
                                onChange={(e) => updateAdminField(field.name, e.target.value)}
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
                    maxLength={10000}
                    value={notes}
                    placeholder="仅管理员可见的处理备注..."
                    onChange={(e) => setNotes(e.target.value)}
                  />
                </div>
                <div className="page-actions">
                  <button
                    type="submit"
                    className="btn btn-primary"
                    disabled={saving || !ready || isDeleted}
                  >
                    <Save size={14} />
                    <span>{saving ? '保存中...' : '保存'}</span>
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={saving || !ready || isDeleted}
                    onClick={(e) => void handleSave(e, true)}
                  >
                    保存并返回
                  </button>
                </div>
              </fieldset>
            </form>
          </section>

          {webhook_deliveries && webhook_deliveries.length > 0 && (
            <section className="card">
              <div className="card-header">
                <h2 className="card-title">Webhook 投递记录</h2>
                <Link to="/admin/webhooks?tab=deliveries" className="btn btn-sm">
                  全部日志
                </Link>
              </div>
              <div className="card-body form-stack">
                {webhook_deliveries.map((d) => (
                  <div key={d.id} className="job-item">
                    <div className="job-head">
                      <span className="cell-primary">{d.endpoint_name}</span>
                      <span className={deliveryStatusBadgeClass(d.status)}>
                        {deliveryStatusLabel(d.status)}
                      </span>
                    </div>
                    <div className="cell-sub mono">
                      事件 {d.event_id} · 尝试 {d.attempts} 次
                      {d.response_status !== null ? ` · HTTP ${d.response_status}` : ''} ·{' '}
                      {formatTime(d.updated_at)}
                    </div>
                    {d.last_error && <div className="cell-error">{d.last_error}</div>}
                    {d.can_retry && (
                      <div style={{ marginTop: 6 }}>
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={retryingDeliveryId === d.id}
                          onClick={() => void handleRetryDelivery(d.id)}
                        >
                          <RotateCw size={12} />
                          <span>{retryingDeliveryId === d.id ? '重试中...' : '手动重试'}</span>
                        </button>
                      </div>
                    )}
                  </div>
                ))}
              </div>
            </section>
          )}

          <section className="card">
            <div className="card-header">
              <h2 className="card-title">元数据与生命周期</h2>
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
              <span className="text-muted">删除生命周期（独立于归档状态）</span>
              <div className="row-actions">
                {!isDeleted ? (
                  <button
                    type="button"
                    className="btn btn-sm btn-danger"
                    disabled={lifecycleBusy || !ready}
                    onClick={() => void handleSoftDelete()}
                  >
                    <Trash2 size={13} />
                    <span>移入回收站</span>
                  </button>
                ) : (
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={lifecycleBusy || !ready}
                    onClick={() => void handleRestore()}
                  >
                    <RotateCcw size={13} />
                    <span>恢复</span>
                  </button>
                )}
                <button
                  type="button"
                  className="btn btn-sm btn-danger"
                  disabled={lifecycleBusy || !ready}
                  onClick={() => void handlePurge()}
                >
                  <Trash2 size={13} />
                  <span>彻底物理删除</span>
                </button>
              </div>
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}
