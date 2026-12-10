import { FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import { Link, useNavigate, useParams } from 'react-router-dom';
import {
  AlertTriangle,
  Archive,
  ArrowDown,
  ArrowUp,
  Check,
  Copy,
  Inbox,
  Plus,
  Save,
  Trash2,
  Webhook,
} from 'lucide-react';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, getCached, invalidateCache, setCached } from '../lib/api';
import { copyToClipboard } from '../lib/format';
import type { FieldItem, FormDetailResponse, FormSnippets, StatusDefinition } from '../lib/types';

type EditableField = FieldItem & {
  uid: string;
  optionsText: string;
  maxLengthText: string;
};
type EditableStatus = StatusDefinition & { uid: string };

let editorUid = 0;

function nextEditorUid(prefix: string): string {
  editorUid += 1;
  return `${prefix}-${editorUid}`;
}

function parseOptionsText(raw: string): string[] {
  return raw
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean);
}

function clampMaxLength(raw: string, fallback: number): number {
  const n = Math.trunc(Number(raw));
  if (!Number.isFinite(n) || raw.trim() === '') return Math.max(1, Math.min(20000, fallback || 2000));
  return Math.max(1, Math.min(20000, n));
}

const DEFAULT_FIELDS: FieldItem[] = [
  { name: 'name', label: '姓名', type: 'text', required: true, max_length: 100, options: [], admin_only: false, public: false },
  { name: 'email', label: '邮箱', type: 'email', required: true, max_length: 200, options: [], admin_only: false, public: false },
  { name: 'message', label: '留言内容', type: 'textarea', required: true, max_length: 2000, options: [], admin_only: false, public: false },
];

const DEFAULT_STATUSES: StatusDefinition[] = [
  { key: 'read', label: '已读', public_read: false, author_read: true, admin_read: true, webhook_read: true },
  { key: 'handled', label: '已处理', public_read: false, author_read: true, admin_read: true, webhook_read: true },
];

const BUILTIN_STATUSES: StatusDefinition[] = [
  {
    key: 'new',
    label: '未读',
    public_read: false,
    author_read: true,
    admin_read: true,
    webhook_read: true,
    builtin: true,
  },
  {
    key: 'archived',
    label: '已归档',
    public_read: false,
    author_read: false,
    admin_read: true,
    webhook_read: true,
    builtin: true,
  },
];

function toEditableFields(fields: FieldItem[]): EditableField[] {
  return fields.map((field) => ({
    ...field,
    public: Boolean(field.public),
    uid: nextEditorUid('field'),
    optionsText: field.options.join(', '),
    maxLengthText: String(field.max_length),
  }));
}

function toEditableStatuses(statuses: StatusDefinition[]): EditableStatus[] {
  return statuses
    .filter((status) => !status.builtin && !['new', 'archived'].includes(status.key))
    .map((status) => ({
      ...status,
      public_read: Boolean(status.public_read),
      author_read: status.author_read !== false,
      admin_read: status.admin_read !== false,
      webhook_read: status.webhook_read !== false,
      uid: nextEditorUid('status'),
    }));
}

/**
 * Route-param wrapper: remounting on `id` guarantees that values loaded for
 * form A (fields, settings, hooks, snippets) can never be saved onto form B.
 */
export function FormEditorPage() {
  const { id } = useParams<{ id: string }>();
  return <FormEditor key={id ?? 'new'} id={id} />;
}

