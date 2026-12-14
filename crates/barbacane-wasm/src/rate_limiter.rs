//! Rate limiter with a sliding window.
//!
//! Each partition keeps the counts of the current fixed window and of the one
//! before it, the previous one weighted by how much of it the sliding window
//! still covers, so its memory and the cost of a check do not grow with the
//! quota.

use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Upper bound on a rate-limit window. The window is plugin-controlled, so it is
/// clamped before being turned into a Duration to keep `Instant` arithmetic out
/// of overflow territory (1 year is far beyond any sane window).
const MAX_WINDOW_SECS: u64 = 366 * 24 * 60 * 60;

/// Upper bound on the plugin-controlled quota.
const MAX_QUOTA: u32 = 1_000_000;

/// Upper bound on the partitions one scope (a configured rate-limit entry)
/// tracks at once. Bounds the memory a client can force by varying the
/// partition key, and keeps a flood on one entry from reaching the others.
const MAX_PARTITIONS: usize = 100_000;

/// A partition key longer than this is stored as its SHA-256, so a key's
/// length does not grow the table.
const MAX_KEY_BYTES: usize = 256;

/// The key a partition is stored under: the key itself, or the SHA-256 of a
/// key over [`MAX_KEY_BYTES`], after a NUL no header value carries.
fn stored_key(key: &str) -> String {
    if key.len() <= MAX_KEY_BYTES {
        return key.to_string();
    }
    format!(
        "\u{0}sha256:{}",
        hex::encode(aws_lc_rs::digest::digest(
            &aws_lc_rs::digest::SHA256,
            key.as_bytes()
        ))
    )
}

/// Result of a rate limit check.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RateLimitResult {
    /// Whether the request is allowed.
    pub allowed: bool,
    /// Remaining requests in the current window.
    pub remaining: u32,
    /// Unix timestamp when the window resets.
    pub reset: u64,
    /// The quota limit.
    pub limit: u32,
    /// Retry-After in seconds (only set when blocked).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,
}

/// The counts of one partition: the requests admitted in the current fixed
/// window and in the one before it. A request is checked against the current
/// count plus the previous one weighted by the part of the previous window the
/// sliding window still covers, so a partition holds two counts whatever its
/// quota, and a check costs the same however many requests it counted.
struct SlidingWindow {
    window: Duration,
    /// Start of the current fixed window.
    start: Instant,
    current: u32,
    previous: u32,
    /// When the partition last counted a request.
    last: Option<Instant>,
}

impl SlidingWindow {
    fn new(window: Duration, now: Instant) -> Self {
        Self {
            window,
            start: now,
            current: 0,
            previous: 0,
            last: None,
        }
    }

    /// Whole windows from `start` to `now`.
    fn windows_since_start(&self, now: Instant) -> u128 {
        now.saturating_duration_since(self.start).as_nanos() / self.window.as_nanos().max(1)
    }

    /// Move the fixed windows forward to the one holding `now`.
    fn advance(&mut self, now: Instant) {
        match self.windows_since_start(now) {
            0 => {}
            1 => {
                self.previous = self.current;
                self.current = 0;
                self.start += self.window;
            }
            elapsed => {
                self.previous = 0;
                self.current = 0;
                let skipped = u32::try_from(elapsed).unwrap_or(u32::MAX);
                self.start = self
                    .window
                    .checked_mul(skipped)
                    .and_then(|d| self.start.checked_add(d))
                    .unwrap_or(now);
            }
        }
    }

    /// The part of the previous window the sliding window covers at `now`,
    /// once `advance`d: 1 at the start of the current window, 0 at its end.
    fn previous_weight(&self, now: Instant) -> f64 {
        let into = now.saturating_duration_since(self.start).as_secs_f64();
        (1.0 - into / self.window.as_secs_f64()).clamp(0.0, 1.0)
    }

    /// Whether a request counted here still weighs at `now`.
    fn is_live(&self, now: Instant) -> bool {
        match self.windows_since_start(now) {
            0 => self.current > 0 || self.previous > 0,
            1 => self.current > 0,
            _ => false,
        }
    }

