//! SDK for building Barbacane WASM plugins.
//!
//! Provides `Request`, `Response`, and `Action` types, along with
//! `#[barbacane_middleware]` and `#[barbacane_dispatcher]` macros
//! that generate the required WASM export glue.
//!
//! # Example
//!
//! ```ignore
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
//!         Action::Continue(req)
//!     }
//!
//!     fn on_response(&mut self, resp: Response) -> Response {
//!         resp
//!     }
//! }
//! ```

// Each `unsafe` block states why it is sound; CI checks the wasm32 build.
#![warn(clippy::undocumented_unsafe_blocks)]

/// The plugin ABI version this SDK builds for. The macros embed it in the
/// plugin's `barbacane_abi` custom section; the compiler and the gateway
/// refuse a plugin built for another version.
pub const ABI_VERSION: u32 = 2;

pub mod body;
pub mod clock;
pub mod context;
pub mod errors;
pub mod forwarding;
pub mod groups;
pub mod hash;
pub mod http;
pub mod identity;
pub mod jwt;
pub mod ldap;
pub mod log;
pub mod path;
pub mod types;

/// Re-export proc macros for plugin development.
pub use barbacane_plugin_macros::{barbacane_dispatcher, barbacane_middleware};

pub mod prelude {
    pub use crate::body::*;
    pub use crate::errors::ProblemDetails;
    pub use crate::types::*;
    pub use crate::{barbacane_dispatcher, barbacane_middleware};
    // `context`, `forwarding`, `hash`, `http`, `jwt`, `ldap`, `log` and `path`
    // are used via their module path (e.g. `log::warn`, `hash::sha256`,
    // `http::call`, `ldap::search`, `context::set`, `path::fill_path_template`)
    // to keep the prelude unambiguous.
}

/// A minor release may add variants to the SDK's enums, so a `match` on one
/// outside the SDK needs a `_` arm. Without it, the match does not compile:
///
/// ```compile_fail
/// use barbacane_plugin_sdk::prelude::{Action, Request};
/// fn name(action: Action<Request>) -> &'static str {
///     match action {
///         Action::Continue(_) => "continue",
///         Action::ShortCircuit(_) => "short-circuit",
///     }
/// }
/// ```
///
/// ```compile_fail
/// use barbacane_plugin_sdk::log::Level;
/// fn name(level: Level) -> &'static str {
///     match level {
///         Level::Error => "error",
///         Level::Warn => "warn",
///         Level::Info => "info",
///         Level::Debug => "debug",
///     }
/// }
/// ```
///
/// ```compile_fail
/// use barbacane_plugin_sdk::ldap::Scope;
/// fn name(scope: Scope) -> &'static str {
///     match scope {
///         Scope::Base => "base",
///         Scope::One => "one",
///         Scope::Sub => "sub",
///     }
/// }
/// ```
///
/// ```compile_fail
/// use barbacane_plugin_sdk::jwt::Audience;
/// fn name(audience: Audience) -> &'static str {
///     match audience {
///         Audience::Single(_) => "single",
///         Audience::Multiple(_) => "multiple",
///     }
/// }
/// ```
///
/// With the `_` arm, each compiles:
///
/// ```
/// use barbacane_plugin_sdk::jwt::Audience;
/// use barbacane_plugin_sdk::ldap::Scope;
/// use barbacane_plugin_sdk::log::Level;
/// use barbacane_plugin_sdk::prelude::{Action, Request};
/// fn action(action: Action<Request>) -> &'static str {
///     match action {
///         Action::Continue(_) => "continue",
///         Action::ShortCircuit(_) => "short-circuit",
///         _ => "other",
///     }
/// }
/// fn level(level: Level) -> &'static str {
///     match level {
///         Level::Error => "error",
///         Level::Warn => "warn",
///         Level::Info => "info",
///         Level::Debug => "debug",
///         _ => "other",
///     }
/// }
/// fn scope(scope: Scope) -> &'static str {
///     match scope {
///         Scope::Base => "base",
///         Scope::One => "one",
///         Scope::Sub => "sub",
///         _ => "other",
///     }
/// }
/// fn audience(audience: Audience) -> &'static str {
///     match audience {
///         Audience::Single(_) => "single",
///         Audience::Multiple(_) => "multiple",
///         _ => "other",
///     }
/// }
/// ```
mod non_exhaustive_enums {}
