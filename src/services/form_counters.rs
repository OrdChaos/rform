//! Denormalized per-form submission counters.
//!
//! Counters are an optimization for list/inbox screens; the source of truth is
//! always the `submissions` table. A periodic reconciliation repairs drift.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{
    sea_query::{Expr, ExprTrait},
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, FromQueryResult, PaginatorTrait,
    QueryFilter, QuerySelect,
};

use crate::models::{forms, submissions};

const RECONCILE_TICK: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(FromQueryResult)]
struct MaxCreatedAt {
    max_created_at: Option<DateTime<Utc>>,
}

fn reconcile_hours() -> u64 {
    std::env::var("FORM_COUNTER_RECONCILE_HOURS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(24)
}

/// Called right after a successful submission insert.
pub async fn on_submission_created(
    db: &DatabaseConnection,
    form_id: &str,
    pending: bool,
    created_at: DateTime<Utc>,
) {
    let pending_delta = i64::from(pending);
    let result = forms::Entity::update_many()
        .col_expr(
            forms::Column::SubmissionCount,
            Expr::col(forms::Column::SubmissionCount).add(1),
        )
        .col_expr(
            forms::Column::PendingCount,
            Expr::col(forms::Column::PendingCount).add(pending_delta),
        )
        .col_expr(
            forms::Column::LastSubmissionAt,
            Expr::value(Some(created_at)),
        )
        .filter(forms::Column::Id.eq(form_id.to_string()))
        .exec(db)
        .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, form = form_id, "could not update form submission counters");
    }
}

/// Adjust the unread/new counter without touching the total count.
pub async fn adjust_pending(db: &DatabaseConnection, form_id: &str, delta: i64) {
    if delta == 0 {
        return;
    }
    let result = forms::Entity::update_many()
        .col_expr(
            forms::Column::PendingCount,
            Expr::cust_with_values(
                "CASE WHEN pending_count + ? < 0 THEN 0 ELSE pending_count + ? END",
                [delta, delta],
            ),
        )
        .filter(forms::Column::Id.eq(form_id.to_string()))
        .exec(db)
        .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, form = form_id, "could not adjust pending counter");
    }
}

/// Remove one submission from the counters (admin hard delete).
pub async fn on_submission_deleted(db: &DatabaseConnection, form_id: &str, was_pending: bool) {
    let pending_delta = -i64::from(was_pending);
    let result = forms::Entity::update_many()
        .col_expr(
            forms::Column::SubmissionCount,
            Expr::col(forms::Column::SubmissionCount).add(-1),
        )
        .col_expr(
            forms::Column::PendingCount,
            Expr::cust_with_values(
                "CASE WHEN pending_count + ? < 0 THEN 0 ELSE pending_count + ? END",
                [pending_delta, pending_delta],
            ),
        )
        .filter(forms::Column::Id.eq(form_id.to_string()))
        .exec(db)
        .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, form = form_id, "could not decrement form counters");
    }
}

/// Recompute one form from `submissions`.
pub async fn recompute(db: &DatabaseConnection, form_id: &str) -> Result<(), String> {
    let total = submissions::Entity::find()
        .filter(submissions::Column::FormId.eq(form_id.to_string()))
        .count(db)
        .await
        .map_err(|e| e.to_string())?;
    let pending = submissions::Entity::find()
        .filter(submissions::Column::FormId.eq(form_id.to_string()))
        .filter(submissions::Column::Status.eq("new"))
        .count(db)
        .await
        .map_err(|e| e.to_string())?;
    let last = submissions::Entity::find()
        .select_only()
        .column_as(
            Expr::col(submissions::Column::CreatedAt).max(),
            "max_created_at",
        )
        .filter(submissions::Column::FormId.eq(form_id.to_string()))
        .into_model::<MaxCreatedAt>()
        .one(db)
        .await
        .map_err(|e| e.to_string())?
        .and_then(|row| row.max_created_at);
    forms::Entity::update_many()
        .col_expr(
            forms::Column::SubmissionCount,
            sea_orm::sea_query::Expr::value(total as i64),
        )
        .col_expr(
            forms::Column::PendingCount,
            sea_orm::sea_query::Expr::value(pending as i64),
        )
        .col_expr(
            forms::Column::LastSubmissionAt,
            sea_orm::sea_query::Expr::value(last),
        )
        .filter(forms::Column::Id.eq(form_id.to_string()))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Full reconciliation in one statement; used by the periodic worker.
pub async fn reconcile_all(db: &DatabaseConnection) -> Result<u64, String> {
    db.execute_unprepared(
        "UPDATE forms SET \
         submission_count = (SELECT COUNT(*) FROM submissions WHERE submissions.form_id = forms.id), \
         pending_count = (SELECT COUNT(*) FROM submissions WHERE submissions.form_id = forms.id AND submissions.status = 'new'), \
         last_submission_at = (SELECT MAX(created_at) FROM submissions WHERE submissions.form_id = forms.id)",
    )
    .await
    .map(|res| res.rows_affected())
    .map_err(|e| e.to_string())
}

pub fn spawn_reconciler(db: DatabaseConnection) {
    let hours = reconcile_hours();
    if hours == 0 {
        tracing::info!("form counter reconciliation disabled");
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(RECONCILE_TICK).await;
        loop {
            match reconcile_all(&db).await {
                Ok(rows) => tracing::info!(rows, "reconciled form counters"),
                Err(e) => tracing::warn!(error = %e, "form counter reconciliation failed"),
            }
            tokio::time::sleep(Duration::from_secs(hours * 3600)).await;
        }
    });
}

/// Recompute counters for the forms affected by a retention purge.
pub async fn recompute_forms(db: &DatabaseConnection, form_ids: &[String]) {
    for form_id in form_ids {
        if let Err(e) = recompute(db, form_id).await {
            tracing::warn!(error = %e, form = %form_id, "could not recompute form counters");
        }
    }
}

/// Adjust both counters atomically, clamping at zero.
pub async fn adjust_counts(
    db: &DatabaseConnection,
    form_id: &str,
    total_delta: i64,
    pending_delta: i64,
) {
    if total_delta == 0 && pending_delta == 0 {
        return;
    }
    let result = forms::Entity::update_many()
        .col_expr(
            forms::Column::SubmissionCount,
            Expr::cust_with_values(
                "CASE WHEN submission_count + ? < 0 THEN 0 ELSE submission_count + ? END",
                [total_delta, total_delta],
            ),
        )
        .col_expr(
            forms::Column::PendingCount,
            Expr::cust_with_values(
                "CASE WHEN pending_count + ? < 0 THEN 0 ELSE pending_count + ? END",
                [pending_delta, pending_delta],
            ),
        )
        .filter(forms::Column::Id.eq(form_id.to_string()))
        .exec(db)
        .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, form = form_id, "could not adjust form counters");
    }
}
