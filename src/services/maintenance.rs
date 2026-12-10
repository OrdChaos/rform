//! Periodic data-retention and soft-delete purge tasks.
//!
//! Keeps tables that grow with traffic bounded without requiring an external
//! scheduler:
//! - expired sessions are always removed
//! - audit logs honour `AUDIT_RETENTION_DAYS` (default 180, `0` disables)
//! - email outbox honours `OUTBOX_RETENTION_DAYS` (default 30, `0` disables)
//! - soft-deleted submissions honour `DELETED_SUBMISSION_GRACE_DAYS` (default 30, `0` disables)
//! - submissions honour `SUBMISSION_RETENTION_DAYS` (default `0` = keep forever)
//! - webhook deliveries & dispatched events honour `WEBHOOK_DELIVERY_RETENTION_DAYS` (default 30)

use std::collections::HashSet;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use sea_orm::{
    ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect, Set,
};
use uuid::Uuid;

use crate::models::{
    admin_api_tokens, audit_logs, email_outbox, form_group_template_applies, pre_hook_runs,
    sessions, submission_admin_tokens, submission_events, submissions, webhook_deliveries,
};
use crate::services::form_counters;

const TICK: Duration = Duration::from_secs(600);
const FIRST_RUN_DELAY: Duration = Duration::from_secs(45);
const DELETE_BATCH_SIZE: u64 = 500;
const STALE_TOKEN_RETENTION_DAYS: i64 = 90;

fn retention_days(name: &str, default_days: i64) -> i64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(default_days)
}

pub fn spawn_worker(db: DatabaseConnection) {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_RUN_DELAY).await;
        loop {
            run_cleanup(&db).await;
            tokio::time::sleep(TICK).await;
        }
    });
}

/// Physically deletes a batch of submissions and cleans up all dependent records
/// (`email_outbox`, `webhook_deliveries`, `submission_events`).
pub async fn purge_submissions_batch(
    db: &DatabaseConnection,
    ids: &[String],
) -> Result<u64, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    if let Err(e) = email_outbox::Entity::delete_many()
        .filter(email_outbox::Column::SubmissionId.is_in(ids.to_vec()))
        .exec(db)
        .await
    {
        tracing::warn!(error = %e, "could not purge outbox rows for submissions");
    }
    if let Err(e) = webhook_deliveries::Entity::delete_many()
        .filter(webhook_deliveries::Column::SubmissionId.is_in(ids.to_vec()))
        .exec(db)
        .await
    {
        tracing::warn!(error = %e, "could not purge webhook deliveries for submissions");
    }
    if let Err(e) = submission_events::Entity::delete_many()
        .filter(submission_events::Column::SubmissionId.is_in(ids.to_vec()))
        .exec(db)
        .await
    {
        tracing::warn!(error = %e, "could not purge submission events for submissions");
    }
    submissions::Entity::delete_many()
        .filter(submissions::Column::Id.is_in(ids.to_vec()))
        .exec(db)
        .await
        .map(|res| res.rows_affected)
        .map_err(|e| e.to_string())
}

