//! Data plane management endpoints.

use super::pagination::PageQuery;
use crate::db::Page;
use axum::extract::Query;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::router::AppState;
use crate::db::{ArtifactsRepository, DataPlane, DataPlanesRepository, ProjectsRepository};
use crate::error::ProblemDetails;

/// GET /projects/{id}/data-planes - List data planes for a project.
pub async fn list_data_planes(
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
    Query(page): Query<PageQuery>,
) -> Result<Json<Vec<DataPlane>>, ProblemDetails> {
    let page = page.page()?;
    // Verify project exists
    let projects_repo = ProjectsRepository::new(state.pool.clone());
    let _ = projects_repo
        .get_by_id(project_id)
        .await?
        .ok_or_else(|| ProblemDetails::not_found(format!("Project {} not found", project_id)))?;

    let repo = DataPlanesRepository::new(state.pool.clone());

    let data_planes = repo.list_for_project(project_id, page).await?;

    Ok(Json(data_planes))
}

/// GET /projects/{id}/data-planes/{dp_id} - Get a data plane.
pub async fn get_data_plane(
    State(state): State<AppState>,
    Path((project_id, dp_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<DataPlane>, ProblemDetails> {
    let repo = DataPlanesRepository::new(state.pool.clone());

    let data_plane = repo
        .get(dp_id)
        .await?
        .ok_or_else(|| ProblemDetails::not_found(format!("Data plane {} not found", dp_id)))?;

    if data_plane.project_id != project_id {
        return Err(ProblemDetails::not_found(format!(
            "Data plane {} not found in project {}",
            dp_id, project_id
        )));
    }

    Ok(Json(data_plane))
}

/// DELETE /projects/{id}/data-planes/{dp_id} - Disconnect a data plane.
pub async fn disconnect_data_plane(
    State(state): State<AppState>,
    Path((project_id, dp_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ProblemDetails> {
    let repo = DataPlanesRepository::new(state.pool.clone());

    // Verify the data plane belongs to the project
    let data_plane = repo
        .get(dp_id)
        .await?
        .ok_or_else(|| ProblemDetails::not_found(format!("Data plane {} not found", dp_id)))?;

    if data_plane.project_id != project_id {
        return Err(ProblemDetails::not_found(format!(
            "Data plane {} not found in project {}",
            dp_id, project_id
        )));
    }

    // The record goes before the session is ended: a session registering
    // meanwhile is either ended here or finds its record gone on its first
    // recheck.
    repo.delete(dp_id).await?;
    state.connection_manager.remove(dp_id);

    Ok(StatusCode::NO_CONTENT)
}

/// The key `BARBACANE_SIGNING_KEY` names, which signs artifacts and
/// deployments; `None` when it is unset or empty.
pub(crate) fn configured_signing_key(
) -> Result<Option<barbacane_compiler::signing::SigningKey>, String> {
    let Some(path) = std::env::var_os("BARBACANE_SIGNING_KEY").filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    let path = std::path::PathBuf::from(path);
    let key_file = std::fs::read(&path)
        .map_err(|e| format!("reading the signing key {}: {e}", path.display()))?;
    barbacane_compiler::signing::load_signing_key(&key_file)
        .map(Some)
        .map_err(|e| format!("the signing key {}: {e}", path.display()))
}

/// Deploy request body; a request without a body deploys the latest artifact.
#[derive(Debug, Default, Deserialize)]
pub struct DeployRequest {
    /// Artifact ID to deploy. If not specified, uses the latest artifact.
    pub artifact_id: Option<Uuid>,
}

/// Deploy response.
#[derive(Debug, Serialize)]
pub struct DeployResponse {
    /// Artifact ID being deployed.
    pub artifact_id: Uuid,
    /// Number of data planes notified.
    pub data_planes_notified: usize,
}

/// POST /projects/{id}/deploy - Deploy artifact to all connected data planes.
pub async fn deploy_to_data_planes(
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
    request: Option<Json<DeployRequest>>,
) -> Result<(StatusCode, Json<DeployResponse>), ProblemDetails> {
    let request = request.map(|Json(r)| r).unwrap_or_default();
    let artifacts_repo = ArtifactsRepository::new(state.pool.clone());

    // Get the artifact to deploy
    let artifact = if let Some(artifact_id) = request.artifact_id {
        artifacts_repo.get(artifact_id).await?.ok_or_else(|| {
            ProblemDetails::not_found(format!("Artifact {} not found", artifact_id))
        })?
    } else {
        // Get the latest artifact for this project
        let artifacts = artifacts_repo
            .list_for_project(
                project_id,
                Page {
                    limit: 1,
                    offset: 0,
                },
            )
            .await?;

        artifacts.into_iter().next().ok_or_else(|| {
            ProblemDetails::not_found(format!("No artifacts found for project {}", project_id))
        })?
    };

    // An artifact of another project is not one this project can deploy.
    if artifact.project_id != Some(project_id) {
        return Err(ProblemDetails::not_found(format!(
            "Artifact {} not found in project {}",
            artifact.id, project_id
        )));
    }

    // Build download URL
    let download_url = format!("/artifacts/{}/download", artifact.id);

    // One deploy of the project at a time, from storing to sending, so its
    // data planes end on the deployment stored last.
    let _deploying = state.connection_manager.deploy_lock(project_id).await;

    // The deployment is the project's: every data plane that registers later
    // is sent it too. Its number and signature bind it to this project and
    // this artifact, so a data plane refuses an older or another project's.
    let signing_key =
        configured_signing_key().map_err(ProblemDetails::internal_error_with_detail)?;
    let (sequence, signature) = ProjectsRepository::new(state.pool.clone())
        .set_deployment(project_id, artifact.id, |sequence| {
            signing_key
                .as_ref()
                .map(|key| {
                    barbacane_compiler::signing::sign_deployment(
                        key,
                        &barbacane_compiler::signing::deployment_statement(
                            &project_id.to_string(),
                            sequence,
                            &artifact.id.to_string(),
                            &artifact.sha256,
                        ),
                    )
                })
                .transpose()
        })
        .await?;
    DataPlanesRepository::new(state.pool.clone())
        .mark_deploying(project_id)
        .await?;

    // Get count of connected data planes before notification
    let data_planes_notified = state
        .connection_manager
        .project_connection_count(project_id);

    // Notify all connected data planes
    state
        .connection_manager
        .notify_artifact_available(
            project_id,
            artifact.id,
            download_url,
            artifact.sha256.clone(),
            sequence,
            signature,
        )
        .await;

    Ok((
        StatusCode::OK,
        Json(DeployResponse {
            artifact_id: artifact.id,
            data_planes_notified,
        }),
    ))
}
