//! Request transformer middleware plugin for Barbacane API gateway.
//!
//! Provides declarative request transformations for:
//! - Headers (add, set, remove, rename)
//! - Query parameters (add, remove, rename)
//! - Path rewriting (strip_prefix, add_prefix, regex replace)
//! - JSON body (add, remove, rename using JSON Pointer — RFC 6901)
//!
//! Supports variable interpolation: `$client_ip`, `$path.<name>`, `$header.<name>`,
//! `$query.<name>`, `$cookie.<name>`, `context:<key>`. The `$`-variables resolve
//! wherever they appear, so they can be embedded in a larger value (e.g.
//! `Bearer $cookie.sso_token`). With `skip_if_empty`, an `add` or `set` whose
//! value references a variable that resolves to empty is skipped.

use barbacane_plugin_sdk::context;
use barbacane_plugin_sdk::log::log as log_message;
use barbacane_plugin_sdk::log::Level;
use barbacane_plugin_sdk::prelude::*;
use form_urlencoded::{parse as parse_urlencoded, Serializer};
use jsonptr::{Assign, Delete, Pointer};
use regex::Regex;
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

/// Query string transformation configuration.
#[derive(Debug, Clone, Deserialize, Default)]
struct QueryConfig {
    #[serde(default)]
    add: BTreeMap<String, String>,

    #[serde(default)]
    remove: Vec<String>,

    #[serde(default)]
    rename: BTreeMap<String, String>,
}

/// Path rewriting configuration.
#[derive(Debug, Clone, Deserialize, Default)]
struct PathConfig {
    strip_prefix: Option<String>,
    add_prefix: Option<String>,
    replace: Option<PathReplaceConfig>,
}

/// Path regex replace configuration.
#[derive(Debug, Clone, Deserialize)]
struct PathReplaceConfig {
    pattern: Pattern,
    replacement: String,
}

/// A regular expression, compiled when `init` reads the configuration: an
/// invalid one fails `init`.
#[derive(Debug, Clone)]
struct Pattern(Regex);

impl<'de> Deserialize<'de> for Pattern {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let pattern = String::deserialize(deserializer)?;
        Regex::new(&pattern).map(Pattern).map_err(|e| {
            serde::de::Error::custom(format!("invalid regex pattern '{pattern}': {e}"))
        })
    }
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
}

// ---------------------------------------------------------------------------
// Plugin struct
// ---------------------------------------------------------------------------

/// Request transformer middleware configuration.
#[barbacane_middleware]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestTransformer {
    #[serde(default)]
    headers: Option<HeaderConfig>,

    #[serde(default)]
    querystring: Option<QueryConfig>,

    #[serde(default)]
    path: Option<PathConfig>,

    #[serde(default)]
    body: Option<BodyConfig>,

    /// Skip an `add` or `set` (headers, query, body) when a variable its value
    /// references resolves to an empty string, missing values included.
    #[serde(default)]
    skip_if_empty: bool,
}

impl RequestTransformer {
    /// Handle incoming request — apply transformations.
    ///
    /// Transformations are applied in this order:
    /// 1. Path (affects routing, must be first)
    /// 2. Headers
    /// 3. Query parameters
    /// 4. Body
    ///
    /// Variable interpolation always reads from the **original** request so that
    /// earlier transforms don't affect later variable resolution.
    pub fn on_request(&mut self, mut req: Request) -> Action<Request> {
        // Snapshot the original request for interpolation — all variable
        // references ($query.*, $header.*, etc.) resolve against this snapshot
        // so that transforms don't interfere with each other.
        let original = req.clone();

        if let Some(path_config) = &self.path {
            req.path = transform_path(&req.path, path_config);
        }

        if let Some(header_config) = &self.headers {
            transform_headers(
                &mut req.headers,
                header_config,
                &original,
                self.skip_if_empty,
            );
        }

        if let Some(query_config) = &self.querystring {
            req.query = transform_query(&req.query, query_config, &original, self.skip_if_empty);
        }

        if let Some(body_config) = &self.body {
            // A field to remove or rename that reaches the upstream in a body
            // the rules could not read would defeat them, so such a body is
            // refused; one with only fields to add passes unchanged.
            let strict = !body_config.remove.is_empty() || !body_config.rename.is_empty();
            let has_body = req.body.as_ref().is_some_and(|body| !body.is_empty());
            if has_body && !is_json(original.headers.get("content-type").map(String::as_str)) {
                if strict {
                    return Action::ShortCircuit(untransformable_body(
                        "the body rules apply to JSON, and the request's content type is not JSON",
                    ));
                }
            } else {
                match transform_body(&req.body, body_config, &original, self.skip_if_empty) {
                    Ok(body) => req.body = body,
                    Err(reason) if strict => {
                        return Action::ShortCircuit(untransformable_body(&reason))
                    }
                    Err(_) => {}
                }
            }
        }

        Action::Continue(req)
    }

    /// Pass through responses unchanged (request-transformer only).
    pub fn on_response(&mut self, resp: Response) -> Response {
        resp
    }
}

// ---------------------------------------------------------------------------
// Variable interpolation
// ---------------------------------------------------------------------------

/// The result of interpolating a template.
struct Interpolated {
    value: String,
    /// At least one variable in the template resolved to an empty string.
    has_empty_variable: bool,
}

/// Interpolate variables in a template. `$`-variables (`$client_ip`,
/// `$path.<name>`, `$header.<name>`, `$query.<name>`, `$cookie.<name>`) are
/// resolved wherever they appear, so they can be embedded in a larger string
/// (e.g. `Bearer $cookie.sso_token`). An unresolved variable becomes an empty
/// string; a `$` that does not begin a known variable stays literal.
///
/// Also records whether any variable resolved to empty. Literal text, a literal
/// empty template included, never counts as empty.
fn interpolate(template: &str, req: &Request) -> Interpolated {
    // context:<key> has no delimiter, so it is resolved only as a whole value.
    if let Some(context_key) = template.strip_prefix("context:") {
        let value = context::get(context_key).unwrap_or_default();
        return Interpolated {
            has_empty_variable: value.is_empty(),
            value,
        };
    }

    if !template.contains('$') {
        return Interpolated {
            value: template.to_string(),
            has_empty_variable: false,
        };
    }

    let mut out = String::with_capacity(template.len());
    let mut has_empty_variable = false;
    let mut rest = template;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let at_var = &rest[pos..];
        match resolve_variable(at_var, req) {
            Some((value, consumed)) => {
                has_empty_variable |= value.is_empty();
                out.push_str(&value);
                rest = &at_var[consumed..];
            }
            None => {
                out.push('$');
                rest = &at_var[1..];
            }
        }
    }
    out.push_str(rest);
    Interpolated {
        value: out,
        has_empty_variable,
    }
}

/// Interpolate `template`, or `None` when `skip_if_empty` is set and a
/// variable in it resolved to empty.
fn interpolate_unless_empty(template: &str, req: &Request, skip_if_empty: bool) -> Option<String> {
    let interpolated = interpolate(template, req);
    if skip_if_empty && interpolated.has_empty_variable {
        None
    } else {
        Some(interpolated.value)
    }
}

/// Resolve the `$`-variable at the start of `s` (which begins with `$`),
/// returning its value and the number of bytes it spans, or `None` if `s` does
/// not begin with a known variable.
fn resolve_variable(s: &str, req: &Request) -> Option<(String, usize)> {
    if let Some(after) = s.strip_prefix("$client_ip") {
        // A fixed token: only a match when followed by a name boundary.
        let boundary = after.chars().next().map(is_name_char) != Some(true);
        if boundary {
            return Some((req.client_ip.clone(), "$client_ip".len()));
        }
    }

    if let Some(after) = s.strip_prefix("$path.") {
        let name = leading_name(after);
        if !name.is_empty() {
            let value = req.path_params.get(name).cloned().unwrap_or_default();
            return Some((value, "$path.".len() + name.len()));
        }
    }

    if let Some(after) = s.strip_prefix("$header.") {
        let name = leading_name(after);
        if !name.is_empty() {
            let value = req
                .headers
                .get(name)
                .or_else(|| req.headers.get(&name.to_lowercase()))
                .cloned()
                .unwrap_or_default();
            return Some((value, "$header.".len() + name.len()));
        }
    }

    if let Some(after) = s.strip_prefix("$query.") {
        let name = leading_name(after);
        if !name.is_empty() {
            return Some((
                extract_query_param(&req.query, name),
                "$query.".len() + name.len(),
            ));
        }
    }

    if let Some(after) = s.strip_prefix("$cookie.") {
        let name = leading_name(after);
        if !name.is_empty() {
            return Some((cookie_value(req, name), "$cookie.".len() + name.len()));
        }
    }

    None
}

