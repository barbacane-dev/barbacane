//! The host functions a plugin can import that take pointers, lengths or
//! other integers it controls, shared by the `hostile_host_abi` test and the
//! `wasm_host_memory` fuzz target. `hostile_host_abi` checks the list against
//! `barbacane_wasm::host_functions()`.

/// A parameter of a host function, for building its arguments.
#[derive(Clone, Copy)]
pub enum P {
    /// A pointer into plugin memory.
    Ptr,
    /// A length paired with the pointer before it.
    Len,
    /// Any other `i32` (a level, a file descriptor, a clock id, a count).
    I32,
    /// An `i64` argument.
    I64,
    /// An `f64` argument.
    F64,
}

/// Module, name, parameters, and whether the function returns a value.
pub type HostFn = (
    &'static str,
    &'static str,
    &'static [P],
    Option<&'static str>,
);

pub const HOST_FNS: &[HostFn] = &[
    ("barbacane", "host_set_output", &[P::Ptr, P::Len], None),
    ("barbacane", "host_body_set", &[P::Ptr, P::Len], None),
    (
        "barbacane",
        "host_http_request_body_set",
        &[P::Ptr, P::Len],
        None,
    ),
    (
        "barbacane",
        "host_sha256",
        &[P::Ptr, P::Len, P::Ptr],
        Some("i32"),
    ),
    ("barbacane", "host_log", &[P::I32, P::Ptr, P::Len], None),
    (
        "barbacane",
        "host_context_get",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_context_set",
        &[P::Ptr, P::Len, P::Ptr, P::Len],
        None,
    ),
    (
        "barbacane",
        "host_http_call",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_http_pool_call",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_http_stream",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_ws_upgrade",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_verify_signature",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_get_secret",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_rate_limit_check",
        &[P::Ptr, P::Len, P::I32, P::I32],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_cache_get",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_cache_set",
        &[P::Ptr, P::Len, P::Ptr, P::Len, P::I32],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_metric_counter_inc",
        &[P::Ptr, P::Len, P::Ptr, P::Len, P::F64],
        None,
    ),
    (
        "barbacane",
        "host_metric_histogram_observe",
        &[P::Ptr, P::Len, P::Ptr, P::Len, P::F64],
        None,
    ),
    (
        "barbacane",
        "host_span_start",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_span_set_attribute",
        &[P::Ptr, P::Len, P::Ptr, P::Len],
        None,
    ),
    (
        "barbacane",
        "host_kafka_publish",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_nats_publish",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_ldap_bind",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_ldap_search",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_body_read",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_http_response_body_read",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_context_read_result",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_uuid_read_result",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_http_read_result",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_secret_read_result",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_rate_limit_read_result",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_cache_read_result",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_broker_read_result",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "barbacane",
        "host_ldap_read_result",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "wasi_snapshot_preview1",
        "random_get",
        &[P::Ptr, P::Len],
        Some("i32"),
    ),
    (
        "wasi_snapshot_preview1",
        "clock_time_get",
        &[P::I32, P::I64, P::Ptr],
        Some("i32"),
    ),
    (
        "wasi_snapshot_preview1",
        "fd_write",
        &[P::I32, P::Ptr, P::Len, P::Ptr],
        Some("i32"),
    ),
    (
        "wasi_snapshot_preview1",
        "environ_get",
        &[P::Ptr, P::Ptr],
        Some("i32"),
    ),
    (
        "wasi_snapshot_preview1",
        "environ_sizes_get",
        &[P::Ptr, P::Ptr],
        Some("i32"),
    ),
];
