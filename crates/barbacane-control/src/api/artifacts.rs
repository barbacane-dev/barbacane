//! Artifacts API handlers.

use super::pagination::PageQuery;
use axum::extract::Query;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use uuid::Uuid;

use crate::db::{ApiKey, ApiKeysRepository, Artifact, ArtifactsRepository, ProjectsRepository};
use crate::error::ProblemDetails;

use super::auth::{bearer_token, key_has_scope, scopes, unauthorized, Actor, AdminAuth};
use super::router::AppState;

/// Whether `key` may download an artifact of `artifact_project`: the key
/// connects data planes, and the artifact is in its project.
fn key_may_download(key: &ApiKey, artifact_project: Option<Uuid>) -> bool {
    key_has_scope(&key.scopes, scopes::DATA_PLANE_CONNECT)
        && artifact_project == Some(key.project_id)
}

/// A project's deployment: the artifact its data planes run.
#[derive(Debug, serde::Serialize)]
pub struct Deployment {
    pub artifact_id: Uuid,
    /// SHA-256 of the artifact file, as `sha256` in `ArtifactAvailable`.
    pub sha256: String,
    pub deployed_at: chrono::DateTime<chrono::Utc>,
    /// Where to download it, relative to the control plane.
    pub download_url: String,
    /// The deployment's number, which rises with each deploy of the project.
    pub sequence: u64,
    /// The signature over the project, `sequence`, `artifact_id` and
    /// `sha256` (hex), when the control plane has a signing key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// GET /projects/:id/deployment - The artifact the project's data planes run
///
/// Takes the admin token, or a data-plane API key of the project, so a data
/// plane started without an artifact fetches the deployment with its own
/// key. Another project's deployment is not found.
pub async fn get_deployment(
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<(Extension<Actor>, Json<Deployment>), Response> {
    let none = || {
        ProblemDetails::not_found(format!("Project {project_id} has no deployment")).into_response()
    };
    let (actor, key) = authenticate_reader(&state, &headers).await?;
    let fail = |response: Response| with_actor(actor, response);
    if key.is_some_and(|key| !key_may_download(&key, Some(project_id))) {
        return Err(fail(none()));
    }

    let project = crate::db::ProjectsRepository::new(state.pool.clone())
        .get_by_id(project_id)
        .await
        .map_err(|e| fail(ProblemDetails::from(e).into_response()))?
        .ok_or_else(|| fail(none()))?;
    let (Some(artifact_id), Some(deployed_at)) =
        (project.deployed_artifact_id, project.deployed_at)
    else {
        return Err(fail(none()));
    };
    let artifact = ArtifactsRepository::new(state.pool.clone())
        .get(artifact_id)
        .await
        .map_err(|e| fail(ProblemDetails::from(e).into_response()))?
        .ok_or_else(|| fail(none()))?;
    Ok((
        Extension(actor),
        Json(Deployment {
            artifact_id,
            sha256: artifact.sha256,
            deployed_at,
            download_url: format!("/artifacts/{artifact_id}/download"),
            sequence: u64::try_from(project.deployment_sequence).unwrap_or(0),
            signature: project.deployment_signature,
        }),
    ))
}

/// GET /artifacts - List all artifacts
pub async fn list_artifacts(
    State(state): State<AppState>,
    Query(page): Query<PageQuery>,
) -> Result<Json<Vec<Artifact>>, ProblemDetails> {
    let page = page.page()?;
    let repo = ArtifactsRepository::new(state.pool.clone());
    let artifacts = repo.list(page).await?;
    Ok(Json(artifacts))
}

/// GET /artifacts/:id - Get artifact metadata
pub async fn get_artifact(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Artifact>, ProblemDetails> {
    let repo = ArtifactsRepository::new(state.pool.clone());
    let artifact = repo
        .get(id)
        .await?
        .ok_or_else(|| ProblemDetails::not_found(format!("Artifact {} not found", id)))?;
    Ok(Json(artifact))
}

/// GET /artifacts/:id/download - Download artifact .bca file
///
/// Takes the admin token, or the data-plane API key of the artifact's
/// project. An artifact outside the key's project is not found, so a key
/// learns nothing about other projects' artifacts.
pub async fn download_artifact(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<
    (
        StatusCode,
        Extension<Actor>,
        [(axum::http::header::HeaderName, String); 2],
        Vec<u8>,
    ),
    Response,
> {
    let repo = ArtifactsRepository::new(state.pool.clone());
    let not_found =
        || ProblemDetails::not_found(format!("Artifact {} not found", id)).into_response();

    let (actor, key) = authenticate_reader(&state, &headers).await?;
    let fail = |response: Response| with_actor(actor, response);
    if let Some(key) = key {
        let artifact = repo
            .get(id)
            .await
            .map_err(|e| fail(ProblemDetails::from(e).into_response()))?;
        if !artifact.is_some_and(|artifact| key_may_download(&key, artifact.project_id)) {
            return Err(fail(not_found()));
        }
    }

    let data = repo
        .get_data(id)
        .await
        .map_err(|e| fail(ProblemDetails::from(e).into_response()))?
        .ok_or_else(|| fail(not_found()))?;

    Ok((
        StatusCode::OK,
        Extension(actor),
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/octet-stream".to_string(),
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}.bca\"", id),
            ),
        ],
        data,
    ))
}

