//! Form groups: one template per group plus template-derived forms.
//!
//! Admin endpoints live under `/api/admin/form-groups` (cookie + CSRF).
//! The public lookup endpoint lives in `controllers::public`.

use axum::extract::{DefaultBodyLimit, Json, Path, Query, State};
use axum::http::StatusCode;
use std::collections::{HashMap, HashSet};
use std::time::Duration as StdDuration;

use axum::response::Response;
use axum_extra::extract::cookie::CookieJar;
use chrono::Utc;
use loco_rs::prelude::*;
use sea_orm::{
    sea_query::{Expr, ExprTrait, Func},
    ColumnTrait, Condition, EntityTrait, FromQueryResult, QueryFilter, QueryOrder, QuerySelect,
    Set, TransactionTrait,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::controllers::admin::{
    api_error, api_ok, audit, current_admin, json_response, like_contains, pagination_json,
    pagination_json_with_size, pagination_meta, pagination_meta_with_size, require_mutation_auth,
    search_condition,
};
use crate::models::{
    email_outbox, form_group_template_applies, form_group_template_versions, form_groups, forms,
    submissions,
};
use crate::services::cache;
use crate::services::cursor;
use crate::services::form_group_apply;
use crate::services::form_groups::{self as groups, GroupTemplate};
use crate::services::ratelimit;
use crate::services::settings::FormSettings;
use crate::services::webhooks;

const GROUP_MAX_BODY: usize = 128 * 1024;
const MAX_BATCH_FORMS: usize = 100;
const JOBS_PAGE_SIZE: u64 = 20;
const DRY_RUN_BATCH: u64 = 100;
const LIST_PAGE_SIZE: u64 = 50;

pub fn routes() -> Routes {
    Routes::new()
        .get("/api/admin/form-groups", api_groups_index)
        .post("/api/admin/form-groups", api_group_create)
        .get("/api/admin/form-groups/{id}", api_group_show)
        .put("/api/admin/form-groups/{id}", api_group_update)
        .delete("/api/admin/form-groups/{id}", api_group_delete)
        .put(
            "/api/admin/form-groups/{id}/template",
            api_group_template_update,
        )
        .get("/api/admin/form-groups/{id}/forms", api_group_forms_index)
        .post("/api/admin/form-groups/{id}/forms", api_group_form_create)
        .post(
            "/api/admin/form-groups/{id}/forms/batch",
            api_group_form_batch,
        )
        .patch(
            "/api/admin/form-groups/{id}/forms/{form_id}",
            api_group_form_update,
        )
        .get(
            "/api/admin/form-groups/{id}/template/jobs",
            api_group_template_jobs,
        )
        .get(
            "/api/admin/form-groups/{id}/template/jobs/{job_id}",
            api_group_template_job,
        )
        .post(
            "/api/admin/form-groups/{id}/template/jobs/{job_id}/retry",
            api_group_template_job_retry,
        )
        .get(
            "/api/admin/form-groups/{id}/submissions",
            api_group_submissions_index,
        )
        .layer(DefaultBodyLimit::max(GROUP_MAX_BODY))
}

#[derive(Deserialize, Default)]
struct PageQuery {
    page: Option<u64>,
    cursor: Option<String>,
}

#[derive(Deserialize, Default)]
struct FormsQuery {
    page: Option<u64>,
    q: Option<String>,
    include_archived: Option<bool>,
    cursor: Option<String>,
}

#[derive(Deserialize, Default)]
struct GroupSubmissionsQuery {
    page: Option<u64>,
    status: Option<String>,
    q: Option<String>,
    cursor: Option<String>,
}

#[derive(Deserialize, Default)]
struct GroupDeleteQuery {
    purge: Option<bool>,
    confirm: Option<bool>,
}

#[derive(Deserialize)]
struct GroupCreateBody {
    name: String,
    slug: String,
    template: Value,
}

#[derive(Deserialize)]
struct GroupUpdateBody {
    name: Option<String>,
    slug: Option<String>,
}

#[derive(Deserialize)]
struct TemplateUpdateBody {
    template: Value,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Deserialize)]
struct FormCreateBody {
    #[serde(default, alias = "id")]
    form_key: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    slug: Option<String>,
}

#[derive(Deserialize)]
struct FormBatchBody {
    forms: Vec<FormCreateBody>,
}

#[derive(Deserialize)]
struct FormPatchBody {
    name: Option<String>,
    slug: Option<String>,
    is_active: Option<bool>,
    archived: Option<bool>,
}

fn validate_group_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 200 || name.chars().any(char::is_control) {
        return Err("表单组名称必填、不超过 200 字符且不能包含控制字符".to_string());
    }
    Ok(name.to_string())
}

