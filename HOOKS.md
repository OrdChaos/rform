# 异步 Hook 与 Challenge Provider

rform 的提交链路支持两类扩展点：

```text
Challenge Provider  提交前的人机验证，例如 Cap
Async Hook          提交入库后的异步处理，例如 LLM 审核
```

设计目标是：Hook 的失败不能导致提交数据消失。启用 Hook 的提交会先入库，再创建持久化任务；审核结果只改变提交的审核状态，不删除原始记录。

## 异步 Hook

表单的 `settings.hooks` 是一个数组。后台表单编辑页提供 JSON 编辑框。

```json
[
  {
    "id": "llm-review",
    "type": "openai_compatible",
    "enabled": true,
    "timeout_ms": 15000,
    "max_attempts": 3,
    "config": {
      "endpoint": "https://api.example.com/v1/chat/completions",
      "model": "gpt-4o-mini",
      "max_tokens": 256,
      "api_key_ref": "RFORM_HOOK_LLM_API_KEY",
      "system_prompt": "你是内容审核器，只返回 JSON。",
      "send_fields": ["message", "target_url"]
    }
  }
]
```

字段：

| 字段 | 说明 |
|---|---|
| `id` | 表单内唯一 Hook 标识（每个表单最多 5 个 Hook） |
| `type` | `http_json` 或 `openai_compatible` |
| `enabled` | 是否启用；默认 `true` |
| `timeout_ms` | 单次请求超时，500–30000 ms |
| `max_attempts` | 最大尝试次数，1–10 |
| `config` | 类型相关配置 |
| `required` | 当前保留字段，用于未来聚合策略 |

### 执行流程

```text
提交请求
  → 限流 / 表单校验 / Challenge Provider
  → schema 校验和字段白名单
  → 写入 submission（hook_status=pending）
  → 写入 hook_jobs
  → 立即返回提交 ID

Hook worker
  → 并发读取 pending job（有界并发）
  → DNS 解析校验并固定公网 IP 后调用 HTTP 或 OpenAI-compatible 服务
  → approved / rejected / needs_review / error
  → 条件回写（避免覆盖人工审核决定）并聚合 submission.hook_status
  → 只有聚合结果 approved 才入邮件队列
```

审核拒绝不会删除提交。后台仍能看到原始内容、Hook 结果和失败原因，并可在 `/admin/hooks` 查看全局队列，或在提交详情页人工通过/拒绝/重新审核。

### Hook 结果

Hook 服务返回：

```json
{
  "decision": "approve",
  "reason": "ok",
  "labels": ["safe"]
}
```

支持的 `decision`：

```text
approve / approved / allow / pass / ok
reject / rejected / deny / denied / block / blocked
review / manual / needs_review / uncertain
```

非 2xx、超时、非法 JSON 或未知审核结果会重试；达到 `max_attempts` 后任务变为 `error`，提交保留，等待人工处理。

聚合规则：

```text
任一 rejected       → submission.hook_status=rejected
否则任一 needs_review → needs_review
否则任一 error      → error
否则任一 pending    → pending
全部有效任务 approved → approved
（全部任务为 skipped 时不覆写人工决定的状态）
```

### http_json

请求：

```json
{
  "version": 1,
  "submission_id": "...",
  "form": {
    "id": "...",
    "slug": "comment-report",
    "name": "评论举报"
  },
  "payload": {
    "message": "..."
  },
  "meta": {
    "ip": "...",
    "user_agent": "..."
  }
}
```

请求头会自动附带 `X-Rform-Delivery-Id`（任务 ID）和 `X-Rform-Timestamp`（Unix 时间戳）。  
`meta` 只有在配置了 `include_ip` / `include_user_agent` 时才包含对应字段。  
`send_fields` 可以限制发送给外部服务的字段（保存时会校验字段存在性）；为空时发送全部字段。

可选的 `secret_ref` 必须是**以 `RFORM_HOOK_` 开头的环境变量名**，值会作为：

```http
Authorization: Bearer <value>
```

不会把密钥保存进表单 JSON，也禁止引用 `DATABASE_URL`、`SMTP_PASSWORD`、`POSTGRES_PASSWORD` 等系统密钥。在 Docker Compose 部署时，请将 `RFORM_HOOK_*` 放入独立的 `./hooks.env` 文件（而非混入 `.env`）。

### openai_compatible

`openai_compatible` 调用标准 Chat Completions 风格接口：

```json
{
  "endpoint": "https://api.example.com/v1/chat/completions",
  "model": "gpt-4o-mini",
  "max_tokens": 256,
  "api_key_ref": "RFORM_HOOK_LLM_API_KEY",
  "auto_approve": false,
  "system_prompt": "只返回 JSON：{\"decision\":\"approve|reject|review\",\"reason\":\"...\"}"
}
```

服务返回的 `choices[0].message.content` 必须是上面的 Hook 结果 JSON；`max_tokens` 默认为 `256`（范围 `64–1024`），用户提交内容会包裹在 `<untrusted_submission_json>` 标签内发送以降低 Prompt Injection 风险。  
`api_key_ref` 同样必须以 `RFORM_HOOK_` 开头（可留空用于本地无鉴权服务）。

