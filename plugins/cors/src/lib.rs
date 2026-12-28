//! CORS middleware plugin for Barbacane API gateway.
//!
//! Implements Cross-Origin Resource Sharing (CORS) per the Fetch specification.
//! Handles preflight OPTIONS requests and adds appropriate CORS headers to responses.

use barbacane_plugin_sdk::context;
use barbacane_plugin_sdk::log::log as log_message;
use barbacane_plugin_sdk::log::Level;
use barbacane_plugin_sdk::prelude::*;
use serde::Deserialize;
use std::collections::BTreeMap;

/// CORS middleware configuration.
#[barbacane_middleware]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cors {
    /// Allowed origins. Use ["*"] to allow any origin.
    /// Default: [] (no origins allowed)
    #[serde(default)]
    allowed_origins: Vec<String>,

    /// Allowed HTTP methods.
    /// Default: ["GET", "POST"]
    #[serde(default = "default_methods")]
    allowed_methods: Vec<String>,

    /// Allowed request headers.
    /// Default: [] (only simple headers allowed)
    #[serde(default)]
    allowed_headers: Vec<String>,

    /// Headers to expose to the client.
    /// Default: []
    #[serde(default)]
    expose_headers: Vec<String>,

    /// Max age for preflight cache in seconds.
    /// Default: 3600 (1 hour)
    #[serde(default = "default_max_age")]
    max_age: u32,

    /// Whether to allow credentials (cookies, auth headers).
    /// Default: false
    #[serde(default)]
    allow_credentials: bool,
}

fn default_methods() -> Vec<String> {
    vec!["GET".to_string(), "POST".to_string()]
}

fn default_max_age() -> u32 {
    3600
}

impl Cors {
    /// Handle incoming request - check for preflight and validate origin.
    pub fn on_request(&mut self, req: Request) -> Action<Request> {
        let origin = match req.headers.get("origin") {
            Some(o) => o.clone(),
            None => {
                // No Origin header - not a CORS request, pass through
                return Action::Continue(req);
            }
        };

        // A literal `*` with credentials is invalid per the Fetch spec; warn so
        // the misconfiguration is visible (behavior already fails closed above).
        if self.allow_credentials && self.allowed_origins.iter().any(|o| o == "*") {
            log_message(
                Level::Debug,
                "CORS: allowed_origins contains '*' with allow_credentials=true; \
                 the wildcard is ignored. List explicit origins instead.",
            );
        }

        let preflight = req.method.eq_ignore_ascii_case("OPTIONS")
            && req.headers.contains_key("access-control-request-method");

        // An origin outside the list gets no CORS headers, as the Fetch model
        // has it: a browser then refuses the response to the page, and a
        // same-origin or non-browser client is unaffected. A preflight from
        // such an origin is refused outright, as it exists only to ask.
        if !self.is_origin_allowed(&origin) {
            log_message(
                Level::Info,
                &format!("CORS: origin not allowed: {}", origin),
            );
            if preflight {
                return Action::ShortCircuit(self.forbidden_response(&origin));
            }
            return Action::Continue(req);
        }

        if preflight {
            let requested_method = req
                .headers
                .get("access-control-request-method")
                .cloned()
                .unwrap_or_default();
            return Action::ShortCircuit(self.preflight_response(&origin, &requested_method, &req));
        }

        // Regular CORS request: stash the validated origin in request context so
        // on_response can reflect it (the response itself carries no Origin).
        context::set("cors.origin", &origin);
        Action::Continue(req)
    }

    /// Add CORS headers to response.
    pub fn on_response(&mut self, mut resp: Response) -> Response {
        let origin = context::get("cors.origin");
        // The policy decides every CORS header: none the upstream set stays,
        // which could make the response readable from an origin, or with
        // credentials, the policy refuses.
        let upstream_cors: Vec<String> = resp
            .headers
            .keys()
            .filter(|name| name.starts_with("access-control-"))
            .cloned()
            .collect();
        for name in upstream_cors {
            resp.remove_header(&name);
        }
        if !self.wildcard_active() && origin.is_none() {
            // No origin, or a refused one: no CORS header. The same URL
            // answers an allowed origin with CORS headers, so a shared cache
            // must not serve this response to one.
            vary_on_origin(&mut resp);
            return resp;
        }
        if self.wildcard_active() {
            // Non-credentialed wildcard: a constant `*` works without the origin.
            resp.set_header("access-control-allow-origin", "*");
        } else if let Some(origin) = origin {
            // Reflect the specific origin validated in on_request, and Vary on it
            // so caches don't serve one origin's response to another.
            resp.set_header(
                "access-control-allow-origin",
                self.allow_origin_value(&origin),
            );
            vary_on_origin(&mut resp);
        }

        // Expose headers if configured
        if !self.expose_headers.is_empty() {
            resp.set_header(
                "access-control-expose-headers",
                self.expose_headers.join(", "),
            );
        }

        // Credentials
        if self.allow_credentials {
            resp.set_header("access-control-allow-credentials", "true");
        }

        resp
    }

