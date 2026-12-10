<p align="center">
  <img src="web/public/favicon.svg" alt="rform" width="56" height="56" />
</p>

<h1 align="center">rform</h1>

<p align="center">
  A lightweight, security-hardened, self-hosted form backend built with Rust (<a href="https://loco.rs">Loco</a>), PostgreSQL, and a static React admin SPA.
</p>

---

## Architecture

`rform` is designed as a single-instance, multi-form service: a fast cookieless static admin SPA (`/admin`, `/assets/*`) backed by a JSON admin API (`/api/admin/*`) and hardened public form endpoints (`/api/forms/{slug}/*`).

```text
Static site / Astro / App
   │  GET  /api/forms/{slug}           (metadata & challenge config)
   │  POST /api/forms/{slug}/submit    (JSON or URL-encoded form submit)
   │  GET  /api/forms/{slug}/results   (opt-in public / token-scoped results)
   ▼
nginx (required ingress) ──▶ rform (Rust + static SPA) ──▶ PostgreSQL
                                │
                                ├── Cap challenge verification (HTTPS)
                                ├── Transactional Event Outbox & Webhook Pipelines
                                └── Retrying SMTP email outbox (generic template)
```

### Production topology

```text
Client ─▶ [CDN / ESA (optional)] ─▶ nginx (required) ─▶ rform container (127.0.0.1:8090) ─▶ PostgreSQL (internal db_net)
```

`docker-compose.yml` binds `rform` exclusively to `127.0.0.1:8090`; never expose port `5150` directly to the internet. See [deploy/nginx/README.md](deploy/nginx/README.md) for TLS and CDN origin setups.

## Features

- **Multi-form & strict schema validation**: Visual field builder (`text`, `textarea`, `email`, `url`, `select`, `checkbox`) with server-side whitelist sanitization, type-confusion checks, and `admin_only` / `public` per-field visibility controls.
- **Form Groups & Templates**: A form group owns exactly one template and any number of template-derived forms. Template fields are explicitly `follow` (updates apply to existing forms) or `seedonce` (copied at creation, then frozen); group settings always follow. Forms are created from the template by an idempotent API using a caller-chosen group-unique `form_key`, and a group-wide inbox moderates submissions across all of its forms.
- **Submitter Tracking**: Forms accept an optional `X-Submitter-Token` header (client-generated bearer, stored only as SHA-256) and expose `GET /api/forms/{slug}/submissions/mine` so anonymous submitters can see their own pending/approved submissions.
- **Derived Fields**: Template fields can be computed server-side from another field (e.g. Gravatar `avatar_hash` = MD5 of the lowercased email), with fixed `digest` (`md5`/`sha256`) and `encoding` (`hex`/`base32`/`base64`) enums instead of client-supplied values.
- **Per-form custom statuses & 4-axis read permissions**: Immutable built-in `new` and `archived` statuses plus up to 20 custom business statuses per form, each with independent `public_read`, `author_read`, `admin_read`, and `webhook_read` permissions.
- **Two-stage archive, soft-delete & purge lifecycle**: Archive is a normal business status (`archived`), while deletion is tracked separately via `deleted_at` (soft-delete trash with restore, followed by explicit confirmed purge or grace-period auto-purge via `DELETED_SUBMISSION_GRACE_DAYS`).
- **Opt-in Public Results API & Scoped Tokens**: `GET /api/forms/{slug}/results` stays disabled unless explicitly enabled per form. Anonymous callers see only `public_read` statuses and `public` fields; read-only Personal Access Tokens (`rform_pat_*`) with `results:read` / `results:admin_fields` unlock `admin_read` statuses and admin fields.
- **Event Outbox & Internal Webhook Automation Pipelines**: Transactional `submission_events` (`submission.created`, `submission.status_changed`, `submission.archived`, `submission.deleted`) feed internal ordered Webhook pipelines (`read_submission`, `read_parent_submission`, `query_submissions`, `condition`, `render_template`, `send_email`, `set_status`, `archive`, `delete`, `http_request`) with granular per-endpoint permissions, SSRF + DNS-pinning protection, HMAC-SHA256 signing & secret rotation, `RFORM_WEBHOOK_*` secret isolation, loop/chain-depth prevention, and manual circuit breaking. See [WEBHOOKS.md](WEBHOOKS.md).
- **Challenge & anti-spam**: Per-form honeypot fields and pluggable server-side challenge verification (Cap, HTTPS-enforced, fail-closed).
- **Static SPA Admin Panel**: Fast React + Vite + TypeScript SPA served without cookies on `/admin` and immutable `/assets/*` (CDN-cacheable), backed by `/api/admin/*` with `HttpOnly; SameSite=Lax; Path=/api/admin` session cookies, constant-time CSRF headers, streaming CSV/JSON exports, DB-side search, trash/restore/purge bulk actions, audit logs, and Webhook/Email retry queues. See [web/README.md](web/README.md).
- **Retrying Email Outbox & Retention Workers**: Single generic-template SMTP delivery (`email_outbox`, fixed `SMTP_FROM`) driven by Webhook `send_email` actions, plus built-in periodic cleanup for expired sessions, audit logs, outbox rows, webhook deliveries/events, soft-deleted submissions past grace period, and optional submission retention.

