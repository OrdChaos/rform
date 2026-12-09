# rform reverse proxy

Production rule:

```text
client -> [ESA/CDN optional] -> nginx (required) -> rform container -> PostgreSQL
```

rform must not be published directly. The Compose file binds it to
`127.0.0.1:8090` for a host nginx. If nginx runs in Compose instead, use the
same configuration with `upstream rform_app { server app:5150; }` and do not
publish the app port.

Requires **nginx >= 1.25.1** for the `http2 on;` directive used by
`rform-tls.conf` and `rform-origin.conf`.

## Files

```text
rform-limits.conf              http{} rate-limit zones + upstream
rform-proxy-headers.conf       proxy headers, including overwritten XFF
rform-security-headers.conf    HSTS/XCTO/XFO/Referrer-Policy (single emitter)
rform-locations.conf           shared locations and limits
rform-tls.conf                 nginx terminates TLS (no CDN)
rform-origin.conf              HTTPS origin behind ESA (CDN)
esa-realip.conf.example        trusted ESA ranges, copied and edited
```

Copy the snippets into `/etc/nginx/snippets/` or adjust the include paths.

## Security headers

`rform-proxy-headers.conf` hides `Strict-Transport-Security`,
`X-Content-Type-Options`, `X-Frame-Options` and `Referrer-Policy` from the
upstream response so nginx is the **single emitter** and values cannot conflict.
`rform-security-headers.conf` re-adds them. It is included by
`rform-tls.conf`, `rform-origin.conf` and the `@rform_rate_limited` location.

If you put `rform-locations.conf` into your own `server{}` block, add:

```nginx
include /etc/nginx/snippets/rform-security-headers.conf;
```

without it, those four headers disappear (CSP and `Permissions-Policy` still
pass through from rform).

## Default server / unknown hosts

Both `rform-tls.conf` and `rform-origin.conf` include a `default_server` block
that prevents an unconfigured Host/SNI from reaching the app:

- plain HTTP returns `444` (connection closed),
- HTTPS uses `ssl_reject_handshake on;` for unknown SNI,
- the real server has `if ($host != <your-host>) { return 444; }`.

Replace `forms.example.com` / `origin.forms.example.com` everywhere. A copied
but unedited config fails closed instead of serving the wrong site.

## No CDN

Use `rform-tls.conf`. nginx sees the real client directly, terminates TLS, and
overwrites the forwarding headers:

```nginx
proxy_set_header X-Forwarded-For $remote_addr;
proxy_set_header X-Forwarded-Proto $scheme;
```

## ESA/CDN

Use `rform-origin.conf`, copy `esa-realip.conf.example` to
`/etc/nginx/snippets/rform-esa-realip.conf`, fill in the actual ESA ranges, and
keep the include. The include is **mandatory** in the origin config, and
`deny all;` remains active until you add an `allow` for each ESA range. This is
intentional fail-closed behaviour: copying the file without editing it will
either fail `nginx -t` (missing real-IP snippet) or reject all traffic.

Then nginx resolves the client IP before proxying:

```nginx
set_real_ip_from <ESA_CIDR>;
real_ip_header X-Forwarded-For;
real_ip_recursive on;
```

The origin should also be firewalled to ESA addresses. If you skip the real_ip
block, every request reaches rform as the ESA address and per-IP limits are
shared by all users.

## X-Forwarded-Proto

`rform-proxy-headers.conf` always sends `X-Forwarded-Proto $scheme` and no
longer depends on a `map`. With the TLS and origin configs the scheme is
`https`. rform only reads `X-Forwarded-For` / `X-Real-IP` when
`TRUST_PROXY=true`, so keep that set for this topology and never expose port
5150 directly.

## Rate limits

`rform-limits.conf` defines three request zones (per client IP):

| zone | applies to | rate | burst |
| --- | --- | --- | --- |
| `rform_login` | `POST /api/admin/login` | 5 r/m | 5 |
| `rform_submit` | `/api/forms/` | 30 r/m | 20 |
| `rform_group_lookup` | `/api/form-groups/` (public lookup) | 120 r/m | 20 |
| `rform_admin` | `/api/admin/` (all admin API, including export/bulk; only form-group routes get a 128k body cap) | 120 r/m | 40 |

Connection limits (`rform_conn`) apply to admin and asset locations. The app
additionally enforces per-admin export/bulk limits, so the nginx layer is only
a coarse first line of defense.

## Important

- Never use `set_real_ip_from 0.0.0.0/0`.
- Never expose port 5150 publicly.
- Keep `proxy_set_header X-Forwarded-For $remote_addr;`; do not append an
  untrusted client-supplied chain.
- nginx rate limiting is per-IP and runs before rform. The in-process rform
  limiter remains a per-form/login layer.
- `/api/admin/` includes export endpoints that can be expensive; do not remove
  the admin limit block.

## Validate

```bash
sudo nginx -t
curl -I https://forms.example.com/admin/login
curl -X POST https://forms.example.com/api/forms/feedback/submit \
  -H 'Content-Type: application/json' -d '{}'
```

A proxy check must show your real client IP in `X-Real-IP` and a single
`X-Forwarded-For` value. A request with an unknown Host must close the
connection (no response body).
