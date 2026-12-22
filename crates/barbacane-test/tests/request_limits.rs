//! `--max-headers` and `--max-header-size` are the limits a request meets on
//! HTTP/1.1 and HTTP/2 alike, and a request over either is answered 431. A URI
//! longer than `--max-uri-length` is answered 414 (`uri-too-long`).

use barbacane_test::TestGateway;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

fn fixture(name: &str) -> String {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

/// `count` headers named `x-h-<n>`.
fn many_headers(count: usize) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for n in 0..count {
        headers.insert(
            HeaderName::try_from(format!("x-h-{n}")).unwrap(),
            HeaderValue::from_static("v"),
        );
    }
    headers
}

/// One header `x-big` of `size` bytes.
fn big_header(size: usize) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-big", HeaderValue::try_from("a".repeat(size)).unwrap());
    headers
}

fn http1() -> reqwest::Client {
    reqwest::Client::builder().http1_only().build().unwrap()
}

/// HTTP/2 over cleartext, without the upgrade dance (prior knowledge).
fn http2() -> reqwest::Client {
    reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .unwrap()
}

/// The status and problem type the gateway answers `headers` with.
async fn send(
    client: &reqwest::Client,
    gateway: &TestGateway,
    headers: HeaderMap,
) -> (u16, Option<String>) {
    let resp = client
        .get(format!("{}/health", gateway.base_url()))
        .headers(headers)
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let problem_type = resp
        .json::<serde_json::Value>()
        .await
        .ok()
        .and_then(|body| body["type"].as_str().map(str::to_string));
    (status, problem_type)
}

#[tokio::test]
async fn more_headers_than_the_limit_answer_431() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");

    // HTTP/1.1: hyper refuses the request while parsing it, without a body.
    let (status, _) = send(&http1(), &gateway, many_headers(150)).await;
    assert_eq!(status, 431);

    // HTTP/2: the gateway counts them.
    let (status, problem) = send(&http2(), &gateway, many_headers(150)).await;
    assert_eq!(status, 431);
    assert_eq!(
        problem.as_deref(),
        Some("urn:barbacane:error:header-fields-too-large")
    );
}

#[tokio::test]
async fn max_headers_above_100_admits_more_headers() {
    let gateway =
        TestGateway::from_spec_with_args(&fixture("minimal.yaml"), &["--max-headers", "200"])
            .await
            .expect("failed to start gateway");

    for (name, client) in [("HTTP/1.1", http1()), ("HTTP/2", http2())] {
        let (status, _) = send(&client, &gateway, many_headers(150)).await;
        assert_eq!(status, 200, "{name}");
        let (status, _) = send(&client, &gateway, many_headers(250)).await;
        assert_eq!(status, 431, "{name}");
    }
}

#[tokio::test]
async fn a_header_larger_than_the_limit_answers_431() {
    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");

    for (name, client) in [("HTTP/1.1", http1()), ("HTTP/2", http2())] {
        let (status, problem) = send(&client, &gateway, big_header(9000)).await;
        assert_eq!(status, 431, "{name}");
        assert_eq!(
            problem.as_deref(),
            Some("urn:barbacane:error:header-fields-too-large"),
            "{name}"
        );
    }
}

/// HTTP/2's header list makes room for the largest header `--max-header-size`
/// admits.
#[tokio::test]
async fn max_header_size_applies_to_http2() {
    let gateway =
        TestGateway::from_spec_with_args(&fixture("minimal.yaml"), &["--max-header-size", "32768"])
            .await
            .expect("failed to start gateway");

    let clients = [("HTTP/1.1", http1()), ("HTTP/2", http2())];
    for (name, client) in &clients {
        let (status, _) = send(client, &gateway, big_header(24 * 1024)).await;
        assert_eq!(status, 200, "{name}");
    }
    for (name, client) in &clients {
        let (status, problem) = send(client, &gateway, big_header(40 * 1024)).await;
        assert_eq!(status, 431, "{name}");
        assert_eq!(
            problem.as_deref(),
            Some("urn:barbacane:error:header-fields-too-large"),
            "{name}"
        );
    }
}

/// The status of `GET {path}` sent by `client`, and the problem's text.
async fn get(client: &reqwest::Client, gateway: &TestGateway, path: &str) -> (u16, String) {
    let resp = client
        .get(format!("{}{path}", gateway.base_url()))
        .send()
        .await
        .unwrap();
    (resp.status().as_u16(), resp.text().await.unwrap())
}

#[tokio::test]
async fn a_uri_longer_than_the_limit_answers_414() {
    let gateway =
        TestGateway::from_spec_with_args(&fixture("minimal.yaml"), &["--max-uri-length", "64"])
            .await
            .expect("failed to start gateway");
    // The limit counts the path and query, on HTTP/2 as on HTTP/1.1.
    let within = format!("/health?{}", "a".repeat(64 - "/health?".len()));
    for (name, client) in [("HTTP/1.1", http1()), ("HTTP/2", http2())] {
        assert_eq!(get(&client, &gateway, &within).await.0, 200, "{name}");
        let (status, problem) = get(&client, &gateway, &format!("{within}b")).await;
        assert_eq!(status, 414, "{name}: {problem}");
        assert!(problem.contains("URI too long"), "{name}: {problem}");
        assert!(
            problem.contains("urn:barbacane:error:uri-too-long"),
            "{name}: {problem}"
        );
    }

    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");
    let within = format!("/health?{}", "a".repeat(8192 - "/health?".len()));
    assert_eq!(
        get(&http1(), &gateway, &within).await.0,
        200,
        "8192 is the default"
    );
    assert_eq!(get(&http1(), &gateway, &format!("{within}b")).await.0, 414);
}

/// A request framed by both `Content-Length` and `Transfer-Encoding` is read
/// by `Transfer-Encoding`, and its connection closes after the response (RFC
/// 9112 §6.1): a proxy in front that went by `Content-Length` would otherwise
/// have the gateway read the rest as a request of its own. Either header may
/// come first.
#[tokio::test]
async fn test_a_request_framed_both_ways_closes_its_connection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let gateway = TestGateway::from_spec(&fixture("minimal.yaml"))
        .await
        .expect("failed to start gateway");
    let follow = "GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n";
    for framing in [
        "Content-Length: 5\r\nTransfer-Encoding: chunked",
        "Transfer-Encoding: chunked\r\nContent-Length: 5",
    ] {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", gateway.port()))
            .await
            .expect("connect");
        let request = format!(
            "GET /health HTTP/1.1\r\nHost: localhost\r\n{framing}\r\n\r\n0\r\n\r\n{follow}"
        );
        stream.write_all(request.as_bytes()).await.expect("write");
        let mut response = Vec::new();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stream.read_to_end(&mut response),
        )
        .await;
        let text = String::from_utf8_lossy(&response);
        assert_eq!(
            text.matches("HTTP/1.1 ").count(),
            1,
            "{framing:?}: the connection answered more than one request: {text}"
        );
    }
}
