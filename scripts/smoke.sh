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

# Create form with custom public status, public_results, and an admin_only field
slug="smoke-$(date +%s)"
form_resp=$(curl -fsS -b "$COOKIE" -X POST "$BASE/api/admin/forms" \
  -H 'Content-Type: application/json' \
  -H "X-CSRF-Token: $csrf" \
  -d "{
    \"name\": \"Smoke Test\",
    \"slug\": \"$slug\",
    \"is_active\": true,
    \"fields\": [
      {\"name\": \"name\", \"label\": \"Name\", \"type\": \"text\", \"required\": true, \"max_length\": 100, \"options\": [], \"admin_only\": false},
      {\"name\": \"message\", \"label\": \"Message\", \"type\": \"textarea\", \"required\": true, \"max_length\": 1000, \"options\": [], \"admin_only\": false},
      {\"name\": \"internal_note\", \"label\": \"Internal Note\", \"type\": \"textarea\", \"required\": false, \"max_length\": 500, \"options\": [], \"admin_only\": true}
    ],
    \"settings\": {
      \"honeypot\": \"_gotcha\",
      \"challenge_provider\": \"\",
      \"notify_emails\": \"\",
      \"success_redirect_url\": \"\",
      \"public_results\": true,
      \"statuses\": [
        {\"key\": \"published\", \"label\": \"已公开\", \"public\": true},
        {\"key\": \"hidden\", \"label\": \"已隐藏\", \"public\": false}
      ],
      \"hooks\": []
    }
  }")
form_id=$(jq -r '.form.id' <<<"$form_resp")
test -n "$form_id"
test "$form_id" != "null"

# Public snippets must not leak admin_only field names
! jq -r '.snippets.html + .snippets.fetch' <<<"$form_resp" | grep -q 'internal_note'

# Valid submission (with extra unknown field & forged admin_only field that must both be stripped)
sub_resp=$(curl -fsS -X POST "$BASE/api/forms/$slug/submit" \
  -H 'Content-Type: application/json' \
  -d '{"name":"smoke","message":"ok","internal_note":"forged","extra_injected":"bad"}')
grep -q '"ok":true' <<<"$sub_resp"
sub_id=$(jq -r '.id' <<<"$sub_resp")
test -n "$sub_id"

# Verify forged admin_only field was stripped on public submit
sub_detail=$(curl -fsS -b "$COOKIE" "$BASE/api/admin/submissions/$sub_id")
! grep -q '"forged"' <<<"$sub_detail"

# Admin PATCH must block tampering with public user fields
code=$(curl -sS -o /dev/null -w '%{http_code}' -b "$COOKIE" -X PATCH "$BASE/api/admin/submissions/$sub_id" \
  -H 'Content-Type: application/json' -H "X-CSRF-Token: $csrf" \
  -d '{"status":"published","payload":{"name":"tampered"}}')
test "$code" = "400"

# Admin PATCH succeeds updating custom status + admin_only field
patch_resp=$(curl -fsS -b "$COOKIE" -X PATCH "$BASE/api/admin/submissions/$sub_id" \
  -H 'Content-Type: application/json' -H "X-CSRF-Token: $csrf" \
  -d '{"status":"published","notes":"checked","payload":{"internal_note":"secret-admin-value"}}')
grep -q '"status_label":"已公开"' <<<"$patch_resp"
grep -q '"secret-admin-value"' <<<"$patch_resp"

# Anonymous public results returns published item WITHOUT admin_only field and includes Vary: Authorization
anon_results=$(curl -fsS -D /tmp/rform-smoke-results.headers "$BASE/api/forms/$slug/results")
grep -qi '^vary:.*authorization' /tmp/rform-smoke-results.headers
grep -q "\"id\":\"$sub_id\"" <<<"$anon_results"
! grep -q 'secret-admin-value' <<<"$anon_results"

# Create external API token with results:read + results:admin_fields
tok_resp=$(curl -fsS -b "$COOKIE" -X POST "$BASE/api/admin/tokens" \
  -H 'Content-Type: application/json' -H "X-CSRF-Token: $csrf" \
  -d '{"name":"smoke-token","scopes":["results:read","results:admin_fields"],"expires_days":30}')
raw_tok=$(jq -r '.token' <<<"$tok_resp")
tok_id=$(jq -r '.record.id' <<<"$tok_resp")
test -n "$raw_tok"

# Authenticated results returns admin_only field
auth_results=$(curl -fsS -H "Authorization: Bearer $raw_tok" "$BASE/api/forms/$slug/results")
grep -q 'secret-admin-value' <<<"$auth_results"

# Revoke token and verify it is immediately rejected with 401
curl -fsS -b "$COOKIE" -X DELETE "$BASE/api/admin/tokens/$tok_id" -H "X-CSRF-Token: $csrf" >/dev/null
code=$(curl -sS -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $raw_tok" "$BASE/api/forms/$slug/results")
test "$code" = "401"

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
