import { FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import {
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  Check,
  Copy,
  KeyRound,
  Plus,
  RefreshCw,
  RotateCw,
  Save,
  ShieldAlert,
  Trash2,
  X,
} from 'lucide-react';
import { Pagination, PaginationFallback } from '../components/Pagination';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, invalidateCache } from '../lib/api';
import {
  copyToClipboard,
  DELIVERY_STATUS_OPTIONS,
  deliveryStatusBadgeClass,
  deliveryStatusLabel,
  formatTime,
  parsePageParam,
} from '../lib/format';
import type {
  FormGroupListResponse,
  FormsIndexResponse,
  PreHookRunsResponse,
  WebhookActionDto,
  WebhookDeliveriesResponse,
  WebhookEndpointDto,
  WebhooksListResponse,
  WebhookTemplateDto,
} from '../lib/types';

type Tab = 'endpoints' | 'deliveries' | 'pre_runs';

interface EditableAction {
  uid: string;
  action_type: string;
  configText: string;
  enabled: boolean;
}

const PHASE_LABELS: Record<string, string> = {
  event: '入库后异步事件 (event · 并行)',
  before_submission_create: '入库前同步前置 Hook (before_submission_create · 严格串行)',
};

const EVENT_LABELS: Record<string, string> = {
  'submission.created': '提交创建 (submission.created)',
  'submission.status_changed': '状态变更 (submission.status_changed)',
  'submission.archived': '提交归档 (submission.archived)',
  'submission.deleted': '提交删除 (submission.deleted)',
};

const ACTION_LABELS: Record<string, string> = {
  read_submission: '读取提交 (read_submission)',
  read_payload: '读取待插入草稿 (read_payload)',
  read_parent_submission: '读取父提交 (read_parent_submission)',
  query_submissions: '查询提交列表 (query_submissions)',
  condition: '条件判断 (condition)',
  render_template: '渲染模板 (render_template)',
  sanitize: '安全清洗 HTML/文本 (sanitize)',
  set_field: '设置草稿字段 (set_field)',
  reject: '拒绝提交 (reject)',
  send_email: '发送通用邮件 (send_email)',
  set_status: '修改状态 (set_status)',
  archive: '归档提交 (archive)',
  delete: '软删除提交 (delete · 需授权)',
  http_request: '出站 HTTP 请求 (http_request)',
  signed_http_request: '签名出站请求 (signed_http_request)',
};

const EVENT_PHASE_ACTIONS = [
  'read_submission',
  'read_parent_submission',
  'query_submissions',
  'condition',
  'render_template',
  'send_email',
  'set_status',
  'archive',
  'delete',
  'http_request',
  'signed_http_request',
];

const PRE_HOOK_PHASE_ACTIONS = [
  'read_payload',
  'read_parent_submission',
  'query_submissions',
  'condition',
  'sanitize',
  'set_field',
  'http_request',
  'signed_http_request',
  'reject',
];

const PERMISSION_LABELS: Record<string, string> = {
  'fields:private': '读取非公开字段 (fields:private)',
  'fields:admin_only': '读取管理员字段 (fields:admin_only)',
  'submissions:delete': '允许软删除提交 (submissions:delete)',
  'email:verified_author': '允许发信给已确认父提交作者 (email:verified_author)',
};

const ACTION_DEFAULT_CONFIG: Record<string, Record<string, unknown>> = {
  read_submission: { as: 'sub' },
  read_payload: {},
  read_parent_submission: { field: 'parent_id', as: 'root' },
  query_submissions: { status: 'new', limit: 20 },
  condition: {
    path: 'draft.nickname',
    op: 'equals',
    value: 'admin',
    normalize: 'none',
    on_false: 'stop',
  },
  render_template: { output: 'summary', template: '{{form.name}}: {{submission.id}}' },
  sanitize: { field: 'content', profile: 'html' },
  set_field: { field: 'content', value: '{{draft.content}}' },
  reject: { status: 403, code: 'admin_login_required', message: '需要管理员登录', field: '' },
  send_email: {
    to: ['ops@example.com'],
    dedupe_recipients: true,
    subject: '{{form.name}} 新提交',
    content: '{{submission.payload_text}}',
    format: 'text',
  },
  set_status: { status: 'handled', reason: 'webhook' },
  archive: { reason: 'archived by webhook' },
  delete: { reason: 'deleted by webhook' },
  http_request: {
    url: 'https://api.example.com/webhook',
    method: 'POST',
    headers: {},
    body: {
      event: '{{event.type}}',
      submission_id: '{{submission.id}}',
      payload: '{{submission.payload}}',
    },
  },
  signed_http_request: {
    url: 'https://green-cip.cn-shanghai.aliyuncs.com',
    method: 'POST',
    body_type: 'form',
    body: {
      Service: 'ugc_moderation_byllm_ec',
      ServiceParameters: {
        content: '{{sub.payload.content}}',
        dataId: '{{sub.id}}',
      },
    },
    signing: {
      type: 'aliyun_rpc',
      action: 'TextModerationPlus',
      version: '2022-03-02',
      access_key_id: 'env:RFORM_WEBHOOK_ALIYUN_ACCESS_KEY_ID',
      access_key_secret: 'env:RFORM_WEBHOOK_ALIYUN_ACCESS_KEY_SECRET',
    },
    as: 'review',
  },
};

