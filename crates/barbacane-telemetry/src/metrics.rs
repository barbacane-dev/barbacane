//! Prometheus metrics registry.
//!
//! Implements all metrics per ADR-0010 and SPEC-005.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use std::sync::Arc;

use parking_lot::Mutex;
use prometheus_client::{
    encoding::EncodeLabelSet,
    metrics::{counter::Counter, family::Family, gauge::Gauge, histogram::Histogram},
    registry::Registry,
};

use crate::plugin_metrics::{
    family_name, parse_labels, LabelSet, PluginMetrics, PluginMetricsCollector, Rejection,
};

/// Untrusted plugins emit metrics across the WASM boundary. Bound what they can
/// allocate on the host heap (plugin metric storage is never evicted):
/// Maximum length of a plugin-supplied metric name.
const MAX_PLUGIN_METRIC_NAME_LEN: usize = 128;
/// Maximum length of a plugin-supplied labels object, as JSON.
const MAX_PLUGIN_LABELS_JSON_LEN: usize = 1024;
/// Maximum number of distinct metric series (name + labels) a single plugin may
/// create. Further new series are dropped (existing ones keep updating).
const MAX_PLUGIN_METRIC_CARDINALITY: usize = 1000;

/// Duration histogram buckets (in seconds).
/// Covers 1ms to 10s range with exponential growth.
const DURATION_BUCKETS: [f64; 12] = [
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Size histogram buckets (in bytes).
/// Covers 100B to 10MB range with exponential growth.
const SIZE_BUCKETS: [f64; 6] = [100.0, 1000.0, 10000.0, 100000.0, 1000000.0, 10000000.0];

/// Methods recorded under their own name. A client may send any token as a
/// method, so every other one, including a method an OpenAPI 3.2
/// `additionalOperations` entry declares, is recorded as `OTHER`.
const METHOD_LABELS: [&str; 10] = [
    "GET", "HEAD", "POST", "PUT", "DELETE", "CONNECT", "OPTIONS", "TRACE", "PATCH", "QUERY",
];

/// The label a request method is recorded under.
fn method_label(method: &str) -> String {
    METHOD_LABELS
        .iter()
        .find(|m| **m == method)
        .map_or("OTHER", |m| m)
        .to_string()
}

/// The family counting refused plugin metric writes. It shares the
/// `barbacane_plugin_` prefix with plugin metrics, which cannot take its name.
pub(crate) const PLUGIN_METRICS_DROPPED: &str = "barbacane_plugin_metrics_dropped";

/// A completed TLS handshake: the protocol version (`1.2`, `1.3`) and the key
/// exchange group, as TLS names it (`X25519MLKEM768`, `X25519`, `secp256r1`).
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct TlsHandshakeLabels {
    pub version: String,
    pub key_exchange: String,
}

/// An ACME order's outcome: `issued` or `failed`.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct AcmeOrderLabels {
    pub result: String,
}

/// A TLS handshake that did not complete: `incompatible` when client and
/// listener share no version, key exchange or cipher suite, `timeout`, or
/// `error` for anything else.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct TlsHandshakeFailureLabels {
    pub reason: String,
}

/// Request labels.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RequestLabels {
    pub method: String,
    pub path: String,
    pub status: u16,
    pub api: String,
}

/// Validation failure labels.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct ValidationLabels {
    pub method: String,
    pub path: String,
    pub reason: String,
}

/// WAF labels.
///
/// `rule_id` is bounded by the rule set, and only blocking rules ever appear,
/// so the cardinality is the number of rules that can block rather than the
/// number of rules. `paranoia_level` is on the gauge, not here, because it is
/// fixed per artifact.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct WafLabels {
    pub method: String,
    pub path: String,
    /// The rule that interrupted the request.
    pub rule_id: String,
}

/// Labels for WAF inspection counters and timings.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct WafInspectionLabels {
    pub method: String,
    pub path: String,
}

/// Labels for the WAF counters and timings recorded once per inspection phase.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct WafPhaseLabels {
    pub method: String,
    pub path: String,
    /// `request` (phases 1 and 2) or `response` (phases 3 and 4).
    pub phase: String,
}

/// The WAF inspection a sample belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WafPhase {
    /// Phases 1 and 2: request headers and body.
    Request,
    /// Phases 3 and 4: response headers and body.
    Response,
}

impl WafPhase {
    fn as_label(self) -> &'static str {
        match self {
            WafPhase::Request => "request",
            WafPhase::Response => "response",
        }
    }
}

/// Middleware labels.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct MiddlewareLabels {
    pub middleware: String,
    pub phase: String,
}

/// Dispatch labels.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct DispatchLabels {
    pub dispatcher: String,
}

/// WASM execution labels.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct WasmLabels {
    pub plugin: String,
    pub function: String,
}

/// Route labels (for deprecation metrics).
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RouteLabels {
    pub method: String,
    pub path: String,
    pub api: String,
}

/// Upstream endpoint labels: `scheme://host:port`, so the number of values is
/// the number of endpoints an artifact lists.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct EndpointLabels {
    pub endpoint: String,
}

/// Upstream endpoint labels with the outcome of an attempt: `success`, or
/// `failure` for a transport error or a `502`, `503` or `504`.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct EndpointOutcomeLabels {
    pub endpoint: String,
    pub outcome: String,
}

/// Connection labels.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct ConnectionLabels {
    pub api: String,
}

