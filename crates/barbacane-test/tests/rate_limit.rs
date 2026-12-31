//! Integration tests for the rate-limit middleware plugin.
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

#[tokio::test]
async fn test_rate_limit_allows_within_quota() {
    let gateway = TestGateway::from_spec(&fixture("rate-limit.yaml"))
        .await
        .expect("failed to start gateway");

    // First request should be allowed
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/limited")
        .header("x-client-id", "test-client-1")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let header = |name: &str| {
        resp.headers()
            .get(name)
            .unwrap_or_else(|| panic!("response should carry {name}"))
            .to_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(header("x-ratelimit-policy"), "test-policy;q=3;w=60");
    assert_eq!(header("x-ratelimit-limit"), "3");
    assert_eq!(header("x-ratelimit-remaining"), "2");
    assert!(header("x-ratelimit-reset").parse::<u64>().is_ok());

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["message"], "ok");
}

#[tokio::test]
async fn test_rate_limit_blocks_over_quota() {
    let gateway = TestGateway::from_spec(&fixture("rate-limit.yaml"))
        .await
        .expect("failed to start gateway");

    let client_id = format!("test-client-quota-{}", std::process::id());

    // Send 3 requests (the quota)
    for i in 0..3 {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/limited")
            .header("x-client-id", &client_id)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "request {} should be allowed", i + 1);
    }

    // 4th request should be rate limited
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/limited")
        .header("x-client-id", &client_id)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 429, "request 4 should be rate limited");

    // Check rate limit headers before consuming the body
    let has_retry_after = resp.headers().contains_key("retry-after");
    let has_ratelimit_policy = resp.headers().contains_key("ratelimit-policy");

    // Check the response body
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "urn:barbacane:error:rate-limit-exceeded");
    assert_eq!(body["status"], 429);

    // Verify headers
    assert!(has_retry_after, "should have Retry-After header");
    assert!(has_ratelimit_policy, "should have RateLimit-Policy header");
}

#[tokio::test]
async fn test_rate_limit_different_clients_separate_quotas() {
    let gateway = TestGateway::from_spec(&fixture("rate-limit.yaml"))
        .await
        .expect("failed to start gateway");

    // Client A uses 3 requests (full quota)
    let client_a = format!("client-a-{}", std::process::id());
    for _ in 0..3 {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/limited")
            .header("x-client-id", &client_a)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
    }

    // Client A is now rate limited
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/limited")
        .header("x-client-id", &client_a)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 429, "client A should be rate limited");

    // Client B should still have full quota
    let client_b = format!("client-b-{}", std::process::id());
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/limited")
        .header("x-client-id", &client_b)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "client B should not be rate limited");
}

/// Rate-limit entries with different configurations count separately, even
/// on the same partition key: requests to `/items` neither use `/login`'s
/// quota nor shorten its window, and `/login`'s requests do not use the quota
/// of `/reports`, which has the same window.
#[tokio::test]
async fn test_rate_limit_entries_keep_their_own_counts() {
    let gateway = TestGateway::from_spec(&fixture("rate-limit.yaml"))
        .await
        .expect("failed to start gateway");
    let get = |path: &'static str| {
        let request = gateway
            .request_builder(reqwest::Method::GET, path)
            .header("x-client-id", "same-client");
        async move { request.send().await.unwrap().status().as_u16() }
    };

    assert_eq!(get("/items").await, 200);
    assert_eq!(get("/items").await, 200);
    assert_eq!(get("/login").await, 200, "/items used /login's quota");
    assert_eq!(get("/login").await, 200);
    assert_eq!(get("/login").await, 429);

    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(get("/items").await, 200);
    assert_eq!(get("/login").await, 429, "/items shortened /login's window");

    assert_eq!(get("/reports").await, 200, "/login used /reports' quota");
    assert_eq!(get("/reports").await, 429);
}

#[tokio::test]
async fn test_rate_limit_unlimited_endpoint() {
    let gateway = TestGateway::from_spec(&fixture("rate-limit.yaml"))
        .await
        .expect("failed to start gateway");

    // Unlimited endpoint should always work
    for _ in 0..10 {
        let resp = gateway.get("/unlimited").await.unwrap();
        assert_eq!(resp.status(), 200);
    }
}

// ==================== context:auth.sub partitioning ====================

fn basic(user: &str, pass: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    format!("Basic {}", STANDARD.encode(format!("{user}:{pass}")))
}

/// `partition_key: "context:auth.sub"` buckets by the identity the auth plugin
/// wrote into the request context: one consumer exhausting the quota does not
/// affect another.
#[tokio::test]
async fn test_rate_limit_partitions_by_auth_context() {
    let gateway = TestGateway::from_spec(&fixture("rate-limit.yaml"))
        .await
        .expect("failed to start gateway");

    for i in 0..2 {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/per-user")
            .header("Authorization", basic("alice", "alice123"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "alice request {} within quota", i + 1);
    }
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/per-user")
        .header("Authorization", basic("alice", "alice123"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 429, "alice over quota");

    let resp = gateway
        .request_builder(reqwest::Method::GET, "/per-user")
        .header("Authorization", basic("bob", "bob123"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "bob has his own bucket");
}

/// A client cannot pick its bucket: `x-auth-consumer` sent by the client is
/// dropped at ingress and the context comes only from the auth plugin.
#[tokio::test]
async fn test_rate_limit_auth_context_ignores_client_headers() {
    let gateway = TestGateway::from_spec(&fixture("rate-limit.yaml"))
        .await
        .expect("failed to start gateway");

    for i in 0..3 {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/per-user")
            .header("Authorization", basic("alice", "alice123"))
            .header("x-auth-consumer", format!("someone-else-{i}"))
            .send()
            .await
            .unwrap();
        let expected = if i < 2 { 200 } else { 429 };
        assert_eq!(resp.status(), expected, "request {}", i + 1);
    }
}

/// The status of a GET to `path` from one client.
async fn status(gateway: &TestGateway, path: &str) -> u16 {
    gateway
        .request_builder(reqwest::Method::GET, path)
        .header("x-client-id", "same-client")
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// Entries of one configuration in two operations keep a count for each
/// operation, unless they name a `policy_name`, which shares the count.
#[tokio::test]
async fn an_operation_entry_counts_its_own_operation_only() {
    let gateway = TestGateway::from_spec(&fixture("rate-limit.yaml"))
        .await
        .expect("failed to start gateway");

    assert_eq!(status(&gateway, "/own-a").await, 200);
    assert_eq!(status(&gateway, "/own-a").await, 429);
    assert_eq!(
        status(&gateway, "/own-b").await,
        200,
        "/own-a spent /own-b's quota"
    );

    assert_eq!(status(&gateway, "/shared-a").await, 200);
    assert_eq!(
        status(&gateway, "/shared-b").await,
        429,
        "entries naming one policy_name share their count"
    );
}

/// A root-level entry counts every operation it covers.
#[tokio::test]
async fn a_root_entry_counts_every_operation_it_covers() {
    let gateway = TestGateway::from_spec(&fixture("rate-limit-root.yaml"))
        .await
        .expect("failed to start gateway");

    assert_eq!(status(&gateway, "/a").await, 200);
    assert_eq!(status(&gateway, "/b").await, 429);
}
