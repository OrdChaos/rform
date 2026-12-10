import { FormEvent, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Link, useNavigate, useParams } from 'react-router-dom';
import { Archive, FolderTree, Pencil, Plus, RefreshCw, Save, Search, Trash2, Webhook, X } from 'lucide-react';
import { useAuth } from '../context/AuthContext';
import { ApiError, apiFetch, invalidateCache } from '../lib/api';
import { formatTime, statusBadgeClass, statusLabel } from '../lib/format';
import {
  GROUP_TEMPLATE_EXAMPLE,
  firstApproveStatus,
  groupStatusOptions,
  parseGroupTemplate,
  statusByKey,
  templateToJson,
} from '../lib/groupTemplate';
import type {
  CreateGroupFormResponse,
  FormGroup,
  FormGroupResponse,
  GroupForm,
  GroupFormBatchResponse,
  GroupFormListResponse,
  GroupSubmission,
  GroupSubmissionListResponse,
  GroupTemplate,
  TemplateApplyJob,
  TemplateApplyJobListResponse,
  TemplateApplyJobResponse,
  TemplateApplyResponse,
  TemplateDiff,
  TemplateDryRunResponse,
  UpdateFormGroupResponse,
} from '../lib/types';

type GroupTab = 'template' | 'forms' | 'inbox';

interface DiffMeta {
  applied: boolean;
  formCount?: number;
  formsUpdated?: number;
  version?: number;
}

const SLUG_PATTERN = /^[a-z0-9][a-z0-9-]*$/;

function parseBatchLines(text: string): { id: string; name?: string }[] {
  const lines = text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  if (lines.length === 0) throw new Error('请输入至少一行表单定义');
  if (lines.length > 100) throw new Error('单次最多创建 100 个表单');

  return lines.map((line, index) => {
    const comma = line.indexOf(',');
    const id = (comma === -1 ? line : line.slice(0, comma)).trim();
    const name = comma === -1 ? '' : line.slice(comma + 1).trim();
    if (!id) throw new Error(`第 ${index + 1} 行缺少 form id`);
    return name ? { id, name } : { id };
  });
}

function groupStatusBadgeClass(status: string): string {
  switch (status) {
    case 'approved':
      return 'badge badge-success';
    case 'pinned':
      return 'badge badge-accent';
    case 'rejected':
      return 'badge badge-danger';
    default:
      return statusBadgeClass(status);
  }
}

function jobStatusLabel(status: TemplateApplyJob['status']): string {
  switch (status) {
    case 'pending':
      return '排队中';
    case 'running':
      return '执行中';
    case 'completed':
      return '已完成';
    case 'failed':
      return '失败';
  }
}

function jobStatusBadgeClass(status: TemplateApplyJob['status']): string {
  switch (status) {
    case 'completed':
      return 'badge badge-success';
    case 'failed':
      return 'badge badge-danger';
    case 'running':
      return 'badge badge-accent';
    default:
      return 'badge';
  }
}

function waitPollInterval(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise<void>((resolve) => {
    if (signal.aborted) {
      resolve();
      return;
    }
    let timer: number | null = null;
    const cleanup = () => {
      if (timer !== null) {
        window.clearTimeout(timer);
        timer = null;
      }
      signal.removeEventListener('abort', onAbort);
      document.removeEventListener('visibilitychange', onVisibility);
    };
    const finish = () => {
      cleanup();
      resolve();
    };
    const onAbort = () => finish();
    const onVisibility = () => {
      if (!document.hidden && timer === null) {
        finish();
      }
    };
    signal.addEventListener('abort', onAbort, { once: true });
    document.addEventListener('visibilitychange', onVisibility);
    timer = window.setTimeout(() => {
      timer = null;
      if (!document.hidden) {
        finish();
      }
    }, ms);
  });
}

