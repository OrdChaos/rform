use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Duration as StdDuration;

use ::cookie::SameSite;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Form, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum_extra::extract::cookie::{Cookie, CookieJar};
use chrono::{Duration, Utc};
use loco_rs::controller::middleware::remote_ip::RemoteIP;
use loco_rs::environment::Environment;
use loco_rs::prelude::*;
use serde_json::{json, Map, Value};
use tera::{Context as TeraContext, Tera};
use time::Duration as CookieDuration;
use uuid::Uuid;

use crate::models::{admins, audit_logs, email_outbox, forms, hook_jobs, sessions, submissions};
use crate::services::auth::{
    constant_time_eq, hash_password_async, hash_token, random_hex, verify_password_timing_safe,
};
use crate::services::email;
use crate::services::hooks;
use crate::services::ratelimit;
use crate::services::schema::{default_schema_value, parse_schema, Field, FormSchema};
use crate::services::settings::{validate_redirect_url, FormSettings};

const SESSION_COOKIE: &str = "rform_session";
const SESSION_HOURS: i64 = 24;
const ADMIN_MAX_BODY: usize = 64 * 1024;
const PAGE_SIZE: u64 = 50;
const MAX_NOTES_LEN: usize = 10_000;
const MIN_PASSWORD_LEN: usize = 12;

fn tera() -> &'static Tera {
    static TERA: OnceLock<Tera> = OnceLock::new();
    TERA.get_or_init(|| {
        Tera::new("assets/views/**/*.html").expect("assets/views templates must be readable")
    })
}

fn render(template: &str, context: TeraContext) -> Result<Response> {
    let body = tera().render(template, &context).map_err(|e| {
        tracing::error!(template = template, error = %e, "template render failed");
        Error::InternalServerError
    })?;
    format::html(&body)
}

fn html_message(status: StatusCode, msg: &str) -> Response {
    let mut context = TeraContext::new();
    context.insert("title", "提示");
    context.insert("admin_email", "");
    context.insert("csrf", "");
    context.insert("nav", "");
    context.insert("flash", "");
    context.insert("status_code", &status.as_u16());
    context.insert("message", msg);
    let body = tera().render("error.html", &context).unwrap_or_else(|_| {
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>rform</title></head><body><h1>{}</h1></body></html>",
            tera_escape(msg)
        )
    });
    (status, Html(body)).into_response()
}

fn tera_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn flash_message(code: Option<&str>) -> &'static str {
    match code {
        Some("saved") => "保存成功。",
        Some("created") => "表单已创建。",
        Some("deleted") => "已删除。",
        Some("bulk_done") => "批量操作已执行。",
        Some("retried") => "已重新加入发送队列。",
        Some("password_updated") => "密码已更新，其他设备会话已吊销。",
        _ => "",
    }
}

fn status_label(status: &str) -> &'static str {
    match status {
        "new" => "未读",
        "read" => "已读",
        "handled" => "已处理",
        "archived" => "已归档",
        _ => "未知",
    }
}

fn hook_status_label(status: &str) -> &'static str {
    match status {
        "none" => "未配置",
        "pending" => "审核中",
        "approved" => "已通过",
        "rejected" => "已拒绝",
        "needs_review" => "待人工",
        "error" => "审核异常",
        "skipped" => "人工跳过",
        _ => "未知",
    }
}

fn outbox_status_label(status: &str) -> &'static str {
    match status {
        "pending" => "待发送",
        "sent" => "已发送",
        "failed" => "失败",
        _ => "未知",
    }
}

fn status_options() -> Value {
    json!([
        {"value": "new", "label": "未读"},
        {"value": "read", "label": "已读"},
        {"value": "handled", "label": "已处理"},
        {"value": "archived", "label": "已归档"},
    ])
}

fn base_context(
    admin: &admins::Model,
    session: &sessions::Model,
    title: &str,
    nav: &str,
    flash: Option<&str>,
) -> TeraContext {
    let mut context = TeraContext::new();
    context.insert("title", title);
    context.insert("admin_email", &admin.email);
    context.insert("csrf", &session.csrf);
    context.insert("nav", nav);
    context.insert("flash", flash_message(flash));
    context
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
        .path("/admin")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_cookie_secure(ctx))
        .max_age(max_age)
        .build()
}

fn clear_legacy_session_cookie(ctx: &AppContext) -> Cookie<'static> {
    // Before the upgrade the session cookie used Path=/. Setting a new
    // Path=/admin cookie does not remove that old cookie, and browsers would
    // send both. Clear the legacy root-scoped cookie on login/logout so the
    // old invalid session cannot shadow the new one.
    Cookie::build((SESSION_COOKIE, ""))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_cookie_secure(ctx))
        .max_age(CookieDuration::seconds(0))
        .build()
}

fn attach_legacy_cookie_clear(ctx: &AppContext, mut response: Response) -> Response {
    let clear = clear_legacy_session_cookie(ctx);
    if let Ok(value) = HeaderValue::from_str(&clear.to_string()) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

fn same_origin_ok(headers: &HeaderMap) -> bool {
    let fetch_site = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok());
    if let Some(site) = fetch_site {
        if !matches!(site, "same-origin" | "none") {
            return false;
        }
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        // Browsers may send `Origin: null` on same-origin form POSTs when
        // `Referrer-Policy: no-referrer` is active; only permit this when
        // Fetch Metadata explicitly confirms `same-origin`.
        if origin == "null" {
            return fetch_site == Some("same-origin");
        }
        let host_header = headers
            .get("x-forwarded-host")
            .filter(|_| crate::services::cap::env_bool("TRUST_PROXY", false))
            .or_else(|| headers.get(header::HOST))
            .and_then(|v| v.to_str().ok());
        if let Some(host) = host_header {
            let Ok(parsed) = url::Url::parse(origin) else {
                return false;
            };
            let origin_host = match parsed.port() {
                Some(port) => format!("{}:{port}", parsed.host_str().unwrap_or("")),
                None => parsed.host_str().unwrap_or("").to_string(),
            };
            if !origin_host.eq_ignore_ascii_case(host) {
                return false;
            }
        }
    }
    true
}

async fn current_admin(
    ctx: &AppContext,
    jar: &CookieJar,
) -> Option<(admins::Model, sessions::Model)> {
    let token = jar.get(SESSION_COOKIE)?.value().to_string();
    if token.is_empty() {
        return None;
    }
    let token_hash = hash_token(&token);
    let session = sessions::Entity::find()
        .filter(sessions::Column::TokenHash.eq(token_hash))
        .filter(sessions::Column::ExpiresAt.gt(Utc::now()))
        .one(&ctx.db)
        .await
        .ok()??;
    let admin = admins::Entity::find_by_id(session.admin_id.clone())
        .one(&ctx.db)
        .await
        .ok()??;
    Some((admin, session))
}

fn csrf_ok(session: &sessions::Model, token: Option<&str>) -> bool {
    token
        .map(|value| constant_time_eq(value, &session.csrf))
        .unwrap_or(false)
}

