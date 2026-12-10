# 服务端升级指南（Server Upgrade Guide）

本文档说明如何将运行中的 `rform` 生产实例平滑升级到当前版本。本次更新包含多项安全加固、数据保留策略与后台功能增强，其中有几项**必须同步调整的环境变量、Nginx 与 Docker Compose 配置**。

---

## 一、升级前检查与备份（必做）

> 备份必须放在仓库之外，避免误提交或被打包进构建上下文。以下命令使用
> `$HOME/rform-backups`（权限 `0700`），备份文件权限 `0600`。

1. **备份 PostgreSQL 数据库**：

```bash
umask 077
BACKUP_DIR="$HOME/rform-backups"
install -d -m 0700 "$BACKUP_DIR"
docker compose exec -T db pg_dump -U rform -d rform \
  > "$BACKUP_DIR/rform-$(date +%Y%m%d-%H%M%S).sql"
chmod 600 "$BACKUP_DIR"/*.sql
```

2. **备份当前部署配置（同样放到仓库外）**：

```bash
BACKUP_DIR="$HOME/rform-backups"
cp .env "$BACKUP_DIR/.env.bak"
cp docker-compose.yml "$BACKUP_DIR/docker-compose.yml.bak"
sudo cp -a /etc/nginx/snippets/rform-*.conf "$BACKUP_DIR"/ 2>/dev/null || true
chmod 600 "$BACKUP_DIR/.env.bak" "$BACKUP_DIR/docker-compose.yml.bak"
```

3. **确认敏感目录不会被提交**：

   - 仓库 `.gitignore` 现已包含 `backups/` 与 `secrets/`。
   - 不要把备份、`secrets/`、`hooks.env` 或 `.env` 放进仓库目录。

4. **检查现有表单 Schema**：
   - 新版本要求 `select` 类型字段**必须至少配置 1 个选项**，且字段名只能包含字母、数字、下划线和连字符（不能使用 `cap_token` / `_csrf` / `field_count`）。
   - 如果旧表单存在未填选项的 `select` 字段或带特殊字符的字段名，请先在旧版后台修正。

---

## 二、重要变更与必需配置调整

### 1. 必须配置 `CORS_ALLOW_ORIGINS`

生产环境不再硬编码个人域名与 `http://localhost:4321`，且 CORS 仅对 `/api/forms/{slug}/submit` 生效。请在 `.env` 中显式配置允许跨域提交的前端域名（英文逗号分隔）：

```env
CORS_ALLOW_ORIGINS=https://www.example.com,https://blog.example.com
```

> 若未设置，生产环境下跨站浏览器提交将被 CORS 拒绝（fail-closed）。

### 2. 反代与 IP 信任配置（`TRUST_PROXY`，语义已修正）

新版本中应用**只有在 `TRUST_PROXY=true` 时**才读取 `X-Forwarded-For` / `X-Real-IP`（客户端 IP 来源切换为 `connect_info`）。这修复了此前可能被伪造源 IP、绕过按 IP 限流的问题。

```env
# 仅当 nginx 是唯一入口且会覆写（而非追加）X-Forwarded-For 时设为 true
TRUST_PROXY=true
```

- 标准生产拓扑（nginx 反代）：`TRUST_PROXY=true`。
- 直接暴露 rform（本地开发、无 nginx）：必须为 `false`。
- 同时确保 Nginx 按 `deploy/nginx/rform-proxy-headers.conf` **覆写** `X-Forwarded-For` 为 `$remote_addr`。

### 3. Docker Compose 变更（必须调整 `.env`）

`docker-compose.yml` 现在要求显式配置，不再有 sqlite 默认值或可变镜像标签：

```env
# 必须是不可变标签或 digest，禁止 :latest
RFORM_IMAGE=ghcr.io/ordchaos/rform:v0.1.0
# 必须是 PostgreSQL URL（密码中的 @:/#? 需百分号编码）
DATABASE_URL=postgres://rform:...@db:5432/rform
```

其他变化：

- 需要 **Docker Compose >= 2.24**（`env_file.required` 可选挂载 `hooks.env`）。
- 应用容器增加了资源上限（默认 `512m` 内存 / `1.0` CPU / 256 pids、只读根文件系统、64m `/tmp` tmpfs、30s 优雅停止）；数据库为 `1g` / `2.0` CPU / `256mb shm`、60s 优雅停止，并丢弃全部 capabilities 后只加回必要项。
- 新增 `edge` 与 `internal: true` 的 `db_net` 网络；数据库不再与应用共享外部网络。
- 日志驱动限制为 `json-file`，`10m` x 3，避免磁盘被日志占满。
- `expose` 已移除；应用仍只发布到 `127.0.0.1:8090`。

