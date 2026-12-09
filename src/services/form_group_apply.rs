//! Background template application for large form groups.
//!
//! Small groups are applied synchronously by the controller. Larger groups
//! enqueue a job here; the worker validates every form in bounded batches,
//! publishes the new template version, then updates forms in small keyset
//! transactions and reports progress. Jobs are retryable: forms already on the
//! target version are skipped.

use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection,
    DbErr, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set,
    TransactionTrait,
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
const PROGRESS_BATCH: u64 = 20;
const VALIDATION_BATCH: u64 = 100;

enum JobError {
    /// Deterministic validation or version conflict: retrying cannot succeed.
    Permanent(String),
    /// Transient database/runtime failure: eligible for backoff retry.
    Retryable(String),
    /// Another worker recovered or took over this job: stop without mutating status.
    LeaseLost,
}

fn is_unique_violation(err: &DbErr) -> bool {
    let text = err.to_string().to_ascii_lowercase();
    text.contains("unique") || text.contains("duplicate")
}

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

pub async fn active_job<C: ConnectionTrait>(
    db: &C,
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

fn job_db_failure(error: impl std::fmt::Display) -> String {
    tracing::warn!(error = %error, "template apply job database operation failed");
    "创建模板应用任务失败，请稍后重试".to_string()
}

pub async fn create_job(
    db: &DatabaseConnection,
    group: &form_groups::Model,
    template_value: &Value,
    admin_id: &str,
) -> Result<form_group_template_applies::Model, String> {
    let mut template = GroupTemplate::from_value(template_value)?;
    template.validate()?;

    let tx = db.begin().await.map_err(job_db_failure)?;
    let current_group = form_groups::Entity::find_by_id(group.id.clone())
        .filter(form_groups::Column::DeletedAt.is_null())
        .one(&tx)
        .await
        .map_err(job_db_failure)?
        .ok_or_else(|| "表单组不存在".to_string())?;
    if active_job(&tx, &current_group.id)
        .await
        .map_err(job_db_failure)?
        .is_some()
    {
        return Err("该表单组已有进行中的模板应用任务".to_string());
    }
    let forms_total = forms::Entity::find()
        .filter(forms::Column::GroupId.eq(current_group.id.clone()))
        .count(&tx)
        .await
        .map_err(job_db_failure)? as i64;

    let now = Utc::now();
    let job = form_group_template_applies::Model {
        id: Uuid::new_v4().to_string(),
        group_id: current_group.id.clone(),
        from_version: current_group.template_version,
        target_version: current_group.template_version + 1,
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
    let insert_res =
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
        .exec(&tx)
        .await;
    match insert_res {
        Ok(_) => {}
        Err(e) if is_unique_violation(&e) => {
            return Err("该表单组已有进行中的模板应用任务".to_string());
        }
        Err(e) => {
            tracing::warn!(error = %e, "create template apply job failed");
            return Err("创建模板应用任务失败，请稍后重试".to_string());
        }
    }
    tx.commit().await.map_err(job_db_failure)?;
    Ok(job)
}

async fn recover_stale_running_jobs(db: &DatabaseConnection) {
    // Recover jobs that were abandoned by a crashed process. A short lease
    // avoids stealing a job that another instance is still running.
    let stale_before = Utc::now() - ChronoDuration::minutes(10);
    match form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::Status,
            Expr::value("pending"),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            Expr::value(Utc::now()),
        )
        .col_expr(
            form_group_template_applies::Column::NextAttemptAt,
            Expr::value(None::<DateTime<Utc>>),
        )
        .filter(form_group_template_applies::Column::Status.eq("running"))
        .filter(form_group_template_applies::Column::UpdatedAt.lt(stale_before))
        .exec(db)
        .await
    {
        Ok(res) if res.rows_affected > 0 => {
            tracing::warn!(
                rows = res.rows_affected,
                "recovered stale running template apply jobs"
            );
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(error = %e, "could not reset interrupted template apply jobs");
        }
    }
}

pub fn spawn_worker(db: DatabaseConnection) {
    tokio::spawn(async move {
        recover_stale_running_jobs(&db).await;
        let mut ticks: u64 = 0;
        loop {
            ticks = ticks.wrapping_add(1);
            // Re-check stale running leases every ~60s (20 * 3s) so a process
            // that restarts within seconds of crashing still recovers its job
            // once the 10-minute lease expires.
            if ticks.is_multiple_of(20) {
                recover_stale_running_jobs(&db).await;
            }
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

    // Claim atomically against another worker using a microsecond-truncated
    // `started_at` timestamp as a fencing token (matches PostgreSQL timestamptz
    // and SQLite text precision identically).
    let now = Utc::now();
    let claim_started_at = DateTime::from_timestamp_micros(now.timestamp_micros()).unwrap_or(now);
    let claimed = form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::Status,
            Expr::value("running"),
        )
        .col_expr(
            form_group_template_applies::Column::StartedAt,
            Expr::value(Some(claim_started_at)),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            Expr::value(claim_started_at),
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
    let lease_token = job.started_at.unwrap_or(claim_started_at);
    match run_job(db, &job, lease_token).await {
        Ok(processed) => mark_completed(db, &job, lease_token, processed).await,
        Err(JobError::LeaseLost) => {
            tracing::warn!(job = %job.id, "template apply job lease lost; aborting without updating status");
            Ok(())
        }
        Err(JobError::Permanent(err)) => mark_failed(db, &job, lease_token, &err, false).await,
        Err(JobError::Retryable(err)) => mark_failed(db, &job, lease_token, &err, true).await,
    }
}

async fn mark_completed(
    db: &DatabaseConnection,
    job: &form_group_template_applies::Model,
    lease_token: DateTime<Utc>,
    processed: i64,
) -> Result<(), String> {
    let now = Utc::now();
    let final_total = processed.max(job.forms_total);
    let res = form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::Status,
            Expr::value("completed"),
        )
        .col_expr(
            form_group_template_applies::Column::Error,
            Expr::value(None::<String>),
        )
        .col_expr(
            form_group_template_applies::Column::FormsTotal,
            Expr::value(final_total),
        )
        .col_expr(
            form_group_template_applies::Column::FormsDone,
            Expr::value(final_total),
        )
        .col_expr(
            form_group_template_applies::Column::FinishedAt,
            Expr::value(Some(now)),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            Expr::value(now),
        )
        .filter(form_group_template_applies::Column::Id.eq(job.id.clone()))
        .filter(form_group_template_applies::Column::Status.eq("running"))
        .filter(form_group_template_applies::Column::StartedAt.eq(Some(lease_token)))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    if res.rows_affected > 0 {
        tracing::info!(job = %job.id, forms = final_total, "template apply job completed");
    }
    Ok(())
}

async fn mark_failed(
    db: &DatabaseConnection,
    job: &form_group_template_applies::Model,
    lease_token: DateTime<Utc>,
    error: &str,
    allow_retry: bool,
) -> Result<(), String> {
    let now = Utc::now();
    let error: String = error.chars().take(1000).collect();
    let attempts = job.attempts + 1;
    let retry = allow_retry && attempts < 3;
    let next_attempt = if retry {
        let delay = 30i64 * 2i64.pow((attempts - 1).max(0) as u32);
        Some(now + ChronoDuration::seconds(delay))
    } else {
        None
    };
    let res = form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::Status,
            Expr::value(if retry { "pending" } else { "failed" }),
        )
        .col_expr(
            form_group_template_applies::Column::Attempts,
            Expr::value(attempts),
        )
        .col_expr(
            form_group_template_applies::Column::NextAttemptAt,
            Expr::value(next_attempt),
        )
        .col_expr(
            form_group_template_applies::Column::Error,
            Expr::value(Some(error.clone())),
        )
        .col_expr(
            form_group_template_applies::Column::FinishedAt,
            Expr::value(if retry { None } else { Some(now) }),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            Expr::value(now),
        )
        .filter(form_group_template_applies::Column::Id.eq(job.id.clone()))
        .filter(form_group_template_applies::Column::Status.eq("running"))
        .filter(form_group_template_applies::Column::StartedAt.eq(Some(lease_token)))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    if res.rows_affected == 0 {
        tracing::warn!(job = %job.id, "template apply job lease lost before marking failure");
        return Ok(());
    }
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

fn retry_db_failure(error: impl std::fmt::Display) -> String {
    tracing::warn!(error = %error, "retry template apply job database operation failed");
    "重试任务失败，请稍后重试".to_string()
}

fn worker_db_failure(error: impl std::fmt::Display) -> JobError {
    tracing::warn!(error = %error, "template apply worker database operation failed");
    JobError::Retryable("数据库操作失败，任务将自动重试".to_string())
}

/// Manual retry for a failed job. Resets the backoff and attempts counter.
pub async fn retry_job(
    db: &DatabaseConnection,
    job_id: &str,
) -> Result<form_group_template_applies::Model, String> {
    let tx = db.begin().await.map_err(retry_db_failure)?;
    let Some(job) = form_group_template_applies::Entity::find_by_id(job_id.to_string())
        .one(&tx)
        .await
        .map_err(retry_db_failure)?
    else {
        return Err("任务不存在".to_string());
    };
    if job.status != "failed" {
        return Err("只有失败的任务可以重试".to_string());
    }
    if active_job(&tx, &job.group_id)
        .await
        .map_err(retry_db_failure)?
        .is_some()
    {
        return Err("该表单组已有进行中的模板应用任务".to_string());
    }
    let Some(group) = form_groups::Entity::find_by_id(job.group_id.clone())
        .filter(form_groups::Column::DeletedAt.is_null())
        .one(&tx)
        .await
        .map_err(retry_db_failure)?
    else {
        return Err("表单组不存在".to_string());
    };
    if group.template_version > job.target_version
        || (group.template_version < job.target_version
            && group.template_version != job.from_version)
    {
        return Err(format!(
            "表单组模板版本已变为 v{}，无法重试该历史任务（v{} -> v{}）",
            group.template_version, job.from_version, job.target_version
        ));
    }

    if group.template_version == job.target_version
        && !target_template_matches(&tx, &group.id, job.target_version, &job.template)
            .await
            .map_err(retry_db_failure)?
    {
        return Err(
            "目标版本已由另一个模板发布，无法重试该历史任务；请重新应用当前模板".to_string(),
        );
    }

    let now = Utc::now();
    let updated = form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::Status,
            Expr::value("pending"),
        )
        .col_expr(
            form_group_template_applies::Column::Attempts,
            Expr::value(0),
        )
        .col_expr(
            form_group_template_applies::Column::NextAttemptAt,
            Expr::value(None::<DateTime<Utc>>),
        )
        .col_expr(
            form_group_template_applies::Column::FormsDone,
            Expr::value(0i64),
        )
        .col_expr(
            form_group_template_applies::Column::Error,
            Expr::value(None::<String>),
        )
        .col_expr(
            form_group_template_applies::Column::FinishedAt,
            Expr::value(None::<DateTime<Utc>>),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            Expr::value(now),
        )
        .filter(form_group_template_applies::Column::Id.eq(job_id.to_string()))
        .filter(form_group_template_applies::Column::Status.eq("failed"))
        .exec(&tx)
        .await;
    match updated {
        Ok(res) if res.rows_affected == 0 => {
            return Err("只有失败的任务可以重试".to_string());
        }
        Ok(_) => {}
        Err(e) if is_unique_violation(&e) => {
            return Err("该表单组已有进行中的模板应用任务".to_string());
        }
        Err(e) => return Err(retry_db_failure(e)),
    }
    let refreshed = form_group_template_applies::Entity::find_by_id(job_id.to_string())
        .one(&tx)
        .await
        .map_err(retry_db_failure)?
        .ok_or_else(|| "任务不存在".to_string())?;
    tx.commit().await.map_err(retry_db_failure)?;
    Ok(refreshed)
}

async fn target_template_matches<C: ConnectionTrait>(
    db: &C,
    group_id: &str,
    version: i32,
    expected: &Value,
) -> Result<bool, String> {
    let Some(record) = form_group_template_versions::Entity::find()
        .filter(form_group_template_versions::Column::GroupId.eq(group_id.to_string()))
        .filter(form_group_template_versions::Column::Version.eq(version))
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    Ok(record.template == *expected)
}

async fn load_previous_template(
    db: &DatabaseConnection,
    group: &form_groups::Model,
    from_version: i32,
) -> Result<Option<GroupTemplate>, JobError> {
    if let Some(record) = form_group_template_versions::Entity::find()
        .filter(form_group_template_versions::Column::GroupId.eq(group.id.clone()))
        .filter(form_group_template_versions::Column::Version.eq(from_version))
        .one(db)
        .await
        .map_err(worker_db_failure)?
    {
        return Ok(GroupTemplate::from_value(&record.template).ok());
    }
    if group.template_version == from_version {
        return Ok(GroupTemplate::from_value(&group.template).ok());
    }
    Ok(None)
}

async fn touch_job_lease(
    db: &DatabaseConnection,
    job_id: &str,
    lease_token: DateTime<Utc>,
) -> Result<(), JobError> {
    let result = form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            Expr::value(Utc::now()),
        )
        .filter(form_group_template_applies::Column::Id.eq(job_id.to_string()))
        .filter(form_group_template_applies::Column::Status.eq("running"))
        .filter(form_group_template_applies::Column::StartedAt.eq(Some(lease_token)))
        .exec(db)
        .await
        .map_err(worker_db_failure)?;
    if result.rows_affected == 0 {
        return Err(JobError::LeaseLost);
    }
    Ok(())
}

async fn run_job(
    db: &DatabaseConnection,
    job: &form_group_template_applies::Model,
    lease_token: DateTime<Utc>,
) -> Result<i64, JobError> {
    let group = form_groups::Entity::find_by_id(job.group_id.clone())
        .filter(form_groups::Column::DeletedAt.is_null())
        .one(db)
        .await
        .map_err(worker_db_failure)?
        .ok_or_else(|| JobError::Permanent("表单组不存在".to_string()))?;

    let mut template = GroupTemplate::from_value(&job.template).map_err(JobError::Permanent)?;
    template.validate().map_err(JobError::Permanent)?;

    if group.template_version > job.target_version {
        return Err(JobError::Permanent(format!(
            "表单组模板版本已变为 {}，高于任务目标版本 {}",
            group.template_version, job.target_version
        )));
    }
    if group.template_version < job.target_version && group.template_version != job.from_version {
        return Err(JobError::Permanent(format!(
            "表单组模板版本已变为 {}，与任务起始版本 {} 不一致",
            group.template_version, job.from_version
        )));
    }

    if group.template_version == job.target_version {
        match target_template_matches(db, &group.id, job.target_version, &job.template).await {
            Ok(true) => {}
            Ok(false) => {
                return Err(JobError::Permanent(
                    "目标版本已由另一个模板发布，中止本次任务".to_string(),
                ))
            }
            Err(e) => return Err(worker_db_failure(e)),
        }
    }

    let previous_template = load_previous_template(db, &group, job.from_version).await?;

    // Pre-validate every pending form in bounded keyset batches BEFORE
    // publishing the new template version, preventing split-brain partial
    // upgrades when a schema conflict is deterministic.
    if group.template_version < job.target_version {
        let mut last_id: Option<String> = None;
        loop {
            let mut q = forms::Entity::find()
                .filter(forms::Column::GroupId.eq(group.id.clone()))
                .order_by_asc(forms::Column::Id)
                .limit(VALIDATION_BATCH);
            if let Some(after) = &last_id {
                q = q.filter(forms::Column::Id.gt(after.clone()));
            }
            let batch = q.all(db).await.map_err(worker_db_failure)?;
            if batch.is_empty() {
                break;
            }
            last_id = batch.last().map(|f| f.id.clone());
            for form in &batch {
                if form.template_version == Some(job.target_version) {
                    continue;
                }
                if let Err(err) =
                    resolve_schema(&template, Some(&form.schema), previous_template.as_ref())
                {
                    return Err(JobError::Permanent(format!(
                        "表单 {} 无法应用该模板: {err}",
                        form.slug
                    )));
                }
            }
            touch_job_lease(db, &job.id, lease_token).await?;
            if (batch.len() as u64) < VALIDATION_BATCH {
                break;
            }
        }

        publish_version(
            db,
            &group,
            &template,
            job.from_version,
            job.target_version,
            &job.created_by,
        )
        .await?;
    }

    let settings_value = template.settings.to_value();
    let mut done = 0i64;
    let mut last_id: Option<String> = None;
    loop {
        touch_job_lease(db, &job.id, lease_token).await?;
        let mut q = forms::Entity::find()
            .filter(forms::Column::GroupId.eq(group.id.clone()))
            .order_by_asc(forms::Column::Id)
            .limit(PROGRESS_BATCH);
        if let Some(after) = &last_id {
            q = q.filter(forms::Column::Id.gt(after.clone()));
        }
        let chunk = q.all(db).await.map_err(worker_db_failure)?;
        if chunk.is_empty() {
            break;
        }
        last_id = chunk.last().map(|f| f.id.clone());

        let tx = db.begin().await.map_err(worker_db_failure)?;
        let mut unchanged_ids = Vec::new();
        for form in &chunk {
            if form.template_version == Some(job.target_version) {
                done += 1;
                continue;
            }
            let (schema_value, _) =
                resolve_schema(&template, Some(&form.schema), previous_template.as_ref()).map_err(
                    |err| JobError::Permanent(format!("表单 {} 无法应用该模板: {err}", form.slug)),
                )?;
            if form.schema == schema_value && form.settings == settings_value {
                unchanged_ids.push(form.id.clone());
            } else {
                let mut active: forms::ActiveModel = form.clone().into();
                active.schema = Set(schema_value);
                active.settings = Set(settings_value.clone());
                active.template_version = Set(Some(job.target_version));
                active.updated_at = Set(Utc::now());
                active.update(&tx).await.map_err(worker_db_failure)?;
            }
            done += 1;
        }
        if !unchanged_ids.is_empty() {
            forms::Entity::update_many()
                .col_expr(
                    forms::Column::TemplateVersion,
                    Expr::value(Some(job.target_version)),
                )
                .filter(forms::Column::Id.is_in(unchanged_ids))
                .exec(&tx)
                .await
                .map_err(worker_db_failure)?;
        }
        tx.commit().await.map_err(worker_db_failure)?;
        update_progress(db, &job.id, lease_token, done, job.forms_total).await?;

        if (chunk.len() as u64) < PROGRESS_BATCH {
            break;
        }
    }
    let remaining = forms::Entity::find()
        .filter(forms::Column::GroupId.eq(group.id.clone()))
        .filter(
            Condition::any()
                .add(forms::Column::TemplateVersion.is_null())
                .add(forms::Column::TemplateVersion.ne(Some(job.target_version))),
        )
        .count(db)
        .await
        .map_err(worker_db_failure)?;
    if remaining > 0 {
        return Err(JobError::Retryable(format!(
            "仍有 {remaining} 个表单未应用目标版本，任务将重试"
        )));
    }

    Ok(done)
}

async fn publish_version(
    db: &DatabaseConnection,
    group: &form_groups::Model,
    template: &GroupTemplate,
    from_version: i32,
    version: i32,
    admin_id: &str,
) -> Result<(), JobError> {
    let tx = db.begin().await.map_err(worker_db_failure)?;
    let now = Utc::now();
    let template_json = template.to_value();
    let updated = form_groups::Entity::update_many()
        .col_expr(
            form_groups::Column::Template,
            Expr::value(template_json.clone()),
        )
        .col_expr(form_groups::Column::TemplateVersion, Expr::value(version))
        .col_expr(form_groups::Column::UpdatedAt, Expr::value(now))
        .filter(form_groups::Column::Id.eq(group.id.clone()))
        .filter(form_groups::Column::TemplateVersion.eq(from_version))
        .filter(form_groups::Column::DeletedAt.is_null())
        .exec(&tx)
        .await
        .map_err(worker_db_failure)?;
    if updated.rows_affected == 0 {
        return Err(JobError::Permanent(
            "表单组模板版本已发生变化，中止本次任务".to_string(),
        ));
    }
    form_group_template_versions::Entity::insert(form_group_template_versions::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        group_id: Set(group.id.clone()),
        version: Set(version),
        template: Set(template_json),
        created_by: Set(admin_id.to_string()),
        created_at: Set(now),
    })
    .exec(&tx)
    .await
    .map_err(worker_db_failure)?;
    tx.commit().await.map_err(worker_db_failure)
}

async fn update_progress(
    db: &DatabaseConnection,
    job_id: &str,
    lease_token: DateTime<Utc>,
    done: i64,
    initial_total: i64,
) -> Result<(), JobError> {
    let total = done.max(initial_total);
    let result = form_group_template_applies::Entity::update_many()
        .col_expr(
            form_group_template_applies::Column::FormsTotal,
            Expr::value(total),
        )
        .col_expr(
            form_group_template_applies::Column::FormsDone,
            Expr::value(done),
        )
        .col_expr(
            form_group_template_applies::Column::UpdatedAt,
            Expr::value(Utc::now()),
        )
        .filter(form_group_template_applies::Column::Id.eq(job_id.to_string()))
        .filter(form_group_template_applies::Column::Status.eq("running"))
        .filter(form_group_template_applies::Column::StartedAt.eq(Some(lease_token)))
        .exec(db)
        .await
        .map_err(worker_db_failure)?;
    if result.rows_affected == 0 {
        return Err(JobError::LeaseLost);
    }
    Ok(())
}
