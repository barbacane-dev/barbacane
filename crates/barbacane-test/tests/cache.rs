//! Integration tests for the response cache middleware plugin.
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
async fn test_cache_miss_then_hit() {
    let gateway = TestGateway::from_spec(&fixture("cache.yaml"))
        .await
        .expect("failed to start gateway");

    // First request should be a cache miss
    let resp1 = gateway.get("/cached").await.unwrap();
    assert_eq!(resp1.status(), 200);
    let x_cache1 = resp1
        .headers()
        .get("x-cache")
        .map(|v| v.to_str().unwrap().to_string());
    let body1: serde_json::Value = resp1.json().await.unwrap();
    assert_eq!(body1["message"], "cached response");
    assert_eq!(x_cache1, Some("MISS".to_string()));

    // Second request should be a cache hit, served with the cached body
    let resp2 = gateway.get("/cached").await.unwrap();
    assert_eq!(resp2.status(), 200);
    let x_cache2 = resp2
        .headers()
        .get("x-cache")
        .map(|v| v.to_str().unwrap().to_string());
    assert_eq!(x_cache2, Some("HIT".to_string()));
    let body2 = resp2.text().await.unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body2).unwrap_or_default(),
        body1,
        "the hit serves the cached body, got {body2:?}"
    );
}

#[tokio::test]
async fn test_cache_vary_header() {
    let gateway = TestGateway::from_spec(&fixture("cache.yaml"))
        .await
        .expect("failed to start gateway");

    // Request with Accept-Language: en
    let resp1 = gateway
        .request_builder(reqwest::Method::GET, "/cached-with-vary")
        .header("accept-language", "en")
        .send()
        .await
        .unwrap();
    assert_eq!(resp1.status(), 200);
    let x_cache1 = resp1
        .headers()
        .get("x-cache")
        .map(|v| v.to_str().unwrap().to_string());
    assert_eq!(x_cache1, Some("MISS".to_string()));

    // Same request should hit cache
    let resp2 = gateway
        .request_builder(reqwest::Method::GET, "/cached-with-vary")
        .header("accept-language", "en")
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), 200);
    let x_cache2 = resp2
        .headers()
        .get("x-cache")
        .map(|v| v.to_str().unwrap().to_string());
    assert_eq!(x_cache2, Some("HIT".to_string()));

    // Different Accept-Language should miss cache
    let resp3 = gateway
        .request_builder(reqwest::Method::GET, "/cached-with-vary")
        .header("accept-language", "fr")
        .send()
        .await
        .unwrap();
    assert_eq!(resp3.status(), 200);
    let x_cache3 = resp3
        .headers()
        .get("x-cache")
        .map(|v| v.to_str().unwrap().to_string());
    assert_eq!(x_cache3, Some("MISS".to_string()));
}

#[tokio::test]
async fn test_cache_post_not_cached() {
    let gateway = TestGateway::from_spec(&fixture("cache.yaml"))
        .await
        .expect("failed to start gateway");

    // POST requests should not be cached by default
    let resp1 = gateway.post("/post-not-cached", "{}").await.unwrap();
    assert_eq!(resp1.status(), 200);
    // POST shouldn't even have x-cache header since it's not cacheable
    let has_x_cache = resp1.headers().contains_key("x-cache");
    resp1.text().await.unwrap(); // consume body

    // Second POST should also not have cache header
    let resp2 = gateway.post("/post-not-cached", "{}").await.unwrap();
    assert_eq!(resp2.status(), 200);
    let has_x_cache2 = resp2.headers().contains_key("x-cache");

    // Neither should have x-cache since POSTs are not cached
    assert!(!has_x_cache, "POST should not be cached");
    assert!(!has_x_cache2, "POST should not be cached");
}

#[tokio::test]
async fn test_uncached_endpoint() {
    let gateway = TestGateway::from_spec(&fixture("cache.yaml"))
        .await
        .expect("failed to start gateway");

    // Endpoint without cache middleware
    let resp = gateway.get("/uncached").await.unwrap();
    assert_eq!(resp.status(), 200);
    // Should not have x-cache header
    assert!(!resp.headers().contains_key("x-cache"));

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["message"], "not cached");
}

/// A stored response is served only to requests that carry the same values for
/// the headers its `Vary` names.
#[tokio::test]
async fn a_response_varying_on_cookie_is_served_only_to_its_session() {
    let gateway = TestGateway::from_spec(&fixture("cache.yaml"))
        .await
        .expect("failed to start gateway");

    async fn x_cache(gateway: &TestGateway, cookie: Option<&str>) -> Option<String> {
        let mut req = gateway.request_builder(reqwest::Method::GET, "/cached-session-page");
        if let Some(cookie) = cookie {
            req = req.header("cookie", cookie);
        }
        let resp = req.send().await.unwrap();
        assert_eq!(resp.status(), 200);
        resp.headers()
            .get("x-cache")
            .map(|v| v.to_str().unwrap().to_string())
    }

    assert_eq!(
        x_cache(&gateway, Some("session=alice")).await.as_deref(),
        Some("MISS")
    );
    assert_eq!(
        x_cache(&gateway, Some("session=alice")).await.as_deref(),
        Some("HIT")
    );
    assert_eq!(
        x_cache(&gateway, Some("session=bob")).await.as_deref(),
        Some("MISS"),
        "alice's page was served to bob"
    );
    assert_ne!(
        x_cache(&gateway, None).await.as_deref(),
        Some("HIT"),
        "a session page was served to a client without a session"
    );
}