## Quick Start (Local Development)

### Requirements

- Rust `1.94+` & `cargo`
- Node.js `22.12+` & `npm` (Vite 8 requires `^20.19.0 || >=22.12.0`; Node 20.19+ also works)

### Run locally with SQLite

```bash
# 1. Build the static admin SPA (or run `npm --prefix web run dev` for HMR)
npm --prefix web ci
npm --prefix web run build

# 2. Configure local environment
cp .env.example .env
# Edit ADMIN_EMAIL and ADMIN_PASSWORD (min 12 chars)

# 3. Start the server (auto-migrates rform_development.sqlite)
cargo run -- start
```

Open `http://127.0.0.1:5150/admin` and sign in with your bootstrap admin credentials. Once the initial admin account is created, remove `ADMIN_PASSWORD` from `.env`.

> `.env.example` is strictly for local SQLite development. For Docker Compose + PostgreSQL, start from [.env.production.example](.env.production.example).

## Production Deployment (Docker Compose)

### Prerequisites

- Docker Compose **>= 2.24** (for optional `env_file.required`)
- Nginx **>= 1.25.1** (for `http2 on;`)
- An immutable image tag or digest (`RFORM_IMAGE` — never `:latest`)
- PostgreSQL (`DATABASE_URL` — no SQLite fallback in Compose)

### Deploy

```bash
install -m 0600 .env.production.example .env
# Fill in RFORM_IMAGE, DATABASE_URL, POSTGRES_PASSWORD, APP_URL,
# CORS_ALLOW_ORIGINS, TRUST_PROXY, COOKIE_SECURE, and bootstrap admin credentials

# Optional: put RFORM_WEBHOOK_* secrets in a separate mode-0600 file
touch webhooks.env && chmod 600 webhooks.env

docker compose up -d
```

Install the Nginx configuration from [deploy/nginx/](deploy/nginx/README.md) (`rform-tls.conf` for direct TLS or `rform-origin.conf` behind ESA/CDN) before serving public traffic.

### File-based Secrets (`*_FILE` & Docker Secrets)

Every secret supports a `<NAME>_FILE` companion variable that takes precedence over plaintext environment variables:

```text
DATABASE_URL_FILE        Full postgres:// connection URL
ADMIN_PASSWORD_FILE      Initial admin bootstrap password
CAP_SECRET_FILE          Cap siteverify secret
SMTP_PASSWORD_FILE       SMTP password
RFORM_WEBHOOK_<NAME>_FILE Any webhook secret (e.g. RFORM_WEBHOOK_API_KEY_FILE; legacy RFORM_HOOK_*_FILE also works)
POSTGRES_PASSWORD_FILE   PostgreSQL container init password
```

An optional Docker-secrets override is provided in [deploy/compose-secrets.yml](deploy/compose-secrets.yml):

