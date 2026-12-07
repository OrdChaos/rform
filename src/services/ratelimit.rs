use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug)]
struct Bucket {
    started: Instant,
    count: u32,
}

static BUCKETS: OnceLock<Mutex<HashMap<String, Bucket>>> = OnceLock::new();

/// Fixed-window in-memory limiter. Good enough for one process; use a shared
/// store if rform is ever scaled horizontally.
pub fn allow(key: &str, max: u32, window: Duration) -> bool {
    let buckets = BUCKETS.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(mut buckets) = buckets.lock() else {
        return false;
    };
    let now = Instant::now();

    if buckets.len() > 10_000 {
        buckets.retain(|_, b| now.duration_since(b.started) < window);
    }

    let bucket = buckets.entry(key.to_string()).or_insert_with(|| Bucket {
        started: now,
        count: 0,
    });

    if now.duration_since(bucket.started) >= window {
        bucket.started = now;
        bucket.count = 0;
    }

    if bucket.count >= max {
        return false;
    }
    bucket.count += 1;
    true
}

pub fn client_ip(
    headers: &axum::http::HeaderMap,
    remote: loco_rs::controller::middleware::remote_ip::RemoteIP,
) -> String {
    if let Some(ip) = match remote {
        loco_rs::controller::middleware::remote_ip::RemoteIP::Forwarded(ip) => Some(ip),
        loco_rs::controller::middleware::remote_ip::RemoteIP::Socket(ip) => Some(ip),
        loco_rs::controller::middleware::remote_ip::RemoteIP::None => None,
    } {
        return ip.to_string();
    }

    // Fallback only for local development. Production nginx must set
    // X-Forwarded-For via the trusted proxy configuration.
    for name in ["x-forwarded-for", "x-real-ip"] {
        if let Some(value) = headers.get(name).and_then(|v| v.to_str().ok()) {
            if let Some(last) = value
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .last()
            {
                return last.to_string();
            }
        }
    }
    "unknown".to_string()
}
