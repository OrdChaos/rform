# rform reverse proxy

Production rule:

```text
client -> [ESA/CDN optional] -> nginx (required) -> rform container -> PostgreSQL
```

rform must not be published directly. The Compose file binds it to
`127.0.0.1:8090` for a host nginx. If nginx runs in Compose instead, use the
same configuration with `upstream rform_app { server app:5150; }` and do not
publish the app port.

## Files

```text
rform-limits.conf              http{} rate-limit zones + upstream
rform-proxy-headers.conf       proxy headers, including overwritten XFF
rform-locations.conf           shared locations and limits
rform-tls.conf                 nginx terminates TLS (no CDN)
rform-origin.conf              HTTPS origin behind ESA (CDN)
esa-realip.conf.example        trusted ESA ranges, optional
```

Copy the snippets into `/etc/nginx/snippets/` or adjust the include paths.

## No CDN

Use `rform-tls.conf`. nginx sees the real client directly, terminates TLS, and
sets:

```nginx
proxy_set_header X-Forwarded-For $remote_addr;
```

## ESA/CDN

Use `rform-origin.conf`, copy `esa-realip.conf.example` to
`/etc/nginx/snippets/rform-esa-realip.conf`, fill in the actual ESA ranges, and
include it in the origin server. Then nginx resolves the client IP before
proxying:

```nginx
set_real_ip_from <ESA_CIDR>;
real_ip_header X-Forwarded-For;
real_ip_recursive on;
```

The origin should also be firewalled to ESA addresses. If you skip the real_ip
block, every request reaches rform as the ESA address and per-IP limits are
shared by all users.

## Important

- Never use `set_real_ip_from 0.0.0.0/0`.
- Never expose port 5150 publicly.
- Keep `proxy_set_header X-Forwarded-For $remote_addr;`; do not append an
  untrusted client-supplied chain.
- nginx rate limiting is per-IP and runs before rform. The in-process rform
  limiter remains a per-form/login layer.

## Validate

```bash
sudo nginx -t
curl -I https://forms.example.com/admin/login
curl -X POST https://forms.example.com/api/forms/feedback/submit \
  -H 'Content-Type: application/json' -d '{}'
```

A proxy check must show your real client IP in `X-Real-IP` and a single
`X-Forwarded-For` value.
