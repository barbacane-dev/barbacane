//! Local file cache for downloaded remote plugins.
//!
//! Cache layout:
//! ```text
//! ~/.barbacane/cache/plugins/<sha256-of-url>/
//!   plugin.wasm
//!   plugin.toml        (optional)
//!   metadata.json
//! ```

use std::path::PathBuf;

use aws_lc_rs::digest::{digest, SHA256};

use crate::error::CompileError;

/// Cached plugin data.
pub struct CachedPlugin {
    /// WASM binary content.
    pub wasm_bytes: Vec<u8>,
    /// Raw plugin.toml content (if available).
    pub plugin_toml: Option<String>,
}

/// Plugin download cache backed by the local filesystem.
pub struct PluginCache {
    cache_dir: PathBuf,
}

impl PluginCache {
    /// Create a new cache rooted at `~/.barbacane/cache/plugins/`.
    pub fn new() -> Result<Self, CompileError> {
        let home = home::home_dir().ok_or_else(|| {
            CompileError::PluginResolution("could not determine home directory".to_string())
        })?;
        let cache_dir = home.join(".barbacane").join("cache").join("plugins");
        std::fs::create_dir_all(&cache_dir).map_err(|e| {
            CompileError::PluginResolution(format!(
                "failed to create plugin cache directory {}: {e}",
                cache_dir.display()
            ))
        })?;
        Ok(Self { cache_dir })
    }

    /// Create a cache at a custom path (for testing).
    #[cfg(test)]
    pub fn with_dir(cache_dir: PathBuf) -> Result<Self, CompileError> {
        std::fs::create_dir_all(&cache_dir).map_err(|e| {
            CompileError::PluginResolution(format!(
                "failed to create plugin cache directory {}: {e}",
                cache_dir.display()
            ))
        })?;
        Ok(Self { cache_dir })
    }

    /// Compute the cache key (SHA-256 of the URL).
    fn cache_key(url: &str) -> String {
        hex::encode(digest(&SHA256, url.as_bytes()))
    }

    /// Directory for a specific cached plugin.
    fn entry_dir(&self, url: &str) -> PathBuf {
        self.cache_dir.join(Self::cache_key(url))
    }

    /// Look up a cached plugin whose wasm matches `wasm_sha256`, and whose
    /// `plugin.toml`, if the entry holds one, matches `toml_sha256`. `None`
    /// on a miss, a mismatch, or a cached `plugin.toml` the caller did not pin.
    pub fn get(
        &self,
        url: &str,
        wasm_sha256: &str,
        toml_sha256: Option<&str>,
    ) -> Option<CachedPlugin> {
        let dir = self.entry_dir(url);
        let wasm_bytes = std::fs::read(dir.join("plugin.wasm")).ok()?;
        let actual = hex::encode(digest(&SHA256, &wasm_bytes));
        if actual != wasm_sha256 {
            tracing::warn!(
                url,
                expected = wasm_sha256,
                actual,
                "cached plugin checksum mismatch, will re-download"
            );
            return None;
        }

        let plugin_toml = std::fs::read_to_string(dir.join("plugin.toml")).ok();
        match (&plugin_toml, toml_sha256) {
            (None, None) => {}
            (Some(toml), Some(expected))
                if hex::encode(digest(&SHA256, toml.as_bytes())) == expected => {}
            _ => {
                tracing::warn!(
                    url,
                    "cached plugin.toml is not the pinned one, will re-download"
                );
                return None;
            }
        }

        Some(CachedPlugin {
            wasm_bytes,
            plugin_toml,
        })
    }

