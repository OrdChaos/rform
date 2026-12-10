//! Denormalized per-form submission counters.
//!
//! Counters are an optimization for list/inbox screens; the source of truth is
//! always the `submissions` table. A periodic reconciliation repairs drift.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{
    sea_query::{CaseStatement, Expr, ExprTrait},
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, FromQueryResult, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
};

use crate::models::{forms, submissions};

const RECONCILE_TICK: Duration = Duration::from_secs(6 * 60 * 60);
const RECONCILE_BATCH: u64 = 200;

#[derive(FromQueryResult)]
struct MaxCreatedAt {
    max_created_at: Option<DateTime<Utc>>,
}

#[derive(FromQueryResult)]
struct BatchAggregateRow {
    form_id: String,
    total_count: i64,
    pending_count: i64,
    max_created_at: Option<DateTime<Utc>>,
}

fn reconcile_hours() -> u64 {
    std::env::var("FORM_COUNTER_RECONCILE_HOURS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(24)
}

/// Backend-agnostic `CASE WHEN col + delta < 0 THEN 0 ELSE col + delta END`.
///
/// Using `CaseStatement` instead of `Expr::cust_with_values("... ? ...")`
/// guarantees valid placeholders on both SQLite (`?`) and PostgreSQL (`$N`).
fn clamped_add_expr(col: forms::Column, delta: i64) -> Expr {
    Expr::Case(Box::new(
        CaseStatement::new()
            .case(Expr::col(col).add(delta).lt(0), 0i64)
            .finally(Expr::col(col).add(delta)),
    ))
}

/// Backend-agnostic monotonic `last_submission_at` update so concurrent
/// submissions never roll the timestamp backward.
fn monotonic_last_submission_expr(created_at: DateTime<Utc>) -> Expr {
    Expr::Case(Box::new(
        CaseStatement::new()
            .case(
                Expr::col(forms::Column::LastSubmissionAt)
                    .is_null()
                    .or(Expr::col(forms::Column::LastSubmissionAt).lt(created_at)),
                Expr::value(Some(created_at)),
            )
            .finally(Expr::col(forms::Column::LastSubmissionAt)),
    ))
}

/// Called right after a successful submission insert.
pub async fn on_submission_created<C: ConnectionTrait>(
    db: &C,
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
            monotonic_last_submission_expr(created_at),
        )
        .filter(forms::Column::Id.eq(form_id.to_string()))
        .exec(db)
        .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, form = form_id, "could not update form submission counters");
    }
}

/// Adjust the unread/new counter without touching the total count.
pub async fn adjust_pending<C: ConnectionTrait>(db: &C, form_id: &str, delta: i64) {
    if delta == 0 {
        return;
    }
    let result = forms::Entity::update_many()
        .col_expr(
            forms::Column::PendingCount,
            clamped_add_expr(forms::Column::PendingCount, delta),
        )
        .filter(forms::Column::Id.eq(form_id.to_string()))
        .exec(db)
        .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, form = form_id, "could not adjust pending counter");
    }
}

/// Remove one submission from the counters (soft delete or purge of live row),
/// clamping both counters at zero.
pub async fn on_submission_deleted<C: ConnectionTrait>(db: &C, form_id: &str, was_pending: bool) {
    let pending_delta = -i64::from(was_pending);
    adjust_counts(db, form_id, -1, pending_delta).await;
}

/// Restore one soft-deleted submission back into the live counters.
pub async fn on_submission_restored<C: ConnectionTrait>(db: &C, form_id: &str, is_pending: bool) {
    let pending_delta = i64::from(is_pending);
    adjust_counts(db, form_id, 1, pending_delta).await;
}

/// Adjust both counters atomically, clamping at zero.
pub async fn adjust_counts<C: ConnectionTrait>(
    db: &C,
    form_id: &str,
    total_delta: i64,
    pending_delta: i64,
) {
    if total_delta == 0 && pending_delta == 0 {
        return;
    }
    let mut query = forms::Entity::update_many();
    if total_delta != 0 {
        query = query.col_expr(
            forms::Column::SubmissionCount,
            clamped_add_expr(forms::Column::SubmissionCount, total_delta),
        );
    }
    if pending_delta != 0 {
        query = query.col_expr(
            forms::Column::PendingCount,
            clamped_add_expr(forms::Column::PendingCount, pending_delta),
        );
    }
    let result = query
        .filter(forms::Column::Id.eq(form_id.to_string()))
        .exec(db)
        .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, form = form_id, "could not adjust form counters");
    }
}

