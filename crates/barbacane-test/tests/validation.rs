//! Integration tests for request validation — required fields, formats, size limits.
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
async fn test_validation_missing_required_body() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // POST without body should fail (body is required)
    let resp = gateway.post("/users", "").await.unwrap();
    assert_eq!(resp.status(), 400);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "urn:barbacane:error:validation-failed");
}

#[tokio::test]
async fn test_validation_missing_required_field() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // POST with body missing required 'name' field
    let resp = gateway
        .post("/users", r#"{"email":"test@example.com"}"#)
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "urn:barbacane:error:validation-failed");
}

#[tokio::test]
async fn test_validation_valid_body() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // POST with valid body
    let resp = gateway
        .post(
            "/users",
            r#"{"name":"Test User","email":"test@example.com"}"#,
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
}

#[tokio::test]
async fn test_validation_missing_required_header() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // PUT without required X-Request-ID header
    let resp = gateway
        .put("/users/123", r#"{"name":"Updated"}"#)
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "urn:barbacane:error:validation-failed");
}

#[tokio::test]
async fn test_validation_with_required_header() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // PUT with required X-Request-ID header
    let resp = gateway
        .put_with_headers(
            "/users/123",
            r#"{"name":"Updated"}"#,
            &[("X-Request-ID", "abc-123")],
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_validation_unsupported_content_type() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // A media type the operation's `content` does not declare: 415.
    let resp = gateway
        .post_with_content_type("/users", r#"name=Test"#, "text/plain")
        .await
        .unwrap();
    assert_eq!(resp.status(), 415);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "urn:barbacane:error:unsupported-media-type");
    assert_eq!(body["status"], 415);
}

#[tokio::test]
async fn test_validation_no_validation_needed() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // GET /health has no validation requirements
    let resp = gateway.get("/health").await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_validation_optional_query_params() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // GET without optional query params - should work
    let resp = gateway.get("/users").await.unwrap();
    assert_eq!(resp.status(), 200);

    // GET with valid optional query params
    let resp = gateway.get("/users?page=1&limit=10").await.unwrap();
    assert_eq!(resp.status(), 200);
}

// ========================
// M2: Format Validation Tests
// ========================

#[tokio::test]
async fn test_format_validation_valid_email() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // Valid email format
    let resp = gateway
        .post("/users", r#"{"name":"Test","email":"user@example.com"}"#)
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
}

#[tokio::test]
async fn test_format_validation_invalid_email() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // Invalid email format
    let resp = gateway
        .post("/users", r#"{"name":"Test","email":"not-an-email"}"#)
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "urn:barbacane:error:validation-failed");
}

#[tokio::test]
async fn test_format_validation_valid_uuid() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // Valid UUID format
    let resp = gateway
        .get("/users/550e8400-e29b-41d4-a716-446655440000")
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_format_validation_invalid_uuid() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // Invalid UUID format (not a valid UUID)
    let resp = gateway.get("/users/not-a-uuid").await.unwrap();
    assert_eq!(resp.status(), 400);

    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "urn:barbacane:error:validation-failed");
}

/// Two templates naming the parameter at the same position differently: each
/// operation validates its own required parameter, so a valid request to the
/// second one is served.
#[tokio::test]
async fn test_routes_sharing_a_parameter_position_keep_their_own_names() {
    let gateway = TestGateway::from_spec(&fixture("param-names.yaml"))
        .await
        .expect("failed to start gateway");
    let uuid = "550e8400-e29b-41d4-a716-446655440000";

    let resp = gateway.get(&format!("/users/{uuid}")).await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["route"], "user");

    let resp = gateway.get(&format!("/users/{uuid}/orders")).await.unwrap();
    assert_eq!(
        resp.status(),
        200,
        "{}",
        resp.text().await.unwrap_or_default()
    );
    let body: serde_json::Value = gateway
        .get(&format!("/users/{uuid}/orders"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["route"], "orders");

    let resp = gateway.get("/users/not-a-uuid/orders").await.unwrap();
    assert_eq!(resp.status(), 400, "userId is still validated");
}

/// A request path that ends inside a longer static template matches the
/// parameter template at that position.
#[tokio::test]
async fn test_a_partial_static_path_matches_the_parameter_route() {
    let gateway = TestGateway::from_spec(&fixture("param-names.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway.get("/files/archive").await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["route"], "file");

    let body: serde_json::Value = gateway
        .get("/files/archive/latest")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["route"], "latest");
}

// ========================
// M2: Request Limits Tests
// ========================

#[tokio::test]
async fn test_limits_body_size_within_limit() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");

    // Small body should succeed
    let resp = gateway
        .post("/users", r#"{"name":"Test","email":"test@example.com"}"#)
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
}

/// The status line of the response to `head` followed by `body`, sent over a
/// raw connection: writes stop at the first error, as a server that answered
/// early may close the connection while the body is still being sent.
async fn raw_status(port: u16, head: &str, body: Vec<Vec<u8>>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    stream.write_all(head.as_bytes()).await.expect("headers");
    for chunk in body {
        if stream.write_all(&chunk).await.is_err() {
            break;
        }
    }
    let mut response = Vec::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        stream.read_to_end(&mut response),
    )
    .await;
    String::from_utf8_lossy(&response)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// A body declared larger than the limit is answered 413 from its headers.
#[tokio::test]
async fn test_limits_body_size_exceeds_limit() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");
    let head = format!(
        "POST /users HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        1024 * 1024 + 1
    );
    let status = raw_status(gateway.port(), &head, vec![]).await;
    assert!(status.starts_with("HTTP/1.1 413"), "{status}");
}

