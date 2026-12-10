use std::collections::HashMap;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use chrono::Utc;
use loco_rs::controller::middleware::remote_ip::RemoteIP;
use loco_rs::environment::Environment;
use loco_rs::prelude::*;
use sea_orm::{Condition, TransactionTrait};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::models::{form_groups, forms, submissions};
use crate::services::{
    api_tokens, cache, challenge, cursor, events, form_counters, ratelimit, schema,
    settings::FormSettings, statuses, submission_tokens, webhooks,
};

const MAX_BODY: usize = 16 * 1024;

/// Prevents control characters from forging additional log lines.
fn log_safe(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect()
}

/// Accepts a client-generated anonymous submitter token. Tokens are bearer
/// capabilities: the server only ever stores their SHA-256 hash.
///
/// Returns `Ok(None)` when the header is absent/empty, `Ok(Some(hex))` when
/// valid, and `Err(())` when present but malformed.
fn submitter_token(headers: &HeaderMap) -> std::result::Result<Option<String>, ()> {
    let Some(header_val) = headers.get("x-submitter-token") else {
        return Ok(None);
    };
    let raw = header_val.to_str().map_err(|_| ())?.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.len() < 32 || raw.len() > 128 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(());
    }
    Ok(Some(raw.to_ascii_lowercase()))
}

pub fn routes() -> Routes {
    Routes::new()
        .get("/api/forms/{slug}", form_meta)
        .options("/api/forms/{slug}", preflight)
        .get("/api/forms/{slug}/results", results)
        .options("/api/forms/{slug}/results", preflight)
        .get("/api/forms/{slug}/submissions/mine", mine)
        .options("/api/forms/{slug}/submissions/mine", preflight)
        .post("/api/forms/{slug}/submit", submit)
        .options("/api/forms/{slug}/submit", preflight)
        .get("/api/form-groups/{group}/forms/{key}", group_form_lookup)
        .options("/api/form-groups/{group}/forms/{key}", preflight)
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

fn allowed_origins(env: &Environment) -> Vec<String> {
    if let Ok(raw) = std::env::var("CORS_ALLOW_ORIGINS") {
        return raw
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string)
            .collect();
    }
    match env {
        Environment::Development | Environment::Test => vec!["http://localhost:4321".to_string()],
        _ => Vec::new(),
    }
}

fn apply_cors_headers(response: &mut Response, request_headers: &HeaderMap, env: &Environment) {
    let headers = response.headers_mut();
    headers.append(header::VARY, HeaderValue::from_static("Origin"));
    let Some(origin) = request_headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    else {
        return;
    };
    let allowed = allowed_origins(env);
    if !allowed.iter().any(|o| o == origin) {
        return;
    }
    if let Ok(origin_val) = HeaderValue::from_str(origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin_val);
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("content-type, authorization, x-submitter-token"),
        );
        headers.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("600"),
        );
    }
}

async fn preflight(State(ctx): State<AppContext>, headers: HeaderMap) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    apply_cors_headers(&mut response, &headers, &ctx.environment);
    response
}

fn json_error(status: StatusCode, code: &str, message: &str, field: Option<&str>) -> Response {
    let mut body = json!({
        "ok": false,
        "code": code,
        "error": message,
    });
    if let Some(field) = field {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("field".to_string(), Value::String(field.to_string()));
        }
    }
    (status, Json(body)).into_response()
}

fn honeypot_triggered(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(_) => true,
    }
}

fn wants_redirect(content_type: &str, headers: &HeaderMap, redirect_url: &str) -> bool {
    if redirect_url.trim().is_empty()
        || !content_type.starts_with("application/x-www-form-urlencoded")
    {
        return false;
    }
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    !accept.contains("application/json")
}

#[derive(Deserialize, Default)]
struct ResultsQuery {
    page: Option<u64>,
    limit: Option<u64>,
    status: Option<String>,
    cursor: Option<String>,
}

