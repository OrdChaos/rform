//! Optional Redis-backed cache helpers.
//!
//! Loco creates the cache driver from `cache.kind` in the environment
//! configuration. A `Null` driver (the default outside production) makes every
//! helper here a no-op, so local development and tests do not need Redis.
//!
//! Only anonymous, public result pages are cached. Authenticated responses,
//! admin fields, submission details and exports must never use this module.

use std::time::Duration;

use loco_rs::prelude::AppContext;
use serde_json::Value;

use crate::models::forms;

const RESULTS_TTL_SECS: u64 = 15;
const VERSION_TTL_SECS: u64 = 24 * 60 * 60;

fn version_key(form_id: &str) -> String {
    format!("rform:cache:form:{form_id}:results-version")
}

/// Current cache generation for a form. A missing key is generation 0.
pub async fn results_version(ctx: &AppContext, form_id: &str) -> u64 {
    match ctx.cache.get::<u64>(&version_key(form_id)).await {
        Ok(value) => value.unwrap_or(0),
        Err(e) => {
            tracing::warn!(error = %e, form_id, "could not read results cache version");
            0
        }
    }
}

/// Invalidate every cached public result page for a form.
///
/// Loco's cache API has no prefix delete and its `clear()` would flush the
/// whole Redis database, so use a generation key instead. A race between two
/// writers can at worst leave one extra short-lived generation, which is
/// bounded by the 15 second result TTL.
pub async fn bump_form_results(ctx: &AppContext, form_id: &str) {
    let next = results_version(ctx, form_id).await.saturating_add(1);
    if let Err(e) = ctx
        .cache
        .insert_with_expiry(
            &version_key(form_id),
            &next,
            Duration::from_secs(VERSION_TTL_SECS),
        )
        .await
    {
        tracing::warn!(error = %e, form_id, "could not bump results cache version");
    }
}

pub fn results_key(
    form: &forms::Model,
    version: u64,
    status: &str,
    page: u64,
    limit: u64,
) -> String {
    format!(
        "rform:cache:results:{}:v{}:u{}:s{}:p{}:l{}",
        form.id,
        version,
        form.updated_at.timestamp_millis(),
        status,
        page,
        limit
    )
}

pub async fn get_json(ctx: &AppContext, key: &str) -> Option<Value> {
    match ctx.cache.get::<Value>(key).await {
        Ok(value) => value,
        Err(e) => {
            tracing::warn!(error = %e, key, "cache read failed");
            None
        }
    }
}

pub async fn put_json(ctx: &AppContext, key: &str, value: &Value) {
    if let Err(e) = ctx
        .cache
        .insert_with_expiry(key, value, Duration::from_secs(RESULTS_TTL_SECS))
        .await
    {
        tracing::warn!(error = %e, key, "cache write failed");
    }
}

/// Only the first few pages of anonymous public results are cacheable. This
/// keeps the key space and Redis memory bounded when callers use arbitrary
/// status/page combinations.
pub fn page_is_cacheable(page: u64) -> bool {
    page <= 3
}
