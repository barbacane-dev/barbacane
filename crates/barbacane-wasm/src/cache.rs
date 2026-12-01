//! The host cache behind `host_cache_get` and `host_cache_set`.
//!
//! Entries are kept per scope, the configured plugin instance that wrote them
//! (plugin name and configuration), and expire after their TTL. Each scope
//! reads and writes only its own entries.

use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::pool::InstanceKey;

/// Upper bound on an entry's TTL. The TTL is plugin-controlled, so it is clamped
/// before being fed into `Instant + Duration` arithmetic to avoid an
/// overflow panic on an absurd value (1 year is well beyond any sane cache TTL).
const MAX_TTL_SECS: u64 = 366 * 24 * 60 * 60;

/// Upper bound on the number of cached entries, over every scope. A plugin can
/// write arbitrary keys, so the cache is capped to bound host memory; inserts
/// past the cap evict as [`Entries::make_room`] says.
const MAX_CACHE_ENTRIES: usize = 10_000;

/// Upper bound on the bytes the cache holds: keys, headers and bodies. Inserts
/// past it evict as the entry cap does.
const MAX_CACHE_BYTES: usize = 256 * 1024 * 1024;

/// The largest entry the cache stores, in bytes; a larger one is not stored.
const MAX_ENTRY_BYTES: usize = 8 * 1024 * 1024;

/// A cached response entry.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CacheEntry {
    /// The cached response status code.
    pub status: u16,
    /// The cached response header fields, each with its values.
    pub headers: barbacane_plugin_sdk::types::ResponseHeaders,
    /// The cached response body (binary-safe via base64 in JSON).
    #[serde(with = "barbacane_plugin_sdk::types::base64_body")]
    pub body: Option<Vec<u8>>,
    /// The stored request's value of each header the response's `Vary` names,
    /// `None` where it had none. The cache plugin serves the entry only to
    /// requests with the same values.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub selecting: HashMap<String, Option<String>>,
    /// Cache metadata for debugging.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<CacheMetadata>,
}

/// Cache metadata for debugging and headers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CacheMetadata {
    /// When the entry was created (Unix timestamp).
    pub created_at: u64,
    /// When the entry expires (Unix timestamp).
    pub expires_at: u64,
    /// Remaining TTL in seconds.
    pub ttl_remaining: u64,
}

/// Internal cache entry with expiration.
struct InternalEntry {
    entry: CacheEntry,
    expires_at: Instant,
    created_at: Instant,
    _ttl_secs: u64,
    /// What the entry counts against [`MAX_CACHE_BYTES`].
    size: usize,
}

/// The bytes an entry holds: its key, header names and values, body, and the
/// request values its `Vary` names.
fn entry_size(key: &str, entry: &CacheEntry) -> usize {
    let headers: usize = entry
        .headers
        .iter()
        .map(|(k, values)| k.len() + values.iter().map(String::len).sum::<usize>())
        .sum();
    let selecting: usize = entry
        .selecting
        .iter()
        .map(|(k, v)| k.len() + v.as_ref().map_or(0, String::len))
        .sum();
    key.len() + headers + selecting + entry.body.as_ref().map_or(0, Vec::len)
}

/// How much the cache holds.
#[derive(Debug, Clone, Copy)]
struct Limits {
    entries: usize,
    bytes: usize,
    entry_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            entries: MAX_CACHE_ENTRIES,
            bytes: MAX_CACHE_BYTES,
            entry_bytes: MAX_ENTRY_BYTES,
        }
    }
}

/// The entries of one scope, with the bytes they hold.
#[derive(Default)]
struct Scope {
    map: HashMap<String, InternalEntry>,
    bytes: usize,
}

impl Scope {
    /// The keys, the entry closest to expiry first.
    fn by_expiry(&self) -> Vec<String> {
        let mut keys: Vec<(Instant, &String)> =
            self.map.iter().map(|(k, v)| (v.expires_at, k)).collect();
        keys.sort_unstable();
        keys.into_iter().map(|(_, k)| k.clone()).collect()
    }
}

/// The entries of every scope, with their totals.
#[derive(Default)]
struct Entries {
    scopes: HashMap<InstanceKey, Scope>,
    len: usize,
    bytes: usize,
}