    /// When the partition last counted a request.
    fn last_request(&self) -> Option<Instant> {
        self.last
    }

    /// Check if a request is allowed and record it if so.
    fn check_and_record(&mut self, quota: u32) -> RateLimitResult {
        self.check_and_record_at(quota, Instant::now())
    }

    /// [`Self::check_and_record`] for a request arriving at `now`.
    fn check_and_record_at(&mut self, quota: u32, now: Instant) -> RateLimitResult {
        let unix_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let unix_at =
            |at: Instant| unix_now.saturating_add(at.saturating_duration_since(now).as_secs());
        // A zero window counts nothing.
        if self.window.is_zero() {
            return RateLimitResult {
                allowed: quota > 0,
                remaining: quota.saturating_sub(1),
                reset: unix_now,
                limit: quota,
                retry_after: (quota == 0).then_some(1),
            };
        }

        self.advance(now);
        let window_end = self.start.checked_add(self.window).unwrap_or(now);
        let counted =
            f64::from(self.previous) * self.previous_weight(now) + f64::from(self.current);
        if counted + 1.0 <= f64::from(quota) {
            self.current = self.current.saturating_add(1);
            self.last = Some(now);
            let remaining = (f64::from(quota) - counted - 1.0).floor();
            return RateLimitResult {
                allowed: true,
                remaining: remaining as u32,
                reset: unix_at(window_end),
                limit: quota,
                retry_after: None,
            };
        }

        // When the weighted count leaves room for one more request: within
        // this window as the previous one weighs less, else in the next,
        // where this window's count weighs less.
        let window = self.window.as_secs_f64();
        let room = f64::from(quota) - 1.0;
        let admitted_at = if quota == 0 {
            window_end
        } else if f64::from(self.current) <= room && self.previous > 0 {
            let into = window * (1.0 - (room - f64::from(self.current)) / f64::from(self.previous));
            self.start + Duration::from_secs_f64(into.clamp(0.0, window))
        } else {
            let into = window * (1.0 - room / f64::from(self.current.max(1)));
            window_end + Duration::from_secs_f64(into.clamp(0.0, window))
        };
        let retry_after = admitted_at
            .saturating_duration_since(now)
            .as_secs_f64()
            .ceil() as u64;
        RateLimitResult {
            allowed: false,
            remaining: 0,
            reset: unix_at(window_end),
            limit: quota,
            retry_after: Some(retry_after.max(1)),
        }
    }
}

/// The partitions of one scope.
#[derive(Default)]
struct Table {
    /// One log per (key, window length), so calls with the same key and
    /// different windows never count against, or prune, each other.
    windows: HashMap<(String, u64), SlidingWindow>,
    /// Scans of a full table.
    #[cfg(test)]
    scans: usize,
}

impl Table {
    /// Make room in a full table: drop the windows whose requests expired,
    /// then, if it is still full, the least recently used tenth, so a client
    /// varying its partition key cannot keep new partitions out. A scan frees
    /// room for many partitions, so a full table is scanned rarely.
    fn make_room(&mut self, max_partitions: usize, now: Instant) {
        #[cfg(test)]
        {
            self.scans += 1;
        }
        self.windows.retain(|_, w| w.is_live(now));
        if self.windows.len() < max_partitions {
            return;
        }
        let evict = (max_partitions / 10).max(1);
        let mut by_use: Vec<(Option<Instant>, (String, u64))> = self
            .windows
            .iter()
            .map(|(key, window)| (window.last_request(), key.clone()))
            .collect();
        by_use.select_nth_unstable_by_key(evict - 1, |(last, _)| *last);
        for (_, key) in by_use.into_iter().take(evict) {
            self.windows.remove(&key);
        }
    }
}

