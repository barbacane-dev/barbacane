//! AWS S3 / S3-compatible object storage dispatcher plugin for Barbacane API gateway.
//!
//! Proxies requests to S3 (or any S3-compatible endpoint such as MinIO / Ceph)
//! with AWS Signature Version 4 signing.
//!
//! # Supported URL styles
//! - **Virtual-hosted** (default): `{bucket}.s3.{region}.amazonaws.com/{key}`
//! - **Path-style**: `s3.{region}.amazonaws.com/{bucket}/{key}`
//! - **Custom endpoint** (always path-style): `{endpoint}/{bucket}/{key}`
//!
//! # Binary response bodies
//! The plugin SDK's `Response` type uses `Option<Vec<u8>>`, so binary
//! objects (images, PDFs, etc.) are passed through without data loss.

use barbacane_plugin_sdk::http::{HttpError, HttpRequest, HttpResponse, TlsSettings};
use barbacane_plugin_sdk::prelude::*;
use barbacane_sigv4 as sigv4;
use serde::Deserialize;
use std::collections::BTreeMap;

/// S3 dispatcher configuration.
#[barbacane_dispatcher]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3Dispatcher {
    // ── AWS credentials ────────────────────────────────────────────────────
    /// AWS access key ID.
    access_key_id: String,

    /// AWS secret access key.
    secret_access_key: String,

    /// Session token of temporary credentials, resolved once at load: it is
    /// not refreshed.
    #[serde(default)]
    session_token: Option<String>,

    // ── AWS / endpoint config ──────────────────────────────────────────────
    /// AWS region (e.g. `us-east-1`).
    region: String,

    /// Custom S3-compatible endpoint (e.g. `https://minio.internal:9000`).
    /// When set, path-style URLs are always used.
    #[serde(default)]
    endpoint: Option<String>,

    /// Use path-style URLs (`s3.{region}.amazonaws.com/{bucket}/{key}`)
    /// instead of virtual-hosted style.
    /// Custom endpoints always use path-style regardless of this flag.
    #[serde(default)]
    force_path_style: bool,

    // ── Bucket / key resolution ────────────────────────────────────────────
    /// Hard-coded bucket name.
    /// When set, `bucket_param` is ignored.
    /// Use for single-bucket routes such as `/assets/{key+}`.
    #[serde(default)]
    bucket: Option<String>,

    /// Name of the path parameter that holds the bucket (default: `"bucket"`).
    #[serde(default = "default_bucket_param")]
    bucket_param: String,

    /// Name of the path parameter that holds the object key (default: `"key"`).
    /// For multi-segment keys use a wildcard parameter (`{key+}` in the route).
    #[serde(default = "default_key_param")]
    key_param: String,

    // ── SPA fallback ──────────────────────────────────────────────────────
    /// Fallback object key for SPA routing.
    /// When set, a 403 or 404 on a GET or HEAD request triggers a second S3
    /// fetch with this key.
    #[serde(default)]
    fallback_key: Option<String>,

    // ── Request options ────────────────────────────────────────────────────
    /// Query parameters forwarded to S3, by name as the client writes them;
    /// they are signed with the gateway's credentials. Other parameters are
    /// dropped (default: none).
    #[serde(default)]
    query_params: Vec<String>,

    /// Request timeout in seconds (default: 30).
    #[serde(default = "default_timeout")]
    timeout: f64,

    /// TLS settings: a client certificate for mutual TLS, a CA for the endpoint.
    #[serde(default)]
    tls: Option<TlsSettings>,
}

/// Whether `name` is a valid S3 bucket name: 3 to 63 characters among
/// lowercase letters, digits, `.` and `-`, starting and ending with a letter or
/// a digit, without `..`, and not written as an IPv4 address. The name becomes
/// part of the host in virtual-hosted style.
fn valid_bucket_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (3..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && !name.contains("..")
        && name.parse::<std::net::Ipv4Addr>().is_err()
}

fn default_bucket_param() -> String {
    "bucket".to_string()
}

fn default_key_param() -> String {
    "key".to_string()
}

fn default_timeout() -> f64 {
    30.0
}

