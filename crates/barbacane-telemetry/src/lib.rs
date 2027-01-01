//! Observability infrastructure for Barbacane API Gateway.
//!
//! This crate provides:
//! - Structured JSON logging with trace correlation
//! - Prometheus metrics registry and exposition
//! - Distributed tracing with W3C Trace Context
//! - OTLP export to OpenTelemetry Collector
//!
//! The crate is published so the binaries install with `cargo install`; its
//! Rust API is not covered by the
//! [stability policy](https://docs.barbacane.dev/reference/stability.html).
//!
//! # Usage
//!
//! ```no_run
//! use barbacane_telemetry::{Telemetry, TelemetryConfig};
//!
//! # fn main() -> Result<(), barbacane_telemetry::TelemetryError> {
//! let config = TelemetryConfig::new()
//!     .with_log_level("info")
//!     .with_otlp_endpoint("http://localhost:4317");
//!
//! let telemetry = Telemetry::init(config)?;
//! # let _ = telemetry;
//! # Ok(())
//! # }
//! ```

pub mod config;
pub mod export;
pub mod logging;
pub mod metrics;
mod plugin_metrics;
pub mod prometheus;
pub mod tracing;

pub use config::{LogFormat, OtlpProtocol, TelemetryConfig};
pub use logging::{events, WAF_AUDIT_TARGET};
pub use metrics::{MetricsRegistry, WafPhase};
pub use prometheus::PROMETHEUS_CONTENT_TYPE;
pub use tracing::{attributes, spans};

use std::sync::Arc;
use thiserror::Error;

/// Telemetry errors.
#[derive(Debug, Error)]
pub enum TelemetryError {
    /// Failed to initialize logging.
    #[error("failed to initialize logging: {0}")]
    LoggingInit(String),

    /// Failed to initialize tracing.
    #[error("failed to initialize tracing: {0}")]
    TracingInit(String),

    /// Failed to initialize OTLP exporter.
    #[error("failed to initialize OTLP exporter: {0}")]
    OtlpInit(String),
}

/// Main telemetry handle.
///
/// Holds references to the metrics registry and provides methods for
/// trace context propagation.
pub struct Telemetry {
    config: TelemetryConfig,
    metrics: Arc<MetricsRegistry>,
}

impl Telemetry {
    /// Initialize telemetry with the given configuration: the tracer
    /// provider (OTLP export when an endpoint is set), structured logging with
    /// the OpenTelemetry layer, and the metrics registry.
    pub fn init(config: TelemetryConfig) -> Result<Self, TelemetryError> {
        let provider = export::init_tracer_provider(&config)?;
        logging::init_logging(&config, &provider)?;
        let metrics = Arc::new(MetricsRegistry::new());
        Ok(Self { config, metrics })
    }

    /// Initialize telemetry without setting up logging.
    ///
    /// Use this when logging is already initialized (e.g., in tests).
    pub fn init_without_logging(config: TelemetryConfig) -> Result<Self, TelemetryError> {
        export::init_tracer_provider(&config)?;
        let metrics = Arc::new(MetricsRegistry::new());
        Ok(Self { config, metrics })
    }

    /// Shutdown telemetry gracefully: export the spans still buffered.
    pub fn shutdown(&self) {
        export::shutdown();
    }

    /// Get the telemetry configuration.
    pub fn config(&self) -> &TelemetryConfig {
        &self.config
    }

    /// Get the metrics registry.
    pub fn metrics(&self) -> &Arc<MetricsRegistry> {
        &self.metrics
    }

    /// Get a cloned Arc reference to the metrics registry.
    pub fn metrics_clone(&self) -> Arc<MetricsRegistry> {
        Arc::clone(&self.metrics)
    }

    /// Render metrics in Prometheus text format.
    pub fn render_prometheus(&self) -> String {
        prometheus::render_metrics(&self.metrics)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = TelemetryConfig::default();
        assert_eq!(config.service_name, "barbacane");
        assert_eq!(config.log_level, "info");
        assert_eq!(config.log_format, LogFormat::Json);
        assert!(config.otlp_endpoint.is_none());
        assert_eq!(config.trace_sampling, 1.0);
    }

    #[test]
    fn test_config_builder() {
        let config = TelemetryConfig::new()
            .with_service_name("test-service")
            .with_log_level("debug")
            .with_log_format(LogFormat::Pretty)
            .with_otlp_endpoint("http://localhost:4317")
            .with_trace_sampling(0.5);

        assert_eq!(config.service_name, "test-service");
        assert_eq!(config.log_level, "debug");
        assert_eq!(config.log_format, LogFormat::Pretty);
        assert_eq!(
            config.otlp_endpoint,
            Some("http://localhost:4317".to_string())
        );
        assert_eq!(config.trace_sampling, 0.5);
    }

    #[test]
    fn test_trace_sampling_clamped() {
        let config = TelemetryConfig::new().with_trace_sampling(1.5);
        assert_eq!(config.trace_sampling, 1.0);

        let config = TelemetryConfig::new().with_trace_sampling(-0.5);
        assert_eq!(config.trace_sampling, 0.0);
    }

    #[test]
    fn test_telemetry_init_without_logging() {
        let config = TelemetryConfig::default();
        let result = Telemetry::init_without_logging(config);
        assert!(result.is_ok());
    }
}
