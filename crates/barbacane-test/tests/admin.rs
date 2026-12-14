//! Integration tests for the admin API (ADR-0022).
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

// ==================== Admin API Tests (ADR-0022) ====================

#[tokio::test]
async fn test_admin_health_returns_200() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway.admin_get("/health").await.unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "healthy");
    assert!(body["uptime_secs"].is_u64());
    assert!(body["artifact_version"].is_u64());
    assert!(body["compiler_version"].is_string());
    assert!(body["routes_count"].is_u64());
}

#[tokio::test]
async fn test_admin_provenance_returns_artifact_hash() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway.admin_get("/provenance").await.unwrap();
    assert_eq!(resp.status(), 200);

    let body: serde_json::Value = resp.json().await.unwrap();

    // The hash and the specs are those the artifact records.
    let archive = barbacane_compiler::ArtifactArchive::read(&gateway.artifact_path())
        .expect("the served artifact");
    let manifest = archive.manifest();
    assert!(manifest.artifact_hash.starts_with("sha256:"));
    assert_eq!(body["artifact_hash"], manifest.artifact_hash.as_str());

    let source_specs = body["source_specs"].as_array().unwrap();
    assert_eq!(source_specs.len(), manifest.source_specs.len());
    assert_eq!(
        source_specs[0]["file"],
        manifest.source_specs[0].file.as_str()
    );
    assert_eq!(
        source_specs[0]["sha256"],
        manifest.source_specs[0].sha256.as_str()
    );
    assert_eq!(source_specs[0]["type"], "openapi");

    // drift_detected is present (false by default)
    assert_eq!(body["drift_detected"], false);
}

#[tokio::test]
async fn test_admin_metrics_returns_openmetrics_format() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway.admin_get("/metrics").await.unwrap();
    assert_eq!(resp.status(), 200);

    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(
        content_type,
        "application/openmetrics-text; version=1.0.0; charset=utf-8"
    );
    let body = resp.text().await.unwrap();
    assert!(body.ends_with("# EOF\n"), "{body}");
}

#[tokio::test]
async fn test_admin_unknown_path_returns_404() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway.admin_get("/unknown").await.unwrap();
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn test_admin_post_returns_405() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway.admin_post("/health").await.unwrap();
    assert_eq!(resp.status(), 405);
}

#[tokio::test]
async fn test_metrics_not_on_main_port() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");

    // Metrics should NOT be available on the main port
    let resp = gateway.get("/__barbacane/metrics").await.unwrap();
    assert_eq!(
        resp.status(),
        404,
        "Metrics should not be served on the main traffic port"
    );
}

/// Load balancers probe with `HEAD` as well as `GET`: both health endpoints
/// answer it like `GET`.
#[tokio::test]
async fn a_health_probe_with_head_is_answered_like_get() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");
    let client = reqwest::Client::new();
    for url in [
        format!("{}/health", gateway.admin_base_url()),
        format!("{}/__barbacane/health", gateway.base_url()),
    ] {
        let resp = client.head(&url).send().await.unwrap();
        assert_eq!(resp.status(), 200, "{url}");
    }
}

/// A raw HTTP/1.1 request to the admin listener with `host` as `Host`.
async fn admin_status_for_host(gateway: &TestGateway, host: &str, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let address = gateway
        .admin_base_url()
        .trim_start_matches("http://")
        .to_string();
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect");
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .expect("write");
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.expect("read");
    answer.lines().next().unwrap_or_default().to_string()
}

#[tokio::test]
async fn the_admin_listener_does_not_answer_for_another_name() {
    let gateway = TestGateway::from_spec_with_args(
        &fixture("minimal.yaml"),
        &["--admin-allowed-hosts", "metrics.internal"],
    )
    .await
    .expect("failed to start gateway");

    for path in ["/metrics", "/provenance", "/health"] {
        let status = admin_status_for_host(&gateway, "attacker.example:8081", path).await;
        assert!(status.contains(" 421 "), "{path}: {status}");
    }
    for host in ["127.0.0.1:8081", "localhost:8081", "metrics.internal:8081"] {
        let status = admin_status_for_host(&gateway, host, "/health").await;
        assert!(status.contains(" 200 "), "{host}: {status}");
    }
}
