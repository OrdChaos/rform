//! Admin management endpoints for Webhooks, Templates, Deliveries, and Events.
//!
//! Notice: NONE of these endpoints expose internal action execution to external
//! callers. All routes require an authenticated Admin session + CSRF token.

use std::collections::{HashMap, HashSet};
use std::time::Duration as StdDuration;

use axum::extract::{DefaultBodyLimit, Json, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum_extra::extract::cookie::CookieJar;
use chrono::Utc;
use loco_rs::prelude::*;
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, FromQueryResult, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set, TransactionTrait,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::controllers::admin::{
    api_error, api_ok, audit, current_admin, json_response, pagination_json, pagination_meta,
    require_mutation_auth,
};
use crate::models::{
    form_groups, forms, pre_hook_runs, submission_events, webhook_actions, webhook_deliveries,
    webhook_endpoints, webhook_templates,
};
use crate::services::auth::random_hex;
use crate::services::cursor;
use crate::services::events;
use crate::services::ratelimit;
use crate::services::webhooks::{self, EndpointInput};

const WEBHOOK_MAX_BODY: usize = 128 * 1024;
const PAGE_SIZE: u64 = 50;
const MAX_WEBHOOKS_PER_SCOPE: u64 = 20;

pub fn routes() -> Routes {
    Routes::new()
        .get("/api/admin/webhooks", api_webhooks_index)
        .post("/api/admin/webhooks", api_webhook_create)
        .get("/api/admin/webhooks/{id}", api_webhook_show)
        .put("/api/admin/webhooks/{id}", api_webhook_update)
        .delete("/api/admin/webhooks/{id}", api_webhook_delete)
        .post(
            "/api/admin/webhooks/{id}/rotate-secret",
            api_webhook_rotate_secret,
        )
        .post(
            "/api/admin/webhooks/{id}/circuit-break",
            api_webhook_circuit_break,
        )
        .get("/api/admin/webhook-templates", api_webhook_templates_index)
        .get("/api/admin/webhook-deliveries", api_deliveries_index)
        .post(
            "/api/admin/webhook-deliveries/{id}/retry",
            api_delivery_retry,
        )
        .get("/api/admin/pre-hook-runs", api_pre_hook_runs_index)
        .get("/api/admin/events", api_events_index)
        .layer(DefaultBodyLimit::max(WEBHOOK_MAX_BODY))
}

#[derive(Deserialize, Default)]
struct WebhooksQuery {
    form_id: Option<String>,
    group_id: Option<String>,
    phase: Option<String>,
}

async fn api_webhooks_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<WebhooksQuery>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }

    let mut q = webhook_endpoints::Entity::find();
    if let Some(fid) = query
        .form_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        q = q.filter(webhook_endpoints::Column::FormId.eq(fid));
    }
    if let Some(gid) = query
        .group_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        q = q.filter(webhook_endpoints::Column::GroupId.eq(gid));
    }
    let phase_filter = query
        .phase
        .as_deref()
        .map(str::trim)
        .filter(|v| webhooks::ALL_PHASES.contains(v));
    if let Some(ph) = phase_filter {
        q = q.filter(webhook_endpoints::Column::Phase.eq(ph));
    }
    let endpoints = if phase_filter == Some(webhooks::PHASE_BEFORE_SUBMISSION_CREATE) {
        q.order_by_asc(webhook_endpoints::Column::Position)
            .order_by_asc(webhook_endpoints::Column::CreatedAt)
            .order_by_asc(webhook_endpoints::Column::Id)
            .limit(200)
            .all(&ctx.db)
            .await?
    } else {
        q.order_by_desc(webhook_endpoints::Column::CreatedAt)
            .limit(200)
            .all(&ctx.db)
            .await?
    };

    let endpoint_ids: Vec<String> = endpoints.iter().map(|e| e.id.clone()).collect();
    let mut actions_by_ep: HashMap<String, Vec<webhook_actions::Model>> = HashMap::new();
    if !endpoint_ids.is_empty() {
        let actions = webhook_actions::Entity::find()
            .filter(webhook_actions::Column::EndpointId.is_in(endpoint_ids))
            .order_by_asc(webhook_actions::Column::Position)
            .all(&ctx.db)
            .await?;
        for action in actions {
            actions_by_ep
                .entry(action.endpoint_id.clone())
                .or_default()
                .push(action);
        }
    }

    let items: Vec<Value> = endpoints
        .iter()
        .map(|ep| {
            let acts = actions_by_ep.get(&ep.id).map(Vec::as_slice).unwrap_or(&[]);
            webhooks::endpoint_public_json(ep, acts)
        })
        .collect();

    Ok(api_ok(json!({
        "webhooks": items,
        "available_phases": webhooks::ALL_PHASES,
        "available_events": events::ALL_EVENT_TYPES,
        "available_actions": webhooks::ALL_ACTION_TYPES,
        "pre_hook_actions": webhooks::PRE_HOOK_ACTION_TYPES,
        "available_permissions": webhooks::ALL_PERMISSIONS,
    })))
}

