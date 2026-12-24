//! Every host function a plugin can import, called with integer arguments the
//! fuzzer picks: pointers, lengths, levels, file descriptors, clock ids. A host
//! function must refuse arguments that name memory outside the plugin's (an
//! error code, a no-op or a trap); it must not panic, since a panic unwinds out
//! of the plugin call into the gateway's worker thread.
//!
//! `crates/barbacane-wasm/tests/hostile_host_abi.rs` calls each function with
//! fixed edge cases; this target explores the values between them and
//! combinations of them across a function's parameters.
//!
//! Each function gets one module, compiled once, whose `dispatch` reads the
//! function's integer arguments from its input and makes the one call. An input
//! is a byte choosing the function, then its integer arguments in order, as
//! little-endian `i32`s, a missing byte reading as 0; `i64` and `f64`
//! parameters take 1. A `*_read_result` call is preceded by
//! `host_uuid_generate`, so `host_uuid_read_result` has a pending result to
//! write.
//!
//! Run: `cargo +nightly fuzz run wasm_host_memory`

#![no_main]

use std::sync::OnceLock;

use barbacane_wasm::{PluginInstance, PluginLimits, WasmEngine, WasmError};
use libfuzzer_sys::fuzz_target;

#[path = "../../crates/barbacane-wasm/tests/host_abi/mod.rs"]
mod host_abi;
use host_abi::{HostFn, HOST_FNS, P};

/// The most integer arguments a host function takes.
const MAX_ARGS: usize = 8;

type NewInstance = Box<dyn Fn() -> Result<PluginInstance, WasmError> + Send + Sync>;

fn module(f: &HostFn) -> String {
    let (module, name, params, result) = f;
    let types: Vec<&str> = params
        .iter()
        .map(|p| match p {
            P::Ptr | P::Len | P::I32 => "i32",
            P::I64 => "i64",
            P::F64 => "f64",
        })
        .collect();
    let mut next = 0;
    let args: Vec<String> = params
        .iter()
        .map(|p| match p {
            P::Ptr | P::Len | P::I32 => {
                let load = format!("(i32.load offset={} (local.get 0))", next * 4);
                next += 1;
                load
            }
            P::I64 => "(i64.const 1)".to_string(),
            P::F64 => "(f64.const 1)".to_string(),
        })
        .collect();
    assert!(next <= MAX_ARGS, "{name} takes more than {MAX_ARGS} integers");
    let sig = format!(
        "(param {}){}",
        types.join(" "),
        result.map(|r| format!(" (result {r})")).unwrap_or_default()
    );
    let call = format!("(call $f {})", args.join(" "));
    let call = if result.is_some() {
        format!("(drop {call})")
    } else {
        call
    };
    format!(
        r#"(module
  (import "{module}" "{name}" (func $f {sig}))
  (import "barbacane" "host_uuid_generate" (func $uuid (result i32)))
  (memory (export "memory") 1)
  (func (export "alloc") (param i32) (result i32) (i32.const 1024))
  (func (export "init") (param i32 i32) (result i32) (i32.const 0))
  (func (export "dispatch") (param i32 i32) (result i32)
    (drop (call $uuid))
    {call}
    (i32.const 0)))"#
    )
}

/// One instance factory per host function, in `HOST_FNS` order.
fn instances() -> &'static [NewInstance] {
    static INSTANCES: OnceLock<(WasmEngine, Vec<NewInstance>)> = OnceLock::new();
    &INSTANCES
        .get_or_init(|| {
            let engine = WasmEngine::new().expect("engine");
            let instances = HOST_FNS
                .iter()
                .map(|f| {
                    let wasm = wat::parse_str(module(f)).expect("valid WAT");
                    let compiled = engine
                        .compile(&wasm, "hostile".into(), "0.1.0".into(), false)
                        .expect("compile");
                    Box::new(move || PluginInstance::new(&compiled, PluginLimits::default()))
                        as NewInstance
                })
                .collect();
            (engine, instances)
        })
        .1
}

fuzz_target!(|data: &[u8]| {
    let Some((&function, rest)) = data.split_first() else {
        return;
    };
    let mut args = [0u8; MAX_ARGS * 4];
    let given = rest.len().min(args.len());
    args[..given].copy_from_slice(&rest[..given]);
    let instances = instances();
    let mut instance = instances[function as usize % instances.len()]().expect("instance");
    // A refusal or a trap is the host doing its job; only a panic is a finding.
    let _ = instance.dispatch(&args);
});