async fn audit(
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

#[derive(Debug, Clone, serde::Serialize)]
struct BuilderField {
    name: String,
    label: String,
    kind: String,
    required: bool,
    max_length: usize,
    options: String,
}

impl From<&Field> for BuilderField {
    fn from(field: &Field) -> Self {
        Self {
            name: field.name.clone(),
            label: field.label.clone(),
            kind: field.kind.clone(),
            required: field.required,
            max_length: field.max_length,
            options: field.options.join(", "),
        }
    }
}

fn fields_from_schema(value: &Value) -> Vec<BuilderField> {
    parse_schema(value)
        .map(|schema| schema.fields.iter().map(BuilderField::from).collect())
        .unwrap_or_else(|_| {
            FormSchema::default()
                .fields
                .iter()
                .map(BuilderField::from)
                .collect()
        })
}

fn extract_builder_fields(form: &HashMap<String, String>) -> Vec<BuilderField> {
    let count = form
        .get("field_count")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
        .min(100);
    let mut rows = Vec::new();
    for index in 0..count {
        let prefix = format!("field_{index}_");
        let name = form
            .get(&format!("{prefix}name"))
            .cloned()
            .unwrap_or_default();
        let label = form
            .get(&format!("{prefix}label"))
            .cloned()
            .unwrap_or_default();
        if name.trim().is_empty() && label.trim().is_empty() {
            continue;
        }
        let kind = form
            .get(&format!("{prefix}type"))
            .cloned()
            .unwrap_or_else(|| "text".to_string());
        let max_length = form
            .get(&format!("{prefix}max_length"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(2000)
            .clamp(1, 20_000);
        let options = form
            .get(&format!("{prefix}options"))
            .cloned()
            .unwrap_or_default();
        rows.push(BuilderField {
            name: name.trim().to_string(),
            label: label.trim().to_string(),
            kind,
            required: form.contains_key(&format!("{prefix}required")),
            max_length,
            options: options.trim().to_string(),
        });
    }
    rows
}

fn fields_from_form(
    form: &HashMap<String, String>,
    honeypot: &str,
) -> (Vec<BuilderField>, Result<(Value, FormSchema), String>) {
    let builder_fields = extract_builder_fields(form);
    if builder_fields.is_empty() {
        return (builder_fields, Err("至少添加一个字段".to_string()));
    }

    let mut fields = Vec::with_capacity(builder_fields.len());
    for row in &builder_fields {
        if row.name.len() > 64 {
            let msg = format!("字段名过长: {}", row.name);
            return (builder_fields, Err(msg));
        }
        if row.label.chars().count() > 200 {
            let msg = format!("字段标签过长: {}", row.name);
            return (builder_fields, Err(msg));
        }
        if !honeypot.is_empty() && row.name == honeypot {
            let msg = format!("字段名 {} 不能与 Honeypot 字段名相同", row.name);
            return (builder_fields, Err(msg));
        }
        let options: Vec<String> = row
            .options
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string)
            .collect();
        if options.len() > 50 || options.iter().any(|v| v.chars().count() > 100) {
            let msg = format!("字段 {} 的选项过多或过长", row.name);
            return (builder_fields, Err(msg));
        }
        fields.push(Field {
            name: row.name.clone(),
            label: row.label.clone(),
            kind: row.kind.clone(),
            required: row.required,
            max_length: row.max_length,
            options,
        });
    }

    let schema = FormSchema { fields };
    let value = match serde_json::to_value(&schema) {
        Ok(v) => v,
        Err(e) => return (builder_fields, Err(format!("schema 序列化失败: {e}"))),
    };
    match parse_schema(&value) {
        Ok(parsed) => {
            let normalized = parsed.fields.iter().map(BuilderField::from).collect();
            (normalized, Ok((value, parsed)))
        }
        Err(e) => (builder_fields, Err(e)),
    }
}

fn settings_from_form(form: &HashMap<String, String>) -> (FormSettings, String, Option<String>) {
    let challenge_provider = form
        .get("challenge_provider")
        .map(|v| v.trim().to_string())
        .unwrap_or_else(|| {
            if form.contains_key("cap_enabled") {
                "cap".to_string()
            } else {
                String::new()
            }
        });
    let mut settings = FormSettings {
        cap_enabled: challenge_provider == "cap",
        challenge_provider,
        notify_emails: form
            .get("notify_emails")
            .map(|v| v.trim().to_string())
            .unwrap_or_default(),
        honeypot: form
            .get("honeypot")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "_gotcha".to_string()),
        success_redirect_url: form
            .get("success_redirect_url")
            .map(|v| v.trim().to_string())
            .unwrap_or_default(),
        hooks: Vec::new(),
    };
    let raw = form
        .get("hooks_json")
        .map(|s| {
            if s.trim().is_empty() {
                "[]".to_string()
            } else {
                s.clone()
            }
        })
        .unwrap_or_else(|| "[]".to_string());
    let mut error = None;
    match serde_json::from_str::<Vec<crate::services::settings::HookSettings>>(&raw) {
        Ok(hooks) => settings.hooks = hooks,
        Err(e) => error = Some(format!("Hook JSON 无效: {e}")),
    }
    (settings, raw, error)
}

fn validate_hook_send_fields(
    hooks: &[crate::services::settings::HookSettings],
    schema: &FormSchema,
) -> Option<String> {
    let valid_names: HashSet<&str> = schema.fields.iter().map(|f| f.name.as_str()).collect();
    for hook in hooks {
        if !hook.enabled {
            continue;
        }
        if let Some(arr) = hook
            .config
            .as_object()
            .and_then(|c| c.get("send_fields"))
            .and_then(Value::as_array)
        {
            for item in arr {
                if let Some(name) = item.as_str() {
                    if !valid_names.contains(name) {
                        return Some(format!(
                            "Hook {} 的 send_fields 包含未定义字段: {name}",
                            hook.id
                        ));
                    }
                }
            }
        }
    }
    None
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
    if settings.notify_emails.chars().count() > 1000 {
        return Some("通知邮箱过长".to_string());
    }
    if !settings.notify_emails.is_empty() {
        if let Err(e) = email::validate_recipients(&settings.notify_emails) {
            return Some(e);
        }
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

    if let Err(e) = crate::services::settings::validate_hooks(&mut settings.hooks) {
        return Some(e);
    }
    None
}

fn build_snippets(
    app_url: &str,
    slug: &str,
    fields: &[BuilderField],
    settings: &FormSettings,
) -> (String, String, String) {
    let base = app_url.trim().trim_end_matches('/');
    let meta_url = format!("{base}/api/forms/{slug}");
    let submit_url = format!("{base}/api/forms/{slug}/submit");

    let mut html_lines = vec![format!("<form method=\"post\" action=\"{submit_url}\">")];
    for field in fields {
        let req = if field.required { " required" } else { "" };
        let label = if field.label.is_empty() {
            &field.name
        } else {
            &field.label
        };
        match field.kind.as_str() {
            "textarea" => {
                html_lines.push(format!(
                    "  <label>{label}<textarea name=\"{}\"{req}></textarea></label>",
                    field.name
                ));
            }
            "select" => {
                html_lines.push(format!(
                    "  <label>{label}<select name=\"{}\"{req}>",
                    field.name
                ));
                for opt in field
                    .options
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    html_lines.push(format!("    <option value=\"{opt}\">{opt}</option>"));
                }
                html_lines.push("  </select></label>".to_string());
            }
            "checkbox" => {
                html_lines.push(format!(
                    "  <label><input type=\"checkbox\" name=\"{}\" value=\"1\"{req}> {label}</label>",
                    field.name
                ));
            }
            kind => {
                html_lines.push(format!(
                    "  <label>{label}<input type=\"{kind}\" name=\"{}\"{req}></label>",
                    field.name
                ));
            }
        }
    }
    if !settings.honeypot.trim().is_empty() {
        html_lines.push(format!(
            "  <input type=\"text\" name=\"{}\" tabindex=\"-1\" autocomplete=\"off\" hidden>",
            settings.honeypot
        ));
    }
    html_lines.push("  <button type=\"submit\">提交</button>".to_string());
    html_lines.push("</form>".to_string());

    let mut sample = Map::new();
    for field in fields {
        let v = match field.kind.as_str() {
            "email" => Value::String("alice@example.com".to_string()),
            "url" => Value::String("https://example.com".to_string()),
            "checkbox" => Value::Bool(true),
            "select" => Value::String(
                field
                    .options
                    .split(',')
                    .map(str::trim)
                    .find(|v| !v.is_empty())
                    .unwrap_or("option1")
                    .to_string(),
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

    (submit_url, html_lines.join("\n"), snippet_fetch)
}

#[allow(clippy::too_many_arguments)]
fn form_context(
    base: TeraContext,
    is_new: bool,
    form_id: &str,
    name: &str,
    slug: &str,
    description: &str,
    fields: &[BuilderField],
    settings: &FormSettings,
    raw_hooks_json: Option<&str>,
    is_active: bool,
    error: &str,
    app_url: &str,
) -> TeraContext {
    let mut context = base;
    context.insert("is_new", &is_new);
    context.insert("form_id", form_id);
    context.insert("form_name", name);
    context.insert("slug", slug);
    context.insert("description", description);
    context.insert("fields", fields);
    context.insert("notify_emails", &settings.notify_emails);
    context.insert("honeypot", &settings.honeypot);
    context.insert("success_redirect_url", &settings.success_redirect_url);
    context.insert("cap_enabled", &settings.cap_enabled);
    context.insert("challenge_provider", &settings.challenge_provider_id());
    context.insert("cap_server_enabled", &crate::services::cap::enabled());
    context.insert(
        "hook_allowed_hosts",
        &crate::services::settings::configured_hook_allowed_hosts().join(", "),
    );
    let hooks_json = match raw_hooks_json {
        Some(raw) => raw.to_string(),
        None => serde_json::to_string_pretty(&settings.hooks).unwrap_or_else(|_| "[]".to_string()),
    };
    context.insert("hooks_json", &hooks_json);
    context.insert("is_active", &is_active);
    context.insert("error", error);
    if !is_new {
        let (submit_url, snippet_html, snippet_fetch) =
            build_snippets(app_url, slug, fields, settings);
        context.insert("submit_url", &submit_url);
        context.insert("snippet_html", &snippet_html);
        context.insert("snippet_fetch", &snippet_fetch);
    }
    context
}

fn friendly_db_save_error(err: &DbErr) -> &'static str {
    let text = err.to_string().to_ascii_lowercase();
    if text.contains("unique") || text.contains("duplicate") {
        "Slug 已存在，请更换其他 Slug"
    } else {
        "保存失败，请稍后重试"
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .get("/", root_home)
        .get("/admin", admin_home)
        .get("/admin/login", login_form)
        .post("/admin/login", login_submit)
        .post("/admin/logout", logout)
        .post("/admin/logout-all", logout_all)
        .get("/admin/account", account_show)
        .post("/admin/account/password", account_password_update)
        .get("/admin/audit", audit_index)
        .get("/admin/outbox", outbox_index)
        .post("/admin/outbox/{id}/retry", outbox_retry)
        .get("/admin/hooks", hooks_index)
        .post("/admin/hooks/{id}/retry", hook_job_retry)
        .get("/admin/submissions", submission_lookup)
        .get("/admin/forms", forms_index)
        .get("/admin/forms/new", form_new)
        .post("/admin/forms", form_create)
        .get("/admin/forms/{id}", form_show)
        .post("/admin/forms/{id}", form_update)
        .post("/admin/forms/{id}/delete", form_delete)
        .get("/admin/forms/{id}/submissions", submissions_index)
        .get("/admin/forms/{id}/submissions/export", submissions_export)
        .post("/admin/forms/{id}/submissions/bulk", submissions_bulk)
        .get("/admin/submissions/{id}", submission_show)
        .post("/admin/submissions/{id}", submission_update)
        .post("/admin/submissions/{id}/hook", submission_hook_action)
        .post("/admin/submissions/{id}/delete", submission_delete)
        .get("/static/admin.js", admin_js)
        .get("/static/admin.css", admin_css)
        .layer(DefaultBodyLimit::max(ADMIN_MAX_BODY))
}

async fn admin_js() -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        include_str!("../../assets/static/admin.js"),
    )
        .into_response()
}

async fn admin_css() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        include_str!("../../assets/static/admin.css"),
    )
        .into_response()
}