```bash
install -d -m 0700 secrets
printf '%s' 'your-db-password' > secrets/db_password
printf '%s' 'postgres://rform:your-db-password@db:5432/rform' > secrets/database_url
printf '%s' 'your-admin-bootstrap-password' > secrets/admin_password
chmod 600 secrets/*

docker compose -f docker-compose.yml -f deploy/compose-secrets.yml up -d
```

### Container Hardening & Resource Limits

`docker-compose.yml` isolates PostgreSQL on an `internal: true` network (`db_net`) and applies least-privilege defaults:

| Service | Memory | CPU | Isolation |
| --- | --- | --- | --- |
| `app` | `512m` | `1.0` | `read_only: true`, `cap_drop: ALL`, `no-new-privileges`, `pids_limit: 256`, `64m /tmp` tmpfs |
| `db` | `1g` | `2.0` | `internal` network only, `shm_size: 256mb`, `cap_drop: ALL` + minimal Postgres caps |

## Public API Reference

### 1. Form Metadata

```http
GET /api/forms/{slug}
```

Returns the public schema (excluding `admin_only` fields), public status list, `public_results` flag, and public challenge config (no secrets).

### 2. Submit Form

```bash
curl -X POST https://forms.example.com/api/forms/feedback/submit \
  -H 'Content-Type: application/json' \
  -d '{
    "name": "Alice",
    "email": "alice@example.com",
    "message": "Hello!",
    "challenge_token": "<optional-token-when-challenge-enabled>"
  }'
```

- Accepts `application/json` or `application/x-www-form-urlencoded` (with optional `success_redirect_url` for traditional HTML forms).
- Strips any undeclared or `admin_only` fields; rejects type confusion and invalid values with `400 {"ok": false, "code": "...", "field": "...", "error": "..."}`.
- Returns `200 {"ok": true, "id": "<uuid>"}` (also supports legacy `cap_token` for backwards compatibility).

### 3. Public Results (Opt-in)

```bash
# Anonymous: returns only statuses marked public AND fields marked public
curl -s "https://forms.example.com/api/forms/feedback/results?page=1&limit=20"

# Authenticated with scoped API token (created in /admin/account)
curl -s -H "Authorization: Bearer rform_pat_..." \
  "https://forms.example.com/api/forms/feedback/results?page=1&limit=20"
```

- Returns `404` unless `public_results` is enabled on the form.
- Always sends `Cache-Control: no-store` and `Vary: Authorization`.
- Token scopes: `results:read` (all statuses) and `results:admin_fields` (includes non-public & `admin_only` fields; requires `results:read`).

### 4. Cursor Pagination

List endpoints keep their existing `page` mode and also accept an opaque `cursor` returned as `next_cursor`. Page mode remains the default for the admin SPA; cursor mode avoids deep `OFFSET` scans and skips `COUNT(*)` — except on the admin forms list, whose summary card still needs aggregate counts.

```bash
# First page also returns next_cursor when more rows exist
curl -s "https://forms.example.com/api/forms/feedback/results?limit=20"

# Continue from the returned cursor
curl -s "https://forms.example.com/api/forms/feedback/results?limit=20&cursor=<next_cursor>"
```

Cursor mode returns `pagination: null`, `next_cursor`, and `has_more`. The same `page`/`cursor` pair is supported by public `results` and `mine`, admin `forms`, `submissions`, `webhooks`, `webhook-deliveries`, `events`, `outbox`, `audit`, `form-groups`, group `forms`/`submissions`, and `template/jobs`.

## Form Groups & Templates

A **form group** is a collection of forms plus exactly one template. It is useful when many forms share one schema/policy (for example, one form per blog post for comments).

```text
form group (slug, name, template_version)
├── template
│   ├── fields[]  (each field: sync = follow | seedonce)
│   └── settings  (moderation/LLM/Cap/notify/statuses; always follow)
├── form A (form_key = caller-chosen, group-unique)
├── form B
└── group inbox (submissions across all forms)
```

### `follow` vs `seedonce`

