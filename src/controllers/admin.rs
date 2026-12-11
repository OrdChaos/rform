use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Component, Path as FsPath, PathBuf};
use std::time::Duration as StdDuration;

use ::cookie::SameSite;
use axum::body::{Body, Bytes};
use axum::extract::{
    ConnectInfo, DefaultBodyLimit, FromRequestParts, Json, Path, Query, Request, State,
};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum_extra::extract::cookie::{Cookie, CookieJar};
use chrono::{Duration, Utc};
use futures_util::stream::try_unfold;
use loco_rs::controller::middleware::remote_ip::RemoteIP;
use loco_rs::environment::Environment;
use loco_rs::prelude::*;
use sea_orm::sea_query::{Expr, ExprTrait, Func, LikeExpr};
use sea_orm::{
    Condition, DatabaseConnection, FromQueryResult, QuerySelect, Select, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use time::Duration as CookieDuration;
use uuid::Uuid;

use crate::models::{
    admins, audit_logs, email_outbox, forms, sessions, submission_events, submissions,
    webhook_deliveries, webhook_endpoints,
};
use crate::services::api_tokens;
use crate::services::auth::{
    constant_time_eq, hash_password_async, hash_token, random_hex, verify_password_timing_safe,
};
use crate::services::cache;
use crate::services::cap;
use crate::services::cursor;
use crate::services::email;
use crate::services::events::{self, EventActor};
use crate::services::form_counters;
use crate::services::html::escape_html;
use crate::services::ratelimit;
use crate::services::sanitize::SanitizeProfileConfig;
use crate::services::schema::{parse_schema, Field, FormSchema};
use crate::services::settings::{validate_redirect_url, FormSettings, StatusDefinition};
use crate::services::statuses;
use crate::services::system_settings;
use crate::services::webhooks;

const SESSION_COOKIE: &str = "rform_session";
const SESSION_COOKIE_PATH: &str = "/api/admin";
const SESSION_HOURS: i64 = 24;
const ADMIN_MAX_BODY: usize = 64 * 1024;
const PAGE_SIZE: u64 = 50;
const MAX_NOTES_LEN: usize = 10_000;
const MIN_PASSWORD_LEN: usize = 12;

fn static_dir() -> PathBuf {
    std::env::var("ADMIN_STATIC_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("web/dist"))
}

fn sanitize_static_rel_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\\') {
        return None;
    }
    let mut clean = PathBuf::new();
    for component in FsPath::new(trimmed).components() {
        match component {
            Component::Normal(part) => clean.push(part),
            _ => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn mime_for_path(path: &FsPath) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn etag_from_meta(meta: &std::fs::Metadata) -> Option<String> {
    let len = meta.len();
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(format!(
        "W/\"{:x}-{:x}-{:x}\"",
        len,
        mtime.as_secs(),
        mtime.subsec_nanos()
    ))
}

fn if_none_match_hit(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .any(|candidate| candidate == "*" || candidate == etag)
        })
        .unwrap_or(false)
}

async fn serve_file(path: PathBuf, cache_control: &'static str, headers: &HeaderMap) -> Response {
    let etag = tokio::fs::metadata(&path)
        .await
        .ok()
        .and_then(|meta| etag_from_meta(&meta));
    if let Some(tag) = etag.as_deref() {
        if if_none_match_hit(headers, tag) {
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(cache_control),
            );
            if let Ok(val) = HeaderValue::from_str(tag) {
                resp.headers_mut().insert(header::ETAG, val);
            }
            return resp;
        }
    }
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(mime_for_path(&path)),
            );
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(cache_control),
            );
            if let Some(tag) = etag.as_deref().and_then(|t| HeaderValue::from_str(t).ok()) {
                resp.headers_mut().insert(header::ETAG, tag);
            }
            resp
        }
        Err(_) => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

async fn spa_index(
    State(ctx): State<AppContext>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let index_path = static_dir().join("index.html");
    let cap_status = system_settings::get_admin_login_cap_status(&ctx.db).await;
    // Only the login page ever renders `<cap-widget>`. Scoping the per-response
    // CSP nonce strictly to `/admin/login` (when login Cap is enabled & configured)
    // keeps every other admin document completely free of inline scripts and nonces.
    let needs_cap_nonce =
        uri.path() == "/admin/login" && cap_status.enabled && cap_status.cap_configured;

    if !needs_cap_nonce {
        let etag = tokio::fs::metadata(&index_path)
            .await
            .ok()
            .and_then(|meta| etag_from_meta(&meta));
        if let Some(tag) = etag.as_deref() {
            if if_none_match_hit(&headers, tag) {
                let mut resp = StatusCode::NOT_MODIFIED.into_response();
                resp.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
                if let Ok(val) = HeaderValue::from_str(tag) {
                    resp.headers_mut().insert(header::ETAG, val);
                }
                return resp;
            }
        }
        return match tokio::fs::read(&index_path).await {
            Ok(bytes) => {
                let mut resp = (StatusCode::OK, bytes).into_response();
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                );
                resp.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
                if let Some(tag) = etag.as_deref().and_then(|t| HeaderValue::from_str(t).ok()) {
                    resp.headers_mut().insert(header::ETAG, tag);
                }
                resp
            }
            Err(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Admin frontend assets are not built yet. Run `npm run build` in `web/`.",
            )
                .into_response(),
        };
    }

    match tokio::fs::read(&index_path).await {
        Ok(bytes) => {
            // Cap's instrumentation frame is a `srcdoc` iframe. Its inline
            // script inherits this document's CSP, so emit a fresh 192-bit
            // CSPRNG nonce only for unauthenticated admin pages when login Cap
            // is enabled and configured.
            let nonce = random_hex(24);
            let html = inject_cap_nonce(&bytes, &nonce);
            let mut resp = (StatusCode::OK, html).into_response();
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if let Ok(value) = HeaderValue::from_str(&cap::csp_policy(Some(&nonce))) {
                resp.headers_mut()
                    .insert(header::CONTENT_SECURITY_POLICY, value);
            }
            resp
        }
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "Admin frontend assets are not built yet. Run `npm run build` in `web/`.",
        )
            .into_response(),
    }
}

fn inject_cap_nonce(html: &[u8], nonce: &str) -> Vec<u8> {
    let html = String::from_utf8_lossy(html);
    let script = format!(
        "<script nonce=\"{nonce}\">window.CAP_SCRIPT_NONCE=\"{nonce}\";\
         window.CAP_CSS_NONCE=\"{nonce}\";</script>"
    );
    if let Some(pos) = html.find("</head>") {
        let mut out = String::with_capacity(html.len() + script.len());
        out.push_str(&html[..pos]);
        out.push_str(&script);
        out.push_str(&html[pos..]);
        out.into_bytes()
    } else {
        format!("{html}{script}").into_bytes()
    }
}

async fn spa_asset(Path(rel): Path<String>, headers: HeaderMap) -> Response {
    let Some(clean) = sanitize_static_rel_path(&rel) else {
        return (StatusCode::BAD_REQUEST, "Invalid asset path").into_response();
    };
    let path = static_dir().join("assets").join(clean);
    serve_file(path, "public, max-age=31536000, immutable", &headers).await
}

async fn spa_favicon(headers: HeaderMap) -> Response {
    serve_file(
        static_dir().join("favicon.svg"),
        "public, max-age=86400",
        &headers,
    )
    .await
}

pub(crate) fn json_response(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub(crate) fn api_ok(body: Value) -> Response {
    json_response(StatusCode::OK, body)
}

pub(crate) fn api_error(status: StatusCode, message: impl Into<String>) -> Response {
    json_response(status, json!({ "error": message.into() }))
}

fn is_cookie_secure(ctx: &AppContext) -> bool {
    crate::services::cap::env_bool(
        "COOKIE_SECURE",
        matches!(ctx.environment, Environment::Production),
    )
}

fn build_session_cookie(
    ctx: &AppContext,
    value: String,
    max_age: CookieDuration,
) -> Cookie<'static> {
    Cookie::build((SESSION_COOKIE, value))
        .path(SESSION_COOKIE_PATH)
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_cookie_secure(ctx))
        .max_age(max_age)
        .build()
}

fn clear_cookie_for_path(ctx: &AppContext, path: &'static str) -> Cookie<'static> {
    Cookie::build((SESSION_COOKIE, ""))
        .path(path)
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_cookie_secure(ctx))
        .max_age(CookieDuration::seconds(0))
        .build()
}

/// Clear legacy `Path=/` and `Path=/admin` cookies from earlier SSR builds so
/// they cannot linger or shadow the scoped `/api/admin` session cookie.
fn attach_legacy_cookie_clears(ctx: &AppContext, mut response: Response) -> Response {
    for legacy_path in ["/", "/admin"] {
        let clear = clear_cookie_for_path(ctx, legacy_path);
        if let Ok(value) = HeaderValue::from_str(&clear.to_string()) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

/// Normalized origin (`scheme://host[:port]`) the SPA is served from. In
/// production this is pinned to `APP_URL` so a forged `Host`/`X-Forwarded-Host`
/// or HTTP downgrade cannot weaken the same-origin check.
fn normalize_url_origin(parsed: &url::Url) -> Option<String> {
    let host = parsed.host_str()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return None;
    }
    let port = parsed.port();
    Some(match port {
        Some(p) => format!("{scheme}://{}:{p}", host.to_ascii_lowercase()),
        None => format!("{scheme}://{}", host.to_ascii_lowercase()),
    })
}

fn expected_origin(ctx: &AppContext) -> Option<String> {
    if !matches!(ctx.environment, Environment::Production) {
        return None;
    }
    let raw = std::env::var("APP_URL").unwrap_or_else(|_| ctx.config.server.host.clone());
    let parsed = url::Url::parse(raw.trim()).ok()?;
    normalize_url_origin(&parsed)
}

fn same_origin_ok(ctx: &AppContext, headers: &HeaderMap) -> bool {
    let fetch_site = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok());
    if let Some(site) = fetch_site {
        if !matches!(site, "same-origin" | "none") {
            return false;
        }
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if origin == "null" {
            return fetch_site == Some("same-origin");
        }
        let Ok(parsed) = url::Url::parse(origin) else {
            return false;
        };
        if let Some(expected) = expected_origin(ctx) {
            let Some(actual) = normalize_url_origin(&parsed) else {
                return false;
            };
            if actual != expected {
                return false;
            }
            return true;
        }
        let host_header = headers
            .get("x-forwarded-host")
            .filter(|_| crate::services::cap::env_bool("TRUST_PROXY", false))
            .or_else(|| headers.get(header::HOST))
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        if let Some(host) = host_header {
            let origin_host = match parsed.port() {
                Some(port) => format!("{}:{port}", parsed.host_str().unwrap_or("")),
                None => parsed.host_str().unwrap_or("").to_string(),
            };
            if !origin_host.eq_ignore_ascii_case(&host) {
                return false;
            }
        }
    }
    true
}

fn csrf_header_ok(headers: &HeaderMap, session: &sessions::Model) -> bool {
    headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .map(|value| constant_time_eq(value, &session.csrf))
        .unwrap_or(false)
}

pub(crate) async fn current_admin(
    ctx: &AppContext,
    jar: &CookieJar,
) -> Option<(admins::Model, sessions::Model)> {
    let token = jar.get(SESSION_COOKIE)?.value().to_string();
    if token.is_empty() {
        return None;
    }
    let token_hash = hash_token(&token);
    let (session, admin) = sessions::Entity::find()
        .filter(sessions::Column::TokenHash.eq(token_hash))
        .filter(sessions::Column::ExpiresAt.gt(Utc::now()))
        .find_also_related(admins::Entity)
        .one(&ctx.db)
        .await
        .ok()??;
    Some((admin?, session))
}

pub(crate) async fn require_mutation_auth(
    ctx: &AppContext,
    jar: &CookieJar,
    headers: &HeaderMap,
) -> std::result::Result<(admins::Model, sessions::Model), Response> {
    let Some((admin, session)) = current_admin(ctx, jar).await else {
        return Err(api_error(
            StatusCode::UNAUTHORIZED,
            "登录已过期，请重新登录",
        ));
    };
    if !same_origin_ok(ctx, headers) || !csrf_header_ok(headers, &session) {
        return Err(api_error(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    Ok((admin, session))
}

/// Authenticated admin identity attached to `request.extensions()` ONLY by
/// `admin_bearer_auth` after verifying token hash, revocation, expiration,
/// rate limits, and exact route scope. Never touches the `sessions` table.
#[derive(Clone, Debug)]
pub(crate) struct AdminBearerContext {
    pub admin: admins::Model,
    pub token_id: String,
}

/// Extractor for admin read endpoints that accept either an interactive
/// browser session cookie OR a scope-verified admin Bearer token.
pub(crate) struct AdminReadAuth {
    pub admin: admins::Model,
    #[allow(dead_code)]
    pub token_id: Option<String>,
}

/// Extractor for admin mutation endpoints that accept either an interactive
/// browser session cookie (+ same-origin + CSRF) OR a scope-verified admin
/// Bearer token (+ same-origin when `Origin` is present).
pub(crate) struct AdminMutationAuth {
    pub admin: admins::Model,
    #[allow(dead_code)]
    pub token_id: Option<String>,
}

impl FromRequestParts<AppContext> for AdminReadAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppContext,
    ) -> std::result::Result<Self, Self::Rejection> {
        if let Some(bearer) = parts.extensions.get::<AdminBearerContext>() {
            return Ok(Self {
                admin: bearer.admin.clone(),
                token_id: Some(bearer.token_id.clone()),
            });
        }
        // Defense-in-depth: never silently fall back to Cookie when Bearer was sent.
        if api_tokens::bearer(&parts.headers).is_some() {
            return Err(admin_bearer_error(
                StatusCode::FORBIDDEN,
                "API Token 无权访问此管理接口",
            ));
        }
        let jar = CookieJar::from_headers(&parts.headers);
        let Some((admin, _session)) = current_admin(state, &jar).await else {
            return Err(api_error(StatusCode::UNAUTHORIZED, "未登录"));
        };
        Ok(Self {
            admin,
            token_id: None,
        })
    }
}

impl FromRequestParts<AppContext> for AdminMutationAuth {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppContext,
    ) -> std::result::Result<Self, Self::Rejection> {
        if let Some(bearer) = parts.extensions.get::<AdminBearerContext>() {
            if !same_origin_ok(state, &parts.headers) {
                return Err(admin_bearer_error(StatusCode::FORBIDDEN, "跨站请求被拒绝"));
            }
            return Ok(Self {
                admin: bearer.admin.clone(),
                token_id: Some(bearer.token_id.clone()),
            });
        }
        if api_tokens::bearer(&parts.headers).is_some() {
            return Err(admin_bearer_error(
                StatusCode::FORBIDDEN,
                "API Token 无权访问此管理接口",
            ));
        }
        let jar = CookieJar::from_headers(&parts.headers);
        let (admin, _session) = require_mutation_auth(state, &jar, &parts.headers).await?;
        Ok(Self {
            admin,
            token_id: None,
        })
    }
}

fn admin_bearer_error(status: StatusCode, message: impl Into<String>) -> Response {
    let mut resp = api_error(status, message);
    resp.headers_mut()
        .append(header::VARY, HeaderValue::from_static("Authorization"));
    resp
}

