//! HTTP logging middleware plugin for Barbacane API gateway.
//!
//! Captures request/response data and sends structured JSON log entries
//! to a configurable HTTP endpoint. Useful for centralized logging
//! with services like Datadog, Splunk, or custom log aggregators.
//!
//! Note: The outbound HTTP call is synchronous. For high-throughput
//! production use, prefer Kafka or NATS dispatchers for log shipping.

use barbacane_plugin_sdk::context;
use barbacane_plugin_sdk::http;
#[cfg(target_arch = "wasm32")]
use barbacane_plugin_sdk::log::log as log_message;
use barbacane_plugin_sdk::log::Level;
use barbacane_plugin_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// HTTP logging middleware configuration.
#[barbacane_middleware]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpLog {
    /// URL to send log entries to.
    endpoint: String,

    /// HTTP method for sending logs (POST or PUT).
    #[serde(default = "default_method")]
    method: String,

    /// Timeout in milliseconds for the log HTTP call.
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u64,

    /// Content-Type header for the log request.
    #[serde(default = "default_content_type")]
    content_type: String,

    /// Include request and response headers in the log entry.
    #[serde(default)]
    include_headers: bool,

    /// Headers logged as `[REDACTED]`, matched without case, besides
    /// [`ALWAYS_REDACTED`] and those whose name marks a credential.
    #[serde(default)]
    redact_headers: Vec<String>,

    /// Query parameters whose value is logged as `[REDACTED]`, matched without
    /// case, besides those whose name marks a credential.
    #[serde(default)]
    redact_query_params: Vec<String>,

    /// Include request and response body size in the log entry.
    #[serde(default)]
    include_body: bool,

    /// Static custom fields to include in every log entry.
    #[serde(default)]
    custom_fields: BTreeMap<String, String>,
}

fn default_method() -> String {
    "POST".to_string()
}

fn default_timeout_ms() -> u64 {
    2000
}

/// Headers that carry credentials whatever their name says: always logged
/// as `[REDACTED]`, whatever `redact_headers` lists.
const ALWAYS_REDACTED: [&str; 5] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
];

/// Value logged in place of a redacted header or query parameter.
const REDACTED: &str = "[REDACTED]";

/// Name fragments that mark a header or query parameter as carrying a
/// credential (`x-api-key`, `api_key`, `access_token`): its value is always
/// logged as `[REDACTED]`. The gateway's own `x-auth-*` identity headers are
/// not credentials.
const CREDENTIAL_FRAGMENTS: [&str; 5] = ["key", "token", "secret", "password", "signature"];

fn names_a_credential(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    !name.starts_with("x-auth-") && CREDENTIAL_FRAGMENTS.iter().any(|f| name.contains(f))
}