/// Thread-safe rate limiter using sliding window algorithm.
///
/// Partitions are kept per scope, the configured entry calling it, so each
/// scope's table is bounded on its own.
#[derive(Clone)]
pub struct RateLimiter {
    tables: Arc<RwLock<HashMap<String, Table>>>,
    /// The most partitions a scope's table holds.
    max_partitions: usize,
    /// How often windows with no request left in them are removed.
    cleanup_interval: Duration,
    last_cleanup: Arc<RwLock<Instant>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateLimiter {
    /// Create a new rate limiter.
    pub fn new() -> Self {
        Self::with_cleanup_interval(Duration::from_secs(300))
    }

    fn with_cleanup_interval(cleanup_interval: Duration) -> Self {
        Self {
            tables: Arc::new(RwLock::new(HashMap::new())),
            max_partitions: MAX_PARTITIONS,
            cleanup_interval,
            last_cleanup: Arc::new(RwLock::new(Instant::now())),
        }
    }

    /// Check if a request is allowed for the given key.
    ///
    /// # Arguments
    /// * `scope` - The configured entry the partition belongs to
    /// * `key` - Partition key (e.g., client IP, user ID)
    /// * `quota` - Maximum requests allowed in the window
    /// * `window_secs` - Window duration in seconds
    pub fn check(&self, scope: &str, key: &str, quota: u32, window_secs: u64) -> RateLimitResult {
        // Clamp the plugin-controlled window so the Duration can't drive
        // `Instant` arithmetic into overflow territory (1 year is far beyond
        // any sane rate-limit window).
        let window_secs = window_secs.min(MAX_WINDOW_SECS);
        let window_duration = Duration::from_secs(window_secs);
        // Clamp the plugin-controlled quota.
        let quota = quota.min(MAX_QUOTA);

        // Periodic cleanup
        self.maybe_cleanup();

        let mut tables = self.tables.write();
        let table = tables.entry(scope.to_string()).or_default();

        // Bound the scope's table: an attacker-controlled partition key (e.g. a
        // spoofable header) could otherwise create unbounded windows.
        let window_key = (stored_key(key), window_secs);
        if table.windows.len() >= self.max_partitions && !table.windows.contains_key(&window_key) {
            table.make_room(self.max_partitions, Instant::now());
        }

        table
            .windows
            .entry(window_key)
            .or_insert_with(|| SlidingWindow::new(window_duration, Instant::now()))
            .check_and_record(quota)
    }

    /// Periodically clean up old entries to prevent memory bloat.
    fn maybe_cleanup(&self) {
        let now = Instant::now();

        {
            let last = self.last_cleanup.read();
            if now.duration_since(*last) < self.cleanup_interval {
                return;
            }
        }

        if let Some(mut last) = self.last_cleanup.try_write() {
            if now.duration_since(*last) >= self.cleanup_interval {
                *last = now;
                if let Some(mut tables) = self.tables.try_write() {
                    for table in tables.values_mut() {
                        table.windows.retain(|_, window| window.is_live(now));
                    }
                    tables.retain(|_, table| !table.windows.is_empty());
                }
            }
        }
    }

    /// Get statistics about the rate limiter.
    pub fn stats(&self) -> RateLimiterStats {
        let tables = self.tables.read();
        RateLimiterStats {
            active_keys: tables.values().map(|t| t.windows.len()).sum(),
        }
    }
}

/// Statistics about the rate limiter.
#[derive(Debug, Clone)]
pub struct RateLimiterStats {
    /// Number of active partition keys.
    pub active_keys: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A partition keeps counts, not one entry per request, so it holds no
    /// allocation whatever its quota and traffic.
    #[test]
    fn a_partition_holds_no_allocation() {
        assert!(!std::mem::needs_drop::<SlidingWindow>());
        let t0 = Instant::now();
        let mut window = SlidingWindow::new(Duration::from_secs(60), t0);
        for _ in 0..200_000 {
            assert!(window.check_and_record_at(MAX_QUOTA, t0).allowed);
        }
        assert_eq!(window.current, 200_000);
    }

