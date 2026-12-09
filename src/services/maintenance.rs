//! Periodic data-retention tasks.
//!
//! Keeps tables that grow with traffic bounded without requiring an external
//! scheduler: expired sessions are always removed, audit logs honour
//! `AUDIT_RETENTION_DAYS` (default 180, `0` disables) and submissions honour
//! `SUBMISSION_RETENTION_DAYS` (default `0` = keep forever).

use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QuerySelect, QueryTrait};

use crate::models::{
    audit_logs, email_outbox, form_group_template_applies, hook_jobs, sessions, submissions,
};
use crate::services::form_counters;

const TICK: Duration = Duration::from_secs(600);
const FIRST_RUN_DELAY: Duration = Duration::from_secs(45);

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

    let submission_days = retention_days("SUBMISSION_RETENTION_DAYS", 0);
    if submission_days > 0 {
        let cutoff = now - ChronoDuration::days(submission_days);
        let affected_forms: Vec<String> = submissions::Entity::find()
            .select_only()
            .column(submissions::Column::FormId)
            .filter(submissions::Column::CreatedAt.lt(cutoff))
            .distinct()
            .into_tuple::<String>()
            .all(db)
            .await
            .unwrap_or_default();
        let expired_ids = submissions::Entity::find()
            .select_only()
            .column(submissions::Column::Id)
            .filter(submissions::Column::CreatedAt.lt(cutoff))
            .into_query();
        if let Err(e) = email_outbox::Entity::delete_many()
            .filter(email_outbox::Column::SubmissionId.in_subquery(expired_ids.clone()))
            .exec(db)
            .await
        {
            tracing::warn!(error = %e, "could not purge outbox rows for expired submissions");
        }
        if let Err(e) = hook_jobs::Entity::delete_many()
            .filter(hook_jobs::Column::SubmissionId.in_subquery(expired_ids.clone()))
            .exec(db)
            .await
        {
            tracing::warn!(error = %e, "could not purge hook jobs for expired submissions");
        }
        match submissions::Entity::delete_many()
            .filter(submissions::Column::CreatedAt.lt(cutoff))
            .exec(db)
            .await
        {
            Ok(res) if res.rows_affected > 0 => {
                tracing::info!(
                    rows = res.rows_affected,
                    days = submission_days,
                    "purged expired submissions"
                );
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "could not purge expired submissions"),
        }
        form_counters::recompute_forms(db, &affected_forms).await;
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
