# The 1.0 plugin fixtures, as built by 1.0.0

`compat_middleware.wasm` and `compat_dispatcher.wasm` are the plugins in
`../compat-1.0`, built at the `v1.0.0` tag with that release's SDK and macros
(`cargo build --release --target wasm32-unknown-unknown`). They are the modules
a plugin author built against 1.0, so `plugin_compat.rs` runs them beside the
ones `barbacane-test` rebuilds with the current SDK: a host change that breaks
a 1.0 module fails there even when the current SDK hides it.

They are never rebuilt. CI checks their SHA-256.