async fn root_home() -> Result<Response> {
    format::redirect("/admin")
}

async fn admin_home(State(ctx): State<AppContext>, jar: CookieJar) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_some() {
        format::redirect("/admin/forms")
    } else {
        format::redirect("/admin/login")
    }
}

async fn login_form(State(ctx): State<AppContext>, jar: CookieJar) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_some() {
        return format::redirect("/admin/forms");
    }
    let response = render_login_page("", "")?;
    Ok(attach_legacy_cookie_clear(&ctx, response))
}

fn render_login_page(email: &str, message: &str) -> Result<Response> {
    let mut context = TeraContext::new();
    context.insert("title", "管理员登录");
    context.insert("admin_email", "");
    context.insert("csrf", "");
    context.insert("nav", "");
    context.insert("flash", "");
    context.insert("email", email);
    context.insert("error", message);
    render("login.html", context)
}

async fn login_submit(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    remote: RemoteIP,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    if !same_origin_ok(&headers) {
        return Ok(html_message(StatusCode::FORBIDDEN, "跨站请求被拒绝"));
    }

    let ip = ratelimit::client_ip(&headers, remote);
    if !ratelimit::allow(&format!("login:ip:{ip}"), 5, StdDuration::from_secs(60)) {
        return Ok(html_message(
            StatusCode::TOO_MANY_REQUESTS,
            "登录尝试过于频繁，请稍后再试",
        ));
    }

    let email = form
        .get("email")
        .map(String::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let password = form.get("password").map(String::as_str).unwrap_or("");
    if email.is_empty() || email.len() > 320 || password.len() > 256 {
        return render_login_page(&email, "邮箱或密码错误");
    }

    if !ratelimit::allow(
        &format!("login:acct:{email}"),
        10,
        StdDuration::from_secs(900),
    ) {
        return Ok(html_message(
            StatusCode::TOO_MANY_REQUESTS,
            "该账号登录尝试过多，请稍后再试",
        ));
    }

    let admin = admins::Entity::find()
        .filter(admins::Column::Email.eq(&email))
        .one(&ctx.db)
        .await?;

    let hash_opt = admin.as_ref().map(|a| a.password_hash.clone());
    let verified = verify_password_timing_safe(password.to_string(), hash_opt).await;

    let Some(admin) = admin.filter(|_| verified) else {
        audit(
            &ctx,
            "anonymous",
            "login_failed",
            "admin",
            None,
            Some(&format!("email={email}, ip={ip}")),
        )
        .await;
        return render_login_page(&email, "邮箱或密码错误");
    };

    let _ = sessions::Entity::delete_many()
        .filter(sessions::Column::ExpiresAt.lt(Utc::now()))
        .exec(&ctx.db)
        .await;
    let token = random_hex(32);
    let session = sessions::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        admin_id: Set(admin.id.clone()),
        token_hash: Set(hash_token(&token)),
        csrf: Set(random_hex(32)),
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

    let cookie = build_session_cookie(&ctx, token, CookieDuration::hours(SESSION_HOURS));
    let response = (jar.add(cookie), Redirect::to("/admin/forms")).into_response();
    Ok(attach_legacy_cookie_clear(&ctx, response))
}

async fn logout(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    sessions::Entity::delete_by_id(session.id)
        .exec(&ctx.db)
        .await?;
    audit(&ctx, &admin.id, "logout", "admin", Some(&admin.id), None).await;
    let cookie = build_session_cookie(&ctx, String::new(), CookieDuration::seconds(0));
    let response = (jar.add(cookie), Redirect::to("/admin/login")).into_response();
    Ok(attach_legacy_cookie_clear(&ctx, response))
}

async fn logout_all(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    sessions::Entity::delete_many()
        .filter(sessions::Column::AdminId.eq(&admin.id))
        .exec(&ctx.db)
        .await?;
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
    let response = (jar.add(cookie), Redirect::to("/admin/login")).into_response();
    Ok(attach_legacy_cookie_clear(&ctx, response))
}

#[derive(serde::Deserialize, Default)]
struct FlashQuery {
    flash: Option<String>,
}

async fn account_show(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<FlashQuery>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let active_sessions = sessions::Entity::find()
        .filter(sessions::Column::AdminId.eq(&admin.id))
        .filter(sessions::Column::ExpiresAt.gt(Utc::now()))
        .count(&ctx.db)
        .await?;
    let mut context = base_context(
        &admin,
        &session,
        "账号与安全",
        "account",
        query.flash.as_deref(),
    );
    context.insert("active_sessions", &active_sessions);
    context.insert("error", "");
    render("account.html", context)
}

async fn account_password_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    let current_password = form
        .get("current_password")
        .map(String::as_str)
        .unwrap_or("");
    let new_password = form.get("new_password").map(String::as_str).unwrap_or("");
    let confirm_password = form
        .get("confirm_password")
        .map(String::as_str)
        .unwrap_or("");

    let render_err = |msg: &str, active_sessions: u64| -> Result<Response> {
        let mut context = base_context(&admin, &session, "账号与安全", "account", None);
        context.insert("active_sessions", &active_sessions);
        context.insert("error", msg);
        render("account.html", context)
    };

    let active_sessions = sessions::Entity::find()
        .filter(sessions::Column::AdminId.eq(&admin.id))
        .filter(sessions::Column::ExpiresAt.gt(Utc::now()))
        .count(&ctx.db)
        .await?;

    if new_password.len() < MIN_PASSWORD_LEN || new_password.len() > 256 {
        return render_err("新密码长度必须在 12 到 256 字符之间", active_sessions);
    }
    if new_password != confirm_password {
        return render_err("两次输入的新密码不一致", active_sessions);
    }
    let current_ok = verify_password_timing_safe(
        current_password.to_string(),
        Some(admin.password_hash.clone()),
    )
    .await;
    if !current_ok {
        return render_err("当前密码不正确", active_sessions);
    }

    let new_hash = hash_password_async(new_password.to_string())
        .await
        .map_err(|_| Error::InternalServerError)?;
    let mut active: admins::ActiveModel = admin.clone().into();
    active.password_hash = Set(new_hash);
    active.update(&ctx.db).await?;

    // Revoke all other sessions for this admin.
    sessions::Entity::delete_many()
        .filter(sessions::Column::AdminId.eq(&admin.id))
        .filter(sessions::Column::Id.ne(&session.id))
        .exec(&ctx.db)
        .await?;
    audit(
        &ctx,
        &admin.id,
        "change_password",
        "admin",
        Some(&admin.id),
        None,
    )
    .await;
    format::redirect("/admin/account?flash=password_updated")
}

