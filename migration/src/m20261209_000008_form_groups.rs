use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum FormGroups {
    Table,
    Id,
    Slug,
    Name,
    Template,
    TemplateVersion,
    CreatedAt,
    UpdatedAt,
    DeletedAt,
}

#[derive(DeriveIden)]
enum FormGroupTemplateVersions {
    Table,
    Id,
    GroupId,
    Version,
    Template,
    CreatedBy,
    CreatedAt,
}

#[derive(DeriveIden)]
enum Forms {
    Table,
    GroupId,
    FormKey,
    TemplateVersion,
    ArchivedAt,
    CreatedAt,
}

#[derive(DeriveIden)]
enum Submissions {
    Table,
    FormId,
    GroupId,
    SubmitterHash,
    StatusUpdatedAt,
    Status,
    CreatedAt,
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
                    .table(FormGroups::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(FormGroups::Id)
                            .string_len(36)
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(FormGroups::Slug).string_len(64).not_null())
                    .col(ColumnDef::new(FormGroups::Name).string_len(200).not_null())
                    .col(ColumnDef::new(FormGroups::Template).json().not_null())
                    .col(
                        ColumnDef::new(FormGroups::TemplateVersion)
                            .integer()
                            .not_null()
                            .default(1),
                    )
                    .col(
                        ColumnDef::new(FormGroups::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroups::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroups::DeletedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_form_groups_slug")
                    .table(FormGroups::Table)
                    .col(FormGroups::Slug)
                    .unique()
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(FormGroupTemplateVersions::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(FormGroupTemplateVersions::Id)
                            .string_len(36)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateVersions::GroupId)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateVersions::Version)
                            .integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateVersions::Template)
                            .json()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateVersions::CreatedBy)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(FormGroupTemplateVersions::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_form_group_template_versions_group_version")
                    .table(FormGroupTemplateVersions::Table)
                    .col(FormGroupTemplateVersions::GroupId)
                    .col(FormGroupTemplateVersions::Version)
                    .unique()
                    .to_owned(),
            )
            .await?;

        // SQLite only supports one ADD COLUMN per ALTER TABLE, so add one at a time.
        for column in [
            ColumnDef::new(Forms::GroupId)
                .string_len(36)
                .null()
                .to_owned(),
            ColumnDef::new(Forms::FormKey)
                .string_len(128)
                .null()
                .to_owned(),
            ColumnDef::new(Forms::TemplateVersion)
                .integer()
                .null()
                .to_owned(),
            ColumnDef::new(Forms::ArchivedAt)
                .timestamp_with_time_zone()
                .null()
                .to_owned(),
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Forms::Table)
                        .add_column(column)
                        .to_owned(),
                )
                .await?;
        }

        manager
            .create_index(
                Index::create()
                    .name("idx_forms_group_form_key")
                    .table(Forms::Table)
                    .col(Forms::GroupId)
                    .col(Forms::FormKey)
                    .unique()
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_forms_group_created")
                    .table(Forms::Table)
                    .col(Forms::GroupId)
                    .col(Forms::CreatedAt)
                    .to_owned(),
            )
            .await?;

        for column in [
            ColumnDef::new(Submissions::GroupId)
                .string_len(36)
                .null()
                .to_owned(),
            ColumnDef::new(Submissions::SubmitterHash)
                .string_len(64)
                .null()
                .to_owned(),
            ColumnDef::new(Submissions::StatusUpdatedAt)
                .timestamp_with_time_zone()
                .null()
                .to_owned(),
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Submissions::Table)
                        .add_column(column)
                        .to_owned(),
                )
                .await?;
        }

        manager
            .create_index(
                Index::create()
                    .name("idx_submissions_group_status_created")
                    .table(Submissions::Table)
                    .col(Submissions::GroupId)
                    .col(Submissions::Status)
                    .col(Submissions::CreatedAt)
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_submissions_form_submitter_created")
                    .table(Submissions::Table)
                    .col(Submissions::FormId)
                    .col(Submissions::SubmitterHash)
                    .col(Submissions::CreatedAt)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for index in [
            "idx_submissions_form_submitter_created",
            "idx_submissions_group_status_created",
            "idx_forms_group_created",
            "idx_forms_group_form_key",
            "idx_form_group_template_versions_group_version",
            "idx_form_groups_slug",
        ] {
            manager
                .drop_index(Index::drop().name(index).to_owned())
                .await?;
        }

        for col in [
            Submissions::StatusUpdatedAt,
            Submissions::SubmitterHash,
            Submissions::GroupId,
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Submissions::Table)
                        .drop_column(col)
                        .to_owned(),
                )
                .await?;
        }
        for col in [
            Forms::ArchivedAt,
            Forms::TemplateVersion,
            Forms::FormKey,
            Forms::GroupId,
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(Forms::Table)
                        .drop_column(col)
                        .to_owned(),
                )
                .await?;
        }

        manager
            .drop_table(
                Table::drop()
                    .table(FormGroupTemplateVersions::Table)
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(FormGroups::Table).to_owned())
            .await?;

        Ok(())
    }
}