| Template change | `follow` field | `seedonce` field |
| --- | --- | --- |
| label / required / max_length / options / public | applied to existing forms | existing forms unchanged |
| add field | added to existing forms | seeded once into existing forms, then frozen |
| remove field | removed from form schema | kept on existing forms |
| rename / type change | applied (warn: old submissions keep old keys) | only affects future forms |

Group settings (statuses, hooks/LLM, Cap, notifications, public results) are group-level and always follow. Per-form policy overrides are intentionally not supported; use `is_active=false` to close a form's comments.

### Admin API

```http
POST /api/admin/form-groups                    { name, slug, template }
GET  /api/admin/form-groups
GET  /api/admin/form-groups/{id}
PUT  /api/admin/form-groups/{id}               { name?, slug? }
PUT  /api/admin/form-groups/{id}/template      { template, dry_run? }
GET  /api/admin/form-groups/{id}/forms         ?page=&cursor=&q=&include_archived=
POST /api/admin/form-groups/{id}/forms         { id, name?, slug? }   // id = form_key
POST /api/admin/form-groups/{id}/forms/batch   { forms: [{ id, name? }] } // max 100
GET  /api/admin/form-groups/{id}/submissions   ?status=&deleted_only=&q=&page=&cursor=
DELETE /api/admin/form-groups/{id}             (archives forms; ?purge=true&confirm=true hard deletes)
```

- `PUT .../template` with `dry_run: true` returns the diff/count without writing. Without it, the template version is bumped and `follow` fields/settings are applied to every form in the group. Groups with up to 100 forms are applied synchronously (`mode: "sync"`); larger groups enqueue a background job (`mode: "async"`, HTTP 202) and return `job` with `forms_total/forms_done`; poll `GET /api/admin/form-groups/{id}/template/jobs/{job_id}`. Failed jobs retry up to 3 times with exponential backoff; admins can also retry a failed job from the UI (`POST .../template/jobs/{job_id}/retry`). Completed/failed records are purged after 30 days.
- Group/form lists use denormalized `forms.submission_count/pending_count/last_submission_at` (backfilled by migration), so list/inbox screens do not issue per-row counts. A 24h reconciliation worker repairs drift; `FORM_COUNTER_RECONCILE_HOURS=0` disables it, and `POST /api/admin/forms/{id}/reconcile-counters` forces one form.
- The group inbox and group forms list support keyset pagination: pass `?cursor=<next_cursor>` to fetch the next page without deep `OFFSET`; the admin UI uses “加载更多”.
- Recent template jobs can be listed with `GET /api/admin/form-groups/{id}/template/jobs?page=`.
- Public lookup: `GET /api/form-groups/{group_slug}/forms/{form_key}` returns the form's slug/meta.

### Submitter tracking

- Clients may send `X-Submitter-Token: <32-byte random, hex>` on submit and on `GET /api/forms/{slug}/submissions/mine`.
- Only the SHA-256 hash is stored (`submissions.submitter_hash`); the token is never logged or returned.
- `submissions/mine` returns only the caller's submissions (status, timestamp, non-admin fields), including `pending`/`rejected`. It returns an empty list without a token.
- Losing the token loses tracking; server-side email receipts are a possible future addition.

### Derived fields

```json
{
  "name": "avatar_hash", "type": "text", "public": true,
  "derived": { "from": "email", "digest": "md5", "encoding": "hex", "normalize": "email" }
}
```

`digest`: `none|md5|sha256`; `encoding`: `none|hex|base32|base64`; `normalize`: `none|email` (trim + lowercase). Derived fields are never accepted from clients, are stripped from the public form schema, and are computed in results. Gravatar uses `md5` + `hex` + `email`.

### Pinning

Pinning is a normal custom status (`pinned`, `public: true`) rather than a payload flag. Public clients fetch `GET /api/forms/{slug}/results?status=pinned` separately from `status=approved`, render pinned comments first, and unpinning means changing the status back to `approved`.

## Configuration Reference

### Core & Proxy