#[derive(serde::Deserialize, Default)]
struct PageQuery {
    page: Option<u64>,
    flash: Option<String>,
}

fn pagination_meta(total_count: u64, page: u64) -> (u64, u64, u64, bool, bool) {
    let total_pages = total_count.div_ceil(PAGE_SIZE).max(1);
    let page = page.clamp(1, total_pages);
    let offset = (page - 1) * PAGE_SIZE;
    (page, total_pages, offset, page > 1, page < total_pages)
}

async fn outbox_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<PageQuery>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let total_count = email_outbox::Entity::find().count(&ctx.db).await?;
    let (page, total_pages, offset, has_prev, has_next) =
        pagination_meta(total_count, query.page.unwrap_or(1));

    let rows = email_outbox::Entity::find()
        .order_by_desc(email_outbox::Column::CreatedAt)
        .offset(offset)
        .limit(PAGE_SIZE)
        .all(&ctx.db)
        .await?;

    let display_rows: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let short: String = row.submission_id.chars().take(8).collect();
            json!({
                "id": row.id,
                "submission_id": row.submission_id,
                "submission_short": short,
                "status": row.status,
                "status_label": outbox_status_label(&row.status),
                "attempts": row.attempts,
                "recipients": row.recipients,
                "last_error": row.last_error,
                "created_at": row.created_at,
                "can_retry": row.status != "sent",
            })
        })
        .collect();

    let mut context = base_context(
        &admin,
        &session,
        "邮件队列",
        "outbox",
        query.flash.as_deref(),
    );
    context.insert("rows", &display_rows);
    context.insert("page", &page);
    context.insert("total_pages", &total_pages);
    context.insert("total_count", &total_count);
    context.insert("has_prev", &has_prev);
    context.insert("has_next", &has_next);
    context.insert("prev_page", &page.saturating_sub(1));
    context.insert("next_page", &(page + 1));
    render("outbox.html", context)
}

async fn outbox_retry(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    match email::retry_outbox_row(&ctx.db, &id).await {
        Ok(true) => {
            audit(&ctx, &admin.id, "retry", "email_outbox", Some(&id), None).await;
            format::redirect("/admin/outbox?flash=retried")
        }
        Ok(false) => Ok(html_message(
            StatusCode::NOT_FOUND,
            "邮件记录不存在或已发送",
        )),
        Err(e) => {
            tracing::warn!(error = %e, outbox_id = %id, "failed to retry outbox row");
            Ok(html_message(
                StatusCode::INTERNAL_SERVER_ERROR,
                "重试失败，请稍后再试",
            ))
        }
    }
}

#[derive(serde::Deserialize, Default)]
struct HooksPageQuery {
    status: Option<String>,
    page: Option<u64>,
    flash: Option<String>,
}

fn hook_status_options() -> Value {
    json!([
        {"value": "needs_review", "label": "待人工"},
        {"value": "error", "label": "审核异常"},
        {"value": "pending", "label": "审核中"},
        {"value": "approved", "label": "已通过"},
        {"value": "rejected", "label": "已拒绝"},
        {"value": "skipped", "label": "人工跳过"},
    ])
}

async fn hooks_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<HooksPageQuery>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let status_filter = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| {
            [
                "pending",
                "approved",
                "rejected",
                "needs_review",
                "error",
                "skipped",
            ]
            .contains(s)
        })
        .unwrap_or("")
        .to_string();

    let mut q = hook_jobs::Entity::find();
    if !status_filter.is_empty() {
        q = q.filter(hook_jobs::Column::Status.eq(&status_filter));
    }
    let total_count = q.clone().count(&ctx.db).await?;
    let (page, total_pages, offset, has_prev, has_next) =
        pagination_meta(total_count, query.page.unwrap_or(1));

    let rows = q
        .order_by_desc(hook_jobs::Column::UpdatedAt)
        .offset(offset)
        .limit(PAGE_SIZE)
        .all(&ctx.db)
        .await?;

    let form_map: HashMap<String, (String, String)> = forms::Entity::find()
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|f| (f.id, (f.name, f.slug)))
        .collect();

    let display_rows: Vec<Value> = rows
        .into_iter()
        .map(|job| {
            let short: String = job.submission_id.chars().take(8).collect();
            let (form_name, form_slug) = form_map
                .get(&job.form_id)
                .cloned()
                .unwrap_or_else(|| ("(已删除)".to_string(), String::new()));
            let result = job.result.clone().unwrap_or(Value::Null);
            let reason = result.get("reason").and_then(Value::as_str).unwrap_or("");
            json!({
                "id": job.id,
                "form_id": job.form_id,
                "form_name": form_name,
                "form_slug": form_slug,
                "submission_id": job.submission_id,
                "submission_short": short,
                "hook_id": job.hook_id,
                "hook_type": job.hook_type,
                "status": job.status,
                "status_label": hook_status_label(&job.status),
                "attempts": job.attempts,
                "last_error": job.last_error,
                "reason": reason,
                "next_attempt_at": job.next_attempt_at,
                "updated_at": job.updated_at,
                "can_retry": job.status != "approved",
            })
        })
        .collect();

    let mut context = base_context(
        &admin,
        &session,
        "Hook 任务",
        "hooks",
        query.flash.as_deref(),
    );
    context.insert("rows", &display_rows);
    context.insert("status_filter", &status_filter);
    context.insert("hook_statuses", &hook_status_options());
    context.insert("page", &page);
    context.insert("total_pages", &total_pages);
    context.insert("total_count", &total_count);
    context.insert("has_prev", &has_prev);
    context.insert("has_next", &has_next);
    context.insert("prev_page", &page.saturating_sub(1));
    context.insert("next_page", &(page + 1));
    render("hooks.html", context)
}

async fn hook_job_retry(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    match hooks::retry_single_job(&ctx.db, &id).await {
        Ok(true) => {
            audit(&ctx, &admin.id, "retry", "hook_job", Some(&id), None).await;
            format::redirect("/admin/hooks?flash=retried")
        }
        Ok(false) => Ok(html_message(StatusCode::NOT_FOUND, "Hook 任务不存在")),
        Err(e) => {
            tracing::warn!(error = %e, job_id = %id, "failed to retry hook job");
            Ok(html_message(
                StatusCode::INTERNAL_SERVER_ERROR,
                "重试失败，请稍后再试",
            ))
        }
    }
}

