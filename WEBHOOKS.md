# 事件模型、状态权限、生命周期与 Webhook 自动化管道

`rform` 将「数据与状态」「事件」「自动化执行」与「投递通道」严格分层：

```text
提交 / 状态变更 / 归档 / 软删除
  → 同事务写入 submission_events（Outbox）
  → Webhook Dispatcher 匹配订阅该事件的 Webhook Endpoint
  → 在 rform 内部按顺序执行 Webhook Pipeline Actions
      ├── 读取类：read_submission / read_parent_submission / query_submissions
      ├── 逻辑类：condition / render_template
      ├── 变更类：set_status / archive / delete（显式授权）
      └── 外发类：send_email（通用单模板 + 固定 SMTP_FROM）/ http_request（SSRF 防护 + HMAC-SHA256 签名）
```

> **设计原则**：
> - `rform` 内置不再区分「审核状态」与「业务状态」，只有单一 `submission.status`。
> - 不再内置 LLM 专用 Hook 类型，也不再内置表单自动邮件通知；邮件与外部 AI/审核/消息通知均通过通用 Webhook 管道完成。
> - 不暴露任何对外内部动作 API（如 `/api/internal/send-email`、`/api/webhook-actions/*`），也不提供手工签发的 Webhook API Key；内部动作只在 Webhook worker 进程内以受控权限执行。

---

## 1. 状态模型与读权限

每个表单（或表单组模板）拥有：

- **两个不可删除的内置状态**：
  - `new`（未读/新提交）
  - `archived`（已归档）
- **最多 20 个自定义业务状态**（例如 `pending`、`approved`、`rejected`、`pinned`、`spam`）。
  - Key 仅允许小写字母、数字、`_`、`-`，不能与 `new`/`archived` 重复，也禁止使用 `deleted`/`delete`/`purge`/`trash` 等删除语义名称。
- **不内置状态流转白名单**：任何合法状态之间均可通过管理员或受权 Webhook 的 `set_status` 切换，但每次变更均写入审计日志、乐观锁 `version + 1` 并产生 `submission.status_changed` 事件。

每个状态可配置 4 个独立的读权限布尔值：

| 权限 | 说明 | `new` 默认 | `archived` 默认 |
| --- | --- | --- | --- |
| `public_read` | 匿名公开结果 API（`GET /api/forms/{slug}/results`）可见 | `false` | `false` |
| `author_read` | 提交者追溯接口（`GET /api/forms/{slug}/submissions/mine`）可见 | `true` | `false` |
| `admin_read` | 后台列表与带 `results:read` 的 PAT 可见 | `true` | `true` |
| `webhook_read` | Webhook `read_submission` / `query_submissions` 可读 | `true` | `true` |

> 历史配置中的 `"public": true` 会自动兼容并映射为 `"public_read": true`。

---

## 2. 归档、软删除与彻底删除生命周期

删除与业务状态完全解耦，使用独立字段 `submissions.deleted_at`（与状态 `archived` 正交）：

1. **归档（Archive）**：
   - `POST /api/admin/submissions/{id}/archive`：将 `status` 设为 `archived`，同时记录 `submission.status_changed` 与 `submission.archived` 事件；数据仍正常保留且可改回任意状态。
   - `POST /api/admin/forms/{id}/archive`：归档表单并停止接收公开提交。
2. **软删除（Soft Delete / 回收站）**：
   - `DELETE /api/admin/submissions/{id}`：仅设置 `deleted_at = NOW()`，不物理删除行，写入 `submission.deleted` 事件，并从活跃列表与表单计数器中排除。
   - 软删除记录在回收站（`?deleted_only=true`）可见，支持通过 `POST /api/admin/submissions/{id}/restore` 恢复。
3. **彻底删除（Purge）**：
   - 人工：`DELETE /api/admin/submissions/{id}/purge?confirm=true`（或批量 `action: "purge"` 且 `confirm: true`），执行不可逆的物理删除。
   - 自动：后台维护任务会定期清理软删除超过宽限期（`DELETED_SUBMISSION_GRACE_DAYS`，默认 `30` 天，`0` 为关闭）的记录。
4. **表单组删除**：
   - `DELETE /api/admin/form-groups/{id}` 默认归档组内全部表单；仅在 `?purge=true&confirm=true` 时才级联彻底删除整个表单组及组内表单与提交。

---

## 3. 事件 Outbox（`submission_events`）

每当提交发生以下变化时，在**同一数据库事务**内写入一条 `submission_events`：