fn group_json(group: &form_groups::Model, form_count: u64) -> Value {
    json!({
        "id": group.id,
        "slug": group.slug,
        "name": group.name,
        "template": group.template,
        "template_version": group.template_version,
        "form_count": form_count,
        "created_at": group.created_at,
        "updated_at": group.updated_at,
    })
}

fn form_json(form: &forms::Model) -> Value {
    json!({
        "id": form.id,
        "form_key": form.form_key,
        "slug": form.slug,
        "name": form.name,
        "description": form.description.clone().unwrap_or_default(),
        "is_active": form.is_active,
        "group_id": form.group_id,
        "template_version": form.template_version,
        "archived_at": form.archived_at,
        "created_at": form.created_at,
        "updated_at": form.updated_at,
        "submission_count": form.submission_count,
        "pending_count": form.pending_count,
        "last_submission_at": form.last_submission_at,
    })
}
async fn find_group(
    ctx: &AppContext,
    id: &str,
) -> std::result::Result<form_groups::Model, Response> {
    form_groups::Entity::find_by_id(id.to_string())
        .filter(form_groups::Column::DeletedAt.is_null())
        .one(&ctx.db)
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "读取表单组失败"))?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "表单组不存在"))
}

async fn form_count(ctx: &AppContext, group_id: &str) -> u64 {
    forms::Entity::find()
        .filter(forms::Column::GroupId.eq(group_id.to_string()))
        .count(&ctx.db)
        .await
        .unwrap_or(0)
}

#[derive(FromQueryResult)]
struct GroupFormCountRow {
    group_id: Option<String>,
    count: i64,
}

async fn form_counts_by_group(
    ctx: &AppContext,
    group_ids: &[String],
) -> Result<HashMap<String, u64>> {
    let mut counts = HashMap::new();
    if group_ids.is_empty() {
        return Ok(counts);
    }
    let rows = forms::Entity::find()
        .select_only()
        .column(forms::Column::GroupId)
        .column_as(Expr::col(forms::Column::Id).count(), "count")
        .filter(forms::Column::GroupId.is_in(group_ids.to_vec()))
        .group_by(forms::Column::GroupId)
        .into_model::<GroupFormCountRow>()
        .all(&ctx.db)
        .await?;
    for row in rows {
        if let Some(group_id) = row.group_id {
            counts.insert(group_id, std::cmp::max(row.count, 0) as u64);
        }
    }
    Ok(counts)
}