/// Labels for the drop counter that records rejected plugin metric writes.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct PluginMetricDropLabels {
    pub plugin: String,
    /// Why the write was dropped: `oversize`, `cardinality`, `non_finite`,
    /// `invalid_name`, `invalid_labels`, `name_conflict` or `type_conflict`.
    pub reason: String,
}

/// Metrics registry holding all Barbacane metrics.
pub struct MetricsRegistry {
    /// The prometheus-client registry for encoding.
    pub registry: Registry,

    // Request metrics
    pub requests_total: Family<RequestLabels, Counter>,
    pub request_duration_seconds: Family<RequestLabels, Histogram>,
    pub request_size_bytes: Family<RequestLabels, Histogram>,
    pub response_size_bytes: Family<RequestLabels, Histogram>,

    // Connection metrics
    pub active_connections: Gauge,
    pub connections_total: Counter,
    pub tls_handshakes_total: Family<TlsHandshakeLabels, Counter>,
    pub tls_handshake_failures_total: Family<TlsHandshakeFailureLabels, Counter>,
    /// When the listener's ACME certificate expires, as a Unix timestamp; 0
    /// without one.
    pub tls_certificate_expiry_timestamp_seconds: Gauge,
    /// ACME certificate orders, by outcome.
    pub acme_orders_total: Family<AcmeOrderLabels, Counter>,
    /// Request headers dropped at ingress because the spec does not admit them.
    /// Unlabelled on purpose: a header name is attacker-controlled and would
    /// let a caller grow the series set without bound.
    pub request_headers_dropped_total: Counter,
    /// Requests answered 503 because the cap on requests in flight was
    /// reached.
    pub requests_shed_total: Counter,

    // Validation metrics
    pub validation_failures_total: Family<ValidationLabels, Counter>,

    /// Requests the WAF interrupted, by rule.
    pub waf_blocked_total: Family<WafLabels, Counter>,
    /// Requests a rule matched, by rule, whether or not the request was
    /// interrupted.
    ///
    /// This is the signal detection-only mode needs. `waf_blocked_total`
    /// stays at zero when nothing is interrupted, so tuning a rule set before
    /// switching to blocking requires counting matches rather than blocks.
    pub waf_matched_total: Family<WafLabels, Counter>,
    /// Inspections the WAF ended without interrupting, by phase. With
    /// `waf_blocked_total` this gives the block rate, which is the number an
    /// operator watches when tuning a rule set.
    pub waf_allowed_total: Family<WafPhaseLabels, Counter>,
    /// Time spent inspecting, by phase, so the WAF's share of request latency
    /// is visible rather than inferred.
    pub waf_duration_seconds: Family<WafPhaseLabels, Histogram>,
    /// Responses whose body phase-4 rules did not inspect, because the response
    /// was streamed or its body exceeded `max_response_body`. Response headers
    /// (phase 3) were still inspected; the body was not.
    pub waf_response_body_skipped_total: Family<WafInspectionLabels, Counter>,
    /// Per-transaction audit records written, by method and path. Governed by
    /// the audit engine policy, so it counts records actually emitted.
    pub waf_audit_total: Family<WafInspectionLabels, Counter>,

    // Middleware metrics
    pub middleware_duration_seconds: Family<MiddlewareLabels, Histogram>,
    pub middleware_short_circuits_total: Family<MiddlewareLabels, Counter>,

    // Dispatch metrics
    pub dispatch_duration_seconds: Family<DispatchLabels, Histogram>,
    pub dispatch_errors_total: Family<DispatchLabels, Counter>,

    // WASM metrics
    pub wasm_execution_duration_seconds: Family<WasmLabels, Histogram>,
    pub wasm_traps_total: Family<WasmLabels, Counter>,
    /// Plugin instances alive now.
    pub wasm_instances: Gauge,
    /// Plugin instances allocated per request because the instance pool was
    /// full.
    pub wasm_instances_unpooled_total: Counter,

    // Deprecation metrics
    pub deprecated_route_requests_total: Family<RouteLabels, Counter>,

    // Upstream endpoint pools (ADR-0035)
    pub upstream_endpoint_requests_total: Family<EndpointOutcomeLabels, Counter>,
    pub upstream_endpoint_retries_total: Family<EndpointLabels, Counter>,
    /// 0 closed, 1 open, 2 half-open.
    pub upstream_endpoint_circuit_state: Family<EndpointLabels, Gauge>,

    /// Plugin metrics, one family per plugin and metric, encoded at scrape
    /// time.
    plugin_metrics: Arc<PluginMetrics>,
    /// Count of plugin metric writes rejected by the guards (per plugin/reason).
    pub plugin_metrics_dropped_total: Family<PluginMetricDropLabels, Counter>,

    /// Per-plugin set of admitted series fingerprints, enforcing
    /// [`MAX_PLUGIN_METRIC_CARDINALITY`]. Not a Prometheus metric — internal
    /// accounting so a plugin cannot grow the registry without bound.
    plugin_series: Mutex<HashMap<String, HashSet<u64>>>,
}

