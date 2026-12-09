use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let statements = [
            "CREATE INDEX IF NOT EXISTS idx_email_outbox_submission ON email_outbox (submission_id)",
            "CREATE INDEX IF NOT EXISTS idx_email_outbox_created ON email_outbox (created_at)",
            "CREATE INDEX IF NOT EXISTS idx_hook_jobs_updated ON hook_jobs (updated_at)",
            "CREATE INDEX IF NOT EXISTS idx_hook_jobs_status_updated ON hook_jobs (status, updated_at)",
            "CREATE INDEX IF NOT EXISTS idx_forms_group_archived_created ON forms (group_id, archived_at, created_at)",
            "CREATE INDEX IF NOT EXISTS idx_sessions_admin ON sessions (admin_id)",
        ];
        for sql in statements {
            manager.get_connection().execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let statements = [
            "DROP INDEX IF EXISTS idx_sessions_admin",
            "DROP INDEX IF EXISTS idx_forms_group_archived_created",
            "DROP INDEX IF EXISTS idx_hook_jobs_status_updated",
            "DROP INDEX IF EXISTS idx_hook_jobs_updated",
            "DROP INDEX IF EXISTS idx_email_outbox_created",
            "DROP INDEX IF EXISTS idx_email_outbox_submission",
        ];
        for sql in statements {
            manager.get_connection().execute_unprepared(sql).await?;
        }
        Ok(())
    }
}
