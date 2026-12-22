//! `barbacane dev`: it serves the project's specs, reloads on a change, and
//! keeps serving the previous version when a change does not compile.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use barbacane_test::gateway::{LoggedChild, LISTEN_ANY_PORT, STARTUP_TIMEOUT};

/// A spec whose `GET /hello` answers `{"version": "<version>"}`.
fn hello_spec(version: &str) -> String {
    format!(
        r#"openapi: "3.1.0"
info: {{ title: Dev, version: "1.0.0" }}
paths:
  /hello:
    get:
      operationId: hello
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"version":"{version}"}}'
      responses:
        "200": {{ description: ok }}
"#
    )
}

/// The `version` `GET /hello` answers with.
async fn version(base: &str) -> String {
    let body: serde_json::Value = reqwest::get(format!("{base}/hello"))
        .await
        .expect("request")
        .json()
        .await
        .expect("json");
    body["version"].as_str().unwrap_or_default().to_string()
}

#[tokio::test]
async fn dev_reloads_a_changed_spec_and_keeps_the_last_one_that_compiles() {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let mock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/mock/mock.wasm");
    std::fs::write(
        dir.path().join("barbacane.yaml"),
        format!(
            "specs: ./specs/\nplugins:\n  mock:\n    path: {}\n",
            mock.display()
        ),
    )
    .expect("manifest");
    let specs = dir.path().join("specs");
    std::fs::create_dir(&specs).expect("specs dir");
    let spec = specs.join("api.yaml");
    std::fs::write(&spec, hello_spec("v1")).expect("spec");

    let mut cmd = Command::new(barbacane_test::find_workspace_binary("barbacane").expect("built"));
    cmd.arg("dev")
        .arg("--manifest")
        .arg(dir.path().join("barbacane.yaml"))
        .args([
            "--listen",
            LISTEN_ANY_PORT,
            "--admin-bind",
            "off",
            "--debounce-ms",
            "50",
        ]);
    let mut process = LoggedChild::spawn(&mut cmd).expect("spawn barbacane dev");
    let port = process
        .announced_port("barbacane dev: listening on", STARTUP_TIMEOUT)
        .unwrap_or_else(|| panic!("dev did not start:\n{}", process.log().text()));
    let base = format!("http://127.0.0.1:{port}");
    assert_eq!(version(&base).await, "v1");

    std::fs::write(&spec, hello_spec("v2")).expect("spec");
    assert!(
        process.log().wait_for("reloaded", Duration::from_secs(15)),
        "{}",
        process.log().text()
    );
    assert_eq!(version(&base).await, "v2");

    std::fs::write(&spec, "openapi: 3.1.0\npaths: {").expect("spec");
    assert!(
        process
            .log()
            .wait_for("serving previous version", Duration::from_secs(15)),
        "{}",
        process.log().text()
    );
    assert_eq!(version(&base).await, "v2", "the last version that compiled");
    process.kill_and_reap();
}

/// `dev` prints the compiler's warnings, at start and on each reload, as
/// `compile` does.
#[tokio::test]
async fn dev_prints_the_compile_warnings() {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let mock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/mock/mock.wasm");
    std::fs::write(
        dir.path().join("barbacane.yaml"),
        format!(
            "specs: ./specs/\nplugins:\n  mock:\n    path: {}\n",
            mock.display()
        ),
    )
    .expect("manifest");
    let specs = dir.path().join("specs");
    std::fs::create_dir(&specs).expect("specs dir");
    let spec = specs.join("api.yaml");
    // E1073: a body schema for a content type the gateway does not validate.
    let text_body = hello_spec("v1").replace(
        "      responses:",
        "      requestBody:\n        content:\n          text/plain:\n            schema: { type: string }\n      responses:",
    );
    std::fs::write(&spec, text_body).expect("spec");

    let mut cmd = Command::new(barbacane_test::find_workspace_binary("barbacane").expect("built"));
    cmd.arg("dev")
        .arg("--manifest")
        .arg(dir.path().join("barbacane.yaml"))
        .args([
            "--listen",
            LISTEN_ANY_PORT,
            "--admin-bind",
            "off",
            "--debounce-ms",
            "50",
        ]);
    let mut process = LoggedChild::spawn(&mut cmd).expect("spawn barbacane dev");
    process
        .announced_port("barbacane dev: listening on", STARTUP_TIMEOUT)
        .unwrap_or_else(|| panic!("dev did not start:\n{}", process.log().text()));
    assert!(
        process.log().text().contains("warning[E1073]"),
        "{}",
        process.log().text()
    );

    // E1033: a credential required and no authentication middleware.
    let secured = hello_spec("v2").replace(
        "      responses:",
        "      security:\n        - bearer: []\n      responses:",
    )
        + "components:\n  securitySchemes:\n    bearer: { type: http, scheme: bearer }\n";
    std::fs::write(&spec, secured).expect("spec");
    assert!(
        process
            .log()
            .wait_for("warning[E1033]", Duration::from_secs(15)),
        "{}",
        process.log().text()
    );
    assert!(process.log().text().contains("reloaded"));
    process.kill_and_reap();
}