impl S3Dispatcher {
    /// Build a signed S3 `HttpRequest` without performing any I/O.
    ///
    /// All inputs are passed explicitly (including `unix_secs`) so this function
    /// is pure and testable — callers can verify the URL, Host header, and signed
    /// headers without going through `host_http_call`.
    #[allow(clippy::too_many_arguments)] // all args are distinct; a wrapper struct adds boilerplate with no clarity gain
    fn build_s3_request(
        &self,
        bucket: &str,
        key: &str,
        method: &str,
        query: Option<&str>,
        body: Option<&[u8]>,
        incoming_headers: &BTreeMap<String, String>,
        unix_secs: u64,
    ) -> HttpRequest {
        let (datetime, date) = sigv4::format_datetime(unix_secs);

        // ── Body hash ──────────────────────────────────────────────────────
        // Hashed by the host: in WASM a large body would exhaust the call's
        // fuel. The canonical request stays small and is hashed by sigv4.
        let body_bytes = body.unwrap_or(&[]);
        let body_sha256 = barbacane_plugin_sdk::hash::sha256_hex(body_bytes);

        // ── URL style + Host ───────────────────────────────────────────────
        let use_path_style = self.force_path_style || self.endpoint.is_some();

        let (host, s3_path, origin) = if use_path_style {
            match &self.endpoint {
                Some(ep) => {
                    // The endpoint's path prefix comes before the bucket's
                    // path, signed and sent alike.
                    let (host, prefix, origin) = endpoint_parts(ep);
                    let path = format!("{prefix}/{bucket}/{key}");
                    (host, path, origin)
                }
                None => {
                    let host = format!("s3.{}.amazonaws.com", self.region);
                    let path = format!("/{}/{}", bucket, key);
                    let origin = format!("https://s3.{}.amazonaws.com", self.region);
                    (host, path, origin)
                }
            }
        } else {
            // Virtual-hosted style
            let host = format!("{}.s3.{}.amazonaws.com", bucket, self.region);
            let path = format!("/{}", key);
            let origin = format!("https://{}", host);
            (host, path, origin)
        };

        // The URL carries the path exactly as it is signed: percent-encoded, so
        // a `?`, `#` or `%` in a key stays part of the key.
        let canonical_uri_str = sigv4::canonical_uri(&s3_path);
        let base_url = format!("{}{}", origin, canonical_uri_str);

        // Canonicalize the query ONCE and use the same form for both signing and
        // the outbound URL ("sign exactly what you send"). Sending the raw query
        // while signing the canonical form breaks the signature whenever the
        // incoming query is already percent-encoded.
        let canonical_query_str = sigv4::canonical_query(query);
        let full_url = if canonical_query_str.is_empty() {
            base_url
        } else {
            format!("{}?{}", base_url, canonical_query_str)
        };

        // ── Build headers to sign ──────────────────────────────────────────
        // Keys must be lowercase; BTreeMap ensures sorted order for SigV4.
        let mut headers_to_sign = BTreeMap::new();
        headers_to_sign.insert("host".to_string(), host.clone());
        headers_to_sign.insert("x-amz-content-sha256".to_string(), body_sha256.clone());
        headers_to_sign.insert("x-amz-date".to_string(), datetime.clone());
        if let Some(token) = &self.session_token {
            headers_to_sign.insert("x-amz-security-token".to_string(), token.clone());
        }
        let forwarded = forwarded_headers(method, incoming_headers);
        headers_to_sign.extend(forwarded.clone());

        // ── Sign ───────────────────────────────────────────────────────────
        let creds = sigv4::Credentials {
            access_key_id: self.access_key_id.clone(),
            secret_access_key: self.secret_access_key.clone(),
            session_token: self.session_token.clone(),
        };
        let signing_config = sigv4::SigningConfig {
            region: &self.region,
            service: "s3",
        };
        let signing_input = sigv4::SigningInput {
            method,
            canonical_uri: &canonical_uri_str,
            canonical_query: &canonical_query_str,
            headers_to_sign: &headers_to_sign,
            body_sha256: &body_sha256,
            datetime: &datetime,
            date: &date,
        };
        let signed = sigv4::sign(&signing_input, &creds, &signing_config);

        // ── Build outbound headers ─────────────────────────────────────────
        let mut headers = BTreeMap::new();
        headers.insert("host".to_string(), host);
        headers.insert("x-amz-date".to_string(), signed.x_amz_date);
        headers.insert(
            "x-amz-content-sha256".to_string(),
            signed.x_amz_content_sha256,
        );
        headers.insert("authorization".to_string(), signed.authorization);
        if let Some(token) = signed.x_amz_security_token {
            headers.insert("x-amz-security-token".to_string(), token);
        }
        // Forward content-type for uploads (PUT / POST)
        if let Some(ct) = incoming_headers.get("content-type") {
            headers.insert("content-type".to_string(), ct.clone());
        }
        headers.extend(forwarded);

        let mut request =
            HttpRequest::new(method, full_url).timeout_ms((self.timeout * 1000.0) as u64);
        request.headers = headers;
        request.tls = self.tls.clone();
        request
    }

    /// Execute a signed S3 request and return the raw `HttpResponse` + body.
    fn call_s3(
        &self,
        bucket: &str,
        key: &str,
        method: &str,
        query: Option<&str>,
        body: Option<&[u8]>,
        headers: &BTreeMap<String, String>,
    ) -> Result<(HttpResponse, Option<Vec<u8>>), Response> {
        let unix_secs = current_timestamp();
        let http_request =
            self.build_s3_request(bucket, key, method, query, body, headers, unix_secs);

        // Perform the outbound call via the shared SDK helper. The request body
        // is sent via the side-channel by `http::call`; the response body is
        // attached back onto the returned `HttpResponse`.
        let mut http_response = match transport::call(&http_request, body) {
            Ok(resp) => resp,
            Err(HttpError::Unreachable) | Err(HttpError::Unsupported) => {
                return Err(self.error_response(
                    502,
                    "Bad Gateway",
                    "S3 connection failed",
                    "host_http_call returned error",
                ));
            }
            Err(HttpError::Empty) | Err(HttpError::ReadFailed) => {
                return Err(self.error_response(
                    502,
                    "Bad Gateway",
                    "S3 connection failed",
                    "failed to read response",
                ));
            }
            Err(HttpError::InvalidResponse) => {
                return Err(self.error_response(
                    502,
                    "Bad Gateway",
                    "invalid S3 response",
                    "failed to parse response",
                ));
            }
            Err(_) => {
                return Err(self.error_response(
                    502,
                    "Bad Gateway",
                    "S3 connection failed",
                    "host_http_call failed",
                ));
            }
        };

        let response_body = http_response.body.take();
        Ok((http_response, response_body))
    }

    /// Filter hop-by-hop headers from an S3 response and build the final `Response`.
    fn build_response(http_response: HttpResponse, body: Option<Vec<u8>>) -> Response {
        let mut response_headers = BTreeMap::new();
        for (key, value) in http_response.headers {
            let key_lower = key.to_lowercase();
            if !matches!(
                key_lower.as_str(),
                "connection" | "keep-alive" | "transfer-encoding" | "te" | "trailer" | "upgrade"
            ) {
                response_headers.insert(key, value);
            }
        }

        {
            let mut resp = Response::new(http_response.status).with_headers(response_headers);
            resp.body = body;
            resp
        }
    }

