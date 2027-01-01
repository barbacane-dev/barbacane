//! OPA authorization middleware plugin for Barbacane API gateway.
//!
//! Evaluates access control policies via the Open Policy Agent REST API.
//! Typically placed after an authentication middleware (jwt-auth, oauth2-auth, etc.)
//! in the middleware chain so that auth claims are available as OPA input.

use barbacane_plugin_sdk::http::{call, HttpError, HttpRequest};
use barbacane_plugin_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// OPA authorization middleware configuration.
#[barbacane_middleware]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpaAuthz {
    /// OPA Data API endpoint URL (e.g., `http://opa:8181/v1/data/authz/allow`).
    opa_url: String,

    /// HTTP request timeout in seconds for OPA calls.
    #[serde(default = "default_timeout")]
    timeout: f64,

    /// Include the request body in the OPA input payload.
    #[serde(default)]
    include_body: bool,

    /// Include parsed `x-auth-claims` header in the OPA input payload.
    #[serde(default = "default_true")]
    include_claims: bool,

    /// Request headers left out of the OPA input's `headers`, by name in any
    /// case: the credentials by default, which OPA's decision logs and
    /// policy bundles must not receive.
    #[serde(default = "default_exclude_headers")]
    exclude_headers: Vec<String>,

    /// Custom message returned in the 403 response when OPA denies access.
    #[serde(default = "default_deny_message")]
    deny_message: String,
}

fn default_timeout() -> f64 {
    5.0
}

fn default_true() -> bool {
    true
}

fn default_exclude_headers() -> Vec<String> {
    [
        "authorization",
        "proxy-authorization",
        "cookie",
        "x-api-key",
    ]
    .map(String::from)
    .to_vec()
}

fn default_deny_message() -> String {
    "Authorization denied by policy".to_string()
}

// ---------------------------------------------------------------------------
// OPA input/output types
// ---------------------------------------------------------------------------

/// Input payload sent to OPA (wrapped in `{"input": ...}`).
#[derive(Serialize)]
struct OpaInput {
    method: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<String>,
    headers: BTreeMap<String, String>,
    client_ip: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    claims: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
}

#[derive(Serialize)]
struct OpaRequest {
    input: OpaInput,
}

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum OpaError {
    /// OPA service is unavailable or returned an error.
    ServiceError(String),
}

impl OpaError {
    fn status_code(&self) -> u16 {
        match self {
            OpaError::ServiceError(_) => 503,
        }
    }
}

// ---------------------------------------------------------------------------
// Middleware implementation
// ---------------------------------------------------------------------------

impl OpaAuthz {
    pub fn on_request(&mut self, req: Request) -> Action<Request> {
        match self.evaluate_policy(&req) {
            Ok(true) => Action::Continue(req),
            Ok(false) => Action::ShortCircuit(self.denied_response()),
            Err(e) => {
                let OpaError::ServiceError(cause) = &e;
                barbacane_plugin_sdk::log::warn(&format!(
                    "opa-authz: policy evaluation failed: {cause}"
                ));
                Action::ShortCircuit(self.error_response(&e))
            }
        }
    }

    pub fn on_response(&mut self, resp: Response) -> Response {
        resp
    }

    /// Build OPA input from the request and call the OPA Data API.
    /// Returns `Ok(true)` if allowed, `Ok(false)` if denied.
    fn evaluate_policy(&self, req: &Request) -> Result<bool, OpaError> {
        let opa_input = self.build_input(req);
        let opa_request = OpaRequest { input: opa_input };

        let request_json = serde_json::to_string(&opa_request)
            .map_err(|e| OpaError::ServiceError(format!("input serialization: {}", e)))?;

        let response_body = self.call_opa(&request_json)?;

        self.parse_decision(&response_body)
    }

    /// Construct the OPA input from request context.
    fn build_input(&self, req: &Request) -> OpaInput {
        let claims = if self.include_claims {
            req.headers
                .get("x-auth-claims")
                .and_then(|v| serde_json::from_str(v).ok())
        } else {
            None
        };

        let body = if self.include_body {
            req.body_string()
        } else {
            None
        };

        OpaInput {
            method: req.method.clone(),
            path: req.path.clone(),
            query: req.query.clone(),
            headers: req
                .headers
                .iter()
                .filter(|(name, _)| {
                    !self
                        .exclude_headers
                        .iter()
                        .any(|excluded| excluded.eq_ignore_ascii_case(name))
                })
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            client_ip: req.client_ip.clone(),
            claims,
            body,
        }
    }

