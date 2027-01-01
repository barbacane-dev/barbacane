//! Integration tests for authentication plugins — JWT, API key, basic auth, OAuth2, secrets.
//!
//! Run with: `cargo test -p barbacane-test`

use barbacane_test::TestGateway;

fn fixture(name: &str) -> String {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

// JWT Authentication Tests

/// Absolute path to a plugin's built wasm.
fn plugin_wasm(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join(format!("plugins/{name}/{name}.wasm"))
}

/// Fixed P-256 signing key for test JWTs. Deterministic so the derived public
/// JWK embedded in the spec stays stable across runs.
fn jwt_signing_key() -> p256::ecdsa::SigningKey {
    // A fixed, non-zero scalar well below the curve order.
    let scalar = [0x11u8; 32];
    p256::ecdsa::SigningKey::from_slice(&scalar).expect("valid P-256 scalar")
}

/// The public key of [`jwt_signing_key`] as ES256 JWK coordinates (base64url).
fn jwt_public_jwk_xy() -> (String, String) {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    let sk = jwt_signing_key();
    let point = sk.verifying_key().to_sec1_point(false);
    let x = URL_SAFE_NO_PAD.encode(point.x().expect("x coord").as_slice());
    let y = URL_SAFE_NO_PAD.encode(point.y().expect("y coord").as_slice());
    (x, y)
}

/// Build a temp spec whose `/protected` route requires jwt-auth verifying tokens
/// signed by [`jwt_signing_key`]. The plugin enforces the signature in the
/// production WASM (skip_signature_validation is honored only under the plugin's
/// own cfg(test) unit tests), so the spec embeds the matching public JWK.
fn jwt_auth_spec() -> (tempfile::TempDir, std::path::PathBuf) {
    jwt_auth_spec_skipping_signature(false)
}

/// [`jwt_auth_spec`] with `skip_signature_validation` set to `skip`.
fn jwt_auth_spec_skipping_signature(skip: bool) -> (tempfile::TempDir, std::path::PathBuf) {
    let (x, y) = jwt_public_jwk_xy();
    jwt_auth_spec_with_key(
        skip,
        &format!(
            r#"        kty: "EC"
        crv: "P-256"
        alg: "ES256"
        x: "{x}"
        y: "{y}""#
        ),
    )
}

/// A jwt-auth spec like [`jwt_auth_spec`] whose `public_key_jwk` is `key`,
/// its members as YAML lines indented under it.
fn jwt_auth_spec_with_key(skip: bool, key: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::TempDir::new().expect("temp dir");
    let spec = format!(
        r#"openapi: "3.0.3"
info:
  title: JWT Auth Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: jwt-auth
    config:
      issuer: "test-issuer"
      audience: "test-audience"
      clock_skew_seconds: 60
      skip_signature_validation: {skip}
      public_key_jwk:
{key}
paths:
  /protected:
    get:
      operationId: getProtected
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"message": "Access granted"}}'
          content_type: application/json
      responses:
        "200":
          description: Success
        "401":
          description: Unauthorized
security:
  - BearerAuth: []
components:
  securitySchemes:
    BearerAuth:
      type: http
      scheme: bearer
      bearerFormat: JWT
"#,
        key = key,
        skip = skip
    );
    std::fs::write(temp.path().join("jwt-auth.yaml"), spec).expect("write spec");
    std::fs::write(
        temp.path().join("barbacane.yaml"),
        format!(
            "plugins:\n  mock:\n    path: {mock}\n  jwt-auth:\n    path: {jwt}\n",
            mock = plugin_wasm("mock").display(),
            jwt = plugin_wasm("jwt-auth").display(),
        ),
    )
    .expect("write manifest");
    let path = temp.path().join("jwt-auth.yaml");
    (temp, path)
}

/// The compiled plugin ignores `skip_signature_validation`, which only its
/// own unit tests honour: with the flag set, a token whose signature does not
/// verify is still refused.
#[tokio::test]
async fn test_jwt_auth_ignores_skip_signature_validation() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    let (_temp, spec) = jwt_auth_spec_skipping_signature(true);
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = create_test_jwt("user-1", "test-issuer", "test-audience", now + 3600, None);
    let status = |token: String| {
        let gateway = &gateway;
        async move {
            gateway
                .request_builder(reqwest::Method::GET, "/protected")
                .header("Authorization", format!("Bearer {token}"))
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(status(token.clone()).await, 200, "a signed token passes");
    let (signed_part, _) = token.rsplit_once('.').unwrap();
    let forged = format!("{signed_part}.{}", URL_SAFE_NO_PAD.encode([7u8; 64]));
    assert_eq!(status(forged).await, 401, "the signature is checked");
}

/// Create a signed ES256 JWT for testing, verifiable against [`jwt_auth_spec`].
fn create_test_jwt(sub: &str, iss: &str, aud: &str, exp: u64, nbf: Option<u64>) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use p256::ecdsa::{signature::Signer, Signature};

    let header = serde_json::json!({"alg": "ES256", "typ": "JWT"});
    let mut claims = serde_json::json!({
        "sub": sub,
        "iss": iss,
        "aud": aud,
        "exp": exp
    });
    if let Some(nbf_val) = nbf {
        claims["nbf"] = serde_json::json!(nbf_val);
    }

    let header_b64 = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
    let claims_b64 = URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
    let signing_input = format!("{}.{}", header_b64, claims_b64);

    // ES256 signature: raw r||s (64 bytes), matching the host's FIXED-format
    // ECDSA_P256_SHA256 verification.
    let signature: Signature = jwt_signing_key().sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());

    format!("{}.{}", signing_input, sig_b64)
}