    /// Build and sign an S3 request, then proxy it via `host_http_call`.
    pub fn dispatch(&mut self, req: Request) -> Response {
        // ── 1. Resolve bucket ──────────────────────────────────────────────
        let bucket = match self
            .bucket
            .as_deref()
            .or_else(|| req.path_params.get(&self.bucket_param).map(|s| s.as_str()))
        {
            Some(b) => b.to_string(),
            None => {
                return self.error_response(
                    400,
                    "Bad Request",
                    "missing bucket",
                    &format!("path param '{}' not found", self.bucket_param),
                )
            }
        };

        if !valid_bucket_name(&bucket) {
            return self.error_response(
                400,
                "Bad Request",
                "invalid bucket name",
                "a bucket name has 3 to 63 lowercase letters, digits, `.` or `-`",
            );
        }

        // ── 2. Resolve key ─────────────────────────────────────────────────
        let key = match req.path_params.get(&self.key_param) {
            Some(k) => k.clone(),
            None => {
                return self.error_response(
                    400,
                    "Bad Request",
                    "missing key",
                    &format!("path param '{}' not found", self.key_param),
                )
            }
        };

        if key.split('/').any(|part| part == "." || part == "..") {
            return self.error_response(
                400,
                "Bad Request",
                "invalid key",
                "the key holds a `.` or `..` segment",
            );
        }

        // ── 3. Call S3 ─────────────────────────────────────────────────────
        // When fallback_key is set (SPA mode), ignore query params — they belong
        // to the frontend router, not S3, and would invalidate SigV4 signatures.
        let query = if self.fallback_key.is_some() {
            None
        } else {
            self.forwarded_query(req.query.as_deref())
        };
        let (http_response, response_body) = match self.call_s3(
            &bucket,
            &key,
            &req.method,
            query.as_deref(),
            req.body.as_deref(),
            &req.headers,
        ) {
            Ok(r) => r,
            Err(resp) => return resp,
        };

        // ── 4. SPA fallback: retry with fallback_key on a 403 or 404 GET or
        // HEAD. S3 answers 403 for a missing key without `s3:ListBucket`. ──
        if matches!(http_response.status, 403 | 404)
            && matches!(req.method.as_str(), "GET" | "HEAD")
        {
            if let Some(fallback) = &self.fallback_key {
                return match self.call_s3(&bucket, fallback, &req.method, None, None, &req.headers)
                {
                    Ok((resp, body)) => Self::build_response(resp, body),
                    Err(resp) => resp,
                };
            }
        }

        // ── 5. Pass through response ───────────────────────────────────────
        Self::build_response(http_response, response_body)
    }

    /// The pairs of `query` whose parameter name, as written, is listed in
    /// `query_params`, in their order; `None` when none is.
    fn forwarded_query(&self, query: Option<&str>) -> Option<String> {
        let kept: Vec<&str> = query?
            .split('&')
            .filter(|pair| {
                let name = pair.split('=').next().unwrap_or_default();
                self.query_params.iter().any(|allowed| allowed == name)
            })
            .collect();
        (!kept.is_empty()).then(|| kept.join("&"))
    }

    /// Create an error response in RFC 9457 Problem Details format.
    fn error_response(&self, status: u16, title: &str, detail: &str, debug: &str) -> Response {
        let error_type = match status {
            400 => "urn:barbacane:error:bad-request",
            502 => "urn:barbacane:error:upstream-unavailable",
            _ => "urn:barbacane:error:internal-error",
        };

        let full_detail = format!("{}: {}", detail, debug);
        ProblemDetails::new(status, error_type, title)
            .detail(full_detail)
            .into_response()
    }
}

// ── Outbound calls ─────────────────────────────────────────────────────────

/// The S3 call: through the host in a build; in the tests, recorded and
/// answered from a queue, so a test sees each request the dispatcher sends.
#[cfg(not(test))]
mod transport {
    pub use barbacane_plugin_sdk::http::call;
}

#[cfg(test)]
mod transport {
    use super::{HttpError, HttpRequest, HttpResponse};
    use std::cell::RefCell;
    use std::collections::VecDeque;

    thread_local! {
        static SENT: RefCell<Vec<HttpRequest>> = const { RefCell::new(Vec::new()) };
        static ANSWERS: RefCell<VecDeque<HttpResponse>> = const { RefCell::new(VecDeque::new()) };
    }

    /// Records `request` and answers with the next queued response; with
    /// none queued, S3 is unreachable.
    pub fn call(request: &HttpRequest, _body: Option<&[u8]>) -> Result<HttpResponse, HttpError> {
        SENT.with(|sent| sent.borrow_mut().push(request.clone()));
        ANSWERS
            .with(|answers| answers.borrow_mut().pop_front())
            .ok_or(HttpError::Unreachable)
    }

    /// Queues the statuses of the next responses, in order.
    pub fn answer(statuses: &[u16]) {
        ANSWERS.with(|answers| {
            answers
                .borrow_mut()
                .extend(statuses.iter().map(|status| HttpResponse::new(*status)))
        });
    }

    /// The requests sent so far on this thread.
    pub fn sent() -> Vec<HttpRequest> {
        SENT.with(|sent| sent.borrow().clone())
    }
}

// ── Forwarded request headers ──────────────────────────────────────────────

/// The request headers a GET or HEAD forwards to S3, signed: a byte range and
/// the conditional headers, so a client can resume a download or revalidate
/// a cached object.
const FORWARDED_READ_HEADERS: [&str; 5] = [
    "range",
    "if-match",
    "if-none-match",
    "if-modified-since",
    "if-unmodified-since",
];