fn results_response(body: Value) -> Response {
    let mut response = (StatusCode::OK, Json(body)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Authorization"));
    response
}

fn results_json_error(status: StatusCode, code: &str, message: &str) -> Response {
    let mut response = json_error(status, code, message, None);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Authorization"));
    response
}

async fn results(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    remote: RemoteIP,
    Query(query): Query<ResultsQuery>,
) -> Response {
    let mut response = results_inner(&ctx, &slug, &headers, remote, query).await;
    apply_cors_headers(&mut response, &headers, &ctx.environment);
    response
}

async fn results_inner(
    ctx: &AppContext,
    slug: &str,
    headers: &HeaderMap,
    remote: RemoteIP,
    query: ResultsQuery,
) -> Response {
    let ip = ratelimit::client_ip(headers, remote);
    if !ratelimit::allow(&format!("results:{ip}"), 120, Duration::from_secs(60)) {
        return results_json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many requests",
        );
    }

    let token = match api_tokens::bearer(headers) {
        Some(raw) => match api_tokens::authenticate(&ctx.db, &raw).await {
            Ok(Some(auth)) => Some(auth),
            Ok(None) => {
                tracing::warn!(ip = %ip, slug = %log_safe(slug), "invalid api token on results endpoint");
                if !ratelimit::allow(
                    &format!("results_auth_fail:{ip}"),
                    10,
                    Duration::from_secs(60),
                ) {
                    return results_json_error(
                        StatusCode::TOO_MANY_REQUESTS,
                        "rate_limited",
                        "too many invalid token attempts",
                    );
                }
                return results_json_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_token",
                    "invalid or expired token",
                );
            }
            Err(e) => {
                tracing::warn!(error = %e, "api token authentication failed");
                return results_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "authentication failed",
                );
            }
        },
        None => None,
    };

    let (authenticated, include_admin_fields) = match token.as_ref() {
        Some(auth) => {
            if !api_tokens::has_scope(&auth.token, api_tokens::SCOPE_RESULTS_READ) {
                return results_json_error(
                    StatusCode::FORBIDDEN,
                    "insufficient_scope",
                    "token lacks results:read",
                );
            }
            (
                true,
                api_tokens::has_scope(&auth.token, api_tokens::SCOPE_RESULTS_ADMIN_FIELDS),
            )
        }
        None => (false, false),
    };

    let Some(form) = forms::Entity::find()
        .filter(forms::Column::Slug.eq(slug))
        .filter(forms::Column::ArchivedAt.is_null())
        .one(&ctx.db)
        .await
        .ok()
        .flatten()
    else {
        return results_json_error(StatusCode::NOT_FOUND, "not_found", "form not found");
    };
    if !form.is_active {
        return results_json_error(StatusCode::NOT_FOUND, "not_found", "form not found");
    }
    let settings = FormSettings::from_value(&form.settings);
    if !settings.public_results {
        return results_json_error(StatusCode::NOT_FOUND, "not_found", "form not found");
    }

    let status_views = statuses::views(&settings);
    let visible_statuses: Vec<String> = status_views
        .iter()
        .filter(|status| {
            if authenticated {
                status.admin_read
            } else {
                status.public_read
            }
        })
        .map(|status| status.key.clone())
        .collect();
    let limit = query.limit.unwrap_or(20).clamp(1, 50);
    let page = query.page.unwrap_or(1).max(1);
    let cursor_raw = query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let cursor_mode = cursor_raw.is_some();
    let cursor_pos = match cursor_raw {
        Some(raw) => match cursor::decode(raw) {
            Some(pos) => Some(pos),
            None => {
                return results_json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_cursor",
                    "invalid cursor",
                );
            }
        },
        None => None,
    };

    if visible_statuses.is_empty() {
        return results_response(json!({
            "ok": true,
            "form": {
                "id": form.id,
                "slug": form.slug,
                "name": form.name,
                "description": form.description,
            },
            "authenticated": authenticated,
            "restricted_fields": include_admin_fields,
            "statuses": [],
            "results": [],
            "pagination": if cursor_mode {
                Value::Null
            } else {
                json!({
                    "page": 1,
                    "page_size": limit,
                    "total_pages": 1,
                    "total_count": 0,
                })
            },
            "next_cursor": Value::Null,
            "has_more": false,
        }));
    }
    let exposed_statuses: Vec<&statuses::StatusView> = status_views
        .iter()
        .filter(|status| {
            if authenticated {
                status.admin_read
            } else {
                status.public_read
            }
        })
        .collect();

    let status_filter = query.status.unwrap_or_default().trim().to_string();
    if !status_filter.is_empty() && !visible_statuses.iter().any(|s| s == &status_filter) {
        return results_json_error(
            StatusCode::BAD_REQUEST,
            "invalid_status",
            "status is not visible",
        );
    }

    let schema = schema::parse_schema(&form.schema).ok();
    let public_fields: Vec<&schema::Field> = schema
        .as_ref()
        .map(|s| {
            s.fields
                .iter()
                .filter(|f| {
                    if include_admin_fields {
                        true
                    } else {
                        // Anonymous callers only see fields explicitly marked
                        // public; admin_only fields are never exposed.
                        !f.admin_only && f.public
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    // Only anonymous, page-based, first-three-page reads with standard page
    // sizes are cacheable. Tokens, cursor pages, admin fields, custom limits
    // and later pages intentionally bypass the cache.
    let cache_key = if !authenticated && !cursor_mode && cache::query_is_cacheable(page, limit) {
        let version = cache::results_version(ctx, &form.id).await;
        let key = cache::results_key(&form, version, &status_filter, page, limit);
        if let Some(body) = cache::get_json(ctx, &key).await {
            return results_response(body);
        }
        Some(key)
    } else {
        None
    };

    let mut base = submissions::Entity::find()
        .filter(submissions::Column::FormId.eq(form.id.clone()))
        .filter(submissions::Column::DeletedAt.is_null())
        .filter(submissions::Column::Status.is_in(visible_statuses));
    if !status_filter.is_empty() {
        base = base.filter(submissions::Column::Status.eq(status_filter));
    }

    let (rows, pagination, next_cursor) = if let Some((last_created_at, last_id)) = cursor_pos {
        base = base.filter(
            Condition::any()
                .add(submissions::Column::CreatedAt.lt(last_created_at))
                .add(
                    Condition::all()
                        .add(submissions::Column::CreatedAt.eq(last_created_at))
                        .add(submissions::Column::Id.lt(last_id)),
                ),
        );
        let mut rows = match base
            .order_by_desc(submissions::Column::CreatedAt)
            .order_by_desc(submissions::Column::Id)
            .limit(limit + 1)
            .all(&ctx.db)
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "public results cursor query failed");
                return results_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "could not load results",
                );
            }
        };
        let has_more = rows.len() as u64 > limit;
        if has_more {
            rows.truncate(limit as usize);
        }
        let next = if has_more {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (rows, Value::Null, next)
    } else {
        let total_count = match base.clone().count(&ctx.db).await {
            Ok(count) => count,
            Err(e) => {
                tracing::warn!(error = %e, "public results count failed");
                return results_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "could not load results",
                );
            }
        };
        let total_pages = total_count.div_ceil(limit).max(1);
        let page = page.min(total_pages.max(1));
        let offset = (page - 1) * limit;
        let rows = if total_count == 0 {
            Vec::new()
        } else {
            match base
                .order_by_desc(submissions::Column::CreatedAt)
                .order_by_desc(submissions::Column::Id)
                .offset(offset)
                .limit(limit)
                .all(&ctx.db)
                .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!(error = %e, "public results query failed");
                    return results_json_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal_error",
                        "could not load results",
                    );
                }
            }
        };
        let has_more = page < total_pages;
        let next = if has_more {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (
            rows,
            json!({
                "page": page,
                "page_size": limit,
                "total_pages": total_pages,
                "total_count": total_count,
            }),
            next,
        )
    };

    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let payload = row.payload.as_object().cloned().unwrap_or_default();
            let mut fields = Map::new();
            for field in &public_fields {
                if field.derived.is_some() {
                    if let Some(value) = schema::derived_value(field, &payload) {
                        fields.insert(field.name.clone(), value);
                    }
                } else if let Some(value) = payload.get(&field.name) {
                    if !value.is_null() {
                        fields.insert(field.name.clone(), value.clone());
                    }
                }
            }
            json!({
                "id": row.id,
                "created_at": row.created_at,
                "status": row.status,
                "status_label": statuses::label(&settings, &row.status),
                "fields": fields,
            })
        })
        .collect();

    let has_more = next_cursor.is_some();
    let body = json!({
        "ok": true,
        "form": {
            "id": form.id,
            "slug": form.slug,
            "name": form.name,
            "description": form.description,
        },
        "authenticated": authenticated,
        "restricted_fields": include_admin_fields,
        "statuses": exposed_statuses,
        "results": items,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": has_more,
    });
    if let Some(key) = cache_key {
        cache::put_json(ctx, &key, &body).await;
    }
    results_response(body)
}

