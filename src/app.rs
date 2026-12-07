use async_trait::async_trait;
use loco_rs::{
    app::{AppContext, Hooks},
    boot::{create_app, BootResult, StartMode},
    config::Config,
    controller::AppRoutes,
    environment::Environment,
    prelude::*,
    task::Tasks,
    Result,
};
use migration::Migrator;
use std::path::Path;
use uuid::Uuid;

use crate::controllers;
use crate::models::admins;
use crate::services::auth::hash_password;
use crate::services::email;

pub struct App;

#[async_trait]
impl Hooks for App {
    fn app_name() -> &'static str {
        env!("CARGO_CRATE_NAME")
    }

    fn app_version() -> String {
        format!("{} ({})", env!("CARGO_PKG_VERSION"), "dev")
    }

    async fn boot(
        mode: StartMode,
        environment: &Environment,
        config: Config,
    ) -> Result<BootResult> {
        create_app::<Self, Migrator>(mode, environment, config).await
    }

    fn routes(_ctx: &AppContext) -> AppRoutes {
        AppRoutes::with_default_routes()
            .add_route(controllers::admin::routes())
            .add_route(controllers::public::routes())
    }

    async fn connect_workers(_ctx: &AppContext, _queue: &Queue) -> Result<()> {
        Ok(())
    }

    fn register_tasks(_tasks: &mut Tasks) {}

    async fn truncate(_ctx: &AppContext) -> Result<()> {
        Ok(())
    }

    async fn seed(_ctx: &AppContext, _base: &Path) -> Result<()> {
        Ok(())
    }

    async fn before_run(ctx: &AppContext) -> Result<()> {
        email::spawn_worker(ctx.db.clone());
        let count = admins::Entity::find().count(&ctx.db).await?;
        if count > 0 {
            return Ok(());
        }

        let email = std::env::var("ADMIN_EMAIL").unwrap_or_default();
        let password = std::env::var("ADMIN_PASSWORD").unwrap_or_default();
        if email.trim().is_empty() || password.is_empty() {
            tracing::warn!(
                "No admin exists. Set ADMIN_EMAIL and ADMIN_PASSWORD before first start."
            );
            return Ok(());
        }
        if password.len() < 8 {
            tracing::warn!("ADMIN_PASSWORD must be at least 8 characters");
            return Ok(());
        }

        let password_hash = hash_password(&password)
            .map_err(|e| Error::BadRequest(format!("could not hash admin password: {e}")))?;
        admins::Entity::insert(admins::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            email: Set(email.trim().to_ascii_lowercase()),
            password_hash: Set(password_hash),
            created_at: Set(chrono::Utc::now()),
        })
        .exec(&ctx.db)
        .await?;
        tracing::info!(email = %email.trim(), "created initial admin");
        Ok(())
    }
}
