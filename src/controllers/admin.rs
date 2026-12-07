use std::collections::HashMap;
use std::sync::OnceLock;

use ::cookie::SameSite;
use axum::extract::{Form, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum_extra::extract::cookie::{Cookie, CookieJar};
use chrono::{Duration, Utc};
use loco_rs::controller::middleware::remote_ip::RemoteIP;
use loco_rs::environment::Environment;
use loco_rs::prelude::*;
use serde_json::{json, Map, Value};
use tera::{Context as TeraContext, Tera};
use time::Duration as CookieDuration;
use uuid::Uuid;

use crate::models::{admins, audit_logs, email_outbox, forms, sessions, submissions};
use crate::services::auth::{hash_token, random_hex, verify_password};
use crate::services::ratelimit;
use crate::services::schema::{default_schema_value, parse_schema, Field, FormSchema};
use crate::services::settings::FormSettings;

const SESSION_COOKIE: &str = "rform_session";
const SESSION_HOURS: i64 = 24;

fn tera() -> &'static Tera {
    static TERA: OnceLock<Tera> = OnceLock::new();
    TERA.get_or_init(|| {
        Tera::new("assets/views/**/*.html").expect("assets/views templates must be readable")
    })
}

fn render(template: &str, context: TeraContext) -> Result<Response> {
    let body = tera()
        .render(template, &context)
        .map_err(|e| Error::BadRequest(format!("template error: {e}")))?;
    format::html(&body)
}

fn html_message(status: axum::http::StatusCode, msg: &str) -> Response {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>rform</title></head><body><h1>{}</h1></body></html>",
        tera_escape(msg)
    );
    (status, body).into_response()
}

fn tera_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn base_context(admin: &admins::Model, session: &sessions::Model, title: &str) -> TeraContext {
    let mut context = TeraContext::new();
    context.insert("title", title);
    context.insert("admin_email", &admin.email);
    context.insert("csrf", &session.csrf);
    context
}

async fn current_admin(
    ctx: &AppContext,
    jar: &CookieJar,
) -> Option<(admins::Model, sessions::Model)> {
    let token = jar.get(SESSION_COOKIE)?.value().to_string();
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

fn csrf_ok(session: &sessions::Model, form: &HashMap<String, String>) -> bool {
    form.get("_csrf")
        .map(|value| value == &session.csrf)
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
    let _ = audit_logs::Entity::insert(audit_logs::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        admin_id: Set(admin_id.to_string()),
        action: Set(action.to_string()),
        target_type: Set(target_type.to_string()),
        target_id: Set(target_id.map(ToString::to_string)),
        detail: Set(detail.map(ToString::to_string)),
        created_at: Set(Utc::now()),
    })
    .exec(&ctx.db)
    .await;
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

fn fields_from_form(form: &HashMap<String, String>) -> Result<(Value, FormSchema), String> {
    let count = form
        .get("field_count")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
        .min(100);
    let mut fields = Vec::new();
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
        let options: Vec<String> = form
            .get(&format!("{prefix}options"))
            .map(String::as_str)
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string)
            .collect();
        let name = name.trim().to_string();
        let label = label.trim().to_string();
        if name.len() > 100 {
            return Err(format!("字段名过长: {name}"));
        }
        if label.chars().count() > 200 {
            return Err(format!("字段标签过长: {name}"));
        }
        if options.len() > 50 || options.iter().any(|v| v.len() > 100) {
            return Err(format!("字段 {name} 的选项过多或过长"));
        }
        fields.push(Field {
            name,
            label,
            kind,
            required: form.contains_key(&format!("{prefix}required")),
            max_length,
            options,
        });
    }

    if fields.is_empty() {
        return Err("至少添加一个字段".to_string());
    }
    let mut names = std::collections::HashSet::new();
    for field in &fields {
        if !names.insert(field.name.clone()) {
            return Err(format!("字段名重复: {}", field.name));
        }
    }
    let schema = FormSchema { fields };
    let value = serde_json::to_value(&schema).map_err(|e| format!("schema 序列化失败: {e}"))?;
    let schema = parse_schema(&value)?;
    Ok((value, schema))
}

fn settings_from_form(form: &HashMap<String, String>) -> FormSettings {
    FormSettings {
        cap_enabled: form.contains_key("cap_enabled"),
        notify_emails: form.get("notify_emails").cloned().unwrap_or_default(),
        honeypot: form
            .get("honeypot")
            .cloned()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "_gotcha".to_string()),
    }
}

fn form_context(
    base: TeraContext,
    is_new: bool,
    form_id: &str,
    name: &str,
    slug: &str,
    description: &str,
    fields: &[BuilderField],
    settings: &FormSettings,
    is_active: bool,
    error: &str,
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
    context.insert("cap_enabled", &settings.cap_enabled);
    context.insert("is_active", &is_active);
    context.insert("error", error);
    context
}