async fn api_groups_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Query(query): Query<PageQuery>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }
    let mut base = form_groups::Entity::find().filter(form_groups::Column::DeletedAt.is_null());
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
        base = base.filter(
            Condition::any()
                .add(form_groups::Column::CreatedAt.lt(created_at))
                .add(
                    Condition::all()
                        .add(form_groups::Column::CreatedAt.eq(created_at))
                        .add(form_groups::Column::Id.lt(id)),
                ),
        );
    }

    let (rows, pagination, next_cursor) = if cursor_mode {
        let mut rows = base
            .order_by_desc(form_groups::Column::CreatedAt)
            .order_by_desc(form_groups::Column::Id)
            .limit(LIST_PAGE_SIZE + 1)
            .all(&ctx.db)
            .await?;
        let has_more = rows.len() as u64 > LIST_PAGE_SIZE;
        if has_more {
            rows.truncate(LIST_PAGE_SIZE as usize);
        }
        let next = if has_more {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (rows, Value::Null, next)
    } else {
        let total_count = base.clone().count(&ctx.db).await?;
        let (page, total_pages, offset) = pagination_meta(total_count, query.page.unwrap_or(1));
        let rows = if total_count == 0 {
            Vec::new()
        } else {
            base.order_by_desc(form_groups::Column::CreatedAt)
                .order_by_desc(form_groups::Column::Id)
                .offset(offset)
                .limit(LIST_PAGE_SIZE)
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

    let group_ids: Vec<String> = rows.iter().map(|group| group.id.clone()).collect();
    let form_counts = form_counts_by_group(&ctx, &group_ids).await?;
    let groups: Vec<Value> = rows
        .into_iter()
        .map(|group| {
            let count = form_counts.get(&group.id).copied().unwrap_or(0);
            group_json(&group, count)
        })
        .collect();

    let has_more = next_cursor.is_some();
    Ok(api_ok(json!({
        "groups": groups,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": has_more,
    })))
}

async fn api_group_create(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: axum::http::HeaderMap,
    Json(body): Json<GroupCreateBody>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let name = match validate_group_name(&body.name) {
        Ok(name) => name,
        Err(err) => return Ok(api_error(StatusCode::BAD_REQUEST, err)),
    };
    let slug = body.slug.trim().to_string();
    if !groups::valid_slug(&slug) {
        return Ok(api_error(
            StatusCode::BAD_REQUEST,
            "slug 只能包含小写字母、数字和连字符，且必须以字母或数字开头",
        ));
    }
    let exists = form_groups::Entity::find()
        .filter(form_groups::Column::Slug.eq(slug.clone()))
        .count(&ctx.db)
        .await?;
    if exists > 0 {
        return Ok(api_error(StatusCode::CONFLICT, "表单组 slug 已存在"));
    }
    let mut template = match GroupTemplate::from_value(&body.template) {
        Ok(template) => template,
        Err(err) => return Ok(api_error(StatusCode::BAD_REQUEST, err)),
    };
    if let Err(err) = template.validate() {
        return Ok(api_error(StatusCode::BAD_REQUEST, err));
    }

    let now = Utc::now();
    let id = Uuid::new_v4().to_string();
    let model = form_groups::Model {
        id: id.clone(),
        slug,
        name,
        template: template.to_value(),
        template_version: 1,
        created_at: now,
        updated_at: now,
        deleted_at: None,
    };

    let tx = ctx.db.begin().await?;
    form_groups::Entity::insert(form_groups::ActiveModel {
        id: Set(model.id.clone()),
        slug: Set(model.slug.clone()),
        name: Set(model.name.clone()),
        template: Set(model.template.clone()),
        template_version: Set(1),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: Set(None),
    })
    .exec(&tx)
    .await?;
    form_group_template_versions::Entity::insert(form_group_template_versions::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        group_id: Set(id.clone()),
        version: Set(1),
        template: Set(model.template.clone()),
        created_by: Set(admin.id.clone()),
        created_at: Set(now),
    })
    .exec(&tx)
    .await?;
    tx.commit().await?;

    audit(
        &ctx,
        &admin.id,
        "create",
        "form_group",
        Some(&id),
        Some(&format!("slug={}", model.slug)),
    )
    .await;
    Ok(json_response(
        StatusCode::CREATED,
        json!({ "ok": true, "group": group_json(&model, 0) }),
    ))
}

async fn api_group_show(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }
    let group = match find_group(&ctx, &id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };
    let count = form_count(&ctx, &group.id).await;
    Ok(api_ok(json!({ "group": group_json(&group, count) })))
}

async fn api_group_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<GroupUpdateBody>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let group = match find_group(&ctx, &id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };
    let mut active: form_groups::ActiveModel = group.clone().into();
    if let Some(name) = body.name {
        match validate_group_name(&name) {
            Ok(name) => active.name = Set(name),
            Err(err) => return Ok(api_error(StatusCode::BAD_REQUEST, err)),
        }
    }
    if let Some(slug) = body.slug {
        let slug = slug.trim().to_string();
        if !groups::valid_slug(&slug) {
            return Ok(api_error(StatusCode::BAD_REQUEST, "表单组 slug 无效"));
        }
        let exists = form_groups::Entity::find()
            .filter(form_groups::Column::Slug.eq(slug.clone()))
            .filter(form_groups::Column::Id.ne(group.id.clone()))
            .count(&ctx.db)
            .await?;
        if exists > 0 {
            return Ok(api_error(StatusCode::CONFLICT, "表单组 slug 已存在"));
        }
        active.slug = Set(slug);
    }
    active.updated_at = Set(Utc::now());
    let updated = active.update(&ctx.db).await?;
    audit(
        &ctx,
        &admin.id,
        "update",
        "form_group",
        Some(&id),
        Some(&format!("slug={}", updated.slug)),
    )
    .await;
    let count = form_count(&ctx, &updated.id).await;
    Ok(api_ok(
        json!({ "ok": true, "group": group_json(&updated, count) }),
    ))
}