impl MetricsRegistry {
    /// Create a new metrics registry with all metrics registered.
    pub fn new() -> Self {
        let mut registry = Registry::default();

        // Request metrics
        let requests_total = Family::<RequestLabels, Counter>::default();
        registry.register(
            "barbacane_requests",
            "Total number of HTTP requests processed",
            requests_total.clone(),
        );

        let request_duration_seconds =
            Family::<RequestLabels, Histogram>::new_with_constructor(|| {
                Histogram::new(DURATION_BUCKETS.iter().cloned())
            });
        registry.register(
            "barbacane_request_duration_seconds",
            "HTTP request duration in seconds",
            request_duration_seconds.clone(),
        );

        let request_size_bytes = Family::<RequestLabels, Histogram>::new_with_constructor(|| {
            Histogram::new(SIZE_BUCKETS.iter().cloned())
        });
        registry.register(
            "barbacane_request_size_bytes",
            "HTTP request body size in bytes",
            request_size_bytes.clone(),
        );

        let response_size_bytes = Family::<RequestLabels, Histogram>::new_with_constructor(|| {
            Histogram::new(SIZE_BUCKETS.iter().cloned())
        });
        registry.register(
            "barbacane_response_size_bytes",
            "HTTP response body size in bytes",
            response_size_bytes.clone(),
        );

        // Connection metrics
        let active_connections = Gauge::default();
        registry.register(
            "barbacane_active_connections",
            "Number of currently active connections",
            active_connections.clone(),
        );

        let connections_total = Counter::default();
        registry.register(
            "barbacane_connections",
            "Total number of connections accepted",
            connections_total.clone(),
        );

        let tls_handshakes_total = Family::<TlsHandshakeLabels, Counter>::default();
        registry.register(
            "barbacane_tls_handshakes",
            "TLS handshakes completed, by protocol version and key exchange group",
            tls_handshakes_total.clone(),
        );
        let tls_handshake_failures_total = Family::<TlsHandshakeFailureLabels, Counter>::default();
        registry.register(
            "barbacane_tls_handshake_failures",
            "TLS handshakes that did not complete, by reason",
            tls_handshake_failures_total.clone(),
        );

        let tls_certificate_expiry_timestamp_seconds = Gauge::default();
        registry.register(
            "barbacane_tls_certificate_expiry_timestamp_seconds",
            "When the listener's ACME certificate expires, as a Unix timestamp",
            tls_certificate_expiry_timestamp_seconds.clone(),
        );
        let acme_orders_total = Family::<AcmeOrderLabels, Counter>::default();
        registry.register(
            "barbacane_acme_orders",
            "ACME certificate orders, by result",
            acme_orders_total.clone(),
        );

        let request_headers_dropped_total = Counter::default();
        registry.register(
            "barbacane_request_headers_dropped",
            "Request headers dropped at ingress because the spec does not admit them",
            request_headers_dropped_total.clone(),
        );

        let requests_shed_total = Counter::default();
        registry.register(
            "barbacane_requests_shed",
            "Requests answered 503 because the cap on requests in flight was reached",
            requests_shed_total.clone(),
        );

        // Validation metrics
        let waf_matched_total = Family::<WafLabels, Counter>::default();
        registry.register(
            "barbacane_waf_matched",
            "Rules matched by the web application firewall, whether or not the request was blocked",
            waf_matched_total.clone(),
        );

        let waf_blocked_total = Family::<WafLabels, Counter>::default();
        registry.register(
            "barbacane_waf_blocked",
            "Requests blocked by the web application firewall",
            waf_blocked_total.clone(),
        );

        let waf_allowed_total = Family::<WafPhaseLabels, Counter>::default();
        registry.register(
            "barbacane_waf_allowed",
            "Requests or responses inspected by the web application firewall and allowed",
            waf_allowed_total.clone(),
        );

        let waf_duration_seconds =
            Family::<WafPhaseLabels, Histogram>::new_with_constructor(|| {
                // Inspection with a full rule set runs in hundreds of
                // microseconds, so the buckets straddle that rather than the
                // millisecond range a request-level histogram would use.
                Histogram::new(
                    [
                        0.000_05, 0.000_1, 0.000_25, 0.000_5, 0.001, 0.002_5, 0.005, 0.01, 0.05,
                    ]
                    .into_iter(),
                )
            });
        registry.register(
            "barbacane_waf_duration_seconds",
            "Time spent inspecting a request or a response with the web application firewall",
            waf_duration_seconds.clone(),
        );

        let waf_response_body_skipped_total = Family::<WafInspectionLabels, Counter>::default();
        registry.register(
            "barbacane_waf_response_body_skipped",
            "Responses whose body was not inspected by phase-4 rules (streamed or over the size cap)",
            waf_response_body_skipped_total.clone(),
        );

        let waf_audit_total = Family::<WafInspectionLabels, Counter>::default();
        registry.register(
            "barbacane_waf_audit",
            "Per-transaction WAF audit records written",
            waf_audit_total.clone(),
        );

        let validation_failures_total = Family::<ValidationLabels, Counter>::default();
        registry.register(
            "barbacane_validation_failures",
            "Total number of request validation failures",
            validation_failures_total.clone(),
        );

        // Middleware metrics
        let middleware_duration_seconds =
            Family::<MiddlewareLabels, Histogram>::new_with_constructor(|| {
                Histogram::new(DURATION_BUCKETS.iter().cloned())
            });
        registry.register(
            "barbacane_middleware_duration_seconds",
            "Middleware execution duration in seconds",
            middleware_duration_seconds.clone(),
        );

        let middleware_short_circuits_total = Family::<MiddlewareLabels, Counter>::default();
        registry.register(
            "barbacane_middleware_short_circuits",
            "Total number of middleware short-circuits",
            middleware_short_circuits_total.clone(),
        );

        // Dispatch metrics
        let dispatch_duration_seconds =
            Family::<DispatchLabels, Histogram>::new_with_constructor(|| {
                Histogram::new(DURATION_BUCKETS.iter().cloned())
            });
        registry.register(
            "barbacane_dispatch_duration_seconds",
            "Dispatcher execution duration in seconds",
            dispatch_duration_seconds.clone(),
        );

        let dispatch_errors_total = Family::<DispatchLabels, Counter>::default();
        registry.register(
            "barbacane_dispatch_errors",
            "Total number of dispatch errors",
            dispatch_errors_total.clone(),
        );

        // WASM metrics
        let wasm_execution_duration_seconds =
            Family::<WasmLabels, Histogram>::new_with_constructor(|| {
                Histogram::new(DURATION_BUCKETS.iter().cloned())
            });
        registry.register(
            "barbacane_wasm_execution_duration_seconds",
            "WASM plugin execution duration in seconds",
            wasm_execution_duration_seconds.clone(),
        );

        let wasm_traps_total = Family::<WasmLabels, Counter>::default();
        registry.register(
            "barbacane_wasm_traps",
            "Total number of WASM plugin traps (panics/errors)",
            wasm_traps_total.clone(),
        );

        let wasm_instances = Gauge::default();
        registry.register(
            "barbacane_wasm_instances",
            "Plugin instances alive now",
            wasm_instances.clone(),
        );

        let wasm_instances_unpooled_total = Counter::default();
        registry.register(
            "barbacane_wasm_instances_unpooled",
            "Plugin instances allocated per request because the instance pool was full",
            wasm_instances_unpooled_total.clone(),
        );

        // Deprecation metrics
        let deprecated_route_requests_total = Family::<RouteLabels, Counter>::default();
        registry.register(
            "barbacane_deprecated_route_requests",
            "Total requests to deprecated routes",
            deprecated_route_requests_total.clone(),
        );

        // Upstream endpoint pools
        let upstream_endpoint_requests_total = Family::<EndpointOutcomeLabels, Counter>::default();
        registry.register(
            "barbacane_upstream_endpoint_requests",
            "Attempts sent to a pool endpoint, by outcome",
            upstream_endpoint_requests_total.clone(),
        );
        let upstream_endpoint_retries_total = Family::<EndpointLabels, Counter>::default();
        registry.register(
            "barbacane_upstream_endpoint_retries",
            "Attempts sent to a pool endpoint after another endpoint failed",
            upstream_endpoint_retries_total.clone(),
        );
        let upstream_endpoint_circuit_state = Family::<EndpointLabels, Gauge>::default();
        registry.register(
            "barbacane_upstream_endpoint_circuit_state",
            "Circuit breaker state of a pool endpoint: 0 closed, 1 open, 2 half-open",
            upstream_endpoint_circuit_state.clone(),
        );

        // Plugin metrics
        let plugin_metrics = Arc::new(PluginMetrics::default());
        registry.register_collector(Box::new(PluginMetricsCollector(Arc::clone(
            &plugin_metrics,
        ))));

        let plugin_metrics_dropped_total = Family::<PluginMetricDropLabels, Counter>::default();
        registry.register(
            PLUGIN_METRICS_DROPPED,
            "Plugin metric writes the gateway refused, by reason",
            plugin_metrics_dropped_total.clone(),
        );

        Self {
            registry,
            requests_total,
            request_duration_seconds,
            request_size_bytes,
            response_size_bytes,
            active_connections,
            connections_total,
            tls_handshakes_total,
            tls_handshake_failures_total,
            tls_certificate_expiry_timestamp_seconds,
            acme_orders_total,
            request_headers_dropped_total,
            requests_shed_total,
            validation_failures_total,
            waf_blocked_total,
            waf_matched_total,
            waf_allowed_total,
            waf_duration_seconds,
            waf_response_body_skipped_total,
            waf_audit_total,
            middleware_duration_seconds,
            middleware_short_circuits_total,
            dispatch_duration_seconds,
            dispatch_errors_total,
            wasm_execution_duration_seconds,
            wasm_traps_total,
            wasm_instances,
            wasm_instances_unpooled_total,
            deprecated_route_requests_total,
            upstream_endpoint_requests_total,
            upstream_endpoint_retries_total,
            upstream_endpoint_circuit_state,
            plugin_metrics,
            plugin_metrics_dropped_total,
            plugin_series: Mutex::new(HashMap::new()),
        }
    }