async fn verify_scope_exists_and_capacity(
    ctx: &AppContext,
    form_id: Option<&str>,
    group_id: Option<&str>,
    exclude_endpoint_id: Option<&str>,
) -> std::result::Result<(), Response> {
    if let Some(fid) = form_id {
        let exists = forms::Entity::find_by_id(fid.to_string())
            .count(&ctx.db)
            .await
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "校验表单失败"))?;
        if exists == 0 {
            return Err(api_error(StatusCode::NOT_FOUND, "绑定的表单不存在"));
        }
        let mut count_q =
            webhook_endpoints::Entity::find().filter(webhook_endpoints::Column::FormId.eq(fid));
        if let Some(ex) = exclude_endpoint_id {
            count_q = count_q.filter(webhook_endpoints::Column::Id.ne(ex));
        }
        let current = count_q
            .count(&ctx.db)
            .await
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "校验 Webhook 数量失败"))?;
        if current >= MAX_WEBHOOKS_PER_SCOPE {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("单个表单最多配置 {MAX_WEBHOOKS_PER_SCOPE} 个 Webhook"),
            ));
        }
    }
    if let Some(gid) = group_id {
        let exists = form_groups::Entity::find_by_id(gid.to_string())
            .filter(form_groups::Column::DeletedAt.is_null())
            .count(&ctx.db)
            .await
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "校验表单组失败"))?;
        if exists == 0 {
            return Err(api_error(StatusCode::NOT_FOUND, "绑定的表单组不存在"));
        }
        let mut count_q =
            webhook_endpoints::Entity::find().filter(webhook_endpoints::Column::GroupId.eq(gid));
        if let Some(ex) = exclude_endpoint_id {
            count_q = count_q.filter(webhook_endpoints::Column::Id.ne(ex));
        }
        let current = count_q
            .count(&ctx.db)
            .await
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "校验 Webhook 数量失败"))?;
        if current >= MAX_WEBHOOKS_PER_SCOPE {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("单个表单组最多配置 {MAX_WEBHOOKS_PER_SCOPE} 个 Webhook"),
            ));
        }
    }
    Ok(())
}

