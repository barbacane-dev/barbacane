//! API key authentication middleware plugin for Barbacane API gateway.
//!
//! Validates API keys from headers or query parameters and rejects
//! unauthenticated requests with 401 Unauthorized.

use barbacane_plugin_sdk::context;
use barbacane_plugin_sdk::groups;
use barbacane_plugin_sdk::prelude::*;
use serde::Deserialize;
use std::collections::BTreeMap;

/// API key authentication middleware configuration.
#[barbacane_middleware]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiKeyAuth {
    /// Where to extract the API key from.
    /// Options: "header" (default), "query"
    #[serde(default = "default_key_location")]
    key_location: String,

    /// Header name to extract the key from (when key_location is "header").
    /// Default: "X-API-Key"
    #[serde(default = "default_header_name")]
    header_name: String,

    /// Query parameter name to extract the key from (when key_location is "query").
    /// Default: "api_key"
    #[serde(default = "default_query_param")]
    query_param: String,

    /// Forward the API key to the upstream. Default: false, the key is removed.
    #[serde(default)]
    forward_key: bool,

    /// List of valid API keys with their metadata.
    #[serde(default)]
    keys: Vec<ApiKeyEntry>,
}

/// A single API key entry.
#[derive(Debug, Clone, Deserialize)]
struct ApiKeyEntry {
    /// The API key value. Supports secret references (e.g. `env://MY_API_KEY`).
    key: String,

    /// Unique identifier for this key (for logging/auditing).
    id: String,

    /// Human-readable name for this key.
    #[serde(default)]
    name: Option<String>,

    /// Optional scopes/permissions associated with this key.
    #[serde(default)]
    scopes: Vec<String>,
}

fn default_key_location() -> String {
    "header".to_string()
}

fn default_header_name() -> String {
    "X-API-Key".to_string()
}

fn default_query_param() -> String {
    "api_key".to_string()
}

/// API key validation error.
#[derive(Debug)]
enum ApiKeyError {
    MissingKey,
    InvalidKey,
}

impl ApiKeyError {
    fn as_str(&self) -> &'static str {
        match self {
            ApiKeyError::MissingKey => "missing_key",
            ApiKeyError::InvalidKey => "invalid_key",
        }
    }

    fn description(&self) -> &'static str {
        match self {
            ApiKeyError::MissingKey => "API key required",
            ApiKeyError::InvalidKey => "Invalid API key",
        }
    }
}

impl ApiKeyAuth {
    /// Handle incoming request - validate API key.
    pub fn on_request(&mut self, req: Request) -> Action<Request> {
        match self.validate_request(&req) {
            Ok(key_entry) => {
                // Add auth context to request headers for downstream use
                let mut modified_req = req;
                // A middleware earlier in the chain may have set another identity.
                barbacane_plugin_sdk::identity::clear(&mut modified_req.headers);
                if !self.forward_key {
                    self.remove_key(&mut modified_req);
                }
                modified_req
                    .headers
                    .insert("x-auth-key-id".to_string(), key_entry.id.clone());
                if let Some(name) = &key_entry.name {
                    modified_req
                        .headers
                        .insert("x-auth-key-name".to_string(), name.clone());
                }
                if !key_entry.scopes.is_empty() {
                    let scopes_csv = key_entry.scopes.join(",");
                    modified_req
                        .headers
                        .insert("x-auth-key-scopes".to_string(), scopes_csv);
                    let groups = groups::encode(&key_entry.scopes);
                    modified_req
                        .headers
                        .insert("x-auth-consumer-groups".to_string(), groups.clone());
                    context::set(context::AUTH_GROUPS, &groups);
                }

                // Standard consumer header for ACL and downstream middlewares,
                // and the same identity in the request context.
                modified_req
                    .headers
                    .insert("x-auth-consumer".to_string(), key_entry.id.clone());
                context::set(context::AUTH_SUB, &key_entry.id);

                Action::Continue(modified_req)
            }
            Err(e) => Action::ShortCircuit(self.unauthorized_response(&e)),
        }
    }

