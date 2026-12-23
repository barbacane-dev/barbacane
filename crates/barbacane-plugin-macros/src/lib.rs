//! Proc macros for building Barbacane WASM plugins.
//!
//! This crate provides the `#[barbacane_middleware]` and `#[barbacane_dispatcher]`
//! attribute macros that generate the necessary WASM exports for plugin entry points.
//!
//! # Example
//!
//! ```no_run
//! use barbacane_plugin_sdk::prelude::*;
//!
//! #[barbacane_middleware]
//! #[derive(serde::Deserialize)]
//! struct RateLimiter {
//!     quota: u32,
//!     window: u32,
//! }
//!
//! impl RateLimiter {
//!     fn on_request(&mut self, req: Request) -> Action<Request> {
//!         // Rate limiting logic
//!         Action::Continue(req)
//!     }
//!
//!     fn on_response(&mut self, resp: Response) -> Response {
//!         resp
//!     }
//! }
//! ```

use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, ItemStruct};

/// Tokens that embed the plugin's `plugin.toml` into a custom WASM section named
/// `barbacane_manifest`, making the plugin self-describing: the compiler reads
/// declared capabilities directly from the binary, so no sidecar file has to
/// travel alongside the `.wasm`. Emitted only for `wasm32` (a custom
/// `link_section` name is not portable to native object formats such as Mach-O,
/// and native builds are for unit tests only). `#[used]` keeps the linker from
/// garbage-collecting the section, and the const-generic length reads the exact
/// byte size at compile time. `plugin.toml` is resolved from the plugin crate's
/// `CARGO_MANIFEST_DIR`, so it must exist at the crate root.
fn manifest_section_tokens() -> proc_macro2::TokenStream {
    quote! {
        #[used]
        #[link_section = "barbacane_manifest"]
        static BARBACANE_MANIFEST: [u8; include_bytes!(
            concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")
        ).len()] = *include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml"));
    }
}

/// Tokens that embed the SDK's ABI version into a custom WASM section named
/// `barbacane_abi`, as a little-endian `u32`. The compiler and the gateway read
/// it to refuse a plugin built for another ABI.
fn abi_section_tokens() -> proc_macro2::TokenStream {
    quote! {
        #[used]
        #[link_section = "barbacane_abi"]
        static BARBACANE_ABI: [u8; 4] = barbacane_plugin_sdk::ABI_VERSION.to_le_bytes();
    }
}

/// Tokens that embed the plugin's `config-schema.json` into a custom WASM
/// section named `barbacane_config_schema`, so the annotations saying which
/// request headers the plugin reads travel inside the `.wasm` with no sidecar
/// file. Emitted only for `wasm32`, and only when the plugin ships a schema:
/// the proc macro runs while the plugin crate is compiled, so its
/// `CARGO_MANIFEST_DIR` names that crate's root and the file can be checked for
/// before `include_bytes!` would fail the build over its absence.
fn config_schema_section_tokens() -> proc_macro2::TokenStream {
    let present = std::env::var("CARGO_MANIFEST_DIR")
        .map(|dir| {
            std::path::Path::new(&dir)
                .join("config-schema.json")
                .is_file()
        })
        .unwrap_or(false);
    if !present {
        return quote! {};
    }
    quote! {
        #[used]
        #[link_section = "barbacane_config_schema"]
        static BARBACANE_CONFIG_SCHEMA: [u8; include_bytes!(
            concat!(env!("CARGO_MANIFEST_DIR"), "/config-schema.json")
        ).len()] = *include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/config-schema.json"));
    }
}

