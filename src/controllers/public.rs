use std::collections::HashMap;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use loco_rs::controller::middleware::remote_ip::RemoteIP;
use loco_rs::prelude::*;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::models::{forms, submissions};
use crate::services::{cap, email, ratelimit, schema, settings::FormSettings};

const MAX_BODY: usize = 16 * 1024;

pub fn routes() -> Routes {
    Routes::new().post("/api/forms/{slug}/submit", submit)
}

fn json_error(status: StatusCode, message: &str) -> Response {
    (
        status,
        Json(json!({
            "ok": false,
            "error": message,
        })),
    )
        .into_response()
}

async fn submit(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    remote: RemoteIP,
    body: Bytes,
) -> Result<Response> {
    if body.len() > MAX_BODY {
        return Ok(json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload too large",
        ));
    }

    let ip = ratelimit::client_ip(&headers, remote);
    if !ratelimit::allow(&format!("submit:global:{ip}"), 60, Duration::from_secs(60)) {
        return Ok(json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many requests",
        ));
    }
    if !ratelimit::allow(&format!("submit:{slug}:{ip}"), 10, Duration::from_secs(60)) {
        return Ok(json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many requests",
        ));
    }

    let Some(form) = forms::Entity::find()
        .filter(forms::Column::Slug.eq(slug))
        .one(&ctx.db)
        .await?
    else {
        return Ok(json_error(StatusCode::NOT_FOUND, "form not found"));
    };
    if !form.is_active {
        return Ok(json_error(StatusCode::NOT_FOUND, "form disabled"));
    }

    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let mut payload: Map<String, Value> = if content_type.starts_with("application/json") {
        match serde_json::from_slice::<Value>(&body) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                return Ok(json_error(
                    StatusCode::BAD_REQUEST,
                    "body must be an object",
                ));
            }
            Err(_) => return Ok(json_error(StatusCode::BAD_REQUEST, "invalid json")),
        }
    } else if content_type.starts_with("application/x-www-form-urlencoded") {
        match serde_urlencoded::from_bytes::<HashMap<String, String>>(&body) {
            Ok(values) => values
                .into_iter()
                .map(|(key, value)| (key, Value::String(value)))
                .collect(),
            Err(_) => return Ok(json_error(StatusCode::BAD_REQUEST, "invalid form data")),
        }
    } else {
        return Ok(json_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported content type",
        ));
    };

    let settings = FormSettings::from_value(&form.settings);
    let schema = match schema::parse_schema(&form.schema) {
        Ok(schema) => schema,
        Err(e) => {
            tracing::error!(error = %e, form = %form.slug, "invalid form schema");
            return Ok(json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "invalid form schema",
            ));
        }
    };

    let honeypot = settings.honeypot.trim();
    if !honeypot.is_empty() {
        if let Some(Value::String(value)) = payload.get(honeypot) {
            if !value.trim().is_empty() {
                return Ok((StatusCode::OK, Json(json!({"ok": true}))).into_response());
            }
        }
    }

    if settings.cap_enabled {
        if !cap::enabled() {
            tracing::error!(form = %form.slug, "form requires Cap but CAP_ENABLED is false");
            return Ok(json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "captcha unavailable",
            ));
        }
        let token = payload
            .get("cap_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !cap::verify(&token).await {
            return Ok(json_error(StatusCode::FORBIDDEN, "captcha_failed"));
        }
    }

    if let Err(e) = schema::validate_payload(&schema, &payload) {
        return Ok(json_error(StatusCode::BAD_REQUEST, &e));
    }

    payload.remove("cap_token");
    payload.remove(honeypot);

    let id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(512).collect::<String>());

    let model = submissions::ActiveModel {
        id: Set(id.clone()),
        form_id: Set(form.id.clone()),
        payload: Set(Value::Object(payload.clone())),
        ip: Set(Some(ip)),
        user_agent: Set(user_agent),
        status: Set("new".to_string()),
        notes: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
    };
    submissions::Entity::insert(model).exec(&ctx.db).await?;

    if let Err(e) = email::enqueue(
        &ctx.db,
        &form.name,
        &form.id,
        &id,
        &settings.notify_emails,
        &payload,
    )
    .await
    {
        tracing::warn!(error = %e, "could not enqueue notification email");
    }

    Ok((StatusCode::OK, Json(json!({"ok": true, "id": id}))).into_response())
}
