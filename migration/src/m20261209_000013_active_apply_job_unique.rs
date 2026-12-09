use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Older releases did check-then-insert without a unique constraint, so a
        // concurrent double-click could leave several active jobs for one group.
        // Keep the newest active job (created_at, id) and fail the rest before
        // creating the partial unique index. Use an RFC3339 UTC timestamp on
        // SQLite so text comparisons against SeaORM's DateTimeUtc stay accurate.
        let now_expr = match manager.get_database_backend() {
            sea_orm_migration::sea_orm::DatabaseBackend::Sqlite => {
                "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"
            }
            _ => "CURRENT_TIMESTAMP",
        };
        let dedup_sql = format!(
            "UPDATE form_group_template_applies \
             SET status = 'failed', \
                 error = 'superseded by migration 000013 (duplicate active job)', \
                 finished_at = {now_expr}, \
                 updated_at = {now_expr} \
             WHERE status IN ('pending', 'running') \
               AND EXISTS ( \
                   SELECT 1 FROM form_group_template_applies AS newer \
                   WHERE newer.group_id = form_group_template_applies.group_id \
                     AND newer.status IN ('pending', 'running') \
                     AND (newer.created_at > form_group_template_applies.created_at \
                          OR (newer.created_at = form_group_template_applies.created_at \
                              AND newer.id > form_group_template_applies.id)) \
               )"
        );
        manager
            .get_connection()
            .execute_unprepared(&dedup_sql)
            .await?;

        // Enforce at most one active (pending/running) template apply job per group
        // atomically at the database level (supported on both SQLite >= 3.8 and PostgreSQL).
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_form_group_applies_active_group \
                 ON form_group_template_applies (group_id) \
                 WHERE status IN ('pending', 'running')",
            )
            .await?;

        // Narrow partial index so `/api/admin/forms` review counts never scan the whole
        // submissions table.
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE INDEX IF NOT EXISTS idx_submissions_review_form \
                 ON submissions (form_id) \
                 WHERE hook_status IN ('needs_review', 'error')",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP INDEX IF EXISTS idx_submissions_review_form")
            .await?;
        manager
            .get_connection()
            .execute_unprepared("DROP INDEX IF EXISTS idx_form_group_applies_active_group")
            .await?;
        Ok(())
    }
}