/// Behind `apikey-auth`, whose credential is not `Authorization`, each
/// consumer gets its own entries: a second consumer is never served the
/// first one's cached response.
#[tokio::test]
async fn each_consumer_gets_its_own_cached_responses() {
    let gateway = TestGateway::from_spec(&fixture("cache-consumers.yaml"))
        .await
        .expect("failed to start gateway");
    let get = |key: &'static str| {
        let request = gateway
            .request_builder(reqwest::Method::GET, "/profile")
            .header("X-API-Key", key);
        async move {
            let response = request.send().await.expect("request");
            let cache = response
                .headers()
                .get("x-cache")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            (response.text().await.unwrap_or_default(), cache)
        }
    };

    assert_eq!(
        get("alpha-key").await,
        (r#"{"consumer":"alpha"}"#.into(), "MISS".into())
    );
    assert_eq!(
        get("alpha-key").await,
        (r#"{"consumer":"alpha"}"#.into(), "HIT".into())
    );
    assert_eq!(
        get("beta-key").await,
        (r#"{"consumer":"beta"}"#.into(), "MISS".into())
    );
    assert_eq!(
        get("beta-key").await,
        (r#"{"consumer":"beta"}"#.into(), "HIT".into())
    );
}

/// A response cached for one Host is never served for another: the gateway
/// tells the upstream the Host as X-Forwarded-Host, and an upstream that builds
/// links from it would otherwise have its cached pages point elsewhere.
#[tokio::test]
async fn a_response_cached_for_one_host_is_not_served_for_another() {
    let gateway = TestGateway::from_spec(&fixture("cache.yaml"))
        .await
        .expect("failed to start gateway");
    let get = |host: &'static str| {
        let request = gateway
            .request_builder(reqwest::Method::GET, "/cached")
            .header("host", host);
        async move {
            let response = request.send().await.expect("request");
            response
                .headers()
                .get("x-cache")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string()
        }
    };

    assert_eq!(get("evil.example").await, "MISS");
    assert_eq!(
        get("api.example").await,
        "MISS",
        "served the entry stored for evil.example"
    );
    assert_eq!(get("api.example").await, "HIT");
    assert_eq!(
        get("API.example").await,
        "HIT",
        "a host differs from another only in case"
    );
}

/// A body is not part of the key: the response to a GET with one is not stored
/// for requests without it, and a stored response does not answer one.
#[tokio::test]
async fn a_get_with_a_body_neither_fills_nor_reads_the_cache() {
    let gateway = TestGateway::from_spec(&fixture("cache.yaml"))
        .await
        .expect("failed to start gateway");
    let get = |body: Option<&'static str>| {
        let mut request = gateway.request_builder(reqwest::Method::GET, "/cached");
        if let Some(body) = body {
            request = request.header("content-type", "text/plain").body(body);
        }
        async move {
            let response = request.send().await.expect("request");
            assert_eq!(response.status(), 200);
            response
                .headers()
                .get("x-cache")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string()
        }
    };

    assert_ne!(get(Some("poison=1")).await, "HIT");
    assert_eq!(
        get(None).await,
        "MISS",
        "served the response to a GET with a body"
    );
    assert_eq!(get(None).await, "HIT");
    assert_ne!(
        get(Some("x=1")).await,
        "HIT",
        "a stored response answered a GET with a body"
    );
}

/// A large response passes through the cache: one under the 8 MiB the cache
/// stores is stored and served whole, a larger one is served and not stored
/// (no `x-cache`, as for any response the cache does not store).
#[tokio::test]
async fn a_large_response_passes_through_the_cache() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const MIB: usize = 1024 * 1024;
    let upstream = MockServer::start().await;
    for (route, size) in [("/stored", 7 * MIB), ("/too-large", 10 * MIB)] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_raw(vec![b'x'; size], "text/plain"))
            .mount(&upstream)
            .await;
    }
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
            "plugins:\n  cache:\n    path: {}\n  http-upstream:\n    path: {}\n",
            root.join("plugins/cache/cache.wasm").display(),
            root.join("plugins/http-upstream/http-upstream.wasm")
                .display(),
        ),
    )
    .expect("manifest");
    let route = |route: &str| {
        format!(
            r#"  {route}:
    get:
      x-barbacane-middlewares:
        - name: cache
          config: {{ ttl: 60 }}
      x-barbacane-dispatch:
        name: http-upstream
        config: {{ url: "{}", path: "{route}" }}
      responses:
        "200": {{ description: OK }}
"#,
            upstream.uri()
        )
    };
    let spec = dir.path().join("api.yaml");
    std::fs::write(
        &spec,
        format!(
            "openapi: \"3.1.0\"\ninfo: {{ title: Large, version: \"1\" }}\npaths:\n{}{}",
            route("/stored"),
            route("/too-large")
        ),
    )
    .expect("spec");
    let gateway = TestGateway::from_spec(spec.to_str().unwrap())
        .await
        .expect("failed to start gateway");

    let stored = [Some("MISS"), Some("HIT")];
    let passed = [None, None];
    for (route, size, expectations) in [
        ("/stored", 7 * MIB, stored),
        ("/too-large", 10 * MIB, passed),
    ] {
        for expected in expectations {
            let resp = gateway.get(route).await.unwrap();
            let status = resp.status();
            assert_eq!(
                status,
                200,
                "{route} ({expected:?}): {}",
                gateway.log().text()
            );
            let cache = resp
                .headers()
                .get("x-cache")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            assert_eq!(resp.bytes().await.unwrap().len(), size, "{route}");
            assert_eq!(cache.as_deref(), expected, "{route}");
        }
    }
}