    /// Whether a literal `*` wildcard is in effect. Per the Fetch spec, `*` is
    /// incompatible with credentials, so when `allow_credentials` is set the
    /// wildcard is ignored entirely and only explicit origins may match.
    fn wildcard_active(&self) -> bool {
        !self.allow_credentials && self.allowed_origins.iter().any(|o| o == "*")
    }

    /// Check if the origin is allowed.
    fn is_origin_allowed(&self, origin: &str) -> bool {
        if self.allowed_origins.is_empty() {
            return false;
        }

        // `*` allows any origin, but never together with credentials.
        if self.wildcard_active() {
            return true;
        }

        // Otherwise require an explicit exact or suffix-wildcard match. Note a
        // bare "*" entry does NOT match here, so `["*"]` + credentials denies
        // rather than reflecting an arbitrary origin with credentials.
        self.allowed_origins
            .iter()
            .filter(|allowed| *allowed != "*")
            .any(|allowed| allowed == origin || self.matches_wildcard_origin(allowed, origin))
    }

    /// The value to emit in `Access-Control-Allow-Origin` for an already-validated
    /// origin: `*` only in non-credentialed wildcard mode, otherwise the specific
    /// origin echoed back (required when credentials are allowed).
    fn allow_origin_value(&self, origin: &str) -> String {
        if self.wildcard_active() {
            "*".to_string()
        } else {
            origin.to_string()
        }
    }

    /// Check if origin matches a wildcard pattern like "*.example.com": its
    /// host is one or more labels followed by `.example.com`, and its scheme is
    /// the pattern's, `https` when the pattern names none.
    fn matches_wildcard_origin(&self, pattern: &str, origin: &str) -> bool {
        let (scheme, pattern_host) = pattern.split_once("://").unwrap_or(("https", pattern));
        let Some(domain) = pattern_host.strip_prefix("*.") else {
            return false;
        };
        let Some((origin_scheme, host)) = origin.split_once("://") else {
            return false;
        };
        if !origin_scheme.eq_ignore_ascii_case(scheme) {
            return false;
        }
        host.strip_suffix(domain)
            .and_then(|labels| labels.strip_suffix('.'))
            .is_some_and(|labels| !labels.is_empty())
    }

    /// Check if the requested method is allowed.
    fn is_method_allowed(&self, method: &str) -> bool {
        self.allowed_methods
            .iter()
            .any(|m| m.eq_ignore_ascii_case(method))
    }

    /// Check if all requested headers are allowed.
    /// Whether every header a preflight names may be sent: a CORS-safelisted
    /// name always (a browser names one whose value is not safelisted, such as
    /// `content-type: application/json`), any other one when
    /// `allowed_headers` lists it or `*`.
    fn are_headers_allowed(&self, requested_headers: &str) -> bool {
        // Check each requested header
        for header in requested_headers.split(',') {
            let header = header.trim().to_lowercase();
            if header.is_empty() {
                continue;
            }

            // Simple headers are always allowed
            if is_simple_header(&header) {
                continue;
            }

            // Check against allowed headers
            let allowed = self
                .allowed_headers
                .iter()
                .any(|h| h.eq_ignore_ascii_case(&header) || h == "*");

            if !allowed {
                return false;
            }
        }
        true
    }

