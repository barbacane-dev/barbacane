//! Response transformer middleware plugin for Barbacane API gateway.
//!
//! Provides declarative response transformations for:
//! - Status code mapping (e.g., 200 → 201, 400 → 403)
//! - Headers (add, set, remove, rename)
//! - JSON body (add, remove, rename using JSON Pointer — RFC 6901)

use barbacane_plugin_sdk::log::log as log_message;
use barbacane_plugin_sdk::log::Level;
use barbacane_plugin_sdk::prelude::*;
use jsonptr::{Assign, Delete, Pointer};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Configuration structs
// ---------------------------------------------------------------------------

/// Header transformation configuration.
#[derive(Debug, Clone, Deserialize, Default)]
struct HeaderConfig {
    #[serde(default)]
    add: BTreeMap<String, String>,

    #[serde(default)]
    set: BTreeMap<String, String>,

    #[serde(default)]
    remove: Vec<String>,

    #[serde(default)]
    rename: BTreeMap<String, String>,
}

/// Body transformation configuration (JSON Pointer).
#[derive(Debug, Clone, Deserialize, Default)]
struct BodyConfig {
    #[serde(default)]
    add: BTreeMap<String, String>,

    #[serde(default)]
    remove: Vec<String>,

    #[serde(default)]
    rename: BTreeMap<String, String>,

    /// Let a body that is not JSON through unchanged even when `remove` is
    /// set. Without it, such a body is refused, since the fields to remove
    /// could not be removed from it.
    #[serde(default)]
    allow_non_json: bool,
}

// ---------------------------------------------------------------------------
// Plugin struct
// ---------------------------------------------------------------------------

/// Response transformer middleware configuration.
#[barbacane_middleware]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResponseTransformer {
    /// Status code mapping (original → replacement).
    #[serde(default)]
    status: Option<BTreeMap<String, u16>>,

    #[serde(default)]
    headers: Option<HeaderConfig>,

    #[serde(default)]
    body: Option<BodyConfig>,
}

impl ResponseTransformer {
    /// Pass through requests unchanged (response-transformer only).
    pub fn on_request(&mut self, req: Request) -> Action<Request> {
        Action::Continue(req)
    }

    /// Handle outgoing response — apply transformations.
    ///
    /// Transformations are applied in this order:
    /// 1. Status code mapping
    /// 2. Headers
    /// 3. Body
    pub fn on_response(&mut self, mut resp: Response) -> Response {
        if let Some(status_map) = &self.status {
            resp.status = transform_status(resp.status, status_map);
        }

        if let Some(header_config) = &self.headers {
            transform_headers(&mut resp.headers, header_config);
        }

        if let Some(body_config) = &self.body {
            // A body still encoded (`br`, `zstd`) cannot be read, so fields it
            // should lose would reach the client: refuse it, whatever
            // `allow_non_json` says.
            if !body_config.remove.is_empty() && encoded(&resp) {
                log_message(
                    Level::Error,
                    "refusing the response: its body is encoded, so the configured fields cannot be removed",
                );
                return ProblemDetails::new(
                    502,
                    "urn:barbacane:error:response-transform-failed",
                    "Bad Gateway",
                )
                .detail("The upstream response could not be transformed.")
                .into_response();
            }
            match transform_body(&resp.body, body_config) {
                Ok(body) => resp.body = body,
                Err(reason) => {
                    log_message(Level::Error, &format!("refusing the response: {reason}"));
                    return ProblemDetails::new(
                        502,
                        "urn:barbacane:error:response-transform-failed",
                        "Bad Gateway",
                    )
                    .detail("The upstream response could not be transformed.")
                    .into_response();
                }
            }
        }

        resp
    }
}

/// Whether the response carries a body under a content coding other than
/// `identity`, which the gateway did not decode.
fn encoded(resp: &Response) -> bool {
    resp.body.as_ref().is_some_and(|body| !body.is_empty())
        && resp
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
            .flat_map(|(_, values)| values)
            .flat_map(|value| value.split(','))
            .any(|coding| {
                !coding.trim().eq_ignore_ascii_case("identity") && !coding.trim().is_empty()
            })
}

