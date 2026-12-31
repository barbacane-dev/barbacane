//! The metrics exposition, in OpenMetrics text, which Prometheus reads.

use crate::MetricsRegistry;
use prometheus_client::encoding::text::encode;

/// Content-Type of the exposition: OpenMetrics text, the format
/// [`render_metrics`] writes.
pub const PROMETHEUS_CONTENT_TYPE: &str =
    "application/openmetrics-text; version=1.0.0; charset=utf-8";

/// Render the metrics registry as OpenMetrics text.
///
/// Runs on every `/__barbacane/metrics` scrape, so it must never panic: on the
/// (practically unreachable) encoding error, log and return what was rendered so
/// far rather than aborting the scrape handler.
pub fn render_metrics(registry: &MetricsRegistry) -> String {
    let mut buffer = String::new();
    if let Err(e) = encode(&mut buffer, &registry.registry) {
        tracing::error!(error = %e, "failed to encode Prometheus metrics");
    }
    buffer
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The metrics observability.md lists are the gateway's, with their types
    /// and label names, and every metric the gateway registers is listed: the
    /// stability policy keeps that list.
    #[test]
    fn the_documented_metrics_are_the_registered_ones() {
        use crate::metrics::*;
        use std::collections::{BTreeMap, BTreeSet};

        let guide = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/guide/observability.md");
        let guide = std::fs::read_to_string(guide).expect("the observability guide");
        let table = guide
            .split("### Available Metrics")
            .nth(1)
            .expect("the metrics section");
        let mut documented: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
        for row in table.lines().skip_while(|l| !l.starts_with("| `")) {
            if !row.starts_with("| `") {
                break;
            }
            let cells: Vec<&str> = row.split('|').map(str::trim).collect();
            let name = cells[1].trim_matches('`');
            let kind = cells[2].to_string();
            let family = match kind.as_str() {
                "counter" => name
                    .strip_suffix("_total")
                    .expect("a counter ends with _total"),
                _ => name,
            };
            let labels = cells[3]
                .split(',')
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect();
            documented.insert(family.to_string(), (kind, labels));
        }

        // One sample in each labelled family, so its label names show.
        let registry = MetricsRegistry::new();
        let s = String::new;
        let request = RequestLabels {
            method: s(),
            path: s(),
            status: 200,
            api: s(),
        };
        registry.requests_total.get_or_create(&request).inc();
        registry.tls_handshake("1.3", "X25519MLKEM768");
        registry.tls_handshake_failed("incompatible");
        registry.set_tls_certificate_expiry(1);
        registry.record_acme_order("issued");
        registry
            .request_duration_seconds
            .get_or_create(&request)
            .observe(1.0);
        registry
            .request_size_bytes
            .get_or_create(&request)
            .observe(1.0);
        registry
            .response_size_bytes
            .get_or_create(&request)
            .observe(1.0);
        let validation = ValidationLabels {
            method: s(),
            path: s(),
            reason: s(),
        };
        registry
            .validation_failures_total
            .get_or_create(&validation)
            .inc();
        let waf = WafLabels {
            method: s(),
            path: s(),
            rule_id: s(),
        };
        registry.waf_blocked_total.get_or_create(&waf).inc();
        registry.waf_matched_total.get_or_create(&waf).inc();
        let inspection = WafInspectionLabels {
            method: s(),
            path: s(),
        };
        let phase = WafPhaseLabels {
            method: s(),
            path: s(),
            phase: s(),
        };
        registry.waf_allowed_total.get_or_create(&phase).inc();
        registry
            .waf_duration_seconds
            .get_or_create(&phase)
            .observe(1.0);
        registry
            .waf_response_body_skipped_total
            .get_or_create(&inspection)
            .inc();
        registry.waf_audit_total.get_or_create(&inspection).inc();
        let middleware = MiddlewareLabels {
            middleware: s(),
            phase: s(),
        };
        registry
            .middleware_duration_seconds
            .get_or_create(&middleware)
            .observe(1.0);
        registry
            .middleware_short_circuits_total
            .get_or_create(&middleware)
            .inc();
        let dispatch = DispatchLabels { dispatcher: s() };
        registry
            .dispatch_duration_seconds
            .get_or_create(&dispatch)
            .observe(1.0);
        registry
            .dispatch_errors_total
            .get_or_create(&dispatch)
            .inc();
        let wasm = WasmLabels {
            plugin: s(),
            function: s(),
        };
        registry
            .wasm_execution_duration_seconds
            .get_or_create(&wasm)
            .observe(1.0);
        registry.wasm_traps_total.get_or_create(&wasm).inc();
        let route = RouteLabels {
            method: s(),
            path: s(),
            api: s(),
        };
        registry
            .deprecated_route_requests_total
            .get_or_create(&route)
            .inc();
        let endpoint = EndpointLabels { endpoint: s() };
        registry
            .upstream_endpoint_retries_total
            .get_or_create(&endpoint)
            .inc();
        registry
            .upstream_endpoint_circuit_state
            .get_or_create(&endpoint)
            .set(0);
        let outcome = EndpointOutcomeLabels {
            endpoint: s(),
            outcome: s(),
        };
        registry
            .upstream_endpoint_requests_total
            .get_or_create(&outcome)
            .inc();
        let drop = PluginMetricDropLabels {
            plugin: s(),
            reason: s(),
        };
        registry
            .plugin_metrics_dropped_total
            .get_or_create(&drop)
            .inc();

        let output = render_metrics(&registry);
        let mut registered: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
        for line in output.lines() {
            if let Some(rest) = line.strip_prefix("# TYPE ") {
                let (family, kind) = rest.split_once(' ').expect("# TYPE name type");
                registered.insert(family.to_string(), (kind.to_string(), BTreeSet::new()));
            }
        }
        for line in output.lines().filter(|l| !l.starts_with('#')) {
            let (series, _) = line.split_once(' ').expect("a sample");
            let (name, labels) = series.split_once('{').unwrap_or((series, ""));
            let family = registered
                .keys()
                .filter(|f| name.starts_with(f.as_str()))
                .max_by_key(|f| f.len())
                .expect("a sample of a registered family")
                .clone();
            let names = labels
                .trim_end_matches('}')
                .split(',')
                .filter_map(|pair| pair.split_once('=').map(|(k, _)| k.to_string()))
                .filter(|k| k != "le");
            registered.get_mut(&family).unwrap().1.extend(names);
        }
        assert_eq!(documented, registered);
    }

    /// The body is OpenMetrics text (`# EOF`, counter families named without
    /// `_total`), and the content type says so, so a scraper parses the
    /// metric types as they are.
    #[test]
    fn the_content_type_names_the_format_of_the_body() {
        let output = render_metrics(&MetricsRegistry::new());
        assert!(output.ends_with("# EOF\n"), "{output}");
        assert!(
            PROMETHEUS_CONTENT_TYPE.starts_with("application/openmetrics-text; version=1.0.0"),
            "{PROMETHEUS_CONTENT_TYPE}"
        );
    }

    #[test]
    fn test_render_metrics_empty() {
        let registry = MetricsRegistry::new();
        let output = render_metrics(&registry);

        // Should contain the metric definitions even if no samples recorded.
        // The `# TYPE` line uses the base name; the `_total` suffix appears on
        // sample lines, of which there are none for an empty labeled counter.
        assert!(output.contains("# TYPE barbacane_requests counter"));
        assert!(output.contains("barbacane_active_connections"));
    }

    #[test]
    fn test_render_metrics_with_data() {
        let registry = MetricsRegistry::new();

        // Record some data
        registry.record_request("GET", "/api/users", 200, "users-api", 0.05, 0, 1024);
        registry.connection_opened();

        let output = render_metrics(&registry);

        // Should contain the recorded data
        assert!(output.contains("barbacane_requests_total"));
        assert!(output.contains("barbacane_active_connections 1"));
    }
}
