//! The plugin HTTP client ignores proxy environment variables: through a
//! proxy, the connect-time address guard would vet only the proxy's address,
//! and a target's DNS could again point at an internal one.
//!
//! This binary holds one test, so setting the environment races nothing.

use std::collections::HashMap;
use std::net::TcpListener;
use std::time::Duration;

use barbacane_wasm::{HttpClient, HttpClientConfig, HttpRequest};

#[tokio::test]
async fn a_plugin_call_ignores_proxy_environment_variables() {
    let proxy = TcpListener::bind("127.0.0.1:0").expect("listener");
    proxy.set_nonblocking(true).expect("non-blocking");
    let proxy_url = format!("http://{}", proxy.local_addr().expect("address"));
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        std::env::set_var(name, &proxy_url);
    }
    std::env::remove_var("NO_PROXY");
    std::env::remove_var("no_proxy");

    let client = HttpClient::new(HttpClientConfig {
        connect_timeout: Duration::from_millis(500),
        ..Default::default()
    })
    .expect("client");
    // A documentation address (RFC 5737) the guard admits and nothing routes,
    // over HTTPS, since the client refuses plaintext before connecting.
    let _ = client
        .call(HttpRequest {
            method: "GET".to_string(),
            url: "https://203.0.113.10/".to_string(),
            headers: HashMap::new(),
            body: None,
            timeout: Some(Duration::from_secs(1)),
        })
        .await;

    assert!(
        proxy.accept().is_err(),
        "the plugin call went through the proxy named in the environment"
    );
}