async fn api_webhook_create(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(mut body): Json<EndpointInput>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    if let Err(err) = webhooks::validate_endpoint_input(&mut body) {
        return Ok(api_error(StatusCode::BAD_REQUEST, err));
    }
    if let Err(resp) = verify_scope_exists_and_capacity(
        &ctx,
        body.form_id.as_deref(),
        body.group_id.as_deref(),
        None,
    )
    .await
    {
        return Ok(resp);
    }

    let now = Utc::now();
    let endpoint_id = format!("wh_{}", Uuid::new_v4().simple());
    let has_http = body.actions.iter().any(|a| a.action_type == "http_request");
    let (secret_to_store, returned_secret) = match body.secret.as_deref() {
        Some(s) if !s.is_empty() => (Some(s.to_string()), None),
        Some(_) => (None, None),
        None if has_http => {
            let generated = format!("whsec_{}", random_hex(24));
            (Some(generated.clone()), Some(generated))
        }
        None => (None, None),
    };

    let endpoint_model = webhook_endpoints::Model {
        id: endpoint_id.clone(),
        name: body.name,
        form_id: body.form_id,
        group_id: body.group_id,
        phase: body.phase,
        position: body.position,
        event_types: json!(body.event_types),
        filters: body.filters,
        secret: secret_to_store,
        previous_secret: None,
        secret_rotated_at: None,
        permissions: json!(body.permissions),
        enabled: body.enabled,
        circuit_broken_at: None,
        max_attempts: body.max_attempts,
        backoff_secs: body.backoff_secs,
        timeout_ms: body.timeout_ms,
        allow_self_events: body.allow_self_events,
        created_at: now,
        updated_at: now,
    };

    let tx = ctx.db.begin().await?;
    let active_ep: webhook_endpoints::ActiveModel = endpoint_model.clone().into();
    webhook_endpoints::Entity::insert(active_ep)
        .exec(&tx)
        .await?;

    let mut action_models = Vec::with_capacity(body.actions.len());
    for (idx, act) in body.actions.into_iter().enumerate() {
        let model = webhook_actions::Model {
            id: format!("wa_{}", Uuid::new_v4().simple()),
            endpoint_id: endpoint_id.clone(),
            position: idx as i32,
            action_type: act.action_type,
            config: act.config,
            enabled: act.enabled,
            created_at: now,
            updated_at: now,
        };
        let active: webhook_actions::ActiveModel = model.clone().into();
        webhook_actions::Entity::insert(active).exec(&tx).await?;
        action_models.push(model);
    }
    tx.commit().await?;

    audit(
        &ctx,
        &admin.id,
        "create",
        "webhook",
        Some(&endpoint_id),
        Some(&format!("name={}", endpoint_model.name)),
    )
    .await;

    Ok(json_response(
        StatusCode::CREATED,
        json!({
            "ok": true,
            "webhook": webhooks::endpoint_public_json(&endpoint_model, &action_models),
            "generated_secret": returned_secret,
        }),
    ))
}

async fn api_webhook_show(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }
    let Some(endpoint) = webhook_endpoints::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "Webhook 不存在"));
    };
    let actions = webhook_actions::Entity::find()
        .filter(webhook_actions::Column::EndpointId.eq(&endpoint.id))
        .order_by_asc(webhook_actions::Column::Position)
        .all(&ctx.db)
        .await?;
    Ok(api_ok(json!({
        "webhook": webhooks::endpoint_public_json(&endpoint, &actions),
    })))
}

