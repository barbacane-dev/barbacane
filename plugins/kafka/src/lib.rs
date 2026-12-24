//! Kafka dispatcher plugin for Barbacane API gateway.
//!
//! Publishes incoming HTTP requests to Kafka topics and returns 202 Accepted.
//! Implements the sync-to-async bridge pattern for event-driven architectures.

use barbacane_plugin_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Kafka dispatcher configuration.
#[barbacane_dispatcher]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KafkaDispatcher {
    /// Kafka broker addresses (comma-separated, e.g. "kafka:9092").
    brokers: String,

    /// Kafka topic to publish messages to.
    topic: String,

    /// Message key expression (supports $request.header.X-Key, $request.path.id, or literal).
    #[serde(default)]
    key: Option<String>,

    /// Custom acknowledgment response configuration.
    #[serde(default)]
    ack_response: Option<AckResponse>,

    /// Include publish metadata (partition, offset) in response.
    #[serde(default)]
    include_metadata: bool,

    /// Request headers to pass as Kafka message headers.
    #[serde(default)]
    headers_from_request: Vec<String>,

    /// Connect to the brokers over TLS (Kafka's `SSL` listeners).
    #[serde(default)]
    tls: bool,
}

/// Custom acknowledgment response.
#[derive(Default, Deserialize)]
struct AckResponse {
    body: Option<serde_json::Value>,
    headers: Option<BTreeMap<String, String>>,
}

/// Message to send to host_kafka_publish.
#[derive(Serialize)]
struct BrokerMessage {
    url: String,
    topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    payload: String,
    /// The body when it is not UTF-8; the host publishes these bytes.
    #[serde(
        with = "barbacane_plugin_sdk::types::base64_body",
        skip_serializing_if = "Option::is_none"
    )]
    payload_base64: Option<Vec<u8>>,
    headers: BTreeMap<String, String>,
    /// Connect to the brokers over TLS.
    tls: bool,
}

/// Result from host_kafka_publish.
#[derive(Deserialize)]
struct PublishResult {
    success: bool,
    topic: String,
    #[serde(default)]
    partition: Option<i32>,
    #[serde(default)]
    offset: Option<i64>,
}

impl KafkaDispatcher {
    /// Dispatch a request by publishing to Kafka and returning 202 Accepted.
    pub fn dispatch(&mut self, req: Request) -> Response {
        let message = self.message(&req);

        // Serialize and publish
        let message_json = match serde_json::to_vec(&message) {
            Ok(json) => json,
            Err(e) => {
                return self.error_response(500, "failed to serialize message", &e.to_string())
            }
        };

        let result_len =
            unsafe { host_kafka_publish(message_json.as_ptr() as i32, message_json.len() as i32) };

        if result_len < 0 {
            return self.error_response(
                502,
                "Kafka publish failed",
                "host_kafka_publish returned error",
            );
        }

        // Read the publish result
        let mut result_buf = vec![0u8; result_len as usize];
        let bytes_read =
            unsafe { host_broker_read_result(result_buf.as_mut_ptr() as i32, result_len) };

        if bytes_read <= 0 {
            return self.error_response(
                502,
                "Kafka publish failed",
                "failed to read publish result",
            );
        }

        self.publish_response(&result_buf[..(bytes_read as usize).min(result_buf.len())])
    }

    /// The response to a publish the host reported as `result`. The cause of
    /// a failure goes to the gateway log, not to the client.
    fn publish_response(&self, result: &[u8]) -> Response {
        match serde_json::from_slice::<PublishResult>(result) {
            Ok(published) if published.success => self.accepted_response(&published),
            _ => self.error_response(
                502,
                "Kafka publish failed",
                "the broker did not accept the message",
            ),
        }
    }

    /// The message for `req`: its key, its body, and the request headers it
    /// carries. Request header names are lower-case, so configured names are
    /// matched in any case.
    fn message(&self, req: &Request) -> BrokerMessage {
        let mut msg_headers = BTreeMap::new();
        for header_name in &self.headers_from_request {
            if let Some(value) = req.headers.get(&header_name.to_ascii_lowercase()) {
                msg_headers.insert(header_name.clone(), value.clone());
            }
        }
        for name in ["x-request-id", "traceparent", "tracestate"] {
            if let Some(value) = req.headers.get(name) {
                msg_headers.insert(name.to_string(), value.clone());
            }
        }
        let (payload, payload_base64) = payload(req.body.clone());
        BrokerMessage {
            url: self.brokers.clone(),
            topic: self.topic.clone(),
            key: self.resolve_key(req),
            payload,
            payload_base64,
            headers: msg_headers,
            tls: self.tls,
        }
    }

