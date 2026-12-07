use std::collections::HashMap;
use std::sync::OnceLock;

use ::cookie::SameSite;
use axum::extract::{Form, Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum_extra::extract::cookie::{Cookie, CookieJar};
use chrono::{Duration, Utc};
use loco_rs::controller::middleware::remote_ip::RemoteIP;
use loco_rs::prelude::*;
use serde_json::{json, Value};
use tera::{Context as TeraContext, Tera};
use time::Duration as CookieDuration;
use uuid::Uuid;

use crate::models::{admins, forms, sessions, submissions};
use crate::services::auth::{hash_token, random_hex, verify_password};
use crate::services::ratelimit;
use crate::services::schema::{default_schema_value, parse_schema};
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

fn parse_form_schema(raw: &str) -> Result<(Value, crate::services::schema::FormSchema), String> {
    let value: Value = serde_json::from_str(raw).map_err(|e| format!("JSON 无效: {e}"))?;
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
    schema_json: &str,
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
    context.insert("schema_json", schema_json);
    context.insert("notify_emails", &settings.notify_emails);
    context.insert("honeypot", &settings.honeypot);
    context.insert("cap_enabled", &settings.cap_enabled);
    context.insert("is_active", &is_active);
    context.insert("error", error);
    context
}

pub fn routes() -> Routes {
    Routes::new()
        .get("/admin", admin_home)
        .get("/admin/login", login_form)
        .post("/admin/login", login_submit)
        .post("/admin/logout", logout)
        .get("/admin/forms", forms_index)
        .get("/admin/forms/new", form_new)
        .post("/admin/forms", form_create)
        .get("/admin/forms/{id}", form_show)
        .post("/admin/forms/{id}", form_update)
        .get("/admin/forms/{id}/submissions", submissions_index)
        .get("/admin/submissions/{id}", submission_show)
        .post("/admin/submissions/{id}", submission_update)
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

    let secure = crate::services::cap::env_bool("COOKIE_SECURE", false);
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
    let Some((_admin, session)) = current_admin(&ctx, &jar).await else {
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
    let cookie = Cookie::build((SESSION_COOKIE, ""))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .max_age(CookieDuration::seconds(0))
        .build();
    Ok((jar.add(cookie), Redirect::to("/admin/login")).into_response())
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
        &serde_json::to_string_pretty(&default_schema_value()).unwrap_or_default(),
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
    let schema_raw = form.get("schema_json").cloned().unwrap_or_default();
    let settings = settings_from_form(&form);

    let mut error = String::new();
    if name.trim().is_empty() {
        error = "表单名称必填".to_string();
    } else if !valid_slug(slug.trim()) {
        error = "slug 只能包含小写字母、数字和连字符，且必须以字母或数字开头".to_string();
    }

    let parsed = if error.is_empty() {
        parse_form_schema(&schema_raw)
    } else {
        Err(String::new())
    };

    let (schema_value, _schema) = match parsed {
        Ok(value) => value,
        Err(e) => {
            if error.is_empty() {
                error = e;
            }
            (
                default_schema_value(),
                crate::services::schema::FormSchema::default(),
            )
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
            &schema_raw,
            &settings,
            form.contains_key("is_active"),
            &error,
        );
        return render("form_form.html", context);
    }

    let now = Utc::now();
    let model = forms::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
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
            &schema_raw,
            &settings,
            true,
            &format!("保存失败: {e}"),
        );
        return render("form_form.html", context);
    }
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
    let schema_json = serde_json::to_string_pretty(&form.schema).unwrap_or_default();
    let settings = FormSettings::from_value(&form.settings);
    let context = form_context(
        base_context(&admin, &session, "编辑表单"),
        false,
        &form.id,
        &form.name,
        &form.slug,
        form.description.as_deref().unwrap_or(""),
        &schema_json,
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
    let schema_raw = form.get("schema_json").cloned().unwrap_or_default();
    let settings = settings_from_form(&form);

    let mut error = String::new();
    if name.trim().is_empty() {
        error = "表单名称必填".to_string();
    } else if !valid_slug(slug.trim()) {
        error = "slug 只能包含小写字母、数字和连字符，且必须以字母或数字开头".to_string();
    }
    let parsed = parse_form_schema(&schema_raw);
    let schema_value = match parsed {
        Ok((value, _)) => value,
        Err(e) => {
            if error.is_empty() {
                error = e;
            }
            existing.schema.clone()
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
            &schema_raw,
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
            &schema_raw,
            &settings,
            form.contains_key("is_active"),
            &format!("保存失败: {e}"),
        );
        return render("form_form.html", context);
    }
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
    let mut context = base_context(&admin, &session, "提交详情");
    context.insert("form", &form);
    context.insert("submission", &submission);
    context.insert("payload_pretty", &payload_pretty);
    context.insert("statuses", &json!(["new", "read", "handled", "archived"]));
    render("submission.html", context)
}

async fn submission_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response> {
    let Some((_admin, session)) = current_admin(&ctx, &jar).await else {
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
    format::redirect("/admin/forms")
}
