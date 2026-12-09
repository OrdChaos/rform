use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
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