async fn api_group_delete(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<GroupDeleteQuery>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let Some(group) = form_groups::Entity::find_by_id(id.clone())
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "表单组不存在"));
    };

    let purge = query.purge.unwrap_or(false);
    if purge {
        if !query.confirm.unwrap_or(false) {
            return Ok(api_error(
                StatusCode::BAD_REQUEST,
                "彻底删除表单组必须显式二次确认（confirm=true）",
            ));
        }
        let tx = ctx.db.begin().await?;
        let group_form_ids: Vec<String> = forms::Entity::find()
            .select_only()
            .column(forms::Column::Id)
            .filter(forms::Column::GroupId.eq(&id))
            .into_tuple::<String>()
            .all(&tx)
            .await?;
        for fid in &group_form_ids {
            webhooks::delete_for_form(&tx, fid).await?;
            email_outbox::Entity::delete_many()
                .filter(email_outbox::Column::FormId.eq(fid))
                .exec(&tx)
                .await?;
            submissions::Entity::delete_many()
                .filter(submissions::Column::FormId.eq(fid))
                .exec(&tx)
                .await?;
        }
        webhooks::delete_for_group(&tx, &id).await?;
        forms::Entity::delete_many()
            .filter(forms::Column::GroupId.eq(&id))
            .exec(&tx)
            .await?;
        form_group_template_applies::Entity::delete_many()
            .filter(form_group_template_applies::Column::GroupId.eq(&id))
            .exec(&tx)
            .await?;
        form_group_template_versions::Entity::delete_many()
            .filter(form_group_template_versions::Column::GroupId.eq(&id))
            .exec(&tx)
            .await?;
        form_groups::Entity::delete_by_id(id.clone())
            .exec(&tx)
            .await?;
        tx.commit().await?;

        for fid in &group_form_ids {
            cache::bump_form_results(&ctx, fid).await;
        }
        audit(
            &ctx,
            &admin.id,
            "purge",
            "form_group",
            Some(&id),
            Some(&format!(
                "slug={}, forms_deleted={}",
                group.slug,
                group_form_ids.len()
            )),
        )
        .await;
        return Ok(api_ok(json!({ "ok": true, "purged": true })));
    }

    if group.deleted_at.is_some() {
        return Ok(api_ok(json!({ "ok": true, "archived": true })));
    }
    let now = Utc::now();
    let tx = ctx.db.begin().await?;
    let mut active: form_groups::ActiveModel = group.clone().into();
    active.deleted_at = Set(Some(now));
    active.updated_at = Set(now);
    active.update(&tx).await?;
    forms::Entity::update_many()
        .col_expr(forms::Column::ArchivedAt, Expr::value(Some(now)))
        .col_expr(forms::Column::IsActive, Expr::value(false))
        .col_expr(forms::Column::UpdatedAt, Expr::value(now))
        .filter(forms::Column::GroupId.eq(&id))
        .filter(forms::Column::ArchivedAt.is_null())
        .exec(&tx)
        .await?;
    tx.commit().await?;

    audit(
        &ctx,
        &admin.id,
        "archive",
        "form_group",
        Some(&id),
        Some(&format!("slug={}", group.slug)),
    )
    .await;
    Ok(api_ok(json!({ "ok": true, "archived": true })))
}

async fn api_group_template_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<TemplateUpdateBody>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let group = match find_group(&ctx, &id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };
    let mut new_template = match GroupTemplate::from_value(&body.template) {
        Ok(template) => template,
        Err(err) => return Ok(api_error(StatusCode::BAD_REQUEST, err)),
    };
    if let Err(err) = new_template.validate() {
        return Ok(api_error(StatusCode::BAD_REQUEST, err));
    }

    if body.dry_run {
        if !ratelimit::allow(
            &format!("admin:group_dry_run:{}", admin.id),
            20,
            StdDuration::from_secs(60),
        ) {
            return Ok(api_error(
                StatusCode::TOO_MANY_REQUESTS,
                "模板预览过于频繁，请稍后再试",
            ));
        }
        let old_template = GroupTemplate::from_value(&group.template).unwrap_or_default();
        let diff = groups::diff_templates(&old_template, &new_template);
        let mut checked = 0u64;
        let mut last_id: Option<String> = None;
        loop {
            let mut q = forms::Entity::find()
                .filter(forms::Column::GroupId.eq(group.id.clone()))
                .order_by_asc(forms::Column::Id)
                .limit(DRY_RUN_BATCH);
            if let Some(after) = &last_id {
                q = q.filter(forms::Column::Id.gt(after.clone()));
            }
            let batch = q.all(&ctx.db).await?;
            if batch.is_empty() {
                break;
            }
            last_id = batch.last().map(|form| form.id.clone());
            for form in &batch {
                if let Err(err) =
                    groups::resolve_schema(&new_template, Some(&form.schema), Some(&old_template))
                {
                    return Ok(api_error(
                        StatusCode::BAD_REQUEST,
                        format!("表单 {} 无法应用该模板: {err}", form.slug),
                    ));
                }
                checked += 1;
            }
            if (batch.len() as u64) < DRY_RUN_BATCH {
                break;
            }
        }
        return Ok(api_ok(json!({
            "ok": true,
            "dry_run": true,
            "diff": diff,
            "form_count": checked,
        })));
    }

    let form_total = form_count(&ctx, &group.id).await;
    if form_total <= form_group_apply::SYNC_APPLY_LIMIT {
        return match groups::apply_template(&ctx.db, &group, &body.template, &admin.id).await {
            Ok(result) => {
                audit(
                    &ctx,
                    &admin.id,
                    "update_template",
                    "form_group",
                    Some(&id),
                    Some(&format!(
                        "version={}, forms={}",
                        result.get("version").and_then(Value::as_i64).unwrap_or(0),
                        result
                            .get("forms_updated")
                            .and_then(Value::as_i64)
                            .unwrap_or(0)
                    )),
                )
                .await;
                Ok(api_ok(
                    json!({ "ok": true, "mode": "sync", "result": result }),
                ))
            }
            Err(err) if err.contains("进行中") || err.contains("已被其他操作更新") => {
                Ok(api_error(StatusCode::CONFLICT, err))
            }
            Err(err) => Ok(api_error(StatusCode::BAD_REQUEST, err)),
        };
    }

    match form_group_apply::create_job(&ctx.db, &group, &body.template, &admin.id).await {
        Ok(job) => {
            audit(
                &ctx,
                &admin.id,
                "enqueue_template_apply",
                "form_group",
                Some(&id),
                Some(&format!(
                    "job={}, version={}->{}, forms={}",
                    job.id, job.from_version, job.target_version, job.forms_total
                )),
            )
            .await;
            Ok(json_response(
                StatusCode::ACCEPTED,
                json!({
                    "ok": true,
                    "mode": "async",
                    "job": form_group_apply::job_json(&job),
                }),
            ))
        }
        Err(err) if err.contains("进行中") => Ok(api_error(StatusCode::CONFLICT, err)),
        Err(err) => Ok(api_error(StatusCode::BAD_REQUEST, err)),
    }
}

