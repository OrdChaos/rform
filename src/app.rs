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
use crate::services::auth::hash_password_async;
use crate::services::{email, form_counters, form_group_apply, maintenance, secret, webhooks};

const MIN_PASSWORD_LEN: usize = 12;

pub struct App;

fn read_bootstrap_password() -> String {
    secret::read_secret("ADMIN_PASSWORD").unwrap_or_default()
}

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
        mut config: Config,
    ) -> Result<BootResult> {
        let cache_disabled = std::env::var("CACHE_ENABLED")
            .ok()
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "no" | "off"
                )
            })
            .unwrap_or(false);
        let empty_redis_url = std::env::var("REDIS_URL")
            .ok()
            .is_some_and(|v| v.trim().is_empty());
        if cache_disabled || empty_redis_url {
            config.cache = loco_rs::config::CacheConfig::Null;
        }
        // Dynamically allowlist only the configured Cap origin in CSP `connect-src`
        // so the admin login `<cap-widget>` can talk directly to the same public Cap
        // endpoint used by public forms without weakening CSP with wildcards.
        if let Some(cap_origin) = crate::services::cap::public_origin() {
            if let Some(sh) = config.server.middlewares.secure_headers.as_mut() {
                if let Some(overrides) = sh.overrides.as_mut() {
                    if let Some(csp) = overrides.get_mut("Content-Security-Policy") {
                        *csp = crate::services::cap::append_csp_connect_src(csp, &cap_origin);
                    }
                }
            }
        }
        create_app::<Self, Migrator>(mode, environment, config).await
    }

    fn routes(_ctx: &AppContext) -> AppRoutes {
        AppRoutes::with_default_routes()
            .add_route(controllers::form_groups::routes())
            .add_route(controllers::webhooks::routes())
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
        if let Err(e) = webhooks::ensure_builtin_templates(&ctx.db).await {
            tracing::warn!(error = %e, "could not sync built-in webhook templates");
        }
        email::spawn_worker(ctx.db.clone());
        webhooks::spawn_worker(ctx.db.clone(), ctx.cache.clone());
        maintenance::spawn_worker(ctx.db.clone());
        form_group_apply::spawn_worker(ctx.db.clone());
        form_counters::spawn_reconciler(ctx.db.clone());
        let count = admins::Entity::find().count(&ctx.db).await?;
        if count > 0 {
            if !std::env::var("ADMIN_PASSWORD")
                .unwrap_or_default()
                .is_empty()
                || !std::env::var("ADMIN_PASSWORD_FILE")
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
            {
                tracing::warn!(
                    "An admin account already exists; remove ADMIN_PASSWORD / ADMIN_PASSWORD_FILE from environment for better security."
                );
            }
            return Ok(());
        }

        let email = std::env::var("ADMIN_EMAIL").unwrap_or_default();
        let password = read_bootstrap_password();
        if email.trim().is_empty() || password.is_empty() {
            tracing::warn!(
                "No admin exists. Set ADMIN_EMAIL and ADMIN_PASSWORD (or ADMIN_PASSWORD_FILE) before first start."
            );
            return Ok(());
        }
        if password.len() < MIN_PASSWORD_LEN {
            tracing::warn!(
                min_len = MIN_PASSWORD_LEN,
                "ADMIN_PASSWORD is too short; refusing to create initial admin"
            );
            return Ok(());
        }
        if matches!(ctx.environment, Environment::Production)
            && matches!(
                password.as_str(),
                "change-me-please" | "rform-local-test-123" | "REPLACE_WITH_A_STRONG_PASSWORD"
            )
        {
            tracing::error!("Refusing to bootstrap production admin with an example password");
            return Ok(());
        }

        let password_hash = hash_password_async(password)
            .await
            .map_err(|e| Error::BadRequest(format!("could not hash admin password: {e}")))?;
        admins::Entity::insert(admins::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            email: Set(email.trim().to_ascii_lowercase()),
            password_hash: Set(password_hash),
            created_at: Set(chrono::Utc::now()),
        })
        .exec(&ctx.db)
        .await?;
        tracing::info!(email = %email.trim().to_ascii_lowercase(), "created initial admin");
        Ok(())
    }
}
