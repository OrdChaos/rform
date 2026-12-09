use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Forms {
    Table,
    SubmissionCount,
    PendingCount,
    LastSubmissionAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Forms::Table)
                    .add_column(
                        ColumnDef::new(Forms::SubmissionCount)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Forms::Table)
                    .add_column(
                        ColumnDef::new(Forms::PendingCount)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Forms::Table)
                    .add_column(
                        ColumnDef::new(Forms::LastSubmissionAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .get_connection()
            .execute_unprepared(
                "UPDATE forms SET \
                 submission_count = (SELECT COUNT(*) FROM submissions WHERE submissions.form_id = forms.id), \
                 pending_count = (SELECT COUNT(*) FROM submissions WHERE submissions.form_id = forms.id AND submissions.status = 'new'), \
                 last_submission_at = (SELECT MAX(created_at) FROM submissions WHERE submissions.form_id = forms.id)",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Forms::Table)
                    .drop_column(Forms::LastSubmissionAt)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Forms::Table)
                    .drop_column(Forms::PendingCount)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Forms::Table)
                    .drop_column(Forms::SubmissionCount)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
