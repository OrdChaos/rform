//! Background template application for large form groups.
//!
//! Small groups are applied synchronously by the controller. Larger groups
//! enqueue a job here; the worker publishes the new template version, then
//! updates forms in small transactions and reports progress. Jobs are retryable: forms
//! already on the target version are skipped.

use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, Set, TransactionTrait,
};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::models::{
    form_group_template_applies, form_group_template_versions, form_groups, forms,
};
use crate::services::form_groups::{resolve_schema, GroupTemplate};

/// Groups at or below this many forms are applied synchronously.
pub const SYNC_APPLY_LIMIT: u64 = 100;
const WORKER_INTERVAL: Duration = Duration::from_secs(3);
const PROGRESS_BATCH: i64 = 20;

pub fn job_json(job: &form_group_template_applies::Model) -> Value {
    json!({
        "id": job.id,
        "group_id": job.group_id,
        "from_version": job.from_version,
        "target_version": job.target_version,
        "status": job.status,
        "forms_total": job.forms_total,
        "forms_done": job.forms_done,
        "attempts": job.attempts,
        "next_attempt_at": job.next_attempt_at,
        "error": job.error,
        "created_at": job.created_at,
        "updated_at": job.updated_at,
        "started_at": job.started_at,
        "finished_at": job.finished_at,
    })
}

pub async fn active_job(
    db: &DatabaseConnection,
    group_id: &str,
) -> Result<Option<form_group_template_applies::Model>, String> {
    form_group_template_applies::Entity::find()
        .filter(form_group_template_applies::Column::GroupId.eq(group_id))
        .filter(
            form_group_template_applies::Column::Status
                .is_in(["pending", "running"])
                .to_owned(),
        )
        .order_by_desc(form_group_template_applies::Column::CreatedAt)
        .one(db)
        .await
        .map_err(|e| e.to_string())
}

pub async fn create_job(
    db: &DatabaseConnection,
    group: &form_groups::Model,
    template_value: &Value,
    admin_id: &str,
) -> Result<form_group_template_applies::Model, String> {
    let mut template = GroupTemplate::from_value(template_value)?;
    template.validate()?;
    if active_job(db, &group.id).await?.is_some() {
        return Err("该表单组已有进行中的模板应用任务".to_string());
    }
    let forms_total = forms::Entity::find()
        .filter(forms::Column::GroupId.eq(group.id.clone()))
        .count(db)
        .await
        .map_err(|e| e.to_string())? as i64;
    let now = Utc::now();
    let job = form_group_template_applies::Model {
        id: Uuid::new_v4().to_string(),
        group_id: group.id.clone(),
        from_version: group.template_version,
        target_version: group.template_version + 1,
        template: template.to_value(),
        status: "pending".to_string(),
        forms_total,
        forms_done: 0,
        attempts: 0,
        next_attempt_at: None,
        error: None,
        created_by: admin_id.to_string(),
        created_at: now,
        updated_at: now,
        started_at: None,
        finished_at: None,
    };
    form_group_template_applies::Entity::insert(form_group_template_applies::ActiveModel {
        id: Set(job.id.clone()),
        group_id: Set(job.group_id.clone()),
        from_version: Set(job.from_version),
        target_version: Set(job.target_version),
        template: Set(job.template.clone()),
        status: Set(job.status.clone()),
        forms_total: Set(job.forms_total),
        forms_done: Set(job.forms_done),
        attempts: Set(0),
        next_attempt_at: Set(None),
        error: Set(None),
        created_by: Set(job.created_by.clone()),
        created_at: Set(job.created_at),
        updated_at: Set(job.updated_at),
        started_at: Set(None),
        finished_at: Set(None),
    })
    .exec(db)
    .await
    .map_err(|e| format!("创建模板应用任务失败: {e}"))?;
    Ok(job)
}

pub fn spawn_worker(db: DatabaseConnection) {
    tokio::spawn(async move {
        // A single instance owns the worker; recover jobs interrupted by a restart.
        if let Err(e) = form_group_template_applies::Entity::update_many()
            .col_expr(
                form_group_template_applies::Column::Status,
                sea_orm::sea_query::Expr::value("pending"),
            )
            .filter(form_group_template_applies::Column::Status.eq("running"))
            .exec(&db)
            .await
        {
            tracing::warn!(error = %e, "could not reset interrupted template apply jobs");
        }
        loop {
            if let Err(e) = process_next(&db).await {
                tracing::warn!(error = %e, "template apply worker failed");
            }
            tokio::time::sleep(WORKER_INTERVAL).await;
        }
    });
}