| `event_type` | 触发时机 |
| --- | --- |
| `submission.created` | 公开提交入库 |
| `submission.status_changed` | 管理员或 Webhook 修改 `status` |
| `submission.archived` | 状态切换为 `archived`（随 `status_changed` 同步发出） |
| `submission.deleted` | 管理员或受权 Webhook 执行软删除 |

统一事件信封（Envelope v1）：

```json
{
  "id": "evt_...",
  "type": "submission.created",
  "created_at": "2026-12-10T08:00:00Z",
  "schema_version": 1,
  "chain_depth": 0,
  "data": {
    "submission_id": "uuid",
    "form_id": "uuid",
    "to_status": "new",
    "actor": { "type": "public" },
    "snapshot": {
      "id": "uuid",
      "form_id": "uuid",
      "status": "new",
      "version": 1,
      "public_payload": { "message": "Hello" }
    }
  }
}
```

> **最小化快照原则**：事件 `snapshot.public_payload` 只包含标记为 `public: true` 且非 `admin_only` 的字段，不包含私密字段、IP、UA 或管理员备注。需要非公开字段、管理员字段或父级提交时，由具备对应权限的内部 Webhook Action（`read_submission` / `read_parent_submission`）按需读取。

---

## 4. Webhook Endpoint 与权限模型

Webhook 通过 `/admin/webhooks` 或 `/api/admin/webhooks` 管理，作用域必须绑定到以下之一（每表单/每表单组最多 20 个）：

- `form`（指定单个表单）
- `group`（指定表单组及其全部表单）

每个 Webhook 默认只可访问公开字段并执行状态变更/归档；涉及私密字段、删除或动态作者发信必须显式授予细粒度权限（最小权限原则）：

| 权限 | 说明 |
| --- | --- |
| `fields:private` | 允许 `read_submission` / `read_parent_submission` / `query_submissions` 读取非 `public` 的普通字段 |
| `fields:admin_only` | 允许上述读取动作读取 `admin_only` 字段 |
| `submissions:delete` | 允许 `delete` 动作执行**软删除**（绝不直接物理 purge；默认未勾选，需显式授权） |
| `email:verified_author` | 允许 `send_email` 的 `to` 使用 `{{parent.author_email}}`（仅当父提交已存在、未删除且非 `new` 状态） |

---

## 5. 内置 Action 管道

每个 Webhook 由一条有序 `actions` 管道组成（最多 20 步），顺序执行；读取/请求步骤可通过 `as`（`render_template` 使用 `output`）把结果写入上下文，供后续步骤引用模板变量 `{{...}}`。

| Action | 额外权限要求 | 说明 |
| --- | --- | --- |
| `read_submission` | *(可选 `fields:private` / `fields:admin_only`)* | 读取触发提交（或同作用域内指定提交）的字段与元信息（受状态 `webhook_read` 约束） |
| `read_parent_submission` | *(可选 `fields:private` / `email:verified_author`)* | 按 `field`（默认 `parent_id`）读取同一表单内的父级提交，支持 `as` 写入独立别名（如 `root`/`mention`，省略默认 `parent`），并为每个别名独立保存受信任的 `<alias>.author_email` |
| `query_submissions` | *(可选 `fields:private` / `fields:admin_only`)* | 在同作用域内按 `status` / `parent_id` / `field_equals` / `limit`（最大 50）查询提交列表 |
| `condition` | *(无)* | 按 `path` + `op`（`exists`/`not_exists`/`equals`/`not_equals`/`contains`/`in`/`gt`/`lt`）与 `value` 或 `value_path`（二选一）比较，支持 `normalize: "none" \| "email"` 与 `on_false: "stop" \| "skip_next"`（任一侧缺失或为空时 `equals`/`not_equals` 均返回 `false`） |
| `render_template` | *(无)* | 渲染文本模板并保存到 `vars.<output>` |
| `send_email` | *(动态父作者需 `email:verified_author`)* | 通过 `email_outbox` 发送**通用单模板**邮件（`to` 支持字符串或最多 20 项数组、`dedupe_recipients` 数组默认 `true`、`subject`、`content`、`format: "text" \| "html"`），强制使用服务端 `SMTP_FROM`；每个收件人独立入队并自动重试去重 |
| `set_status` | *(无)* | 修改当前或同作用域目标提交的状态（使用乐观锁并记录事件） |
| `archive` | *(无)* | 归档目标提交 |
| `delete` | `submissions:delete` | 对当前提交执行软删除（绝不直接物理删除） |
| `http_request` | *(无)* | 向外部 HTTPS 服务发送 JSON 请求（支持自定义 `method`/`headers`/`body` 模板、响应 JSON 解析到 `<as>.json`、SSRF 防护与 HMAC 签名） |
| `signed_http_request` | *(无)* | 通用签名 HTTP：支持 `body_type: json\|form\|raw`（`form` 支持对象自动安全 JSON 序列化）、`query`、`generic_hmac` / `aliyun_rpc` signer，签名凭据仅允许 `env:RFORM_WEBHOOK_*`（支持 `<NAME>_FILE`）；仍受 SSRF 与主机白名单保护 |

