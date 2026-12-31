//! WASM plugin instance management.
//!
//! Each plugin instance wraps a wasmtime Store and Instance with the
//! plugin state required for host function calls.

use std::collections::HashMap;
use std::sync::Arc;

use std::time::Duration;
use wasmtime::{AsContextMut, Caller, Instance, Linker, Memory, Store, TypedFunc};

use barbacane_plugin_sdk::types::base64_body;
use serde::Deserialize;
use std::collections::BTreeMap;

use crate::broker::BrokerMessage;
use crate::engine::{CompiledModule, Instantiated};
use crate::error::WasmError;
use crate::http_client::{
    HttpClient, HttpRequest as HttpClientRequest, HttpResponse as HttpClientResponse,
};
use crate::limits::PluginLimits;

/// Longest message `host_log` writes; a longer one is cut and flagged.
pub const MAX_LOG_MESSAGE_BYTES: usize = 4096;

/// Longest name a plugin supplies that the host writes to a span or a log: a
/// span name or attribute key, a secret reference, a topic, a subject, a file
/// path. A longer one is cut.
pub const MAX_PLUGIN_NAME_BYTES: usize = 256;

/// A plugin's log message as written: valid UTF-8, cut to `max` bytes at a
/// character boundary, with every control character replaced by a space so a
/// message cannot forge line breaks or terminal sequences. `None` when the
/// bytes are not UTF-8. The flag says whether the message was cut.
fn log_message(bytes: &[u8], max: usize) -> Option<(String, bool)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let truncated = text.len() > max;
    let kept = if truncated {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    } else {
        text
    };
    let clean = kept
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    Some((clean, truncated))
}

/// Text a plugin supplied, as the host writes it to a span or a log: cut to
/// `max` bytes, control characters replaced, as `host_log` writes a message.
fn plugin_text(text: &str, max: usize) -> String {
    log_message(text.as_bytes(), max)
        .map(|(clean, _)| clean)
        .unwrap_or_default()
}

/// The name of the span a plugin opens as `name`.
fn plugin_span_name(plugin: &str, name: &str) -> String {
    format!(
        "{}.{plugin}.{}",
        barbacane_telemetry::spans::PLUGIN_PREFIX,
        plugin_text(name, MAX_PLUGIN_NAME_BYTES)
    )
}

/// An attribute a plugin sets on its span, as the span records it.
fn plugin_span_attribute(key: &str, value: &str) -> (String, String) {
    (
        plugin_text(key, MAX_PLUGIN_NAME_BYTES),
        plugin_text(value, MAX_LOG_MESSAGE_BYTES),
    )
}

/// WASI's `EINVAL`: a clock id the host does not provide.
const WASI_EINVAL: i32 = 28;

/// The time WASI's `clock_time_get` reads for `clock_id`, in nanoseconds: the
/// wall clock for `realtime` (0), and a monotonic clock for `monotonic` (1)
/// and the CPU-time clocks (2, 3), which it stands in for; `None` for another
/// id.
fn wasi_clock_nanos(clock_id: i32) -> Option<u64> {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    match clock_id {
        0 => Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0),
        ),
        1..=3 => Some(
            ORIGIN
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_nanos() as u64,
        ),
        _ => None,
    }
}

/// How long a streamed response may wait for its client to take a chunk. A
/// client that takes nothing for this long is treated as gone, so it cannot
/// hold the call, its plugin instance and its request slot.
pub const STREAM_SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Send `event` to the client, giving up after `limit`: false when the client
/// is gone or took nothing for that long, and the upstream read then stops.
async fn send_within(
    tx: &tokio::sync::mpsc::Sender<StreamEvent>,
    event: StreamEvent,
    limit: Duration,
) -> bool {
    match tokio::time::timeout(limit, tx.send(event)).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) => {
            tracing::debug!("host_http_stream: client went away, upstream read stopped");
            false
        }
        Err(_) => {
            tracing::warn!(
                "host_http_stream: the client took no data for {}s, upstream read stopped",
                limit.as_secs()
            );
            false
        }
    }
}

/// Events sent through the streaming channel by `host_http_stream` (ADR-0023).
///
/// The host function sends `Headers` once (before any chunks), then zero or
/// more `Chunk` events. The sender is dropped when the upstream stream ends,
/// signalling the receiver that the body is complete.
#[derive(Debug)]
pub enum StreamEvent {
    /// Response status and headers from the upstream (sent before body chunks).
    Headers {
        status: u16,
        headers: barbacane_plugin_sdk::types::ResponseHeaders,
    },
    /// Body chunk forwarded from the upstream streaming response.
    Chunk(bytes::Bytes),
    /// The upstream failed before the body ended; the response is aborted.
    Error(String),
}

/// HTTP request format from WASM plugins.
/// This matches the format used by http-upstream plugin.
///
/// The `body` field uses base64 encoding over JSON to support binary payloads
/// (e.g. multipart/form-data with file uploads).
/// Longest outbound HTTP call a plugin may ask for, in milliseconds. A call
/// holds a blocking host thread while it waits, so a longer `timeout_ms` is cut
/// to this.
pub const MAX_PLUGIN_HTTP_TIMEOUT_MS: u64 = 60_000;

/// The timeout a plugin's outbound HTTP call runs with: the one it asks for,
/// never past [`MAX_PLUGIN_HTTP_TIMEOUT_MS`].
fn plugin_http_timeout(timeout_ms: Option<u64>) -> Option<std::time::Duration> {
    timeout_ms.map(|ms| std::time::Duration::from_millis(ms.min(MAX_PLUGIN_HTTP_TIMEOUT_MS)))
}

/// Wall-clock time a plugin call may run in all, network waits included.
/// Each wait is bounded on its own; this bounds a call that keeps waiting.
pub const MAX_CALL_WALL_CLOCK: Duration = Duration::from_secs(120);

/// Give a call its execution budget again after a blocking host call, so
/// network waits do not count against it.
fn refresh_deadline(caller: &mut Caller<'_, PluginState>) {
    let deadline = caller.data().call_deadline.max(1);
    caller.as_context_mut().set_epoch_deadline(deadline);
}

/// Add to the current call the fuel and deadline a payload of `bytes` would
/// have started it with beyond the plugin's own budget: the plugin decodes a
/// large result as it would a large payload. A small result adds nothing, and
/// a call is raised for at most twice the memory limit of results in all.
fn raise_budget_for_result(caller: &mut Caller<'_, PluginState>, bytes: usize) {
    let state = caller.data_mut();
    state.handed_bytes = state
        .handed_bytes
        .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
    if state.handed_bytes > (state.max_memory as u64).saturating_mul(2) {
        return;
    }
    let (fuel, deadline) = state.limits.call_budget(bytes);
    let extra_fuel = fuel.saturating_sub(state.limits.max_fuel);
    if extra_fuel == 0 {
        return;
    }
    if deadline > state.call_deadline {
        state.call_deadline = deadline;
    }
    let deadline = state.call_deadline.max(1);
    caller.as_context_mut().set_epoch_deadline(deadline);
    if let Ok(remaining) = caller.get_fuel() {
        let _ = caller.set_fuel(remaining.saturating_add(extra_fuel));
    }
}

/// Whether the current call has run its wall-clock limit, network waits
/// included. A blocking host function then fails at once instead of waiting:
/// lowering the epoch deadline from a host call would not stop the guest,
/// which checks against the deadline it read at its function's entry.
fn wall_clock_spent(caller: &Caller<'_, PluginState>) -> bool {
    let state = caller.data();
    state.call_started.elapsed() >= state.max_call_wall_clock
}

/// The wall-clock time the current call has left, which bounds each network
/// wait of a host function.
fn wall_clock_left(caller: &Caller<'_, PluginState>) -> Duration {
    let state = caller.data();
    state
        .max_call_wall_clock
        .saturating_sub(state.call_started.elapsed())
}

#[derive(Debug, Deserialize)]
pub(crate) struct PluginHttpRequest {
    pub(crate) method: String,
    pub(crate) url: String,
    #[serde(default)]
    pub(crate) headers: BTreeMap<String, String>,
    #[serde(default, with = "base64_body")]
    pub(crate) body: Option<Vec<u8>>,
    #[serde(default)]
    pub(crate) timeout_ms: Option<u64>,
    /// Client certificate and CA for the connection, as file paths.
    #[serde(default)]
    pub(crate) tls: Option<crate::http_client::TlsConfig>,
    /// Endpoints of a pool (`host_http_pool_call`); `url` then holds the path
    /// and query.
    #[serde(default)]
    pub(crate) endpoints: Vec<crate::balancer::Endpoint>,
    /// Extra attempts on other endpoints of the pool (default 1).
    #[serde(default)]
    pub(crate) retries: Option<u32>,
}

/// Prefix a plugin-controlled key with the calling plugin's name so plugins
/// sharing the `RateLimiter` cannot read, poison, or collide on each other's
/// entries.
///
/// The NUL byte is used as the separator: plugin names come from the trusted
/// manifest and never contain NUL, so the first NUL unambiguously delimits the
/// namespace regardless of the (attacker-controlled) key contents.
fn namespace_key(plugin_name: &str, key: &str) -> String {
    format!("{plugin_name}\u{0}{key}")
}

/// The rate-limit scope of one configured plugin entry: entries with
/// different configurations never share a bucket or a partition table, and an
/// entry that keeps its counts for one `operation` shares them with no other
/// operation.
fn rate_limit_scope(plugin_name: &str, config_hash: &str, operation: Option<&str>) -> String {
    let scope = namespace_key(plugin_name, config_hash);
    match operation {
        Some(operation) => format!("{scope}\u{0}{operation}"),
        None => scope,
    }
}

/// The cache scope of a configured plugin instance: it reads and writes only
/// the entries of plugin entries with its name and configuration.
fn cache_scope(state: &PluginState) -> crate::pool::InstanceKey {
    crate::pool::InstanceKey {
        name: state.plugin_name.clone(),
        config_hash: state.config_hash.clone(),
    }
}

/// Bounds-check a guest `(offset, size)` span against WASM linear memory for the
/// WASI stubs, using checked arithmetic so a negative or huge guest offset (an
/// `i32` sign-extends to a large `usize`) cannot wrap past the check. Returns the
/// `(start, end)` byte range when it lies fully within `mem_len`.
fn wasi_span(offset: i32, size: usize, mem_len: usize) -> Option<(usize, usize)> {
    let start = offset as usize;
    let end = start.checked_add(size)?;
    (end <= mem_len).then_some((start, end))
}

/// Per-request context passed to plugins.
#[derive(Debug, Clone, Default)]
pub struct RequestContext {
    /// Key-value store for inter-middleware communication.
    pub values: HashMap<String, String>,

    /// Result buffer for host_context_get.
    pub last_get_result: Option<String>,

    /// Trace ID for distributed tracing.
    pub trace_id: String,

    /// Request ID.
    pub request_id: String,
}

/// The most values a request's context holds.
pub const MAX_CONTEXT_ENTRIES: usize = 256;

/// The most bytes, keys and values together, a request's context holds.
pub const MAX_CONTEXT_BYTES: usize = 256 * 1024;

impl RequestContext {
    /// Create a new request context.
    pub fn new(trace_id: String, request_id: String) -> Self {
        Self {
            values: HashMap::new(),
            last_get_result: None,
            trace_id,
            request_id,
        }
    }

    /// Set `key` to `value`, unless the context would then hold more than 256
    /// values or 256 KiB. Returns whether it was set.
    pub fn set(&mut self, key: String, value: String) -> bool {
        let replaced = self.values.get(&key).map_or(0, |v| key.len() + v.len());
        let bytes: usize = self.values.iter().map(|(k, v)| k.len() + v.len()).sum();
        let entries = self.values.len() + usize::from(!self.values.contains_key(&key));
        if entries > MAX_CONTEXT_ENTRIES
            || bytes - replaced + key.len() + value.len() > MAX_CONTEXT_BYTES
        {
            return false;
        }
        self.values.insert(key, value);
        true
    }
}

/// State attached to each WASM store.
pub struct PluginState {
    /// Plugin name for logging.
    pub plugin_name: String,

    /// Hash of the configuration this instance was initialised with; it scopes
    /// the instance's rate-limit buckets.
    pub config_hash: String,

    /// The operation the current call keeps its rate-limit counts for, which
    /// scopes the buckets further; `None` shares them across operations.
    pub rate_limit_operation: Option<String>,

    /// Output buffer for plugin results.
    pub output_buffer: Vec<u8>,

    /// Per-request context.
    pub context: RequestContext,

    /// Maximum memory in bytes.
    pub max_memory: usize,

    /// The epoch deadline of the current call, in milliseconds: the plugin's
    /// `max_execution_ms`, raised with a large payload. Blocking host
    /// functions restore it after network I/O, so time spent waiting on an
    /// upstream does not count against the plugin's execution budget.
    pub call_deadline: u64,

    /// Bytes `host_sha256` has hashed in the current call. Its time stops
    /// counting against the deadline only up to twice the memory limit.
    pub hashed_bytes: u64,

    /// The plugin's limits, which size the budget a large host result adds.
    pub limits: PluginLimits,

    /// Bytes the host's results have handed the plugin in the current call.
    /// A large result raises the call's budget only up to twice the memory
    /// limit.
    pub handed_bytes: u64,

    /// When the current call began. A blocking host function gives the call
    /// its execution budget again only while the call has run less than
    /// `max_call_wall_clock` in all, network waits included.
    pub call_started: std::time::Instant,

    /// The wall-clock time a call may run in all; [`MAX_CALL_WALL_CLOCK`].
    pub max_call_wall_clock: Duration,

    /// HTTP client for outbound requests (shared).
    pub http_client: Option<Arc<HttpClient>>,

    /// Result buffer for host_http_read_result.
    pub last_http_result: Option<Vec<u8>>,

    /// Resolved secrets store (shared across instances).
    pub secrets: crate::secrets::SecretsStore,

    /// What the plugin's config names: the only TLS files and endpoint pools
    /// its calls may use.
    pub(crate) config_scope: Arc<crate::pool::ConfigScope>,

    /// Result buffer for host_secret_read_result.
    pub last_secret_result: Option<Vec<u8>>,

    /// Rate limiter (shared across instances).
    pub rate_limiter: Option<crate::rate_limiter::RateLimiter>,

    /// Result buffer for host_rate_limit_read_result.
    pub last_rate_limit_result: Option<Vec<u8>>,

    /// Response cache (shared across instances).
    pub response_cache: Option<crate::cache::ResponseCache>,

    /// Result buffer for host_cache_read_result.
    pub last_cache_result: Option<Vec<u8>>,

    /// Whether the response the instance's `on_response` sees was streamed to
    /// the client: its body is absent, so `host_cache_set` stores nothing.
    pub response_streamed: bool,

    /// Metrics registry for plugin telemetry (shared).
    pub metrics: Option<Arc<barbacane_telemetry::MetricsRegistry>>,

    /// Kafka publisher for host_kafka_publish (shared).
    pub kafka_publisher: Option<Arc<crate::kafka_client::KafkaPublisher>>,

    /// NATS publisher for host_nats_publish (shared).
    pub nats_publisher: Option<Arc<crate::nats_client::NatsPublisher>>,

    /// Result buffer for host_kafka_publish / host_nats_publish.
    pub last_broker_result: Option<Vec<u8>>,

    /// LDAP client for host_ldap_bind / host_ldap_search (shared).
    pub ldap_client: Option<Arc<crate::ldap_client::LdapClient>>,

    /// Result buffer for host_ldap_read_result.
    pub last_ldap_result: Option<Vec<u8>>,

