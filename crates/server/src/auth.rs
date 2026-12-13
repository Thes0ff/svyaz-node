//! Account hardening helpers.
//!
//! * [`Argon2Hasher`] runs every Argon2 hash on the blocking pool **behind a
//!   semaphore**. Argon2 costs ~19 MiB and tens of milliseconds per hash; on a
//!   1 vCPU / 957 MiB relay an unbounded login burst used to push the process
//!   into swap until the single Tokio worker could no longer schedule
//!   `/api/health` or the relay GC.
//! * [`AttemptLimiter`] implements the progressive cooldown for password, TOTP
//!   and recovery-code checks (5 failures → 60 s, 10 → 5 min, 15 → 15 min;
//!   stricter 5 → 15 min for the second factor and recovery codes).
//! * [`RateLimiter`] stays as a generic fixed-window limiter for endpoints that
//!   have no “failure” notion (registration, invite validation).
//! * [`client_ip`] trusts proxy headers only when the TCP peer is loopback.

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::http::HeaderMap;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;

use messeger_shared::{MAX_USERNAME_LEN, MIN_PASSWORD_LEN, MIN_USERNAME_LEN};

/// Argon2 work unit with a hard concurrency cap.
#[derive(Clone)]
pub struct Argon2Hasher {
    gate: Arc<Semaphore>,
    /// Valid PHC string of an unguessable random password, used to burn the same
    /// CPU time for unknown accounts (no user enumeration through timing).
    dummy_hash: Arc<String>,
}

impl Argon2Hasher {
    pub fn new(concurrency: usize) -> Self {
        let dummy_hash =
            hash_password_blocking(&format!("unused-{}", uuid_like_nonce())).unwrap_or_default();
        Self {
            gate: Arc::new(Semaphore::new(concurrency.clamp(1, 16))),
            dummy_hash: Arc::new(dummy_hash),
        }
    }

    pub fn concurrency(&self) -> usize {
        self.gate.available_permits().max(1)
    }

    /// Hash a password with Argon2id (default parameters, random salt).
    pub async fn hash(&self, password: String) -> Result<String, String> {
        let _permit = self
            .gate
            .acquire()
            .await
            .map_err(|_| "argon2 gate closed".to_string())?;
        tokio::task::spawn_blocking(move || {
            let salt = SaltString::generate(&mut OsRng);
            Argon2::default()
                .hash_password(password.as_bytes(), &salt)
                .map(|hash| hash.to_string())
                .map_err(|e| format!("argon2: {e}"))
        })
        .await
        .map_err(|e| format!("argon2 task: {e}"))?
    }

    /// Verify a password against a stored PHC string. Malformed hashes fail.
    pub async fn verify(&self, password: String, hash: String) -> Result<bool, String> {
        let _permit = self
            .gate
            .acquire()
            .await
            .map_err(|_| "argon2 gate closed".to_string())?;
        tokio::task::spawn_blocking(move || verify_hash_sync(&password, &hash))
            .await
            .map_err(|e| format!("argon2 task: {e}"))
    }

    /// Burn one hash for an account that does not exist so that a wrong nickname
    /// and a wrong password take the same time (no user enumeration).
    pub async fn dummy_verify(&self, password: String) {
        let hash = self.dummy_hash.as_ref().clone();
        let _ = self.verify(password, hash).await;
    }
}

fn uuid_like_nonce() -> String {
    use rand::RngCore;
    let mut raw = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut raw);
    hex::encode(raw)
}

fn verify_hash_sync(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Synchronous hash helper for tests and one-shot setup (no runtime needed).
pub fn hash_password_blocking(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| format!("argon2: {e}"))
}

/// Nicknames are ASCII-only so they can never look like another Unicode name.
pub fn valid_account_username(raw: &str) -> Option<String> {
    let name = raw.trim();
    if !(MIN_USERNAME_LEN..=MAX_USERNAME_LEN).contains(&name.chars().count()) {
        return None;
    }
    let ok = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    ok.then(|| name.to_string())
}

pub fn validate_password(raw: &str) -> Option<()> {
    (raw.chars().count() >= MIN_PASSWORD_LEN).then_some(())
}

// ---------------------------------------------------------------------------
// Client address
// ---------------------------------------------------------------------------