function DiffList({ title, items }: { title: string; items: string[] }) {
  return (
    <div className="diff-block">
      <div className="diff-title">{title}</div>
      {items.length === 0 ? (
        <p className="diff-empty">无</p>
      ) : (
        <ul className="diff-list">
          {items.map((item) => (
            <li key={item} className="mono">
              {item}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function TemplateDiffPanel({ diff, meta }: { diff: TemplateDiff; meta: DiffMeta }) {
  return (
    <div className="diff-panel">
      <div className="diff-head">
        <strong>{meta.applied ? '模板已应用' : '变更预览'}</strong>
        <span className="text-muted">
          {meta.applied
            ? `版本 v${meta.version ?? '—'} · 更新 ${meta.formsUpdated ?? 0} 个表单`
            : `影响 ${meta.formCount ?? 0} 个表单`}
        </span>
      </div>
      <div className="diff-grid">
        <DiffList title="新增字段" items={diff.fields_added} />
        <DiffList title="移除字段" items={diff.fields_removed} />
        <DiffList title="字段变更" items={diff.fields_changed} />
        <div className="diff-block">
          <div className="diff-title">同步方式变更</div>
          {diff.sync_changed.length === 0 ? (
            <p className="diff-empty">无</p>
          ) : (
            <ul className="diff-list">
              {diff.sync_changed.map((change) => (
                <li key={change.field}>
                  <span className="mono">{change.field}</span>：{change.from} → {change.to}
                </li>
              ))}
            </ul>
          )}
        </div>
        <div className="diff-block">
          <div className="diff-title">设置变更</div>
          {diff.settings_changed ? (
            <span className="badge badge-warn">组级设置已变更，将同步到所有表单</span>
          ) : (
            <p className="diff-empty">无</p>
          )}
        </div>
      </div>
    </div>
  );
}

/**
 * Route-param wrapper: remounting on `id` resets template text, filters,
 * loaded forms and inbox rows so group A's data can never be shown/edited
 * under group B's URL.
 */
export function FormGroupPage() {
  const { id } = useParams<{ id: string }>();
  return <FormGroupDetail key={id ?? 'missing'} id={id} />;
}

function FormGroupDetail({ id }: { id: string | undefined }) {
  const navigate = useNavigate();
  const { notify } = useAuth();
  const [groupBusy, setGroupBusy] = useState(false);

  const [group, setGroup] = useState<FormGroup | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [loadError, setLoadError] = useState('');
  const [notFound, setNotFound] = useState(false);
  const groupReqRef = useRef(0);
  const templateInitializedRef = useRef(false);

  const [tab, setTab] = useState<GroupTab>('template');

  const [editing, setEditing] = useState(false);
  const [editName, setEditName] = useState('');
  const [editSlug, setEditSlug] = useState('');
  const [editError, setEditError] = useState('');
  const [savingMeta, setSavingMeta] = useState(false);
  const editingRef = useRef(false);
  useEffect(() => {
    editingRef.current = editing;
  }, [editing]);

  const [templateText, setTemplateText] = useState('');
  const [templateError, setTemplateError] = useState('');
  const [templateBusy, setTemplateBusy] = useState<'preview' | 'apply' | ''>('');
  const [retryingJobId, setRetryingJobId] = useState('');
  const [templateDiff, setTemplateDiff] = useState<TemplateDiff | null>(null);
  const [diffMeta, setDiffMeta] = useState<DiffMeta | null>(null);
  const [applyJob, setApplyJob] = useState<TemplateApplyJob | null>(null);
  const [jobs, setJobs] = useState<TemplateApplyJob[]>([]);
  const [jobsRefreshing, setJobsRefreshing] = useState(false);
  const [jobsError, setJobsError] = useState('');
  const jobsReqRef = useRef(0);
  const jobsAbortRef = useRef<AbortController | null>(null);
  const handledJobRef = useRef<string | null>(null);
  const pollAbortRef = useRef<AbortController | null>(null);
  const pollGenRef = useRef(0);
  const pollingJobIdRef = useRef<string | null>(null);
  const pollApplyJobRef = useRef<(jobId: string) => Promise<void>>(async () => {});

  const [formsItems, setFormsItems] = useState<GroupForm[]>([]);
  const [formsTotal, setFormsTotal] = useState(0);
  const [formsNextCursor, setFormsNextCursor] = useState<string | null>(null);
  const [formsLoadingMore, setFormsLoadingMore] = useState(false);
  const [formsLoading, setFormsLoading] = useState(false);
  const [formsRefreshing, setFormsRefreshing] = useState(false);
  const [formsError, setFormsError] = useState('');
  const [formsQuery, setFormsQuery] = useState('');
  const [formsInput, setFormsInput] = useState('');
  const [includeArchived, setIncludeArchived] = useState(false);
  const [patchingFormId, setPatchingFormId] = useState('');
  const formsReqRef = useRef(0);
  const formsMoreAbortRef = useRef<AbortController | null>(null);

  const [newFormKey, setNewFormKey] = useState('');
  const [newFormName, setNewFormName] = useState('');
  const [newFormSlug, setNewFormSlug] = useState('');
  const [createFormError, setCreateFormError] = useState('');
  const [creatingForm, setCreatingForm] = useState(false);

  const [batchText, setBatchText] = useState('');
  const [batchError, setBatchError] = useState('');
  const [batchBusy, setBatchBusy] = useState(false);
  const [batchResult, setBatchResult] = useState<GroupFormBatchResponse | null>(null);

  const [inboxItems, setInboxItems] = useState<GroupSubmission[]>([]);
  const [inboxTotal, setInboxTotal] = useState(0);
  const [inboxNextCursor, setInboxNextCursor] = useState<string | null>(null);
  const [inboxLoadingMore, setInboxLoadingMore] = useState(false);
  const [inboxLoading, setInboxLoading] = useState(false);
  const [inboxRefreshing, setInboxRefreshing] = useState(false);
  const [inboxError, setInboxError] = useState('');
  const [inboxStatus, setInboxStatus] = useState('');
  const [inboxQuery, setInboxQuery] = useState('');
  const [inboxInput, setInboxInput] = useState('');
  const [inboxBusy, setInboxBusy] = useState('');
  const inboxReqRef = useRef(0);
  const inboxMoreAbortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    return () => {
      pollGenRef.current += 1;
      pollAbortRef.current?.abort();
      formsMoreAbortRef.current?.abort();
      inboxMoreAbortRef.current?.abort();
      jobsAbortRef.current?.abort();
    };
  }, []);

  const loadGroup = useCallback(
    async (opts: { silent?: boolean; signal?: AbortSignal } = {}) => {
      if (!id) {
        setLoading(false);
        setLoadError('缺少表单组 ID');
        return;
      }
      const reqId = ++groupReqRef.current;
      if (opts.silent) setRefreshing(true);
      else setLoading(true);
      setLoadError('');
      setNotFound(false);
      try {
        const res = await apiFetch<FormGroupResponse>(
          `/api/admin/form-groups/${encodeURIComponent(id)}`,
          { signal: opts.signal }
        );
        if (opts.signal?.aborted || reqId !== groupReqRef.current) return;
        setGroup(res.group);
        if (!editingRef.current) {
          setEditName(res.group.name);
          setEditSlug(res.group.slug);
        }
        if (!templateInitializedRef.current) {
          setTemplateText(templateToJson(res.group.template));
          templateInitializedRef.current = true;
        }
      } catch (err) {
        if (opts.signal?.aborted || reqId !== groupReqRef.current) return;
        if (err instanceof ApiError && err.status === 404) {
          setNotFound(true);
          setGroup(null);
        }
        setLoadError(err instanceof Error ? err.message : '加载表单组失败');
      } finally {
        if (reqId === groupReqRef.current && !opts.signal?.aborted) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [id]
  );

  useEffect(() => {
    const controller = new AbortController();
    void loadGroup({ signal: controller.signal });
    return () => controller.abort();
  }, [loadGroup]);

  /* ---------------- Template editor ---------------- */

  const handleTemplateChange = (value: string) => {
    setTemplateText(value);
    setTemplateError('');
    setTemplateDiff(null);
    setDiffMeta(null);
  };

  const handleFormatTemplate = () => {
    try {
      const parsed = parseGroupTemplate(templateText);
      setTemplateText(templateToJson(parsed));
      setTemplateError('');
      setTemplateDiff(null);
      setDiffMeta(null);
    } catch (err) {
      setTemplateError(err instanceof Error ? err.message : '模板 JSON 无效');
    }
  };

  const handlePreviewTemplate = async () => {
    if (!id || templateBusy) return;
    let template: GroupTemplate;
    try {
      template = parseGroupTemplate(templateText);
    } catch (err) {
      setTemplateError(err instanceof Error ? err.message : '模板 JSON 无效');
      return;
    }

    setTemplateBusy('preview');
    setTemplateError('');
    try {
      const res = await apiFetch<TemplateDryRunResponse>(
        `/api/admin/form-groups/${encodeURIComponent(id)}/template`,
        { method: 'PUT', body: { template, dry_run: true } }
      );
      setTemplateDiff(res.diff);
      setDiffMeta({ applied: false, formCount: res.form_count });
      notify('变更预览已生成');
    } catch (err) {
      setTemplateError(err instanceof Error ? err.message : '预览模板变更失败');
    } finally {
      setTemplateBusy('');
    }
  };

  const loadJobs = useCallback(async () => {
    if (!id) return;
    const reqId = ++jobsReqRef.current;
    jobsAbortRef.current?.abort();
    const controller = new AbortController();
    jobsAbortRef.current = controller;
    setJobsRefreshing(true);
    try {
      const res = await apiFetch<TemplateApplyJobListResponse>(
        `/api/admin/form-groups/${encodeURIComponent(id)}/template/jobs`,
        { signal: controller.signal }
      );
      if (controller.signal.aborted || reqId !== jobsReqRef.current) return;
      setJobs(res.jobs);
      setJobsError('');
      const active = res.jobs.find((job) => job.status === 'pending' || job.status === 'running');
      if (active && pollingJobIdRef.current !== active.id) {
        setApplyJob(active);
        void pollApplyJobRef.current(active.id);
      }
    } catch (err) {
      if (controller.signal.aborted || reqId !== jobsReqRef.current) return;
      setJobsError(err instanceof Error ? err.message : '加载模板任务失败');
    } finally {
      if (!controller.signal.aborted && reqId === jobsReqRef.current) {
        setJobsRefreshing(false);
      }
    }
  }, [id]);

  const pollApplyJob = useCallback(
    async (jobId: string) => {
      if (!id) return;
      pollAbortRef.current?.abort();
      const controller = new AbortController();
      pollAbortRef.current = controller;
      const gen = ++pollGenRef.current;
      pollingJobIdRef.current = jobId;

      try {
        for (let attempt = 0; attempt < 240; attempt += 1) {
          await waitPollInterval(1500, controller.signal);
          if (controller.signal.aborted || gen !== pollGenRef.current) return;
          try {
            const res = await apiFetch<TemplateApplyJobResponse>(
              `/api/admin/form-groups/${encodeURIComponent(id)}/template/jobs/${encodeURIComponent(jobId)}`,
              { signal: controller.signal }
            );
            if (controller.signal.aborted || gen !== pollGenRef.current) return;
            setApplyJob(res.job);
            if (res.job.status === 'completed' || res.job.status === 'failed') return;
          } catch (err) {
            if (controller.signal.aborted || gen !== pollGenRef.current) return;
            if (
              err instanceof ApiError &&
              (err.status === 401 || err.status === 403 || err.status === 404)
            ) {
              setTemplateError(err.message || '轮询任务状态失败');
              return;
            }
            // Transient polling errors are retried; the job keeps running server-side.
          }
        }
        if (!controller.signal.aborted && gen === pollGenRef.current) {
          setTemplateError('任务仍在后台执行，轮询已超时，请稍后刷新查看「最近模板任务」');
          void loadJobs();
        }
      } finally {
        if (gen === pollGenRef.current) {
          pollingJobIdRef.current = null;
        }
      }
    },
    [id, loadJobs]
  );

  useEffect(() => {
    pollApplyJobRef.current = pollApplyJob;
  }, [pollApplyJob]);

  const retryJob = async (job: TemplateApplyJob) => {
    if (!id || templateBusy || retryingJobId) return;
    setRetryingJobId(job.id);
    try {
      setTemplateError('');
      const res = await apiFetch<TemplateApplyJobResponse>(
        `/api/admin/form-groups/${encodeURIComponent(id)}/template/jobs/${encodeURIComponent(job.id)}/retry`,
        { method: 'POST' }
      );
      handledJobRef.current = null;
      setApplyJob(res.job);
      notify('任务已重新排队', 'info');
      void loadJobs();
      void pollApplyJob(res.job.id);
    } catch (err) {
      setTemplateError(err instanceof Error ? err.message : '重试任务失败');
    } finally {
      setRetryingJobId('');
    }
  };

  const handleRetryApplyJob = () => {
    if (applyJob) void retryJob(applyJob);
  };

  const handleApplyTemplate = async () => {
    if (!id || templateBusy || retryingJobId) return;
    let template: GroupTemplate;
    try {
      template = parseGroupTemplate(templateText);
    } catch (err) {
      setTemplateError(err instanceof Error ? err.message : '模板 JSON 无效');
      return;
    }

    const formCount = group?.form_count ?? 0;
    if (
      !window.confirm(
        `确定应用新模板？follow 字段会更新现有的 ${formCount} 个表单，seedonce 字段保持不变，同时会创建一个新的模板版本。`
      )
    ) {
      return;
    }

    setTemplateBusy('apply');
    setTemplateError('');
    try {
      const res = await apiFetch<TemplateApplyResponse>(
        `/api/admin/form-groups/${encodeURIComponent(id)}/template`,
        { method: 'PUT', body: { template } }
      );
      invalidateCache('forms:');
      invalidateCache('form:');
      if (res.mode === 'async' && res.job) {
        handledJobRef.current = null;
        setDiffMeta(null);
        setApplyJob(res.job);
        notify('已提交后台应用任务，正在更新表单…', 'info');
        void pollApplyJob(res.job.id);
        void loadJobs();
        return;
      }
      const result = res.result;
      if (!result) {
        setTemplateError('服务端未返回应用结果');
        return;
      }
      setTemplateText(templateToJson(result.template));
      setTemplateDiff(result.diff);
      setDiffMeta({
        applied: true,
        formsUpdated: result.forms_updated,
        version: result.version,
      });
      setGroup((prev) =>
        prev ? { ...prev, template: result.template, template_version: result.version } : prev
      );
      notify(`模板已应用：v${result.version}，更新 ${result.forms_updated} 个表单`);
      void loadGroup({ silent: true });
      void loadJobs();
    } catch (err) {
      setTemplateError(err instanceof Error ? err.message : '应用模板失败');
    } finally {
      setTemplateBusy('');
    }
  };

  /* ---------------- Group metadata ---------------- */

  const startEdit = () => {
    if (!group) return;
    setEditName(group.name);
    setEditSlug(group.slug);
    setEditError('');
    setEditing(true);
  };

  const handleMetaSave = async (e: FormEvent) => {
    e.preventDefault();
    if (!id) return;
    const name = editName.trim();
    const slug = editSlug.trim();
    if (!name) {
      setEditError('表单组名称不能为空');
      return;
    }
    if (!SLUG_PATTERN.test(slug) || slug.length > 64) {
      setEditError('slug 只能包含小写字母、数字和连字符，且必须以字母或数字开头（最长 64 字符）');
      return;
    }

    setSavingMeta(true);
    setEditError('');
    try {
      const res = await apiFetch<UpdateFormGroupResponse>(
        `/api/admin/form-groups/${encodeURIComponent(id)}`,
        { method: 'PUT', body: { name, slug } }
      );
      setGroup(res.group);
      setEditName(res.group.name);
      setEditSlug(res.group.slug);
      setEditing(false);
      notify('表单组信息已更新');
    } catch (err) {
      setEditError(err instanceof Error ? err.message : '保存表单组信息失败');
    } finally {
      setSavingMeta(false);
    }
  };

  /* ---------------- Forms tab ---------------- */

  const formsQueryString = useMemo(() => {
    const params = new URLSearchParams();
    if (formsQuery) params.set('q', formsQuery);
    if (includeArchived) params.set('include_archived', 'true');
    return params.toString();
  }, [formsQuery, includeArchived]);
  const loadForms = useCallback(
    async (background = false, signal?: AbortSignal, cursor?: string) => {
      if (!id) return;
      const reqId = ++formsReqRef.current;
      const firstPage = !cursor;
      if (firstPage) {
        if (background) setFormsRefreshing(true);
        else {
          setFormsLoading(true);
          setFormsItems([]);
          setFormsTotal(0);
          setFormsNextCursor(null);
        }
      } else {
        setFormsLoadingMore(true);
      }
      setFormsError('');
      try {
        const params = new URLSearchParams(formsQueryString);
        if (cursor) params.set('cursor', cursor);
        const res = await apiFetch<GroupFormListResponse>(
          `/api/admin/form-groups/${encodeURIComponent(id)}/forms?${params.toString()}`,
          { signal }
        );
        if (signal?.aborted || reqId !== formsReqRef.current) return;
        if (res.pagination) setFormsTotal(res.pagination.total_count);
        setFormsNextCursor(res.next_cursor ?? null);
        setFormsItems((prev) =>
          firstPage ? res.forms : [...prev, ...res.forms]
        );
      } catch (err) {
        if (signal?.aborted || reqId !== formsReqRef.current) return;
        setFormsError(err instanceof Error ? err.message : '加载组内表单失败');
      } finally {
        if (reqId === formsReqRef.current && !signal?.aborted) {
          setFormsLoading(false);
          setFormsRefreshing(false);
          setFormsLoadingMore(false);
        }
      }
    },
    [id, formsQueryString]
  );

  useEffect(() => {
    if (tab !== 'forms') {
      formsMoreAbortRef.current?.abort();
      return;
    }
    const controller = new AbortController();
    void loadForms(false, controller.signal);
    return () => {
      controller.abort();
      formsMoreAbortRef.current?.abort();
    };
  }, [tab, loadForms]);

  useEffect(() => {
    if (tab !== 'template') {
      jobsAbortRef.current?.abort();
      return;
    }
    void loadJobs();
    return () => {
      jobsAbortRef.current?.abort();
    };
  }, [tab, loadJobs]);

  const handleLoadMoreForms = () => {
    if (!formsNextCursor || formsLoadingMore) return;
    formsMoreAbortRef.current?.abort();
    const controller = new AbortController();
    formsMoreAbortRef.current = controller;
    void loadForms(false, controller.signal, formsNextCursor);
  };

  useEffect(() => {
    if (!applyJob) return;
    const key = `${applyJob.id}:${applyJob.status}`;
    if (handledJobRef.current === key) return;
    if (applyJob.status === 'completed') {
      handledJobRef.current = key;
      invalidateCache('forms:');
      invalidateCache('form:');
      setDiffMeta({
        applied: true,
        formsUpdated: applyJob.forms_done,
        version: applyJob.target_version,
      });
      setGroup((prev) =>
        prev ? { ...prev, template_version: applyJob.target_version } : prev
      );
      notify(`模板应用完成：v${applyJob.target_version}，更新 ${applyJob.forms_done} 个表单`);
      void loadGroup({ silent: true });
      if (tab === 'forms') {
        void loadForms(true);
      }
      void loadJobs();
    } else if (applyJob.status === 'failed') {
      handledJobRef.current = key;
      setTemplateError(applyJob.error || '模板应用任务失败');
      void loadJobs();
    }
  }, [applyJob, tab, loadGroup, loadForms, loadJobs, notify]);

  const handleFormsSearch = (e: FormEvent) => {
    e.preventDefault();

    setFormsQuery(formsInput.trim());
  };

  const handleCreateForm = async (e: FormEvent) => {
    e.preventDefault();
    if (!id) return;
    const formKey = newFormKey.trim();
    if (!formKey) {
      setCreateFormError('form id 必填');
      return;
    }
    const body: { id: string; name?: string; slug?: string } = { id: formKey };
    if (newFormName.trim()) body.name = newFormName.trim();
    if (newFormSlug.trim()) body.slug = newFormSlug.trim();

    setCreatingForm(true);
    setCreateFormError('');
    try {
      const res = await apiFetch<CreateGroupFormResponse>(
        `/api/admin/form-groups/${encodeURIComponent(id)}/forms`,
        { method: 'POST', body }
      );
      invalidateCache('forms:');
      notify(
        res.created ? '表单已创建' : '该 form_key 已存在，已返回现有表单',
        res.created ? 'success' : 'info'
      );
      setNewFormKey('');
      setNewFormName('');
      setNewFormSlug('');

      setFormsInput('');
      if (formsQuery !== '') {
        // Clearing formsQuery triggers the forms useEffect with the unfiltered query.
        setFormsQuery('');
      } else {
        void loadForms(true);
      }
      void loadGroup({ silent: true });
    } catch (err) {
      setCreateFormError(err instanceof Error ? err.message : '创建表单失败');
    } finally {
      setCreatingForm(false);
    }
  };

  const patchForm = async (form: GroupForm, body: Record<string, unknown>) => {
    if (!id || patchingFormId) return;
    setPatchingFormId(form.id);
    try {
      const res = await apiFetch<{ ok: true; form: GroupForm }>(
        `/api/admin/form-groups/${encodeURIComponent(id)}/forms/${encodeURIComponent(form.id)}`,
        {
          method: 'PATCH',
          body,
        }
      );
      invalidateCache('forms:');
      invalidateCache(`form:${form.id}`);
      notify('表单状态已更新');
      const updated = res.form;
      setFormsItems((prev) => {
        if (!includeArchived && updated.archived_at) {
          return prev.filter((item) => item.id !== updated.id);
        }
        return prev.map((item) => (item.id === updated.id ? updated : item));
      });
      if (!includeArchived && updated.archived_at && !form.archived_at) {
        setFormsTotal((prev) => Math.max(0, prev - 1));
      }
      void loadGroup({ silent: true });
    } catch (err) {
      notify(err instanceof Error ? err.message : '更新表单失败', 'danger');
    } finally {
      setPatchingFormId('');
    }
  };

  const handleBatchCreate = async (e: FormEvent) => {
    e.preventDefault();
    if (!id) return;
    let forms: { id: string; name?: string }[];
    try {
      forms = parseBatchLines(batchText);
    } catch (err) {
      setBatchError(err instanceof Error ? err.message : '批量表单格式无效');
      setBatchResult(null);
      return;
    }

    setBatchBusy(true);
    setBatchError('');
    setBatchResult(null);
    try {
      const res = await apiFetch<GroupFormBatchResponse>(
        `/api/admin/form-groups/${encodeURIComponent(id)}/forms/batch`,
        { method: 'POST', body: { forms } }
      );
      invalidateCache('forms:');
      setBatchResult(res);
      if (res.errors.length === 0) {
        setBatchText('');
      } else {
        const failedKeys = new Set(res.errors.map((err) => err.form_key));
        const remaining = forms
          .filter((item) => failedKeys.has(item.id))
          .map((item) => (item.name ? `${item.id},${item.name}` : item.id))
          .join('\n');
        setBatchText(remaining);
      }
      notify(
        `批量创建完成：新增 ${res.created.length}，已存在 ${res.existing.length}，失败 ${res.errors.length}`,
        res.errors.length > 0 ? 'info' : 'success'
      );
      void loadForms(true);
      void loadGroup({ silent: true });
    } catch (err) {
      setBatchError(err instanceof Error ? err.message : '批量创建表单失败');
    } finally {
      setBatchBusy(false);
    }
  };

  /* ---------------- Inbox tab ---------------- */

  const inboxFilterString = useMemo(() => {
    const params = new URLSearchParams();
    if (inboxStatus) params.set('status', inboxStatus);
    if (inboxQuery) params.set('q', inboxQuery);
    return params.toString();
  }, [inboxStatus, inboxQuery]);

  const loadInbox = useCallback(
    async (background = false, signal?: AbortSignal, cursor?: string) => {
      if (!id) return;
      const reqId = ++inboxReqRef.current;
      const firstPage = !cursor;
      if (firstPage) {
        if (background) setInboxRefreshing(true);
        else {
          setInboxLoading(true);
          setInboxItems([]);
          setInboxTotal(0);
          setInboxNextCursor(null);
        }
      } else {
        setInboxLoadingMore(true);
      }
      setInboxError('');
      try {
        const params = new URLSearchParams(inboxFilterString);
        if (cursor) params.set('cursor', cursor);
        const res = await apiFetch<GroupSubmissionListResponse>(
          `/api/admin/form-groups/${encodeURIComponent(id)}/submissions?${params.toString()}`,
          { signal }
        );
        if (signal?.aborted || reqId !== inboxReqRef.current) return;
        if (res.pagination) setInboxTotal(res.pagination.total_count);
        setInboxNextCursor(res.next_cursor ?? null);
        setInboxItems((prev) =>
          firstPage ? res.submissions : [...prev, ...res.submissions]
        );
      } catch (err) {
        if (signal?.aborted || reqId !== inboxReqRef.current) return;
        setInboxError(err instanceof Error ? err.message : '加载组内收件箱失败');
      } finally {
        if (reqId === inboxReqRef.current && !signal?.aborted) {
          setInboxLoading(false);
          setInboxRefreshing(false);
          setInboxLoadingMore(false);
        }
      }
    },
    [id, inboxFilterString]
  );

  useEffect(() => {
    if (tab !== 'inbox') {
      inboxMoreAbortRef.current?.abort();
      return;
    }
    const controller = new AbortController();
    void loadInbox(false, controller.signal);
    return () => {
      controller.abort();
      inboxMoreAbortRef.current?.abort();
    };
  }, [tab, loadInbox]);

  const handleLoadMoreInbox = () => {
    if (!inboxNextCursor || inboxLoadingMore) return;
    inboxMoreAbortRef.current?.abort();
    const controller = new AbortController();
    inboxMoreAbortRef.current = controller;
    void loadInbox(false, controller.signal, inboxNextCursor);
  };

  const statusOptions = useMemo(() => groupStatusOptions(group?.template), [group]);
  const approveStatus = useMemo(() => firstApproveStatus(group?.template), [group]);
  const pinnedStatus = useMemo(() => statusByKey(group?.template, 'pinned'), [group]);
  const rejectedStatus = useMemo(() => statusByKey(group?.template, 'rejected'), [group]);

  const handleStatusChange = async (
    row: GroupSubmission,
    status: string,
    confirmText?: string
  ) => {
    if (!id || inboxBusy || row.status === status) return;
    if (confirmText && !window.confirm(confirmText)) return;

    setInboxBusy(`${row.id}:${status}`);
    try {
      await apiFetch(`/api/admin/submissions/${encodeURIComponent(row.id)}`, {
        method: 'PATCH',
        body: { status },
      });
      invalidateCache(`sub:${row.id}`);
      invalidateCache(`subs:${row.form_id}:`);
      invalidateCache('forms:');
      const label = statusOptions.find((option) => option.key === status)?.label ?? statusLabel(status);
      notify(`已标记为「${label}」`);
      setInboxItems((prev) => {
        if (inboxStatus && inboxStatus !== status) {
          return prev.filter((item) => item.id !== row.id);
        }
        return prev.map((item) =>
          item.id === row.id ? { ...item, status, status_label: label } : item
        );
      });
      if (inboxStatus && inboxStatus !== status) {
        setInboxTotal((prev) => Math.max(0, prev - 1));
      }
    } catch (err) {
      notify(err instanceof Error ? err.message : '更新提交状态失败', 'danger');
    } finally {
      setInboxBusy('');
    }
  };

  const handleInboxSearch = (e: FormEvent) => {
    e.preventDefault();

    setInboxQuery(inboxInput.trim());
  };

  const handleArchiveGroup = async () => {
    if (!id || !group || groupBusy) return;
    if (!window.confirm(`确定归档表单组「${group.name}」？组内表单将停止接收新提交并保留数据。`)) {
      return;
    }
    setGroupBusy(true);
    try {
      await apiFetch(`/api/admin/form-groups/${encodeURIComponent(id)}`, { method: 'DELETE' });
      notify('表单组已归档');
      navigate('/admin/form-groups', { replace: true });
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '归档表单组失败', 'danger');
    } finally {
      setGroupBusy(false);
    }
  };

  const handlePurgeGroup = async () => {
    if (!id || !group || groupBusy) return;
    const entered = window.prompt(
      `危险操作：彻底删除表单组「${group.name}」及其所有组内表单、提交记录、Webhook、事件与邮件队列，不可恢复。\n请输入表单组 slug「${group.slug}」以二次确认：`
    );
    if (entered !== group.slug) {
      if (entered !== null) notify('输入不匹配，已取消删除', 'info');
      return;
    }
    setGroupBusy(true);
    try {
      await apiFetch(`/api/admin/form-groups/${encodeURIComponent(id)}?purge=true&confirm=true`, {
        method: 'DELETE',
      });
      notify('表单组已彻底删除');
      navigate('/admin/form-groups', { replace: true });
    } catch (err) {
      notify(err instanceof ApiError ? err.message : '删除表单组失败', 'danger');
    } finally {
      setGroupBusy(false);
    }
  };

  /* ---------------- Render ---------------- */

  if (!id) {
    return (
      <div className="form-stack">
        <div className="alert alert-danger">缺少表单组 ID</div>
        <div className="page-actions">
          <Link to="/admin/form-groups" className="btn">
            返回表单组列表
          </Link>
        </div>
      </div>
    );
  }

  if (loading && !group) {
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

  if (!group) {
    return (
      <div className="form-stack">
        <div className="alert alert-danger">
          {notFound
            ? '表单组不存在或已被删除'
            : loadError || '加载表单组失败，请稍后重试'}
        </div>
        <div className="page-actions">
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => void loadGroup()}
          >
            重试
          </button>
          <Link to="/admin/form-groups" className="btn">
            返回表单组列表
          </Link>
        </div>
      </div>
    );
  }

  const forms = formsItems;
  const inboxRows = inboxItems;
  const inboxBusyAny = inboxBusy !== '';

  return (
    <div>
      <div className="page-header">
        <div className="page-header-left">
          <div className="breadcrumb">
            <Link to="/admin/form-groups">表单组</Link>
            <span>/</span>
            <span>{group.name}</span>
          </div>
          <h1 className="page-title">
            <span>{group.name}</span>
            <code>{group.slug}</code>
          </h1>
          <p className="page-subtitle">
            {group.form_count} 个表单 · 模板 v{group.template_version} · 更新于{' '}
            {formatTime(group.updated_at)}
          </p>
        </div>
        <div className="page-actions">
          <Link to={`/admin/webhooks?group_id=${encodeURIComponent(group.id)}`} className="btn">
            <Webhook size={14} />
            <span>组 Webhook</span>
          </Link>
          <button
            type="button"
            className="btn"
            disabled={refreshing}
            onClick={() => void loadGroup({ silent: true })}
          >
            <RefreshCw size={14} />
            <span>{refreshing ? '刷新中' : '刷新'}</span>
          </button>
          <button type="button" className="btn" onClick={startEdit}>
            <Pencil size={14} />
            <span>编辑</span>
          </button>
          <button
            type="button"
            className="btn"
            disabled={groupBusy}
            onClick={() => void handleArchiveGroup()}
          >
            <Archive size={14} />
            <span>归档</span>
          </button>
          <button
            type="button"
            className="btn btn-danger"
            disabled={groupBusy}
            onClick={() => void handlePurgeGroup()}
          >
            <Trash2 size={14} />
            <span>彻底删除</span>
          </button>
        </div>
      </div>

      {loadError && <div className="alert alert-danger">{loadError}</div>}

      {editing && (
        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">编辑表单组</h2>
              <p className="card-desc">修改显示名称与公开 slug（不会改变已有表单的 slug）</p>
            </div>
            <button
              type="button"
              className="btn btn-ghost btn-icon"
              aria-label="取消编辑"
              disabled={savingMeta}
              onClick={() => setEditing(false)}
            >
              <X size={16} />
            </button>
          </div>
          <form className="card-body form-stack" onSubmit={(e) => void handleMetaSave(e)}>
            <div className="form-grid">
              <div className="field">
                <label htmlFor="group-edit-name">名称</label>
                <input
                  id="group-edit-name"
                  className="input"
                  required
                  maxLength={200}
                  value={editName}
                  onChange={(e) => setEditName(e.target.value)}
                />
              </div>
              <div className="field">
                <label htmlFor="group-edit-slug">Slug</label>
                <input
                  id="group-edit-slug"
                  className="input mono"
                  required
                  maxLength={64}
                  value={editSlug}
                  onChange={(e) => setEditSlug(e.target.value)}
                />
              </div>
            </div>
            {editError && <div className="alert alert-danger">{editError}</div>}
            <div className="page-actions">
              <button type="submit" className="btn btn-primary" disabled={savingMeta}>
                <Save size={14} />
                <span>{savingMeta ? '保存中...' : '保存'}</span>
              </button>
              <button
                type="button"
                className="btn"
                disabled={savingMeta}
                onClick={() => setEditing(false)}
              >
                取消
              </button>
            </div>
          </form>
        </section>
      )}

      <div className="tabs group-tabs" role="tablist" aria-label="表单组视图">
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'template'}
          className={`tab-btn${tab === 'template' ? ' active' : ''}`}
          onClick={() => setTab('template')}
        >
          模板
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'forms'}
          className={`tab-btn${tab === 'forms' ? ' active' : ''}`}
          onClick={() => setTab('forms')}
        >
          表单
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'inbox'}
          className={`tab-btn${tab === 'inbox' ? ' active' : ''}`}
          onClick={() => setTab('inbox')}
        >
          收件箱
        </button>
      </div>

      {tab === 'template' && (
        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">组模板</h2>
              <p className="card-desc">
                模板决定组内表单的字段与设置；应用前可先预览差异，本地会先校验 JSON 结构。
              </p>
            </div>
            <span className="badge">v{group.template_version}</span>
          </div>
          <div className="card-body form-stack">
            <div className="alert alert-warn">
              <span>
                <strong>follow</strong> 字段的修改会更新现有表单；<strong>seedonce</strong>{' '}
                字段只在创建表单时复制一次，后续不会被模板覆盖。组级设置（状态、公开结果等）始终同步到所有表单。
              </span>
            </div>

            <div className="editor-toolbar">
              <div className="page-actions">
                <button type="button" className="btn btn-sm" onClick={handleFormatTemplate}>
                  格式化
                </button>
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={templateBusy !== ''}
                  onClick={() => void handlePreviewTemplate()}
                >
                  {templateBusy === 'preview' ? '预览中...' : '预览变更'}
                </button>
                <button
                  type="button"
                  className="btn btn-sm btn-primary"
                  disabled={templateBusy !== ''}
                  onClick={() => void handleApplyTemplate()}
                >
                  {templateBusy === 'apply' ? '应用中...' : '应用模板'}
                </button>
                {templateText.trim() === '' && (
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => handleTemplateChange(templateToJson(GROUP_TEMPLATE_EXAMPLE))}
                  >
                    载入示例模板
                  </button>
                )}
              </div>
              <span className="text-muted">JSON · 每个字段必须显式设置 sync</span>
            </div>

            <div className="field">
              <label htmlFor="group-template">模板 JSON</label>
              <textarea
                id="group-template"
                className="textarea textarea-mono template-editor"
                spellCheck={false}
                value={templateText}
                onChange={(e) => handleTemplateChange(e.target.value)}
              />
            </div>

            {templateError && <div className="alert alert-danger">{templateError}</div>}

            {applyJob && (
              <div
                className={
                  applyJob.status === 'completed'
                    ? 'alert alert-success'
                    : applyJob.status === 'failed'
                      ? 'alert alert-danger'
                      : 'alert alert-warn'
                }
              >
                <span>
                  后台应用任务（v{applyJob.from_version} → v{applyJob.target_version}）：{' '}
                  {applyJob.status === 'completed'
                    ? `完成，共更新 ${applyJob.forms_done} 个表单`
                    : applyJob.status === 'failed'
                      ? `失败：${applyJob.error ?? '未知错误'}`
                      : `${applyJob.forms_done} / ${applyJob.forms_total} 个表单`}
                  {applyJob.attempts > 0 && applyJob.status !== 'completed'
                    ? `（已尝试 ${applyJob.attempts} 次）`
                    : ''}
                </span>
                {applyJob.status === 'failed' && (
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={templateBusy !== '' || retryingJobId !== ''}
                    onClick={() => void handleRetryApplyJob()}
                  >
                    {retryingJobId === applyJob.id ? '重试中...' : '重试任务'}
                  </button>
                )}
              </div>
            )}

            {templateDiff && diffMeta && (
              <TemplateDiffPanel diff={templateDiff} meta={diffMeta} />
            )}
          </div>
        </section>
      )}

      {tab === 'template' && (jobs.length > 0 || jobsError) && (
        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">最近模板任务</h2>
              <p className="card-desc">失败任务可手动重试；完成/失败记录保留 30 天</p>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              disabled={jobsRefreshing}
              onClick={() => void loadJobs()}
            >
              <RefreshCw size={13} />
              <span>{jobsRefreshing ? '刷新中' : '刷新'}</span>
            </button>
          </div>
          <div className="card-body">
            {jobsError && <div className="alert alert-danger">{jobsError}</div>}
            {jobs.length > 0 && (
              <div className="table-wrap">
                <table className="table">
                  <thead>
                    <tr>
                      <th>版本</th>
                      <th>状态</th>
                      <th>进度</th>
                      <th>错误</th>
                      <th>创建时间</th>
                      <th className="col-actions">操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {jobs.map((job) => (
                      <tr key={job.id}>
                        <td className="mono">
                          v{job.from_version} → v{job.target_version}
                        </td>
                        <td>
                          <span className={jobStatusBadgeClass(job.status)}>
                            {jobStatusLabel(job.status)}
                          </span>
                        </td>
                        <td>
                          {job.forms_done} / {job.forms_total}
                        </td>
                        <td className="text-muted cell-error" title={job.error ?? undefined}>
                          {job.error ?? '—'}
                        </td>
                        <td className="mono text-muted">{formatTime(job.created_at)}</td>
                        <td className="col-actions">
                          {job.status === 'failed' && (
                            <button
                              type="button"
                              className="btn btn-sm"
                              disabled={templateBusy !== '' || retryingJobId !== ''}
                              onClick={() => void retryJob(job)}
                            >
                              {retryingJobId === job.id ? '重试中...' : '重试'}
                            </button>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        </section>
      )}

      {tab === 'forms' && (
        <>
          <section className="card">
            <div className="card-header">
              <div>
                <h2 className="card-title">组内表单</h2>
                <p className="card-desc">按 form_key 管理模板派生的表单，归档表单默认隐藏</p>
              </div>
              <button
                type="button"
                className="btn btn-sm"
                disabled={formsRefreshing}
                onClick={() => void loadForms(true)}
              >
                <RefreshCw size={13} />
                <span>{formsRefreshing ? '刷新中' : '刷新'}</span>
              </button>
            </div>

            <div className="toolbar">
              <div className="toolbar-row">
                <form className="filter-controls" onSubmit={handleFormsSearch}>
                  <div className="input-action-row">
                    <input
                      className="input input-sm input-search"
                      aria-label="搜索组内表单"
                      autoComplete="off"
                      maxLength={200}
                      placeholder="按 form_key、名称或 slug 搜索..."
                      value={formsInput}
                      onChange={(e) => setFormsInput(e.target.value)}
                    />
                    <button type="submit" className="btn btn-sm">
                      <Search size={13} />
                      <span>搜索</span>
                    </button>
                    {(formsQuery || includeArchived || formsInput.trim() !== '') && (
                      <button
                        type="button"
                        className="btn btn-sm btn-ghost"
                        onClick={() => {
                          setFormsInput('');
                          setFormsQuery('');
                          setIncludeArchived(false);
                        }}
                      >
                        清空
                      </button>
                    )}
                  </div>
                  <label className="checkbox-row">
                    <input
                      type="checkbox"
                      checked={includeArchived}
                      onChange={(e) => {
                        setIncludeArchived(e.target.checked);
                      }}
                    />
                    <span>包含已归档</span>
                  </label>
                </form>
                <span className="text-muted">共 {formsTotal} 个</span>
              </div>
            </div>

            {formsError && <div className="alert alert-danger">{formsError}</div>}

            {formsLoading ? (
              <div className="skeleton-stack">
                <div className="skeleton-bar" />
                <div className="skeleton-bar skeleton-bar-mid" />
                <div className="skeleton-bar skeleton-bar-short" />
              </div>
            ) : forms.length === 0 ? (
              <div className="empty-state">
                <FolderTree size={28} />
                <p className="empty-title">暂无组内表单</p>
                <p className="empty-desc">
                  {formsQuery || includeArchived
                    ? '当前筛选条件下没有匹配的表单。'
                    : '使用下方表单创建单个表单，或批量粘贴 form_key 生成。'}
                </p>
                {(formsQuery || includeArchived) && (
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => {
                      setFormsInput('');
                      setFormsQuery('');
                      setIncludeArchived(false);
                    }}
                  >
                    清空筛选
                  </button>
                )}
              </div>
            ) : (
              <div className="table-wrap">
                <table className="table">
                  <thead>
                    <tr>
                      <th>form_key</th>
                      <th>名称</th>
                      <th>slug</th>
                      <th>模板版本</th>
                      <th>提交数</th>
                      <th>待审</th>
                      <th>状态</th>
                      <th>创建时间</th>
                      <th className="col-actions">操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {forms.map((form) => (
                      <tr key={form.id}>
                        <td className="mono">{form.form_key ?? '—'}</td>
                        <td>
                          <div className="cell-primary">{form.name}</div>
                          {form.description && <div className="cell-sub">{form.description}</div>}
                        </td>
                        <td className="mono text-muted">{form.slug}</td>
                        <td className="mono">
                          {form.template_version === null ? '—' : `v${form.template_version}`}
                        </td>
                        <td>{form.submission_count}</td>
                        <td>
                          {form.pending_count > 0 ? (
                            <span className="badge badge-warn">{form.pending_count}</span>
                          ) : (
                            <span className="text-muted">0</span>
                          )}
                        </td>
                        <td>
                          {form.archived_at ? (
                            <span className="badge badge-warn">已归档</span>
                          ) : form.is_active ? (
                            <span className="badge badge-success">启用中</span>
                          ) : (
                            <span className="badge">已停用</span>
                          )}
                        </td>
                        <td className="mono text-muted">{formatTime(form.created_at)}</td>
                        <td className="col-actions">
                          <div className="row-actions">
                            <Link
                              to={`/admin/forms/${encodeURIComponent(form.id)}/submissions`}
                              className="btn btn-sm"
                            >
                              提交记录
                            </Link>
                            <Link
                              to={`/admin/forms/${encodeURIComponent(form.id)}`}
                              className="btn btn-sm"
                            >
                              配置
                            </Link>
                            {!form.archived_at && (
                              <button
                                type="button"
                                className="btn btn-sm"
                                disabled={patchingFormId === form.id}
                                onClick={() =>
                                  void patchForm(form, { is_active: !form.is_active })
                                }
                              >
                                {form.is_active ? '停用' : '启用'}
                              </button>
                            )}
                            <button
                              type="button"
                              className="btn btn-sm"
                              disabled={patchingFormId === form.id}
                              onClick={() => {
                                if (
                                  form.archived_at ||
                                  window.confirm(
                                    '归档后该表单默认不出现在列表中，且不接收新提交。确定归档？'
                                  )
                                ) {
                                  void patchForm(form, { archived: !form.archived_at });
                                }
                              }}
                            >
                              {form.archived_at ? '取消归档' : '归档'}
                            </button>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}

            {formsNextCursor ? (
              <div className="load-more-footer">
                <button
                  type="button"
                  className="btn"
                  disabled={formsLoadingMore}
                  onClick={handleLoadMoreForms}
                >
                  {formsLoadingMore ? '加载中...' : '加载更多'}
                </button>
              </div>
            ) : forms.length > 0 ? (
              <div className="load-more-footer">
                <p className="text-muted">已加载全部 {forms.length} 个表单</p>
              </div>
            ) : null}
          </section>

          <section className="card">
            <div className="card-header">
              <div>
                <h2 className="card-title">新建表单</h2>
                <p className="card-desc">
                  form_key 由调用方指定（同一组内唯一），name 与 slug 可选；slug 留空会自动生成。
                </p>
              </div>
            </div>
            <form className="card-body form-stack" onSubmit={(e) => void handleCreateForm(e)}>
              <div className="form-grid">
                <div className="field">
                  <label htmlFor="new-form-key">form_key / id</label>
                  <input
                    id="new-form-key"
                    className="input mono"
                    required
                    maxLength={128}
                    value={newFormKey}
                    placeholder="post-1"
                    onChange={(e) => setNewFormKey(e.target.value)}
                  />
                </div>
                <div className="field">
                  <label htmlFor="new-form-name">名称（可选）</label>
                  <input
                    id="new-form-name"
                    className="input"
                    maxLength={200}
                    value={newFormName}
                    placeholder="文章一的评论"
                    onChange={(e) => setNewFormName(e.target.value)}
                  />
                </div>
                <div className="field">
                  <label htmlFor="new-form-slug">slug（可选）</label>
                  <input
                    id="new-form-slug"
                    className="input mono"
                    maxLength={64}
                    value={newFormSlug}
                    placeholder="comments-post-1"
                    onChange={(e) => setNewFormSlug(e.target.value)}
                  />
                </div>
              </div>
              {createFormError && <div className="alert alert-danger">{createFormError}</div>}
              <div className="page-actions">
                <button type="submit" className="btn btn-primary" disabled={creatingForm}>
                  <Plus size={14} />
                  <span>{creatingForm ? '创建中...' : '创建表单'}</span>
                </button>
              </div>
            </form>
          </section>

          <section className="card">
            <div className="card-header">
              <div>
                <h2 className="card-title">批量创建表单</h2>
                <p className="card-desc">
                  每行一个表单，格式为 <span className="mono">id,name</span>（name 可省略），单次最多 100 个。
                </p>
              </div>
            </div>
            <form className="card-body form-stack" onSubmit={(e) => void handleBatchCreate(e)}>
              <div className="field">
                <label htmlFor="batch-forms">表单列表</label>
                <textarea
                  id="batch-forms"
                  className="textarea textarea-mono"
                  rows={6}
                  spellCheck={false}
                  value={batchText}
                  placeholder={'post-1,文章一的评论\npost-2,文章二的评论\npost-3'}
                  onChange={(e) => {
                    setBatchText(e.target.value);
                    setBatchError('');
                    setBatchResult(null);
                  }}
                />
              </div>
              {batchError && <div className="alert alert-danger">{batchError}</div>}
              <div className="page-actions">
                <button type="submit" className="btn btn-primary" disabled={batchBusy}>
                  <Plus size={14} />
                  <span>{batchBusy ? '创建中...' : '批量创建'}</span>
                </button>
              </div>

              {batchResult && (
                <div className="form-stack">
                  <div className="alert alert-success">
                    批量创建完成：新增 {batchResult.created.length}，已存在{' '}
                    {batchResult.existing.length}，失败 {batchResult.errors.length}
                  </div>
                  {batchResult.created.length > 0 && (
                    <div className="cell-sub">
                      新增：{batchResult.created.map((item) => item.form_key ?? item.id).join('、')}
                    </div>
                  )}
                  {batchResult.existing.length > 0 && (
                    <div className="cell-sub">
                      已存在：
                      {batchResult.existing.map((item) => item.form_key ?? item.id).join('、')}
                    </div>
                  )}
                  {batchResult.errors.length > 0 && (
                    <div className="alert alert-danger">
                      <div className="form-stack">
                        {batchResult.errors.map((item, index) => (
                          <div key={`${item.form_key}-${index}`}>
                            <span className="mono">{item.form_key || '(空)'}</span>：{item.error}
                          </div>
                        ))}
                      </div>
                    </div>
                  )}
                </div>
              )}
            </form>
          </section>
        </>
      )}

      {tab === 'inbox' && (
        <section className="card">
          <div className="card-header">
            <div>
              <h2 className="card-title">组内收件箱</h2>
              <p className="card-desc">跨组内所有表单查看提交并直接更新业务状态</p>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              disabled={inboxRefreshing}
              onClick={() => void loadInbox(true)}
            >
              <RefreshCw size={13} />
              <span>{inboxRefreshing ? '刷新中' : '刷新'}</span>
            </button>
          </div>

          <div className="toolbar">
            <div className="toolbar-row">
              <form className="filter-controls" onSubmit={handleInboxSearch}>
                <select
                  className="select select-sm select-compact"
                  aria-label="状态筛选"
                  value={inboxStatus}
                  onChange={(e) => {
                    setInboxStatus(e.target.value);
                  }}
                >
                  <option value="">全部状态</option>
                  {statusOptions.map((option) => (
                    <option key={option.key} value={option.key}>
                      {option.label}
                    </option>
                  ))}
                </select>

                <div className="input-action-row">
                  <input
                    className="input input-sm input-search"
                    aria-label="搜索组内提交"
                    autoComplete="off"
                    maxLength={200}
                    placeholder="搜索内容、ID、IP 或备注..."
                    value={inboxInput}
                    onChange={(e) => setInboxInput(e.target.value)}
                  />
                  <button type="submit" className="btn btn-sm">
                    <Search size={13} />
                    <span>筛选</span>
                  </button>
                  {(inboxStatus || inboxQuery || inboxInput.trim() !== '') && (
                    <button
                      type="button"
                      className="btn btn-sm btn-ghost"
                      onClick={() => {
                        setInboxStatus('');
                        setInboxInput('');
                        setInboxQuery('');
                      }}
                    >
                      清空
                    </button>
                  )}
                </div>
              </form>
              <span className="text-muted">共 {inboxTotal} 条</span>
            </div>
          </div>

          {inboxError && <div className="alert alert-danger">{inboxError}</div>}

          {inboxLoading ? (
            <div className="skeleton-stack">
              <div className="skeleton-bar" />
              <div className="skeleton-bar skeleton-bar-mid" />
              <div className="skeleton-bar skeleton-bar-short" />
            </div>
          ) : inboxRows.length === 0 ? (
            <div className="empty-state">
              <p className="empty-title">暂无匹配的提交记录</p>
              <p className="empty-desc">尝试切换筛选条件，或等待组内表单产生新提交。</p>
              {(inboxStatus || inboxQuery) && (
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => {
                    setInboxStatus('');
                    setInboxInput('');
                    setInboxQuery('');
                  }}
                >
                  清空筛选
                </button>
              )}
            </div>
          ) : (
            <div className="table-wrap">
              <table className="table">
                <thead>
                  <tr>
                    <th>表单</th>
                    <th>状态</th>
                    <th>摘要</th>
                    <th>来源 IP</th>
                    <th>提交时间</th>
                    <th className="col-actions">操作</th>
                  </tr>
                </thead>
                <tbody>
                  {inboxRows.map((row) => (
                    <tr key={row.id}>
                      <td>
                        <div className="cell-primary">{row.form_name ?? '—'}</div>
                        <div className="cell-sub mono">
                          {row.form_key ?? row.form_slug ?? row.form_id.slice(0, 8)}
                        </div>
                      </td>
                      <td>
                        <span className={groupStatusBadgeClass(row.status)}>
                          {row.status_label || statusLabel(row.status)}
                        </span>
                      </td>
                      <td>
                        <Link
                          to={`/admin/submissions/${encodeURIComponent(row.id)}`}
                          className="cell-primary"
                        >
                          {row.summary}
                        </Link>
                        <div className="cell-sub mono">{row.id.slice(0, 8)}</div>
                      </td>
                      <td className="mono text-muted">{row.ip ?? '—'}</td>
                      <td className="mono text-muted">{formatTime(row.created_at)}</td>
                      <td className="col-actions">
                        <div className="row-actions">
                          {approveStatus && (
                            <button
                              type="button"
                              className="btn btn-sm"
                              disabled={inboxBusyAny || row.status === approveStatus}
                              onClick={() => void handleStatusChange(row, approveStatus)}
                            >
                              通过
                            </button>
                          )}
                          {pinnedStatus && (
                            <button
                              type="button"
                              className="btn btn-sm"
                              disabled={inboxBusyAny || row.status === pinnedStatus.key}
                              onClick={() => void handleStatusChange(row, pinnedStatus.key)}
                            >
                              置顶
                            </button>
                          )}
                          {rejectedStatus && (
                            <button
                              type="button"
                              className="btn btn-sm btn-danger"
                              disabled={inboxBusyAny || row.status === rejectedStatus.key}
                              onClick={() =>
                                void handleStatusChange(
                                  row,
                                  rejectedStatus.key,
                                  `确定拒绝这条提交记录？状态将变为「${rejectedStatus.label}」。`
                                )
                              }
                            >
                              拒绝
                            </button>
                          )}
                          <Link
                            to={`/admin/submissions/${encodeURIComponent(row.id)}`}
                            className="btn btn-sm"
                          >
                            查看
                          </Link>
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}

          {inboxNextCursor ? (
            <div className="load-more-footer">
              <button
                type="button"
                className="btn"
                disabled={inboxLoadingMore}
                onClick={handleLoadMoreInbox}
              >
                {inboxLoadingMore ? '加载中...' : '加载更多'}
              </button>
            </div>
          ) : inboxRows.length > 0 ? (
            <div className="load-more-footer">
              <p className="text-muted">已加载全部 {inboxRows.length} 条</p>
            </div>
          ) : null}
        </section>
      )}
    </div>
  );
}