/// A variable name is a run of ASCII letters, digits, `_`, `-` or `.`. The `.`
/// is included so dotted names resolve as a whole (e.g. an RFC 6265 cookie
/// named `session.id`, or `$header.x-forwarded-for`), matching how a whole-value
/// variable was read before. A trailing `.` in surrounding text is therefore
/// part of the name; put the variable last, or avoid a following `.`, if that
/// matters.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'
}

/// The leading run of name characters at the start of `s`.
fn leading_name(s: &str) -> &str {
    let end = s.find(|c: char| !is_name_char(c)).unwrap_or(s.len());
    &s[..end]
}

/// The value of the named cookie from the request's `Cookie` header, or an
/// empty string if absent. Cookie names are case-sensitive (RFC 6265); a value
/// wrapped in double quotes is unwrapped.
fn cookie_value(req: &Request, name: &str) -> String {
    let Some(header) = req
        .headers
        .get("cookie")
        .or_else(|| req.headers.get("Cookie"))
    else {
        return String::new();
    };
    for pair in header.split(';') {
        if let Some((key, value)) = pair.split_once('=') {
            if key.trim() == name {
                let value = value.trim();
                let unquoted = value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(value);
                return unquoted.to_string();
            }
        }
    }
    String::new()
}

/// Extract a single query parameter value from a query string.
fn extract_query_param(query: &Option<String>, param_name: &str) -> String {
    let query_str = match query {
        Some(q) if !q.is_empty() => q,
        _ => return String::new(),
    };

    for (key, value) in parse_urlencoded(query_str.as_bytes()) {
        if key == param_name {
            return value.into_owned();
        }
    }

    String::new()
}

// ---------------------------------------------------------------------------
// Header transformations
// ---------------------------------------------------------------------------

/// Transform request headers. Order: remove → rename → set → add.
fn transform_headers(
    headers: &mut BTreeMap<String, String>,
    config: &HeaderConfig,
    original: &Request,
    skip_if_empty: bool,
) {
    for header_name in &config.remove {
        headers.remove(&header_name.to_lowercase());
    }

    for (old_name, new_name) in &config.rename {
        if let Some(value) = headers.remove(&old_name.to_lowercase()) {
            headers.insert(new_name.to_lowercase(), value);
        }
    }

    for (header_name, value_template) in &config.set {
        let name = header_name.to_lowercase();
        if headers.contains_key(&name) {
            continue;
        }
        if let Some(value) = interpolate_unless_empty(value_template, original, skip_if_empty) {
            headers.insert(name, value);
        }
    }

    for (header_name, value_template) in &config.add {
        if let Some(value) = interpolate_unless_empty(value_template, original, skip_if_empty) {
            headers.insert(header_name.to_lowercase(), value);
        }
    }
}

// ---------------------------------------------------------------------------
// Query string transformations
// ---------------------------------------------------------------------------

/// Transform query string. Order: remove → rename → add.
fn transform_query(
    query: &Option<String>,
    config: &QueryConfig,
    original: &Request,
    skip_if_empty: bool,
) -> Option<String> {
    let mut params = parse_query_params(query);

    for param_name in &config.remove {
        params.retain(|(k, _)| !names_param(k, param_name));
    }

    // Every copy of a repeated parameter is renamed, where it stands.
    for (old_name, new_name) in &config.rename {
        for (name, _) in params.iter_mut().filter(|(k, _)| k == old_name) {
            name.clone_from(new_name);
        }
    }

    for (param_name, value_template) in &config.add {
        let Some(value) = interpolate_unless_empty(value_template, original, skip_if_empty) else {
            continue;
        };
        params.retain(|(k, _)| !names_param(k, param_name));
        params.push((param_name.clone(), value));
    }

    build_query_string(params)
}

/// Whether the query key `key` is the parameter `name` or one of its bracket
/// spellings (`name[]`, `name[0]`, `name[key]`), which frameworks such as
/// Express (qs) and PHP read as the same parameter.
fn names_param(key: &str, name: &str) -> bool {
    key.strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('['))
}

