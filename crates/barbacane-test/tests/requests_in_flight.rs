//! `--max-requests-in-flight` bounds the requests the gateway handles at once,
//! across connections and HTTP/2 streams: a request past it is answered 503
//! at once instead of waiting behind the others.

use std::time::{Duration, Instant};

use barbacane_test::TestGateway;
use futures_util::StreamExt;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// How long the upstream holds each request.
const UPSTREAM_DELAY: Duration = Duration::from_secs(3);

fn create_spec(upstream: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let temp_dir = tempfile::TempDir::new().expect("temp dir");
    let http_upstream = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/http-upstream/http-upstream.wasm");
    std::fs::write(
        temp_dir.path().join("barbacane.yaml"),
        format!(
            "plugins:\n  http-upstream:\n    path: {}\n",
            http_upstream.display()
        ),
    )
    .expect("write manifest");
    let spec_path = temp_dir.path().join("slow.yaml");
    std::fs::write(
        &spec_path,
        format!(
            r#"openapi: "3.1.0"
info:
  title: Slow upstream
  version: "1.0.0"
paths:
  /slow:
    get:
      operationId: slow
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "{upstream}"
          timeout: 10.0
      responses:
        "200":
          description: OK
  /upload:
    post:
      operationId: upload
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "{upstream}"
          timeout: 10.0
      responses:
        "200":
          description: OK
"#
        ),
    )
    .expect("write spec");
    (temp_dir, spec_path)
}

/// Two requests held by the upstream fill a cap of two on one HTTP/2
/// connection; a third stream on it is answered 503 without waiting, and the
/// cap admits requests again once they end.
#[tokio::test]
async fn a_request_past_the_cap_is_answered_503_at_once() {
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(UPSTREAM_DELAY))
        .mount(&upstream)
        .await;
    let (_temp, spec) = create_spec(&upstream.uri());
    let gateway = TestGateway::from_spec_with_args(
        spec.to_str().expect("path"),
        &["--max-requests-in-flight", "2"],
    )
    .await
    .expect("gateway");

    let client = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .expect("client");
    let url = format!("{}/slow", gateway.base_url());
    let held: Vec<_> = (0..2)
        .map(|_| tokio::spawn(client.get(&url).send()))
        .collect();
    let reached = tokio::time::timeout(Duration::from_secs(5), async {
        while upstream.received_requests().await.unwrap_or_default().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        reached.is_ok(),
        "the two requests never reached the upstream"
    );

    let started = Instant::now();
    let refused = client.get(&url).send().await.expect("third request");
    assert_eq!(refused.status(), 503);
    assert!(
        started.elapsed() < UPSTREAM_DELAY / 2,
        "the refusal waited {:?}",
        started.elapsed()
    );
    assert_eq!(
        refused.headers().get("retry-after").map(|v| v.as_bytes()),
        Some(&b"1"[..])
    );
    let problem: serde_json::Value = refused.json().await.expect("problem");
    assert_eq!(problem["type"], "urn:barbacane:error:overloaded");

    for request in held {
        let response = request.await.expect("task").expect("held request");
        assert_eq!(response.status(), 200);
    }
    assert_eq!(
        gateway
            .metric("barbacane_requests_shed_total")
            .await
            .expect("metrics"),
        Some(1.0)
    );
    let admitted = client.get(&url).send().await.expect("request after");
    assert_eq!(admitted.status(), 200);
}

/// A request whose client goes away keeps its place under the cap until its
/// dispatch ends: resetting streams cannot run more dispatches than the cap.
#[tokio::test]
async fn an_abandoned_request_keeps_its_place_until_its_dispatch_ends() {
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(UPSTREAM_DELAY))
        .mount(&upstream)
        .await;
    let (_temp, spec) = create_spec(&upstream.uri());
    let gateway = TestGateway::from_spec_with_args(
        spec.to_str().expect("path"),
        &["--max-requests-in-flight", "2"],
    )
    .await
    .expect("gateway");

    let client = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .expect("client");
    let url = format!("{}/slow", gateway.base_url());
    let held: Vec<_> = (0..2)
        .map(|_| tokio::spawn(client.get(&url).send()))
        .collect();
    let reached = tokio::time::timeout(Duration::from_secs(5), async {
        while upstream.received_requests().await.unwrap_or_default().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        reached.is_ok(),
        "the two requests never reached the upstream"
    );
    // Dropping the requests resets their streams; their dispatches still run.
    for request in held {
        request.abort();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;

    let refused = client.get(&url).send().await.expect("third request");
    assert_eq!(
        refused.status(),
        503,
        "an abandoned request gave up its place while its dispatch ran"
    );
    assert_eq!(
        upstream.received_requests().await.unwrap_or_default().len(),
        2
    );
}

/// A request takes its place under the cap once its body is read: bodies a
/// client never finishes hold none, so other requests are still served.
#[tokio::test]
async fn unfinished_bodies_do_not_hold_the_cap() {
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&upstream)
        .await;
    let (_temp, spec) = create_spec(&upstream.uri());
    let gateway = TestGateway::from_spec_with_args(
        spec.to_str().expect("path"),
        &["--max-requests-in-flight", "2"],
    )
    .await
    .expect("gateway");

    let client = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .expect("client");
    // Three uploads whose bodies send one chunk and never end.
    let held: Vec<_> = (0..3)
        .map(|_| {
            let unfinished =
                futures_util::stream::once(async { Ok::<_, std::io::Error>(b"partial".to_vec()) })
                    .chain(futures_util::stream::pending());
            tokio::spawn(
                client
                    .post(format!("{}/upload", gateway.base_url()))
                    .body(reqwest::Body::wrap_stream(unfinished))
                    .send(),
            )
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(500)).await;

    let started = Instant::now();
    let served = client
        .get(format!("{}/slow", gateway.base_url()))
        .send()
        .await
        .expect("a request beside the unfinished uploads");
    assert_eq!(served.status(), 200, "after {:?}", started.elapsed());
    for upload in held {
        upload.abort();
    }
}
