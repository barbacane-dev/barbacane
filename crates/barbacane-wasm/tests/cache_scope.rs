//! A plugin instance reads and writes only the host cache entries of plugin
//! entries with its name and configuration.

use std::sync::Arc;

use barbacane_wasm::{InstanceKey, InstancePool, PluginLimits, ResponseCache, WasmEngine};
use serde_json::json;

const KEY: &str = "GET:/items";
const ENTRY: &str = r#"{"status":200,"headers":{},"body":null}"#;
/// What `host_cache_get` returns for a miss: the length of `{"hit":false}`.
const MISS: i32 = 13;

/// A plugin whose `dispatch` looks `KEY` up, stores `ENTRY` under it, and
/// returns the length of the lookup's result.
fn caching_module() -> String {
    let escape = |s: &str| -> String { s.bytes().map(|b| format!("\\{b:02x}")).collect() };
    format!(
        r#"(module
  (import "barbacane" "host_cache_get" (func $get (param i32 i32) (result i32)))
  (import "barbacane" "host_cache_set" (func $set (param i32 i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 1024) "{key}")
  (data (i32.const 2048) "{entry}")
  (func (export "alloc") (param i32) (result i32) (i32.const 8192))
  (func (export "init") (param i32 i32) (result i32) (i32.const 0))
  (func (export "dispatch") (param i32 i32) (result i32)
    (local $found i32)
    (local.set $found (call $get (i32.const 1024) (i32.const {key_len})))
    (drop (call $set (i32.const 1024) (i32.const {key_len}) (i32.const 2048) (i32.const {entry_len}) (i32.const 60)))
    (local.get $found)))"#,
        key = escape(KEY),
        entry = escape(ENTRY),
        key_len = KEY.len(),
        entry_len = ENTRY.len(),
    )
}

/// A pool running the caching plugin, as `name`, over `cache`.
fn pool(name: &str, cache: &ResponseCache) -> InstancePool {
    let engine = Arc::new(WasmEngine::new().expect("engine"));
    let pool = InstancePool::with_all_options(
        Arc::clone(&engine),
        PluginLimits::default(),
        None,
        None,
        None,
        Some(cache.clone()),
        None,
        None,
        None,
    );
    let wasm = wat::parse_str(caching_module()).expect("valid WAT");
    let module = engine
        .compile(&wasm, name.into(), "0.1.0".into(), false)
        .expect("compile");
    pool.register_module(module);
    pool
}

/// The length of the lookup's result when `pool`'s plugin runs with `config`.
fn lookup(pool: &InstancePool, name: &str, config: &serde_json::Value) -> i32 {
    let key = InstanceKey::new(name, config);
    pool.register_config(key.clone(), config.to_string().into_bytes());
    let mut instance = pool.get_instance(&key).expect("instance");
    instance.dispatch(b"{}").expect("dispatch")
}

#[test]
fn an_entry_is_read_only_by_the_plugin_and_configuration_that_wrote_it() {
    let cache = ResponseCache::new();
    let cacher = pool("cacher", &cache);
    let short = json!({"ttl": 10});

    assert_eq!(lookup(&cacher, "cacher", &short), MISS);
    assert!(
        lookup(&cacher, "cacher", &short) > MISS,
        "the same configuration reads its entry"
    );
    assert_eq!(
        lookup(&cacher, "cacher", &json!({"ttl": 20})),
        MISS,
        "another configuration of the plugin does not"
    );
    assert_eq!(
        lookup(&pool("other", &cache), "other", &short),
        MISS,
        "another plugin does not"
    );
}