    /// Result buffer for host_uuid_read_result.
    pub last_uuid_result: Option<Vec<u8>>,

    /// Channel sender for host_http_stream (ADR-0023).
    ///
    /// Set by the host before calling a streaming-capable dispatcher. The host
    /// function sends `StreamEvent::Headers` once, then `StreamEvent::Chunk` for
    /// each body chunk, then drops the sender to signal end-of-stream.
    pub stream_sender: Option<Arc<tokio::sync::mpsc::Sender<StreamEvent>>>,

    /// Upstream WebSocket upgrade request from `host_ws_upgrade` (ADR-0026).
    ///
    /// After a successful `host_ws_upgrade`, the request params are stored here.
    /// The actual connection is deferred to the async relay task on the main
    /// runtime, because the TcpStream must be created on the runtime that will
    /// drive it (a temporary runtime's I/O driver dies when the runtime drops).
    pub ws_upgrade_request: Option<crate::ws_client::WsUpgradeRequest>,

    // --- Side-channel body buffers ---
    // Bodies travel as raw bytes via dedicated host functions instead of
    // base64-encoded inside JSON. This eliminates the ~3.65× memory overhead
    // and allows 10MB+ bodies within the default 16MB WASM memory limit.
    /// Request/response body held by the host, set before calling the handler.
    /// Plugins read it via `host_body_len()` + `host_body_read()`.
    pub request_body: Option<Vec<u8>>,

    /// Output body set by the plugin via `host_body_set()` or `host_body_clear()`.
    /// Outer Option: was the function called? Inner Option: body or None.
    pub output_body: Option<Option<Vec<u8>>>,

    /// HTTP response body from `host_http_call`, held separately from the
    /// JSON metadata in `last_http_result`. Plugins read it via
    /// `host_http_response_body_len()` + `host_http_response_body_read()`.
    pub http_response_body: Option<Vec<u8>>,

    /// Outbound HTTP request body set by the plugin via
    /// `host_http_request_body_set()`. Consumed by `host_http_call`.
    pub http_request_body: Option<Vec<u8>>,

    /// The spans the plugin opened with `host_span_start` and has not ended,
    /// innermost last. Those still open end with the instance.
    pub(crate) spans: Vec<barbacane_telemetry::tracing::ChildSpan>,
}

/// The most spans a plugin keeps open at once; `host_span_start` refuses more.
const MAX_OPEN_SPANS: usize = 32;

impl PluginState {
    /// Create new plugin state.
    pub fn new(plugin_name: String, limits: &PluginLimits) -> Self {
        Self {
            plugin_name,
            config_hash: String::new(),
            rate_limit_operation: None,
            output_buffer: Vec::new(),
            context: RequestContext::default(),
            max_memory: limits.max_memory_bytes,
            call_deadline: limits.max_execution_ms.max(1),
            hashed_bytes: 0,
            limits: limits.clone(),
            handed_bytes: 0,
            call_started: std::time::Instant::now(),
            max_call_wall_clock: MAX_CALL_WALL_CLOCK,
            http_client: None,
            last_http_result: None,
            secrets: crate::secrets::SecretsStore::new(),
            config_scope: Arc::default(),
            last_secret_result: None,
            rate_limiter: None,
            last_rate_limit_result: None,
            response_cache: None,
            last_cache_result: None,
            response_streamed: false,
            metrics: None,
            kafka_publisher: None,
            nats_publisher: None,
            last_broker_result: None,
            ldap_client: None,
            last_ldap_result: None,
            last_uuid_result: None,
            stream_sender: None,
            ws_upgrade_request: None,
            request_body: None,
            output_body: None,
            http_response_body: None,
            http_request_body: None,
            spans: Vec::new(),
        }
    }

    /// Get the output buffer contents.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output_buffer)
    }

    /// Set the request context for this call.
    pub fn set_context(&mut self, context: RequestContext) {
        self.context = context;
    }

    /// Set the stream sender for host_http_stream (ADR-0023).
    pub fn set_stream_sender(&mut self, sender: Arc<tokio::sync::mpsc::Sender<StreamEvent>>) {
        self.stream_sender = Some(sender);
    }

    /// Take the upstream WebSocket upgrade request from host_ws_upgrade (ADR-0026).
    pub fn take_ws_upgrade_request(&mut self) -> Option<crate::ws_client::WsUpgradeRequest> {
        self.ws_upgrade_request.take()
    }

    /// Set the request body for the next handler call (side-channel).
    pub fn set_request_body(&mut self, body: Option<Vec<u8>>) {
        self.request_body = body;
    }

    /// Take the output body set by the plugin via host_body_set/host_body_clear.
    /// Returns `None` if the plugin didn't call either function (body unchanged).
    /// Returns `Some(None)` if the plugin called host_body_clear.
    /// Returns `Some(Some(bytes))` if the plugin called host_body_set.
    pub fn take_output_body(&mut self) -> Option<Option<Vec<u8>>> {
        self.output_body.take()
    }
}

impl wasmtime::ResourceLimiter for PluginState {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> Result<bool, wasmtime::Error> {
        Ok(desired <= self.max_memory)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> Result<bool, wasmtime::Error> {
        Ok(desired <= MAX_TABLE_ELEMENTS)
    }

    /// One instance per store: the plugin's.
    fn instances(&self) -> usize {
        1
    }

    /// One linear memory, which `max_memory` bounds.
    fn memories(&self) -> usize {
        1
    }

    /// One table, which [`MAX_TABLE_ELEMENTS`] bounds.
    fn tables(&self) -> usize {
        1
    }
}

/// The most elements a plugin's table may hold.
const MAX_TABLE_ELEMENTS: usize = 10_000;

/// A WASM plugin instance ready for execution.
pub struct PluginInstance {
    store: Store<PluginState>,
    _instance: Instance,
    limits: PluginLimits,

    // Cached function references
    init_func: Option<TypedFunc<(i32, i32), i32>>,
    on_request_func: Option<TypedFunc<(i32, i32), i32>>,
    on_response_func: Option<TypedFunc<(i32, i32), i32>>,
    dispatch_func: Option<TypedFunc<(i32, i32), i32>>,
    alloc_func: TypedFunc<i32, i32>,
    memory: Memory,
    /// Allocated per request because the engine's pool was full.
    pool_was_full: bool,
    /// Holds the instance in the live-instances gauge while it lives.
    counted: Option<Counted>,
}

/// Counts a plugin instance as alive until it is dropped.
struct Counted(Arc<barbacane_telemetry::MetricsRegistry>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.wasm_instance_dropped();
    }
}

/// A failed call, naming its cause. wasmtime's own message for a trap is the
/// backtrace header; the reason is underneath it, and budget exhaustion is
/// reported against the budget the call had.
fn call_error(error: wasmtime::Error, fuel: u64, deadline_ms: u64) -> WasmError {
    match error.downcast_ref::<wasmtime::Trap>() {
        Some(wasmtime::Trap::OutOfFuel) => WasmError::Trap(format!(
            "out of fuel: the call used all {fuel} instructions of its budget"
        )),
        Some(wasmtime::Trap::Interrupt) => WasmError::Timeout(deadline_ms),
        _ => WasmError::Trap(format!("{error:#}")),
    }
}

impl PluginInstance {
    /// Create a new plugin instance from a compiled module.
    pub fn new(module: &CompiledModule, limits: PluginLimits) -> Result<Self, WasmError> {
        Self::new_with_all_options(module, limits, None, None, None, None, None, None, None)
    }

    /// Create a new plugin instance with all options including rate limiter and cache.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_all_options(
        module: &CompiledModule,
        limits: PluginLimits,
        http_client: Option<Arc<HttpClient>>,
        secrets: Option<crate::secrets::SecretsStore>,
        rate_limiter: Option<crate::rate_limiter::RateLimiter>,
        response_cache: Option<crate::cache::ResponseCache>,
        nats_publisher: Option<Arc<crate::nats_client::NatsPublisher>>,
        kafka_publisher: Option<Arc<crate::kafka_client::KafkaPublisher>>,
        ldap_client: Option<Arc<crate::ldap_client::LdapClient>>,
    ) -> Result<Self, WasmError> {
        let mut state = PluginState::new(module.name.clone(), &limits);
        state.http_client = http_client;
        state.secrets = secrets.unwrap_or_default();
        state.rate_limiter = rate_limiter;
        state.response_cache = response_cache;
        state.nats_publisher = nats_publisher;
        state.kafka_publisher = kafka_publisher;
        state.ldap_client = ldap_client;
        let Instantiated {
            mut store,
            instance,
            pool_was_full,
        } = module.instantiate(state, &limits)?;

        // Get memory
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| WasmError::MissingExport("memory".into()))?;

        // Cache function references
        let init_func = instance
            .get_typed_func::<(i32, i32), i32>(&mut store, "init")
            .ok();
        let on_request_func = instance
            .get_typed_func::<(i32, i32), i32>(&mut store, "on_request")
            .ok();
        let on_response_func = instance
            .get_typed_func::<(i32, i32), i32>(&mut store, "on_response")
            .ok();
        let dispatch_func = instance
            .get_typed_func::<(i32, i32), i32>(&mut store, "dispatch")
            .ok();
        let alloc_func = instance
            .get_typed_func::<i32, i32>(&mut store, "alloc")
            .map_err(|_| WasmError::MissingExport("alloc".into()))?;

        Ok(Self {
            store,
            _instance: instance,
            limits,
            init_func,
            on_request_func,
            on_response_func,
            dispatch_func,
            alloc_func,
            memory,
            pool_was_full,
            counted: None,
        })
    }

    /// Count this instance in `metrics` for as long as it lives.
    pub(crate) fn count_in(&mut self, metrics: Arc<barbacane_telemetry::MetricsRegistry>) {
        metrics.wasm_instance_created(self.pool_was_full);
        self.counted = Some(Counted(metrics));
    }

    /// Whether this instance was allocated per request because the engine's
    /// pool was full.
    pub fn pool_was_full(&self) -> bool {
        self.pool_was_full
    }

    /// Get the plugin name.
    pub fn name(&self) -> &str {
        &self.store.data().plugin_name
    }

    /// The instance's linear memory.
    pub(crate) fn memory(&self) -> &[u8] {
        self.memory.data(&self.store)
    }

    /// The instance's linear memory, writable.
    pub(crate) fn memory_mut(&mut self) -> &mut [u8] {
        self.memory.data_mut(&mut self.store)
    }

    /// Grow linear memory by `pages`, within the instance's memory limit.
    pub(crate) fn grow_memory(&mut self, pages: u64) -> Result<(), WasmError> {
        self.memory
            .grow(&mut self.store, pages)
            .map(|_| ())
            .map_err(|e| WasmError::Instantiation(format!("cannot grow memory: {e}")))
    }

    /// Write data to the plugin's linear memory and return the pointer.
    ///
    /// The region comes from the plugin's exported `alloc`, so its allocator
    /// owns it and does not hand it out again while the plugin reads it.
    pub fn write_to_memory(&mut self, data: &[u8]) -> Result<i32, WasmError> {
        if data.is_empty() {
            return Ok(0);
        }

        let fuel = self.store.get_fuel().unwrap_or(self.limits.max_fuel);
        let ptr = self
            .alloc_func
            .call(&mut self.store, data.len() as i32)
            .map_err(|e| call_error(e, fuel, self.limits.max_execution_ms.max(1)))?;

        if ptr == 0 {
            let current_size = self.memory.data_size(&self.store);
            return Err(WasmError::MemoryLimitExceeded {
                requested: data.len(),
                limit: self.limits.max_memory_bytes.saturating_sub(current_size),
            });
        }

        self.memory
            .write(&mut self.store, ptr as usize, data)
            .map_err(|e| WasmError::Trap(format!("memory write failed: {}", e)))?;

        Ok(ptr)
    }

    /// Reset fuel and the wall-clock deadline to one call's budget.
    fn reset_budget(&mut self) {
        self.store.data_mut().hashed_bytes = 0;
        self.store.data_mut().handed_bytes = 0;
        self.store.data_mut().call_started = std::time::Instant::now();
        if let Err(e) = self.store.set_fuel(self.limits.max_fuel) {
            tracing::warn!(error = %e, "failed to reset WASM fuel");
        }
        self.store.data_mut().call_deadline = self.limits.max_execution_ms.max(1);
        self.store
            .set_epoch_deadline(self.limits.max_execution_ms.max(1));
    }

    /// Call the init function with the given config.
    pub fn init(&mut self, config_json: &[u8]) -> Result<i32, WasmError> {
        let init_func = self
            .init_func
            .clone()
            .ok_or_else(|| WasmError::MissingExport("init".into()))?;

        // `alloc` runs plugin code: give it a fresh budget rather than what
        // instantiation left over.
        self.reset_budget();
        let ptr = self.write_to_memory(config_json)?;
        let len = config_json.len() as i32;

        self.reset_budget();

        // Call init
        let started = std::time::Instant::now();
        let result = init_func
            .call(&mut self.store, (ptr, len))
            .map_err(|e| call_error(e, self.limits.max_fuel, self.limits.max_execution_ms.max(1)));
        if let Some(metrics) = &self.store.data().metrics {
            let trap = matches!(result, Err(WasmError::Trap(_) | WasmError::Timeout(_)));
            metrics.record_wasm_execution(
                &self.store.data().plugin_name,
                "init",
                started.elapsed().as_secs_f64(),
                trap,
            );
        }
        result
    }

    /// Call on_request with the given request data.
    pub fn on_request(&mut self, request_json: &[u8]) -> Result<i32, WasmError> {
        let func = self
            .on_request_func
            .clone()
            .ok_or_else(|| WasmError::MissingExport("on_request".into()))?;

        self.call_handler("on_request", func, request_json)
    }

    /// Call on_response with the given response data. A non-zero result is a
    /// failure the plugin reports itself (a response it could not parse, an
    /// instance that was never initialised) and is returned as an error.
    pub fn on_response(&mut self, response_json: &[u8]) -> Result<i32, WasmError> {
        let func = self
            .on_response_func
            .clone()
            .ok_or_else(|| WasmError::MissingExport("on_response".into()))?;

        match self.call_handler("on_response", func, response_json)? {
            0 => Ok(0),
            code => Err(WasmError::InvalidReturnCode(code)),
        }
    }

    /// Call dispatch with the given request data.
    pub fn dispatch(&mut self, request_json: &[u8]) -> Result<i32, WasmError> {
        let func = self
            .dispatch_func
            .clone()
            .ok_or_else(|| WasmError::MissingExport("dispatch".into()))?;

        self.call_handler("dispatch", func, request_json)
    }

    /// Call a handler function with data.
    /// Call `function` with `data`, and record its duration, and a trap
    /// (a fault, fuel exhausted or the deadline passed), in the metrics.
    fn call_handler(
        &mut self,
        function: &'static str,
        func: TypedFunc<(i32, i32), i32>,
        data: &[u8],
    ) -> Result<i32, WasmError> {
        let started = std::time::Instant::now();
        let result = self.run_handler(func, data);
        if let Some(metrics) = &self.store.data().metrics {
            let trap = matches!(result, Err(WasmError::Trap(_) | WasmError::Timeout(_)));
            metrics.record_wasm_execution(
                &self.store.data().plugin_name,
                function,
                started.elapsed().as_secs_f64(),
                trap,
            );
        }
        result
    }

    fn run_handler(
        &mut self,
        func: TypedFunc<(i32, i32), i32>,
        data: &[u8],
    ) -> Result<i32, WasmError> {
        // Clear output buffer
        self.store.data_mut().output_buffer.clear();
        self.store.data_mut().hashed_bytes = 0;
        self.store.data_mut().handed_bytes = 0;
        self.store.data_mut().call_started = std::time::Instant::now();

        // Reset fuel before write_to_memory — the `alloc` call runs plugin
        // code and needs fuel. Scale fuel with payload size: large bodies
        // require proportionally more instructions for serde + base64.
        let (fuel, deadline) = self.limits.call_budget(data.len());
        if let Err(e) = self.store.set_fuel(fuel) {
            tracing::warn!(error = %e, "failed to reset WASM fuel");
        }
        self.store.data_mut().call_deadline = deadline;
        self.store.set_epoch_deadline(deadline);

        // Write data to memory (may call plugin's `alloc` export)
        let ptr = self.write_to_memory(data)?;
        let len = data.len() as i32;

        // Call function
        let result = func
            .call(&mut self.store, (ptr, len))
            .map_err(|e| call_error(e, fuel, deadline))?;

        Ok(result)
    }

    /// Get the output buffer contents.
    pub fn take_output(&mut self) -> Vec<u8> {
        self.store.data_mut().take_output()
    }

    /// Set the request context for the next call.
    pub fn set_context(&mut self, context: RequestContext) {
        self.store.data_mut().set_context(context);
    }

    /// Mark the response `on_response` will see as streamed to the client,
    /// so `host_cache_set` refuses to store it without its body.
    pub fn mark_response_streamed(&mut self) {
        self.store.data_mut().response_streamed = true;
    }

    /// Get the current request context (after modifications by host functions).
    pub fn get_context(&self) -> RequestContext {
        self.store.data().context.clone()
    }

    /// Take the last HTTP result buffer (from `host_http_call` or `host_http_stream`).
    ///
    /// Returns `None` if no HTTP call was made or the result was already taken.
    pub fn take_last_http_result(&mut self) -> Option<Vec<u8>> {
        self.store.data_mut().last_http_result.take()
    }

    /// Inject a stream sender for `host_http_stream` before calling `dispatch`.
    ///
    /// The sender is wrapped in an `Arc` so host functions can clone it for
    /// use inside `std::thread::scope` without lifetime conflicts.
    pub fn set_stream_sender(&mut self, sender: Arc<tokio::sync::mpsc::Sender<StreamEvent>>) {
        self.store.data_mut().set_stream_sender(sender);
    }

    /// Take the upstream WebSocket upgrade request from `host_ws_upgrade` (ADR-0026).
    ///
    /// Returns `None` if no WebSocket upgrade was requested or the request
    /// was already taken.
    pub fn take_ws_upgrade_request(&mut self) -> Option<crate::ws_client::WsUpgradeRequest> {
        self.store.data_mut().take_ws_upgrade_request()
    }

    /// Set the registry host functions record metrics in.
    pub fn set_metrics(&mut self, metrics: Option<Arc<barbacane_telemetry::MetricsRegistry>>) {
        self.store.data_mut().metrics = metrics;
    }

    /// Set the hash of the configuration this instance runs with.
    /// Set the operation the next calls keep their rate-limit counts for, or
    /// `None` for counts shared by every operation of the entry.
    pub fn set_rate_limit_operation(&mut self, operation: Option<&str>) {
        self.store.data_mut().rate_limit_operation = operation.map(str::to_string);
    }

    pub fn set_config_hash(&mut self, config_hash: &str) {
        self.store.data_mut().config_hash = config_hash.to_string();
    }

    /// Set what this instance's calls may use: what its plugin's config names.
    pub(crate) fn set_config_scope(&mut self, scope: Arc<crate::pool::ConfigScope>) {
        self.store.data_mut().config_scope = scope;
    }

    /// Set the request/response body for the next handler call (side-channel).
    pub fn set_request_body(&mut self, body: Option<Vec<u8>>) {
        self.store.data_mut().set_request_body(body);
    }

    /// Take the output body set by the plugin via host_body_set/host_body_clear.
    pub fn take_output_body(&mut self) -> Option<Option<Vec<u8>>> {
        self.store.data_mut().take_output_body()
    }
}