/// Get current Unix timestamp.
fn now_timestamp() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[tokio::test]
async fn test_jwt_auth_missing_token() {
    let gateway = TestGateway::from_spec(&fixture("jwt-auth.yaml"))
        .await
        .expect("failed to start gateway");

    // Request without Authorization header should get 401
    let resp = gateway.get("/protected").await.unwrap();
    assert_eq!(resp.status(), 401);

    // Check WWW-Authenticate header
    let www_auth = resp.headers().get("www-authenticate");
    assert!(www_auth.is_some(), "expected WWW-Authenticate header");
    let www_auth_val = www_auth.unwrap().to_str().unwrap();
    assert!(
        www_auth_val.contains("Bearer"),
        "expected Bearer scheme in WWW-Authenticate"
    );
}

#[tokio::test]
async fn test_jwt_auth_invalid_header_format() {
    let gateway = TestGateway::from_spec(&fixture("jwt-auth.yaml"))
        .await
        .expect("failed to start gateway");

    // Request with invalid Authorization format should get 401
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", "Basic dXNlcjpwYXNz")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn test_jwt_auth_malformed_token() {
    let gateway = TestGateway::from_spec(&fixture("jwt-auth.yaml"))
        .await
        .expect("failed to start gateway");

    // Request with malformed token should get 401
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", "Bearer not.a.valid.jwt")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn test_jwt_auth_valid_token() {
    let (_tmp, spec) = jwt_auth_spec();
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    // Create a valid token
    let exp = now_timestamp() + 3600; // Expires in 1 hour
    let token = create_test_jwt("user-123", "test-issuer", "test-audience", exp, None);

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["message"], "Access granted");
}

#[tokio::test]
async fn test_jwt_auth_expired_token() {
    let (_tmp, spec) = jwt_auth_spec();
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    // Create an expired token (expired 2 minutes ago, beyond 60s clock skew)
    let exp = now_timestamp() - 120;
    let token = create_test_jwt("user-123", "test-issuer", "test-audience", exp, None);

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // Check error response body
    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"].as_str().unwrap_or("").contains("expired"));
}

#[tokio::test]
async fn test_jwt_auth_not_yet_valid() {
    let (_tmp, spec) = jwt_auth_spec();
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    // Create a token that's not valid yet (starts 2 minutes from now)
    let exp = now_timestamp() + 3600;
    let nbf = now_timestamp() + 120;
    let token = create_test_jwt("user-123", "test-issuer", "test-audience", exp, Some(nbf));

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"]
        .as_str()
        .unwrap_or("")
        .contains("not yet valid"));
}

#[tokio::test]
async fn test_jwt_auth_invalid_issuer() {
    let (_tmp, spec) = jwt_auth_spec();
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    // Create a token with wrong issuer
    let exp = now_timestamp() + 3600;
    let token = create_test_jwt("user-123", "wrong-issuer", "test-audience", exp, None);

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"].as_str().unwrap_or("").contains("issuer"));
}

#[tokio::test]
async fn test_jwt_auth_invalid_audience() {
    let (_tmp, spec) = jwt_auth_spec();
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    // Create a token with wrong audience
    let exp = now_timestamp() + 3600;
    let token = create_test_jwt("user-123", "test-issuer", "wrong-audience", exp, None);

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"].as_str().unwrap_or("").contains("audience"));
}

#[tokio::test]
async fn test_jwt_auth_public_endpoint() {
    let gateway = TestGateway::from_spec(&fixture("jwt-auth.yaml"))
        .await
        .expect("failed to start gateway");

    // Public endpoint should work without a token
    let resp = gateway.get("/public").await.unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["message"], "Public access");
}

// ==================== API Key Auth Tests ====================