/// Admin Bearer tokens can access `/api/admin/*` ONLY through explicitly
/// configured admin scopes. Verified tokens are attached strictly in-memory via
/// `request.extensions()` — NEVER written to `sessions` and NEVER converted
/// into cookies. Token management (`/api/admin/tokens*`), account/session
/// endpoints, and security-settings writes are unconditionally rejected for all
/// Bearer tokens.
pub async fn admin_bearer_auth(
    State(ctx): State<AppContext>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(raw_token) = api_tokens::bearer(request.headers()) else {
        return next.run(request).await;
    };
    let path = request.uri().path().to_string();
    if path != "/api/admin" && !path.starts_with("/api/admin/") {
        return next.run(request).await;
    }

    // Reject path anomalies and fail closed on any endpoint not explicitly
    // mapped to an admin Bearer scope (including `/api/admin/tokens*`,
    // `/api/admin/me`, `/api/admin/login*`, `/api/admin/logout*`,
    // `/api/admin/account/*`, and `PUT /api/admin/security-settings`).
    if path.contains("//") || path.contains("..") || path.contains("%2f") || path.contains("%2F") {
        return admin_bearer_error(StatusCode::FORBIDDEN, "无效的管理接口路径");
    }
    let Some(required_scope) = required_admin_scope(request.method(), &path) else {
        return admin_bearer_error(
            StatusCode::FORBIDDEN,
            "API Token 无权访问此管理接口，请使用管理员登录会话",
        );
    };

    let peer_ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    let ip = ratelimit::client_ip_from_headers_and_peer(request.headers(), peer_ip);

    let verified = match api_tokens::verify_token(&ctx.db, &raw_token).await {
        Ok(api_tokens::VerifyOutcome::Valid(verified)) => verified,
        Ok(api_tokens::VerifyOutcome::Expired) => {
            return admin_bearer_error(StatusCode::UNAUTHORIZED, "管理员 Token 已过期");
        }
        Ok(api_tokens::VerifyOutcome::ScopeMismatch | api_tokens::VerifyOutcome::Invalid) => {
            if !ratelimit::allow(
                &format!("admin_bearer_fail:{ip}"),
                10,
                StdDuration::from_secs(60),
            ) {
                return admin_bearer_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "无效 Token 尝试过于频繁，请稍后再试",
                );
            }
            return admin_bearer_error(StatusCode::UNAUTHORIZED, "管理员 Token 无效");
        }
        Err(e) => {
            tracing::warn!(error = %e, "admin bearer token verification failed");
            return admin_bearer_error(StatusCode::INTERNAL_SERVER_ERROR, "管理员 Token 校验失败");
        }
    };

    if verified.token.origin != api_tokens::ORIGIN_MANUAL
        || verified.token.form_id.is_some()
        || verified.token.group_id.is_some()
        || !api_tokens::has_scope(&verified.token, required_scope)
    {
        return admin_bearer_error(
            StatusCode::FORBIDDEN,
            format!("管理员 Token 缺少权限: {required_scope}"),
        );
    }

    let is_mutation = request.method() != Method::GET && request.method() != Method::HEAD;
    let method_str = request.method().as_str().to_string();
    let admin_id = verified.admin.id.clone();
    let token_id = verified.token.id.clone();

    request.extensions_mut().insert(AdminBearerContext {
        admin: verified.admin,
        token_id: token_id.clone(),
    });
    let mut response = next.run(request).await;
    if is_mutation && response.status().is_success() {
        audit(
            &ctx,
            &admin_id,
            "bearer_mutation",
            "api_token",
            Some(&token_id),
            Some(&format!("{method_str} {path} (scope={required_scope})")),
        )
        .await;
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Authorization"));
    response
}

fn required_admin_scope(method: &Method, path: &str) -> Option<&'static str> {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let read = method == Method::GET || method == Method::HEAD;

    match segs.as_slice() {
        // Submissions
        ["api", "admin", "submissions"] if read => Some(api_tokens::ADMIN_SCOPE_SUBMISSIONS_READ),
        ["api", "admin", "submissions", _] if read => {
            Some(api_tokens::ADMIN_SCOPE_SUBMISSIONS_READ)
        }
        ["api", "admin", "submissions", _]
            if method == Method::PATCH || method == Method::DELETE =>
        {
            Some(api_tokens::ADMIN_SCOPE_SUBMISSIONS_WRITE)
        }
        ["api", "admin", "submissions", _, "archive" | "restore"] if method == Method::POST => {
            Some(api_tokens::ADMIN_SCOPE_SUBMISSIONS_WRITE)
        }
        ["api", "admin", "submissions", _, "purge"] if method == Method::DELETE => {
            Some(api_tokens::ADMIN_SCOPE_SUBMISSIONS_WRITE)
        }

        // Forms & form submissions
        ["api", "admin", "forms"] if read => Some(api_tokens::ADMIN_SCOPE_FORMS_READ),
        ["api", "admin", "forms"] if method == Method::POST => {
            Some(api_tokens::ADMIN_SCOPE_FORMS_WRITE)
        }
        ["api", "admin", "forms", _] if read => Some(api_tokens::ADMIN_SCOPE_FORMS_READ),
        ["api", "admin", "forms", _] if method == Method::PUT || method == Method::DELETE => {
            Some(api_tokens::ADMIN_SCOPE_FORMS_WRITE)
        }
        ["api", "admin", "forms", _, "archive" | "reconcile-counters"]
            if method == Method::POST =>
        {
            Some(api_tokens::ADMIN_SCOPE_FORMS_WRITE)
        }
        ["api", "admin", "forms", _, "submissions"] if read => {
            Some(api_tokens::ADMIN_SCOPE_SUBMISSIONS_READ)
        }
        ["api", "admin", "forms", _, "submissions", "export"] if read => {
            Some(api_tokens::ADMIN_SCOPE_SUBMISSIONS_READ)
        }
        ["api", "admin", "forms", _, "submissions", "bulk"] if method == Method::POST => {
            Some(api_tokens::ADMIN_SCOPE_SUBMISSIONS_WRITE)
        }

        // Form groups & group forms / template jobs / group submissions
        ["api", "admin", "form-groups"] if read => Some(api_tokens::ADMIN_SCOPE_GROUPS_READ),
        ["api", "admin", "form-groups"] if method == Method::POST => {
            Some(api_tokens::ADMIN_SCOPE_GROUPS_WRITE)
        }
        ["api", "admin", "form-groups", _] if read => Some(api_tokens::ADMIN_SCOPE_GROUPS_READ),
        ["api", "admin", "form-groups", _] if method == Method::PUT || method == Method::DELETE => {
            Some(api_tokens::ADMIN_SCOPE_GROUPS_WRITE)
        }
        ["api", "admin", "form-groups", _, "template"] if method == Method::PUT => {
            Some(api_tokens::ADMIN_SCOPE_GROUPS_WRITE)
        }
        ["api", "admin", "form-groups", _, "template", "jobs"] if read => {
            Some(api_tokens::ADMIN_SCOPE_GROUPS_READ)
        }
        ["api", "admin", "form-groups", _, "template", "jobs", _] if read => {
            Some(api_tokens::ADMIN_SCOPE_GROUPS_READ)
        }
        ["api", "admin", "form-groups", _, "template", "jobs", _, "retry"]
            if method == Method::POST =>
        {
            Some(api_tokens::ADMIN_SCOPE_GROUPS_WRITE)
        }
        ["api", "admin", "form-groups", _, "forms"] if read => {
            Some(api_tokens::ADMIN_SCOPE_GROUPS_READ)
        }
        ["api", "admin", "form-groups", _, "forms"] if method == Method::POST => {
            Some(api_tokens::ADMIN_SCOPE_GROUPS_WRITE)
        }
        ["api", "admin", "form-groups", _, "forms", "batch"] if method == Method::POST => {
            Some(api_tokens::ADMIN_SCOPE_GROUPS_WRITE)
        }
        ["api", "admin", "form-groups", _, "forms", _] if method == Method::PATCH => {
            Some(api_tokens::ADMIN_SCOPE_GROUPS_WRITE)
        }
        ["api", "admin", "form-groups", _, "submissions"] if read => {
            Some(api_tokens::ADMIN_SCOPE_SUBMISSIONS_READ)
        }

        // Webhooks, templates, deliveries, pre-hook runs, events
        ["api", "admin", "webhooks"] if read => Some(api_tokens::ADMIN_SCOPE_WEBHOOKS_READ),
        ["api", "admin", "webhooks"] if method == Method::POST => {
            Some(api_tokens::ADMIN_SCOPE_WEBHOOKS_WRITE)
        }
        ["api", "admin", "webhooks", _] if read => Some(api_tokens::ADMIN_SCOPE_WEBHOOKS_READ),
        ["api", "admin", "webhooks", _] if method == Method::PUT || method == Method::DELETE => {
            Some(api_tokens::ADMIN_SCOPE_WEBHOOKS_WRITE)
        }
        ["api", "admin", "webhooks", _, "rotate-secret" | "circuit-break"]
            if method == Method::POST =>
        {
            Some(api_tokens::ADMIN_SCOPE_WEBHOOKS_WRITE)
        }
        ["api", "admin", "webhook-templates"] if read => {
            Some(api_tokens::ADMIN_SCOPE_WEBHOOKS_READ)
        }
        ["api", "admin", "webhook-deliveries"] if read => {
            Some(api_tokens::ADMIN_SCOPE_WEBHOOKS_READ)
        }
        ["api", "admin", "webhook-deliveries", _, "retry"] if method == Method::POST => {
            Some(api_tokens::ADMIN_SCOPE_WEBHOOKS_WRITE)
        }
        ["api", "admin", "pre-hook-runs"] if read => Some(api_tokens::ADMIN_SCOPE_WEBHOOKS_READ),
        ["api", "admin", "events"] if read => Some(api_tokens::ADMIN_SCOPE_WEBHOOKS_READ),

        // Outbox
        ["api", "admin", "outbox"] if read => Some(api_tokens::ADMIN_SCOPE_OUTBOX_READ),
        ["api", "admin", "outbox", _, "retry"] if method == Method::POST => {
            Some(api_tokens::ADMIN_SCOPE_OUTBOX_WRITE)
        }

        // Audit
        ["api", "admin", "audit"] if read => Some(api_tokens::ADMIN_SCOPE_AUDIT_READ),

        // Security settings (READ-ONLY for Bearer tokens; writes require interactive cookie session)
        ["api", "admin", "security-settings"] if read => {
            Some(api_tokens::ADMIN_SCOPE_SETTINGS_READ)
        }

        // Token management (`/api/admin/tokens*`), account/session endpoints, and any unknown path:
        // unconditionally forbidden for Bearer tokens.
        _ => None,
    }
}

pub(crate) async fn audit(
    ctx: &AppContext,
    admin_id: &str,
    action: &str,
    target_type: &str,
    target_id: Option<&str>,
    detail: Option<&str>,
) {
    if let Err(e) = audit_logs::Entity::insert(audit_logs::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        admin_id: Set(admin_id.to_string()),
        action: Set(action.to_string()),
        target_type: Set(target_type.to_string()),
        target_id: Set(target_id.map(ToString::to_string)),
        detail: Set(detail.map(|d| d.chars().take(1000).collect())),
        created_at: Set(Utc::now()),
    })
    .exec(&ctx.db)
    .await
    {
        tracing::warn!(error = %e, action = action, "failed to write audit log");
    }
}

fn valid_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn app_url(ctx: &AppContext) -> String {
    std::env::var("APP_URL").unwrap_or_else(|_| ctx.config.server.host.clone())
}

fn server_meta(ctx: &AppContext) -> Value {
    json!({
        "app_url": app_url(ctx),
        "cap_server_enabled": crate::services::cap::enabled(),
        "webhook_allowed_hosts": crate::services::settings::configured_webhook_allowed_hosts(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FieldDto {
    name: String,
    #[serde(default)]
    label: String,
    #[serde(rename = "type", alias = "kind", default = "default_field_kind")]
    kind: String,
    #[serde(default)]
    required: bool,
    #[serde(default = "default_max_length")]
    max_length: usize,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    admin_only: bool,
    /// Include this field in the anonymous public-results API.
    #[serde(default)]
    public: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    derived: Option<crate::services::schema::DerivedField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sanitize_profile: Option<String>,
}

fn default_field_kind() -> String {
    "text".to_string()
}

fn default_max_length() -> usize {
    2000
}

impl From<&Field> for FieldDto {
    fn from(field: &Field) -> Self {
        Self {
            name: field.name.clone(),
            label: field.label.clone(),
            kind: field.kind.clone(),
            required: field.required,
            max_length: field.max_length,
            options: field.options.clone(),
            admin_only: field.admin_only,
            public: field.public,
            derived: field.derived.clone(),
            sanitize_profile: field.sanitize_profile.clone(),
        }
    }
}

fn fields_from_schema(value: &Value) -> Vec<FieldDto> {
    parse_schema(value)
        .map(|schema| schema.fields.iter().map(FieldDto::from).collect())
        .unwrap_or_else(|_| {
            FormSchema::default()
                .fields
                .iter()
                .map(FieldDto::from)
                .collect()
        })
}

fn validate_fields_dto(
    rows: &[FieldDto],
    honeypot: &str,
) -> std::result::Result<(Value, FormSchema), String> {
    let non_empty: Vec<&FieldDto> = rows
        .iter()
        .filter(|r| !r.name.trim().is_empty() || !r.label.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return Err("至少添加一个字段".to_string());
    }
    if non_empty.len() > 100 {
        return Err("字段数量不能超过 100 个".to_string());
    }

    let mut fields = Vec::with_capacity(non_empty.len());
    for row in non_empty {
        let name = row.name.trim().to_string();
        let label = row.label.trim().to_string();
        if name.len() > 64 {
            return Err(format!("字段名过长: {name}"));
        }
        if label.chars().count() > 200 {
            return Err(format!("字段标签过长: {name}"));
        }
        if !honeypot.is_empty() && name == honeypot {
            return Err(format!("字段名 {name} 不能与 Honeypot 字段名相同"));
        }
        let options: Vec<String> = row
            .options
            .iter()
            .flat_map(|item| item.split(','))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string)
            .collect();
        if options.len() > 50 || options.iter().any(|v| v.chars().count() > 100) {
            return Err(format!("字段 {name} 的选项过多或过长"));
        }
        fields.push(Field {
            name,
            label,
            kind: row.kind.trim().to_string(),
            required: row.required,
            max_length: row.max_length.clamp(1, 20_000),
            options,
            admin_only: row.admin_only,
            public: row.public,
            derived: row.derived.clone(),
            sanitize_profile: row
                .sanitize_profile
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToString::to_string),
        });
    }

    let schema = FormSchema { fields };
    let value = serde_json::to_value(&schema).map_err(|e| format!("schema 序列化失败: {e}"))?;
    let parsed = parse_schema(&value)?;
    Ok((value, parsed))
}

fn validate_form_inputs(
    name: &str,
    slug: &str,
    description: &str,
    settings: &mut FormSettings,
) -> Option<String> {
    if name.trim().is_empty() {
        return Some("表单名称必填".to_string());
    }
    if name.chars().any(|c| c.is_control()) {
        return Some("表单名称不能包含换行或控制字符".to_string());
    }
    if !valid_slug(slug.trim()) {
        return Some("slug 只能包含小写字母、数字和连字符，且必须以字母或数字开头".to_string());
    }
    if name.chars().count() > 200 {
        return Some("表单名称过长".to_string());
    }
    if description.chars().count() > 2000 {
        return Some("描述过长".to_string());
    }
    if settings.honeypot.chars().count() > 64
        || !settings
            .honeypot
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Some(
            "Honeypot 字段名仅支持字母、数字、下划线和连字符，且不超过 64 字符".to_string(),
        );
    }
    match validate_redirect_url(&settings.success_redirect_url) {
        Ok(clean) => settings.success_redirect_url = clean,
        Err(e) => return Some(e),
    }
    if !matches!(settings.challenge_provider_id(), "" | "cap") {
        return Some("不支持的验证方式".to_string());
    }
    if let Err(e) = crate::services::statuses::validate_and_normalize(settings) {
        return Some(e);
    }
    if let Err(e) = settings.validate_security_policies() {
        return Some(e);
    }
    None
}

fn build_snippets(
    base_url: &str,
    slug: &str,
    fields: &[FieldDto],
    settings: &FormSettings,
) -> Value {
    let base = base_url.trim().trim_end_matches('/');
    let meta_url = format!("{base}/api/forms/{slug}");
    let submit_url = format!("{base}/api/forms/{slug}/submit");
    let results_url = format!("{base}/api/forms/{slug}/results");

    let public_fields: Vec<&FieldDto> = fields
        .iter()
        .filter(|f| !f.admin_only && f.derived.is_none())
        .collect();

    // This snippet is pasted into third-party pages, so every interpolated
    // value (labels, option text, names, action URL) must be HTML-escaped.
    let mut html_lines = vec![format!(
        "<form method=\"post\" action=\"{}\">",
        escape_html(&submit_url)
    )];
    for field in &public_fields {
        let req = if field.required { " required" } else { "" };
        let label_source = if field.label.is_empty() {
            &field.name
        } else {
            &field.label
        };
        let label = escape_html(label_source);
        let name = escape_html(&field.name);
        match field.kind.as_str() {
            "textarea" | "html" => {
                html_lines.push(format!(
                    "  <label>{label}<textarea name=\"{name}\"{req}></textarea></label>"
                ));
            }
            "select" => {
                html_lines.push(format!("  <label>{label}<select name=\"{name}\"{req}>"));
                for opt in &field.options {
                    let opt = escape_html(opt);
                    html_lines.push(format!("    <option value=\"{opt}\">{opt}</option>"));
                }
                html_lines.push("  </select></label>".to_string());
            }
            "checkbox" => {
                html_lines.push(format!(
                    "  <label><input type=\"checkbox\" name=\"{name}\" value=\"1\"{req}> {label}</label>"
                ));
            }
            kind => {
                let kind = escape_html(kind);
                html_lines.push(format!(
                    "  <label>{label}<input type=\"{kind}\" name=\"{name}\"{req}></label>"
                ));
            }
        }
    }
    if !settings.honeypot.trim().is_empty() {
        html_lines.push(format!(
            "  <input type=\"text\" name=\"{}\" tabindex=\"-1\" autocomplete=\"off\" hidden>",
            escape_html(&settings.honeypot)
        ));
    }
    html_lines.push("  <button type=\"submit\">提交</button>".to_string());
    html_lines.push("</form>".to_string());

    let mut sample = Map::new();
    for field in &public_fields {
        let v = match field.kind.as_str() {
            "email" => Value::String("alice@example.com".to_string()),
            "url" => Value::String("https://example.com".to_string()),
            "checkbox" => Value::Bool(true),
            "select" => Value::String(
                field
                    .options
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "option1".to_string()),
            ),
            _ => Value::String("示例内容".to_string()),
        };
        sample.insert(field.name.clone(), v);
    }
    let has_challenge = !settings.challenge_provider_id().is_empty();
    if has_challenge {
        sample.insert(
            "challenge_token".to_string(),
            Value::String("<token-from-challenge-widget>".to_string()),
        );
    }
    let sample_json = serde_json::to_string_pretty(&Value::Object(sample)).unwrap_or_default();
    let snippet_fetch = if has_challenge {
        format!(
            "// 可先拉取元数据与 Challenge sitekey：GET {meta_url}\nawait fetch(\"{submit_url}\", {{\n  method: \"POST\",\n  headers: {{ \"Content-Type\": \"application/json\" }},\n  body: JSON.stringify({sample_json}),\n}});"
        )
    } else {
        format!(
            "await fetch(\"{submit_url}\", {{\n  method: \"POST\",\n  headers: {{ \"Content-Type\": \"application/json\" }},\n  body: JSON.stringify({sample_json}),\n}});"
        )
    };

    json!({
        "meta_url": meta_url,
        "submit_url": submit_url,
        "results_url": results_url,
        "html": html_lines.join("\n"),
        "fetch": snippet_fetch,
    })
}