    /// Resolve the message key from config and request.
    fn resolve_key(&self, req: &Request) -> Option<String> {
        let key_expr = self.key.as_ref()?;

        if key_expr.starts_with("$request.header.") {
            let header_name = key_expr.strip_prefix("$request.header.")?;
            req.headers.get(&header_name.to_ascii_lowercase()).cloned()
        } else if key_expr.starts_with("$request.path.") {
            let param_name = key_expr.strip_prefix("$request.path.")?;
            req.path_params.get(param_name).cloned()
        } else {
            // Literal value
            Some(key_expr.clone())
        }
    }

    /// Build the 202 Accepted response.
    fn accepted_response(&self, result: &PublishResult) -> Response {
        let mut headers = BTreeMap::new();
        headers.insert(
            "content-type".to_string(),
            vec!["application/json".to_string()],
        );

        // Add custom headers from config
        if let Some(ref ack) = self.ack_response {
            if let Some(ref custom_headers) = ack.headers {
                for (k, v) in custom_headers {
                    headers.insert(k.to_ascii_lowercase(), vec![v.clone()]);
                }
            }
        }

        // Build response body
        let body = if let Some(ref ack) = self.ack_response {
            if let Some(ref custom_body) = ack.body {
                custom_body.to_string()
            } else {
                self.default_ack_body(result)
            }
        } else {
            self.default_ack_body(result)
        };

        Response::new(202)
            .with_headers(headers)
            .with_body(body.into_bytes())
    }

    /// Build the default acknowledgment body.
    fn default_ack_body(&self, result: &PublishResult) -> String {
        if self.include_metadata {
            serde_json::json!({
                "status": "accepted",
                "topic": result.topic,
                "partition": result.partition,
                "offset": result.offset
            })
            .to_string()
        } else {
            serde_json::json!({
                "status": "accepted"
            })
            .to_string()
        }
    }

    /// Create an error response in RFC 9457 format.
    fn error_response(&self, status: u16, title: &str, detail: &str) -> Response {
        let error_type = match status {
            502 => "urn:barbacane:error:kafka-publish-failed",
            _ => "urn:barbacane:error:internal-error",
        };

        ProblemDetails::new(status, error_type, title)
            .detail(detail)
            .into_response()
    }
}

// Host function declarations
#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "barbacane")]
extern "C" {
    /// Publish a message to Kafka. Returns the result length, or -1 on error.
    fn host_kafka_publish(msg_ptr: i32, msg_len: i32) -> i32;

    /// Read the broker publish result into the provided buffer. Returns bytes read.
    fn host_broker_read_result(buf_ptr: i32, buf_len: i32) -> i32;
}

// Native stubs for testing
#[cfg(not(target_arch = "wasm32"))]
unsafe fn host_kafka_publish(_msg_ptr: i32, _msg_len: i32) -> i32 {
    -1
}

#[cfg(not(target_arch = "wasm32"))]
unsafe fn host_broker_read_result(_buf_ptr: i32, _buf_len: i32) -> i32 {
    0
}