async fn api_webhook_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(mut body): Json<EndpointInput>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let Some(existing) = webhook_endpoints::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "Webhook 不存在"));
    };
    if let Err(err) = webhooks::validate_endpoint_input(&mut body) {
        return Ok(api_error(StatusCode::BAD_REQUEST, err));
    }
    if let Err(resp) = verify_scope_exists_and_capacity(
        &ctx,
        body.form_id.as_deref(),
        body.group_id.as_deref(),
        Some(&id),
    )
    .await
    {
        return Ok(resp);
    }

    let now = Utc::now();
    let tx = ctx.db.begin().await?;
    let mut active: webhook_endpoints::ActiveModel = existing.clone().into();
    active.name = Set(body.name.clone());
    active.form_id = Set(body.form_id.clone());
    active.group_id = Set(body.group_id.clone());
    active.phase = Set(body.phase.clone());
    active.position = Set(body.position);
    active.event_types = Set(json!(body.event_types));
    active.filters = Set(body.filters.clone());
    active.permissions = Set(json!(body.permissions));
    active.enabled = Set(body.enabled);
    active.max_attempts = Set(body.max_attempts);
    active.backoff_secs = Set(body.backoff_secs);
    active.timeout_ms = Set(body.timeout_ms);
    active.allow_self_events = Set(body.allow_self_events);
    if let Some(secret) = body.secret {
        if secret.is_empty() {
            active.secret = Set(None);
            active.previous_secret = Set(None);
            active.secret_rotated_at = Set(None);
        } else {
            if existing.secret.as_deref() != Some(secret.as_str()) {
                // Direct replacement invalidates any prior rotation grace window.
                active.previous_secret = Set(None);
                active.secret_rotated_at = Set(None);
            }
            active.secret = Set(Some(secret));
        }
    }
    active.updated_at = Set(now);
    let updated = active.update(&tx).await?;

    webhook_actions::Entity::delete_many()
        .filter(webhook_actions::Column::EndpointId.eq(&id))
        .exec(&tx)
        .await?;

    let mut action_models = Vec::with_capacity(body.actions.len());
    for (idx, act) in body.actions.into_iter().enumerate() {
        let model = webhook_actions::Model {
            id: format!("wa_{}", Uuid::new_v4().simple()),
            endpoint_id: id.clone(),
            position: idx as i32,
            action_type: act.action_type,
            config: act.config,
            enabled: act.enabled,
            created_at: now,
            updated_at: now,
        };
        let active_act: webhook_actions::ActiveModel = model.clone().into();
        webhook_actions::Entity::insert(active_act)
            .exec(&tx)
            .await?;
        action_models.push(model);
    }
    tx.commit().await?;

    audit(
        &ctx,
        &admin.id,
        "update",
        "webhook",
        Some(&id),
        Some(&format!(
            "name={}, enabled={}",
            updated.name, updated.enabled
        )),
    )
    .await;

    Ok(api_ok(json!({
        "ok": true,
        "webhook": webhooks::endpoint_public_json(&updated, &action_models),
    })))
}

async fn api_webhook_delete(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let Some(existing) = webhook_endpoints::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "Webhook 不存在"));
    };

    let tx = ctx.db.begin().await?;
    webhook_actions::Entity::delete_many()
        .filter(webhook_actions::Column::EndpointId.eq(&id))
        .exec(&tx)
        .await?;
    webhook_deliveries::Entity::delete_many()
        .filter(webhook_deliveries::Column::EndpointId.eq(&id))
        .exec(&tx)
        .await?;
    pre_hook_runs::Entity::delete_many()
        .filter(pre_hook_runs::Column::HookId.eq(&id))
        .exec(&tx)
        .await?;
    webhook_endpoints::Entity::delete_by_id(id.clone())
        .exec(&tx)
        .await?;
    tx.commit().await?;

    audit(
        &ctx,
        &admin.id,
        "delete",
        "webhook",
        Some(&id),
        Some(&format!("name={}", existing.name)),
    )
    .await;
    Ok(api_ok(json!({ "ok": true })))
}

async fn api_webhook_rotate_secret(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    if !ratelimit::allow(
        &format!("admin:webhook_rotate:{}", admin.id),
        10,
        StdDuration::from_secs(60),
    ) {
        return Ok(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "密钥轮换过于频繁，请稍后再试",
        ));
    }
    let Some(existing) = webhook_endpoints::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "Webhook 不存在"));
    };
    let new_secret = format!("whsec_{}", random_hex(24));
    let now = Utc::now();
    let prev = existing.secret.clone();
    let mut active: webhook_endpoints::ActiveModel = existing.into();
    active.previous_secret = Set(prev);
    active.secret = Set(Some(new_secret.clone()));
    active.secret_rotated_at = Set(Some(now));
    active.updated_at = Set(now);
    active.update(&ctx.db).await?;

    audit(&ctx, &admin.id, "rotate_secret", "webhook", Some(&id), None).await;
    Ok(api_ok(json!({
        "ok": true,
        "secret": new_secret,
        "rotated_at": now,
    })))
}

#[derive(Deserialize)]
struct CircuitBreakBody {
    #[serde(default = "default_true_flag")]
    trip: bool,
}