fn friendly_db_save_error(err: &DbErr) -> (StatusCode, &'static str) {
    let text = err.to_string().to_ascii_lowercase();
    if text.contains("unique") || text.contains("duplicate") {
        (StatusCode::CONFLICT, "Slug 已存在，请更换其他 Slug")
    } else {
        (StatusCode::INTERNAL_SERVER_ERROR, "保存失败，请稍后重试")
    }
}

pub(crate) fn pagination_meta_with_size(
    total_count: u64,
    page: u64,
    page_size: u64,
) -> (u64, u64, u64) {
    let size = std::cmp::max(page_size, 1);
    let total_pages = std::cmp::max(total_count.div_ceil(size), 1);
    let page = page.clamp(1, total_pages);
    let offset = (page - 1) * size;
    (page, total_pages, offset)
}

pub(crate) fn pagination_meta(total_count: u64, page: u64) -> (u64, u64, u64) {
    pagination_meta_with_size(total_count, page, PAGE_SIZE)
}

pub(crate) fn pagination_json_with_size(
    page: u64,
    total_pages: u64,
    total_count: u64,
    page_size: u64,
) -> Value {
    json!({
        "page": page,
        "total_pages": total_pages,
        "total_count": total_count,
        "page_size": page_size,
    })
}

pub(crate) fn pagination_json(page: u64, total_pages: u64, total_count: u64) -> Value {
    pagination_json_with_size(page, total_pages, total_count, PAGE_SIZE)
}

pub fn routes() -> Routes {
    Routes::new()
        // Static SPA entrypoints & immutable hashed assets (cookieless, CDN-cacheable)
        .get("/", root_home)
        .get("/admin", spa_index)
        .get("/admin/{*rest}", spa_index)
        .get("/assets/{*path}", spa_asset)
        .get("/favicon.svg", spa_favicon)
        // Dynamic Admin JSON API (scoped Path=/api/admin HttpOnly cookie)
        .get("/api/admin/login-config", api_login_config)
        .get("/api/admin/me", api_me)
        .post("/api/admin/login", api_login)
        .post("/api/admin/logout", api_logout)
        .post("/api/admin/logout-all", api_logout_all)
        .post("/api/admin/account/password", api_password_update)
        .get("/api/admin/security-settings", api_security_settings_show)
        .put("/api/admin/security-settings", api_security_settings_update)
        .get("/api/admin/tokens", api_tokens_index)
        .post("/api/admin/tokens", api_token_create)
        .delete("/api/admin/tokens/{id}", api_token_revoke)
        .get("/api/admin/forms", api_forms_index)
        .post("/api/admin/forms", api_form_create)
        .get("/api/admin/forms/{id}", api_form_show)
        .put("/api/admin/forms/{id}", api_form_update)
        .post("/api/admin/forms/{id}/archive", api_form_archive)
        .delete("/api/admin/forms/{id}", api_form_delete)
        .post(
            "/api/admin/forms/{id}/reconcile-counters",
            api_form_reconcile_counters,
        )
        .get("/api/admin/forms/{id}/submissions", api_submissions_index)
        .get(
            "/api/admin/forms/{id}/submissions/export",
            api_submissions_export,
        )
        .post(
            "/api/admin/forms/{id}/submissions/bulk",
            api_submissions_bulk,
        )
        .get("/api/admin/submissions", api_submission_lookup)
        .get("/api/admin/submissions/{id}", api_submission_show)
        .patch("/api/admin/submissions/{id}", api_submission_update)
        .post(
            "/api/admin/submissions/{id}/archive",
            api_submission_archive,
        )
        .delete("/api/admin/submissions/{id}", api_submission_delete)
        .post(
            "/api/admin/submissions/{id}/restore",
            api_submission_restore,
        )
        .delete("/api/admin/submissions/{id}/purge", api_submission_purge)
        .get("/api/admin/outbox", api_outbox_index)
        .post("/api/admin/outbox/{id}/retry", api_outbox_retry)
        .get("/api/admin/audit", api_audit_index)
        .layer(DefaultBodyLimit::max(ADMIN_MAX_BODY))
}

async fn root_home() -> Result<Response> {
    format::redirect("/admin/forms")
}

// ---------------------------------------------------------------------------
// Unified Admin API tokens
// ---------------------------------------------------------------------------
#[derive(Deserialize)]
struct TokenCreateBody {
    name: String,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    form_id: Option<String>,
    #[serde(default)]
    group_id: Option<String>,
    #[serde(default)]
    expires_days: Option<i64>,
    #[serde(default)]
    ttl_seconds: Option<i64>,
}

async fn api_tokens_index(State(ctx): State<AppContext>, jar: CookieJar) -> Result<Response> {
    let Some((admin, _session)) = current_admin(&ctx, &jar).await else {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    };
    let rows = match api_tokens::list(&ctx.db, &admin.id).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "list api tokens failed");
            return Ok(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "读取 Token 失败",
            ));
        }
    };
    Ok(api_ok(json!({
        "tokens": rows.iter().map(api_tokens::public_json).collect::<Vec<_>>(),
        "available_scopes": api_tokens::ALL_SCOPES,
        "min_write_ttl_seconds": api_tokens::WRITE_MIN_TTL_SECS,
        "max_write_ttl_seconds": api_tokens::WRITE_MAX_TTL_SECS,
        "default_write_ttl_seconds": api_tokens::MANUAL_WRITE_DEFAULT_TTL_SECS,
    })))
}

async fn api_token_create(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(body): Json<TokenCreateBody>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let (model, raw) = match api_tokens::create(
        &ctx.db,
        api_tokens::CreateTokenInput {
            admin_id: &admin.id,
            name: &body.name,
            requested_scopes: &body.scopes,
            form_id: body.form_id.as_deref(),
            group_id: body.group_id.as_deref(),
            expires_days: body.expires_days,
            ttl_seconds: body.ttl_seconds,
            origin: api_tokens::ORIGIN_MANUAL,
        },
    )
    .await
    {
        Ok(v) => v,
        Err(api_tokens::CreateTokenError::Validation(msg)) => {
            return Ok(api_error(StatusCode::BAD_REQUEST, msg));
        }
        Err(api_tokens::CreateTokenError::NotFound(msg)) => {
            return Ok(api_error(StatusCode::NOT_FOUND, msg));
        }
        Err(api_tokens::CreateTokenError::Internal(err)) => {
            tracing::warn!(error = %err, "create api token failed");
            return Ok(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "创建 Token 失败，请稍后重试",
            ));
        }
    };
    audit(
        &ctx,
        &admin.id,
        "create",
        "api_token",
        Some(&model.id),
        Some(&format!(
            "name={}, form_id={:?}, group_id={:?}, origin={}",
            model.name, model.form_id, model.group_id, model.origin
        )),
    )
    .await;
    Ok(json_response(
        StatusCode::CREATED,
        json!({
            "ok": true,
            "token": raw,
            "record": api_tokens::public_json(&model),
        }),
    ))
}

async fn api_token_revoke(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    match api_tokens::revoke(&ctx.db, &admin.id, &id).await {
        Ok(true) => {
            audit(&ctx, &admin.id, "revoke", "api_token", Some(&id), None).await;
            Ok(api_ok(json!({ "ok": true })))
        }
        Ok(false) => Ok(api_error(StatusCode::NOT_FOUND, "Token 不存在")),
        Err(e) => {
            tracing::warn!(error = %e, "revoke api token failed");
            Ok(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "吊销 Token 失败",
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// Admin Security Settings (Login Cap Toggle)
// ---------------------------------------------------------------------------
#[derive(Deserialize)]
struct SecuritySettingsUpdateBody {
    admin_login_cap_enabled: bool,
}

fn security_settings_json(status: &system_settings::AdminLoginCapStatus) -> Value {
    json!({
        "admin_login_cap_enabled": status.enabled,
        "stored_enabled": status.db_value.unwrap_or(false),
        "env_override": status.env_override,
        "cap_configured": status.cap_configured,
        "cap_config_error": status.config_error,
        "sitekey": status.sitekey.clone().unwrap_or_default(),
        "cap_endpoint": status.cap_endpoint.clone().unwrap_or_default(),
    })
}

async fn api_security_settings_show(
    State(ctx): State<AppContext>,
    _auth: AdminReadAuth,
) -> Result<Response> {
    let status = system_settings::get_admin_login_cap_status(&ctx.db).await;
    Ok(api_ok(security_settings_json(&status)))
}

async fn api_security_settings_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(body): Json<SecuritySettingsUpdateBody>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    if body.admin_login_cap_enabled {
        if let Some(msg) = cap::config_error() {
            return Ok(api_error(
                StatusCode::BAD_REQUEST,
                format!("无法开启管理员登录 Cap：{msg}"),
            ));
        }
    }
    if let Err(e) =
        system_settings::set_admin_login_cap_enabled(&ctx.db, body.admin_login_cap_enabled).await
    {
        tracing::warn!(error = %e, "failed to update admin_login_cap_enabled");
        return Ok(api_error(StatusCode::BAD_REQUEST, e));
    }
    audit(
        &ctx,
        &admin.id,
        "update",
        "security_settings",
        Some("admin_login_cap_enabled"),
        Some(&format!("enabled={}", body.admin_login_cap_enabled)),
    )
    .await;
    let status = system_settings::get_admin_login_cap_status(&ctx.db).await;
    let mut payload = security_settings_json(&status);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("ok".to_string(), Value::Bool(true));
    }
    Ok(api_ok(payload))
}

pub(crate) async fn login_config_payload(ctx: &AppContext) -> Value {
    let status = system_settings::get_admin_login_cap_status(&ctx.db).await;
    // Public login-config exposes the same public Cap endpoint used by public forms
    // only when admin login Cap is enabled & configured, and never leaks CAP_SECRET
    // or raw server-side error details.
    let cap_endpoint = if status.enabled && status.cap_configured {
        status.cap_endpoint.unwrap_or_default()
    } else {
        String::new()
    };
    json!({
        "cap_enabled": status.enabled,
        "sitekey": status.sitekey.unwrap_or_default(),
        "cap_endpoint": cap_endpoint,
        "cap_configured": status.cap_configured,
    })
}

async fn api_login_config(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    remote: RemoteIP,
) -> Result<Response> {
    let ip = ratelimit::client_ip(&headers, remote);
    if !ratelimit::allow(
        &format!("login_config:ip:{ip}"),
        60,
        StdDuration::from_secs(60),
    ) {
        return Ok(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "请求过于频繁，请稍后再试",
        ));
    }
    Ok(api_ok(login_config_payload(&ctx).await))
}

/// Shared credential, rate-limit, and Cap verification used by both the
/// same-origin admin panel login (`POST /api/admin/login`) and the cross-origin
/// public Bearer token login (`POST /api/auth/token`).
pub(crate) async fn verify_admin_login_attempt(
    ctx: &AppContext,
    ip: &str,
    raw_email: &str,
    password: String,
    challenge_token: Option<&str>,
    cap_token: Option<&str>,
    via: &str,
) -> Result<std::result::Result<admins::Model, Response>> {
    // Global ceiling: bounds total Argon2 work even when per-IP/account buckets
    // are bypassed by a distributed attacker.
    let global_limit = std::env::var("LOGIN_GLOBAL_PER_MIN")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(300);
    if !ratelimit::allow("login:global", global_limit, StdDuration::from_secs(60)) {
        return Ok(Err(json_response(
            StatusCode::TOO_MANY_REQUESTS,
            json!({
                "ok": false,
                "code": "rate_limited",
                "error": "登录服务繁忙，请稍后再试",
            }),
        )));
    }

    if !ratelimit::allow(&format!("login:ip:{ip}"), 5, StdDuration::from_secs(60)) {
        return Ok(Err(json_response(
            StatusCode::TOO_MANY_REQUESTS,
            json!({
                "ok": false,
                "code": "rate_limited",
                "error": "登录尝试过于频繁，请稍后再试",
            }),
        )));
    }

    // Verify Cap BEFORE checking admin email or running password verification so a
    // failed Cap never acts as an account/password oracle and cannot trigger Argon2 DoS.
    let login_cap_status = system_settings::get_admin_login_cap_status(&ctx.db).await;
    if login_cap_status.enabled {
        if !login_cap_status.cap_configured {
            let detail = login_cap_status
                .config_error
                .unwrap_or_else(|| "Cap 服务端未配置 CAP_SITEKEY / CAP_SECRET".to_string());
            tracing::error!(detail = %detail, via = %via, "admin login Cap is enabled but misconfigured");
            return Ok(Err(json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({
                    "ok": false,
                    "code": "captcha_unavailable",
                    "need_captcha": true,
                    "error": "管理员登录 Cap 验证已开启，但服务端 Cap 配置异常，请检查服务日志（可通过 ADMIN_LOGIN_CAP_ENABLED=false 或 rform-cli disable-login-cap 恢复）",
                }),
            )));
        }
        let token = challenge_token.or(cap_token).unwrap_or("").trim();
        if token.is_empty() {
            audit(
                ctx,
                "anonymous",
                "login_captcha_failed",
                "admin",
                None,
                Some(&format!("ip={ip}, via={via}")),
            )
            .await;
            return Ok(Err(json_response(
                StatusCode::FORBIDDEN,
                json!({
                    "ok": false,
                    "code": "captcha_failed",
                    "need_captcha": true,
                    "error": "需要验证码",
                }),
            )));
        }
        match cap::verify_detailed(token).await {
            cap::CapVerifyResult::Valid => {}
            cap::CapVerifyResult::Invalid => {
                audit(
                    ctx,
                    "anonymous",
                    "login_captcha_failed",
                    "admin",
                    None,
                    Some(&format!("ip={ip}, via={via}")),
                )
                .await;
                return Ok(Err(json_response(
                    StatusCode::FORBIDDEN,
                    json!({
                        "ok": false,
                        "code": "captcha_failed",
                        "need_captcha": true,
                        "error": "需要验证码",
                    }),
                )));
            }
            cap::CapVerifyResult::ServiceUnavailable(reason) => {
                tracing::error!(reason = %reason, via = %via, "admin login Cap verification service unavailable");
                return Ok(Err(json_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({
                        "ok": false,
                        "code": "captcha_unavailable",
                        "need_captcha": true,
                        "error": "Cap 验证服务暂时不可用，请稍后重试（或通过 ADMIN_LOGIN_CAP_ENABLED=false / rform-cli disable-login-cap 恢复）",
                    }),
                )));
            }
        }
    }

    let email = raw_email.trim().to_ascii_lowercase();
    if email.is_empty() || email.len() > 320 || password.len() > 256 {
        return Ok(Err(json_response(
            StatusCode::UNAUTHORIZED,
            json!({
                "ok": false,
                "code": "invalid_credentials",
                "error": "邮箱或密码错误",
            }),
        )));
    }

    if !ratelimit::allow(
        &format!("login:acct:{email}"),
        10,
        StdDuration::from_secs(900),
    ) {
        return Ok(Err(json_response(
            StatusCode::TOO_MANY_REQUESTS,
            json!({
                "ok": false,
                "code": "rate_limited",
                "error": "该账号登录尝试过多，请稍后再试",
            }),
        )));
    }

    let admin = admins::Entity::find()
        .filter(admins::Column::Email.eq(&email))
        .one(&ctx.db)
        .await?;

    let hash_opt = admin.as_ref().map(|a| a.password_hash.clone());
    let verified = verify_password_timing_safe(password, hash_opt).await;

    let Some(admin) = admin.filter(|_| verified) else {
        audit(
            ctx,
            "anonymous",
            "login_failed",
            "admin",
            None,
            Some(&format!("email={email}, ip={ip}, via={via}")),
        )
        .await;
        return Ok(Err(json_response(
            StatusCode::UNAUTHORIZED,
            json!({
                "ok": false,
                "code": "invalid_credentials",
                "error": "邮箱或密码错误",
            }),
        )));
    };

    Ok(Ok(admin))
}

