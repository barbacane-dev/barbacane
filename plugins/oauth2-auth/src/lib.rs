//! OAuth2 token introspection middleware plugin for Barbacane API gateway.
//!
//! Validates Bearer tokens via RFC 7662 token introspection and rejects
//! unauthenticated requests with 401 Unauthorized or 403 Forbidden.

use barbacane_plugin_sdk::context;
use barbacane_plugin_sdk::groups;
use barbacane_plugin_sdk::http::{call, HttpError, HttpRequest};
use barbacane_plugin_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// OAuth2 token introspection middleware configuration.
#[barbacane_middleware]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuth2Auth {
    /// Token introspection endpoint URL (RFC 7662).
    introspection_endpoint: String,

    /// Client ID for introspection request.
    client_id: String,

    /// Client secret for introspection request.
    client_secret: String,

    /// Required scopes (space-separated). If set, token must have all these scopes.
    #[serde(default)]
    required_scopes: Option<String>,

    /// Expected audience (`aud`). If set, the introspection response's `aud` must
    /// contain this value; otherwise tokens minted for any audience at this
    /// authorization server are accepted (confused-deputy risk on shared IdPs).
    #[serde(default = "no_audience", deserialize_with = "audience")]
    audience: Option<String>,

    /// Request timeout in seconds for introspection call.
    #[serde(default = "default_timeout")]
    timeout: f64,
}

fn default_timeout() -> f64 {
    5.0 // 5 seconds default for auth calls
}

/// The `audience` setting. Without one, tokens for any audience at this authorization server are
/// accepted (confused-deputy risk on shared IdPs), which `init` warns about.
fn audience<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let audience = Option::<String>::deserialize(deserializer)?;
    if audience.is_none() {
        warn_no_audience();
    }
    Ok(audience)
}

/// No `audience` setting: `init` warns.
fn no_audience() -> Option<String> {
    warn_no_audience();
    None
}

#[cfg(target_arch = "wasm32")]
fn warn_no_audience() {
    barbacane_plugin_sdk::log::warn(
        "oauth2-auth: no 'audience' configured; tokens for any audience at this authorization server are accepted (confused-deputy risk). Set 'audience' for multi-RP setups.",
    );
}

/// Counts the warnings, for the tests.
#[cfg(not(target_arch = "wasm32"))]
fn warn_no_audience() {
    NO_AUDIENCE_WARNINGS.with(|count| count.set(count.get() + 1));
}

