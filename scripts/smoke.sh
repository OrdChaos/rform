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

# Verify SPA shell & hashed static assets
index_html=$(curl -fsS "$BASE/admin/login")
grep -q '<div id="root"></div>' <<<"$index_html"
js_asset=$(grep -o '/assets/[^"]*\.js' <<<"$index_html" | head -1)
css_asset=$(grep -o '/assets/[^"]*\.css' <<<"$index_html" | head -1)
test -n "$js_asset"
test -n "$css_asset"
curl -fsS -I "$BASE$js_asset" | grep -qi 'immutable'
curl -fsS -I "$BASE$css_asset" | grep -qi 'immutable'

# Verify security headers & strict CSP
headers=$(curl -sSI "$BASE/admin/login")
for header in content-security-policy strict-transport-security x-content-type-options x-frame-options; do
  grep -qi "^$header:" <<<"$headers"
done
! grep -qi "unsafe-inline" <<<"$headers"

# Unauthenticated API returns 401
code=$(curl -sS -o /dev/null -w '%{http_code}' "$BASE/api/admin/forms")
test "$code" = "401"

# Login via JSON API (including uppercase email normalization)
login_resp=$(curl -fsS -D /tmp/rform-smoke-login.headers -c "$COOKIE" -b "$COOKIE" \
  -X POST "$BASE/api/admin/login" \
  -H 'Content-Type: application/json' \
  -d "{\"email\":\"${EMAIL^^}\",\"password\":\"$PASSWORD\"}")
csrf=$(jq -r '.csrf' <<<"$login_resp")
test -n "$csrf"
test "$csrf" != "null"

grep -qi 'httponly' /tmp/rform-smoke-login.headers
grep -qi 'samesite=lax' /tmp/rform-smoke-login.headers
grep -qi 'path=/api/admin' /tmp/rform-smoke-login.headers

# Missing X-CSRF-Token must fail with 403 JSON
code=$(curl -sS -D /tmp/rform-smoke-csrf.headers -o /dev/null -w '%{http_code}' \
  -b "$COOKIE" -X POST "$BASE/api/admin/forms" \
  -H 'Content-Type: application/json' \
  -d '{"name":"x","slug":"x","fields":[],"settings":{}}')
test "$code" = "403"
grep -qi 'content-type: application/json' /tmp/rform-smoke-csrf.headers

# Create form via JSON API
slug="smoke-$(date +%s)"
form_resp=$(curl -fsS -b "$COOKIE" -X POST "$BASE/api/admin/forms" \
  -H 'Content-Type: application/json' \
  -H "X-CSRF-Token: $csrf" \
  -d "{
    \"name\": \"Smoke Test\",
    \"slug\": \"$slug\",
    \"is_active\": true,
    \"fields\": [
      {\"name\": \"name\", \"label\": \"Name\", \"type\": \"text\", \"required\": true, \"max_length\": 100, \"options\": []},
      {\"name\": \"message\", \"label\": \"Message\", \"type\": \"textarea\", \"required\": true, \"max_length\": 1000, \"options\": []}
    ],
    \"settings\": {
      \"honeypot\": \"_gotcha\",
      \"challenge_provider\": \"\",
      \"notify_emails\": \"\",
      \"success_redirect_url\": \"\",
      \"hooks\": []
    }
  }")
form_id=$(jq -r '.form.id' <<<"$form_resp")
test -n "$form_id"
test "$form_id" != "null"

# Valid submission (with extra unknown field that must be stripped)
sub_resp=$(curl -fsS -X POST "$BASE/api/forms/$slug/submit" \
  -H 'Content-Type: application/json' \
  -d '{"name":"smoke","message":"ok","extra_injected":"bad"}')
grep -q '"ok":true' <<<"$sub_resp"
sub_id=$(jq -r '.id' <<<"$sub_resp")
test -n "$sub_id"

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

# CORS preflight & public metadata
cors=$(curl -sSI -X OPTIONS "$BASE/api/forms/$slug/submit" -H "Origin: $ORIGIN" -H 'Access-Control-Request-Method: POST' -H 'Access-Control-Request-Headers: content-type')
grep -qi "access-control-allow-origin: $ORIGIN" <<<"$cors"

meta_cors=$(curl -sSI -X OPTIONS "$BASE/api/forms/$slug" -H "Origin: $ORIGIN" -H 'Access-Control-Request-Method: GET')
grep -qi "access-control-allow-origin: $ORIGIN" <<<"$meta_cors"
curl -fsS "$BASE/api/forms/$slug" | grep -q "\"slug\":\"$slug\""

# Admin JSON list & detail endpoints
curl -fsS -b "$COOKIE" "$BASE/api/admin/forms" | grep -q "\"id\":\"$form_id\""
curl -fsS -b "$COOKIE" "$BASE/api/admin/forms/$form_id/submissions" | grep -q "\"id\":\"$sub_id\""
curl -fsS -b "$COOKIE" "$BASE/api/admin/submissions/$sub_id" | grep -q '"smoke"'
curl -fsS -b "$COOKIE" "$BASE/api/admin/hooks" >/dev/null
curl -fsS -b "$COOKIE" "$BASE/api/admin/audit" >/dev/null
curl -fsS -b "$COOKIE" "$BASE/api/admin/outbox" >/dev/null
curl -fsS -b "$COOKIE" "$BASE/api/admin/me" | grep -q '"authenticated":true'

# Logout
curl -fsS -b "$COOKIE" -X POST "$BASE/api/admin/logout" -H "X-CSRF-Token: $csrf" | grep -q '"ok":true'

echo "smoke ok: $slug"