// Auth & Account
// ---------------------------------------------------------------------------

async fn api_me(State(ctx): State<AppContext>, jar: CookieJar) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    };
    let active_sessions = sessions::Entity::find()
        .filter(sessions::Column::AdminId.eq(&admin.id))
        .filter(sessions::Column::ExpiresAt.gt(Utc::now()))
        .count(&ctx.db)
        .await?;
    Ok(api_ok(json!({
        "authenticated": true,
        "admin": {
            "id": admin.id,
            "email": admin.email,
        },
        "csrf": session.csrf,
        "active_sessions": active_sessions,
        "server": server_meta(&ctx),
    })))
}

#[derive(Deserialize)]
struct LoginBody {
    email: String,
    password: String,
    #[serde(default)]
    challenge_token: Option<String>,
    #[serde(default)]
    cap_token: Option<String>,
}

async fn api_login(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    remote: RemoteIP,
    Json(body): Json<LoginBody>,
) -> Result<Response> {
    if !same_origin_ok(&ctx, &headers) {
        return Ok(api_error(StatusCode::FORBIDDEN, "跨站请求被拒绝"));
    }

    let ip = ratelimit::client_ip(&headers, remote);
    let admin = match verify_admin_login_attempt(
        &ctx,
        &ip,
        &body.email,
        body.password,
        body.challenge_token.as_deref(),
        body.cap_token.as_deref(),
        "admin_panel",
    )
    .await?
    {
        Ok(admin) => admin,
        Err(resp) => return Ok(resp),
    };

    let _ = sessions::Entity::delete_many()
        .filter(sessions::Column::ExpiresAt.lt(Utc::now()))
        .exec(&ctx.db)
        .await;
    let token = random_hex(32);
    let csrf = random_hex(32);
    let session = sessions::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        admin_id: Set(admin.id.clone()),
        token_hash: Set(hash_token(&token)),
        csrf: Set(csrf.clone()),
        expires_at: Set(Utc::now() + Duration::hours(SESSION_HOURS)),
        created_at: Set(Utc::now()),
    };
    sessions::Entity::insert(session).exec(&ctx.db).await?;
    audit(
        &ctx,
        &admin.id,
        "login",
        "admin",
        Some(&admin.id),
        Some(&format!("ip={ip}")),
    )
    .await;

    let active_sessions = sessions::Entity::find()
        .filter(sessions::Column::AdminId.eq(&admin.id))
        .filter(sessions::Column::ExpiresAt.gt(Utc::now()))
        .count(&ctx.db)
        .await?;

    let cookie = build_session_cookie(&ctx, token, CookieDuration::hours(SESSION_HOURS));
    let payload = api_ok(json!({
        "authenticated": true,
        "admin": {
            "id": admin.id,
            "email": admin.email,
        },
        "csrf": csrf,
        "active_sessions": active_sessions,
        "server": server_meta(&ctx),
    }));
    let response = (jar.add(cookie), payload).into_response();
    Ok(attach_legacy_cookie_clears(&ctx, response))
}

async fn api_logout(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Result<Response> {
    let (admin, session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    sessions::Entity::delete_by_id(session.id)
        .exec(&ctx.db)
        .await?;
    audit(&ctx, &admin.id, "logout", "admin", Some(&admin.id), None).await;
    let cookie = build_session_cookie(&ctx, String::new(), CookieDuration::seconds(0));
    let response = (jar.add(cookie), api_ok(json!({ "ok": true }))).into_response();
    Ok(attach_legacy_cookie_clears(&ctx, response))
}

async fn api_logout_all(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    sessions::Entity::delete_many()
        .filter(sessions::Column::AdminId.eq(&admin.id))
        .exec(&ctx.db)
        .await?;
    if let Err(e) = api_tokens::revoke_login_tokens(&ctx.db, &admin.id).await {
        tracing::warn!(error = %e, "failed to revoke public login tokens on logout_all");
    }
    audit(
        &ctx,
        &admin.id,
        "logout_all",
        "admin",
        Some(&admin.id),
        None,
    )
    .await;
    let cookie = build_session_cookie(&ctx, String::new(), CookieDuration::seconds(0));
    let response = (jar.add(cookie), api_ok(json!({ "ok": true }))).into_response();
    Ok(attach_legacy_cookie_clears(&ctx, response))
}

#[derive(Deserialize)]
struct PasswordBody {
    current_password: String,
    new_password: String,
    confirm_password: String,
}

async fn api_password_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(body): Json<PasswordBody>,
) -> Result<Response> {
    let (admin, session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    if !ratelimit::allow(
        &format!("pwchange:{}", admin.id),
        5,
        StdDuration::from_secs(900),
    ) {
        return Ok(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "密码修改尝试过于频繁，请稍后再试",
        ));
    }
    if body.new_password.len() < MIN_PASSWORD_LEN || body.new_password.len() > 256 {
        return Ok(api_error(
            StatusCode::BAD_REQUEST,
            "新密码长度必须在 12 到 256 字符之间",
        ));
    }
    if body.new_password != body.confirm_password {
        return Ok(api_error(StatusCode::BAD_REQUEST, "两次输入的新密码不一致"));
    }
    let current_ok =
        verify_password_timing_safe(body.current_password, Some(admin.password_hash.clone())).await;
    if !current_ok {
        return Ok(api_error(StatusCode::BAD_REQUEST, "当前密码不正确"));
    }

    let new_hash = hash_password_async(body.new_password)
        .await
        .map_err(|_| Error::InternalServerError)?;
    let mut active: admins::ActiveModel = admin.clone().into();
    active.password_hash = Set(new_hash);
    active.update(&ctx.db).await?;

    // Rotate the current session (new token + CSRF) and drop every other
    // session, so a stolen cookie stops working after a password change.
    let new_token = random_hex(32);
    let new_csrf = random_hex(32);
    let mut active_session: sessions::ActiveModel = session.clone().into();
    active_session.token_hash = Set(hash_token(&new_token));
    active_session.csrf = Set(new_csrf.clone());
    active_session.update(&ctx.db).await?;

    sessions::Entity::delete_many()
        .filter(sessions::Column::AdminId.eq(&admin.id))
        .filter(sessions::Column::Id.ne(&session.id))
        .exec(&ctx.db)
        .await?;
    if let Err(e) = api_tokens::revoke_login_tokens(&ctx.db, &admin.id).await {
        tracing::warn!(error = %e, "failed to revoke public login tokens on password change");
    }
    audit(
        &ctx,
        &admin.id,
        "change_password",
        "admin",
        Some(&admin.id),
        None,
    )
    .await;
    let cookie = build_session_cookie(&ctx, new_token, CookieDuration::hours(SESSION_HOURS));
    let response = (
        jar.add(cookie),
        api_ok(json!({ "ok": true, "csrf": new_csrf, "active_sessions": 1 })),
    )
        .into_response();
    Ok(attach_legacy_cookie_clears(&ctx, response))
}

// ---------------------------------------------------------------------------
// Forms
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct FormsIndexQuery {
    include_grouped: Option<bool>,
    include_archived: Option<bool>,
    page: Option<u64>,
    q: Option<String>,
    cursor: Option<String>,
}

#[derive(Debug, FromQueryResult)]
struct FormWebhookCountRow {
    form_id: Option<String>,
    webhook_count: i64,
}

#[derive(Debug, FromQueryResult)]
struct FormSummaryTotals {
    total_submissions: Option<i64>,
    total_unread: Option<i64>,
}

#[derive(Debug, FromQueryResult)]
struct FormIndexRow {
    id: String,
    name: String,
    slug: String,
    description: Option<String>,
    is_active: bool,
    group_id: Option<String>,
    archived_at: Option<chrono::DateTime<Utc>>,
    settings: Value,
    created_at: chrono::DateTime<Utc>,
    updated_at: chrono::DateTime<Utc>,
    submission_count: i64,
    pending_count: i64,
}

async fn api_forms_index(
    State(ctx): State<AppContext>,
    _auth: AdminReadAuth,
    Query(query): Query<FormsIndexQuery>,
) -> Result<Response> {
    let mut form_query = forms::Entity::find();
    if !query.include_archived.unwrap_or(false) {
        form_query = form_query.filter(forms::Column::ArchivedAt.is_null());
    }
    if !query.include_grouped.unwrap_or(false) {
        form_query = form_query.filter(forms::Column::GroupId.is_null());
    }
    let q = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(200).collect::<String>());
    if let Some(q) = q.as_deref() {
        let pattern = like_contains(&q.to_ascii_lowercase());
        let lower = |column| Func::lower(Expr::col(column)).like(pattern.clone());
        form_query = form_query.filter(
            Condition::any()
                .add(lower(forms::Column::Name))
                .add(lower(forms::Column::Slug))
                .add(lower(forms::Column::Description)),
        );
    }
    let summary_query = form_query.clone();
    let mut list_base = form_query;
    let cursor_raw = query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let cursor_mode = cursor_raw.is_some();
    if let Some(raw) = cursor_raw {
        let Some((created_at, id)) = cursor::decode(raw) else {
            return Ok(api_error(StatusCode::BAD_REQUEST, "分页游标无效"));
        };
        list_base = list_base.filter(
            Condition::any()
                .add(forms::Column::CreatedAt.lt(created_at))
                .add(
                    Condition::all()
                        .add(forms::Column::CreatedAt.eq(created_at))
                        .add(forms::Column::Id.lt(id)),
                ),
        );
    }

    let total_count = summary_query.clone().count(&ctx.db).await?;
    let (page, total_pages, offset) = pagination_meta(total_count, query.page.unwrap_or(1));
    let mut form_list = if total_count == 0 {
        Vec::new()
    } else {
        let mut list_query = list_base
            .clone()
            .select_only()
            .column(forms::Column::Id)
            .column(forms::Column::Name)
            .column(forms::Column::Slug)
            .column(forms::Column::Description)
            .column(forms::Column::IsActive)
            .column(forms::Column::GroupId)
            .column(forms::Column::ArchivedAt)
            .column(forms::Column::Settings)
            .column(forms::Column::CreatedAt)
            .column(forms::Column::UpdatedAt)
            .column(forms::Column::SubmissionCount)
            .column(forms::Column::PendingCount)
            .order_by_desc(forms::Column::CreatedAt)
            .order_by_desc(forms::Column::Id);
        if !cursor_mode {
            list_query = list_query.offset(offset);
        }
        list_query
            .limit(if cursor_mode {
                PAGE_SIZE + 1
            } else {
                PAGE_SIZE
            })
            .into_model::<FormIndexRow>()
            .all(&ctx.db)
            .await?
    };
    let has_more = if cursor_mode {
        form_list.len() as u64 > PAGE_SIZE
    } else {
        page < total_pages
    };
    if has_more {
        form_list.truncate(PAGE_SIZE as usize);
    }
    let next_cursor = if has_more {
        form_list
            .last()
            .map(|form| cursor::encode(form.created_at, &form.id))
    } else {
        None
    };
    let pagination = if cursor_mode {
        Value::Null
    } else {
        pagination_json(page, total_pages, total_count)
    };

    let summary_row = if total_count == 0 {
        FormSummaryTotals {
            total_submissions: Some(0),
            total_unread: Some(0),
        }
    } else {
        summary_query
            .clone()
            .select_only()
            .column_as(
                Expr::col(forms::Column::SubmissionCount)
                    .sum()
                    .cast_as("bigint"),
                "total_submissions",
            )
            .column_as(
                Expr::col(forms::Column::PendingCount)
                    .sum()
                    .cast_as("bigint"),
                "total_unread",
            )
            .into_model::<FormSummaryTotals>()
            .one(&ctx.db)
            .await?
            .unwrap_or(FormSummaryTotals {
                total_submissions: None,
                total_unread: None,
            })
    };

    let page_form_ids: Vec<String> = form_list.iter().map(|form| form.id.clone()).collect();
    let webhook_map: HashMap<String, i64> = if page_form_ids.is_empty() {
        HashMap::new()
    } else {
        webhook_endpoints::Entity::find()
            .select_only()
            .column(webhook_endpoints::Column::FormId)
            .column_as(
                Expr::col(webhook_endpoints::Column::Id).count(),
                "webhook_count",
            )
            .filter(webhook_endpoints::Column::FormId.is_in(page_form_ids))
            .filter(webhook_endpoints::Column::Enabled.eq(true))
            .group_by(webhook_endpoints::Column::FormId)
            .into_model::<FormWebhookCountRow>()
            .all(&ctx.db)
            .await?
            .into_iter()
            .filter_map(|row| {
                row.form_id
                    .map(|fid| (fid, std::cmp::max(row.webhook_count, 0)))
            })
            .collect()
    };

    let total_webhooks = webhook_endpoints::Entity::find()
        .filter(webhook_endpoints::Column::Enabled.eq(true))
        .count(&ctx.db)
        .await?;

    let display_forms: Vec<Value> = form_list
        .into_iter()
        .map(|form| {
            let webhook_count = webhook_map.get(&form.id).copied().unwrap_or(0);
            let settings = FormSettings::from_value(&form.settings);
            json!({
                "id": form.id,
                "name": form.name,
                "slug": form.slug,
                "description": form.description.unwrap_or_default(),
                "is_active": form.is_active,
                "group_id": form.group_id,
                "archived_at": form.archived_at,
                "challenge_provider": settings.challenge_provider_id(),
                "webhook_count": webhook_count,
                "created_at": form.created_at,
                "updated_at": form.updated_at,
                "total_count": form.submission_count,
                "unread_count": form.pending_count,
            })
        })
        .collect();

    Ok(api_ok(json!({
        "forms": display_forms,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": next_cursor.is_some(),
        "summary": {
            "total_forms": total_count,
            "total_submissions": summary_row.total_submissions.unwrap_or(0),
            "total_unread": summary_row.total_unread.unwrap_or(0),
            "total_webhooks": total_webhooks,
        },
    })))
}

fn form_detail_json(ctx: &AppContext, form: &forms::Model) -> Value {
    let fields = fields_from_schema(&form.schema);
    let settings = FormSettings::from_value(&form.settings);
    let snippets = build_snippets(&app_url(ctx), &form.slug, &fields, &settings);
    json!({
        "form": {
            "id": form.id,
            "name": form.name,
            "slug": form.slug,
            "description": form.description.clone().unwrap_or_default(),
            "is_active": form.is_active,
            "group_id": form.group_id,
            "form_key": form.form_key,
            "template_version": form.template_version,
            "archived_at": form.archived_at,
            "submission_count": form.submission_count,
            "pending_count": form.pending_count,
            "last_submission_at": form.last_submission_at,
            "created_at": form.created_at,
            "updated_at": form.updated_at,
            "fields": fields,
            "settings": {
                "challenge_provider": settings.challenge_provider_id(),
                "honeypot": settings.honeypot,
                "success_redirect_url": settings.success_redirect_url,
                "statuses": settings.statuses,
                "public_results": settings.public_results,
                "pre_hook_fail_open": settings.pre_hook_fail_open,
                "admin_only_policy": settings.admin_only_policy,
                "sanitize_profiles": settings.sanitize_profiles,
            },
        },
        "snippets": snippets,
        "statuses": crate::services::statuses::views(&settings),
    })
}

