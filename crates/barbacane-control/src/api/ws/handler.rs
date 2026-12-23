//! WebSocket handler for data plane connections.

use axum::{
    extract::{
        ws::{close_code, rejection::WebSocketUpgradeRejection, CloseFrame, Message, WebSocket},
        State, WebSocketUpgrade,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::protocol::{
    check_artifact_hash, check_registration, ControlPlaneMessage, DataPlaneMessage,
    DEFAULT_HEARTBEAT_INTERVAL_SECS, MAX_MESSAGE_BYTES,
};

/// Serialize a control plane message into a WebSocket text frame.
fn to_ws_message(msg: &ControlPlaneMessage) -> Message {
    Message::Text(
        serde_json::to_string(msg)
            .expect("ControlPlaneMessage is always JSON-serializable")
            .into(),
    )
}
use super::manager::SessionEnd;
use crate::api::router::AppState;
use crate::db::{
    ApiKeysRepository, ArtifactsRepository, DataPlanesRepository, NewDataPlane, ProjectsRepository,
};
use sqlx::PgPool;

/// How long a data plane has, once upgraded, to send its registration.
const REGISTRATION_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// WebSocket endpoint handler. The upgrade request carries the data plane's
/// API key as a bearer token; a key that is unknown, expired or without the
/// `data-plane:connect` scope is answered 401 before any upgrade, so a client
/// without one holds no session. The key is checked first: a request without
/// one is 401 whatever its other headers.
pub async fn ws_handler(
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    let Some(token) = crate::api::auth::bearer_token(&headers) else {
        return crate::api::auth::unauthorized("a data-plane API key is required");
    };
    let api_key = match ApiKeysRepository::new(state.pool.clone())
        .validate_and_touch(token)
        .await
    {
        Ok(Some(key))
            if crate::api::auth::key_has_scope(
                &key.scopes,
                crate::api::auth::scopes::DATA_PLANE_CONNECT,
            ) =>
        {
            key
        }
        Ok(_) => {
            tracing::warn!("Data-plane upgrade refused: unknown, expired or unscoped API key");
            return crate::api::auth::unauthorized("a valid data-plane API key is required");
        }
        Err(e) => {
            tracing::error!(error = %e, "Failed to validate API key");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    let ws = match ws {
        Ok(ws) => ws,
        Err(rejection) => return rejection.into_response(),
    };
    let token = token.to_string();
    ws.max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| handle_socket(socket, state, api_key, token))
}

/// Handle an individual WebSocket connection, whose upgrade presented
/// `api_key` as `token`.
async fn handle_socket(
    socket: WebSocket,
    state: AppState,
    api_key: crate::db::ApiKey,
    token: String,
) {
    // A session slot of the key's project, held from registration to the end
    // of the session (released on drop when this function returns).
    let _session_slot = match state
        .connection_manager
        .try_acquire_session(api_key.project_id)
    {
        Some(slot) => slot,
        None => {
            tracing::warn!(project_id = %api_key.project_id, "WebSocket session cap reached; rejecting connection");
            return;
        }
    };

    let (mut sender, mut receiver) = socket.split();

    // Wait for registration message
    let registration = match wait_for_registration(&mut receiver).await {
        Some(Ok(reg)) => reg,
        Some(Err(reason)) => {
            tracing::warn!(reason, "Registration refused");
            let msg = ControlPlaneMessage::RegistrationFailed {
                reason: "invalid registration".to_string(),
            };
            let _ = sender.send(to_ws_message(&msg)).await;
            return;
        }
        None => {
            tracing::warn!("WebSocket closed before registration");
            return;
        }
    };

    // The registration names the key the upgrade presented.
    if !same_key(&registration.api_key, &token) {
        tracing::warn!(project_id = %registration.project_id, key_id = %api_key.id, "Registration refused: another API key than the upgrade's");
        let _ = sender.send(to_ws_message(&registration_refused())).await;
        return;
    }

    // Verify project_id matches
    if api_key.project_id != registration.project_id {
        tracing::warn!(project_id = %registration.project_id, key_id = %api_key.id, "Registration refused: API key of another project");
        let _ = sender.send(to_ws_message(&registration_refused())).await;
        return;
    }

    // A data plane may claim artifacts of its project only.
    let claimed_artifact = match owned_artifact(
        &state.pool,
        registration.project_id,
        registration.artifact_id,
    )
    .await
    {
        Ok(artifact) => artifact,
        Err(e) => {
            tracing::error!(error = %e, "Failed to check the claimed artifact");
            let msg = ControlPlaneMessage::RegistrationFailed {
                reason: "Internal error".to_string(),
            };
            let _ = sender.send(to_ws_message(&msg)).await;
            return;
        }
    };

    // Create data plane record
    let data_planes_repo = DataPlanesRepository::new(state.pool.clone());
    let data_plane = match data_planes_repo
        .create(NewDataPlane {
            project_id: registration.project_id,
            name: registration.name.clone(),
            artifact_id: claimed_artifact,
            // Stored as an object: an absent or null `metadata` is empty.
            metadata: match &registration.metadata {
                serde_json::Value::Null => serde_json::json!({}),
                metadata => metadata.clone(),
            },
        })
        .await
    {
        Ok(dp) => dp,
        Err(e) => {
            tracing::error!(error = %e, "Failed to create data plane record");
            let msg = ControlPlaneMessage::RegistrationFailed {
                reason: "Failed to register data plane".to_string(),
            };
            let _ = sender.send(to_ws_message(&msg)).await;
            return;
        }
    };

    let data_plane_id = data_plane.id;
    let project_id = data_plane.project_id;

    // Registered before the data plane learns its id, so a delete or a
    // revocation that follows the confirmation reaches this session.
    let (tx, mut rx) = mpsc::channel::<ControlPlaneMessage>(32);
    let mut close = state
        .connection_manager
        .register(data_plane_id, project_id, api_key.id, tx);

    // Send registration confirmation
    let confirm_msg = ControlPlaneMessage::Registered {
        data_plane_id,
        heartbeat_interval_secs: DEFAULT_HEARTBEAT_INTERVAL_SECS,
    };
    if let Err(e) = sender.send(to_ws_message(&confirm_msg)).await {
        tracing::error!(error = %e, "Failed to send registration confirmation");
        state.connection_manager.unregister(data_plane_id);
        let _ = data_planes_repo.delete(data_plane_id).await;
        return;
    }

    // A data plane that registers without the project's deployment is sent
    // it: a restarted instance, a new replica, one that was offline.
    match deployment_to_send(&state.pool, project_id, claimed_artifact).await {
        Ok(Some(available)) => {
            // `deploying` before the data plane can act on the message, so
            // its report never lands before the status it settles.
            let _ = data_planes_repo.mark_one_deploying(data_plane_id).await;
            if let Err(e) = sender.send(to_ws_message(&available)).await {
                tracing::error!(error = %e, "Failed to send the project's deployment");
                state.connection_manager.unregister(data_plane_id);
                let _ = data_planes_repo.mark_offline(data_plane_id).await;
                return;
            }
        }
        Ok(None) => {}
        Err(e) => tracing::error!(error = %e, "Failed to read the project's deployment"),
    }

    // The key and the record are rechecked on this period, so an expiry, or a
    // revocation or deletion made through another control-plane instance, also
    // ends the session. The first check runs at once: it catches a revocation
    // or deletion that ran before `register`.
    let mut recheck = tokio::time::interval(state.connection_manager.recheck_period());

    tracing::info!(
        data_plane_id = %data_plane_id,
        project_id = %project_id,
        name = ?registration.name,
        "Data plane connected"
    );

    // A data plane sends a heartbeat every interval; one that sends nothing for
    // three is gone, though its connection may never report it.
    let silence_limit = state.connection_manager.silence_limit();
    let silence = tokio::time::sleep(silence_limit);
    tokio::pin!(silence);

    // Main message loop
    loop {
        tokio::select! {
            () = &mut silence => {
                tracing::warn!(data_plane_id = %data_plane_id, "Data plane silent; ending the session");
                end_session(&mut sender, SessionEnd::Silent).await;
                break;
            }

            // Ended by this control plane: a revoked key, a deleted record,
            // a shutdown.
            end = async { close.wait_for(Option::is_some).await.ok().and_then(|end| *end) } => {
                if let Some(end) = end {
                    end_session(&mut sender, end).await;
                }
                break;
            }

            _ = recheck.tick() => {
                match session_end(&state.pool, api_key.id, project_id, data_plane_id).await {
                    Ok(None) => {}
                    Ok(Some(end)) => {
                        end_session(&mut sender, end).await;
                        break;
                    }
                    Err(e) => tracing::warn!(error = %e, "Failed to recheck the session"),
                }
            }

            // Messages from connection manager (e.g., artifact notifications)
            Some(msg) = rx.recv() => {
                let json = match serde_json::to_string(&msg) {
                    Ok(j) => j,
                    Err(e) => {
                        tracing::error!(error = %e, "Failed to serialize message");
                        continue;
                    }
                };
                if let Err(e) = sender.send(Message::Text(json.into())).await {
                    tracing::warn!(error = %e, "Failed to send message, closing connection");
                    break;
                }
            }

            // Messages from data plane
            result = receiver.next() => {
                if matches!(result, Some(Ok(_))) {
                    silence.as_mut().reset(tokio::time::Instant::now() + silence_limit);
                }
                match result {
                    Some(Ok(Message::Text(text))) => {
                        if let Err(e) = handle_message(
                            &text,
                            data_plane_id,
                            project_id,
                            &state.pool,
                            &data_planes_repo,
                            &mut sender,
                        ).await {
                            tracing::warn!(error = %e, "Error handling message");
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        if let Err(e) = sender.send(Message::Pong(data)).await {
                            tracing::warn!(error = %e, "Failed to send pong");
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        tracing::info!(data_plane_id = %data_plane_id, "Data plane closing connection");
                        break;
                    }
                    Some(Err(e)) => {
                        tracing::warn!(error = %e, "WebSocket error");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    // Cleanup
    state.connection_manager.unregister(data_plane_id);
    if let Err(e) = data_planes_repo.mark_offline(data_plane_id).await {
        tracing::error!(error = %e, "Failed to mark data plane offline");
    }

    tracing::info!(data_plane_id = %data_plane_id, "Data plane disconnected");
}

/// Whether two keys are the same, compared by their SHA-256 digests so the
/// comparison's time says nothing of the key.
fn same_key(a: &str, b: &str) -> bool {
    use sha2::{Digest, Sha256};
    Sha256::digest(a.as_bytes()) == Sha256::digest(b.as_bytes())
}

/// The one answer to a registration the control plane refuses, whatever the
/// cause: the cause is logged, not told to the holder of the key.
fn registration_refused() -> ControlPlaneMessage {
    ControlPlaneMessage::RegistrationFailed {
        reason: "registration refused".to_string(),
    }
}

/// `artifact_id` when the artifact exists and belongs to `project_id`. A
/// data plane claims what it runs; a claim outside its project is ignored.
async fn owned_artifact(
    pool: &PgPool,
    project_id: Uuid,
    artifact_id: Option<Uuid>,
) -> Result<Option<Uuid>, sqlx::Error> {
    let Some(id) = artifact_id else {
        return Ok(None);
    };
    let owned = ArtifactsRepository::new(pool.clone())
        .get(id)
        .await?
        .is_some_and(|artifact| artifact.project_id == Some(project_id));
    if !owned {
        tracing::warn!(%project_id, artifact_id = %id, "Artifact claimed by a data plane is not in its project; ignored");
    }
    Ok(owned.then_some(id))
}

/// Whether a registered session must end, and why: its record was deleted,
/// alone or with its project, or its API key was revoked or expired.
async fn session_end(
    pool: &PgPool,
    key_id: Uuid,
    project_id: Uuid,
    data_plane_id: Uuid,
) -> Result<Option<SessionEnd>, sqlx::Error> {
    // A deleted record ends the session for good, a key revoked or expired
    // while the record stays ends it for a retry with another key. The key is
    // read first: a project deleted between the two reads, which takes both,
    // then shows as the deletion it is.
    let key_active = ApiKeysRepository::new(pool.clone())
        .is_active(key_id)
        .await?;
    if DataPlanesRepository::new(pool.clone())
        .get(data_plane_id)
        .await?
        .is_none()
    {
        let project = ProjectsRepository::new(pool.clone())
            .get_by_id(project_id)
            .await?;
        return Ok(Some(if project.is_none() {
            SessionEnd::ProjectDeleted
        } else {
            SessionEnd::Removed
        }));
    }
    if !key_active {
        return Ok(Some(SessionEnd::KeyInactive));
    }
    Ok(None)
}

/// Tell the data plane why its session ends, and whether to register again,
/// then close the socket.
async fn end_session(
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    end: SessionEnd,
) {
    let notice = ControlPlaneMessage::Disconnect {
        reason: end.reason().to_string(),
        reconnect: end.reconnect(),
    };
    let _ = sender.send(to_ws_message(&notice)).await;
    let code = match end {
        SessionEnd::ShuttingDown => close_code::AWAY,
        _ => close_code::POLICY,
    };
    let _ = sender
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: end.reason().into(),
        })))
        .await;
}

/// Registration info extracted from the register message.
struct RegistrationInfo {
    project_id: Uuid,
    api_key: String,
    name: Option<String>,
    artifact_id: Option<Uuid>,
    metadata: serde_json::Value,
}

/// Wait for the registration message from the data plane. A registration
/// whose fields exceed what the control plane stores is refused.
async fn wait_for_registration(
    receiver: &mut futures_util::stream::SplitStream<WebSocket>,
) -> Option<Result<RegistrationInfo, &'static str>> {
    let timeout = tokio::time::timeout(REGISTRATION_WINDOW, async {
        while let Some(result) = receiver.next().await {
            match result {
                Ok(Message::Text(text)) => match serde_json::from_str::<DataPlaneMessage>(&text) {
                    Ok(DataPlaneMessage::Register {
                        project_id,
                        api_key,
                        name,
                        artifact_id,
                        metadata,
                    }) => {
                        if let Err(reason) =
                            check_registration(&api_key, name.as_deref(), &metadata)
                        {
                            return Some(Err(reason));
                        }
                        return Some(Ok(RegistrationInfo {
                            project_id,
                            api_key,
                            name,
                            artifact_id,
                            metadata,
                        }));
                    }
                    Ok(_) => {
                        tracing::warn!("Expected register message, got something else");
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "Failed to parse message");
                        continue;
                    }
                },
                Ok(Message::Ping(_)) => continue,
                Ok(Message::Close(_)) | Err(_) => return None,
                _ => continue,
            }
        }
        None
    });

    timeout.await.ok().flatten()
}

/// Handle a message from the data plane.
async fn handle_message(
    text: &str,
    data_plane_id: Uuid,
    project_id: Uuid,
    pool: &PgPool,
    data_planes_repo: &DataPlanesRepository,
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // A message the control plane cannot act on is answered with an `Error`,
    // so the data plane learns of it; the session goes on.
    let msg: DataPlaneMessage = match serde_json::from_str(text) {
        Ok(msg) => msg,
        Err(e) => {
            let error = ControlPlaneMessage::Error {
                message: format!("the message is not a data-plane message: {e}"),
            };
            sender.send(to_ws_message(&error)).await?;
            return Ok(());
        }
    };

    match msg {
        DataPlaneMessage::Heartbeat {
            artifact_id,
            artifact_hash,
            uptime_secs,
            requests_total,
        } => {
            if let Err(reason) = check_artifact_hash(artifact_hash.as_deref()) {
                let error = ControlPlaneMessage::Error {
                    message: format!("heartbeat refused: {reason}"),
                };
                sender.send(to_ws_message(&error)).await?;
                return Ok(());
            }
            tracing::debug!(
                data_plane_id = %data_plane_id,
                ?artifact_id,
                ?artifact_hash,
                uptime_secs,
                requests_total,
                "Heartbeat received"
            );

            // Sync artifact_id if reported and in the project, otherwise just update last_seen
            if let Some(aid) = owned_artifact(pool, project_id, artifact_id).await? {
                data_planes_repo.update_artifact(data_plane_id, aid).await?;
            } else {
                data_planes_repo.update_last_seen(data_plane_id).await?;
            }

            // Drift detection: compare reported hash against expected
            let drift_detected = if let Some(ref reported_hash) = artifact_hash {
                data_planes_repo
                    .update_artifact_hash(data_plane_id, reported_hash)
                    .await?;

                let expected = data_planes_repo
                    .get_expected_artifact_hash(data_plane_id)
                    .await?;

                let drifted = expected
                    .as_ref()
                    .is_some_and(|expected| expected != reported_hash);

                if drifted {
                    data_planes_repo
                        .set_drift_status(data_plane_id, true)
                        .await?;
                    tracing::warn!(
                        data_plane_id = %data_plane_id,
                        reported = %reported_hash,
                        expected = ?expected,
                        "Configuration drift detected"
                    );
                }

                drifted
            } else {
                false
            };

            let ack = ControlPlaneMessage::HeartbeatAck { drift_detected };
            sender
                .send(Message::Text(serde_json::to_string(&ack)?.into()))
                .await?;
        }
        DataPlaneMessage::ArtifactDownloaded {
            artifact_id,
            success,
            error,
        } => {
            tracing::info!(
                data_plane_id = %data_plane_id,
                artifact_id = %artifact_id,
                success,
                ?error,
                "Artifact download reported"
            );
            if success {
                let loaded = owned_artifact(pool, project_id, Some(artifact_id)).await?;
                data_planes_repo
                    .record_deploy_result(data_plane_id, loaded, None)
                    .await?;
            } else {
                let error = error.unwrap_or_else(|| "the data plane gave no reason".to_string());
                let error: String = error.chars().take(MAX_DEPLOY_ERROR_CHARS).collect();
                data_planes_repo
                    .record_deploy_result(data_plane_id, None, Some(&error))
                    .await?;
            }
        }
        DataPlaneMessage::Register { .. } => {
            // Ignore duplicate registration
            tracing::warn!(data_plane_id = %data_plane_id, "Received duplicate register message");
        }
    }

    Ok(())
}

/// The longest deploy error a data plane's report is kept with.
const MAX_DEPLOY_ERROR_CHARS: usize = 2048;

/// The `ArtifactAvailable` message for the project's deployment, unless the
/// project has none or the data plane already runs it.
async fn deployment_to_send(
    pool: &PgPool,
    project_id: Uuid,
    running: Option<Uuid>,
) -> Result<Option<ControlPlaneMessage>, sqlx::Error> {
    let Some(project) = ProjectsRepository::new(pool.clone())
        .get_by_id(project_id)
        .await?
    else {
        return Ok(None);
    };
    let Some(deployed) = project
        .deployed_artifact_id
        .filter(|id| Some(*id) != running)
    else {
        return Ok(None);
    };
    let Some(artifact) = ArtifactsRepository::new(pool.clone()).get(deployed).await? else {
        return Ok(None);
    };
    Ok(Some(ControlPlaneMessage::ArtifactAvailable {
        artifact_id: artifact.id,
        download_url: format!("/artifacts/{}/download", artifact.id),
        sha256: artifact.sha256,
        sequence: u64::try_from(project.deployment_sequence).unwrap_or(0),
        signature: project.deployment_signature,
    }))
}