/// The headers of `incoming` that a `method` request forwards to S3.
fn forwarded_headers(
    method: &str,
    incoming: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    if !matches!(method, "GET" | "HEAD") {
        return BTreeMap::new();
    }
    incoming
        .iter()
        .filter(|(name, _)| FORWARDED_READ_HEADERS.contains(&name.to_ascii_lowercase().as_str()))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_string()))
        .collect()
}

// ── Unix timestamp ─────────────────────────────────────────────────────────

/// Get current Unix timestamp (WASM: host function; native: system clock).
#[cfg(target_arch = "wasm32")]
fn current_timestamp() -> u64 {
    #[link(wasm_import_module = "barbacane")]
    extern "C" {
        fn host_get_unix_timestamp() -> u64;
    }
    unsafe { host_get_unix_timestamp() }
}

#[cfg(not(target_arch = "wasm32"))]
fn current_timestamp() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time is after Unix epoch")
        .as_secs()
}

// ── Tests ──────────────────────────────────────────────────────────────────

/// The Host to sign, the path prefix and the origin of a custom endpoint
/// (`scheme://host[:port][/prefix]`). The Host carries the port only when it
/// is not the scheme's default, as an HTTP client sends it.
fn endpoint_parts(endpoint: &str) -> (String, String, String) {
    let (scheme, rest) = endpoint.split_once("://").unwrap_or(("https", endpoint));
    let rest = rest.trim_end_matches('/');
    let (authority, prefix) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let default_port = if scheme.eq_ignore_ascii_case("http") {
        ":80"
    } else {
        ":443"
    };
    let host = authority.strip_suffix(default_port).unwrap_or(authority);
    (
        host.to_string(),
        prefix.to_string(),
        format!("{scheme}://{authority}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixed timestamp: 2013-05-24T00:00:00Z — same as AWS SigV4 test suite.
    // Use this in all build_s3_request tests for deterministic output.
    const TEST_TS: u64 = 1_369_353_600;

    fn make_dispatcher(bucket: Option<&str>, endpoint: Option<&str>) -> S3Dispatcher {
        S3Dispatcher {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
            session_token: None,
            region: "us-east-1".to_string(),
            endpoint: endpoint.map(|s| s.to_string()),
            force_path_style: false,
            bucket: bucket.map(|s| s.to_string()),
            bucket_param: "bucket".to_string(),
            key_param: "key".to_string(),
            fallback_key: None,
            query_params: Vec::new(),
            timeout: 30.0,
            tls: None,
        }
    }

    fn make_get_request(path_params: BTreeMap<String, String>) -> Request {
        {
            let mut req = Request::new("GET", "/").with_client_ip("127.0.0.1");
            req.path_params = path_params;
            req
        }
    }

    // ── Config deserialization ─────────────────────────────────────────────

    #[test]
    fn test_config_minimal() {
        let json = r#"{
            "access_key_id": "AKIA...",
            "secret_access_key": "secret",
            "region": "us-east-1"
        }"#;
        let cfg: S3Dispatcher = serde_json::from_str(json).expect("deserialize");
        assert_eq!(cfg.access_key_id, "AKIA...");
        assert_eq!(cfg.region, "us-east-1");
        assert!(cfg.bucket.is_none());
        assert_eq!(cfg.bucket_param, "bucket");
        assert_eq!(cfg.key_param, "key");
        assert!(!cfg.force_path_style);
        assert!(cfg.fallback_key.is_none());
        assert_eq!(cfg.timeout, 30.0);
    }

    #[test]
    fn test_config_full() {
        let json = r#"{
            "access_key_id": "AKIA...",
            "secret_access_key": "secret",
            "session_token": "token",
            "region": "eu-west-1",
            "endpoint": "https://minio.internal:9000",
            "force_path_style": true,
            "bucket": "my-bucket",
            "bucket_param": "bkt",
            "key_param": "obj",
            "fallback_key": "index.html",
            "timeout": 60.0
        }"#;
        let cfg: S3Dispatcher = serde_json::from_str(json).expect("deserialize");
        assert_eq!(cfg.session_token, Some("token".to_string()));
        assert_eq!(
            cfg.endpoint,
            Some("https://minio.internal:9000".to_string())
        );
        assert!(cfg.force_path_style);
        assert_eq!(cfg.bucket, Some("my-bucket".to_string()));
        assert_eq!(cfg.bucket_param, "bkt");
        assert_eq!(cfg.key_param, "obj");
        assert_eq!(cfg.fallback_key, Some("index.html".to_string()));
        assert_eq!(cfg.timeout, 60.0);
    }

    #[test]
    fn tls_settings_travel_with_every_request() {
        let json = r#"{
            "access_key_id": "AKIA...",
            "secret_access_key": "secret",
            "region": "us-east-1",
            "endpoint": "https://grid.internal:10443",
            "bucket": "my-spa",
            "fallback_key": "index.html",
            "tls": {"client_cert": "client.pem", "client_key": "client.key", "ca": "ca.pem"}
        }"#;
        let mut d: S3Dispatcher = serde_json::from_str(json).expect("deserialize");
        transport::answer(&[404, 200]);
        let mut params = BTreeMap::new();
        params.insert("key".to_string(), "channels/123".to_string());
        d.dispatch(make_get_request(params));
        let sent = transport::sent();
        assert_eq!(sent.len(), 2, "the request and its fallback");
        for request in sent {
            let tls = request.tls.expect("tls");
            assert_eq!(tls.ca.as_deref(), Some("ca.pem"));
            assert_eq!(tls.client_cert.as_deref(), Some("client.pem"));
            assert_eq!(tls.client_key.as_deref(), Some("client.key"));
        }
    }

    #[test]
    fn a_request_without_tls_sends_no_tls_field() {
        let d = make_dispatcher(Some("b"), None);
        let request = put(&d, None);
        assert!(request.tls.is_none());
        let sent = serde_json::to_value(&request).expect("serialize");
        assert!(sent.get("tls").is_none(), "{sent}");
    }

    #[test]
    fn an_unknown_tls_key_is_refused() {
        let json = r#"{"access_key_id": "a", "secret_access_key": "s", "region": "r",
            "tls": {"client_crt": "x"}}"#;
        assert!(serde_json::from_str::<S3Dispatcher>(json).is_err());
    }

    #[test]
    fn test_config_missing_required_fields() {
        // region is required
        let json = r#"{"access_key_id": "AKIA...", "secret_access_key": "secret"}"#;
        let result: Result<S3Dispatcher, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    // ── Error / validation (dispatch level) ───────────────────────────────

    #[test]
    fn test_missing_key_returns_400() {
        let mut d = make_dispatcher(Some("my-bucket"), None);
        let req = make_get_request(BTreeMap::new());
        let resp = d.dispatch(req);
        assert_eq!(resp.status, 400);
        let body: serde_json::Value =
            serde_json::from_slice(resp.body.as_ref().expect("body")).expect("json");
        assert_eq!(body["type"], "urn:barbacane:error:bad-request");
    }

    #[test]
    fn test_missing_bucket_returns_400() {
        let mut d = make_dispatcher(None, None);
        let mut params = BTreeMap::new();
        params.insert("key".to_string(), "my-file.txt".to_string());
        let resp = d.dispatch(make_get_request(params));
        assert_eq!(resp.status, 400);
        let body: serde_json::Value =
            serde_json::from_slice(resp.body.as_ref().expect("body")).expect("json");
        assert_eq!(body["type"], "urn:barbacane:error:bad-request");
    }

    #[test]
    fn test_dispatch_returns_502_on_native() {
        // No answer queued: S3 is unreachable.
        let mut d = make_dispatcher(Some("my-bucket"), None);
        let mut params = BTreeMap::new();
        params.insert("key".to_string(), "my-file.txt".to_string());
        let resp = d.dispatch(make_get_request(params));
        assert_eq!(resp.status, 502);
        let body: serde_json::Value =
            serde_json::from_slice(resp.body.as_ref().expect("body")).expect("json");
        assert_eq!(body["type"], "urn:barbacane:error:upstream-unavailable");
    }

    // ── SPA fallback (dispatch level) ───────────────────────────────────

    /// The paths of the requests sent, without the endpoint.
    fn sent_paths() -> Vec<String> {
        transport::sent()
            .iter()
            .map(|request| {
                let rest = request.url.split_once("://").map_or("", |(_, rest)| rest);
                rest.find('/').map_or("/", |i| &rest[i..]).to_string()
            })
            .collect()
    }

    #[test]
    fn a_404_get_is_answered_with_the_fallback_key() {
        let mut d = make_dispatcher(Some("my-spa"), None);
        d.fallback_key = Some("index.html".to_string());
        transport::answer(&[404, 200]);
        let mut params = BTreeMap::new();
        params.insert("key".to_string(), "channels/123".to_string());
        let resp = d.dispatch(make_get_request(params));
        assert_eq!(resp.status, 200);
        assert_eq!(sent_paths(), ["/channels/123", "/index.html"]);
    }

    /// S3 answers 403 for a missing key when the credentials lack
    /// `s3:ListBucket`: the fallback serves the SPA then too.
    #[test]
    fn a_403_get_is_answered_with_the_fallback_key() {
        let mut d = make_dispatcher(Some("my-spa"), None);
        d.fallback_key = Some("index.html".to_string());
        transport::answer(&[403, 200]);
        let mut params = BTreeMap::new();
        params.insert("key".to_string(), "channels/123".to_string());
        let resp = d.dispatch(make_get_request(params));
        assert_eq!(resp.status, 200);
        assert_eq!(sent_paths(), ["/channels/123", "/index.html"]);
    }

    #[test]
    fn test_fallback_not_triggered_on_other_statuses() {
        let mut d = make_dispatcher(Some("my-spa"), None);
        d.fallback_key = Some("index.html".to_string());
        transport::answer(&[500]);
        let mut params = BTreeMap::new();
        params.insert("key".to_string(), "channels/123".to_string());
        let resp = d.dispatch(make_get_request(params));
        assert_eq!(resp.status, 500);
        assert_eq!(sent_paths(), ["/channels/123"]);
    }

    /// A GET forwards `Range` and the conditional headers, and signs them.
    #[test]
    fn a_get_forwards_and_signs_its_range_and_conditional_headers() {
        let d = make_dispatcher(Some("bucket"), None);
        let mut incoming = BTreeMap::new();
        incoming.insert("Range".to_string(), "bytes=0-99".to_string());
        incoming.insert("if-none-match".to_string(), "\"abc\"".to_string());
        incoming.insert(
            "if-modified-since".to_string(),
            "Wed, 21 Oct 2026 07:28:00 GMT".to_string(),
        );
        incoming.insert("x-other".to_string(), "dropped".to_string());
        let req = d.build_s3_request("bucket", "video.mp4", "GET", None, None, &incoming, TEST_TS);
        assert_eq!(req.headers["range"], "bytes=0-99");
        assert_eq!(req.headers["if-none-match"], "\"abc\"");
        assert!(!req.headers.contains_key("x-other"));
        let signed = req.headers["authorization"]
            .split("SignedHeaders=")
            .nth(1)
            .and_then(|rest| rest.split(',').next())
            .expect("signed headers");
        assert_eq!(
            signed,
            "host;if-modified-since;if-none-match;range;x-amz-content-sha256;x-amz-date"
        );
    }

    /// A write forwards none of the read headers.
    #[test]
    fn a_put_forwards_no_range_or_conditional_header() {
        let d = make_dispatcher(Some("bucket"), None);
        let mut incoming = BTreeMap::new();
        incoming.insert("range".to_string(), "bytes=0-99".to_string());
        incoming.insert("if-match".to_string(), "\"abc\"".to_string());
        let req = d.build_s3_request("bucket", "k", "PUT", None, Some(b"x"), &incoming, TEST_TS);
        assert!(!req.headers.contains_key("range"));
        assert!(!req.headers.contains_key("if-match"));
    }

    #[test]
    fn test_fallback_query_stripped_from_s3_request() {
        // When fallback_key is set (SPA mode), query params must be stripped
        // before calling S3: they belong to the frontend router and would
        // invalidate SigV4 signatures (e.g. `/callback?code=...&state=...`).
        let mut d = make_dispatcher(Some("my-spa"), None);
        d.fallback_key = Some("index.html".to_string());
        d.query_params = vec!["code".to_string()];
        transport::answer(&[200]);
        let mut params = BTreeMap::new();
        params.insert("key".to_string(), "callback".to_string());
        let req = {
            let mut req = Request::new("GET", "/callback")
                .with_query("code=abc123&state=xyz")
                .with_client_ip("127.0.0.1");
            req.path_params = params;
            req
        };
        assert_eq!(d.dispatch(req).status, 200);
        assert_eq!(sent_paths(), ["/callback"]);
    }

    // ── Payload hash ─────────────────────────────────────────────────────

    fn put(d: &S3Dispatcher, body: Option<&[u8]>) -> HttpRequest {
        d.build_s3_request(
            "bucket",
            "key",
            "PUT",
            None,
            body,
            &BTreeMap::new(),
            TEST_TS,
        )
    }

    #[test]
    fn test_payload_hash_is_the_bodys_at_every_size() {
        let d = make_dispatcher(Some("bucket"), None);
        // Around the 64-byte block boundaries, and far past the size at which
        // hashing in WASM ran out of fuel.
        for len in [1usize, 55, 56, 63, 64, 65, 1024, 1 << 20, 8 << 20] {
            let body: Vec<u8> = (0..len).map(|i| (i * 7 % 256) as u8).collect();
            let req = put(&d, Some(&body));
            assert_eq!(
                req.headers["x-amz-content-sha256"],
                sigv4::sha256_hex(&body),
                "{len} bytes"
            );
        }
    }

    #[test]
    fn test_no_body_and_an_empty_body_sign_the_empty_hash() {
        let d = make_dispatcher(Some("bucket"), None);
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert_eq!(put(&d, None).headers["x-amz-content-sha256"], empty);
        assert_eq!(put(&d, Some(b"")).headers["x-amz-content-sha256"], empty);
    }

    #[test]
    fn test_payload_hash_matches_a_known_vector() {
        let d = make_dispatcher(Some("bucket"), None);
        assert_eq!(
            put(&d, Some(b"abc")).headers["x-amz-content-sha256"],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn test_the_signature_covers_the_payload() {
        let d = make_dispatcher(Some("bucket"), None);
        let signature = |body: &[u8]| put(&d, Some(body)).headers["authorization"].clone();
        assert_eq!(
            signature(b"same"),
            signature(b"same"),
            "signing is deterministic"
        );
        assert_ne!(signature(b"one body"), signature(b"another body"));
        let mut flipped = vec![0u8; 1 << 20];
        let original = signature(&flipped);
        *flipped.last_mut().expect("non-empty") ^= 1;
        assert_ne!(
            original,
            signature(&flipped),
            "the last byte of a large body is signed"
        );
    }

    #[test]
    fn test_no_fallback_query_preserved_in_s3_request() {
        // Without fallback_key, query params must be forwarded to S3 — now in
        // canonical (sorted, single-encoded) form, matching what is signed.
        let d = make_dispatcher(Some("bucket"), None);
        let req = d.build_s3_request(
            "bucket",
            "prefix/",
            "GET",
            Some("list-type=2&delimiter=%2F"),
            None,
            &BTreeMap::new(),
            TEST_TS,
        );
        assert!(
            req.url.contains("?delimiter=%2F&list-type=2"),
            "query must be forwarded in canonical form: {}",
            req.url
        );
    }

    #[test]
    fn test_fallback_not_triggered_on_post() {
        // Fallback only applies to GET and HEAD requests.
        let mut d = make_dispatcher(Some("my-spa"), None);
        d.fallback_key = Some("index.html".to_string());
        transport::answer(&[404]);
        let mut params = BTreeMap::new();
        params.insert("key".to_string(), "api/data".to_string());
        let req = {
            let mut req = Request::new("POST", "/").with_client_ip("127.0.0.1");
            req.path_params = params;
            req
        };
        assert_eq!(d.dispatch(req).status, 404);
        assert_eq!(sent_paths(), ["/api/data"]);
    }

    // ── Bucket resolution (dispatch level) ────────────────────────────────

    /// The hosts of the requests sent.
    fn sent_hosts() -> Vec<String> {
        transport::sent()
            .iter()
            .map(|request| {
                let rest = request.url.split_once("://").map_or("", |(_, rest)| rest);
                rest.split('/').next().unwrap_or_default().to_string()
            })
            .collect()
    }

    #[test]
    fn test_bucket_from_config_overrides_param() {
        let mut d = make_dispatcher(Some("config-bucket"), None);
        transport::answer(&[200]);
        let mut params = BTreeMap::new();
        params.insert("bucket".to_string(), "param-bucket".to_string());
        params.insert("key".to_string(), "file.txt".to_string());
        assert_eq!(d.dispatch(make_get_request(params)).status, 200);
        assert_eq!(sent_hosts(), ["config-bucket.s3.us-east-1.amazonaws.com"]);
    }

    #[test]
    fn test_bucket_from_param() {
        let mut d = make_dispatcher(None, None);
        transport::answer(&[200]);
        let mut params = BTreeMap::new();
        params.insert("bucket".to_string(), "param-bucket".to_string());
        params.insert("key".to_string(), "file.txt".to_string());
        assert_eq!(d.dispatch(make_get_request(params)).status, 200);
        assert_eq!(sent_hosts(), ["param-bucket.s3.us-east-1.amazonaws.com"]);
    }

    // ── URL construction (build_s3_request) ───────────────────────────────

    #[test]
    fn test_virtual_hosted_url_construction() {
        let d = make_dispatcher(None, None);
        let req = d.build_s3_request(
            "my-bucket",
            "my-key.txt",
            "GET",
            None,
            None,
            &BTreeMap::new(),
            TEST_TS,
        );
        assert_eq!(
            req.url,
            "https://my-bucket.s3.us-east-1.amazonaws.com/my-key.txt"
        );
        assert_eq!(req.headers["host"], "my-bucket.s3.us-east-1.amazonaws.com");
        // Credential scope must reference correct region and service
        assert!(req.headers["authorization"]
            .contains("Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request"));
        assert!(req.headers["authorization"]
            .contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
        assert_eq!(req.method, "GET");
    }

    #[test]
    fn test_path_style_url_construction() {
        let mut d = make_dispatcher(None, None);
        d.force_path_style = true;
        let req = d.build_s3_request(
            "my-bucket",
            "my-key.txt",
            "GET",
            None,
            None,
            &BTreeMap::new(),
            TEST_TS,
        );
        assert_eq!(
            req.url,
            "https://s3.us-east-1.amazonaws.com/my-bucket/my-key.txt"
        );
        assert_eq!(req.headers["host"], "s3.us-east-1.amazonaws.com");
        assert!(req.headers["authorization"].contains("/us-east-1/s3/aws4_request"));
    }

    #[test]
    fn test_custom_endpoint_url_construction() {
        // Custom endpoint always uses path-style
        let d = make_dispatcher(Some("uploads"), Some("https://minio.internal:9000"));
        let req = d.build_s3_request(
            "uploads",
            "data/file.csv",
            "GET",
            None,
            None,
            &BTreeMap::new(),
            TEST_TS,
        );
        assert_eq!(req.url, "https://minio.internal:9000/uploads/data/file.csv");
        assert_eq!(req.headers["host"], "minio.internal:9000");
    }

    #[test]
    fn test_custom_endpoint_http_scheme() {
        // http:// (not https://) endpoint — host extraction must strip the right prefix
        let d = make_dispatcher(Some("test"), Some("http://localhost:9000"));
        let req = d.build_s3_request(
            "test",
            "file.txt",
            "GET",
            None,
            None,
            &BTreeMap::new(),
            TEST_TS,
        );
        assert_eq!(req.url, "http://localhost:9000/test/file.txt");
        assert_eq!(req.headers["host"], "localhost:9000");
    }

    /// An endpoint's path prefix stays in the URL, under the bucket's path,
    /// and out of the signed Host, which is the authority alone; a default
    /// port is left out of the Host, as an HTTP client sends it.
    #[test]
    fn a_custom_endpoint_with_a_prefix_or_a_default_port() {
        let build = |endpoint: &str| {
            make_dispatcher(Some("test"), Some(endpoint)).build_s3_request(
                "test",
                "file.txt",
                "GET",
                None,
                None,
                &BTreeMap::new(),
                TEST_TS,
            )
        };
        let req = build("http://gw.example/storage/");
        assert_eq!(req.url, "http://gw.example/storage/test/file.txt");
        assert_eq!(req.headers["host"], "gw.example");

        let req = build("https://s3.example.com:443");
        assert_eq!(req.url, "https://s3.example.com:443/test/file.txt");
        assert_eq!(req.headers["host"], "s3.example.com");
    }

    // ── Request content (build_s3_request) ────────────────────────────────

    #[test]
    fn test_timestamp_propagated_to_amz_date() {
        let d = make_dispatcher(Some("bucket"), None);
        let req = d.build_s3_request("bucket", "k", "GET", None, None, &BTreeMap::new(), TEST_TS);
        assert_eq!(req.headers["x-amz-date"], "20130524T000000Z");
    }

    #[test]
    fn test_put_body_sha256() {
        let d = make_dispatcher(Some("bucket"), None);
        let body = "Hello from Barbacane!";
        let req = d.build_s3_request(
            "bucket",
            "hello.txt",
            "PUT",
            None,
            Some(body.as_bytes()),
            &BTreeMap::new(),
            TEST_TS,
        );
        let expected_hash = sigv4::sha256_hex(body.as_bytes());
        // Body hash must reflect the actual body content, not the empty-body hash
        assert_eq!(req.headers["x-amz-content-sha256"], expected_hash);
        assert_ne!(
            expected_hash, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "non-empty body must not produce the empty-string hash"
        );
        assert_eq!(req.method, "PUT");
    }

    #[test]
    fn test_empty_body_hash_for_get() {
        let d = make_dispatcher(Some("bucket"), None);
        let req = d.build_s3_request("bucket", "k", "GET", None, None, &BTreeMap::new(), TEST_TS);
        assert_eq!(
            req.headers["x-amz-content-sha256"],
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn test_query_string_appended_to_url() {
        let d = make_dispatcher(Some("bucket"), None);
        let req = d.build_s3_request(
            "bucket",
            "prefix/",
            "GET",
            Some("list-type=2&prefix=logs%2F"),
            None,
            &BTreeMap::new(),
            TEST_TS,
        );
        assert!(
            req.url.contains("?list-type=2&prefix=logs%2F"),
            "query string must be appended to the URL: {}",
            req.url
        );
    }

    #[test]
    fn test_content_type_forwarded() {
        let d = make_dispatcher(Some("bucket"), None);
        let mut incoming = BTreeMap::new();
        incoming.insert("content-type".to_string(), "image/png".to_string());
        let req = d.build_s3_request(
            "bucket",
            "photo.png",
            "PUT",
            None,
            Some(b"PNG data"),
            &incoming,
            TEST_TS,
        );
        assert_eq!(
            req.headers.get("content-type"),
            Some(&"image/png".to_string())
        );
    }

    #[test]
    fn test_session_token_in_request() {
        let mut d = make_dispatcher(None, None);
        d.session_token = Some("my-session-token".to_string());
        let req = d.build_s3_request(
            "bucket",
            "key.txt",
            "GET",
            None,
            None,
            &BTreeMap::new(),
            TEST_TS,
        );
        assert_eq!(
            req.headers.get("x-amz-security-token"),
            Some(&"my-session-token".to_string())
        );
        // Session token must be included in SignedHeaders
        assert!(
            req.headers["authorization"].contains("x-amz-security-token"),
            "x-amz-security-token must appear in SignedHeaders: {}",
            req.headers["authorization"]
        );
    }

    #[test]
    fn test_wildcard_key_slashes_preserved_in_url() {
        // {key+} captures "2024/01/report.pdf" as a single string — slashes must be preserved
        let d = make_dispatcher(None, None);
        let req = d.build_s3_request(
            "assets",
            "2024/01/report.pdf",
            "GET",
            None,
            None,
            &BTreeMap::new(),
            TEST_TS,
        );
        assert_eq!(
            req.url,
            "https://assets.s3.us-east-1.amazonaws.com/2024/01/report.pdf"
        );
    }

    #[test]
    fn a_key_is_sent_percent_encoded_as_it_is_signed() {
        let d = make_dispatcher(Some("bucket"), None);
        for (key, encoded) in [
            ("my file (1).txt", "my%20file%20%281%29.txt"),
            ("a?b#c%d", "a%3Fb%23c%25d"),
            ("dir/sub/x.txt", "dir/sub/x.txt"),
        ] {
            let req =
                d.build_s3_request("bucket", key, "GET", None, None, &BTreeMap::new(), TEST_TS);
            assert_eq!(
                req.url,
                format!("https://bucket.s3.us-east-1.amazonaws.com/{encoded}"),
                "{key}"
            );
            assert!(req.headers["authorization"].starts_with("AWS4-HMAC-SHA256 "));
        }
    }

    #[test]
    fn bucket_names_follow_the_s3_rules() {
        for name in ["abc", "my-bucket", "my.bucket.v2", "a1b", &"b".repeat(63)] {
            assert!(valid_bucket_name(name), "{name}");
        }
        for name in [
            "ab",
            &"b".repeat(64),
            "Uppercase",
            "evil.example#",
            "evil.example/x",
            "evil.example?",
            "user@evil.example",
            "evil.example:443",
            "-bucket",
            "bucket-",
            "a..b",
            "192.168.1.10",
            "bucket%23",
            "",
        ] {
            assert!(!valid_bucket_name(name), "{name}");
        }
    }

    #[test]
    fn a_bucket_from_the_path_cannot_choose_the_host() {
        let mut d = make_dispatcher(None, None);
        let params = BTreeMap::from([
            ("bucket".to_string(), "evil.example#".to_string()),
            ("key".to_string(), "x".to_string()),
        ]);
        let response = d.dispatch(make_get_request(params));
        assert_eq!(response.status, 400);
        let body: serde_json::Value =
            serde_json::from_slice(response.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["type"], "urn:barbacane:error:bad-request");
    }

    #[test]
    fn a_key_with_a_dot_segment_is_refused() {
        let mut d = make_dispatcher(Some("bucket"), None);
        for key in ["../other", "a/../../b", ".", "a/./b"] {
            let params = BTreeMap::from([("key".to_string(), key.to_string())]);
            assert_eq!(d.dispatch(make_get_request(params)).status, 400, "{key}");
        }
    }

    #[test]
    fn only_listed_query_parameters_are_forwarded() {
        let mut d = make_dispatcher(Some("bucket"), None);
        let query = Some("response-content-type=text/html&versionId=3&acl");
        assert_eq!(d.forwarded_query(query), None);
        d.query_params = vec!["versionId".to_string()];
        assert_eq!(d.forwarded_query(query).as_deref(), Some("versionId=3"));
        // An encoded spelling of a parameter that is not listed is dropped.
        assert_eq!(
            d.forwarded_query(Some("%72esponse-content-type=text/html")),
            None
        );
        assert_eq!(d.forwarded_query(None), None);
    }

    #[test]
    fn an_unexpected_failure_is_an_internal_error() {
        let dispatcher: S3Dispatcher = serde_json::from_str(
            r#"{"access_key_id": "AKIA...", "secret_access_key": "secret", "region": "us-east-1"}"#,
        )
        .expect("config");
        let response =
            dispatcher.error_response(500, "Internal Server Error", "unexpected", "debug");
        assert_eq!(response.status, 500);
        let body: serde_json::Value =
            serde_json::from_slice(response.body.as_ref().expect("body")).expect("problem+json");
        assert_eq!(body["type"], "urn:barbacane:error:internal-error");
    }
}