async fn api_group_template_jobs(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }
    let group = match find_group(&ctx, &id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };
    let mut base = form_group_template_applies::Entity::find()
        .filter(form_group_template_applies::Column::GroupId.eq(group.id));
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
        base = base.filter(
            Condition::any()
                .add(form_group_template_applies::Column::CreatedAt.lt(created_at))
                .add(
                    Condition::all()
                        .add(form_group_template_applies::Column::CreatedAt.eq(created_at))
                        .add(form_group_template_applies::Column::Id.lt(id)),
                ),
        );
    }

    let (rows, pagination, next_cursor) = if cursor_mode {
        let mut rows = base
            .order_by_desc(form_group_template_applies::Column::CreatedAt)
            .order_by_desc(form_group_template_applies::Column::Id)
            .limit(JOBS_PAGE_SIZE + 1)
            .all(&ctx.db)
            .await?;
        let has_more = rows.len() as u64 > JOBS_PAGE_SIZE;
        if has_more {
            rows.truncate(JOBS_PAGE_SIZE as usize);
        }
        let next = if has_more {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (rows, Value::Null, next)
    } else {
        let total_count = base.clone().count(&ctx.db).await?;
        let (page, total_pages, offset) =
            pagination_meta_with_size(total_count, query.page.unwrap_or(1), JOBS_PAGE_SIZE);
        let rows = if total_count == 0 {
            Vec::new()
        } else {
            base.order_by_desc(form_group_template_applies::Column::CreatedAt)
                .order_by_desc(form_group_template_applies::Column::Id)
                .offset(offset)
                .limit(JOBS_PAGE_SIZE)
                .all(&ctx.db)
                .await?
        };
        let next = if page < total_pages {
            rows.last()
                .map(|row| cursor::encode(row.created_at, &row.id))
        } else {
            None
        };
        (
            rows,
            pagination_json_with_size(page, total_pages, total_count, JOBS_PAGE_SIZE),
            next,
        )
    };
    let jobs: Vec<Value> = rows.iter().map(form_group_apply::job_json).collect();
    Ok(api_ok(json!({
        "jobs": jobs,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": next_cursor.is_some(),
    })))
}

async fn api_group_template_job(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path((group_id, job_id)): Path<(String, String)>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }
    let group = match find_group(&ctx, &group_id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };
    let Some(job) = form_group_template_applies::Entity::find_by_id(job_id)
        .filter(form_group_template_applies::Column::GroupId.eq(group.id))
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "任务不存在"));
    };
    Ok(api_ok(
        json!({ "ok": true, "job": form_group_apply::job_json(&job) }),
    ))
}

