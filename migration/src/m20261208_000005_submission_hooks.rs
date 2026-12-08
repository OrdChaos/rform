use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Submissions {
    Table,
    HookStatus,
}

#[derive(DeriveIden)]
enum HookJobs {
    Table,
    Id,
    FormId,
    SubmissionId,
    HookId,
    HookType,
    Status,
    Attempts,
    LastError,
    Result,
    NextAttemptAt,
    CreatedAt,
    UpdatedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Submissions::Table)
                    .add_column(
                        ColumnDef::new(Submissions::HookStatus)
                            .string_len(32)
                            .not_null()
                            .default("none"),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(HookJobs::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(HookJobs::Id)
                            .string_len(36)
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(HookJobs::FormId).string_len(36).not_null())
                    .col(
                        ColumnDef::new(HookJobs::SubmissionId)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(ColumnDef::new(HookJobs::HookId).string_len(64).not_null())
                    .col(ColumnDef::new(HookJobs::HookType).string_len(64).not_null())
                    .col(
                        ColumnDef::new(HookJobs::Status)
                            .string_len(32)
                            .not_null()
                            .default("pending"),
                    )
                    .col(
                        ColumnDef::new(HookJobs::Attempts)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(ColumnDef::new(HookJobs::LastError).text().null())
                    .col(ColumnDef::new(HookJobs::Result).json().null())
                    .col(
                        ColumnDef::new(HookJobs::NextAttemptAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(HookJobs::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(HookJobs::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_hook_jobs_due")
                    .table(HookJobs::Table)
                    .col(HookJobs::Status)
                    .col(HookJobs::NextAttemptAt)
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_hook_jobs_submission")
                    .table(HookJobs::Table)
                    .col(HookJobs::SubmissionId)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(HookJobs::Table).to_owned())
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Submissions::Table)
                    .drop_column(Submissions::HookStatus)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