/// The address the limiter should key on.
///
/// `X-Real-IP` / `X-Forwarded-For` are honoured **only** when the TCP peer is
/// loopback: in production nginx (same host) proxies to `127.0.0.1`, while an
/// attacker connecting directly can never spoof their way into a fresh bucket.
pub fn client_ip(headers: &HeaderMap, peer: SocketAddr) -> String {
    if peer.ip().is_loopback() {
        if let Some(value) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
            if let Ok(ip) = value.trim().parse::<IpAddr>() {
                return ip.to_string();
            }
        }
        if let Some(value) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(first) = value.split(',').next() {
                if let Ok(ip) = first.trim().parse::<IpAddr>() {
                    return ip.to_string();
                }
            }
        }
    }
    peer.ip().to_string()
}

// ---------------------------------------------------------------------------
// Progressive failure limiter
// ---------------------------------------------------------------------------

/// Which cooldown ladder applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptKind {
    /// Password checks: 5 → 60 s, 10 → 5 min, 15 → 15 min.
    Password,
    /// TOTP / recovery codes: every threshold is 15 min.
    Code,
}

struct Attempt {
    fails: u32,
    blocked_until: i64,
    last_seen: i64,
}

/// Failure-driven, progressive cooldown.
///
/// A key is blocked only *after* the configured number of failures, so normal
/// typos never lock anybody out. A successful check clears the key. Expired
/// entries are swept on every write, so a long-running relay cannot leak memory
/// through random usernames/IPs.
pub struct AttemptLimiter {
    state: Mutex<HashMap<String, Attempt>>,
}

