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
        │  server-rendered admin
   /admin (Tera)
```

## Production topology

```text
client -> [ESA/CDN optional] -> nginx (required) -> rform container -> PostgreSQL
```

The app is never published directly. Compose binds rform to
`127.0.0.1:8090`, and nginx is the only public ingress. nginx terminates
TLS when no CDN is used, or accepts the ESA origin when a CDN is used.
See [deploy/nginx/README.md](deploy/nginx/README.md).

## Features

- Multiple forms per instance
- Public JSON / URL-encoded submit endpoint (with optional redirect for plain HTML forms)
- Per-form fields and strict schema whitelisting validation
- Optional Cap verification (HTTPS-enforced, pooled client)
- Honeypot field
- Bounded sliding-window per-IP & per-form rate limiting
- Admin login with HttpOnly `Path=/admin` session cookies, constant-time CSRF protection, password rotation, and revoke-all-sessions
- Submission inbox with summary preview, status filters, search, pagination, bulk actions, delete, and CSV/JSON export
- Email notifications with a retrying outbox, manual retry, and retention cleanup
- Audit log with admin email resolution and clickable target links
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
```

Run with SQLite:

```bash
cp .env.example .env
# edit ADMIN_EMAIL / ADMIN_PASSWORD (min 12 chars)
cargo run -- start
```

Open (the root redirects to `/admin`):

```text
http://127.0.0.1:5150/admin
```

The first start creates the admin from `ADMIN_EMAIL` and `ADMIN_PASSWORD` (or `ADMIN_PASSWORD_FILE`).
Do not keep the example password, and remove `ADMIN_PASSWORD` from `.env` once the admin exists.

The SQLite database is `rform_development.sqlite`.

## Production with PostgreSQL

```bash
docker compose up -d
```

Set at least:

```env
POSTGRES_PASSWORD=...
APP_URL=https://forms.example.com
CORS_ALLOW_ORIGINS=https://www.example.com
TRUST_PROXY=true
ADMIN_EMAIL=...
ADMIN_PASSWORD=...
COOKIE_SECURE=true
```

For upgrading an existing production server, see [UPGRADING.md](UPGRADING.md).

For an existing PostgreSQL server, set:

```env
DATABASE_URL=postgres://rform:password@db-host:5432/rform
```

The Compose file already runs the image with `-e production`. It publishes rform
only on `127.0.0.1:8090`; install one of the nginx configs from
`deploy/nginx/` before exposing the service. Without a CDN, use `rform-tls.conf`.
With ESA, use `rform-origin.conf` (HTTPS origin) plus the real-IP snippet and
firewall the origin to ESA addresses.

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

The admin form editor stores a JSON schema:

```json
{
  "fields": [
    {"name": "name", "label": "姓名", "type": "text", "required": true, "max_length": 100},
    {"name": "email", "label": "邮箱", "type": "email", "required": true, "max_length": 320},
    {"name": "message", "label": "内容", "type": "textarea", "required": true, "max_length": 4000},
    {
      "name": "reason",
      "label": "原因",
      "type": "select",
      "required": true,
      "options": ["spam", "abuse", "other"]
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
- Public forms are rate limited per IP and per form.
- Request bodies are limited to 16 KiB.
- File uploads and webhooks are intentionally not part of this MVP.
- Behind nginx, configure `X-Forwarded-For` correctly and do not expose the
  Loco port directly.
- Use HTTPS and set `COOKIE_SECURE=true` in production.
- Do not commit `.env` or SQLite files.

## License

MIT. See [LICENSE](LICENSE).

## Admin schema builder

The admin form editor no longer exposes the raw schema JSON. Fields are edited
as rows:

```text
name / label / type / required / max_length / options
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

The smoke test covers login, session cookies, CSRF, admin access, form creation,
public submission, validation failure, security headers, CORS, audit, outbox,
and logout.

## Security defaults

- CSP (without `unsafe-inline`), HSTS, `X-Content-Type-Options`, `X-Frame-Options`, `Referrer-Policy`
- External admin JS (`/static/admin.js`) and CSS (`/static/admin.css`) so CSP disallows inline scripts and styles
- HttpOnly, SameSite=Lax, `Path=/admin` session cookie; production defaults to Secure
- Constant-time CSRF verification plus `Origin` / `Sec-Fetch-Site` checks
- Timing-safe Argon2 login verification in `spawn_blocking`, with per-IP & per-account rate limiting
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
workflow job is what allows `GITHUB_TOKEN` to push to GHCR.

## Configuration and secrets

`docker-compose.yml` contains normal configuration and references values with
`${...}`. Actual secrets stay in `.env` (mode `0600`) or a secret manager;
Compose reads that file automatically for interpolation. Do not commit `.env`.

The app receives only the variables listed in the compose `environment:` block.
In particular, `POSTGRES_PASSWORD` is used by Compose and PostgreSQL but is not
injected into the rform container; the app gets a fully formed `DATABASE_URL`.