    /// Record a completed request.
    #[allow(clippy::too_many_arguments)]
    pub fn record_request(
        &self,
        method: &str,
        path: &str,
        status: u16,
        api: &str,
        duration_secs: f64,
        request_size: u64,
        response_size: u64,
    ) {
        let labels = RequestLabels {
            method: method_label(method),
            path: path.to_string(),
            status,
            api: api.to_string(),
        };

        self.requests_total.get_or_create(&labels).inc();
        self.request_duration_seconds
            .get_or_create(&labels)
            .observe(duration_secs);
        self.request_size_bytes
            .get_or_create(&labels)
            .observe(request_size as f64);
        self.response_size_bytes
            .get_or_create(&labels)
            .observe(response_size as f64);
    }

    /// Record a validation failure.
    pub fn record_validation_failure(&self, method: &str, path: &str, reason: &str) {
        let labels = ValidationLabels {
            method: method_label(method),
            path: path.to_string(),
            reason: reason.to_string(),
        };
        self.validation_failures_total.get_or_create(&labels).inc();
    }

    /// Record a request the WAF interrupted.
    pub fn record_waf_blocked(&self, method: &str, path: &str, rule_id: u32) {
        self.waf_blocked_total
            .get_or_create(&WafLabels {
                method: method_label(method),
                path: path.to_string(),
                rule_id: rule_id.to_string(),
            })
            .inc();
    }