fn default_true_flag() -> bool {
    true
}

async fn api_webhook_circuit_break(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<CircuitBreakBody>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    match webhooks::set_circuit_breaker(&ctx.db, &id, body.trip).await {
        Ok(true) => {
            audit(
                &ctx,
                &admin.id,
                if body.trip {
                    "circuit_break"
                } else {
                    "circuit_reset"
                },
                "webhook",
                Some(&id),
                None,
            )
            .await;
            Ok(api_ok(json!({ "ok": true, "circuit_open": body.trip })))
        }
        Ok(false) => Ok(api_error(StatusCode::NOT_FOUND, "Webhook 不存在")),
        Err(e) => {
            tracing::warn!(error = %e, webhook_id = %id, "circuit breaker update failed");
            Ok(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "更新熔断状态失败",
            ))
        }
    }
}

async fn api_webhook_templates_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }
    let templates = webhook_templates::Entity::find()
        .order_by_desc(webhook_templates::Column::Builtin)
        .order_by_asc(webhook_templates::Column::Key)
        .all(&ctx.db)
        .await?;
    Ok(api_ok(json!({ "templates": templates })))
}

#[derive(Deserialize, Default)]
struct DeliveriesQuery {
    status: Option<String>,
    endpoint_id: Option<String>,
    submission_id: Option<String>,
    page: Option<u64>,
    cursor: Option<String>,
}

#[derive(FromQueryResult)]
struct EndpointNameRow {
    id: String,
    name: String,
}

#[derive(FromQueryResult)]
struct FormMetaRow {
    id: String,
    name: String,
    slug: String,
}