// ---------------------------------------------------------------------------
// Status code mapping
// ---------------------------------------------------------------------------

/// Map a status code using the configured mapping table.
///
/// Keys are stringified status codes (from JSON/YAML deserialization).
/// Unmapped codes pass through unchanged.
fn transform_status(status: u16, mapping: &BTreeMap<String, u16>) -> u16 {
    mapping.get(&status.to_string()).copied().unwrap_or(status)
}

// ---------------------------------------------------------------------------
// Header transformations
// ---------------------------------------------------------------------------

/// Transform response headers. Order: remove → rename → set → add.
///
/// Normalizes all incoming header keys to lowercase first, since HTTP headers
/// are case-insensitive (RFC 7230 §3.2) but BTreeMap lookups are case-sensitive.
fn transform_headers(headers: &mut ResponseHeaders, config: &HeaderConfig) {
    // Normalize all keys to lowercase so remove/rename lookups work regardless
    // of the case used by the upstream dispatcher; names that differ only in
    // case are one header, its values kept in order.
    let mut normalized = ResponseHeaders::new();
    for (name, values) in std::mem::take(headers) {
        normalized
            .entry(name.to_lowercase())
            .or_default()
            .extend(values);
    }
    *headers = normalized;

    for header_name in &config.remove {
        headers.remove(&header_name.to_lowercase());
    }

    for (old_name, new_name) in &config.rename {
        if let Some(value) = headers.remove(&old_name.to_lowercase()) {
            headers.insert(new_name.to_lowercase(), value);
        }
    }

    for (header_name, value) in &config.set {
        headers
            .entry(header_name.to_lowercase())
            .or_insert_with(|| vec![value.clone()]);
    }

    for (header_name, value) in &config.add {
        headers.insert(header_name.to_lowercase(), vec![value.clone()]);
    }
}

// ---------------------------------------------------------------------------
// Body transformations (JSON Pointer — RFC 6901)
// ---------------------------------------------------------------------------