#[tokio::test]
async fn test_apikey_auth_valid_key() {
    let gateway = TestGateway::from_spec(&fixture("apikey-auth.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("X-API-Key", "test-key-123")
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    if status != 200 {
        let body = resp.text().await.unwrap_or_default();
        panic!("Expected 200 but got {}. Body: {}", status, body);
    }
}

#[tokio::test]
async fn test_apikey_auth_missing_key() {
    let gateway = TestGateway::from_spec(&fixture("apikey-auth.yaml"))
        .await
        .expect("failed to start gateway");

    // Request without API key
    let resp = gateway.get("/protected").await.unwrap();
    assert_eq!(resp.status(), 401);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"].as_str().unwrap_or("").contains("required"));
}

#[tokio::test]
async fn test_apikey_auth_invalid_key() {
    let gateway = TestGateway::from_spec(&fixture("apikey-auth.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("X-API-Key", "wrong-key")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"].as_str().unwrap_or("").contains("Invalid"));
}

#[tokio::test]
async fn test_apikey_auth_public_endpoint() {
    let gateway = TestGateway::from_spec(&fixture("apikey-auth.yaml"))
        .await
        .expect("failed to start gateway");

    // Public endpoint should work without a key
    let resp = gateway.get("/public").await.unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["message"], "Public access");
}

#[tokio::test]
async fn test_apikey_auth_query_param_valid() {
    let gateway = TestGateway::from_spec(&fixture("apikey-auth.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .get("/query-auth?api_key=query-key-789")
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["message"], "Query auth granted");
}

#[tokio::test]
async fn test_apikey_auth_query_param_missing() {
    let gateway = TestGateway::from_spec(&fixture("apikey-auth.yaml"))
        .await
        .expect("failed to start gateway");

    // Missing query param
    let resp = gateway.get("/query-auth").await.unwrap();
    assert_eq!(resp.status(), 401);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"].as_str().unwrap_or("").contains("required"));
}

// ==================== Basic Auth Tests ====================

/// Encode username:password as base64 for Basic auth header.
fn basic_auth_header(username: &str, password: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let encoded = STANDARD.encode(format!("{}:{}", username, password));
    format!("Basic {}", encoded)
}

#[tokio::test]
async fn test_basic_auth_valid_credentials() {
    let gateway = TestGateway::from_spec(&fixture("basic-auth.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", basic_auth_header("admin", "secret123"))
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    if status != 200 {
        let body = resp.text().await.unwrap_or_default();
        panic!("Expected 200 but got {}. Body: {}", status, body);
    }
}

#[tokio::test]
async fn test_basic_auth_valid_credentials_reader() {
    let gateway = TestGateway::from_spec(&fixture("basic-auth.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", basic_auth_header("reader", "readonly456"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_basic_auth_missing_header() {
    let gateway = TestGateway::from_spec(&fixture("basic-auth.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway.get("/protected").await.unwrap();
    assert_eq!(resp.status(), 401);

    // Verify WWW-Authenticate header
    let www_auth = resp
        .headers()
        .get("www-authenticate")
        .expect("missing WWW-Authenticate");
    let www_auth_str = www_auth.to_str().unwrap();
    assert!(www_auth_str.starts_with("Basic realm=\"test-api\""));

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "urn:barbacane:error:authentication-failed");
    assert!(body["detail"]
        .as_str()
        .unwrap_or("")
        .contains("credentials required"));
}

#[tokio::test]
async fn test_basic_auth_invalid_credentials() {
    let gateway = TestGateway::from_spec(&fixture("basic-auth.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", basic_auth_header("admin", "wrongpassword"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"]
        .as_str()
        .unwrap_or("")
        .contains("Invalid username or password"));
}

#[tokio::test]
async fn test_basic_auth_unknown_user() {
    let gateway = TestGateway::from_spec(&fixture("basic-auth.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header(
            "Authorization",
            basic_auth_header("nonexistent", "anything"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn test_basic_auth_malformed_header() {
    let gateway = TestGateway::from_spec(&fixture("basic-auth.yaml"))
        .await
        .expect("failed to start gateway");

    // Wrong auth scheme
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", "Bearer some-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn test_basic_auth_public_endpoint() {
    let gateway = TestGateway::from_spec(&fixture("basic-auth.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway.get("/public").await.unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["message"], "Public access");
}

// ==================== OAuth2 Auth Tests ====================

/// Create a temporary spec file for OAuth2 auth testing with dynamic introspection URL.
fn create_oauth2_spec(introspection_url: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
    let spec_path = temp_dir.path().join("oauth2-auth.yaml");

    // Get absolute paths to plugins (relative to this test file's location)
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let plugins_dir = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins");
    let mock_path = plugins_dir.join("mock/mock.wasm");
    let oauth2_path = plugins_dir.join("oauth2-auth/oauth2-auth.wasm");

    // Create barbacane.yaml manifest in temp dir
    let manifest_path = temp_dir.path().join("barbacane.yaml");
    let manifest_content = format!(
        r#"# Test manifest for OAuth2 auth tests

plugins:
  mock:
    path: {}
  oauth2-auth:
    path: {}
"#,
        mock_path.display(),
        oauth2_path.display()
    );
    std::fs::write(&manifest_path, manifest_content).expect("failed to write manifest file");

    let spec_content = format!(
        r#"openapi: "3.0.3"
info:
  title: OAuth2 Auth Test API
  version: "1.0.0"
  description: API for testing OAuth2 token introspection middleware

x-barbacane-middlewares:
  - name: oauth2-auth
    config:
      introspection_endpoint: "{}"
      client_id: "test-client"
      client_secret: "test-secret"
      timeout: 5

paths:
  /protected:
    get:
      summary: Protected endpoint requiring OAuth2 auth
      operationId: getProtected
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"message": "Access granted"}}'
          content_type: application/json
      responses:
        "200":
          description: Success
        "401":
          description: Unauthorized
        "403":
          description: Forbidden

  /scoped:
    get:
      summary: Endpoint requiring specific scopes
      operationId: getScoped
      x-barbacane-middlewares:
        - name: oauth2-auth
          config:
            introspection_endpoint: "{}"
            client_id: "test-client"
            client_secret: "test-secret"
            required_scopes: "read write"
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"message": "Scoped access granted"}}'
          content_type: application/json
      responses:
        "200":
          description: Success
        "403":
          description: Forbidden

  /public:
    get:
      summary: Public endpoint (no auth)
      operationId: getPublic
      x-barbacane-middlewares: []
      security: []
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"message": "Public access"}}'
          content_type: application/json
      responses:
        "200":
          description: Success
security:
  - OAuth2: []
components:
  securitySchemes:
    OAuth2:
      type: oauth2
      flows:
        clientCredentials:
          tokenUrl: https://auth.example.com/oauth2/token
          scopes: {{}}
"#,
        introspection_url, introspection_url
    );

    std::fs::write(&spec_path, spec_content).expect("failed to write spec file");
    (temp_dir, spec_path)
}

#[tokio::test]
async fn test_oauth2_auth_valid_token() {
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Start mock introspection server
    let mock_server = MockServer::start().await;

    // Mock active token response
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .and(body_string_contains("token=valid-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "active": true,
            "sub": "user-123",
            "scope": "read write",
            "client_id": "my-client"
        })))
        .mount(&mock_server)
        .await;

    let introspection_url = format!("{}/introspect", mock_server.uri());
    let (_temp_dir, spec_path) = create_oauth2_spec(&introspection_url);

    let gateway = TestGateway::from_spec(spec_path.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", "Bearer valid-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["message"], "Access granted");
}

/// An introspection answer that says active for a token past its `exp`, or
/// before its `nbf`, is refused: RFC 7662 defines an active token as one within
/// its lifetime, and the answer contradicts itself.
#[tokio::test]
async fn test_oauth2_auth_active_answer_outside_the_token_lifetime_is_refused() {
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for (token, exp, nbf) in [
        ("current", now + 3600, now - 10),
        ("expired", now - 3600, now - 7200),
        ("not-yet", now + 7200, now + 3600),
    ] {
        Mock::given(method("POST"))
            .and(path("/introspect"))
            .and(body_string_contains(format!("token={token}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "active": true,
                "sub": "user-123",
                "scope": "read write",
                "exp": exp,
                "nbf": nbf,
            })))
            .mount(&mock_server)
            .await;
    }
    let introspection_url = format!("{}/introspect", mock_server.uri());
    let (_temp_dir, spec_path) = create_oauth2_spec(&introspection_url);
    let gateway = TestGateway::from_spec(spec_path.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    for (token, expected) in [("current", 200), ("expired", 401), ("not-yet", 401)] {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/protected")
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), expected, "{token}");
    }
}

/// An introspection endpoint that answers something the plugin cannot read is
/// a 503 naming the introspection, not a 401 blaming the client.
#[tokio::test]
async fn test_oauth2_auth_introspection_unavailable_is_503() {
    use wiremock::MockServer;

    // No mock mounted: every introspection call is answered 404.
    let mock_server = MockServer::start().await;
    let introspection_url = format!("{}/introspect", mock_server.uri());
    let (_temp_dir, spec_path) = create_oauth2_spec(&introspection_url);
    let gateway = TestGateway::from_spec(spec_path.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", "Bearer some-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
    assert!(resp.headers().get("www-authenticate").is_none());
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["type"],
        "urn:barbacane:error:introspection-unavailable"
    );
}

#[tokio::test]
async fn test_oauth2_auth_missing_token() {
    use wiremock::MockServer;

    // Start mock introspection server (won't be called)
    let mock_server = MockServer::start().await;
    let introspection_url = format!("{}/introspect", mock_server.uri());
    let (_temp_dir, spec_path) = create_oauth2_spec(&introspection_url);

    let gateway = TestGateway::from_spec(spec_path.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    // Request without token
    let resp = gateway.get("/protected").await.unwrap();
    assert_eq!(resp.status(), 401);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"]
        .as_str()
        .unwrap_or("")
        .contains("Bearer token required"));
}

#[tokio::test]
async fn test_oauth2_auth_inactive_token() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;

    // Mock inactive token response
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "active": false
        })))
        .mount(&mock_server)
        .await;

    let introspection_url = format!("{}/introspect", mock_server.uri());
    let (_temp_dir, spec_path) = create_oauth2_spec(&introspection_url);

    let gateway = TestGateway::from_spec(spec_path.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", "Bearer invalid-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"].as_str().unwrap_or("").contains("not active"));
}

#[tokio::test]
async fn test_oauth2_auth_insufficient_scope() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock_server = MockServer::start().await;

    // Mock active token with only "read" scope (missing "write")
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "active": true,
            "sub": "user-123",
            "scope": "read"  // Missing "write" scope
        })))
        .mount(&mock_server)
        .await;

    let introspection_url = format!("{}/introspect", mock_server.uri());
    let (_temp_dir, spec_path) = create_oauth2_spec(&introspection_url);

    let gateway = TestGateway::from_spec(spec_path.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    // Access scoped endpoint (requires "read write")
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/scoped")
        .header("Authorization", "Bearer token-with-read-only")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert!(body["detail"].as_str().unwrap_or("").contains("scope"));
}