### 通用单模板邮件安全约束

- `send_email` 不提供角色模板，只有唯一的通用模板字段：`to`（字符串或数组）、`dedupe_recipients`、`subject`、`content`、`format`（`text` 或 `html`）。
- **禁止覆写发件人**：发件人固定为服务端 `SMTP_FROM`，配置中包含 `from` 会被拒绝。
- **防滥用收件人限制**：`to`（最多 20 个）仅允许管理员预设的静态邮箱，或经 `read_parent_submission` 从数据库同表单且非 `new` 状态父记录提取的受信任变量（如 `{{parent.author_email}}`、`{{root.author_email}}`、`{{mention.author_email}}`），严禁引用 `{{submission.payload.*}}`、`{{env:...}}` 或任意普通模板变量。
- **自动去重与隐私日志**：数组模式默认开启 `dedupe_recipients: true`（trim + 小写去重），每个收件人独立写入 `email_outbox` 且 Webhook 重试时不会向同一收件人重复发送；执行日志仅记录 `recipient_count`、`skipped_count`、`deduped_count`、`outbox_ids`，绝不记录完整邮箱地址。
- **注入防护**：`subject` 与邮箱地址严格过滤 `\r`/`\n` 防头注入；当 `format: "html"` 时，所有模板变量插值自动执行 HTML 转义，并对最终内容做危险标签、协议与内联事件处理器检查。

### 使用 `http_request` 接入外部服务（如 OpenAI 兼容审核）

外部 LLM 审核或第三方通知不再需要硬编码类型，直接使用通用 `http_request` + `condition` + `set_status` 即可组合：

```json
[
  { "action_type": "read_submission", "config": { "as": "sub" } },
  {
    "action_type": "http_request",
    "config": {
      "url": "https://api.example.com/v1/chat/completions",
      "method": "POST",
      "headers": { "Authorization": "Bearer {{env:RFORM_WEBHOOK_API_KEY}}" },
      "body": {
        "model": "gpt-4o-mini",
        "messages": [
          { "role": "system", "content": "Return JSON: {\"decision\":\"approve|reject\"}" },
          { "role": "user", "content": "{{sub.payload.message}}" }
        ]
      },
      "as": "llm"
    }
  },
  {
    "action_type": "condition",
    "config": { "path": "llm.json.choices.0.message.content", "op": "contains", "value": "approve", "on_false": "stop" }
  },
  { "action_type": "set_status", "config": { "status": "approved" } }
]
```

> 引用环境变量密钥时，变量名**必须**以 `RFORM_WEBHOOK_` 开头（兼容历史 `RFORM_HOOK_`），并支持对应的 `*_FILE` 文件式密钥。系统密钥（如 `DATABASE_URL`、`SMTP_PASSWORD`）无法被引用。

---


### 使用 `signed_http_request` 调用需要请求签名的云 API

`signed_http_request` 是 `http_request` 的签名版本，不改变旧 action 的行为。

支持：

```text
body_type: json | form | raw
query: 额外 URL query 参数（禁止引用环境变量）
signing.type: generic_hmac | aliyun_rpc
credential: env:RFORM_WEBHOOK_NAME（支持宿主机通过 RFORM_WEBHOOK_NAME_FILE 挂载密钥文件）
```

通用 HMAC 示例：

```json
{
  "action_type": "signed_http_request",
  "config": {
    "url": "https://partner.example.com/hook",
    "method": "POST",
    "body_type": "json",
    "body": { "event": "{{event.type}}", "id": "{{submission.id}}" },
    "signing": {
      "type": "generic_hmac",
      "secret": "env:RFORM_WEBHOOK_PARTNER_HMAC_SECRET",
      "algorithm": "sha256",
      "header": "X-Signature",
      "timestamp_header": "X-Timestamp",
      "prefix": "sha256="
    },
    "as": "partner"
  }
}
```

阿里云 RPC 示例（`form` 字段支持嵌套对象，服务端自动做标准 JSON 序列化，避免用户评论中的引号或 JSON 注入绕过审核）：