    /// Record a rule that matched, whether or not the request was blocked.
    pub fn record_waf_match(&self, method: &str, path: &str, rule_id: u32) {
        self.waf_matched_total
            .get_or_create(&WafLabels {
                method: method_label(method),
                path: path.to_string(),
                rule_id: rule_id.to_string(),
            })
            .inc();
    }

    /// Record how long one WAF inspection phase took, and count it when it
    /// allowed the request or response. Called for blocks too, since the time
    /// was still spent.
    pub fn record_waf_inspection(
        &self,
        method: &str,
        path: &str,
        phase: WafPhase,
        duration_secs: f64,
        allowed: bool,
    ) {
        let labels = WafPhaseLabels {
            method: method_label(method),
            path: path.to_string(),
            phase: phase.as_label().to_string(),
        };
        self.waf_duration_seconds
            .get_or_create(&labels)
            .observe(duration_secs);
        if allowed {
            self.waf_allowed_total.get_or_create(&labels).inc();
        }
    }

    /// Count headers a request carried that the operation does not admit.
    pub fn record_request_headers_dropped(&self, count: u64) {
        if count > 0 {
            self.request_headers_dropped_total.inc_by(count);
        }
    }

    /// Count a request answered 503 at the cap on requests in flight.
    pub fn record_request_shed(&self) {
        self.requests_shed_total.inc();
    }

    /// Record a response whose body phase-4 rules did not inspect.
    pub fn record_waf_response_body_skipped(&self, method: &str, path: &str) {
        self.waf_response_body_skipped_total
            .get_or_create(&WafInspectionLabels {
                method: method_label(method),
                path: path.to_string(),
            })
            .inc();
    }

    /// Record a per-transaction audit record being written.
    pub fn record_waf_audit(&self, method: &str, path: &str) {
        self.waf_audit_total
            .get_or_create(&WafInspectionLabels {
                method: method_label(method),
                path: path.to_string(),
            })
            .inc();
    }

    /// Record middleware execution.
    pub fn record_middleware(
        &self,
        middleware: &str,
        phase: &str,
        duration_secs: f64,
        short_circuit: bool,
    ) {
        let labels = MiddlewareLabels {
            middleware: middleware.to_string(),
            phase: phase.to_string(),
        };
        self.middleware_duration_seconds
            .get_or_create(&labels)
            .observe(duration_secs);
        if short_circuit {
            self.middleware_short_circuits_total
                .get_or_create(&labels)
                .inc();
        }
    }

    /// Record dispatch execution.
    pub fn record_dispatch(&self, dispatcher: &str, duration_secs: f64, error: bool) {
        let labels = DispatchLabels {
            dispatcher: dispatcher.to_string(),
        };
        self.dispatch_duration_seconds
            .get_or_create(&labels)
            .observe(duration_secs);
        if error {
            self.dispatch_errors_total.get_or_create(&labels).inc();
        }
    }

    /// Record WASM plugin execution.
    pub fn record_wasm_execution(
        &self,
        plugin: &str,
        function: &str,
        duration_secs: f64,
        trap: bool,
    ) {
        let labels = WasmLabels {
            plugin: plugin.to_string(),
            function: function.to_string(),
        };
        self.wasm_execution_duration_seconds
            .get_or_create(&labels)
            .observe(duration_secs);
        if trap {
            self.wasm_traps_total.get_or_create(&labels).inc();
        }
    }

    /// Record an attempt sent to a pool endpoint.
    pub fn record_upstream_endpoint(&self, endpoint: &str, success: bool) {
        self.upstream_endpoint_requests_total
            .get_or_create(&EndpointOutcomeLabels {
                endpoint: endpoint.to_string(),
                outcome: if success { "success" } else { "failure" }.to_string(),
            })
            .inc();
    }

    /// Record an attempt sent to a pool endpoint after another one failed.
    pub fn record_upstream_retry(&self, endpoint: &str) {
        self.upstream_endpoint_retries_total
            .get_or_create(&EndpointLabels {
                endpoint: endpoint.to_string(),
            })
            .inc();
    }

    /// Set a pool endpoint's circuit breaker state.
    pub fn set_upstream_circuit_state(&self, endpoint: &str, state: i64) {
        self.upstream_endpoint_circuit_state
            .get_or_create(&EndpointLabels {
                endpoint: endpoint.to_string(),
            })
            .set(state);
    }

    /// Remove a pool endpoint's series, once no pool lists it.
    pub fn forget_upstream_endpoint(&self, endpoint: &str) {
        let labels = EndpointLabels {
            endpoint: endpoint.to_string(),
        };
        for outcome in ["success", "failure"] {
            self.upstream_endpoint_requests_total
                .remove(&EndpointOutcomeLabels {
                    endpoint: endpoint.to_string(),
                    outcome: outcome.to_string(),
                });
        }
        self.upstream_endpoint_retries_total.remove(&labels);
        self.upstream_endpoint_circuit_state.remove(&labels);
    }

    /// Record a request to a deprecated route.
    pub fn record_deprecated_route(&self, method: &str, path: &str, api: &str) {
        let labels = RouteLabels {
            method: method_label(method),
            path: path.to_string(),
            api: api.to_string(),
        };
        self.deprecated_route_requests_total
            .get_or_create(&labels)
            .inc();
    }

