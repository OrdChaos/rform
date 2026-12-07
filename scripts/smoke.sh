#!/usr/bin/env bash
set -euo pipefail

BASE="${RFORM_BASE:-http://127.0.0.1:5150}"
EMAIL="${RFORM_ADMIN_EMAIL:-admin@rform.local}"
PASSWORD="${RFORM_ADMIN_PASSWORD:-rform-local-test-123}"
COOKIE="$(mktemp)"
trap 'rm -f "$COOKIE"' EXIT

curl -fsS "$BASE/_health" >/dev/null
code=$(curl -sS -o /dev/null -w '%{http_code}' "$BASE/")
test "$code" = "303"
curl -fsS "$BASE/admin/login" >/dev/null
curl -fsS -D /tmp/rform-smoke-login.headers -c "$COOKIE" -b "$COOKIE" -X POST "$BASE/admin/login" \
  --data-urlencode "email=$EMAIL" --data-urlencode "password=$PASSWORD" >/dev/null

curl -fsS -b "$COOKIE" "$BASE/admin/forms" >/tmp/rform-smoke-forms.html
csrf=$(grep -o 'name="_csrf" value="[^"]*"' /tmp/rform-smoke-forms.html | head -1 | sed 's/.*value="//;s/"//')
test -n "$csrf"

slug="smoke-$(date +%s)"
curl -fsS -b "$COOKIE" -X POST "$BASE/admin/forms" \
  --data-urlencode "_csrf=$csrf" \
  --data-urlencode "field_count=2" \
  --data-urlencode "name=Smoke Test" \
  --data-urlencode "slug=$slug" \
  --data-urlencode 'field_0_name=name' \
  --data-urlencode 'field_0_label=Name' \
  --data-urlencode 'field_0_type=text' \
  --data-urlencode 'field_0_required=1' \
  --data-urlencode 'field_0_max_length=100' \
  --data-urlencode 'field_1_name=message' \
  --data-urlencode 'field_1_label=Message' \
  --data-urlencode 'field_1_type=textarea' \
  --data-urlencode 'field_1_required=1' \
  --data-urlencode 'field_1_max_length=1000' \
  --data-urlencode 'honeypot=_gotcha' \
  --data-urlencode "is_active=1" >/dev/null

curl -fsS -X POST "$BASE/api/forms/$slug/submit" \
  -H 'Content-Type: application/json' \
  -d '{"name":"smoke","message":"ok"}' >/dev/null

code=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$BASE/api/forms/$slug/submit" \
  -H 'Content-Type: application/json' -d '{"name":"","message":""}')
test "$code" = "400"

grep -qi 'httponly' /tmp/rform-smoke-login.headers
grep -qi 'samesite=lax' /tmp/rform-smoke-login.headers
headers=$(curl -sSI "$BASE/admin/login")
for header in content-security-policy strict-transport-security x-content-type-options x-frame-options; do
  grep -qi "^$header:" <<<"$headers"
done
code=$(curl -sS -o /dev/null -w '%{http_code}' "$BASE/admin/forms")
test "$code" = "303"
code=$(curl -sS -o /dev/null -w '%{http_code}' -b "$COOKIE" -X POST "$BASE/admin/forms" --data-urlencode 'name=x' --data-urlencode 'slug=x')
test "$code" = "403"
cors=$(curl -sSI -X OPTIONS "$BASE/api/forms/$slug/submit" -H 'Origin: https://www.ordchaos.com' -H 'Access-Control-Request-Method: POST' -H 'Access-Control-Request-Headers: content-type')
grep -qi 'access-control-allow-origin: https://www.ordchaos.com' <<<"$cors"
curl -fsS -b "$COOKIE" "$BASE/admin/audit" >/dev/null
curl -fsS -b "$COOKIE" "$BASE/admin/outbox" >/dev/null
code=$(curl -sS -o /dev/null -w '%{http_code}' -b "$COOKIE" -X POST "$BASE/admin/logout" --data-urlencode "_csrf=$csrf")
test "$code" = "303"

echo "smoke ok: $slug"
