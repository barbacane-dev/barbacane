//! The tracer provider: sampling, and OTLP export when an endpoint is set.

use std::sync::OnceLock;

use crate::{OtlpProtocol, TelemetryConfig, TelemetryError};
use opentelemetry::{global, KeyValue};
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::{
    propagation::TraceContextPropagator,
    runtime,
    trace::{span_processor_with_async_runtime, Sampler, SdkTracerProvider},
    Resource,
};

/// The installed provider, kept so [`shutdown`] can flush it.
static PROVIDER: OnceLock<SdkTracerProvider> = OnceLock::new();

/// The sampler for `rate`: a request whose `traceparent` says sampled or not
/// keeps that decision; a request that starts a trace is sampled at `rate`.
fn sampler(rate: f64) -> Sampler {
    let root = if rate >= 1.0 {
        Sampler::AlwaysOn
    } else if rate <= 0.0 {
        Sampler::AlwaysOff
    } else {
        Sampler::TraceIdRatioBased(rate)
    };
    Sampler::ParentBased(Box::new(root))
}

/// Build and install the tracer provider and the W3C Trace Context
/// propagator. Spans are exported over OTLP when `config` names an endpoint
/// and dropped otherwise; either way each request gets a trace and span id to
/// log and propagate.
///
/// The gRPC exporter runs on the Tokio runtime, so this is called from within
/// one; the HTTP exporter runs on a thread of its own.
pub fn init_tracer_provider(config: &TelemetryConfig) -> Result<SdkTracerProvider, TelemetryError> {
    let resource = Resource::builder()
        .with_service_name(config.service_name.clone())
        .with_attribute(KeyValue::new("service.version", env!("CARGO_PKG_VERSION")))
        .build();
    let mut builder = SdkTracerProvider::builder()
        .with_sampler(sampler(config.trace_sampling))
        .with_resource(resource);

    if let Some(endpoint) = &config.otlp_endpoint {
        builder = match config.otlp_protocol {
            OtlpProtocol::Grpc => {
                let exporter = opentelemetry_otlp::SpanExporter::builder()
                    .with_tonic()
                    .with_endpoint(endpoint)
                    .build()
                    .map_err(|e| TelemetryError::OtlpInit(format!("gRPC exporter: {e}")))?;
                let processor = span_processor_with_async_runtime::BatchSpanProcessor::builder(
                    exporter,
                    runtime::Tokio,
                )
                .build();
                builder.with_span_processor(processor)
            }
            OtlpProtocol::Http => {
                let exporter = opentelemetry_otlp::SpanExporter::builder()
                    .with_http()
                    .with_endpoint(http_traces_endpoint(endpoint))
                    .build()
                    .map_err(|e| TelemetryError::OtlpInit(format!("HTTP exporter: {e}")))?;
                builder.with_batch_exporter(exporter)
            }
        };
    }

    let provider = builder.build();
    global::set_tracer_provider(provider.clone());
    global::set_text_map_propagator(TraceContextPropagator::new());
    let _ = PROVIDER.set(provider.clone());
    Ok(provider)
}

/// The OTLP/HTTP traces URL for `endpoint`: the collector's base URL with
/// `/v1/traces` after it, unless it already ends so.
fn http_traces_endpoint(endpoint: &str) -> String {
    let base = endpoint.trim_end_matches('/');
    if base.ends_with("/v1/traces") {
        base.to_string()
    } else {
        format!("{base}/v1/traces")
    }
}