async fn form_meta(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    remote: RemoteIP,
) -> Response {
    let mut response = form_meta_inner(&ctx, &slug, &headers, remote).await;
    apply_cors_headers(&mut response, &headers, &ctx.environment);
    response
}

async fn form_meta_inner(
    ctx: &AppContext,
    slug: &str,
    headers: &HeaderMap,
    remote: RemoteIP,
) -> Response {
    let ip = ratelimit::client_ip(headers, remote);
    if !ratelimit::allow(&format!("meta:global:{ip}"), 120, Duration::from_secs(60)) {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many requests",
            None,
        );
    }

    let Some(form) = forms::Entity::find()
        .filter(forms::Column::Slug.eq(slug))
        .filter(forms::Column::ArchivedAt.is_null())
        .one(&ctx.db)
        .await
        .ok()
        .flatten()
        .filter(|f| f.is_active)
    else {
        return json_error(StatusCode::NOT_FOUND, "not_found", "form not found", None);
    };
    let settings = FormSettings::from_value(&form.settings);
    let provider = match challenge::provider_for(&settings) {
        Ok(provider) => provider,
        Err(e) => {
            tracing::error!(error = %e, form = %form.slug, "invalid challenge provider");
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "challenge_unavailable",
                "challenge unavailable",
                None,
            );
        }
    };
    let mut public_schema = form.schema.clone();
    if let Some(fields) = public_schema
        .get_mut("fields")
        .and_then(Value::as_array_mut)
    {
        fields.retain(|field| {
            field.get("admin_only").and_then(Value::as_bool) != Some(true)
                && field.get("derived").is_none_or(Value::is_null)
        });
    }

    let challenge = provider.map(|p| p.public_config()).unwrap_or(Value::Null);
    let body = json!({
        "ok": true,
        "slug": form.slug,
        "name": form.name,
        "description": form.description,
        "schema": public_schema,
        "public_results": settings.public_results,
        "statuses": statuses::views(&settings)
            .into_iter()
            .filter(|status| status.public_read)
            .collect::<Vec<_>>(),
        "challenge": challenge,
    });
    form_meta_response(body)
}