/// Register a `host_*_read_result` function that copies data from plugin state to WASM memory.
///
/// All read_result host functions follow the same pattern: take a result buffer from state,
/// get the WASM memory export, copy bytes into the provided buffer, return bytes written.
fn add_read_result_fn(
    linker: &mut Linker<PluginState>,
    name: &str,
    extract: impl Fn(&mut PluginState) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> Result<(), WasmError> {
    linker
        .func_wrap(
            "barbacane",
            name,
            move |mut caller: Caller<'_, PluginState>, buf_ptr: i32, buf_len: i32| -> i32 {
                let result = extract(caller.data_mut());
                if let Some(data) = result {
                    let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                        Some(m) => m,
                        None => return 0,
                    };
                    let copy_len = std::cmp::min(data.len(), buf_len as usize);
                    if memory
                        .write(&mut caller, buf_ptr as usize, &data[..copy_len])
                        .is_ok()
                    {
                        raise_budget_for_result(&mut caller, copy_len);
                        return copy_len as i32;
                    }
                }
                0
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add {}: {}", name, e)))?;
    Ok(())
}

/// Run an LDAP host call: parse the request from plugin memory, execute it on
/// the client's own runtime from outside the tokio context, refresh the epoch
/// deadline, and stash the JSON result for `host_ldap_read_result`.
///
/// Returns the result length, or -1 on an ABI error (bad pointer, unparseable
/// request, no client configured).
fn ldap_host_call<R>(
    mut caller: Caller<'_, PluginState>,
    req_ptr: i32,
    req_len: i32,
    op_name: &str,
    op: impl FnOnce(
            &crate::ldap_client::LdapClient,
            &str,
            &R,
            Duration,
        ) -> Result<crate::ldap::LdapResult, crate::ldap::LdapError>
        + Send,
) -> i32
where
    R: serde::de::DeserializeOwned + Send + Sync,
{
    // A call that has run its wall-clock limit makes no further network call.
    if wall_clock_spent(&caller) {
        return -1;
    }
    let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
        Some(m) => m,
        None => return -1,
    };

    let start = req_ptr as usize;
    let end = start.saturating_add(req_len as usize);
    let data = memory.data(&caller);

    if end > data.len() {
        return -1;
    }

    let request: R = match serde_json::from_slice(&data[start..end]) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("failed to parse {op_name} request: {e}");
            return -1;
        }
    };

    let client = match caller.data().ldap_client.clone() {
        Some(c) => c,
        None => {
            tracing::error!("LDAP client not available");
            return -1;
        }
    };
    // The plugin name partitions the client's connection cache.
    let plugin = caller.data().plugin_name.clone();
    let limit = wall_clock_left(&caller);

    // Use thread::scope to escape the main tokio runtime context, then run the
    // operation on the client's own runtime.
    let result = std::thread::scope(|s| {
        let handle = s.spawn(in_request_span(|| op(&client, &plugin, &request, limit)));

        match handle.join() {
            Ok(result) => Some(result),
            Err(e) => {
                tracing::error!("{op_name} thread panicked: {e:?}");
                None
            }
        }
    });

    // Refresh the execution deadline after blocking directory I/O — see the
    // host_kafka_publish handler for the rationale.
    refresh_deadline(&mut caller);

    let result_json = match result {
        Some(Ok(r)) => serde_json::to_vec(&r),
        Some(Err(e)) => serde_json::to_vec(&crate::ldap::LdapResult::failure(&e)),
        None => serde_json::to_vec(&crate::ldap::LdapResult::failure(
            &crate::ldap::LdapError::ConnectionFailed(format!("{op_name} failed")),
        )),
    };

    match result_json {
        Ok(json) => {
            let len = json.len() as i32;
            caller.data_mut().last_ldap_result = Some(json);
            len
        }
        Err(e) => {
            tracing::error!("failed to serialize {op_name} result: {e}");
            -1
        }
    }
}

/// The first file `tls` names that the plugin's config does not, as
/// `host_get_secret` serves only the references a plugin's config holds.
fn tls_file_outside_config(
    tls: &crate::http_client::TlsConfig,
    config_strings: &std::collections::HashSet<String>,
) -> Option<String> {
    [&tls.client_cert, &tls.client_key, &tls.ca]
        .into_iter()
        .flatten()
        .map(|path| path.to_string_lossy().into_owned())
        .find(|path| !config_strings.contains(path))
}

/// `host_http_call`, and `host_http_pool_call` when `pooled`: send the
/// plugin's request and leave the response for `host_http_read_result`.
fn http_call(mut caller: Caller<'_, PluginState>, req_ptr: i32, req_len: i32, pooled: bool) -> i32 {
    // A call that has run its wall-clock limit makes no further network call.
    if wall_clock_spent(&caller) {
        return -1;
    }
    let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
        Some(m) => m,
        None => return -1,
    };

    let start = req_ptr as usize;
    let end = start.saturating_add(req_len as usize);
    let data = memory.data(&caller);

    if end > data.len() {
        return -1;
    }

    // Parse the request JSON from plugin format
    let plugin_request: PluginHttpRequest = match serde_json::from_slice(&data[start..end]) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("failed to parse HTTP request: {}", e);
            return -1;
        }
    };

    // Body priority: side-channel (host_http_request_body_set) > JSON body.
    // Side-channel avoids base64 overhead for large payloads.
    let body = caller
        .data_mut()
        .http_request_body
        .take()
        .or(plugin_request.body);

    let tls = plugin_request.tls;
    if let Some(path) = tls
        .as_ref()
        .and_then(|tls| tls_file_outside_config(tls, &caller.data().config_scope.strings))
    {
        tracing::error!(
            path = %plugin_text(&path, MAX_PLUGIN_NAME_BYTES),
            "refused a TLS file the plugin's config does not name"
        );
        let mut refused = HttpClientResponse::error(
            502,
            "urn:barbacane:error:upstream-unavailable",
            "Bad Gateway",
            "Upstream request failed",
        );
        let body = refused.body.take();
        let Ok(json) = serde_json::to_vec(&refused) else {
            return -1;
        };
        let len = json.len() as i32;
        caller.data_mut().last_http_result = Some(json);
        caller.data_mut().http_response_body = body;
        return len;
    }
    let endpoints = plugin_request.endpoints;
    let retries = plugin_request.retries.unwrap_or(1);
    if pooled && endpoints.is_empty() {
        tracing::error!("host_http_pool_call: the request lists no endpoint");
        return -1;
    }
    if pooled
        && !caller
            .data()
            .config_scope
            .pools
            .contains(&crate::balancer::pool_key(&endpoints))
    {
        tracing::error!("host_http_pool_call: refused a pool the plugin's config does not list");
        return -1;
    }
    let request = HttpClientRequest {
        method: plugin_request.method,
        url: plugin_request.url,
        headers: plugin_request.headers.into_iter().collect(),
        body,
        timeout: plugin_http_timeout(plugin_request.timeout_ms),
    };

    let metrics = caller.data().metrics.clone();
    // The span of the request being dispatched, which records the endpoint.
    let span = tracing::Span::current();
    let mut used_endpoint: Option<String> = None;

    // Get the HTTP client
    let http_client = match caller.data().http_client.clone() {
        Some(c) => c,
        None => {
            tracing::error!("HTTP client not available");
            return -1;
        }
    };

    // The call runs on the client's own runtime, from a thread of its own:
    // the gateway's runtime is blocked on this WASM call, and `block_on`
    // cannot run inside it. The connection the call opens stays on the
    // client's runtime for the next call.
    let limit = wall_clock_left(&caller);
    let response_result = std::thread::scope(|s| {
        let handle = s.spawn(in_request_span(|| {
            let rt = http_client.runtime();

            rt.block_on(async {
                let call = async {
                    if pooled {
                        let (outcome, endpoint) = http_client
                            .pool_call(
                                request,
                                &endpoints,
                                retries,
                                tls.as_ref(),
                                metrics.as_deref(),
                            )
                            .await;
                        used_endpoint = endpoint;
                        outcome
                    } else {
                        http_client.call_with_tls(request, tls.as_ref()).await
                    }
                };
                // The call, retries included, waits no longer than the
                // plugin call has left.
                let outcome = tokio::time::timeout(limit, call)
                    .await
                    .unwrap_or(Err(crate::http_client::HttpClientError::Timeout));
                match outcome {
                    Ok(mut response) => {
                        // Strip body into side-channel to avoid base64
                        // encoding in the JSON metadata.
                        let body = response.body.take();
                        let json = serde_json::to_vec(&response).ok();
                        Some((json, body))
                    }
                    Err(e) => {
                        // The cause, which can name the upstream, stays in
                        // the log; the response names the kind of failure.
                        tracing::error!("HTTP call failed: {}", e);
                        let mut error_response = match e {
                            crate::http_client::HttpClientError::Timeout => {
                                HttpClientResponse::error(
                                    504,
                                    "urn:barbacane:error:upstream-timeout",
                                    "Gateway Timeout",
                                    "Upstream request timed out",
                                )
                            }
                            crate::http_client::HttpClientError::ConnectionFailed(_) => {
                                HttpClientResponse::error(
                                    502,
                                    "urn:barbacane:error:upstream-unavailable",
                                    "Bad Gateway",
                                    "Failed to connect to upstream",
                                )
                            }
                            _ => HttpClientResponse::error(
                                502,
                                "urn:barbacane:error:upstream-unavailable",
                                "Bad Gateway",
                                "Upstream request failed",
                            ),
                        };
                        // The body goes through the side-channel, as an
                        // upstream response's does: the plugin reads it there.
                        let body = error_response.body.take();
                        let json = serde_json::to_vec(&error_response).ok();
                        Some((json, body))
                    }
                }
            })
        }));

        match handle.join() {
            Ok(result) => result,
            Err(e) => {
                tracing::error!("worker thread panicked: {:?}", e);
                None
            }
        }
    });

    if let Some(endpoint) = &used_endpoint {
        span.record("upstream_endpoint", endpoint.as_str());
    }

    // Refresh the execution deadline after blocking HTTP I/O — see
    // the host_kafka_publish handler for the rationale.
    refresh_deadline(&mut caller);

    match response_result {
        Some((Some(json), body)) => {
            let len = json.len() as i32;
            caller.data_mut().last_http_result = Some(json);
            caller.data_mut().http_response_body = body;
            len
        }
        _ => -1,
    }
}

