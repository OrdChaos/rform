use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum FormGroupTemplateApplies {
    Table,
    Id,
    GroupId,
    FromVersion,
    TargetVersion,
    Template,
    Status,
    FormsTotal,
    FormsDone,
    Error,
    CreatedBy,
    CreatedAt,
    UpdatedAt,
    StartedAt,
    FinishedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(FormGroupTemplateApplies::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::Id)
                            .string_len(36)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::GroupId)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::FromVersion)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::TargetVersion)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::Template)
                            .json()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::Status)
                            .string_len(16)
                            .not_null()
                            .default("pending"),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::FormsTotal)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::FormsDone)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::Error)
                            .text()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::CreatedBy)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::StartedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateApplies::FinishedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_form_group_applies_status_created")
                    .table(FormGroupTemplateApplies::Table)
                    .col(FormGroupTemplateApplies::Status)
                    .col(FormGroupTemplateApplies::CreatedAt)
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_form_group_applies_group")
                    .table(FormGroupTemplateApplies::Table)
                    .col(FormGroupTemplateApplies::GroupId)
                    .col(FormGroupTemplateApplies::CreatedAt)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(FormGroupTemplateApplies::Table)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