    /// Store a downloaded plugin in the cache.
    pub fn put(
        &self,
        url: &str,
        wasm_bytes: &[u8],
        plugin_toml: Option<&str>,
    ) -> Result<(), CompileError> {
        let dir = self.entry_dir(url);
        std::fs::create_dir_all(&dir).map_err(|e| {
            CompileError::PluginResolution(format!(
                "failed to create cache entry {}: {e}",
                dir.display()
            ))
        })?;

        std::fs::write(dir.join("plugin.wasm"), wasm_bytes).map_err(|e| {
            CompileError::PluginResolution(format!("failed to write cached plugin wasm: {e}"))
        })?;

        if let Some(toml_content) = plugin_toml {
            std::fs::write(dir.join("plugin.toml"), toml_content).map_err(|e| {
                CompileError::PluginResolution(format!("failed to write cached plugin.toml: {e}"))
            })?;
        }

        // Write metadata
        let metadata = serde_json::json!({
            "url": url,
            "sha256": hex::encode(digest(&SHA256, wasm_bytes)),
            "downloaded_at": chrono::Utc::now().to_rfc3339(),
        });
        std::fs::write(
            dir.join("metadata.json"),
            serde_json::to_string_pretty(&metadata)
                .expect("metadata JSON serialization is infallible"),
        )
        .map_err(|e| {
            CompileError::PluginResolution(format!("failed to write cache metadata: {e}"))
        })?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const URL: &str = "https://example.com/plugin.wasm";
    const WASM: [u8; 8] = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    const TOML: &str = "[plugin]\nname = \"test\"\nversion = \"1.0.0\"\ntype = \"middleware\"";

    fn test_cache() -> (TempDir, PluginCache) {
        let temp = TempDir::new().expect("tempdir");
        let cache = PluginCache::with_dir(temp.path().join("cache")).expect("cache");
        (temp, cache)
    }

    fn sha(bytes: &[u8]) -> String {
        hex::encode(digest(&SHA256, bytes))
    }

    #[test]
    fn cache_miss_returns_none() {
        let (_temp, cache) = test_cache();
        assert!(cache.get(URL, &sha(&WASM), None).is_none());
    }

    #[test]
    fn a_pinned_entry_is_served_with_its_pinned_plugin_toml() {
        let (_temp, cache) = test_cache();
        cache.put(URL, &WASM, Some(TOML)).expect("put");

        let cached = cache
            .get(URL, &sha(&WASM), Some(&sha(TOML.as_bytes())))
            .expect("cache hit");
        assert_eq!(cached.wasm_bytes, WASM);
        assert_eq!(cached.plugin_toml.as_deref(), Some(TOML));
    }

    #[test]
    fn a_wasm_that_is_not_the_pinned_one_is_a_miss() {
        let (_temp, cache) = test_cache();
        cache.put(URL, &WASM, None).expect("put");

        assert!(cache.get(URL, "deadbeef", None).is_none());
        assert!(cache.get(URL, &sha(&WASM), None).is_some());
    }

    #[test]
    fn a_cached_plugin_toml_is_served_only_when_pinned() {
        let (_temp, cache) = test_cache();
        cache.put(URL, &WASM, Some(TOML)).expect("put");

        assert!(
            cache.get(URL, &sha(&WASM), None).is_none(),
            "an unpinned plugin.toml"
        );
        assert!(
            cache.get(URL, &sha(&WASM), Some("deadbeef")).is_none(),
            "another plugin.toml"
        );
    }

    #[test]
    fn a_plugin_toml_written_into_the_cache_is_not_served() {
        let (temp, cache) = test_cache();
        cache.put(URL, &WASM, Some(TOML)).expect("put");
        let entry = temp.path().join("cache").join(PluginCache::cache_key(URL));
        std::fs::write(entry.join("plugin.toml"), "[plugin]\nbody_access = true\n")
            .expect("tamper");

        assert!(cache
            .get(URL, &sha(&WASM), Some(&sha(TOML.as_bytes())))
            .is_none());
    }

    #[test]
    fn a_pinned_plugin_toml_missing_from_the_entry_is_a_miss() {
        let (_temp, cache) = test_cache();
        cache.put(URL, &WASM, None).expect("put");

        assert!(cache
            .get(URL, &sha(&WASM), Some(&sha(TOML.as_bytes())))
            .is_none());
        let cached = cache.get(URL, &sha(&WASM), None).expect("cache hit");
        assert!(cached.plugin_toml.is_none());
    }
}