### 4. 文件式密钥（`*_FILE`）与可选的 Docker secrets

除原有的 `ADMIN_PASSWORD_FILE` 外，新版本支持：

```text
DATABASE_URL_FILE        文件内容为完整的 postgres:// URL（优先于 DATABASE_URL）
CAP_SECRET_FILE          Cap siteverify secret
SMTP_PASSWORD_FILE       SMTP 密码
POSTGRES_PASSWORD_FILE   PostgreSQL 容器初始化密码（Docker secrets）
RFORM_HOOK_<NAME>_FILE   Hook 密钥（例如 RFORM_HOOK_LLM_API_KEY_FILE）
```

- `ADMIN_PASSWORD_FILE`、`CAP_SECRET_FILE`、`SMTP_PASSWORD_FILE`、`DATABASE_URL_FILE` 与 `RFORM_HOOK_*_FILE` 在启动时优先于同名明文环境变量；未设置或为空表示不启用。
- 设置 `DATABASE_URL_FILE` 后无需再设置 `DATABASE_URL`；`deploy/compose-secrets.yml` 会同时把 `DATABASE_URL` 置空以兼容 Compose 插值。
- 推荐用文件式密钥替代长期驻留的明文环境变量。
- 可选的 `deploy/compose-secrets.yml` 演示了 Docker secrets（`DATABASE_URL_FILE` / `ADMIN_PASSWORD_FILE` / `POSTGRES_PASSWORD_FILE`）。它不会被默认加载；启用方式：

```bash
install -d -m 0700 secrets
# 创建 secrets/db_password、secrets/database_url、secrets/admin_password
chmod 600 secrets/*
docker compose -f docker-compose.yml -f deploy/compose-secrets.yml up -d
```

> 注意：Compose 会先插值 `docker-compose.yml` 再合并 override，因此即使使用文件式 URL，`.env` 中仍需保留一个非空的 `DATABASE_URL` 占位值（例如 `postgres://rform@db:5432/rform`）。override 会再把它置空，让应用改用 `DATABASE_URL_FILE`。

- `secrets/` 已被 `.gitignore` 忽略，权限必须为 `0700`（文件 `0600`）。
- 注意：`POSTGRES_PASSWORD` 会同时被 Compose/PostgreSQL 使用，并嵌入传给应用的 `DATABASE_URL`；它并非“只存在于数据库容器”。请使用独立数据库密码，并优先改用文件式密钥。

### 5. 建议清理 `.env` 中的 `ADMIN_PASSWORD`

管理员账号创建完成后，新版本不再强制要求 `ADMIN_PASSWORD` 环境变量：
- 升级验证通过后，建议从 `.env` 中**删除 `ADMIN_PASSWORD`**（避免明文密码长期驻留容器环境变量）。
- 后续修改密码请直接登录后台进入 **账号与安全（`/admin/account`）**。
- 新版本首次引导密码最低长度提升为 **12 位**，并拒绝生产环境使用示例密码。
- 更推荐使用 `ADMIN_PASSWORD_FILE` 或 `deploy/compose-secrets.yml`。

### 6. PostgreSQL 18 数据卷路径变更注意（关键）

`docker-compose.yml` 已将 `postgres:18-alpine` 的挂载点修正为官方 18+ 标准路径 `/var/lib/postgresql`（旧版误写为 `/var/lib/postgresql/data`）。

- **全新部署**：直接使用新版 `docker-compose.yml` 即可。
- **已有数据卷的存量服务器**：**切勿直接修改 `volumes` 路径后重启**，否则可能导致 Postgres 启动报错或挂载出空库。请按以下方式之一处理：
  - **方式 A（推荐，彻底迁移到 PG 18 标准卷布局）**：
    1. 使用旧版配置确保已通过 `pg_dump` 导出完整 SQL 备份（见第一节）；
    2. 停止服务：`docker compose down`；
    3. 更新 `docker-compose.yml` 后，新建独立卷（例如改卷名为 `rform_db_v18`，保留旧 `rform_db` 卷作为冷备）；
    4. 仅启动数据库并导入备份：
       ```bash
       BACKUP_DIR="$HOME/rform-backups"
       docker compose up -d db
       # 等待 healthy
       docker compose exec -T db psql -U rform -d rform < "$BACKUP_DIR/rform-YYYYMMDD-HHMMSS.sql"
       ```
    5. 再启动应用：`docker compose up -d app`。
  - **方式 B（暂不迁卷，维持现有数据库容器运行）**：
    - 如果你使用外部独立 PostgreSQL（通过 `DATABASE_URL` 连接），可完全忽略 Compose 内的 `db` 卷变更。