/// Add host functions to the linker.
pub(crate) fn add_host_functions(linker: &mut Linker<PluginState>) -> Result<(), WasmError> {
    // host_set_output - always available
    linker
        .func_wrap(
            "barbacane",
            "host_set_output",
            |mut caller: Caller<'_, PluginState>, ptr: i32, len: i32| {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return,
                };

                let start = ptr as usize;
                let end = start.saturating_add(len as usize);
                let data = memory.data(&caller);

                if end <= data.len() {
                    let bytes = data[start..end].to_vec();
                    caller.data_mut().output_buffer = bytes;
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_set_output: {}", e)))?;

    // --- Side-channel body host functions ---
    // Bodies travel as raw bytes instead of base64-in-JSON, eliminating
    // the ~3.65× memory overhead per boundary crossing.

    // host_body_len — returns the length of the held body, or -1 if None.
    linker
        .func_wrap(
            "barbacane",
            "host_body_len",
            |caller: Caller<'_, PluginState>| -> i64 {
                match &caller.data().request_body {
                    Some(body) => body.len() as i64,
                    None => -1,
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_body_len: {}", e)))?;

    // host_body_read — copy the held body into WASM memory at ptr.
    add_read_result_fn(linker, "host_body_read", |state| state.request_body.take())?;

    // host_body_set — set the output body from raw bytes in WASM memory.
    linker
        .func_wrap(
            "barbacane",
            "host_body_set",
            |mut caller: Caller<'_, PluginState>, ptr: i32, len: i32| {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return,
                };

                let start = ptr as usize;
                let end = start.saturating_add(len as usize);
                let data = memory.data(&caller);

                if end <= data.len() {
                    let bytes = data[start..end].to_vec();
                    caller.data_mut().output_body = Some(Some(bytes));
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_body_set: {}", e)))?;

    // host_body_clear — explicitly set the output body to None.
    linker
        .func_wrap(
            "barbacane",
            "host_body_clear",
            |mut caller: Caller<'_, PluginState>| {
                caller.data_mut().output_body = Some(None);
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_body_clear: {}", e)))?;

    // host_http_response_body_len — length of the HTTP response body from host_http_call.
    linker
        .func_wrap(
            "barbacane",
            "host_http_response_body_len",
            |caller: Caller<'_, PluginState>| -> i64 {
                match &caller.data().http_response_body {
                    Some(body) => body.len() as i64,
                    None => -1,
                }
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!("failed to add host_http_response_body_len: {}", e))
        })?;

    // host_http_response_body_read — copy HTTP response body into WASM memory.
    add_read_result_fn(linker, "host_http_response_body_read", |state| {
        state.http_response_body.take()
    })?;

    // host_http_request_body_set — set the outbound HTTP request body from WASM memory.
    linker
        .func_wrap(
            "barbacane",
            "host_http_request_body_set",
            |mut caller: Caller<'_, PluginState>, ptr: i32, len: i32| {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return,
                };

                let start = ptr as usize;
                let end = start.saturating_add(len as usize);
                let data = memory.data(&caller);

                if end <= data.len() {
                    let bytes = data[start..end].to_vec();
                    caller.data_mut().http_request_body = Some(bytes);
                }
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!("failed to add host_http_request_body_set: {}", e))
        })?;

    // host_sha256 — SHA-256 of a range of plugin memory, 32 bytes written at
    // out_ptr. Hashed natively, so a large input costs the plugin no fuel; see
    // `crate::hash`. Returns 0, or -1 when a range is outside the memory.
    linker
        .func_wrap(
            "barbacane",
            "host_sha256",
            |mut caller: Caller<'_, PluginState>,
             data_ptr: i32,
             data_len: i32,
             out_ptr: i32|
             -> i32 {
                let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
                    return -1;
                };
                let result = crate::hash::sha256_into(
                    memory.data_mut(&mut caller),
                    data_ptr,
                    data_len,
                    out_ptr,
                );
                // Hashing the body takes wall-clock time the plugin did not
                // spend running, so the deadline is refreshed, as the blocking
                // host calls do, while the call has hashed at most twice its
                // memory limit. Past that, hashing time counts.
                let state = caller.data_mut();
                state.hashed_bytes = state
                    .hashed_bytes
                    .saturating_add(u64::try_from(data_len).unwrap_or(0));
                if state.hashed_bytes <= (state.max_memory as u64).saturating_mul(2) {
                    let deadline = state.call_deadline.max(1);
                    caller.as_context_mut().set_epoch_deadline(deadline);
                }
                match result {
                    Ok(()) => 0,
                    Err(_) => -1,
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_sha256: {}", e)))?;

    // host_log
    linker
        .func_wrap(
            "barbacane",
            "host_log",
            |mut caller: Caller<'_, PluginState>, level: i32, msg_ptr: i32, msg_len: i32| {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return,
                };

                let start = msg_ptr as usize;
                let end = start.saturating_add(msg_len as usize);
                let data = memory.data(&caller);

                if end <= data.len() {
                    if let Some((message, truncated)) =
                        log_message(&data[start..end], MAX_LOG_MESSAGE_BYTES)
                    {
                        let plugin_name = caller.data().plugin_name.clone();
                        match level {
                            0 => tracing::error!(plugin = %plugin_name, truncated, "{}", message),
                            1 => tracing::warn!(plugin = %plugin_name, truncated, "{}", message),
                            2 => tracing::info!(plugin = %plugin_name, truncated, "{}", message),
                            _ => tracing::debug!(plugin = %plugin_name, truncated, "{}", message),
                        }
                    }
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_log: {}", e)))?;

    // host_context_get
    linker
        .func_wrap(
            "barbacane",
            "host_context_get",
            |mut caller: Caller<'_, PluginState>, key_ptr: i32, key_len: i32| -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let start = key_ptr as usize;
                let end = start.saturating_add(key_len as usize);
                let data = memory.data(&caller);

                if end > data.len() {
                    return -1;
                }

                let key = match std::str::from_utf8(&data[start..end]) {
                    Ok(k) => k.to_string(),
                    Err(_) => return -1,
                };

                match caller.data().context.values.get(&key).cloned() {
                    Some(value) => {
                        let len = value.len() as i32;
                        caller.data_mut().context.last_get_result = Some(value);
                        len
                    }
                    None => -1,
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_context_get: {}", e)))?;

    // host_context_read_result
    add_read_result_fn(linker, "host_context_read_result", |state| {
        state.context.last_get_result.take().map(String::into_bytes)
    })?;

    // host_context_set
    linker
        .func_wrap(
            "barbacane",
            "host_context_set",
            |mut caller: Caller<'_, PluginState>,
             key_ptr: i32,
             key_len: i32,
             val_ptr: i32,
             val_len: i32| {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return,
                };

                let key_start = key_ptr as usize;
                let key_end = key_start.saturating_add(key_len as usize);
                let val_start = val_ptr as usize;
                let val_end = val_start.saturating_add(val_len as usize);

                // Read data first, then mutate
                let data = memory.data(&caller);
                if key_end <= data.len() && val_end <= data.len() {
                    let key_result =
                        std::str::from_utf8(&data[key_start..key_end]).map(String::from);
                    let val_result =
                        std::str::from_utf8(&data[val_start..val_end]).map(String::from);

                    if let (Ok(key), Ok(value)) = (key_result, val_result) {
                        let state = caller.data_mut();
                        if !state.context.set(key, value) {
                            tracing::warn!(
                                plugin = %state.plugin_name,
                                "request context full; the value is not set"
                            );
                        }
                    }
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_context_set: {}", e)))?;

    // host_clock_now
    linker
        .func_wrap(
            "barbacane",
            "host_clock_now",
            |_caller: Caller<'_, PluginState>| -> i64 {
                use std::time::Instant;

                static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
                let start = START.get_or_init(Instant::now);

                start.elapsed().as_millis() as i64
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_clock_now: {}", e)))?;

    // host_time_now - alias for host_clock_now (deprecated, use host_clock_now)
    linker
        .func_wrap(
            "barbacane",
            "host_time_now",
            |_caller: Caller<'_, PluginState>| -> i64 {
                use std::time::Instant;

                static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
                let start = START.get_or_init(Instant::now);

                start.elapsed().as_millis() as i64
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_time_now: {}", e)))?;

    // host_get_unix_timestamp - returns current Unix timestamp in seconds
    linker
        .func_wrap(
            "barbacane",
            "host_get_unix_timestamp",
            |_caller: Caller<'_, PluginState>| -> u64 {
                use std::time::{SystemTime, UNIX_EPOCH};

                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!("failed to add host_get_unix_timestamp: {}", e))
        })?;

    // host_uuid_generate - generates UUID v7 and returns length
    linker
        .func_wrap(
            "barbacane",
            "host_uuid_generate",
            |mut caller: Caller<'_, PluginState>| -> i32 {
                let uuid = uuid::Uuid::now_v7().to_string();
                let len = uuid.len() as i32;
                caller.data_mut().last_uuid_result = Some(uuid.into_bytes());
                len
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!("failed to add host_uuid_generate: {}", e))
        })?;

    // host_uuid_read_result - copies generated UUID to WASM memory
    add_read_result_fn(linker, "host_uuid_read_result", |state| {
        state.last_uuid_result.take()
    })?;

    // host_http_call - make outbound HTTP request
    linker
        .func_wrap(
            "barbacane",
            "host_http_call",
            |caller: Caller<'_, PluginState>, req_ptr: i32, req_len: i32| -> i32 {
                http_call(caller, req_ptr, req_len, false)
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_http_call: {}", e)))?;

    // host_http_pool_call - send to one endpoint of a pool (ADR-0035)
    linker
        .func_wrap(
            "barbacane",
            "host_http_pool_call",
            |caller: Caller<'_, PluginState>, req_ptr: i32, req_len: i32| -> i32 {
                http_call(caller, req_ptr, req_len, true)
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!("failed to add host_http_pool_call: {}", e))
        })?;

    // host_http_read_result - read HTTP response (works for both host_http_call and host_http_stream)
    add_read_result_fn(linker, "host_http_read_result", |state| {
        state.last_http_result.take()
    })?;

    // host_http_stream - streaming HTTP request (ADR-0023)
    //
    // Same request format as host_http_call. The host forwards the response
    // headers, then each body chunk, through the stream_sender channel as the
    // upstream delivers them; a full channel waits for the client, so the
    // body is never held in host memory. Without a channel (a call outside a
    // dispatch), the body is read like host_http_call's, within
    // max_response_bytes. Returns the length of the metadata-only result
    // (status and headers, read with host_http_read_result), or -1 on error.
    linker
        .func_wrap(
            "barbacane",
            "host_http_stream",
            |mut caller: Caller<'_, PluginState>, req_ptr: i32, req_len: i32| -> i32 {
                // A call that has run its wall-clock limit makes no further network call.
                if wall_clock_spent(&caller) {
                    return -1;
                }
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let start = req_ptr as usize;
                let end = start.saturating_add(req_len as usize);
                let data = memory.data(&caller);

                if end > data.len() {
                    return -1;
                }

                let plugin_request: PluginHttpRequest =
                    match serde_json::from_slice(&data[start..end]) {
                        Ok(r) => r,
                        Err(e) => {
                            tracing::error!("host_http_stream: failed to parse request: {}", e);
                            return -1;
                        }
                    };

                // Body priority: side-channel (host_http_request_body_set) > JSON body.
                let body = caller
                    .data_mut()
                    .http_request_body
                    .take()
                    .or(plugin_request.body);

                let tls = plugin_request.tls;
                if let Some(path) = tls
                    .as_ref()
                    .and_then(|tls| tls_file_outside_config(tls, &caller.data().config_scope.strings))
                {
                    tracing::error!(
                        path = %path,
                        "host_http_stream: refused a TLS file the plugin's config does not name"
                    );
                    return -1;
                }
                let request = HttpClientRequest {
                    method: plugin_request.method,
                    url: plugin_request.url,
                    headers: plugin_request.headers.into_iter().collect(),
                    body,
                    timeout: plugin_http_timeout(plugin_request.timeout_ms),
                };

                let http_client = match caller.data().http_client.clone() {
                    Some(c) => c,
                    None => {
                        tracing::error!("host_http_stream: HTTP client not available");
                        return -1;
                    }
                };

                // Clone the stream sender (Arc makes this cheap).
                let stream_sender = caller.data().stream_sender.clone();

                let response_result = std::thread::scope(|s| {
                    let handle = s.spawn(in_request_span(|| {
                        // The client's own runtime, as `http_call` uses.
                        let rt = http_client.runtime();

                        rt.block_on(async {
                            use futures_util::StreamExt;

                            let idle = request
                                .timeout
                                .unwrap_or_else(|| http_client.default_timeout());
                            match http_client.stream_raw(request, tls.as_ref()).await {
                                Ok(upstream) => {
                                    let status = upstream.status().as_u16();
                                    let upstream_headers =
                                        crate::http_client::response_header_fields(upstream.headers());

                                    // Send headers through the streaming channel. A
                                    // closed channel means the client is gone: there
                                    // is no one to stream to.
                                    let mut client_present = true;
                                    if let Some(tx) = &stream_sender {
                                        client_present = send_within(
                                            tx,
                                            StreamEvent::Headers {
                                                status,
                                                headers: upstream_headers.clone(),
                                            },
                                            STREAM_SEND_TIMEOUT,
                                        )
                                        .await;
                                    }

                                    // Forward body chunks as they arrive. Without a
                                    // channel the body is retained, within the cap.
                                    let limit = http_client.max_response_bytes();
                                    let mut retained: Option<Vec<u8>> = None;
                                    let mut byte_stream = upstream.bytes_stream();

                                    while client_present {
                                        // The upstream may go `idle` without
                                        // sending; the stream itself may last.
                                        let next = match &stream_sender {
                                            // A client that leaves stops the read
                                            // at once, whether or not the upstream
                                            // sends anything more.
                                            Some(tx) => tokio::select! {
                                                biased;
                                                () = tx.closed() => {
                                                    tracing::debug!(
                                                        "host_http_stream: client went away, upstream read stopped"
                                                    );
                                                    break;
                                                }
                                                next = tokio::time::timeout(idle, byte_stream.next()) => next,
                                            },
                                            None => tokio::time::timeout(idle, byte_stream.next()).await,
                                        };
                                        let Ok(next) = next else {
                                            tracing::error!(
                                                "host_http_stream: the upstream sent nothing for {}s",
                                                idle.as_secs()
                                            );
                                            if let Some(tx) = &stream_sender {
                                                let _ = tx
                                                    .send(StreamEvent::Error(format!(
                                                        "the upstream sent nothing for {}s",
                                                        idle.as_secs()
                                                    )))
                                                    .await;
                                            }
                                            return None;
                                        };
                                        let chunk = match next {
                                            Some(Ok(chunk)) => chunk,
                                            Some(Err(e)) => {
                                                tracing::error!(
                                                    "host_http_stream: upstream read error: {}",
                                                    e
                                                );
                                                if let Some(tx) = &stream_sender {
                                                    let _ = tx
                                                        .send(StreamEvent::Error(format!(
                                                            "the upstream response failed: {e}"
                                                        )))
                                                        .await;
                                                }
                                                return None;
                                            }
                                            None => break,
                                        };
                                        if let Some(tx) = &stream_sender {
                                            client_present = send_within(
                                                tx,
                                                StreamEvent::Chunk(chunk),
                                                STREAM_SEND_TIMEOUT,
                                            )
                                            .await;
                                        } else {
                                            let body = retained.get_or_insert_with(Vec::new);
                                            if body.len().saturating_add(chunk.len()) > limit {
                                                tracing::error!(
                                                    "host_http_stream: the response is larger than {limit} bytes"
                                                );
                                                return None;
                                            }
                                            body.extend_from_slice(&chunk);
                                        }
                                    }

                                    // Metadata-only JSON for host_http_read_result; the
                                    // body, when retained, goes through the side-channel.
                                    let complete = HttpClientResponse {
                                        status,
                                        headers: upstream_headers.into_iter().collect(),
                                        body: None,
                                    };
                                    let json = serde_json::to_vec(&complete).ok();
                                    Some((json, retained))
                                }
                                Err(e) => {
                                    tracing::error!("host_http_stream: request failed: {}", e);
                                    None
                                }
                            }
                        })
                    }));

                    match handle.join() {
                        Ok(result) => result,
                        Err(e) => {
                            tracing::error!("host_http_stream: worker thread panicked: {:?}", e);
                            None
                        }
                    }
                });

                // Refresh the execution deadline after blocking HTTP I/O — see
                // the host_kafka_publish handler for the rationale.
                refresh_deadline(&mut caller);

                match response_result {
                    Some((Some(json), body)) => {
                        let len = json.len() as i32;
                        caller.data_mut().last_http_result = Some(json);
                        caller.data_mut().http_response_body = body;
                        len
                    }
                    _ => -1,
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_http_stream: {}", e)))?;

    // host_ws_upgrade - request an upstream WebSocket connection (ADR-0026)
    //
    // The plugin sends a JSON payload: { url, connect_timeout_ms, headers }.
    // The request is validated and stored in PluginState. The actual TCP
    // connection is deferred to the async relay task on the main tokio runtime,
    // because a TcpStream must be created on the runtime that will drive it
    // (a temporary runtime's I/O driver dies when the runtime drops).
    // Returns 0 on success (valid request), -1 on parse failure.
    linker
        .func_wrap(
            "barbacane",
            "host_ws_upgrade",
            |mut caller: Caller<'_, PluginState>, req_ptr: i32, req_len: i32| -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let start = req_ptr as usize;
                let end = start.saturating_add(req_len as usize);
                let data = memory.data(&caller);

                if end > data.len() {
                    return -1;
                }

                let ws_request: crate::ws_client::WsUpgradeRequest =
                    match serde_json::from_slice(&data[start..end]) {
                        Ok(r) => r,
                        Err(e) => {
                            tracing::error!("host_ws_upgrade: failed to parse request: {}", e);
                            let err_msg = format!("invalid upgrade request: {}", e);
                            caller.data_mut().last_http_result = Some(err_msg.into_bytes());
                            return -1;
                        }
                    };

                let plugin_name = caller.data().plugin_name.clone();
                tracing::debug!(
                    plugin = %plugin_name,
                    url = %ws_request.url,
                    "host_ws_upgrade: storing request for deferred connection"
                );

                // Store the request; the actual connection happens on the main
                // runtime inside the relay task (see relay_websocket).
                caller.data_mut().ws_upgrade_request = Some(ws_request);
                0
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_ws_upgrade: {}", e)))?;

    // host_verify_signature - verify a cryptographic signature using a JWK
    linker
        .func_wrap(
            "barbacane",
            "host_verify_signature",
            |mut caller: Caller<'_, PluginState>, req_ptr: i32, req_len: i32| -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let start = req_ptr as usize;
                let end = start.saturating_add(req_len as usize);
                let data = memory.data(&caller);

                if end > data.len() {
                    return -1;
                }

                // Parse the verification request
                let request: crate::crypto::VerifySignatureRequest =
                    match serde_json::from_slice(&data[start..end]) {
                        Ok(r) => r,
                        Err(e) => {
                            tracing::error!(
                                plugin = %caller.data_mut().plugin_name,
                                "failed to parse verify_signature request: {}", e
                            );
                            return -1;
                        }
                    };

                // Perform verification
                match crate::crypto::verify_signature(&request) {
                    Ok(true) => 1,
                    Ok(false) => 0,
                    Err(e) => {
                        tracing::error!(
                            plugin = %caller.data_mut().plugin_name,
                            "signature verification error: {}", e
                        );
                        -1
                    }
                }
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!("failed to add host_verify_signature: {}", e))
        })?;

    // host_get_secret - get a secret by reference
    linker
        .func_wrap(
            "barbacane",
            "host_get_secret",
            |mut caller: Caller<'_, PluginState>, ref_ptr: i32, ref_len: i32| -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let start = ref_ptr as usize;
                let end = start.saturating_add(ref_len as usize);
                let data = memory.data(&caller);

                if end > data.len() {
                    return -1;
                }

                // Read the secret reference from plugin memory
                let secret_ref = match std::str::from_utf8(&data[start..end]) {
                    Ok(r) => r.to_string(),
                    Err(_) => return -1,
                };

                // Look up in secrets store
                match caller.data().secrets.get(&secret_ref) {
                    Some(value) => {
                        let bytes = value.as_bytes().to_vec();
                        let len = bytes.len() as i32;
                        caller.data_mut().last_secret_result = Some(bytes);
                        len
                    }
                    None => {
                        tracing::warn!(
                            plugin = %caller.data().plugin_name,
                            reference = %plugin_text(&secret_ref, MAX_PLUGIN_NAME_BYTES),
                            "secret not found in store"
                        );
                        -1
                    }
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_get_secret: {}", e)))?;

    // host_secret_read_result - read secret value into plugin memory
    add_read_result_fn(linker, "host_secret_read_result", |state| {
        state.last_secret_result.take()
    })?;

    // host_rate_limit_check - check rate limit for a key
    linker
        .func_wrap(
            "barbacane",
            "host_rate_limit_check",
            |mut caller: Caller<'_, PluginState>,
             key_ptr: i32,
             key_len: i32,
             quota: u32,
             window_secs: u32|
             -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let start = key_ptr as usize;
                let end = start.saturating_add(key_len as usize);
                let data = memory.data(&caller);

                if end > data.len() {
                    return -1;
                }

                // Read the partition key from plugin memory
                let key = match std::str::from_utf8(&data[start..end]) {
                    Ok(k) => k.to_string(),
                    Err(_) => return -1,
                };

                // Get the rate limiter
                let rate_limiter = match &caller.data().rate_limiter {
                    Some(rl) => rl.clone(),
                    None => {
                        tracing::error!("rate limiter not available");
                        return -1;
                    }
                };

                let state = caller.data();
                let scope = rate_limit_scope(
                    &state.plugin_name,
                    &state.config_hash,
                    state.rate_limit_operation.as_deref(),
                );

                // Check the rate limit
                let result = rate_limiter.check(&scope, &key, quota, window_secs as u64);

                // Serialize the result
                match serde_json::to_vec(&result) {
                    Ok(json) => {
                        let len = json.len() as i32;
                        caller.data_mut().last_rate_limit_result = Some(json);
                        len
                    }
                    Err(e) => {
                        tracing::error!("failed to serialize rate limit result: {}", e);
                        -1
                    }
                }
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!("failed to add host_rate_limit_check: {}", e))
        })?;

    // host_rate_limit_read_result - read rate limit result into plugin memory
    add_read_result_fn(linker, "host_rate_limit_read_result", |state| {
        state.last_rate_limit_result.take()
    })?;

    // host_cache_get - look up a cached response
    linker
        .func_wrap(
            "barbacane",
            "host_cache_get",
            |mut caller: Caller<'_, PluginState>, key_ptr: i32, key_len: i32| -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let start = key_ptr as usize;
                let end = start.saturating_add(key_len as usize);
                let data = memory.data(&caller);

                if end > data.len() {
                    return -1;
                }

                // Read the cache key from plugin memory
                let key = match std::str::from_utf8(&data[start..end]) {
                    Ok(k) => k.to_string(),
                    Err(_) => return -1,
                };

                // Get the response cache
                let cache = match &caller.data().response_cache {
                    Some(c) => c.clone(),
                    None => {
                        tracing::error!("response cache not available");
                        return -1;
                    }
                };

                let result = cache.get(&cache_scope(caller.data()), &key);

                // Serialize the result
                match serde_json::to_vec(&result) {
                    Ok(json) => {
                        let len = json.len() as i32;
                        caller.data_mut().last_cache_result = Some(json);
                        // Encoding a large entry is the host's time, not the
                        // plugin's.
                        refresh_deadline(&mut caller);
                        len
                    }
                    Err(e) => {
                        tracing::error!("failed to serialize cache result: {}", e);
                        -1
                    }
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_cache_get: {}", e)))?;

    // host_cache_set - store a response in the cache
    linker
        .func_wrap(
            "barbacane",
            "host_cache_set",
            |mut caller: Caller<'_, PluginState>,
             key_ptr: i32,
             key_len: i32,
             entry_ptr: i32,
             entry_len: i32,
             ttl_secs: u32|
             -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let key_start = key_ptr as usize;
                let key_end = key_start.saturating_add(key_len as usize);
                let entry_start = entry_ptr as usize;
                let entry_end = entry_start.saturating_add(entry_len as usize);
                let data = memory.data(&caller);

                if key_end > data.len() || entry_end > data.len() {
                    return -1;
                }

                // Read the cache key
                let key = match std::str::from_utf8(&data[key_start..key_end]) {
                    Ok(k) => k.to_string(),
                    Err(_) => return -1,
                };

                // Parse the cache entry JSON
                let entry: crate::cache::CacheEntry =
                    match serde_json::from_slice(&data[entry_start..entry_end]) {
                        Ok(e) => e,
                        Err(e) => {
                            tracing::error!("failed to parse cache entry: {}", e);
                            return -1;
                        }
                    };

                // A streamed response reaches on_response without its body.
                if caller.data().response_streamed {
                    tracing::debug!(key = %key, "a streamed response is not cached");
                    return -1;
                }

                // Get the response cache
                let cache = match &caller.data().response_cache {
                    Some(c) => c.clone(),
                    None => {
                        tracing::error!("response cache not available");
                        return -1;
                    }
                };

                cache.set(&cache_scope(caller.data()), &key, entry, ttl_secs as u64);
                0 // Success
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_cache_set: {}", e)))?;

    // host_cache_read_result - read cache lookup result into plugin memory
    add_read_result_fn(linker, "host_cache_read_result", |state| {
        state.last_cache_result.take()
    })?;

    // === Telemetry Host Functions ===

    // host_metric_counter_inc - increment a plugin counter metric
    linker
        .func_wrap(
            "barbacane",
            "host_metric_counter_inc",
            |mut caller: Caller<'_, PluginState>,
             name_ptr: i32,
             name_len: i32,
             labels_ptr: i32,
             labels_len: i32,
             value: f64| {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return,
                };

                let data = memory.data(&caller);
                let name_start = name_ptr as usize;
                let name_end = name_start.saturating_add(name_len as usize);
                let labels_start = labels_ptr as usize;
                let labels_end = labels_start.saturating_add(labels_len as usize);

                if name_end > data.len() || labels_end > data.len() {
                    return;
                }

                let name = match std::str::from_utf8(&data[name_start..name_end]) {
                    Ok(n) => n.to_string(),
                    Err(_) => return,
                };

                let labels_json = match std::str::from_utf8(&data[labels_start..labels_end]) {
                    Ok(l) => l.to_string(),
                    Err(_) => return,
                };

                let plugin_name = caller.data().plugin_name.clone();
                if let Some(metrics) = &caller.data().metrics {
                    metrics.plugin_counter_inc(&plugin_name, &name, &labels_json, value as u64);
                }
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!("failed to add host_metric_counter_inc: {}", e))
        })?;

    // host_metric_histogram_observe - observe a plugin histogram metric
    linker
        .func_wrap(
            "barbacane",
            "host_metric_histogram_observe",
            |mut caller: Caller<'_, PluginState>,
             name_ptr: i32,
             name_len: i32,
             labels_ptr: i32,
             labels_len: i32,
             value: f64| {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return,
                };

                let data = memory.data(&caller);
                let name_start = name_ptr as usize;
                let name_end = name_start.saturating_add(name_len as usize);
                let labels_start = labels_ptr as usize;
                let labels_end = labels_start.saturating_add(labels_len as usize);

                if name_end > data.len() || labels_end > data.len() {
                    return;
                }

                let name = match std::str::from_utf8(&data[name_start..name_end]) {
                    Ok(n) => n.to_string(),
                    Err(_) => return,
                };

                let labels_json = match std::str::from_utf8(&data[labels_start..labels_end]) {
                    Ok(l) => l.to_string(),
                    Err(_) => return,
                };

                let plugin_name = caller.data().plugin_name.clone();
                if let Some(metrics) = &caller.data().metrics {
                    metrics.plugin_histogram_observe(&plugin_name, &name, &labels_json, value);
                }
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!(
                "failed to add host_metric_histogram_observe: {}",
                e
            ))
        })?;

    // host_span_start - open a child span of the request's span; returns its id
    // Full implementation requires passing span context through RequestContext
    linker
        .func_wrap(
            "barbacane",
            "host_span_start",
            |mut caller: Caller<'_, PluginState>, name_ptr: i32, name_len: i32| -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let data = memory.data(&caller);
                let start = name_ptr as usize;
                let end = start.saturating_add(name_len as usize);

                if end > data.len() {
                    return -1;
                }

                let span_name = match std::str::from_utf8(&data[start..end]) {
                    Ok(n) => n,
                    Err(_) => return -1,
                };

                let span_name = span_name.to_string();
                let state = caller.data_mut();
                if state.spans.len() >= MAX_OPEN_SPANS {
                    return -1;
                }
                // A child of the request's span, named after the plugin.
                let span = barbacane_telemetry::tracing::ChildSpan::start(
                    plugin_span_name(&state.plugin_name, &span_name),
                    Vec::new(),
                );
                state.spans.push(span);
                state.spans.len() as i32
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_span_start: {}", e)))?;

    // host_span_end - end the current span
    linker
        .func_wrap(
            "barbacane",
            "host_span_end",
            |mut caller: Caller<'_, PluginState>| {
                // Dropping the innermost open span ends it.
                caller.data_mut().spans.pop();
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_span_end: {}", e)))?;

    // host_span_set_attribute - set an attribute on the current span
    linker
        .func_wrap(
            "barbacane",
            "host_span_set_attribute",
            |mut caller: Caller<'_, PluginState>,
             key_ptr: i32,
             key_len: i32,
             val_ptr: i32,
             val_len: i32| {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return,
                };

                let data = memory.data(&caller);
                let key_start = key_ptr as usize;
                let key_end = key_start.saturating_add(key_len as usize);
                let val_start = val_ptr as usize;
                let val_end = val_start.saturating_add(val_len as usize);

                if key_end > data.len() || val_end > data.len() {
                    return;
                }

                let key = match std::str::from_utf8(&data[key_start..key_end]) {
                    Ok(k) => k,
                    Err(_) => return,
                };

                let value = match std::str::from_utf8(&data[val_start..val_end]) {
                    Ok(v) => v,
                    Err(_) => return,
                };

                let (key, value) = plugin_span_attribute(key, value);
                if let Some(span) = caller.data_mut().spans.last_mut() {
                    span.set_attribute(key, value);
                }
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!("failed to add host_span_set_attribute: {}", e))
        })?;

    // === Broker Host Functions (M10) ===

    // host_kafka_publish - publish a message to Kafka
    linker
        .func_wrap(
            "barbacane",
            "host_kafka_publish",
            |mut caller: Caller<'_, PluginState>, msg_ptr: i32, msg_len: i32| -> i32 {
                // A call that has run its wall-clock limit makes no further network call.
                if wall_clock_spent(&caller) {
                    return -1;
                }
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let start = msg_ptr as usize;
                let end = start.saturating_add(msg_len as usize);
                let data = memory.data(&caller);

                if end > data.len() {
                    return -1;
                }

                // Parse the broker message from plugin memory
                let message: BrokerMessage = match serde_json::from_slice(&data[start..end]) {
                    Ok(m) => m,
                    Err(e) => {
                        tracing::error!("failed to parse broker message: {}", e);
                        return -1;
                    }
                };

                // Extract URL (broker addresses) from the message
                let brokers = match &message.url {
                    Some(u) => u.clone(),
                    None => {
                        tracing::error!("Kafka publish: missing url in broker message");
                        return -1;
                    }
                };

                // Get the Kafka publisher
                let publisher = match caller.data().kafka_publisher.clone() {
                    Some(p) => p,
                    None => {
                        tracing::error!("Kafka publisher not available");
                        return -1;
                    }
                };

                let topic = message.topic.clone();
                let key = message.key.clone();
                let tls = message.tls;
                let payload = match message.payload_bytes() {
                    Ok(payload) => payload,
                    Err(e) => {
                        tracing::error!("Kafka publish: {e}");
                        return -1;
                    }
                };
                let headers = message.headers.clone();
                let limit = wall_clock_left(&caller);

                // Use thread::scope to escape the main tokio runtime context,
                // then call publish_blocking which uses the publisher's own runtime.
                let result = std::thread::scope(|s| {
                    let handle = s.spawn(in_request_span(|| {
                        publisher
                            .publish_blocking(limit, &brokers, tls, &topic, key, &payload, headers)
                    }));

                    match handle.join() {
                        Ok(result) => Some(result),
                        Err(e) => {
                            tracing::error!("Kafka publish thread panicked: {:?}", e);
                            None
                        }
                    }
                });

                // The publish above blocked on native broker I/O (connect,
                // metadata, produce) while the epoch clock advanced. That wait is
                // not WASM CPU work, so refresh the execution deadline; otherwise a
                // slow or unavailable broker trips the epoch guard and the dispatch
                // traps (500) instead of returning a clean broker error (502).
                refresh_deadline(&mut caller);

                // Serialize the result
                let result_json = match result {
                    Some(Ok(r)) => serde_json::to_vec(&r),
                    Some(Err(e)) => {
                        tracing::warn!(
                            topic = %plugin_text(&message.topic, MAX_PLUGIN_NAME_BYTES),
                            error = %e,
                            "Kafka publish failed"
                        );
                        let error_result =
                            crate::broker::PublishResult::failure(message.topic, e.to_string());
                        serde_json::to_vec(&error_result)
                    }
                    None => {
                        let error_result = crate::broker::PublishResult::failure(
                            message.topic,
                            "Kafka publish failed".to_string(),
                        );
                        serde_json::to_vec(&error_result)
                    }
                };

                match result_json {
                    Ok(json) => {
                        let len = json.len() as i32;
                        caller.data_mut().last_broker_result = Some(json);
                        len
                    }
                    Err(e) => {
                        tracing::error!("failed to serialize broker result: {}", e);
                        -1
                    }
                }
            },
        )
        .map_err(|e| {
            WasmError::Instantiation(format!("failed to add host_kafka_publish: {}", e))
        })?;

    // host_nats_publish - publish a message to NATS
    linker
        .func_wrap(
            "barbacane",
            "host_nats_publish",
            |mut caller: Caller<'_, PluginState>, msg_ptr: i32, msg_len: i32| -> i32 {
                // A call that has run its wall-clock limit makes no further network call.
                if wall_clock_spent(&caller) {
                    return -1;
                }
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return -1,
                };

                let start = msg_ptr as usize;
                let end = start.saturating_add(msg_len as usize);
                let data = memory.data(&caller);

                if end > data.len() {
                    return -1;
                }

                // Parse the broker message from plugin memory
                let message: BrokerMessage = match serde_json::from_slice(&data[start..end]) {
                    Ok(m) => m,
                    Err(e) => {
                        tracing::error!("failed to parse broker message: {}", e);
                        return -1;
                    }
                };

                // Extract URL from the message
                let url = match &message.url {
                    Some(u) => u.clone(),
                    None => {
                        tracing::error!("NATS publish: missing url in broker message");
                        return -1;
                    }
                };

                // Get the NATS publisher
                let publisher = match caller.data().nats_publisher.clone() {
                    Some(p) => p,
                    None => {
                        tracing::error!("NATS publisher not available");
                        return -1;
                    }
                };

                let subject = message.topic.clone();
                let payload = match message.payload_bytes() {
                    Ok(payload) => bytes::Bytes::from(payload),
                    Err(e) => {
                        tracing::error!("NATS publish: {e}");
                        return -1;
                    }
                };
                let headers = message.headers.clone();
                let limit = wall_clock_left(&caller);

                // Use thread::scope to escape the main tokio runtime context,
                // then call publish_blocking which uses the publisher's own runtime.
                let result = std::thread::scope(|s| {
                    let handle = s.spawn(in_request_span(|| {
                        publisher.publish_blocking(limit, &url, &subject, payload, headers)
                    }));

                    match handle.join() {
                        Ok(result) => Some(result),
                        Err(e) => {
                            tracing::error!("NATS publish thread panicked: {:?}", e);
                            None
                        }
                    }
                });

                // Refresh the execution deadline after blocking broker I/O — see
                // the host_kafka_publish handler for the rationale.
                refresh_deadline(&mut caller);

                // Serialize the result
                let result_json = match result {
                    Some(Ok(r)) => serde_json::to_vec(&r),
                    Some(Err(e)) => {
                        tracing::warn!(
                            subject = %plugin_text(&message.topic, MAX_PLUGIN_NAME_BYTES),
                            error = %e,
                            "NATS publish failed"
                        );
                        let error_result =
                            crate::broker::PublishResult::failure(message.topic, e.to_string());
                        serde_json::to_vec(&error_result)
                    }
                    None => {
                        let error_result = crate::broker::PublishResult::failure(
                            message.topic,
                            "NATS publish failed".to_string(),
                        );
                        serde_json::to_vec(&error_result)
                    }
                };

                match result_json {
                    Ok(json) => {
                        let len = json.len() as i32;
                        caller.data_mut().last_broker_result = Some(json);
                        len
                    }
                    Err(e) => {
                        tracing::error!("failed to serialize broker result: {}", e);
                        -1
                    }
                }
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_nats_publish: {}", e)))?;

    // host_broker_read_result - read broker publish result into plugin memory
    add_read_result_fn(linker, "host_broker_read_result", |state| {
        state.last_broker_result.take()
    })?;

    // === LDAP Host Functions ===

    // host_ldap_bind - verify credentials with a simple bind on a fresh connection
    linker
        .func_wrap(
            "barbacane",
            "host_ldap_bind",
            |caller: Caller<'_, PluginState>, req_ptr: i32, req_len: i32| -> i32 {
                ldap_host_call::<crate::ldap::LdapBindRequest>(
                    caller,
                    req_ptr,
                    req_len,
                    "LDAP bind",
                    |client, _plugin, req, limit| client.bind_blocking(limit, req),
                )
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_ldap_bind: {}", e)))?;

    // host_ldap_search - search on a cached service-account connection
    linker
        .func_wrap(
            "barbacane",
            "host_ldap_search",
            |caller: Caller<'_, PluginState>, req_ptr: i32, req_len: i32| -> i32 {
                ldap_host_call::<crate::ldap::LdapSearchRequest>(
                    caller,
                    req_ptr,
                    req_len,
                    "LDAP search",
                    |client, plugin, req, limit| client.search_blocking(limit, plugin, req),
                )
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("failed to add host_ldap_search: {}", e)))?;

    // host_ldap_read_result - read the bind/search result into plugin memory
    add_read_result_fn(linker, "host_ldap_read_result", |state| {
        state.last_ldap_result.take()
    })?;

    // ── WASI stubs ──────────────────────────────────────────────────────
    // Plugins built for wasm32-wasip1 (e.g. cel) import a few WASI functions.
    // These stubs are the whole WASI surface: `validate::WASI_IMPORTS` lists
    // them, and a plugin importing any other is refused before it is linked.

    // random_get — fill the guest buffer with cryptographically secure random
    // bytes from the host CSPRNG. WASI imports are not capability-gated, so any
    // wasm32-wasip1 plugin links this; getrandom (and thus rand / uuid::new_v4 /
    // crypto nonces) and std HashMap's RandomState both route through it. The
    // previous deterministic fill made those values predictable across every
    // call and re-enabled HashDoS (WA random_get).
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "random_get",
            |mut caller: Caller<'_, PluginState>, buf_ptr: i32, buf_len: i32| -> i32 {
                use aws_lc_rs::rand::SecureRandom;
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return 1,
                };
                let start = buf_ptr as usize;
                let end = start.saturating_add(buf_len as usize);
                let data = memory.data_mut(&mut caller);
                if end > data.len() {
                    return 1;
                }
                // Fail closed: never fall back to predictable bytes on RNG error.
                let rng = aws_lc_rs::rand::SystemRandom::new();
                if rng.fill(&mut data[start..end]).is_err() {
                    return 1;
                }
                0
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("wasi stub: {e}")))?;

    // sched_yield — no-op, always succeeds.
    linker
        .func_wrap("wasi_snapshot_preview1", "sched_yield", || -> i32 { 0 })
        .map_err(|e| WasmError::Instantiation(format!("wasi stub: {e}")))?;

    // clock_time_get — returns current time in nanoseconds.
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "clock_time_get",
            |mut caller: Caller<'_, PluginState>,
             clock_id: i32,
             _precision: i64,
             time_ptr: i32|
             -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return 1,
                };
                let Some(nanos) = wasi_clock_nanos(clock_id) else {
                    return WASI_EINVAL;
                };
                let data = memory.data_mut(&mut caller);
                let Some((start, end)) = wasi_span(time_ptr, 8, data.len()) else {
                    return 1;
                };
                data[start..end].copy_from_slice(&nanos.to_le_bytes());
                0
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("wasi stub: {e}")))?;

    // fd_write — silently discards output (plugins use host_log instead).
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, PluginState>,
             _fd: i32,
             iovs_ptr: i32,
             iovs_len: i32,
             nwritten_ptr: i32|
             -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return 1,
                };
                let data = memory.data_mut(&mut caller);
                let mut total: u32 = 0;
                for i in 0..iovs_len.max(0) as usize {
                    // Each iovec is 8 bytes {buf: u32, len: u32}; read the len
                    // field. Checked arithmetic so a hostile offset/index cannot
                    // wrap past the bounds check.
                    let base = match i
                        .checked_mul(8)
                        .and_then(|off| (iovs_ptr as usize).checked_add(off))
                    {
                        Some(b) => b,
                        None => return 1,
                    };
                    match base.checked_add(8) {
                        Some(base_end) if base_end <= data.len() => {}
                        _ => return 1,
                    }
                    let len =
                        u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap_or([0; 4]));
                    total = total.saturating_add(len);
                }
                let Some((start, end)) = wasi_span(nwritten_ptr, 4, data.len()) else {
                    return 1;
                };
                data[start..end].copy_from_slice(&total.to_le_bytes());
                0
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("wasi stub: {e}")))?;

    // environ_get — no environment variables exposed.
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "environ_get",
            |_caller: Caller<'_, PluginState>, _environ: i32, _environ_buf: i32| -> i32 { 0 },
        )
        .map_err(|e| WasmError::Instantiation(format!("wasi stub: {e}")))?;

    // environ_sizes_get — reports 0 vars, 0 bytes.
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "environ_sizes_get",
            |mut caller: Caller<'_, PluginState>, num_ptr: i32, buf_size_ptr: i32| -> i32 {
                let memory = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                    Some(m) => m,
                    None => return 1,
                };
                let data = memory.data_mut(&mut caller);
                let (Some((np, np_end)), Some((bp, bp_end))) = (
                    wasi_span(num_ptr, 4, data.len()),
                    wasi_span(buf_size_ptr, 4, data.len()),
                ) else {
                    return 1;
                };
                data[np..np_end].copy_from_slice(&0u32.to_le_bytes());
                data[bp..bp_end].copy_from_slice(&0u32.to_le_bytes());
                0
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("wasi stub: {e}")))?;

    // proc_exit — traps: the call ends where the plugin asked to exit.
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, PluginState>, code: i32| -> wasmtime::Result<()> {
                Err(wasmtime::Error::msg(format!(
                    "plugin called proc_exit({code})"
                )))
            },
        )
        .map_err(|e| WasmError::Instantiation(format!("wasi stub: {e}")))?;

    Ok(())
}

