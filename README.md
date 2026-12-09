# rform

A small, self-hosted form backend built with [Loco](https://loco.rs) and PostgreSQL.

rform is intentionally single-instance and multi-form:

```text
Astro / static site
        │  POST /api/forms/:slug/submit
        ▼
      rform  ── Cap siteverify
        │      SMTP notification
        ▼
   PostgreSQL
        ▲
        │  admin SPA
   /admin (SPA)
```

## Production topology

```text
client -> [ESA/CDN optional] -> nginx (required) -> rform container -> PostgreSQL
```

The app is never published directly. Compose binds rform to
`127.0.0.1:8090`, and nginx is the only public ingress. nginx terminates
TLS when no CDN is used, or accepts the ESA origin when a CDN is used.
See [deploy/nginx/README.md](deploy/nginx/README.md).

Requirements for the production path:

- Docker Compose **>= 2.24** (optional `env_file.required` support),
- nginx **>= 1.25.1** (`http2 on;` directive),
- an explicitly pinned image (`RFORM_IMAGE`), never `:latest`,
- an explicit PostgreSQL `DATABASE_URL`; there is no sqlite fallback in Compose.

## Features

- Multiple forms per instance
- Public JSON / URL-encoded submit endpoint (with optional redirect for plain HTML forms)
- Per-form fields and strict schema whitelisting validation
- Optional Cap verification (HTTPS-enforced, pooled client)
- Honeypot field
- Bounded sliding-window per-IP & per-form rate limiting
- Admin login with HttpOnly `Path=/api/admin` session cookies, constant-time CSRF protection, password rotation, and revoke-all-sessions
- Submission inbox with summary preview, status filters, search, pagination, bulk actions, delete, and CSV/JSON export
- Email notifications with a retrying outbox, manual retry, and retention cleanup
- Audit log with admin email resolution and clickable target links
- Public results API with **per-field** opt-in (`public_results` + `"public": true`)
- Strict security headers and CSP without `unsafe-inline`
- Rust tests and smoke test
- SQLite for local development, PostgreSQL for production
- Docker image and Compose file
- GitHub Actions image build

## Local development

Requirements:

```text
Rust 1.94+
cargo
Node 22+ (only to build the admin SPA)
```

Run with SQLite:

```bash
cp .env.example .env
# edit ADMIN_EMAIL / ADMIN_PASSWORD (min 12 chars)
cargo run -- start
```

`.env.example` is a **local-development** template: it uses SQLite and contains
no Compose/PostgreSQL variables. For Compose use
[.env.production.example](.env.production.example).

Open (the root redirects to `/admin`):

```text
http://127.0.0.1:5150/admin
```

The first start creates the admin from `ADMIN_EMAIL` and `ADMIN_PASSWORD` (or
`ADMIN_PASSWORD_FILE`). Do not keep the example password, and remove
`ADMIN_PASSWORD` from `.env` once the admin exists.

The SQLite database is `rform_development.sqlite`.

## Production with Docker Compose

```bash
cp .env.production.example .env
chmod 600 .env
# edit RFORM_IMAGE, DATABASE_URL, POSTGRES_PASSWORD, APP_URL, CORS_ALLOW_ORIGINS,
# TRUST_PROXY, COOKIE_SECURE and the admin bootstrap values
docker compose up -d
```

Set at least:

```env
# Immutable tag or digest. Never use :latest.
RFORM_IMAGE=ghcr.io/your-account/rform:v0.1.0
# Required, PostgreSQL only. Percent-encode @:/#? in the password.
DATABASE_URL=postgres://rform:...@db:5432/rform
POSTGRES_PASSWORD=...
APP_URL=https://forms.example.com
CORS_ALLOW_ORIGINS=https://www.example.com
# Only true behind nginx that overwrites X-Forwarded-For. False if exposed directly.
TRUST_PROXY=true
COOKIE_SECURE=true
ADMIN_EMAIL=...
ADMIN_PASSWORD=...
```

For upgrading an existing production server, see [UPGRADING.md](UPGRADING.md).

For an existing PostgreSQL server, set `DATABASE_URL` to that server instead of
`db:5432` and remove the Compose `db` service from your deployment.

The Compose file already runs the image with `-e production`. It publishes rform
only on `127.0.0.1:8090`; install one of the nginx configs from
`deploy/nginx/` before exposing the service. Without a CDN, use `rform-tls.conf`.
With ESA, use `rform-origin.conf` (HTTPS origin) plus the mandatory real-IP
snippet and firewall the origin to ESA addresses.

### Container resource limits

`docker-compose.yml` sets conservative defaults:

| service | memory | CPU | other |
| --- | --- | --- | --- |
| app | 512m | 1.0 | `pids_limit: 256`, read-only rootfs, 64m `/tmp` tmpfs, 30s stop grace |
| db | 1g | 2.0 | `shm_size: 256mb`, 60s stop grace, `cap_drop: ALL` + minimal capabilities |

Both use capped `json-file` logs (`10m` x 3). Raise the limits if your traffic
needs it, but keep a hard memory ceiling so a runaway process cannot OOM the host.

## Configuration and secrets

Compose reads `.env` (mode `0600`, gitignored) for `${...}` interpolation. The
app receives the compose `environment:` block plus any optional `hooks.env`
entries; no other `.env` value is injected into the container.

**Important:** `POSTGRES_PASSWORD` is used by PostgreSQL, and the same password
normally appears inside the `DATABASE_URL` that is handed to the app. The app
therefore does see the database password; it is not isolated in the database
container. Use a dedicated database password, percent-encode reserved URL
characters, and prefer file-based secrets where possible.

### `*_FILE` secret variants

Every secret can be supplied as a file path instead of a plaintext env var.
For `ADMIN_PASSWORD`, `CAP_SECRET`, `SMTP_PASSWORD`, `DATABASE_URL` and hook
secrets the `*_FILE` variant takes precedence over the plain variable when set
(the optional secrets override relies on this). An unset/empty file variable
means "not used".

```text
DATABASE_URL_FILE        path to a file containing the full postgres:// URL
ADMIN_PASSWORD_FILE      initial admin bootstrap password
CAP_SECRET_FILE          Cap siteverify secret
SMTP_PASSWORD_FILE       SMTP password
RFORM_HOOK_<NAME>_FILE   any hook secret (e.g. RFORM_HOOK_LLM_API_KEY_FILE)
POSTGRES_PASSWORD_FILE   PostgreSQL container init password (Docker secrets)
```

### Optional Docker secrets override

[deploy/compose-secrets.yml](deploy/compose-secrets.yml) is an optional override
that demonstrates Docker secrets. It is not loaded by default. Create a
repository-root `secrets/` directory with mode `0700` (gitignored) and the
necessary files with mode `0600`, then run:

```bash
docker compose -f docker-compose.yml -f deploy/compose-secrets.yml up -d
```

It wires `DATABASE_URL_FILE`, `ADMIN_PASSWORD_FILE` and `POSTGRES_PASSWORD_FILE`
using `secrets/database_url`, `secrets/admin_password` and
`secrets/db_password`. File-based secrets are preferred over plaintext env vars
when your platform supports them.

Because Compose interpolates the base file before merging the override, `.env`
must still contain a non-empty `DATABASE_URL` even in secrets mode; a
password-less placeholder such as `postgres://rform@db:5432/rform` is enough.
The override empties the variable for the container so the file URL is used.

Hook secrets (`RFORM_HOOK_*`, including `RFORM_HOOK_*_FILE`) belong in a separate
`./hooks.env` file (mode `0600`, gitignored), which Compose mounts only into the
app container.

### `TRUST_PROXY` semantics

rform reads `X-Forwarded-For` / `X-Real-IP` **only** when `TRUST_PROXY=true`.

- Production behind the provided nginx snippets: `TRUST_PROXY=true` (nginx
  overwrites, never appends, the forwarding headers).
- Direct exposure or local development: `TRUST_PROXY=false`. Otherwise a client
  could forge its source IP and bypass per-IP rate limits.

### Retention and rate limits

| variable | default | meaning |
| --- | --- | --- |
| `OUTBOX_RETENTION_DAYS` | `30` | sent email outbox rows kept; `0` disables cleanup |
| `AUDIT_RETENTION_DAYS` | `180` | audit log retention; `0` disables cleanup |
| `SUBMISSION_RETENTION_DAYS` | `0` | submission retention; `0` keeps forever |
| `LOGIN_GLOBAL_PER_MIN` | `300` | global login-attempt ceiling per minute |

### Admin rate limiting

nginx limits `/api/admin/` (including export and bulk endpoints) to **120
requests/minute per client IP** with a burst of 40, plus a connection limit.
The app adds per-admin export/bulk limits as a second layer. Login and public
submit endpoints have their own stricter zones; see
[deploy/nginx/README.md](deploy/nginx/README.md).

## Submit API

```bash
curl -X POST https://forms.example.com/api/forms/feedback/submit \
  -H 'Content-Type: application/json' \
  -d '{
    "name": "Alice",
    "email": "alice@example.com",
    "message": "hello"
  }'
```

If the form has Cap enabled, include the token:

```json
{
  "name": "Alice",
  "message": "hello",
  "cap_token": "token-from-cap-widget"
}
```

Response:

```json
{"ok": true, "id": "..."}
```

Errors use:

```json
{"ok": false, "error": "..."}
```

## Form schema

The admin form editor stores a JSON schema. Set `"public": true` on a field to
include it in the anonymous public-results response; fields without it (and all
`admin_only` fields) are omitted.

```json
{
  "fields": [
    {"name": "name", "label": "姓名", "type": "text", "required": true, "max_length": 100, "public": true},
    {"name": "email", "label": "邮箱", "type": "email", "required": true, "max_length": 320, "public": false},
    {"name": "message", "label": "内容", "type": "textarea", "required": true, "max_length": 4000, "public": true},
    {
      "name": "reason",
      "label": "原因",
      "type": "select",
      "required": true,
      "options": ["spam", "abuse", "other"],
      "public": false
    }
  ]
}
```

Supported types:

```text
text
textarea
email
url
select
checkbox
```

## Public results

`GET /api/forms/{slug}/results` is disabled unless the form enables
`public_results`. When enabled:

- only statuses marked `"public": true` are visible to anonymous callers,
- only fields marked `"public": true` are included (per-field opt-in; this is
  stricter than "all non-admin fields"),
- responses use `Cache-Control: no-store` and `Vary: Authorization`,
- an admin API token with `results:admin_fields` can additionally see
  `admin_only` fields.

## Cap

Set:

```env
CAP_ENABLED=true
CAP_VERIFY_URL=https://verify.example.com/<siteKey>/siteverify
CAP_SECRET=...
```

Each form can enable or disable Cap independently. rform verifies tokens server-side
and fails closed when Cap is unavailable.

## Email

```env
EMAIL_ENABLED=true
SMTP_HOST=smtp.example.com
SMTP_PORT=587
SMTP_USERNAME=...
SMTP_PASSWORD=...
SMTP_FROM=forms@example.com
NOTIFY_EMAIL=you@example.com
```

A form-specific `notify_emails` value overrides `NOTIFY_EMAIL`.
Email notification rows are written to the `email_outbox` table and retried by a
background worker. The public submit endpoint does not block on SMTP.

## Security notes

- Admin routes require a session cookie and CSRF token.
- Public forms are rate limited per IP and per form; nginx adds an admin-API
  rate limit, and the app adds per-admin export/bulk limits.
- Request bodies are limited to 16 KiB (64 KiB at nginx).
- File uploads and webhooks are intentionally not part of this MVP.
- Behind nginx, set `TRUST_PROXY=true` and do not expose the Loco port directly.
  With direct exposure, keep `TRUST_PROXY=false`.
- Use HTTPS and set `COOKIE_SECURE=true` in production.
- Do not commit `.env`, `hooks.env`, SQLite files, `backups/`, or `secrets/`.
- Audit and email-outbox retention defaults limit PII retention; set
  `SUBMISSION_RETENTION_DAYS` if you need time-bounded submission storage.

## License

MIT. See [LICENSE](LICENSE).

## Admin schema builder

The admin form editor no longer exposes the raw schema JSON. Fields are edited
as rows:

```text
name / label / type / required / max_length / options / public
```

Select options are comma-separated. The server still stores the validated
schema as JSON, and the public API continues to use it for validation.

## Tests

Unit tests:

```bash
cargo test
```

Integration smoke test against a running local instance:

```bash
cargo run -- start
./scripts/smoke.sh
```

The smoke test requires `jq`, refuses non-loopback `RFORM_BASE` unless
`RFORM_ALLOW_REMOTE=1`, uses `RFORM_ADMIN_PASSWORD` (falling back to a local-only
default on loopback), and deletes the form/token fixtures it creates. It covers
login, session cookies, CSRF, admin access, form creation, public submission,
validation failure, security headers, CORS, audit, outbox, and logout.

## Security defaults

- CSP (without `unsafe-inline`), HSTS, `X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`
- External admin JS (`/assets/...`) and CSS so CSP disallows inline scripts and styles
- HttpOnly, SameSite=Lax, `Path=/api/admin` session cookie; production defaults to Secure
- Constant-time CSRF verification plus `Origin` / `Sec-Fetch-Site` checks
- Timing-safe Argon2 login verification in `spawn_blocking`, with per-IP, per-account and global login rate limiting
- Strict schema-whitelisted submission payloads and route-level `DefaultBodyLimit`
- Expired sessions are pruned on login; admin password rotation revokes other sessions
- Email retries live in the database with SMTP timeouts and configurable retention cleanup
- Admin actions (including failed logins) are recorded in `audit_logs`

## Known limits

- The rate limiter is in-process; multi-instance deployments must add edge
  rate limiting.
- PostgreSQL and the Docker image are not covered by local tests in this
  checkout; use CI or a staging host before production.
- No admin 2FA yet.

## Publish a public image

The workflow is `.github/workflows/docker.yml`. It uses the built-in
`GITHUB_TOKEN`; no PAT or Docker Hub secret is required.

1. Create the GitHub repository and push `master` or `main`:

```bash
git remote add origin git@github.com:YOUR_ACCOUNT/rform.git
git push -u origin master
```

2. In the repository, open **Actions** and confirm the workflow runs.

3. The first push creates a GHCR package:

```text
ghcr.io/YOUR_ACCOUNT/rform
```

GHCR packages start private even when the repository is public.

4. Open your GitHub profile or organization:

```text
Packages -> rform -> Package settings -> Change visibility -> Public
```

Confirm the package is linked to the `rform` repository.

5. Pull without authentication:

```bash
docker pull ghcr.io/YOUR_ACCOUNT/rform:latest
```

6. Publish a versioned image:

```bash
git tag v0.1.0
git push origin v0.1.0
```

The workflow publishes `v0.1.0`, `0.1.0`, `0.1`, `sha-...`, and `latest`
when the push is on the default branch.

No extra repository secret is needed. The `packages: write` permission on the
publish job is what allows `GITHUB_TOKEN` to push to GHCR; pull-request builds
run without registry credentials.

Pin deployments to a version tag or digest, not `latest`.