### 7. 行为变更

- **管理端升级为纯静态 SPA + `/api/admin/*` 动态 JSON API**：
  - 后台页面（`/admin/*`）与带内容哈希的静态资源（`/assets/*`，带 `Cache-Control: public, max-age=31536000, immutable`）完全无 Cookie，可直接在 Nginx / CDN 边缘缓存。
  - **Session Cookie 作用域收紧为 `Path=/api/admin`**：登录与登出时会自动清理旧版 `Path=/` 与 `Path=/admin` Cookie；升级后已登录管理员重新登录一次即可。
  - 若自行编译（非 Docker 镜像），请先在 `web/` 目录执行 `npm ci && npm run build` 生成 `web/dist`（可通过 `ADMIN_STATIC_DIR` 指定路径，默认 `web/dist`）。
- **公开提交接口严格白名单**：未在表单 schema 定义的多余字段会被丢弃；非 `checkbox` 字段传入非字符串 JSON 值会返回 `400` 及结构化错误（含 `code`、`field`、`error`）。
- **Cap 验证地址强制 HTTPS**：启用 `CAP_ENABLED=true` 时，`CAP_VERIFY_URL` 必须以 `https://` 开头。
- **CSP 移除 `style-src 'unsafe-inline'`**：样式与脚本全部打包为静态文件并由 `/assets/` 提供，确保 Nginx 已按新版片段放行 `/assets/`。

### 8. 新增数据保留与登录限流变量

```env
# 已发送邮件队列记录保留天数；0 关闭清理
OUTBOX_RETENTION_DAYS=30
# 审计日志保留天数；0 关闭清理
AUDIT_RETENTION_DAYS=180
# 提交数据保留天数；0 表示永久保留（默认，保守）
SUBMISSION_RETENTION_DAYS=0
# 全局登录尝试上限（所有 IP 合计，每分钟）
LOGIN_GLOBAL_PER_MIN=300
```

> 若启用 `SUBMISSION_RETENTION_DAYS`，请确认备份策略覆盖所需保留期；到期删除不可恢复。

### 9. 公开结果 API：改为“逐字段选择公开”（重要）

`GET /api/forms/{slug}/results` 仍由表单级 `public_results` 开关控制，但**匿名响应现在要求每个字段显式配置 `"public": true`**：

- 旧行为：启用 `public_results` 后，所有非 `admin_only` 字段都会被匿名返回。
- 新行为：只有 `"public": true` 的字段才会进入匿名响应；未标记的字段（包括以前默认暴露的字段）**不再返回**。
- 状态仍按 `"public": true` 过滤；管理员 API Token 需要 `results:admin_fields` scope 才能看到 `admin_only` 字段。

升级后请在后台表单编辑器中逐字段确认公开范围，重新保存表单。这是有意的 fail-closed 变更，避免历史表单在升级后意外继续暴露字段。

### 10. 异步 Hook 与 Challenge Provider 升级注意

- **数据库迁移**：本次包含新增迁移 `m20261208_000005_submission_hooks`（为 `submissions` 新增 `hook_status` 列默认 `'none'`，并创建 `hook_jobs` 表），应用启动时会自动执行，不影响存量提交数据。
- **Hook 密钥隔离（重要）**：Hook 配置中的 `secret_ref` / `api_key_ref` **必须以 `RFORM_HOOK_` 开头**（例如 `RFORM_HOOK_LLM_API_KEY`）。在 Docker Compose 部署中，请将 `RFORM_HOOK_*`（含 `RFORM_HOOK_*_FILE`）写入独立的 `./hooks.env` 文件（`chmod 600 hooks.env`），不再整份挂载 `.env`。
- **Hook 主机白名单与保留期**：建议在 `.env` 配置 `HOOK_ALLOWED_HOSTS=api.example.com`，可选配置 `HOOK_JOB_RETENTION_DAYS=30`。
- **LLM Hook 自动放行默认关闭（行为变更）**：`openai_compatible` Hook 即使返回 `approve`，也会被降级为 `needs_review` 并等待人工审核；如需恢复自动放行，请在 Hook 配置中显式添加 `"auto_approve": true`。这是为了降低 Prompt Injection 诱导自动放行并触发通知邮件的风险。
- **Cap Sitekey**：公开元数据接口 `GET /api/forms/{slug}` 支持通过 `CAP_SITEKEY` 显式指定 sitekey（未设时会从 `CAP_VERIFY_URL` 的 `.../siteverify` 前一段自动提取）。