pub async fn run_cleanup(db: &DatabaseConnection) {
    let now = Utc::now();

    match sessions::Entity::delete_many()
        .filter(sessions::Column::ExpiresAt.lt(now))
        .exec(db)
        .await
    {
        Ok(res) if res.rows_affected > 0 => {
            tracing::info!(rows = res.rows_affected, "purged expired sessions");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "could not purge expired sessions"),
    }

    let audit_days = retention_days("AUDIT_RETENTION_DAYS", 180);
    if audit_days > 0 {
        let cutoff = now - ChronoDuration::days(audit_days);
        match audit_logs::Entity::delete_many()
            .filter(audit_logs::Column::CreatedAt.lt(cutoff))
            .exec(db)
            .await
        {
            Ok(res) if res.rows_affected > 0 => {
                tracing::info!(
                    rows = res.rows_affected,
                    days = audit_days,
                    "purged old audit logs"
                );
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "could not purge old audit logs"),
        }
    }

    let outbox_days = retention_days("OUTBOX_RETENTION_DAYS", 30);
    if outbox_days > 0 {
        let cutoff = now - ChronoDuration::days(outbox_days);
        match email_outbox::Entity::delete_many()
            .filter(
                Condition::any()
                    .add(
                        Condition::all()
                            .add(email_outbox::Column::Status.eq("sent"))
                            .add(email_outbox::Column::SentAt.lt(cutoff)),
                    )
                    .add(
                        Condition::all()
                            .add(email_outbox::Column::Status.eq("failed"))
                            .add(email_outbox::Column::CreatedAt.lt(cutoff)),
                    ),
            )
            .exec(db)
            .await
        {
            Ok(res) if res.rows_affected > 0 => {
                tracing::info!(
                    rows = res.rows_affected,
                    days = outbox_days,
                    "purged old email outbox rows"
                );
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "could not purge old email outbox rows"),
        }
    }

    let token_cutoff = now - ChronoDuration::days(STALE_TOKEN_RETENTION_DAYS);
    match admin_api_tokens::Entity::delete_many()
        .filter(
            Condition::any()
                .add(admin_api_tokens::Column::RevokedAt.lt(token_cutoff))
                .add(admin_api_tokens::Column::ExpiresAt.lt(token_cutoff)),
        )
        .exec(db)
        .await
    {
        Ok(res) if res.rows_affected > 0 => {
            tracing::info!(rows = res.rows_affected, "purged stale api tokens");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "could not purge stale api tokens"),
    }

    // Purge short-lived submission admin tokens expired or revoked more than 7 days ago
    let sub_token_cutoff = now - ChronoDuration::days(7);
    let _ = submission_admin_tokens::Entity::delete_many()
        .filter(
            Condition::any()
                .add(submission_admin_tokens::Column::RevokedAt.lt(sub_token_cutoff))
                .add(submission_admin_tokens::Column::ExpiresAt.lt(sub_token_cutoff)),
        )
        .exec(db)
        .await;

    // Two-stage deletion phase 2: physically purge soft-deleted submissions
    // whose grace period has elapsed.
    let grace_days = retention_days("DELETED_SUBMISSION_GRACE_DAYS", 30);
    if grace_days > 0 {
        let cutoff = now - ChronoDuration::days(grace_days);
        let mut total_purged = 0u64;
        loop {
            let ids: Vec<String> = match submissions::Entity::find()
                .select_only()
                .column(submissions::Column::Id)
                .filter(submissions::Column::DeletedAt.is_not_null())
                .filter(submissions::Column::DeletedAt.lt(cutoff))
                .limit(DELETE_BATCH_SIZE)
                .into_tuple::<String>()
                .all(db)
                .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!(error = %e, "could not query soft-deleted submissions for purge");
                    break;
                }
            };
            if ids.is_empty() {
                break;
            }
            let batch_len = ids.len() as u64;
            match purge_submissions_batch(db, &ids).await {
                Ok(n) => total_purged += n,
                Err(e) => {
                    tracing::warn!(error = %e, "could not purge soft-deleted submissions");
                    break;
                }
            }
            if batch_len < DELETE_BATCH_SIZE {
                break;
            }
        }
        if total_purged > 0 {
            tracing::info!(
                rows = total_purged,
                grace_days,
                "purged soft-deleted submissions past grace period"
            );
            let _ = audit_logs::Entity::insert(audit_logs::ActiveModel {
                id: Set(Uuid::new_v4().to_string()),
                admin_id: Set("system".to_string()),
                action: Set("purge_deleted".to_string()),
                target_type: Set("submission".to_string()),
                target_id: Set(None),
                detail: Set(Some(format!(
                    "purged={total_purged}, grace_days={grace_days}"
                ))),
                created_at: Set(Utc::now()),
            })
            .exec(db)
            .await;
        }
    }

    let submission_days = retention_days("SUBMISSION_RETENTION_DAYS", 0);
    if submission_days > 0 {
        let cutoff = now - ChronoDuration::days(submission_days);
        let mut affected_forms: HashSet<String> = HashSet::new();
        let mut total_deleted = 0u64;
        loop {
            let batch: Vec<(String, String)> = match submissions::Entity::find()
                .select_only()
                .column(submissions::Column::Id)
                .column(submissions::Column::FormId)
                .filter(submissions::Column::CreatedAt.lt(cutoff))
                .limit(DELETE_BATCH_SIZE)
                .into_tuple::<(String, String)>()
                .all(db)
                .await
            {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!(error = %e, "could not query expired submissions");
                    break;
                }
            };
            if batch.is_empty() {
                break;
            }
            let batch_len = batch.len() as u64;
            let mut ids = Vec::with_capacity(batch.len());
            for (sub_id, form_id) in batch {
                ids.push(sub_id);
                affected_forms.insert(form_id);
            }
            match purge_submissions_batch(db, &ids).await {
                Ok(n) => total_deleted += n,
                Err(e) => {
                    tracing::warn!(error = %e, "could not purge expired submissions");
                    break;
                }
            }
            if batch_len < DELETE_BATCH_SIZE {
                break;
            }
        }
        if total_deleted > 0 {
            tracing::info!(
                rows = total_deleted,
                days = submission_days,
                "purged expired submissions"
            );
        }
        let affected_list: Vec<String> = affected_forms.into_iter().collect();
        form_counters::recompute_forms(db, &affected_list).await;
    }

    // Purge terminal webhook deliveries & old dispatched events
    let delivery_days = retention_days("WEBHOOK_DELIVERY_RETENTION_DAYS", 30);
    if delivery_days > 0 {
        let cutoff = now - ChronoDuration::days(delivery_days);
        let _ = webhook_deliveries::Entity::delete_many()
            .filter(webhook_deliveries::Column::Status.is_not_in(["pending", "running"]))
            .filter(webhook_deliveries::Column::UpdatedAt.lt(cutoff))
            .exec(db)
            .await;
        let _ = submission_events::Entity::delete_many()
            .filter(submission_events::Column::DispatchedAt.is_not_null())
            .filter(submission_events::Column::CreatedAt.lt(cutoff))
            .exec(db)
            .await;
        let _ = pre_hook_runs::Entity::delete_many()
            .filter(pre_hook_runs::Column::CreatedAt.lt(cutoff))
            .exec(db)
            .await;
    }

    let job_cutoff = now - ChronoDuration::days(30);
    match form_group_template_applies::Entity::delete_many()
        .filter(
            form_group_template_applies::Column::Status
                .is_in(["completed", "failed"])
                .to_owned(),
        )
        .filter(form_group_template_applies::Column::UpdatedAt.lt(job_cutoff))
        .exec(db)
        .await
    {
        Ok(res) if res.rows_affected > 0 => {
            tracing::info!(rows = res.rows_affected, "purged old template apply jobs");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "could not purge old template apply jobs"),
    }
}
