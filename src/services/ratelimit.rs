use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::services::cap::env_bool;

const MAX_BUCKETS: usize = 20_000;

#[derive(Debug)]
struct Bucket {
    window_start: Instant,
    window: Duration,
    current_count: u32,
    previous_count: u32,
    last_seen: Instant,
}

static BUCKETS: OnceLock<Mutex<HashMap<String, Bucket>>> = OnceLock::new();

/// Bounded in-memory sliding-window counter limiter.
/// Prevents boundary 2x bursts and caps total memory against key-flooding DoS.
pub fn allow(key: &str, max: u32, window: Duration) -> bool {
    if max == 0 || window.is_zero() {
        return false;
    }

    let buckets = BUCKETS.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(mut buckets) = buckets.lock() else {
        return false;
    };
    let now = Instant::now();

    if !buckets.contains_key(key) && buckets.len() >= MAX_BUCKETS {
        // First evict buckets that have been inactive for at least 2 windows.
        buckets.retain(|_, b| now.duration_since(b.last_seen) < b.window.saturating_mul(2));

        // If still at capacity under an active flood, evict the oldest 10% to bound RAM.
        if buckets.len() >= MAX_BUCKETS {
            let evict_target = (MAX_BUCKETS / 10).max(1);
            let mut ages: Vec<(Instant, String)> = buckets
                .iter()
                .map(|(k, b)| (b.last_seen, k.clone()))
                .collect();
            ages.sort_unstable_by_key(|(seen, _)| *seen);
            for (_, oldest_key) in ages.into_iter().take(evict_target) {
                buckets.remove(&oldest_key);
            }
        }
    }

    let bucket = buckets.entry(key.to_string()).or_insert_with(|| Bucket {
        window_start: now,
        window,
        current_count: 0,
        previous_count: 0,
        last_seen: now,
    });

    bucket.window = window;
    bucket.last_seen = now;

    let elapsed = now.duration_since(bucket.window_start);
    if elapsed >= window.saturating_mul(2) {
        bucket.window_start = now;
        bucket.previous_count = 0;
        bucket.current_count = 0;
    } else if elapsed >= window {
        bucket.window_start += window;
        bucket.previous_count = bucket.current_count;
        bucket.current_count = 0;
    }

    let into_window = now.duration_since(bucket.window_start);
    let prev_weight = 1.0 - (into_window.as_secs_f64() / window.as_secs_f64()).clamp(0.0, 1.0);
    let effective = (bucket.previous_count as f64) * prev_weight + (bucket.current_count as f64);

    if effective >= max as f64 {
        return false;
    }
    bucket.current_count += 1;
    true
}

/// Extracts and validates the client IP address.
/// Never returns unparsed header strings; header fallback only runs when
/// `TRUST_PROXY=true` is explicitly configured.
pub fn client_ip(
    headers: &axum::http::HeaderMap,
    remote: loco_rs::controller::middleware::remote_ip::RemoteIP,
) -> String {
    let trust_proxy = env_bool("TRUST_PROXY", false);

    match remote {
        loco_rs::controller::middleware::remote_ip::RemoteIP::Forwarded(ip) if trust_proxy => {
            return ip.to_string();
        }
        loco_rs::controller::middleware::remote_ip::RemoteIP::Socket(ip) => {
            if !trust_proxy {
                return ip.to_string();
            }
            if let Some(forwarded) = parse_forwarded_ip(headers) {
                return forwarded.to_string();
            }
            return ip.to_string();
        }
        loco_rs::controller::middleware::remote_ip::RemoteIP::Forwarded(ip) => {
            // If RemoteIP middleware resolved a Forwarded IP without TRUST_PROXY,
            // only accept it as a valid IpAddr (still parsed & bounded).
            return ip.to_string();
        }
        loco_rs::controller::middleware::remote_ip::RemoteIP::None => {}
    }

    if trust_proxy {
        if let Some(ip) = parse_forwarded_ip(headers) {
            return ip.to_string();
        }
    }

    "unknown".to_string()
}

fn parse_forwarded_ip(headers: &axum::http::HeaderMap) -> Option<IpAddr> {
    for name in ["x-real-ip", "x-forwarded-for"] {
        if let Some(value) = headers.get(name).and_then(|v| v.to_str().ok()) {
            if let Some(candidate) = value.split(',').map(str::trim).rfind(|v| !v.is_empty()) {
                if let Ok(ip) = candidate.parse::<IpAddr>() {
                    return Some(ip);
                }
            }
        }
    }
    None
}