/// Generates WASM exports for a middleware plugin.
///
/// The annotated struct must implement:
/// - `fn on_request(&mut self, req: Request) -> Action<Request>`
/// - `fn on_response(&mut self, resp: Response) -> Response`
///
/// The macro generates:
/// - `init(ptr, len) -> i32` - Initialize with JSON config
/// - `on_request(ptr, len) -> i32` - Process request (0=continue, 1=short-circuit)
/// - `on_response(ptr, len) -> i32` - Process response
///
/// Bodies travel via side-channel host functions (host_body_read/host_body_set),
/// not embedded in JSON. The glue code handles this transparently.
#[proc_macro_attribute]
pub fn barbacane_middleware(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemStruct);
    let struct_name = &input.ident;
    let manifest_section = manifest_section_tokens();
    let config_schema_section = config_schema_section_tokens();
    let abi_section = abi_section_tokens();

    let expanded = quote! {
        #input

        // WASM ABI glue — only compiled when targeting wasm32.
        // On native targets (e.g. cargo test), only the struct and its
        // impl blocks are compiled, enabling unit testing of plugin logic.
        #[cfg(target_arch = "wasm32")]
        mod __barbacane_wasm_abi {
            use super::*;

            #abi_section
            #manifest_section
            #config_schema_section

            // Per-instance plugin state. WASM plugins are single-threaded, so a
            // thread-local RefCell provides sound interior mutability without the
            // `static mut` references that are a hard error under Rust 2024
            // (static_mut_refs).
            thread_local! {
                static PLUGIN_INSTANCE: core::cell::RefCell<Option<#struct_name>> =
                    const { core::cell::RefCell::new(None) };
            }

            /// Initialize the plugin with JSON config.
            #[no_mangle]
            pub extern "C" fn init(ptr: i32, len: i32) -> i32 {
                let config_bytes: &[u8] = if len <= 0 {
                    &[]
                } else {
                    // SAFETY: the host passes a buffer it got from `alloc(len)`
                    // and filled with `len` bytes; it stays live until `dealloc`.
                    unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) }
                };

                match serde_json::from_slice::<#struct_name>(config_bytes) {
                    Ok(instance) => {
                        PLUGIN_INSTANCE.with_borrow_mut(|slot| *slot = Some(instance));
                        0 // Success
                    }
                    Err(_) => 1 // Failed to parse config
                }
            }

            /// Lightweight serialization wrapper — avoids the heap cost of
            /// an intermediate `serde_json::Value` tree.
            #[derive(serde::Serialize)]
            struct ActionOutput<T: serde::Serialize> { action: i32, data: T }

            /// Process an incoming request.
            /// Returns 0 to continue, 1 to short-circuit with response.
            #[no_mangle]
            pub extern "C" fn on_request(ptr: i32, len: i32) -> i32 {
                let request_bytes: &[u8] = if len <= 0 {
                    &[]
                } else {
                    // SAFETY: the host passes a buffer it got from `alloc(len)`
                    // and filled with `len` bytes; it stays live until `dealloc`.
                    unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) }
                };

                let mut request: barbacane_plugin_sdk::prelude::Request = match serde_json::from_slice(request_bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        // Parse error: free the input buffer and fail the request.
                        dealloc(ptr, len);
                        return 1;
                    }
                };

                // Free the input buffer — data is now owned by `request`.
                dealloc(ptr, len);

                // Read body from side-channel (host_body_read).
                request.body = barbacane_plugin_sdk::body::read_request_body();

                PLUGIN_INSTANCE.with_borrow_mut(move |slot| {
                    let instance = match slot.as_mut() {
                        Some(i) => i,
                        None => return 1, // Not initialized
                    };

                    match instance.on_request(request) {
                        barbacane_plugin_sdk::prelude::Action::Continue(mut req) => {
                            // Extract body and send via side-channel.
                            match req.body.take() {
                                Some(body) => barbacane_plugin_sdk::body::set_response_body(&body),
                                None => barbacane_plugin_sdk::body::clear_response_body(),
                            }
                            if let Ok(output) = serde_json::to_vec(&ActionOutput { action: 0, data: req }) {
                                set_output(&output);
                            }
                            0 // Continue
                        }
                        barbacane_plugin_sdk::prelude::Action::ShortCircuit(mut resp) => {
                            // Extract body and send via side-channel.
                            match resp.body.take() {
                                Some(body) => barbacane_plugin_sdk::body::set_response_body(&body),
                                None => barbacane_plugin_sdk::body::clear_response_body(),
                            }
                            if let Ok(output) = serde_json::to_vec(&ActionOutput { action: 1, data: resp }) {
                                set_output(&output);
                            }
                            1 // Short-circuit
                        }
                        // An action this macro does not know: no output, so
                        // the host answers 500.
                        #[allow(unreachable_patterns)]
                        _ => 2,
                    }
                })
            }

            /// Process an outgoing response.
            #[no_mangle]
            pub extern "C" fn on_response(ptr: i32, len: i32) -> i32 {
                let response_bytes: &[u8] = if len <= 0 {
                    &[]
                } else {
                    // SAFETY: the host passes a buffer it got from `alloc(len)`
                    // and filled with `len` bytes; it stays live until `dealloc`.
                    unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) }
                };

                let mut response: barbacane_plugin_sdk::prelude::Response = match serde_json::from_slice(response_bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        // Parse error: free the input buffer and fail the request.
                        dealloc(ptr, len);
                        return 1;
                    }
                };

                // Free the input buffer.
                dealloc(ptr, len);

                // Read body from side-channel (host_body_read).
                response.body = barbacane_plugin_sdk::body::read_request_body();

                PLUGIN_INSTANCE.with_borrow_mut(move |slot| {
                    let instance = match slot.as_mut() {
                        Some(i) => i,
                        None => return 1,
                    };

                    let mut result = instance.on_response(response);

                    // Extract body and send via side-channel.
                    match result.body.take() {
                        Some(body) => barbacane_plugin_sdk::body::set_response_body(&body),
                        None => barbacane_plugin_sdk::body::clear_response_body(),
                    }

                    if let Ok(output) = serde_json::to_vec(&result) {
                        set_output(&output);
                    }

                    0
                })
            }

            /// Allocate `size` bytes via the plugin's allocator and return the pointer.
            ///
            /// Called by the host before writing input data into linear memory so that
            /// dlmalloc is aware of the allocation and will not reuse the region.
            #[no_mangle]
            pub extern "C" fn alloc(size: i32) -> i32 {
                let mut buf = Vec::<u8>::with_capacity(size as usize);
                let ptr = buf.as_mut_ptr();
                core::mem::forget(buf);
                ptr as i32
            }

            /// Free a region previously returned by `alloc`.
            #[no_mangle]
            pub extern "C" fn dealloc(ptr: i32, size: i32) {
                if size <= 0 {
                    return;
                }
                // SAFETY: `ptr` came from `alloc(size)`, a `Vec<u8>` of capacity
                // `size` that was forgotten; rebuilding it with that capacity
                // frees it once.
                unsafe {
                    drop(Vec::from_raw_parts(ptr as *mut u8, 0, size as usize));
                }
            }

            /// Helper to set output via host function.
            fn set_output(data: &[u8]) {
                #[link(wasm_import_module = "barbacane")]
                extern "C" {
                    fn host_set_output(ptr: i32, len: i32);
                }
                // SAFETY: `data` is live for the call and its length is the one
                // passed; the host copies it and writes nothing back.
                unsafe {
                    host_set_output(data.as_ptr() as i32, data.len() as i32);
                }
            }
        }
    };

    TokenStream::from(expanded)
}