    /// The previous window weighs by the part of it the sliding window still
    /// covers: half a window on, half of a full previous window still counts.
    #[test]
    fn the_previous_window_weighs_as_the_sliding_window_covers_it() {
        let w = Duration::from_secs(60);
        let t0 = Instant::now();
        let mut window = SlidingWindow::new(w, t0);
        for _ in 0..10 {
            assert!(window.check_and_record_at(10, t0).allowed);
        }
        let blocked = window.check_and_record_at(10, t0 + w / 2);
        assert!(!blocked.allowed);
        // At the start of the next window the 10 weigh fully; one of them has
        // left the sliding window a tenth of a window in.
        assert_eq!(blocked.retry_after, Some(36));
        assert!(!window.check_and_record_at(10, t0 + w).allowed);

        let half_on = t0 + w + w / 2;
        let admitted = (0..10)
            .take_while(|_| window.check_and_record_at(10, half_on).allowed)
            .count();
        assert_eq!(admitted, 5);
        // Two windows on, nothing from the first weighs.
        let admitted = (0..20)
            .take_while(|_| window.check_and_record_at(10, t0 + 3 * w).allowed)
            .count();
        assert_eq!(admitted, 10);
    }

    fn with_max_partitions(max_partitions: usize) -> RateLimiter {
        RateLimiter {
            max_partitions,
            ..RateLimiter::new()
        }
    }

    #[test]
    fn a_client_varying_its_key_does_not_lock_a_new_one_out() {
        let limiter = with_max_partitions(1_000);
        for i in 0..5_000 {
            limiter.check("s", &format!("attacker-{i}"), 10, 3600);
        }
        assert!(limiter.check("s", "victim", 10, 3600).allowed);
        assert!(limiter.tables.read()["s"].windows.len() <= 1_000);
    }

    #[test]
    fn a_full_table_does_not_reach_another_scope() {
        let limiter = with_max_partitions(3);
        for key in ["a", "b", "c", "d"] {
            assert!(limiter.check("flooded", key, 10, 3600).allowed);
        }
        assert_eq!(limiter.tables.read()["flooded"].windows.len(), 3);
        assert!(limiter.check("other", "a", 10, 3600).allowed);
        assert_eq!(limiter.tables.read()["other"].windows.len(), 1);
    }

    #[test]
    fn a_full_table_drops_its_least_recently_used_partition() {
        let limiter = with_max_partitions(3);
        for key in ["a", "b", "c"] {
            assert!(limiter.check("s", key, 2, 3600).allowed);
        }
        assert!(limiter.check("s", "a", 2, 3600).allowed);
        assert!(
            !limiter.check("s", "a", 2, 3600).allowed,
            "a is at its quota"
        );
        assert!(limiter.check("s", "d", 2, 3600).allowed);
        let kept: Vec<String> = limiter.tables.read()["s"]
            .windows
            .keys()
            .map(|(k, _)| k.clone())
            .collect();
        assert!(
            !kept.iter().any(|k| k == "b"),
            "the least recently used goes: {kept:?}"
        );
        assert!(
            !limiter.check("s", "a", 2, 3600).allowed,
            "a keeps its count"
        );
    }

    #[test]
    fn a_full_table_is_scanned_once_per_tenth_of_it() {
        let limiter = with_max_partitions(100);
        for i in 0..100 {
            assert!(limiter.check("s", &format!("old-{i}"), 10, 3600).allowed);
        }
        for i in 0..50 {
            assert!(limiter.check("s", &format!("new-{i}"), 10, 3600).allowed);
        }
        assert_eq!(limiter.tables.read()["s"].scans, 5);
    }

    #[test]
    fn a_full_table_drops_expired_windows_first() {
        let limiter = with_max_partitions(2);
        assert!(limiter.check("s", "a", 10, 1).allowed);
        assert!(limiter.check("s", "b", 10, 3600).allowed);
        // A request weighs into the window after its own, so it is gone after two.
        std::thread::sleep(Duration::from_millis(2100));
        assert!(limiter.check("s", "c", 10, 3600).allowed);
        let table = &limiter.tables.read()["s"];
        let kept: Vec<&str> = table.windows.keys().map(|(k, _)| k.as_str()).collect();
        assert!(kept.contains(&"b") && kept.contains(&"c"), "{kept:?}");
    }