async fn process_next(db: &DatabaseConnection) -> Result<(), String> {
    let Some(job) = form_group_template_applies::Entity::find()
        .filter(form_group_template_applies::Column::Status.eq("pending"))
        .filter(
            Condition::any()
                .add(form_group_template_applies::Column::NextAttemptAt.is_null())
                .add(form_group_template_applies::Column::NextAttemptAt.lte(Utc::now())),
        )
        .order_by_asc(form_group_template_applies::Column::CreatedAt)
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };

    // Claim atomically against another worker.
    let claimed = form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::Status,
            sea_orm::sea_query::Expr::value("running"),
        )
        .col_expr(
            form_group_template_applies::Column::StartedAt,
            sea_orm::sea_query::Expr::value(Some(Utc::now())),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(Utc::now()),
        )
        .filter(form_group_template_applies::Column::Id.eq(job.id.clone()))
        .filter(form_group_template_applies::Column::Status.eq("pending"))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    if claimed.rows_affected == 0 {
        return Ok(());
    }

    let job = match form_group_template_applies::Entity::find_by_id(job.id)
        .one(db)
        .await
    {
        Ok(Some(job)) => job,
        Ok(None) => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    match run_job(db, &job).await {
        Ok(()) => mark_completed(db, &job).await,
        Err(err) => mark_failed(db, &job, &err).await,
    }
}

async fn mark_completed(
    db: &DatabaseConnection,
    job: &form_group_template_applies::Model,
) -> Result<(), String> {
    let now = Utc::now();
    form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::Status,
            sea_orm::sea_query::Expr::value("completed"),
        )
        .col_expr(
            form_group_template_applies::Column::FormsDone,
            sea_orm::sea_query::Expr::value(job.forms_total),
        )
        .col_expr(
            form_group_template_applies::Column::FinishedAt,
            sea_orm::sea_query::Expr::value(Some(now)),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(now),
        )
        .filter(form_group_template_applies::Column::Id.eq(job.id.clone()))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    tracing::info!(job = %job.id, forms = job.forms_total, "template apply job completed");
    Ok(())
}

async fn mark_failed(
    db: &DatabaseConnection,
    job: &form_group_template_applies::Model,
    error: &str,
) -> Result<(), String> {
    let now = Utc::now();
    let error: String = error.chars().take(1000).collect();
    let attempts = job.attempts + 1;
    let retry = attempts < 3;
    let next_attempt = if retry {
        let delay = 30i64 * 2i64.pow((attempts - 1).max(0) as u32);
        Some(now + ChronoDuration::seconds(delay))
    } else {
        None
    };
    form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::Status,
            sea_orm::sea_query::Expr::value(if retry { "pending" } else { "failed" }),
        )
        .col_expr(
            form_group_template_applies::Column::Attempts,
            sea_orm::sea_query::Expr::value(attempts),
        )
        .col_expr(
            form_group_template_applies::Column::NextAttemptAt,
            sea_orm::sea_query::Expr::value(next_attempt),
        )
        .col_expr(
            form_group_template_applies::Column::Error,
            sea_orm::sea_query::Expr::value(Some(error.clone())),
        )
        .col_expr(
            form_group_template_applies::Column::FinishedAt,
            sea_orm::sea_query::Expr::value(if retry { None } else { Some(now) }),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(now),
        )
        .filter(form_group_template_applies::Column::Id.eq(job.id.clone()))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    if retry {
        tracing::warn!(
            job = %job.id,
            attempts,
            error = %error,
            "template apply job failed; retry scheduled"
        );
    } else {
        tracing::warn!(job = %job.id, attempts, error = %error, "template apply job failed permanently");
    }
    Ok(())
}