/// A chunked body, which declares no length, is cut at the limit and
/// answered 413 too.
#[tokio::test]
async fn a_chunked_body_over_the_limit_is_refused() {
    let gateway = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");
    let head = "POST /users HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    let chunk = vec![b'x'; 64 * 1024];
    let mut body: Vec<Vec<u8>> = (0..18)
        .map(|_| {
            [
                format!("{:x}\r\n", chunk.len()).into_bytes(),
                chunk.clone(),
                b"\r\n".to_vec(),
            ]
            .concat()
        })
        .collect();
    body.push(b"0\r\n\r\n".to_vec());
    let status = raw_status(gateway.port(), head, body).await;
    assert!(status.starts_with("HTTP/1.1 413"), "{status}");
}

/// Values are checked as the types their schemas name: a query parameter as
/// an integer, cookies (an HTTP/2 client may send them in several fields), and
/// the fields of a form body.
#[tokio::test]
async fn test_typed_parameters_cookies_and_form_fields_are_validated() {
    let gateway = TestGateway::from_spec(&fixture("typed-values.yaml"))
        .await
        .expect("failed to start gateway");
    let get = |query: &str, cookies: &[&str]| {
        let mut request = gateway.request_builder(reqwest::Method::GET, &format!("/items{query}"));
        for cookie in cookies {
            request = request.header("cookie", *cookie);
        }
        async move { request.send().await.unwrap().status().as_u16() }
    };

    assert_eq!(
        get("?limit=10", &["session=0123abcd", "theme=dark"]).await,
        200
    );
    assert_eq!(
        get("?limit=10", &["session=0123abcd; theme=dark"]).await,
        200
    );
    assert_eq!(
        get("?limit=ten", &["session=0123abcd; theme=dark"]).await,
        400
    );
    assert_eq!(
        get("?limit=101", &["session=0123abcd; theme=dark"]).await,
        400
    );
    assert_eq!(
        get("", &["session=0123abcd"]).await,
        400,
        "required cookie missing"
    );
    assert_eq!(get("", &["session=zzz; theme=dark"]).await, 400);

    let post = |body: &'static str| {
        let request = gateway
            .request_builder(reqwest::Method::POST, "/items")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body);
        async move { request.send().await.unwrap().status().as_u16() }
    };
    assert_eq!(post("name=Ada&age=36").await, 201);
    assert_eq!(post("name=Ada&age=old").await, 400);
    assert_eq!(post("name=Ada").await, 400);
}

#[tokio::test]
async fn test_parameters_are_read_in_their_style() {
    let gateway = TestGateway::from_spec(&fixture("typed-values.yaml"))
        .await
        .expect("failed to start gateway");
    let get = |path: &str, context: Option<&'static str>| {
        let mut request = gateway.request_builder(reqwest::Method::GET, path);
        if let Some(context) = context {
            request = request.header("x-context", context);
        }
        async move { request.send().await.unwrap().status().as_u16() }
    };

    let cases = [
        ("/reports/1,2", 200),
        ("/reports/1,x", 400),
        ("/reports/1,2,3,4", 400),
        ("/reports/1?filter[year]=2026&filter[draft]=true", 200),
        ("/reports/1?filter%5Byear%5D=2026", 200),
        ("/reports/1?filter[year]=soon", 400),
        ("/reports/1?filter[other]=1", 400),
        ("/reports/1?fields=title,year", 200),
        ("/reports/1?fields=title%2Cyear", 200),
        ("/reports/1?fields=title,body", 400),
        ("/reports/1?fields=title&fields=year", 400),
        ("/reports/1?tag=a&tag=b", 200),
        ("/reports/1?tag=a&tag=toolong", 400),
        // qs, PHP and Rack read these into `tag` and `fields`.
        ("/reports/1?tag=a&tag[]=toolong", 400),
        ("/reports/1?tag=a&tag%5B0%5D=toolong", 400),
        ("/reports/1?fields=title&fields[x]=body", 400),
        ("/files/a+b", 200),
        ("/files/a%2Bb", 200),
        ("/files/a%20b", 400),
    ];
    let mut wrong = Vec::new();
    for (path, expected) in cases {
        let status = get(path, None).await;
        if status != expected {
            wrong.push(format!("{path}: {status}, expected {expected}"));
        }
    }
    for (context, expected) in [(r#"{"tenant":"a"}"#, 200), ("{}", 400), ("tenant=a", 400)] {
        let status = get("/reports/1", Some(context)).await;
        if status != expected {
            wrong.push(format!(
                "X-Context {context}: {status}, expected {expected}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Without `--dev`, a validation failure names no field or reason; with it,
/// `errors` lists them.
#[tokio::test]
async fn a_production_gateway_answers_a_validation_failure_without_its_errors() {
    let invalid = r#"{"name": 42}"#;

    let dev = TestGateway::from_spec(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");
    let response = dev.post("/users", invalid).await.unwrap();
    assert_eq!(response.status(), 400);
    let body: serde_json::Value = response.json().await.unwrap();
    assert!(
        body["errors"].as_array().is_some_and(|e| !e.is_empty()),
        "dev mode lists the errors: {body}"
    );

    let production = TestGateway::from_spec_production(&fixture("validation.yaml"))
        .await
        .expect("failed to start gateway");
    let response = production.post("/users", invalid).await.unwrap();
    assert_eq!(response.status(), 400);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["type"], "urn:barbacane:error:validation-failed");
    assert!(body.get("errors").is_none(), "{body}");
}