### 11. 自定义状态、公开结果 API 与外部 API Token 注意事项

- **数据库迁移**：新增迁移 `m20261208_000006_admin_api_tokens`（创建 `admin_api_tokens` 表与索引）以及 `m20261209_000007_retention`（会话过期、提交创建时间、表单+状态查询索引），应用启动时自动执行，不影响存量表单与提交数据。
- **数据保留策略**：新增 `AUDIT_RETENTION_DAYS`（默认 180，`0` 关闭）、`SUBMISSION_RETENTION_DAYS`（默认 `0` 永久保留）与 `LOGIN_GLOBAL_PER_MIN`（默认 300），由后台维护任务每小时执行一次。
- **公开结果接口安全**：`GET /api/forms/{slug}/results` 默认关闭（每表单显式勾选 `public_results` 后启用），响应自带 `Cache-Control: no-store` 与 `Vary: Authorization`，匿名调用仅返回勾选为「公开可见」的状态及 `"public": true` 的非 `admin_only` 字段。
- **外部 API Token**：仅在 **账号与安全（`/admin/account`）** 创建时显示一次明文（`rform_pat_*`）；修改管理员密码仅吊销浏览器会话，不会自动吊销外部 API Token，如发生泄露请手动吊销。
- **管理端 API 限流**：nginx 对 `/api/admin/`（含导出、批量操作）按 IP 限制为 `120r/m`、burst 40，并有连接数限制；应用另有按管理员的导出/批量限流。

---

### 12. 表单组、模板与提交追溯（新增）

