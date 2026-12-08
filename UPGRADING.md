# 服务端升级指南（Server Upgrade Guide）

本文档说明如何将运行中的 `rform` 生产实例平滑升级到当前版本。本次更新包含多项安全加固与后台功能增强，其中有几项**必须同步调整的环境变量、Nginx 与 Docker Compose 配置**。

---

## 一、升级前检查与备份（必做）

1. **备份 PostgreSQL 数据库**：

```bash
mkdir -p backups
docker compose exec -T db pg_dump -U rform -d rform > backups/rform-$(date +%Y%m%d-%H%M%S).sql
```

2. **备份当前部署配置**：

```bash
cp .env backups/.env.bak
cp docker-compose.yml backups/docker-compose.yml.bak
sudo cp -a /etc/nginx/snippets/rform-*.conf backups/ 2>/dev/null || true
```

3. **检查现有表单 Schema**：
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

### 2. 反代与 IP 信任配置（`TRUST_PROXY`）

当 `rform` 运行在 Nginx 后方（标准生产拓扑）时，确保 `.env` 中包含：

```env
TRUST_PROXY=true
```

同时确保 Nginx 已按 `deploy/nginx/rform-proxy-headers.conf` **覆写**（而非追加）`X-Forwarded-For` 为 `$remote_addr`。

### 3. 建议清理 `.env` 中的 `ADMIN_PASSWORD`

管理员账号创建完成后，新版本不再强制要求 `ADMIN_PASSWORD` 环境变量：
- 升级验证通过后，建议从 `.env` 中**删除 `ADMIN_PASSWORD`**（避免明文密码长期驻留容器环境变量）。
- 后续修改密码请直接登录后台进入 **账号与安全（`/admin/account`）**。
- 新版本首次引导密码最低长度提升为 **12 位**，并拒绝生产环境使用示例密码。

### 4. PostgreSQL 18 数据卷路径变更注意（关键）

`docker-compose.yml` 已将 `postgres:18-alpine` 的挂载点修正为官方 18+ 标准路径 `/var/lib/postgresql`（旧版误写为 `/var/lib/postgresql/data`）。

- **全新部署**：直接使用新版 `docker-compose.yml` 即可。
- **已有数据卷的存量服务器**：**切勿直接修改 `volumes` 路径后重启**，否则可能导致 Postgres 启动报错或挂载出空库。请按以下方式之一处理：
  - **方式 A（推荐，彻底迁移到 PG 18 标准卷布局）**：
    1. 使用旧版配置确保已通过 `pg_dump` 导出完整 SQL 备份（见第一节）；
    2. 停止服务：`docker compose down`；
    3. 更新 `docker-compose.yml` 后，新建独立卷（例如改卷名为 `rform_db_v18`，保留旧 `rform_db` 卷作为冷备）；
    4. 仅启动数据库并导入备份：
       ```bash
       docker compose up -d db
       # 等待 healthy
       docker compose exec -T db psql -U rform -d rform < backups/rform-YYYYMMDD-HHMMSS.sql
       ```
    5. 再启动应用：`docker compose up -d app`。
  - **方式 B（暂不迁卷，维持现有数据库容器运行）**：
    - 如果你使用外部独立 PostgreSQL（通过 `DATABASE_URL` 连接），可完全忽略 Compose 内的 `db` 卷变更。

### 5. 其他行为变更

- **管理端升级为纯静态 SPA + `/api/admin/*` 动态 JSON API**：
  - 后台页面（`/admin/*`）与带内容哈希的静态资源（`/assets/*`，带 `Cache-Control: public, max-age=31536000, immutable`）完全无 Cookie，可直接在 Nginx / CDN 边缘缓存。
  - **Session Cookie 作用域收紧为 `Path=/api/admin`**：登录与登出时会自动清理旧版 `Path=/` 与 `Path=/admin` Cookie；升级后已登录管理员重新登录一次即可。
  - 若自行编译（非 Docker 镜像），请先在 `web/` 目录执行 `npm ci && npm run build` 生成 `web/dist`（可通过 `ADMIN_STATIC_DIR` 指定路径，默认 `web/dist`）。
- **公开提交接口严格白名单**：未在表单 schema 定义的多余字段会被丢弃；非 `checkbox` 字段传入非字符串 JSON 值会返回 `400` 及结构化错误（含 `code`、`field`、`error`）。
- **Cap 验证地址强制 HTTPS**：启用 `CAP_ENABLED=true` 时，`CAP_VERIFY_URL` 必须以 `https://` 开头。
- **邮件队列自动清理**：新增 `OUTBOX_RETENTION_DAYS`（默认 `30` 天，设为 `0` 关闭），定期清理已发送超过保留期的邮件队列记录以减少 PII 冗余存储。
- **CSP 移除 `style-src 'unsafe-inline'`**：样式与脚本全部打包为静态文件并由 `/assets/` 提供，确保 Nginx 已按新版片段放行 `/assets/`。

### 6. 异步 Hook 与 Challenge Provider 升级注意