impl Entries {
    fn get(&self, scope: &InstanceKey, key: &str) -> Option<&InternalEntry> {
        self.scopes.get(scope)?.map.get(key)
    }

    fn insert(&mut self, scope: &InstanceKey, key: &str, entry: InternalEntry) {
        let table = self.scopes.entry(scope.clone()).or_default();
        table.bytes += entry.size;
        self.bytes += entry.size;
        self.len += 1;
        table.map.insert(key.to_string(), entry);
    }

    fn remove(&mut self, scope: &InstanceKey, key: &str) {
        let Some(table) = self.scopes.get_mut(scope) else {
            return;
        };
        if let Some(old) = table.map.remove(key) {
            table.bytes -= old.size;
            self.bytes -= old.size;
            self.len -= 1;
        }
        if table.map.is_empty() {
            self.scopes.remove(scope);
        }
    }

    /// Keep the scopes `keep` accepts, with their entries.
    fn retain_scopes(&mut self, keep: impl Fn(&InstanceKey) -> bool) {
        self.scopes.retain(|scope, _| keep(scope));
        self.recount();
    }

    fn remove_expired(&mut self, now: Instant) {
        for table in self.scopes.values_mut() {
            table.map.retain(|_, v| v.expires_at > now);
            table.bytes = table.map.values().map(|v| v.size).sum();
        }
        self.scopes.retain(|_, table| !table.map.is_empty());
        self.recount();
    }

    fn recount(&mut self) {
        self.len = self.scopes.values().map(|t| t.map.len()).sum();
        self.bytes = self.scopes.values().map(|t| t.bytes).sum();
    }

    /// Evict until an entry of `size` bytes fits. Expired entries go first;
    /// then the scopes holding the most entries (or bytes, whichever is short)
    /// give up their entries closest to expiry, down to a common level, so a
    /// scope never loses an entry to one that holds less.
    fn make_room(&mut self, size: usize, now: Instant, limits: Limits) {
        let full =
            |e: &Self| e.len >= limits.entries || e.bytes.saturating_add(size) > limits.bytes;
        if !full(self) {
            return;
        }
        self.remove_expired(now);
        if self.len >= limits.entries {
            self.level_down(self.len + 1 - limits.entries, |t| t.map.len());
        }
        let excess = self.bytes.saturating_add(size).saturating_sub(limits.bytes);
        if excess > 0 {
            self.level_down(excess, |t| t.bytes);
        }
    }

    /// Free at least `need` of what `usage` measures, from the scopes using
    /// the most, each down to the same level.
    fn level_down(&mut self, need: usize, usage: impl Fn(&Scope) -> usize) {
        let mut usages: Vec<usize> = self.scopes.values().map(&usage).collect();
        usages.sort_unstable_by(|a, b| b.cmp(a));
        let level = water_level(&usages, need);
        let over: Vec<InstanceKey> = self
            .scopes
            .iter()
            .filter(|(_, table)| usage(table) > level)
            .map(|(scope, _)| scope.clone())
            .collect();
        for scope in over {
            let order = self.scopes.get(&scope).map(Scope::by_expiry);
            for key in order.unwrap_or_default() {
                if self.scopes.get(&scope).map_or(0, &usage) <= level {
                    break;
                }
                self.remove(&scope, &key);
            }
        }
    }
}

/// The highest level such that lowering every usage above it to it frees at
/// least `need`; `usages` are sorted largest first.
fn water_level(usages: &[usize], need: usize) -> usize {
    let mut sum = 0usize;
    for (i, &usage) in usages.iter().enumerate() {
        sum = sum.saturating_add(usage);
        let next = usages.get(i + 1).copied().unwrap_or(0);
        if sum >= need {
            let level = (sum - need) / (i + 1);
            if level >= next {
                return level;
            }
        }
    }
    0
}

/// Result of a cache lookup.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CacheResult {
    /// Whether there was a cache hit.
    pub hit: bool,
    /// The cached entry (only set on hit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<CacheEntry>,
}

/// Thread-safe response cache.
#[derive(Clone)]
pub struct ResponseCache {
    /// Cached entries by key.
    entries: Arc<RwLock<Entries>>,
    limits: Limits,
    /// Cleanup interval.
    cleanup_interval: Duration,
    /// Last cleanup time.
    last_cleanup: Arc<RwLock<Instant>>,
}

