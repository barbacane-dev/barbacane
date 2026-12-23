//! WASM plugin runtime for Barbacane API gateway.
//!
//! This crate provides the wasmtime-based runtime for loading and executing
//! WASM plugins (middlewares and dispatchers) according to SPEC-003.
//!
//! The crate is published so the binaries install with `cargo install`; its
//! Rust API is not covered by the
//! [stability policy](https://docs.barbacane.dev/reference/stability.html).
//! The host functions it provides to plugins are.

pub mod balancer;
mod body_access;
pub mod broker;
pub mod cache;
mod chain;
mod circuit_breaker;
pub mod crypto;
mod egress_relay;
mod engine;
mod error;
pub mod hash;
mod http_client;
mod instance;
pub mod kafka_client;
pub mod ldap;
pub mod ldap_client;
mod limits;
mod manifest;
pub mod nats_client;
mod pool;
pub mod rate_limiter;
mod schema;
pub mod secrets;
#[cfg(test)]
mod serde_compat;
mod snapshot;
mod trap;
mod validate;
pub mod version;
pub mod ws_client;

pub use body_access::BodyAccessControl;
pub use chain::{
    execute_on_request, execute_on_request_with_metrics, execute_on_response,
    execute_on_response_partial, execute_on_response_with_metrics, parse_middleware_output,
    ChainResult, MetricsCallback, MiddlewareChain, MiddlewareConfig, OnRequestResult,
    OnResponseError,
};
pub use engine::{PoolSize, WasmEngine};
pub use error::WasmError;
pub use instance::{PluginInstance, RequestContext, StreamEvent};
pub use limits::{PluginLimits, MAX_CALL_FUEL, MAX_CALL_TIMEOUT_MS};
pub use manifest::{Capabilities, PluginManifest, PluginMeta, PluginType, KNOWN_CAPABILITIES};
pub use pool::{InstanceKey, InstancePool};
pub use schema::ConfigSchema;
pub use secrets::{
    collect_secret_references, is_secret_reference, resolve_all_secrets, resolve_config_secrets,
    resolve_secret, SecretsError, SecretsStore,
};
pub use trap::{TrapContext, TrapResult};
pub use validate::{
    host_functions, validate_exports, validate_import_modules, validate_imports, CORE_IMPORTS,
    WASI_IMPORTS, WASI_MODULE,
};

// Rate limiter for host_rate_limit_check
pub use rate_limiter::{RateLimitResult, RateLimiter, RateLimiterStats};

// Response cache for host_cache_get/set
pub use cache::{CacheEntry, CacheResult, CacheStats, ResponseCache};

// HTTP client for host_http_call
pub use circuit_breaker::{CircuitBreaker, CircuitBreakerConfig, CircuitState};
pub use http_client::{
    HttpClient, HttpClientConfig, HttpClientError, HttpRequest, HttpResponse, TlsConfig,
    TlsConfigError,
};

// Message broker types for event dispatch
pub use broker::{BrokerError, BrokerMessage, PublishResult};

// Kafka publisher for host_kafka_publish
pub use kafka_client::KafkaPublisher;

// NATS publisher for host_nats_publish
pub use nats_client::NatsPublisher;

// LDAP client and types for host_ldap_bind / host_ldap_search
pub use ldap::{
    LdapBindRequest, LdapConnection, LdapEntry, LdapError, LdapResult, LdapScope, LdapSearchRequest,
};
pub use ldap_client::LdapClient;

// WebSocket client for host_ws_upgrade
pub use ws_client::UpstreamWsStream;

/// Re-export plugin SDK types for convenience.
pub use barbacane_plugin_sdk::prelude::{Action, Request, Response};
