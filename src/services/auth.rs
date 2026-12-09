use std::sync::OnceLock;

use argon2::{
    password_hash::{
        rand_core::{OsRng, RngCore},
        PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
    },
    Argon2,
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::{Semaphore, SemaphorePermit};

/// Argon2 uses ~19 MiB per verification. Without a gate, a burst of concurrent
/// login attempts can allocate gigabytes of blocking-task memory, so all
/// password hashing/verification runs behind a small semaphore.
const MAX_CONCURRENT_PASSWORD_OPS: usize = 4;

fn password_semaphore() -> &'static Semaphore {
    static SLOTS: OnceLock<Semaphore> = OnceLock::new();
    SLOTS.get_or_init(|| Semaphore::new(MAX_CONCURRENT_PASSWORD_OPS))
}

async fn acquire_password_slot() -> Result<SemaphorePermit<'static>, String> {
    password_semaphore()
        .acquire()
        .await
        .map_err(|_| "password operation queue is closed".to_string())
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

pub async fn hash_password_async(password: String) -> Result<String, String> {
    let permit = acquire_password_slot().await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        hash_password(&password)
    })
    .await
    .map_err(|e| format!("password hashing task failed: {e}"))?
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Runs Argon2 verification on a blocking thread pool. When `hash` is `None`,
/// performs a dummy Argon2 verification so non-existent accounts take roughly
/// the same time as existing accounts (mitigating email enumeration).
///
/// Concurrency is capped so a login flood cannot exhaust memory.
pub async fn verify_password_timing_safe(password: String, hash: Option<String>) -> bool {
    let permit = match acquire_password_slot().await {
        Ok(permit) => permit,
        Err(_) => return false,
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match hash {
            Some(h) => verify_password(&password, &h),
            None => {
                static DUMMY_HASH: OnceLock<String> = OnceLock::new();
                let dummy = DUMMY_HASH.get_or_init(|| {
                    hash_password("rform-dummy-timing-guard-password")
                        .expect("dummy argon2 hash must succeed")
                });
                let _ = verify_password(&password, dummy);
                false
            }
        }
    })
    .await
    .unwrap_or(false)
}
