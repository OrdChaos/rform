import { useEffect, useState } from 'react';
import { AlertTriangle, Plus, Trash2 } from 'lucide-react';
import type { HookConfig } from '../lib/types';

interface Props {
  hooks: HookConfig[];
  onChange: (next: HookConfig[]) => void;
  challengeProvider: string;
  allowedHosts: string[];
}

function defaultLlmHook(index: number): HookConfig {
  return {
    id: `llm-review-${index + 1}`,
    type: 'llm',
    enabled: true,
    on_error: 'needs_review',
    timeout_secs: 20,
    config: {
      base_url: 'https://api.openai.com/v1',
      model: 'gpt-4o-mini',
      api_key_ref: 'RFORM_HOOK_LLM_API_KEY',
      prompt: '审核提交内容是否为垃圾广告或恶意文本，仅返回 JSON 结论。',
      max_tokens: 256,
      send_fields: [],
    },
  };
}

function defaultHttpHook(index: number): HookConfig {
  return {
    id: `http-webhook-${index + 1}`,
    type: 'http',
    enabled: true,
    on_error: 'needs_review',
    timeout_secs: 10,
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

export function HookBuilder({ hooks, onChange, challengeProvider, allowedHosts }: Props) {
  const [rawJson, setRawJson] = useState(() => JSON.stringify(hooks, null, 2));
  const [jsonError, setJsonError] = useState('');

  useEffect(() => {
    setRawJson(JSON.stringify(hooks, null, 2));
    setJsonError('');
  }, [hooks]);

  const hasEnabledLlm = hooks.some((h) => h.enabled && h.type === 'llm');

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

  const switchHookType = (index: number, newType: 'llm' | 'http') => {
    const current = hooks[index];
    const template = newType === 'llm' ? defaultLlmHook(index) : defaultHttpHook(index);
    updateHook(index, {
      type: newType,
      timeout_secs: template.timeout_secs,
      config: {
        ...template.config,
        send_fields: current.config?.send_fields ?? [],
      },
    });
  };

  const removeHook = (index: number) => {
    onChange(hooks.filter((_, i) => i !== index));
  };

  const addHook = (kind: 'llm' | 'http') => {
    if (hooks.length >= 5) return;
    const item = kind === 'llm' ? defaultLlmHook(hooks.length) : defaultHttpHook(hooks.length);
    onChange([...hooks, item]);
  };

  const applyRawJson = (value: string) => {
    setRawJson(value);
    const trimmed = value.trim();
    if (!trimmed) {
      setJsonError('');
      onChange([]);
      return;
    }
    try {
      const parsed = JSON.parse(trimmed);
      if (!Array.isArray(parsed)) {
        setJsonError('Hook JSON 必须是数组');
        return;
      }
      setJsonError('');
      onChange(parsed as HookConfig[]);
    } catch (e) {
      setJsonError(`JSON 解析失败：${e instanceof Error ? e.message : String(e)}`);
    }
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
            onClick={() => addHook('llm')}
          >
            <Plus size={14} />
            <span>添加 LLM 审核</span>
          </button>
          <button
            type="button"
            className="btn btn-sm"
            disabled={hooks.length >= 5}
            onClick={() => addHook('http')}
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
            可在用户提交表单后自动调用 LLM 内容审核或外部 HTTPS Webhook。
          </p>
        </div>
      ) : (
        <div className="hook-list">
          {hooks.map((hook, index) => {
            const cfg = hook.config ?? {};
            return (
              <div key={`${index}-${hook.type}`} className="hook-card">
                <div className="hook-card-head">
                  <div className="hook-card-title">
                    <span className="badge">{hook.type === 'llm' ? 'LLM 审核' : 'HTTP Webhook'}</span>
                    <label className="checkbox-row">
                      <input
                        type="checkbox"
                        checked={hook.enabled}
                        onChange={(e) => updateHook(index, { enabled: e.target.checked })}
                      />
                      <span>启用</span>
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
                    <label>Hook ID</label>
                    <input
                      className="input input-sm mono"
                      value={hook.id}
                      placeholder="llm-review-1"
                      onChange={(e) => updateHook(index, { id: e.target.value })}
                    />
                  </div>
                  <div className="field">
                    <label>类型</label>
                    <select
                      className="select select-sm"
                      value={hook.type}
                      onChange={(e) => switchHookType(index, e.target.value as 'llm' | 'http')}
                    >
                      <option value="llm">LLM 内容审核（OpenAI 兼容）</option>
                      <option value="http">HTTP Webhook（HTTPS POST）</option>
                    </select>
                  </div>
                  <div className="field">
                    <label>异常回退策略</label>
                    <select
                      className="select select-sm"
                      value={hook.on_error}
                      onChange={(e) =>
                        updateHook(index, {
                          on_error: e.target.value as HookConfig['on_error'],
                        })
                      }
                    >
                      <option value="needs_review">转为待人工复核（推荐）</option>
                      <option value="approve">自动通过</option>
                      <option value="reject">自动拒绝</option>
                    </select>
                  </div>
                  <div className="field">
                    <label>超时（秒）</label>
                    <input
                      type="number"
                      min={1}
                      max={60}
                      className="input input-sm"
                      value={hook.timeout_secs}
                      onChange={(e) =>
                        updateHook(index, {
                          timeout_secs: Math.max(1, Math.min(60, Number(e.target.value) || 15)),
                        })
                      }
                    />
                  </div>

                  {hook.type === 'llm' ? (
                    <>
                      <div className="field">
                        <label>API Base URL（HTTPS）</label>
                        <input
                          className="input input-sm mono"
                          value={strVal(cfg, 'base_url')}
                          placeholder="https://api.openai.com/v1"
                          onChange={(e) => updateHookConfig(index, 'base_url', e.target.value)}
                        />
                      </div>
                      <div className="field">
                        <label>模型名称</label>
                        <input
                          className="input input-sm mono"
                          value={strVal(cfg, 'model')}
                          placeholder="gpt-4o-mini"
                          onChange={(e) => updateHookConfig(index, 'model', e.target.value)}
                        />
                      </div>
                      <div className="field">
                        <label>API Key 环境变量名</label>
                        <input
                          className="input input-sm mono"
                          value={strVal(cfg, 'api_key_ref')}
                          placeholder="RFORM_HOOK_LLM_API_KEY"
                          onChange={(e) => updateHookConfig(index, 'api_key_ref', e.target.value)}
                        />
                      </div>
                      <div className="field">
                        <label>Max Tokens（64 - 1024）</label>
                        <input
                          type="number"
                          min={64}
                          max={1024}
                          className="input input-sm"
                          value={numVal(cfg, 'max_tokens', 256)}
                          onChange={(e) =>
                            updateHookConfig(
                              index,
                              'max_tokens',
                              Math.max(64, Math.min(1024, Number(e.target.value) || 256))
                            )
                          }
                        />
                      </div>
                      <div className="field field-full">
                        <label>审核 Prompt</label>
                        <textarea
                          className="textarea"
                          value={strVal(cfg, 'prompt')}
                          onChange={(e) => updateHookConfig(index, 'prompt', e.target.value)}
                        />
                      </div>
                    </>
                  ) : (
                    <>
                      <div className="field">
                        <label>Webhook URL（HTTPS）</label>
                        <input
                          className="input input-sm mono"
                          value={strVal(cfg, 'url')}
                          placeholder="https://hooks.example.com/rform"
                          onChange={(e) => updateHookConfig(index, 'url', e.target.value)}
                        />
                      </div>
                      <div className="field">
                        <label>Bearer 密钥环境变量名（可选）</label>
                        <input
                          className="input input-sm mono"
                          value={strVal(cfg, 'secret_ref')}
                          placeholder="RFORM_HOOK_WEBHOOK_SECRET"
                          onChange={(e) => updateHookConfig(index, 'secret_ref', e.target.value)}
                        />
                      </div>
                    </>
                  )}

                  <div className="field field-full">
                    <label>仅发送指定字段（逗号分隔，留空发送全部字段）</label>
                    <input
                      className="input input-sm mono"
                      value={sendFieldsStr(cfg)}
                      placeholder="name, message"
                      onChange={(e) => {
                        const list = e.target.value
                          .split(',')
                          .map((s) => s.trim())
                          .filter(Boolean);
                        updateHookConfig(index, 'send_fields', list);
                      }}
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
            value={rawJson}
            onChange={(e) => applyRawJson(e.target.value)}
          />
          {jsonError && <div className="alert alert-danger">{jsonError}</div>}
        </div>
      </details>
    </div>
  );
}
