//! The spans the gateway records under a request's span: one per middleware
//! call and one per dispatch. Its own test binary, as it sets the global
//! tracer provider.

use opentelemetry::trace::TracerProvider as _;
use opentelemetry::Value;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use tracing_subscriber::layer::SubscriberExt;

use barbacane_telemetry::attributes;

#[test]
fn middleware_and_dispatch_spans_are_children_of_the_request() {
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    opentelemetry::global::set_tracer_provider(provider.clone());
    let subscriber = tracing_subscriber::registry()
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("barbacane")));
    tracing::subscriber::with_default(subscriber, || {
        let request = tracing::info_span!(target: "barbacane", "request");
        let _entered = request.enter();
        barbacane_telemetry::tracing::record_middleware_span("cors", "request", 0.001, true, false);
        barbacane_telemetry::tracing::record_middleware_span(
            "cache", "response", 0.001, false, true,
        );
        drop(barbacane_telemetry::tracing::start_dispatch_span("mock"));
    });

    let spans = exporter.get_finished_spans().expect("spans");
    let named = |name: &str| {
        spans.iter().find(|s| s.name == name).unwrap_or_else(|| {
            panic!(
                "no span {name} in {:?}",
                spans.iter().map(|s| &s.name).collect::<Vec<_>>()
            )
        })
    };
    let request = named("request").span_context.span_id();
    let attribute = |span: &opentelemetry_sdk::trace::SpanData, key: &str| {
        span.attributes
            .iter()
            .find(|kv| kv.key.as_str() == key)
            .map(|kv| kv.value.clone())
    };

    let cors = named("barbacane.middleware.cors.request");
    assert_eq!(cors.parent_span_id, request);
    assert_eq!(
        attribute(cors, attributes::MIDDLEWARE),
        Some(Value::from("cors"))
    );
    assert_eq!(
        attribute(cors, attributes::SHORT_CIRCUIT),
        Some(Value::from(true))
    );

    let cache = named("barbacane.middleware.cache.response");
    assert_eq!(cache.parent_span_id, request);
    assert!(
        matches!(cache.status, opentelemetry::trace::Status::Error { .. }),
        "a failed call is an error: {:?}",
        cache.status
    );

    let dispatch = named("barbacane.dispatch.mock");
    assert_eq!(dispatch.parent_span_id, request);
    assert_eq!(
        attribute(dispatch, attributes::DISPATCHER),
        Some(Value::from("mock"))
    );
}