impl Default for ResponseCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ResponseCache {
    /// Create a new response cache.
    pub fn new() -> Self {
        Self {
            entries: Arc::new(RwLock::new(Entries::default())),
            limits: Limits::default(),
            cleanup_interval: Duration::from_secs(60),
            last_cleanup: Arc::new(RwLock::new(Instant::now())),
        }
    }

    /// The entry `scope` stored under `key`.
    pub fn get(&self, scope: &InstanceKey, key: &str) -> CacheResult {
        self.maybe_cleanup();

        let entries = self.entries.read();
        let now = Instant::now();

        if let Some(internal) = entries.get(scope, key) {
            if internal.expires_at > now {
                // Cache hit
                let ttl_remaining = internal.expires_at.saturating_duration_since(now).as_secs();
                let now_unix = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);

                let mut entry = internal.entry.clone();
                entry.metadata = Some(CacheMetadata {
                    created_at: now_unix.saturating_sub(internal.created_at.elapsed().as_secs()),
                    expires_at: now_unix.saturating_add(ttl_remaining),
                    ttl_remaining,
                });

                return CacheResult {
                    hit: true,
                    entry: Some(entry),
                };
            }
        }

        // Cache miss
        CacheResult {
            hit: false,
            entry: None,
        }
    }

    /// Store `entry` under `key` in `scope` for `ttl_secs`.
    pub fn set(&self, scope: &InstanceKey, key: &str, entry: CacheEntry, ttl_secs: u64) {
        let now = Instant::now();
        // Clamp the plugin-controlled TTL and use checked arithmetic so a huge
        // value can't overflow-panic `Instant + Duration`.
        let ttl_secs = ttl_secs.min(MAX_TTL_SECS);
        let expires_at = now
            .checked_add(Duration::from_secs(ttl_secs))
            .unwrap_or(now);

        let size = entry_size(key, &entry);
        if size > self.limits.entry_bytes {
            return;
        }
        let internal = InternalEntry {
            entry,
            expires_at,
            created_at: now,
            _ttl_secs: ttl_secs,
            size,
        };

        let mut entries = self.entries.write();
        entries.remove(scope, key);
        entries.make_room(size, now, self.limits);
        entries.insert(scope, key, internal);
    }

    /// Remove the entry `scope` stored under `key`.
    pub fn invalidate(&self, scope: &InstanceKey, key: &str) {
        self.entries.write().remove(scope, key);
    }

    /// Drop the entries of every scope not in `used`.
    pub fn retain_scopes(&self, used: &std::collections::HashSet<InstanceKey>) {
        self.entries
            .write()
            .retain_scopes(|scope| used.contains(scope));
    }

    /// Clear all cache entries.
    pub fn clear(&self) {
        *self.entries.write() = Entries::default();
    }

    /// Periodically clean up expired entries.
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

                if let Some(mut entries) = self.entries.try_write() {
                    entries.remove_expired(now);
                }
            }
        }
    }

    /// Get cache statistics.
    pub fn stats(&self) -> CacheStats {
        let entries = self.entries.read();
        let now = Instant::now();
        let valid_count = entries
            .scopes
            .values()
            .flat_map(|table| table.map.values())
            .filter(|e| e.expires_at > now)
            .count();

        CacheStats {
            total_entries: entries.len,
            valid_entries: valid_count,
            bytes: entries.bytes,
        }
    }
}

/// Cache statistics.
#[derive(Debug, Clone)]
pub struct CacheStats {
    /// Total number of entries (including expired).
    pub total_entries: usize,
    /// Number of non-expired entries.
    pub valid_entries: usize,
    /// Bytes the entries hold.
    pub bytes: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(name: &str) -> InstanceKey {
        InstanceKey::new(name, &serde_json::json!({}))
    }

    fn small(limits: Limits) -> ResponseCache {
        ResponseCache {
            limits,
            ..ResponseCache::new()
        }
    }

