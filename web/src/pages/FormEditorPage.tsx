import { FormEvent, useCallback, useEffect, useState } from 'react';
import { Link, useNavigate, useParams } from 'react-router-dom';
import { ArrowDown, ArrowUp, Check, Copy, Inbox, Plus, Save, Trash2 } from 'lucide-react';
import { HookBuilder } from '../components/HookBuilder';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, getCached, invalidateCache, setCached } from '../lib/api';
import { copyToClipboard } from '../lib/format';
import type { FieldItem, FormDetailResponse, FormSnippets, HookConfig, StatusDefinition } from '../lib/types';

const DEFAULT_FIELDS: FieldItem[] = [
  { name: 'name', label: '姓名', type: 'text', required: true, max_length: 100, options: [], admin_only: false },
  { name: 'email', label: '邮箱', type: 'email', required: true, max_length: 200, options: [], admin_only: false },
  { name: 'message', label: '留言内容', type: 'textarea', required: true, max_length: 2000, options: [], admin_only: false },
];

const DEFAULT_STATUSES: StatusDefinition[] = [
  { key: 'read', label: '已读', public: false },
  { key: 'handled', label: '已处理', public: false },
];

export function FormEditorPage() {
  const { id } = useParams<{ id: string }>();
  const isNew = !id;
  const navigate = useNavigate();
  const { session, notify } = useAuth();

  const cacheKey = id ? `form:${id}` : '';
  const cached = cacheKey ? getCached<FormDetailResponse>(cacheKey) : undefined;

  const [loading, setLoading] = useState(!isNew && !cached);
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [error, setError] = useState('');

  const [name, setName] = useState(cached?.form.name ?? '');
  const [slug, setSlug] = useState(cached?.form.slug ?? '');
  const [description, setDescription] = useState(cached?.form.description ?? '');
  const [isActive, setIsActive] = useState(cached?.form.is_active ?? true);
  const [fields, setFields] = useState<FieldItem[]>(cached?.form.fields ?? DEFAULT_FIELDS);
  const [challengeProvider, setChallengeProvider] = useState(
    cached?.form.settings.challenge_provider ?? ''
  );
  const [notifyEmails, setNotifyEmails] = useState(cached?.form.settings.notify_emails ?? '');
  const [honeypot, setHoneypot] = useState(cached?.form.settings.honeypot ?? '_gotcha');
  const [redirectUrl, setRedirectUrl] = useState(cached?.form.settings.success_redirect_url ?? '');
  const [hooks, setHooks] = useState<HookConfig[]>(cached?.form.settings.hooks ?? []);
  const [statuses, setStatuses] = useState<StatusDefinition[]>(
    (cached?.form.settings.statuses ?? DEFAULT_STATUSES).filter((s) => !s.builtin && !["new", "archived"].includes(s.key))
  );
  const [publicResults, setPublicResults] = useState(cached?.form.settings.public_results ?? false);
  const [hookOnApprove, setHookOnApprove] = useState(
    cached?.form.settings.hook_on_approve_status ?? ''
  );
  const [hookOnReject, setHookOnReject] = useState(
    cached?.form.settings.hook_on_reject_status ?? ''
  );
  const [snippets, setSnippets] = useState<FormSnippets | null>(cached?.snippets ?? null);
  const [snippetTab, setSnippetTab] = useState<'fetch' | 'html' | 'meta'>('fetch');
  const [copiedKey, setCopiedKey] = useState('');

  const applyResponse = useCallback((res: FormDetailResponse) => {
    setName(res.form.name);
    setSlug(res.form.slug);
    setDescription(res.form.description);
    setIsActive(res.form.is_active);
    setFields(res.form.fields);
    setChallengeProvider(res.form.settings.challenge_provider);
    setNotifyEmails(res.form.settings.notify_emails);
    setHoneypot(res.form.settings.honeypot);
    setRedirectUrl(res.form.settings.success_redirect_url);
    setHooks(res.form.settings.hooks);
    setStatuses((res.form.settings.statuses ?? DEFAULT_STATUSES).filter((s) => !s.builtin && !["new", "archived"].includes(s.key)));
    setPublicResults(res.form.settings.public_results);
    setHookOnApprove(res.form.settings.hook_on_approve_status);
    setHookOnReject(res.form.settings.hook_on_reject_status);
    setSnippets(res.snippets);
  }, []);

  useEffect(() => {
    if (isNew || !id) {
      setLoading(false);
      return;
    }
    let active = true;
    const run = async () => {
      try {
        const res = await apiFetch<FormDetailResponse>(`/api/admin/forms/${id}`);
        if (!active) return;
        setCached(`form:${id}`, res);
        applyResponse(res);
      } catch (err) {
        if (!active) return;
        setError(err instanceof Error ? err.message : '加载表单配置失败');
      } finally {
        if (active) setLoading(false);
      }
    };
    void run();
    return () => {
      active = false;
    };
  }, [id, isNew, applyResponse]);

  const updateField = (index: number, patch: Partial<FieldItem>) => {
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
      },
    ]);
  };

  const removeField = (index: number) => {
    setFields((prev) => prev.filter((_, i) => i !== index));
  };

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setError('');
    setSaving(true);
    const payload = {
      name,
      slug,
      description,
      is_active: isActive,
      fields,
      settings: {
        challenge_provider: challengeProvider,
        notify_emails: notifyEmails,
        honeypot,
        success_redirect_url: redirectUrl,
        hooks,
        statuses,
        public_results: publicResults,
        hook_on_approve_status: hookOnApprove,
        hook_on_reject_status: hookOnReject,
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
        navigate(`/admin/forms/${res.form.id}`, { replace: true });
      } else if (id) {
        const res = await apiFetch<FormDetailResponse>(`/api/admin/forms/${id}`, {
          method: 'PUT',
          body: payload,
        });
        invalidateCache('forms:');
        setCached(`form:${id}`, res);
        applyResponse(res);
        notify('表单配置已保存');
      }
    } catch (err) {
      setError(err instanceof ApiError ? err.message : '保存失败，请检查输入');
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async () => {
    if (!id) return;
    if (!window.confirm(`确定彻底删除表单「${name || slug}」及其所有提交记录和队列任务？此操作不可恢复。`)) {
      return;
    }
    setDeleting(true);
    try {
      await apiFetch(`/api/admin/forms/${id}`, { method: 'DELETE' });
      invalidateCache('forms:');
      invalidateCache(`form:${id}`);
      notify('表单已删除');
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
      window.setTimeout(() => setCopiedKey((prev) => (prev === key ? '' : prev)), 1500);
    }
  };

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
            <Link to={`/admin/forms/${id}/submissions`} className="btn">
              <Inbox size={14} />
              <span>查看收件箱</span>
            </Link>
          </div>
        )}
      </div>

      {error && <div className="alert alert-danger">{error}</div>}

      <form className="form-stack" onSubmit={handleSubmit}>
        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">提交状态与公开结果</h2>
              <p className="card-desc">
                「未读」「已归档」为强制内置状态；其余状态由表单自定义。公开结果只返回标记为公开的状态。
              </p>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() =>
                setStatuses((prev) => [
                  ...prev,
                  { key: `status_${prev.length + 1}`, label: '', public: false },
                ])
              }
            >
              <Plus size={14} />
              <span>添加状态</span>
            </button>
          </div>
          <div className="card-body">
            <div className="table-wrap">
              <table className="builder-table">
                <thead>
                  <tr>
                    <th>状态 key</th>
                    <th>显示名称</th>
                    <th className="col-admin">公开可见</th>
                    <th className="col-row-ops">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {statuses.map((status, index) => (
                    <tr key={index}>
                      <td>
                        <input
                          className="input input-sm mono"
                          value={status.key}
                          placeholder="published"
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
                          value={status.label}
                          placeholder="已公开"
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
                          checked={status.public}
                          onChange={(e) =>
                            setStatuses((prev) =>
                              prev.map((s, i) =>
                                i === index ? { ...s, public: e.target.checked } : s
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
            <div className="form-grid status-form-grid">
              <div className="field field-full">
                <label className="checkbox-row">
                  <input
                    type="checkbox"
                    checked={publicResults}
                    onChange={(e) => setPublicResults(e.target.checked)}
                  />
                  <span>启用公开结果 API（GET /api/forms/&#123;slug&#125;/results）</span>
                </label>
              </div>
              <div className="field">
                <label htmlFor="hook-approve-status">Hook 通过后状态</label>
                <select
                  id="hook-approve-status"
                  className="select"
                  value={hookOnApprove}
                  onChange={(e) => setHookOnApprove(e.target.value)}
                >
                  <option value="">不修改</option>
                  <option value="archived">已归档</option>
                  {statuses.map((s) => (
                    <option key={s.key} value={s.key}>{s.label || s.key}</option>
                  ))}
                </select>
              </div>
              <div className="field">
                <label htmlFor="hook-reject-status">Hook 拒绝后状态</label>
                <select
                  id="hook-reject-status"
                  className="select"
                  value={hookOnReject}
                  onChange={(e) => setHookOnReject(e.target.value)}
                >
                  <option value="">不修改</option>
                  <option value="archived">已归档</option>
                  {statuses.map((s) => (
                    <option key={s.key} value={s.key}>{s.label || s.key}</option>
                  ))}
                </select>
              </div>
            </div>
            <p className="field-hint">
              内置状态：未读、已归档（不可公开）。公开 API 未带管理员 Token 时只返回公开状态和公开字段。
            </p>
          </div>
        </section>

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
                <span className="field-hint">仅支持小写字母、数字和连字符，提交地址为 /api/forms/&#123;slug&#125;/submit</span>
              </div>
              <div className="field field-full">
                <label htmlFor="form-desc">备注说明（可选）</label>
                <textarea
                  id="form-desc"
                  className="textarea"
                  rows={2}
                  value={description}
                  placeholder="内部说明，不会暴露给公开表单"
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
              <p className="card-desc">仅接收以下白名单字段，其余字段在提交时自动丢弃</p>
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
                    <th className="col-maxlen">最大长度</th>
                    <th>下拉选项（逗号分隔）</th>
                    <th className="col-row-ops">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {fields.map((field, index) => (
                    <tr key={index}>
                      <td>
                        <input
                          className="input input-sm mono"
                          value={field.name}
                          placeholder="name"
                          onChange={(e) => updateField(index, { name: e.target.value })}
                        />
                      </td>
                      <td>
                        <input
                          className="input input-sm"
                          value={field.label}
                          placeholder="标签"
                          onChange={(e) => updateField(index, { label: e.target.value })}
                        />
                      </td>
                      <td>
                        <select
                          className="select select-sm"
                          value={field.type}
                          onChange={(e) =>
                            updateField(index, { type: e.target.value as FieldItem['type'] })
                          }
                        >
                          <option value="text">text</option>
                          <option value="email">email</option>
                          <option value="textarea">textarea</option>
                          <option value="url">url</option>
                          <option value="select">select</option>
                          <option value="checkbox">checkbox</option>
                        </select>
                      </td>
                      <td className="col-req">
                        <input
                          type="checkbox"
                          checked={field.required}
                          onChange={(e) => updateField(index, { required: e.target.checked })}
                        />
                      </td>
                      <td className="col-admin">
                        <input
                          type="checkbox"
                          checked={field.admin_only}
                          onChange={(e) => updateField(index, { admin_only: e.target.checked })}
                          title="公开提交不接受此字段；管理员可在提交详情补填"
                        />
                      </td>
                      <td>
                        <input
                          type="number"
                          min={1}
                          max={20000}
                          className="input input-sm"
                          value={field.max_length}
                          onChange={(e) =>
                            updateField(index, {
                              max_length: Math.max(1, Number(e.target.value) || 2000),
                            })
                          }
                        />
                      </td>
                      <td>
                        <input
                          className="input input-sm"
                          disabled={field.type !== 'select'}
                          value={field.options.join(', ')}
                          placeholder={field.type === 'select' ? '选项A, 选项B' : '仅 select 需要'}
                          onChange={(e) =>
                            updateField(index, {
                              options: e.target.value
                                .split(',')
                                .map((s) => s.trim())
                                .filter(Boolean),
                            })
                          }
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
              <h2 className="card-title">通知、防护与跳转</h2>
              <p className="card-desc">人机验证、蜜罐字段、邮件通知与提交后跳转</p>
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
                    Cap{session?.server.cap_server_enabled ? '（服务端已就绪）' : '（服务端未启用 CAP_ENABLED）'}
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
              <div className="field">
                <label htmlFor="notify-emails">邮件通知收件人（逗号分隔）</label>
                <input
                  id="notify-emails"
                  className="input"
                  value={notifyEmails}
                  placeholder="ops@example.com, team@example.com"
                  onChange={(e) => setNotifyEmails(e.target.value)}
                />
              </div>
              <div className="field">
                <label htmlFor="redirect-url">传统表单提交成功跳转地址（可选）</label>
                <input
                  id="redirect-url"
                  className="input mono"
                  value={redirectUrl}
                  placeholder="https://example.com/thanks"
                  onChange={(e) => setRedirectUrl(e.target.value)}
                />
              </div>
            </div>
          </div>
        </section>

        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">异步 Hooks（审核与 Webhook）</h2>
              <p className="card-desc">提交落库后由后台队列异步执行，不阻塞前端提交响应</p>
            </div>
          </div>
          <div className="card-body">
            <HookBuilder
              hooks={hooks}
              onChange={setHooks}
              challengeProvider={challengeProvider}
              allowedHosts={session?.server.hook_allowed_hosts ?? []}
            />
          </div>
          <div className="card-footer">
            <Link to="/admin/forms" className="btn">
              返回列表
            </Link>
            <button type="submit" className="btn btn-primary" disabled={saving}>
              <Save size={15} />
              <span>{saving ? '保存中...' : isNew ? '创建表单' : '保存配置'}</span>
            </button>
          </div>
        </section>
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
          </div>
        </section>
      )}

      {!isNew && id && (
        <section className="card card-danger">
          <div className="card-header">
            <div>
              <h2 className="card-title">危险操作</h2>
              <p className="card-desc">删除表单会一并清空关联的提交记录、邮件队列与 Hook 任务</p>
            </div>
            <button
              type="button"
              className="btn btn-danger"
              disabled={deleting}
              onClick={() => void handleDelete()}
            >
              <Trash2 size={14} />
              <span>{deleting ? '删除中...' : '删除此表单'}</span>
            </button>
          </div>
        </section>
      )}
    </div>
  );
}