#[tokio::test]
async fn test_oauth2_auth_public_endpoint() {
    use wiremock::MockServer;

    let mock_server = MockServer::start().await;
    let introspection_url = format!("{}/introspect", mock_server.uri());
    let (_temp_dir, spec_path) = create_oauth2_spec(&introspection_url);

    let gateway = TestGateway::from_spec(spec_path.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    // Public endpoint should work without a token
    let resp = gateway.get("/public").await.unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["message"], "Public access");
}

// ==================== Secrets Tests ====================

/// Create a temporary spec file for secrets testing using oauth2-auth.
/// The oauth2-auth plugin has secrets as values (client_secret), making it ideal for testing.
fn create_oauth2_secrets_spec(
    temp_dir: &std::path::Path,
    introspection_url: &str,
    client_secret: &str,
) -> std::path::PathBuf {
    let spec_path = temp_dir.join("secrets-test.yaml");

    // Get absolute paths to plugins
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let plugins_dir = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins");
    let mock_path = plugins_dir.join("mock/mock.wasm");
    let oauth2_path = plugins_dir.join("oauth2-auth/oauth2-auth.wasm");

    // Create barbacane.yaml manifest
    let manifest_path = temp_dir.join("barbacane.yaml");
    let manifest_content = format!(
        r#"plugins:
  mock:
    path: {}
  oauth2-auth:
    path: {}
"#,
        mock_path.display(),
        oauth2_path.display()
    );
    std::fs::write(&manifest_path, manifest_content).expect("failed to write manifest");

    // Create the spec with the provided client_secret (which may be a secret reference)
    let spec_content = format!(
        r#"openapi: "3.0.3"
info:
  title: Secrets Test API
  version: "1.0.0"

paths:
  /test:
    get:
      summary: Test endpoint
      operationId: test
      x-barbacane-middlewares:
        - name: oauth2-auth
          config:
            introspection_endpoint: "{}"
            client_id: test-client
            client_secret: "{}"
            timeout: 5.0
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"message": "success"}}'
          content_type: application/json
      responses:
        "200":
          description: Success
