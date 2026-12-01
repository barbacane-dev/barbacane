//! HTTP redirect middleware plugin for Barbacane API gateway.
//!
//! Redirects requests based on configurable path rules.
//! Supports exact path matching, prefix matching with path rewriting,
//! and query string preservation.

use barbacane_plugin_sdk::prelude::*;
use serde::Deserialize;
use std::collections::BTreeMap;

/// HTTP redirect middleware configuration.
#[barbacane_middleware]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Redirect {
    /// Default HTTP status code for redirects.
    #[serde(default = "default_status_code")]
    status_code: u16,

    /// Whether to preserve the original query string in redirects.
    #[serde(default = "default_preserve_query")]
    preserve_query: bool,

    /// Redirect rules evaluated in order. First match wins.
    rules: Vec<Rule>,
}

#[derive(Deserialize, Clone)]
struct Rule {
    /// Exact path to match. If omitted (and no prefix), matches all requests.
    path: Option<String>,

    /// Path prefix to match, at a segment boundary: `/api/v1` matches `/api/v1`
    /// and `/api/v1/users`, not `/api/v10`. The matched prefix is stripped and
    /// the remainder is appended to target as a path below it.
    prefix: Option<String>,

    /// Redirect target URL or path.
    target: String,

    /// Override the top-level status_code for this rule.
    status_code: Option<u16>,
}

fn default_status_code() -> u16 {
    302
}

fn default_preserve_query() -> bool {
    true
}

impl Redirect {
    pub fn on_request(&mut self, req: Request) -> Action<Request> {
        for rule in &self.rules {
            if let Some(location) = self.match_rule(rule, &req) {
                let status = rule.status_code.unwrap_or(self.status_code);
                return Action::ShortCircuit(redirect_response(status, &location));
            }
        }
        Action::Continue(req)
    }

    pub fn on_response(&mut self, resp: Response) -> Response {
        resp
    }

    fn match_rule(&self, rule: &Rule, req: &Request) -> Option<String> {
        if let Some(exact) = &rule.path {
            if req.path != *exact {
                return None;
            }
            return Some(self.build_location(&rule.target, "", &req.query));
        }

        if let Some(prefix) = &rule.prefix {
            let remainder = strip_path_prefix(&req.path, prefix)?;
            // The remainder joins the target's path, before its query and fragment.
            let tail = rule.target.find(['?', '#']).unwrap_or(rule.target.len());
            let (path, rest) = rule.target.split_at(tail);
            let location = format!("{}{rest}", join_below(path, remainder));
            return Some(self.build_location(&location, "", &req.query));
        }

        // No path or prefix — matches everything
        Some(self.build_location(&rule.target, "", &req.query))
    }

    /// `target` with `suffix` after its path and, when the query is kept,
    /// the request's query joined to the target's own, before its fragment.
    fn build_location(&self, target: &str, suffix: &str, query: &Option<String>) -> String {
        let (rest, fragment) = match target.split_once('#') {
            Some((rest, fragment)) => (rest, Some(fragment)),
            None => (target, None),
        };
        let (path, own_query) = match rest.split_once('?') {
            Some((path, own)) => (path, Some(own)),
            None => (rest, None),
        };
        let request_query = query.as_deref().filter(|_| self.preserve_query);
        let queries: Vec<&str> = own_query
            .into_iter()
            .chain(request_query)
            .filter(|q| !q.is_empty())
            .collect();
        let mut location = format!("{path}{suffix}");
        if !queries.is_empty() {
            location.push('?');
            location.push_str(&queries.join("&"));
        }
        if let Some(fragment) = fragment {
            location.push('#');
            location.push_str(fragment);
        }
        location
    }
}

/// The rest of `path` after `prefix`, when `prefix` ends at a segment boundary.
fn strip_path_prefix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(prefix)?;
    (rest.is_empty() || rest.starts_with('/') || prefix.ends_with('/')).then_some(rest)
}

/// `rest` as a path below `target`, joined by exactly one `/`. The separators
/// that open `rest` collapse into that one, so the location stays below
/// `target`: with target `/`, a request for `/legacy//evil.example` redirects
/// to `/evil.example`, never to the host `evil.example`.
fn join_below(target: &str, rest: &str) -> String {
    if rest.is_empty() {
        return target.to_string();
    }
    format!(
        "{}/{}",
        target.trim_end_matches('/'),
        rest.trim_start_matches(['/', '\\'])
    )
}