fn form_meta_response(body: Value) -> Response {
    let mut response = (StatusCode::OK, Json(body)).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=15"),
    );
    response
}

async fn submit(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    remote: RemoteIP,
    body: Bytes,
) -> Result<Response> {
    let mut response = submit_inner(&ctx, &slug, &headers, remote, body).await?;
    apply_cors_headers(&mut response, &headers, &ctx.environment);
    Ok(response)
}

async fn submit_inner(
    ctx: &AppContext,
    slug: &str,
    headers: &HeaderMap,
    remote: RemoteIP,
    body: Bytes,
) -> Result<Response> {
    if body.len() > MAX_BODY {
        return Ok(json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "payload too large",
            None,
        ));
    }

    let ip = ratelimit::client_ip(headers, remote);
    if !ratelimit::allow(&format!("submit:global:{ip}"), 60, Duration::from_secs(60)) {
        return Ok(json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many requests",
            None,
        ));
    }

    let Some(form) = forms::Entity::find()
        .filter(forms::Column::Slug.eq(slug))
        .filter(forms::Column::ArchivedAt.is_null())
        .one(&ctx.db)
        .await?
        .filter(|f| f.is_active)
    else {
        return Ok(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "form not found",
            None,
        ));
    };

    // Per-form rate limit keyed by existing form.id so random nonexistent slugs
    // cannot exhaust rate-limiter memory.
    if !ratelimit::allow(
        &format!("submit:{}:{ip}", form.id),
        10,
        Duration::from_secs(60),
    ) {
        return Ok(json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many requests",
            None,
        ));
    }

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let mut payload: Map<String, Value> = if content_type.starts_with("application/json") {
        match serde_json::from_slice::<Value>(&body) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                return Ok(json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_body",
                    "body must be an object",
                    None,
                ));
            }
            Err(_) => {
                return Ok(json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    "invalid json",
                    None,
                ));
            }
        }
    } else if content_type.starts_with("application/x-www-form-urlencoded") {
        match serde_urlencoded::from_bytes::<HashMap<String, String>>(&body) {
            Ok(values) => values
                .into_iter()
                .map(|(key, value)| (key, Value::String(value)))
                .collect(),
            Err(_) => {
                return Ok(json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_form",
                    "invalid form data",
                    None,
                ));
            }
        }
    } else {
        return Ok(json_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "unsupported content type",
            None,
        ));
    };

    let settings = FormSettings::from_value(&form.settings);
    let form_schema = match schema::parse_schema(&form.schema) {
        Ok(parsed) => parsed,
        Err(e) => {
            tracing::error!(error = %e, form = %form.slug, "invalid form schema");
            return Ok(json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "invalid_schema",
                "invalid form schema",
                None,
            ));
        }
    };

    // Step 3: Optional short-lived scoped admin submission authentication (`rform_sub_*`).
    // Never trusts payload fields; only backend-verified token hashes grant admin context.
    let auth_ctx = match api_tokens::bearer(headers) {
        Some(raw) => match submission_tokens::verify_for_form(&ctx.db, &raw, &form).await {
            Ok(submission_tokens::VerifyOutcome::Valid(verified)) => webhooks::SubmitAuthContext {
                is_admin: true,
                admin_id: Some(verified.admin_id),
                allow_admin_fields: verified.allow_admin_fields,
                token_id: Some(verified.token_id),
            },
            Ok(submission_tokens::VerifyOutcome::Expired) => {
                return Ok(results_json_error(
                    StatusCode::UNAUTHORIZED,
                    "admin_token_expired",
                    "admin submission token expired",
                ));
            }
            Ok(submission_tokens::VerifyOutcome::ScopeMismatch) => {
                return Ok(results_json_error(
                    StatusCode::FORBIDDEN,
                    "admin_token_scope_mismatch",
                    "admin submission token is not authorized for this form",
                ));
            }
            Ok(submission_tokens::VerifyOutcome::Invalid) => {
                if !ratelimit::allow(
                    &format!("submit_auth_fail:{ip}"),
                    10,
                    Duration::from_secs(60),
                ) {
                    return Ok(results_json_error(
                        StatusCode::TOO_MANY_REQUESTS,
                        "rate_limited",
                        "too many invalid token attempts",
                    ));
                }
                return Ok(results_json_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_admin_token",
                    "invalid or revoked admin submission token",
                ));
            }
            Err(e) => {
                tracing::warn!(error = %e, "submission admin token verification failed");
                return Ok(results_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "authentication failed",
                ));
            }
        },
        None => webhooks::SubmitAuthContext::default(),
    };

    let honeypot = settings.honeypot.trim();
    if !honeypot.is_empty() && honeypot_triggered(payload.get(honeypot)) {
        if wants_redirect(content_type, headers, &settings.success_redirect_url) {
            return Ok(Redirect::to(&settings.success_redirect_url).into_response());
        }
        // Return a synthetic UUID matching normal responses so bots cannot fingerprint the honeypot.
        let fake_id = Uuid::new_v4().to_string();
        return Ok((StatusCode::OK, Json(json!({"ok": true, "id": fake_id}))).into_response());
    }

    // Step 4: Cap / challenge verification.
    let challenge_provider = match challenge::provider_for(&settings) {
        Ok(provider) => provider,
        Err(e) => {
            tracing::error!(error = %e, form = %form.slug, "invalid challenge provider");
            return Ok(json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "challenge_unavailable",
                "challenge unavailable",
                None,
            ));
        }
    };
    if let Some(provider) = challenge_provider {
        if !provider.available() {
            tracing::error!(
                form = %form.slug,
                provider = provider.id(),
                "form requires a challenge provider that is not enabled"
            );
            return Ok(json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "captcha_unavailable",
                "captcha unavailable",
                None,
            ));
        }
        let token = payload
            .get("challenge_token")
            .or_else(|| payload.get("cap_token"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !provider.verify(&token).await {
            let (code, field) = if provider.id() == "cap" {
                ("captcha_failed", "cap_token")
            } else {
                ("challenge_failed", "challenge_token")
            };
            return Ok(json_error(StatusCode::FORBIDDEN, code, code, Some(field)));
        }
    }

    payload.remove("cap_token");
    payload.remove("challenge_token");
    if !honeypot.is_empty() {
        payload.remove(honeypot);
    }

    // Step 5: Preliminary field check & admin_only strip/reject policy before pre-hooks.
    let reject_unauth_admin_fields = settings.admin_only_policy.eq_ignore_ascii_case("reject");
    let draft_payload = match schema::prepare_draft_payload(
        &form_schema,
        &payload,
        auth_ctx.allow_admin_fields,
        reject_unauth_admin_fields,
    ) {
        Ok(draft) => draft,
        Err(err) => {
            let status = if err.code == "admin_field_forbidden" {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            return Ok(json_error(status, err.code, &err.message, Some(&err.field)));
        }
    };

    // Step 6: Synchronous serial `before_submission_create` pre-hooks.
    let post_hook_draft = match webhooks::run_before_submission_create(
        &ctx.db,
        &form,
        &form_schema,
        &settings,
        draft_payload,
        &auth_ctx,
    )
    .await
    {
        webhooks::PreHookOutcome::Allow(updated) => updated,
        webhooks::PreHookOutcome::Reject {
            status,
            code,
            message,
            field,
        } => {
            let http_status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
            let mut resp = json_error(http_status, &code, &message, Some(&field));
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return Ok(resp);
        }
    };

    // Step 7: Final schema validation + mandatory HTML sanitization before INSERT.
    let sanitized = match schema::validate_and_sanitize_payload_full(
        &form_schema,
        &post_hook_draft,
        auth_ctx.allow_admin_fields,
        &settings.sanitize_profiles,
    ) {
        Ok(sanitized) => sanitized,
        Err(err) => {
            return Ok(json_error(
                StatusCode::BAD_REQUEST,
                err.code,
                &err.message,
                Some(&err.field),
            ));
        }
    };

    let id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(512).collect::<String>());
    let submitter_hash = match submitter_token(headers) {
        Ok(token) => token.map(|t| crate::services::auth::hash_token(&t)),
        Err(()) => {
            return Ok(json_error(
                StatusCode::BAD_REQUEST,
                "invalid_submitter_token",
                "X-Submitter-Token must be 32-128 hex characters",
                None,
            ));
        }
    };

    let actor = if let Some(admin_id) = auth_ctx.admin_id.as_deref() {
        events::EventActor::admin(admin_id.to_string())
    } else {
        events::EventActor::public()
    };

    let sub_model = submissions::Model {
        id: id.clone(),
        form_id: form.id.clone(),
        payload: Value::Object(sanitized.clone()),
        ip: Some(ip),
        user_agent,
        status: statuses::UNREAD.to_string(),
        notes: None,
        created_at: now,
        updated_at: now,
        group_id: form.group_id.clone(),
        submitter_hash,
        status_updated_at: Some(now),
        deleted_at: None,
        version: 1,
    };
    let active: submissions::ActiveModel = sub_model.clone().into();
    let tx = ctx.db.begin().await?;
    submissions::Entity::insert(active).exec(&tx).await?;
    form_counters::on_submission_created(&tx, &form.id, true, now).await;
    events::record(
        &tx,
        events::RecordEvent {
            event_type: events::EVENT_SUBMISSION_CREATED,
            form: &form,
            submission: &sub_model,
            from_status: None,
            to_status: Some(statuses::UNREAD),
            actor,
            reason: None,
            chain_depth: 0,
        },
    )
    .await
    .map_err(|e| Error::string(&e))?;
    tx.commit().await?;
    // New submissions always start in the non-public "new" status, so anonymous
    // public results cannot change until an admin or webhook updates status.
    // All post-insert automation (emails, HTTP calls, status changes) runs
    // asynchronously and in parallel via the transactional submission_events -> webhook pipeline.

    if wants_redirect(content_type, headers, &settings.success_redirect_url) {
        return Ok(Redirect::to(&settings.success_redirect_url).into_response());
    }

    let mut resp = (StatusCode::OK, Json(json!({"ok": true, "id": id}))).into_response();
    if auth_ctx.is_admin {
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        resp.headers_mut()
            .append(header::VARY, HeaderValue::from_static("Authorization"));
    }
    Ok(resp)
}

