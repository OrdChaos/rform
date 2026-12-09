import { useEffect, useId, useRef, useState } from 'react';
import { AlertTriangle, Plus, Trash2 } from 'lucide-react';
import type { HookConfig } from '../lib/types';

interface Props {
  hooks: HookConfig[];
  onChange: (next: HookConfig[]) => void;
  challengeProvider: string;
  allowedHosts: string[];
}

const HOOK_TYPES = new Set<string>(['http_json', 'openai_compatible']);

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * Strictly validate one parsed JSON element before it can reach React state.
 * Anything malformed rejects the whole paste/input instead of white-screening.
 */
function validateHookItem(value: unknown, index: number): HookConfig {
  const where = `第 ${index + 1} 个 Hook`;
  if (!isPlainObject(value)) {
    throw new Error(`${where} 必须是对象`);
  }
  const { id, type, enabled, required, timeout_ms, max_attempts, config } = value;
  if (typeof id !== 'string' || id.trim() === '') {
    throw new Error(`${where} 的 id 必须是非空字符串`);
  }
  if (typeof type !== 'string' || !HOOK_TYPES.has(type)) {
    throw new Error(`${where} 的 type 必须是 http_json 或 openai_compatible`);
  }
  if (typeof enabled !== 'boolean') {
    throw new Error(`${where} 的 enabled 必须是布尔值`);
  }
  if (typeof required !== 'boolean') {
    throw new Error(`${where} 的 required 必须是布尔值`);
  }
  if (typeof timeout_ms !== 'number' || !Number.isFinite(timeout_ms)) {
    throw new Error(`${where} 的 timeout_ms 必须是数字`);
  }
  if (typeof max_attempts !== 'number' || !Number.isFinite(max_attempts)) {
    throw new Error(`${where} 的 max_attempts 必须是数字`);
  }
  if (!isPlainObject(config)) {
    throw new Error(`${where} 的 config 必须是对象`);
  }
  return {
    id: id.trim(),
    type: type as HookConfig['type'],
    enabled,
    required,
    timeout_ms,
    max_attempts,
    config,
  };
}

function parseHooksJson(value: string): HookConfig[] {
  const parsed: unknown = JSON.parse(value);
  if (!Array.isArray(parsed)) {
    throw new Error('Hook JSON 必须是数组');
  }
  return parsed.map((item, index) => validateHookItem(item, index));
}

function defaultLlmHook(index: number): HookConfig {
  return {
    id: `llm-review-${index + 1}`,
    type: 'openai_compatible',
    enabled: true,
    required: true,
    timeout_ms: 15000,
    max_attempts: 3,
    config: {
      endpoint: 'https://api.openai.com/v1/chat/completions',
      model: 'gpt-4o-mini',
      api_key_ref: 'RFORM_HOOK_LLM_API_KEY',
      system_prompt: '审核提交内容是否为垃圾广告或恶意文本，只返回 JSON：{"decision":"approve|reject|review","reason":"..."}',
      max_tokens: 256,
      send_fields: [],
    },
  };
}

function defaultHttpHook(index: number): HookConfig {
  return {
    id: `http-webhook-${index + 1}`,
    type: 'http_json',
    enabled: true,
    required: true,
    timeout_ms: 8000,
    max_attempts: 5,
    config: {
      url: 'https://hooks.example.com/rform',
      secret_ref: 'RFORM_HOOK_WEBHOOK_SECRET',
      send_fields: [],
    },
  };
}

function strVal(obj: Record<string, unknown>, key: string): string {
  const v = obj[key];
  return typeof v === 'string' ? v : '';
}

function numVal(obj: Record<string, unknown>, key: string, fallback: number): number {
  const v = obj[key];
  return typeof v === 'number' && Number.isFinite(v) ? v : fallback;
}

function sendFieldsStr(obj: Record<string, unknown>): string {
  const v = obj.send_fields;
  if (Array.isArray(v)) {
    return v.filter((x): x is string => typeof x === 'string').join(', ');
  }
  return '';
}

function clampInt(raw: string, min: number, max: number, fallback: number): number {
  const n = Math.trunc(Number(raw));
  if (!Number.isFinite(n) || raw.trim() === '') return fallback;
  return Math.max(min, Math.min(max, n));
}