async fn api_group_template_job_retry(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: axum::http::HeaderMap,
    Path((group_id, job_id)): Path<(String, String)>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let group = match find_group(&ctx, &group_id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };
    let exists = form_group_template_applies::Entity::find_by_id(job_id.clone())
        .filter(form_group_template_applies::Column::GroupId.eq(group.id))
        .count(&ctx.db)
        .await?;
    if exists == 0 {
        return Ok(api_error(StatusCode::NOT_FOUND, "任务不存在"));
    }
    match form_group_apply::retry_job(&ctx.db, &job_id).await {
        Ok(job) => {
            audit(
                &ctx,
                &admin.id,
                "retry_template_apply",
                "form_group",
                Some(&group_id),
                Some(&format!("job={job_id}")),
            )
            .await;
            Ok(api_ok(
                json!({ "ok": true, "job": form_group_apply::job_json(&job) }),
            ))
        }
        Err(err)
            if err.contains("进行中")
                || err.contains("已变为")
                || err.contains("已由另一个模板发布") =>
        {
            Ok(api_error(StatusCode::CONFLICT, err))
        }
        Err(err) => Ok(api_error(StatusCode::BAD_REQUEST, err)),
    }
}

async fn api_group_forms_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
    Query(query): Query<FormsQuery>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }
    let group = match find_group(&ctx, &id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };
    let mut base = forms::Entity::find().filter(forms::Column::GroupId.eq(group.id.clone()));
    if !query.include_archived.unwrap_or(false) {
        base = base.filter(forms::Column::ArchivedAt.is_null());
    }
    let q_filter = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(|q| q.chars().take(200).collect::<String>());
    if let Some(q) = q_filter.as_deref() {
        let pattern = like_contains(&q.to_ascii_lowercase());
        let lower = |expr: Expr| -> Expr { Func::lower(expr).into() };
        base = base.filter(
            Condition::any()
                .add(lower(Expr::col(forms::Column::Name)).like(pattern.clone()))
                .add(lower(Expr::col(forms::Column::Slug)).like(pattern.clone()))
                .add(lower(Expr::col(forms::Column::FormKey)).like(pattern)),
        );
    }
    let total_base = base.clone();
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
        base = base.filter(
            Condition::any()
                .add(forms::Column::CreatedAt.lt(created_at))
                .add(
                    Condition::all()
                        .add(forms::Column::CreatedAt.eq(created_at))
                        .add(forms::Column::Id.lt(id)),
                ),
        );
    }
    let (pagination, empty) = if cursor_mode {
        (Value::Null, false)
    } else {
        let total_count = total_base.count(&ctx.db).await?;
        let (page, total_pages, offset) = pagination_meta(total_count, query.page.unwrap_or(1));
        base = base.offset(offset);
        (
            pagination_json(page, total_pages, total_count),
            total_count == 0,
        )
    };
    let mut rows = if empty {
        Vec::new()
    } else {
        base.order_by_desc(forms::Column::CreatedAt)
            .order_by_desc(forms::Column::Id)
            .limit(LIST_PAGE_SIZE + 1)
            .all(&ctx.db)
            .await?
    };
    let has_more = (rows.len() as u64) > LIST_PAGE_SIZE;
    if has_more {
        rows.truncate(LIST_PAGE_SIZE as usize);
    }
    let next_cursor = if has_more {
        rows.last()
            .map(|row| cursor::encode(row.created_at, &row.id))
    } else {
        None
    };
    let forms_json: Vec<Value> = rows.into_iter().map(|form| form_json(&form)).collect();
    Ok(api_ok(json!({
        "forms": forms_json,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": next_cursor.is_some(),
    })))
}

async fn api_group_form_create(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<FormCreateBody>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let group = match find_group(&ctx, &id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };
    match groups::create_form(
        &ctx.db,
        &group,
        &body.form_key,
        body.name.as_deref(),
        body.slug.as_deref(),
        &admin.id,
    )
    .await
    {
        Ok((form, created)) => {
            if created {
                audit(
                    &ctx,
                    &admin.id,
                    "create",
                    "form",
                    Some(&form.id),
                    Some(&format!(
                        "group={}, form_key={}",
                        group.slug,
                        form.form_key.clone().unwrap_or_default()
                    )),
                )
                .await;
            }

            Ok(json_response(
                if created {
                    StatusCode::CREATED
                } else {
                    StatusCode::OK
                },
                json!({ "ok": true, "created": created, "form": form_json(&form) }),
            ))
        }
        Err(err) if err.contains("正在进行模板应用") => {
            Ok(api_error(StatusCode::CONFLICT, err))
        }
        Err(err) => Ok(api_error(StatusCode::BAD_REQUEST, err)),
    }
}