/// Generates WASM exports for a dispatcher plugin.
///
/// The annotated struct must implement:
/// - `fn dispatch(&mut self, req: Request) -> Response`
///
/// The macro generates:
/// - `init(ptr, len) -> i32` - Initialize with JSON config
/// - `dispatch(ptr, len) -> i32` - Handle request and return response
///
/// Bodies travel via side-channel host functions (host_body_read/host_body_set),
/// not embedded in JSON. The glue code handles this transparently.
#[proc_macro_attribute]
pub fn barbacane_dispatcher(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as ItemStruct);
    let struct_name = &input.ident;
    let manifest_section = manifest_section_tokens();
    let config_schema_section = config_schema_section_tokens();
    let abi_section = abi_section_tokens();

    let expanded = quote! {
        #input

        // WASM ABI glue — only compiled when targeting wasm32.
        #[cfg(target_arch = "wasm32")]
        mod __barbacane_wasm_abi {
            use super::*;

            #abi_section
            #manifest_section
            #config_schema_section

            // Per-instance plugin state. WASM plugins are single-threaded, so a
            // thread-local RefCell provides sound interior mutability without the
            // `static mut` references that are a hard error under Rust 2024
            // (static_mut_refs).
            thread_local! {
                static PLUGIN_INSTANCE: core::cell::RefCell<Option<#struct_name>> =
                    const { core::cell::RefCell::new(None) };
            }

            /// Initialize the plugin with JSON config.
            #[no_mangle]
            pub extern "C" fn init(ptr: i32, len: i32) -> i32 {
                let config_bytes: &[u8] = if len <= 0 {
                    &[]
                } else {
                    // SAFETY: the host passes a buffer it got from `alloc(len)`
                    // and filled with `len` bytes; it stays live until `dealloc`.
                    unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) }
                };

                match serde_json::from_slice::<#struct_name>(config_bytes) {
                    Ok(instance) => {
                        PLUGIN_INSTANCE.with_borrow_mut(|slot| *slot = Some(instance));
                        0 // Success
                    }
                    Err(_) => 1 // Failed to parse config
                }
            }

            /// Dispatch a request and return a response.
            #[no_mangle]
            pub extern "C" fn dispatch(ptr: i32, len: i32) -> i32 {
                let request_bytes: &[u8] = if len <= 0 {
                    &[]
                } else {
                    // SAFETY: the host passes a buffer it got from `alloc(len)`
                    // and filled with `len` bytes; it stays live until `dealloc`.
                    unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) }
                };

                let mut request: barbacane_plugin_sdk::prelude::Request = match serde_json::from_slice(request_bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        // Free input buffer before returning error.
                        dealloc(ptr, len);
                        barbacane_plugin_sdk::body::set_response_body(br#"{"error":"failed to parse request"}"#);
                        let error_resp = barbacane_plugin_sdk::prelude::Response::new(500);
                        if let Ok(output) = serde_json::to_vec(&error_resp) {
                            set_output(&output);
                        }
                        return 1;
                    }
                };

                // Free the input buffer — data is now owned by `request`.
                dealloc(ptr, len);

                // Read body from side-channel (host_body_read).
                request.body = barbacane_plugin_sdk::body::read_request_body();

                PLUGIN_INSTANCE.with_borrow_mut(move |slot| {
                    let instance = match slot.as_mut() {
                        Some(i) => i,
                        None => {
                            let error_body = br#"{"error":"plugin not initialized"}"#;
                            barbacane_plugin_sdk::body::set_response_body(error_body);
                            let error_resp = barbacane_plugin_sdk::prelude::Response::new(500);
                            if let Ok(output) = serde_json::to_vec(&error_resp) {
                                set_output(&output);
                            }
                            return 1;
                        }
                    };

                    let mut response = instance.dispatch(request);

                    // Extract body and send via side-channel.
                    match response.body.take() {
                        Some(body) => barbacane_plugin_sdk::body::set_response_body(&body),
                        None => barbacane_plugin_sdk::body::clear_response_body(),
                    }

                    if let Ok(output) = serde_json::to_vec(&response) {
                        set_output(&output);
                    }

                    0
                })
            }

            /// Allocate `size` bytes via the plugin's allocator and return the pointer.
            #[no_mangle]
            pub extern "C" fn alloc(size: i32) -> i32 {
                let mut buf = Vec::<u8>::with_capacity(size as usize);
                let ptr = buf.as_mut_ptr();
                core::mem::forget(buf);
                ptr as i32
            }

            /// Free a region previously returned by `alloc`.
            #[no_mangle]
            pub extern "C" fn dealloc(ptr: i32, size: i32) {
                if size <= 0 {
                    return;
                }
                // SAFETY: `ptr` came from `alloc(size)`, a `Vec<u8>` of capacity
                // `size` that was forgotten; rebuilding it with that capacity
                // frees it once.
                unsafe {
                    drop(Vec::from_raw_parts(ptr as *mut u8, 0, size as usize));
                }
            }

            /// Helper to set output via host function.
            fn set_output(data: &[u8]) {
                #[link(wasm_import_module = "barbacane")]
                extern "C" {
                    fn host_set_output(ptr: i32, len: i32);
                }
                // SAFETY: `data` is live for the call and its length is the one
                // passed; the host copies it and writes nothing back.
                unsafe {
                    host_set_output(data.as_ptr() as i32, data.len() as i32);
                }
            }
        }
    };

    TokenStream::from(expanded)
}