| Variable | Default | Description |
| --- | --- | --- |
| `DATABASE_URL` / `DATABASE_URL_FILE` | *(required in prod)* | PostgreSQL URL in prod; SQLite in local dev |
| `APP_URL` | `https://forms.example.com` | Canonical origin (pins production `same_origin_ok` & email links) |
| `CORS_ALLOW_ORIGINS` | *(empty / fail-closed in prod)* | Comma-separated origins allowed on `/api/forms/*` and `/api/form-groups/*` |
| `TRUST_PROXY` | `false` (`true` in Compose) | Read `X-Real-IP` / `X-Forwarded-For` **only** behind trusted Nginx |
| `COOKIE_SECURE` | `true` in prod | Mark session cookies `Secure` |
| `ADMIN_STATIC_DIR` | `web/dist` | Directory containing built Vite SPA assets |

### Retention & Rate Limits

| Variable | Default | Description |
| --- | --- | --- |
| `OUTBOX_RETENTION_DAYS` | `30` | Keep sent/failed email outbox rows (`0` disables cleanup) |
| `WEBHOOK_DELIVERY_RETENTION_DAYS` | `30` | Keep completed/failed webhook deliveries & events (`0` disables cleanup) |
| `WEBHOOK_MAX_CHAIN_DEPTH` | `5` | Max chained event depth for Webhook loop prevention |
| `DELETED_SUBMISSION_GRACE_DAYS` | `30` | Days before soft-deleted submissions are auto-purged (`0` disables) |
| `AUDIT_RETENTION_DAYS` | `180` | Keep audit logs (`0` disables cleanup) |
| `SUBMISSION_RETENTION_DAYS` | `0` | Keep submissions (`0` keeps forever) |
| `FORM_COUNTER_RECONCILE_HOURS` | `24` | Recompute per-form submission/pending counters (`0` disables); manual repair via `POST /api/admin/forms/{id}/reconcile-counters`. |
| `LOGIN_GLOBAL_PER_MIN` | `300` | Global login attempt cap across all IPs |

### Optional Integrations

- **Cap Challenge**: `CAP_ENABLED=true`, `CAP_VERIFY_URL=https://.../<sitekey>/siteverify`, `CAP_SECRET` (or `CAP_SECRET_FILE`), optional `CAP_SITEKEY`.
- **SMTP Email**: `EMAIL_ENABLED=true`, `SMTP_HOST`, `SMTP_PORT`, `SMTP_USERNAME`, `SMTP_PASSWORD` (or `SMTP_PASSWORD_FILE`), `SMTP_FROM` (used by Webhook `send_email` actions).
- **Webhook Pipelines**: `WEBHOOK_ALLOWED_HOSTS` (recommended allow-list) and `RFORM_WEBHOOK_*` secrets in `./webhooks.env` (or `./hooks.env`) — see [WEBHOOKS.md](WEBHOOKS.md).
- **Redis / Valkey Cache**: `CACHE_ENABLED=true` (set `false` or empty `REDIS_URL` to disable), `REDIS_URL` (or `REDIS_URL_FILE`), `REDIS_POOL_SIZE` (default `16`).

## Cache

rform uses Loco's optional Redis cache driver (`cache_redis`). Local development uses `Null`; production can use Redis or Valkey over a private network (`redis://`, without TLS).

```yaml
cache:
  kind: Redis
  uri: redis://redis:6379/0
  max_size: 16
```

Only anonymous public result pages (first 3 pages with standard page sizes `10`/`20`/`50`, 15 s TTL) are cached. Invalidation writes a fresh generation key, and reads/writes enforce a `150 ms` timeout plus a `10 s` circuit breaker so Redis outages fall back immediately to PostgreSQL. Authenticated results, admin fields, submission details, admin lists and exports are never cached.

```env
CACHE_ENABLED=true
REDIS_URL=redis://redis:6379/0
REDIS_POOL_SIZE=16
```

Use a dedicated Redis database. Loco's Redis cache has no key prefix and `clear()` performs `FLUSHDB`; do not share it with Cap or another application.

## Security Design