async fn api_deliveries_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<DeliveriesQuery>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }

    let status_filter = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| {
            [
                "pending",
                "running",
                "succeeded",
                "failed",
                "skipped",
                "circuit_open",
            ]
            .contains(s)
        })
        .unwrap_or("")
        .to_string();

    let mut q = webhook_deliveries::Entity::find();
    if !status_filter.is_empty() {
        q = q.filter(webhook_deliveries::Column::Status.eq(&status_filter));
    }
    if let Some(ep_id) = query
        .endpoint_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        q = q.filter(webhook_deliveries::Column::EndpointId.eq(ep_id));
    }
    if let Some(sub_id) = query
        .submission_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        q = q.filter(webhook_deliveries::Column::SubmissionId.eq(sub_id));
    }

    let cursor_raw = query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    let cursor_mode = cursor_raw.is_some();
    if let Some(raw) = cursor_raw {
        let Some((updated_at, id)) = cursor::decode(raw) else {
            return Ok(api_error(StatusCode::BAD_REQUEST, "分页游标无效"));
        };
        q = q.filter(
            Condition::any()
                .add(webhook_deliveries::Column::UpdatedAt.lt(updated_at))
                .add(
                    Condition::all()
                        .add(webhook_deliveries::Column::UpdatedAt.eq(updated_at))
                        .add(webhook_deliveries::Column::Id.lt(id)),
                ),
        );
    }

    let (rows, pagination, next_cursor) = if cursor_mode {
        let mut rows = q
            .order_by_desc(webhook_deliveries::Column::UpdatedAt)
            .order_by_desc(webhook_deliveries::Column::Id)
            .limit(PAGE_SIZE + 1)
            .all(&ctx.db)
            .await?;
        let has_more = rows.len() as u64 > PAGE_SIZE;
        if has_more {
            rows.truncate(PAGE_SIZE as usize);
        }
        let next = if has_more {
            rows.last().map(|r| cursor::encode(r.updated_at, &r.id))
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
            q.order_by_desc(webhook_deliveries::Column::UpdatedAt)
                .order_by_desc(webhook_deliveries::Column::Id)
                .offset(offset)
                .limit(PAGE_SIZE)
                .all(&ctx.db)
                .await?
        };
        let next = if page < total_pages {
            rows.last().map(|r| cursor::encode(r.updated_at, &r.id))
        } else {
            None
        };
        (rows, pagination_json(page, total_pages, total_count), next)
    };

    let ep_ids: Vec<String> = rows
        .iter()
        .map(|r| r.endpoint_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let form_ids: Vec<String> = rows
        .iter()
        .map(|r| r.form_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let ep_map: HashMap<String, String> = if ep_ids.is_empty() {
        HashMap::new()
    } else {
        webhook_endpoints::Entity::find()
            .select_only()
            .columns([
                webhook_endpoints::Column::Id,
                webhook_endpoints::Column::Name,
            ])
            .filter(webhook_endpoints::Column::Id.is_in(ep_ids))
            .into_model::<EndpointNameRow>()
            .all(&ctx.db)
            .await?
            .into_iter()
            .map(|r| (r.id, r.name))
            .collect()
    };
    let form_map: HashMap<String, (String, String)> = if form_ids.is_empty() {
        HashMap::new()
    } else {
        forms::Entity::find()
            .select_only()
            .columns([forms::Column::Id, forms::Column::Name, forms::Column::Slug])
            .filter(forms::Column::Id.is_in(form_ids))
            .into_model::<FormMetaRow>()
            .all(&ctx.db)
            .await?
            .into_iter()
            .map(|r| (r.id, (r.name, r.slug)))
            .collect()
    };

    let display: Vec<Value> = rows
        .into_iter()
        .map(|d| {
            let endpoint_name = ep_map
                .get(&d.endpoint_id)
                .cloned()
                .unwrap_or_else(|| "(已删除)".to_string());
            let (form_name, form_slug) = form_map
                .get(&d.form_id)
                .cloned()
                .unwrap_or_else(|| ("(已删除)".to_string(), String::new()));
            let can_retry = d.status != "running";
            json!({
                "id": d.id,
                "event_id": d.event_id,
                "endpoint_id": d.endpoint_id,
                "endpoint_name": endpoint_name,
                "form_id": d.form_id,
                "form_name": form_name,
                "form_slug": form_slug,
                "submission_id": d.submission_id,
                "idempotency_key": d.idempotency_key,
                "status": d.status,
                "attempts": d.attempts,
                "response_status": d.response_status,
                "last_error": d.last_error,
                "execution_log": d.execution_log,
                "next_attempt_at": d.next_attempt_at,
                "created_at": d.created_at,
                "updated_at": d.updated_at,
                "can_retry": can_retry,
            })
        })
        .collect();

    Ok(api_ok(json!({
        "deliveries": display,
        "status_filter": status_filter,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": next_cursor.is_some(),
    })))
}

async fn api_delivery_retry(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    if !ratelimit::allow(
        &format!("admin:delivery_retry:{}", admin.id),
        30,
        StdDuration::from_secs(60),
    ) {
        return Ok(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "重试操作过于频繁，请稍后再试",
        ));
    }
    match webhooks::retry_delivery(&ctx.db, &id).await {
        Ok(true) => {
            audit(
                &ctx,
                &admin.id,
                "retry",
                "webhook_delivery",
                Some(&id),
                None,
            )
            .await;
            Ok(api_ok(json!({ "ok": true })))
        }
        Ok(false) => Ok(api_error(
            StatusCode::NOT_FOUND,
            "投递记录不存在或正在执行中",
        )),
        Err(e) => {
            tracing::warn!(error = %e, delivery_id = %id, "retry webhook delivery failed");
            Ok(api_error(StatusCode::INTERNAL_SERVER_ERROR, "重试失败"))
        }
    }
}

#[derive(Deserialize, Default)]
struct EventsQuery {
    submission_id: Option<String>,
    event_type: Option<String>,
    page: Option<u64>,
}