```json
{
  "action_type": "signed_http_request",
  "config": {
    "url": "https://green-cip.cn-shanghai.aliyuncs.com",
    "method": "POST",
    "body_type": "form",
    "body": {
      "Service": "ugc_moderation_byllm_ec",
      "ServiceParameters": {
        "content": "{{sub.payload.content}}",
        "dataId": "{{sub.id}}"
      }
    },
    "signing": {
      "type": "aliyun_rpc",
      "action": "TextModerationPlus",
      "version": "2022-03-02",
      "access_key_id": "env:RFORM_WEBHOOK_ALIYUN_ACCESS_KEY_ID",
      "access_key_secret": "env:RFORM_WEBHOOK_ALIYUN_ACCESS_KEY_SECRET"
    },
    "as": "review"
  }
}
```

安全约束：

- 明文凭据与任意 `file:/path` 均会被拒绝，只接受 `env:RFORM_WEBHOOK_*`（宿主机可通过 `<NAME>_FILE` 安全挂载密钥文件）。
- `aliyun_rpc` 强制要求 `https`、根路径 `/` 与 `*.aliyuncs.com`，且禁止在 `query`/`body` 中覆写 `Action`/`Version`/`AccessKeyId`/`Signature*`/`Timestamp` 等保留参数。
- 仍受 `WEBHOOK_ALLOWED_HOSTS`、HTTPS/SSRF、DNS pinning 与响应大小限制。
- 签名/网络错误会剥离完整 URL Query，绝不记录 `AccessKeyId` / `secret` / `Signature` 原文。

## 6. 出站 HTTP 安全、HMAC 签名与防循环

### SSRF 与 DNS Rebinding 防护

- 默认仅允许 `https://` 且 443 端口；禁止 loopback、私网 IPv4/IPv6、IPv4 映射 IPv6、链路本地与 CGNAT 地址。
- 每次请求通过自定义 DNS 解析器固定已校验的公网 IP，并禁用自动重定向（防 302 跳转到内网）。
- 生产环境强烈建议配置主机白名单：`WEBHOOK_ALLOWED_HOSTS=api.example.com,hooks.example.com`。
- 仅本地开发测试时可显式开启 `WEBHOOK_ALLOW_INSECURE=true`。

### HMAC-SHA256 签名与密钥轮换

配置了签名密钥（`secret`）的 Webhook 在发送 `http_request` 时会自动附加以下请求头：

| Header | 说明 |
| --- | --- |
| `X-RForm-Timestamp` | Unix 秒级时间戳 |
| `X-RForm-Event-Id` | 触发事件 ID |
| `X-RForm-Event-Type` | 触发事件类型 |
| `X-RForm-Delivery-Id` | 投递记录 ID |
| `Idempotency-Key` | 幂等键（同一 `(event_id, endpoint_id)` 唯一） |
| `X-RForm-Signature` | `sha256=<hex(HMAC_SHA256(secret, "{timestamp}.{raw_body}"))>` |
| `X-RForm-Signature-Previous` | 密钥轮换后 24 小时宽限期内同时附带旧密钥签名 |

接收端验签伪代码：

```text
1. 校验 |now - int(X-RForm-Timestamp)| <= 300s（防重放）
2. expected = "sha256=" + hex(HMAC_SHA256(your_secret, timestamp + "." + raw_body))
3. 使用常量时间比较比对 X-RForm-Signature（密钥轮换期也可比对 X-RForm-Signature-Previous）
```

管理端可通过 `POST /api/admin/webhooks/{id}/rotate-secret` 生成新密钥；新密钥仅在创建/轮换响应中显示一次，旧密钥自动进入 24 小时宽限期。

### 防循环与熔断机制

1. **禁止自触发（默认）**：`allow_self_events = false`，由某 Webhook 写回状态/归档/删除产生的新事件，默认不会再次投递回同一个 Webhook Endpoint。
2. **链路深度上限**：每个事件携带 `chain_depth`，超出 `WEBHOOK_MAX_CHAIN_DEPTH`（默认 `5`）后停止派发并记录告警。
3. **唯一幂等键**：`webhook_deliveries.idempotency_key` 唯一约束保证多副本下同一事件不会对同一 Endpoint 重复执行。
4. **人工熔断**：支持对异常 Endpoint 一键熔断（`POST /api/admin/webhooks/{id}/circuit-break`）以及查看步骤级执行日志与人工重试（`POST /api/admin/webhook-deliveries/{id}/retry`）。

---