impl Default for AttemptLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl AttemptLimiter {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(HashMap::new()),
        }
    }

    /// Seconds to wait, if the key is currently cooling down.
    pub fn blocked(&self, key: &str, now: i64) -> Option<u64> {
        let map = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.get(key)?;
        retry_after(entry.blocked_until, now)
    }

    /// Record one failed attempt. Returns the cooldown when the failure tripped
    /// the limit (the caller must answer 429 in that case).
    pub fn failure(&self, key: &str, now: i64, kind: AttemptKind) -> Option<u64> {
        let mut map = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.entry(key.to_string()).or_insert(Attempt {
            fails: 0,
            blocked_until: 0,
            last_seen: now,
        });
        entry.fails = entry.fails.saturating_add(1);
        entry.last_seen = now;
        let cooldown_ms = match kind {
            AttemptKind::Code => {
                if entry.fails >= 5 {
                    15 * 60 * 1000
                } else {
                    0
                }
            }
            AttemptKind::Password => match entry.fails {
                5..=9 => 60 * 1000,
                10..=14 => 5 * 60 * 1000,
                n if n >= 15 => 15 * 60 * 1000,
                _ => 0,
            },
        };
        if cooldown_ms > 0 {
            entry.blocked_until = now + cooldown_ms;
        }
        let retry = retry_after(entry.blocked_until, now);
        sweep(&mut map, now);
        retry
    }

    /// A correct password/TOTP code resets the ladder for that key.
    pub fn success(&self, key: &str) {
        let mut map = self.state.lock().unwrap_or_else(|p| p.into_inner());
        map.remove(key);
    }

    /// Number of tracked keys (tests and diagnostics).
    pub fn tracked(&self) -> usize {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

fn retry_after(blocked_until: i64, now: i64) -> Option<u64> {
    if blocked_until > now {
        Some((((blocked_until - now) + 999) / 1000).max(1) as u64)
    } else {
        None
    }
}

/// Drop keys that finished cooling down and have been idle for over an hour.
fn sweep(map: &mut HashMap<String, Attempt>, now: i64) {
    const IDLE_MS: i64 = 60 * 60 * 1000;
    if map.len() < 512 {
        return;
    }
    map.retain(|_, entry| entry.blocked_until > now || entry.last_seen > now - IDLE_MS);
}

/// Fixed-window-per-key limiter for endpoints without a failure signal.
pub struct RateLimiter {
    max: u32,
    window_ms: i64,
    hits: Mutex<HashMap<String, VecDeque<i64>>>,
}

impl RateLimiter {
    pub fn new(max: u32, window_secs: u64) -> Self {
        Self {
            max: max.max(1),
            window_ms: (window_secs.max(1) as i64) * 1000,
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Record one attempt. Returns `Some(retry_after_secs)` when the key is over
    /// the limit (in which case nothing is recorded).
    pub fn hit(&self, key: &str, now: i64) -> Option<u64> {
        let mut map = self.hits.lock().unwrap_or_else(|p| p.into_inner());
        let queue = map.entry(key.to_string()).or_default();
        while let Some(front) = queue.front() {
            if *front <= now - self.window_ms {
                queue.pop_front();
            } else {
                break;
            }
        }
        if queue.len() >= self.max as usize {
            let oldest = *queue.front().unwrap_or(&now);
            let retry_ms = (oldest + self.window_ms - now).max(0);
            return Some(((retry_ms + 999) / 1000).max(1) as u64);
        }
        queue.push_back(now);
        // Drop stale keys so a long-running relay does not grow without bound.
        if map.len() > 4096 {
            map.retain(|_, q| {
                q.back()
                    .map(|ts| *ts > now - self.window_ms)
                    .unwrap_or(false)
            });
        }
        None
    }

    pub fn max_attempts(&self) -> u32 {
        self.max
    }
}

/// Human-readable wait for the client: «Повторите через 2 мин».
pub fn human_retry(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} с")
    } else {
        let minutes = secs.div_ceil(60);
        format!("{minutes} мин")
    }
}

/// A deterministic pause used by tests that need the cooldown to elapse.
pub fn cooldown_remaining(blocked_until: i64, now: i64) -> Duration {
    Duration::from_millis((blocked_until - now).max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_rejects_after_max_and_recovers() {
        let limiter = RateLimiter::new(3, 60);
        let now = 1_000_000;
        assert!(limiter.hit("alice", now).is_none());
        assert!(limiter.hit("alice", now + 10).is_none());
        assert!(limiter.hit("alice", now + 20).is_none());
        let retry = limiter.hit("alice", now + 30).expect("limited");
        assert!((1..=60).contains(&retry), "retry after {retry}");
        assert!(limiter.hit("bob", now + 30).is_none());
        assert!(limiter.hit("alice", now + 60_001).is_none());
    }

    #[test]
    fn nickname_rules_match_the_spec() {
        assert!(valid_account_username("alice").is_some());
        assert!(valid_account_username("alice_2-b").is_some());
        assert!(valid_account_username("ab").is_none());
        assert!(valid_account_username("a").is_none());
        assert!(valid_account_username(&"a".repeat(33)).is_none());
        assert!(valid_account_username("алиса").is_none());
        assert!(valid_account_username("a.b").is_none());
        assert!(validate_password("12345678").is_some());
        assert!(validate_password("short").is_none());
    }

    #[test]
    fn progressive_cooldown_ladder() {
        let limiter = AttemptLimiter::new();
        let now = 1_000_000;
        for i in 1..=4 {
            assert_eq!(
                limiter.failure("user:alice", now + i, AttemptKind::Password),
                None
            );
        }
        // Fifth failure trips 60 s.
        let retry = limiter.failure("user:alice", now + 5, AttemptKind::Password);
        assert_eq!(retry, Some(60));
        assert!(limiter.blocked("user:alice", now + 5).is_some());
        // Still blocked mid-cooldown; the failure is not recorded twice.
        assert!(limiter.blocked("user:alice", now + 30).is_some());
        // Cooldown elapsed: another failure immediately re-arms the same 60 s
        // step until the tenth failure escalates to 5 minutes.
        let later = now + 5 + 60_000;
        for i in 0..4 {
            assert_eq!(
                limiter.failure("user:alice", later + i, AttemptKind::Password),
                Some(60)
            );
        }
        assert_eq!(
            limiter.failure("user:alice", later + 4, AttemptKind::Password),
            Some(300)
        );
        // Success clears the ladder.
        limiter.success("user:alice");
        assert!(limiter.blocked("user:alice", later + 5).is_none());
    }

    #[test]
    fn code_ladder_is_stricter() {
        let limiter = AttemptLimiter::new();
        let now = 5_000_000;
        for _ in 0..4 {
            assert_eq!(limiter.failure("2fa:x", now, AttemptKind::Code), None);
        }
        assert_eq!(limiter.failure("2fa:x", now, AttemptKind::Code), Some(900));
    }

    #[test]
    fn proxy_headers_only_from_loopback() {
        use axum::http::HeaderValue;
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("203.0.113.9"));
        let remote: SocketAddr = "198.51.100.7:5000".parse().unwrap();
        assert_eq!(client_ip(&headers, remote), "198.51.100.7");
        let local: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        assert_eq!(client_ip(&headers, local), "203.0.113.9");
        // A forged header from a real client is ignored.
        let bad = HeaderMap::new();
        let local6: SocketAddr = "[::1]:5000".parse().unwrap();
        assert_eq!(client_ip(&bad, local6), "::1");
    }
}