fn redirect_response(status: u16, location: &str) -> Response {
    let mut headers = BTreeMap::new();
    headers.insert("location".to_string(), vec![location.to_string()]);
    headers.insert("content-type".to_string(), vec!["text/plain".to_string()]);

    let body = match status {
        301 => "Moved Permanently",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        _ => "Found",
    };

    Response::new(status)
        .with_headers(headers)
        .with_body(body.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration with a key the plugin does not know is refused at init
    /// rather than ignored in part.
    #[test]
    fn an_unknown_configuration_key_is_refused() {
        let err = serde_json::from_str::<Redirect>(r#"{"rules": [], "nope": 1}"#)
            .err()
            .expect("unknown key");
        assert!(err.to_string().contains("nope"), "{err}");
    }

    fn make_request(path: &str, query: Option<&str>) -> Request {
        {
            let mut req = Request::new("GET", path.to_string()).with_client_ip("127.0.0.1");
            req.query = query.map(String::from);
            req
        }
    }

    fn plugin_from_json(json: serde_json::Value) -> Redirect {
        serde_json::from_value(json).expect("valid config")
    }

    /// A target's own query and fragment are kept: the request's query joins
    /// the target's with `&`, before the fragment, and a prefix's remainder
    /// joins the target's path.
    #[test]
    fn a_target_with_a_query_or_a_fragment_keeps_them() {
        let location = |rule: serde_json::Value, path: &str, query: Option<&str>| {
            let mut plugin = plugin_from_json(serde_json::json!({ "rules": [rule] }));
            match plugin.on_request(make_request(path, query)) {
                Action::ShortCircuit(r) => r.header("location").unwrap().to_string(),
                _ => panic!("expected ShortCircuit"),
            }
        };
        assert_eq!(
            location(
                serde_json::json!({"path": "/old", "target": "https://example.com/new?x=1"}),
                "/old",
                Some("y=2")
            ),
            "https://example.com/new?x=1&y=2"
        );
        assert_eq!(
            location(
                serde_json::json!({"path": "/old", "target": "https://example.com/new#top"}),
                "/old",
                Some("y=2")
            ),
            "https://example.com/new?y=2#top"
        );
        assert_eq!(
            location(
                serde_json::json!({"prefix": "/v1", "target": "https://example.com/v2?from=v1#doc"}),
                "/v1/users",
                Some("y=2")
            ),
            "https://example.com/v2/users?from=v1&y=2#doc"
        );
    }

    // --- Exact path matching ---

    #[test]
    fn exact_path_match_redirects() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "rules": [{ "path": "/old", "target": "https://example.com/new" }]
        }));

        match plugin.on_request(make_request("/old", None)) {
            Action::ShortCircuit(r) => {
                assert_eq!(r.status, 302);
                assert_eq!(r.header("location").unwrap(), "https://example.com/new");
            }
            _ => panic!("expected ShortCircuit"),
        }
    }

    #[test]
    fn exact_path_no_match_continues() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "rules": [{ "path": "/old", "target": "/new" }]
        }));

        assert!(matches!(
            plugin.on_request(make_request("/other", None)),
            Action::Continue(_)
        ));
    }

    // --- Prefix matching ---

    #[test]
    fn prefix_match_strips_and_appends() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "rules": [{ "prefix": "/api/v1", "target": "/api/v2" }]
        }));

        match plugin.on_request(make_request("/api/v1/users/42", None)) {
            Action::ShortCircuit(r) => {
                assert_eq!(r.header("location").unwrap(), "/api/v2/users/42");
            }
            _ => panic!("expected ShortCircuit"),
        }
    }

    #[test]
    fn a_prefix_redirect_stays_below_its_target() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "rules": [
                { "prefix": "/legacy", "target": "/" },
                { "prefix": "/docs/", "target": "https://docs.example/" }
            ]
        }));
        for (path, expected) in [
            ("/legacy", "/"),
            ("/legacy/", "/"),
            ("/legacy/evil.example/x", "/evil.example/x"),
            ("/legacy//evil.example/x", "/evil.example/x"),
            ("/legacy/\\evil.example/x", "/evil.example/x"),
            ("/docs/guide", "https://docs.example/guide"),
        ] {
            match plugin.on_request(make_request(path, None)) {
                Action::ShortCircuit(resp) => {
                    assert_eq!(resp.header("location").unwrap(), expected, "{path}")
                }
                Action::Continue(_) => panic!("{path} was not redirected"),
            }
        }
    }

    #[test]
    fn a_prefix_matches_whole_segments() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "rules": [{ "prefix": "/api/v1", "target": "/api/v2" }]
        }));
        assert!(matches!(
            plugin.on_request(make_request("/api/v10/users", None)),
            Action::Continue(_)
        ));
    }

    #[test]
    fn prefix_no_match_continues() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "rules": [{ "prefix": "/api/v1", "target": "/api/v2" }]
        }));

        assert!(matches!(
            plugin.on_request(make_request("/other/path", None)),
            Action::Continue(_)
        ));
    }

    // --- Catch-all rule ---

    #[test]
    fn catch_all_rule_matches_everything() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "status_code": 301,
            "rules": [{ "target": "https://new-domain.com" }]
        }));

        match plugin.on_request(make_request("/anything", None)) {
            Action::ShortCircuit(r) => {
                assert_eq!(r.status, 301);
                assert_eq!(r.header("location").unwrap(), "https://new-domain.com");
                assert_eq!(r.body_str(), Some("Moved Permanently"));
            }
            _ => panic!("expected ShortCircuit"),
        }
    }

    // --- Query string preservation ---

    #[test]
    fn preserves_query_string_by_default() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "rules": [{ "path": "/old", "target": "/new" }]
        }));

        match plugin.on_request(make_request("/old", Some("foo=bar&baz=1"))) {
            Action::ShortCircuit(r) => {
                assert_eq!(r.header("location").unwrap(), "/new?foo=bar&baz=1");
            }
            _ => panic!("expected ShortCircuit"),
        }
    }

    #[test]
    fn strips_query_string_when_disabled() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "preserve_query": false,
            "rules": [{ "path": "/old", "target": "/new" }]
        }));

        match plugin.on_request(make_request("/old", Some("foo=bar"))) {
            Action::ShortCircuit(r) => {
                assert_eq!(r.header("location").unwrap(), "/new");
            }
            _ => panic!("expected ShortCircuit"),
        }
    }

    // --- Status code ---

    #[test]
    fn custom_status_code() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "status_code": 308,
            "rules": [{ "path": "/old", "target": "/new" }]
        }));

        match plugin.on_request(make_request("/old", None)) {
            Action::ShortCircuit(r) => {
                assert_eq!(r.status, 308);
                assert_eq!(r.body_str(), Some("Permanent Redirect"));
            }
            _ => panic!("expected ShortCircuit"),
        }
    }

    #[test]
    fn per_rule_status_code_overrides_default() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "status_code": 302,
            "rules": [
                { "path": "/permanent", "target": "/new", "status_code": 301 },
                { "path": "/temporary", "target": "/other" }
            ]
        }));

        match plugin.on_request(make_request("/permanent", None)) {
            Action::ShortCircuit(r) => assert_eq!(r.status, 301),
            _ => panic!("expected ShortCircuit"),
        }

        match plugin.on_request(make_request("/temporary", None)) {
            Action::ShortCircuit(r) => assert_eq!(r.status, 302),
            _ => panic!("expected ShortCircuit"),
        }
    }

    // --- Rule ordering ---

    #[test]
    fn first_matching_rule_wins() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "rules": [
                { "path": "/test", "target": "/first" },
                { "path": "/test", "target": "/second" }
            ]
        }));

        match plugin.on_request(make_request("/test", None)) {
            Action::ShortCircuit(r) => {
                assert_eq!(r.header("location").unwrap(), "/first");
            }
            _ => panic!("expected ShortCircuit"),
        }
    }

    // --- Prefix + query string ---

    #[test]
    fn prefix_match_preserves_query_string() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "rules": [{ "prefix": "/v1", "target": "/v2" }]
        }));

        match plugin.on_request(make_request("/v1/search", Some("q=hello"))) {
            Action::ShortCircuit(r) => {
                assert_eq!(r.header("location").unwrap(), "/v2/search?q=hello");
            }
            _ => panic!("expected ShortCircuit"),
        }
    }

    // --- Config defaults ---

    #[test]
    fn config_defaults() {
        let plugin = plugin_from_json(serde_json::json!({
            "rules": [{ "target": "/default" }]
        }));
        assert_eq!(plugin.status_code, 302);
        assert!(plugin.preserve_query);
    }

    // --- Response passthrough ---

    #[test]
    fn on_response_passthrough() {
        let mut plugin = plugin_from_json(serde_json::json!({
            "rules": [{ "target": "/x" }]
        }));
        let resp = Response::new(200).with_body(b"ok".to_vec());
        let result = plugin.on_response(resp);
        assert_eq!(result.status, 200);
    }
}