- **数据库迁移**：新增迁移 `m20261209_000008_form_groups`（`form_groups`、`form_group_template_versions` 表；为 `forms` 增加 `group_id/form_key/template_version/archived_at`；为 `submissions` 增加 `group_id/submitter_hash/status_updated_at` 及索引）以及 `m20261209_000009_form_group_apply_jobs`（后台模板应用任务表）、`m20261209_000010_apply_job_retry`（任务重试字段）、`m20261209_000011_group_inbox_indexes`（组收件箱/表单提交索引）、`m20261209_000012_form_counters`（表单提交/待审计数及回填）、`m20261209_000013_active_apply_job_unique`（同组进行中模板任务部分唯一索引 + 待复核提交部分索引）与 `m20261209_000014_form_group_apply_index`（模板应用 keyset 索引）。应用启动时自动执行，现有表单 `group_id` 为空、行为不变。
- **表单组模型**：一个表单组固定一个模板；模板字段必须显式标记 `sync: "follow"`（模板更新同步到已有表单，移除的 `follow` 字段同步移除）或 `sync: "seedonce"`（创建时复制后冻结）；组级 settings（状态/Hook/Cap/通知/公开结果）恒随模板更新。
- **按模板创建表单**：`POST /api/admin/form-groups/{id}/forms`，请求体 `{ "id": "<form_key>", "name": "...", "slug": "..." }`；`(group_id, form_key)` 幂等，重复调用返回已有表单。批量接口最多 100/次。
- **大组模板应用**：超过 100 个表单时，`PUT .../template` 返回 202 与后台 job（`mode: "async"`），由 worker 先分批校验再发布版本并分批应用；进度查询 `GET .../template/jobs/{job_id}`，瞬态失败最多自动重试 3 次（30s/60s 退避），确定性校验错误直接失败不空转；也可在管理端手动重试（`POST .../template/jobs/{job_id}/retry`）；完成/失败任务保留 30 天。
- **升级清理**：`000013` 会先把同组旧的重复 `pending/running` job 标记为 `failed`（保留最新一条），再创建部分唯一索引；`000014` 增加 `(group_id, id)` 索引，避免大组模板应用 keyset 扫描排序。
- **模板应用互斥**：模板应用进行中（pending/running）拒绝新建组内表单；重试历史 job 时校验目标版本实际保存的模板，模板不一致返回 409，不会把旧 template/settings 覆盖到新版本。
- **派生字段防泄露**：`digest: none` 的公开派生字段必须引用公开源字段；否则 schema 校验失败，避免把 `public:false` 的原始值复制到匿名结果。
- **组内表单不可单独改 schema/settings**：`PUT /api/admin/forms/{id}` 对 `group_id` 非空的表单返回 400；请通过表单组模板修改。
- **提交追溯**：客户端可生成 32 字节随机 token，提交时带 `X-Submitter-Token`（格式非法时提交返回 400）；服务端只存 SHA-256（`submissions.submitter_hash`）。`GET /api/forms/{slug}/submissions/mine` 用同一 header 返回本人提交（含 pending/rejected），无 token 返回空列表。token 丢失即失去追溯。
- **派生字段**：模板字段可配置 `"derived": {"from":"email","digest":"md5","encoding":"hex","normalize":"email"}`；服务端在公开结果、提交详情与 CSV 导出中实时计算，客户端不能提交派生字段，公开 schema 与接入代码片段会自动隐藏派生字段。支持 `digest: none|md5|sha256`、`encoding: none|hex|base32|base64`。
- **组收件箱分页**：支持 `?cursor=<next_cursor>` 的 keyset 分页（按 `created_at,id` 倒序），避免深页 `OFFSET` 与重复 `COUNT(*)`；支持搜索提交内容、ID、IP 与备注。
- **表单计数**：`forms.submission_count/pending_count/last_submission_at` 为冗余计数，提交、状态变更、删除、Hook 审核和保留期清理都会维护；`FORM_COUNTER_RECONCILE_HOURS`（默认 24，0 关闭）定期分批对账，`POST /api/admin/forms/{id}/reconcile-counters` 可手动修复单个表单。
- **表单列表分页**：组内表单列表同样支持 `?cursor=<next_cursor>` keyset 分页；模板任务历史可通过 `GET .../template/jobs?page=` 查看（20 条/页）。
- **管理端表单列表**：`GET /api/admin/forms?page=&q=&include_grouped=` 每页 50 条，返回 `pagination` 与全量汇总 `summary`（提交/未读/待复核），不再一次加载全部表单。
- **置顶**：使用自定义公开状态 `pinned`（与 `approved` 分开查询），不是 payload 字段；取消置顶需把状态改回 `approved`。
- 管理端新增“表单组”页面（模板编辑、预览/应用、表单创建/批量创建、组收件箱）。

### 13. 性能优化、多副本队列租约与容器精简（新增）

- **数据库迁移**：新增迁移 `m20261209_000015_audit_indexes`，为 `email_outbox`、`hook_jobs`、`forms` 与 `sessions` 补充 6 个高频查询/清理索引，启动时自动执行。
- **内置健康检查（容器移除 `curl`）**：运行镜像不再安装 `curl`，`Dockerfile` 与 `docker-compose.yml` 均切换为内置子命令 `["/usr/local/bin/rform-cli", "healthcheck"]`（直接通过 TCP 探测 `127.0.0.1:${PORT:-5150}/_health`）。若你在自定义 Compose/K8s 清单中覆写了 `healthcheck`，请同步更新。
- **多副本安全队列租约**：`hook_jobs`（`running` 状态，90s 租约）与 `email_outbox`（`sending` 状态，60s 租约）以及表单组模板任务现使用数据库原子认领与租约 fenced 更新，多副本共享同一 PostgreSQL 时不会重复触发 Webhook/LLM/邮件；单副本部署零额外配置。
- **数据保留补齐**：后台每小时维护任务现在会按 `OUTBOX_RETENTION_DAYS` 同时清理已过期 `sent` 与 `failed` 邮件队列记录，并清理吊销或过期超过 90 天的历史 `admin_api_tokens` 记录。

### 14. 可选 Redis / Valkey 缓存与游标分页（新增）