    /// Increment a connection.
    pub fn connection_opened(&self) {
        self.active_connections.inc();
        self.connections_total.inc();
    }

    /// Count a completed TLS handshake.
    pub fn tls_handshake(&self, version: &str, key_exchange: &str) {
        self.tls_handshakes_total
            .get_or_create(&TlsHandshakeLabels {
                version: version.to_string(),
                key_exchange: key_exchange.to_string(),
            })
            .inc();
    }

    /// Count a TLS handshake that did not complete.
    pub fn tls_handshake_failed(&self, reason: &str) {
        self.tls_handshake_failures_total
            .get_or_create(&TlsHandshakeFailureLabels {
                reason: reason.to_string(),
            })
            .inc();
    }

    /// Record when the listener's ACME certificate expires.
    pub fn set_tls_certificate_expiry(&self, unix_secs: u64) {
        self.tls_certificate_expiry_timestamp_seconds
            .set(i64::try_from(unix_secs).unwrap_or(i64::MAX));
    }

    /// Count an ACME order, `issued` or `failed`.
    pub fn record_acme_order(&self, result: &str) {
        self.acme_orders_total
            .get_or_create(&AcmeOrderLabels {
                result: result.to_string(),
            })
            .inc();
    }

    /// Decrement active connections.
    pub fn connection_closed(&self) {
        self.active_connections.dec();
    }

    /// Count a new plugin instance; `unpooled` when it was allocated per
    /// request because the instance pool was full.
    pub fn wasm_instance_created(&self, unpooled: bool) {
        self.wasm_instances.inc();
        if unpooled {
            self.wasm_instances_unpooled_total.inc();
        }
    }

    /// Count a plugin instance dropped.
    pub fn wasm_instance_dropped(&self) {
        self.wasm_instances.dec();
    }

    /// Record that a plugin metric write was dropped by a guard.
    fn record_plugin_metric_dropped(&self, plugin: &str, reason: &str) {
        self.plugin_metrics_dropped_total
            .get_or_create(&PluginMetricDropLabels {
                plugin: plugin.to_string(),
                reason: reason.to_string(),
            })
            .inc();
    }

    /// The labels of a plugin metric write, after the size and validity
    /// guards and the per-plugin cardinality cap; `None` (with a drop
    /// recorded) when the write must be refused. A series already seen is
    /// always admitted, so existing metrics keep updating.
    fn admit_plugin_series(&self, plugin: &str, name: &str, labels_json: &str) -> Option<LabelSet> {
        if name.len() > MAX_PLUGIN_METRIC_NAME_LEN || labels_json.len() > MAX_PLUGIN_LABELS_JSON_LEN
        {
            self.record_plugin_metric_dropped(plugin, "oversize");
            return None;
        }
        if family_name(plugin, name).is_none() {
            self.record_plugin_metric_dropped(plugin, Rejection::InvalidName.reason());
            return None;
        }
        let Some(labels) = parse_labels(labels_json) else {
            self.record_plugin_metric_dropped(plugin, Rejection::InvalidLabels.reason());
            return None;
        };
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        labels.hash(&mut hasher);
        let fingerprint = hasher.finish();

        let mut series = self.plugin_series.lock();
        let seen = series.entry(plugin.to_string()).or_default();
        if seen.contains(&fingerprint) {
            return Some(labels);
        }
        if seen.len() >= MAX_PLUGIN_METRIC_CARDINALITY {
            drop(series);
            self.record_plugin_metric_dropped(plugin, "cardinality");
            return None;
        }
        seen.insert(fingerprint);
        Some(labels)
    }

    /// Increment a plugin counter, `barbacane_plugin_<plugin>_<name>_total`,
    /// with the labels in `labels_json`.
    pub fn plugin_counter_inc(&self, plugin: &str, name: &str, labels_json: &str, value: u64) {
        let Some(labels) = self.admit_plugin_series(plugin, name, labels_json) else {
            return;
        };
        match self.plugin_metrics.counter(plugin, name, &labels) {
            Ok(counter) => {
                counter.inc_by(value);
            }
            Err(rejection) => self.record_plugin_metric_dropped(plugin, rejection.reason()),
        }
    }

    /// Observe a plugin histogram, `barbacane_plugin_<plugin>_<name>`, with
    /// the labels in `labels_json`. Its buckets are `DURATION_BUCKETS`,
    /// for observations in seconds.
    pub fn plugin_histogram_observe(
        &self,
        plugin: &str,
        name: &str,
        labels_json: &str,
        value: f64,
    ) {
        // A non-finite observation permanently poisons the series' _sum.
        if !value.is_finite() {
            self.record_plugin_metric_dropped(plugin, "non_finite");
            return;
        }
        let Some(labels) = self.admit_plugin_series(plugin, name, labels_json) else {
            return;
        };
        match self.plugin_metrics.histogram(plugin, name, &labels, || {
            Histogram::new(DURATION_BUCKETS.iter().cloned())
        }) {
            Ok(histogram) => histogram.observe(value),
            Err(rejection) => self.record_plugin_metric_dropped(plugin, rejection.reason()),
        }
    }
}

impl Default for MetricsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_record_request() {
        let registry = MetricsRegistry::new();
        registry.record_request("GET", "/api/users", 200, "users-api", 0.05, 0, 1024);