#[derive(Deserialize, Default)]
struct MineQuery {
    page: Option<u64>,
    limit: Option<u64>,
    cursor: Option<String>,
}

fn mine_response(body: Value) -> Response {
    let mut response = results_response(body);
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("X-Submitter-Token"));
    response
}

async fn mine(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    remote: RemoteIP,
    Query(query): Query<MineQuery>,
) -> Response {
    let mut response = mine_inner(&ctx, &slug, &headers, remote, query).await;
    apply_cors_headers(&mut response, &headers, &ctx.environment);
    response
}

async fn mine_inner(
    ctx: &AppContext,
    slug: &str,
    headers: &HeaderMap,
    remote: RemoteIP,
    query: MineQuery,
) -> Response {
    let ip = ratelimit::client_ip(headers, remote);
    if !ratelimit::allow(&format!("mine:{ip}"), 60, Duration::from_secs(60)) {
        return results_json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many requests",
        );
    }

    let Some(form) = forms::Entity::find()
        .filter(forms::Column::Slug.eq(slug))
        .filter(forms::Column::ArchivedAt.is_null())
        .filter(forms::Column::IsActive.eq(true))
        .one(&ctx.db)
        .await
        .ok()
        .flatten()
    else {
        return results_json_error(StatusCode::NOT_FOUND, "not_found", "form not found");
    };

    let limit = query.limit.unwrap_or(20).clamp(1, 50);
    let cursor_raw = query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let cursor_mode = cursor_raw.is_some();
    let cursor_pos = match cursor_raw {
        Some(raw) => match cursor::decode(raw) {
            Some(pos) => Some(pos),
            None => {
                return results_json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_cursor",
                    "invalid cursor",
                );
            }
        },
        None => None,
    };
    let empty = || {
        mine_response(json!({
            "ok": true,
            "submissions": [],
            "pagination": if cursor_mode {
                Value::Null
            } else {
                json!({ "page": 1, "page_size": limit, "total_pages": 1, "total_count": 0 })
            },
            "next_cursor": Value::Null,
            "has_more": false,
        }))
    };

    let token = match submitter_token(headers) {
        Ok(Some(token)) => token,
        Ok(None) | Err(()) => return empty(),
    };
    let hash = crate::services::auth::hash_token(&token);

    let settings = FormSettings::from_value(&form.settings);
    let author_statuses: Vec<String> = statuses::views(&settings)
        .into_iter()
        .filter(|s| s.author_read)
        .map(|s| s.key)
        .collect();
    if author_statuses.is_empty() {
        return empty();
    }

    let mut base = submissions::Entity::find()
        .filter(submissions::Column::FormId.eq(form.id.clone()))
        .filter(submissions::Column::SubmitterHash.eq(hash))
        .filter(submissions::Column::DeletedAt.is_null())
        .filter(submissions::Column::Status.is_in(author_statuses));
    if let Some((last_created_at, last_id)) = cursor_pos {
        base = base.filter(
            Condition::any()
                .add(submissions::Column::CreatedAt.lt(last_created_at))
                .add(
                    Condition::all()
                        .add(submissions::Column::CreatedAt.eq(last_created_at))
                        .add(submissions::Column::Id.lt(last_id)),
                ),
        );
    }

    let (rows, pagination, next_cursor) = if cursor_mode {
        let mut rows = match base
            .order_by_desc(submissions::Column::CreatedAt)
            .order_by_desc(submissions::Column::Id)
            .limit(limit + 1)
            .all(&ctx.db)
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "mine cursor query failed");
                return results_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "could not load submissions",
                );
            }
        };
        let has_more = rows.len() as u64 > limit;
        if has_more {
            rows.truncate(limit as usize);
        }
        let next = if has_more {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (rows, Value::Null, next)
    } else {
        let total_count = match base.clone().count(&ctx.db).await {
            Ok(count) => count,
            Err(e) => {
                tracing::warn!(error = %e, "mine count failed");
                return results_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "could not load submissions",
                );
            }
        };
        if total_count == 0 {
            return empty();
        }
        let total_pages = std::cmp::max(total_count.div_ceil(limit), 1);
        let page = query.page.unwrap_or(1).max(1).min(total_pages);
        let offset = (page - 1) * limit;
        let rows = match base
            .order_by_desc(submissions::Column::CreatedAt)
            .order_by_desc(submissions::Column::Id)
            .offset(offset)
            .limit(limit)
            .all(&ctx.db)
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "mine query failed");
                return results_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "could not load submissions",
                );
            }
        };
        let has_more = page < total_pages;
        let next = if has_more {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (
            rows,
            json!({
                "page": page,
                "page_size": limit,
                "total_pages": total_pages,
                "total_count": total_count,
            }),
            next,
        )
    };

    let form_schema = schema::parse_schema(&form.schema).ok();
    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let payload = row.payload.as_object().cloned().unwrap_or_default();
            let mut fields = Map::new();
            if let Some(schema) = &form_schema {
                for field in &schema.fields {
                    if field.admin_only {
                        continue;
                    }
                    if field.derived.is_some() {
                        if let Some(value) = schema::derived_value(field, &payload) {
                            fields.insert(field.name.clone(), value);
                        }
                    } else if let Some(value) = payload.get(&field.name) {
                        if !value.is_null() {
                            fields.insert(field.name.clone(), value.clone());
                        }
                    }
                }
            }
            json!({
                "id": row.id,
                "status": row.status,
                "status_label": statuses::label(&settings, &row.status),
                "created_at": row.created_at,
                "fields": fields,
            })
        })
        .collect();

    let has_more = next_cursor.is_some();
    mine_response(json!({
        "ok": true,
        "submissions": items,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": has_more,
    }))
}

