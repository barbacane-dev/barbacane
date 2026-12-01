//! What every response and the public health endpoint disclose.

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

#[tokio::test]
async fn the_server_header_names_no_version() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");
    for path in ["/health", "/missing"] {
        let resp = gateway.get(path).await.unwrap();
        assert_eq!(
            resp.headers().get("server").and_then(|v| v.to_str().ok()),
            Some("barbacane"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn the_public_health_body_says_only_that_the_gateway_is_up() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");
    let body: serde_json::Value = gateway
        .get("/__barbacane/health")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body, serde_json::json!({"status": "healthy"}), "{body}");
}

/// The gateway's `server`, `x-content-type-options` and `x-frame-options` are
/// defaults: a response that sets them keeps its values. `x-request-id` is
/// always the gateway's.
#[tokio::test]
async fn the_standard_headers_are_defaults_a_response_can_set() {
    let gateway = TestGateway::from_spec(&fixture("standard-headers.yaml"))
        .await
        .expect("failed to start gateway");

    let defaults = gateway.get("/defaults").await.unwrap();
    let header = |r: &reqwest::Response, name: &str| {
        r.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
    };
    assert_eq!(
        header(&defaults, "x-frame-options").as_deref(),
        Some("DENY")
    );
    assert_eq!(
        header(&defaults, "x-content-type-options").as_deref(),
        Some("nosniff")
    );
    assert!(header(&defaults, "server").is_some_and(|s| s.starts_with("barbacane")));

    let own = gateway.get("/own").await.unwrap();
    assert_eq!(
        header(&own, "x-frame-options").as_deref(),
        Some("SAMEORIGIN")
    );
    assert_eq!(
        header(&own, "x-content-type-options").as_deref(),
        Some("custom")
    );
    assert_eq!(header(&own, "server").as_deref(), Some("upstream"));
    assert_ne!(
        header(&own, "x-request-id").as_deref(),
        Some("from-the-upstream")
    );
}