async fn api_form_show(
    State(ctx): State<AppContext>,
    _auth: AdminReadAuth,
    Path(id): Path<String>,
) -> Result<Response> {
    let Some(form) = forms::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(api_error(StatusCode::NOT_FOUND, "表单不存在"));
    };
    Ok(api_ok(form_detail_json(&ctx, &form)))
}

#[derive(Deserialize)]
struct FormSettingsInput {
    #[serde(default)]
    challenge_provider: String,
    #[serde(default)]
    honeypot: String,
    #[serde(default)]
    success_redirect_url: String,
    #[serde(default = "crate::services::statuses::default_definitions")]
    statuses: Vec<StatusDefinition>,
    #[serde(default)]
    public_results: bool,
    #[serde(default)]
    pre_hook_fail_open: bool,
    #[serde(default = "default_admin_only_policy")]
    admin_only_policy: String,
    #[serde(default)]
    sanitize_profiles: HashMap<String, SanitizeProfileConfig>,
}

fn default_admin_only_policy() -> String {
    "strip".to_string()
}

#[derive(Deserialize)]
struct FormUpsertBody {
    name: String,
    slug: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_true")]
    is_active: bool,
    fields: Vec<FieldDto>,
    settings: FormSettingsInput,
}

fn default_true() -> bool {
    true
}

fn prepare_form_upsert(
    body: FormUpsertBody,
) -> std::result::Result<(String, String, String, bool, Value, FormSettings), String> {
    let challenge_provider = body.settings.challenge_provider.trim().to_string();
    let honeypot = body.settings.honeypot.trim().to_string();
    let mut settings = FormSettings {
        cap_enabled: challenge_provider == "cap",
        challenge_provider,
        honeypot: if honeypot.is_empty() {
            "_gotcha".to_string()
        } else {
            honeypot
        },
        success_redirect_url: body.settings.success_redirect_url.trim().to_string(),
        statuses: body.settings.statuses,
        public_results: body.settings.public_results,
        pre_hook_fail_open: body.settings.pre_hook_fail_open,
        admin_only_policy: body.settings.admin_only_policy,
        sanitize_profiles: body.settings.sanitize_profiles,
    };

    if let Some(err) =
        validate_form_inputs(&body.name, &body.slug, &body.description, &mut settings)
    {
        return Err(err);
    }
    let (schema_value, _parsed_schema) = validate_fields_dto(&body.fields, &settings.honeypot)?;

    Ok((
        body.name.trim().to_string(),
        body.slug.trim().to_string(),
        body.description,
        body.is_active,
        schema_value,
        settings,
    ))
}

async fn api_form_create(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Json(body): Json<FormUpsertBody>,
) -> Result<Response> {
    let admin = auth.admin;
    let (name, slug, description, is_active, schema_value, settings) =
        match prepare_form_upsert(body) {
            Ok(v) => v,
            Err(err) => return Ok(api_error(StatusCode::BAD_REQUEST, err)),
        };

    let now = Utc::now();
    let form_id = Uuid::new_v4().to_string();
    let model = forms::Model {
        id: form_id.clone(),
        slug: slug.clone(),
        name: name.clone(),
        description: Some(description.clone()).filter(|v| !v.trim().is_empty()),
        schema: schema_value.clone(),
        settings: settings.to_value(),
        is_active,
        created_by: admin.id.clone(),
        created_at: now,
        updated_at: now,
        group_id: None,
        form_key: None,
        template_version: None,
        archived_at: None,
        submission_count: 0,
        pending_count: 0,
        last_submission_at: None,
    };
    let active: forms::ActiveModel = model.clone().into();
    if let Err(e) = forms::Entity::insert(active).exec(&ctx.db).await {
        tracing::warn!(error = %e, "form insert failed");
        let (status, msg) = friendly_db_save_error(&e);
        return Ok(api_error(status, msg));
    }
    audit(
        &ctx,
        &admin.id,
        "create",
        "form",
        Some(&form_id),
        Some(&format!("slug={slug}, is_active={is_active}")),
    )
    .await;
    Ok(json_response(
        StatusCode::CREATED,
        form_detail_json(&ctx, &model),
    ))
}

async fn api_form_update(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(id): Path<String>,
    Json(body): Json<FormUpsertBody>,
) -> Result<Response> {
    let admin = auth.admin;
    let Some(existing) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(api_error(StatusCode::NOT_FOUND, "表单不存在"));
    };
    if existing.group_id.is_some() {
        return Ok(api_error(
            StatusCode::BAD_REQUEST,
            "组内表单的字段与设置由表单组模板管理；请编辑表单组模板",
        ));
    }
    let (name, slug, description, is_active, schema_value, settings) =
        match prepare_form_upsert(body) {
            Ok(v) => v,
            Err(err) => return Ok(api_error(StatusCode::BAD_REQUEST, err)),
        };

    let old_slug = existing.slug.clone();
    let mut active: forms::ActiveModel = existing.into();
    active.name = Set(name);
    active.slug = Set(slug.clone());
    active.description = Set(Some(description).filter(|v| !v.trim().is_empty()));
    active.schema = Set(schema_value);
    active.settings = Set(settings.to_value());
    active.is_active = Set(is_active);
    active.updated_at = Set(Utc::now());
    let updated = match active.update(&ctx.db).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = %e, form_id = %id, "form update failed");
            let (status, msg) = friendly_db_save_error(&e);
            return Ok(api_error(status, msg));
        }
    };
    cache::bump_form_results(&ctx, &id).await;
    let detail = if old_slug != slug {
        format!("slug: {old_slug} -> {slug}, is_active={is_active}")
    } else {
        format!("slug={slug}, is_active={is_active}")
    };
    audit(&ctx, &admin.id, "update", "form", Some(&id), Some(&detail)).await;
    Ok(api_ok(form_detail_json(&ctx, &updated)))
}

async fn api_form_reconcile_counters(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(id): Path<String>,
) -> Result<Response> {
    let admin = auth.admin;
    let Some(form) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(api_error(StatusCode::NOT_FOUND, "表单不存在"));
    };
    if let Err(err) = form_counters::recompute(&ctx.db, &id).await {
        tracing::warn!(error = %err, form_id = %id, "reconcile form counters failed");
        return Ok(api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "重算计数器失败，请稍后重试",
        ));
    }
    let updated = forms::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
        .unwrap_or(form);
    audit(
        &ctx,
        &admin.id,
        "reconcile_counters",
        "form",
        Some(&id),
        Some(&format!(
            "submissions={}, pending={}",
            updated.submission_count, updated.pending_count
        )),
    )
    .await;
    Ok(api_ok(json!({
        "ok": true,
        "form_id": id,
        "submission_count": updated.submission_count,
        "pending_count": updated.pending_count,
        "last_submission_at": updated.last_submission_at,
    })))
}

#[derive(Deserialize, Default)]
struct FormArchiveBody {
    #[serde(default = "default_true")]
    archived: bool,
}

async fn api_form_archive(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(id): Path<String>,
    Json(body): Json<FormArchiveBody>,
) -> Result<Response> {
    let admin = auth.admin;
    let Some(existing) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(api_error(StatusCode::NOT_FOUND, "表单不存在"));
    };
    let now = Utc::now();
    let mut active: forms::ActiveModel = existing.clone().into();
    active.archived_at = Set(if body.archived { Some(now) } else { None });
    if body.archived {
        active.is_active = Set(false);
    }
    active.updated_at = Set(now);
    let updated = active.update(&ctx.db).await?;
    cache::bump_form_results(&ctx, &id).await;
    audit(
        &ctx,
        &admin.id,
        if body.archived {
            "archive"
        } else {
            "unarchive"
        },
        "form",
        Some(&id),
        Some(&format!("slug={}", existing.slug)),
    )
    .await;
    Ok(api_ok(form_detail_json(&ctx, &updated)))
}

#[derive(Deserialize, Default)]
struct ConfirmQuery {
    confirm: Option<bool>,
}

async fn api_form_delete(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(id): Path<String>,
    Query(query): Query<ConfirmQuery>,
) -> Result<Response> {
    let admin = auth.admin;
    let Some(existing) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(api_error(StatusCode::NOT_FOUND, "表单不存在"));
    };
    if existing.group_id.is_some() {
        return Ok(api_error(
            StatusCode::BAD_REQUEST,
            "组内表单请使用归档，不直接删除（保留历史提交记录）",
        ));
    }
    if query.confirm == Some(false) {
        return Ok(api_error(StatusCode::BAD_REQUEST, "删除表单需要二次确认"));
    }

    let tx = ctx.db.begin().await?;
    webhooks::delete_for_form(&tx, &id).await?;
    email_outbox::Entity::delete_many()
        .filter(email_outbox::Column::FormId.eq(&id))
        .exec(&tx)
        .await?;
    submissions::Entity::delete_many()
        .filter(submissions::Column::FormId.eq(&id))
        .exec(&tx)
        .await?;
    forms::Entity::delete_by_id(id.clone()).exec(&tx).await?;
    tx.commit().await?;
    cache::bump_form_results(&ctx, &id).await;

    audit(
        &ctx,
        &admin.id,
        "delete",
        "form",
        Some(&id),
        Some(&format!("slug={}", existing.slug)),
    )
    .await;
    Ok(api_ok(json!({ "ok": true })))
}

// ---------------------------------------------------------------------------
// Submissions
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct SubmissionsQuery {
    status: Option<String>,
    q: Option<String>,
    deleted_only: Option<bool>,
    page: Option<u64>,
    cursor: Option<String>,
}

fn summarize_payload(schema: Option<&FormSchema>, payload: &Value) -> String {
    let Some(map) = payload.as_object() else {
        return "—".to_string();
    };
    let mut parts = Vec::new();
    if let Some(schema) = schema {
        for field in &schema.fields {
            if let Some(val) = map.get(&field.name) {
                let text = match val {
                    Value::String(s) if !s.trim().is_empty() => s.trim().to_string(),
                    Value::Bool(b) => if *b { "✓" } else { "✗" }.to_string(),
                    _ => continue,
                };
                let snippet: String = text.chars().take(48).collect();
                parts.push(format!("{}: {snippet}", field.label_or_name()));
                if parts.len() >= 2 {
                    break;
                }
            }
        }
    }
    if parts.is_empty() {
        for (k, v) in map.iter().take(2) {
            if let Value::String(s) = v {
                let snippet: String = s.trim().chars().take(48).collect();
                if !snippet.is_empty() {
                    parts.push(format!("{k}: {snippet}"));
                }
            }
        }
    }
    if parts.is_empty() {
        "—".to_string()
    } else {
        parts.join(" · ")
    }
}

/// Case-insensitive `contains` pattern with LIKE metacharacters escaped, so a
/// search term can never widen the match to the whole table.
pub(crate) fn like_contains(needle: &str) -> LikeExpr {
    let escaped = needle
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    LikeExpr::new(format!("%{escaped}%")).escape('\\')
}

/// Database-side search across id, IP, notes and the JSON payload.
///
/// Pushing this into SQL keeps the admin search path from loading thousands of
/// rows (and copying every payload) into application memory.
pub(crate) fn search_condition(needle: &str) -> Condition {
    let pattern = like_contains(&needle.to_ascii_lowercase());
    let lower = |expr: Expr| -> Expr { Func::lower(expr).into() };
    Condition::any()
        .add(lower(Expr::col(submissions::Column::Id)).like(pattern.clone()))
        .add(lower(Expr::col(submissions::Column::Ip)).like(pattern.clone()))
        .add(lower(Expr::col(submissions::Column::Notes)).like(pattern.clone()))
        .add(lower(Expr::col(submissions::Column::Payload).cast_as("text")).like(pattern))
}

/// Shared filter builder for the submissions list and export endpoints.
fn submission_filter(
    form_id: &str,
    settings: &FormSettings,
    status: &str,
    q: &str,
    deleted_only: bool,
) -> Select<submissions::Entity> {
    let mut query = submissions::Entity::find().filter(submissions::Column::FormId.eq(form_id));
    if deleted_only {
        query = query.filter(submissions::Column::DeletedAt.is_not_null());
    } else {
        query = query.filter(submissions::Column::DeletedAt.is_null());
    }
    let readable: Vec<String> = statuses::views(settings)
        .into_iter()
        .filter(|s| s.admin_read)
        .map(|s| s.key)
        .collect();
    if !status.is_empty() {
        query = query.filter(submissions::Column::Status.eq(status));
    } else if !readable.is_empty() {
        query = query.filter(submissions::Column::Status.is_in(readable));
    }
    if !q.is_empty() {
        let bounded: String = q.chars().take(200).collect();
        query = query.filter(search_condition(&bounded));
    }
    query
}