## 7. 环境变量一览

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `WEBHOOK_ALLOWED_HOSTS` | *(空)* | 推荐生产配置；逗号分隔允许的目标主机（支持 `host:port`），兼容 `HOOK_ALLOWED_HOSTS` |
| `WEBHOOK_ALLOW_INSECURE` | `false` | 仅本地测试允许明文 HTTP 与非 443 端口（兼容 `HOOK_ALLOW_INSECURE`） |
| `WEBHOOK_MAX_CHAIN_DEPTH` | `5` | Webhook 连锁事件最大深度 |
| `WEBHOOK_DELIVERY_RETENTION_DAYS` | `30` | 已完成/失败投递记录与历史事件保留天数（`0` 关闭） |
| `DELETED_SUBMISSION_GRACE_DAYS` | `30` | 软删除提交自动彻底清理宽限天数（`0` 关闭） |
| `RFORM_WEBHOOK_<NAME>` / `*_FILE` | *(无)* | Webhook 外部请求可用密钥（兼容 `RFORM_HOOK_*`） |
| `ADMIN_LOGIN_CAP_ENABLED` | *(空 / false)* | 管理员登录 Cap 开关；显式设为 `false` 时始终强制关闭（用于紧急恢复） |

---

## 8. 同步前置 Hook（`before_submission_create`）、HTML 净化与通用认证

除上述入库后的异步事件 Hook（`phase = "event"`，保持并行）外，`rform` 支持在提交入库（`INSERT`）之前执行同步前置 Hook 阶段：`phase = "before_submission_create"`。

### 8.1 执行规则

- **严格串行（同一提交）**：按 `position ASC, created_at ASC, id ASC` 依次执行，每个 Hook 对草稿的 `set_field` / `sanitize` 修改会传递给下一个前置 Hook，最终进入一次完整的 Schema 校验与强制 HTML 净化后才写入数据库。
- **跨提交并发**：无全局锁，不同提交之间并发执行。
- **零副作用拒绝**：任一前置 Hook 触发 `reject` 后立即终止后续 Hook 并返回客户端错误（状态码受限于 `400 / 403 / 409 / 422`），不写入 `submissions`、`submission_events`、`webhook_deliveries`、`form_counters` 或 `email_outbox`。
- **超时与失败语义**：单个前置 Hook 超时上限 5s、整条链总预算 8s；默认 **fail-closed**（超时或 HTTP 失败拒绝提交），可在表单设置中按需开启 `pre_hook_fail_open: true`（即使开启，显式 `reject` 与越权 `set_field` 仍强制拒绝）。
- **审计记录**：执行结果写入 `pre_hook_runs`（记录 `form_id`、`submission_draft_hash`、`hook_id`、`position`、`status`、`error`、`duration_ms`），**绝不记录完整 payload**。

### 8.2 阶段动作隔离

- `before_submission_create` 仅允许：`read_payload`、`read_parent_submission`、`query_submissions`、`condition`、`sanitize`、`set_field`、`http_request`、`signed_http_request`、`reject`（禁止 `send_email`、`set_status`、`archive`、`delete`）。
- `event` 阶段仍保持异步并行，禁止使用 `read_payload`、`reject`、`set_field`、`sanitize`。
- 所有声明为 `html` 类型或配置了 `sanitize_profile` 的字段，在 `INSERT` 前由服务端基于 `ammonia` 强制执行白名单 HTML 净化（禁止 `script`/`style`/`iframe`/`object`/`svg`/`math`、`on*` 属性、`javascript:` 协议，外链自动附加 `noopener noreferrer nofollow`）。

### 8.3 只读认证上下文与短期提交管理员凭证（`rform_sub_*`）

- 前置 Hook 可只读读取后端认证上下文 `auth.is_admin` 与 `auth.admin_id`（绝不来自 payload；如昵称检查只是普通字段 `condition` + `auth.is_admin == false` -> `reject` 组合）。
- 管理员可在后台「账号与安全」签发绑定单个表单或表单组的短期提交凭证（`rform_sub_*`，有效期 `60s ~ 86400s`，仅存 SHA-256 哈希，可吊销），用于 `POST /api/forms/{slug}/submit` 的 `Authorization: Bearer ...` 鉴权与写入 `admin_only` 字段；该凭证**不可**访问 `/api/admin/*` 管理接口。

### 8.4 管理员登录 Cap 保护与紧急恢复

- `GET /api/admin/login-config` 返回当前登录 Cap 开关与 sitekey；开启后 `POST /api/admin/login` 严格**先验证 Cap 再校验密码**（失败返回 `403 { ok: false, code: "captcha_failed", need_captcha: true, error: "需要验证码" }`，不泄露账号/密码正确性）。
- 紧急恢复：若因 Cap 服务端配置或网络异常导致无法登录，可任选其一关闭：
  1. 设置环境变量 `ADMIN_LOGIN_CAP_ENABLED=false` 并重启服务；
  2. 运行 CLI 命令：`rform-cli disable-login-cap`。
