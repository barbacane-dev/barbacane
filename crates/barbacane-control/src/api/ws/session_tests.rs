//! A data-plane session over the WebSocket against a database: what ends
//! it. Needs PostgreSQL ([`crate::api::test_pool`]).

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sqlx::PgPool;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use crate::api::{create_router, AdminAuth, ConnectionManager};
use crate::db::{
    ApiKeysRepository, DataPlanesRepository, NewApiKey, NewProject, ProjectsRepository,
};

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The pool and the base URL of a control plane served on loopback.
async fn serve() -> Option<(PgPool, String)> {
    serve_with(ConnectionManager::new()).await
}

async fn serve_with(manager: ConnectionManager) -> Option<(PgPool, String)> {
    let pool = crate::api::test_pool().await?;
    let app = create_router(pool.clone(), None, Arc::new(manager), AdminAuth::Disabled);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?;
    let addr = listener.local_addr().ok()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Some((pool, format!("http://{addr}")))
}

/// A data plane registered over the WebSocket.
struct Session {
    project: Uuid,
    key_id: Uuid,
    data_plane_id: Uuid,
    ws: Socket,
}

async fn registered_session(pool: &PgPool, base: &str) -> Session {
    let project = ProjectsRepository::new(pool.clone())
        .create(NewProject {
            name: format!("ws-{}", Uuid::new_v4().simple()),
            description: None,
        })
        .await
        .expect("project")
        .id;
    let key = ApiKeysRepository::new(pool.clone())
        .create(
            project,
            NewApiKey {
                name: "data-plane".into(),
                scopes: vec!["data-plane:connect".into()],
                expires_at: None,
            },
        )
        .await
        .expect("key");
    let ws_url = format!("{}/ws/data-plane", base.replacen("http://", "ws://", 1));
    let mut ws = super::connect(&ws_url, Some(&key.key))
        .await
        .expect("connect");
    let register =
        serde_json::json!({"type": "register", "project_id": project, "api_key": key.key});
    ws.send(Message::Text(register.to_string().into()))
        .await
        .expect("send");
    let registered: serde_json::Value = loop {
        match tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => break serde_json::from_str(&text).expect("json"),
            Ok(Some(Ok(_))) => continue,
            other => panic!("no registration reply: {other:?}"),
        }
    };
    assert_eq!(registered["type"], "registered", "{registered}");
    let data_plane_id = registered["data_plane_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    Session {
        project,
        key_id: key.id,
        data_plane_id,
        ws,
    }
}

/// Deleting a data plane's record ends its session, telling the data plane
/// not to register again.
#[tokio::test]
async fn deleting_a_data_plane_ends_its_session() {
    let Some((pool, base)) = serve().await else {
        eprintln!("skip: database not available");
        return;
    };
    let Session {
        project,
        data_plane_id,
        mut ws,
        ..
    } = registered_session(&pool, &base).await;

    let deleted = reqwest::Client::new()
        .delete(format!(
            "{base}/projects/{project}/data-planes/{data_plane_id}"
        ))
        .send()
        .await
        .expect("delete");
    assert_eq!(deleted.status(), 204);

    let notice = disconnect_notice(&mut ws).await;
    assert_eq!(notice["reason"], "data plane removed", "{notice}");
    assert_eq!(notice["reconnect"], false, "{notice}");
}

/// A record deleted where this control plane does not see it, as through
/// another instance, ends the session at the next recheck.
#[tokio::test]
async fn a_data_plane_deleted_elsewhere_ends_its_session() {
    let Some((pool, base)) = serve_with(ConnectionManager::with_recheck_period(
        Duration::from_millis(200),
    ))
    .await
    else {
        eprintln!("skip: database not available");
        return;
    };
    let Session {
        data_plane_id,
        mut ws,
        ..
    } = registered_session(&pool, &base).await;

    assert!(DataPlanesRepository::new(pool.clone())
        .delete(data_plane_id)
        .await
        .expect("delete"));

    let notice = disconnect_notice(&mut ws).await;
    assert_eq!(notice["reason"], "data plane removed", "{notice}");
    assert_eq!(notice["reconnect"], false, "{notice}");
}