async fn audit_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<PageQuery>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let total_count = audit_logs::Entity::find().count(&ctx.db).await?;
    let (page, total_pages, offset, has_prev, has_next) =
        pagination_meta(total_count, query.page.unwrap_or(1));

    let logs = audit_logs::Entity::find()
        .order_by_desc(audit_logs::Column::CreatedAt)
        .offset(offset)
        .limit(PAGE_SIZE)
        .all(&ctx.db)
        .await?;

    let admin_map: HashMap<String, String> = admins::Entity::find()
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|a| (a.id, a.email))
        .collect();

    let display_logs: Vec<Value> = logs
        .into_iter()
        .map(|log| {
            let admin_display = admin_map
                .get(&log.admin_id)
                .cloned()
                .unwrap_or_else(|| log.admin_id.clone());
            let target_url = match (log.target_type.as_str(), log.target_id.as_deref()) {
                ("form", Some(tid)) if log.action != "delete" => {
                    Some(format!("/admin/forms/{tid}"))
                }
                ("submission", Some(tid)) if log.action != "delete" => {
                    Some(format!("/admin/submissions/{tid}"))
                }
                _ => None,
            };
            json!({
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

    let mut context = base_context(&admin, &session, "审计日志", "audit", None);
    context.insert("logs", &display_logs);
    context.insert("page", &page);
    context.insert("total_pages", &total_pages);
    context.insert("total_count", &total_count);
    context.insert("has_prev", &has_prev);
    context.insert("has_next", &has_next);
    context.insert("prev_page", &page.saturating_sub(1));
    context.insert("next_page", &(page + 1));
    render("audit.html", context)
}

async fn forms_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<FlashQuery>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let form_list = forms::Entity::find()
        .order_by_desc(forms::Column::CreatedAt)
        .all(&ctx.db)
        .await?;

    let mut display_forms = Vec::with_capacity(form_list.len());
    for form in form_list {
        let total_count = submissions::Entity::find()
            .filter(submissions::Column::FormId.eq(&form.id))
            .count(&ctx.db)
            .await?;
        let unread_count = submissions::Entity::find()
            .filter(submissions::Column::FormId.eq(&form.id))
            .filter(submissions::Column::Status.eq("new"))
            .filter(submissions::Column::HookStatus.ne("rejected"))
            .count(&ctx.db)
            .await?;
        let review_count = submissions::Entity::find()
            .filter(submissions::Column::FormId.eq(&form.id))
            .filter(submissions::Column::HookStatus.is_in(["needs_review", "error"]))
            .count(&ctx.db)
            .await?;
        display_forms.push(json!({
            "id": form.id,
            "name": form.name,
            "slug": form.slug,
            "description": form.description,
            "is_active": form.is_active,
            "created_at": form.created_at,
            "total_count": total_count,
            "unread_count": unread_count,
            "review_count": review_count,
        }));
    }

    let mut context = base_context(&admin, &session, "表单", "forms", query.flash.as_deref());
    context.insert("forms", &display_forms);
    render("forms.html", context)
}

async fn form_new(State(ctx): State<AppContext>, jar: CookieJar) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let app_url = std::env::var("APP_URL").unwrap_or_else(|_| ctx.config.server.host.clone());
    let context = form_context(
        base_context(&admin, &session, "新建表单", "forms", None),
        true,
        "",
        "",
        "",
        "",
        &fields_from_schema(&default_schema_value()),
        &FormSettings::default(),
        None,
        true,
        "",
        &app_url,
    );
    render("form_form.html", context)
}

async fn form_create(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }

    let name = form.get("name").cloned().unwrap_or_default();
    let slug = form.get("slug").cloned().unwrap_or_default();
    let description = form.get("description").cloned().unwrap_or_default();
    let (mut settings, raw_hooks_json, hooks_error) = settings_from_form(&form);
    let is_active = form.contains_key("is_active");
    let app_url = std::env::var("APP_URL").unwrap_or_else(|_| ctx.config.server.host.clone());

    let mut error = hooks_error.unwrap_or_default();
    if error.is_empty() {
        error = validate_form_inputs(&name, &slug, &description, &mut settings).unwrap_or_default();
    }
    let (submitted_fields, parsed) = fields_from_form(&form, &settings.honeypot);
    let (schema_value, fields_for_render) = match parsed {
        Ok((value, schema)) => {
            if error.is_empty() {
                if let Some(sf_err) = validate_hook_send_fields(&settings.hooks, &schema) {
                    error = sf_err;
                }
            }
            (value, submitted_fields)
        }
        Err(e) => {
            if error.is_empty() {
                error = e;
            }
            let fallback = if submitted_fields.is_empty() {
                fields_from_schema(&default_schema_value())
            } else {
                submitted_fields
            };
            (default_schema_value(), fallback)
        }
    };

    if !error.is_empty() {
        let context = form_context(
            base_context(&admin, &session, "新建表单", "forms", None),
            true,
            "",
            &name,
            &slug,
            &description,
            &fields_for_render,
            &settings,
            Some(&raw_hooks_json),
            is_active,
            &error,
            &app_url,
        );
        return render("form_form.html", context);
    }

    let now = Utc::now();
    let form_id = Uuid::new_v4().to_string();
    let model = forms::ActiveModel {
        id: Set(form_id.clone()),
        slug: Set(slug.trim().to_string()),
        name: Set(name.trim().to_string()),
        description: Set(Some(description.clone()).filter(|v| !v.trim().is_empty())),
        schema: Set(schema_value),
        settings: Set(settings.to_value()),
        is_active: Set(is_active),
        created_by: Set(admin.id.clone()),
        created_at: Set(now),
        updated_at: Set(now),
    };
    if let Err(e) = forms::Entity::insert(model).exec(&ctx.db).await {
        tracing::warn!(error = %e, "form insert failed");
        let context = form_context(
            base_context(&admin, &session, "新建表单", "forms", None),
            true,
            "",
            &name,
            &slug,
            &description,
            &fields_for_render,
            &settings,
            Some(&raw_hooks_json),
            is_active,
            friendly_db_save_error(&e),
            &app_url,
        );
        return render("form_form.html", context);
    }
    audit(
        &ctx,
        &admin.id,
        "create",
        "form",
        Some(&form_id),
        Some(&format!("slug={}, is_active={is_active}", slug.trim())),
    )
    .await;
    format::redirect("/admin/forms?flash=created")
}

async fn form_show(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
    Query(query): Query<FlashQuery>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let Some(form) = forms::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(html_message(StatusCode::NOT_FOUND, "表单不存在"));
    };
    let fields = fields_from_schema(&form.schema);
    let settings = FormSettings::from_value(&form.settings);
    let app_url = std::env::var("APP_URL").unwrap_or_else(|_| ctx.config.server.host.clone());
    let context = form_context(
        base_context(
            &admin,
            &session,
            "编辑表单",
            "forms",
            query.flash.as_deref(),
        ),
        false,
        &form.id,
        &form.name,
        &form.slug,
        form.description.as_deref().unwrap_or(""),
        &fields,
        &settings,
        None,
        form.is_active,
        "",
        &app_url,
    );
    render("form_form.html", context)
}