/// A `scope` member: a space-separated string (RFC 7662 section 2.2) or an
/// array of scope tokens, which becomes that string. A token that is empty or
/// holds whitespace makes the response invalid.
fn scope_claim<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Scope {
        Text(String),
        Tokens(Vec<String>),
    }
    match Option::<Scope>::deserialize(deserializer)? {
        None => Ok(None),
        Some(Scope::Text(text)) => Ok(Some(text)),
        Some(Scope::Tokens(tokens)) => {
            if tokens
                .iter()
                .any(|token| token.is_empty() || token.contains(char::is_whitespace))
            {
                return Err(serde::de::Error::custom(
                    "a scope token is empty or holds whitespace",
                ));
            }
            Ok(Some(tokens.join(" ")))
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static NO_AUDIENCE_WARNINGS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// RFC 7662 Token Introspection Response.
#[derive(Debug, Default, Deserialize, Serialize)]
struct IntrospectionResponse {
    /// REQUIRED. Whether the token is active.
    active: bool,

    /// OPTIONAL. Space-separated list of scopes, or an array of scope
    /// tokens.
    #[serde(default, deserialize_with = "scope_claim")]
    scope: Option<String>,

    /// OPTIONAL. Client identifier for the token.
    #[serde(default)]
    client_id: Option<String>,

    /// OPTIONAL. Human-readable identifier for the resource owner.
    #[serde(default)]
    username: Option<String>,

    /// OPTIONAL. Type of the token (e.g., "Bearer").
    #[serde(default)]
    token_type: Option<String>,

    /// OPTIONAL. Expiration time (Unix timestamp).
    #[serde(default)]
    exp: Option<u64>,

    /// OPTIONAL. Issued at time (Unix timestamp).
    #[serde(default)]
    iat: Option<u64>,

    /// OPTIONAL. Not before time (Unix timestamp).
    #[serde(default)]
    nbf: Option<u64>,

    /// OPTIONAL. Subject of the token.
    #[serde(default)]
    sub: Option<String>,

    /// OPTIONAL. Audience of the token.
    #[serde(default)]
    aud: Option<serde_json::Value>,

    /// OPTIONAL. Issuer of the token.
    #[serde(default)]
    iss: Option<String>,

    /// OPTIONAL. JWT ID.
    #[serde(default)]
    jti: Option<String>,

    /// Every other member of the response (RFC 7662 section 2.2 lets the
    /// server add its own), carried in `x-auth-claims`.
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

/// OAuth2 validation error.
#[derive(Debug)]
enum OAuth2Error {
    MissingToken,
    InvalidAuthHeader,
    IntrospectionFailed(String),
    TokenInactive,
    InsufficientScope,
    InvalidAudience,
}

impl OAuth2Error {
    fn as_str(&self) -> &'static str {
        match self {
            OAuth2Error::MissingToken => "missing_token",
            OAuth2Error::InvalidAuthHeader => "invalid_request",
            OAuth2Error::IntrospectionFailed(_) => "server_error",
            OAuth2Error::TokenInactive => "invalid_token",
            OAuth2Error::InsufficientScope => "insufficient_scope",
            OAuth2Error::InvalidAudience => "invalid_token",
        }
    }

    fn description(&self) -> String {
        match self {
            OAuth2Error::MissingToken => "Bearer token required".to_string(),
            OAuth2Error::InvalidAuthHeader => "Invalid Authorization header format".to_string(),
            OAuth2Error::IntrospectionFailed(_) => "Token introspection is unavailable".to_string(),
            OAuth2Error::TokenInactive => "Token is not active".to_string(),
            OAuth2Error::InsufficientScope => "Token does not have required scopes".to_string(),
            OAuth2Error::InvalidAudience => "Token audience mismatch".to_string(),
        }
    }

    fn status_code(&self) -> u16 {
        match self {
            OAuth2Error::InsufficientScope => 403,
            OAuth2Error::IntrospectionFailed(_) => 503,
            _ => 401,
        }
    }
}

impl OAuth2Auth {
    /// Handle incoming request - validate OAuth2 token via introspection.
    pub fn on_request(&mut self, req: Request) -> Action<Request> {
        match self.validate_request(&req) {
            Ok(introspection) => Action::Continue(self.admit(req, &introspection)),
            Err(e) => {
                if let OAuth2Error::IntrospectionFailed(cause) = &e {
                    barbacane_plugin_sdk::log::warn(&format!(
                        "token introspection failed: {cause}"
                    ));
                }
                Action::ShortCircuit(self.error_response(&e))
            }
        }
    }

    /// The request admitted with `introspection`: the identity headers and
    /// context the token gives it.
    fn admit(&self, req: Request, introspection: &IntrospectionResponse) -> Request {
        let mut modified_req = req;
        // A middleware earlier in the chain may have set another identity.
        barbacane_plugin_sdk::identity::clear(&mut modified_req.headers);

        if let Some(sub) = &introspection.sub {
            modified_req
                .headers
                .insert("x-auth-sub".to_string(), sub.clone());
        }

        if let Some(scope) = &introspection.scope {
            modified_req
                .headers
                .insert("x-auth-scope".to_string(), scope.clone());
            // Each space-separated scope is a group.
            let groups = groups::encode(scope.split_whitespace());
            if !groups.is_empty() {
                modified_req
                    .headers
                    .insert("x-auth-consumer-groups".to_string(), groups.clone());
                context::set(context::AUTH_GROUPS, &groups);
            }
        }

        if let Some(client_id) = &introspection.client_id {
            modified_req
                .headers
                .insert("x-auth-client-id".to_string(), client_id.clone());
        }

        if let Some(username) = &introspection.username {
            modified_req
                .headers
                .insert("x-auth-username".to_string(), username.clone());
        }

        // Standard consumer header: sub takes precedence, then username
        let consumer = introspection
            .sub
            .as_ref()
            .or(introspection.username.as_ref());
        if let Some(consumer_id) = consumer {
            modified_req
                .headers
                .insert("x-auth-consumer".to_string(), consumer_id.clone());
            context::set(context::AUTH_SUB, consumer_id);
        }

        // Serialize full introspection response for downstream
        if let Ok(claims_json) = serde_json::to_string(introspection) {
            modified_req
                .headers
                .insert("x-auth-claims".to_string(), claims_json);
        }

        modified_req
    }

    /// Pass through responses unchanged.
    pub fn on_response(&mut self, resp: Response) -> Response {
        resp
    }

    /// Validate the OAuth2 token via introspection.
    fn validate_request(&self, req: &Request) -> Result<IntrospectionResponse, OAuth2Error> {
        // Extract Bearer token
        let token = self.extract_token(req)?;

        // Call introspection endpoint
        let introspection = self.introspect_token(&token)?;

        // Check if token is active
        if !introspection.active {
            return Err(OAuth2Error::TokenInactive);
        }
        check_times(
            &introspection,
            barbacane_plugin_sdk::clock::unix_time_ms() / 1000,
        )?;

        // Check required scopes
        if let Some(required) = &self.required_scopes {
            self.check_scopes(&introspection, required)?;
        }

        // Check audience (confused-deputy defense on shared IdPs).
        self.check_audience(&introspection)?;

        Ok(introspection)
    }

    /// Validate the introspection `aud` against the configured `audience`. When no
    /// audience is configured, tokens for any audience are accepted; `init`
    /// warned about it (RFC 8725).
    fn check_audience(&self, introspection: &IntrospectionResponse) -> Result<(), OAuth2Error> {
        let expected = match &self.audience {
            Some(a) => a.as_str(),
            None => return Ok(()),
        };
        let matches = match &introspection.aud {
            Some(serde_json::Value::String(s)) => s == expected,
            Some(serde_json::Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(expected)),
            _ => false,
        };
        if matches {
            Ok(())
        } else {
            Err(OAuth2Error::InvalidAudience)
        }
    }

    /// Extract Bearer token from Authorization header.
    fn extract_token(&self, req: &Request) -> Result<String, OAuth2Error> {
        let auth_header = req
            .headers
            .get("authorization")
            .or_else(|| req.headers.get("Authorization"))
            .ok_or(OAuth2Error::MissingToken)?;

        barbacane_plugin_sdk::jwt::bearer_token(auth_header)
            .map(|token| token.to_string())
            .ok_or(OAuth2Error::InvalidAuthHeader)
    }

    /// Call the introspection endpoint to validate the token.
    fn introspect_token(&self, token: &str) -> Result<IntrospectionResponse, OAuth2Error> {
        let authorization = basic_credentials(&self.client_id, &self.client_secret);

        // Build request body (application/x-www-form-urlencoded)
        let body = format!("token={}", url_encode(token));

        let http_request = HttpRequest::new("POST", self.introspection_endpoint.clone())
            .header("content-type", "application/x-www-form-urlencoded")
            .header("accept", "application/json")
            .header("authorization", authorization)
            .timeout_ms((self.timeout * 1000.0) as u64);

        // Request body travels via the side-channel inside `call`.
        let http_response = call(&http_request, Some(body.as_bytes())).map_err(|e| match e {
            HttpError::Unreachable | HttpError::Unsupported => {
                OAuth2Error::IntrospectionFailed("connection failed".to_string())
            }
            HttpError::Empty | HttpError::ReadFailed => {
                OAuth2Error::IntrospectionFailed("failed to read response".to_string())
            }
            HttpError::InvalidResponse => {
                OAuth2Error::IntrospectionFailed("invalid response format".to_string())
            }
            _ => OAuth2Error::IntrospectionFailed("request failed".to_string()),
        })?;

        // Check HTTP status
        if http_response.status != 200 {
            return Err(OAuth2Error::IntrospectionFailed(format!(
                "endpoint returned status {}",
                http_response.status
            )));
        }

        // Read response body from side-channel
        let body = http_response
            .body
            .ok_or_else(|| OAuth2Error::IntrospectionFailed("empty response body".to_string()))?;

        serde_json::from_slice(&body).map_err(|e| {
            OAuth2Error::IntrospectionFailed(format!("invalid introspection response: {}", e))
        })
    }

    /// Check if the token has all required scopes.
    fn check_scopes(
        &self,
        introspection: &IntrospectionResponse,
        required: &str,
    ) -> Result<(), OAuth2Error> {
        let token_scopes: Vec<&str> = introspection
            .scope
            .as_ref()
            .map(|s| s.split_whitespace().collect())
            .unwrap_or_default();

        let required_scopes: Vec<&str> = required.split_whitespace().collect();

        for scope in required_scopes {
            if !token_scopes.contains(&scope) {
                return Err(OAuth2Error::InsufficientScope);
            }
        }

        Ok(())
    }

    /// Generate error response.
    fn error_response(&self, error: &OAuth2Error) -> Response {
        let status = error.status_code();
        let mut headers = BTreeMap::new();
        headers.insert(
            "content-type".to_string(),
            vec!["application/problem+json".to_string()],
        );

        // RFC 6750: WWW-Authenticate header, on the answers that challenge the client.
        if status != 503 {
            let www_auth = format!(
                "Bearer realm=\"api\", error=\"{}\", error_description=\"{}\"",
                error.as_str(),
                error.description()
            );
            headers.insert("www-authenticate".to_string(), vec![www_auth]);
        }

        let (error_type, title) = match status {
            403 => (
                "urn:barbacane:error:authorization-failed",
                "Authorization failed",
            ),
            503 => (
                "urn:barbacane:error:introspection-unavailable",
                "Service Unavailable",
            ),
            _ => (
                "urn:barbacane:error:authentication-failed",
                "Authentication failed",
            ),
        };

        let body = serde_json::json!({
            "type": error_type,
            "title": title,
            "status": status,
            "detail": error.description()
        });

        Response::new(status)
            .with_headers(headers)
            .with_body(body.to_string().into_bytes())
    }
}

/// Simple Base64 encoding (URL-safe without padding not needed for Basic auth).
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::new();

    for chunk in data.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;

        result.push(ALPHABET[b0 >> 2] as char);
        result.push(ALPHABET[((b0 & 0x03) << 4) | (b1 >> 4)] as char);

        if chunk.len() > 1 {
            result.push(ALPHABET[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        } else {
            result.push('=');
        }

        if chunk.len() > 2 {
            result.push(ALPHABET[b2 & 0x3f] as char);
        } else {
            result.push('=');
        }
    }

    result
}

/// Simple URL encoding for form data.
/// The `Authorization` value for the client's credentials: HTTP Basic over
/// the id and the secret, each form-urlencoded first (RFC 6749 section
/// 2.3.1), so a secret holding `%`, `+` or `:` reaches the server as written.
fn basic_credentials(client_id: &str, client_secret: &str) -> String {
    let credentials = format!("{}:{}", url_encode(client_id), url_encode(client_secret));
    format!("Basic {}", base64_encode(credentials.as_bytes()))
}

fn url_encode(s: &str) -> String {
    let mut result = String::new();
    for c in s.chars() {
        match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => result.push(c),
            _ => {
                for b in c.to_string().as_bytes() {
                    result.push_str(&format!("%{:02X}", b));
                }
            }
        }
    }
    result
}

/// Clock difference allowed between the gateway and the authorization server.
const CLOCK_SKEW_SECONDS: u64 = 60;

/// Refuse an answer that says `active` for a token outside its lifetime: past
/// its `exp`, or before its `nbf` (RFC 7662 §2.2 defines an active token as one
/// within them). The authorization server is authoritative, so this only
/// catches one that is wrong or answers from a stale cache.
fn check_times(introspection: &IntrospectionResponse, now: u64) -> Result<(), OAuth2Error> {
    let expired = introspection
        .exp
        .is_some_and(|exp| exp.saturating_add(CLOCK_SKEW_SECONDS) <= now);
    let not_yet = introspection
        .nbf
        .is_some_and(|nbf| nbf > now.saturating_add(CLOCK_SKEW_SECONDS));
    if expired || not_yet {
        Err(OAuth2Error::TokenInactive)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_config() -> OAuth2Auth {
        OAuth2Auth {
            introspection_endpoint: "https://auth.example.com/introspect".to_string(),
            client_id: "test_client".to_string(),
            client_secret: "test_secret".to_string(),
            required_scopes: None,
            audience: None,
            timeout: 5.0,
        }
    }

    fn introspection(active: bool, aud: Option<serde_json::Value>) -> IntrospectionResponse {
        IntrospectionResponse {
            active,
            scope: None,
            aud,
            ..Default::default()
        }
    }

    /// An answer that says active for a token past its `exp` or before its
    /// `nbf` is refused, beyond the allowed clock skew.
    #[test]
    fn an_active_answer_outside_the_token_lifetime_is_refused() {
        let now = 1_800_000_000;
        let at = |exp: Option<u64>, nbf: Option<u64>| IntrospectionResponse {
            exp,
            nbf,
            ..introspection(true, None)
        };
        assert!(check_times(&at(None, None), now).is_ok());
        assert!(check_times(&at(Some(now + 3600), Some(now - 10)), now).is_ok());
        assert!(
            check_times(&at(Some(now - 30), None), now).is_ok(),
            "within the skew"
        );
        assert!(matches!(
            check_times(&at(Some(now - 3600), None), now),
            Err(OAuth2Error::TokenInactive)
        ));
        assert!(matches!(
            check_times(&at(None, Some(now + 3600)), now),
            Err(OAuth2Error::TokenInactive)
        ));
    }

    fn no_audience_warnings() -> u32 {
        NO_AUDIENCE_WARNINGS.with(|count| count.get())
    }

    /// A configuration without `audience` is warned about when `init` reads
    /// it, not on each request it checks.
    #[test]
    fn a_missing_audience_is_warned_about_once_per_configuration() {
        let before = no_audience_warnings();
        let config: OAuth2Auth = serde_json::from_str(
            r#"{"introspection_endpoint": "https://auth.example.com/introspect",
                "client_id": "c", "client_secret": "s"}"#,
        )
        .unwrap();
        assert_eq!(no_audience_warnings(), before + 1);
        for _ in 0..3 {
            assert!(config
                .check_audience(&introspection(true, Some(serde_json::json!("any"))))
                .is_ok());
        }
        assert_eq!(no_audience_warnings(), before + 1);
    }

    /// `x-auth-claims` carries the members the server adds beside the
    /// standard ones.
    #[test]
    fn the_claims_header_keeps_every_member() {
        let introspection: IntrospectionResponse = serde_json::from_str(
            r#"{"active": true, "sub": "alice", "tenant": "acme", "roles": ["admin"]}"#,
        )
        .unwrap();
        let claims: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&introspection).unwrap()).unwrap();
        assert_eq!(claims["sub"], "alice");
        assert_eq!(claims["tenant"], "acme");
        assert_eq!(claims["roles"], serde_json::json!(["admin"]));
    }

    #[test]
    fn audience_unset_accepts_any() {
        let config = create_test_config();
        assert!(config
            .check_audience(&introspection(true, Some(serde_json::json!("anything"))))
            .is_ok());
    }

    #[test]
    fn audience_matches_string_and_array() {
        let mut config = create_test_config();
        config.audience = Some("my-api".to_string());
        assert!(config
            .check_audience(&introspection(true, Some(serde_json::json!("my-api"))))
            .is_ok());
        assert!(config
            .check_audience(&introspection(
                true,
                Some(serde_json::json!(["other", "my-api"]))
            ))
            .is_ok());
    }

    #[test]
    fn audience_mismatch_or_missing_is_rejected() {
        let mut config = create_test_config();
        config.audience = Some("my-api".to_string());
        assert!(config
            .check_audience(&introspection(true, Some(serde_json::json!("other-api"))))
            .is_err());
        assert!(config.check_audience(&introspection(true, None)).is_err());
    }

    fn create_request_with_auth(auth_value: &str) -> Request {
        let mut headers = BTreeMap::new();
        headers.insert("authorization".to_string(), auth_value.to_string());

        Request::new("GET", "/api/resource")
            .with_client_ip("127.0.0.1")
            .with_headers(headers)
    }

    #[test]
    fn test_extract_token_valid_bearer() {
        let config = create_test_config();
        let req = create_request_with_auth("Bearer test_token_12345");

        let result = config.extract_token(&req);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "test_token_12345");
    }

    #[test]
    fn test_extract_token_lowercase_bearer() {
        let config = create_test_config();
        let req = create_request_with_auth("bearer lowercase_token");

        let result = config.extract_token(&req);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "lowercase_token");
    }

    #[test]
    fn test_extract_token_with_extra_spaces() {
        let config = create_test_config();
        let req = create_request_with_auth("Bearer   spaced_token   ");

        let result = config.extract_token(&req);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "spaced_token");
    }

    #[test]
    fn test_extract_token_missing_header() {
        let config = create_test_config();
        let req = Request::new("GET", "/api/resource").with_client_ip("127.0.0.1");

        let result = config.extract_token(&req);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), OAuth2Error::MissingToken));
    }

    #[test]
    fn test_extract_token_non_bearer_scheme() {
        let config = create_test_config();
        let req = create_request_with_auth("Basic dXNlcjpwYXNz");

        let result = config.extract_token(&req);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            OAuth2Error::InvalidAuthHeader
        ));
    }

    #[test]
    fn test_extract_token_case_insensitive_header() {
        let config = create_test_config();
        let mut req = Request::new("GET", "/api/resource").with_client_ip("127.0.0.1");
        req.headers
            .insert("Authorization".to_string(), "Bearer cap_token".to_string());

        let result = config.extract_token(&req);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "cap_token");
    }

    #[test]
    fn test_check_scopes_all_present() {
        let config = create_test_config();
        let introspection = IntrospectionResponse {
            active: true,
            scope: Some("read write admin".to_string()),
            client_id: None,
            username: None,
            token_type: None,
            exp: None,
            iat: None,
            nbf: None,
            sub: None,
            aud: None,
            iss: None,
            jti: None,
            extra: Default::default(),
        };

        let result = config.check_scopes(&introspection, "read write");
        assert!(result.is_ok());
    }

    #[test]
    fn test_check_scopes_missing_scope() {
        let config = create_test_config();
        let introspection = IntrospectionResponse {
            active: true,
            scope: Some("read".to_string()),
            client_id: None,
            username: None,
            token_type: None,
            exp: None,
            iat: None,
            nbf: None,
            sub: None,
            aud: None,
            iss: None,
            jti: None,
            extra: Default::default(),
        };

        let result = config.check_scopes(&introspection, "read write");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            OAuth2Error::InsufficientScope
        ));
    }

    #[test]
    fn test_check_scopes_no_scopes_on_token() {
        let config = create_test_config();
        let introspection = IntrospectionResponse {
            active: true,
            scope: None,
            client_id: None,
            username: None,
            token_type: None,
            exp: None,
            iat: None,
            nbf: None,
            sub: None,
            aud: None,
            iss: None,
            jti: None,
            extra: Default::default(),
        };

        let result = config.check_scopes(&introspection, "read");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            OAuth2Error::InsufficientScope
        ));
    }

    #[test]
    fn test_check_scopes_empty_required() {
        let config = create_test_config();
        let introspection = IntrospectionResponse {
            active: true,
            scope: Some("read write".to_string()),
            client_id: None,
            username: None,
            token_type: None,
            exp: None,
            iat: None,
            nbf: None,
            sub: None,
            aud: None,
            iss: None,
            jti: None,
            extra: Default::default(),
        };

        let result = config.check_scopes(&introspection, "");
        assert!(result.is_ok());
    }

    #[test]
    fn test_error_response_401() {
        let config = create_test_config();
        let error = OAuth2Error::TokenInactive;

        let response = config.error_response(&error);
        assert_eq!(response.status, 401);
        assert_eq!(
            response.header("content-type").unwrap(),
            "application/problem+json"
        );
        assert!(response.headers.contains_key("www-authenticate"));

        let body = String::from_utf8(response.body.unwrap()).unwrap();
        assert!(body.contains("\"status\":401"));
        assert!(body.contains("Authentication failed"));
        assert!(body.contains("urn:barbacane:error:authentication-failed"));
    }

    #[test]
    fn test_error_response_403() {
        let config = create_test_config();
        let error = OAuth2Error::InsufficientScope;

        let response = config.error_response(&error);
        assert_eq!(response.status, 403);
        assert_eq!(
            response.header("content-type").unwrap(),
            "application/problem+json"
        );

        let body = String::from_utf8(response.body.unwrap()).unwrap();
        assert!(body.contains("\"status\":403"));
        assert!(body.contains("Authorization failed"));
        assert!(body.contains("urn:barbacane:error:authorization-failed"));
    }

    #[test]
    fn test_error_response_www_authenticate_header() {
        let config = create_test_config();
        let error = OAuth2Error::MissingToken;

        let response = config.error_response(&error);
        let www_auth = response.header("www-authenticate").unwrap();
        assert!(www_auth.contains("Bearer realm=\"api\""));
        assert!(www_auth.contains("error=\"missing_token\""));
        assert!(www_auth.contains("Bearer token required"));
    }

    /// The client id and secret are form-urlencoded before the Basic encoding
    /// (RFC 6749 section 2.3.1), so the server decodes them as written.
    #[test]
    fn client_credentials_are_form_urlencoded() {
        assert_eq!(
            basic_credentials("app", "s3cret"),
            format!("Basic {}", base64_encode(b"app:s3cret"))
        );
        assert_eq!(
            basic_credentials("my client", "a%b+c:d"),
            format!("Basic {}", base64_encode(b"my%20client:a%25b%2Bc%3Ad"))
        );
    }

    #[test]
    fn test_base64_encode_empty() {
        let result = base64_encode(b"");
        assert_eq!(result, "");
    }

    #[test]
    fn test_base64_encode_single_byte() {
        let result = base64_encode(b"A");
        assert_eq!(result, "QQ==");
    }

    #[test]
    fn test_base64_encode_two_bytes() {
        let result = base64_encode(b"AB");
        assert_eq!(result, "QUI=");
    }

    #[test]
    fn test_base64_encode_three_bytes() {
        let result = base64_encode(b"ABC");
        assert_eq!(result, "QUJD");
    }

    #[test]
    fn test_base64_encode_credentials() {
        let result = base64_encode(b"client_id:client_secret");
        assert_eq!(result, "Y2xpZW50X2lkOmNsaWVudF9zZWNyZXQ=");
    }

    #[test]
    fn test_base64_encode_long_string() {
        let result = base64_encode(b"Hello, World! This is a test.");
        assert_eq!(result, "SGVsbG8sIFdvcmxkISBUaGlzIGlzIGEgdGVzdC4=");
    }

    #[test]
    fn test_url_encode_safe_characters() {
        let result = url_encode("ABCabc123-_.~");
        assert_eq!(result, "ABCabc123-_.~");
    }

    #[test]
    fn test_url_encode_space() {
        let result = url_encode("hello world");
        assert_eq!(result, "hello%20world");
    }

    #[test]
    fn test_url_encode_special_characters() {
        let result = url_encode("hello@world.com");
        assert_eq!(result, "hello%40world.com");
    }

    #[test]
    fn test_url_encode_plus_equals() {
        let result = url_encode("a+b=c");
        assert_eq!(result, "a%2Bb%3Dc");
    }

    #[test]
    fn test_url_encode_slash() {
        let result = url_encode("path/to/resource");
        assert_eq!(result, "path%2Fto%2Fresource");
    }

    #[test]
    fn test_url_encode_percent() {
        let result = url_encode("100%");
        assert_eq!(result, "100%25");
    }

    #[test]
    fn test_url_encode_unicode() {
        let result = url_encode("hello🌍");
        assert_eq!(result, "hello%F0%9F%8C%8D");
    }

    #[test]
    fn test_config_deserialization_minimal() {
        let json = r#"{
            "introspection_endpoint": "https://auth.example.com/introspect",
            "client_id": "my_client",
            "client_secret": "my_secret"
        }"#;

        let config: OAuth2Auth = serde_json::from_str(json).unwrap();
        assert_eq!(
            config.introspection_endpoint,
            "https://auth.example.com/introspect"
        );
        assert_eq!(config.client_id, "my_client");
        assert_eq!(config.client_secret, "my_secret");
        assert!(config.required_scopes.is_none());
        assert_eq!(config.timeout, 5.0);
    }

    #[test]
    fn test_config_deserialization_with_scopes() {
        let json = r#"{
            "introspection_endpoint": "https://auth.example.com/introspect",
            "client_id": "my_client",
            "client_secret": "my_secret",
            "required_scopes": "read write"
        }"#;

        let config: OAuth2Auth = serde_json::from_str(json).unwrap();
        assert_eq!(config.required_scopes.unwrap(), "read write");
    }

    #[test]
    fn test_config_deserialization_with_timeout() {
        let json = r#"{
            "introspection_endpoint": "https://auth.example.com/introspect",
            "client_id": "my_client",
            "client_secret": "my_secret",
            "timeout": 10.5
        }"#;

        let config: OAuth2Auth = serde_json::from_str(json).unwrap();
        assert_eq!(config.timeout, 10.5);
    }

    #[test]
    fn test_config_deserialization_missing_required_fields() {
        let json = r#"{
            "introspection_endpoint": "https://auth.example.com/introspect"
        }"#;

        let result: Result<OAuth2Auth, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_on_response_passthrough() {
        let mut config = create_test_config();
        let response = Response::new(200).with_body(b"test body".to_vec());

        let result = config.on_response(response.clone());
        assert_eq!(result.status, response.status);
        assert_eq!(result.body, response.body);
    }

    #[test]
    fn test_oauth2_error_as_str() {
        assert_eq!(OAuth2Error::MissingToken.as_str(), "missing_token");
        assert_eq!(OAuth2Error::InvalidAuthHeader.as_str(), "invalid_request");
        assert_eq!(
            OAuth2Error::IntrospectionFailed("test".to_string()).as_str(),
            "server_error"
        );
        assert_eq!(OAuth2Error::TokenInactive.as_str(), "invalid_token");
        assert_eq!(
            OAuth2Error::InsufficientScope.as_str(),
            "insufficient_scope"
        );
    }

    #[test]
    fn test_oauth2_error_status_code() {
        assert_eq!(OAuth2Error::MissingToken.status_code(), 401);
        assert_eq!(OAuth2Error::InvalidAuthHeader.status_code(), 401);
        assert_eq!(
            OAuth2Error::IntrospectionFailed("test".to_string()).status_code(),
            503
        );
        assert_eq!(OAuth2Error::TokenInactive.status_code(), 401);
        assert_eq!(OAuth2Error::InsufficientScope.status_code(), 403);
    }

    #[test]
    fn test_default_timeout() {
        assert_eq!(default_timeout(), 5.0);
    }

    // --- Consumer header mapping tests ---

    fn identity(
        sub: Option<&str>,
        username: Option<&str>,
        scope: Option<&str>,
    ) -> IntrospectionResponse {
        IntrospectionResponse {
            active: true,
            scope: scope.map(str::to_string),
            client_id: Some("app1".to_string()),
            username: username.map(str::to_string),
            token_type: None,
            exp: None,
            iat: None,
            nbf: None,
            sub: sub.map(str::to_string),
            aud: None,
            iss: None,
            jti: None,
            extra: Default::default(),
        }
    }

    /// The consumer is the token's `sub`, else its `username`, and each
    /// scope is a group.
    #[test]
    fn an_admitted_request_carries_the_consumer_and_the_scope_groups() {
        let plugin = create_test_config();
        // An identity an earlier plugin set does not survive.
        let mut earlier = Request::new("GET", "/");
        earlier.headers.insert(
            "x-auth-key-id".to_string(),
            "another-plugins-key".to_string(),
        );
        let req = plugin.admit(
            earlier,
            &identity(Some("user-123"), Some("alice"), Some("read write admin")),
        );
        assert!(!req.headers.contains_key("x-auth-key-id"));
        assert_eq!(req.headers["x-auth-consumer"], "user-123");
        assert_eq!(req.headers["x-auth-username"], "alice");
        assert_eq!(req.headers["x-auth-client-id"], "app1");
        assert_eq!(req.headers["x-auth-consumer-groups"], "read,write,admin");

        let req = plugin.admit(
            Request::new("GET", "/"),
            &identity(None, Some("alice"), None),
        );
        assert_eq!(req.headers["x-auth-consumer"], "alice");
        assert!(!req.headers.contains_key("x-auth-consumer-groups"));
    }

    /// A `scope` given as an array reads as the space-separated string, so
    /// the scope check and the groups see the same scopes; an array holding
    /// a token that is not one is an invalid response.
    #[test]
    fn a_scope_may_be_an_array_of_tokens() {
        let plugin = create_test_config();
        let introspection: IntrospectionResponse = serde_json::from_str(
            r#"{"active":true,"sub":"alice","scope":["read","write","admin"]}"#,
        )
        .unwrap();
        assert_eq!(introspection.scope.as_deref(), Some("read write admin"));
        assert!(plugin.check_scopes(&introspection, "read write").is_ok());
        let req = plugin.admit(Request::new("GET", "/"), &introspection);
        assert_eq!(req.headers["x-auth-consumer-groups"], "read,write,admin");

        for scope in [r#"["read write"]"#, r#"["read",""]"#, r#"["read",1]"#] {
            let json = format!(r#"{{"active":true,"scope":{scope}}}"#);
            assert!(
                serde_json::from_str::<IntrospectionResponse>(&json).is_err(),
                "{scope}"
            );
        }
    }

    /// A 503 names no cause: the introspection endpoint's status and the
    /// values of a response that does not parse go to the gateway log.
    #[test]
    fn an_introspection_failure_does_not_reveal_its_cause() {
        let config = create_test_config();
        for cause in [
            "endpoint returned status 418",
            r#"invalid introspection response: invalid type: string "s3cr3t", expected a boolean"#,
        ] {
            let response =
                config.error_response(&OAuth2Error::IntrospectionFailed(cause.to_string()));
            assert_eq!(response.status, 503);
            let body = String::from_utf8_lossy(response.body.as_deref().unwrap_or_default());
            assert!(!body.contains("418") && !body.contains("s3cr3t"), "{body}");
        }
    }
}