- **Docker Compose 新增 `redis`（Valkey 9）服务**：`docker-compose.yml` 新增仅挂在内网 `db_net` 的 `valkey/valkey:9-alpine` 容器（只读根文件系统、`64mb` `allkeys-lru`、关闭持久化），用于缓存匿名公开结果首页（前 3 页、`limit` 为 `10`/`20`/`50`、15s TTL）。认证响应、管理员字段、提交详情与导出永不入缓存。
- **不部署 Redis/Valkey 的平滑升级**：若存量部署暂不引入 Redis/Valkey，可在 `.env` 中设置 `CACHE_ENABLED=false` 或 `REDIS_URL=""`，应用启动时会自动回退到 `Null` 驱动；即使运行中 Redis 临时不可达，客户端也带有 `150ms` 超时与 `10s` 熔断降级，不会拖慢业务请求。
- **配置与限制**：新增 `CACHE_ENABLED`（默认 `true`）、`REDIS_URL`（或 `REDIS_URL_FILE`）与 `REDIS_POOL_SIZE`（默认 `16`）。请使用独立 Redis DB（勿与 Cap 共用）；当前 `redis` 客户端未启用 TLS，仅适用于内网 `redis://` 连接。
- **游标分页**：公开 `results`、`mine` 及管理端全部列表接口现均兼容 `?cursor=<next_cursor>` 游标翻页并返回 `next_cursor` 与 `has_more`（游标模式下 `pagination` 为 `null`），原有 `page` 分页保持不变。

### 15. 事件驱动 Webhook 管道、状态读权限与两阶段生命周期（重大架构升级）

本版本正式移除旧版「审核 Hook（`hook_status` / `hook_jobs` / `openai_compatible`）」与「表单内置自动邮件通知（`notify_emails`）」，升级为「单一状态模型 + 事务性事件 Outbox + 内部 Webhook 自动化管道 + 归档/软删除/彻底删除两阶段生命周期」。详见 [WEBHOOKS.md](WEBHOOKS.md)。

- **破坏性变更与自动无损迁移（`m20261210_000016_webhooks_and_lifecycle`）**：
  - **升级前务必做好数据库完整备份！** 本迁移会删除 `hook_jobs` 表与 `submissions.hook_status` 列，并新增 `submissions.deleted_at`、`submissions.version` 以及 `submission_events`、`webhook_endpoints`、`webhook_actions`、`webhook_deliveries`、`webhook_templates` 五张表。
  - **自动历史数据转换**：
    - `submissions.hook_status` 会在删列前按表单旧的 `hook_on_approve_status` / `hook_on_reject_status` 映射回填到业务状态 `submissions.status`；
    - 表单 `settings.hooks` 中的 `http_json` 与 `openai_compatible` 会自动转换为对应表单的 `webhook_endpoints` + `http_request` 动作；
    - 表单 `settings.notify_emails` 会自动转换为对应表单的 `send_email` Webhook；
    - 状态配置中的旧 `"public": true` 会自动升级为 `public_read / author_read / admin_read / webhook_read` 四维读权限。
- **管理端与 API 变更**：
  - 移除 `/admin/hooks` 与 `/api/admin/hooks*`、`/api/admin/submissions/{id}/hook`，新增 `/admin/webhooks` 与 `/api/admin/webhooks*`、`/api/admin/webhook-templates`、`/api/admin/webhook-deliveries*`、`/api/admin/events`。
  - 删除提交改为两阶段：`DELETE /api/admin/submissions/{id}` 执行软删除（进入回收站 `?deleted_only=true`，支持 `POST .../restore` 恢复）；物理删除必须显式调用 `DELETE /api/admin/submissions/{id}/purge?confirm=true`（或等待宽限期自动清理）。
  - 表单与提交新增归档接口：`POST /api/admin/forms/{id}/archive`、`POST /api/admin/submissions/{id}/archive`；表单组删除 `DELETE /api/admin/form-groups/{id}` 默认归档，仅 `?purge=true&confirm=true` 才级联彻底删除。
- **新增 / 变更环境变量**：
  - `WEBHOOK_ALLOWED_HOSTS`（兼容 `HOOK_ALLOWED_HOSTS`）、`WEBHOOK_ALLOW_INSECURE`（兼容 `HOOK_ALLOW_INSECURE`）、`WEBHOOK_MAX_CHAIN_DEPTH`（默认 `5`）、`WEBHOOK_DELIVERY_RETENTION_DAYS`（默认 `30`）、`DELETED_SUBMISSION_GRACE_DAYS`（默认 `30`）。
  - Webhook 密钥环境变量前缀升级为 `RFORM_WEBHOOK_*`（继续兼容历史 `RFORM_HOOK_*` 及 `*_FILE` 变体），Docker Compose 同时支持挂载 `./webhooks.env` 与 `./hooks.env`。
  - 邮件发件人固定为 `SMTP_FROM`，移除 `NOTIFY_EMAIL` 内置通知语义，改由 Webhook `send_email` 动作配置收件人与通用模板内容。