/// Transform JSON body. Order: remove → rename → add.
///
/// When `remove` is set, a pointer that does not parse is an error, and so is
/// a body that is not JSON unless `allow_non_json` is set. Otherwise a body
/// that is not JSON is returned unchanged.
fn transform_body(body: &Option<Vec<u8>>, config: &BodyConfig) -> Result<Option<Vec<u8>>, String> {
    let body_bytes = match body {
        Some(b) if !b.is_empty() => b,
        _ => return Ok(body.clone()),
    };
    let removes = !config.remove.is_empty();

    let mut json: Value = match serde_json::from_slice(body_bytes) {
        Ok(v) => v,
        Err(e) if removes && !config.allow_non_json => {
            return Err(format!(
                "the body is not JSON ({e}), so the configured fields cannot be removed"
            ));
        }
        Err(_) => {
            log_message(
                Level::Warn,
                "Body is not valid JSON, skipping body transformations",
            );
            return Ok(body.clone());
        }
    };

    for pointer_str in &config.remove {
        let ptr = Pointer::parse(pointer_str)
            .map_err(|e| format!("remove pointer '{pointer_str}' does not parse: {e}"))?;
        json.delete(ptr);
    }

    for (old_pointer_str, new_pointer_str) in &config.rename {
        let (old_ptr, new_ptr) = match (
            Pointer::parse(old_pointer_str),
            Pointer::parse(new_pointer_str),
        ) {
            (Ok(old), Ok(new)) => (old, new),
            (Err(e), _) => {
                log_message(
                    Level::Warn,
                    &format!("Invalid old pointer '{}': {}", old_pointer_str, e),
                );
                continue;
            }
            (_, Err(e)) => {
                log_message(
                    Level::Warn,
                    &format!("Invalid new pointer '{}': {}", new_pointer_str, e),
                );
                continue;
            }
        };

        if old_ptr == new_ptr {
            continue;
        }

        if let Ok(value) = old_ptr.resolve(&json) {
            let value_clone = value.clone();

            if let Err(e) = json.assign(new_ptr, value_clone) {
                log_message(
                    Level::Warn,
                    &format!(
                        "Failed to rename '{}' to '{}': {}",
                        old_pointer_str, new_pointer_str, e
                    ),
                );
                continue;
            }

            json.delete(old_ptr);
        }
    }

    for (pointer_str, value_str) in &config.add {
        let json_value = Value::String(value_str.clone());

        match Pointer::parse(pointer_str) {
            Ok(ptr) => {
                if let Err(e) = json.assign(ptr, json_value) {
                    log_message(
                        Level::Warn,
                        &format!("Failed to add '{}': {}", pointer_str, e),
                    );
                }
            }
            Err(e) => {
                log_message(
                    Level::Warn,
                    &format!("Invalid JSON Pointer '{}': {}", pointer_str, e),
                );
            }
        }
    }

    match serde_json::to_vec(&json) {
        Ok(v) => Ok(Some(v)),
        Err(e) if removes => Err(format!("the transformed body cannot be serialized: {e}")),
        Err(e) => {
            log_message(
                Level::Error,
                &format!("Failed to serialize JSON after transformation: {}", e),
            );
            Ok(body.clone())
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration with a key the plugin does not know is refused at init
    /// rather than ignored in part.
    #[test]
    fn an_unknown_configuration_key_is_refused() {
        let err = serde_json::from_str::<ResponseTransformer>(r#"{"nope": 1}"#)
            .err()
            .expect("unknown key");
        assert!(err.to_string().contains("nope"), "{err}");
    }

    fn create_test_response() -> Response {
        let mut headers = BTreeMap::new();
        headers.insert(
            "content-type".to_string(),
            vec!["application/json".to_string()],
        );
        headers.insert("server".to_string(), vec!["upstream/1.0".to_string()]);
        headers.insert("x-powered-by".to_string(), vec!["Express".to_string()]);

        Response::new(200)
            .with_headers(headers)
            .with_body(br#"{"user":"john","age":30}"#.to_vec())
    }

    // -- Status code mapping tests ------------------------------------------

    #[test]
    fn test_status_mapping_basic() {
        let mut mapping = BTreeMap::new();
        mapping.insert("200".to_string(), 201);

        assert_eq!(transform_status(200, &mapping), 201);
    }

    #[test]
    fn test_status_mapping_unmapped_passthrough() {
        let mut mapping = BTreeMap::new();
        mapping.insert("200".to_string(), 201);

        assert_eq!(transform_status(404, &mapping), 404);
    }

    #[test]
    fn test_status_mapping_multiple() {
        let mut mapping = BTreeMap::new();
        mapping.insert("200".to_string(), 201);
        mapping.insert("400".to_string(), 403);
        mapping.insert("500".to_string(), 503);

        assert_eq!(transform_status(200, &mapping), 201);
        assert_eq!(transform_status(400, &mapping), 403);
        assert_eq!(transform_status(500, &mapping), 503);
        assert_eq!(transform_status(302, &mapping), 302);
    }

    #[test]
    fn test_status_mapping_empty() {
        let mapping = BTreeMap::new();

        assert_eq!(transform_status(200, &mapping), 200);
    }

    // -- Header transformation tests ----------------------------------------

    #[test]
    fn test_headers_add() {
        let resp = create_test_response();
        let mut headers = resp.headers.clone();

        let mut config = HeaderConfig::default();
        config
            .add
            .insert("x-gateway".to_string(), "barbacane".to_string());

        transform_headers(&mut headers, &config);

        assert_eq!(
            headers.get("x-gateway"),
            Some(&vec!["barbacane".to_string()])
        );
    }

    #[test]
    fn test_headers_add_overwrites_existing() {
        let resp = create_test_response();
        let mut headers = resp.headers.clone();

        let mut config = HeaderConfig::default();
        config
            .add
            .insert("server".to_string(), "barbacane/1.0".to_string());

        transform_headers(&mut headers, &config);

        assert_eq!(
            headers.get("server"),
            Some(&vec!["barbacane/1.0".to_string()])
        );
    }

    #[test]
    fn test_headers_set_does_not_overwrite() {
        let resp = create_test_response();
        let mut headers = resp.headers.clone();

        let mut config = HeaderConfig::default();
        config
            .set
            .insert("server".to_string(), "should-not-overwrite".to_string());
        config
            .set
            .insert("x-new-header".to_string(), "new-value".to_string());

        transform_headers(&mut headers, &config);

        assert_eq!(
            headers.get("server"),
            Some(&vec!["upstream/1.0".to_string()])
        );
        assert_eq!(
            headers.get("x-new-header"),
            Some(&vec!["new-value".to_string()])
        );
    }

    /// A header the upstream repeats keeps every value through renames and
    /// `set`; `add` replaces them with its one value.
    #[test]
    fn test_headers_keep_repeated_values() {
        let mut headers = ResponseHeaders::new();
        headers.insert(
            "Set-Cookie".to_string(),
            vec!["a=1".to_string(), "b=2".to_string()],
        );
        headers.insert(
            "link".to_string(),
            vec!["</a>".to_string(), "</b>".to_string()],
        );

        let mut config = HeaderConfig::default();
        config
            .rename
            .insert("link".to_string(), "x-link".to_string());
        config
            .set
            .insert("set-cookie".to_string(), "ignored".to_string());
        transform_headers(&mut headers, &config);

        assert_eq!(
            headers.get("set-cookie"),
            Some(&vec!["a=1".to_string(), "b=2".to_string()])
        );
        assert_eq!(
            headers.get("x-link"),
            Some(&vec!["</a>".to_string(), "</b>".to_string()])
        );

        let mut config = HeaderConfig::default();
        config
            .add
            .insert("set-cookie".to_string(), "c=3".to_string());
        transform_headers(&mut headers, &config);
        assert_eq!(headers.get("set-cookie"), Some(&vec!["c=3".to_string()]));
    }

    #[test]
    fn test_headers_remove() {
        let resp = create_test_response();
        let mut headers = resp.headers.clone();

        let mut config = HeaderConfig::default();
        config.remove.push("server".to_string());
        config.remove.push("x-powered-by".to_string());

        transform_headers(&mut headers, &config);

        assert_eq!(headers.get("server"), None);
        assert_eq!(headers.get("x-powered-by"), None);
        assert_eq!(
            headers.get("content-type"),
            Some(&vec!["application/json".to_string()])
        );
    }

    #[test]
    fn test_headers_remove_case_insensitive() {
        let resp = create_test_response();
        let mut headers = resp.headers.clone();

        let mut config = HeaderConfig::default();
        config.remove.push("Server".to_string());
        config.remove.push("X-Powered-By".to_string());

        transform_headers(&mut headers, &config);

        assert_eq!(headers.get("server"), None);
        assert_eq!(headers.get("x-powered-by"), None);
    }

    #[test]
    fn test_headers_rename() {
        let resp = create_test_response();
        let mut headers = resp.headers.clone();

        let mut config = HeaderConfig::default();
        config
            .rename
            .insert("x-powered-by".to_string(), "x-engine".to_string());

        transform_headers(&mut headers, &config);

        assert_eq!(headers.get("x-powered-by"), None);
        assert_eq!(headers.get("x-engine"), Some(&vec!["Express".to_string()]));
    }

    #[test]
    fn test_headers_rename_nonexistent() {
        let resp = create_test_response();
        let mut headers = resp.headers.clone();
        let original_len = headers.len();

        let mut config = HeaderConfig::default();
        config
            .rename
            .insert("x-nonexistent".to_string(), "x-new".to_string());

        transform_headers(&mut headers, &config);

        assert_eq!(headers.len(), original_len);
        assert_eq!(headers.get("x-new"), None);
    }

    #[test]
    fn test_headers_transformation_order() {
        let resp = create_test_response();
        let mut headers = resp.headers.clone();
        headers.insert("to-rename".to_string(), vec!["value".to_string()]);

        let mut config = HeaderConfig::default();
        config.remove.push("server".to_string());
        config
            .rename
            .insert("to-rename".to_string(), "renamed".to_string());
        config
            .set
            .insert("x-set".to_string(), "set-value".to_string());
        config
            .add
            .insert("x-add".to_string(), "add-value".to_string());

        transform_headers(&mut headers, &config);

        assert_eq!(headers.get("server"), None);
        assert_eq!(headers.get("renamed"), Some(&vec!["value".to_string()]));
        assert_eq!(headers.get("x-set"), Some(&vec!["set-value".to_string()]));
        assert_eq!(headers.get("x-add"), Some(&vec!["add-value".to_string()]));
    }

    #[test]
    fn test_headers_combined_add_and_remove() {
        let mut headers = BTreeMap::new();
        headers.insert("server".to_string(), vec!["nginx".to_string()]);
        headers.insert("x-powered-by".to_string(), vec!["PHP".to_string()]);

        let mut config = HeaderConfig::default();
        config.remove.push("server".to_string());
        config.remove.push("x-powered-by".to_string());
        config
            .add
            .insert("x-gateway".to_string(), "barbacane".to_string());
        config
            .add
            .insert("x-frame-options".to_string(), "DENY".to_string());

        transform_headers(&mut headers, &config);

        assert_eq!(headers.get("server"), None);
        assert_eq!(headers.get("x-powered-by"), None);
        assert_eq!(
            headers.get("x-gateway"),
            Some(&vec!["barbacane".to_string()])
        );
        assert_eq!(
            headers.get("x-frame-options"),
            Some(&vec!["DENY".to_string()])
        );
    }

    #[test]
    fn test_headers_remove_and_readd_same_key() {
        let mut headers = BTreeMap::new();
        headers.insert("x-token".to_string(), vec!["old-value".to_string()]);

        let mut config = HeaderConfig::default();
        config.remove.push("x-token".to_string());
        config
            .add
            .insert("x-token".to_string(), "new-value".to_string());

        transform_headers(&mut headers, &config);

        // remove runs before add — key is re-added with the new value
        assert_eq!(headers.get("x-token"), Some(&vec!["new-value".to_string()]));
    }

    // -- Body transformation tests ------------------------------------------

    #[test]
    fn test_body_add_simple_field() {
        let body = Some(br#"{"user":"john"}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .add
            .insert("/gateway".to_string(), "barbacane".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user"], "john");
        assert_eq!(json["gateway"], "barbacane");
    }

    #[test]
    fn test_body_add_nested_field() {
        let body = Some(br#"{"user":"john"}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .add
            .insert("/metadata/gateway".to_string(), "barbacane".to_string());
        config
            .add
            .insert("/metadata/version".to_string(), "1.0".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user"], "john");
        assert_eq!(json["metadata"]["gateway"], "barbacane");
        assert_eq!(json["metadata"]["version"], "1.0");
    }

    #[test]
    fn test_body_add_overwrites_existing() {
        let body = Some(br#"{"status":"old"}"#.to_vec());

        let mut config = BodyConfig::default();
        config.add.insert("/status".to_string(), "new".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["status"], "new");
    }

    #[test]
    fn test_body_remove_field() {
        let body = Some(br#"{"user":"john","password":"secret","age":30}"#.to_vec());

        let mut config = BodyConfig::default();
        config.remove.push("/password".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user"], "john");
        assert_eq!(json["age"], 30);
        assert_eq!(json.get("password"), None);
    }

    #[test]
    fn test_body_remove_nested_field() {
        let body = Some(br#"{"user":"john","metadata":{"internal":true,"public":"yes"}}"#.to_vec());

        let mut config = BodyConfig::default();
        config.remove.push("/metadata/internal".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user"], "john");
        assert_eq!(json["metadata"]["public"], "yes");
        assert_eq!(json["metadata"].get("internal"), None);
    }

    #[test]
    fn test_body_rename_field() {
        let body = Some(br#"{"userName":"john","age":30}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .rename
            .insert("/userName".to_string(), "/user_name".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user_name"], "john");
        assert_eq!(json["age"], 30);
        assert_eq!(json.get("userName"), None);
    }

    #[test]
    fn test_body_rename_nested_field() {
        let body = Some(br#"{"metadata":{"oldName":"value"}}"#.to_vec());

        let mut config = BodyConfig::default();
        config.rename.insert(
            "/metadata/oldName".to_string(),
            "/metadata/newName".to_string(),
        );

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["metadata"]["newName"], "value");
        assert_eq!(json["metadata"].get("oldName"), None);
    }

    #[test]
    fn test_body_transformation_order() {
        let body = Some(br#"{"toRemove":"x","toRename":"y","toOverwrite":"old"}"#.to_vec());

        let mut config = BodyConfig::default();
        config.remove.push("/toRemove".to_string());
        config
            .rename
            .insert("/toRename".to_string(), "/renamed".to_string());
        config
            .add
            .insert("/toOverwrite".to_string(), "new".to_string());
        config.add.insert("/added".to_string(), "value".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json.get("toRemove"), None);
        assert_eq!(json["renamed"], "y");
        assert_eq!(json["toOverwrite"], "new");
        assert_eq!(json["added"], "value");
    }

    #[test]
    fn test_body_non_json() {
        let body = Some(b"not json".to_vec());

        let mut config = BodyConfig::default();
        config.add.insert("/field".to_string(), "value".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        assert_eq!(result, Some(b"not json".to_vec()));
    }

    #[test]
    fn test_body_empty() {
        let body: Option<Vec<u8>> = None;

        let mut config = BodyConfig::default();
        config.add.insert("/field".to_string(), "value".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        assert_eq!(result, None);
    }

    #[test]
    fn test_body_empty_string() {
        let body = Some(Vec::new());

        let mut config = BodyConfig::default();
        config.add.insert("/field".to_string(), "value".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        assert_eq!(result, Some(Vec::new()));
    }

    #[test]
    fn test_body_nonexistent_pointer() {
        let body = Some(br#"{"user":"john"}"#.to_vec());

        let mut config = BodyConfig::default();
        config.remove.push("/nonexistent/deeply/nested".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user"], "john");
    }

    #[test]
    fn test_body_array_pointer() {
        let body = Some(br#"{"items":[{"id":1},{"id":2}]}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .add
            .insert("/items/0/gateway".to_string(), "barbacane".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["items"][0]["gateway"], "barbacane");
        assert_eq!(json["items"][1].get("gateway"), None);
    }

    #[test]
    fn test_body_rename_same_pointer() {
        let body = Some(br#"{"field":"value","other":"keep"}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .rename
            .insert("/field".to_string(), "/field".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        // rename with identical source and destination is a no-op — field must survive
        assert_eq!(json["field"], "value");
        assert_eq!(json["other"], "keep");
    }

    #[test]
    fn test_body_rename_array_element_field() {
        let body = Some(br#"{"items":[{"oldKey":"val1"},{"oldKey":"val2"}]}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .rename
            .insert("/items/0/oldKey".to_string(), "/items/0/newKey".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["items"][0]["newKey"], "val1");
        assert_eq!(json["items"][0].get("oldKey"), None);
        // items[1] is untouched
        assert_eq!(json["items"][1]["oldKey"], "val2");
    }

    #[test]
    fn test_body_remove_array_element_field() {
        let body = Some(br#"{"items":[{"id":1,"secret":"x"},{"id":2,"secret":"y"}]}"#.to_vec());

        let mut config = BodyConfig::default();
        config.remove.push("/items/0/secret".to_string());

        let result = transform_body(&body, &config).expect("transforms");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["items"][0]["id"], 1);
        assert_eq!(json["items"][0].get("secret"), None);
        // items[1] is untouched
        assert_eq!(json["items"][1]["secret"], "y");
    }

    // -- Bodies the removals cannot apply to -------------------------------

    fn plugin_with_body(body: serde_json::Value) -> ResponseTransformer {
        serde_json::from_value(serde_json::json!({ "body": body })).expect("config")
    }

    fn response_with_body(body: &[u8]) -> Response {
        let mut resp = create_test_response();
        resp.body = Some(body.to_vec());
        resp
    }

    /// Valid JSON nested deeper than the parser accepts.
    fn deeply_nested_json_with_secret() -> Vec<u8> {
        let depth = 200;
        let mut body = String::from(r#"{"password":"hunter2","nested":"#);
        body.push_str(&"[".repeat(depth));
        body.push_str(&"]".repeat(depth));
        body.push('}');
        body.into_bytes()
    }

    #[test]
    fn a_body_that_cannot_be_parsed_is_refused_when_fields_must_be_removed() {
        let mut plugin = plugin_with_body(serde_json::json!({ "remove": ["/password"] }));
        for body in [
            deeply_nested_json_with_secret(),
            br#"password=hunter2"#.to_vec(),
        ] {
            let resp = plugin.on_response(response_with_body(&body));
            assert_eq!(resp.status, 502);
            let served = String::from_utf8(resp.body.unwrap_or_default()).expect("utf-8");
            assert!(!served.contains("hunter2"), "{served}");
        }
    }

    #[test]
    fn a_remove_pointer_that_does_not_parse_refuses_the_response() {
        let mut plugin = plugin_with_body(serde_json::json!({ "remove": ["password"] }));
        let resp = plugin.on_response(response_with_body(br#"{"password":"hunter2"}"#));
        assert_eq!(resp.status, 502);
        let served = String::from_utf8(resp.body.unwrap_or_default()).expect("utf-8");
        assert!(!served.contains("hunter2"), "{served}");
    }

    #[test]
    fn allow_non_json_passes_a_non_json_body_through() {
        let mut plugin = plugin_with_body(
            serde_json::json!({ "remove": ["/password"], "allow_non_json": true }),
        );
        let resp = plugin.on_response(response_with_body(b"plain text"));
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body.as_deref(), Some(&b"plain text"[..]));
    }

    /// A body still encoded cannot have fields removed: it is refused, even
    /// with `allow_non_json`, rather than reaching the client whole.
    #[test]
    fn an_encoded_body_with_fields_to_remove_is_refused() {
        let mut plugin = plugin_with_body(
            serde_json::json!({ "remove": ["/password"], "allow_non_json": true }),
        );
        for coding in ["br", "zstd", "gzip, br"] {
            let mut resp = response_with_body(b"\x1b\x00compressed");
            resp.headers
                .insert("content-encoding".to_string(), vec![coding.to_string()]);
            let resp = plugin.on_response(resp);
            assert_eq!(resp.status, 502, "{coding}");
        }
        let mut identity = response_with_body(br#"{"password":"x","id":1}"#);
        identity
            .headers
            .insert("content-encoding".to_string(), vec!["identity".to_string()]);
        let resp = plugin.on_response(identity);
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body.as_deref(), Some(&br#"{"id":1}"#[..]));
    }

    #[test]
    fn without_removals_a_non_json_body_passes_through() {
        let mut plugin =
            plugin_with_body(serde_json::json!({ "add": { "/gateway": "barbacane" } }));
        let resp = plugin.on_response(response_with_body(b"plain text"));
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body.as_deref(), Some(&b"plain text"[..]));
    }

    // -- Integration / full plugin tests ------------------------------------

    #[test]
    fn test_on_response_combined() {
        let mut plugin = ResponseTransformer {
            status: Some({
                let mut m = BTreeMap::new();
                m.insert("200".to_string(), 201);
                m
            }),
            headers: Some(HeaderConfig {
                add: {
                    let mut m = BTreeMap::new();
                    m.insert("x-gateway".to_string(), "barbacane".to_string());
                    m
                },
                set: BTreeMap::new(),
                remove: vec!["server".to_string()],
                rename: BTreeMap::new(),
            }),
            body: Some(BodyConfig {
                add: {
                    let mut m = BTreeMap::new();
                    m.insert("/gateway".to_string(), "barbacane".to_string());
                    m
                },
                remove: vec!["/internal".to_string()],
                rename: BTreeMap::new(),
                allow_non_json: false,
            }),
        };

        let mut headers = BTreeMap::new();
        headers.insert(
            "content-type".to_string(),
            vec!["application/json".to_string()],
        );
        headers.insert("server".to_string(), vec!["nginx".to_string()]);

        let resp = Response::new(200)
            .with_headers(headers)
            .with_body(br#"{"data":"value","internal":"secret"}"#.to_vec());

        let result = plugin.on_response(resp);

        assert_eq!(result.status, 201);
        assert_eq!(
            result.headers.get("x-gateway"),
            Some(&vec!["barbacane".to_string()])
        );
        assert_eq!(result.headers.get("server"), None);

        let json: Value = serde_json::from_slice(result.body.as_ref().expect("should have body"))
            .expect("valid json");
        assert_eq!(json["data"], "value");
        assert_eq!(json["gateway"], "barbacane");
        assert_eq!(json.get("internal"), None);
    }

    #[test]
    fn test_on_response_empty_config() {
        let mut plugin = ResponseTransformer {
            status: None,
            headers: None,
            body: None,
        };

        let resp = create_test_response();
        let original_status = resp.status;
        let original_headers = resp.headers.clone();
        let original_body = resp.body.clone();

        let result = plugin.on_response(resp);

        assert_eq!(result.status, original_status);
        assert_eq!(result.headers, original_headers);
        assert_eq!(result.body, original_body);
    }

    #[test]
    fn test_on_request_passthrough() {
        let mut plugin = ResponseTransformer {
            status: Some({
                let mut m = BTreeMap::new();
                m.insert("200".to_string(), 201);
                m
            }),
            headers: Some(HeaderConfig {
                add: {
                    let mut m = BTreeMap::new();
                    m.insert("x-gateway".to_string(), "barbacane".to_string());
                    m
                },
                set: BTreeMap::new(),
                remove: vec![],
                rename: BTreeMap::new(),
            }),
            body: None,
        };

        let req = Request::new("GET", "/test").with_client_ip("127.0.0.1");

        let result = plugin.on_request(req.clone());
        let Action::Continue(modified) = result else {
            panic!("Expected Action::Continue");
        };
        assert_eq!(modified.method, req.method);
        assert_eq!(modified.path, req.path);
        assert_eq!(modified.headers, req.headers);
        assert_eq!(modified.body, req.body);
    }

    #[test]
    fn test_config_deserialization_defaults() {
        let config: ResponseTransformer = serde_json::from_str("{}").expect("valid json");
        assert!(config.status.is_none());
        assert!(config.headers.is_none());
        assert!(config.body.is_none());
    }

    #[test]
    fn test_config_deserialization_full() {
        let json = r#"{
            "status": {
                "200": 201,
                "400": 403,
                "500": 503
            },
            "headers": {
                "add": {"x-gateway": "barbacane"},
                "set": {"x-frame-options": "DENY"},
                "remove": ["server", "x-powered-by"],
                "rename": {"x-old": "x-new"}
            },
            "body": {
                "add": {"/gateway": "barbacane"},
                "remove": ["/internal"],
                "rename": {"/oldName": "/newName"}
            }
        }"#;

        let config: ResponseTransformer = serde_json::from_str(json).expect("valid json");
        assert!(config.status.is_some());
        assert!(config.headers.is_some());
        assert!(config.body.is_some());

        let status = config.status.expect("set above");
        assert_eq!(status.get("200"), Some(&201));
        assert_eq!(status.get("400"), Some(&403));
        assert_eq!(status.get("500"), Some(&503));

        let h = config.headers.expect("set above");
        assert_eq!(h.add.get("x-gateway"), Some(&"barbacane".to_string()));
        assert_eq!(h.set.get("x-frame-options"), Some(&"DENY".to_string()));
        assert_eq!(h.remove, vec!["server", "x-powered-by"]);
        assert_eq!(h.rename.get("x-old"), Some(&"x-new".to_string()));
    }

    #[test]
    fn test_status_only_config() {
        let mut plugin = ResponseTransformer {
            status: Some({
                let mut m = BTreeMap::new();
                m.insert("200".to_string(), 201);
                m.insert("400".to_string(), 422);
                m
            }),
            headers: None,
            body: None,
        };

        let resp = Response::new(200);

        let result = plugin.on_response(resp);
        assert_eq!(result.status, 201);

        let resp2 = Response::new(400);

        let result2 = plugin.on_response(resp2);
        assert_eq!(result2.status, 422);

        let resp3 = Response::new(500);

        let result3 = plugin.on_response(resp3);
        assert_eq!(result3.status, 500);
    }
}