/// Recompute one form from live (non-deleted) `submissions`.
pub async fn recompute<C: ConnectionTrait>(db: &C, form_id: &str) -> Result<(), String> {
    let total = submissions::Entity::find()
        .filter(submissions::Column::FormId.eq(form_id.to_string()))
        .filter(submissions::Column::DeletedAt.is_null())
        .count(db)
        .await
        .map_err(|e| e.to_string())?;
    let pending = submissions::Entity::find()
        .filter(submissions::Column::FormId.eq(form_id.to_string()))
        .filter(submissions::Column::DeletedAt.is_null())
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
        .filter(submissions::Column::DeletedAt.is_null())
        .into_model::<MaxCreatedAt>()
        .one(db)
        .await
        .map_err(|e| e.to_string())?
        .and_then(|row| row.max_created_at);
    forms::Entity::update_many()
        .col_expr(forms::Column::SubmissionCount, Expr::value(total as i64))
        .col_expr(forms::Column::PendingCount, Expr::value(pending as i64))
        .col_expr(forms::Column::LastSubmissionAt, Expr::value(last))
        .filter(forms::Column::Id.eq(form_id.to_string()))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Full reconciliation in small keyset batches so SQLite never holds a long
/// table-wide write lock while scanning `submissions`.
pub async fn reconcile_all(db: &DatabaseConnection) -> Result<u64, String> {
    let mut updated = 0u64;
    let mut last_id: Option<String> = None;

    loop {
        let mut q = forms::Entity::find()
            .select_only()
            .column(forms::Column::Id)
            .order_by_asc(forms::Column::Id)
            .limit(RECONCILE_BATCH);
        if let Some(after) = &last_id {
            q = q.filter(forms::Column::Id.gt(after.clone()));
        }
        let batch_ids: Vec<String> = q
            .into_tuple::<String>()
            .all(db)
            .await
            .map_err(|e| e.to_string())?;
        if batch_ids.is_empty() {
            break;
        }
        last_id = batch_ids.last().cloned();

        let tx = db.begin().await.map_err(|e| e.to_string())?;
        let pending_case = Expr::Case(Box::new(
            CaseStatement::new()
                .case(Expr::col(submissions::Column::Status).eq("new"), 1i64)
                .finally(0i64),
        ));
        let aggregates: HashMap<String, (i64, i64, Option<DateTime<Utc>>)> =
            submissions::Entity::find()
                .select_only()
                .column(submissions::Column::FormId)
                .column_as(Expr::col(submissions::Column::Id).count(), "total_count")
                .column_as(pending_case.sum().cast_as("bigint"), "pending_count")
                .column_as(
                    Expr::col(submissions::Column::CreatedAt).max(),
                    "max_created_at",
                )
                .filter(submissions::Column::FormId.is_in(batch_ids.clone()))
                .filter(submissions::Column::DeletedAt.is_null())
                .group_by(submissions::Column::FormId)
                .into_model::<BatchAggregateRow>()
                .all(&tx)
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|row| {
                    (
                        row.form_id,
                        (
                            std::cmp::max(row.total_count, 0),
                            std::cmp::max(row.pending_count, 0),
                            row.max_created_at,
                        ),
                    )
                })
                .collect();

        for form_id in &batch_ids {
            let (total, pending, last) = aggregates.get(form_id).copied().unwrap_or((0, 0, None));
            forms::Entity::update_many()
                .col_expr(forms::Column::SubmissionCount, Expr::value(total))
                .col_expr(forms::Column::PendingCount, Expr::value(pending))
                .col_expr(forms::Column::LastSubmissionAt, Expr::value(last))
                .filter(forms::Column::Id.eq(form_id.clone()))
                .exec(&tx)
                .await
                .map_err(|e| e.to_string())?;
            updated += 1;
        }
        tx.commit().await.map_err(|e| e.to_string())?;

        if (batch_ids.len() as u64) < RECONCILE_BATCH {
            break;
        }
    }

    Ok(updated)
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

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::sea_query::{PostgresQueryBuilder, Query, SqliteQueryBuilder};

    #[test]
    fn clamped_add_generates_valid_sql_for_sqlite_and_postgres() {
        let mut stmt = Query::update();
        stmt.table(forms::Entity)
            .value(
                forms::Column::PendingCount,
                clamped_add_expr(forms::Column::PendingCount, -1),
            )
            .value(
                forms::Column::SubmissionCount,
                clamped_add_expr(forms::Column::SubmissionCount, -1),
            )
            .and_where(Expr::col(forms::Column::Id).eq("f1"));

        let (pg_sql, pg_vals) = stmt.build(PostgresQueryBuilder);
        assert!(
            !pg_sql.contains('?'),
            "Postgres SQL must not contain literal '?': {pg_sql}"
        );
        assert!(pg_sql.contains("$1"), "Expected Postgres $1: {pg_sql}");
        assert_eq!(pg_vals.0.len(), 9);

        let (sqlite_sql, sqlite_vals) = stmt.build(SqliteQueryBuilder);
        assert!(sqlite_sql.contains("CASE WHEN"), "{sqlite_sql}");
        assert_eq!(sqlite_vals.0.len(), 9);
    }

    #[test]
    fn monotonic_last_submission_generates_valid_sql_for_postgres() {
        let now = Utc::now();
        let mut stmt = Query::update();
        stmt.table(forms::Entity)
            .value(
                forms::Column::LastSubmissionAt,
                monotonic_last_submission_expr(now),
            )
            .and_where(Expr::col(forms::Column::Id).eq("f1"));

        let (pg_sql, _) = stmt.build(PostgresQueryBuilder);
        assert!(!pg_sql.contains('?'), "{pg_sql}");
        assert!(pg_sql.contains("CASE WHEN"), "{pg_sql}");
    }
}

#[cfg(test)]
mod aggregate_tests {
    use super::*;
    use sea_orm::sea_query::{PostgresQueryBuilder, Query};

    #[test]
    fn pending_sum_is_cast_to_bigint_for_postgres_decoding() {
        let pending_case = Expr::Case(Box::new(
            CaseStatement::new()
                .case(Expr::col(submissions::Column::Status).eq("new"), 1i64)
                .finally(0i64),
        ));
        let mut stmt = Query::select();
        stmt.expr_as(pending_case.sum().cast_as("bigint"), "pending_count")
            .from(submissions::Entity);
        let (sql, _) = stmt.build(PostgresQueryBuilder);
        assert!(
            sql.to_ascii_uppercase().contains("CAST"),
            "expected explicit bigint cast: {sql}"
        );
    }
}