## 三、Nginx 配置升级

将仓库 `deploy/nginx/` 下的最新片段同步到服务器：

```bash
sudo cp deploy/nginx/rform-limits.conf /etc/nginx/conf.d/rform-limits.conf
sudo cp deploy/nginx/rform-locations.conf /etc/nginx/snippets/rform-locations.conf
sudo cp deploy/nginx/rform-proxy-headers.conf /etc/nginx/snippets/rform-proxy-headers.conf
sudo cp deploy/nginx/rform-security-headers.conf /etc/nginx/snippets/rform-security-headers.conf
sudo cp deploy/nginx/rform-tls.conf /etc/nginx/sites-available/rform.conf   # 或 origin 版本
```

> 必须同时复制 `rform-security-headers.conf`：`rform-tls.conf`、`rform-origin.conf` 与 `rform-locations.conf` 都会 include 它；缺少时 `nginx -t` 会失败（有意 fail-closed）。

> 需要 **nginx >= 1.25.1**（`http2 on;` 指令；旧版本请改用 `listen 443 ssl http2;`）。

本轮 Nginx 主要修复与调整：

1. `Retry-After: 60` 改为仅在 `429` 响应返回（不再污染 200/303 响应）。
2. 登录限流路径更新为 `location = /api/admin/login`（仅限流登录接口，不再影响静态 `/admin/login` 页面）；`/assets/` 与 `/favicon.svg` 绕过请求限流并可直接挂 CDN 长缓存。
3. `/_health` 改为精确匹配并同时允许 `127.0.0.1` 与 `::1`。
4. **`X-Forwarded-Proto` 不再依赖 `map $http_x_forwarded_proto`**，改为 `proxy_set_header X-Forwarded-Proto $scheme;`。应用仅在 `TRUST_PROXY=true` 时读取转发头。
5. 新增 admin 限流 zone（`rform_admin`，`120r/m`、burst 40）；仅 `/api/admin/form-groups` 与 `/api/admin/form-groups/` 放宽到 `client_max_body_size 128k`，其余 `/api/admin/` 保持 64k。新增 `location ^~ /api/form-groups/` 独立公开查询限流（`rform_group_lookup`，120r/m，须同步更新 `rform-limits.conf`）；`/assets/` 增加连接数限制。
6. 新增 `default_server`：未知 Host / SNI 在 HTTP 返回 `444`，HTTPS 使用 `ssl_reject_handshake on;`；正式 server 内还有 `if ($host != <你的域名>) { return 444; }` 占位保护。**复制后必须替换 `forms.example.com`**。
7. TLS 增加 `ssl_session_tickets off;`、ECDHE cipher 列表、`ssl_prefer_server_ciphers off;`、OCSP stapling（需要配置 resolver）。安全响应头改为由 **nginx 单一输出**：`rform-proxy-headers.conf` 隐藏上游同名头，`rform-security-headers.conf` 统一添加 HSTS / nosniff / frame-options / referrer-policy；若你把 `rform-locations.conf` 放进自定义 `server{}`，请自行 include `rform-security-headers.conf`。
8. 若使用 ESA/CDN，`rform-origin.conf` **强制包含** `/etc/nginx/snippets/rform-esa-realip.conf`，并保留 `deny all;` 作为默认：必须先复制 `esa-realip.conf.example`、填入真实 ESA 网段并添加 `allow`，否则回源被拒绝（有意的 fail-closed）。请将回源升级为 **HTTPS**。
9. `rform-tls.conf` 与 `rform-origin.conf` 为静态资源（`text/css`、`application/javascript`、`image/svg+xml`，不含 HTML/JSON 以避免 BREACH）启用 `gzip`；`rform-locations.conf` 为提交导出接口关闭 `proxy_buffering` 并设置 `proxy_read_timeout 60s`，为 `/api/admin/form-groups/` 设置 `proxy_read_timeout 30s`。

校验并热重载 Nginx：