    /// A full cache evicts from the scopes holding the most, so flooding one
    /// scope with keys evicts that scope's entries, not another's, whichever
    /// expire first.
    #[test]
    fn a_scope_does_not_lose_entries_to_one_holding_more() {
        let (auth, flood) = (scope("ldap-auth"), scope("cache"));

        let cache = small(Limits {
            entries: 10,
            bytes: 1_000_000,
            entry_bytes: 1_000,
        });
        cache.set(&auth, "alice", body(1), 10);
        cache.set(&auth, "bob", body(1), 10);
        for i in 0..20 {
            cache.set(&flood, &format!("/items?{i}"), body(1), 60);
        }
        assert_eq!(cache.stats().total_entries, 10);
        assert!(cache.get(&auth, "alice").hit && cache.get(&auth, "bob").hit);

        let cache = small(Limits {
            entries: 100,
            bytes: 1_000,
            entry_bytes: 400,
        });
        cache.set(&auth, "alice", body(50), 10);
        for i in 0..10 {
            cache.set(&flood, &format!("/items?{i}"), body(300), 60);
        }
        assert!(cache.stats().bytes <= 1_000, "{:?}", cache.stats());
        assert!(cache.get(&auth, "alice").hit);
        assert!(cache.get(&flood, "/items?9").hit);
    }

    #[test]
    fn a_scope_reads_only_its_own_entries_and_dropped_scopes_go() {
        let cache = ResponseCache::new();
        cache.set(&scope("a"), "key", body(1), 60);
        cache.set(&scope("b"), "key", body(2), 60);
        assert_eq!(
            cache
                .get(&scope("a"), "key")
                .entry
                .unwrap()
                .body
                .unwrap()
                .len(),
            1
        );
        assert!(!cache.get(&scope("c"), "key").hit);

        cache.retain_scopes(&std::collections::HashSet::from([scope("b")]));
        assert!(!cache.get(&scope("a"), "key").hit);
        assert!(cache.get(&scope("b"), "key").hit);
        assert_eq!(cache.stats().total_entries, 1);
    }

    #[test]
    fn the_water_level_frees_what_is_needed_from_the_largest_first() {
        assert_eq!(water_level(&[10, 2], 3), 7);
        assert_eq!(water_level(&[5, 5], 1), 4);
        assert_eq!(water_level(&[9, 3, 1], 9), 1);
        assert_eq!(water_level(&[1], 5), 0);
    }

    fn body(bytes: usize) -> CacheEntry {
        CacheEntry {
            status: 200,
            headers: Default::default(),
            body: Some(vec![b'x'; bytes]),
            selecting: HashMap::new(),
            metadata: None,
        }
    }

    #[test]
    fn the_cache_holds_a_bounded_number_of_bytes() {
        let cache = ResponseCache {
            limits: Limits {
                entries: 100,
                bytes: 1_000,
                entry_bytes: 400,
            },
            ..ResponseCache::new()
        };

        cache.set(&scope("a"), "too-big", body(401), 60);
        assert!(
            !cache.get(&scope("a"), "too-big").hit,
            "an entry over the entry limit"
        );

        cache.set(&scope("a"), "a", body(300), 10);
        cache.set(&scope("a"), "b", body(300), 30);
        cache.set(&scope("a"), "c", body(300), 20);
        cache.set(&scope("a"), "d", body(300), 40);
        assert!(cache.stats().bytes <= 1_000, "{:?}", cache.stats());
        assert!(
            !cache.get(&scope("a"), "a").hit,
            "the entry closest to expiry is evicted"
        );
        for key in ["b", "c", "d"] {
            assert!(cache.get(&scope("a"), key).hit, "{key}");
        }

        cache.set(&scope("a"), "b", body(10), 30);
        // Each entry counts its one-byte key with its body.
        assert_eq!(cache.stats().bytes, 301 + 301 + 11);
        cache.invalidate(&scope("a"), "c");
        assert_eq!(cache.stats().bytes, 301 + 11);
    }

    #[test]
    fn test_cache_miss() {
        let cache = ResponseCache::new();
        let result = cache.get(&scope("a"), "test-key");
        assert!(!result.hit);
        assert!(result.entry.is_none());
    }

    #[test]
    fn test_cache_hit() {
        let cache = ResponseCache::new();

        let entry = CacheEntry {
            status: 200,
            headers: Default::default(),
            body: Some(b"test body".to_vec()),
            selecting: HashMap::new(),
            metadata: None,
        };

        cache.set(&scope("a"), "test-key", entry, 60);

        let result = cache.get(&scope("a"), "test-key");
        assert!(result.hit);
        assert!(result.entry.is_some());
        let cached = result.entry.unwrap();
        assert_eq!(cached.status, 200);
        assert_eq!(cached.body, Some(b"test body".to_vec()));
    }

