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
