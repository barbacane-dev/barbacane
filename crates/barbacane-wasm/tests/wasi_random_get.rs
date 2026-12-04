//! `random_get` called from a real plugin instance, through the linker: it
//! fills the buffer the plugin names with bytes from the host's random number
//! generator.

use barbacane_wasm::{PluginInstance, PluginLimits, WasmEngine};

/// Calls `random_get` for 64 bytes at offset 1028, stores its result code at
/// 1024, and passes code and bytes out with `host_set_output`.
const MODULE: &str = r#"(module
  (import "wasi_snapshot_preview1" "random_get" (func $random_get (param i32 i32) (result i32)))
  (import "barbacane" "host_set_output" (func $set_output (param i32 i32)))
  (memory (export "memory") 1)
  (func (export "alloc") (param i32) (result i32) (i32.const 512))
  (func (export "init") (param i32 i32) (result i32) (i32.const 0))
  (func (export "dispatch") (param i32 i32) (result i32)
    (local $rc i32)
    (local.set $rc (call $random_get (i32.const 1028) (i32.const 64)))
    (i32.store (i32.const 1024) (local.get $rc))
    (call $set_output (i32.const 1024) (i32.const 68))
    (local.get $rc))
)"#;

/// The 64 bytes `random_get` wrote, in a fresh instance.
fn random_bytes() -> Vec<u8> {
    let engine = WasmEngine::new().expect("engine");
    let wasm = wat::parse_str(MODULE).expect("valid WAT");
    let module = engine
        .compile(&wasm, "random-test".into(), "0.1.0".into(), false)
        .expect("compile");
    let mut plugin = PluginInstance::new(&module, PluginLimits::default()).expect("instantiate");
    assert_eq!(
        plugin.dispatch(b"{}").expect("dispatch"),
        0,
        "random_get failed"
    );
    let output = plugin.take_output();
    assert_eq!(output.len(), 68, "code and bytes");
    output[4..].to_vec()
}

#[test]
fn random_get_fills_the_buffer_with_fresh_random_bytes() {
    let first = random_bytes();
    let second = random_bytes();
    // 64 random bytes are all zero, or equal to another 64, with probability 2^-512.
    assert_ne!(first, vec![0; 64]);
    assert_ne!(first, second);
}
