//! Mock dispatcher plugin for Barbacane API gateway.
//!
//! Returns static responses configured in the OpenAPI spec.
//! Useful for health checks, stubs, and testing.

use barbacane_plugin_sdk::prelude::*;
use serde::Deserialize;
use std::collections::BTreeMap;

/// Mock dispatcher configuration.
#[barbacane_dispatcher]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MockDispatcher {
    /// HTTP status code to return (default: 200).
    #[serde(default = "default_status")]
    status: u16,

    /// Response body to return (default: empty string).
    #[serde(default)]
    body: String,

    /// Additional response headers (BTreeMap to avoid WASI random dependency).
    #[serde(default)]
    headers: BTreeMap<String, String>,

    /// Content-Type header value (default: application/json).
    #[serde(default = "default_content_type")]
    content_type: String,
}

fn default_status() -> u16 {
    200
}

fn default_content_type() -> String {
    "application/json".to_string()
}

impl MockDispatcher {
    /// Handle a request and return the configured response.
    ///
    /// Supports `{{placeholder}}` interpolation in the body:
    /// - `{{request.method}}`, `{{request.path}}`, `{{request.query}}`, `{{request.client_ip}}`
    /// - `{{headers.<name>}}` — request header value
    /// - `{{path_params.<name>}}` — path parameter value
    ///
    /// Values are encoded for the response's `Content-Type`, the configured
    /// header when there is one, else `content_type`: as the inside of a JSON
    /// string for a JSON media type, as HTML text for any other. Unresolved
    /// placeholders are left as-is.
    pub fn dispatch(&mut self, req: Request) -> Response {
        // `content_type` first: a configured header of that name, in any
        // case, replaces it.
        let mut resp = Response::new(self.status).with_header("content-type", &self.content_type);
        for (name, value) in &self.headers {
            resp.set_header(name.as_str(), value.as_str());
        }

        let body = if self.body.is_empty() {
            None
        } else {
            let content_type = resp.header("content-type").unwrap_or_default();
            let encode = if is_json(content_type) {
                escape_json
            } else {
                escape_html
            };
            Some(interpolate(&self.body, &req, encode).into_bytes())
        };

        resp.body = body;
        resp
    }
}

/// Whether `content_type` is `application/json` or a `+json` media type.
fn is_json(content_type: &str) -> bool {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    essence == "application/json" || essence.ends_with("+json")
}