security:
  - OAuth2: []
components:
  securitySchemes:
    OAuth2:
      type: oauth2
      flows:
        clientCredentials:
          tokenUrl: https://auth.example.com/oauth2/token
          scopes: {{}}
"#,
        introspection_url, client_secret
    );

    std::fs::write(&spec_path, spec_content).expect("failed to write spec");
    spec_path
}

#[tokio::test]
async fn test_secrets_env_reference_resolved() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Set up environment variable for the secret
    std::env::set_var("TEST_CLIENT_SECRET", "my-secret-value");

    // Start mock introspection server
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "active": true,
            "sub": "user-123"
        })))
        .mount(&mock_server)
        .await;

    let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
    let introspection_url = format!("{}/introspect", mock_server.uri());
    let spec_path = create_oauth2_secrets_spec(
        temp_dir.path(),
        &introspection_url,
        "env://TEST_CLIENT_SECRET",
    );

    // Gateway should start successfully with the resolved secret
    let gateway = TestGateway::from_spec(spec_path.to_str().unwrap())
        .await
        .expect("failed to start gateway with env secret");

    // Make a request with a valid token
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/test")
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // Clean up
    std::env::remove_var("TEST_CLIENT_SECRET");
}

#[tokio::test]
async fn test_secrets_file_reference_resolved() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Start mock introspection server
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/introspect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "active": true,
            "sub": "user-123"
        })))
        .mount(&mock_server)
        .await;

    let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");

    // Create a secret file
    let secret_file = temp_dir.path().join("client-secret.txt");
    std::fs::write(&secret_file, "file-based-secret\n").expect("failed to write secret file");

    // Use file:// reference
    let secret_ref = format!("file://{}", secret_file.display());
    let introspection_url = format!("{}/introspect", mock_server.uri());
    let spec_path = create_oauth2_secrets_spec(temp_dir.path(), &introspection_url, &secret_ref);

    // Gateway should start successfully with the resolved secret. file://
    // references are confined to BARBACANE_SECRETS_DIR (fail-closed hardening),
    // so point it at the temp dir holding the secret file.
    let gateway = TestGateway::from_spec_with_env(
        spec_path.to_str().unwrap(),
        &[("BARBACANE_SECRETS_DIR", temp_dir.path().to_str().unwrap())],
    )
    .await
    .expect("failed to start gateway with file secret");

    // Make a request with a valid token
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/test")
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_secrets_missing_env_var_fails_startup() {
    // Make sure the env var doesn't exist
    std::env::remove_var("NONEXISTENT_SECRET_VAR_12345");

    let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
    let spec_path = create_oauth2_secrets_spec(
        temp_dir.path(),
        "http://localhost:9999/introspect",
        "env://NONEXISTENT_SECRET_VAR_12345",
    );

    // Gateway should fail to start
    let result = TestGateway::from_spec(spec_path.to_str().unwrap()).await;
    match result {
        Ok(_) => {
            panic!("gateway should fail with missing env var");
        }
        Err(e) => {
            let err_str = format!("{}", e);
            assert!(
                err_str.contains("secret")
                    || err_str.contains("environment")
                    || err_str.contains("not found"),
                "error should mention secrets or environment: {}",
                err_str
            );
        }
    }
}