/// `%XX` and `+` decoded, so `api%5Fkey` is matched as `api_key`.
fn decoded_name(name: &str) -> String {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(high), Some(low)) => {
                    out.push(high << 4 | low);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn default_content_type() -> String {
    "application/json".to_string()
}

/// Structured log entry sent to the HTTP endpoint.
#[derive(Serialize)]
struct LogEntry {
    timestamp_ms: u64,
    duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    correlation_id: Option<String>,
    request: RequestLog,
    response: ResponseLog,
    #[serde(flatten)]
    custom_fields: BTreeMap<String, String>,
}

/// Request portion of the log entry.
#[derive(Serialize)]
struct RequestLog {
    method: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<String>,
    client_ip: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    headers: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body_size: Option<usize>,
}

/// Response portion of the log entry.
#[derive(Serialize)]
struct ResponseLog {
    status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    headers: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body_size: Option<usize>,
}

/// Mirror of [`barbacane_plugin_sdk::http::HttpRequest`] used only by the native
/// test mock to deserialize the request bytes captured by `host::http_call`.
/// The SDK's own `HttpRequest` is `Serialize`-only, so tests keep this local
/// `Deserialize` copy.
#[cfg(test)]
#[derive(Deserialize)]
struct HttpRequest {
    method: String,
    url: String,
    headers: BTreeMap<String, String>,
    timeout_ms: Option<u64>,
}

impl HttpLog {
    /// Capture request metadata for the response phase.
    pub fn on_request(&mut self, req: Request) -> Action<Request> {
        // Record the start: the wall clock for the entry's timestamp, the
        // monotonic clock for its duration.
        context::set("http_log_started_at_ms", &host::unix_time_ms().to_string());
        let start_ms = host_time_now_ms();
        context::set("http_log_start_ms", &start_ms.to_string());

        // Store request metadata in context
        context::set("http_log_method", &req.method);
        context::set("http_log_path", &req.path);
        context::set("http_log_client_ip", &req.client_ip);

        if let Some(query) = &req.query {
            context::set("http_log_query", &self.logged_query(query));
        }

        if self.include_headers {
            let headers: BTreeMap<&String, &str> = req
                .headers
                .iter()
                .map(|(name, value)| (name, self.logged_value(name, value)))
                .collect();
            if let Ok(headers_json) = serde_json::to_string(&headers) {
                context::set("http_log_req_headers", &headers_json);
            }
        }

        if self.include_body {
            if let Some(body) = &req.body {
                context::set("http_log_req_body_size", &body.len().to_string());
            }
        }

        Action::Continue(req)
    }

    /// Build and send the log entry.
    pub fn on_response(&mut self, resp: Response) -> Response {
        // Calculate duration
        let start_ms = context::get("http_log_start_ms")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let end_ms = host_time_now_ms();
        let duration_ms = end_ms.saturating_sub(start_ms);

        // Retrieve correlation ID if available (set by correlation-id middleware)
        let correlation_id = context::get("correlation-id");

        // Build request portion from context
        let request_headers = if self.include_headers {
            context::get("http_log_req_headers").and_then(|h| serde_json::from_str(&h).ok())
        } else {
            None
        };

        let req_body_size = if self.include_body {
            context::get("http_log_req_body_size").and_then(|s| s.parse::<usize>().ok())
        } else {
            None
        };

        let started_at_ms = context::get("http_log_started_at_ms")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);

        let log_entry = LogEntry {
            timestamp_ms: started_at_ms,
            duration_ms,
            correlation_id,
            request: RequestLog {
                method: context::get("http_log_method").unwrap_or_default(),
                path: context::get("http_log_path").unwrap_or_default(),
                query: context::get("http_log_query"),
                client_ip: context::get("http_log_client_ip").unwrap_or_default(),
                headers: request_headers,
                body_size: req_body_size,
            },
            response: ResponseLog {
                status: resp.status,
                headers: self.include_headers.then(|| {
                    // A repeated field's values, combined as RFC 9110 5.3 allows.
                    resp.headers
                        .iter()
                        .map(|(name, values)| {
                            let value = values.join(", ");
                            (name.clone(), self.logged_value(name, &value).to_string())
                        })
                        .collect()
                }),
                body_size: if self.include_body {
                    resp.body.as_ref().map(|b| b.len())
                } else {
                    None
                },
            },
            custom_fields: self.custom_fields.clone(),
        };

        // Serialize and send (best-effort, never affects the response)
        if let Ok(payload) = serde_json::to_string(&log_entry) {
            self.send_log(&payload);
        }

        resp
    }

    /// The value logged for a header: its own, or `[REDACTED]`.
    fn logged_value<'a>(&self, name: &str, value: &'a str) -> &'a str {
        if names_a_credential(name)
            || ALWAYS_REDACTED
                .iter()
                .any(|redacted| redacted.eq_ignore_ascii_case(name))
            || self
                .redact_headers
                .iter()
                .any(|redacted| redacted.eq_ignore_ascii_case(name))
        {
            REDACTED
        } else {
            value
        }
    }

    /// The query with the values of credential parameters redacted.
    fn logged_query(&self, query: &str) -> String {
        query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((name, _)) => {
                    let decoded = decoded_name(name);
                    if names_a_credential(&decoded)
                        || self
                            .redact_query_params
                            .iter()
                            .any(|redacted| redacted.eq_ignore_ascii_case(&decoded))
                    {
                        format!("{name}={REDACTED}")
                    } else {
                        pair.to_string()
                    }
                }
                None => pair.to_string(),
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    /// Send the log entry to the configured endpoint.
    fn send_log(&self, payload: &str) {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), self.content_type.clone());

        let mut request = http::HttpRequest::new(self.method.clone(), self.endpoint.clone())
            .timeout_ms(self.timeout_ms);
        request.headers = headers;

        // Best-effort: the payload travels via the side-channel inside
        // `http::call`; a failure is logged but never affects the response.
        // The host answers a connection failure or a timeout with 502 or 504.
        match host::http_call(&request, Some(payload.as_bytes())) {
            Ok(status) if (200..300).contains(&status) => {}
            Ok(status) => log_message(
                Level::Warn,
                &format!("http-log: log entry not delivered: the endpoint answered {status}"),
            ),
            Err(()) => log_message(Level::Warn, "http-log: log entry not delivered"),
        }
    }
}