pub fn routes() -> Routes {
    Routes::new()
        .get("/", root_home)
        .get("/admin", admin_home)
        .get("/admin/login", login_form)
        .post("/admin/login", login_submit)
        .post("/admin/logout", logout)
        .get("/admin/audit", audit_index)
        .get("/admin/outbox", outbox_index)
        .get("/admin/submissions", submission_lookup)
        .get("/admin/forms", forms_index)
        .get("/admin/forms/new", form_new)
        .post("/admin/forms", form_create)
        .get("/admin/forms/{id}", form_show)
        .post("/admin/forms/{id}", form_update)
        .get("/admin/forms/{id}/submissions", submissions_index)
        .get("/admin/submissions/{id}", submission_show)
        .post("/admin/submissions/{id}", submission_update)
        .get("/static/admin.js", admin_js)
}

async fn admin_js() -> Response {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        include_str!("../../assets/static/admin.js"),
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
    let mut context = TeraContext::new();
    context.insert("title", "管理员登录");
    context.insert("admin_email", "");
    context.insert("csrf", "");
    context.insert("error", "");
    render("login.html", context)
}

async fn login_submit(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    remote: RemoteIP,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let ip = ratelimit::client_ip(&headers, remote);
    if !ratelimit::allow(
        &format!("login:{ip}"),
        5,
        std::time::Duration::from_secs(60),
    ) {
        return Ok(html_message(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "登录尝试过于频繁，请稍后再试",
        ));
    }

    let email = form.get("email").map(String::as_str).unwrap_or("").trim();
    let password = form.get("password").map(String::as_str).unwrap_or("");
    if email.len() > 320 || password.len() > 256 {
        return render_login_error("邮箱或密码错误");
    }
    let admin = admins::Entity::find()
        .filter(admins::Column::Email.eq(email))
        .one(&ctx.db)
        .await?;

    let Some(admin) = admin else {
        return render_login_error("邮箱或密码错误");
    };
    if !verify_password(password, &admin.password_hash) {
        return render_login_error("邮箱或密码错误");
    }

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
    audit(&ctx, &admin.id, "login", "admin", Some(&admin.id), None).await;

    let secure = crate::services::cap::env_bool(
        "COOKIE_SECURE",
        matches!(ctx.environment, Environment::Production),
    );
    let cookie = Cookie::build((SESSION_COOKIE, token))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(secure)
        .max_age(CookieDuration::hours(SESSION_HOURS))
        .build();

    Ok((jar.add(cookie), Redirect::to("/admin/forms")).into_response())
}

fn render_login_error(message: &str) -> Result<Response> {
    let mut context = TeraContext::new();
    context.insert("title", "管理员登录");
    context.insert("admin_email", "");
    context.insert("csrf", "");
    context.insert("error", message);
    render("login.html", context)
}

async fn logout(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !csrf_ok(&session, &form) {
        return Ok(html_message(
            axum::http::StatusCode::FORBIDDEN,
            "CSRF 校验失败",
        ));
    }
    sessions::Entity::delete_by_id(session.id)
        .exec(&ctx.db)
        .await?;
    audit(&ctx, &admin.id, "logout", "admin", Some(&admin.id), None).await;
    let cookie = Cookie::build((SESSION_COOKIE, ""))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .max_age(CookieDuration::seconds(0))
        .build();
    Ok((jar.add(cookie), Redirect::to("/admin/login")).into_response())
}

async fn outbox_index(State(ctx): State<AppContext>, jar: CookieJar) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let rows = email_outbox::Entity::find()
        .order_by_desc(email_outbox::Column::CreatedAt)
        .limit(200)
        .all(&ctx.db)
        .await?;
    let mut context = base_context(&admin, &session, "邮件队列");
    context.insert("rows", &rows);
    render("outbox.html", context)
}

async fn audit_index(State(ctx): State<AppContext>, jar: CookieJar) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let logs = audit_logs::Entity::find()
        .order_by_desc(audit_logs::Column::CreatedAt)
        .limit(200)
        .all(&ctx.db)
        .await?;
    let mut context = base_context(&admin, &session, "审计日志");
    context.insert("logs", &logs);
    render("audit.html", context)
}

async fn forms_index(State(ctx): State<AppContext>, jar: CookieJar) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let forms = forms::Entity::find()
        .order_by_desc(forms::Column::CreatedAt)
        .all(&ctx.db)
        .await?;
    let mut context = base_context(&admin, &session, "表单");
    context.insert("forms", &forms);
    render("forms.html", context)
}