#[tokio::test]
async fn test_secrets_missing_file_fails_startup() {
    let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
    let spec_path = create_oauth2_secrets_spec(
        temp_dir.path(),
        "http://localhost:9999/introspect",
        "file:///nonexistent/path/to/secret.txt",
    );

    // Gateway should fail to start
    let result = TestGateway::from_spec(spec_path.to_str().unwrap()).await;
    match result {
        Ok(_) => panic!("gateway should fail with missing file"),
        Err(e) => {
            let err_str = format!("{}", e);
            assert!(
                err_str.contains("secret")
                    || err_str.contains("file")
                    || err_str.contains("not found"),
                "error should mention secrets or file: {}",
                err_str
            );
        }
    }
}

// OIDC Authentication Tests

/// A temp spec whose `/protected` route requires oidc-auth against the issuer
/// at `issuer_url`.
fn oidc_auth_spec(issuer_url: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    oidc_auth_spec_refreshing(issuer_url, 300)
}

/// [`oidc_auth_spec`] with `jwks_refresh_seconds` set to `refresh`.
fn oidc_auth_spec_refreshing(
    issuer_url: &str,
    refresh: u64,
) -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::TempDir::new().expect("temp dir");
    let spec = format!(
        r#"openapi: "3.0.3"
info:
  title: OIDC Auth Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: oidc-auth
    config:
      issuer_url: "{issuer_url}"
      audience: "test-audience"
      jwks_refresh_seconds: {refresh}
paths:
  /protected:
    get:
      operationId: getProtected
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"message": "Access granted"}}'
          content_type: application/json
      responses:
        "200":
          description: Success
        "401":
          description: Unauthorized
security:
  - OIDC: []
components:
  securitySchemes:
    OIDC:
      type: openIdConnect
      openIdConnectUrl: "{issuer_url}/.well-known/openid-configuration"
"#
    );
    std::fs::write(temp.path().join("oidc-auth.yaml"), spec).expect("write spec");
    std::fs::write(
        temp.path().join("barbacane.yaml"),
        format!(
            "plugins:\n  mock:\n    path: {mock}\n  oidc-auth:\n    path: {oidc}\n",
            mock = plugin_wasm("mock").display(),
            oidc = plugin_wasm("oidc-auth").display(),
        ),
    )
    .expect("write manifest");
    let path = temp.path().join("oidc-auth.yaml");
    (temp, path)
}

/// An ES256 token with `kid` signed by [`jwt_signing_key`].
fn create_oidc_token(iss: &str, kid: &str) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use p256::ecdsa::{signature::Signer, Signature};

    let header = serde_json::json!({"alg": "ES256", "typ": "JWT", "kid": kid});
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "sub": "user-1",
        "iss": iss,
        "aud": "test-audience",
        "exp": now + 3600,
    });
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string().as_bytes()),
        URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes())
    );
    let signature: Signature = jwt_signing_key().sign(signing_input.as_bytes());
    format!(
        "{}.{}",
        signing_input,
        URL_SAFE_NO_PAD.encode(signature.to_bytes())
    )
}

/// A mock issuer serving discovery and a JWKS holding [`jwt_signing_key`]'s
/// public key under `kid` `k1`.
async fn mock_oidc_issuer() -> wiremock::MockServer {
    let (x, y) = jwt_public_jwk_xy();
    mock_oidc_issuer_with_keys(serde_json::json!([
        {"kty": "EC", "crv": "P-256", "alg": "ES256", "kid": "k1", "x": x, "y": y}
    ]))
    .await
}

