use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum WebhookEndpoints {
    Table,
    Phase,
    Position,
}

#[derive(DeriveIden)]
enum PreHookRuns {
    Table,
    Id,
    FormId,
    SubmissionDraftHash,
    HookId,
    Position,
    Status,
    Error,
    DurationMs,
    CreatedAt,
}

#[derive(DeriveIden)]
enum SubmissionAdminTokens {
    Table,
    Id,
    AdminId,
    Name,
    TokenHash,
    Scopes,
    FormId,
    GroupId,
    ExpiresAt,
    CreatedAt,
    LastUsedAt,
    RevokedAt,
}

#[derive(DeriveIden)]
enum SystemSettings {
    Table,
    Key,
    Value,
    UpdatedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. Add `phase` and `position` to `webhook_endpoints`
        manager
            .alter_table(
                Table::alter()
                    .table(WebhookEndpoints::Table)
                    .add_column(
                        ColumnDef::new(WebhookEndpoints::Phase)
                            .string_len(32)
                            .not_null()
                            .default("event"),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(WebhookEndpoints::Table)
                    .add_column(
                        ColumnDef::new(WebhookEndpoints::Position)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .to_owned(),
            )
            .await?;

        // 2. Create `pre_hook_runs` (execution logs for synchronous pre-hooks;
        //    never stores full draft payload — only `submission_draft_hash`).
        manager
            .create_table(
                Table::create()
                    .table(PreHookRuns::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(PreHookRuns::Id)
                            .string_len(64)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(PreHookRuns::FormId)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(PreHookRuns::SubmissionDraftHash)
                            .string_len(64)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(PreHookRuns::HookId)
                            .string_len(64)
                            .not_null(),
                    )
                    .col(ColumnDef::new(PreHookRuns::Position).integer().not_null())
                    .col(
                        ColumnDef::new(PreHookRuns::Status)
                            .string_len(32)
                            .not_null(),
                    )
                    .col(ColumnDef::new(PreHookRuns::Error).text().null())
                    .col(
                        ColumnDef::new(PreHookRuns::DurationMs)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(PreHookRuns::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        // 3. Create `submission_admin_tokens` (short-lived scoped submission credentials)
        manager
            .create_table(
                Table::create()
                    .table(SubmissionAdminTokens::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::Id)
                            .string_len(36)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::AdminId)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::Name)
                            .string_len(100)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::TokenHash)
                            .string_len(64)
                            .not_null()
                            .unique_key(),
                    )
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::Scopes)
                            .json()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::FormId)
                            .string_len(36)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::GroupId)
                            .string_len(36)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::ExpiresAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::LastUsedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionAdminTokens::RevokedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;

        // 4. Create `system_settings` (persistent admin-managed runtime security toggles)
        manager
            .create_table(
                Table::create()
                    .table(SystemSettings::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(SystemSettings::Key)
                            .string_len(64)
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(SystemSettings::Value).json().not_null())
                    .col(
                        ColumnDef::new(SystemSettings::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        let db = manager.get_connection();
        for sql in [
            "CREATE INDEX IF NOT EXISTS idx_webhook_endpoints_phase_pos ON webhook_endpoints (phase, position, created_at, id)",
            "CREATE INDEX IF NOT EXISTS idx_pre_hook_runs_form_created ON pre_hook_runs (form_id, created_at)",
            "CREATE INDEX IF NOT EXISTS idx_pre_hook_runs_hook_created ON pre_hook_runs (hook_id, created_at)",
            "CREATE INDEX IF NOT EXISTS idx_sub_admin_tokens_admin_created ON submission_admin_tokens (admin_id, created_at)",
            "CREATE INDEX IF NOT EXISTS idx_sub_admin_tokens_expires ON submission_admin_tokens (expires_at)",
        ] {
            db.execute_unprepared(sql).await?;
        }

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for sql in [
            "DROP INDEX IF EXISTS idx_sub_admin_tokens_expires",
            "DROP INDEX IF EXISTS idx_sub_admin_tokens_admin_created",
            "DROP INDEX IF EXISTS idx_pre_hook_runs_hook_created",
            "DROP INDEX IF EXISTS idx_pre_hook_runs_form_created",
            "DROP INDEX IF EXISTS idx_webhook_endpoints_phase_pos",
        ] {
            db.execute_unprepared(sql).await?;
        }
        manager
            .drop_table(
                Table::drop()
                    .table(SystemSettings::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(SubmissionAdminTokens::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(PreHookRuns::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(WebhookEndpoints::Table)
                    .drop_column(WebhookEndpoints::Position)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(WebhookEndpoints::Table)
                    .drop_column(WebhookEndpoints::Phase)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
