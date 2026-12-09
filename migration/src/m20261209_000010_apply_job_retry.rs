use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum FormGroupTemplateApplies {
    Table,
    Attempts,
    NextAttemptAt,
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
                    .table(FormGroupTemplateApplies::Table)
                    .add_column(
                        ColumnDef::new(FormGroupTemplateApplies::Attempts)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(FormGroupTemplateApplies::Table)
                    .add_column(
                        ColumnDef::new(FormGroupTemplateApplies::NextAttemptAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(FormGroupTemplateApplies::Table)
                    .drop_column(FormGroupTemplateApplies::NextAttemptAt)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(FormGroupTemplateApplies::Table)
                    .drop_column(FormGroupTemplateApplies::Attempts)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