    /// Pass through responses unchanged.
    pub fn on_response(&mut self, resp: Response) -> Response {
        resp
    }

    /// Validate the API key in the request.
    fn validate_request(&self, req: &Request) -> Result<&ApiKeyEntry, ApiKeyError> {
        let key = self.extract_key(req)?;
        self.lookup_key(&key)
    }

    /// Extract API key from the configured location.
    fn extract_key(&self, req: &Request) -> Result<String, ApiKeyError> {
        match self.key_location.as_str() {
            "header" => self.extract_from_header(req),
            "query" => self.extract_from_query(req),
            _ => self.extract_from_header(req), // Default to header
        }
    }

    /// Extract API key from header.
    fn extract_from_header(&self, req: &Request) -> Result<String, ApiKeyError> {
        // Try exact match first, then case-insensitive
        let key = req
            .headers
            .get(&self.header_name)
            .or_else(|| req.headers.get(&self.header_name.to_lowercase()))
            .ok_or(ApiKeyError::MissingKey)?;

        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Err(ApiKeyError::MissingKey);
        }

        Ok(trimmed.to_string())
    }

    /// Extract API key from query parameter.
    fn extract_from_query(&self, req: &Request) -> Result<String, ApiKeyError> {
        // Parse query string if present
        let query = req.query.as_ref().ok_or(ApiKeyError::MissingKey)?;

        // Simple query string parsing: key=value&key2=value2
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == self.query_param {
                    let decoded = url_decode(v);
                    if decoded.is_empty() {
                        return Err(ApiKeyError::MissingKey);
                    }
                    return Ok(decoded);
                }
            }
        }

        Err(ApiKeyError::MissingKey)
    }

    /// Remove the API key from the request, wherever the plugin reads it.
    fn remove_key(&self, req: &mut Request) {
        match self.key_location.as_str() {
            "query" => {
                if let Some(query) = req.query.take() {
                    let kept: Vec<&str> = query
                        .split('&')
                        .filter(|pair| {
                            let name = pair.split_once('=').map_or(*pair, |(name, _)| name);
                            url_decode(name) != self.query_param
                        })
                        .collect();
                    if !kept.is_empty() {
                        req.query = Some(kept.join("&"));
                    }
                }
            }
            _ => req
                .headers
                .retain(|name, _| !name.eq_ignore_ascii_case(&self.header_name)),
        }
    }

    /// Look up the API key in the configured key store.
    ///
    /// Compares every entry in constant time and never early-returns, so request
    /// timing reveals neither which key matched nor how many entries precede it.
    fn lookup_key(&self, key: &str) -> Result<&ApiKeyEntry, ApiKeyError> {
        let mut found: Option<&ApiKeyEntry> = None;
        for entry in &self.keys {
            if constant_time_eq(entry.key.as_bytes(), key.as_bytes()) {
                found = Some(entry);
            }
        }
        found.ok_or(ApiKeyError::InvalidKey)
    }

    /// Generate 401 Unauthorized response.
    fn unauthorized_response(&self, error: &ApiKeyError) -> Response {
        let mut headers = BTreeMap::new();
        headers.insert(
            "content-type".to_string(),
            vec!["application/problem+json".to_string()],
        );

        // WWW-Authenticate header for API key scheme
        let www_auth = format!(
            "ApiKey realm=\"api\", error=\"{}\", error_description=\"{}\"",
            error.as_str(),
            error.description()
        );
        headers.insert("www-authenticate".to_string(), vec![www_auth]);

        let body = serde_json::json!({
            "type": "urn:barbacane:error:authentication-failed",
            "title": "Authentication failed",
            "status": 401,
            "detail": error.description()
        });

        Response::new(401)
            .with_headers(headers)
            .with_body(body.to_string().into_bytes())
    }
}