/// A key revoked where this control plane does not see it, as through
/// another instance, ends the session at the next recheck.
#[tokio::test]
async fn a_key_revoked_elsewhere_ends_its_session() {
    let Some((pool, base)) = serve_with(ConnectionManager::with_recheck_period(
        Duration::from_millis(200),
    ))
    .await
    else {
        eprintln!("skip: database not available");
        return;
    };
    let Session { key_id, mut ws, .. } = registered_session(&pool, &base).await;

    ApiKeysRepository::new(pool.clone())
        .revoke(key_id)
        .await
        .expect("revoke")
        .expect("the key");

    let notice = disconnect_notice(&mut ws).await;
    assert_eq!(notice["reason"], "API key revoked or expired", "{notice}");
}

/// The `disconnect` message of a session the control plane ends; the session
/// must end within five seconds.
async fn disconnect_notice(ws: &mut Socket) -> serde_json::Value {
    let mut notice = None;
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                Some(Ok(Message::Text(text))) => {
                    let message: serde_json::Value = serde_json::from_str(&text).expect("json");
                    if message["type"] == "disconnect" {
                        notice = Some(message);
                    }
                }
                Some(Ok(_)) => continue,
            }
        }
    })
    .await;
    assert!(ended.is_ok(), "the session was not ended");
    notice.expect("a disconnect notice")
}

/// Concurrent deploys reach a data plane in the order they were stored: the
/// last deployment it is sent is the project's deployment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_deploys_end_on_the_stored_deployment() {
    let Some((pool, base)) = serve().await else {
        eprintln!("skip: database not available");
        return;
    };
    let Session {
        project, mut ws, ..
    } = registered_session(&pool, &base).await;
    let artifacts = crate::db::ArtifactsRepository::new(pool.clone());
    let mut ids = Vec::new();
    for _ in 0..2 {
        let artifact = artifacts
            .create(
                Some(project),
                serde_json::json!({}),
                b"artifact".to_vec(),
                &"0".repeat(64),
                "test",
            )
            .await
            .expect("artifact");
        ids.push(artifact.id);
    }
    let projects = ProjectsRepository::new(pool.clone());
    let client = reqwest::Client::new();
    let deploy = |artifact: Uuid| {
        client
            .post(format!("{base}/projects/{project}/deploy"))
            .json(&serde_json::json!({ "artifact_id": artifact }))
            .send()
    };
    for round in 0..50 {
        let (first, second) = tokio::join!(deploy(ids[0]), deploy(ids[1]));
        assert_eq!(first.expect("deploy").status(), 200);
        assert_eq!(second.expect("deploy").status(), 200);
        let mut last = None;
        while let Ok(Some(Ok(message))) =
            tokio::time::timeout(Duration::from_millis(150), ws.next()).await
        {
            if let Message::Text(text) = message {
                let value: serde_json::Value = serde_json::from_str(&text).expect("json");
                if value["type"] == "artifact_available" {
                    last = value["artifact_id"].as_str().map(str::to_string);
                }
            }
        }
        let stored = projects
            .get_by_id(project)
            .await
            .expect("query")
            .and_then(|p| p.deployed_artifact_id)
            .map(|id| id.to_string());
        assert_eq!(last, stored, "round {round}");
    }
}