async fn form_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    let Some(existing) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(html_message(StatusCode::NOT_FOUND, "表单不存在"));
    };

    let name = form.get("name").cloned().unwrap_or_default();
    let slug = form.get("slug").cloned().unwrap_or_default();
    let description = form.get("description").cloned().unwrap_or_default();
    let (mut settings, raw_hooks_json, hooks_error) = settings_from_form(&form);
    let is_active = form.contains_key("is_active");
    let app_url = std::env::var("APP_URL").unwrap_or_else(|_| ctx.config.server.host.clone());

    let mut error = hooks_error.unwrap_or_default();
    if error.is_empty() {
        error = validate_form_inputs(&name, &slug, &description, &mut settings).unwrap_or_default();
    }
    let (submitted_fields, parsed) = fields_from_form(&form, &settings.honeypot);
    let (schema_value, fields_for_render) = match parsed {
        Ok((value, schema)) => {
            if error.is_empty() {
                if let Some(sf_err) = validate_hook_send_fields(&settings.hooks, &schema) {
                    error = sf_err;
                }
            }
            (value, submitted_fields)
        }
        Err(e) => {
            if error.is_empty() {
                error = e;
            }
            let fallback = if submitted_fields.is_empty() {
                fields_from_schema(&existing.schema)
            } else {
                submitted_fields
            };
            (existing.schema.clone(), fallback)
        }
    };

    if !error.is_empty() {
        let context = form_context(
            base_context(&admin, &session, "编辑表单", "forms", None),
            false,
            &id,
            &name,
            &slug,
            &description,
            &fields_for_render,
            &settings,
            Some(&raw_hooks_json),
            is_active,
            &error,
            &app_url,
        );
        return render("form_form.html", context);
    }

    let old_slug = existing.slug.clone();
    let mut active: forms::ActiveModel = existing.into();
    active.name = Set(name.trim().to_string());
    active.slug = Set(slug.trim().to_string());
    active.description = Set(Some(description.clone()).filter(|v| !v.trim().is_empty()));
    active.schema = Set(schema_value);
    active.settings = Set(settings.to_value());
    active.is_active = Set(is_active);
    active.updated_at = Set(Utc::now());
    if let Err(e) = active.update(&ctx.db).await {
        tracing::warn!(error = %e, form_id = %id, "form update failed");
        let context = form_context(
            base_context(&admin, &session, "编辑表单", "forms", None),
            false,
            &id,
            &name,
            &slug,
            &description,
            &fields_for_render,
            &settings,
            Some(&raw_hooks_json),
            is_active,
            friendly_db_save_error(&e),
            &app_url,
        );
        return render("form_form.html", context);
    }
    let detail = if old_slug != slug.trim() {
        format!("slug: {old_slug} -> {}, is_active={is_active}", slug.trim())
    } else {
        format!("slug={}, is_active={is_active}", slug.trim())
    };
    audit(&ctx, &admin.id, "update", "form", Some(&id), Some(&detail)).await;
    format::redirect(&format!("/admin/forms/{id}?flash=saved"))
}

async fn form_delete(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    let Some(existing) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(html_message(StatusCode::NOT_FOUND, "表单不存在"));
    };

    email_outbox::Entity::delete_many()
        .filter(email_outbox::Column::FormId.eq(&id))
        .exec(&ctx.db)
        .await?;
    hook_jobs::Entity::delete_many()
        .filter(hook_jobs::Column::FormId.eq(&id))
        .exec(&ctx.db)
        .await?;
    submissions::Entity::delete_many()
        .filter(submissions::Column::FormId.eq(&id))
        .exec(&ctx.db)
        .await?;
    forms::Entity::delete_by_id(id.clone())
        .exec(&ctx.db)
        .await?;

    audit(
        &ctx,
        &admin.id,
        "delete",
        "form",
        Some(&id),
        Some(&format!("slug={}", existing.slug)),
    )
    .await;
    format::redirect("/admin/forms?flash=deleted")
}

#[derive(serde::Deserialize, Default)]
struct SubmissionsQuery {
    status: Option<String>,
    hook_status: Option<String>,
    q: Option<String>,
    page: Option<u64>,
    flash: Option<String>,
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

fn submission_matches_query(item: &submissions::Model, needle: &str) -> bool {
    if item.id.to_ascii_lowercase().contains(needle) {
        return true;
    }
    if let Some(ip) = &item.ip {
        if ip.to_ascii_lowercase().contains(needle) {
            return true;
        }
    }
    if let Some(notes) = &item.notes {
        if notes.to_ascii_lowercase().contains(needle) {
            return true;
        }
    }
    item.payload
        .to_string()
        .to_ascii_lowercase()
        .contains(needle)
}

async fn submissions_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
    Query(query): Query<SubmissionsQuery>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let Some(form) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(html_message(StatusCode::NOT_FOUND, "表单不存在"));
    };

    let status_filter = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| ["new", "read", "handled", "archived"].contains(s))
        .unwrap_or("")
        .to_string();
    let hook_status_filter = query
        .hook_status
        .as_deref()
        .map(str::trim)
        .filter(|s| {
            [
                "none",
                "pending",
                "approved",
                "rejected",
                "needs_review",
                "error",
            ]
            .contains(s)
        })
        .unwrap_or("")
        .to_string();
    let search_query = query.q.unwrap_or_default().trim().to_string();

    let mut base_query =
        submissions::Entity::find().filter(submissions::Column::FormId.eq(id.clone()));
    if !status_filter.is_empty() {
        base_query = base_query.filter(submissions::Column::Status.eq(&status_filter));
    }
    if !hook_status_filter.is_empty() {
        base_query = base_query.filter(submissions::Column::HookStatus.eq(&hook_status_filter));
    }

    let (page, total_pages, total_count, has_prev, has_next, rows) = if search_query.is_empty() {
        let total_count = base_query.clone().count(&ctx.db).await?;
        let (page, total_pages, offset, has_prev, has_next) =
            pagination_meta(total_count, query.page.unwrap_or(1));
        let rows = base_query
            .order_by_desc(submissions::Column::CreatedAt)
            .offset(offset)
            .limit(PAGE_SIZE)
            .all(&ctx.db)
            .await?;
        (page, total_pages, total_count, has_prev, has_next, rows)
    } else {
        let needle = search_query.to_ascii_lowercase();
        let candidates = base_query
            .order_by_desc(submissions::Column::CreatedAt)
            .limit(2000)
            .all(&ctx.db)
            .await?;
        let matched: Vec<submissions::Model> = candidates
            .into_iter()
            .filter(|item| submission_matches_query(item, &needle))
            .collect();
        let total_count = matched.len() as u64;
        let (page, total_pages, offset, has_prev, has_next) =
            pagination_meta(total_count, query.page.unwrap_or(1));
        let rows = matched
            .into_iter()
            .skip(offset as usize)
            .take(PAGE_SIZE as usize)
            .collect();
        (page, total_pages, total_count, has_prev, has_next, rows)
    };

    let parsed_schema = parse_schema(&form.schema).ok();
    let display_rows: Vec<Value> = rows
        .into_iter()
        .map(|item| {
            let summary = summarize_payload(parsed_schema.as_ref(), &item.payload);
            json!({
                "id": item.id,
                "status": item.status,
                "status_label": status_label(&item.status),
                "hook_status": item.hook_status,
                "hook_status_label": hook_status_label(&item.hook_status),
                "ip": item.ip,
                "created_at": item.created_at,
                "summary": summary,
            })
        })
        .collect();

    let mut context = base_context(
        &admin,
        &session,
        "提交记录",
        "forms",
        query.flash.as_deref(),
    );
    context.insert("form", &form);
    context.insert("submissions", &display_rows);
    context.insert("statuses", &status_options());
    context.insert("hook_statuses", &hook_status_options());
    context.insert("status_filter", &status_filter);
    context.insert("hook_status_filter", &hook_status_filter);
    context.insert("search_query", &search_query);
    context.insert("page", &page);
    context.insert("total_pages", &total_pages);
    context.insert("total_count", &total_count);
    context.insert("has_prev", &has_prev);
    context.insert("has_next", &has_next);
    context.insert("prev_page", &page.saturating_sub(1));
    context.insert("next_page", &(page + 1));
    render("submissions.html", context)
}

#[derive(serde::Deserialize, Default)]
struct ExportQuery {
    format: Option<String>,
    status: Option<String>,
    hook_status: Option<String>,
}