#[tokio::test]
async fn dev_does_not_answer_for_another_name() {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let mock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/mock/mock.wasm");
    std::fs::write(
        dir.path().join("barbacane.yaml"),
        format!(
            "specs: ./specs/\nplugins:\n  mock:\n    path: {}\n",
            mock.display()
        ),
    )
    .expect("manifest");
    std::fs::create_dir(dir.path().join("specs")).expect("specs dir");
    std::fs::write(dir.path().join("specs/api.yaml"), hello_spec("v1")).expect("spec");

    let mut cmd = Command::new(barbacane_test::find_workspace_binary("barbacane").expect("built"));
    cmd.arg("dev")
        .arg("--manifest")
        .arg(dir.path().join("barbacane.yaml"))
        .args([
            "--listen",
            LISTEN_ANY_PORT,
            "--admin-bind",
            "off",
            "--allowed-hosts",
            "api.test",
        ]);
    let mut process = LoggedChild::spawn(&mut cmd).expect("spawn barbacane dev");
    let port = process
        .announced_port("barbacane dev: listening on", STARTUP_TIMEOUT)
        .unwrap_or_else(|| panic!("dev did not start:\n{}", process.log().text()));

    let status_for = |host: &'static str| async move {
        reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/hello"))
            .header("host", host)
            .send()
            .await
            .expect("request")
            .status()
            .as_u16()
    };
    assert_eq!(status_for("attacker.example").await, 421);
    assert_eq!(status_for("127.0.0.1.nip.attacker.example").await, 421);
    assert_eq!(status_for("localhost").await, 200);
    assert_eq!(status_for("api.test").await, 200);
    process.kill_and_reap();
}

/// A WebSocket echo server; its `ws://` URL.
fn ws_echo_server() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("ws://{}", listener.local_addr().expect("addr"));
    listener.set_nonblocking(true).expect("nonblocking");
    tokio::spawn(async move {
        use futures_util::{SinkExt, StreamExt};
        let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let (mut tx, mut rx) = ws.split();
                while let Some(Ok(msg)) = rx.next().await {
                    if msg.is_close() || (msg.is_text() && tx.send(msg).await.is_err()) {
                        break;
                    }
                }
            });
        }
    });
    url
}

/// Two WebSocket routes to `echo`, the first at `a_url`.
fn ws_spec(a_url: &str, echo: &str) -> String {
    let route = |path: &str, id: &str, url: &str| {
        format!(
            "  {path}:\n    get:\n      operationId: {id}\n      x-barbacane-dispatch:\n        name: ws-upstream\n        config:\n          url: \"{url}\"\n      responses:\n        \"101\": {{ description: upgrade }}\n"
        )
    };
    format!(
        "openapi: \"3.1.0\"\ninfo: {{ title: Ws, version: \"1.0.0\" }}\npaths:\n{}{}",
        route("/ws/a", "a", a_url),
        route("/ws/b", "b", echo)
    )
}

/// Whether `ws` still echoes a frame.
async fn echoes<S>(ws: &mut S) -> bool
where
    S: futures_util::Sink<tokio_tungstenite::tungstenite::Message>
        + futures_util::Stream<
            Item = Result<
                tokio_tungstenite::tungstenite::Message,
                tokio_tungstenite::tungstenite::Error,
            >,
        > + Unpin,
{
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    if ws.send(Message::Text("ping".into())).await.is_err() {
        return false;
    }
    matches!(
        tokio::time::timeout(Duration::from_secs(5), ws.next()).await,
        Ok(Some(Ok(Message::Text(text)))) if text.as_str() == "ping"
    )
}

#[tokio::test]
async fn a_reload_ends_the_relays_of_an_operation_it_changes() {
    let echo = ws_echo_server();
    let dir = tempfile::TempDir::new().expect("temp dir");
    let ws_upstream =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/ws-upstream/ws-upstream.wasm");
    std::fs::write(
        dir.path().join("barbacane.yaml"),
        format!(
            "specs: ./specs/\nplugins:\n  ws-upstream:\n    path: {}\n",
            ws_upstream.display()
        ),
    )
    .expect("manifest");
    std::fs::create_dir(dir.path().join("specs")).expect("specs dir");
    let spec = dir.path().join("specs/api.yaml");
    std::fs::write(&spec, ws_spec(&echo, &echo)).expect("spec");

    let mut cmd = Command::new(barbacane_test::find_workspace_binary("barbacane").expect("built"));
    cmd.arg("dev")
        .arg("--manifest")
        .arg(dir.path().join("barbacane.yaml"))
        .args([
            "--listen",
            LISTEN_ANY_PORT,
            "--admin-bind",
            "off",
            "--debounce-ms",
            "50",
        ]);
    // The echo server listens on loopback.
    cmd.env("BARBACANE_ALLOW_INTERNAL_EGRESS", "true");
    let mut process = LoggedChild::spawn(&mut cmd).expect("spawn barbacane dev");
    let port = process
        .announced_port("barbacane dev: listening on", STARTUP_TIMEOUT)
        .unwrap_or_else(|| panic!("dev did not start:\n{}", process.log().text()));

    let connect = |path: &'static str| async move {
        tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}{path}"))
            .await
            .expect("WebSocket through barbacane dev")
            .0
    };
    let mut changed = connect("/ws/a").await;
    let mut unchanged = connect("/ws/b").await;
    assert!(echoes(&mut changed).await && echoes(&mut unchanged).await);

    // The reload changes /ws/a's upstream and leaves /ws/b as it was.
    std::fs::write(&spec, ws_spec(&format!("{echo}/v2"), &echo)).expect("spec");
    assert!(
        process.log().wait_for("reloaded", Duration::from_secs(15)),
        "{}",
        process.log().text()
    );

    assert!(
        !echoes(&mut changed).await,
        "the changed operation's relay is still open"
    );
    assert!(
        echoes(&mut unchanged).await,
        "the unchanged operation's relay was ended"
    );
    process.kill_and_reap();
}