async fn api_submissions_index(
    State(ctx): State<AppContext>,
    _auth: AdminReadAuth,
    Path(id): Path<String>,
    Query(query): Query<SubmissionsQuery>,
) -> Result<Response> {
    let Some(form) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(api_error(StatusCode::NOT_FOUND, "表单不存在"));
    };

    let settings = FormSettings::from_value(&form.settings);
    let deleted_only = query.deleted_only.unwrap_or(false);
    let status_filter = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| statuses::can_admin_read(&settings, s))
        .unwrap_or("")
        .to_string();
    let search_query = query.q.unwrap_or_default().trim().to_string();
    let mut base_query =
        submission_filter(&id, &settings, &status_filter, &search_query, deleted_only);
    let cursor_raw = query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let cursor_mode = cursor_raw.is_some();
    if let Some(raw) = cursor_raw {
        let Some((created_at, id)) = cursor::decode(raw) else {
            return Ok(api_error(StatusCode::BAD_REQUEST, "分页游标无效"));
        };
        base_query = base_query.filter(
            Condition::any()
                .add(submissions::Column::CreatedAt.lt(created_at))
                .add(
                    Condition::all()
                        .add(submissions::Column::CreatedAt.eq(created_at))
                        .add(submissions::Column::Id.lt(id)),
                ),
        );
    }

    let (rows, pagination, next_cursor) = if cursor_mode {
        let mut rows = base_query
            .order_by_desc(submissions::Column::CreatedAt)
            .order_by_desc(submissions::Column::Id)
            .limit(PAGE_SIZE + 1)
            .all(&ctx.db)
            .await?;
        let has_more = rows.len() as u64 > PAGE_SIZE;
        if has_more {
            rows.truncate(PAGE_SIZE as usize);
        }
        let next = if has_more {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (rows, Value::Null, next)
    } else {
        let total_count = base_query.clone().count(&ctx.db).await?;
        let (page, total_pages, offset) = pagination_meta(total_count, query.page.unwrap_or(1));
        let rows = if total_count == 0 {
            Vec::new()
        } else {
            base_query
                .order_by_desc(submissions::Column::CreatedAt)
                .order_by_desc(submissions::Column::Id)
                .offset(offset)
                .limit(PAGE_SIZE)
                .all(&ctx.db)
                .await?
        };
        let next = if page < total_pages {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (rows, pagination_json(page, total_pages, total_count), next)
    };

    let deleted_count = submissions::Entity::find()
        .filter(submissions::Column::FormId.eq(&id))
        .filter(submissions::Column::DeletedAt.is_not_null())
        .count(&ctx.db)
        .await?;

    let parsed_schema = parse_schema(&form.schema).ok();
    let display_rows: Vec<Value> = rows
        .into_iter()
        .map(|item| {
            let summary = summarize_payload(parsed_schema.as_ref(), &item.payload);
            json!({
                "id": item.id,
                "status": item.status,
                "status_label": statuses::label(&settings, &item.status),
                "version": item.version,
                "deleted_at": item.deleted_at,
                "ip": item.ip,
                "created_at": item.created_at,
                "summary": summary,
            })
        })
        .collect();

    Ok(api_ok(json!({
        "form": {
            "id": form.id,
            "name": form.name,
            "slug": form.slug,
            "is_active": form.is_active,
        },
        "statuses": statuses::views(&settings),
        "deleted_only": deleted_only,
        "deleted_count": deleted_count,
        "submissions": display_rows,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": next_cursor.is_some(),
    })))
}

#[derive(Deserialize, Default)]
struct ExportQuery {
    format: Option<String>,
    status: Option<String>,
    q: Option<String>,
}

/// Neutralizes CSV formula injection (`=`, `+`, `-`, `@`, tab, CR) and quotes cell per RFC 4180.
fn csv_escape_cell(raw: &str) -> String {
    let trimmed_start = raw.trim_start_matches([' ', '\t', '\r', '\n', '\x0b', '\x0c']);
    let needs_formula_guard = trimmed_start
        .chars()
        .next()
        .map(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'))
        .unwrap_or(false);
    let safe = if needs_formula_guard {
        format!("'{raw}")
    } else {
        raw.to_string()
    };
    if safe.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

const EXPORT_MAX_ROWS: u64 = 5000;
const EXPORT_BATCH_ROWS: u64 = 200;

fn export_io_error(err: sea_orm::DbErr) -> std::io::Error {
    std::io::Error::other(err.to_string())
}

fn apply_export_keyset(
    query: Select<submissions::Entity>,
    last_cursor: &Option<(chrono::DateTime<Utc>, String)>,
) -> Select<submissions::Entity> {
    if let Some((last_ts, last_id)) = last_cursor {
        query.filter(
            Condition::any()
                .add(submissions::Column::CreatedAt.lt(*last_ts))
                .add(
                    Condition::all()
                        .add(submissions::Column::CreatedAt.eq(*last_ts))
                        .add(submissions::Column::Id.lt(last_id.clone())),
                ),
        )
    } else {
        query
    }
}

struct CsvCursor {
    db: DatabaseConnection,
    query: Select<submissions::Entity>,
    fields: Vec<Field>,
    header: String,
    last_cursor: Option<(chrono::DateTime<Utc>, String)>,
    remaining: u64,
    first: bool,
}

fn csv_header_line(fields: &[Field]) -> String {
    let mut cols = vec![
        "id".to_string(),
        "created_at".to_string(),
        "status".to_string(),
        "ip".to_string(),
        "notes".to_string(),
    ];
    cols.extend(fields.iter().map(|f| f.name.clone()));
    let mut line = String::from("\u{FEFF}");
    line.push_str(
        &cols
            .iter()
            .map(|c| csv_escape_cell(c))
            .collect::<Vec<_>>()
            .join(","),
    );
    line.push('\n');
    line
}

fn csv_row_line(row: &submissions::Model, fields: &[Field]) -> String {
    let payload_map = row.payload.as_object();
    let mut cols = vec![
        row.id.clone(),
        row.created_at.to_rfc3339(),
        row.status.clone(),
        row.ip.clone().unwrap_or_default(),
        row.notes.clone().unwrap_or_default(),
    ];
    for field in fields {
        let val = if field.derived.is_some() {
            payload_map
                .and_then(|m| crate::services::schema::derived_value(field, m))
                .and_then(|v| v.as_str().map(ToString::to_string))
                .unwrap_or_default()
        } else {
            payload_map
                .and_then(|m| m.get(&field.name))
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Bool(b) => b.to_string(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                })
                .unwrap_or_default()
        };
        cols.push(val);
    }
    let mut line = cols
        .iter()
        .map(|c| csv_escape_cell(c))
        .collect::<Vec<_>>()
        .join(",");
    line.push('\n');
    line
}

fn csv_export_stream(
    db: DatabaseConnection,
    query: Select<submissions::Entity>,
    fields: Vec<Field>,
    rows: u64,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send {
    let header = csv_header_line(&fields);
    try_unfold(
        CsvCursor {
            db,
            query,
            fields,
            header,
            last_cursor: None,
            remaining: rows,
            first: true,
        },
        |mut cursor| async move {
            if cursor.remaining == 0 && !cursor.first {
                return Ok(None);
            }
            let batch = if cursor.remaining == 0 {
                Vec::new()
            } else {
                apply_export_keyset(cursor.query.clone(), &cursor.last_cursor)
                    .order_by_desc(submissions::Column::CreatedAt)
                    .order_by_desc(submissions::Column::Id)
                    .limit(std::cmp::min(EXPORT_BATCH_ROWS, cursor.remaining))
                    .all(&cursor.db)
                    .await
                    .map_err(export_io_error)?
            };
            if batch.is_empty() && !cursor.first {
                return Ok(None);
            }
            let mut chunk = String::new();
            if cursor.first {
                chunk.push_str(&cursor.header);
                cursor.first = false;
            }
            for row in &batch {
                chunk.push_str(&csv_row_line(row, &cursor.fields));
            }
            if let Some(last) = batch.last() {
                cursor.last_cursor = Some((last.created_at, last.id.clone()));
            }
            cursor.remaining = cursor.remaining.saturating_sub(batch.len() as u64);
            Ok(Some((Bytes::from(chunk.into_bytes()), cursor)))
        },
    )
}

struct JsonCursor {
    db: DatabaseConnection,
    query: Select<submissions::Entity>,
    last_cursor: Option<(chrono::DateTime<Utc>, String)>,
    remaining: u64,
    started: bool,
    first_row: bool,
    closed: bool,
}

fn json_export_stream(
    db: DatabaseConnection,
    query: Select<submissions::Entity>,
    rows: u64,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send {
    try_unfold(
        JsonCursor {
            db,
            query,
            last_cursor: None,
            remaining: rows,
            started: false,
            first_row: true,
            closed: false,
        },
        |mut cursor| async move {
            if cursor.closed {
                return Ok(None);
            }
            let batch = if cursor.remaining == 0 {
                Vec::new()
            } else {
                apply_export_keyset(cursor.query.clone(), &cursor.last_cursor)
                    .order_by_desc(submissions::Column::CreatedAt)
                    .order_by_desc(submissions::Column::Id)
                    .limit(std::cmp::min(EXPORT_BATCH_ROWS, cursor.remaining))
                    .all(&cursor.db)
                    .await
                    .map_err(export_io_error)?
            };
            let mut chunk = String::new();
            if !cursor.started {
                chunk.push('[');
                cursor.started = true;
            }
            if batch.is_empty() {
                chunk.push(']');
                cursor.closed = true;
            } else {
                for row in &batch {
                    if !cursor.first_row {
                        chunk.push(',');
                    }
                    chunk.push_str(&serde_json::to_string(row).map_err(|e| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())
                    })?);
                    cursor.first_row = false;
                }
                if let Some(last) = batch.last() {
                    cursor.last_cursor = Some((last.created_at, last.id.clone()));
                }
                cursor.remaining = cursor.remaining.saturating_sub(batch.len() as u64);
            }
            Ok(Some((Bytes::from(chunk.into_bytes()), cursor)))
        },
    )
}

fn download_response(body: Body, content_type: &'static str, disposition: String) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(val) = HeaderValue::from_str(&disposition) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, val);
    }
    response
}

async fn api_submissions_export(
    State(ctx): State<AppContext>,
    auth: AdminReadAuth,
    Path(id): Path<String>,
    Query(query): Query<ExportQuery>,
) -> Result<Response> {
    let admin = auth.admin;
    let Some(form) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(api_error(StatusCode::NOT_FOUND, "表单不存在"));
    };

    // Exports are the most expensive read path; keep a per-admin ceiling so a
    // stolen session cannot drive the database into the ground.
    if !ratelimit::allow(
        &format!("admin:export:{}", admin.id),
        10,
        StdDuration::from_secs(60),
    ) {
        return Ok(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "导出过于频繁，请稍后再试",
        ));
    }

    let fmt = query.format.as_deref().unwrap_or("csv");
    if !matches!(fmt, "csv" | "json") {
        return Ok(api_error(StatusCode::BAD_REQUEST, "不支持的导出格式"));
    }

    let settings = FormSettings::from_value(&form.settings);
    let status_filter = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| statuses::can_admin_read(&settings, s));
    let search_filter = query.q.unwrap_or_default().trim().to_string();

    let base = submission_filter(
        &id,
        &settings,
        status_filter.unwrap_or(""),
        &search_filter,
        false,
    );
    let total_count = base.clone().count(&ctx.db).await?;
    let export_rows = std::cmp::min(total_count, EXPORT_MAX_ROWS);

    audit(
        &ctx,
        &admin.id,
        "export",
        "form",
        Some(&id),
        Some(&format!(
            "format={fmt}, total={total_count}, exported={export_rows}"
        )),
    )
    .await;

    if fmt == "json" {
        let stream = json_export_stream(ctx.db.clone(), base, export_rows);
        return Ok(download_response(
            Body::from_stream(stream),
            "application/json; charset=utf-8",
            format!("attachment; filename=\"{}-submissions.json\"", form.slug),
        ));
    }

    let fields: Vec<Field> = parse_schema(&form.schema)
        .map(|s| s.fields)
        .unwrap_or_default();
    let stream = csv_export_stream(ctx.db.clone(), base, fields, export_rows);
    Ok(download_response(
        Body::from_stream(stream),
        "text/csv; charset=utf-8",
        format!("attachment; filename=\"{}-submissions.csv\"", form.slug),
    ))
}

#[derive(Deserialize)]
struct BulkBody {
    action: String,
    ids: Vec<String>,
    #[serde(default)]
    confirm: bool,
}

async fn api_submissions_bulk(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(form_id): Path<String>,
    Json(body): Json<BulkBody>,
) -> Result<Response> {
    let admin = auth.admin;
    if !ratelimit::allow(
        &format!("admin:bulk:{}", admin.id),
        30,
        StdDuration::from_secs(60),
    ) {
        return Ok(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "批量操作过于频繁，请稍后再试",
        ));
    }

    let ids: Vec<String> = body
        .ids
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .take(200)
        .collect();
    if ids.is_empty() {
        return Ok(api_error(StatusCode::BAD_REQUEST, "请至少选择一条记录"));
    }

    let Some(form) = forms::Entity::find_by_id(form_id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "表单不存在"));
    };
    let settings = FormSettings::from_value(&form.settings);
    let action = body.action.trim();
    let affected: u64;
    match action {
        _ if statuses::allowed(&settings, action) => {
            let tx = ctx.db.begin().await?;
            let now = Utc::now();
            let targets = submissions::Entity::find()
                .filter(submissions::Column::FormId.eq(&form_id))
                .filter(submissions::Column::Id.is_in(ids.clone()))
                .filter(submissions::Column::DeletedAt.is_null())
                .all(&tx)
                .await?;
            let mut pending_delta = 0i64;
            let mut updated_count = 0u64;
            for sub in targets {
                if sub.status == action {
                    continue;
                }
                let old_status = sub.status.clone();
                let next_ver = sub.version + 1;
                let res = submissions::Entity::update_many()
                    .col_expr(submissions::Column::Status, Expr::value(action.to_string()))
                    .col_expr(submissions::Column::Version, Expr::value(next_ver))
                    .col_expr(submissions::Column::UpdatedAt, Expr::value(now))
                    .col_expr(submissions::Column::StatusUpdatedAt, Expr::value(Some(now)))
                    .filter(submissions::Column::Id.eq(&sub.id))
                    .filter(submissions::Column::Version.eq(sub.version))
                    .filter(submissions::Column::DeletedAt.is_null())
                    .exec(&tx)
                    .await?;
                if res.rows_affected == 1 {
                    updated_count += 1;
                    pending_delta += i64::from(action == statuses::UNREAD)
                        - i64::from(old_status == statuses::UNREAD);
                    let mut after = sub.clone();
                    after.status = action.to_string();
                    after.version = next_ver;
                    after.updated_at = now;
                    after.status_updated_at = Some(now);
                    events::record_status_change(
                        &tx,
                        &form,
                        &after,
                        &old_status,
                        action,
                        EventActor::admin(admin.id.clone()),
                        None,
                        0,
                    )
                    .await
                    .map_err(|e| Error::string(&e))?;
                }
            }
            form_counters::adjust_pending(&tx, &form_id, pending_delta).await;
            tx.commit().await?;
            affected = updated_count;
            audit(
                &ctx,
                &admin.id,
                "bulk_update",
                "form",
                Some(&form_id),
                Some(&format!("status={action}, count={affected}")),
            )
            .await;
        }
        "soft_delete" | "delete" => {
            let tx = ctx.db.begin().await?;
            let now = Utc::now();
            let targets = submissions::Entity::find()
                .filter(submissions::Column::FormId.eq(&form_id))
                .filter(submissions::Column::Id.is_in(ids.clone()))
                .filter(submissions::Column::DeletedAt.is_null())
                .all(&tx)
                .await?;
            let mut deleted_total = 0i64;
            let mut deleted_pending = 0i64;
            for sub in targets {
                let next_ver = sub.version + 1;
                let res = submissions::Entity::update_many()
                    .col_expr(submissions::Column::DeletedAt, Expr::value(Some(now)))
                    .col_expr(submissions::Column::Version, Expr::value(next_ver))
                    .col_expr(submissions::Column::UpdatedAt, Expr::value(now))
                    .filter(submissions::Column::Id.eq(&sub.id))
                    .filter(submissions::Column::Version.eq(sub.version))
                    .filter(submissions::Column::DeletedAt.is_null())
                    .exec(&tx)
                    .await?;
                if res.rows_affected == 1 {
                    deleted_total += 1;
                    if sub.status == statuses::UNREAD {
                        deleted_pending += 1;
                    }
                    let mut after = sub.clone();
                    after.deleted_at = Some(now);
                    after.version = next_ver;
                    after.updated_at = now;
                    events::record(
                        &tx,
                        events::RecordEvent {
                            event_type: events::EVENT_SUBMISSION_DELETED,
                            form: &form,
                            submission: &after,
                            from_status: Some(&sub.status),
                            to_status: None,
                            actor: EventActor::admin(admin.id.clone()),
                            reason: Some("bulk soft delete"),
                            chain_depth: 0,
                        },
                    )
                    .await
                    .map_err(|e| Error::string(&e))?;
                }
            }
            form_counters::adjust_counts(&tx, &form_id, -deleted_total, -deleted_pending).await;
            tx.commit().await?;
            affected = deleted_total as u64;
            audit(
                &ctx,
                &admin.id,
                "bulk_soft_delete",
                "form",
                Some(&form_id),
                Some(&format!("count={deleted_total}")),
            )
            .await;
        }
        "restore" => {
            let tx = ctx.db.begin().await?;
            let now = Utc::now();
            let targets = submissions::Entity::find()
                .filter(submissions::Column::FormId.eq(&form_id))
                .filter(submissions::Column::Id.is_in(ids.clone()))
                .filter(submissions::Column::DeletedAt.is_not_null())
                .all(&tx)
                .await?;
            let mut restored_total = 0i64;
            let mut restored_pending = 0i64;
            for sub in targets {
                let next_ver = sub.version + 1;
                let res = submissions::Entity::update_many()
                    .col_expr(
                        submissions::Column::DeletedAt,
                        Expr::value(Option::<chrono::DateTime<Utc>>::None),
                    )
                    .col_expr(submissions::Column::Version, Expr::value(next_ver))
                    .col_expr(submissions::Column::UpdatedAt, Expr::value(now))
                    .filter(submissions::Column::Id.eq(&sub.id))
                    .filter(submissions::Column::Version.eq(sub.version))
                    .filter(submissions::Column::DeletedAt.is_not_null())
                    .exec(&tx)
                    .await?;
                if res.rows_affected == 1 {
                    restored_total += 1;
                    if sub.status == statuses::UNREAD {
                        restored_pending += 1;
                    }
                }
            }
            form_counters::adjust_counts(&tx, &form_id, restored_total, restored_pending).await;
            tx.commit().await?;
            affected = restored_total as u64;
            audit(
                &ctx,
                &admin.id,
                "bulk_restore",
                "form",
                Some(&form_id),
                Some(&format!("count={restored_total}")),
            )
            .await;
        }
        "purge" => {
            if !body.confirm {
                return Ok(api_error(
                    StatusCode::BAD_REQUEST,
                    "物理清理（purge）必须显式确认（confirm=true）",
                ));
            }
            let tx = ctx.db.begin().await?;
            let targets = submissions::Entity::find()
                .filter(submissions::Column::FormId.eq(&form_id))
                .filter(submissions::Column::Id.is_in(ids.clone()))
                .all(&tx)
                .await?;
            let target_ids: Vec<String> = targets.iter().map(|s| s.id.clone()).collect();
            let live_total = targets.iter().filter(|s| s.deleted_at.is_none()).count() as i64;
            let live_pending = targets
                .iter()
                .filter(|s| s.deleted_at.is_none() && s.status == statuses::UNREAD)
                .count() as i64;
            if !target_ids.is_empty() {
                email_outbox::Entity::delete_many()
                    .filter(email_outbox::Column::FormId.eq(&form_id))
                    .filter(email_outbox::Column::SubmissionId.is_in(target_ids.clone()))
                    .exec(&tx)
                    .await?;
                webhook_deliveries::Entity::delete_many()
                    .filter(webhook_deliveries::Column::FormId.eq(&form_id))
                    .filter(webhook_deliveries::Column::SubmissionId.is_in(target_ids.clone()))
                    .exec(&tx)
                    .await?;
                submission_events::Entity::delete_many()
                    .filter(submission_events::Column::FormId.eq(&form_id))
                    .filter(submission_events::Column::SubmissionId.is_in(target_ids.clone()))
                    .exec(&tx)
                    .await?;
                let purged = submissions::Entity::delete_many()
                    .filter(submissions::Column::FormId.eq(&form_id))
                    .filter(submissions::Column::Id.is_in(target_ids))
                    .exec(&tx)
                    .await?;
                affected = purged.rows_affected;
                if live_total > 0 {
                    form_counters::adjust_counts(&tx, &form_id, -live_total, -live_pending).await;
                }
            } else {
                affected = 0;
            }
            tx.commit().await?;
            audit(
                &ctx,
                &admin.id,
                "bulk_purge",
                "form",
                Some(&form_id),
                Some(&format!("purged={affected}")),
            )
            .await;
        }
        _ => return Ok(api_error(StatusCode::BAD_REQUEST, "无效的批量操作")),
    }

    cache::bump_form_results(&ctx, &form_id).await;
    Ok(api_ok(json!({ "ok": true, "affected": affected })))
}