/// A mock issuer serving discovery and a JWKS holding `keys`.
async fn mock_oidc_issuer_with_keys(keys: serde_json::Value) -> wiremock::MockServer {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let issuer = server.uri();
    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "jwks_uri": format!("{issuer}/jwks"),
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/jwks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "keys": keys
        })))
        .mount(&server)
        .await;
    server
}

/// The requests the mock issuer received at `path`.
async fn issuer_hits(server: &wiremock::MockServer, path: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.url.path() == path)
        .count()
}

#[tokio::test]
async fn test_oidc_auth_valid_token() {
    let issuer = mock_oidc_issuer().await;
    let (_temp, spec) = oidc_auth_spec(&issuer.uri());
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    let token = create_oidc_token(&issuer.uri(), "k1");
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/protected")
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "{}",
        resp.text().await.unwrap_or_default()
    );

    let resp = gateway.get("/protected").await.unwrap();
    assert_eq!(resp.status(), 401, "no token");
}

/// An ML-DSA-65 token signed with `key` under the header `alg`, with `kid`,
/// for `iss`.
fn ml_dsa_token(
    key: &aws_lc_rs::signature::PqdsaKeyPair,
    alg: &str,
    iss: &str,
    kid: &str,
) -> String {
    use aws_lc_rs::signature::ML_DSA_65_SIGNING;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    let header = serde_json::json!({"alg": alg, "typ": "JWT", "kid": kid});
    let claims = serde_json::json!({
        "sub": "user-1",
        "iss": iss,
        "aud": "test-audience",
        "exp": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600,
    });
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string().as_bytes()),
        URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes())
    );
    let mut signature = vec![0; ML_DSA_65_SIGNING.signature_len()];
    let len = key
        .sign(signing_input.as_bytes(), &mut signature)
        .expect("ML-DSA-65 signing");
    signature.truncate(len);
    format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature))
}

/// An ML-DSA-65 token (RFC 9964) verifies against the issuer's AKP key; the
/// same token with one signature bit flipped, and a token whose header names
/// ML-DSA-87, are refused.
#[tokio::test]
async fn test_oidc_auth_ml_dsa_token() {
    use aws_lc_rs::signature::{KeyPair, PqdsaKeyPair, ML_DSA_65_SIGNING};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    let key = PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).expect("generate ML-DSA-65 key");
    let issuer = mock_oidc_issuer_with_keys(serde_json::json!([{
        "kty": "AKP",
        "alg": "ML-DSA-65",
        "kid": "pq1",
        "pub": URL_SAFE_NO_PAD.encode(key.public_key().as_ref()),
    }]))
    .await;
    let (_temp, spec) = oidc_auth_spec(&issuer.uri());
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    let valid = ml_dsa_token(&key, "ML-DSA-65", &issuer.uri(), "pq1");
    let flipped = {
        let (signing_input, signature) = valid.rsplit_once('.').unwrap();
        let mut signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
        signature[100] ^= 1;
        format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature))
    };
    let other_parameter_set = ml_dsa_token(&key, "ML-DSA-87", &issuer.uri(), "pq1");

    for (name, token, expected) in [
        ("a valid ML-DSA-65 token", valid, 200),
        ("a flipped signature bit", flipped, 401),
        ("a header naming ML-DSA-87", other_parameter_set, 401),
    ] {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/protected")
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            expected,
            "{name}: {}",
            resp.text().await.unwrap_or_default()
        );
    }
}

/// An Ed25519 token under the header `alg`, with `kid` when given, for `iss`
/// and the audience the specs expect.
fn ed25519_token(
    key: &aws_lc_rs::signature::Ed25519KeyPair,
    alg: &str,
    iss: &str,
    kid: Option<&str>,
) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    let mut header = serde_json::json!({"alg": alg, "typ": "JWT"});
    if let Some(kid) = kid {
        header["kid"] = serde_json::json!(kid);
    }
    let claims = serde_json::json!({
        "sub": "user-1",
        "iss": iss,
        "aud": "test-audience",
        "exp": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600,
    });
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string().as_bytes()),
        URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes())
    );
    let signature = key.sign(signing_input.as_bytes());
    format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature.as_ref())
    )
}

/// A fresh Ed25519 key and its public key as base64url.
fn ed25519_key() -> (aws_lc_rs::signature::Ed25519KeyPair, String) {
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    let pkcs8 =
        Ed25519KeyPair::generate_pkcs8(&aws_lc_rs::rand::SystemRandom::new()).expect("generate");
    let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("key");
    let x = URL_SAFE_NO_PAD.encode(key.public_key().as_ref());
    (key, x)
}

/// The same token with one bit of its signature flipped.
fn flip_signature_bit(token: &str) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    let (signing_input, signature) = token.rsplit_once('.').unwrap();
    let mut signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
    signature[10] ^= 1;
    format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature))
}