async fn form_new(State(ctx): State<AppContext>, jar: CookieJar) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let context = form_context(
        base_context(&admin, &session, "新建表单"),
        true,
        "",
        "",
        "",
        "",
        &fields_from_schema(&default_schema_value()),
        &FormSettings {
            cap_enabled: false,
            notify_emails: String::new(),
            honeypot: "_gotcha".to_string(),
        },
        true,
        "",
    );
    render("form_form.html", context)
}

async fn form_create(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !csrf_ok(&session, &form) {
        return Ok(html_message(
            axum::http::StatusCode::FORBIDDEN,
            "CSRF 校验失败",
        ));
    }

    let name = form.get("name").cloned().unwrap_or_default();
    let slug = form.get("slug").cloned().unwrap_or_default();
    let description = form.get("description").cloned().unwrap_or_default();
    let settings = settings_from_form(&form);

    let mut error = String::new();
    if name.trim().is_empty() {
        error = "表单名称必填".to_string();
    } else if !valid_slug(slug.trim()) {
        error = "slug 只能包含小写字母、数字和连字符，且必须以字母或数字开头".to_string();
    } else if name.chars().count() > 200 {
        error = "表单名称过长".to_string();
    } else if description.chars().count() > 2000 {
        error = "描述过长".to_string();
    } else if settings.notify_emails.chars().count() > 1000 {
        error = "通知邮箱过长".to_string();
    } else if settings.honeypot.chars().count() > 64 {
        error = "Honeypot 字段名过长".to_string();
    }

    let parsed = fields_from_form(&form);
    let (schema_value, fields) = match parsed {
        Ok((value, _)) => {
            let fields = fields_from_schema(&value);
            (value, fields)
        }
        Err(e) => {
            if error.is_empty() {
                error = e;
            }
            let value = default_schema_value();
            let fields = fields_from_schema(&value);
            (value, fields)
        }
    };

    if !error.is_empty() {
        let context = form_context(
            base_context(&admin, &session, "新建表单"),
            true,
            "",
            &name,
            &slug,
            &description,
            &fields,
            &settings,
            form.contains_key("is_active"),
            &error,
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
        is_active: Set(true),
        created_by: Set(admin.id.clone()),
        created_at: Set(now),
        updated_at: Set(now),
    };
    if let Err(e) = forms::Entity::insert(model).exec(&ctx.db).await {
        let context = form_context(
            base_context(&admin, &session, "新建表单"),
            true,
            "",
            &name,
            &slug,
            &description,
            &fields,
            &settings,
            true,
            &format!("保存失败: {e}"),
        );
        return render("form_form.html", context);
    }
    audit(&ctx, &admin.id, "create", "form", Some(&form_id), None).await;
    format::redirect("/admin/forms")
}

async fn form_show(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let Some(form) = forms::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(html_message(
            axum::http::StatusCode::NOT_FOUND,
            "表单不存在",
        ));
    };
    let fields = fields_from_schema(&form.schema);
    let settings = FormSettings::from_value(&form.settings);
    let context = form_context(
        base_context(&admin, &session, "编辑表单"),
        false,
        &form.id,
        &form.name,
        &form.slug,
        form.description.as_deref().unwrap_or(""),
        &fields,
        &settings,
        form.is_active,
        "",
    );
    render("form_form.html", context)
}

async fn form_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !csrf_ok(&session, &form) {
        return Ok(html_message(
            axum::http::StatusCode::FORBIDDEN,
            "CSRF 校验失败",
        ));
    }
    let Some(existing) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(html_message(
            axum::http::StatusCode::NOT_FOUND,
            "表单不存在",
        ));
    };

    let name = form.get("name").cloned().unwrap_or_default();
    let slug = form.get("slug").cloned().unwrap_or_default();
    let description = form.get("description").cloned().unwrap_or_default();
    let settings = settings_from_form(&form);

    let mut error = String::new();
    if name.trim().is_empty() {
        error = "表单名称必填".to_string();
    } else if !valid_slug(slug.trim()) {
        error = "slug 只能包含小写字母、数字和连字符，且必须以字母或数字开头".to_string();
    } else if name.chars().count() > 200 {
        error = "表单名称过长".to_string();
    } else if description.chars().count() > 2000 {
        error = "描述过长".to_string();
    } else if settings.notify_emails.chars().count() > 1000 {
        error = "通知邮箱过长".to_string();
    } else if settings.honeypot.chars().count() > 64 {
        error = "Honeypot 字段名过长".to_string();
    }
    let parsed = fields_from_form(&form);
    let (schema_value, fields) = match parsed {
        Ok((value, _)) => {
            let fields = fields_from_schema(&value);
            (value, fields)
        }
        Err(e) => {
            if error.is_empty() {
                error = e;
            }
            let value = existing.schema.clone();
            let fields = fields_from_schema(&value);
            (value, fields)
        }
    };

    if !error.is_empty() {
        let context = form_context(
            base_context(&admin, &session, "编辑表单"),
            false,
            &id,
            &name,
            &slug,
            &description,
            &fields,
            &settings,
            form.contains_key("is_active"),
            &error,
        );
        return render("form_form.html", context);
    }

    let mut active: forms::ActiveModel = existing.into();
    active.name = Set(name.trim().to_string());
    active.slug = Set(slug.trim().to_string());
    active.description = Set(Some(description.clone()).filter(|v| !v.trim().is_empty()));
    active.schema = Set(schema_value);
    active.settings = Set(settings.to_value());
    active.is_active = Set(form.contains_key("is_active"));
    active.updated_at = Set(Utc::now());
    if let Err(e) = active.update(&ctx.db).await {
        let context = form_context(
            base_context(&admin, &session, "编辑表单"),
            false,
            &id,
            &name,
            &slug,
            &description,
            &fields,
            &settings,
            form.contains_key("is_active"),
            &format!("保存失败: {e}"),
        );
        return render("form_form.html", context);
    }
    audit(&ctx, &admin.id, "update", "form", Some(&id), None).await;
    format::redirect("/admin/forms")
}