#[derive(Deserialize)]
struct LookupQuery {
    q: Option<String>,
}

/// Computes an exclusive upper bound for a lowercase UUID prefix (`[0-9a-f-]`)
/// that is strictly greater than every UUID sharing `prefix` under both ASCII/C
/// and UCA (`en_US.UTF-8`) collations, enabling a B-tree primary-key range scan.
fn next_uuid_prefix_upper(prefix: &str) -> Option<String> {
    let last = prefix.chars().last()?;
    let next = match last {
        '0'..='8' => (last as u8 + 1) as char,
        '9' => 'a',
        'a'..='f' => (last as u8 + 1) as char,
        '-' => 'g',
        _ => return None,
    };
    let mut out = prefix[..prefix.len() - last.len_utf8()].to_string();
    out.push(next);
    Some(out)
}

async fn api_submission_lookup(
    State(ctx): State<AppContext>,
    _auth: AdminReadAuth,
    Query(query): Query<LookupQuery>,
) -> Result<Response> {
    let q = query.q.unwrap_or_default().trim().to_ascii_lowercase();
    if q.is_empty() {
        return Ok(api_ok(json!({ "matches": [], "exact": null })));
    }
    if !q.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Ok(api_error(
            StatusCode::BAD_REQUEST,
            "提交 ID 只能包含十六进制字母、数字和连字符",
        ));
    }

    if let Some(submission) = submissions::Entity::find_by_id(q.clone())
        .one(&ctx.db)
        .await?
    {
        return Ok(api_ok(json!({
            "exact": submission.id,
            "matches": [{
                "id": submission.id,
                "status": submission.status,
                "deleted_at": submission.deleted_at,
                "created_at": submission.created_at,
            }],
        })));
    }

    if q.len() < 8 {
        return Ok(api_error(
            StatusCode::NOT_FOUND,
            "没有找到该提交；前缀查找至少需要 8 位",
        ));
    }

    let mut lookup = submissions::Entity::find()
        .filter(submissions::Column::Id.gte(q.clone()))
        .filter(submissions::Column::Id.starts_with(&q));
    if let Some(upper) = next_uuid_prefix_upper(&q) {
        lookup = lookup.filter(submissions::Column::Id.lt(upper));
    }
    let matches = lookup
        .order_by_desc(submissions::Column::CreatedAt)
        .limit(20)
        .all(&ctx.db)
        .await?;
    let exact = if matches.len() == 1 {
        Some(matches[0].id.clone())
    } else {
        None
    };
    let display_matches: Vec<Value> = matches
        .into_iter()
        .map(|item| {
            json!({
                "id": item.id,
                "status": item.status,
                "deleted_at": item.deleted_at,
                "created_at": item.created_at,
            })
        })
        .collect();
    Ok(api_ok(json!({
        "exact": exact,
        "matches": display_matches,
    })))
}

fn submission_rows(form: &forms::Model, payload: &Map<String, Value>) -> Vec<Value> {
    let settings = FormSettings::from_value(&form.settings);
    let honeypot = settings.honeypot.trim();
    let mut rows = Vec::new();
    let mut used = HashSet::new();
    if let Ok(schema) = parse_schema(&form.schema) {
        for field in schema.fields {
            used.insert(field.name.clone());
            let raw = payload.get(&field.name);
            let value = if field.derived.is_some() {
                crate::services::schema::derived_value(&field, payload)
                    .and_then(|value| value.as_str().map(ToString::to_string))
                    .unwrap_or_else(|| "—".to_string())
            } else {
                match field.kind.as_str() {
                    "checkbox" => {
                        let checked = match raw {
                            Some(Value::Bool(v)) => *v,
                            Some(Value::String(v)) => matches!(
                                v.trim().to_ascii_lowercase().as_str(),
                                "1" | "on" | "true" | "yes" | "agree"
                            ),
                            _ => false,
                        };
                        if checked {
                            "已勾选".to_string()
                        } else {
                            "未勾选".to_string()
                        }
                    }
                    _ => match raw {
                        Some(Value::String(v)) => v.clone(),
                        Some(Value::Null) | None => "—".to_string(),
                        Some(other) => other.to_string(),
                    },
                }
            };
            rows.push(json!({
                "name": field.name,
                "label": if field.label.trim().is_empty() { field.name.clone() } else { field.label },
                "kind": field.kind,
                "admin_only": field.admin_only,
                "value": value,
            }));
        }
    }
    for (key, value) in payload {
        if used.contains(key) || key == "cap_token" || key == "_gotcha" || key == honeypot {
            continue;
        }
        let value = match value {
            Value::String(v) => v.clone(),
            Value::Null => "—".to_string(),
            other => other.to_string(),
        };
        rows.push(json!({
            "name": key,
            "label": key,
            "kind": "unknown",
            "admin_only": false,
            "value": value,
        }));
    }
    rows
}

async fn submission_detail_payload(
    ctx: &AppContext,
    submission: &submissions::Model,
    form: &forms::Model,
) -> Result<Value> {
    let payload_rows = submission
        .payload
        .as_object()
        .map(|map| submission_rows(form, map))
        .unwrap_or_default();
    let deliveries = webhook_deliveries::Entity::find()
        .filter(webhook_deliveries::Column::SubmissionId.eq(&submission.id))
        .order_by_desc(webhook_deliveries::Column::CreatedAt)
        .limit(50)
        .all(&ctx.db)
        .await?;
    let ep_ids: Vec<String> = deliveries
        .iter()
        .map(|d| d.endpoint_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let ep_names: HashMap<String, String> = if ep_ids.is_empty() {
        HashMap::new()
    } else {
        webhook_endpoints::Entity::find()
            .filter(webhook_endpoints::Column::Id.is_in(ep_ids))
            .all(&ctx.db)
            .await?
            .into_iter()
            .map(|e| (e.id, e.name))
            .collect()
    };
    let delivery_rows: Vec<Value> = deliveries
        .into_iter()
        .map(|d| {
            json!({
                "id": d.id,
                "event_id": d.event_id,
                "endpoint_id": d.endpoint_id,
                "endpoint_name": ep_names.get(&d.endpoint_id).cloned().unwrap_or_else(|| d.endpoint_id.clone()),
                "status": d.status,
                "attempts": d.attempts,
                "response_status": d.response_status,
                "last_error": d.last_error,
                "execution_log": d.execution_log,
                "created_at": d.created_at,
                "updated_at": d.updated_at,
                "next_attempt_at": d.next_attempt_at,
                "can_retry": d.status != "running",
            })
        })
        .collect();
    let payload_map = submission.payload.as_object().cloned().unwrap_or_default();
    let admin_fields: Vec<Value> = crate::services::schema::parse_schema(&form.schema)
        .map(|schema| {
            schema
                .fields
                .iter()
                .filter(|field| field.admin_only)
                .map(|field| {
                    json!({
                        "name": field.name,
                        "label": field.label_or_name(),
                        "kind": field.kind,
                        "required": field.required,
                        "max_length": field.max_length,
                        "options": field.options,
                        "value": payload_map.get(&field.name).cloned().unwrap_or(Value::Null),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let form_settings = FormSettings::from_value(&form.settings);

    Ok(json!({
        "submission": {
            "id": submission.id,
            "form_id": submission.form_id,
            "status": submission.status,
            "status_label": statuses::label(&form_settings, &submission.status),
            "version": submission.version,
            "deleted_at": submission.deleted_at,
            "ip": submission.ip,
            "user_agent": submission.user_agent,
            "notes": submission.notes.clone().unwrap_or_default(),
            "payload": submission.payload,
            "created_at": submission.created_at,
            "updated_at": submission.updated_at,
        },
        "form": {
            "id": form.id,
            "name": form.name,
            "slug": form.slug,
        },
        "payload_rows": payload_rows,
        "webhook_deliveries": delivery_rows,
        "statuses": statuses::views(&form_settings),
        "admin_fields": admin_fields,
    }))
}

async fn api_submission_show(
    State(ctx): State<AppContext>,
    _auth: AdminReadAuth,
    Path(id): Path<String>,
) -> Result<Response> {
    let Some(submission) = submissions::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(api_error(StatusCode::NOT_FOUND, "记录不存在"));
    };
    let Some(form) = forms::Entity::find_by_id(submission.form_id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "所属表单不存在"));
    };
    Ok(api_ok(
        submission_detail_payload(&ctx, &submission, &form).await?,
    ))
}

#[derive(Deserialize)]
struct SubmissionUpdateBody {
    status: Option<String>,
    notes: Option<String>,
    payload: Option<Map<String, Value>>,
    version: Option<i64>,
    reason: Option<String>,
}

async fn api_submission_update(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(id): Path<String>,
    Json(body): Json<SubmissionUpdateBody>,
) -> Result<Response> {
    let admin = auth.admin;
    let Some(existing) = submissions::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "记录不存在"));
    };
    if existing.deleted_at.is_some() {
        return Ok(api_error(
            StatusCode::BAD_REQUEST,
            "该记录已在回收站中，请先恢复后再编辑",
        ));
    }
    if let Some(expected_version) = body.version {
        if expected_version != existing.version {
            return Ok(api_error(
                StatusCode::CONFLICT,
                "记录版本已更新，请刷新后重试",
            ));
        }
    }
    let Some(form) = forms::Entity::find_by_id(existing.form_id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "所属表单不存在"));
    };
    let settings = FormSettings::from_value(&form.settings);
    let status = body.status.unwrap_or_else(|| existing.status.clone());
    if !statuses::allowed(&settings, &status) {
        return Ok(api_error(StatusCode::BAD_REQUEST, "无效状态"));
    }
    let mut payload_value = existing.payload.clone();
    let mut admin_fields_updated = false;
    if let Some(changes) = body.payload {
        if !changes.is_empty() {
            let schema = match crate::services::schema::parse_schema(&form.schema) {
                Ok(schema) => schema,
                Err(e) => return Ok(api_error(StatusCode::BAD_REQUEST, e)),
            };
            let existing_map = existing.payload.as_object().cloned().unwrap_or_default();
            match crate::services::schema::validate_admin_only_updates(
                &schema,
                &existing_map,
                &changes,
            ) {
                Ok(clean) => {
                    payload_value = Value::Object(clean);
                    admin_fields_updated = true;
                }
                Err(e) => return Ok(api_error(StatusCode::BAD_REQUEST, e.message)),
            }
        }
    }
    let notes = body
        .notes
        .unwrap_or_else(|| existing.notes.clone().unwrap_or_default());
    if notes.chars().count() > MAX_NOTES_LEN {
        return Ok(api_error(
            StatusCode::BAD_REQUEST,
            "备注过长（最多 10000 字符）",
        ));
    }

    let old_status = existing.status.clone();
    let status_changed = old_status != status;
    let now = Utc::now();
    let next_version = existing.version + 1;
    let clean_notes = Some(notes).filter(|v| !v.trim().is_empty());
    let tx = ctx.db.begin().await?;
    let mut update = submissions::Entity::update_many()
        .col_expr(submissions::Column::Status, Expr::value(status.clone()))
        .col_expr(submissions::Column::Notes, Expr::value(clean_notes.clone()))
        .col_expr(
            submissions::Column::Payload,
            Expr::value(payload_value.clone()),
        )
        .col_expr(submissions::Column::Version, Expr::value(next_version))
        .col_expr(submissions::Column::UpdatedAt, Expr::value(now))
        .filter(submissions::Column::Id.eq(&id))
        .filter(submissions::Column::Version.eq(existing.version))
        .filter(submissions::Column::DeletedAt.is_null());
    if status_changed {
        update = update.col_expr(submissions::Column::StatusUpdatedAt, Expr::value(Some(now)));
    }
    let res = update.exec(&tx).await?;
    if res.rows_affected == 0 {
        return Ok(api_error(
            StatusCode::CONFLICT,
            "记录已被其他操作并发修改，请刷新后重试",
        ));
    }
    if status_changed {
        let delta = i64::from(status.as_str() == statuses::UNREAD)
            - i64::from(old_status.as_str() == statuses::UNREAD);
        form_counters::adjust_pending(&tx, &existing.form_id, delta).await;
        let mut after = existing.clone();
        after.status = status.clone();
        after.notes = clean_notes;
        after.payload = payload_value;
        after.version = next_version;
        after.updated_at = now;
        after.status_updated_at = Some(now);
        events::record_status_change(
            &tx,
            &form,
            &after,
            &old_status,
            &status,
            EventActor::admin(admin.id.clone()),
            body.reason.as_deref(),
            0,
        )
        .await
        .map_err(|e| Error::string(&e))?;
    }
    tx.commit().await?;
    cache::bump_form_results(&ctx, &existing.form_id).await;
    let Some(updated) = submissions::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "记录不存在"));
    };

    let audit_detail = if admin_fields_updated {
        format!("status: {old_status} -> {status}, admin_fields_updated=true")
    } else {
        format!("status: {old_status} -> {status}")
    };
    audit(
        &ctx,
        &admin.id,
        "update",
        "submission",
        Some(&id),
        Some(&audit_detail),
    )
    .await;

    Ok(api_ok(
        submission_detail_payload(&ctx, &updated, &form).await?,
    ))
}

async fn api_submission_archive(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(id): Path<String>,
) -> Result<Response> {
    let admin = auth.admin;
    let Some(existing) = submissions::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "记录不存在"));
    };
    if existing.deleted_at.is_some() {
        return Ok(api_error(StatusCode::BAD_REQUEST, "已删除的记录无法归档"));
    }
    let Some(form) = forms::Entity::find_by_id(existing.form_id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "所属表单不存在"));
    };
    let old_status = existing.status.clone();
    if old_status != statuses::ARCHIVED {
        let now = Utc::now();
        let next_ver = existing.version + 1;
        let tx = ctx.db.begin().await?;
        let res = submissions::Entity::update_many()
            .col_expr(
                submissions::Column::Status,
                Expr::value(statuses::ARCHIVED.to_string()),
            )
            .col_expr(submissions::Column::Version, Expr::value(next_ver))
            .col_expr(submissions::Column::StatusUpdatedAt, Expr::value(Some(now)))
            .col_expr(submissions::Column::UpdatedAt, Expr::value(now))
            .filter(submissions::Column::Id.eq(&id))
            .filter(submissions::Column::Version.eq(existing.version))
            .filter(submissions::Column::DeletedAt.is_null())
            .exec(&tx)
            .await?;
        if res.rows_affected == 0 {
            return Ok(api_error(
                StatusCode::CONFLICT,
                "记录已被并发修改，请刷新后重试",
            ));
        }
        let delta = -i64::from(old_status == statuses::UNREAD);
        form_counters::adjust_pending(&tx, &existing.form_id, delta).await;
        let mut after = existing.clone();
        after.status = statuses::ARCHIVED.to_string();
        after.version = next_ver;
        after.updated_at = now;
        after.status_updated_at = Some(now);
        events::record_status_change(
            &tx,
            &form,
            &after,
            &old_status,
            statuses::ARCHIVED,
            EventActor::admin(admin.id.clone()),
            None,
            0,
        )
        .await
        .map_err(|e| Error::string(&e))?;
        tx.commit().await?;
        cache::bump_form_results(&ctx, &existing.form_id).await;
        audit(
            &ctx,
            &admin.id,
            "archive",
            "submission",
            Some(&id),
            Some(&format!("status: {old_status} -> archived")),
        )
        .await;
    }
    let refreshed = submissions::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .unwrap_or(existing);
    Ok(api_ok(
        submission_detail_payload(&ctx, &refreshed, &form).await?,
    ))
}