async fn api_group_form_update(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: axum::http::HeaderMap,
    Path((group_id, form_id)): Path<(String, String)>,
    Json(body): Json<FormPatchBody>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let group = match find_group(&ctx, &group_id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };
    let Some(form) = forms::Entity::find_by_id(form_id.clone())
        .filter(forms::Column::GroupId.eq(group.id))
        .one(&ctx.db)
        .await?
    else {
        return Ok(api_error(StatusCode::NOT_FOUND, "表单不存在"));
    };

    let mut active: forms::ActiveModel = form.clone().into();
    if let Some(name) = body.name {
        match groups::validate_form_name(&name) {
            Ok(name) => active.name = Set(name),
            Err(err) => return Ok(api_error(StatusCode::BAD_REQUEST, err)),
        }
    }
    if let Some(slug) = body.slug {
        let slug = slug.trim().to_string();
        if !groups::valid_slug(&slug) {
            return Ok(api_error(StatusCode::BAD_REQUEST, "slug 无效"));
        }
        let exists = forms::Entity::find()
            .filter(forms::Column::Slug.eq(slug.clone()))
            .filter(forms::Column::Id.ne(form.id.clone()))
            .count(&ctx.db)
            .await?;
        if exists > 0 {
            return Ok(api_error(StatusCode::CONFLICT, "slug 已存在"));
        }
        active.slug = Set(slug);
    }
    if let Some(is_active) = body.is_active {
        active.is_active = Set(is_active);
    }
    if let Some(archived) = body.archived {
        active.archived_at = Set(if archived { Some(Utc::now()) } else { None });
    }
    active.updated_at = Set(Utc::now());
    let updated = active.update(&ctx.db).await?;
    audit(
        &ctx,
        &admin.id,
        "update",
        "form",
        Some(&updated.id),
        Some(&format!(
            "group={}, is_active={}, archived={}",
            group.slug,
            updated.is_active,
            updated.archived_at.is_some()
        )),
    )
    .await;

    Ok(api_ok(json!({ "ok": true, "form": form_json(&updated) })))
}

async fn api_group_form_batch(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<FormBatchBody>,
) -> Result<Response> {
    let (admin, _session) = match require_mutation_auth(&ctx, &jar, &headers).await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    if !ratelimit::allow(
        &format!("admin:group_batch:{}", admin.id),
        20,
        StdDuration::from_secs(60),
    ) {
        return Ok(api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "批量创建过于频繁，请稍后再试",
        ));
    }
    if body.forms.is_empty() {
        return Ok(api_error(StatusCode::BAD_REQUEST, "forms 不能为空"));
    }
    if body.forms.len() > MAX_BATCH_FORMS {
        return Ok(api_error(
            StatusCode::BAD_REQUEST,
            format!("单次最多创建 {MAX_BATCH_FORMS} 个表单"),
        ));
    }
    let group = match find_group(&ctx, &id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };

    let inputs: Vec<groups::BatchFormInput<'_>> = body
        .forms
        .iter()
        .map(|item| groups::BatchFormInput {
            form_key: &item.form_key,
            name: item.name.as_deref(),
            slug: item.slug.as_deref(),
        })
        .collect();
    let outcome = match groups::create_forms_batch(&ctx.db, &group.id, &inputs, &admin.id).await {
        Ok(outcome) => outcome,
        Err(err) if err.contains("正在进行模板应用") => {
            return Ok(api_error(StatusCode::CONFLICT, err));
        }
        Err(err) => return Ok(api_error(StatusCode::BAD_REQUEST, err)),
    };

    let to_ref = |form: forms::Model| {
        json!({
            "form_key": form.form_key,
            "slug": form.slug,
            "id": form.id,
        })
    };
    let created: Vec<Value> = outcome.created.into_iter().map(to_ref).collect();
    let existing: Vec<Value> = outcome.existing.into_iter().map(to_ref).collect();
    let errors: Vec<Value> = outcome
        .errors
        .into_iter()
        .map(|(form_key, error)| json!({ "form_key": form_key, "error": error }))
        .collect();

    audit(
        &ctx,
        &admin.id,
        "batch_create",
        "form_group",
        Some(&id),
        Some(&format!(
            "created={}, existing={}, errors={}",
            created.len(),
            existing.len(),
            errors.len()
        )),
    )
    .await;
    Ok(api_ok(json!({
        "ok": true,
        "created": created,
        "existing": existing,
        "errors": errors,
    })))
}