export function HookBuilder({ hooks, onChange, challengeProvider, allowedHosts }: Props) {
  const idPrefix = useId();
  const [rawJson, setRawJson] = useState(() => JSON.stringify(hooks, null, 2));
  const [jsonError, setJsonError] = useState('');
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const textareaFocused = useRef(false);

  // Sync from props only on external changes; never while the user is editing,
  // otherwise the formatted JSON would rewrite the textarea on each keystroke.
  useEffect(() => {
    if (textareaFocused.current) return;
    setRawJson(JSON.stringify(hooks, null, 2));
    setJsonError('');
  }, [hooks]);

  const setDraft = (key: string, value: string) => {
    setDrafts((prev) => ({ ...prev, [key]: value }));
  };

  const clearDraft = (key: string) => {
    setDrafts((prev) => {
      if (!(key in prev)) return prev;
      const next = { ...prev };
      delete next[key];
      return next;
    });
  };

  const hasEnabledLlm = hooks.some((h) => h.enabled && h.type === 'openai_compatible');

  const updateHook = (index: number, patch: Partial<HookConfig>) => {
    const next = hooks.map((item, i) => (i === index ? { ...item, ...patch } : item));
    onChange(next);
  };

  const updateHookConfig = (index: number, key: string, value: unknown) => {
    const next = hooks.map((item, i) => {
      if (i !== index) return item;
      return {
        ...item,
        config: {
          ...(item.config ?? {}),
          [key]: value,
        },
      };
    });
    onChange(next);
  };

  const switchHookType = (index: number, newType: HookConfig['type']) => {
    const current = hooks[index];
    const template = newType === 'openai_compatible' ? defaultLlmHook(index) : defaultHttpHook(index);
    setDrafts({});
    updateHook(index, {
      type: newType,
      timeout_ms: template.timeout_ms,
      max_attempts: template.max_attempts,
      config: {
        ...template.config,
        send_fields: current.config?.send_fields ?? [],
      },
    });
  };

  const removeHook = (index: number) => {
    setDrafts({});
    onChange(hooks.filter((_, i) => i !== index));
  };

  const addHook = (kind: HookConfig['type']) => {
    if (hooks.length >= 5) return;
    const item = kind === 'openai_compatible' ? defaultLlmHook(hooks.length) : defaultHttpHook(hooks.length);
    onChange([...hooks, item]);
  };

  const applyRawJson = (value: string) => {
    setRawJson(value);
    const trimmed = value.trim();
    if (!trimmed) {
      setJsonError('');
      setDrafts({});
      onChange([]);
      return;
    }
    try {
      const next = parseHooksJson(trimmed);
      setJsonError('');
      setDrafts({});
      onChange(next);
    } catch (e) {
      // Reject the whole input and keep the previous hooks untouched.
      setJsonError(`Hook JSON 无效：${e instanceof Error ? e.message : String(e)}`);
    }
  };

  const resetRawJson = () => {
    setRawJson(JSON.stringify(hooks, null, 2));
    setJsonError('');
  };

  return (
    <div className="form-stack">
      <div className="toolbar-row">
        <div className="field-hint">
          最多 5 个 Hook。密钥环境变量名必须以 <code>RFORM_HOOK_</code> 开头
          {allowedHosts.length > 0 ? (
            <>
              {' · '}允许目标主机：<code>{allowedHosts.join(', ')}</code>
            </>
          ) : null}
        </div>
        <div className="page-actions">
          <button
            type="button"
            className="btn btn-sm"
            disabled={hooks.length >= 5}
            onClick={() => addHook('openai_compatible')}
          >
            <Plus size={14} />
            <span>添加 LLM 审核</span>
          </button>
          <button
            type="button"
            className="btn btn-sm"
            disabled={hooks.length >= 5}
            onClick={() => addHook('http_json')}
          >
            <Plus size={14} />
            <span>添加 HTTP Webhook</span>
          </button>
        </div>
      </div>

      {hasEnabledLlm && !challengeProvider && (
        <div className="alert alert-warn">
          <AlertTriangle size={16} />
          <span>
            当前已启用 LLM 审核 Hook，但未开启人机验证（Challenge）。建议开启 Cap 验证，避免恶意刷接口消耗 LLM 额度。
          </span>
        </div>
      )}

      {hooks.length === 0 ? (
        <div className="empty-state">
          <p className="empty-title">暂未配置异步 Hook</p>
          <p className="empty-desc">
            可在用户提交表单后自动调用 OpenAI 兼容 LLM 审核或外部 HTTPS Webhook。
          </p>
        </div>
      ) : (
        <div className="hook-list">
          {hooks.map((hook, index) => {
            const cfg = hook.config ?? {};
            const isLlm = hook.type === 'openai_compatible';
            const fid = (name: string) => `${idPrefix}-${index}-${name}`;
            const timeoutKey = `${index}:timeout_ms`;
            const attemptsKey = `${index}:max_attempts`;
            const maxTokensKey = `${index}:max_tokens`;
            const sendFieldsKey = `${index}:send_fields`;
            return (
              <div key={`${index}-${hook.type}`} className="hook-card">
                <div className="hook-card-head">
                  <div className="hook-card-title">
                    <span className="badge">{isLlm ? 'LLM 审核' : 'HTTP Webhook'}</span>
                    <label className="checkbox-row">
                      <input
                        type="checkbox"
                        checked={hook.enabled}
                        onChange={(e) => updateHook(index, { enabled: e.target.checked })}
                      />
                      <span>启用</span>
                    </label>
                    <label className="checkbox-row">
                      <input
                        type="checkbox"
                        checked={hook.required ?? true}
                        onChange={(e) => updateHook(index, { required: e.target.checked })}
                      />
                      <span>必须通过</span>
                    </label>
                  </div>
                  <button
                    type="button"
                    className="btn btn-sm btn-danger"
                    onClick={() => removeHook(index)}
                  >
                    <Trash2 size={13} />
                    <span>移除</span>
                  </button>
                </div>

                <div className="form-grid">
                  <div className="field">
                    <label htmlFor={fid('id')}>Hook ID</label>
                    <input
                      id={fid('id')}
                      className="input input-sm mono"
                      value={hook.id}
                      placeholder="llm-review-1"
                      onChange={(e) => updateHook(index, { id: e.target.value })}
                    />
                  </div>
                  <div className="field">
                    <label htmlFor={fid('type')}>类型</label>
                    <select
                      id={fid('type')}
                      className="select select-sm"
                      value={hook.type}
                      onChange={(e) => switchHookType(index, e.target.value as HookConfig['type'])}
                    >
                      <option value="openai_compatible">LLM 内容审核（openai_compatible）</option>
                      <option value="http_json">HTTP Webhook（http_json）</option>
                    </select>
                  </div>
                  <div className="field">
                    <label htmlFor={fid('timeout')}>超时（毫秒，500 - 30000）</label>
                    <input
                      id={fid('timeout')}
                      type="number"
                      inputMode="numeric"
                      min={500}
                      max={30000}
                      step={500}
                      className="input input-sm"
                      value={drafts[timeoutKey] ?? String(hook.timeout_ms ?? 5000)}
                      onChange={(e) => {
                        const raw = e.target.value;
                        setDraft(timeoutKey, raw);
                        const n = Math.trunc(Number(raw));
                        if (raw.trim() !== '' && Number.isFinite(n) && n >= 500 && n <= 30000) {
                          updateHook(index, { timeout_ms: n });
                        }
                      }}
                      onBlur={(e) => {
                        updateHook(index, {
                          timeout_ms: clampInt(e.target.value, 500, 30000, hook.timeout_ms ?? 5000),
                        });
                        clearDraft(timeoutKey);
                      }}
                    />
                  </div>
                  <div className="field">
                    <label htmlFor={fid('attempts')}>最大重试次数（1 - 10）</label>
                    <input
                      id={fid('attempts')}
                      type="number"
                      inputMode="numeric"
                      min={1}
                      max={10}
                      className="input input-sm"
                      value={drafts[attemptsKey] ?? String(hook.max_attempts ?? 5)}
                      onChange={(e) => {
                        const raw = e.target.value;
                        setDraft(attemptsKey, raw);
                        const n = Math.trunc(Number(raw));
                        if (raw.trim() !== '' && Number.isFinite(n) && n >= 1 && n <= 10) {
                          updateHook(index, { max_attempts: n });
                        }
                      }}
                      onBlur={(e) => {
                        updateHook(index, {
                          max_attempts: clampInt(e.target.value, 1, 10, hook.max_attempts ?? 5),
                        });
                        clearDraft(attemptsKey);
                      }}
                    />
                  </div>

                  {isLlm ? (
                    <>
                      <div className="field">
                        <label htmlFor={fid('endpoint')}>Chat Completions Endpoint（HTTPS）</label>
                        <input
                          id={fid('endpoint')}
                          className="input input-sm mono"
                          value={strVal(cfg, 'endpoint')}
                          placeholder="https://api.openai.com/v1/chat/completions"
                          onChange={(e) => updateHookConfig(index, 'endpoint', e.target.value)}
                        />
                      </div>
                      <div className="field">
                        <label htmlFor={fid('model')}>模型名称</label>
                        <input
                          id={fid('model')}
                          className="input input-sm mono"
                          value={strVal(cfg, 'model')}
                          placeholder="gpt-4o-mini"
                          onChange={(e) => updateHookConfig(index, 'model', e.target.value)}
                        />
                      </div>
                      <div className="field">
                        <label htmlFor={fid('api-key')}>API Key 环境变量名</label>
                        <input
                          id={fid('api-key')}
                          className="input input-sm mono"
                          value={strVal(cfg, 'api_key_ref')}
                          placeholder="RFORM_HOOK_LLM_API_KEY"
                          onChange={(e) => updateHookConfig(index, 'api_key_ref', e.target.value)}
                        />
                      </div>
                      <div className="field">
                        <label htmlFor={fid('max-tokens')}>Max Tokens（64 - 1024）</label>
                        <input
                          id={fid('max-tokens')}
                          type="number"
                          inputMode="numeric"
                          min={64}
                          max={1024}
                          className="input input-sm"
                          value={drafts[maxTokensKey] ?? String(numVal(cfg, 'max_tokens', 256))}
                          onChange={(e) => {
                            const raw = e.target.value;
                            setDraft(maxTokensKey, raw);
                            const n = Math.trunc(Number(raw));
                            if (raw.trim() !== '' && Number.isFinite(n) && n >= 64 && n <= 1024) {
                              updateHookConfig(index, 'max_tokens', n);
                            }
                          }}
                          onBlur={(e) => {
                            updateHookConfig(
                              index,
                              'max_tokens',
                              clampInt(e.target.value, 64, 1024, numVal(cfg, 'max_tokens', 256))
                            );
                            clearDraft(maxTokensKey);
                          }}
                        />
                      </div>
                      <div className="field field-full">
                        <label htmlFor={fid('prompt')}>审核 System Prompt</label>
                        <textarea
                          id={fid('prompt')}
                          className="textarea"
                          value={strVal(cfg, 'system_prompt')}
                          onChange={(e) => updateHookConfig(index, 'system_prompt', e.target.value)}
                        />
                      </div>
                      <div className="field field-full">
                        <label className="checkbox-row">
                          <input
                            type="checkbox"
                            checked={cfg.auto_approve === true}
                            onChange={(e) =>
                              updateHookConfig(index, 'auto_approve', e.target.checked)
                            }
                          />
                          <span>允许模型直接自动放行（<code>auto_approve</code>）</span>
                        </label>
                        <span className="field-hint">
                          默认关闭以防 Prompt Injection 诱导自动放行：未勾选时模型给出的 approve 会降级为「待人工复核」。
                        </span>
                      </div>
                    </>
                  ) : (
                    <>
                      <div className="field">
                        <label htmlFor={fid('url')}>Webhook URL（HTTPS）</label>
                        <input
                          id={fid('url')}
                          className="input input-sm mono"
                          value={strVal(cfg, 'url')}
                          placeholder="https://hooks.example.com/rform"
                          onChange={(e) => updateHookConfig(index, 'url', e.target.value)}
                        />
                      </div>
                      <div className="field">
                        <label htmlFor={fid('secret')}>Bearer 密钥环境变量名（可选）</label>
                        <input
                          id={fid('secret')}
                          className="input input-sm mono"
                          value={strVal(cfg, 'secret_ref')}
                          placeholder="RFORM_HOOK_WEBHOOK_SECRET"
                          onChange={(e) => updateHookConfig(index, 'secret_ref', e.target.value)}
                        />
                      </div>
                    </>
                  )}

                  <div className="field field-full">
                    <label htmlFor={fid('send-fields')}>仅发送指定字段（逗号分隔，留空发送全部公开字段）</label>
                    <input
                      id={fid('send-fields')}
                      className="input input-sm mono"
                      value={drafts[sendFieldsKey] ?? sendFieldsStr(cfg)}
                      placeholder="name, message"
                      onChange={(e) => {
                        const raw = e.target.value;
                        setDraft(sendFieldsKey, raw);
                        const list = raw
                          .split(',')
                          .map((s) => s.trim())
                          .filter(Boolean);
                        updateHookConfig(index, 'send_fields', list);
                      }}
                      onBlur={() => clearDraft(sendFieldsKey)}
                    />
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}

      <details className="collapsible">
        <summary>高级：编辑原始 Hook JSON</summary>
        <div className="collapsible-body form-stack">
          <textarea
            className="textarea textarea-mono"
            rows={8}
            aria-label="Hook 原始 JSON"
            value={rawJson}
            onFocus={() => {
              textareaFocused.current = true;
            }}
            onBlur={() => {
              textareaFocused.current = false;
            }}
            onChange={(e) => applyRawJson(e.target.value)}
          />
          {jsonError && <div className="alert alert-danger">{jsonError}</div>}
          <div className="page-actions">
            <button type="button" className="btn btn-sm" onClick={resetRawJson}>
              重置为当前配置
            </button>
          </div>
        </div>
      </details>
    </div>
  );
}