/// Stage 1 deletion: soft-delete (marks `deleted_at`, hides immediately, emits
/// `submission.deleted`, keeps recovery window until purge).
async fn api_submission_delete(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(id): Path<String>,
) -> Result<Response> {
    let admin = auth.admin;
    let Some(existing) = submissions::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "记录不存在"));
    };
    let form_id = existing.form_id.clone();
    if existing.deleted_at.is_some() {
        return Ok(api_ok(
            json!({ "ok": true, "form_id": form_id, "soft_deleted": true }),
        ));
    }
    let form = forms::Entity::find_by_id(form_id.clone())
        .one(&ctx.db)
        .await?;
    let now = Utc::now();
    let next_ver = existing.version + 1;
    let tx = ctx.db.begin().await?;
    let res = submissions::Entity::update_many()
        .col_expr(submissions::Column::DeletedAt, Expr::value(Some(now)))
        .col_expr(submissions::Column::Version, Expr::value(next_ver))
        .col_expr(submissions::Column::UpdatedAt, Expr::value(now))
        .filter(submissions::Column::Id.eq(&id))
        .filter(submissions::Column::Version.eq(existing.version))
        .filter(submissions::Column::DeletedAt.is_null())
        .exec(&tx)
        .await?;
    if res.rows_affected == 0 {
        return Ok(api_error(
            StatusCode::CONFLICT,
            "记录已被并发修改，请刷新后重试",
        ));
    }
    form_counters::on_submission_deleted(&tx, &form_id, existing.status == statuses::UNREAD).await;
    if let Some(form_model) = form.as_ref() {
        let mut after = existing.clone();
        after.deleted_at = Some(now);
        after.version = next_ver;
        after.updated_at = now;
        events::record(
            &tx,
            events::RecordEvent {
                event_type: events::EVENT_SUBMISSION_DELETED,
                form: form_model,
                submission: &after,
                from_status: Some(&existing.status),
                to_status: None,
                actor: EventActor::admin(admin.id.clone()),
                reason: None,
                chain_depth: 0,
            },
        )
        .await
        .map_err(|e| Error::string(&e))?;
    }
    tx.commit().await?;
    cache::bump_form_results(&ctx, &form_id).await;
    audit(
        &ctx,
        &admin.id,
        "soft_delete",
        "submission",
        Some(&id),
        Some(&format!("form_id={form_id}")),
    )
    .await;
    Ok(api_ok(
        json!({ "ok": true, "form_id": form_id, "soft_deleted": true }),
    ))
}

async fn api_submission_restore(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(id): Path<String>,
) -> Result<Response> {
    let admin = auth.admin;
    let Some(existing) = submissions::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "记录不存在"));
    };
    let Some(form) = forms::Entity::find_by_id(existing.form_id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "所属表单不存在"));
    };
    if existing.deleted_at.is_some() {
        let now = Utc::now();
        let next_ver = existing.version + 1;
        let tx = ctx.db.begin().await?;
        let res = submissions::Entity::update_many()
            .col_expr(
                submissions::Column::DeletedAt,
                Expr::value(Option::<chrono::DateTime<Utc>>::None),
            )
            .col_expr(submissions::Column::Version, Expr::value(next_ver))
            .col_expr(submissions::Column::UpdatedAt, Expr::value(now))
            .filter(submissions::Column::Id.eq(&id))
            .filter(submissions::Column::Version.eq(existing.version))
            .filter(submissions::Column::DeletedAt.is_not_null())
            .exec(&tx)
            .await?;
        if res.rows_affected == 0 {
            return Ok(api_error(
                StatusCode::CONFLICT,
                "记录已被并发修改，请刷新后重试",
            ));
        }
        form_counters::on_submission_restored(
            &tx,
            &existing.form_id,
            existing.status == statuses::UNREAD,
        )
        .await;
        tx.commit().await?;
        cache::bump_form_results(&ctx, &existing.form_id).await;
        audit(&ctx, &admin.id, "restore", "submission", Some(&id), None).await;
    }
    let refreshed = submissions::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .unwrap_or(existing);
    Ok(api_ok(
        submission_detail_payload(&ctx, &refreshed, &form).await?,
    ))
}

/// Stage 2 deletion: permanent physical purge (requires `confirm=true`).
async fn api_submission_purge(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(id): Path<String>,
    Query(query): Query<ConfirmQuery>,
) -> Result<Response> {
    let admin = auth.admin;
    if query.confirm != Some(true) {
        return Ok(api_error(
            StatusCode::BAD_REQUEST,
            "彻底清理提交记录必须传入 confirm=true 进行二次确认",
        ));
    }
    let Some(existing) = submissions::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "记录不存在"));
    };
    let form_id = existing.form_id.clone();
    let was_live = existing.deleted_at.is_none();
    let tx = ctx.db.begin().await?;
    email_outbox::Entity::delete_many()
        .filter(email_outbox::Column::SubmissionId.eq(&id))
        .exec(&tx)
        .await?;
    webhook_deliveries::Entity::delete_many()
        .filter(webhook_deliveries::Column::SubmissionId.eq(&id))
        .exec(&tx)
        .await?;
    submission_events::Entity::delete_many()
        .filter(submission_events::Column::SubmissionId.eq(&id))
        .exec(&tx)
        .await?;
    let purged = submissions::Entity::delete_by_id(id.clone())
        .exec(&tx)
        .await?;
    if purged.rows_affected > 0 && was_live {
        form_counters::on_submission_deleted(&tx, &form_id, existing.status == statuses::UNREAD)
            .await;
    }
    tx.commit().await?;
    cache::bump_form_results(&ctx, &form_id).await;
    audit(
        &ctx,
        &admin.id,
        "purge",
        "submission",
        Some(&id),
        Some(&format!(
            "tombstone: form_id={form_id}, status={}",
            existing.status
        )),
    )
    .await;
    Ok(api_ok(
        json!({ "ok": true, "form_id": form_id, "purged": true }),
    ))
}

// ---------------------------------------------------------------------------
// Operations: Outbox, Audit
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct PageQuery {
    page: Option<u64>,
    cursor: Option<String>,
}

#[derive(FromQueryResult)]
struct AdminEmailRow {
    id: String,
    email: String,
}

async fn api_outbox_index(
    State(ctx): State<AppContext>,
    _auth: AdminReadAuth,
    Query(query): Query<PageQuery>,
) -> Result<Response> {
    let mut q = email_outbox::Entity::find();
    let cursor_raw = query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let cursor_mode = cursor_raw.is_some();
    if let Some(raw) = cursor_raw {
        let Some((created_at, id)) = cursor::decode(raw) else {
            return Ok(api_error(StatusCode::BAD_REQUEST, "分页游标无效"));
        };
        q = q.filter(
            Condition::any()
                .add(email_outbox::Column::CreatedAt.lt(created_at))
                .add(
                    Condition::all()
                        .add(email_outbox::Column::CreatedAt.eq(created_at))
                        .add(email_outbox::Column::Id.lt(id)),
                ),
        );
    }

    let (rows, pagination, next_cursor) = if cursor_mode {
        let mut rows = q
            .order_by_desc(email_outbox::Column::CreatedAt)
            .order_by_desc(email_outbox::Column::Id)
            .limit(PAGE_SIZE + 1)
            .all(&ctx.db)
            .await?;
        let has_more = rows.len() as u64 > PAGE_SIZE;
        if has_more {
            rows.truncate(PAGE_SIZE as usize);
        }
        let next = if has_more {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (rows, Value::Null, next)
    } else {
        let total_count = q.clone().count(&ctx.db).await?;
        let (page, total_pages, offset) = pagination_meta(total_count, query.page.unwrap_or(1));
        let rows = if total_count == 0 {
            Vec::new()
        } else {
            q.order_by_desc(email_outbox::Column::CreatedAt)
                .order_by_desc(email_outbox::Column::Id)
                .offset(offset)
                .limit(PAGE_SIZE)
                .all(&ctx.db)
                .await?
        };
        let next = if page < total_pages {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (rows, pagination_json(page, total_pages, total_count), next)
    };

    let display_rows: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let can_retry = !matches!(row.status.as_str(), "sent" | "sending");
            json!({
                "id": row.id,
                "submission_id": row.submission_id,
                "status": row.status,
                "attempts": row.attempts,
                "recipients": row.recipients,
                "last_error": row.last_error,
                "created_at": row.created_at,
                "can_retry": can_retry,
            })
        })
        .collect();

    Ok(api_ok(json!({
        "rows": display_rows,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": next_cursor.is_some(),
    })))
}

async fn api_outbox_retry(
    State(ctx): State<AppContext>,
    auth: AdminMutationAuth,
    Path(id): Path<String>,
) -> Result<Response> {
    let admin = auth.admin;
    match email::retry_outbox_row(&ctx.db, &id).await {
        Ok(true) => {
            audit(&ctx, &admin.id, "retry", "email_outbox", Some(&id), None).await;
            Ok(api_ok(json!({ "ok": true })))
        }
        Ok(false) => Ok(api_error(
            StatusCode::NOT_FOUND,
            "邮件记录不存在、已发送或正在发送中",
        )),
        Err(e) => {
            tracing::warn!(error = %e, outbox_id = %id, "failed to retry outbox row");
            Ok(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "重试失败，请稍后再试",
            ))
        }
    }
}

async fn api_audit_index(
    State(ctx): State<AppContext>,
    _auth: AdminReadAuth,
    Query(query): Query<PageQuery>,
) -> Result<Response> {
    let mut q = audit_logs::Entity::find();
    let cursor_raw = query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let cursor_mode = cursor_raw.is_some();
    if let Some(raw) = cursor_raw {
        let Some((created_at, id)) = cursor::decode(raw) else {
            return Ok(api_error(StatusCode::BAD_REQUEST, "分页游标无效"));
        };
        q = q.filter(
            Condition::any()
                .add(audit_logs::Column::CreatedAt.lt(created_at))
                .add(
                    Condition::all()
                        .add(audit_logs::Column::CreatedAt.eq(created_at))
                        .add(audit_logs::Column::Id.lt(id)),
                ),
        );
    }

    let (logs, pagination, next_cursor) = if cursor_mode {
        let mut logs = q
            .order_by_desc(audit_logs::Column::CreatedAt)
            .order_by_desc(audit_logs::Column::Id)
            .limit(PAGE_SIZE + 1)
            .all(&ctx.db)
            .await?;
        let has_more = logs.len() as u64 > PAGE_SIZE;
        if has_more {
            logs.truncate(PAGE_SIZE as usize);
        }
        let next = if has_more {
            logs.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (logs, Value::Null, next)
    } else {
        let total_count = q.clone().count(&ctx.db).await?;
        let (page, total_pages, offset) = pagination_meta(total_count, query.page.unwrap_or(1));
        let logs = if total_count == 0 {
            Vec::new()
        } else {
            q.order_by_desc(audit_logs::Column::CreatedAt)
                .order_by_desc(audit_logs::Column::Id)
                .offset(offset)
                .limit(PAGE_SIZE)
                .all(&ctx.db)
                .await?
        };
        let next = if page < total_pages {
            logs.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (logs, pagination_json(page, total_pages, total_count), next)
    };

    let page_admin_ids: Vec<String> = logs
        .iter()
        .map(|log| log.admin_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let admin_map: HashMap<String, String> = if page_admin_ids.is_empty() {
        HashMap::new()
    } else {
        admins::Entity::find()
            .select_only()
            .columns([admins::Column::Id, admins::Column::Email])
            .filter(admins::Column::Id.is_in(page_admin_ids))
            .into_model::<AdminEmailRow>()
            .all(&ctx.db)
            .await?
            .into_iter()
            .map(|a| (a.id, a.email))
            .collect()
    };

    let display_logs: Vec<Value> = logs
        .into_iter()
        .map(|log| {
            let admin_display = admin_map
                .get(&log.admin_id)
                .cloned()
                .unwrap_or_else(|| log.admin_id.clone());
            let target_url = match (log.target_type.as_str(), log.target_id.as_deref()) {
                ("form", Some(tid)) if !matches!(log.action.as_str(), "delete" | "purge") => {
                    Some(format!("/admin/forms/{tid}"))
                }
                ("form_group", Some(tid)) if !matches!(log.action.as_str(), "delete" | "purge") => {
                    Some(format!("/admin/form-groups/{tid}"))
                }
                ("submission", Some(tid)) if !matches!(log.action.as_str(), "delete" | "purge") => {
                    Some(format!("/admin/submissions/{tid}"))
                }
                _ => None,
            };
            json!({
                "id": log.id,
                "created_at": log.created_at,
                "action": log.action,
                "target_type": log.target_type,
                "target_id": log.target_id,
                "target_url": target_url,
                "admin_display": admin_display,
                "detail": log.detail,
            })
        })
        .collect();

    Ok(api_ok(json!({
        "logs": display_logs,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": next_cursor.is_some(),
    })))
}

#[cfg(test)]
mod tests {
    use super::{
        build_snippets, csv_escape_cell, inject_cap_nonce, next_uuid_prefix_upper,
        sanitize_static_rel_path, FieldDto,
    };
    use crate::services::settings::FormSettings;
    use serde_json::Value;

    fn field(name: &str, label: &str, kind: &str, options: Vec<String>) -> FieldDto {
        FieldDto {
            name: name.to_string(),
            label: label.to_string(),
            kind: kind.to_string(),
            required: false,
            max_length: 100,
            options,
            admin_only: false,
            public: false,
            derived: None,
            sanitize_profile: None,
        }
    }

    #[test]
    fn snippets_escape_admin_supplied_markup() {
        let fields = vec![
            field("q", "\"><img src=x onerror=alert(1)>", "text", vec![]),
            field(
                "choice",
                "Choice",
                "select",
                vec!["\"><script>alert(1)</script>".to_string()],
            ),
        ];
        let snippets = build_snippets(
            "https://forms.example.com",
            "demo",
            &fields,
            &FormSettings::default(),
        );
        let html = snippets.get("html").and_then(Value::as_str).unwrap();
        assert!(!html.contains("<img"), "snippet must escape labels: {html}");
        assert!(!html.contains("<script>"), "snippet must escape options");
        assert!(html.contains("&lt;img"));
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn csv_escape_neutralizes_formulas_and_quotes() {
        assert_eq!(csv_escape_cell("=CMD()"), "'=CMD()");
        assert_eq!(csv_escape_cell("+1+2"), "'+1+2");
        assert_eq!(csv_escape_cell("-1"), "'-1");
        assert_eq!(csv_escape_cell("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(csv_escape_cell("\n=1+1"), "\"'\n=1+1\"");
        assert_eq!(csv_escape_cell("\r\n+2"), "\"'\r\n+2\"");
        assert_eq!(
            csv_escape_cell("hello, \"world\""),
            "\"hello, \"\"world\"\"\""
        );
        assert_eq!(csv_escape_cell("plain text"), "plain text");
    }

    #[test]
    fn uuid_prefix_upper_bounds_match_lexicographically() {
        assert_eq!(
            next_uuid_prefix_upper("deadbeef").as_deref(),
            Some("deadbeeg")
        );
        assert_eq!(
            next_uuid_prefix_upper("12345678").as_deref(),
            Some("12345679")
        );
        assert_eq!(
            next_uuid_prefix_upper("12345679").as_deref(),
            Some("1234567a")
        );
        assert_eq!(
            next_uuid_prefix_upper("12345678-").as_deref(),
            Some("12345678g")
        );
        assert!(next_uuid_prefix_upper("").is_none());
    }

    #[test]
    fn cap_nonce_is_injected_before_head_close_and_marks_both_globals() {
        let html = b"<!doctype html><html><head><title>x</title></head><body></body></html>";
        let out = String::from_utf8(inject_cap_nonce(html, "abc123")).unwrap();
        assert!(out.contains(
            "<script nonce=\"abc123\">window.CAP_SCRIPT_NONCE=\"abc123\";window.CAP_CSS_NONCE=\"abc123\";</script></head>"
        ));
    }

    #[test]
    fn static_rel_path_blocks_traversal() {
        assert!(sanitize_static_rel_path("../secret").is_none());
        assert!(sanitize_static_rel_path("a/../../etc/passwd").is_none());
        assert!(sanitize_static_rel_path("foo\\bar.js").is_none());
        assert!(sanitize_static_rel_path("").is_none());
        assert_eq!(
            sanitize_static_rel_path("index-abc123.js")
                .unwrap()
                .to_str(),
            Some("index-abc123.js")
        );
    }
}