/// Ed25519 tokens (RFC 8037, RFC 9864) verify against the issuer's OKP key,
/// under `EdDSA` and `Ed25519`; a flipped signature bit, and an OKP key
/// declared for Ed448, are refused.
#[tokio::test]
async fn test_oidc_auth_ed25519_token() {
    let (key, x) = ed25519_key();
    let issuer = mock_oidc_issuer_with_keys(serde_json::json!([
        {"kty": "OKP", "crv": "Ed25519", "kid": "ed1", "x": x},
        {"kty": "OKP", "crv": "Ed448", "kid": "ed448", "x": x},
    ]))
    .await;
    let (_temp, spec) = oidc_auth_spec(&issuer.uri());
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    let eddsa = ed25519_token(&key, "EdDSA", &issuer.uri(), Some("ed1"));
    for (name, token, expected) in [
        ("an EdDSA token", eddsa.clone(), 200),
        (
            "an Ed25519 token",
            ed25519_token(&key, "Ed25519", &issuer.uri(), Some("ed1")),
            200,
        ),
        ("a flipped signature bit", flip_signature_bit(&eddsa), 401),
        (
            "a key declared for Ed448",
            ed25519_token(&key, "EdDSA", &issuer.uri(), Some("ed448")),
            401,
        ),
    ] {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/protected")
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            expected,
            "{name}: {}",
            resp.text().await.unwrap_or_default()
        );
    }
}

/// jwt-auth verifies Ed25519 tokens against an inline OKP key.
#[tokio::test]
async fn test_jwt_auth_ed25519_token() {
    let (key, x) = ed25519_key();
    let (_temp, spec) = jwt_auth_spec_with_key(
        false,
        &format!("        kty: \"OKP\"\n        crv: \"Ed25519\"\n        x: \"{x}\""),
    );
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    let token = ed25519_token(&key, "EdDSA", "test-issuer", None);
    for (name, token, expected) in [
        ("an EdDSA token", token.clone(), 200),
        (
            "an Ed25519 token",
            ed25519_token(&key, "Ed25519", "test-issuer", None),
            200,
        ),
        ("a flipped signature bit", flip_signature_bit(&token), 401),
    ] {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/protected")
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            expected,
            "{name}: {}",
            resp.text().await.unwrap_or_default()
        );
    }
}

/// Once `jwks_refresh_seconds` has passed, a provider that cannot be reached
/// leaves the discovery document and the JWKS held serving; the failed fetch
/// is remembered, so the requests that follow do not fetch again.
#[tokio::test]
async fn test_oidc_auth_serves_the_held_keys_while_the_provider_is_down() {
    use wiremock::{matchers::any, Mock, ResponseTemplate};

    let issuer = mock_oidc_issuer().await;
    let (_temp, spec) = oidc_auth_spec_refreshing(&issuer.uri(), 10);
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");
    let token = create_oidc_token(&issuer.uri(), "k1");
    let status = || async {
        gateway
            .request_builder(reqwest::Method::GET, "/protected")
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .unwrap()
            .status()
    };
    assert_eq!(status().await, 200);

    issuer.reset().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(503))
        .mount(&issuer)
        .await;
    tokio::time::sleep(std::time::Duration::from_secs(11)).await;
    for _ in 0..3 {
        assert_eq!(status().await, 200, "the held keys serve");
    }
    assert_eq!(
        issuer_hits(&issuer, "/.well-known/openid-configuration").await,
        1,
        "one discovery attempt"
    );
    assert_eq!(issuer_hits(&issuer, "/jwks").await, 1, "one JWKS attempt");
}

/// A discovery that fails with nothing held answers 503, and the failure is
/// remembered: the requests that follow answer 503 without fetching again.
#[tokio::test]
async fn test_oidc_auth_remembers_a_failed_discovery() {
    use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};

    let issuer = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(503))
        .mount(&issuer)
        .await;
    let (_temp, spec) = oidc_auth_spec(&issuer.uri());
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");
    let token = create_oidc_token(&issuer.uri(), "k1");
    for _ in 0..3 {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/protected")
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 503);
    }
    assert_eq!(
        issuer_hits(&issuer, "/.well-known/openid-configuration").await,
        1,
        "one discovery attempt"
    );
}

/// Discovery and the JWKS are fetched once and reused across requests, up to
/// `jwks_refresh_seconds`, rather than on every request.
#[tokio::test]
async fn test_oidc_auth_fetches_discovery_and_jwks_once() {
    let issuer = mock_oidc_issuer().await;
    let (_temp, spec) = oidc_auth_spec(&issuer.uri());
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    let token = create_oidc_token(&issuer.uri(), "k1");
    for _ in 0..5 {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/protected")
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
    }

    assert_eq!(
        issuer_hits(&issuer, "/.well-known/openid-configuration").await,
        1,
        "discovery fetched once"
    );
    assert_eq!(issuer_hits(&issuer, "/jwks").await, 1, "JWKS fetched once");
}
