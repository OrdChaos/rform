import type { GroupTemplate, StatusDefinition } from './types';

/** Comment-template example used by the create dialog and the empty editor. */
export const GROUP_TEMPLATE_EXAMPLE: GroupTemplate = {
  fields: [
    {
      name: 'nick',
      label: '昵称',
      type: 'text',
      required: true,
      max_length: 100,
      public: true,
      sync: 'follow',
    },
    {
      name: 'email',
      label: '邮箱',
      type: 'email',
      required: false,
      max_length: 320,
      public: false,
      sync: 'follow',
    },
    {
      name: 'content',
      label: '内容',
      type: 'textarea',
      required: true,
      max_length: 10000,
      public: true,
      sync: 'follow',
    },
    {
      name: 'parent_id',
      label: '父评论',
      type: 'text',
      required: false,
      max_length: 64,
      public: true,
      sync: 'follow',
    },
    {
      name: 'avatar_hash',
      label: '头像',
      type: 'text',
      required: false,
      max_length: 200,
      public: true,
      sync: 'follow',
      derived: {
        from: 'email',
        digest: 'md5',
        encoding: 'hex',
        normalize: 'email',
      },
    },
  ],
  settings: {
    statuses: [
      { key: 'approved', label: '已通过', public: true },
      { key: 'pinned', label: '置顶', public: true },
      { key: 'rejected', label: '未通过', public: false },
    ],
    public_results: true,
    hook_on_approve_status: 'approved',
    hook_on_reject_status: 'rejected',
  },
};

function asRecord(value: unknown): Record<string, unknown> | null {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

export function templateToJson(template: unknown): string {
  try {
    return JSON.stringify(template ?? {}, null, 2);
  } catch {
    return '{}';
  }
}

function fail(message: string): never {
  throw new Error(message);
}

/**
 * Parse and locally validate a template before sending it to the server. The
 * server remains the source of truth for field/settings semantics; this just
 * catches JSON syntax errors, missing `sync` modes and malformed statuses.
 */
export function parseGroupTemplate(text: string): GroupTemplate {
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch (err) {
    fail(`JSON 解析失败：${err instanceof Error ? err.message : '格式不正确'}`);
  }

  const record = asRecord(parsed);
  if (!record) fail('模板必须是 JSON 对象');

  const fields = record.fields;
  if (!Array.isArray(fields)) fail('模板缺少 fields 数组');
  if (fields.length === 0) fail('模板至少需要一个字段');
  if (fields.length > 100) fail('模板字段不能超过 100 个');

  const fieldNames = new Set<string>();
  fields.forEach((raw, index) => {
    const field = asRecord(raw);
    if (!field) fail(`fields[${index}] 必须是 JSON 对象`);

    const name = field.name;
    if (typeof name !== 'string' || name.trim() === '') {
      fail(`fields[${index}].name 必填`);
    }
    if (fieldNames.has(name.trim())) fail(`字段 ${name} 重复`);
    fieldNames.add(name.trim());

    const sync = typeof field.sync === 'string' ? field.sync.trim() : field.sync;
    if (sync !== 'follow' && sync !== 'seedonce') {
      fail(`字段 ${name} 必须显式设置 "sync": "follow" 或 "seedonce"`);
    }
    if (field.label !== undefined && typeof field.label !== 'string') {
      fail(`字段 ${name} 的 label 必须是字符串`);
    }
    if (field.public !== undefined && typeof field.public !== 'boolean') {
      fail(`字段 ${name} 的 public 必须是布尔值`);
    }
    if (field.required !== undefined && typeof field.required !== 'boolean') {
      fail(`字段 ${name} 的 required 必须是布尔值`);
    }
    if (field.max_length !== undefined && typeof field.max_length !== 'number') {
      fail(`字段 ${name} 的 max_length 必须是数字`);
    }
  });

  if (record.settings !== undefined) {
    const settings = asRecord(record.settings);
    if (!settings) fail('settings 必须是 JSON 对象');
    if (settings.statuses !== undefined) {
      if (!Array.isArray(settings.statuses)) fail('settings.statuses 必须是数组');
      const statusKeys = new Set<string>();
      settings.statuses.forEach((raw, index) => {
        const status = asRecord(raw);
        if (!status) fail(`settings.statuses[${index}] 必须是 JSON 对象`);
        const key = status.key;
        if (typeof key !== 'string' || key.trim() === '') {
          fail(`settings.statuses[${index}].key 必填`);
        }
        if (statusKeys.has(key)) fail(`状态 ${key} 重复`);
        statusKeys.add(key);
        if (status.label !== undefined && typeof status.label !== 'string') {
          fail(`状态 ${key} 的 label 必须是字符串`);
        }
        if (status.public !== undefined && typeof status.public !== 'boolean') {
          fail(`状态 ${key} 的 public 必须是布尔值`);
        }
      });
    }
  }

  return record as GroupTemplate;
}

/** Defensive extraction of `template.settings.statuses` from dynamic JSON. */
export function templateStatuses(template: unknown): StatusDefinition[] {
  const record = asRecord(template);
  if (!record) return [];
  const settings = asRecord(record.settings);
  if (!settings || !Array.isArray(settings.statuses)) return [];

  const statuses: StatusDefinition[] = [];
  const seen = new Set<string>();
  for (const raw of settings.statuses) {
    const status = asRecord(raw);
    if (!status) continue;
    const key = status.key;
    if (typeof key !== 'string' || key === '' || seen.has(key)) continue;
    seen.add(key);
    statuses.push({
      key,
      label: typeof status.label === 'string' && status.label !== '' ? status.label : key,
      public: status.public === true,
      builtin: status.builtin === true || key === 'new' || key === 'archived',
    });
  }
  return statuses;
}

/** Built-in statuses plus group-template statuses, de-duplicated by key. */
export function groupStatusOptions(template: unknown): StatusDefinition[] {
  const options: StatusDefinition[] = [];
  const seen = new Set<string>();
  const push = (status: StatusDefinition) => {
    if (seen.has(status.key)) return;
    seen.add(status.key);
    options.push(status);
  };

  push({ key: 'new', label: '未读', public: false, builtin: true });
  for (const status of templateStatuses(template)) push(status);
  push({ key: 'archived', label: '已归档', public: false, builtin: true });
  return options;
}

export function statusByKey(template: unknown, key: string): StatusDefinition | undefined {
  return templateStatuses(template).find((status) => status.key === key);
}

/** First public, non-pinned template status, or `null` when none exists. */
export function firstApproveStatus(template: unknown): string | null {
  const status = templateStatuses(template).find(
    (item) => item.public && item.key !== 'pinned'
  );
  return status?.key ?? null;
}