function FormEditor({ id }: { id: string | undefined }) {
  const isNew = !id;
  const navigate = useNavigate();
  const { session, notify } = useAuth();
  const reqRef = useRef(0);
  const copyTimer = useRef<number | null>(null);

  const cacheKey = id ? `form:${id}` : '';
  const cached = cacheKey ? getCached<FormDetailResponse>(cacheKey) : undefined;

  const [loading, setLoading] = useState(!isNew && !cached);
  const [loadFailed, setLoadFailed] = useState(false);
  const [loadedId, setLoadedId] = useState<string | null>(cached?.form.id ?? null);
  const [saving, setSaving] = useState(false);
  const [archiving, setArchiving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [error, setError] = useState('');

  const [name, setName] = useState(cached?.form.name ?? '');
  const [slug, setSlug] = useState(cached?.form.slug ?? '');
  const [description, setDescription] = useState(cached?.form.description ?? '');
  const [isActive, setIsActive] = useState(cached?.form.is_active ?? true);
  const [archivedAt, setArchivedAt] = useState<string | null>(cached?.form.archived_at ?? null);
  const [fields, setFields] = useState<EditableField[]>(() =>
    toEditableFields(isNew ? DEFAULT_FIELDS : cached?.form.fields ?? [])
  );
  const [challengeProvider, setChallengeProvider] = useState(
    cached?.form.settings.challenge_provider ?? ''
  );
  const [honeypot, setHoneypot] = useState(cached?.form.settings.honeypot ?? '_gotcha');
  const [redirectUrl, setRedirectUrl] = useState(cached?.form.settings.success_redirect_url ?? '');
  const [statuses, setStatuses] = useState<EditableStatus[]>(() =>
    toEditableStatuses(isNew ? DEFAULT_STATUSES : cached?.form.settings.statuses ?? [])
  );
  const [publicResults, setPublicResults] = useState(cached?.form.settings.public_results ?? false);
  const [preHookFailOpen, setPreHookFailOpen] = useState(
    cached?.form.settings.pre_hook_fail_open ?? false
  );
  const [adminOnlyPolicy, setAdminOnlyPolicy] = useState<'strip' | 'reject'>(
    cached?.form.settings.admin_only_policy === 'reject' ? 'reject' : 'strip'
  );
  const [snippets, setSnippets] = useState<FormSnippets | null>(cached?.snippets ?? null);
  const [snippetTab, setSnippetTab] = useState<'fetch' | 'html' | 'meta' | 'results'>('fetch');
  const [copiedKey, setCopiedKey] = useState('');
  const [groupId, setGroupId] = useState<string | null>(cached?.form.group_id ?? null);

  const applyResponse = useCallback((res: FormDetailResponse) => {
    setName(res.form.name);
    setSlug(res.form.slug);
    setDescription(res.form.description);
    setIsActive(res.form.is_active);
    setArchivedAt(res.form.archived_at);
    setFields(toEditableFields(res.form.fields));
    setChallengeProvider(res.form.settings.challenge_provider);
    setHoneypot(res.form.settings.honeypot);
    setRedirectUrl(res.form.settings.success_redirect_url);
    setStatuses(toEditableStatuses(res.form.settings.statuses ?? DEFAULT_STATUSES));
    setPublicResults(res.form.settings.public_results);
    setPreHookFailOpen(Boolean(res.form.settings.pre_hook_fail_open));
    setAdminOnlyPolicy(res.form.settings.admin_only_policy === 'reject' ? 'reject' : 'strip');
    setSnippets(res.snippets);
    setGroupId(res.form.group_id);
  }, []);

  const load = useCallback(
    async (formId: string, signal?: AbortSignal) => {
      const reqId = ++reqRef.current;
      setLoadFailed(false);
      setError('');
      try {
        const res = await apiFetch<FormDetailResponse>(
          `/api/admin/forms/${encodeURIComponent(formId)}`,
          { signal }
        );
        if (signal?.aborted || reqId !== reqRef.current) return;
        setCached(`form:${formId}`, res);
        applyResponse(res);
        setLoadedId(res.form.id);
        setLoading(false);
      } catch (err) {
        if (signal?.aborted || reqId !== reqRef.current) return;
        setLoadedId(null);
        setLoadFailed(true);
        setError(err instanceof Error ? err.message : '加载表单配置失败');
        setLoading(false);
      }
    },
    [applyResponse]
  );

  useEffect(() => {
    if (isNew || !id) return;
    const controller = new AbortController();
    void load(id, controller.signal);
    return () => controller.abort();
  }, [id, isNew, load]);

  useEffect(() => {
    return () => {
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
    };
  }, []);

  useEffect(() => {
    if (!publicResults && snippetTab === 'results') {
      setSnippetTab('fetch');
    }
  }, [publicResults, snippetTab]);

  const retryLoad = () => {
    if (!id) return;
    setLoading(true);
    void load(id);
  };

  const ready = isNew || (Boolean(id) && loadedId === id && !loadFailed);

  const updateField = (index: number, patch: Partial<EditableField>) => {
    setFields((prev) => prev.map((f, i) => (i === index ? { ...f, ...patch } : f)));
  };

  const moveField = (index: number, dir: -1 | 1) => {
    setFields((prev) => {
      const target = index + dir;
      if (target < 0 || target >= prev.length) return prev;
      const copy = [...prev];
      const [item] = copy.splice(index, 1);
      copy.splice(target, 0, item);
      return copy;
    });
  };

  const addField = () => {
    setFields((prev) => [
      ...prev,
      {
        name: `field_${prev.length + 1}`,
        label: '',
        type: 'text',
        required: false,
        max_length: 500,
        options: [],
        admin_only: false,
        public: false,
        uid: nextEditorUid('field'),
        optionsText: '',
        maxLengthText: '500',
      },
    ]);
  };

  const removeField = (index: number) => {
    setFields((prev) => prev.filter((_, i) => i !== index));
  };

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (groupId) {
      setError('组内表单由表单组模板统一管理，请前往表单组修改');
      return;
    }
    if (!ready) {
      setError('表单配置尚未成功加载，已阻止保存以避免覆盖错误的数据');
      return;
    }
    setError('');
    setSaving(true);
    const payload = {
      name,
      slug,
      description,
      is_active: isActive,
      fields: fields.map((field) => ({
        name: field.name,
        label: field.label,
        type: field.type,
        required: field.required,
        max_length: clampMaxLength(field.maxLengthText, field.max_length),
        options: parseOptionsText(field.optionsText),
        admin_only: field.admin_only,
        public: field.admin_only ? false : field.public,
        ...(field.derived ? { derived: field.derived } : {}),
      })),
      settings: {
        challenge_provider: challengeProvider,
        honeypot,
        success_redirect_url: redirectUrl,
        statuses: statuses.map((status) => ({
          key: status.key,
          label: status.label,
          public_read: status.public_read,
          author_read: status.author_read,
          admin_read: status.admin_read,
          webhook_read: status.webhook_read,
        })),
        public_results: publicResults,
        pre_hook_fail_open: preHookFailOpen,
        admin_only_policy: adminOnlyPolicy,
      },
    };
    try {
      if (isNew) {
        const res = await apiFetch<FormDetailResponse>('/api/admin/forms', {
          method: 'POST',
          body: payload,
        });
        invalidateCache('forms:');
        setCached(`form:${res.form.id}`, res);
        notify('表单已创建');
        navigate(`/admin/forms/${encodeURIComponent(res.form.id)}`, { replace: true });
      } else if (id) {
        const res = await apiFetch<FormDetailResponse>(
          `/api/admin/forms/${encodeURIComponent(id)}`,
          { method: 'PUT', body: payload }
        );
        invalidateCache('forms:');
        setCached(`form:${id}`, res);
        applyResponse(res);
        setLoadedId(res.form.id);
        notify('表单配置已保存');
      }
    } catch (err) {
      setError(err instanceof ApiError ? err.message : '保存失败，请检查输入');
    } finally {
      setSaving(false);
    }
  };

  const handleArchiveToggle = async () => {
    if (!id || !ready || groupId) return;
    const nextArchived = !archivedAt;
    if (
      nextArchived &&
      !window.confirm(`确定归档表单「${name || slug}」？归档后将停止接收公开提交并保留历史记录。`)
    ) {
      return;
    }
    setArchiving(true);
    try {
      const res = await apiFetch<FormDetailResponse>(
        `/api/admin/forms/${encodeURIComponent(id)}/archive`,
        { method: 'POST', body: { archived: nextArchived } }
      );
      invalidateCache('forms:');
      setCached(`form:${id}`, res);
      applyResponse(res);
      notify(nextArchived ? '表单已归档' : '表单已取消归档');
    } catch (err) {
      setError(err instanceof ApiError ? err.message : '操作失败');
    } finally {
      setArchiving(false);
    }
  };

  const handleDelete = async () => {
    if (!id || !ready || groupId) return;
    const expected = slug || name;
    const entered = window.prompt(
      `危险操作：彻底删除表单「${name || slug}」及其所有提交记录、Webhook、事件与邮件队列，不可恢复。\n\n请输入表单 slug「${expected}」以二次确认：`
    );
    if (entered !== expected) {
      if (entered !== null) notify('输入不匹配，已取消删除', 'info');
      return;
    }
    setDeleting(true);
    try {
      await apiFetch(`/api/admin/forms/${encodeURIComponent(id)}?confirm=true`, {
        method: 'DELETE',
      });
      invalidateCache('forms:');
      invalidateCache(`form:${id}`);
      notify('表单已彻底删除');
      navigate('/admin/forms', { replace: true });
    } catch (err) {
      setError(err instanceof ApiError ? err.message : '删除失败');
    } finally {
      setDeleting(false);
    }
  };

  const handleCopy = async (key: string, text: string) => {
    if (await copyToClipboard(text)) {
      setCopiedKey(key);
      notify('已复制到剪贴板');
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => {
        copyTimer.current = null;
        setCopiedKey((prev) => (prev === key ? '' : prev));
      }, 1500);
    } else {
      notify('复制失败，请手动选择文本复制', 'danger');
    }
  };

  const hasPublicStatus = statuses.some((s) => s.public_read && s.key.trim().length > 0);

  if (loading) {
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

  if (loadFailed && !isNew) {
    return (
      <div className="form-stack">
        <div className="alert alert-danger">
          加载表单配置失败：{error || '未知错误'}。为避免用默认值覆盖线上配置，保存功能已禁用。
        </div>
        <div className="page-actions">
          <button type="button" className="btn btn-primary" onClick={retryLoad}>
            重试加载
          </button>
          <Link to="/admin/forms" className="btn">
            返回表单列表
          </Link>
        </div>
      </div>
    );
  }

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <div className="breadcrumb">
            <Link to="/admin/forms">表单</Link>
            <span>/</span>
            <span>{isNew ? '新建表单' : name || slug}</span>
          </div>
          <h1 className="page-title">{isNew ? '新建表单' : '编辑表单配置'}</h1>
        </div>
        {!isNew && id && (
          <div className="page-actions">
            <Link to={`/admin/webhooks?form_id=${encodeURIComponent(id)}`} className="btn">
              <Webhook size={14} />
              <span>Webhook 流水线</span>
            </Link>
            <Link to={`/admin/forms/${encodeURIComponent(id)}/submissions`} className="btn">
              <Inbox size={14} />
              <span>查看收件箱</span>
            </Link>
          </div>
        )}
      </div>

      {error && <div className="alert alert-danger">{error}</div>}
      {groupId && (
        <div className="alert alert-warn">
          <AlertTriangle size={16} />
          <span>
            该表单由表单组模板管理：字段、状态与验证设置请在表单组的「模板」中修改；此处仅可查看。{' '}
            <Link to={`/admin/form-groups/${encodeURIComponent(groupId)}`}>前往表单组</Link>
          </span>
        </div>
      )}

      <form className="form-stack" onSubmit={handleSubmit}>
        <fieldset className="readonly-fieldset" disabled={Boolean(groupId)}>
        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">基础信息</h2>
              <p className="card-desc">定义表单名称、URL Slug 与启停状态</p>
            </div>
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={isActive}
                onChange={(e) => setIsActive(e.target.checked)}
              />
              <span>启用公开提交</span>
            </label>
          </div>
          <div className="card-body">
            <div className="form-grid">
              <div className="field">
                <label htmlFor="form-name">表单名称</label>
                <input
                  id="form-name"
                  className="input"
                  required
                  value={name}
                  placeholder="例如：联系我们"
                  onChange={(e) => setName(e.target.value)}
                />
              </div>
              <div className="field">
                <label htmlFor="form-slug">Slug</label>
                <input
                  id="form-slug"
                  className="input mono"
                  required
                  value={slug}
                  placeholder="contact-us"
                  onChange={(e) => setSlug(e.target.value)}
                />
                <span className="field-hint">
                  仅支持小写字母、数字和连字符，提交地址为 /api/forms/&#123;slug&#125;/submit
                </span>
              </div>
              <div className="field field-full">
                <label htmlFor="form-desc">表单简介（可选）</label>
                <textarea
                  id="form-desc"
                  className="textarea"
                  rows={2}
                  value={description}
                  placeholder="公开简介（会在公开元数据与公开结果接口中返回，请勿填写内部敏感信息）"
                  onChange={(e) => setDescription(e.target.value)}
                />
              </div>
            </div>
          </div>
        </section>

        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">字段 Schema</h2>
              <p className="card-desc">
                仅接收以下白名单字段；勾选「仅管理员」的字段不会暴露在公开表单，仅可在后台补填或通过带权限 Token 读取
              </p>
            </div>
            <button type="button" className="btn btn-sm" onClick={addField}>
              <Plus size={14} />
              <span>添加字段</span>
            </button>
          </div>
          <div className="card-body">
            <div className="table-wrap">
              <table className="builder-table">
                <thead>
                  <tr>
                    <th>字段名 (name)</th>
                    <th>显示标签</th>
                    <th className="col-type">类型</th>
                    <th className="col-req">必填</th>
                    <th className="col-admin">仅管理员</th>
                    <th className="col-public">在公开结果中显示</th>
                    <th className="col-maxlen">最大长度</th>
                    <th>下拉选项（逗号分隔）</th>
                    <th className="col-row-ops">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {fields.map((field, index) => (
                    <tr key={field.uid}>
                      <td>
                        <input
                          className="input input-sm mono"
                          aria-label={`第 ${index + 1} 行字段名`}
                          value={field.name}
                          placeholder="name"
                          onChange={(e) => updateField(index, { name: e.target.value })}
                        />
                        {field.derived && (
                          <div className="cell-sub mono">
                            派生 ← {field.derived.from}
                            {field.derived.digest && field.derived.digest !== 'none'
                              ? ` (${field.derived.digest}/${field.derived.encoding || 'hex'})`
                              : ''}
                          </div>
                        )}
                      </td>
                      <td>
                        <input
                          className="input input-sm"
                          aria-label={`字段 ${field.name || `#${index + 1}`} 显示标签`}
                          value={field.label}
                          placeholder="标签"
                          onChange={(e) => updateField(index, { label: e.target.value })}
                        />
                      </td>
                      <td>
                        <select
                          className="select select-sm"
                          aria-label={`字段 ${field.name || `#${index + 1}`} 类型`}
                          value={field.type}
                          disabled={Boolean(field.derived)}
                          onChange={(e) =>
                            updateField(index, { type: e.target.value as FieldItem['type'] })
                          }
                        >
                          <option value="text">text</option>
                          <option value="email">email</option>
                          <option value="textarea">textarea</option>
                          <option value="html">html (安全清洗)</option>
                          <option value="url">url</option>
                          <option value="select">select</option>
                          <option value="checkbox">checkbox</option>
                        </select>
                      </td>
                      <td className="col-req">
                        <input
                          type="checkbox"
                          checked={field.required}
                          disabled={Boolean(field.derived)}
                          aria-label={`字段 ${field.name || '(未命名)'} 必填`}
                          onChange={(e) => updateField(index, { required: e.target.checked })}
                        />
                      </td>
                      <td className="col-admin">
                        <input
                          type="checkbox"
                          checked={field.admin_only}
                          disabled={Boolean(field.derived)}
                          aria-label={`字段 ${field.name || '(未命名)'} 仅管理员`}
                          onChange={(e) => {
                            const adminOnly = e.target.checked;
                            // Admin-only fields are always excluded from public
                            // results, so clear the public flag when enabling it.
                            updateField(
                              index,
                              adminOnly
                                ? { admin_only: true, public: false }
                                : { admin_only: false }
                            );
                          }}
                          title="公开提交不接受此字段；管理员可在提交详情补填"
                        />
                      </td>
                      <td className="col-public">
                        <input
                          type="checkbox"
                          checked={!field.admin_only && field.public}
                          disabled={field.admin_only}
                          aria-label={`在公开结果中显示字段 ${field.name || '(未命名)'}`}
                          title={
                            field.admin_only
                              ? '仅管理员字段不会出现在公开结果中'
                              : '勾选后该字段会出现在匿名公开结果接口中'
                          }
                          onChange={(e) => updateField(index, { public: e.target.checked })}
                        />
                      </td>
                      <td>
                        <input
                          type="number"
                          inputMode="numeric"
                          min={1}
                          max={20000}
                          className="input input-sm"
                          aria-label={`字段 ${field.name || '(未命名)'} 最大长度`}
                          value={field.maxLengthText}
                          onChange={(e) => {
                            const raw = e.target.value;
                            const n = Math.trunc(Number(raw));
                            updateField(index, {
                              maxLengthText: raw,
                              ...(raw.trim() !== '' && Number.isFinite(n) && n >= 1 && n <= 20000
                                ? { max_length: n }
                                : {}),
                            });
                          }}
                          onBlur={(e) => {
                            const clamped = clampMaxLength(e.target.value, field.max_length);
                            updateField(index, {
                              max_length: clamped,
                              maxLengthText: String(clamped),
                            });
                          }}
                        />
                      </td>
                      <td>
                        <input
                          className="input input-sm"
                          aria-label={`字段 ${field.name || `#${index + 1}`} 下拉选项`}
                          disabled={field.type !== 'select'}
                          value={field.optionsText}
                          placeholder={field.type === 'select' ? '选项A, 选项B' : '仅 select 需要'}
                          onChange={(e) => {
                            const raw = e.target.value;
                            updateField(index, {
                              optionsText: raw,
                              options: parseOptionsText(raw),
                            });
                          }}
                          onBlur={(e) => {
                            const parsed = parseOptionsText(e.target.value);
                            updateField(index, {
                              options: parsed,
                              optionsText: parsed.join(', '),
                            });
                          }}
                        />
                      </td>
                      <td className="col-row-ops">
                        <div className="row-actions">
                          <button
                            type="button"
                            className="btn btn-icon btn-ghost"
                            title="上移"
                            disabled={index === 0}
                            onClick={() => moveField(index, -1)}
                          >
                            <ArrowUp size={14} />
                          </button>
                          <button
                            type="button"
                            className="btn btn-icon btn-ghost"
                            title="下移"
                            disabled={index === fields.length - 1}
                            onClick={() => moveField(index, 1)}
                          >
                            <ArrowDown size={14} />
                          </button>
                          <button
                            type="button"
                            className="btn btn-icon btn-ghost"
                            title="删除"
                            disabled={fields.length <= 1}
                            onClick={() => removeField(index)}
                          >
                            <Trash2 size={14} />
                          </button>
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        </section>

        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">提交状态与读取权限</h2>
              <p className="card-desc">
                「new（未读）」「archived（已归档）」为不可变内置状态；其余状态可自定义四类读取权限（匿名公开 / 提交者本人 / 管理员 / Webhook）
              </p>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              disabled={statuses.length >= 20}
              onClick={() =>
                setStatuses((prev) => [
                  ...prev,
                  {
                    key: `status_${prev.length + 1}`,
                    label: '',
                    public_read: false,
                    author_read: true,
                    admin_read: true,
                    webhook_read: true,
                    uid: nextEditorUid('status'),
                  },
                ])
              }
            >
              <Plus size={14} />
              <span>添加状态</span>
            </button>
          </div>
          <div className="card-body form-stack">
            <div className="table-wrap">
              <table className="builder-table">
                <thead>
                  <tr>
                    <th>状态 key</th>
                    <th>显示名称</th>
                    <th className="col-admin">匿名公开</th>
                    <th className="col-admin">提交者可见</th>
                    <th className="col-admin">管理员可见</th>
                    <th className="col-admin">Webhook 可读</th>
                    <th className="col-row-ops">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {BUILTIN_STATUSES.map((b) => (
                    <tr key={b.key}>
                      <td className="mono text-muted">{b.key}</td>
                      <td className="text-muted">
                        {b.label} <span className="badge">内置不可变</span>
                      </td>
                      <td className="col-admin">
                        <span className="text-muted">{b.public_read ? '✓' : '—'}</span>
                      </td>
                      <td className="col-admin">
                        <span className="text-muted">{b.author_read ? '✓' : '—'}</span>
                      </td>
                      <td className="col-admin">
                        <span className="text-muted">{b.admin_read ? '✓' : '—'}</span>
                      </td>
                      <td className="col-admin">
                        <span className="text-muted">{b.webhook_read ? '✓' : '—'}</span>
                      </td>
                      <td className="col-row-ops">
                        <span className="text-muted">—</span>
                      </td>
                    </tr>
                  ))}
                  {statuses.map((status, index) => (
                    <tr key={status.uid}>
                      <td>
                        <input
                          className="input input-sm mono"
                          aria-label={`第 ${index + 1} 行状态 key`}
                          value={status.key}
                          placeholder="approved"
                          onChange={(e) =>
                            setStatuses((prev) =>
                              prev.map((s, i) => (i === index ? { ...s, key: e.target.value } : s))
                            )
                          }
                        />
                      </td>
                      <td>
                        <input
                          className="input input-sm"
                          aria-label={`状态 ${status.key || `#${index + 1}`} 显示名称`}
                          value={status.label}
                          placeholder="已通过"
                          onChange={(e) =>
                            setStatuses((prev) =>
                              prev.map((s, i) => (i === index ? { ...s, label: e.target.value } : s))
                            )
                          }
                        />
                      </td>
                      <td className="col-admin">
                        <input
                          type="checkbox"
                          checked={status.public_read}
                          aria-label={`状态 ${status.key || '(未命名)'} 匿名公开可见`}
                          onChange={(e) =>
                            setStatuses((prev) =>
                              prev.map((s, i) =>
                                i === index ? { ...s, public_read: e.target.checked } : s
                              )
                            )
                          }
                        />
                      </td>
                      <td className="col-admin">
                        <input
                          type="checkbox"
                          checked={status.author_read}
                          aria-label={`状态 ${status.key || '(未命名)'} 提交者本人可见`}
                          onChange={(e) =>
                            setStatuses((prev) =>
                              prev.map((s, i) =>
                                i === index ? { ...s, author_read: e.target.checked } : s
                              )
                            )
                          }
                        />
                      </td>
                      <td className="col-admin">
                        <input
                          type="checkbox"
                          checked={status.admin_read}
                          aria-label={`状态 ${status.key || '(未命名)'} 管理员可见`}
                          onChange={(e) =>
                            setStatuses((prev) =>
                              prev.map((s, i) =>
                                i === index ? { ...s, admin_read: e.target.checked } : s
                              )
                            )
                          }
                        />
                      </td>
                      <td className="col-admin">
                        <input
                          type="checkbox"
                          checked={status.webhook_read}
                          aria-label={`状态 ${status.key || '(未命名)'} Webhook 可读`}
                          onChange={(e) =>
                            setStatuses((prev) =>
                              prev.map((s, i) =>
                                i === index ? { ...s, webhook_read: e.target.checked } : s
                              )
                            )
                          }
                        />
                      </td>
                      <td className="col-row-ops">
                        <button
                          type="button"
                          className="btn btn-icon btn-ghost"
                          title="删除"
                          onClick={() => setStatuses((prev) => prev.filter((_, i) => i !== index))}
                        >
                          <Trash2 size={14} />
                        </button>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>

            <div className="form-grid">
              <div className="field field-full">
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={publicResults}
                    onChange={(e) => setPublicResults(e.target.checked)}
                  />
                  <span>
                    启用公开结果 API（<code>GET /api/forms/{slug || '{slug}'}/results</code>）
                  </span>
                </label>
                <span className="field-hint">
                  匿名访问仅返回勾选「匿名公开」的状态及公开字段；提交者 mine 接口返回勾选「提交者可见」的状态。
                </span>
              </div>

              {publicResults && !hasPublicStatus && (
                <div className="field field-full">
                  <div className="alert alert-warn">
                    <AlertTriangle size={16} />
                    <span>
                      已开启公开结果 API，但当前没有任何状态勾选「匿名公开」——匿名调用将始终返回空列表。
                    </span>
                  </div>
                </div>
              )}

              {publicResults &&
                !fields.some((f) => !f.admin_only && f.public && f.name.trim().length > 0) && (
                  <div className="field field-full">
                    <div className="alert alert-warn">
                      <AlertTriangle size={16} />
                      <span>
                        已开启公开结果 API，但当前没有任何字段勾选「在公开结果中显示」——匿名结果中的 <code>fields</code> 将为空对象。
                      </span>
                    </div>
                  </div>
                )}
            </div>
          </div>
        </section>

        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">防护与跳转</h2>
              <p className="card-desc">人机验证、蜜罐字段与提交后跳转（邮件通知与外部调用统一在 Webhook 流水线中配置）</p>
            </div>
          </div>
          <div className="card-body">
            <div className="form-grid">
              <div className="field">
                <label htmlFor="challenge-provider">人机验证（Challenge）</label>
                <select
                  id="challenge-provider"
                  className="select"
                  value={challengeProvider}
                  onChange={(e) => setChallengeProvider(e.target.value)}
                >
                  <option value="">不启用</option>
                  <option value="cap">
                    Cap
                    {session?.server.cap_server_enabled
                      ? '（服务端已就绪）'
                      : '（服务端未启用 CAP_ENABLED）'}
                  </option>
                </select>
              </div>
              <div className="field">
                <label htmlFor="honeypot">Honeypot 蜜罐字段名</label>
                <input
                  id="honeypot"
                  className="input mono"
                  value={honeypot}
                  placeholder="_gotcha"
                  onChange={(e) => setHoneypot(e.target.value)}
                />
              </div>
              <div className="field field-full">
                <label htmlFor="redirect-url">传统表单提交成功跳转地址（可选）</label>
                <input
                  id="redirect-url"
                  className="input mono"
                  value={redirectUrl}
                  placeholder="https://example.com/thanks"
                  onChange={(e) => setRedirectUrl(e.target.value)}
                />
              </div>
              <div className="field">
                <label htmlFor="admin-only-policy">未认证提交包含 admin_only 字段时的策略</label>
                <select
                  id="admin-only-policy"
                  className="select"
                  value={adminOnlyPolicy}
                  onChange={(e) =>
                    setAdminOnlyPolicy(e.target.value === 'reject' ? 'reject' : 'strip')
                  }
                >
                  <option value="strip">忽略并剥离（strip · 默认）</option>
                  <option value="reject">直接返回 403 拒绝（reject）</option>
                </select>
                <span className="field-hint">
                  仅持有有效短期管理员提交凭证（rform_sub_*）的请求允许写入 admin_only 字段。
                </span>
              </div>
              <div className="field">
                <label>前置 Hook 失败容错策略</label>
                <label className="checkbox-row" style={{ marginTop: 8 }}>
                  <input
                    type="checkbox"
                    checked={preHookFailOpen}
                    onChange={(e) => setPreHookFailOpen(e.target.checked)}
                  />
                  <span>前置 Hook 超时或异常时放行（fail-open，默认关闭）</span>
                </label>
                <span className="field-hint">
                  默认 fail-closed：前置 Hook 超时或外部 HTTP 异常会拒绝提交。显式 reject 动作与安全策略拒绝不受此开关影响。
                </span>
              </div>
            </div>
          </div>
        </section>
        </fieldset>
        <div className="card">
          <div className="card-footer">
            <Link to={groupId ? `/admin/form-groups/${encodeURIComponent(groupId)}` : '/admin/forms'} className="btn">
              {groupId ? '返回表单组' : '返回列表'}
            </Link>
            <button type="submit" className="btn btn-primary" disabled={saving || !ready || Boolean(groupId)}>
              <Save size={15} />
              <span>{saving ? '保存中...' : isNew ? '创建表单' : '保存配置'}</span>
            </button>
          </div>
        </div>
      </form>

      {!isNew && snippets && (
        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">前端接入代码</h2>
              <p className="card-desc mono">{snippets.submit_url}</p>
            </div>
            <div className="tabs">
              <button
                type="button"
                className={`tab-btn${snippetTab === 'fetch' ? ' active' : ''}`}
                onClick={() => setSnippetTab('fetch')}
              >
                Fetch JSON
              </button>
              <button
                type="button"
                className={`tab-btn${snippetTab === 'html' ? ' active' : ''}`}
                onClick={() => setSnippetTab('html')}
              >
                HTML Form
              </button>
              <button
                type="button"
                className={`tab-btn${snippetTab === 'meta' ? ' active' : ''}`}
                onClick={() => setSnippetTab('meta')}
              >
                元数据接口
              </button>
              {publicResults && snippets.results_url && (
                <button
                  type="button"
                  className={`tab-btn${snippetTab === 'results' ? ' active' : ''}`}
                  onClick={() => setSnippetTab('results')}
                >
                  公开结果 API
                </button>
              )}
            </div>
          </div>
          <div className="card-body form-stack">
            {snippetTab === 'fetch' && (
              <>
                <pre className="code-block">{snippets.fetch}</pre>
                <div>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => void handleCopy('fetch', snippets.fetch)}
                  >
                    {copiedKey === 'fetch' ? <Check size={14} /> : <Copy size={14} />}
                    <span>{copiedKey === 'fetch' ? '已复制' : '复制 Fetch 代码'}</span>
                  </button>
                </div>
              </>
            )}
            {snippetTab === 'html' && (
              <>
                <pre className="code-block">{snippets.html}</pre>
                <div>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => void handleCopy('html', snippets.html)}
                  >
                    {copiedKey === 'html' ? <Check size={14} /> : <Copy size={14} />}
                    <span>{copiedKey === 'html' ? '已复制' : '复制 HTML 代码'}</span>
                  </button>
                </div>
              </>
            )}
            {snippetTab === 'meta' && (
              <>
                <pre className="code-block">{`curl -s "${snippets.meta_url}"`}</pre>
                <div>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => void handleCopy('meta', snippets.meta_url)}
                  >
                    {copiedKey === 'meta' ? <Check size={14} /> : <Copy size={14} />}
                    <span>{copiedKey === 'meta' ? '已复制' : '复制元数据地址'}</span>
                  </button>
                </div>
              </>
            )}
            {snippetTab === 'results' && snippets.results_url && (
              <>
                <pre className="code-block">{`# 匿名读取公开状态的公开字段\ncurl -s "${snippets.results_url}?page=1&limit=20"\n\n# 游标翻页（使用上一页返回的 next_cursor）\ncurl -s "${snippets.results_url}?limit=20&cursor=<next_cursor>"\n\n# 使用管理员 API Token 读取全部状态与管理员字段\ncurl -s -H "Authorization: Bearer <rform_pat_...>" "${snippets.results_url}?page=1&limit=20"`}</pre>
                <div>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => void handleCopy('results', snippets.results_url ?? '')}
                  >
                    {copiedKey === 'results' ? <Check size={14} /> : <Copy size={14} />}
                    <span>{copiedKey === 'results' ? '已复制' : '复制公开结果地址'}</span>
                  </button>
                </div>
              </>
            )}
          </div>
        </section>
      )}

      {!isNew && id && (
        <section className="card card-danger">
          <div className="card-header">
            <div>
              <h2 className="card-title">归档与危险操作</h2>
              <p className="card-desc">
                建议优先归档以保留历史与审计；彻底删除会级联清空提交、Webhook、事件与邮件队列且需二次确认
              </p>
            </div>
            <div className="page-actions">
              <button
                type="button"
                className="btn"
                disabled={archiving || Boolean(groupId)}
                onClick={() => void handleArchiveToggle()}
              >
                <Archive size={14} />
                <span>{archiving ? '处理中...' : archivedAt ? '取消归档' : '归档表单'}</span>
              </button>
              <button
                type="button"
                className="btn btn-danger"
                disabled={deleting || Boolean(groupId)}
                title={groupId ? '组内表单请使用归档，不直接删除' : undefined}
                onClick={() => void handleDelete()}
              >
                <Trash2 size={14} />
                <span>{deleting ? '删除中...' : '彻底删除表单'}</span>
              </button>
            </div>
          </div>
        </section>
      )}
    </div>
  );
}