    #[test]
    fn a_long_key_is_stored_as_its_digest() {
        let long = "k".repeat(10_000);
        let other = format!("{}x", &long[..9_999]);
        assert_eq!(stored_key(&long).len(), 1 + "sha256:".len() + 64);
        assert_ne!(stored_key(&long), stored_key(&other));
        assert_eq!(stored_key("10.0.0.1"), "10.0.0.1");

        let limiter = RateLimiter::new();
        assert!(limiter.check("s", &long, 1, 60).allowed);
        assert!(!limiter.check("s", &long, 1, 60).allowed);
        assert!(limiter.check("s", &other, 1, 60).allowed);
    }

    #[test]
    fn quota_is_clamped() {
        let limiter = RateLimiter::new();
        // A huge plugin-supplied quota is clamped to MAX_QUOTA.
        let result = limiter.check("scope", "clamp-key", u32::MAX, 60);
        assert!(result.allowed);
        assert_eq!(result.limit, MAX_QUOTA);
    }

    #[test]
    fn huge_window_does_not_panic() {
        let limiter = RateLimiter::new();
        // u64::MAX seconds would overflow Instant arithmetic if not clamped.
        let result = limiter.check("scope", "big-window", 5, u64::MAX);
        assert!(result.allowed);
    }

    #[test]
    fn test_basic_rate_limiting() {
        let limiter = RateLimiter::new();

        // Allow first 3 requests
        for i in 0..3 {
            let result = limiter.check("scope", "test-key", 3, 60);
            assert!(result.allowed, "request {} should be allowed", i);
            assert_eq!(result.remaining, 2 - i);
            assert_eq!(result.limit, 3);
        }

        // Block 4th request
        let result = limiter.check("scope", "test-key", 3, 60);
        assert!(!result.allowed, "request 4 should be blocked");
        assert_eq!(result.remaining, 0);
        assert!(result.retry_after.is_some());
    }

    #[test]
    fn test_different_keys() {
        let limiter = RateLimiter::new();

        // Each key has its own quota
        let result1 = limiter.check("scope", "key1", 2, 60);
        let result2 = limiter.check("scope", "key2", 2, 60);

        assert!(result1.allowed);
        assert!(result2.allowed);
        assert_eq!(result1.remaining, 1);
        assert_eq!(result2.remaining, 1);
    }

    #[test]
    fn a_short_window_does_not_prune_a_long_one_on_the_same_key() {
        let limiter = RateLimiter::new();
        for _ in 0..2 {
            assert!(limiter.check("scope", "client", 2, 3600).allowed);
        }
        std::thread::sleep(Duration::from_millis(1100));
        assert!(limiter.check("scope", "client", 100, 1).allowed);

        assert!(!limiter.check("scope", "client", 2, 3600).allowed);
    }

    #[test]
    fn cleanup_keeps_a_window_while_its_requests_count() {
        let limiter = RateLimiter::with_cleanup_interval(Duration::from_millis(50));
        assert!(limiter.check("scope", "client", 1, 3600).allowed);
        std::thread::sleep(Duration::from_millis(100));
        limiter.check("scope", "someone-else", 1, 3600);

        assert!(!limiter.check("scope", "client", 1, 3600).allowed);
    }

    #[test]
    fn cleanup_removes_a_window_once_its_requests_expired() {
        let limiter = RateLimiter::with_cleanup_interval(Duration::from_millis(50));
        assert!(limiter.check("scope", "client", 1, 1).allowed);
        std::thread::sleep(Duration::from_millis(2100));
        limiter.check("scope", "someone-else", 1, 3600);

        assert_eq!(limiter.stats().active_keys, 1);
    }

    #[test]
    fn test_stats() {
        let limiter = RateLimiter::new();

        limiter.check("scope", "key1", 10, 60);
        limiter.check("scope", "key2", 10, 60);
        limiter.check("scope", "key3", 10, 60);

        let stats = limiter.stats();
        assert_eq!(stats.active_keys, 3);
    }
}