/// Neutralizes CSV formula injection (`=`, `+`, `-`, `@`, tab, CR) and quotes cell per RFC 4180.
fn csv_escape_cell(raw: &str) -> String {
    let trimmed_start = raw.trim_start_matches([' ', '\t']);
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

async fn submissions_export(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
    Query(query): Query<ExportQuery>,
) -> Result<Response> {
    let Some((admin, _session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let Some(form) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(html_message(StatusCode::NOT_FOUND, "表单不存在"));
    };

    let status_filter = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| ["new", "read", "handled", "archived"].contains(s));
    let hook_status_filter = query.hook_status.as_deref().map(str::trim).filter(|s| {
        [
            "none",
            "pending",
            "approved",
            "rejected",
            "needs_review",
            "error",
        ]
        .contains(s)
    });
    let mut q = submissions::Entity::find().filter(submissions::Column::FormId.eq(&id));
    if let Some(st) = status_filter {
        q = q.filter(submissions::Column::Status.eq(st));
    }
    if let Some(hs) = hook_status_filter {
        q = q.filter(submissions::Column::HookStatus.eq(hs));
    }
    let rows = q
        .order_by_desc(submissions::Column::CreatedAt)
        .limit(5000)
        .all(&ctx.db)
        .await?;

    let fmt = query.format.as_deref().unwrap_or("csv");
    audit(
        &ctx,
        &admin.id,
        "export",
        "form",
        Some(&id),
        Some(&format!("format={fmt}, count={}", rows.len())),
    )
    .await;

    if fmt == "json" {
        let body = serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".to_string());
        let disposition = format!("attachment; filename=\"{}-submissions.json\"", form.slug);
        let mut response = (StatusCode::OK, body).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        if let Ok(val) = HeaderValue::from_str(&disposition) {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, val);
        }
        return Ok(response);
    }

    let field_names: Vec<String> = parse_schema(&form.schema)
        .map(|s| s.fields.into_iter().map(|f| f.name).collect())
        .unwrap_or_default();

    // UTF-8 BOM helps Excel open Chinese CSV files cleanly.
    let mut csv = String::from("\u{FEFF}");
    let mut header_cols = vec![
        "id".to_string(),
        "created_at".to_string(),
        "status".to_string(),
        "hook_status".to_string(),
        "ip".to_string(),
        "notes".to_string(),
    ];
    header_cols.extend(field_names.iter().cloned());
    csv.push_str(
        &header_cols
            .iter()
            .map(|c| csv_escape_cell(c))
            .collect::<Vec<_>>()
            .join(","),
    );
    csv.push('\n');

    for row in rows {
        let payload_map = row.payload.as_object();
        let mut cols = vec![
            row.id,
            row.created_at.to_rfc3339(),
            row.status,
            row.hook_status,
            row.ip.unwrap_or_default(),
            row.notes.unwrap_or_default(),
        ];
        for fname in &field_names {
            let val = payload_map
                .and_then(|m| m.get(fname))
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Bool(b) => b.to_string(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            cols.push(val);
        }
        csv.push_str(
            &cols
                .iter()
                .map(|c| csv_escape_cell(c))
                .collect::<Vec<_>>()
                .join(","),
        );
        csv.push('\n');
    }

    let disposition = format!("attachment; filename=\"{}-submissions.csv\"", form.slug);
    let mut response = (StatusCode::OK, csv).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(val) = HeaderValue::from_str(&disposition) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, val);
    }
    Ok(response)
}

async fn submissions_bulk(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(form_id): Path<String>,
    body: Bytes,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let pairs: Vec<(String, String)> = match serde_urlencoded::from_bytes(&body) {
        Ok(pairs) => pairs,
        Err(_) => return Ok(html_message(StatusCode::BAD_REQUEST, "请求格式无效")),
    };

    let mut csrf_token: Option<String> = None;
    let mut bulk_action = String::new();
    let mut ids: Vec<String> = Vec::new();
    for (k, v) in pairs {
        match k.as_str() {
            "_csrf" => csrf_token = Some(v),
            "bulk_action" => bulk_action = v,
            "ids" if !v.is_empty() && ids.len() < 200 => ids.push(v),
            _ => {}
        }
    }

    if !same_origin_ok(&headers) || !csrf_ok(&session, csrf_token.as_deref()) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }

    if !ids.is_empty() {
        match bulk_action.as_str() {
            "new" | "read" | "handled" | "archived" => {
                let target_rows = submissions::Entity::find()
                    .filter(submissions::Column::FormId.eq(&form_id))
                    .filter(submissions::Column::Id.is_in(ids.clone()))
                    .all(&ctx.db)
                    .await?;
                let now = Utc::now();
                for row in target_rows {
                    let mut active: submissions::ActiveModel = row.into();
                    active.status = Set(bulk_action.clone());
                    active.updated_at = Set(now);
                    active.update(&ctx.db).await?;
                }
                audit(
                    &ctx,
                    &admin.id,
                    "bulk_update",
                    "form",
                    Some(&form_id),
                    Some(&format!("status={bulk_action}, count={}", ids.len())),
                )
                .await;
            }
            "hook_approve" | "hook_reject" | "hook_retry" => {
                let Some(form_model) = forms::Entity::find_by_id(form_id.clone())
                    .one(&ctx.db)
                    .await?
                else {
                    return Ok(html_message(StatusCode::NOT_FOUND, "表单不存在"));
                };
                let target_rows = submissions::Entity::find()
                    .filter(submissions::Column::FormId.eq(&form_id))
                    .filter(submissions::Column::Id.is_in(ids.clone()))
                    .all(&ctx.db)
                    .await?;
                for row in target_rows {
                    let res = match bulk_action.as_str() {
                        "hook_approve" => {
                            hooks::manual_decision(
                                &ctx.db,
                                &form_model,
                                &row,
                                "approved",
                                &ctx.config.server.host,
                            )
                            .await
                        }
                        "hook_reject" => {
                            hooks::manual_decision(
                                &ctx.db,
                                &form_model,
                                &row,
                                "rejected",
                                &ctx.config.server.host,
                            )
                            .await
                        }
                        _ => hooks::retry_submission(&ctx.db, &form_model, &row).await,
                    };
                    if let Err(e) = res {
                        tracing::warn!(error = %e, submission = %row.id, action = %bulk_action, "bulk hook action failed");
                    }
                }
                audit(
                    &ctx,
                    &admin.id,
                    &bulk_action,
                    "form",
                    Some(&form_id),
                    Some(&format!("count={}", ids.len())),
                )
                .await;
            }
            "delete" => {
                email_outbox::Entity::delete_many()
                    .filter(email_outbox::Column::FormId.eq(&form_id))
                    .filter(email_outbox::Column::SubmissionId.is_in(ids.clone()))
                    .exec(&ctx.db)
                    .await?;
                hook_jobs::Entity::delete_many()
                    .filter(hook_jobs::Column::FormId.eq(&form_id))
                    .filter(hook_jobs::Column::SubmissionId.is_in(ids.clone()))
                    .exec(&ctx.db)
                    .await?;
                submissions::Entity::delete_many()
                    .filter(submissions::Column::FormId.eq(&form_id))
                    .filter(submissions::Column::Id.is_in(ids.clone()))
                    .exec(&ctx.db)
                    .await?;
                audit(
                    &ctx,
                    &admin.id,
                    "bulk_delete",
                    "form",
                    Some(&form_id),
                    Some(&format!("count={}", ids.len())),
                )
                .await;
            }
            _ => {
                return Ok(html_message(StatusCode::BAD_REQUEST, "无效的批量操作"));
            }
        }
    }

    format::redirect(&format!(
        "/admin/forms/{form_id}/submissions?flash=bulk_done"
    ))
}

#[derive(serde::Deserialize)]
struct LookupQuery {
    q: Option<String>,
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
            let value = match field.kind.as_str() {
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
            };
            rows.push(json!({
                "name": field.name,
                "label": if field.label.trim().is_empty() { field.name.clone() } else { field.label },
                "kind": field.kind,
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
            "value": value,
        }));
    }
    rows
}