fn parse_query_params(query: &Option<String>) -> Vec<(String, String)> {
    match query {
        Some(q) if !q.is_empty() => parse_urlencoded(q.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect(),
        _ => Vec::new(),
    }
}

fn build_query_string(params: Vec<(String, String)>) -> Option<String> {
    if params.is_empty() {
        return None;
    }

    let mut serializer = Serializer::new(String::new());
    for (key, value) in params {
        serializer.append_pair(&key, &value);
    }

    Some(serializer.finish())
}

// ---------------------------------------------------------------------------
// Path transformations
// ---------------------------------------------------------------------------

/// Transform path. Order: strip_prefix → add_prefix → regex replace.
fn transform_path(path: &str, config: &PathConfig) -> String {
    let mut result = path.to_string();

    // A prefix matches whole segments: `/api/v1` strips `/api/v1/x`, not
    // `/api/v10/x`.
    if let Some(prefix) = &config.strip_prefix {
        if let Some(stripped) = result.strip_prefix(prefix.as_str()) {
            if stripped.is_empty() || stripped.starts_with('/') || prefix.ends_with('/') {
                result = if stripped.starts_with('/') {
                    stripped.to_string()
                } else {
                    format!("/{stripped}")
                };
            }
        }
    }

    if let Some(prefix) = &config.add_prefix {
        let normalized_prefix = if prefix.starts_with('/') {
            prefix.trim_end_matches('/').to_string()
        } else {
            format!("/{}", prefix.trim_end_matches('/'))
        };

        let normalized_path = if result.starts_with('/') {
            result
        } else {
            format!("/{}", result)
        };

        result = format!("{}{}", normalized_prefix, normalized_path);
    }

    if let Some(replace_config) = &config.replace {
        result = replace_config
            .pattern
            .0
            .replace_all(&result, &replace_config.replacement)
            .to_string();
        // A rewritten path stays a path: a pattern that consumes the leading
        // `/` (`^/api/(.*)` to `$1`) gets it back.
        if !result.starts_with('/') {
            result.insert(0, '/');
        }
    }

    result
}

// ---------------------------------------------------------------------------
// Body transformations (JSON Pointer — RFC 6901)
// ---------------------------------------------------------------------------

/// Whether a `content-type` names JSON: `application/json`, or a `+json`
/// suffix such as `application/merge-patch+json`, parameters aside.
fn is_json(content_type: Option<&str>) -> bool {
    let Some(media_type) = content_type.and_then(|value| value.split(';').next()) else {
        return false;
    };
    let media_type = media_type.trim().to_ascii_lowercase();
    media_type == "application/json" || media_type.ends_with("+json")
}

/// Transform JSON body. Order: remove → rename → add.
///
/// A body that does not parse as JSON, after a leading UTF-8 byte order mark,
/// is an error: forwarded unchanged, it would carry the fields the rules
/// remove or rename to an upstream that parses it leniently.
fn transform_body(
    body: &Option<Vec<u8>>,
    config: &BodyConfig,
    original: &Request,
    skip_if_empty: bool,
) -> Result<Option<Vec<u8>>, String> {
    let body_bytes = match body {
        Some(b) if !b.is_empty() => b,
        _ => return Ok(body.clone()),
    };
    let body_bytes = body_bytes
        .strip_prefix(b"\xef\xbb\xbf".as_slice())
        .unwrap_or(body_bytes);

    let mut json: Value = match serde_json::from_slice(body_bytes) {
        Ok(v) => v,
        Err(e) => {
            log_message(
                Level::Warn,
                &format!("Body is not valid JSON, refusing the request: {e}"),
            );
            return Err(format!("the body is not valid JSON: {e}"));
        }
    };

    for pointer_str in &config.remove {
        match Pointer::parse(pointer_str) {
            Ok(ptr) => {
                json.delete(ptr);
            }
            Err(e) => {
                log_message(
                    Level::Warn,
                    &format!("Invalid JSON Pointer '{}': {}", pointer_str, e),
                );
            }
        }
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

    for (pointer_str, value_template) in &config.add {
        let Some(interpolated) = interpolate_unless_empty(value_template, original, skip_if_empty)
        else {
            continue;
        };
        // When the value was interpolated from a variable ($query.page → "2"),
        // try to preserve the JSON type (number, bool). For literal config
        // values ("1.0" as a version string), keep as string.
        let json_value = if is_variable(value_template) {
            to_json_value(&interpolated)
        } else {
            Value::String(interpolated)
        };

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
        Err(e) => {
            log_message(
                Level::Error,
                &format!("Failed to serialize JSON after transformation: {}", e),
            );
            Err(format!("the transformed body could not be written: {e}"))
        }
    }
}

/// The answer to a request whose body the body rules cannot apply to.
fn untransformable_body(reason: &str) -> Response {
    let mut resp = Response::new(400);
    resp.headers.insert(
        "content-type".to_string(),
        vec!["application/problem+json".to_string()],
    );
    resp.body = Some(
        serde_json::json!({
            "type": "urn:barbacane:error:bad-request",
            "title": "Bad Request",
            "status": 400,
            "detail": reason,
        })
        .to_string()
        .into_bytes(),
    );
    resp
}

/// Check if a template string contains a variable reference.
fn is_variable(template: &str) -> bool {
    template.starts_with('$') || template.starts_with("context:")
}

/// The JSON value of an interpolated string: a number or boolean when the
/// string reads as one (`$query.page` = `"2"` gives `2`), a string otherwise.
/// A value never becomes an object, array or null, since a client supplies it.
fn to_json_value(s: &str) -> Value {
    match serde_json::from_str(s) {
        Ok(v @ (Value::Number(_) | Value::Bool(_))) => v,
        _ => Value::String(s.to_string()),
    }
}

// Native mock implementations for testing
#[cfg(not(target_arch = "wasm32"))]
mod mock_host {
    #[cfg(test)]
    pub fn context_set(key: &str, value: &str) {
        super::context::set(key, value);
    }

    #[cfg(test)]
    pub fn reset() {
        super::context::clear();
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
impl Pattern {
    fn new(pattern: &str) -> Self {
        Pattern(Regex::new(pattern).expect("valid regex"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interpolate_value(template: &str, req: &Request) -> String {
        interpolate(template, req).value
    }

    fn create_test_request() -> Request {
        let mut headers = BTreeMap::new();
        headers.insert("host".to_string(), "api.example.com".to_string());
        headers.insert("content-type".to_string(), "application/json".to_string());

        let mut path_params = BTreeMap::new();
        path_params.insert("id".to_string(), "123".to_string());
        path_params.insert("name".to_string(), "test".to_string());

        {
            let mut req = Request::new("GET", "/users/123")
                .with_query("page=2&limit=10")
                .with_client_ip("192.168.1.1");
            req.headers = headers;
            req.path_params = path_params;
            req
        }
    }

    // -- Interpolation tests ------------------------------------------------

    #[test]
    fn test_interpolate_client_ip() {
        let req = create_test_request();
        assert_eq!(interpolate_value("$client_ip", &req), "192.168.1.1");
    }

    #[test]
    fn test_interpolate_path_params() {
        let req = create_test_request();
        assert_eq!(interpolate_value("$path.id", &req), "123");
        assert_eq!(interpolate_value("$path.name", &req), "test");
        assert_eq!(interpolate_value("$path.missing", &req), "");
    }

    #[test]
    fn test_interpolate_headers() {
        let req = create_test_request();
        assert_eq!(interpolate_value("$header.host", &req), "api.example.com");
        assert_eq!(interpolate_value("$header.Host", &req), "api.example.com");
        assert_eq!(
            interpolate_value("$header.content-type", &req),
            "application/json"
        );
        assert_eq!(interpolate_value("$header.missing", &req), "");
    }

    #[test]
    fn test_interpolate_cookie() {
        let mut req = create_test_request();
        req.headers.insert(
            "cookie".to_string(),
            "sso_token=jwt-abc; theme=dark".to_string(),
        );

        // A named cookie resolves to its value.
        assert_eq!(interpolate_value("$cookie.sso_token", &req), "jwt-abc");
        // A later cookie in the list resolves too.
        assert_eq!(interpolate_value("$cookie.theme", &req), "dark");
        // An absent cookie yields an empty string, like the other variables.
        assert_eq!(interpolate_value("$cookie.missing", &req), "");
        // No cookie header at all yields an empty string, not a panic.
        req.headers.remove("cookie");
        assert_eq!(interpolate_value("$cookie.sso_token", &req), "");
    }

    #[test]
    fn test_interpolate_cookie_spacing_and_quotes() {
        let mut req = create_test_request();
        // No space after the separator, and a double-quoted value (RFC 6265).
        req.headers.insert(
            "cookie".to_string(),
            "a=1;sso_token=\"jwt-xyz\";b=2".to_string(),
        );
        assert_eq!(interpolate_value("$cookie.a", &req), "1");
        assert_eq!(interpolate_value("$cookie.sso_token", &req), "jwt-xyz");
        assert_eq!(interpolate_value("$cookie.b", &req), "2");
    }

    #[test]
    fn test_interpolate_cookie_dotted_name() {
        let mut req = create_test_request();
        // RFC 6265 permits `.` in cookie names.
        req.headers.insert(
            "cookie".to_string(),
            "session.id=s-123; plain=ok".to_string(),
        );
        assert_eq!(interpolate_value("$cookie.session.id", &req), "s-123");
        assert_eq!(interpolate_value("$cookie.plain", &req), "ok");
    }

    #[test]
    fn test_interpolate_embedded_variables() {
        let mut req = create_test_request();
        req.headers
            .insert("cookie".to_string(), "sso_token=jwt-abc".to_string());

        // The requested use case: a variable embedded in a larger string.
        assert_eq!(
            interpolate_value("Bearer $cookie.sso_token", &req),
            "Bearer jwt-abc"
        );
        // Embedding works for the other variables too.
        assert_eq!(
            interpolate_value("host=$header.host id=$path.id", &req),
            "host=api.example.com id=123"
        );
        // An unresolved variable embeds as empty, matching whole-value behavior.
        assert_eq!(interpolate_value("Bearer $cookie.absent", &req), "Bearer ");
    }

    #[test]
    fn test_interpolate_preserves_literal_dollar() {
        let req = create_test_request();
        // A `$` that does not begin a known variable stays literal.
        assert_eq!(interpolate_value("price is $5", &req), "price is $5");
        assert_eq!(interpolate_value("$unknown.thing", &req), "$unknown.thing");
        assert_eq!(interpolate_value("plain text", &req), "plain text");
    }

    #[test]
    fn test_interpolate_query_params() {
        let req = create_test_request();
        assert_eq!(interpolate_value("$query.page", &req), "2");
        assert_eq!(interpolate_value("$query.limit", &req), "10");
        assert_eq!(interpolate_value("$query.missing", &req), "");
    }

    #[test]
    fn test_interpolate_query_params_empty() {
        let mut req = create_test_request();
        req.query = None;
        assert_eq!(interpolate_value("$query.page", &req), "");

        req.query = Some(String::new());
        assert_eq!(interpolate_value("$query.page", &req), "");
    }

    #[test]
    fn test_interpolate_literal_values() {
        let req = create_test_request();
        assert_eq!(interpolate_value("literal", &req), "literal");
        assert_eq!(interpolate_value("barbacane", &req), "barbacane");
        assert_eq!(interpolate_value("123", &req), "123");
    }

    #[test]
    fn test_interpolate_context() {
        mock_host::reset();
        mock_host::context_set("auth.sub", "user-42");

        let req = create_test_request();
        assert_eq!(interpolate_value("context:auth.sub", &req), "user-42");
        assert_eq!(interpolate_value("context:missing", &req), "");
    }

    // -- Header transformation tests ----------------------------------------

    #[test]
    fn test_headers_add() {
        let req = create_test_request();
        let mut headers = req.headers.clone();

        let mut config = HeaderConfig::default();
        config
            .add
            .insert("x-gateway".to_string(), "barbacane".to_string());
        config
            .add
            .insert("x-client-ip".to_string(), "$client_ip".to_string());

        transform_headers(&mut headers, &config, &req, false);

        assert_eq!(headers.get("x-gateway"), Some(&"barbacane".to_string()));
        assert_eq!(headers.get("x-client-ip"), Some(&"192.168.1.1".to_string()));
    }

    #[test]
    fn test_headers_add_overwrites_existing() {
        let req = create_test_request();
        let mut headers = req.headers.clone();
        headers.insert("x-test".to_string(), "old-value".to_string());

        let mut config = HeaderConfig::default();
        config
            .add
            .insert("x-test".to_string(), "new-value".to_string());

        transform_headers(&mut headers, &config, &req, false);

        assert_eq!(headers.get("x-test"), Some(&"new-value".to_string()));
    }

    #[test]
    fn test_headers_set() {
        let req = create_test_request();
        let mut headers = req.headers.clone();

        let mut config = HeaderConfig::default();
        config.set.insert("x-new".to_string(), "value".to_string());
        config
            .set
            .insert("host".to_string(), "should-not-overwrite".to_string());

        transform_headers(&mut headers, &config, &req, false);

        assert_eq!(headers.get("x-new"), Some(&"value".to_string()));
        assert_eq!(headers.get("host"), Some(&"api.example.com".to_string()));
    }

    #[test]
    fn test_headers_remove() {
        let req = create_test_request();
        let mut headers = req.headers.clone();
        headers.insert("x-to-remove".to_string(), "value".to_string());

        let mut config = HeaderConfig::default();
        config.remove.push("x-to-remove".to_string());
        config.remove.push("host".to_string());

        transform_headers(&mut headers, &config, &req, false);

        assert_eq!(headers.get("x-to-remove"), None);
        assert_eq!(headers.get("host"), None);
    }

    #[test]
    fn test_headers_rename() {
        let req = create_test_request();
        let mut headers = req.headers.clone();
        headers.insert("x-old-name".to_string(), "value".to_string());

        let mut config = HeaderConfig::default();
        config
            .rename
            .insert("x-old-name".to_string(), "x-new-name".to_string());

        transform_headers(&mut headers, &config, &req, false);

        assert_eq!(headers.get("x-old-name"), None);
        assert_eq!(headers.get("x-new-name"), Some(&"value".to_string()));
    }

    #[test]
    fn test_headers_variable_interpolation() {
        let req = create_test_request();
        let mut headers = BTreeMap::new();

        let mut config = HeaderConfig::default();
        config
            .add
            .insert("x-user-id".to_string(), "$path.id".to_string());
        config
            .add
            .insert("x-page".to_string(), "$query.page".to_string());
        config
            .add
            .insert("x-original-host".to_string(), "$header.host".to_string());

        transform_headers(&mut headers, &config, &req, false);

        assert_eq!(headers.get("x-user-id"), Some(&"123".to_string()));
        assert_eq!(headers.get("x-page"), Some(&"2".to_string()));
        assert_eq!(
            headers.get("x-original-host"),
            Some(&"api.example.com".to_string())
        );
    }

    #[test]
    fn test_headers_transformation_order() {
        let req = create_test_request();
        let mut headers = req.headers.clone();
        headers.insert("to-rename".to_string(), "value".to_string());

        let mut config = HeaderConfig::default();
        config.remove.push("host".to_string());
        config
            .rename
            .insert("to-rename".to_string(), "renamed".to_string());
        config
            .set
            .insert("x-set".to_string(), "set-value".to_string());
        config
            .add
            .insert("x-add".to_string(), "add-value".to_string());

        transform_headers(&mut headers, &config, &req, false);

        assert_eq!(headers.get("host"), None);
        assert_eq!(headers.get("renamed"), Some(&"value".to_string()));
        assert_eq!(headers.get("x-set"), Some(&"set-value".to_string()));
        assert_eq!(headers.get("x-add"), Some(&"add-value".to_string()));
    }

    // -- Query string transformation tests ----------------------------------

    #[test]
    fn test_query_add() {
        let req = create_test_request();
        let query = Some("existing=value".to_string());

        let mut config = QueryConfig::default();
        config
            .add
            .insert("new_param".to_string(), "new_value".to_string());
        config.add.insert("id".to_string(), "$path.id".to_string());

        let result = transform_query(&query, &config, &req, false);
        let result_str = result.expect("should have query string");

        assert!(result_str.contains("existing=value"));
        assert!(result_str.contains("new_param=new_value"));
        assert!(result_str.contains("id=123"));
    }

    #[test]
    fn test_query_add_overwrites_existing() {
        let req = create_test_request();
        let query = Some("page=1&limit=20".to_string());

        let mut config = QueryConfig::default();
        config.add.insert("page".to_string(), "5".to_string());

        let result = transform_query(&query, &config, &req, false);
        let result_str = result.expect("should have query string");

        assert!(result_str.contains("page=5"));
        assert!(result_str.contains("limit=20"));
        assert_eq!(result_str.matches("page=").count(), 1);
    }

    #[test]
    fn test_query_remove() {
        let req = create_test_request();
        let query = Some("page=2&limit=10&filter=active".to_string());

        let mut config = QueryConfig::default();
        config.remove.push("filter".to_string());
        config.remove.push("nonexistent".to_string());

        let result = transform_query(&query, &config, &req, false);
        let result_str = result.expect("should have query string");

        assert!(result_str.contains("page=2"));
        assert!(result_str.contains("limit=10"));
        assert!(!result_str.contains("filter"));
    }

    #[test]
    fn a_removed_query_parameter_goes_in_every_bracket_spelling() {
        let req = create_test_request();
        let query = Some(
            "internal_token[]=a&internal_token[0]=b&internal_token[k]=c&internal_token=d&internal_tokens=e&keep=1"
                .to_string(),
        );

        let mut config = QueryConfig::default();
        config.remove.push("internal_token".to_string());

        let result = transform_query(&query, &config, &req, false);
        assert_eq!(result.as_deref(), Some("internal_tokens=e&keep=1"));
    }

    #[test]
    fn an_added_query_parameter_replaces_every_bracket_spelling() {
        let req = create_test_request();
        let query = Some("tenant[]=other&tenant[0]=other&page=1".to_string());

        let mut config = QueryConfig::default();
        config.add.insert("tenant".to_string(), "mine".to_string());

        let result = transform_query(&query, &config, &req, false);
        assert_eq!(result.as_deref(), Some("page=1&tenant=mine"));
    }

    #[test]
    fn test_query_remove_all() {
        let req = create_test_request();
        let query = Some("page=2&limit=10".to_string());

        let mut config = QueryConfig::default();
        config.remove.push("page".to_string());
        config.remove.push("limit".to_string());

        let result = transform_query(&query, &config, &req, false);
        assert_eq!(result, None);
    }

    #[test]
    fn test_query_rename() {
        let req = create_test_request();
        let query = Some("old_name=value&other=data".to_string());

        let mut config = QueryConfig::default();
        config
            .rename
            .insert("old_name".to_string(), "new_name".to_string());

        let result = transform_query(&query, &config, &req, false);
        let result_str = result.expect("should have query string");

        assert!(result_str.contains("new_name=value"));
        assert!(result_str.contains("other=data"));
        assert!(!result_str.contains("old_name"));
    }

    /// Every copy of a repeated parameter is renamed, in place, so the
    /// upstream never sees the old name.
    #[test]
    fn a_repeated_query_parameter_is_renamed_in_every_copy() {
        let req = create_test_request();
        let mut config = QueryConfig::default();
        config.rename.insert("tag".to_string(), "label".to_string());
        let result = transform_query(&Some("tag=a&x=1&tag=b".to_string()), &config, &req, false);
        assert_eq!(result.as_deref(), Some("label=a&x=1&label=b"));
    }

    #[test]
    fn test_query_empty() {
        let req = create_test_request();

        let mut config = QueryConfig::default();
        config
            .add
            .insert("new_param".to_string(), "value".to_string());

        let result = transform_query(&None, &config, &req, false);
        assert_eq!(result, Some("new_param=value".to_string()));
    }

    #[test]
    fn test_query_variable_interpolation() {
        let req = create_test_request();
        let query = Some("existing=value".to_string());

        let mut config = QueryConfig::default();
        config
            .add
            .insert("user_id".to_string(), "$path.id".to_string());
        config
            .add
            .insert("client".to_string(), "$client_ip".to_string());

        let result = transform_query(&query, &config, &req, false);
        let result_str = result.expect("should have query string");

        assert!(result_str.contains("user_id=123"));
        assert!(result_str.contains("client=192.168.1.1"));
    }

    #[test]
    fn test_query_transformation_order() {
        let req = create_test_request();
        let query = Some("to_remove=x&to_rename=y&to_overwrite=old".to_string());

        let mut config = QueryConfig::default();
        config.remove.push("to_remove".to_string());
        config
            .rename
            .insert("to_rename".to_string(), "renamed".to_string());
        config
            .add
            .insert("to_overwrite".to_string(), "new".to_string());
        config.add.insert("added".to_string(), "value".to_string());

        let result = transform_query(&query, &config, &req, false);
        let result_str = result.expect("should have query string");

        assert!(!result_str.contains("to_remove"));
        assert!(result_str.contains("renamed=y"));
        assert!(result_str.contains("to_overwrite=new"));
        assert!(result_str.contains("added=value"));
    }

    #[test]
    fn test_query_url_encoding() {
        let req = create_test_request();
        let query = Some("name=hello%20world&special=%3D%26".to_string());

        let config = QueryConfig::default();

        let result = transform_query(&query, &config, &req, false);
        let result_str = result.expect("should have query string");

        assert!(
            result_str.contains("name=hello+world") || result_str.contains("name=hello%20world")
        );
        assert!(result_str.contains("special"));
    }

    // -- Path transformation tests ------------------------------------------

    #[test]
    fn test_path_strip_prefix() {
        let config = PathConfig {
            strip_prefix: Some("/api/v2".to_string()),
            add_prefix: None,
            replace: None,
        };

        assert_eq!(transform_path("/api/v2/users", &config), "/users");
        assert_eq!(transform_path("/api/v2/users/123", &config), "/users/123");
        assert_eq!(transform_path("/api/v2", &config), "/");
        assert_eq!(transform_path("/other/path", &config), "/other/path");
        // Whole segments only: `/api/v2` is not a prefix of `/api/v20/x`.
        assert_eq!(transform_path("/api/v20/x", &config), "/api/v20/x");

        let trailing = PathConfig {
            strip_prefix: Some("/api/v2/".to_string()),
            add_prefix: None,
            replace: None,
        };
        assert_eq!(transform_path("/api/v2/users", &trailing), "/users");
    }

    #[test]
    fn test_path_add_prefix() {
        let config = PathConfig {
            strip_prefix: None,
            add_prefix: Some("/internal".to_string()),
            replace: None,
        };

        assert_eq!(transform_path("/users", &config), "/internal/users");
        assert_eq!(transform_path("/users/123", &config), "/internal/users/123");
    }

    #[test]
    fn test_path_add_prefix_normalization() {
        let mut config = PathConfig {
            strip_prefix: None,
            add_prefix: Some("internal/".to_string()),
            replace: None,
        };

        assert_eq!(transform_path("/users", &config), "/internal/users");

        config.add_prefix = Some("/internal/".to_string());
        assert_eq!(transform_path("/users", &config), "/internal/users");
    }

    #[test]
    fn test_path_strip_and_add_prefix() {
        let config = PathConfig {
            strip_prefix: Some("/api/v2".to_string()),
            add_prefix: Some("/internal".to_string()),
            replace: None,
        };

        assert_eq!(transform_path("/api/v2/users", &config), "/internal/users");
        assert_eq!(
            transform_path("/api/v2/users/123", &config),
            "/internal/users/123"
        );
    }

    #[test]
    fn test_path_regex_replace() {
        let config = PathConfig {
            strip_prefix: None,
            add_prefix: None,
            replace: Some(PathReplaceConfig {
                pattern: Pattern::new(r"/v\d+/"),
                replacement: "/".to_string(),
            }),
        };

        assert_eq!(transform_path("/api/v1/users", &config), "/api/users");
        assert_eq!(transform_path("/api/v2/orders", &config), "/api/orders");
        assert_eq!(transform_path("/api/users", &config), "/api/users");
    }

    /// A replacement that consumes the leading `/` still yields a path, so
    /// the dispatcher never joins the remainder onto its upstream's host.
    #[test]
    fn a_replaced_path_keeps_its_leading_slash() {
        let config = PathConfig {
            strip_prefix: None,
            add_prefix: None,
            replace: Some(PathReplaceConfig {
                pattern: Pattern::new(r"^/api/(.*)"),
                replacement: "$1".to_string(),
            }),
        };
        assert_eq!(transform_path("/api/users", &config), "/users");
        assert_eq!(transform_path("/api/@evil.com/x", &config), "/@evil.com/x");
    }

    #[test]
    fn test_path_regex_with_capture_groups() {
        let config = PathConfig {
            strip_prefix: None,
            add_prefix: None,
            replace: Some(PathReplaceConfig {
                pattern: Pattern::new(r"/users/(\d+)"),
                replacement: "/user/$1/profile".to_string(),
            }),
        };

        assert_eq!(transform_path("/users/123", &config), "/user/123/profile");
        assert_eq!(
            transform_path("/users/456/data", &config),
            "/user/456/profile/data"
        );
    }

    #[test]
    fn test_path_all_transformations() {
        let config = PathConfig {
            strip_prefix: Some("/api".to_string()),
            add_prefix: Some("/internal".to_string()),
            replace: Some(PathReplaceConfig {
                pattern: Pattern::new(r"/v\d+"),
                replacement: "".to_string(),
            }),
        };

        assert_eq!(transform_path("/api/v2/users", &config), "/internal/users");
    }

    #[test]
    fn test_path_empty() {
        let config = PathConfig {
            strip_prefix: None,
            add_prefix: Some("/api".to_string()),
            replace: None,
        };

        assert_eq!(transform_path("", &config), "/api/");
    }

    #[test]
    fn test_path_root() {
        let config = PathConfig {
            strip_prefix: None,
            add_prefix: Some("/api".to_string()),
            replace: None,
        };

        assert_eq!(transform_path("/", &config), "/api/");
    }

    // -- Body transformation tests ------------------------------------------

    fn create_post_request() -> Request {
        let mut path_params = BTreeMap::new();
        path_params.insert("id".to_string(), "123".to_string());

        {
            let mut req = Request::new("POST", "/users/123")
                .with_query("page=2")
                .with_body(br#"{"user":"john","age":30}"#.to_vec())
                .with_client_ip("192.168.1.1");
            req.path_params = path_params;
            req
        }
    }

    #[test]
    fn test_body_add_simple_field() {
        let req = create_post_request();
        let body = Some(br#"{"user":"john"}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .add
            .insert("/gateway".to_string(), "barbacane".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user"], "john");
        assert_eq!(json["gateway"], "barbacane");
    }

    #[test]
    fn test_body_add_nested_field() {
        let req = create_post_request();
        let body = Some(br#"{"user":"john"}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .add
            .insert("/metadata/gateway".to_string(), "barbacane".to_string());
        config
            .add
            .insert("/metadata/version".to_string(), "1.0".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user"], "john");
        assert_eq!(json["metadata"]["gateway"], "barbacane");
        assert_eq!(json["metadata"]["version"], "1.0");
    }

    #[test]
    fn test_body_add_with_interpolation() {
        let req = create_post_request();
        let body = Some(br#"{"user":"john"}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .add
            .insert("/userId".to_string(), "$path.id".to_string());
        config
            .add
            .insert("/clientIp".to_string(), "$client_ip".to_string());
        config
            .add
            .insert("/page".to_string(), "$query.page".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        // Numeric strings from query/path should be preserved as JSON numbers
        assert_eq!(json["userId"], 123);
        assert_eq!(json["clientIp"], "192.168.1.1");
        assert_eq!(json["page"], 2);
    }

    #[test]
    fn test_body_remove_field() {
        let req = create_post_request();
        let body = Some(br#"{"user":"john","password":"secret","age":30}"#.to_vec());

        let mut config = BodyConfig::default();
        config.remove.push("/password".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user"], "john");
        assert_eq!(json["age"], 30);
        assert_eq!(json.get("password"), None);
    }

    #[test]
    fn test_body_remove_nested_field() {
        let req = create_post_request();
        let body = Some(br#"{"user":"john","metadata":{"internal":true,"public":"yes"}}"#.to_vec());

        let mut config = BodyConfig::default();
        config.remove.push("/metadata/internal".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user"], "john");
        assert_eq!(json["metadata"]["public"], "yes");
        assert_eq!(json["metadata"].get("internal"), None);
    }

    #[test]
    fn test_body_rename_field() {
        let req = create_post_request();
        let body = Some(br#"{"userName":"john","age":30}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .rename
            .insert("/userName".to_string(), "/user_name".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user_name"], "john");
        assert_eq!(json["age"], 30);
        assert_eq!(json.get("userName"), None);
    }

    #[test]
    fn test_body_rename_nested_field() {
        let req = create_post_request();
        let body = Some(br#"{"metadata":{"oldName":"value"}}"#.to_vec());

        let mut config = BodyConfig::default();
        config.rename.insert(
            "/metadata/oldName".to_string(),
            "/metadata/newName".to_string(),
        );

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["metadata"]["newName"], "value");
        assert_eq!(json["metadata"].get("oldName"), None);
    }

    #[test]
    fn test_body_rename_same_pointer() {
        let req = create_post_request();
        let body = Some(br#"{"field":"value","other":"keep"}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .rename
            .insert("/field".to_string(), "/field".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        // rename with identical source and destination is a no-op — field must survive
        assert_eq!(json["field"], "value");
        assert_eq!(json["other"], "keep");
    }

    #[test]
    fn test_body_rename_array_element_field() {
        let req = create_post_request();
        let body = Some(br#"{"items":[{"oldKey":"val1"},{"oldKey":"val2"}]}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .rename
            .insert("/items/0/oldKey".to_string(), "/items/0/newKey".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["items"][0]["newKey"], "val1");
        assert_eq!(json["items"][0].get("oldKey"), None);
        // items[1] is untouched
        assert_eq!(json["items"][1]["oldKey"], "val2");
    }

    #[test]
    fn test_body_transformation_order() {
        let req = create_post_request();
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

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json.get("toRemove"), None);
        assert_eq!(json["renamed"], "y");
        assert_eq!(json["toOverwrite"], "new");
        assert_eq!(json["added"], "value");
    }

    #[test]
    fn test_body_non_json() {
        let req = create_post_request();
        let body = Some(b"not json".to_vec());

        let mut config = BodyConfig::default();
        config.add.insert("/field".to_string(), "value".to_string());

        assert!(transform_body(&body, &config, &req, false).is_err());
    }

    #[test]
    fn test_body_empty() {
        let req = create_post_request();
        let body = None;

        let mut config = BodyConfig::default();
        config.add.insert("/field".to_string(), "value".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        assert_eq!(result, None);
    }

    #[test]
    fn test_body_nonexistent_pointer() {
        let req = create_post_request();
        let body = Some(br#"{"user":"john"}"#.to_vec());

        let mut config = BodyConfig::default();
        config.remove.push("/nonexistent/deeply/nested".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        assert!(result.is_some());
    }

    #[test]
    fn test_body_array_pointer() {
        let req = create_post_request();
        let body = Some(br#"{"items":[{"id":1},{"id":2}]}"#.to_vec());

        let mut config = BodyConfig::default();
        config
            .add
            .insert("/items/0/gateway".to_string(), "barbacane".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["items"][0]["gateway"], "barbacane");
        assert_eq!(json["items"][1].get("gateway"), None);
    }

    // -- to_json_value tests ------------------------------------------------

    #[test]
    fn test_to_json_value_number() {
        assert_eq!(to_json_value("42"), Value::Number(42.into()));
        assert_eq!(to_json_value("2"), Value::Number(2.into()));
    }

    #[test]
    fn test_to_json_value_bool() {
        assert_eq!(to_json_value("true"), Value::Bool(true));
        assert_eq!(to_json_value("false"), Value::Bool(false));
    }

    #[test]
    fn test_to_json_value_string() {
        assert_eq!(
            to_json_value("barbacane"),
            Value::String("barbacane".to_string())
        );
        assert_eq!(
            to_json_value("192.168.1.1"),
            Value::String("192.168.1.1".to_string())
        );
    }

    #[test]
    fn a_value_is_never_more_than_a_scalar() {
        for s in [r#"{"role":"admin"}"#, r#"["admin"]"#, "null", r#""quoted""#] {
            assert_eq!(to_json_value(s), Value::String(s.to_string()), "{s}");
        }
    }

    #[test]
    fn a_header_cannot_add_structure_to_the_body() {
        let req = Request::new("POST", "/users")
            .with_header("x-user", r#"{"id":"u1","roles":["admin"]}"#)
            .with_query("tags=%5B%22a%22%5D");
        let body = Some(br#"{"name":"n"}"#.to_vec());
        let mut config = BodyConfig::default();
        config
            .add
            .insert("/user".to_string(), "$header.x-user".to_string());
        config
            .add
            .insert("/tags".to_string(), "$query.tags".to_string());

        let result =
            transform_body(&body, &config, &req, false).expect("a body the rules apply to");
        let json: Value =
            serde_json::from_slice(&result.expect("should have body")).expect("valid json");

        assert_eq!(json["user"], r#"{"id":"u1","roles":["admin"]}"#);
        assert_eq!(json["tags"], r#"["a"]"#);
    }

    // -- Integration / snapshot tests ---------------------------------------

    #[test]
    fn test_on_request_snapshot_isolation() {
        // Verify that body interpolation reads from the original request,
        // not the mutated one (query-to-body use case).
        let mut plugin = RequestTransformer {
            headers: None,
            querystring: Some(QueryConfig {
                add: BTreeMap::new(),
                remove: vec!["userId".to_string()],
                rename: BTreeMap::new(),
            }),
            path: None,
            body: Some(BodyConfig {
                add: {
                    let mut m = BTreeMap::new();
                    m.insert("/userId".to_string(), "$query.userId".to_string());
                    m
                },
                remove: vec![],
                rename: BTreeMap::new(),
            }),
            skip_if_empty: false,
        };

        let req = Request::new("POST", "/query-to-body")
            .with_query("userId=42")
            .with_header("content-type", "application/json")
            .with_body(br#"{"existing":"data"}"#.to_vec())
            .with_client_ip("127.0.0.1");

        let result = plugin.on_request(req);
        if let Action::Continue(modified) = result {
            // userId should have been removed from query
            assert_eq!(modified.query, None);

            // userId should have been injected into body from the ORIGINAL query
            let json: Value =
                serde_json::from_slice(modified.body.as_ref().expect("should have body"))
                    .expect("valid json");
            assert_eq!(json["userId"], 42);
            assert_eq!(json["existing"], "data");
        } else {
            panic!("Expected Action::Continue");
        }
    }

    /// A field the body rules remove must not reach the upstream in a body the
    /// plugin could not read: one it cannot parse, one under another media
    /// type, one after a byte order mark.
    #[test]
    fn a_removed_field_never_passes_in_a_body_the_rules_cannot_read() {
        let mut plugin: RequestTransformer =
            serde_json::from_str(r#"{"body": {"remove": ["/role"]}}"#).expect("valid");
        let deep = format!(
            "{{\"role\":\"admin\",\"x\":{}{}}}",
            "[".repeat(200),
            "]".repeat(200)
        );
        for (content_type, body) in [
            (
                Some("application/json"),
                b"\xef\xbb\xbf{\"role\":\"admin\"}".to_vec(),
            ),
            (Some("text/plain"), br#"{"role":"admin"}"#.to_vec()),
            (None, br#"{"role":"admin"}"#.to_vec()),
            (Some("application/json"), deep.into_bytes()),
            (Some("application/json"), br#"{"role":"admin""#.to_vec()),
        ] {
            let mut req = Request::new("POST", "/items")
                .with_body(body.clone())
                .with_client_ip("127.0.0.1");
            if let Some(content_type) = content_type {
                req = req.with_header("content-type", content_type);
            }
            match plugin.on_request(req) {
                Action::ShortCircuit(response) => assert_eq!(response.status, 400),
                other => {
                    let Action::Continue(modified) = other else {
                        panic!("neither continued nor refused");
                    };
                    let forwarded = modified.body.unwrap_or_default();
                    assert!(
                        !String::from_utf8_lossy(&forwarded).contains("role"),
                        "{content_type:?} {}: forwarded {}",
                        String::from_utf8_lossy(&body),
                        String::from_utf8_lossy(&forwarded)
                    );
                }
            }
        }

        let req = Request::new("POST", "/items")
            .with_header("content-type", "application/json")
            .with_body(br#"{"role":"admin","name":"n"}"#.to_vec())
            .with_client_ip("127.0.0.1");
        match plugin.on_request(req) {
            Action::Continue(modified) => {
                let json: Value =
                    serde_json::from_slice(&modified.body.expect("a body")).expect("valid json");
                assert_eq!(json, serde_json::json!({"name": "n"}));
            }
            Action::ShortCircuit(response) => panic!("refused a JSON body: {}", response.status),
            _ => panic!("neither continued nor refused"),
        }
        let req = Request::new("POST", "/items").with_client_ip("127.0.0.1");
        assert!(
            matches!(plugin.on_request(req), Action::Continue(_)),
            "refused a request without a body"
        );
    }

    /// An invalid `path.replace` pattern fails `init`, where the configuration
    /// is read.
    #[test]
    fn an_invalid_path_pattern_fails_init() {
        let error = serde_json::from_str::<RequestTransformer>(
            r#"{"path": {"replace": {"pattern": "(", "replacement": ""}}}"#,
        )
        .err()
        .expect("refused");
        assert!(
            error.to_string().contains("invalid regex pattern '('"),
            "{error}"
        );

        let mut plugin: RequestTransformer = serde_json::from_str(
            r#"{"path": {"replace": {"pattern": "/v\\d+", "replacement": ""}}}"#,
        )
        .expect("valid");
        let req = Request::new("GET", "/api/v2/users").with_client_ip("127.0.0.1");
        match plugin.on_request(req) {
            Action::Continue(modified) => assert_eq!(modified.path, "/api/users"),
            _ => panic!("Expected Action::Continue"),
        }
    }

    /// Body transforms apply to a JSON body, as the content type says; another
    /// body passes unchanged when the rules only add fields.
    #[test]
    fn body_transforms_follow_the_content_type() {
        let mut plugin: RequestTransformer =
            serde_json::from_str(r#"{"body": {"add": {"/added": "yes"}}}"#).unwrap();
        let send = |plugin: &mut RequestTransformer, content_type: &str| {
            let mut headers = BTreeMap::new();
            headers.insert("content-type".to_string(), content_type.to_string());
            let req = Request::new("POST", "/x")
                .with_headers(headers)
                .with_body(br#"{"a":1}"#.to_vec());
            match plugin.on_request(req) {
                Action::Continue(modified) => modified.body_string().unwrap_or_default(),
                Action::ShortCircuit(response) => format!("refused {}", response.status),
                _ => panic!("Expected Action::Continue or a refusal"),
            }
        };
        assert!(send(&mut plugin, "application/json; charset=utf-8").contains("added"));
        assert!(send(&mut plugin, "application/merge-patch+json").contains("added"));
        assert_eq!(send(&mut plugin, "text/plain"), r#"{"a":1}"#);
    }

    #[test]
    fn test_config_deserialization_defaults() {
        let config: RequestTransformer = serde_json::from_str("{}").expect("valid json");
        assert!(config.headers.is_none());
        assert!(config.querystring.is_none());
        assert!(config.path.is_none());
        assert!(config.body.is_none());
    }

    #[test]
    fn test_config_deserialization_full() {
        let json = r#"{
            "headers": {
                "add": {"x-gateway": "barbacane"},
                "set": {"x-default": "value"},
                "remove": ["authorization"],
                "rename": {"x-old": "x-new"}
            },
            "querystring": {
                "add": {"version": "1.0"},
                "remove": ["internal"],
                "rename": {"old": "new"}
            },
            "path": {
                "strip_prefix": "/api/v2",
                "add_prefix": "/internal"
            },
            "body": {
                "add": {"/gateway": "barbacane"},
                "remove": ["/password"],
                "rename": {"/userName": "/user_name"}
            }
        }"#;

        let config: RequestTransformer = serde_json::from_str(json).expect("valid json");
        assert!(config.headers.is_some());
        assert!(config.querystring.is_some());
        assert!(config.path.is_some());
        assert!(config.body.is_some());

        let h = config.headers.expect("set above");
        assert_eq!(h.add.get("x-gateway"), Some(&"barbacane".to_string()));
        assert_eq!(h.set.get("x-default"), Some(&"value".to_string()));
        assert_eq!(h.remove, vec!["authorization"]);
        assert_eq!(h.rename.get("x-old"), Some(&"x-new".to_string()));
    }

    // -- skip_if_empty ------------------------------------------------------

    /// A request with only the given headers (names lowercased, as the host
    /// delivers them) and query string.
    fn request_with(headers: &[(&str, &str)], query: Option<&str>) -> Request {
        {
            let mut req = Request::new("GET", "/items").with_client_ip("10.0.0.1");
            req.query = query.map(str::to_string);
            req.headers = headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            req
        }
    }

    fn has_empty(template: &str, req: &Request) -> bool {
        interpolate(template, req).has_empty_variable
    }

    fn transformer(config: &str) -> RequestTransformer {
        serde_json::from_str(config).expect("valid config")
    }

    fn headers_after(t: &mut RequestTransformer, req: Request) -> BTreeMap<String, String> {
        match t.on_request(req) {
            Action::Continue(r) => r.headers,
            _ => panic!("request-transformer always continues"),
        }
    }

    #[test]
    fn test_empty_flag_literals_never_count() {
        let req = request_with(&[], None);
        assert!(!has_empty("static", &req));
        assert!(!has_empty("", &req), "a literal empty value is intentional");
        assert!(!has_empty("price: $5", &req), "`$5` is not a variable");
        assert!(
            !has_empty("$unknown.thing", &req),
            "unknown variables stay literal"
        );
        assert!(!has_empty("Bearer $", &req), "a trailing `$` is literal");
        assert!(!has_empty("$$", &req));
    }

    #[test]
    fn test_empty_flag_missing_variables() {
        let req = request_with(&[], None);
        for template in [
            "$cookie.sso_token",
            "$header.x-user",
            "$query.page",
            "$path.id",
            "Bearer $cookie.sso_token",
        ] {
            assert!(has_empty(template, &req), "{template} is missing");
        }
    }

    #[test]
    fn test_empty_flag_present_but_empty_values() {
        let req = request_with(
            &[("x-user", ""), ("cookie", "a=; b= ; c=\"\"")],
            Some("page=&flag"),
        );
        assert!(
            has_empty("$header.x-user", &req),
            "header with an empty value"
        );
        assert!(has_empty("$cookie.a", &req), "cookie `a=`");
        assert!(has_empty("$cookie.b", &req), "cookie value is trimmed");
        assert!(has_empty("$cookie.c", &req), "quoted empty cookie");
        assert!(has_empty("$query.page", &req), "`page=`");
        assert!(has_empty("$query.flag", &req), "`flag` without `=`");
    }

    #[test]
    fn test_empty_flag_values_that_are_not_empty() {
        let req = request_with(
            &[("cookie", "zero=0; space=\" \""), ("x-false", "false")],
            Some("n=0"),
        );
        assert!(!has_empty("$cookie.zero", &req), "`0` is a value");
        assert!(
            !has_empty("$cookie.space", &req),
            "a quoted space is a value"
        );
        assert!(!has_empty("$header.x-false", &req));
        assert!(!has_empty("$query.n", &req));
        assert!(!has_empty("$client_ip", &req));
    }

    #[test]
    fn test_empty_flag_cookie_name_is_case_sensitive() {
        let req = request_with(&[("cookie", "SSO_TOKEN=abc")], None);
        assert!(has_empty("$cookie.sso_token", &req));
        assert!(!has_empty("$cookie.SSO_TOKEN", &req));
    }

    #[test]
    fn test_empty_flag_any_empty_variable_counts() {
        let req = request_with(&[("cookie", "a=1")], None);
        assert!(
            has_empty("$cookie.a-$cookie.b", &req),
            "one of two is empty"
        );
        assert!(has_empty("$cookie.b$cookie.a", &req), "adjacent variables");
        assert!(!has_empty("$cookie.a/$cookie.a", &req));
    }

    #[test]
    fn test_empty_flag_client_ip() {
        let mut req = request_with(&[], None);
        req.client_ip = String::new();
        assert!(has_empty("$client_ip", &req));
    }

    #[test]
    fn test_empty_flag_context() {
        mock_host::reset();
        mock_host::context_set("auth.sub", "user-42");
        mock_host::context_set("auth.blank", "");
        let req = request_with(&[], None);
        assert!(!has_empty("context:auth.sub", &req));
        assert!(has_empty("context:auth.blank", &req));
        assert!(has_empty("context:missing", &req));
        mock_host::reset();
    }

    /// Request headers in, and the `Authorization` the upstream receives.
    type MatrixCase<'a> = (&'a [(&'a str, &'a str)], Option<&'a str>);

    /// Bearer from a cookie: an incoming `Authorization` wins, the SSO cookie is
    /// the fallback, and without either no header is sent.
    #[test]
    fn test_skip_if_empty_bearer_from_cookie_matrix() {
        let config = r#"{
            "skip_if_empty": true,
            "headers": {"set": {"Authorization": "Bearer $cookie.sso_token"}}
        }"#;
        let cases: [MatrixCase; 7] = [
            (&[], None),
            (&[("authorization", "Bearer tok")], Some("Bearer tok")),
            (
                &[("authorization", "Bearer tok"), ("cookie", "sso_token=ck")],
                Some("Bearer tok"),
            ),
            (&[("cookie", "sso_token=ck")], Some("Bearer ck")),
            (&[("cookie", "sso_token=")], None),
            (&[("cookie", "other=ck")], None),
            (
                &[("cookie", "other=x; sso_token=ck; last=y")],
                Some("Bearer ck"),
            ),
        ];
        for (headers, expected) in cases {
            let mut t = transformer(config);
            let out = headers_after(&mut t, request_with(headers, None));
            assert_eq!(
                out.get("authorization").map(String::as_str),
                expected,
                "headers in: {headers:?}"
            );
        }
    }

    #[test]
    fn test_skip_if_empty_keeps_a_present_but_malformed_authorization() {
        // `set` only fills an absent header, so an incoming value is kept
        // whatever it is; replacing a malformed one needs a conditional.
        let mut t = transformer(
            r#"{"skip_if_empty": true,
                "headers": {"set": {"Authorization": "Bearer $cookie.sso_token"}}}"#,
        );
        let out = headers_after(
            &mut t,
            request_with(
                &[("authorization", "Bearer "), ("cookie", "sso_token=ck")],
                None,
            ),
        );
        assert_eq!(
            out.get("authorization").map(String::as_str),
            Some("Bearer ")
        );
    }

    #[test]
    fn test_skip_if_empty_off_keeps_writing_empty_values() {
        let mut t =
            transformer(r#"{"headers": {"set": {"Authorization": "Bearer $cookie.sso_token"}}}"#);
        let out = headers_after(&mut t, request_with(&[], None));
        assert_eq!(
            out.get("authorization").map(String::as_str),
            Some("Bearer ")
        );

        let mut t = transformer(
            r#"{"skip_if_empty": false,
                "headers": {"add": {"X-User": "$header.x-missing"}}}"#,
        );
        let out = headers_after(&mut t, request_with(&[], None));
        assert_eq!(out.get("x-user").map(String::as_str), Some(""));
    }

    #[test]
    fn test_skip_if_empty_add_leaves_the_existing_header() {
        let mut t = transformer(
            r#"{"skip_if_empty": true,
                "headers": {"add": {"X-User": "$header.x-source"}}}"#,
        );
        // The empty `add` neither overwrites nor removes what is there.
        let out = headers_after(&mut t, request_with(&[("x-user", "kept")], None));
        assert_eq!(out.get("x-user").map(String::as_str), Some("kept"));

        let out = headers_after(&mut t, request_with(&[], None));
        assert!(!out.contains_key("x-user"));

        let out = headers_after(
            &mut t,
            request_with(&[("x-user", "old"), ("x-source", "new")], None),
        );
        assert_eq!(out.get("x-user").map(String::as_str), Some("new"));
    }

    #[test]
    fn test_skip_if_empty_is_per_entry() {
        let mut t = transformer(
            r#"{"skip_if_empty": true,
                "headers": {
                    "set": {"X-Has": "$cookie.a", "X-Missing": "$cookie.b", "X-Literal": "static"},
                    "add": {"X-Empty-Literal": ""}
                }}"#,
        );
        let out = headers_after(&mut t, request_with(&[("cookie", "a=1")], None));
        assert_eq!(out.get("x-has").map(String::as_str), Some("1"));
        assert!(!out.contains_key("x-missing"));
        assert_eq!(out.get("x-literal").map(String::as_str), Some("static"));
        assert_eq!(
            out.get("x-empty-literal").map(String::as_str),
            Some(""),
            "a literal empty value is written"
        );
    }

    #[test]
    fn test_skip_if_empty_after_remove_leaves_the_header_absent() {
        // remove runs before set, and variables read the original request, so
        // removing a header and setting it from an empty variable drops it.
        let mut t = transformer(
            r#"{"skip_if_empty": true,
                "headers": {
                    "remove": ["Authorization"],
                    "set": {"Authorization": "Bearer $cookie.sso_token"}
                }}"#,
        );
        let out = headers_after(
            &mut t,
            request_with(&[("authorization", "Bearer old")], None),
        );
        assert!(!out.contains_key("authorization"));

        let out = headers_after(
            &mut t,
            request_with(
                &[("authorization", "Bearer old"), ("cookie", "sso_token=ck")],
                None,
            ),
        );
        assert_eq!(
            out.get("authorization").map(String::as_str),
            Some("Bearer ck")
        );
    }

    #[test]
    fn test_skip_if_empty_reads_the_original_request_after_rename() {
        // `$header.x-token` resolves against the original request, so it still
        // finds the header that rename moved away.
        let mut t = transformer(
            r#"{"skip_if_empty": true,
                "headers": {
                    "rename": {"X-Token": "X-Moved"},
                    "set": {"Authorization": "Bearer $header.x-token"}
                }}"#,
        );
        let out = headers_after(&mut t, request_with(&[("x-token", "abc")], None));
        assert_eq!(out.get("x-moved").map(String::as_str), Some("abc"));
        assert_eq!(
            out.get("authorization").map(String::as_str),
            Some("Bearer abc")
        );
    }

    #[test]
    fn test_skip_if_empty_set_name_is_case_insensitive() {
        let mut t = transformer(
            r#"{"skip_if_empty": true,
                "headers": {"set": {"AUTHORIZATION": "Bearer $cookie.sso_token"}}}"#,
        );
        let out = headers_after(
            &mut t,
            request_with(
                &[("authorization", "Bearer tok"), ("cookie", "sso_token=ck")],
                None,
            ),
        );
        assert_eq!(
            out.get("authorization").map(String::as_str),
            Some("Bearer tok")
        );
        assert_eq!(out.len(), 2, "no second, differently cased header");
    }

    #[test]
    fn test_skip_if_empty_query_add() {
        let req = request_with(&[], Some("tenant=keep&page=2"));
        let config = QueryConfig {
            add: [
                ("tenant".to_string(), "$header.x-tenant".to_string()),
                ("size".to_string(), "$query.page".to_string()),
            ]
            .into(),
            ..Default::default()
        };

        let skipped = transform_query(&req.query, &config, &req, true).expect("query");
        let params = parse_query_params(&Some(skipped));
        assert!(
            params.contains(&("tenant".to_string(), "keep".to_string())),
            "not removed"
        );
        assert!(params.contains(&("size".to_string(), "2".to_string())));

        let written = transform_query(&req.query, &config, &req, false).expect("query");
        let params = parse_query_params(&Some(written));
        assert!(params.contains(&("tenant".to_string(), String::new())));
    }

    #[test]
    fn test_skip_if_empty_query_add_to_an_absent_query() {
        let req = request_with(&[], None);
        let config = QueryConfig {
            add: [("tenant".to_string(), "$header.x-tenant".to_string())].into(),
            ..Default::default()
        };
        assert_eq!(transform_query(&None, &config, &req, true), None);
        assert_eq!(
            transform_query(&None, &config, &req, false).as_deref(),
            Some("tenant=")
        );
    }

    #[test]
    fn test_skip_if_empty_body_add() {
        let req = request_with(&[("cookie", "a=1")], Some("page=3"));
        let body = Some(br#"{"user":"kept"}"#.to_vec());
        let config = BodyConfig {
            add: [
                ("/user".to_string(), "$header.x-user".to_string()),
                ("/missing".to_string(), "$cookie.b".to_string()),
                ("/page".to_string(), "$query.page".to_string()),
                ("/source".to_string(), "gateway".to_string()),
            ]
            .into(),
            ..Default::default()
        };

        let skipped = transform_body(&body, &config, &req, true)
            .expect("body")
            .expect("a body the rules apply to");
        let json: Value = serde_json::from_slice(&skipped).expect("json");
        assert_eq!(json["user"], "kept", "the existing field is untouched");
        assert!(json.get("missing").is_none());
        assert_eq!(json["page"], 3);
        assert_eq!(json["source"], "gateway");

        let written = transform_body(&body, &config, &req, false)
            .expect("body")
            .expect("a body the rules apply to");
        let json: Value = serde_json::from_slice(&written).expect("json");
        assert_eq!(json["user"], "");
        assert_eq!(json["missing"], "");
    }

    #[test]
    fn test_skip_if_empty_body_add_embedded_variable() {
        let req = request_with(&[], None);
        let body = Some(br#"{}"#.to_vec());
        let config = BodyConfig {
            add: [("/auth".to_string(), "Bearer $cookie.sso_token".to_string())].into(),
            ..Default::default()
        };
        let skipped = transform_body(&body, &config, &req, true)
            .expect("body")
            .expect("a body the rules apply to");
        assert_eq!(skipped, b"{}");
    }

    #[test]
    fn test_skip_if_empty_config() {
        assert!(!transformer("{}").skip_if_empty, "off by default");
        assert!(transformer(r#"{"skip_if_empty": true}"#).skip_if_empty);
        assert!(!transformer(r#"{"skip_if_empty": false}"#).skip_if_empty);
        assert!(
            serde_json::from_str::<RequestTransformer>(r#"{"skip_if_empty": "yes"}"#).is_err(),
            "only a boolean"
        );
    }
}