async fn group_form_lookup(
    State(ctx): State<AppContext>,
    Path((group, key)): Path<(String, String)>,
    headers: HeaderMap,
    remote: RemoteIP,
) -> Response {
    let mut response = group_form_lookup_inner(&ctx, &group, &key, &headers, remote).await;
    apply_cors_headers(&mut response, &headers, &ctx.environment);
    response
}

async fn group_form_lookup_inner(
    ctx: &AppContext,
    group: &str,
    key: &str,
    headers: &HeaderMap,
    remote: RemoteIP,
) -> Response {
    let ip = ratelimit::client_ip(headers, remote);
    if !ratelimit::allow(&format!("group_lookup:{ip}"), 120, Duration::from_secs(60)) {
        return results_json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many requests",
        );
    }

    let Some(group) = form_groups::Entity::find()
        .filter(form_groups::Column::Slug.eq(group))
        .filter(form_groups::Column::DeletedAt.is_null())
        .one(&ctx.db)
        .await
        .ok()
        .flatten()
    else {
        return results_json_error(StatusCode::NOT_FOUND, "not_found", "form not found");
    };
    let Some(form) = forms::Entity::find()
        .filter(forms::Column::GroupId.eq(group.id))
        .filter(forms::Column::ArchivedAt.is_null())
        .filter(forms::Column::FormKey.eq(key))
        .filter(forms::Column::IsActive.eq(true))
        .one(&ctx.db)
        .await
        .ok()
        .flatten()
    else {
        return results_json_error(StatusCode::NOT_FOUND, "not_found", "form not found");
    };

    let mut response = (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "form": {
                "id": form.id,
                "key": form.form_key,
                "slug": form.slug,
                "name": form.name,
                "description": form.description,
            },
        })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
