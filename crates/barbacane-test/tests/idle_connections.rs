//! A connection holds one of the gateway's slots until it closes. One that
//! sends nothing, or keeps itself open between requests, is closed after the
//! keep-alive timeout, so a client cannot hold every slot by never asking for
//! anything.

use std::time::Duration;

use barbacane_test::TestGateway;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn create_spec() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp_dir = tempfile::TempDir::new().expect("failed to create temp dir");
    let mock = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins/mock/mock.wasm");
    std::fs::write(
        temp_dir.path().join("barbacane.yaml"),
        format!("plugins:\n  mock:\n    path: {}\n", mock.display()),
    )
    .expect("failed to write manifest file");
    let spec_path = temp_dir.path().join("items.yaml");
    std::fs::write(
        &spec_path,
        r#"openapi: "3.1.0"
info:
  title: Idle Connections Test API
  version: "1.0.0"
paths:
  /items:
    get:
      operationId: listItems
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '[]'
      responses:
        "200":
          description: OK
"#,
    )
    .expect("failed to write spec file");
    (temp_dir, spec_path)
}

async fn gateway() -> (tempfile::TempDir, TestGateway) {
    let (temp_dir, spec_path) = create_spec();
    let gateway = TestGateway::from_spec_with_args(
        spec_path.to_str().unwrap(),
        &["--keepalive-timeout", "1"],
    )
    .await
    .expect("failed to start gateway");
    (temp_dir, gateway)
}

/// Whether the gateway closes `socket` within `within`, reading and
/// discarding whatever it sends meanwhile.
async fn closed_within(socket: &mut TcpStream, within: Duration) -> bool {
    tokio::time::timeout(within, async {
        let mut buf = [0u8; 4096];
        loop {
            match socket.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    })
    .await
    .is_ok()
}

#[tokio::test]
async fn a_connection_that_sends_nothing_is_closed() {
    let (_temp_dir, gateway) = gateway().await;
    let mut socket = TcpStream::connect(("127.0.0.1", gateway.port()))
        .await
        .expect("connect");
    assert!(
        closed_within(&mut socket, Duration::from_secs(5)).await,
        "a connection that sent nothing was still open after five seconds"
    );
}

#[tokio::test]
async fn an_http1_connection_idle_after_a_request_is_closed() {
    let (_temp_dir, gateway) = gateway().await;
    let mut socket = TcpStream::connect(("127.0.0.1", gateway.port()))
        .await
        .expect("connect");
    socket
        .write_all(b"GET /items HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .expect("send a request");
    let mut head = [0u8; 12];
    socket
        .read_exact(&mut head)
        .await
        .expect("read the status line");
    assert_eq!(&head, b"HTTP/1.1 200");
    assert!(
        closed_within(&mut socket, Duration::from_secs(5)).await,
        "an idle keep-alive connection was still open after five seconds"
    );
}

/// An HTTP/2 connection that answers the gateway's settings and pings, and
/// sends no request.
#[tokio::test]
async fn an_http2_connection_without_requests_is_closed() {
    let (_temp_dir, gateway) = gateway().await;
    let mut socket = TcpStream::connect(("127.0.0.1", gateway.port()))
        .await
        .expect("connect");
    // Connection preface and an empty SETTINGS frame (RFC 9113 3.4).
    socket
        .write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\x00\x00\x00\x04\x00\x00\x00\x00\x00")
        .await
        .expect("send the preface");

    let goaway = tokio::time::timeout(Duration::from_secs(5), async {
        let mut header = [0u8; 9];
        loop {
            if socket.read_exact(&mut header).await.is_err() {
                return true;
            }
            let length =
                usize::from(header[0]) << 16 | usize::from(header[1]) << 8 | usize::from(header[2]);
            let (kind, flags) = (header[3], header[4]);
            let mut payload = vec![0u8; length];
            if socket.read_exact(&mut payload).await.is_err() {
                return true;
            }
            match kind {
                // SETTINGS without ACK: acknowledge it.
                0x4 if flags & 0x1 == 0 => {
                    let ack = b"\x00\x00\x00\x04\x01\x00\x00\x00\x00";
                    if socket.write_all(ack).await.is_err() {
                        return true;
                    }
                }
                // PING without ACK: answer it with the same payload.
                0x6 if flags & 0x1 == 0 => {
                    let mut pong = vec![0x00, 0x00, 0x08, 0x06, 0x01, 0x00, 0x00, 0x00, 0x00];
                    pong.extend_from_slice(&payload);
                    if socket.write_all(&pong).await.is_err() {
                        return true;
                    }
                }
                0x7 => return true,
                _ => {}
            }
        }
    })
    .await;
    assert!(
        goaway.is_ok(),
        "an HTTP/2 connection with no request was still open after five seconds"
    );
}