fn summarize_payload(payload: &Value) -> String {
    let Some(map) = payload.as_object() else {
        return "—".to_string();
    };
    let mut parts = Vec::new();
    for (_key, value) in map.iter().take(4) {
        if let Value::String(text) = value {
            let snippet: String = text.trim().chars().take(48).collect();
            if !snippet.is_empty() {
                parts.push(snippet);
                if parts.len() >= 2 {
                    break;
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

async fn api_group_submissions_index(
    State(ctx): State<AppContext>,
    jar: CookieJar,
    Path(id): Path<String>,
    Query(query): Query<GroupSubmissionsQuery>,
) -> Result<Response> {
    if current_admin(&ctx, &jar).await.is_none() {
        return Ok(api_error(StatusCode::UNAUTHORIZED, "未登录"));
    }
    let group = match find_group(&ctx, &id).await {
        Ok(group) => group,
        Err(resp) => return Ok(resp),
    };

    let group_settings = GroupTemplate::from_value(&group.template)
        .map(|t| t.settings)
        .unwrap_or_default();
    let readable_statuses: Vec<String> = crate::services::statuses::views(&group_settings)
        .into_iter()
        .filter(|s| s.admin_read)
        .map(|s| s.key)
        .collect();

    let mut base = submissions::Entity::find()
        .filter(submissions::Column::GroupId.eq(group.id.clone()))
        .filter(submissions::Column::DeletedAt.is_null());
    if let Some(status) = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if crate::services::statuses::can_admin_read(&group_settings, status) {
            base = base.filter(submissions::Column::Status.eq(status));
        } else {
            return Ok(api_ok(json!({
                "group": {
                    "id": group.id,
                    "slug": group.slug,
                    "name": group.name,
                },
                "submissions": [],
                "pagination": pagination_json(1, 1, 0),
                "next_cursor": Value::Null,
                "has_more": false,
            })));
        }
    } else if !readable_statuses.is_empty() {
        base = base.filter(submissions::Column::Status.is_in(readable_statuses));
    }
    let q_filter = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|q| q.chars().take(200).collect::<String>());
    if let Some(q) = q_filter.as_deref() {
        base = base.filter(search_condition(q));
    }

    let total_base = base.clone();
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
        base = base.filter(
            Condition::any()
                .add(submissions::Column::CreatedAt.lt(created_at))
                .add(
                    Condition::all()
                        .add(submissions::Column::CreatedAt.eq(created_at))
                        .add(submissions::Column::Id.lt(id)),
                ),
        );
    }

    let (pagination, empty) = if cursor_mode {
        (Value::Null, false)
    } else {
        let total_count = total_base.count(&ctx.db).await?;
        let (page, total_pages, offset) = pagination_meta(total_count, query.page.unwrap_or(1));
        base = base.offset(offset);
        (
            pagination_json(page, total_pages, total_count),
            total_count == 0,
        )
    };
    let mut rows = if empty {
        Vec::new()
    } else {
        base.order_by_desc(submissions::Column::CreatedAt)
            .order_by_desc(submissions::Column::Id)
            .limit(LIST_PAGE_SIZE + 1)
            .all(&ctx.db)
            .await?
    };
    let has_more = (rows.len() as u64) > LIST_PAGE_SIZE;
    if has_more {
        rows.truncate(LIST_PAGE_SIZE as usize);
    }
    let next_cursor = if has_more {
        rows.last()
            .map(|row| cursor::encode(row.created_at, &row.id))
    } else {
        None
    };

    let form_map: HashMap<String, (forms::Model, FormSettings)> = if rows.is_empty() {
        HashMap::new()
    } else {
        let page_form_ids: Vec<String> = rows
            .iter()
            .map(|row| row.form_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        forms::Entity::find()
            .filter(forms::Column::Id.is_in(page_form_ids))
            .all(&ctx.db)
            .await?
            .into_iter()
            .map(|form| {
                let settings = FormSettings::from_value(&form.settings);
                (form.id.clone(), (form, settings))
            })
            .collect()
    };

    let default_settings = FormSettings::default();
    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let entry = form_map.get(&row.form_id);
            let form = entry.map(|(form, _)| form);
            let settings = entry
                .map(|(_, settings)| settings)
                .unwrap_or(&default_settings);
            json!({
                "id": row.id,
                "form_id": row.form_id,
                "form_key": form.and_then(|form| form.form_key.clone()),
                "form_slug": form.map(|form| form.slug.clone()),
                "form_name": form.map(|form| form.name.clone()),
                "status": row.status,
                "status_label": crate::services::statuses::label(settings, &row.status),
                "ip": row.ip,
                "summary": summarize_payload(&row.payload),
                "created_at": row.created_at,
            })
        })
        .collect();

    Ok(api_ok(json!({
        "group": {
            "id": group.id,
            "slug": group.slug,
            "name": group.name,
        },
        "submissions": items,
        "pagination": pagination,
        "next_cursor": next_cursor,
        "has_more": next_cursor.is_some(),
    })))
}