- **数据库迁移**：本次包含新增迁移 `m20261208_000005_submission_hooks`（为 `submissions` 新增 `hook_status` 列默认 `'none'`，并创建 `hook_jobs` 表），应用启动时会自动执行，不影响存量提交数据。
- **Hook 密钥隔离（重要）**：Hook 配置中的 `secret_ref` / `api_key_ref` **必须以 `RFORM_HOOK_` 开头**（例如 `RFORM_HOOK_LLM_API_KEY`）。在 Docker Compose 部署中，请将 `RFORM_HOOK_*` 写入独立的 `./hooks.env` 文件（`chmod 600 hooks.env`），不再整份挂载 `.env`。
- **Hook 主机白名单与保留期**：建议在 `.env` 配置 `HOOK_ALLOWED_HOSTS=api.example.com`，可选配置 `HOOK_JOB_RETENTION_DAYS=30`。
- **Cap Sitekey**：公开元数据接口 `GET /api/forms/{slug}` 支持通过 `CAP_SITEKEY` 显式指定 sitekey（未设时会从 `CAP_VERIFY_URL` 的 `.../siteverify` 前一段自动提取）。

### 7. 自定义状态、公开结果 API 与外部 API Token 注意事项

- **数据库迁移**：新增迁移 `m20261208_000006_admin_api_tokens`（创建 `admin_api_tokens` 表与索引），应用启动时自动执行，不影响存量表单与提交数据。
- **公开结果接口安全**：`GET /api/forms/{slug}/results` 默认关闭（每表单显式勾选 `public_results` 后启用），响应自带 `Cache-Control: no-store` 与 `Vary: Authorization`，匿名调用仅返回勾选为「公开可见」的状态及非 `admin_only` 字段。
- **外部 API Token**：仅在 **账号与安全（`/admin/account`）** 创建时显示一次明文（`rform_pat_*`）；修改管理员密码仅吊销浏览器会话，不会自动吊销外部 API Token，如发生泄露请手动吊销。

---

## 三、Nginx 配置升级

将仓库 `deploy/nginx/` 下的最新片段同步到服务器：

```bash
sudo cp deploy/nginx/rform-limits.conf /etc/nginx/conf.d/rform-limits.conf
sudo cp deploy/nginx/rform-locations.conf /etc/nginx/snippets/rform-locations.conf
sudo cp deploy/nginx/rform-proxy-headers.conf /etc/nginx/snippets/rform-proxy-headers.conf
```

本轮 Nginx 主要修复与调整：
1. `Retry-After: 60` 改为仅在 `429` 响应返回（不再污染 200/303 响应）。
2. 登录限流路径更新为 `location = /api/admin/login`（仅限流登录接口，不再影响静态 `/admin/login` 页面）；`/assets/` 与 `/favicon.svg` 绕过限流并可直接挂 CDN 长缓存。
3. `/_health` 改为精确匹配并同时允许 `127.0.0.1` 与 `::1`。
4. 通过 `$rform_forwarded_proto` 保留 CDN 传入的 `X-Forwarded-Proto: https`。
5. 若使用 ESA/CDN，请参考 `deploy/nginx/rform-origin.conf` 将回源升级为 **HTTPS**，并取消注释 `allow`/`deny` 与 `rform-esa-realip.conf`。

校验并热重载 Nginx：

```bash
sudo nginx -t && sudo systemctl reload nginx
```

---

## 四、执行应用升级

```bash
# 拉取最新镜像（或本地构建）
docker compose pull app

# 重建并启动容器（启动时会自动运行数据库迁移，本次无破坏性表结构变更）
docker compose up -d app

# 查看启动日志确认无报错
docker compose logs -f --tail=100 app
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
```

然后在浏览器中确认：
- [ ] 使用管理员账号重新登录 `/admin/login` 成功，进入 `/admin/forms` 可看到提交总数与未读数；
- [ ] 进入表单编辑页可正常调整字段顺序、查看接入示例并保存；
- [ ] 在真实前端站点提交一条测试表单，检查收件箱筛选、导出（CSV/JSON）与详情备注保存；
- [ ] 若开启邮件通知，确认 `/admin/outbox` 发送成功且邮件中含后台直达链接；
- [ ] 确认安全无误后，从 `.env` 删除明文 `ADMIN_PASSWORD` 并 `docker compose up -d app`。

---

## 六、回滚方案

本次升级未引入破坏性数据库表结构变更，如需回滚：

```bash
# 1. 将 docker-compose.yml 中的 RFORM_IMAGE 指定回上一版本标签（如 ghcr.io/ordchaos/rform:v0.1.0）
# 2. 恢复旧配置
cp backups/.env.bak .env
cp backups/docker-compose.yml.bak docker-compose.yml
docker compose up -d app

# 3. 如有需要，还原 Nginx 片段并 reload
sudo cp backups/rform-*.conf /etc/nginx/snippets/
sudo nginx -t && sudo systemctl reload nginx
```