/// Who reads a project's deployment or artifact: the admin token, or a
/// data-plane API key, which the caller still checks against the project.
async fn authenticate_reader(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(Actor, Option<ApiKey>), Response> {
    if matches!(state.admin_auth, AdminAuth::Disabled) {
        return Ok((Actor::Admin, None));
    }
    let Some(token) = bearer_token(headers) else {
        return Err(unauthorized(
            "an admin bearer token or a data-plane API key is required",
        ));
    };
    if let Some(admin) = state.admin_auth.identify(token) {
        return Ok((admin, None));
    }
    let key = ApiKeysRepository::new(state.pool.clone())
        .validate_and_touch(token)
        .await
        .map_err(|e| ProblemDetails::from(e).into_response())?;
    let Some(key) = key else {
        return Err(unauthorized("the API key is invalid, expired or revoked"));
    };
    Ok((Actor::DataPlaneKey(key.id), Some(key)))
}

/// `response`, naming `actor` for the request log.
fn with_actor(actor: Actor, mut response: Response) -> Response {
    response.extensions_mut().insert(actor);
    response
}

/// DELETE /artifacts/:id - Delete an artifact
pub async fn delete_artifact(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ProblemDetails> {
    // The deployment stays: its data planes run it and new ones fetch it.
    // The database refuses the delete too, should a deploy land in between.
    if let Some(project) = ProjectsRepository::new(state.pool.clone())
        .deploying(id)
        .await?
    {
        return Err(ProblemDetails::conflict(format!(
            "artifact {id} is the deployment of project {}; deploy another artifact before deleting it",
            project.name
        )));
    }
    let repo = ArtifactsRepository::new(state.pool.clone());
    let deleted = match repo.delete(id).await {
        Err(sqlx::Error::Database(e)) if e.is_foreign_key_violation() => {
            return Err(ProblemDetails::conflict(format!(
                "artifact {id} is a project's deployment; deploy another artifact before deleting it"
            )));
        }
        result => result?,
    };
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ProblemDetails::not_found(format!(
            "Artifact {} not found",
            id
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(project_id: Uuid, scopes: &[&str]) -> ApiKey {
        ApiKey {
            id: Uuid::new_v4(),
            project_id,
            name: "data-plane".into(),
            _key_hash: String::new(),
            key_prefix: "bbk_".into(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            expires_at: None,
            last_used_at: None,
            created_at: chrono::Utc::now(),
            revoked_at: None,
        }
    }

    #[test]
    fn a_connect_key_downloads_its_own_projects_artifacts_only() {
        let project = Uuid::new_v4();
        let connect = key(project, &[scopes::DATA_PLANE_CONNECT]);
        assert!(key_may_download(&connect, Some(project)));
        assert!(!key_may_download(&connect, Some(Uuid::new_v4())));
        assert!(!key_may_download(&connect, None));
    }

    #[test]
    fn a_key_without_the_connect_scope_downloads_nothing() {
        let project = Uuid::new_v4();
        assert!(!key_may_download(&key(project, &[]), Some(project)));
        assert!(!key_may_download(
            &key(project, &["project:read"]),
            Some(project)
        ));
    }
}
