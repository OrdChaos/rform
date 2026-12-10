use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum AdminApiTokens {
    Table,
    FormId,
    GroupId,
    Origin,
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

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. Extend `admin_api_tokens` with optional form/group scoping and token origin.
        manager
            .alter_table(
                Table::alter()
                    .table(AdminApiTokens::Table)
                    .add_column(ColumnDef::new(AdminApiTokens::FormId).string_len(36).null())
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(AdminApiTokens::Table)
                    .add_column(
                        ColumnDef::new(AdminApiTokens::GroupId)
                            .string_len(36)
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(AdminApiTokens::Table)
                    .add_column(
                        ColumnDef::new(AdminApiTokens::Origin)
                            .string_len(16)
                            .not_null()
                            .default("manual"),
                    )
                    .to_owned(),
            )
            .await?;

        // 2. Migrate any existing rows from `submission_admin_tokens` into `admin_api_tokens`,
        //    then drop the legacy `submission_admin_tokens` table.
        let db = manager.get_connection();
        if manager.has_table("submission_admin_tokens").await? {
            db.execute_unprepared(
                "INSERT INTO admin_api_tokens \
                 (id, admin_id, name, token_hash, scopes, form_id, group_id, origin, expires_at, created_at, last_used_at, revoked_at) \
                 SELECT id, admin_id, name, token_hash, scopes, form_id, group_id, 'manual', expires_at, created_at, last_used_at, revoked_at \
                 FROM submission_admin_tokens \
                 WHERE NOT EXISTS ( \
                     SELECT 1 FROM admin_api_tokens existing \
                     WHERE existing.id = submission_admin_tokens.id \
                        OR existing.token_hash = submission_admin_tokens.token_hash \
                 )",
            )
            .await?;

            for sql in [
                "DROP INDEX IF EXISTS idx_sub_admin_tokens_expires",
                "DROP INDEX IF EXISTS idx_sub_admin_tokens_admin_created",
            ] {
                db.execute_unprepared(sql).await?;
            }
            manager
                .drop_table(
                    Table::drop()
                        .table(SubmissionAdminTokens::Table)
                        .if_exists()
                        .to_owned(),
                )
                .await?;
        }

        // 3. Indexes for unified token lookups and login-origin bulk revocation.
        for sql in [
            "CREATE INDEX IF NOT EXISTS idx_admin_api_tokens_form_id ON admin_api_tokens (form_id)",
            "CREATE INDEX IF NOT EXISTS idx_admin_api_tokens_group_id ON admin_api_tokens (group_id)",
            "CREATE INDEX IF NOT EXISTS idx_admin_api_tokens_admin_origin ON admin_api_tokens (admin_id, origin, revoked_at)",
            "CREATE INDEX IF NOT EXISTS idx_admin_api_tokens_expires ON admin_api_tokens (expires_at)",
        ] {
            db.execute_unprepared(sql).await?;
        }

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for sql in [
            "DROP INDEX IF EXISTS idx_admin_api_tokens_expires",
            "DROP INDEX IF EXISTS idx_admin_api_tokens_admin_origin",
            "DROP INDEX IF EXISTS idx_admin_api_tokens_group_id",
            "DROP INDEX IF EXISTS idx_admin_api_tokens_form_id",
        ] {
            db.execute_unprepared(sql).await?;
        }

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

        manager
            .alter_table(
                Table::alter()
                    .table(AdminApiTokens::Table)
                    .drop_column(AdminApiTokens::Origin)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(AdminApiTokens::Table)
                    .drop_column(AdminApiTokens::GroupId)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(AdminApiTokens::Table)
                    .drop_column(AdminApiTokens::FormId)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }
}
