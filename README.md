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

## Features

- Multiple forms per instance
- Public JSON / URL-encoded submit endpoint
- Per-form fields and validation
- Optional Cap verification
- Honeypot field
- In-memory per-IP rate limiting
- Admin login with HttpOnly session cookies and CSRF protection
- Submission inbox, status and notes
- Email notifications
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
# edit ADMIN_EMAIL / ADMIN_PASSWORD
cargo run -- start
```

Open:

```text
http://127.0.0.1:5150/admin
```

The first start creates the admin from `ADMIN_EMAIL` and `ADMIN_PASSWORD`.
Do not keep the example password.

The SQLite database is `rform_development.sqlite`.

## Production with PostgreSQL

```bash
docker compose up -d
```

Set at least:

```env
POSTGRES_PASSWORD=...
APP_URL=https://forms.example.com
ADMIN_EMAIL=...
ADMIN_PASSWORD=...
COOKIE_SECURE=true
```

For an existing PostgreSQL server, set:

```env
DATABASE_URL=postgres://rform:password@db-host:5432/rform
```

Run the app image with `-e production` (the Compose file already does this).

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
Email is sent asynchronously after the submission is stored.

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
