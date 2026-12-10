# rform admin web (SPA)

React + TypeScript + Vite single-page admin UI for the rform server.

## Serving model

- The SPA **must be served from the same origin as the API** (`/api/...`). It uses
  cookie-authenticated requests with `credentials: 'same-origin'`, and the CSRF
  token returned by the server is kept only in memory.
- `web/dist` is a generated build artifact (gitignored, rebuilt by the Dockerfile
  and served by the Rust server or your reverse proxy). **After changing anything
  under `web/`, rebuild it**:

  ```sh
  cd web
  npm ci        # reproducible install from package-lock.json
  npm run build # tsc -b && vite build -> dist/
  ```

  Use `npm install` only when intentionally changing dependencies (it updates the
  lockfile).

- The Rust server is responsible for security headers (CSP via `secure_headers`).
  Do not add a CSP `<meta>` tag in `index.html`; it would diverge from the
  server policy.

## API contract notes

- Form fields have a boolean `public` flag. Anonymous public results include
  only fields with `public: true`; `admin_only` fields are always excluded.
- `POST /api/admin/account/password` rotates the session cookie and returns a
  new CSRF token (`{ ok, csrf, active_sessions }`). The client must adopt
  `csrf` from that response.
- `GET /api/admin/forms/{id}/submissions/export` is a cookie-authenticated GET
  that accepts `format=csv|json`, `status`, and `q` (excluding soft-deleted
  submissions; search terms are truncated server-side to 200 characters). The
  SPA downloads it via `fetch` (not an `<a href>`) so failures stay in-app.

## Local development

```sh
npm run dev   # Vite dev server on :5173, proxies /api to 127.0.0.1:5150
```

The Vite proxy keeps the browser same-origin during development.