/// Manual retry for a failed job. Resets the backoff and attempts counter.
pub async fn retry_job(
    db: &DatabaseConnection,
    job_id: &str,
) -> Result<form_group_template_applies::Model, String> {
    let Some(job) = form_group_template_applies::Entity::find_by_id(job_id.to_string())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Err("任务不存在".to_string());
    };
    if job.status != "failed" {
        return Err("只有失败的任务可以重试".to_string());
    }
    let now = Utc::now();
    form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::Status,
            sea_orm::sea_query::Expr::value("pending"),
        )
        .col_expr(
            form_group_template_applies::Column::Attempts,
            sea_orm::sea_query::Expr::value(0),
        )
        .col_expr(
            form_group_template_applies::Column::NextAttemptAt,
            sea_orm::sea_query::Expr::value(None::<DateTime<Utc>>),
        )
        .col_expr(
            form_group_template_applies::Column::FormsDone,
            sea_orm::sea_query::Expr::value(0),
        )
        .col_expr(
            form_group_template_applies::Column::Error,
            sea_orm::sea_query::Expr::value(None::<String>),
        )
        .col_expr(
            form_group_template_applies::Column::FinishedAt,
            sea_orm::sea_query::Expr::value(None::<DateTime<Utc>>),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(now),
        )
        .filter(form_group_template_applies::Column::Id.eq(job_id.to_string()))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    form_group_template_applies::Entity::find_by_id(job_id.to_string())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "任务不存在".to_string())
}

async fn run_job(
    db: &DatabaseConnection,
    job: &form_group_template_applies::Model,
) -> Result<(), String> {
    let group = form_groups::Entity::find_by_id(job.group_id.clone())
        .filter(form_groups::Column::DeletedAt.is_null())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "表单组不存在".to_string())?;

    let mut template = GroupTemplate::from_value(&job.template)?;
    template.validate()?;

    if group.template_version > job.target_version {
        return Err(format!(
            "表单组模板版本已变为 {}，高于任务目标版本 {}",
            group.template_version, job.target_version
        ));
    }
    if group.template_version < job.target_version {
        if group.template_version != job.from_version {
            return Err(format!(
                "表单组模板版本已变为 {}，与任务起始版本 {} 不一致",
                group.template_version, job.from_version
            ));
        }
        publish_version(db, &group, &template, job.target_version, &job.created_by).await?;
    }

    let form_ids: Vec<forms::Model> = forms::Entity::find()
        .filter(forms::Column::GroupId.eq(group.id.clone()))
        .order_by_asc(forms::Column::CreatedAt)
        .all(db)
        .await
        .map_err(|e| e.to_string())?;

    let settings_value = template.settings.to_value();
    let mut done = 0i64;
    for chunk in form_ids.chunks(PROGRESS_BATCH as usize) {
        let tx = db.begin().await.map_err(|e| e.to_string())?;
        let mut unchanged_ids = Vec::new();
        for form in chunk {
            if form.template_version == Some(job.target_version) {
                done += 1;
                continue;
            }
            let (schema_value, _) = resolve_schema(&template, Some(&form.schema))?;
            if form.schema == schema_value && form.settings == settings_value {
                unchanged_ids.push(form.id.clone());
            } else {
                let mut active: forms::ActiveModel = form.clone().into();
                active.schema = Set(schema_value);
                active.settings = Set(settings_value.clone());
                active.template_version = Set(Some(job.target_version));
                active.updated_at = Set(Utc::now());
                active.update(&tx).await.map_err(|e| e.to_string())?;
            }
            done += 1;
        }
        if !unchanged_ids.is_empty() {
            forms::Entity::update_many()
                .col_expr(
                    forms::Column::TemplateVersion,
                    sea_orm::sea_query::Expr::value(Some(job.target_version)),
                )
                .filter(forms::Column::Id.is_in(unchanged_ids))
                .exec(&tx)
                .await
                .map_err(|e| e.to_string())?;
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        update_progress(db, &job.id, done).await?;
    }
    Ok(())
}

async fn publish_version(
    db: &DatabaseConnection,
    group: &form_groups::Model,
    template: &GroupTemplate,
    version: i32,
    admin_id: &str,
) -> Result<(), String> {
    let tx = db.begin().await.map_err(|e| e.to_string())?;
    let now = Utc::now();
    let mut active: form_groups::ActiveModel = group.clone().into();
    active.template = Set(template.to_value());
    active.template_version = Set(version);
    active.updated_at = Set(now);
    active.update(&tx).await.map_err(|e| e.to_string())?;
    form_group_template_versions::Entity::insert(form_group_template_versions::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        group_id: Set(group.id.clone()),
        version: Set(version),
        template: Set(template.to_value()),
        created_by: Set(admin_id.to_string()),
        created_at: Set(now),
    })
    .exec(&tx)
    .await
    .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())
}

async fn update_progress(db: &DatabaseConnection, job_id: &str, done: i64) -> Result<(), String> {
    form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::FormsDone,
            sea_orm::sea_query::Expr::value(done),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            sea_orm::sea_query::Expr::value(Utc::now()),
        )
        .filter(form_group_template_applies::Column::Id.eq(job_id.to_string()))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}