async fn api_events_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<EventsQuery>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }
    let mut q = submission_events::Entity::find();
    if let Some(sub_id) = query
        .submission_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        q = q.filter(submission_events::Column::SubmissionId.eq(sub_id));
    }
    if let Some(et) = query
        .event_type
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        q = q.filter(submission_events::Column::EventType.eq(et));
    }
    let total_count = q.clone().count(&ctx.db).await?;
    let (page, total_pages, offset) = pagination_meta(total_count, query.page.unwrap_or(1));
    let rows = if total_count == 0 {
        Vec::new()
    } else {
        q.order_by_desc(submission_events::Column::CreatedAt)
            .offset(offset)
            .limit(PAGE_SIZE)
            .all(&ctx.db)
            .await?
    };
    Ok(api_ok(json!({
        "events": rows,
        "pagination": pagination_json(page, total_pages, total_count),
    })))
}

#[derive(Deserialize, Default)]
struct PreHookRunsQuery {
    form_id: Option<String>,
    hook_id: Option<String>,
    status: Option<String>,
    page: Option<u64>,
}

async fn api_pre_hook_runs_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<PreHookRunsQuery>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }
    let mut q = pre_hook_runs::Entity::find();
    if let Some(fid) = query
        .form_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        q = q.filter(pre_hook_runs::Column::FormId.eq(fid));
    }
    if let Some(hid) = query
        .hook_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        q = q.filter(pre_hook_runs::Column::HookId.eq(hid));
    }
    if let Some(st) = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| ["ok", "rejected", "error", "timeout"].contains(s))
    {
        q = q.filter(pre_hook_runs::Column::Status.eq(st));
    }

    let total_count = q.clone().count(&ctx.db).await?;
    let (page, total_pages, offset) = pagination_meta(total_count, query.page.unwrap_or(1));
    let rows = if total_count == 0 {
        Vec::new()
    } else {
        q.order_by_desc(pre_hook_runs::Column::CreatedAt)
            .offset(offset)
            .limit(PAGE_SIZE)
            .all(&ctx.db)
            .await?
    };

    let hook_ids: Vec<String> = rows
        .iter()
        .map(|r| r.hook_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let form_ids: Vec<String> = rows
        .iter()
        .map(|r| r.form_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let mut ep_map: HashMap<String, String> = HashMap::new();
    if !hook_ids.is_empty() {
        let eps: Vec<EndpointNameRow> = webhook_endpoints::Entity::find()
            .select_only()
            .column(webhook_endpoints::Column::Id)
            .column(webhook_endpoints::Column::Name)
            .filter(webhook_endpoints::Column::Id.is_in(hook_ids))
            .into_model::<EndpointNameRow>()
            .all(&ctx.db)
            .await?;
        for ep in eps {
            ep_map.insert(ep.id, ep.name);
        }
    }
    let mut form_map: HashMap<String, (String, String)> = HashMap::new();
    if !form_ids.is_empty() {
        let frows: Vec<FormMetaRow> = forms::Entity::find()
            .select_only()
            .column(forms::Column::Id)
            .column(forms::Column::Name)
            .column(forms::Column::Slug)
            .filter(forms::Column::Id.is_in(form_ids))
            .into_model::<FormMetaRow>()
            .all(&ctx.db)
            .await?;
        for f in frows {
            form_map.insert(f.id, (f.name, f.slug));
        }
    }

    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let hook_name = ep_map
                .get(&r.hook_id)
                .cloned()
                .unwrap_or_else(|| "(已删除)".to_string());
            let (form_name, form_slug) = form_map
                .get(&r.form_id)
                .cloned()
                .unwrap_or_else(|| ("(已删除)".to_string(), String::new()));
            json!({
                "id": r.id,
                "form_id": r.form_id,
                "form_name": form_name,
                "form_slug": form_slug,
                "submission_draft_hash": r.submission_draft_hash,
                "hook_id": r.hook_id,
                "hook_name": hook_name,
                "position": r.position,
                "status": r.status,
                "error": r.error,
                "duration_ms": r.duration_ms,
                "created_at": r.created_at,
            })
        })
        .collect();

    Ok(api_ok(json!({
        "runs": items,
        "pagination": pagination_json(page, total_pages, total_count),
    })))
}