        // The counter should be incremented
        let labels = RequestLabels {
            method: "GET".to_string(),
            path: "/api/users".to_string(),
            status: 200,
            api: "users-api".to_string(),
        };
        assert_eq!(registry.requests_total.get_or_create(&labels).get(), 1);
    }

    /// A client may send any token as a method, so methods outside the
    /// standard set share one label rather than adding a series each.
    #[test]
    fn methods_outside_the_standard_set_share_one_label() {
        let registry = MetricsRegistry::new();
        for i in 0..50 {
            let method = format!("X{i}");
            registry.record_request(&method, "/api/users", 404, "users-api", 0.01, 0, 0);
            registry.record_validation_failure(&method, "/api/users", "invalid_body");
            registry.record_waf_match(&method, "/api/users", 942100);
            registry.record_waf_inspection(&method, "/api/users", WafPhase::Request, 0.001, true);
            registry.record_deprecated_route(&method, "/api/users", "users-api");
        }
        registry.record_request("QUERY", "/api/users", 200, "users-api", 0.01, 0, 0);

        let rendered = crate::prometheus::render_metrics(&registry);
        assert!(!rendered.contains("method=\"X"), "{rendered}");
        assert!(rendered.contains("method=\"OTHER\""));
        assert!(rendered.contains("method=\"QUERY\""));
        let requests = rendered
            .lines()
            .filter(|l| l.starts_with("barbacane_requests_total{"))
            .count();
        assert_eq!(requests, 2, "{rendered}");
    }

    #[test]
    fn test_connection_tracking() {
        let registry = MetricsRegistry::new();
        assert_eq!(registry.active_connections.get(), 0);

        registry.connection_opened();
        assert_eq!(registry.active_connections.get(), 1);
        assert_eq!(registry.connections_total.get(), 1);

        registry.connection_opened();
        assert_eq!(registry.active_connections.get(), 2);
        assert_eq!(registry.connections_total.get(), 2);

        registry.connection_closed();
        assert_eq!(registry.active_connections.get(), 1);
        assert_eq!(registry.connections_total.get(), 2);
    }

    #[test]
    fn wasm_instances_are_counted_alive_and_unpooled() {
        let registry = MetricsRegistry::new();
        registry.wasm_instance_created(false);
        registry.wasm_instance_created(true);
        registry.wasm_instance_created(true);
        registry.wasm_instance_dropped();

        let rendered = crate::prometheus::render_metrics(&registry);
        assert!(
            rendered.contains("\nbarbacane_wasm_instances 2\n"),
            "{rendered}"
        );
        assert!(
            rendered.contains("\nbarbacane_wasm_instances_unpooled_total 2\n"),
            "{rendered}"
        );
    }

    #[test]
    fn a_forgotten_endpoint_has_no_series_left() {
        let registry = MetricsRegistry::new();
        for endpoint in ["https://a:443", "https://b:443"] {
            registry.record_upstream_endpoint(endpoint, true);
            registry.record_upstream_endpoint(endpoint, false);
            registry.record_upstream_retry(endpoint);
            registry.set_upstream_circuit_state(endpoint, 1);
        }

        registry.forget_upstream_endpoint("https://a:443");

        let rendered = crate::prometheus::render_metrics(&registry);
        assert!(!rendered.contains("https://a:443"), "{rendered}");
        assert_eq!(
            rendered.matches("endpoint=\"https://b:443\"").count(),
            4,
            "{rendered}"
        );
    }

    #[test]
    fn test_validation_failure() {
        let registry = MetricsRegistry::new();
        registry.record_validation_failure("POST", "/api/users", "missing_required_field");

        let labels = ValidationLabels {
            method: "POST".to_string(),
            path: "/api/users".to_string(),
            reason: "missing_required_field".to_string(),
        };
        assert_eq!(
            registry
                .validation_failures_total
                .get_or_create(&labels)
                .get(),
            1
        );
    }

    fn dropped(registry: &MetricsRegistry, plugin: &str, reason: &str) -> u64 {
        registry
            .plugin_metrics_dropped_total
            .get_or_create(&PluginMetricDropLabels {
                plugin: plugin.to_string(),
                reason: reason.to_string(),
            })
            .get()
    }

    #[test]
    fn a_plugin_metric_is_its_own_family_with_real_labels() {
        let registry = MetricsRegistry::new();
        registry.plugin_counter_inc("observability", "slo_violation", r#"{"slo_ms": 500}"#, 2);
        registry.plugin_histogram_observe(
            "rate-limit",
            "wait_seconds",
            r#"{"status": "429", "route": "/a"}"#,
            0.25,
        );
        let rendered = crate::prometheus::render_metrics(&registry);
        assert!(
            rendered.contains("# TYPE barbacane_plugin_observability_slo_violation counter"),
            "{rendered}"
        );
        assert!(
            rendered
                .contains(r#"barbacane_plugin_observability_slo_violation_total{slo_ms="500"} 2"#),
            "{rendered}"
        );
        assert!(
            rendered.contains("# TYPE barbacane_plugin_rate_limit_wait_seconds histogram"),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                r#"barbacane_plugin_rate_limit_wait_seconds_count{route="/a",status="429"} 1"#
            ),
            "{rendered}"
        );
        assert!(!rendered.contains("labels_json"), "{rendered}");
    }

    #[test]
    fn a_plugin_cannot_write_another_plugins_family() {
        // Plugin `a`'s metric `b_c` and plugin `a-b`'s metric `c` share the name
        // `barbacane_plugin_a_b_c`: the family belongs to the first writer.
        let registry = MetricsRegistry::new();
        registry.plugin_counter_inc("a", "b_c", "{}", 1);
        registry.plugin_counter_inc("a-b", "c", "{}", 1);
        assert_eq!(dropped(&registry, "a-b", "name_conflict"), 1);
        registry.plugin_histogram_observe("a", "b_c", "{}", 1.0);
        assert_eq!(dropped(&registry, "a", "type_conflict"), 1);
        let rendered = crate::prometheus::render_metrics(&registry);
        assert!(
            rendered.contains("barbacane_plugin_a_b_c_total{} 1"),
            "{rendered}"
        );
    }

    #[test]
    fn an_invalid_plugin_metric_name_or_labels_is_dropped() {
        let registry = MetricsRegistry::new();
        registry.plugin_counter_inc("p", "with-dash", "{}", 1);
        registry.plugin_counter_inc("p", "ok", r#"{"a-b": "x"}"#, 1);
        registry.plugin_counter_inc("p", "ok", "[1]", 1);
        assert_eq!(dropped(&registry, "p", "invalid_name"), 1);
        assert_eq!(dropped(&registry, "p", "invalid_labels"), 2);
        let rendered = crate::prometheus::render_metrics(&registry);
        assert!(!rendered.contains("barbacane_plugin_p_"), "{rendered}");
    }

    #[test]
    fn a_plugin_label_value_cannot_end_its_label_or_line() {
        let registry = MetricsRegistry::new();
        let labels =
            r#"{"tenant": "x\\\"} 1\nbarbacane_requests_total{path=\"/forged\"} 1e9\n# "}"#;
        registry.plugin_counter_inc("p", "hits", labels, 1);

        let rendered = crate::prometheus::render_metrics(&registry);

        assert!(
            !rendered
                .lines()
                .any(|line| line.starts_with("barbacane_requests_total{path=\"/forged")),
            "{rendered}"
        );
        let series = rendered
            .lines()
            .find(|line| line.starts_with("barbacane_plugin_p_hits_total{"))
            .expect("the plugin series");
        assert_eq!(
            series,
            r#"barbacane_plugin_p_hits_total{tenant="x\\\"} 1\nbarbacane_requests_total{path=\"/forged\"} 1e9\n# "} 1"#
        );
    }

    #[test]
    fn plugin_metric_oversize_is_dropped() {
        let registry = MetricsRegistry::new();
        let long_name = "n".repeat(MAX_PLUGIN_METRIC_NAME_LEN + 1);
        registry.plugin_counter_inc("p", &long_name, "{}", 1);
        let long_labels = "x".repeat(MAX_PLUGIN_LABELS_JSON_LEN + 1);
        registry.plugin_counter_inc("p", "ok", &long_labels, 1);
        assert_eq!(dropped(&registry, "p", "oversize"), 2);
    }

    #[test]
    fn plugin_metric_cardinality_is_capped() {
        let registry = MetricsRegistry::new();
        // Fill the budget with distinct label sets, then exceed it.
        for i in 0..MAX_PLUGIN_METRIC_CARDINALITY {
            registry.plugin_counter_inc("p", "m", &format!("{{\"i\":{i}}}"), 1);
        }
        assert_eq!(dropped(&registry, "p", "cardinality"), 0);
        registry.plugin_counter_inc("p", "m", "{\"i\":999999}", 1);
        assert_eq!(dropped(&registry, "p", "cardinality"), 1);
        // An already-admitted series still updates after the cap is reached.
        registry.plugin_counter_inc("p", "m", "{\"i\":0}", 5);
        let rendered = crate::prometheus::render_metrics(&registry);
        assert!(
            rendered.contains(r#"barbacane_plugin_p_m_total{i="0"} 6"#),
            "1 (initial) + 5"
        );
    }

    #[test]
    fn plugin_histogram_rejects_non_finite() {
        let registry = MetricsRegistry::new();
        registry.plugin_histogram_observe("p", "h", "{}", f64::NAN);
        registry.plugin_histogram_observe("p", "h", "{}", f64::INFINITY);
        assert_eq!(dropped(&registry, "p", "non_finite"), 2);
    }

    #[test]
    fn counter_names_expose_a_single_total_suffix() {
        // The OpenMetrics encoder appends `_total` to every counter, so counters
        // are registered without it. Guard against the double `_total_total`.
        let registry = MetricsRegistry::new();
        registry.record_waf_audit("GET", "/x");
        registry.connection_opened();
        let rendered = crate::prometheus::render_metrics(&registry);
        assert!(
            !rendered.contains("_total_total"),
            "counter names must not double the _total suffix"
        );
        assert!(
            rendered.contains("barbacane_waf_audit_total"),
            "a counter should expose exactly one _total suffix"
        );
        assert!(rendered.contains("barbacane_connections_total"));
    }

    #[test]
    fn tls_handshakes_are_counted_by_version_and_key_exchange() {
        let registry = MetricsRegistry::new();
        registry.tls_handshake("1.3", "X25519MLKEM768");
        registry.tls_handshake("1.3", "X25519MLKEM768");
        registry.tls_handshake("1.2", "secp256r1");
        registry.tls_handshake_failed("incompatible");
        let rendered = crate::prometheus::render_metrics(&registry);
        for line in [
            r#"barbacane_tls_handshakes_total{version="1.3",key_exchange="X25519MLKEM768"} 2"#,
            r#"barbacane_tls_handshakes_total{version="1.2",key_exchange="secp256r1"} 1"#,
            r#"barbacane_tls_handshake_failures_total{reason="incompatible"} 1"#,
        ] {
            assert!(rendered.contains(line), "{line} in\n{rendered}");
        }
    }
}