    /// POST to the OPA endpoint and return the raw response body.
    fn call_opa(&self, request_json: &str) -> Result<Vec<u8>, OpaError> {
        let http_request = HttpRequest::new("POST", self.opa_url.clone())
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .timeout_ms((self.timeout * 1000.0) as u64);

        // Request body travels via the side-channel inside `call`.
        let response = call(&http_request, Some(request_json.as_bytes())).map_err(|e| match e {
            HttpError::Unreachable | HttpError::Unsupported => {
                OpaError::ServiceError("OPA service unreachable".to_string())
            }
            HttpError::Empty | HttpError::ReadFailed => {
                OpaError::ServiceError("failed to read OPA response".to_string())
            }
            HttpError::InvalidResponse => {
                OpaError::ServiceError("invalid response format".to_string())
            }
            _ => OpaError::ServiceError("OPA request failed".to_string()),
        })?;

        if response.status != 200 {
            return Err(OpaError::ServiceError(format!(
                "OPA returned status {}",
                response.status
            )));
        }

        response
            .body
            .ok_or_else(|| OpaError::ServiceError("empty OPA response body".to_string()))
    }

    /// Parse the OPA decision from the response body.
    ///
    /// OPA Data API returns `{"result": <value>}` where `<value>` is the
    /// evaluation result of the queried document. We treat the result as a
    /// boolean: `true` means allow, anything else means deny.
    ///
    /// If the queried document is undefined (no matching rule), OPA returns
    /// `{}` with no `result` key — which we treat as deny.
    fn parse_decision(&self, body: &[u8]) -> Result<bool, OpaError> {
        let response: serde_json::Value = serde_json::from_slice(body)
            .map_err(|e| OpaError::ServiceError(format!("invalid OPA JSON: {}", e)))?;

        match response.get("result") {
            Some(serde_json::Value::Bool(allowed)) => Ok(*allowed),
            // OPA may return `{"result": {}}` for partial rules — treat non-bool as deny
            Some(_) => Ok(false),
            // No `result` key means the document is undefined — deny
            None => Ok(false),
        }
    }

    /// 403 Forbidden response for policy denial.
    fn denied_response(&self) -> Response {
        ProblemDetails::new(403, "urn:barbacane:error:opa-denied", "Forbidden")
            .detail(self.deny_message.clone())
            .into_response()
    }

    /// 503 Service Unavailable response for OPA errors. The cause goes to the
    /// gateway log, not to the client.
    fn error_response(&self, error: &OpaError) -> Response {
        ProblemDetails::new(
            error.status_code(),
            "urn:barbacane:error:opa-unavailable",
            "Service Unavailable",
        )
        .detail("The authorization service is unavailable")
        .into_response()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn create_config() -> OpaAuthz {
        OpaAuthz {
            opa_url: "http://opa:8181/v1/data/authz/allow".to_string(),
            timeout: 5.0,
            include_body: false,
            include_claims: true,
            exclude_headers: default_exclude_headers(),
            deny_message: "Authorization denied by policy".to_string(),
        }
    }

    fn create_request() -> Request {
        let mut headers = BTreeMap::new();
        headers.insert("x-auth-consumer".to_string(), "alice".to_string());

        Request::new("GET", "/admin/users")
            .with_query("page=1")
            .with_client_ip("10.0.0.1")
            .with_headers(headers)
    }

    // --- Config deserialization ---

    #[test]
    fn config_deserialization_minimal() {
        let json = r#"{"opa_url": "http://opa:8181/v1/data/authz/allow"}"#;
        let config: OpaAuthz = serde_json::from_str(json).unwrap();

        assert_eq!(config.opa_url, "http://opa:8181/v1/data/authz/allow");
        assert_eq!(config.timeout, 5.0);
        assert!(!config.include_body);
        assert!(config.include_claims);
        assert_eq!(config.deny_message, "Authorization denied by policy");
    }

    #[test]
    fn config_deserialization_full() {
        let json = r#"{
            "opa_url": "http://localhost:8181/v1/data/my/policy",
            "timeout": 10,
            "include_body": true,
            "include_claims": false,
            "deny_message": "Access denied"
        }"#;
        let config: OpaAuthz = serde_json::from_str(json).unwrap();

        assert_eq!(config.opa_url, "http://localhost:8181/v1/data/my/policy");
        assert_eq!(config.timeout, 10.0);
        assert!(config.include_body);
        assert!(!config.include_claims);
        assert_eq!(config.deny_message, "Access denied");
    }