/// `f`, made to run within the span and the subscriber current where it is
/// made: run on a thread of its own, as a host call's work is, its log lines
/// then carry the request's ids.
fn in_request_span<F: FnOnce() -> T, T>(f: F) -> impl FnOnce() -> T {
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    let span = tracing::Span::current();
    move || tracing::dispatcher::with_default(&dispatch, || span.in_scope(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client that takes nothing ends the stream after the send limit, so
    /// it cannot hold the call; a client that reads keeps it going, and one
    /// that left ends it at once.
    #[tokio::test]
    async fn a_client_that_takes_nothing_ends_the_stream() {
        let chunk =
            |text: &'static str| StreamEvent::Chunk(bytes::Bytes::from_static(text.as_bytes()));
        let limit = Duration::from_millis(50);
        let outcome = tokio::time::timeout(Duration::from_secs(5), async {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<StreamEvent>(1);
            assert!(send_within(&tx, chunk("a"), limit).await);
            assert!(
                !send_within(&tx, chunk("b"), limit).await,
                "a full channel nobody reads"
            );
            assert!(rx.recv().await.is_some());
            assert!(send_within(&tx, chunk("c"), limit).await, "the client read");
            drop(rx);
            assert!(
                !send_within(&tx, chunk("d"), limit).await,
                "the client left"
            );
        })
        .await;
        assert!(outcome.is_ok(), "a stalled client held the send");
    }

    /// A host call's thread runs within the request's span, so what it logs
    /// carries the request's ids.
    #[test]
    fn a_host_call_thread_runs_within_the_request_span() {
        tracing::subscriber::with_default(tracing_subscriber::registry(), || {
            let span = tracing::info_span!("request", request_id = "r-1");
            let _entered = span.enter();
            let seen = std::thread::scope(|s| {
                s.spawn(in_request_span(|| tracing::Span::current().id()))
                    .join()
                    .unwrap()
            });
            assert!(span.id().is_some());
            assert_eq!(seen, span.id());
        });
    }

    /// A plugin with `memory`, an `init` that returns 0, and the given `alloc`
    /// body (`(param i32) (result i32)`).
    fn plugin_with_alloc(alloc_body: &str) -> (crate::WasmEngine, PluginInstance) {
        let limits = PluginLimits {
            max_fuel: 100_000,
            max_execution_ms: 10_000,
            ..PluginLimits::default()
        };
        let engine = crate::WasmEngine::with_limits(limits.clone()).expect("engine");
        let wat = format!(
            r#"(module
                (memory (export "memory") 1)
                (func (export "alloc") (param i32) (result i32) {alloc_body})
                (func (export "init") (param i32 i32) (result i32) (i32.const 0)))"#
        );
        let wasm = wat::parse_str(&wat).expect("valid wat");
        let module = engine
            .compile(&wasm, "test".into(), "0.0.0".into(), false)
            .expect("compiles");
        let instance = PluginInstance::new(&module, limits).expect("instantiates");
        (engine, instance)
    }

    /// A large result the host hands the plugin raises the call's fuel as a
    /// payload of that size would; a small one adds nothing, so reading
    /// results cannot keep a call running. The plugin reads its body, then
    /// spends about 10 million instructions on a 1 million fuel limit.
    #[test]
    fn a_large_result_raises_the_call_s_fuel_and_a_small_one_does_not() {
        let limits = PluginLimits {
            max_fuel: 1_000_000,
            max_execution_ms: 10_000,
            ..PluginLimits::default()
        };
        let engine = crate::WasmEngine::with_limits(limits.clone()).expect("engine");
        let wasm = wat::parse_str(
            r#"(module
                (import "barbacane" "host_body_len" (func $len (result i64)))
                (import "barbacane" "host_body_read" (func $read (param i32 i32) (result i32)))
                (memory (export "memory") 32)
                (func (export "alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "init") (param i32 i32) (result i32) (i32.const 0))
                (func (export "on_request") (param i32 i32) (result i32)
                  (local $i i32)
                  (drop (call $read (i32.const 4096) (i32.wrap_i64 (call $len))))
                  (call $spin)
                  (i32.const 0))
                (func $spin
                  (local $i i32)
                  (loop $again
                    (local.set $i (i32.add (local.get $i) (i32.const 1)))
                    (br_if $again (i32.lt_u (local.get $i) (i32.const 2000000)))))
                (func (export "on_response") (param i32 i32) (result i32) (i32.const 0)))"#,
        )
        .expect("valid wat");
        let module = engine
            .compile(&wasm, "reader".into(), "0.0.0".into(), true)
            .expect("compiles");
        let call_with_body = |bytes: usize| {
            let mut instance = PluginInstance::new(&module, limits.clone()).expect("instantiates");
            instance.set_request_body(Some(vec![b'x'; bytes]));
            instance.on_request(b"{}")
        };
        assert!(call_with_body(1024 * 1024).is_ok(), "a 1 MiB result");
        let small = call_with_body(16);
        assert!(
            small
                .as_ref()
                .is_err_and(|e| e.to_string().contains("fuel")),
            "{small:?}"
        );
    }

    /// The linker defines in the `barbacane` module exactly the host functions
    /// `host_functions` lists, which the compiler's list mirrors.
    #[test]
    fn the_linker_defines_the_listed_host_functions() {
        let engine = wasmtime::Engine::default();
        let mut linker = Linker::new(&engine);
        add_host_functions(&mut linker).expect("host functions");
        let mut store = Store::new(
            &engine,
            PluginState::new("probe".into(), &PluginLimits::default()),
        );
        let defined: std::collections::BTreeSet<String> = linker
            .iter(&mut store)
            .filter(|(module, _, _)| *module == "barbacane")
            .map(|(_, name, _)| name.to_string())
            .collect();
        let listed: std::collections::BTreeSet<String> = crate::validate::host_functions()
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(defined, listed);
    }

    /// Every function `WASI_IMPORTS` lists has a stub the plugin links against.
    #[test]
    fn every_listed_wasi_function_links() {
        let signatures = [
            ("random_get", "(param i32 i32) (result i32)"),
            ("clock_time_get", "(param i32 i64 i32) (result i32)"),
            ("fd_write", "(param i32 i32 i32 i32) (result i32)"),
            ("sched_yield", "(result i32)"),
            ("environ_get", "(param i32 i32) (result i32)"),
            ("environ_sizes_get", "(param i32 i32) (result i32)"),
            ("proc_exit", "(param i32)"),
        ];
        let listed: Vec<&str> = signatures.iter().map(|(name, _)| *name).collect();
        assert_eq!(listed, crate::validate::WASI_IMPORTS);

        let imports: String = signatures
            .iter()
            .map(|(name, sig)| {
                format!(r#"(import "wasi_snapshot_preview1" "{name}" (func {sig}))"#)
            })
            .collect();
        let limits = PluginLimits::default();
        let engine = crate::WasmEngine::with_limits(limits.clone()).expect("engine");
        let wasm = wat::parse_str(format!(
            r#"(module {imports}
                (memory (export "memory") 1)
                (func (export "alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "init") (param i32 i32) (result i32) (i32.const 0)))"#
        ))
        .expect("valid wat");
        let module = engine
            .compile(&wasm, "wasi".into(), "0.0.0".into(), false)
            .expect("compiles");
        crate::validate::validate_import_modules(module.module()).expect("all provided");
        PluginInstance::new(&module, limits).expect("every stub links");
    }

    /// `clock_time_get` reads the clock asked for: a monotonic clock that does
    /// not go back, the wall clock for `realtime`, and `EINVAL` for an id
    /// WASI does not define.
    #[test]
    fn clock_time_get_reads_the_clock_asked_for() {
        let limits = PluginLimits::default();
        let engine = crate::WasmEngine::with_limits(limits.clone()).expect("engine");
        let wasm = wat::parse_str(
            r#"(module
                (import "wasi_snapshot_preview1" "clock_time_get"
                    (func $clock (param i32 i64 i32) (result i32)))
                (memory (export "memory") 1)
                (func (export "alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "init") (param i32 i32) (result i32) (i32.const 0))
                (func (export "on_request") (param i32 i32) (result i32)
                  (if (call $clock (i32.const 1) (i64.const 1) (i32.const 0))
                    (then (return (i32.const 1))))
                  (if (call $clock (i32.const 1) (i64.const 1) (i32.const 8))
                    (then (return (i32.const 2))))
                  (if (i64.lt_u (i64.load (i32.const 8)) (i64.load (i32.const 0)))
                    (then (return (i32.const 3))))
                  (if (call $clock (i32.const 0) (i64.const 1) (i32.const 16))
                    (then (return (i32.const 4))))
                  ;; The wall clock is past 2020-01-01; a monotonic clock
                  ;; started with the process is not.
                  (if (i64.lt_u (i64.load (i32.const 16)) (i64.const 1577836800000000000))
                    (then (return (i32.const 5))))
                  (if (i64.ge_u (i64.load (i32.const 0)) (i64.const 1577836800000000000))
                    (then (return (i32.const 6))))
                  (if (i32.ne (call $clock (i32.const 99) (i64.const 1) (i32.const 24))
                              (i32.const 28))
                    (then (return (i32.const 7))))
                  (i32.const 0))
                (func (export "on_response") (param i32 i32) (result i32) (i32.const 0)))"#,
        )
        .expect("valid wat");
        let module = engine
            .compile(&wasm, "clocks".into(), "0.0.0".into(), false)
            .expect("compiles");
        let mut instance = PluginInstance::new(&module, limits).expect("instantiates");
        assert_eq!(instance.init(b"{}").expect("init"), 0);
        assert_eq!(instance.on_request(b"{}").expect("on_request runs"), 0);
    }

    /// `proc_exit` ends the call with a trap; the code after it does not run.
    #[test]
    fn proc_exit_traps() {
        let limits = PluginLimits::default();
        let engine = crate::WasmEngine::with_limits(limits.clone()).expect("engine");
        let wasm = wat::parse_str(
            r#"(module
                (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
                (memory (export "memory") 1)
                (func (export "alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "init") (param i32 i32) (result i32) (i32.const 0))
                (func (export "on_request") (param i32 i32) (result i32)
                  (call $exit (i32.const 3))
                  (i32.const 0))
                (func (export "on_response") (param i32 i32) (result i32) (i32.const 0)))"#,
        )
        .expect("valid wat");
        let module = engine
            .compile(&wasm, "exits".into(), "0.0.0".into(), false)
            .expect("compiles");
        let mut instance = PluginInstance::new(&module, limits).expect("instantiates");
        assert_eq!(instance.init(b"{}").expect("init succeeds"), 0);
        let error = instance.on_request(b"{}").expect_err("proc_exit traps");
        assert!(format!("{error:#}").contains("proc_exit(3)"), "{error:#}");
    }

    /// What a plugin names a span or sets as an attribute reaches the span
    /// cut to a bound and without control characters, as a log message does.
    #[test]
    fn plugin_span_names_and_attributes_are_bounded_and_clean() {
        let name = plugin_span_name("p", &format!("a\nb{}", "x".repeat(10_000)));
        let prefix = format!("{}.p.", barbacane_telemetry::spans::PLUGIN_PREFIX);
        assert_eq!(name.len(), prefix.len() + MAX_PLUGIN_NAME_BYTES);
        assert!(name.starts_with(&format!("{prefix}a b")), "{name}");
        let (key, value) = plugin_span_attribute(&"k".repeat(1_000), &"v\u{1b}".repeat(10_000));
        assert_eq!(key.len(), MAX_PLUGIN_NAME_BYTES);
        assert_eq!(value.len(), MAX_LOG_MESSAGE_BYTES);
        assert!(!value.chars().any(char::is_control));
        assert_eq!(plugin_text("topic\r\nforged", 64), "topic  forged");
    }

    /// `host_span_start` opens a span and `host_span_end` closes the innermost
    /// one; a plugin keeps at most `MAX_OPEN_SPANS` open.
    #[test]
    fn plugin_spans_nest_and_are_bounded() {
        let limits = PluginLimits::default();
        let engine = crate::WasmEngine::with_limits(limits.clone()).expect("engine");
        let wasm = wat::parse_str(
            r#"(module
                (import "barbacane" "host_span_start" (func $start (param i32 i32) (result i32)))
                (import "barbacane" "host_span_end" (func $end))
                (import "barbacane" "host_span_set_attribute" (func $attr (param i32 i32 i32 i32)))
                (memory (export "memory") 1)
                (data (i32.const 16) "work")
                (func (export "alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "init") (param i32 i32) (result i32) (i32.const 0))
                ;; Two spans, an attribute, one end: one span stays open.
                (func (export "on_request") (param i32 i32) (result i32)
                  (drop (call $start (i32.const 16) (i32.const 4)))
                  (drop (call $start (i32.const 16) (i32.const 4)))
                  (call $attr (i32.const 16) (i32.const 4) (i32.const 16) (i32.const 4))
                  (call $end)
                  (i32.const 0))
                ;; Spans until refused: 0 when the last start got -1.
                (func (export "on_response") (param i32 i32) (result i32)
                  (local $result i32)
                  (loop $more
                    (local.set $result (call $start (i32.const 16) (i32.const 4)))
                    (br_if $more (i32.gt_s (local.get $result) (i32.const 0))))
                  (i32.ne (local.get $result) (i32.const -1))))"#,
        )
        .expect("valid wat");
        let module = engine
            .compile(&wasm, "spans".into(), "0.0.0".into(), false)
            .expect("compiles");
        let mut instance = PluginInstance::new(&module, limits).expect("instantiates");
        assert_eq!(instance.init(b"{}").expect("init"), 0);
        assert_eq!(instance.on_request(b"{}").expect("on_request"), 0);
        assert_eq!(instance.store.data().spans.len(), 1);
        assert_eq!(instance.on_response(b"{}").expect("on_response"), 0);
        assert_eq!(instance.store.data().spans.len(), MAX_OPEN_SPANS);
    }

    #[test]
    fn init_alloc_runs_on_a_fresh_fuel_budget() {
        // Instantiation can spend the store's initial fuel; writing the config
        // through `alloc` must not inherit what is left.
        let (_engine, mut instance) = plugin_with_alloc("(i32.const 1024)");
        instance.store.set_fuel(0).expect("fuel is enabled");
        assert_eq!(instance.init(b"{}").expect("init succeeds"), 0);
    }

    /// A host call gives the call back the deadline its payload earned, not
    /// the plugin's base one: a large payload's call runs past the base
    /// deadline after hashing.
    #[test]
    fn a_host_call_restores_the_raised_deadline() {
        let limits = PluginLimits {
            max_fuel: 1_000_000,
            max_execution_ms: 2,
            ..PluginLimits::default()
        };
        let engine = crate::WasmEngine::with_limits(limits.clone()).expect("engine");
        let wasm = wat::parse_str(
            r#"(module
                (import "barbacane" "host_sha256" (func $sha (param i32 i32 i32) (result i32)))
                (memory (export "memory") 160)
                (func (export "alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "init") (param i32 i32) (result i32) (i32.const 0))
                ;; A function entered after the host call reads the deadline
                ;; the host call left.
                (func $spin
                  (local $i i32)
                  (local.set $i (i32.const 40000000))
                  (block $done
                    (loop $again
                      (br_if $done (i32.eqz (local.get $i)))
                      (local.set $i (i32.sub (local.get $i) (i32.const 1)))
                      (br $again))))
                (func (export "on_request") (param i32 i32) (result i32)
                  (drop (call $sha (local.get 0) (i32.const 16) (i32.const 0)))
                  (call $spin)
                  (i32.const 0))
                (func (export "on_response") (param i32 i32) (result i32) (i32.const 0)))"#,
        )
        .expect("valid wat");
        let module = engine
            .compile(&wasm, "spins".into(), "0.0.0".into(), false)
            .expect("compiles");
        let mut instance = PluginInstance::new(&module, limits).expect("instantiates");
        assert_eq!(instance.init(b"{}").expect("init"), 0);
        // 8 MB raises the deadline from 2 ms to about 1.6 s.
        let payload = vec![b'x'; 8_000_000];
        let started = std::time::Instant::now();
        let result = instance.on_request(&payload);
        assert!(
            started.elapsed() > std::time::Duration::from_millis(10),
            "the spin outlasts the base deadline"
        );
        assert_eq!(result.expect("runs within the raised deadline"), 0);
    }

    #[test]
    fn init_alloc_runs_on_a_fresh_deadline() {
        let (_engine, mut instance) = plugin_with_alloc("(i32.const 1024)");
        instance.store.set_epoch_deadline(1);
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(instance.init(b"{}").expect("init succeeds"), 0);
    }

    #[test]
    fn a_runaway_alloc_is_reported_as_out_of_fuel() {
        let (_engine, mut instance) = plugin_with_alloc("(loop $spin (br $spin)) (i32.const 0)");
        let err = instance.init(b"{}").expect_err("alloc never returns");
        assert!(
            err.to_string().contains("out of fuel"),
            "the cause is named: {err}"
        );
    }

    #[test]
    fn an_alloc_trap_keeps_its_cause() {
        let (_engine, mut instance) = plugin_with_alloc("(unreachable)");
        let err = instance.init(b"{}").expect_err("alloc traps");
        assert!(
            err.to_string().contains("unreachable"),
            "the cause is named: {err}"
        );
    }

    #[test]
    fn request_context_new() {
        let ctx = RequestContext::new("trace-123".into(), "req-456".into());
        assert_eq!(ctx.trace_id, "trace-123");
        assert_eq!(ctx.request_id, "req-456");
        assert!(ctx.values.is_empty());
    }

    #[test]
    fn wasi_span_rejects_overflowing_or_oob_offset() {
        // In-bounds span.
        assert_eq!(wasi_span(4, 8, 64), Some((4, 12)));
        assert_eq!(wasi_span(0, 64, 64), Some((0, 64)));
        // End past memory → rejected.
        assert_eq!(wasi_span(60, 8, 64), None);
        // Negative offset sign-extends to a huge usize; checked add must not wrap
        // past the bounds check.
        assert_eq!(wasi_span(-1, 8, 64), None);
        assert_eq!(wasi_span(-8, 8, 64), None);
        assert_eq!(wasi_span(i32::MIN, 4, 64), None);
    }

    #[test]
    fn a_plugin_http_timeout_is_cut_to_sixty_seconds() {
        use std::time::Duration;
        assert_eq!(plugin_http_timeout(None), None);
        assert_eq!(
            plugin_http_timeout(Some(500)),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            plugin_http_timeout(Some(60_000)),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            plugin_http_timeout(Some(900_000)),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            plugin_http_timeout(Some(u64::MAX)),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn the_request_context_is_bounded() {
        let mut context = RequestContext::new(String::new(), String::new());
        assert!(context.set("a".into(), "x".repeat(MAX_CONTEXT_BYTES - 1)));
        assert!(!context.set("b".into(), "y".into()), "past the byte bound");
        assert!(
            context.set("a".into(), "short".into()),
            "a replacement frees its bytes"
        );

        let mut context = RequestContext::new(String::new(), String::new());
        for i in 0..MAX_CONTEXT_ENTRIES {
            assert!(context.set(format!("k{i}"), String::new()));
        }
        assert!(
            !context.set("one-more".into(), String::new()),
            "past the entry bound"
        );
        assert!(
            context.set("k0".into(), "updated".into()),
            "an existing key"
        );
    }

    #[test]
    fn namespace_key_isolates_plugins() {
        // Same key, different plugins → different namespaced keys.
        assert_ne!(
            namespace_key("plugin-a", "GET:/x"),
            namespace_key("plugin-b", "GET:/x")
        );
        // Same plugin + key is stable.
        assert_eq!(
            namespace_key("plugin-a", "GET:/x"),
            namespace_key("plugin-a", "GET:/x")
        );
        // Distinct keys under one plugin stay distinct.
        assert_ne!(
            namespace_key("plugin-a", "GET:/x"),
            namespace_key("plugin-a", "GET:/y")
        );
    }

    #[test]
    fn plugin_state_take_output() {
        let limits = PluginLimits::default();
        let mut state = PluginState::new("test".into(), &limits);
        state.output_buffer = vec![1, 2, 3];

        let output = state.take_output();
        assert_eq!(output, vec![1, 2, 3]);
        assert!(state.output_buffer.is_empty());
    }

    #[test]
    fn plugin_state_uuid_result_initialized() {
        let limits = PluginLimits::default();
        let state = PluginState::new("test".into(), &limits);
        assert!(state.last_uuid_result.is_none());
    }

    #[test]
    fn uuid_v7_format() {
        // Test that UUID v7 generates valid format
        let uuid = uuid::Uuid::now_v7().to_string();
        assert_eq!(uuid.len(), 36); // UUID string format: 8-4-4-4-12
        assert!(uuid.chars().nth(14) == Some('7')); // Version 7 marker
    }

    #[test]
    fn plugin_state_nats_publisher_default() {
        let limits = PluginLimits::default();
        let state = PluginState::new("test".into(), &limits);
        assert!(state.nats_publisher.is_none());
    }

    #[test]
    fn plugin_state_broker_result_default() {
        let limits = PluginLimits::default();
        let state = PluginState::new("test".into(), &limits);
        assert!(state.last_broker_result.is_none());
    }

    #[test]
    fn plugin_state_kafka_publisher_default() {
        let limits = PluginLimits::default();
        let state = PluginState::new("test".into(), &limits);
        assert!(state.kafka_publisher.is_none());
    }

    // ── streaming (ADR-0023) ──────────────────────────────────────────────────

    #[test]
    fn plugin_state_stream_sender_default_is_none() {
        let limits = PluginLimits::default();
        let state = PluginState::new("test".into(), &limits);
        assert!(state.stream_sender.is_none());
    }

    #[test]
    fn plugin_state_set_stream_sender() {
        let limits = PluginLimits::default();
        let mut state = PluginState::new("test".into(), &limits);
        let (tx, _rx) = tokio::sync::mpsc::channel::<crate::instance::StreamEvent>(1);
        state.set_stream_sender(Arc::new(tx));
        assert!(state.stream_sender.is_some());
    }

    #[test]
    fn plugin_state_take_last_http_result_default_is_none() {
        let limits = PluginLimits::default();
        let state = PluginState::new("test".into(), &limits);
        assert!(state.last_http_result.is_none());
    }

    #[test]
    fn plugin_state_take_last_http_result_takes_value() {
        let limits = PluginLimits::default();
        let mut state = PluginState::new("test".into(), &limits);
        state.last_http_result = Some(vec![1, 2, 3]);

        let taken = state.last_http_result.take();
        assert_eq!(taken, Some(vec![1, 2, 3]));
        assert!(state.last_http_result.is_none());
    }

    #[test]
    fn stream_event_headers_fields() {
        let event = StreamEvent::Headers {
            status: 200,
            headers: std::collections::BTreeMap::from([(
                "content-type".to_string(),
                vec!["text/event-stream".to_string()],
            )]),
        };
        if let StreamEvent::Headers { status, headers } = event {
            assert_eq!(status, 200);
            assert_eq!(
                headers.get("content-type"),
                Some(&vec!["text/event-stream".to_string()])
            );
        } else {
            panic!("expected Headers variant");
        }
    }

    #[test]
    fn stream_event_chunk_contains_bytes() {
        let data = bytes::Bytes::from_static(b"data: hello\n\n");
        let event = StreamEvent::Chunk(data.clone());
        if let StreamEvent::Chunk(b) = event {
            assert_eq!(b, data);
        } else {
            panic!("expected Chunk variant");
        }
    }
}

#[cfg(test)]
mod http_stream_tests {
    use super::*;
    use crate::http_client::{HttpClient, HttpClientConfig};
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Serves one chunked HTTP/1.1 response carrying `body`, `chunk` bytes
    /// per frame. Write errors are expected when the host stops reading.
    fn serve_once(body: Vec<u8>, chunk: usize) -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf);
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            );
            for piece in body.chunks(chunk) {
                let _ = socket.write_all(format!("{:x}\r\n", piece.len()).as_bytes());
                let _ = socket.write_all(piece);
                let _ = socket.write_all(b"\r\n");
            }
            let _ = socket.write_all(b"0\r\n\r\n");
        });
        (port, handle)
    }

    /// A dispatcher whose `dispatch` hands its request bytes to
    /// `host_http_stream`, then returns the retained body's length, or -1
    /// when the stream failed or nothing was retained.
    fn streaming_plugin(max_response_bytes: usize) -> (crate::WasmEngine, PluginInstance) {
        let limits = PluginLimits {
            max_fuel: 100_000,
            max_execution_ms: 10_000,
            ..PluginLimits::default()
        };
        let engine = crate::WasmEngine::with_limits(limits.clone()).expect("engine");
        let wasm = wat::parse_str(
            r#"(module
                (import "barbacane" "host_http_stream" (func $stream (param i32 i32) (result i32)))
                (import "barbacane" "host_http_response_body_len" (func $body_len (result i64)))
                (memory (export "memory") 1)
                (func (export "alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "init") (param i32 i32) (result i32) (i32.const 0))
                (func (export "dispatch") (param i32 i32) (result i32)
                    (if (i32.lt_s (call $stream (local.get 0) (local.get 1)) (i32.const 0))
                        (then (return (i32.const -1))))
                    (i32.wrap_i64 (call $body_len))))"#,
        )
        .expect("valid wat");
        let module = engine
            .compile(&wasm, "stream".into(), "0.0.0".into(), false)
            .expect("compiles");
        let client = HttpClient::new(HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            max_response_bytes,
            ..HttpClientConfig::default()
        })
        .expect("client");
        let instance = PluginInstance::new_with_all_options(
            &module,
            limits,
            Some(Arc::new(client)),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("instance");
        (engine, instance)
    }

    fn request(port: u16) -> Vec<u8> {
        format!(r#"{{"method":"GET","url":"http://127.0.0.1:{port}/","headers":{{}}}}"#)
            .into_bytes()
    }

    /// An upstream that sends `chunks` chunks `gap` apart, then ends the body,
    /// or, with `stall`, holds the connection open without ending it.
    fn serve_paced(
        chunks: usize,
        gap: std::time::Duration,
        stall: bool,
    ) -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf);
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            );
            for _ in 0..chunks {
                let _ = socket.write_all(b"6\r\nevent\n\r\n");
                std::thread::sleep(gap);
            }
            if stall {
                std::thread::sleep(std::time::Duration::from_secs(3));
            } else {
                let _ = socket.write_all(b"0\r\n\r\n");
            }
        });
        (port, handle)
    }

    /// Stream `port` with a call timeout of `timeout_ms`; the chunks received
    /// and whether the stream ended with an error.
    fn stream_with_timeout(port: u16, timeout_ms: u64) -> (usize, Option<String>) {
        let (_engine, mut instance) = streaming_plugin(16 * 1024 * 1024);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        instance.set_stream_sender(Arc::new(tx));
        let reader = std::thread::spawn(move || {
            let (mut chunks, mut error) = (0, None);
            while let Some(event) = rx.blocking_recv() {
                match event {
                    StreamEvent::Headers { .. } => {}
                    StreamEvent::Chunk(_) => chunks += 1,
                    StreamEvent::Error(reason) => error = Some(reason),
                }
            }
            (chunks, error)
        });
        let request = format!(
            r#"{{"method":"GET","url":"http://127.0.0.1:{port}/","headers":{{}},"timeout_ms":{timeout_ms}}}"#
        );
        let _ = instance.dispatch(request.as_bytes());
        drop(instance);
        reader.join().expect("reader")
    }

    /// A call's timeout bounds the wait for each piece of a streamed body, not
    /// the stream: one that keeps sending runs past it to its end.
    #[test]
    fn a_stream_that_keeps_sending_outlasts_its_timeout() {
        let gap = std::time::Duration::from_millis(150);
        let (port, server) = serve_paced(6, gap, false);
        let (chunks, error) = stream_with_timeout(port, 400);
        server.join().unwrap();
        assert_eq!(error, None);
        assert!(chunks >= 6, "{chunks} chunk frames");
    }

    /// An upstream that sends nothing for the call's timeout ends the stream
    /// with an error, so the client's response is aborted, not completed.
    #[test]
    fn a_silent_upstream_ends_the_stream_with_an_error() {
        let (port, _server) = serve_paced(1, std::time::Duration::ZERO, true);
        let started = std::time::Instant::now();
        let (chunks, error) = stream_with_timeout(port, 300);
        assert!(chunks >= 1);
        assert!(
            error.as_deref().is_some_and(|e| e.contains("sent nothing")),
            "{error:?}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn a_streamed_body_is_forwarded_and_not_retained() {
        let body: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        let (port, server) = serve_once(body.clone(), 4096);
        let (_engine, mut instance) = streaming_plugin(16 * 1024 * 1024);
        // Two chunks in flight at most: the host waits for the reader.
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        instance.set_stream_sender(Arc::new(tx));
        let reader = std::thread::spawn(move || {
            let mut status = None;
            let mut received = Vec::new();
            while let Some(event) = rx.blocking_recv() {
                match event {
                    StreamEvent::Headers { status: s, .. } => status = Some(s),
                    StreamEvent::Chunk(chunk) => received.extend_from_slice(&chunk),
                    StreamEvent::Error(reason) => panic!("the stream failed: {reason}"),
                }
            }
            (status, received)
        });

        let retained = instance.dispatch(&request(port)).expect("dispatch runs");
        assert_eq!(retained, -1, "no body is retained after streaming");
        let metadata = instance
            .take_last_http_result()
            .expect("status and headers");
        let metadata: serde_json::Value = serde_json::from_slice(&metadata).unwrap();
        assert_eq!(metadata["status"], 200);
        assert!(metadata["body"].is_null(), "{metadata}");

        drop(instance);
        let (status, received) = reader.join().unwrap();
        assert_eq!(status, Some(200));
        assert_eq!(received, body);
        server.join().unwrap();
    }

    #[test]
    fn without_a_receiver_the_body_is_retained_within_the_cap() {
        let (port, server) = serve_once(vec![7u8; 512], 256);
        let (_engine, mut instance) = streaming_plugin(1024);
        assert_eq!(
            instance.dispatch(&request(port)).expect("dispatch runs"),
            512
        );
        server.join().unwrap();

        let (port, server) = serve_once(vec![7u8; 4096], 1024);
        let (_engine, mut instance) = streaming_plugin(1024);
        assert_eq!(
            instance.dispatch(&request(port)).expect("dispatch runs"),
            -1
        );
        assert!(instance.take_last_http_result().is_none());
        server.join().unwrap();
    }
}

#[cfg(test)]
mod log_message_tests {
    use super::log_message;

    #[test]
    fn a_short_message_is_written_as_is() {
        assert_eq!(log_message(b"hello", 16), Some(("hello".into(), false)));
    }

    #[test]
    fn control_characters_become_spaces() {
        assert_eq!(
            log_message(b"line\nbreak\x1b[31mred\x7f", 64),
            Some(("line break [31mred ".into(), false))
        );
    }

    #[test]
    fn a_long_message_is_cut_at_a_character_boundary_and_flagged() {
        let message = "caf\u{e9}".repeat(4);
        let (written, truncated) = log_message(message.as_bytes(), 9).unwrap();
        assert_eq!(written, "caf\u{e9}caf");
        assert!(truncated);
    }

    #[test]
    fn bytes_that_are_not_utf8_are_not_written() {
        assert_eq!(log_message(&[0xff, 0xfe], 16), None);
    }
}

#[cfg(test)]
mod wall_clock_tests {
    use super::*;
    use crate::http_client::{HttpClient, HttpClientConfig};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Instant;

    /// Answers every request with an empty 200 after `delay`.
    fn slow_server(delay: Duration) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    std::thread::sleep(delay);
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                });
            }
        });
        port
    }

    /// A dispatcher that makes 40 calls of 100 ms each stops waiting once the
    /// call has run its wall-clock limit, instead of after the 4 s its waits
    /// add up to: each wait gives back the execution budget, not the wall
    /// clock.
    #[test]
    fn a_call_that_keeps_waiting_stops_at_its_wall_clock_limit() {
        let port = slow_server(Duration::from_millis(100));
        let limits = PluginLimits {
            max_fuel: 10_000_000,
            max_execution_ms: 10_000,
            ..PluginLimits::default()
        };
        let engine = crate::WasmEngine::with_limits(limits.clone()).expect("engine");
        let wasm = wat::parse_str(
            r#"(module
                (import "barbacane" "host_http_call" (func $call (param i32 i32) (result i32)))
                (memory (export "memory") 1)
                (func (export "alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "init") (param i32 i32) (result i32) (i32.const 0))
                (func (export "dispatch") (param i32 i32) (result i32)
                    (local $i i32)
                    (loop $again
                        (drop (call $call (local.get 0) (local.get 1)))
                        (local.set $i (i32.add (local.get $i) (i32.const 1)))
                        (br_if $again (i32.lt_s (local.get $i) (i32.const 40))))
                    (i32.const 0)))"#,
        )
        .expect("valid wat");
        let module = engine
            .compile(&wasm, "waits".into(), "0.0.0".into(), false)
            .expect("compiles");
        let client = HttpClient::new(HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            ..HttpClientConfig::default()
        })
        .expect("client");
        let mut instance = PluginInstance::new_with_all_options(
            &module,
            limits,
            Some(Arc::new(client)),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("instance");
        instance.store.data_mut().max_call_wall_clock = Duration::from_millis(500);

        let request =
            format!(r#"{{"method":"GET","url":"http://127.0.0.1:{port}/","headers":{{}}}}"#);
        let started = Instant::now();
        let result = instance.dispatch(request.as_bytes());
        let elapsed = started.elapsed();
        // Past the limit, each further call fails at once, so the loop ends
        // instead of waiting out its 40 calls.
        assert!(result.is_ok(), "{result:?}");
        assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
    }

    /// One HTTP call to an upstream slower than the time the plugin call has
    /// left gives up when that time is spent, not when the upstream answers.
    #[test]
    fn an_http_call_waits_no_longer_than_the_call_has_left() {
        let port = slow_server(Duration::from_secs(3));
        let limits = PluginLimits {
            max_fuel: 10_000_000,
            max_execution_ms: 10_000,
            ..PluginLimits::default()
        };
        let engine = crate::WasmEngine::with_limits(limits.clone()).expect("engine");
        let wasm = wat::parse_str(
            r#"(module
                (import "barbacane" "host_http_call" (func $call (param i32 i32) (result i32)))
                (memory (export "memory") 1)
                (func (export "alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "init") (param i32 i32) (result i32) (i32.const 0))
                (func (export "dispatch") (param i32 i32) (result i32)
                    (drop (call $call (local.get 0) (local.get 1)))
                    (i32.const 0)))"#,
        )
        .expect("valid wat");
        let module = engine
            .compile(&wasm, "waits".into(), "0.0.0".into(), false)
            .expect("compiles");
        let client = HttpClient::new(HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            ..HttpClientConfig::default()
        })
        .expect("client");
        let mut instance = PluginInstance::new_with_all_options(
            &module,
            limits,
            Some(Arc::new(client)),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("instance");
        instance.store.data_mut().max_call_wall_clock = Duration::from_millis(300);

        let request =
            format!(r#"{{"method":"GET","url":"http://127.0.0.1:{port}/","headers":{{}}}}"#);
        let started = Instant::now();
        let result = instance.dispatch(request.as_bytes());
        let elapsed = started.elapsed();
        assert!(result.is_ok(), "{result:?}");
        assert!(elapsed < Duration::from_millis(1500), "took {elapsed:?}");
    }
}
