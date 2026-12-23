//! Smoke tests that verify all fixture specs compile successfully.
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

// =========================================================================
// Fixture compilation tests
//
// Verify that every plugin fixture spec compiles and the gateway starts.
// These don't test runtime behavior — just that the plugin config schemas
// are valid and the artifact builds successfully.
// =========================================================================

#[tokio::test]
async fn test_fixture_compiles_mock() {
    let gateway = TestGateway::from_spec(&fixture("mock.yaml"))
        .await
        .expect("mock fixture failed to compile");
    let resp = gateway.get("/__barbacane/health").await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_fixture_compiles_lambda() {
    let gateway = TestGateway::from_spec(&fixture("lambda.yaml"))
        .await
        .expect("lambda fixture failed to compile");
    let resp = gateway.get("/__barbacane/health").await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_fixture_compiles_oauth2_auth() {
    let gateway = TestGateway::from_spec(&fixture("oauth2-auth.yaml"))
        .await
        .expect("oauth2-auth fixture failed to compile");
    let resp = gateway.get("/__barbacane/health").await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_fixture_compiles_oidc_auth() {
    let gateway = TestGateway::from_spec(&fixture("oidc-auth.yaml"))
        .await
        .expect("oidc-auth fixture failed to compile");
    let resp = gateway.get("/__barbacane/health").await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_fixture_compiles_http_log() {
    let gateway = TestGateway::from_spec(&fixture("http-log.yaml"))
        .await
        .expect("http-log fixture failed to compile");
    let resp = gateway.get("/__barbacane/health").await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_fixture_compiles_observability() {
    let gateway = TestGateway::from_spec(&fixture("observability.yaml"))
        .await
        .expect("observability fixture failed to compile");
    let resp = gateway.get("/__barbacane/health").await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_fixture_compiles_correlation_id() {
    let gateway = TestGateway::from_spec(&fixture("correlation-id.yaml"))
        .await
        .expect("correlation-id fixture failed to compile");
    let resp = gateway.get("/__barbacane/health").await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_fixture_compiles_fire_and_forget() {
    let gateway = TestGateway::from_spec(&fixture("fire-and-forget.yaml"))
        .await
        .expect("fire-and-forget fixture failed to compile");
    let resp = gateway.get("/__barbacane/health").await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_fixture_compiles_s3() {
    let gateway = TestGateway::from_spec(&fixture("s3.yaml"))
        .await
        .expect("s3 fixture failed to compile");
    let resp = gateway.get("/__barbacane/health").await.unwrap();
    assert_eq!(resp.status(), 200);
}

/// Every official plugin imports only what the gateway provides, so none is
/// refused with E1043. Reads the `<name>.wasm` each plugin directory holds
/// once `make plugins` has built it.
#[test]
fn every_official_plugin_imports_only_what_the_gateway_provides() {
    let plugins = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let mut checked = 0;
    for entry in std::fs::read_dir(&plugins).expect("plugins directory") {
        let dir = entry.expect("entry").path();
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(wasm) = std::fs::read(dir.join(format!("{name}.wasm"))) else {
            continue;
        };
        assert_eq!(
            barbacane_compiler::wasi::unsupported_import(&wasm),
            Ok(None),
            "{name}"
        );
        checked += 1;
    }
    assert!(
        checked > 20,
        "only {checked} plugins are built; run `make plugins`"
    );
}

/// Two official plugins reading the bearer token, with `security` offering
/// either an identity provider's token or an application's: both would run on
/// the one token a request carries, so the operation fails with E1035.
#[tokio::test]
async fn alternatives_two_official_plugins_read_in_one_header_are_refused() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let dir = tempfile::TempDir::new().expect("temp dir");
    std::fs::write(
        dir.path().join("barbacane.yaml"),
        format!(
            "plugins:\n  oidc-auth:\n    path: {}\n  oauth2-auth:\n    path: {}\n  mock:\n    path: {}\n",
            root.join("plugins/oidc-auth/oidc-auth.wasm").display(),
            root.join("plugins/oauth2-auth/oauth2-auth.wasm").display(),
            root.join("plugins/mock/mock.wasm").display(),
        ),
    )
    .expect("manifest");
    let spec = dir.path().join("api.yaml");
    std::fs::write(
        &spec,
        r#"openapi: "3.1.0"
info: { title: Orders, version: "1" }
components:
  securitySchemes:
    idpToken:
      type: openIdConnect
      openIdConnectUrl: https://idp.example/.well-known/openid-configuration
    appToken: { type: http, scheme: bearer }
paths:
  /me:
    get:
      security:
        - idpToken: []
        - appToken: []
      x-barbacane-middlewares:
        - name: oidc-auth
          config: { issuer_url: "https://idp.example", audience: orders-api }
        - name: oauth2-auth
          config:
            introspection_endpoint: https://app.example/oauth/introspect
            client_id: gateway
            client_secret: env://INTROSPECTION_SECRET
            audience: orders-api
      x-barbacane-dispatch:
        name: mock
        config: { status: 200, body: ok }
      responses:
        "200": { description: OK }
"#,
    )
    .expect("spec");

    let started = TestGateway::from_spec(spec.to_str().expect("utf-8")).await;
    let Err(barbacane_test::TestError::Compile(
        barbacane_compiler::CompileError::RefusedSecurityAlternative(message),
    )) = started
    else {
        panic!("the operation must fail with E1035");
    };
    assert!(
        message.contains("'oidc-auth' and 'oauth2-auth' both read")
            && message.contains("the header 'authorization'"),
        "{message}"
    );
}