```bash
sudo nginx -t && sudo systemctl reload nginx
```

---

## 四、执行应用升级

```bash
# 1. 按第二节更新 .env（RFORM_IMAGE 固定标签/digest、DATABASE_URL、TRUST_PROXY、
#    新增保留期变量等），并确认权限：
chmod 600 .env

# 2. 拉取固定镜像（或本地构建）
docker compose pull app

# 3. 重建并启动容器（启动时会自动运行数据库迁移；000016 会删除旧 `hook_jobs` 表与 `submissions.hook_status` 列，请务必先完成第一节备份）
docker compose up -d app

# 4. 查看启动日志确认无报错
docker compose logs -f --tail=100 app
```

如使用文件式密钥：

```bash
# a) ADMIN_PASSWORD_FILE / CAP_SECRET_FILE / SMTP_PASSWORD_FILE / RFORM_HOOK_*_FILE
#    可直接写入 .env 或 hooks.env（文件需可被容器内 uid 10001 读取）
# b) DATABASE_URL_FILE / POSTGRES_PASSWORD_FILE 请配合可选 override 使用
docker compose -f docker-compose.yml -f deploy/compose-secrets.yml up -d
```

---

## 五、升级后验收清单

请依次检查以下项目：

```bash
# 1. 容器与健康检查
docker compose ps
curl -fsS http://127.0.0.1:8090/_health

# 2. 安全响应头与静态资源（确认 CSP 已不含 unsafe-inline，SPA 与 /assets/ 正常返回）
curl -sSI https://forms.example.com/admin/login | grep -iE 'content-security-policy|strict-transport-security|x-content-type-options|x-frame-options'
curl -fsS https://forms.example.com/admin/login | grep -o '/assets/[^"]*\.css' | head -1 | xargs -I{} curl -sSI "https://forms.example.com{}" | grep -iE 'http/|cache-control'

# 3. 验证公开提交 CORS 预检（替换为你的实际前端域名）
curl -sSI -X OPTIONS https://forms.example.com/api/forms/<your-slug>/submit \
  -H 'Origin: https://www.example.com' \
  -H 'Access-Control-Request-Method: POST' \
  -H 'Access-Control-Request-Headers: content-type' \
  | grep -i 'access-control-allow-origin'

# 4. 验证 admin 限流存在（连续请求应出现 429）
for i in $(seq 1 130); do curl -s -o /dev/null -w '%{http_code}\n' \
  https://forms.example.com/api/admin/me; done | sort | uniq -c
```

然后在浏览器中确认：
- [ ] 使用管理员账号重新登录 `/admin/login` 成功，进入 `/admin/forms` 可看到提交总数与未读数；
- [ ] 进入表单编辑页可正常调整字段顺序、查看接入示例并保存；
- [ ] 公开结果表单已逐字段确认 `public` 标记，匿名结果只包含预期的公开字段；
- [ ] 在真实前端站点提交一条测试表单，检查收件箱筛选、导出（CSV/JSON）与详情备注保存；
- [ ] 若开启邮件通知，确认 `/admin/outbox` 发送成功且邮件中含后台直达链接；
- [ ] 确认安全无误后，从 `.env` 删除明文 `ADMIN_PASSWORD` 并 `docker compose up -d app`。

---

## 六、回滚方案

由于迁移 `000016` 会删除旧 `hook_jobs` 表与 `submissions.hook_status` 列，如需从本版本回滚到旧版本，请使用第一节的 `pg_dump` 备份恢复数据库后再切回旧镜像：

```bash
BACKUP_DIR="$HOME/rform-backups"

# 1. 将 docker-compose.yml 中的 RFORM_IMAGE 指定回上一版本标签（如 ghcr.io/ordchaos/rform:v0.1.0）
# 2. 恢复旧配置（备份在仓库外）
cp "$BACKUP_DIR/.env.bak" .env
cp "$BACKUP_DIR/docker-compose.yml.bak" docker-compose.yml
chmod 600 .env
docker compose up -d app

# 3. 如有需要，还原 Nginx 片段并 reload
sudo cp "$BACKUP_DIR"/rform-*.conf /etc/nginx/snippets/
sudo nginx -t && sudo systemctl reload nginx
```

> 回滚镜像后，新版本写入的数据库迁移仍保留；本次迁移向后兼容，但回滚前请确认没有依赖新字段的功能。
