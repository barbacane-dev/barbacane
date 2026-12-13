//! WebSocket client for the `host_ws_upgrade` host function (ADR-0026).
//!
//! Connects to an upstream WebSocket endpoint and returns the established
//! stream for the data plane to relay frames bidirectionally.

use std::collections::BTreeMap;
use std::time::Duration;

use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// The upstream WebSocket stream type after a successful connection.
pub type UpstreamWsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Request parameters for `host_ws_upgrade`.
#[derive(Debug, serde::Deserialize)]
pub struct WsUpgradeRequest {
    pub url: String,
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

fn default_connect_timeout_ms() -> u64 {
    5000
}

/// Longest connect timeout a plugin may choose.
const MAX_CONNECT_TIMEOUT_MS: u64 = 30_000;

/// A WebSocket configuration that refuses a message or a frame over
/// `max_message_size` bytes; tungstenite's defaults admit 64 MiB and 16 MiB.
pub fn message_limits(max_message_size: usize) -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(max_message_size))
        .max_frame_size(Some(max_message_size))
}

/// The connect timeout a request runs with: the one it asks for, never past
/// [`MAX_CONNECT_TIMEOUT_MS`].
fn connect_timeout(requested_ms: u64) -> Duration {
    Duration::from_millis(requested_ms.min(MAX_CONNECT_TIMEOUT_MS))
}

/// An upstream WebSocket, and the subprotocol its handshake chose.
#[derive(Debug)]
pub struct UpstreamWs {
    pub stream: UpstreamWsStream,
    /// The upstream's `Sec-WebSocket-Protocol` answer, which the client's 101
    /// repeats.
    pub protocol: Option<String>,
}