/// Export the spans still buffered, and stop the provider.
pub fn shutdown() {
    if let Some(provider) = PROVIDER.get() {
        let _ = provider.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `--trace-sampling 0` records no trace the gateway starts, and keeps a
    /// trace a sampled `traceparent` started; `1` records every one.
    #[test]
    fn sampling_applies_to_the_traces_the_gateway_starts() {
        use opentelemetry::trace::{
            SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState, Tracer as _,
            TracerProvider as _,
        };
        use opentelemetry_sdk::trace::InMemorySpanExporter;

        let recorded = |rate: f64, parent: Option<TraceFlags>| {
            let exporter = InMemorySpanExporter::default();
            let provider = SdkTracerProvider::builder()
                .with_sampler(sampler(rate))
                .with_simple_exporter(exporter.clone())
                .build();
            let tracer = provider.tracer("test");
            let cx = match parent {
                Some(flags) => {
                    opentelemetry::Context::new().with_remote_span_context(SpanContext::new(
                        TraceId::from(7),
                        SpanId::from(7),
                        flags,
                        true,
                        TraceState::default(),
                    ))
                }
                None => opentelemetry::Context::new(),
            };
            drop(tracer.start_with_context("request", &cx));
            exporter.get_finished_spans().expect("spans").len()
        };
        assert_eq!(recorded(0.0, None), 0, "a trace the gateway starts");
        assert_eq!(recorded(1.0, None), 1);
        assert_eq!(
            recorded(0.0, Some(TraceFlags::SAMPLED)),
            1,
            "a sampled parent"
        );
        assert_eq!(
            recorded(1.0, Some(TraceFlags::default())),
            0,
            "an unsampled parent"
        );
    }

    /// A loopback port, and the first byte a client sends to it.
    fn first_byte_received() -> (u16, std::sync::mpsc::Receiver<u8>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut byte = [0u8; 1];
                if std::io::Read::read_exact(&mut stream, &mut byte).is_ok() {
                    let _ = tx.send(byte[0]);
                }
            }
        });
        (port, rx)
    }

    /// The TLS record type of a handshake: the first byte of a ClientHello.
    const TLS_HANDSHAKE: u8 = 0x16;

    /// An `https://` collector is reached over TLS with OTLP/gRPC.
    #[tokio::test]
    async fn the_grpc_exporter_speaks_tls_to_an_https_collector() {
        use opentelemetry::trace::{SpanContext, SpanKind, Status, TraceFlags, TraceState};
        use opentelemetry_sdk::trace::{SpanData, SpanEvents, SpanExporter as _, SpanLinks};

        let (port, first_byte) = first_byte_received();
        let exporter = opentelemetry_otlp::SpanExporter::builder()
            .with_tonic()
            .with_endpoint(format!("https://127.0.0.1:{port}"))
            .build()
            .expect("an https endpoint is accepted");
        let span = SpanData {
            span_context: SpanContext::new(
                opentelemetry::trace::TraceId::from(1),
                opentelemetry::trace::SpanId::from(1),
                TraceFlags::SAMPLED,
                false,
                TraceState::default(),
            ),
            parent_span_id: opentelemetry::trace::SpanId::INVALID,
            parent_span_is_remote: false,
            span_kind: SpanKind::Server,
            name: "test".into(),
            start_time: std::time::SystemTime::now(),
            end_time: std::time::SystemTime::now(),
            attributes: vec![],
            dropped_attributes_count: 0,
            events: SpanEvents::default(),
            links: SpanLinks::default(),
            status: Status::Unset,
            instrumentation_scope: Default::default(),
        };
        tokio::spawn(async move {
            let _ = exporter.export(vec![span]).await;
        });
        let byte = tokio::task::spawn_blocking(move || {
            first_byte.recv_timeout(std::time::Duration::from_secs(5))
        })
        .await
        .unwrap();
        assert_eq!(byte, Ok(TLS_HANDSHAKE));
    }

    /// An `https://` collector is reached over TLS with OTLP/HTTP.
    #[test]
    fn the_http_exporter_speaks_tls_to_an_https_collector() {
        use opentelemetry::trace::{Tracer as _, TracerProvider as _};

        let (port, first_byte) = first_byte_received();
        let exporter = opentelemetry_otlp::SpanExporter::builder()
            .with_http()
            .with_endpoint(format!("https://127.0.0.1:{port}/v1/traces"))
            .build()
            .expect("an https endpoint is accepted");
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter)
            .build();
        drop(provider.tracer("test").start("test"));
        assert_eq!(
            first_byte.recv_timeout(std::time::Duration::from_secs(5)),
            Ok(TLS_HANDSHAKE)
        );
    }

    #[test]
    fn the_http_endpoint_gets_the_traces_path_once() {
        assert_eq!(
            http_traces_endpoint("http://collector:4318"),
            "http://collector:4318/v1/traces"
        );
        assert_eq!(
            http_traces_endpoint("http://collector:4318/"),
            "http://collector:4318/v1/traces"
        );
        assert_eq!(
            http_traces_endpoint("http://collector:4318/v1/traces"),
            "http://collector:4318/v1/traces"
        );
    }
}