/// The request body as a message payload: text when it is UTF-8, otherwise
/// the bytes, which the host receives as base64.
fn payload(body: Option<Vec<u8>>) -> (String, Option<Vec<u8>>) {
    match body.map(String::from_utf8) {
        None => (String::new(), None),
        Some(Ok(text)) => (text, None),
        Some(Err(not_text)) => (String::new(), Some(not_text.into_bytes())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tls` reaches the host with every message, so it connects over TLS.
    #[test]
    fn the_tls_setting_travels_with_the_message() {
        for (config, tls) in [
            (
                r#"{"brokers": "kafka:9093", "topic": "t", "tls": true}"#,
                true,
            ),
            (r#"{"brokers": "kafka:9092", "topic": "t"}"#, false),
        ] {
            let dispatcher: KafkaDispatcher = serde_json::from_str(config).expect("config");
            let message = dispatcher.message(&create_test_request());
            assert_eq!(message.tls, tls, "{config}");
            let json = serde_json::to_value(&message).expect("serializes");
            assert_eq!(json["tls"], tls, "{config}");
        }
    }

    fn create_test_request() -> Request {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());
        headers.insert("x-request-id".to_string(), "req-123".to_string());
        headers.insert("x-trace-id".to_string(), "trace-456".to_string());
        headers.insert("x-custom-header".to_string(), "custom-value".to_string());

        let mut path_params = BTreeMap::new();
        path_params.insert("id".to_string(), "user-789".to_string());

        {
            let mut req = Request::new("POST", "/api/users")
                .with_body(br#"{"name":"test"}"#.to_vec())
                .with_client_ip("127.0.0.1");
            req.headers = headers;
            req.path_params = path_params;
            req
        }
    }

    /// Request header names are lower-case; a configured name matches in any
    /// case, for the key and for the headers the message carries.
    #[test]
    fn configured_header_names_match_in_any_case() {
        let dispatcher: KafkaDispatcher = serde_json::from_value(serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "orders",
            "key": "$request.header.X-Custom-Header",
            "headers_from_request": ["X-Trace-Id"]
        }))
        .unwrap();
        let message = dispatcher.message(&create_test_request());
        assert_eq!(message.key.as_deref(), Some("custom-value"));
        assert_eq!(
            message.headers.get("X-Trace-Id").map(String::as_str),
            Some("trace-456")
        );
    }

    /// A body that is not UTF-8 goes to the host as its bytes, not as an empty
    /// text payload.
    #[test]
    fn a_body_that_is_not_text_is_sent_as_bytes() {
        let dispatcher: KafkaDispatcher = serde_json::from_value(serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "orders"
        }))
        .unwrap();
        let binary = create_test_request().with_body(vec![0xff, 0x00]);
        let json = serde_json::to_value(dispatcher.message(&binary)).unwrap();
        assert_eq!(json["payload"], "");
        assert_eq!(json["payload_base64"], "/wA=");

        let json = serde_json::to_value(dispatcher.message(&create_test_request())).unwrap();
        assert_eq!(json["payload"], r#"{"name":"test"}"#);
        assert!(json.get("payload_base64").is_none());
    }

    /// An acknowledgement header is one field, by lower-case name: a
    /// configured `Content-Type` replaces the plugin's.
    #[test]
    fn ack_headers_are_one_field_each_in_lower_case() {
        let dispatcher: KafkaDispatcher = serde_json::from_value(serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "orders",
            "ack_response": {"headers": {"Content-Type": "text/plain", "X-Ack": "1"}}
        }))
        .unwrap();
        let resp = dispatcher.accepted_response(&create_publish_result(true));
        assert_eq!(resp.header_values("content-type"), ["text/plain"]);
        assert_eq!(resp.header_values("x-ack"), ["1"]);
    }

    fn create_publish_result(success: bool) -> PublishResult {
        PublishResult {
            success,
            topic: "test-topic".to_string(),
            partition: Some(0),
            offset: Some(12345),
        }
    }

    #[test]
    fn test_resolve_key_from_header() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "key": "$request.header.x-custom-header"
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let req = create_test_request();

        let key = dispatcher.resolve_key(&req);
        assert_eq!(key, Some("custom-value".to_string()));
    }

    #[test]
    fn test_resolve_key_from_path_param() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "key": "$request.path.id"
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let req = create_test_request();

        let key = dispatcher.resolve_key(&req);
        assert_eq!(key, Some("user-789".to_string()));
    }

    #[test]
    fn test_resolve_key_literal_value() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "key": "static-key"
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let req = create_test_request();

        let key = dispatcher.resolve_key(&req);
        assert_eq!(key, Some("static-key".to_string()));
    }

    #[test]
    fn test_resolve_key_none_when_no_key_configured() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic"
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let req = create_test_request();

        let key = dispatcher.resolve_key(&req);
        assert_eq!(key, None);
    }

    #[test]
    fn test_resolve_key_none_when_header_not_found() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "key": "$request.header.nonexistent"
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let req = create_test_request();

        let key = dispatcher.resolve_key(&req);
        assert_eq!(key, None);
    }

    #[test]
    fn test_accepted_response_without_metadata() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "include_metadata": false
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let result = create_publish_result(true);

        let response = dispatcher.accepted_response(&result);
        assert_eq!(response.status, 202);
        assert_eq!(response.header("content-type"), Some("application/json"));

        let body: serde_json::Value =
            serde_json::from_slice(response.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["status"], "accepted");
        assert!(body.get("topic").is_none());
        assert!(body.get("partition").is_none());
        assert!(body.get("offset").is_none());
    }

    #[test]
    fn test_accepted_response_with_metadata() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "include_metadata": true
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let result = create_publish_result(true);

        let response = dispatcher.accepted_response(&result);
        assert_eq!(response.status, 202);

        let body: serde_json::Value =
            serde_json::from_slice(response.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["status"], "accepted");
        assert_eq!(body["topic"], "test-topic");
        assert_eq!(body["partition"], 0);
        assert_eq!(body["offset"], 12345);
    }

    #[test]
    fn test_default_ack_body_without_metadata() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "include_metadata": false
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let result = create_publish_result(true);

        let body_str = dispatcher.default_ack_body(&result);
        let body: serde_json::Value = serde_json::from_str(&body_str).unwrap();

        assert_eq!(body["status"], "accepted");
        assert!(body.get("topic").is_none());
    }

    #[test]
    fn test_default_ack_body_with_metadata() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "include_metadata": true
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let result = create_publish_result(true);

        let body_str = dispatcher.default_ack_body(&result);
        let body: serde_json::Value = serde_json::from_str(&body_str).unwrap();

        assert_eq!(body["status"], "accepted");
        assert_eq!(body["topic"], "test-topic");
        assert_eq!(body["partition"], 0);
        assert_eq!(body["offset"], 12345);
    }

    #[test]
    fn test_error_response_502() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic"
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();

        let response = dispatcher.error_response(502, "Kafka publish failed", "connection timeout");
        assert_eq!(response.status, 502);
        assert_eq!(
            response.header("content-type"),
            Some("application/problem+json")
        );

        let body: serde_json::Value =
            serde_json::from_slice(response.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["type"], "urn:barbacane:error:kafka-publish-failed");
        assert_eq!(body["title"], "Kafka publish failed");
        assert_eq!(body["status"], 502);
        assert_eq!(body["detail"], "connection timeout");
    }

    #[test]
    fn test_custom_ack_response_body() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "ack_response": {
                "body": {"message": "queued", "id": 123}
            }
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let result = create_publish_result(true);

        let response = dispatcher.accepted_response(&result);
        assert_eq!(response.status, 202);

        let body: serde_json::Value =
            serde_json::from_slice(response.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["message"], "queued");
        assert_eq!(body["id"], 123);
    }

    #[test]
    fn test_custom_ack_response_headers() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "ack_response": {
                "headers": {
                    "x-custom-response": "custom-value",
                    "x-tracking-id": "track-123"
                }
            }
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let result = create_publish_result(true);

        let response = dispatcher.accepted_response(&result);
        assert_eq!(response.header("x-custom-response"), Some("custom-value"));
        assert_eq!(response.header("x-tracking-id"), Some("track-123"));
        assert_eq!(response.header("content-type"), Some("application/json"));
    }

    #[test]
    fn test_config_deserialization_minimal() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic"
        });
        let dispatcher: Result<KafkaDispatcher, _> = serde_json::from_value(config);
        assert!(dispatcher.is_ok());

        let dispatcher = dispatcher.unwrap();
        assert_eq!(dispatcher.brokers, "kafka:9092");
        assert_eq!(dispatcher.topic, "test-topic");
        assert_eq!(dispatcher.key, None);
        assert!(!dispatcher.include_metadata);
        assert!(dispatcher.headers_from_request.is_empty());
    }

    #[test]
    fn test_config_deserialization_full() {
        let config = serde_json::json!({
            "brokers": "kafka1:9092,kafka2:9092",
            "topic": "events",
            "key": "$request.header.x-key",
            "include_metadata": true,
            "headers_from_request": ["x-correlation-id", "x-tenant-id"],
            "ack_response": {
                "body": {"status": "ok"},
                "headers": {"x-custom": "value"}
            }
        });
        let dispatcher: Result<KafkaDispatcher, _> = serde_json::from_value(config);
        assert!(dispatcher.is_ok());

        let dispatcher = dispatcher.unwrap();
        assert_eq!(dispatcher.brokers, "kafka1:9092,kafka2:9092");
        assert_eq!(dispatcher.topic, "events");
        assert_eq!(dispatcher.key, Some("$request.header.x-key".to_string()));
        assert!(dispatcher.include_metadata);
        assert_eq!(
            dispatcher.headers_from_request,
            vec!["x-correlation-id", "x-tenant-id"]
        );
    }

    #[test]
    fn test_dispatch_with_native_stub_returns_502() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic"
        });
        let mut dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let req = create_test_request();

        // Native stub returns -1, so dispatch should return 502
        let response = dispatcher.dispatch(req);
        assert_eq!(response.status, 502);
        assert_eq!(
            response.header("content-type"),
            Some("application/problem+json")
        );

        let body: serde_json::Value =
            serde_json::from_slice(response.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["type"], "urn:barbacane:error:kafka-publish-failed");
        assert_eq!(body["title"], "Kafka publish failed");
    }

    #[test]
    fn test_message_header_propagation_specified_headers() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "headers_from_request": ["x-custom-header"]
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let headers = dispatcher.message(&create_test_request()).headers;
        assert_eq!(
            headers.get("x-custom-header").map(String::as_str),
            Some("custom-value")
        );
        assert!(
            !headers.contains_key("x-trace-id"),
            "an unlisted header stays out: {headers:?}"
        );
    }

    /// A message carries the request id and the trace context the gateway
    /// gives the plugin (`traceparent`, `tracestate`), so consumers join the
    /// request's trace.
    #[test]
    fn a_message_carries_the_request_id_and_the_trace_context() {
        let dispatcher: KafkaDispatcher = serde_json::from_value(serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
        }))
        .unwrap();
        let mut req = create_test_request();
        let traceparent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        req.headers
            .insert("traceparent".to_string(), traceparent.to_string());
        req.headers
            .insert("tracestate".to_string(), "vendor=1".to_string());

        let headers = dispatcher.message(&req).headers;
        assert_eq!(
            headers.get("x-request-id").map(String::as_str),
            Some("req-123")
        );
        assert_eq!(
            headers.get("traceparent").map(String::as_str),
            Some(traceparent)
        );
        assert_eq!(
            headers.get("tracestate").map(String::as_str),
            Some("vendor=1")
        );
    }

    #[test]
    fn test_message_header_propagation_missing_header() {
        let config = serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "test-topic",
            "headers_from_request": ["x-nonexistent-header"]
        });
        let dispatcher: KafkaDispatcher = serde_json::from_value(config).unwrap();
        let headers = dispatcher.message(&create_test_request()).headers;
        assert!(
            !headers.contains_key("x-nonexistent-header"),
            "a listed header the request lacks is left out: {headers:?}"
        );
        assert_eq!(
            headers.get("x-request-id").map(String::as_str),
            Some("req-123")
        );
    }

    #[test]
    fn an_unexpected_failure_is_an_internal_error() {
        let dispatcher: KafkaDispatcher =
            serde_json::from_str(r#"{"brokers": "kafka:9092", "topic": "test-topic"}"#)
                .expect("config");
        let response = dispatcher.error_response(500, "Internal Server Error", "unexpected");
        assert_eq!(response.status, 500);
        let body: serde_json::Value =
            serde_json::from_slice(response.body.as_ref().expect("body")).expect("problem+json");
        assert_eq!(body["type"], "urn:barbacane:error:internal-error");
    }

    /// A failed publish answers 502 without the host's error text, which can
    /// name brokers and the egress policy; the gateway logs it.
    #[test]
    fn a_failed_publish_does_not_reveal_its_cause() {
        let dispatcher: KafkaDispatcher = serde_json::from_value(serde_json::json!({
            "brokers": "kafka:9092",
            "topic": "orders"
        }))
        .unwrap();
        let failure = serde_json::json!({
            "success": false,
            "error": "broker target blocked by SSRF policy: 10.0.0.7:9092",
            "topic": "orders"
        });
        for result in [
            serde_json::to_vec(&failure).unwrap(),
            br#"{"success": "10.0.0.7:9092"}"#.to_vec(),
        ] {
            let response = dispatcher.publish_response(&result);
            assert_eq!(response.status, 502);
            let body = String::from_utf8_lossy(response.body.as_deref().unwrap_or_default());
            assert!(!body.contains("10.0.0.7"), "{body}");
        }
    }
}