**自动放行默认关闭（`auto_approve: false`）。** 即使模型返回 `approve`，只要没有显式设置 `"auto_approve": true`，结果都会被降级为 `needs_review` 并附上说明，等待人工审核。这样即使提交内容通过 Prompt Injection 诱导模型返回放行，也不会自动通过、不会触发通知邮件。确定要完全信任某个模型时才开启该开关。

密钥支持文件形式：`RFORM_HOOK_LLM_API_KEY_FILE=/run/secrets/llm_key`（优先于同名环境变量）。

### URL 安全配置

```env
# 仅本地开发允许 http Hook 与非 443 端口
HOOK_ALLOW_INSECURE=true

# 推荐生产使用显式主机白名单（支持 host 或 host:port）
HOOK_ALLOWED_HOSTS=moderation.example.com,api.example.com

# 已完成 Hook 任务保留天数（默认 30 天，0 为不自动清理）
HOOK_JOB_RETENTION_DAYS=30
```

生产 Hook 默认要求 HTTPS 且仅允许 443 端口，拒绝本机、私网 IPv4/IPv6（含 IPv4 映射 IPv6 与 CGNAT）、内网域名，并在发起请求前对 DNS 解析出的全部 IP 进行校验并固定连接地址以防御 DNS Rebinding。生产环境仍强烈建议配置 `HOOK_ALLOWED_HOSTS`。

## Challenge Provider

表单设置中的：

```json
{
  "challenge_provider": "cap"
}
```

旧表单的 `cap_enabled=true` 会自动映射为 `cap`。  
提交接口同时接受：

```text
challenge_token
cap_token       （兼容旧前端）
```

公开元数据接口：

```http
GET /api/forms/{slug}
```

返回 schema 和公开的 challenge 配置，不包含 secret：

```json
{
  "ok": true,
  "slug": "comment-report",
  "name": "评论举报",
  "schema": {"fields": []},
  "challenge": {
    "provider": "cap",
    "sitekey": "..."
  }
}
```

Cap 的 secret 仍然只从环境变量读取。

## 手工审核

提交详情页提供：

```text
人工通过并发通知
人工拒绝
重新审核
```

人工通过会保留已有 Hook 记录，把待处理任务标为 `skipped`，并把提交标记为 `approved`，然后尝试创建通知邮件。  
人工拒绝不会删除提交，也不会发送通知。

## 当前限制

- Hook worker 当前按单实例设计；多副本部署需要任务抢占/租约。
- Hook 只能返回审核决定，不能直接改写提交字段。
- XSS 仍按字段类型处理：纯文本由 Tera 转义，URL 做协议校验；如果未来支持富文本字段，应再加 HTML allowlist sanitizer。
- Hook 配置不支持上传/执行任意代码，只能使用内置类型。

## 每表单状态

内置状态固定为：

```text
new       未读
archived  已归档
```

其余状态通过表单配置：

```json
{
  "statuses": [
    {"key": "published", "label": "已公开", "public": true},
    {"key": "hidden", "label": "已隐藏", "public": false}
  ]
}
```

- 状态 key 只能使用小写字母、数字、`_`、`-`
- `new` / `archived` 不能重复定义
- `public: true` 的状态才会出现在匿名公开结果中
- 内置状态不能设置为公开

Hook 不能直接写任意状态。表单可以配置安全映射：

```json
{
  "hook_on_approve_status": "published",
  "hook_on_reject_status": "hidden"
}
```

外部 Hook 只返回审核决定，由 rform 核心在映射合法时更新状态。

## 字段级管理员权限

字段 schema 支持：

```json
{
  "name": "internal_note",
  "label": "内部备注",
  "type": "text",
  "required": false,
  "admin_only": true
}
```

- 公开提交不会接收或要求 `admin_only` 字段
- 公开元数据接口不会返回这些字段
- 管理员可以在提交详情中补填
- 公开结果 API 默认不返回这些字段

## 公开结果 API

首先在表单设置中启用：

```json
{
  "public_results": true,
  "statuses": [
    {"key": "published", "label": "已公开", "public": true}
  ]
}
```

接口：

```http
GET /api/forms/{slug}/results?page=1&limit=20&status=published
```

匿名请求只返回：

- `public: true` 的状态
- 非 `admin_only` 字段
- 不返回 IP、User-Agent、内部备注或管理员字段

管理员 Token：

```http
Authorization: Bearer rform_pat_...
```

Token 通过后台 `/admin/account` 创建，仅显示一次。权限：

```text
results:read          读取所有状态
results:admin_fields  额外读取 admin_only 字段（必须同时有 results:read）
```

Token 只对公开结果 API 有效，不能调用 `/api/admin/*` 的写接口，也不会使用浏览器 Session Cookie。

```bash
curl -H "Authorization: Bearer rform_pat_..." \
  "https://statistics.ordchaos.com/api/forms/comment-report/results?page=1"
```

安全约束：

- Token 只存 SHA-256 哈希，明文只在创建时返回一次
- Token 可设置过期时间并随时吊销
- 公开结果接口有 IP 限流
- 跨域只允许 `CORS_ALLOW_ORIGINS` 配置的站点
- 无效 Token 返回 401，不会静默降级成匿名
