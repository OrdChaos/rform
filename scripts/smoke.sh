#!/usr/bin/env bash
set -euo pipefail

BASE="${RFORM_BASE:-http://127.0.0.1:5150}"
EMAIL="${RFORM_ADMIN_EMAIL:-admin@rform.local}"
PASSWORD="${RFORM_ADMIN_PASSWORD:-rform-local-test-123}"
ORIGIN="${RFORM_TEST_ORIGIN:-http://localhost:4321}"
COOKIE="$(mktemp)"
trap 'rm -f "$COOKIE"' EXIT

curl -fsS "$BASE/_health" >/dev/null
code=$(curl -sS -o /dev/null -w '%{http_code}' "$BASE/")
test "$code" = "303"
curl -fsS "$BASE/admin/login" >/dev/null
curl -fsS "$BASE/static/admin.css" >/dev/null
curl -fsS "$BASE/static/admin.js" >/dev/null

# Verify login (including uppercase email normalization)
curl -fsS -D /tmp/rform-smoke-login.headers -c "$COOKIE" -b "$COOKIE" -X POST "$BASE/admin/login" \
  --data-urlencode "email=${EMAIL^^}" --data-urlencode "password=$PASSWORD" >/dev/null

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

# Valid submission (with extra unknown field that must be stripped)
sub_resp=$(curl -fsS -X POST "$BASE/api/forms/$slug/submit" \
  -H 'Content-Type: application/json' \
  -d '{"name":"smoke","message":"ok","extra_injected":"bad"}')
grep -q '"ok":true' <<<"$sub_resp"
grep -q '"id":' <<<"$sub_resp"

# Honeypot submission returns indistinguishable ok+id
hp_resp=$(curl -fsS -X POST "$BASE/api/forms/$slug/submit" \
  -H 'Content-Type: application/json' \
  -d '{"name":"bot","message":"spam","_gotcha":"filled"}')
grep -q '"ok":true' <<<"$hp_resp"
grep -q '"id":' <<<"$hp_resp"

# Validation failure returns 400 with structured code/field
code=$(curl -sS -o /tmp/rform-smoke-err.json -w '%{http_code}' -X POST "$BASE/api/forms/$slug/submit" \
  -H 'Content-Type: application/json' -d '{"name":"","message":""}')
test "$code" = "400"
grep -q '"code":"required"' /tmp/rform-smoke-err.json

# Type confusion on non-string value returns 400
code=$(curl -sS -o /dev/null -w '%{http_code}' -X POST "$BASE/api/forms/$slug/submit" \
  -H 'Content-Type: application/json' -d '{"name":{"nested":true},"message":"ok"}')
test "$code" = "400"

grep -qi 'httponly' /tmp/rform-smoke-login.headers
grep -qi 'samesite=lax' /tmp/rform-smoke-login.headers
grep -qi 'path=/admin' /tmp/rform-smoke-login.headers

headers=$(curl -sSI "$BASE/admin/login")
for header in content-security-policy strict-transport-security x-content-type-options x-frame-options; do
  grep -qi "^$header:" <<<"$headers"
done
! grep -qi "unsafe-inline" <<<"$headers"

code=$(curl -sS -o /dev/null -w '%{http_code}' "$BASE/admin/forms")
test "$code" = "303"
code=$(curl -sS -D /tmp/rform-smoke-csrf.headers -o /dev/null -w '%{http_code}' -b "$COOKIE" -X POST "$BASE/admin/forms" --data-urlencode 'name=x' --data-urlencode 'slug=x')
test "$code" = "403"
grep -qi 'content-type: text/html' /tmp/rform-smoke-csrf.headers

cors=$(curl -sSI -X OPTIONS "$BASE/api/forms/$slug/submit" -H "Origin: $ORIGIN" -H 'Access-Control-Request-Method: POST' -H 'Access-Control-Request-Headers: content-type')
grep -qi "access-control-allow-origin: $ORIGIN" <<<"$cors"

meta_cors=$(curl -sSI -X OPTIONS "$BASE/api/forms/$slug" -H "Origin: $ORIGIN" -H 'Access-Control-Request-Method: GET')
grep -qi "access-control-allow-origin: $ORIGIN" <<<"$meta_cors"
curl -fsS "$BASE/api/forms/$slug" | grep -q "\"slug\":\"$slug\""

curl -fsS -b "$COOKIE" "$BASE/admin/hooks" >/dev/null
curl -fsS -b "$COOKIE" "$BASE/admin/audit" >/dev/null
curl -fsS -b "$COOKIE" "$BASE/admin/outbox" >/dev/null
curl -fsS -b "$COOKIE" "$BASE/admin/account" >/dev/null
code=$(curl -sS -o /dev/null -w '%{http_code}' -b "$COOKIE" -X POST "$BASE/admin/logout" --data-urlencode "_csrf=$csrf")
test "$code" = "303"

echo "smoke ok: $slug"