    /// Generate preflight response.
    fn preflight_response(&self, origin: &str, requested_method: &str, req: &Request) -> Response {
        let mut headers = BTreeMap::new();

        // Check if the requested method is allowed
        if !self.is_method_allowed(requested_method) {
            log_message(
                Level::Info,
                &format!("CORS: method not allowed: {}", requested_method),
            );
            return self.forbidden_response(origin);
        }

        // Check if requested headers are allowed
        let requested_headers = req
            .headers
            .get("access-control-request-headers")
            .map(|h| h.as_str())
            .unwrap_or("");

        if !self.are_headers_allowed(requested_headers) {
            log_message(
                Level::Info,
                &format!("CORS: headers not allowed: {}", requested_headers),
            );
            return self.forbidden_response(origin);
        }

        // Set origin header (never `*` when credentials are allowed)
        headers.insert(
            "access-control-allow-origin".to_string(),
            vec![self.allow_origin_value(origin)],
        );

        // Allow methods
        headers.insert(
            "access-control-allow-methods".to_string(),
            vec![self.allowed_methods.join(", ")],
        );

        // Allow headers: the ones the preflight names, all admitted above, so
        // the browser finds each of them; without any, the configured list.
        let requested: Vec<&str> = requested_headers
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        if !requested.is_empty() {
            headers.insert(
                "access-control-allow-headers".to_string(),
                vec![requested.join(", ")],
            );
        } else if !self.allowed_headers.is_empty() {
            headers.insert(
                "access-control-allow-headers".to_string(),
                vec![self.allowed_headers.join(", ")],
            );
        }

        // Max age
        headers.insert(
            "access-control-max-age".to_string(),
            vec![self.max_age.to_string()],
        );

        // Credentials
        if self.allow_credentials {
            headers.insert(
                "access-control-allow-credentials".to_string(),
                vec!["true".to_string()],
            );
        }

        // Vary header for caching
        headers.insert(
            "vary".to_string(),
            vec![
                "Origin, Access-Control-Request-Method, Access-Control-Request-Headers".to_string(),
            ],
        );

        Response::new(204).with_headers(headers)
    }

    /// Generate forbidden response for invalid CORS request.
    fn forbidden_response(&self, origin: &str) -> Response {
        let mut resp = ProblemDetails::new(
            403,
            "urn:barbacane:error:cors-not-allowed",
            "CORS Not Allowed",
        )
        .detail(format!("Origin '{}' is not allowed by CORS policy", origin))
        .into_response();
        resp.set_header("vary", "Origin");
        resp
    }
}

/// Add `Origin` to the response's `Vary`, keeping what the upstream varies on.
/// A `Vary` that already names it, or `*`, is left as it is.
fn vary_on_origin(resp: &mut Response) {
    let varies = resp
        .header_values("vary")
        .iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|token| token == "*" || token.eq_ignore_ascii_case("origin"));
    if !varies {
        resp.append_header("vary", "Origin");
    }
}

/// Check if a header is a CORS simple header.
fn is_simple_header(header: &str) -> bool {
    matches!(
        header,
        "accept" | "accept-language" | "content-language" | "content-type"
    )
}

