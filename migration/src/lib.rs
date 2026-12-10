#![allow(elided_lifetimes_in_paths)]
#![allow(clippy::wildcard_imports)]

pub use sea_orm_migration::prelude::*;

mod m20261207_000001_init;
mod m20261207_000002_audit;
mod m20261207_000003_email_outbox;
mod m20261207_000004_email_html;
mod m20261208_000005_submission_hooks;
mod m20261208_000006_admin_api_tokens;
mod m20261209_000007_retention;
mod m20261209_000008_form_groups;
mod m20261209_000009_form_group_apply_jobs;
mod m20261209_000010_apply_job_retry;
mod m20261209_000011_group_inbox_indexes;
mod m20261209_000012_form_counters;
mod m20261209_000013_active_apply_job_unique;
mod m20261209_000014_form_group_apply_index;
mod m20261209_000015_audit_indexes;
mod m20261210_000016_webhooks_and_lifecycle;
mod m20261210_000017_pre_hooks_and_auth;
mod m20261210_000018_unify_admin_tokens;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261207_000001_init::Migration),
            Box::new(m20261207_000002_audit::Migration),
            Box::new(m20261207_000003_email_outbox::Migration),
            Box::new(m20261207_000004_email_html::Migration),
            Box::new(m20261208_000005_submission_hooks::Migration),
            Box::new(m20261208_000006_admin_api_tokens::Migration),
            Box::new(m20261209_000007_retention::Migration),
            Box::new(m20261209_000008_form_groups::Migration),
            Box::new(m20261209_000009_form_group_apply_jobs::Migration),
            Box::new(m20261209_000010_apply_job_retry::Migration),
            Box::new(m20261209_000011_group_inbox_indexes::Migration),
            Box::new(m20261209_000012_form_counters::Migration),
            Box::new(m20261209_000013_active_apply_job_unique::Migration),
            Box::new(m20261209_000014_form_group_apply_index::Migration),
            Box::new(m20261209_000015_audit_indexes::Migration),
            Box::new(m20261210_000016_webhooks_and_lifecycle::Migration),
            Box::new(m20261210_000017_pre_hooks_and_auth::Migration),
            Box::new(m20261210_000018_unify_admin_tokens::Migration),
        ]
    }
}