const ACTION_HINTS: Record<string, string> = {
  read_payload: '读取当前待插入的提交草稿写入 draft 上下文；可通过 auth.is_admin / auth.admin_id 只读访问后端认证状态。',
  read_parent_submission:
    '支持 field（父提交 ID 字段名，默认 parent_id）与 as（自定义上下文别名，如 root / mention；留空默认 parent，不可为保留名）。',
  condition:
    '支持 value 或 value_path 二选一（不可同时设置）；normalize 支持 none / email（trim+小写）；on_false 支持 stop / skip_next。',
  sanitize:
    '基于 ammonia 执行白名单安全清洗，支持 profile（如 html / text 或表单自定义 profile）与可选 inline config；强制移除 script/style/iframe/object/svg/math/on*/javascript:。',
  set_field:
    '仅允许替换当前表单已定义的非派生、非系统字段；修改 admin_only 字段要求后端管理员凭证；修改 HTML 字段后自动重新 sanitize。',
  reject:
    '立即中止前置 Hook 链并拒绝提交（零数据库/事件/邮件副作用）；status 仅允许 400 / 403 / 409 / 422。',
  signed_http_request:
    '支持 generic_hmac 和 aliyun_rpc；body_type 可选 json/form/raw（form 字段值为对象/数组时自动安全序列化为 JSON，避免注入）；签名凭据仅支持 env:RFORM_WEBHOOK_*（支持 <NAME>_FILE 伴生文件挂载），禁止明文或任意路径。',
  send_email:
    'to 支持字符串或最多 20 项数组（静态邮箱或 {{parent.author_email}} / {{root.author_email}} / {{mention.author_email}}），dedupe_recipients 数组默认 true；禁止指定 from。',
};

let uidSeq = 0;
function nextUid() {
  uidSeq += 1;
  return `wa-ui-${uidSeq}`;
}

function toEditableActions(actions: WebhookActionDto[]): EditableAction[] {
  return actions.map((a) => ({
    uid: nextUid(),
    action_type: a.action_type,
    configText: JSON.stringify(a.config ?? {}, null, 2),
    enabled: a.enabled !== false,
  }));
}