/// Native mock context for tests.
#[cfg(not(target_arch = "wasm32"))]
mod mock_host {
    #[cfg(test)]
    pub fn reset() {
        super::context::clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_cors(allowed_origins: Vec<String>) -> Cors {
        Cors {
            allowed_origins,
            allowed_methods: vec!["GET".to_string(), "POST".to_string()],
            allowed_headers: vec![],
            expose_headers: vec![],
            max_age: 3600,
            allow_credentials: false,
        }
    }

    fn create_request(method: &str, origin: Option<&str>) -> Request {
        let mut headers = BTreeMap::new();
        if let Some(o) = origin {
            headers.insert("origin".to_string(), o.to_string());
        }

        Request::new(method.to_string(), "/test")
            .with_client_ip("127.0.0.1")
            .with_headers(headers)
    }

    #[test]
    fn test_is_origin_allowed_exact_match() {
        let cors = create_test_cors(vec!["https://example.com".to_string()]);
        assert!(cors.is_origin_allowed("https://example.com"));
        assert!(!cors.is_origin_allowed("https://other.com"));
    }

    #[test]
    fn test_is_origin_allowed_wildcard() {
        let cors = create_test_cors(vec!["*".to_string()]);
        assert!(cors.is_origin_allowed("https://example.com"));
        assert!(cors.is_origin_allowed("https://any-domain.com"));
        assert!(cors.is_origin_allowed("http://localhost:3000"));
    }

    #[test]
    fn test_is_origin_allowed_multiple_origins() {
        let cors = create_test_cors(vec![
            "https://example.com".to_string(),
            "https://test.com".to_string(),
        ]);
        assert!(cors.is_origin_allowed("https://example.com"));
        assert!(cors.is_origin_allowed("https://test.com"));
        assert!(!cors.is_origin_allowed("https://other.com"));
    }

    #[test]
    fn test_is_origin_allowed_empty_list() {
        let cors = create_test_cors(vec![]);
        assert!(!cors.is_origin_allowed("https://example.com"));
        assert!(!cors.is_origin_allowed("*"));
    }

    #[test]
    fn test_matches_wildcard_origin_https() {
        let cors = create_test_cors(vec!["*.example.com".to_string()]);
        assert!(cors.matches_wildcard_origin("*.example.com", "https://sub.example.com"));
        assert!(cors.matches_wildcard_origin("*.example.com", "https://api.example.com"));
        assert!(!cors.matches_wildcard_origin("*.example.com", "https://example.com"));
        assert!(!cors.matches_wildcard_origin("*.example.com", "https://other.com"));
    }

    /// A pattern without a scheme admits `https` origins only; one with a
    /// scheme admits that scheme.
    #[test]
    fn a_wildcard_matches_the_pattern_scheme() {
        let cors = create_test_cors(vec![]);
        assert!(!cors.matches_wildcard_origin("*.example.com", "http://sub.example.com"));
        assert!(cors.matches_wildcard_origin("https://*.example.com", "https://sub.example.com"));
        assert!(!cors.matches_wildcard_origin("https://*.example.com", "http://sub.example.com"));
        assert!(cors.matches_wildcard_origin("http://*.example.com", "http://sub.example.com"));
        assert!(!cors.matches_wildcard_origin("http://*.example.com", "https://sub.example.com"));
        assert!(!cors.matches_wildcard_origin("*.example.com", "sub.example.com"));
    }

    #[test]
    fn a_wildcard_matches_whole_labels_only() {
        let cors = create_test_cors(vec!["*.example.com".to_string()]);
        assert!(!cors.matches_wildcard_origin("*.example.com", "https://evilexample.com"));
        assert!(!cors.matches_wildcard_origin("*.example.com", "http://evilexample.com"));
        assert!(!cors.matches_wildcard_origin("*.example.com", "https://.example.com"));
        assert!(cors.matches_wildcard_origin("*.example.com", "https://a.b.example.com"));
        assert!(!cors.is_origin_allowed("https://evilexample.com"));
    }

    #[test]
    fn test_matches_wildcard_origin_http() {
        let cors = create_test_cors(vec!["http://*.example.com".to_string()]);
        assert!(cors.matches_wildcard_origin("http://*.example.com", "http://sub.example.com"));
        assert!(cors.matches_wildcard_origin("http://*.example.com", "http://api.example.com"));
        assert!(!cors.matches_wildcard_origin("http://*.example.com", "http://example.com"));
    }

    #[test]
    fn test_matches_wildcard_origin_no_wildcard() {
        let cors = create_test_cors(vec!["https://example.com".to_string()]);
        assert!(!cors.matches_wildcard_origin("https://example.com", "https://sub.example.com"));
    }

    #[test]
    fn test_is_origin_allowed_with_wildcard_pattern() {
        let cors = create_test_cors(vec!["*.example.com".to_string()]);
        assert!(cors.is_origin_allowed("https://sub.example.com"));
        assert!(!cors.is_origin_allowed("http://api.example.com"));
        assert!(!cors.is_origin_allowed("https://example.com"));
        assert!(!cors.is_origin_allowed("https://other.com"));
    }

    #[test]
    fn test_is_method_allowed_case_insensitive() {
        let cors = create_test_cors(vec!["*".to_string()]);
        assert!(cors.is_method_allowed("GET"));
        assert!(cors.is_method_allowed("get"));
        assert!(cors.is_method_allowed("Get"));
        assert!(cors.is_method_allowed("POST"));
        assert!(cors.is_method_allowed("post"));
        assert!(!cors.is_method_allowed("DELETE"));
    }

    #[test]
    fn test_is_method_allowed_custom_methods() {
        let mut cors = create_test_cors(vec!["*".to_string()]);
        cors.allowed_methods = vec!["GET".to_string(), "POST".to_string(), "PUT".to_string()];
        assert!(cors.is_method_allowed("PUT"));
        assert!(cors.is_method_allowed("put"));
        assert!(!cors.is_method_allowed("DELETE"));
    }

    #[test]
    fn test_are_headers_allowed_empty_config() {
        let cors = create_test_cors(vec!["*".to_string()]);
        assert!(cors.are_headers_allowed(""));
        assert!(!cors.are_headers_allowed("x-custom-header"));
    }

    #[test]
    fn test_are_headers_allowed_simple_headers() {
        let mut cors = create_test_cors(vec!["*".to_string()]);
        cors.allowed_headers = vec!["x-custom".to_string()];
        assert!(cors.are_headers_allowed("accept"));
        assert!(cors.are_headers_allowed("content-type"));
        assert!(cors.are_headers_allowed("accept-language"));
        assert!(cors.are_headers_allowed("content-language"));
    }

    /// Without `allowed_headers`, a preflight naming a safelisted header is
    /// admitted and the header echoed; any other is refused.
    #[test]
    fn a_default_preflight_admits_safelisted_names_and_echoes_them() {
        mock_host::reset();
        let preflight = |requested: &str| {
            let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
            let mut req = create_request("OPTIONS", Some("https://example.com"));
            req.headers.insert(
                "access-control-request-method".to_string(),
                "POST".to_string(),
            );
            req.headers.insert(
                "access-control-request-headers".to_string(),
                requested.to_string(),
            );
            match cors.on_request(req) {
                Action::ShortCircuit(response) => response,
                _ => panic!("Expected ShortCircuit, got Continue"),
            }
        };

        let response = preflight("content-type");
        assert_eq!(response.status, 204);
        assert_eq!(
            response.header("access-control-allow-headers"),
            Some("content-type")
        );
        assert_eq!(preflight("x-custom").status, 403);
    }

    /// With a list, a safelisted header the preflight names is echoed beside
    /// the listed ones.
    #[test]
    fn a_preflight_echoes_every_header_it_names() {
        mock_host::reset();
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        cors.allowed_headers = vec!["Authorization".to_string()];
        let mut req = create_request("OPTIONS", Some("https://example.com"));
        req.headers.insert(
            "access-control-request-method".to_string(),
            "POST".to_string(),
        );
        req.headers.insert(
            "access-control-request-headers".to_string(),
            "authorization,content-type".to_string(),
        );
        match cors.on_request(req) {
            Action::ShortCircuit(response) => {
                assert_eq!(response.status, 204);
                assert_eq!(
                    response.header("access-control-allow-headers"),
                    Some("authorization, content-type")
                );
            }
            _ => panic!("Expected ShortCircuit, got Continue"),
        }
    }

    #[test]
    fn test_are_headers_allowed_custom_headers() {
        let mut cors = create_test_cors(vec!["*".to_string()]);
        cors.allowed_headers = vec!["x-custom".to_string(), "authorization".to_string()];
        assert!(cors.are_headers_allowed("x-custom"));
        assert!(cors.are_headers_allowed("X-Custom"));
        assert!(cors.are_headers_allowed("authorization"));
        assert!(!cors.are_headers_allowed("x-other"));
    }

    #[test]
    fn test_are_headers_allowed_wildcard() {
        let mut cors = create_test_cors(vec!["*".to_string()]);
        cors.allowed_headers = vec!["*".to_string()];
        assert!(cors.are_headers_allowed("x-custom-header"));
        assert!(cors.are_headers_allowed("authorization"));
        assert!(cors.are_headers_allowed("any-header"));
    }

    #[test]
    fn test_are_headers_allowed_multiple_requested() {
        let mut cors = create_test_cors(vec!["*".to_string()]);
        cors.allowed_headers = vec!["x-custom".to_string(), "authorization".to_string()];
        assert!(cors.are_headers_allowed("x-custom, authorization"));
        assert!(cors.are_headers_allowed("x-custom, accept"));
        assert!(!cors.are_headers_allowed("x-custom, x-other"));
    }

    #[test]
    fn test_is_simple_header() {
        assert!(is_simple_header("accept"));
        assert!(is_simple_header("accept-language"));
        assert!(is_simple_header("content-language"));
        assert!(is_simple_header("content-type"));
        assert!(!is_simple_header("authorization"));
        assert!(!is_simple_header("x-custom"));
    }

    #[test]
    fn test_forbidden_response_format() {
        let cors = create_test_cors(vec!["https://allowed.com".to_string()]);
        let response = cors.forbidden_response("https://not-allowed.com");

        assert_eq!(response.status, 403);
        assert_eq!(
            response.header("content-type"),
            Some("application/problem+json")
        );
        assert_eq!(response.header("vary"), Some("Origin"));

        let body = String::from_utf8(response.body.expect("Response should have a body")).unwrap();
        assert!(body.contains("urn:barbacane:error:cors-not-allowed"));
        assert!(body.contains("CORS Not Allowed"));
        assert!(body.contains("403"));
        assert!(body.contains("https://not-allowed.com"));
    }

    #[test]
    fn test_on_request_no_origin_passthrough() {
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        let req = create_request("GET", None);

        match cors.on_request(req) {
            Action::Continue(returned_req) => {
                assert_eq!(returned_req.method, "GET");
                assert_eq!(returned_req.path, "/test");
            }
            _ => panic!("Expected Continue, got ShortCircuit"),
        }
    }

    #[test]
    fn test_on_request_allowed_origin() {
        mock_host::reset();
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        let req = create_request("GET", Some("https://example.com"));

        match cors.on_request(req) {
            Action::Continue(returned_req) => {
                assert_eq!(returned_req.method, "GET");
                // The validated origin is stashed in context for on_response.
                assert_eq!(
                    context::get("cors.origin"),
                    Some("https://example.com".to_string())
                );
            }
            _ => panic!("Expected Continue, got ShortCircuit"),
        }
    }

    // PL-3 regression: `*` with credentials must NOT allow an arbitrary origin:
    // the request passes with no origin recorded, so the response carries no
    // CORS headers.
    #[test]
    fn wildcard_with_credentials_denies_arbitrary_origin() {
        context::clear();
        let mut cors = create_test_cors(vec!["*".to_string()]);
        cors.allow_credentials = true;
        assert!(!cors.is_origin_allowed("https://evil.com"));
        match cors.on_request(create_request("GET", Some("https://evil.com"))) {
            Action::Continue(_) => assert_eq!(context::get("cors.origin"), None),
            _ => panic!("a request from an unlisted origin passes through"),
        }
        let resp = cors.on_response(Response::text(200, BTreeMap::new(), ""));
        assert!(!resp.headers.contains_key("access-control-allow-origin"));
    }

    // With credentials, an explicitly-listed origin is allowed and echoed back
    // specifically (never `*`).
    #[test]
    fn credentials_echo_specific_origin_on_response() {
        mock_host::reset();
        let mut cors = create_test_cors(vec!["https://app.example.com".to_string()]);
        cors.allow_credentials = true;
        let _ = cors.on_request(create_request("GET", Some("https://app.example.com")));
        let resp = cors.on_response(Response::new(200));
        assert_eq!(
            resp.header("access-control-allow-origin"),
            Some("https://app.example.com")
        );
        assert_eq!(resp.header("vary"), Some("Origin"));
        assert_eq!(
            resp.header("access-control-allow-credentials"),
            Some("true")
        );
    }

    /// A request from an unlisted origin passes through with no CORS headers.
    #[test]
    fn test_on_request_disallowed_origin() {
        context::clear();
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        let req = create_request("GET", Some("https://evil.com"));

        match cors.on_request(req) {
            Action::Continue(_) => assert_eq!(context::get("cors.origin"), None),
            _ => panic!("Expected Continue, got ShortCircuit"),
        }
        let resp = cors.on_response(Response::text(200, BTreeMap::new(), ""));
        assert!(!resp.headers.contains_key("access-control-allow-origin"));
        // Varies on Origin, so a cache keeps it from an allowed origin.
        assert_eq!(resp.header_values("vary"), vec!["Origin"]);
    }

    /// A request without an Origin gets no CORS headers and `Vary: Origin`,
    /// so a cache in front does not serve it to a cross-origin request.
    #[test]
    fn a_response_without_cors_headers_varies_on_origin() {
        context::clear();
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        match cors.on_request(create_request("GET", None)) {
            Action::Continue(_) => {}
            _ => panic!("Expected Continue"),
        }
        let resp = cors.on_response(Response::text(200, BTreeMap::new(), ""));
        assert!(!resp.headers.contains_key("access-control-allow-origin"));
        assert_eq!(resp.header_values("vary"), vec!["Origin"]);
    }

    /// For an allowed origin, the upstream's CORS headers give way to the
    /// policy's: an upstream `Access-Control-Allow-Credentials: true` does
    /// not reach the client when the policy does not allow credentials.
    #[test]
    fn the_upstream_cors_headers_give_way_to_the_policy() {
        context::clear();
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        match cors.on_request(create_request("GET", Some("https://example.com"))) {
            Action::Continue(_) => {}
            _ => panic!("Expected Continue"),
        }
        let mut upstream = BTreeMap::new();
        upstream.insert(
            "access-control-allow-credentials".to_string(),
            vec!["true".to_string()],
        );
        upstream.insert(
            "access-control-expose-headers".to_string(),
            vec!["x-internal-token".to_string()],
        );
        let resp = cors.on_response(Response::text(200, upstream, ""));
        assert_eq!(
            resp.header_values("access-control-allow-origin"),
            vec!["https://example.com"]
        );
        assert!(!resp
            .headers
            .contains_key("access-control-allow-credentials"));
        assert!(!resp.headers.contains_key("access-control-expose-headers"));
    }

    /// A preflight from an unlisted origin is refused.
    #[test]
    fn preflight_from_a_disallowed_origin_is_refused() {
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        let mut req = create_request("OPTIONS", Some("https://evil.com"));
        req.headers.insert(
            "access-control-request-method".to_string(),
            "GET".to_string(),
        );

        match cors.on_request(req) {
            Action::ShortCircuit(response) => {
                assert_eq!(response.status, 403);
                let body =
                    String::from_utf8(response.body.expect("Response should have a body")).unwrap();
                assert!(body.contains("https://evil.com"));
            }
            _ => panic!("Expected ShortCircuit, got Continue"),
        }
    }

    #[test]
    fn test_on_request_preflight_valid_method() {
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        let mut req = create_request("OPTIONS", Some("https://example.com"));
        req.headers.insert(
            "access-control-request-method".to_string(),
            "POST".to_string(),
        );

        match cors.on_request(req) {
            Action::ShortCircuit(response) => {
                assert_eq!(response.status, 204);
                assert_eq!(
                    response.header("access-control-allow-origin"),
                    Some("https://example.com")
                );
                assert!(response
                    .headers
                    .contains_key("access-control-allow-methods"));
            }
            _ => panic!("Expected ShortCircuit, got Continue"),
        }
    }

    #[test]
    fn test_on_request_preflight_invalid_method() {
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        let mut req = create_request("OPTIONS", Some("https://example.com"));
        req.headers.insert(
            "access-control-request-method".to_string(),
            "DELETE".to_string(),
        );

        match cors.on_request(req) {
            Action::ShortCircuit(response) => {
                assert_eq!(response.status, 403);
            }
            _ => panic!("Expected ShortCircuit, got Continue"),
        }
    }

    #[test]
    fn test_on_request_preflight_with_headers() {
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        cors.allowed_headers = vec!["authorization".to_string()];
        let mut req = create_request("OPTIONS", Some("https://example.com"));
        req.headers.insert(
            "access-control-request-method".to_string(),
            "POST".to_string(),
        );
        req.headers.insert(
            "access-control-request-headers".to_string(),
            "authorization".to_string(),
        );

        match cors.on_request(req) {
            Action::ShortCircuit(response) => {
                assert_eq!(response.status, 204);
                assert_eq!(
                    response.header("access-control-allow-headers"),
                    Some("authorization")
                );
            }
            _ => panic!("Expected ShortCircuit, got Continue"),
        }
    }

    #[test]
    fn test_on_response_wildcard_origin() {
        mock_host::reset();
        let mut cors = create_test_cors(vec!["*".to_string()]);
        let response = Response::new(200).with_body(b"test".to_vec());

        let modified = cors.on_response(response);
        assert_eq!(modified.header("access-control-allow-origin"), Some("*"));
    }

    #[test]
    fn test_on_response_with_expose_headers() {
        let mut cors = create_test_cors(vec!["*".to_string()]);
        cors.expose_headers = vec!["x-custom".to_string(), "x-other".to_string()];
        let response = Response::new(200).with_body(b"test".to_vec());

        let modified = cors.on_response(response);
        assert_eq!(
            modified.header("access-control-expose-headers"),
            Some("x-custom, x-other")
        );
    }

    #[test]
    fn test_on_response_with_credentials() {
        mock_host::reset();
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        cors.allow_credentials = true;
        let _ = cors.on_request(create_request("GET", Some("https://example.com")));
        let response = Response::new(200).with_body(b"test".to_vec());

        let modified = cors.on_response(response);
        assert_eq!(
            modified.header("access-control-allow-credentials"),
            Some("true")
        );
    }

    /// With credentials, `*` matches no origin (the Fetch standard forbids
    /// it), so every origin is refused and gets no CORS header.
    #[test]
    fn test_on_response_wildcard_with_credentials_no_wildcard_header() {
        mock_host::reset();
        let mut cors = create_test_cors(vec!["*".to_string()]);
        cors.allow_credentials = true;
        let _ = cors.on_request(create_request("GET", Some("https://app.example")));
        let response = Response::new(200).with_body(b"test".to_vec());

        let modified = cors.on_response(response);
        assert!(!modified
            .headers
            .keys()
            .any(|k| k.starts_with("access-control-")));
    }

    /// A refused origin gets no CORS header, none of the plugin's and none
    /// an upstream set.
    #[test]
    fn a_refused_origin_gets_no_cors_header() {
        mock_host::reset();
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        cors.allow_credentials = true;
        cors.expose_headers = vec!["x-id".to_string()];
        let _ = cors.on_request(create_request("GET", Some("https://evil.example")));
        let upstream = Response::new(200)
            .with_header("access-control-allow-origin", "https://evil.example")
            .with_header("access-control-allow-credentials", "true");

        let modified = cors.on_response(upstream);
        assert!(
            !modified
                .headers
                .keys()
                .any(|k| k.starts_with("access-control-")),
            "{:?}",
            modified.headers
        );
    }

    #[test]
    fn test_preflight_response_format() {
        let cors = create_test_cors(vec!["https://example.com".to_string()]);
        let req = create_request("OPTIONS", Some("https://example.com"));
        let response = cors.preflight_response("https://example.com", "GET", &req);

        assert_eq!(response.status, 204);
        assert_eq!(response.body, None);
        assert_eq!(
            response.header("access-control-allow-origin"),
            Some("https://example.com")
        );
        assert_eq!(
            response.header("access-control-allow-methods"),
            Some("GET, POST")
        );
        assert_eq!(response.header("access-control-max-age"), Some("3600"));
        assert_eq!(
            response.header("vary"),
            Some("Origin, Access-Control-Request-Method, Access-Control-Request-Headers")
        );
    }

    /// A reflected origin is added to the upstream's `Vary`, not put in its
    /// place; one already named, or `*`, is not repeated.
    #[test]
    fn vary_keeps_what_the_upstream_varies_on() {
        let mut upstream = Response::new(200);
        upstream.set_header("vary", "Accept-Encoding");
        vary_on_origin(&mut upstream);
        assert_eq!(
            upstream.header_values("vary"),
            ["Accept-Encoding", "Origin"]
        );

        for already in ["origin", "Accept-Encoding, Origin", "*"] {
            let mut upstream = Response::new(200);
            upstream.set_header("vary", already);
            vary_on_origin(&mut upstream);
            assert_eq!(upstream.header_values("vary"), [already], "{already}");
        }

        let mut bare = Response::new(200);
        vary_on_origin(&mut bare);
        assert_eq!(bare.header_values("vary"), ["Origin"]);
    }

    #[test]
    fn test_preflight_response_with_wildcard() {
        let cors = create_test_cors(vec!["*".to_string()]);
        let req = create_request("OPTIONS", Some("https://example.com"));
        let response = cors.preflight_response("https://example.com", "GET", &req);

        assert_eq!(response.header("access-control-allow-origin"), Some("*"));
    }

    #[test]
    fn test_preflight_response_with_credentials() {
        let mut cors = create_test_cors(vec!["https://example.com".to_string()]);
        cors.allow_credentials = true;
        let req = create_request("OPTIONS", Some("https://example.com"));
        let response = cors.preflight_response("https://example.com", "GET", &req);

        assert_eq!(
            response.header("access-control-allow-credentials"),
            Some("true")
        );
        // Should use specific origin, not wildcard
        assert_eq!(
            response.header("access-control-allow-origin"),
            Some("https://example.com")
        );
    }

    #[test]
    fn test_config_deserialization_defaults() {
        let json = r#"{"allowed_origins": ["https://example.com"]}"#;
        let cors: Cors = serde_json::from_str(json).expect("Failed to deserialize");

        assert_eq!(cors.allowed_origins, vec!["https://example.com"]);
        assert_eq!(cors.allowed_methods, vec!["GET", "POST"]);
        assert_eq!(cors.allowed_headers, Vec::<String>::new());
        assert_eq!(cors.expose_headers, Vec::<String>::new());
        assert_eq!(cors.max_age, 3600);
        assert!(!cors.allow_credentials);
    }

    #[test]
    fn test_config_deserialization_full() {
        let json = r#"{
            "allowed_origins": ["https://example.com", "https://test.com"],
            "allowed_methods": ["GET", "POST", "PUT"],
            "allowed_headers": ["authorization", "x-custom"],
            "expose_headers": ["x-response-time"],
            "max_age": 7200,
            "allow_credentials": true
        }"#;
        let cors: Cors = serde_json::from_str(json).expect("Failed to deserialize");

        assert_eq!(
            cors.allowed_origins,
            vec!["https://example.com", "https://test.com"]
        );
        assert_eq!(cors.allowed_methods, vec!["GET", "POST", "PUT"]);
        assert_eq!(cors.allowed_headers, vec!["authorization", "x-custom"]);
        assert_eq!(cors.expose_headers, vec!["x-response-time"]);
        assert_eq!(cors.max_age, 7200);
        assert!(cors.allow_credentials);
    }

    #[test]
    fn test_config_deserialization_minimal() {
        let json = r#"{"allowed_origins": []}"#;
        let cors: Cors = serde_json::from_str(json).expect("Failed to deserialize");

        assert_eq!(cors.allowed_origins, Vec::<String>::new());
        assert_eq!(cors.allowed_methods, vec!["GET", "POST"]);
        assert_eq!(cors.max_age, 3600);
    }
}
