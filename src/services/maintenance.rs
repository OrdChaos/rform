//! Periodic data-retention tasks.
//!
//! Keeps tables that grow with traffic bounded without requiring an external
//! scheduler: expired sessions are always removed, audit logs honour
//! `AUDIT_RETENTION_DAYS` (default 180, `0` disables) and submissions honour
//! `SUBMISSION_RETENTION_DAYS` (default `0` = keep forever).

use std::collections::HashSet;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use sea_orm::{ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect};

use crate::models::{
    admin_api_tokens, audit_logs, email_outbox, form_group_template_applies, hook_jobs, sessions,
    submissions,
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

    // Purge both sent and failed outbox records here as well so disabling
    // EMAIL_ENABLED later does not leave stale email bodies behind forever.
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
            if let Err(e) = email_outbox::Entity::delete_many()
                .filter(email_outbox::Column::SubmissionId.is_in(ids.clone()))
                .exec(db)
                .await
            {
                tracing::warn!(error = %e, "could not purge outbox rows for expired submissions");
            }
            if let Err(e) = hook_jobs::Entity::delete_many()
                .filter(hook_jobs::Column::SubmissionId.is_in(ids.clone()))
                .exec(db)
                .await
            {
                tracing::warn!(error = %e, "could not purge hook jobs for expired submissions");
            }
            match submissions::Entity::delete_many()
                .filter(submissions::Column::Id.is_in(ids))
                .exec(db)
                .await
            {
                Ok(res) => total_deleted += res.rows_affected,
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

    // Completed/failed template-apply jobs are diagnostic records; keep 30 days.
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