async fn submission_lookup(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<LookupQuery>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let q = query.q.unwrap_or_default().trim().to_ascii_lowercase();
    let mut context = base_context(&admin, &session, "查找提交", "lookup", None);
    context.insert("query", &q);
    context.insert("error", "");
    context.insert("matches", &Vec::<Value>::new());

    if q.is_empty() {
        return render("lookup.html", context);
    }
    if !q.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        context.insert("error", "提交 ID 只能包含十六进制字母、数字和连字符");
        return render("lookup.html", context);
    }

    if let Some(submission) = submissions::Entity::find_by_id(q.clone())
        .one(&ctx.db)
        .await?
    {
        return format::redirect(&format!("/admin/submissions/{}", submission.id));
    }

    if q.len() < 8 {
        context.insert("error", "没有找到该提交；前缀查找至少需要 8 位");
        return render("lookup.html", context);
    }

    let matches = submissions::Entity::find()
        .filter(submissions::Column::Id.starts_with(&q))
        .order_by_desc(submissions::Column::CreatedAt)
        .limit(20)
        .all(&ctx.db)
        .await?;
    if matches.len() == 1 {
        return format::redirect(&format!("/admin/submissions/{}", matches[0].id));
    }
    if matches.is_empty() {
        context.insert("error", "没有找到匹配的提交");
    }
    let display_matches: Vec<Value> = matches
        .into_iter()
        .map(|item| {
            json!({
                "id": item.id,
                "status": item.status,
                "status_label": status_label(&item.status),
                "hook_status": item.hook_status,
                "hook_status_label": hook_status_label(&item.hook_status),
                "created_at": item.created_at,
            })
        })
        .collect();
    context.insert("matches", &display_matches);
    render("lookup.html", context)
}

async fn submission_show(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
    Query(query): Query<FlashQuery>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let Some(submission) = submissions::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(html_message(StatusCode::NOT_FOUND, "记录不存在"));
    };
    let Some(form) = forms::Entity::find_by_id(submission.form_id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(html_message(StatusCode::NOT_FOUND, "表单不存在"));
    };
    let payload_pretty =
        serde_json::to_string_pretty(&submission.payload).unwrap_or_else(|_| "{}".to_string());
    let payload = submission.payload.as_object().cloned().unwrap_or_default();
    let payload_rows = submission_rows(&form, &payload);
    let mut context = base_context(
        &admin,
        &session,
        "提交详情",
        "forms",
        query.flash.as_deref(),
    );
    context.insert("form", &form);
    context.insert("status_label", status_label(&submission.status));
    context.insert(
        "hook_status_label",
        hook_status_label(&submission.hook_status),
    );
    context.insert("submission", &submission);
    context.insert("payload_pretty", &payload_pretty);
    context.insert("payload_rows", &payload_rows);
    context.insert("statuses", &status_options());

    let jobs = hook_jobs::Entity::find()
        .filter(hook_jobs::Column::SubmissionId.eq(&submission.id))
        .order_by_asc(hook_jobs::Column::CreatedAt)
        .all(&ctx.db)
        .await?;
    let job_rows: Vec<Value> = jobs
        .into_iter()
        .map(|job| {
            let result = job.result.clone().unwrap_or(Value::Null);
            let reason = result.get("reason").and_then(Value::as_str).unwrap_or("");
            let labels = result
                .get("labels")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            json!({
                "id": job.id,
                "hook_id": job.hook_id,
                "hook_type": job.hook_type,
                "status": job.status,
                "status_label": hook_status_label(&job.status),
                "attempts": job.attempts,
                "last_error": job.last_error,
                "reason": reason,
                "labels": labels,
                "created_at": job.created_at,
                "updated_at": job.updated_at,
                "next_attempt_at": job.next_attempt_at,
            })
        })
        .collect();
    let form_settings = FormSettings::from_value(&form.settings);
    let has_enabled_hooks = form_settings.enabled_hooks().next().is_some();
    context.insert("hook_jobs", &job_rows);
    context.insert("has_enabled_hooks", &has_enabled_hooks);
    render("submission.html", context)
}

async fn submission_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    let Some(existing) = submissions::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(html_message(StatusCode::NOT_FOUND, "记录不存在"));
    };
    let status = form
        .get("status")
        .cloned()
        .unwrap_or_else(|| existing.status.clone());
    if !["new", "read", "handled", "archived"].contains(&status.as_str()) {
        return Ok(html_message(StatusCode::BAD_REQUEST, "无效状态"));
    }
    let notes = form.get("notes").cloned().unwrap_or_default();
    if notes.chars().count() > MAX_NOTES_LEN {
        return Ok(html_message(
            StatusCode::BAD_REQUEST,
            "备注过长（最多 10000 字符）",
        ));
    }

    let form_id = existing.form_id.clone();
    let old_status = existing.status.clone();
    let mut active: submissions::ActiveModel = existing.into();
    active.status = Set(status.clone());
    active.notes = Set(Some(notes).filter(|v| !v.trim().is_empty()));
    active.updated_at = Set(Utc::now());
    active.update(&ctx.db).await?;

    audit(
        &ctx,
        &admin.id,
        "update",
        "submission",
        Some(&id),
        Some(&format!("status: {old_status} -> {status}")),
    )
    .await;

    if form.get("after").map(String::as_str) == Some("list") {
        format::redirect(&format!("/admin/forms/{form_id}/submissions?flash=saved"))
    } else {
        format::redirect(&format!("/admin/submissions/{id}?flash=saved"))
    }
}

async fn submission_hook_action(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    let Some(submission) = submissions::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(html_message(StatusCode::NOT_FOUND, "记录不存在"));
    };
    let Some(form_model) = forms::Entity::find_by_id(submission.form_id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(html_message(StatusCode::NOT_FOUND, "表单不存在"));
    };
    let action = form.get("decision").map(String::as_str).unwrap_or("");
    let result = match action {
        "approve" => {
            hooks::manual_decision(
                &ctx.db,
                &form_model,
                &submission,
                "approved",
                &ctx.config.server.host,
            )
            .await
        }
        "reject" => {
            hooks::manual_decision(
                &ctx.db,
                &form_model,
                &submission,
                "rejected",
                &ctx.config.server.host,
            )
            .await
        }
        "retry" => hooks::retry_submission(&ctx.db, &form_model, &submission).await,
        _ => return Ok(html_message(StatusCode::BAD_REQUEST, "无效的审核操作")),
    };
    if let Err(e) = result {
        tracing::warn!(error = %e, submission = %id, "manual hook action failed");
        return Ok(html_message(
            StatusCode::BAD_REQUEST,
            "审核操作失败，请稍后重试",
        ));
    }
    audit(&ctx, &admin.id, action, "submission", Some(&id), None).await;
    format::redirect(&format!("/admin/submissions/{id}?flash=saved"))
}

async fn submission_delete(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !same_origin_ok(&headers) || !csrf_ok(&session, form.get("_csrf").map(String::as_str)) {
        return Ok(html_message(StatusCode::FORBIDDEN, "CSRF 校验失败"));
    }
    let Some(existing) = submissions::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(html_message(StatusCode::NOT_FOUND, "记录不存在"));
    };
    let form_id = existing.form_id.clone();
    email_outbox::Entity::delete_many()
        .filter(email_outbox::Column::SubmissionId.eq(&id))
        .exec(&ctx.db)
        .await?;
    hook_jobs::Entity::delete_many()
        .filter(hook_jobs::Column::SubmissionId.eq(&id))
        .exec(&ctx.db)
        .await?;
    submissions::Entity::delete_by_id(id.clone())
        .exec(&ctx.db)
        .await?;
    audit(&ctx, &admin.id, "delete", "submission", Some(&id), None).await;
    format::redirect(&format!("/admin/forms/{form_id}/submissions?flash=deleted"))
}

#[cfg(test)]
mod tests {
    use super::csv_escape_cell;

    #[test]
    fn csv_escape_neutralizes_formulas_and_quotes() {
        assert_eq!(csv_escape_cell("=CMD()"), "'=CMD()");
        assert_eq!(csv_escape_cell("+1+2"), "'+1+2");
        assert_eq!(csv_escape_cell("-1"), "'-1");
        assert_eq!(csv_escape_cell("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(
            csv_escape_cell("hello, \"world\""),
            "\"hello, \"\"world\"\"\""
        );
        assert_eq!(csv_escape_cell("plain text"), "plain text");
    }
}