    #[test]
    fn cache_entry_count_is_bounded() {
        let cache = ResponseCache::new();
        let entry = CacheEntry {
            status: 200,
            headers: Default::default(),
            body: None,
            selecting: HashMap::new(),
            metadata: None,
        };
        // Write more distinct keys than the cap, all with a live TTL.
        for i in 0..(MAX_CACHE_ENTRIES + 100) {
            cache.set(&scope("a"), &format!("key-{i}"), entry.clone(), 3600);
        }
        assert!(
            cache.stats().total_entries <= MAX_CACHE_ENTRIES,
            "cache grew past the cap: {}",
            cache.stats().total_entries
        );
    }

    #[test]
    fn test_cache_invalidate() {
        let cache = ResponseCache::new();

        let entry = CacheEntry {
            status: 200,
            headers: Default::default(),
            body: None,
            selecting: HashMap::new(),
            metadata: None,
        };

        cache.set(&scope("a"), "test-key", entry, 60);
        assert!(cache.get(&scope("a"), "test-key").hit);

        cache.invalidate(&scope("a"), "test-key");
        assert!(!cache.get(&scope("a"), "test-key").hit);
    }

    #[test]
    fn test_cache_stats() {
        let cache = ResponseCache::new();

        let entry = CacheEntry {
            status: 200,
            headers: Default::default(),
            body: None,
            selecting: HashMap::new(),
            metadata: None,
        };

        cache.set(&scope("a"), "key1", entry.clone(), 60);
        cache.set(&scope("a"), "key2", entry.clone(), 60);
        cache.set(&scope("a"), "key3", entry, 60);

        let stats = cache.stats();
        assert_eq!(stats.total_entries, 3);
        assert_eq!(stats.valid_entries, 3);
    }

    #[test]
    fn test_cache_binary_body_roundtrip() {
        let cache = ResponseCache::new();

        let binary_body = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]; // PNG header
        let entry = CacheEntry {
            status: 200,
            headers: std::collections::BTreeMap::from([(
                "content-type".to_string(),
                vec!["image/png".to_string()],
            )]),
            body: Some(binary_body.clone()),
            selecting: HashMap::new(),
            metadata: None,
        };

        cache.set(&scope("a"), "binary-key", entry, 60);
        let cached = cache.get(&scope("a"), "binary-key").entry.unwrap();
        assert_eq!(cached.body, Some(binary_body));
    }

    #[test]
    fn test_cache_entry_json_roundtrip() {
        // CacheEntry uses base64_body for JSON — verify roundtrip
        let entry = CacheEntry {
            status: 200,
            headers: Default::default(),
            body: Some(vec![0x00, 0xFF, 0x80]),
            selecting: HashMap::new(),
            metadata: None,
        };
        let json = serde_json::to_string(&entry).unwrap();
        let decoded: CacheEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.body, entry.body);
    }

    #[test]
    fn test_cache_entry_json_none_body() {
        let entry = CacheEntry {
            status: 204,
            headers: Default::default(),
            body: None,
            selecting: HashMap::new(),
            metadata: None,
        };
        let json = serde_json::to_string(&entry).unwrap();
        let decoded: CacheEntry = serde_json::from_str(&json).unwrap();
        assert!(decoded.body.is_none());
    }

    /// The request values the cache plugin stores beside a response, for the
    /// headers its `Vary` names, come back from `get` as they were set.
    #[test]
    fn an_entry_keeps_the_request_values_its_vary_names() {
        let cache = ResponseCache::new();
        let selecting = serde_json::json!({"cookie": "session=alice", "accept-language": null});
        let entry: CacheEntry = serde_json::from_value(serde_json::json!({
            "status": 200,
            "headers": {"vary": ["Cookie, Accept-Language"]},
            "body": null,
            "selecting": selecting,
        }))
        .unwrap();

        cache.set(&scope("a"), "GET:/page", entry, 60);

        let got = serde_json::to_value(cache.get(&scope("a"), "GET:/page")).unwrap();
        assert_eq!(got["entry"]["selecting"], selecting, "{got}");
    }
}
