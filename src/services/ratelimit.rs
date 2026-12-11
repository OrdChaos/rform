use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::services::cap::env_bool;

/// Total bounded number of sliding-window buckets across all shards.
const MAX_BUCKETS: usize = 20_000;
const SHARD_COUNT: usize = 16;
const SHARD_CAPACITY: usize = MAX_BUCKETS / SHARD_COUNT;

#[derive(Debug)]
struct Bucket {
    window_start: Instant,
    window: Duration,
    current_count: u32,
    previous_count: u32,
    last_seen: Instant,
}

fn shards() -> &'static [Mutex<HashMap<String, Bucket>>] {
    static SHARDS: OnceLock<Vec<Mutex<HashMap<String, Bucket>>>> = OnceLock::new();
    SHARDS.get_or_init(|| {
        (0..SHARD_COUNT)
            .map(|_| Mutex::new(HashMap::new()))
            .collect()
    })
}

fn shard_index(key: &str) -> usize {
    // FNV-1a: cheap, stable, good enough to spread keys across shards.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (hash as usize) % SHARD_COUNT
}

/// Bounded in-memory sliding-window counter limiter.
///
/// Sharded so that normal traffic never takes a global lock, with eviction
/// work bounded to a single pass per shard (no O(n log n) sort under flood).
pub fn allow(key: &str, max: u32, window: Duration) -> bool {
    if max == 0 || window.is_zero() {
        return false;
    }

    let now = Instant::now();
    let shard = &shards()[shard_index(key)];
    let Ok(mut buckets) = shard.lock() else {
        tracing::error!("rate limiter lock poisoned; failing closed");
        return false;
    };

    if !buckets.contains_key(key) {
        evict_if_needed(&mut buckets, now, SHARD_CAPACITY);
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

/// Evicts stale (then, if still over capacity, arbitrary) buckets.
///
/// Runs at most a handful of linear passes and never allocates a key list, so a
/// key flood cannot turn the limiter itself into a CPU DoS.
fn evict_if_needed(buckets: &mut HashMap<String, Bucket>, now: Instant, capacity: usize) {
    if buckets.len() < capacity {
        return;
    }

    buckets.retain(|_, b| now.duration_since(b.last_seen) < b.window.saturating_mul(2));
    if buckets.len() < capacity {
        return;
    }

    let target = (capacity / 10).max(1);
    let mut removed = 0usize;
    buckets.retain(|_, b| {
        if removed < target && now.duration_since(b.last_seen) >= b.window {
            removed += 1;
            false
        } else {
            true
        }
    });
    if buckets.len() < capacity {
        return;
    }

    // Sustained flood from more distinct keys than the shard can hold: drop a
    // bounded number of arbitrary entries to keep memory flat.
    let mut removed = 0usize;
    buckets.retain(|_, _| {
        if removed < target {
            removed += 1;
            false
        } else {
            true
        }
    });
}

/// Extracts and validates the client IP address.
///
/// With the `remote_ip` middleware configured to the `ConnectInfo` source the
/// extractor always yields the raw peer address, so forwarded headers are only
/// consulted when `TRUST_PROXY=true` (and were overwritten by our own nginx).
pub fn client_ip_from_headers_and_peer(
    headers: &axum::http::HeaderMap,
    peer: Option<IpAddr>,
) -> String {
    let trust_proxy = env_bool("TRUST_PROXY", false);
    if trust_proxy {
        if let Some(ip) = parse_forwarded_ip(headers) {
            return ip.to_string();
        }
    }
    peer.map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

pub fn client_ip(
    headers: &axum::http::HeaderMap,
    remote: loco_rs::controller::middleware::remote_ip::RemoteIP,
) -> String {
    let trust_proxy = env_bool("TRUST_PROXY", false);

    if trust_proxy {
        if let Some(ip) = parse_forwarded_ip(headers) {
            return ip.to_string();
        }
    }

    match remote {
        loco_rs::controller::middleware::remote_ip::RemoteIP::Socket(ip) => ip.to_string(),
        loco_rs::controller::middleware::remote_ip::RemoteIP::Forwarded(ip) if trust_proxy => {
            ip.to_string()
        }
        // Header-derived IP without an explicit trust decision must not be
        // trusted: fall back to a shared bucket instead of attacker-chosen keys.
        loco_rs::controller::middleware::remote_ip::RemoteIP::Forwarded(_) => {
            tracing::warn!("ignoring forwarded client IP because TRUST_PROXY is disabled");
            "unknown".to_string()
        }
        loco_rs::controller::middleware::remote_ip::RemoteIP::None => "unknown".to_string(),
    }
}

fn parse_forwarded_ip(headers: &axum::http::HeaderMap) -> Option<IpAddr> {
    for name in ["x-real-ip", "x-forwarded-for"] {
        if let Some(value) = headers
            .get_all(name)
            .iter()
            .next_back()
            .and_then(|v| v.to_str().ok())
        {
            if let Some(candidate) = value.split(',').map(str::trim).rfind(|v| !v.is_empty()) {
                if let Ok(ip) = candidate.parse::<IpAddr>() {
                    return Some(ip);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shards_distribute_keys() {
        let mut seen = std::collections::HashSet::new();
        for i in 0..64 {
            seen.insert(shard_index(&format!("key-{i}")));
        }
        assert!(seen.len() > SHARD_COUNT / 2);
    }

    #[test]
    fn limiter_is_per_key_and_bounded() {
        let key = format!("unit:{}", crate::services::auth::random_hex(8));
        assert!(allow(&key, 2, Duration::from_secs(60)));
        assert!(allow(&key, 2, Duration::from_secs(60)));
        assert!(!allow(&key, 2, Duration::from_secs(60)));
    }
}