async fn submissions_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let Some(form) = forms::Entity::find_by_id(id.clone()).one(&ctx.db).await? else {
        return Ok(html_message(
            axum::http::StatusCode::NOT_FOUND,
            "表单不存在",
        ));
    };
    let rows = submissions::Entity::find()
        .filter(submissions::Column::FormId.eq(id))
        .order_by_desc(submissions::Column::CreatedAt)
        .limit(200)
        .all(&ctx.db)
        .await?;
    let mut context = base_context(&admin, &session, "提交记录");
    context.insert("form", &form);
    context.insert("submissions", &rows);
    render("submissions.html", context)
}

#[derive(serde::Deserialize)]
struct LookupQuery {
    q: Option<String>,
}

fn submission_rows(form: &forms::Model, payload: &Map<String, Value>) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut used = std::collections::HashSet::new();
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
        if used.contains(key) || key == "cap_token" || key == "_gotcha" {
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
    let mut context = base_context(&admin, &session, "查找提交");
    context.insert("query", &q);
    context.insert("error", "");
    context.insert("matches", &Vec::<submissions::Model>::new());

    if q.is_empty() {
        return render("lookup.html", context);
    }
    if !q.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        context.insert("error", "提交 ID 只能包含字母、数字和连字符");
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
    context.insert("matches", &matches);
    render("lookup.html", context)
}

async fn submission_show(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    let Some(submission) = submissions::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(html_message(
            axum::http::StatusCode::NOT_FOUND,
            "记录不存在",
        ));
    };
    let Some(form) = forms::Entity::find_by_id(submission.form_id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(html_message(
            axum::http::StatusCode::NOT_FOUND,
            "表单不存在",
        ));
    };
    let payload_pretty =
        serde_json::to_string_pretty(&submission.payload).unwrap_or_else(|_| "{}".to_string());
    let payload = submission.payload.as_object().cloned().unwrap_or_default();
    let payload_rows = submission_rows(&form, &payload);
    let mut context = base_context(&admin, &session, "提交详情");
    context.insert("form", &form);
    context.insert("submission", &submission);
    context.insert("payload_pretty", &payload_pretty);
    context.insert("payload_rows", &payload_rows);
    context.insert("statuses", &json!(["new", "read", "handled", "archived"]));
    render("submission.html", context)
}

async fn submission_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((admin, session)) = current_admin(&ctx, &jar).await else {
        return format::redirect("/admin/login");
    };
    if !csrf_ok(&session, &form) {
        return Ok(html_message(
            axum::http::StatusCode::FORBIDDEN,
            "CSRF 校验失败",
        ));
    }
    let Some(existing) = submissions::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(html_message(
            axum::http::StatusCode::NOT_FOUND,
            "记录不存在",
        ));
    };
    let status = form
        .get("status")
        .cloned()
        .unwrap_or_else(|| existing.status.clone());
    if !["new", "read", "handled", "archived"].contains(&status.as_str()) {
        return Ok(html_message(
            axum::http::StatusCode::BAD_REQUEST,
            "无效状态",
        ));
    }
    let notes = form.get("notes").cloned().unwrap_or_default();
    let mut active: submissions::ActiveModel = existing.into();
    active.status = Set(status);
    active.notes = Set(Some(notes).filter(|v| !v.trim().is_empty()));
    active.updated_at = Set(Utc::now());
    active.update(&ctx.db).await?;
    audit(&ctx, &admin.id, "update", "submission", Some(&id), None).await;
    format::redirect("/admin/forms")
}