/// Connect to an upstream WebSocket endpoint.
///
/// Returns the established WebSocket on success, or an error string on
/// failure (to be stored in `last_http_result` for the plugin to read).
/// A `ws://` URL is refused unless `allow_plaintext` is set
/// (`--allow-plaintext-upstream`), as `http://` is for HTTP upstreams.
///
/// The upstream's messages and frames are limited to `max_message_size`
/// bytes, as the client's are.
pub async fn connect_upstream(
    req: WsUpgradeRequest,
    allow_internal_egress: bool,
    allow_plaintext: bool,
    max_message_size: usize,
) -> Result<UpstreamWs, String> {
    // SSRF guard: resolve the upstream host and refuse internal / loopback /
    // link-local / cloud-metadata targets unless egress is explicitly allowed.
    // We resolve ONCE here and pin the connection to a vetted address below,
    // rather than letting tokio-tungstenite resolve again at connect time — that
    // second resolution is the DNS-rebinding TOCTOU window the HTTP client closes
    // via its custom resolver, and which this mirrors for ws:// / wss://.
    let parsed = reqwest::Url::parse(&req.url)
        .map_err(|e| format!("invalid WebSocket URL '{}': {}", req.url, e))?;
    match parsed.scheme() {
        "wss" => {}
        "ws" if allow_plaintext => {}
        "ws" => {
            return Err(format!(
            "plaintext WebSocket upstream '{}' refused; use wss:// or --allow-plaintext-upstream",
            req.url
        ))
        }
        other => return Err(format!("'{other}' is not a WebSocket scheme")),
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| format!("WebSocket URL '{}' has no host", req.url))?;
    let port = parsed.port_or_known_default().unwrap_or(0);
    let host = host.to_string();

    // Build the request with custom headers. The request carries the original
    // host, so TLS SNI and the Host header stay correct even though we connect
    // to a pinned IP.
    let mut ws_request = req
        .url
        .as_str()
        .into_client_request()
        .map_err(|e| format!("invalid WebSocket URL '{}': {}", req.url, e))?;

    // The handshake's Host, framing and upgrade headers are the client
    // library's; a plugin's copy of the client's would override the URL's host.
    // No extension is offered either: the relay passes frames as they are,
    // so a compressed one (permessage-deflate) would break it.
    for (key, value) in &req.headers {
        if crate::http_client::is_forbidden_outbound_header(key)
            || key.eq_ignore_ascii_case("sec-websocket-extensions")
        {
            continue;
        }
        if let Ok(header_value) = HeaderValue::from_str(value) {
            if let Ok(header_name) =
                tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(key.as_bytes())
            {
                ws_request.headers_mut().insert(header_name, header_value);
            }
        }
    }

    let timeout = connect_timeout(req.connect_timeout_ms);
    let connect_future = async move {
        // Resolve within the connect timeout, connect the TCP socket to a
        // vetted address, then run the WebSocket/TLS handshake over that
        // pinned stream.
        let addrs = crate::http_client::resolve_permitted_addrs(&host, port, allow_internal_egress)
            .await
            .map_err(|e| match e {
                crate::http_client::HostGuardError::Blocked(h) => format!(
                    "WebSocket target '{h}' is an internal address; set \
                     BARBACANE_ALLOW_INTERNAL_EGRESS to allow"
                ),
                crate::http_client::HostGuardError::Resolve(m) => {
                    format!("WebSocket target resolution failed: {m}")
                }
            })?;
        let tcp = crate::http_client::connect_pinned_tcp(&addrs)
            .await
            .map_err(|e| format!("WebSocket connection failed: {e}"))?;

        tokio_tungstenite::client_async_tls_with_config(
            ws_request,
            tcp,
            Some(message_limits(max_message_size)),
            None,
        )
        .await
        .map(|(stream, response)| UpstreamWs {
            stream,
            protocol: response
                .headers()
                .get("sec-websocket-protocol")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
        })
        .map_err(|e| format!("WebSocket connection failed: {}", e))
    };

    match tokio::time::timeout(timeout, connect_future).await {
        Ok(result) => result,
        Err(_) => Err(format!(
            "WebSocket connection timed out after {}ms",
            timeout.as_millis()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The upstream's chosen subprotocol comes back for the client's 101, and
    /// no extension is offered upstream: the relay passes frames as they are,
    /// so a compressed one (permessage-deflate) would break it.
    #[tokio::test]
    // The handshake callback's signature is tungstenite's `Callback`.
    #[allow(clippy::result_large_err)]
    async fn the_subprotocol_comes_back_and_no_extension_is_offered() {
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let _ws =
                tokio_tungstenite::accept_hdr_async(tcp, |req: &Request, mut resp: Response| {
                    let _ = seen_tx.send(req.headers().contains_key("sec-websocket-extensions"));
                    resp.headers_mut()
                        .insert("sec-websocket-protocol", "chat".parse().unwrap());
                    Ok(resp)
                })
                .await;
            std::future::pending::<()>().await;
        });

        let mut headers = BTreeMap::new();
        headers.insert(
            "sec-websocket-protocol".to_string(),
            "chat, superchat".to_string(),
        );
        headers.insert(
            "sec-websocket-extensions".to_string(),
            "permessage-deflate; client_max_window_bits".to_string(),
        );
        let req = WsUpgradeRequest {
            url: format!("ws://127.0.0.1:{port}/ws"),
            connect_timeout_ms: 2000,
            headers,
        };
        let upstream = connect_upstream(req, true, true, 1 << 20)
            .await
            .expect("connects");
        assert_eq!(upstream.protocol.as_deref(), Some("chat"));
        assert!(!seen_rx.await.unwrap(), "no extension was offered upstream");
    }

    #[tokio::test]
    async fn connect_upstream_blocks_internal_target_when_egress_disallowed() {
        let req = WsUpgradeRequest {
            url: "ws://127.0.0.1:9/".to_string(),
            connect_timeout_ms: 1000,
            headers: BTreeMap::new(),
        };
        // Egress disallowed: the SSRF guard must reject the loopback target
        // before any connection attempt.
        let err = connect_upstream(req, false, true, 1 << 20)
            .await
            .expect_err("loopback must be blocked when egress is disallowed");
        assert!(
            err.contains("internal address"),
            "expected SSRF block, got: {err}"
        );
    }
}

#[cfg(test)]
mod upstream_tests {
    use super::*;

    #[tokio::test]
    async fn a_plaintext_upstream_needs_the_plaintext_flag() {
        let req = WsUpgradeRequest {
            url: "ws://chat.example/ws".to_string(),
            connect_timeout_ms: 1000,
            headers: BTreeMap::new(),
        };
        let err = connect_upstream(req, true, false, 1 << 20)
            .await
            .expect_err("ws:// without the flag");
        assert!(err.contains("--allow-plaintext-upstream"), "{err}");
    }

    /// The handshake names the URL's host, whatever `Host` the plugin passes.
    #[tokio::test]
    async fn the_handshake_names_the_upstream_host() {
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("address").port();
        let received = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = vec![0u8; 4096];
            let n = socket.read(&mut request).await.expect("read");
            String::from_utf8_lossy(&request[..n]).to_ascii_lowercase()
        });

        let mut headers = BTreeMap::new();
        headers.insert("host".to_string(), "evil.example".to_string());
        headers.insert("x-trace".to_string(), "kept".to_string());
        let req = WsUpgradeRequest {
            url: format!("ws://127.0.0.1:{port}/ws"),
            connect_timeout_ms: 1000,
            headers,
        };
        let _ = connect_upstream(req, true, true, 1 << 20).await;

        let request = received.await.expect("handshake read");
        assert!(
            request.contains(&format!("host: 127.0.0.1:{port}\r\n")),
            "{request}"
        );
        assert!(!request.contains("evil.example"), "{request}");
        assert!(request.contains("x-trace: kept\r\n"), "{request}");
    }
}

#[cfg(test)]
mod connect_timeout_tests {
    use super::*;

    #[test]
    fn a_connect_timeout_past_the_cap_is_cut_to_the_cap() {
        assert_eq!(connect_timeout(5_000), Duration::from_millis(5_000));
        assert_eq!(
            connect_timeout(u64::MAX),
            Duration::from_millis(MAX_CONNECT_TIMEOUT_MS)
        );
    }
}