/// `value` as the inside of a JSON string. `<`, `>` and `&` are escaped too,
/// so the body never carries markup.
fn escape_json(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '<' | '>' | '&' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// `value` as HTML text, safe in element content and quoted attributes.
fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Replace `{{...}}` placeholders in `template` with values from `req`,
/// each passed through `encode`.
fn interpolate(template: &str, req: &Request, encode: fn(&str) -> String) -> String {
    let mut result = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find("{{") {
        result.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("}}") {
            let key = after_open[..end].trim();
            if let Some(value) = resolve_placeholder(key, req) {
                result.push_str(&encode(&value));
            } else {
                // Keep unresolved placeholder as-is
                result.push_str(&rest[start..start + 2 + end + 2]);
            }
            rest = &after_open[end + 2..];
        } else {
            // No closing braces — keep the rest as-is
            result.push_str(&rest[start..]);
            rest = "";
        }
    }
    result.push_str(rest);
    result
}

/// Resolve a single placeholder key against the request.
fn resolve_placeholder(key: &str, req: &Request) -> Option<String> {
    if let Some(name) = key.strip_prefix("headers.") {
        // Try exact match, then lowercase
        req.headers
            .get(name)
            .or_else(|| req.headers.get(&name.to_lowercase()))
            .cloned()
    } else if let Some(name) = key.strip_prefix("path_params.") {
        req.path_params.get(name).cloned()
    } else {
        match key {
            "request.method" => Some(req.method.clone()),
            "request.path" => Some(req.path.clone()),
            "request.query" => req.query.clone(),
            "request.client_ip" => Some(req.client_ip.clone()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_request() -> Request {
        Request::new("GET", "/test").with_client_ip("127.0.0.1")
    }

    #[test]
    fn test_default_config() {
        let plugin: MockDispatcher = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(plugin.status, 200);
        assert_eq!(plugin.body, "");
        assert!(plugin.headers.is_empty());
        assert_eq!(plugin.content_type, "application/json");
    }

    /// A configured header is one field, in lower case, whatever case its
    /// name is written in; a configured `Content-Type` replaces
    /// `content_type`.
    #[test]
    fn configured_headers_are_one_field_each_in_lower_case() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "headers": {"Content-Type": "text/plain", "Cache-Control": "no-cache"}
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.header_values("content-type"), ["text/plain"]);
        assert_eq!(resp.header_values("cache-control"), ["no-cache"]);
        assert!(resp.headers.keys().all(|k| *k == k.to_ascii_lowercase()));
    }

    #[test]
    fn test_dispatch_default_response() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({})).unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("content-type").unwrap(), "application/json");
        assert!(resp.body.is_none());
    }

    #[test]
    fn test_dispatch_custom_body() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "{\"message\":\"hello\"}"
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.body_str(), Some("{\"message\":\"hello\"}"));
    }

    #[test]
    fn test_dispatch_custom_status() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "status": 201,
            "body": "created"
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.status, 201);
    }

    #[test]
    fn test_dispatch_custom_headers() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "headers": { "x-custom": "value" }
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.header("x-custom").unwrap(), "value");
        assert_eq!(resp.header("content-type").unwrap(), "application/json");
    }

    #[test]
    fn test_dispatch_custom_content_type() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "content_type": "text/plain",
            "body": "hello"
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.header("content-type").unwrap(), "text/plain");
    }

    #[test]
    fn test_dispatch_static_body_unchanged() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "status": 200,
            "body": "static"
        }))
        .unwrap();
        let mut req = test_request();
        req.method = "POST".to_string();
        req.body = Some(b"request body".to_vec());
        let resp = plugin.dispatch(req);
        assert_eq!(resp.body_str(), Some("static"));
    }

    #[test]
    fn test_empty_body_returns_none() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": ""
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert!(resp.body.is_none());
    }

    // --- interpolation ---

    #[test]
    fn test_interpolate_request_method() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "method={{request.method}}"
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.body_str(), Some("method=GET"));
    }

    #[test]
    fn test_interpolate_request_path() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "path={{request.path}}"
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.body_str(), Some("path=/test"));
    }

    #[test]
    fn test_interpolate_request_client_ip() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "ip={{request.client_ip}}"
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.body_str(), Some("ip=127.0.0.1"));
    }

    fn mock(body: &str, content_type: &str) -> MockDispatcher {
        serde_json::from_value(serde_json::json!({ "body": body, "content_type": content_type }))
            .unwrap()
    }

    fn request_with_name(name: &str) -> Request {
        let mut req = test_request();
        req.path_params.insert("name".to_string(), name.to_string());
        req
    }

    #[test]
    fn a_value_in_html_is_escaped() {
        let mut plugin = mock(
            "<p>Hello {{path_params.name}}</p>",
            "text/html; charset=utf-8",
        );
        let resp = plugin.dispatch(request_with_name("<script>alert('x')</script>&\""));
        assert_eq!(
            resp.body_str(),
            Some("<p>Hello &lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;&amp;&quot;</p>")
        );
    }

    #[test]
    fn a_value_in_json_stays_inside_its_string() {
        let mut plugin = mock(r#"{"name":"{{path_params.name}}"}"#, "application/json");
        let value = r#"x","admin":true,"y":"<b>"#;
        let resp = plugin.dispatch(request_with_name(value));
        let body: serde_json::Value = serde_json::from_slice(resp.body.as_ref().unwrap())
            .expect("still one valid JSON object");
        assert_eq!(body, serde_json::json!({ "name": value }));
        assert!(!resp.body_str().unwrap().contains('<'));
    }

    #[test]
    fn a_value_in_another_media_type_is_escaped_as_html() {
        let mut plugin = mock("{{path_params.name}}", "text/plain");
        let resp = plugin.dispatch(request_with_name("<svg onload=x>"));
        assert_eq!(resp.body_str(), Some("&lt;svg onload=x&gt;"));
    }

    /// A configured `Content-Type` header, which replaces `content_type`,
    /// chooses the encoding too: an HTML page is escaped as HTML, so a value
    /// cannot leave an attribute.
    #[test]
    fn the_sent_content_type_chooses_the_encoding() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "<a title=\"{{path_params.name}}\">x</a>",
            "headers": { "Content-Type": "text/html" },
        }))
        .unwrap();
        let resp = plugin.dispatch(request_with_name("\" onmouseover=\"alert(1)"));
        assert_eq!(resp.header("content-type"), Some("text/html"));
        assert_eq!(
            resp.body_str(),
            Some("<a title=\"&quot; onmouseover=&quot;alert(1)\">x</a>")
        );
    }

    #[test]
    fn test_interpolate_request_query() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "q={{request.query}}"
        }))
        .unwrap();
        let mut req = test_request();
        req.query = Some("foo=bar".to_string());
        let resp = plugin.dispatch(req);
        assert_eq!(resp.body_str(), Some("q=foo=bar"));
    }

    #[test]
    fn test_interpolate_request_query_missing() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "q={{request.query}}"
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.body_str(), Some("q={{request.query}}"));
    }

    #[test]
    fn test_interpolate_headers() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "consumer={{headers.x-auth-consumer}}"
        }))
        .unwrap();
        let mut req = test_request();
        req.headers
            .insert("x-auth-consumer".to_string(), "alice".to_string());
        let resp = plugin.dispatch(req);
        assert_eq!(resp.body_str(), Some("consumer=alice"));
    }

    #[test]
    fn test_interpolate_headers_case_insensitive() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "key={{headers.X-Auth-Key-Name}}"
        }))
        .unwrap();
        let mut req = test_request();
        req.headers
            .insert("x-auth-key-name".to_string(), "prod-key".to_string());
        let resp = plugin.dispatch(req);
        assert_eq!(resp.body_str(), Some("key=prod-key"));
    }

    #[test]
    fn test_interpolate_path_params() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "{\"id\": \"{{path_params.userId}}\"}"
        }))
        .unwrap();
        let mut req = test_request();
        req.path_params
            .insert("userId".to_string(), "42".to_string());
        let resp = plugin.dispatch(req);
        assert_eq!(resp.body_str(), Some("{\"id\": \"42\"}"));
    }

    #[test]
    fn test_interpolate_multiple_placeholders() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "{{request.method}} {{request.path}} by {{headers.x-auth-consumer}}"
        }))
        .unwrap();
        let mut req = test_request();
        req.headers
            .insert("x-auth-consumer".to_string(), "bob".to_string());
        let resp = plugin.dispatch(req);
        assert_eq!(resp.body_str(), Some("GET /test by bob"));
    }

    #[test]
    fn test_interpolate_unresolved_kept_as_is() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "val={{unknown.key}}"
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.body_str(), Some("val={{unknown.key}}"));
    }

    #[test]
    fn test_interpolate_unclosed_braces() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "val={{request.method"
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.body_str(), Some("val={{request.method"));
    }

    #[test]
    fn test_interpolate_whitespace_in_placeholder() {
        let mut plugin: MockDispatcher = serde_json::from_value(serde_json::json!({
            "body": "m={{ request.method }}"
        }))
        .unwrap();
        let resp = plugin.dispatch(test_request());
        assert_eq!(resp.body_str(), Some("m=GET"));
    }
}