/// Deleting a project ends its data planes' sessions for good: they are told
/// not to register again, since their key went with the project.
#[tokio::test]
async fn deleting_a_project_ends_its_sessions_for_good() {
    let Some((pool, base)) = serve().await else {
        eprintln!("skip: database not available");
        return;
    };
    let Session {
        project, mut ws, ..
    } = registered_session(&pool, &base).await;

    let deleted = reqwest::Client::new()
        .delete(format!("{base}/projects/{project}"))
        .send()
        .await
        .expect("delete");
    assert_eq!(deleted.status(), 204);

    let notice = disconnect_notice(&mut ws).await;
    assert_eq!(notice["reason"], "project deleted", "{notice}");
    assert_eq!(notice["reconnect"], false, "{notice}");
}

/// A project deleted where this control plane does not see it, as through
/// another instance, ends its sessions at the next recheck, for good too.
#[tokio::test]
async fn a_project_deleted_elsewhere_ends_its_sessions_for_good() {
    let Some((pool, base)) = serve_with(ConnectionManager::with_recheck_period(
        Duration::from_millis(200),
    ))
    .await
    else {
        eprintln!("skip: database not available");
        return;
    };
    let Session {
        project, mut ws, ..
    } = registered_session(&pool, &base).await;

    assert!(ProjectsRepository::new(pool.clone())
        .delete(project)
        .await
        .expect("delete"));

    let notice = disconnect_notice(&mut ws).await;
    assert_eq!(notice["reason"], "project deleted", "{notice}");
    assert_eq!(notice["reconnect"], false, "{notice}");
}

/// Revoking a key through the API ends its sessions at once, as revoked.
#[tokio::test]
async fn revoking_a_key_through_the_api_ends_its_session() {
    let Some((pool, base)) = serve().await else {
        eprintln!("skip: database not available");
        return;
    };
    let Session {
        project,
        key_id,
        mut ws,
        ..
    } = registered_session(&pool, &base).await;

    let revoked = reqwest::Client::new()
        .delete(format!("{base}/projects/{project}/api-keys/{key_id}"))
        .send()
        .await
        .expect("revoke");
    assert_eq!(revoked.status(), 204);

    // At once, well before the next recheck. The session's first recheck may
    // land on the revocation too, and say `API key revoked or expired`.
    let notice = disconnect_notice(&mut ws).await;
    assert!(
        notice["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("API key revoked")),
        "{notice}"
    );
    assert_eq!(notice["reconnect"], true, "{notice}");
}

/// A message the control plane cannot read, or a heartbeat it refuses, is
/// answered with an `Error`, and the session goes on.
#[tokio::test]
async fn a_message_the_control_plane_cannot_act_on_is_answered_with_an_error() {
    let Some((pool, base)) = serve().await else {
        eprintln!("skip: database not available");
        return;
    };
    let Session { mut ws, .. } = registered_session(&pool, &base).await;
    let long_hash = "a".repeat(crate::api::ws::protocol::MAX_ARTIFACT_HASH_CHARS + 1);
    for (message, expected) in [
        (
            serde_json::json!({"type": "no-such-message"}),
            "not a data-plane message",
        ),
        (
            serde_json::json!({"type": "heartbeat", "artifact_hash": long_hash}),
            "heartbeat refused",
        ),
    ] {
        ws.send(Message::Text(message.to_string().into()))
            .await
            .expect("send");
        let reply = next_of_type(&mut ws, "error").await;
        assert!(
            reply["message"]
                .as_str()
                .is_some_and(|m| m.contains(expected)),
            "{reply}"
        );
    }
    let heartbeat = serde_json::json!({"type": "heartbeat"});
    ws.send(Message::Text(heartbeat.to_string().into()))
        .await
        .expect("send");
    next_of_type(&mut ws, "heartbeat_ack").await;
}

/// The next message of type `kind`, skipping others; panics after 5 s
/// without one or when the session ends.
async fn next_of_type(ws: &mut Socket, kind: &str) -> serde_json::Value {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let value: serde_json::Value = serde_json::from_str(&text).expect("json");
                if value["type"] == kind {
                    return value;
                }
            }
            Ok(Some(Ok(_))) => continue,
            other => panic!("no {kind} message: {other:?}"),
        }
    }
}