/// Simple URL decoding for query parameters.
fn url_decode(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '%' {
            // Try to read two hex digits
            let hex: String = chars.by_ref().take(2).collect();
            if hex.len() == 2 {
                if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                    result.push(byte as char);
                    continue;
                }
            }
            // Invalid escape, keep as-is
            result.push('%');
            result.push_str(&hex);
        } else if c == '+' {
            result.push(' ');
        } else {
            result.push(c);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_plugin() -> ApiKeyAuth {
        serde_json::from_value(serde_json::json!({
            "keys": [
                { "key": "sk-test-123", "id": "key1", "name": "Test Key", "scopes": ["read", "write"] },
                { "key": "sk-readonly", "id": "key2", "scopes": ["read"] },
                { "key": "sk-noname", "id": "key3" }
            ]
        }))
        .unwrap()
    }

    fn request_with_headers(headers: Vec<(&str, &str)>) -> Request {
        let mut h = BTreeMap::new();
        for (k, v) in headers {
            h.insert(k.to_string(), v.to_string());
        }
        Request::new("GET", "/test")
            .with_client_ip("127.0.0.1")
            .with_headers(h)
    }

    fn request_with_query(query: &str) -> Request {
        Request::new("GET", "/test")
            .with_query(query.to_string())
            .with_client_ip("127.0.0.1")
    }

    // --- extract_from_header ---

    #[test]
    fn test_extract_from_header_exact_match() {
        let plugin = test_plugin();
        let req = request_with_headers(vec![("X-API-Key", "sk-test-123")]);
        assert_eq!(plugin.extract_from_header(&req).unwrap(), "sk-test-123");
    }

    #[test]
    fn test_extract_from_header_lowercase() {
        let plugin = test_plugin();
        let req = request_with_headers(vec![("x-api-key", "sk-test-123")]);
        assert_eq!(plugin.extract_from_header(&req).unwrap(), "sk-test-123");
    }

    #[test]
    fn test_extract_from_header_trims_whitespace() {
        let plugin = test_plugin();
        let req = request_with_headers(vec![("X-API-Key", "  sk-test-123  ")]);
        assert_eq!(plugin.extract_from_header(&req).unwrap(), "sk-test-123");
    }

    #[test]
    fn test_extract_from_header_missing() {
        let plugin = test_plugin();
        let req = request_with_headers(vec![]);
        assert!(matches!(
            plugin.extract_from_header(&req),
            Err(ApiKeyError::MissingKey)
        ));
    }

    #[test]
    fn test_extract_from_header_empty_value() {
        let plugin = test_plugin();
        let req = request_with_headers(vec![("X-API-Key", "  ")]);
        assert!(matches!(
            plugin.extract_from_header(&req),
            Err(ApiKeyError::MissingKey)
        ));
    }

    // --- extract_from_query ---

    #[test]
    fn test_extract_from_query_found() {
        let plugin = test_plugin();
        let req = request_with_query("api_key=sk-test-123&other=val");
        assert_eq!(plugin.extract_from_query(&req).unwrap(), "sk-test-123");
    }

    #[test]
    fn test_extract_from_query_url_encoded() {
        let plugin = test_plugin();
        let req = request_with_query("api_key=sk%2Dtest%2D123");
        assert_eq!(plugin.extract_from_query(&req).unwrap(), "sk-test-123");
    }

    #[test]
    fn test_extract_from_query_missing_param() {
        let plugin = test_plugin();
        let req = request_with_query("other=val");
        assert!(matches!(
            plugin.extract_from_query(&req),
            Err(ApiKeyError::MissingKey)
        ));
    }

    #[test]
    fn test_extract_from_query_no_query_string() {
        let plugin = test_plugin();
        let req = request_with_headers(vec![]);
        assert!(matches!(
            plugin.extract_from_query(&req),
            Err(ApiKeyError::MissingKey)
        ));
    }

    #[test]
    fn test_extract_from_query_empty_value() {
        let plugin = test_plugin();
        let req = request_with_query("api_key=");
        assert!(matches!(
            plugin.extract_from_query(&req),
            Err(ApiKeyError::MissingKey)
        ));
    }

    // --- lookup_key ---

    #[test]
    fn test_lookup_key_valid() {
        let plugin = test_plugin();
        let entry = plugin.lookup_key("sk-test-123").unwrap();
        assert_eq!(entry.id, "key1");
        assert_eq!(entry.name.as_deref(), Some("Test Key"));
    }

    #[test]
    fn test_lookup_key_invalid() {
        let plugin = test_plugin();
        assert!(matches!(
            plugin.lookup_key("sk-nonexistent"),
            Err(ApiKeyError::InvalidKey)
        ));
    }

    // --- on_request ---

    #[test]
    fn test_on_request_valid_key_injects_headers() {
        let mut plugin = test_plugin();
        // `x-auth-sub`: an identity an earlier plugin set, which does not survive.
        let req = request_with_headers(vec![
            ("X-API-Key", "sk-test-123"),
            ("x-auth-sub", "mallory"),
        ]);
        match plugin.on_request(req) {
            Action::Continue(r) => {
                assert!(!r.headers.contains_key("x-auth-sub"));
                assert_eq!(r.headers.get("x-auth-key-id").unwrap(), "key1");
                assert_eq!(r.headers.get("x-auth-key-name").unwrap(), "Test Key");
                assert_eq!(r.headers.get("x-auth-key-scopes").unwrap(), "read,write");
                assert_eq!(r.headers.get("x-auth-consumer").unwrap(), "key1");
                assert_eq!(
                    r.headers.get("x-auth-consumer-groups").unwrap(),
                    "read,write"
                );
            }
            _ => panic!("expected Continue"),
        }
    }

    #[test]
    fn test_on_request_key_without_name_or_scopes() {
        let mut plugin = test_plugin();
        let req = request_with_headers(vec![("X-API-Key", "sk-noname")]);
        match plugin.on_request(req) {
            Action::Continue(r) => {
                assert_eq!(r.headers.get("x-auth-key-id").unwrap(), "key3");
                assert!(!r.headers.contains_key("x-auth-key-name"));
                assert!(!r.headers.contains_key("x-auth-key-scopes"));
                assert_eq!(r.headers.get("x-auth-consumer").unwrap(), "key3");
                assert!(!r.headers.contains_key("x-auth-consumer-groups"));
            }
            _ => panic!("expected Continue"),
        }
    }

    #[test]
    fn test_on_request_missing_key_returns_401() {
        let mut plugin = test_plugin();
        let req = request_with_headers(vec![]);
        match plugin.on_request(req) {
            Action::ShortCircuit(r) => {
                assert_eq!(r.status, 401);
                assert!(r
                    .header("www-authenticate")
                    .unwrap()
                    .contains("missing_key"));
            }
            _ => panic!("expected ShortCircuit"),
        }
    }

    #[test]
    fn test_on_request_invalid_key_returns_401() {
        let mut plugin = test_plugin();
        let req = request_with_headers(vec![("X-API-Key", "wrong-key")]);
        match plugin.on_request(req) {
            Action::ShortCircuit(r) => {
                assert_eq!(r.status, 401);
                assert!(r
                    .header("www-authenticate")
                    .unwrap()
                    .contains("invalid_key"));
            }
            _ => panic!("expected ShortCircuit"),
        }
    }

    #[test]
    fn test_on_request_query_location() {
        let mut plugin: ApiKeyAuth = serde_json::from_value(serde_json::json!({
            "key_location": "query",
            "keys": [{ "key": "mykey", "id": "q1" }]
        }))
        .unwrap();
        let req = request_with_query("api_key=mykey");
        match plugin.on_request(req) {
            Action::Continue(r) => assert_eq!(r.headers.get("x-auth-key-id").unwrap(), "q1"),
            _ => panic!("expected Continue"),
        }
    }

    /// The key authenticates the client to the gateway; the upstream does not
    /// receive it unless `forward_key` is set.
    #[test]
    fn the_key_is_not_forwarded() {
        let mut plugin = test_plugin();
        let req = request_with_headers(vec![("x-api-key", "sk-test-123"), ("accept", "*/*")]);
        match plugin.on_request(req) {
            Action::Continue(r) => {
                assert!(!r.headers.contains_key("x-api-key"));
                assert_eq!(r.headers.get("accept").unwrap(), "*/*");
            }
            _ => panic!("expected Continue"),
        }

        let mut plugin: ApiKeyAuth = serde_json::from_value(serde_json::json!({
            "key_location": "query",
            "keys": [{ "key": "mykey", "id": "q1" }]
        }))
        .unwrap();
        for (query, forwarded) in [
            ("api_key=mykey", None),
            ("page=2&api_key=mykey&sort=asc", Some("page=2&sort=asc")),
            ("api_key=mykey&api%5Fkey=other", None),
        ] {
            match plugin.on_request(request_with_query(query)) {
                Action::Continue(r) => assert_eq!(r.query.as_deref(), forwarded, "{query}"),
                _ => panic!("expected Continue for {query}"),
            }
        }

        let mut plugin: ApiKeyAuth = serde_json::from_value(serde_json::json!({
            "forward_key": true,
            "keys": [{ "key": "sk-test-123", "id": "key1" }]
        }))
        .unwrap();
        match plugin.on_request(request_with_headers(vec![("x-api-key", "sk-test-123")])) {
            Action::Continue(r) => assert_eq!(r.headers.get("x-api-key").unwrap(), "sk-test-123"),
            _ => panic!("expected Continue"),
        }
    }

    // --- unauthorized_response ---

    #[test]
    fn test_unauthorized_response_format() {
        let plugin = test_plugin();
        let resp = plugin.unauthorized_response(&ApiKeyError::MissingKey);
        assert_eq!(resp.status, 401);
        assert_eq!(
            resp.header("content-type").unwrap(),
            "application/problem+json"
        );
        let body: serde_json::Value = serde_json::from_slice(resp.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["type"], "urn:barbacane:error:authentication-failed");
        assert_eq!(body["status"], 401);
    }

    // --- url_decode ---

    #[test]
    fn test_url_decode_percent_encoding() {
        assert_eq!(url_decode("hello%20world"), "hello world");
        assert_eq!(url_decode("a%2Fb"), "a/b");
    }

    #[test]
    fn test_url_decode_plus_as_space() {
        assert_eq!(url_decode("hello+world"), "hello world");
    }

    #[test]
    fn test_url_decode_no_encoding() {
        assert_eq!(url_decode("plain-text"), "plain-text");
    }

    #[test]
    fn test_url_decode_invalid_escape() {
        assert_eq!(url_decode("a%ZZb"), "a%ZZb");
    }

    // --- config deserialization ---

    #[test]
    fn test_config_defaults() {
        let plugin: ApiKeyAuth = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(plugin.key_location, "header");
        assert_eq!(plugin.header_name, "X-API-Key");
        assert_eq!(plugin.query_param, "api_key");
        assert!(!plugin.forward_key);
        assert!(plugin.keys.is_empty());
    }

    #[test]
    fn test_config_custom_header() {
        let plugin: ApiKeyAuth = serde_json::from_value(serde_json::json!({
            "header_name": "Authorization",
            "keys": [{ "key": "Bearer tok", "id": "t1" }]
        }))
        .unwrap();
        assert_eq!(plugin.header_name, "Authorization");
    }

    // --- on_response passthrough ---

    #[test]
    fn test_on_response_passthrough() {
        let mut plugin = test_plugin();
        let resp = Response::new(200).with_body(b"ok".to_vec());
        let result = plugin.on_response(resp);
        assert_eq!(result.status, 200);
        assert_eq!(result.body_str(), Some("ok"));
    }
}
