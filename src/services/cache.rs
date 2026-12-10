//! Optional Redis-backed cache helpers.
//!
//! Loco creates the cache driver from `cache.kind` in the environment
//! configuration. A `Null` driver (the default outside production) makes every
//! helper here a no-op, so local development and tests do not need Redis.
//!
//! Only anonymous, public result pages are cached. Authenticated responses,
//! admin fields, submission details and exports must never use this module.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use loco_rs::cache::{Cache, CacheResult};
use loco_rs::prelude::AppContext;
use serde_json::Value;

use crate::models::forms;

const RESULTS_TTL_SECS: u64 = 15;
const VERSION_TTL_SECS: u64 = 24 * 60 * 60;
const CACHE_OP_TIMEOUT: Duration = Duration::from_millis(150);
const BREAKER_COOLDOWN_MS: u64 = 10_000;

static EPOCH: OnceLock<Instant> = OnceLock::new();
static BREAKER_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static GEN_COUNTER: AtomicU64 = AtomicU64::new(0);

fn monotonic_ms() -> u64 {
    let start = EPOCH.get_or_init(Instant::now);
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn breaker_open() -> bool {
    let until = BREAKER_UNTIL_MS.load(Ordering::Relaxed);
    until != 0 && monotonic_ms() < until
}

fn trip_breaker() {
    let until = monotonic_ms().saturating_add(BREAKER_COOLDOWN_MS);
    BREAKER_UNTIL_MS.store(until, Ordering::Relaxed);
}

async fn run_cache_op<T, F>(op: &'static str, target: &str, fut: F) -> Option<T>
where
    F: Future<Output = CacheResult<T>>,
{
    if breaker_open() {
        return None;
    }
    match tokio::time::timeout(CACHE_OP_TIMEOUT, fut).await {
        Ok(Ok(val)) => Some(val),
        Ok(Err(e)) => {
            trip_breaker();
            tracing::warn!(error = %e, op, target, "cache operation failed; falling back to DB");
            None
        }
        Err(_) => {
            trip_breaker();
            tracing::warn!(
                timeout_ms = CACHE_OP_TIMEOUT.as_millis() as u64,
                op,
                target,
                "cache operation timed out; falling back to DB"
            );
            None
        }
    }
}

fn version_key(form_id: &str) -> String {
    format!("rform:cache:form:{form_id}:results-version")
}

/// Generates a non-zero, practically unique generation token without a prior
/// Redis GET. Invalidation only requires the token to differ from the stored
/// version, so a backward clock step cannot resurface stale pages. This also
/// eliminates read-modify-write races and version rollbacks on read errors.
fn next_generation() -> u64 {
    let micros = chrono::Utc::now().timestamp_micros().max(1) as u64;
    let seq = GEN_COUNTER.fetch_add(1, Ordering::Relaxed) & 0x3ff;
    (micros << 10) | seq
}

/// Current cache generation for a form. A missing key is generation 0.
pub async fn results_version(ctx: &AppContext, form_id: &str) -> u64 {
    run_cache_op(
        "get_version",
        form_id,
        ctx.cache.get::<u64>(&version_key(form_id)),
    )
    .await
    .flatten()
    .unwrap_or(0)
}

/// Invalidate every cached public result page for a form using a direct cache
/// handle (usable from background workers that do not own an `AppContext`).
pub async fn bump_form_results_with_cache(cache: &Cache, form_id: &str) {
    let next = next_generation();
    let _ = run_cache_op(
        "bump_version",
        form_id,
        cache.insert_with_expiry(
            &version_key(form_id),
            &next,
            Duration::from_secs(VERSION_TTL_SECS),
        ),
    )
    .await;
}

/// Invalidate every cached public result page for a form.
///
/// Loco's cache API has no prefix delete and its `clear()` would flush the
/// whole Redis database, so write a fresh generation key instead.
pub async fn bump_form_results(ctx: &AppContext, form_id: &str) {
    bump_form_results_with_cache(&ctx.cache, form_id).await;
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
    run_cache_op("get_json", key, ctx.cache.get::<Value>(key))
        .await
        .flatten()
}

pub async fn put_json(ctx: &AppContext, key: &str, value: &Value) {
    let _ = run_cache_op(
        "put_json",
        key,
        ctx.cache
            .insert_with_expiry(key, value, Duration::from_secs(RESULTS_TTL_SECS)),
    )
    .await;
}

/// Only the first three pages with standard page sizes (`10`, `20`, `50`) of
/// anonymous public results are cacheable. This bounds the Redis key space
/// against arbitrary `limit=1..50` cache-churn probes.
pub fn query_is_cacheable(page: u64, limit: u64) -> bool {
    page <= 3 && matches!(limit, 10 | 20 | 50)
}

#[cfg(test)]
mod tests {
    use super::{next_generation, query_is_cacheable};

    #[test]
    fn generations_are_non_zero_and_distinct() {
        let a = next_generation();
        let b = next_generation();
        assert!(a > 0);
        assert!(b > a);
    }

    #[test]
    fn cacheable_queries_bound_page_and_limit() {
        assert!(query_is_cacheable(1, 20));
        assert!(query_is_cacheable(3, 10));
        assert!(query_is_cacheable(2, 50));
        assert!(!query_is_cacheable(4, 20));
        assert!(!query_is_cacheable(1, 17));
        assert!(!query_is_cacheable(1, 1));
    }
}