// ==================== Host function declarations ====================
//
// WASM implementations call real host functions via FFI.
// Native implementations (for unit testing) use thread-local mock state.

#[cfg(target_arch = "wasm32")]
mod host {
    /// Get current time in milliseconds.
    pub fn time_now_ms() -> u64 {
        barbacane_plugin_sdk::clock::now_ms()
    }

    /// Milliseconds since the Unix epoch.
    pub fn unix_time_ms() -> u64 {
        barbacane_plugin_sdk::clock::unix_time_ms()
    }

    /// Send the log entry through the shared SDK HTTP helper, returning the
    /// status the endpoint (or the host, for a failed call) answered.
    pub fn http_call(
        request: &barbacane_plugin_sdk::http::HttpRequest,
        body: Option<&[u8]>,
    ) -> Result<u16, ()> {
        barbacane_plugin_sdk::http::call(request, body)
            .map(|response| response.status)
            .map_err(|_| ())
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod host {
    use std::cell::RefCell;

    thread_local! {
        static TIME_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static UNIX_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static STATUS: std::cell::Cell<u16> = const { std::cell::Cell::new(200) };
        static HTTP_CALLS: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
        static HTTP_BODIES: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
        static LOG_MESSAGES: RefCell<Vec<(i32, String)>> = const { RefCell::new(Vec::new()) };
    }

    pub fn time_now_ms() -> u64 {
        TIME_MS.with(|t| t.get())
    }

    pub fn unix_time_ms() -> u64 {
        UNIX_MS.with(|t| t.get())
    }

    pub fn log_message(level: barbacane_plugin_sdk::log::Level, msg: &str) {
        LOG_MESSAGES.with(|logs| logs.borrow_mut().push((level as i32, msg.to_string())));
    }

    #[cfg(test)]
    pub fn context_get(key: &str) -> Option<String> {
        super::context::get(key)
    }

    /// Mock HTTP call: serializes and records the request, returns Ok. Mirrors
    /// the shared SDK helper's signature so the production code path is identical
    /// on native and wasm.
    pub fn http_call(
        request: &barbacane_plugin_sdk::http::HttpRequest,
        body: Option<&[u8]>,
    ) -> Result<u16, ()> {
        let json = serde_json::to_vec(request).unwrap_or_default();
        HTTP_CALLS.with(|calls| calls.borrow_mut().push(json));
        HTTP_BODIES.with(|bodies| bodies.borrow_mut().push(body.unwrap_or_default().to_vec()));
        Ok(STATUS.with(|s| s.get()))
    }

    // ==================== Test helpers ====================

    #[cfg(test)]
    pub fn set_mock_time(ms: u64) {
        TIME_MS.with(|t| t.set(ms));
    }

    #[cfg(test)]
    pub fn set_mock_unix_time(ms: u64) {
        UNIX_MS.with(|t| t.set(ms));
    }

    #[cfg(test)]
    pub fn set_endpoint_status(status: u16) {
        STATUS.with(|s| s.set(status));
    }

    #[cfg(test)]
    pub fn reset_mock_state() {
        super::context::clear();
        TIME_MS.with(|t| t.set(0));
        UNIX_MS.with(|t| t.set(0));
        STATUS.with(|s| s.set(200));
        HTTP_CALLS.with(|calls| calls.borrow_mut().clear());
        HTTP_BODIES.with(|bodies| bodies.borrow_mut().clear());
        LOG_MESSAGES.with(|logs| logs.borrow_mut().clear());
    }

    #[cfg(test)]
    pub fn get_http_bodies() -> Vec<Vec<u8>> {
        HTTP_BODIES.with(|bodies| bodies.borrow().clone())
    }

    #[cfg(test)]
    pub fn get_http_calls() -> Vec<Vec<u8>> {
        HTTP_CALLS.with(|calls| calls.borrow().clone())
    }

    #[cfg(test)]
    pub fn get_log_messages() -> Vec<(i32, String)> {
        LOG_MESSAGES.with(|logs| logs.borrow().clone())
    }
}

// Re-export host functions at crate level for use in impl methods.
fn host_time_now_ms() -> u64 {
    host::time_now_ms()
}
#[cfg(not(target_arch = "wasm32"))]
fn log_message(level: Level, msg: &str) {
    host::log_message(level, msg);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration with a key the plugin does not know is refused at init
    /// rather than ignored in part.
    #[test]
    fn an_unknown_configuration_key_is_refused() {
        let err = serde_json::from_str::<HttpLog>(
            r#"{"endpoint": "http://logs.example/ingest", "nope": 1}"#,
        )
        .err()
        .expect("unknown key");
        assert!(err.to_string().contains("nope"), "{err}");
    }

    /// A configuration the schema refuses is refused at init too.
    #[test]
    fn an_invalid_configuration_is_refused() {
        assert!(serde_json::from_str::<HttpLog>(r#"{"method": "POST"}"#).is_err());
    }

    fn test_plugin() -> HttpLog {
        HttpLog {
            endpoint: "http://localhost:9999/logs".to_string(),
            method: default_method(),
            timeout_ms: default_timeout_ms(),
            content_type: default_content_type(),
            include_headers: false,
            redact_headers: Vec::new(),
            redact_query_params: Vec::new(),
            include_body: false,
            custom_fields: BTreeMap::new(),
        }
    }

    fn test_request() -> Request {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());
        Request::new("POST", "/users")
            .with_query("page=1")
            .with_body(br#"{"name":"alice"}"#.to_vec())
            .with_client_ip("10.0.0.1")
            .with_headers(headers)
    }

    fn test_response() -> Response {
        Response::new(201)
            .with_header("content-type", "application/json")
            .with_body(br#"{"id":42}"#.to_vec())
    }

    // ==================== Config deserialization ====================

    #[test]
    fn config_defaults() {
        let json = r#"{"endpoint":"http://example.com/logs"}"#;
        let config: HttpLog = serde_json::from_str(json).unwrap();
        assert_eq!(config.method, "POST");
        assert_eq!(config.timeout_ms, 2000);
        assert_eq!(config.content_type, "application/json");
        assert!(!config.include_headers);
        assert!(!config.include_body);
        assert!(config.custom_fields.is_empty());
    }

    #[test]
    fn config_full() {
        let json = r#"{
            "endpoint": "http://logs.example.com",
            "method": "PUT",
            "timeout_ms": 5000,
            "content_type": "application/x-ndjson",
            "include_headers": true,
            "include_body": true,
            "custom_fields": {"env": "prod", "service": "api"}
        }"#;
        let config: HttpLog = serde_json::from_str(json).unwrap();
        assert_eq!(config.method, "PUT");
        assert_eq!(config.timeout_ms, 5000);
        assert!(config.include_headers);
        assert!(config.include_body);
        assert_eq!(config.custom_fields.len(), 2);
        assert_eq!(config.custom_fields["env"], "prod");
    }

    // ==================== LogEntry serialization ====================

    #[test]
    fn log_entry_minimal_serialization() {
        let entry = LogEntry {
            timestamp_ms: 1000,
            duration_ms: 50,
            correlation_id: None,
            request: RequestLog {
                method: "GET".to_string(),
                path: "/health".to_string(),
                query: None,
                client_ip: "127.0.0.1".to_string(),
                headers: None,
                body_size: None,
            },
            response: ResponseLog {
                status: 200,
                headers: None,
                body_size: None,
            },
            custom_fields: BTreeMap::new(),
        };

        let json: serde_json::Value = serde_json::to_value(&entry).unwrap();
        assert_eq!(json["timestamp_ms"], 1000);
        assert_eq!(json["duration_ms"], 50);
        assert!(json.get("correlation_id").is_none());
        assert_eq!(json["request"]["method"], "GET");
        assert_eq!(json["response"]["status"], 200);
        assert!(json["request"].get("headers").is_none());
        assert!(json["request"].get("body_size").is_none());
    }

    #[test]
    fn log_entry_with_optional_fields() {
        let mut req_headers = BTreeMap::new();
        req_headers.insert("accept".to_string(), "application/json".to_string());

        let mut custom = BTreeMap::new();
        custom.insert("env".to_string(), "staging".to_string());

        let entry = LogEntry {
            timestamp_ms: 2000,
            duration_ms: 120,
            correlation_id: Some("abc-123".to_string()),
            request: RequestLog {
                method: "POST".to_string(),
                path: "/users".to_string(),
                query: Some("verbose=true".to_string()),
                client_ip: "10.0.0.1".to_string(),
                headers: Some(req_headers),
                body_size: Some(256),
            },
            response: ResponseLog {
                status: 201,
                headers: None,
                body_size: Some(64),
            },
            custom_fields: custom,
        };

        let json: serde_json::Value = serde_json::to_value(&entry).unwrap();
        assert_eq!(json["correlation_id"], "abc-123");
        assert_eq!(json["request"]["query"], "verbose=true");
        assert_eq!(json["request"]["headers"]["accept"], "application/json");
        assert_eq!(json["request"]["body_size"], 256);
        assert_eq!(json["response"]["body_size"], 64);
        // custom_fields are flattened
        assert_eq!(json["env"], "staging");
    }

    // ==================== on_request context capture ====================

    #[test]
    fn on_request_captures_metadata_in_context() {
        host::reset_mock_state();
        host::set_mock_time(5000);

        let mut plugin = test_plugin();
        let req = test_request();
        let result = plugin.on_request(req);

        assert!(matches!(result, Action::Continue(_)));
        assert_eq!(host::context_get("http_log_start_ms").unwrap(), "5000");
        assert_eq!(host::context_get("http_log_method").unwrap(), "POST");
        assert_eq!(host::context_get("http_log_path").unwrap(), "/users");
        assert_eq!(host::context_get("http_log_client_ip").unwrap(), "10.0.0.1");
        assert_eq!(host::context_get("http_log_query").unwrap(), "page=1");
    }

    #[test]
    fn on_request_skips_headers_when_disabled() {
        host::reset_mock_state();

        let mut plugin = test_plugin();
        plugin.include_headers = false;
        plugin.on_request(test_request());

        assert!(host::context_get("http_log_req_headers").is_none());
    }

    #[test]
    fn on_request_captures_headers_when_enabled() {
        host::reset_mock_state();

        let mut plugin = test_plugin();
        plugin.include_headers = true;
        plugin.on_request(test_request());

        let headers_json = host::context_get("http_log_req_headers").unwrap();
        let headers: BTreeMap<String, String> = serde_json::from_str(&headers_json).unwrap();
        assert_eq!(headers["content-type"], "application/json");
    }

    #[test]
    fn on_request_captures_body_size_when_enabled() {
        host::reset_mock_state();

        let mut plugin = test_plugin();
        plugin.include_body = true;
        plugin.on_request(test_request());

        let size = host::context_get("http_log_req_body_size").unwrap();
        assert_eq!(size, "16"); // r#"{"name":"alice"}"# is 16 bytes
    }

    // ==================== on_response log sending ====================

    #[test]
    fn on_response_sends_log_entry() {
        host::reset_mock_state();
        host::set_mock_time(1000);

        let mut plugin = test_plugin();
        plugin.on_request(test_request());

        // Advance mock time to simulate processing
        host::set_mock_time(1050);
        plugin.on_response(test_response());

        let calls = host::get_http_calls();
        assert_eq!(calls.len(), 1);

        // Verify the HTTP request metadata sent to the log endpoint
        let http_req: HttpRequest = serde_json::from_slice(&calls[0]).unwrap();
        assert_eq!(http_req.method, "POST");
        assert_eq!(http_req.url, "http://localhost:9999/logs");
        assert_eq!(http_req.timeout_ms, Some(2000));

        // Body payload is sent via set_http_request_body side-channel (no-op in
        // native stubs); log entry structure is verified by log_entry_* tests.
    }

    /// `timestamp_ms` is Unix time at the request's start; `duration_ms` is
    /// measured on the monotonic clock.
    #[test]
    fn the_entry_is_stamped_with_unix_time() {
        host::reset_mock_state();
        host::set_mock_unix_time(1_764_000_000_123);
        host::set_mock_time(1000);
        let mut plugin = test_plugin();
        plugin.on_request(test_request());
        host::set_mock_unix_time(1_764_000_000_173);
        host::set_mock_time(1050);
        plugin.on_response(test_response());

        let entry: serde_json::Value =
            serde_json::from_slice(&host::get_http_bodies()[0]).expect("a JSON entry");
        assert_eq!(entry["timestamp_ms"], 1_764_000_000_123u64);
        assert_eq!(entry["duration_ms"], 50);
    }

    /// Credential headers are logged as `[REDACTED]` whatever `redact_headers`
    /// lists; the headers it lists are redacted too.
    #[test]
    fn credential_headers_are_redacted() {
        let entry_of = |plugin: &mut HttpLog| {
            host::reset_mock_state();
            let mut req = test_request();
            req.headers
                .insert("authorization".into(), "Bearer t".into());
            req.headers.insert("x-api-key".into(), "sk".into());
            req.headers.insert("x-session".into(), "s1".into());
            plugin.on_request(req);
            plugin.on_response(test_response().with_header("Set-Cookie", "sid=1"));
            let entry: serde_json::Value =
                serde_json::from_slice(&host::get_http_bodies()[0]).expect("a JSON entry");
            entry
        };

        let mut plugin = test_plugin();
        plugin.include_headers = true;
        let entry = entry_of(&mut plugin);
        assert_eq!(entry["request"]["headers"]["authorization"], REDACTED);
        assert_eq!(entry["request"]["headers"]["x-api-key"], REDACTED);
        assert_eq!(
            entry["request"]["headers"]["content-type"],
            "application/json"
        );
        assert_eq!(entry["response"]["headers"]["set-cookie"], REDACTED);

        assert_eq!(entry["request"]["headers"]["x-session"], "s1");

        // Listing a header adds it; the credential headers stay redacted.
        plugin.redact_headers = vec!["X-Session".to_string()];
        let entry = entry_of(&mut plugin);
        assert_eq!(entry["request"]["headers"]["x-session"], REDACTED);
        assert_eq!(entry["request"]["headers"]["authorization"], REDACTED);
        assert_eq!(entry["request"]["headers"]["x-api-key"], REDACTED);
        assert_eq!(entry["response"]["headers"]["set-cookie"], REDACTED);
    }

    /// A header or query parameter whose name marks a credential is redacted,
    /// whatever the header names an auth plugin reads it from.
    #[test]
    fn a_credential_named_header_or_query_parameter_is_redacted() {
        host::reset_mock_state();
        let mut plugin = test_plugin();
        plugin.include_headers = true;
        plugin.redact_query_params = vec!["k".to_string()];
        let mut req =
            test_request().with_query("page=1&api_key=sk1&API%5FKEY=sk2&access_token=t&k=sk3&flag");
        req.headers.insert("x-pentest-key".into(), "sk4".into());
        req.headers.insert("x-session-token".into(), "t2".into());
        req.headers.insert("x-auth-consumer".into(), "alice".into());
        plugin.on_request(req);
        plugin.on_response(test_response());
        let body = String::from_utf8(host::get_http_bodies()[0].clone()).expect("UTF-8");
        for secret in ["sk1", "sk2", "sk3", "sk4", "\"t\"", "t2"] {
            assert!(!body.contains(secret), "{secret} logged: {body}");
        }
        let entry: serde_json::Value = serde_json::from_str(&body).expect("a JSON entry");
        assert_eq!(
            entry["request"]["query"],
            "page=1&api_key=[REDACTED]&API%5FKEY=[REDACTED]&access_token=[REDACTED]&k=[REDACTED]&flag"
        );
        assert_eq!(entry["request"]["headers"]["x-auth-consumer"], "alice");
    }

    /// The host answers a failed call with a status: an entry the endpoint
    /// did not accept is a warning, one it accepted is not.
    #[test]
    fn an_undelivered_entry_is_a_warning() {
        for (status, warned) in [(502, true), (504, true), (500, true), (204, false)] {
            host::reset_mock_state();
            host::set_endpoint_status(status);
            let mut plugin = test_plugin();
            plugin.on_request(test_request());
            plugin.on_response(test_response());
            let warnings: Vec<_> = host::get_log_messages()
                .into_iter()
                .filter(|(level, msg)| {
                    *level == Level::Warn as i32 && msg.contains("not delivered")
                })
                .collect();
            assert_eq!(!warnings.is_empty(), warned, "{status}: {warnings:?}");
        }
    }

    #[test]
    fn on_response_includes_custom_fields() {
        host::reset_mock_state();

        let mut plugin = test_plugin();
        plugin
            .custom_fields
            .insert("service".to_string(), "my-api".to_string());

        plugin.on_request(test_request());
        plugin.on_response(test_response());

        // The log entry is the call's body, sent through the side channel.
        let bodies = host::get_http_bodies();
        assert_eq!(bodies.len(), 1);
        let entry: serde_json::Value = serde_json::from_slice(&bodies[0]).expect("a JSON entry");
        assert_eq!(entry["service"], "my-api", "{entry}");
    }

    #[test]
    fn on_response_never_modifies_response() {
        host::reset_mock_state();

        let mut plugin = test_plugin();
        plugin.on_request(test_request());

        let resp = test_response();
        let returned = plugin.on_response(resp.clone());

        assert_eq!(returned.status, resp.status);
        assert_eq!(returned.headers, resp.headers);
        assert_eq!(returned.body, resp.body);
    }

    // ==================== HttpRequest serialization ====================

    #[test]
    fn http_request_uses_configured_method_and_content_type() {
        host::reset_mock_state();

        let mut plugin = test_plugin();
        plugin.method = "PUT".to_string();
        plugin.content_type = "application/x-ndjson".to_string();

        plugin.on_request(test_request());
        plugin.on_response(test_response());

        let calls = host::get_http_calls();
        let http_req: HttpRequest = serde_json::from_slice(&calls[0]).unwrap();
        assert_eq!(http_req.method, "PUT");
        assert_eq!(http_req.headers["content-type"], "application/x-ndjson");
    }
}