export function WebhooksPage() {
  const [searchParams, setSearchParams] = useSearchParams();
  const { notify, session } = useAuth();
  const initialFormId = searchParams.get('form_id') ?? '';
  const initialGroupId = searchParams.get('group_id') ?? '';
  const tabParam = searchParams.get('tab');
  const activeTab: Tab =
    tabParam === 'deliveries'
      ? 'deliveries'
      : tabParam === 'pre_runs'
        ? 'pre_runs'
        : 'endpoints';
  const deliveryStatusFilter = searchParams.get('status') ?? '';
  const deliveryPage = parsePageParam(searchParams.get('page'));

  const [webhooks, setWebhooks] = useState<WebhookEndpointDto[]>([]);
  const [templates, setTemplates] = useState<WebhookTemplateDto[]>([]);
  const [formsList, setFormsList] = useState<{ id: string; name: string; slug: string }[]>([]);
  const [groupsList, setGroupsList] = useState<{ id: string; name: string; slug: string }[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');

  const [deliveries, setDeliveries] = useState<WebhookDeliveriesResponse | null>(null);
  const [deliveriesLoading, setDeliveriesLoading] = useState(false);
  const [retryingId, setRetryingId] = useState('');

  const [preRuns, setPreRuns] = useState<PreHookRunsResponse | null>(null);
  const [preRunsLoading, setPreRunsLoading] = useState(false);

  // Editor state
  const [editorOpen, setEditorOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [editorError, setEditorError] = useState('');
  const [revealedSecret, setRevealedSecret] = useState<string | null>(null);
  const [copiedSecret, setCopiedSecret] = useState(false);

  const [name, setName] = useState('');
  const [phase, setPhase] = useState<'event' | 'before_submission_create'>('event');
  const [position, setPosition] = useState(0);
  const [scopeKind, setScopeKind] = useState<'form' | 'group'>(initialGroupId ? 'group' : 'form');
  const [formId, setFormId] = useState(initialFormId);
  const [groupId, setGroupId] = useState(initialGroupId);
  const [eventTypes, setEventTypes] = useState<string[]>(['submission.created']);
  const [filtersText, setFiltersText] = useState('{}');
  const [permissions, setPermissions] = useState<string[]>([]);
  const [enabled, setEnabled] = useState(true);
  const [allowSelfEvents, setAllowSelfEvents] = useState(false);
  const [maxAttempts, setMaxAttempts] = useState(5);
  const [backoffSecs, setBackoffSecs] = useState(30);
  const [timeoutMs, setTimeoutMs] = useState(5000);
  const [secretInput, setSecretInput] = useState('');
  const [actions, setActions] = useState<EditableAction[]>([]);

  const reqRef = useRef(0);

  const loadEndpoints = useCallback(async () => {
    const reqId = ++reqRef.current;
    setLoading(true);
    setError('');
    try {
      const qs = new URLSearchParams();
      if (initialFormId) qs.set('form_id', initialFormId);
      if (initialGroupId) qs.set('group_id', initialGroupId);
      const [whRes, tplRes, formsRes, groupsRes] = await Promise.all([
        apiFetch<WebhooksListResponse>(`/api/admin/webhooks${qs.toString() ? `?${qs}` : ''}`),
        apiFetch<{ templates: WebhookTemplateDto[] }>('/api/admin/webhook-templates'),
        apiFetch<FormsIndexResponse>('/api/admin/forms?include_grouped=true&page=1'),
        apiFetch<FormGroupListResponse>('/api/admin/form-groups?page=1'),
      ]);
      if (reqId !== reqRef.current) return;
      setWebhooks(whRes.webhooks);
      setTemplates(tplRes.templates);
      setFormsList(formsRes.forms.map((f) => ({ id: f.id, name: f.name, slug: f.slug })));
      setGroupsList(groupsRes.groups.map((g) => ({ id: g.id, name: g.name, slug: g.slug })));
    } catch (err) {
      if (reqId !== reqRef.current) return;
      setError(err instanceof Error ? err.message : '加载 Webhook 列表失败');
    } finally {
      if (reqId === reqRef.current) setLoading(false);
    }
  }, [initialFormId, initialGroupId]);

  const loadDeliveries = useCallback(async () => {
    setDeliveriesLoading(true);
    setError('');
    try {
      const qs = new URLSearchParams();
      if (deliveryStatusFilter) qs.set('status', deliveryStatusFilter);
      if (deliveryPage > 1) qs.set('page', String(deliveryPage));
      const res = await apiFetch<WebhookDeliveriesResponse>(
        `/api/admin/webhook-deliveries${qs.toString() ? `?${qs}` : ''}`
      );
      setDeliveries(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : '加载投递日志失败');
    } finally {
      setDeliveriesLoading(false);
    }
  }, [deliveryStatusFilter, deliveryPage]);

  const loadPreRuns = useCallback(async () => {
    setPreRunsLoading(true);
    setError('');
    try {
      const qs = new URLSearchParams();
      if (initialFormId) qs.set('form_id', initialFormId);
      if (deliveryStatusFilter) qs.set('status', deliveryStatusFilter);
      if (deliveryPage > 1) qs.set('page', String(deliveryPage));
      const res = await apiFetch<PreHookRunsResponse>(
        `/api/admin/pre-hook-runs${qs.toString() ? `?${qs}` : ''}`
      );
      setPreRuns(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : '加载前置 Hook 日志失败');
    } finally {
      setPreRunsLoading(false);
    }
  }, [initialFormId, deliveryStatusFilter, deliveryPage]);

  useEffect(() => {
    void loadEndpoints();
  }, [loadEndpoints]);

  useEffect(() => {
    if (activeTab === 'deliveries') {
      void loadDeliveries();
    } else if (activeTab === 'pre_runs') {
      void loadPreRuns();
    }
  }, [activeTab, loadDeliveries, loadPreRuns]);

  const openNewFromTemplate = (tpl?: WebhookTemplateDto) => {
    setEditingId(null);
    setEditorError('');
    setRevealedSecret(null);
    setName(tpl ? tpl.name : '');
    setPhase('event');
    setPosition(0);
    setScopeKind(initialGroupId ? 'group' : 'form');
    setFormId(initialFormId || formsList[0]?.id || '');
    setGroupId(initialGroupId || groupsList[0]?.id || '');
    setEventTypes(tpl?.definition.event_types ?? ['submission.created']);
    setFiltersText(JSON.stringify(tpl?.definition.filters ?? {}, null, 2));
    setPermissions(tpl?.definition.permissions ?? []);
    setEnabled(true);
    setAllowSelfEvents(false);
    setMaxAttempts(5);
    setBackoffSecs(30);
    setTimeoutMs(5000);
    setSecretInput('');
    setActions(
      toEditableActions(
        tpl?.definition.actions ?? [
          { action_type: 'read_submission', config: {}, enabled: true },
          { action_type: 'http_request', config: ACTION_DEFAULT_CONFIG.http_request, enabled: true },
        ]
      )
    );
    setEditorOpen(true);
  };

  const openEdit = (ep: WebhookEndpointDto) => {
    setEditingId(ep.id);
    setEditorError('');
    setRevealedSecret(null);
    setName(ep.name);
    setPhase(ep.phase === 'before_submission_create' ? 'before_submission_create' : 'event');
    setPosition(ep.position ?? 0);
    setScopeKind(ep.group_id ? 'group' : 'form');
    setFormId(ep.form_id ?? '');
    setGroupId(ep.group_id ?? '');
    setEventTypes(ep.event_types ?? ['submission.created']);
    setFiltersText(JSON.stringify(ep.filters ?? {}, null, 2));
    setPermissions(ep.permissions ?? []);
    setEnabled(ep.enabled);
    setAllowSelfEvents(ep.allow_self_events);
    setMaxAttempts(ep.max_attempts);
    setBackoffSecs(ep.backoff_secs);
    setTimeoutMs(ep.timeout_ms);
    setSecretInput(ep.secret_mode.startsWith('env:') ? ep.secret_mode : '');
    setActions(toEditableActions(ep.actions));
    setEditorOpen(true);
  };

  const toggleEvent = (ev: string) => {
    setEventTypes((prev) =>
      prev.includes(ev) ? prev.filter((x) => x !== ev) : [...prev, ev]
    );
  };

  const togglePermission = (perm: string) => {
    setPermissions((prev) =>
      prev.includes(perm) ? prev.filter((x) => x !== perm) : [...prev, perm]
    );
  };

  const addAction = (actionType: string) => {
    setActions((prev) => [
      ...prev,
      {
        uid: nextUid(),
        action_type: actionType,
        configText: JSON.stringify(ACTION_DEFAULT_CONFIG[actionType] ?? {}, null, 2),
        enabled: true,
      },
    ]);
  };

  const moveAction = (index: number, dir: -1 | 1) => {
    setActions((prev) => {
      const target = index + dir;
      if (target < 0 || target >= prev.length) return prev;
      const copy = [...prev];
      const [item] = copy.splice(index, 1);
      copy.splice(target, 0, item);
      return copy;
    });
  };

  const handleSave = async (e: FormEvent) => {
    e.preventDefault();
    setEditorError('');
    let parsedFilters: Record<string, unknown>;
    try {
      const f = JSON.parse(filtersText || '{}');
      if (!f || typeof f !== 'object' || Array.isArray(f)) {
        throw new Error('filters 必须是 JSON 对象');
      }
      parsedFilters = f as Record<string, unknown>;
    } catch (err) {
      setEditorError(err instanceof Error ? err.message : 'filters JSON 无效');
      return;
    }

    const parsedActions: WebhookActionDto[] = [];
    for (let i = 0; i < actions.length; i += 1) {
      const a = actions[i];
      try {
        const cfg = JSON.parse(a.configText || '{}');
        if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) {
          throw new Error(`第 ${i + 1} 步动作 config 必须是 JSON 对象`);
        }
        parsedActions.push({
          action_type: a.action_type,
          config: cfg as Record<string, unknown>,
          enabled: a.enabled,
        });
      } catch (err) {
        setEditorError(
          `第 ${i + 1} 步 (${a.action_type}) JSON 解析失败: ${err instanceof Error ? err.message : ''}`
        );
        return;
      }
    }

    const body: Record<string, unknown> = {
      name,
      phase,
      position,
      form_id: scopeKind === 'form' ? formId : null,
      group_id: scopeKind === 'group' ? groupId : null,
      event_types: phase === 'before_submission_create' ? [] : eventTypes,
      filters: parsedFilters,
      permissions,
      enabled,
      allow_self_events: allowSelfEvents,
      max_attempts: maxAttempts,
      backoff_secs: backoffSecs,
      timeout_ms: timeoutMs,
      actions: parsedActions,
    };
    if (secretInput.trim() !== '') {
      body.secret = secretInput.trim();
    }

    setSaving(true);
    try {
      if (editingId) {
        await apiFetch(`/api/admin/webhooks/${encodeURIComponent(editingId)}`, {
          method: 'PUT',
          body,
        });
        notify('Webhook 已更新');
      } else {
        const res = await apiFetch<{ generated_secret?: string | null }>('/api/admin/webhooks', {
          method: 'POST',
          body,
        });
        notify('Webhook 已创建');
        if (res.generated_secret) {
          setRevealedSecret(res.generated_secret);
        }
      }
      invalidateCache('forms:');
      setEditorOpen(false);
      await loadEndpoints();
    } catch (err) {
      setEditorError(err instanceof ApiError ? err.message : '保存 Webhook 失败');
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async (ep: WebhookEndpointDto) => {
    if (!window.confirm(`确定删除 Webhook「${ep.name}」及其投递日志？`)) return;
    try {
      await apiFetch(`/api/admin/webhooks/${encodeURIComponent(ep.id)}`, { method: 'DELETE' });
      invalidateCache('forms:');
      notify('Webhook 已删除');
      await loadEndpoints();
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '删除失败', 'danger');
    }
  };

  const handleRotateSecret = async (ep: WebhookEndpointDto) => {
    if (!window.confirm(`确定轮换「${ep.name}」的出站签名密钥？旧密钥将在 24 小时内通过 X-RForm-Signature-Previous 兼容发送。`)) {
      return;
    }
    try {
      const res = await apiFetch<{ secret: string }>(
        `/api/admin/webhooks/${encodeURIComponent(ep.id)}/rotate-secret`,
        { method: 'POST' }
      );
      setRevealedSecret(res.secret);
      setCopiedSecret(false);
      notify('出站签名密钥已轮换（请立即复制保存，关闭后不再显示）');
      await loadEndpoints();
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '轮换失败', 'danger');
    }
  };

  const handleCircuitBreak = async (ep: WebhookEndpointDto) => {
    const trip = !ep.circuit_broken_at;
    const msg = trip
      ? `确定手动熔断「${ep.name}」？待投递任务将立即中止。`
      : `确定解除「${ep.name}」的熔断状态并恢复事件投递？`;
    if (!window.confirm(msg)) return;
    try {
      await apiFetch(`/api/admin/webhooks/${encodeURIComponent(ep.id)}/circuit-break`, {
        method: 'POST',
        body: { trip },
      });
      notify(trip ? 'Webhook 已熔断' : 'Webhook 熔断已解除');
      await loadEndpoints();
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '操作失败', 'danger');
    }
  };

  const handleRetryDelivery = async (deliveryId: string) => {
    setRetryingId(deliveryId);
    try {
      await apiFetch(`/api/admin/webhook-deliveries/${encodeURIComponent(deliveryId)}/retry`, {
        method: 'POST',
      });
      notify('投递任务已重新排队');
      await loadDeliveries();
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '重试失败', 'danger');
    } finally {
      setRetryingId('');
    }
  };

  const setTab = (tab: Tab) => {
    const next = new URLSearchParams(searchParams);
    next.delete('status');
    next.delete('page');
    if (tab === 'endpoints') {
      next.delete('tab');
    } else {
      next.set('tab', tab);
    }
    setSearchParams(next);
  };

  const allowedActionList =
    phase === 'before_submission_create' ? PRE_HOOK_PHASE_ACTIONS : EVENT_PHASE_ACTIONS;

  const formNameById = new Map(formsList.map((f) => [f.id, `${f.name} (${f.slug})`]));
  const groupNameById = new Map(groupsList.map((g) => [g.id, `${g.name} (${g.slug})`]));

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <h1 className="page-title">Webhook 自动化流水线</h1>
          <p className="page-subtitle">
            统一事件触发、结构化读取/查询、条件判断、通用邮件、状态更新与出站签名 HTTP 请求
          </p>
        </div>
        <div className="page-actions">
          <button
            type="button"
            className="btn"
            onClick={() =>
              activeTab === 'endpoints'
                ? void loadEndpoints()
                : activeTab === 'deliveries'
                  ? void loadDeliveries()
                  : void loadPreRuns()
            }
          >
            <RefreshCw size={14} />
            <span>刷新</span>
          </button>
          <button type="button" className="btn btn-primary" onClick={() => openNewFromTemplate()}>
            <Plus size={14} />
            <span>新建 Webhook</span>
          </button>
        </div>
      </div>

      {revealedSecret && (
        <div className="alert alert-warn">
          <div className="form-stack" style={{ width: '100%' }}>
            <strong>出站签名密钥（仅显示一次，请立即保存）：</strong>
            <div className="input-action-row">
              <code className="mono">{revealedSecret}</code>
              <button
                type="button"
                className="btn btn-sm"
                onClick={async () => {
                  if (await copyToClipboard(revealedSecret)) {
                    setCopiedSecret(true);
                    notify('已复制签名密钥');
                  }
                }}
              >
                {copiedSecret ? <Check size={13} /> : <Copy size={13} />}
                <span>{copiedSecret ? '已复制' : '复制'}</span>
              </button>
              <button
                type="button"
                className="btn btn-sm btn-ghost"
                onClick={() => setRevealedSecret(null)}
              >
                关闭
              </button>
            </div>
          </div>
        </div>
      )}

      {error && <div className="alert alert-danger">{error}</div>}

      <div className="tabs group-tabs" role="tablist">
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === 'endpoints'}
          className={`tab-btn${activeTab === 'endpoints' ? ' active' : ''}`}
          onClick={() => setTab('endpoints')}
        >
          流水线配置 ({webhooks.length})
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === 'deliveries'}
          className={`tab-btn${activeTab === 'deliveries' ? ' active' : ''}`}
          onClick={() => setTab('deliveries')}
        >
          异步投递日志
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === 'pre_runs'}
          className={`tab-btn${activeTab === 'pre_runs' ? ' active' : ''}`}
          onClick={() => setTab('pre_runs')}
        >
          前置 Hook 日志
        </button>
      </div>

      {editorOpen && (
        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">{editingId ? '编辑 Webhook 流水线' : '新建 Webhook 流水线'}</h2>
              <p className="card-desc">
                内部动作在服务端直接执行，不暴露公网内部 API，也不需要配置调用 rform 的 API Key。
              </p>
            </div>
            <button
              type="button"
              className="btn btn-ghost btn-icon"
              onClick={() => setEditorOpen(false)}
            >
              <X size={16} />
            </button>
          </div>
          <form className="card-body form-stack" onSubmit={(e) => void handleSave(e)}>
            {editorError && <div className="alert alert-danger">{editorError}</div>}

            <div className="form-grid">
              <div className="field">
                <label htmlFor="wh-name">名称</label>
                <input
                  id="wh-name"
                  className="input"
                  required
                  value={name}
                  placeholder="例如：新提交邮件通知 / LLM 分类流水线"
                  onChange={(e) => setName(e.target.value)}
                />
              </div>

              <div className="field">
                <label htmlFor="wh-phase">执行阶段 (phase)</label>
                <select
                  id="wh-phase"
                  className="select"
                  value={phase}
                  onChange={(e) => {
                    const nextPhase =
                      e.target.value === 'before_submission_create'
                        ? 'before_submission_create'
                        : 'event';
                    setPhase(nextPhase);
                    if (nextPhase === 'before_submission_create') {
                      if (timeoutMs > 5000) setTimeoutMs(2000);
                      setActions([
                        {
                          uid: nextUid(),
                          action_type: 'read_payload',
                          configText: '{}',
                          enabled: true,
                        },
                      ]);
                    }
                  }}
                >
                  {Object.entries(PHASE_LABELS).map(([k, label]) => (
                    <option key={k} value={k}>
                      {label}
                    </option>
                  ))}
                </select>
              </div>

              {phase === 'before_submission_create' && (
                <div className="field">
                  <label htmlFor="wh-position">串行顺序 (position，升序执行)</label>
                  <input
                    id="wh-position"
                    type="number"
                    min={-1000}
                    max={10000}
                    className="input"
                    value={position}
                    onChange={(e) => setPosition(Math.trunc(Number(e.target.value)) || 0)}
                  />
                  <span className="field-hint">
                    同一提交的所有前置 Hook 按 position 升序（同值按 created_at / id 升序）严格串行执行。
                  </span>
                </div>
              )}

              <div className="field">
                <label htmlFor="wh-scope-kind">绑定作用域</label>
                <select
                  id="wh-scope-kind"
                  className="select"
                  value={scopeKind}
                  onChange={(e) => setScopeKind(e.target.value as 'form' | 'group')}
                >
                  <option value="form">单个表单</option>
                  <option value="group">整个表单组</option>
                </select>
              </div>

              {scopeKind === 'form' ? (
                <div className="field">
                  <label htmlFor="wh-form">目标表单</label>
                  <select
                    id="wh-form"
                    className="select"
                    required
                    value={formId}
                    onChange={(e) => setFormId(e.target.value)}
                  >
                    <option value="">请选择表单...</option>
                    {formsList.map((f) => (
                      <option key={f.id} value={f.id}>
                        {f.name} ({f.slug})
                      </option>
                    ))}
                  </select>
                </div>
              ) : (
                <div className="field">
                  <label htmlFor="wh-group">目标表单组</label>
                  <select
                    id="wh-group"
                    className="select"
                    required
                    value={groupId}
                    onChange={(e) => setGroupId(e.target.value)}
                  >
                    <option value="">请选择表单组...</option>
                    {groupsList.map((g) => (
                      <option key={g.id} value={g.id}>
                        {g.name} ({g.slug})
                      </option>
                    ))}
                  </select>
                </div>
              )}

              <div className="field">
                <label htmlFor="wh-secret">出站签名 Secret（可选，留空保持不变或自动生成）</label>
                <input
                  id="wh-secret"
                  className="input mono"
                  value={secretInput}
                  placeholder="env:RFORM_WEBHOOK_SECRET 或留空"
                  onChange={(e) => setSecretInput(e.target.value)}
                />
                <span className="field-hint">
                  用于签署出站 HTTP 请求头 X-RForm-Signature，支持 env:RFORM_WEBHOOK_* 引用。
                </span>
              </div>
            </div>

            {phase === 'event' && (
              <div className="field">
                <label>订阅事件（至少选一项）</label>
                <div className="filter-pills">
                  {Object.entries(EVENT_LABELS).map(([ev, label]) => (
                    <label key={ev} className="checkbox-row">
                      <input
                        type="checkbox"
                        checked={eventTypes.includes(ev)}
                        onChange={() => toggleEvent(ev)}
                      />
                      <span>{label}</span>
                    </label>
                  ))}
                </div>
              </div>
            )}

            <div className="field">
              <label>显式授权权限（默认最小权限，按需开启）</label>
              <div className="filter-pills">
                {Object.entries(PERMISSION_LABELS).map(([perm, label]) => (
                  <label key={perm} className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={permissions.includes(perm)}
                      onChange={() => togglePermission(perm)}
                    />
                    <span>{label}</span>
                  </label>
                ))}
              </div>
            </div>

            <div className="form-grid">
              <div className="field">
                <label htmlFor="wh-filters">触发过滤条件 (JSON)</label>
                <textarea
                  id="wh-filters"
                  className="textarea textarea-mono"
                  rows={3}
                  value={filtersText}
                  onChange={(e) => setFiltersText(e.target.value)}
                />
                <span className="field-hint">
                  支持 status、from_status、to_status、field_equals。
                </span>
              </div>

              <div className="field">
                <label>重试与防循环策略</label>
                <div className="form-grid">
                  <div>
                    <span className="field-hint">最大重试</span>
                    <input
                      type="number"
                      min={1}
                      max={10}
                      className="input input-sm"
                      value={maxAttempts}
                      onChange={(e) => setMaxAttempts(Number(e.target.value) || 5)}
                    />
                  </div>
                  <div>
                    <span className="field-hint">退避秒数</span>
                    <input
                      type="number"
                      min={5}
                      max={3600}
                      className="input input-sm"
                      value={backoffSecs}
                      onChange={(e) => setBackoffSecs(Number(e.target.value) || 30)}
                    />
                  </div>
                  <div>
                    <span className="field-hint">HTTP 超时(ms)</span>
                    <input
                      type="number"
                      min={500}
                      max={30000}
                      className="input input-sm"
                      value={timeoutMs}
                      onChange={(e) => setTimeoutMs(Number(e.target.value) || 5000)}
                    />
                  </div>
                </div>
                <div style={{ marginTop: 8, display: 'flex', gap: 16 }}>
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={enabled}
                      onChange={(e) => setEnabled(e.target.checked)}
                    />
                    <span>启用</span>
                  </label>
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={allowSelfEvents}
                      onChange={(e) => setAllowSelfEvents(e.target.checked)}
                    />
                    <span>允许接收自身产生的事件（默认关闭防循环）</span>
                  </label>
                </div>
              </div>
            </div>

            <div className="field">
              <div className="card-header" style={{ padding: '8px 0', borderBottom: 'none' }}>
                <label>动作流水线（按顺序执行，共 {actions.length} 步）</label>
                <div className="page-actions">
                  <select
                    className="select select-sm select-compact"
                    aria-label="添加动作"
                    defaultValue=""
                    onChange={(e) => {
                      if (e.target.value) {
                        addAction(e.target.value);
                        e.target.value = '';
                      }
                    }}
                  >
                    <option value="">+ 添加动作步骤...</option>
                    {allowedActionList.map((k) => (
                      <option key={k} value={k}>
                        {ACTION_LABELS[k] ?? k}
                      </option>
                    ))}
                  </select>
                </div>
              </div>
              {session?.server.webhook_allowed_hosts &&
                session.server.webhook_allowed_hosts.length > 0 && (
                  <div className="field-hint">
                    出站 HTTP 允许主机白名单：{session.server.webhook_allowed_hosts.join(', ')}
                  </div>
                )}

              <div className="form-stack">
                {actions.map((act, idx) => (
                  <div key={act.uid} className="job-item">
                    <div className="job-head">
                      <strong>
                        #{idx + 1} · {ACTION_LABELS[act.action_type] ?? act.action_type}
                      </strong>
                      <div className="row-actions">
                        <label className="checkbox-row">
                          <input
                            type="checkbox"
                            checked={act.enabled}
                            onChange={(e) =>
                              setActions((prev) =>
                                prev.map((x, i) =>
                                  i === idx ? { ...x, enabled: e.target.checked } : x
                                )
                              )
                            }
                          />
                          <span>启用</span>
                        </label>
                        <button
                          type="button"
                          className="btn btn-icon btn-ghost"
                          disabled={idx === 0}
                          onClick={() => moveAction(idx, -1)}
                        >
                          <ArrowUp size={13} />
                        </button>
                        <button
                          type="button"
                          className="btn btn-icon btn-ghost"
                          disabled={idx === actions.length - 1}
                          onClick={() => moveAction(idx, 1)}
                        >
                          <ArrowDown size={13} />
                        </button>
                        <button
                          type="button"
                          className="btn btn-icon btn-ghost"
                          disabled={actions.length <= 1}
                          onClick={() => setActions((prev) => prev.filter((_, i) => i !== idx))}
                        >
                          <Trash2 size={13} />
                        </button>
                      </div>
                    </div>
                    <textarea
                      className="textarea textarea-mono"
                      rows={5}
                      spellCheck={false}
                      value={act.configText}
                      onChange={(e) =>
                        setActions((prev) =>
                          prev.map((x, i) => (i === idx ? { ...x, configText: e.target.value } : x))
                        )
                      }
                    />
                    {ACTION_HINTS[act.action_type] && (
                      <span className="field-hint">{ACTION_HINTS[act.action_type]}</span>
                    )}
                  </div>
                ))}
              </div>
            </div>

            <div className="page-actions">
              <button type="submit" className="btn btn-primary" disabled={saving}>
                <Save size={14} />
                <span>{saving ? '保存中...' : '保存 Webhook'}</span>
              </button>
              <button type="button" className="btn" onClick={() => setEditorOpen(false)}>
                取消
              </button>
            </div>
          </form>
        </section>
      )}

      {activeTab === 'endpoints' && (
        <div className="form-stack">
          {templates.length > 0 && !editorOpen && (
            <section className="card">
              <div className="card-header">
                <div>
                  <h2 className="card-title">从内置模板快速创建</h2>
                  <p className="card-desc">
                    内置模板为通用流水线预设（通用 Email、HTTP、条件、读取后动作），不包含业务角色硬编码与 LLM 专用类型
                  </p>
                </div>
              </div>
              <div className="card-body">
                <div className="stat-strip">
                  {templates.map((tpl) => (
                    <div key={tpl.id} className="stat-card">
                      <div className="cell-primary">{tpl.name}</div>
                      <p className="field-hint" style={{ margin: '6px 0 10px' }}>
                        {tpl.description}
                      </p>
                      <button
                        type="button"
                        className="btn btn-sm"
                        onClick={() => openNewFromTemplate(tpl)}
                      >
                        <Plus size={13} />
                        <span>使用此模板</span>
                      </button>
                    </div>
                  ))}
                </div>
              </div>
            </section>
          )}

          <section className="card">
            <div className="card-header">
              <div>
                <h2 className="card-title">已配置的 Webhook 流水线</h2>
                <p className="card-desc">
                  {initialFormId
                    ? `当前仅显示表单 ${formNameById.get(initialFormId) ?? initialFormId} 的流水线`
                    : initialGroupId
                      ? `当前仅显示表单组 ${groupNameById.get(initialGroupId) ?? initialGroupId} 的流水线`
                      : '管理全站表单与表单组的自动化动作流水线'}
                </p>
              </div>
              {(initialFormId || initialGroupId) && (
                <Link to="/admin/webhooks" className="btn btn-sm">
                  查看全部
                </Link>
              )}
            </div>

            {loading ? (
              <div className="skeleton-stack">
                <div className="skeleton-bar" />
                <div className="skeleton-bar skeleton-bar-mid" />
              </div>
            ) : webhooks.length === 0 ? (
              <div className="empty-state">
                <p className="empty-title">暂无 Webhook 流水线</p>
                <p className="empty-desc">
                  从上方内置模板创建 Email 通知、出站 HTTP 请求或读取后状态变更流水线。
                </p>
              </div>
            ) : (
              <div className="table-wrap">
                <table className="table">
                  <thead>
                    <tr>
                      <th>名称 / 作用域</th>
                      <th>触发事件</th>
                      <th>动作流水线</th>
                      <th>状态</th>
                      <th className="col-actions">操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {webhooks.map((ep) => (
                      <tr key={ep.id}>
                        <td>
                          <div className="cell-primary">{ep.name}</div>
                          <div className="cell-sub mono">
                            {ep.form_id
                              ? `表单: ${formNameById.get(ep.form_id) ?? ep.form_id.slice(0, 8)}`
                              : ep.group_id
                                ? `表单组: ${groupNameById.get(ep.group_id) ?? ep.group_id.slice(0, 8)}`
                                : '—'}
                          </div>
                        </td>
                        <td>
                          <div className="row-actions" style={{ flexWrap: 'wrap' }}>
                            {ep.phase === 'before_submission_create' ? (
                              <span className="badge badge-warn mono">
                                before_submission_create · #{ep.position}
                              </span>
                            ) : (
                              ep.event_types.map((ev) => (
                                <span key={ev} className="badge mono">
                                  {ev}
                                </span>
                              ))
                            )}
                          </div>
                        </td>
                        <td>
                          <div className="cell-sub mono">
                            {ep.actions.map((a) => a.action_type).join(' → ')}
                          </div>
                          {ep.permissions.length > 0 && (
                            <div className="cell-sub">
                              权限：{ep.permissions.join(', ')}
                            </div>
                          )}
                        </td>
                        <td>
                          {ep.circuit_broken_at ? (
                            <span className="badge badge-danger">
                              <AlertTriangle size={12} /> 已熔断
                            </span>
                          ) : ep.enabled ? (
                            <span className="badge badge-success">运行中</span>
                          ) : (
                            <span className="badge">已停用</span>
                          )}
                        </td>
                        <td className="col-actions">
                          <div className="row-actions">
                            <button
                              type="button"
                              className="btn btn-sm"
                              onClick={() => openEdit(ep)}
                            >
                              编辑
                            </button>
                            <button
                              type="button"
                              className="btn btn-sm"
                              title="轮换出站 HMAC 签名密钥"
                              onClick={() => void handleRotateSecret(ep)}
                            >
                              <KeyRound size={13} />
                            </button>
                            <button
                              type="button"
                              className={`btn btn-sm${ep.circuit_broken_at ? '' : ' btn-danger'}`}
                              title={ep.circuit_broken_at ? '解除熔断' : '手动熔断'}
                              onClick={() => void handleCircuitBreak(ep)}
                            >
                              <ShieldAlert size={13} />
                              <span>{ep.circuit_broken_at ? '恢复' : '熔断'}</span>
                            </button>
                            <button
                              type="button"
                              className="btn btn-sm btn-danger"
                              onClick={() => void handleDelete(ep)}
                            >
                              <Trash2 size={13} />
                            </button>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </section>
        </div>
      )}

      {activeTab === 'deliveries' && (
        <section className="card">
          <div className="toolbar">
            <div className="filter-pills">
              <button
                type="button"
                className={`pill${deliveryStatusFilter === '' ? ' active' : ''}`}
                onClick={() => {
                  const next = new URLSearchParams(searchParams);
                  next.set('tab', 'deliveries');
                  next.delete('status');
                  next.delete('page');
                  setSearchParams(next);
                }}
              >
                全部
              </button>
              {DELIVERY_STATUS_OPTIONS.map((opt) => (
                <button
                  key={opt.value}
                  type="button"
                  className={`pill${deliveryStatusFilter === opt.value ? ' active' : ''}`}
                  onClick={() => {
                    const next = new URLSearchParams(searchParams);
                    next.set('tab', 'deliveries');
                    next.set('status', opt.value);
                    next.delete('page');
                    setSearchParams(next);
                  }}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>

          {deliveriesLoading ? (
            <div className="skeleton-stack">
              <div className="skeleton-bar" />
              <div className="skeleton-bar skeleton-bar-mid" />
            </div>
          ) : !deliveries || deliveries.deliveries.length === 0 ? (
            <div className="empty-state">
              <p className="empty-title">暂无 Webhook 投递记录</p>
              <p className="empty-desc">事件触发并匹配 Webhook 后，投递状态与步骤日志将显示在这里。</p>
            </div>
          ) : (
            <div className="table-wrap">
              <table className="table">
                <thead>
                  <tr>
                    <th>Webhook / 事件</th>
                    <th>表单 / 提交</th>
                    <th>状态</th>
                    <th>尝试 / HTTP</th>
                    <th>详情 / 错误</th>
                    <th>更新时间</th>
                    <th className="col-actions">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {deliveries.deliveries.map((row) => (
                    <tr key={row.id}>
                      <td>
                        <div className="cell-primary">{row.endpoint_name}</div>
                        <div className="cell-sub mono">{row.event_id}</div>
                      </td>
                      <td>
                        <div className="cell-primary">{row.form_name}</div>
                        <div className="cell-sub mono">
                          <Link to={`/admin/submissions/${encodeURIComponent(row.submission_id)}`}>
                            {row.submission_id.slice(0, 8)}
                          </Link>
                        </div>
                      </td>
                      <td>
                        <span className={deliveryStatusBadgeClass(row.status)}>
                          {deliveryStatusLabel(row.status)}
                        </span>
                      </td>
                      <td className="mono">
                        {row.attempts}
                        {row.response_status !== null ? ` · HTTP ${row.response_status}` : ''}
                      </td>
                      <td>
                        {row.last_error ? (
                          <div className="cell-error">{row.last_error}</div>
                        ) : row.execution_log ? (
                          <details>
                            <summary className="cell-sub">查看步骤日志</summary>
                            <pre className="code-block" style={{ maxHeight: 160, overflow: 'auto' }}>
                              {JSON.stringify(row.execution_log, null, 2)}
                            </pre>
                          </details>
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
                            onClick={() => void handleRetryDelivery(row.id)}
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

          {deliveries ? (
            <Pagination
              pagination={deliveries.pagination}
              onPageChange={(p) => {
                const next = new URLSearchParams(searchParams);
                next.set('tab', 'deliveries');
                if (p > 1) next.set('page', String(p));
                else next.delete('page');
                setSearchParams(next);
              }}
            />
          ) : error ? (
            <PaginationFallback
              page={deliveryPage}
              onPageChange={(p) => {
                const next = new URLSearchParams(searchParams);
                next.set('tab', 'deliveries');
                if (p > 1) next.set('page', String(p));
                else next.delete('page');
                setSearchParams(next);
              }}
            />
          ) : null}
        </section>
      )}

      {activeTab === 'pre_runs' && (
        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">前置 Hook 执行日志（pre_hook_runs）</h2>
              <p className="card-desc">
                记录同步前置 Hook 的执行耗时、通过/拒绝/超时状态与草稿哈希（不记录完整提交 payload）。
              </p>
            </div>
          </div>

          {preRunsLoading ? (
            <div className="skeleton-stack">
              <div className="skeleton-bar" />
              <div className="skeleton-bar skeleton-bar-mid" />
            </div>
          ) : !preRuns || preRuns.runs.length === 0 ? (
            <div className="empty-state">
              <p className="empty-title">暂无前置 Hook 执行记录</p>
              <p className="empty-desc">
                配置 <code>before_submission_create</code> 阶段 Hook 并收到提交后，执行日志会显示在此。
              </p>
            </div>
          ) : (
            <div className="table-wrap">
              <table className="table">
                <thead>
                  <tr>
                    <th>Hook / 顺序</th>
                    <th>表单</th>
                    <th>草稿哈希</th>
                    <th>状态</th>
                    <th>耗时</th>
                    <th>错误 / 拒绝原因</th>
                    <th>执行时间</th>
                  </tr>
                </thead>
                <tbody>
                  {preRuns.runs.map((r) => (
                    <tr key={r.id}>
                      <td>
                        <div className="cell-primary">{r.hook_name}</div>
                        <div className="cell-sub mono">position #{r.position}</div>
                      </td>
                      <td>
                        <div className="cell-primary">{r.form_name}</div>
                        <div className="cell-sub mono">{r.form_slug}</div>
                      </td>
                      <td className="mono text-muted" title={r.submission_draft_hash}>
                        {r.submission_draft_hash.slice(0, 12)}
                      </td>
                      <td>
                        <span
                          className={
                            r.status === 'ok'
                              ? 'badge badge-success'
                              : r.status === 'rejected'
                                ? 'badge badge-warn'
                                : 'badge badge-danger'
                          }
                        >
                          {r.status}
                        </span>
                      </td>
                      <td className="mono">{r.duration_ms} ms</td>
                      <td>
                        {r.error ? (
                          <div className="cell-error">{r.error}</div>
                        ) : (
                          <span className="text-muted">—</span>
                        )}
                      </td>
                      <td className="mono text-muted">{formatTime(r.created_at)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}

          {preRuns && (
            <Pagination
              pagination={preRuns.pagination}
              onPageChange={(p) => {
                const next = new URLSearchParams(searchParams);
                next.set('tab', 'pre_runs');
                if (p > 1) next.set('page', String(p));
                else next.delete('page');
                setSearchParams(next);
              }}
            />
          )}
        </section>
      )}
    </div>
  );
}