- **Strict Headers & CSP**: No `unsafe-inline` in `script-src` or `style-src`; `Permissions-Policy` and CSP pass through from rform, while HSTS, `X-Content-Type-Options: nosniff`, `X-Frame-Options` and `Referrer-Policy` are emitted by the provided Nginx server block (`rform-security-headers.conf`). The app itself sends `X-Frame-Options: sameorigin` plus CSP `frame-ancestors 'none'` when accessed directly; Nginx upgrades that to `DENY`.
- **Session & CSRF**: `HttpOnly; SameSite=Lax; Path=/api/admin` cookies, constant-time `X-CSRF-Token` validation, `Origin` / `Sec-Fetch-Site` verification pinned to `APP_URL` in production, and full session + CSRF rotation on password change.
- **Brute-force & DoS Resilience**: Timing-safe Argon2 verification behind a bounded semaphore + capped Tokio blocking pool, sharded bounded sliding-window rate limits (per-IP, per-form, per-account, global login, failed token auth, per-admin export/bulk), and route-level body limits (`16 KiB` public / `64 KiB` admin).
- **SSRF & Secret Isolation**: Outbound Webhook URLs require HTTPS on port 443 by default and reject private/loopback/CGNAT/mapped-IPv6/local hosts, pin DNS-resolved IPs per request, disable redirects, cap streamed response bodies, sign outbound requests with HMAC-SHA256, and restrict secrets strictly to `RFORM_WEBHOOK_*` (or legacy `RFORM_HOOK_*`). Exceptions must be opted into explicitly: `WEBHOOK_ALLOW_INSECURE=true` (plain HTTP / non-443 for local testing) or `WEBHOOK_ALLOWED_HOSTS` (explicit host allow-list; may include `host:port`).
- **Output Safety**: Shared HTML escaping for emails and snippets, CSV formula-injection neutralization (`=`, `+`, `-`, `@`), and query-less Nginx admin access logging.

## Testing & Verification

```bash
# Rust formatting, lint, and unit/integration tests
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --locked

# Frontend TypeScript check & production build
npm --prefix web run build

# End-to-end smoke test against a running local instance (requires jq)
cargo run -- start
# Set this when your bootstrap password is not the smoke-test default.
RFORM_ADMIN_PASSWORD='your-admin-password' ./scripts/smoke.sh
```

`scripts/smoke.sh` refuses non-loopback `RFORM_BASE` unless `RFORM_ALLOW_REMOTE=1`, exercises login/CSRF/forms/submissions/`admin_only` isolation/public results/API tokens/CORS/audit/outbox, and cleans up its temporary fixtures.

## Publishing Docker Images (GHCR)

`.github/workflows/docker.yml` builds PR images without registry credentials and publishes tagged/branch images to GHCR (`ghcr.io/<owner>/rform`) using the built-in `GITHUB_TOKEN` with SBOM and provenance attestations:

```bash
git tag v0.2.0
git push origin v0.2.0
```

Pin production deployments to an immutable version tag or `@sha256:` digest rather than `:latest`.

## Upgrading & Known Limits

- **Server upgrades**: Follow [UPGRADING.md](UPGRADING.md) before updating production containers or Nginx snippets.
- **Known limits**:
  - Background workers (`webhook_deliveries`, `email_outbox`, `form_group_apply`) use database leases/unique idempotency keys safe for multi-replica deployments, while in-process rate limiting is per-instance (use Nginx/edge rate limiting when running multiple replicas).
  - Redis cache uses plain `redis://` (no TLS feature enabled) and is intended for private internal networks.
  - Admin 2FA/WebAuthn is not yet implemented.
  - `chrono` and `unsafe-libyaml` are currently unmaintained transitive dependencies ([RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543), [RUSTSEC-2024-0449](https://rustsec.org/advisories/RUSTSEC-2024-0449)); no fixed upstream release exists yet. CI runs `cargo audit` on every push — re-check with `cargo audit` before releases.
  - Loco currently pins `axum-extra 0.10` while rform uses `0.12`; both resolve in the lockfile and are compiled. Revisit when Loco upgrades.

## License

MIT — see [LICENSE](LICENSE).