    #[test]
    fn config_deserialization_missing_required() {
        let json = r#"{"timeout": 5}"#;
        let result: Result<OpaAuthz, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    // --- OPA input construction ---

    /// The credentials a request carries stay out of the OPA input by
    /// default, in whatever case they are written; other headers reach it.
    #[test]
    fn build_input_leaves_out_the_credential_headers() {
        let config: OpaAuthz =
            serde_json::from_str(r#"{"opa_url": "http://opa:8181/v1/data/authz/allow"}"#).unwrap();
        let mut req = create_request();
        for (name, value) in [
            ("authorization", "Bearer secret"),
            ("Proxy-Authorization", "Basic c2VjcmV0"),
            ("cookie", "session=secret"),
            ("X-API-Key", "secret"),
        ] {
            req.headers.insert(name.to_string(), value.to_string());
        }

        let input = config.build_input(&req);

        let names: Vec<&str> = input.headers.keys().map(String::as_str).collect();
        assert_eq!(names, ["x-auth-consumer"]);
    }

    /// `exclude_headers` replaces the default: `[]` sends every header.
    #[test]
    fn build_input_excludes_the_headers_configured() {
        let mut req = create_request();
        req.headers
            .insert("authorization".to_string(), "Bearer t".to_string());
        req.headers
            .insert("x-tenant-key".to_string(), "k".to_string());

        let mut config = create_config();
        config.exclude_headers = Vec::new();
        let all = config.build_input(&req);
        assert!(all.headers.contains_key("authorization"));

        config.exclude_headers = vec!["X-Tenant-Key".to_string()];
        let custom = config.build_input(&req);
        assert!(!custom.headers.contains_key("x-tenant-key"));
        assert!(custom.headers.contains_key("authorization"));
    }

    #[test]
    fn build_input_basic() {
        let config = create_config();
        let req = create_request();

        let input = config.build_input(&req);

        assert_eq!(input.method, "GET");
        assert_eq!(input.path, "/admin/users");
        assert_eq!(input.query, Some("page=1".to_string()));
        assert_eq!(input.client_ip, "10.0.0.1");
        assert!(input.claims.is_none()); // no x-auth-claims header
        assert!(input.body.is_none());
    }

    #[test]
    fn build_input_with_claims() {
        let config = create_config();
        let mut req = create_request();
        req.headers.insert(
            "x-auth-claims".to_string(),
            r#"{"sub":"alice","roles":["admin"]}"#.to_string(),
        );

        let input = config.build_input(&req);

        let claims = input.claims.unwrap();
        assert_eq!(claims["sub"], "alice");
        assert_eq!(claims["roles"][0], "admin");
    }

    #[test]
    fn build_input_claims_disabled() {
        let mut config = create_config();
        config.include_claims = false;

        let mut req = create_request();
        req.headers.insert(
            "x-auth-claims".to_string(),
            r#"{"sub":"alice"}"#.to_string(),
        );

        let input = config.build_input(&req);
        assert!(input.claims.is_none());
    }

    #[test]
    fn build_input_with_body() {
        let mut config = create_config();
        config.include_body = true;

        let mut req = create_request();
        req.body = Some(br#"{"name":"test"}"#.to_vec());

        let input = config.build_input(&req);
        assert_eq!(input.body, Some(r#"{"name":"test"}"#.to_string()));
    }

    #[test]
    fn build_input_body_excluded_by_default() {
        let config = create_config();
        let mut req = create_request();
        req.body = Some(br#"{"name":"test"}"#.to_vec());

        let input = config.build_input(&req);
        assert!(input.body.is_none());
    }

    #[test]
    fn build_input_invalid_claims_json_skipped() {
        let config = create_config();
        let mut req = create_request();
        req.headers
            .insert("x-auth-claims".to_string(), "not-valid-json".to_string());

        let input = config.build_input(&req);
        assert!(input.claims.is_none());
    }

    // --- OPA input serialization ---

    #[test]
    fn opa_request_serialization() {
        let config = create_config();
        let req = create_request();
        let input = config.build_input(&req);
        let opa_request = OpaRequest { input };

        let json = serde_json::to_string(&opa_request).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert!(parsed["input"]["method"].is_string());
        assert_eq!(parsed["input"]["method"], "GET");
        assert_eq!(parsed["input"]["path"], "/admin/users");
        // claims and body should be absent (skip_serializing_if)
        assert!(parsed["input"].get("claims").is_none());
        assert!(parsed["input"].get("body").is_none());
    }

    // --- Decision parsing ---

    #[test]
    fn parse_decision_allowed() {
        let config = create_config();
        let body = br#"{"result": true}"#;
        assert!(config.parse_decision(body).unwrap());
    }

    #[test]
    fn parse_decision_denied() {
        let config = create_config();
        let body = br#"{"result": false}"#;
        assert!(!config.parse_decision(body).unwrap());
    }

    #[test]
    fn parse_decision_undefined_document() {
        let config = create_config();
        // OPA returns empty object when document is undefined
        let body = br#"{}"#;
        assert!(!config.parse_decision(body).unwrap());
    }

    #[test]
    fn parse_decision_non_boolean_result() {
        let config = create_config();
        // Partial rule returning an object instead of boolean
        let body = br#"{"result": {"allow": true, "reason": "admin"}}"#;
        assert!(!config.parse_decision(body).unwrap());
    }

    #[test]
    fn parse_decision_invalid_json() {
        let config = create_config();
        let body = b"not json";
        assert!(config.parse_decision(body).is_err());
    }

    // --- Error responses ---

    #[test]
    fn denied_response_format() {
        let config = create_config();
        let resp = config.denied_response();

        assert_eq!(resp.status, 403);
        assert_eq!(
            resp.header("content-type"),
            Some("application/problem+json")
        );

        let body: serde_json::Value = serde_json::from_slice(resp.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["type"], "urn:barbacane:error:opa-denied");
        assert_eq!(body["title"], "Forbidden");
        assert_eq!(body["status"], 403);
        assert_eq!(body["detail"], "Authorization denied by policy");
    }

    #[test]
    fn denied_response_custom_message() {
        let mut config = create_config();
        config.deny_message = "Custom deny message".to_string();

        let resp = config.denied_response();
        let body: serde_json::Value = serde_json::from_slice(resp.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["detail"], "Custom deny message");
    }

    #[test]
    fn error_response_service_unavailable() {
        let config = create_config();
        let error = OpaError::ServiceError("connection refused".to_string());
        let resp = config.error_response(&error);

        assert_eq!(resp.status, 503);
        let body: serde_json::Value = serde_json::from_slice(resp.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["type"], "urn:barbacane:error:opa-unavailable");
        assert_eq!(body["title"], "Service Unavailable");
        assert_eq!(body["detail"], "The authorization service is unavailable");
    }

    // --- on_response passthrough ---

    #[test]
    fn on_response_passthrough() {
        let mut config = create_config();
        let response = Response::new(200).with_body(b"ok".to_vec());

        let result = config.on_response(response);
        assert_eq!(result.status, 200);
        assert_eq!(result.body, Some(b"ok".to_vec()));
    }

    // --- Default values ---

    #[test]
    fn default_values() {
        assert_eq!(default_timeout(), 5.0);
        assert!(default_true());
        assert_eq!(default_deny_message(), "Authorization denied by policy");
    }

    // --- Error type status codes ---

    #[test]
    fn error_status_codes() {
        assert_eq!(
            OpaError::ServiceError("test".to_string()).status_code(),
            503
        );
    }
}
