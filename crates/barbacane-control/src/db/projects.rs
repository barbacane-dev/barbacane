//! Projects repository for CRUD operations.

use super::Page;
use sqlx::PgPool;
use uuid::Uuid;

use super::models::{NewProject, Project, UpdateProject};

/// Repository for project operations.
#[derive(Clone)]
pub struct ProjectsRepository {
    pool: PgPool,
}

impl ProjectsRepository {
    /// Create a new projects repository.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Create a new project.
    pub async fn create(&self, project: NewProject) -> Result<Project, sqlx::Error> {
        sqlx::query_as::<_, Project>(
            r#"
            INSERT INTO projects (name, description)
            VALUES ($1, $2)
            RETURNING *
            "#,
        )
        .bind(&project.name)
        .bind(&project.description)
        .fetch_one(&self.pool)
        .await
    }

    /// List all projects.
    pub async fn list(&self, page: Page) -> Result<Vec<Project>, sqlx::Error> {
        sqlx::query_as::<_, Project>("SELECT * FROM projects ORDER BY name LIMIT $1 OFFSET $2")
            .bind(page.limit)
            .bind(page.offset)
            .fetch_all(&self.pool)
            .await
    }

    /// The project whose deployment is `artifact_id`, if one is.
    pub async fn deploying(&self, artifact_id: Uuid) -> Result<Option<Project>, sqlx::Error> {
        sqlx::query_as::<_, Project>("SELECT * FROM projects WHERE deployed_artifact_id = $1")
            .bind(artifact_id)
            .fetch_optional(&self.pool)
            .await
    }

    /// Get a project by ID.
    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<Project>, sqlx::Error> {
        sqlx::query_as::<_, Project>("SELECT * FROM projects WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
    }

    /// Get a project by name.
    pub async fn get_by_name(&self, name: &str) -> Result<Option<Project>, sqlx::Error> {
        sqlx::query_as::<_, Project>("SELECT * FROM projects WHERE name = $1")
            .bind(name)
            .fetch_optional(&self.pool)
            .await
    }

    /// Update a project.
    pub async fn update(
        &self,
        id: Uuid,
        update: UpdateProject,
    ) -> Result<Option<Project>, sqlx::Error> {
        // Build dynamic update query
        let mut set_clauses = vec!["updated_at = NOW()".to_string()];
        let mut param_idx = 2; // $1 is the id

        if update.name.is_some() {
            set_clauses.push(format!("name = ${}", param_idx));
            param_idx += 1;
        }
        if update.description.is_some() {
            set_clauses.push(format!("description = ${}", param_idx));
        }

        let query = format!(
            "UPDATE projects SET {} WHERE id = $1 RETURNING *",
            set_clauses.join(", ")
        );

        let mut q = sqlx::query_as::<_, Project>(&query).bind(id);

        if let Some(name) = &update.name {
            q = q.bind(name);
        }
        if let Some(description) = &update.description {
            q = q.bind(description);
        }

        q.fetch_optional(&self.pool).await
    }

    /// Record `artifact_id` as the project's next deployment: numbered one
    /// past the last, and signed by `sign`, given that number. Returns the
    /// number and the signature.
    pub async fn set_deployment(
        &self,
        id: Uuid,
        artifact_id: Uuid,
        sign: impl FnOnce(u64) -> Result<Option<String>, String>,
    ) -> Result<(u64, Option<String>), DeploymentError> {
        let mut tx = self.pool.begin().await?;
        let last: i64 =
            sqlx::query_scalar("SELECT deployment_sequence FROM projects WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        let sequence = u64::try_from(last).unwrap_or(0) + 1;
        let signature = sign(sequence).map_err(DeploymentError::Signing)?;
        sqlx::query(
            "UPDATE projects SET deployed_artifact_id = $2, deployed_at = NOW(), \
             deployment_sequence = $3, deployment_signature = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(artifact_id)
        .bind(i64::try_from(sequence).unwrap_or(i64::MAX))
        .bind(&signature)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((sequence, signature))
    }

    /// Delete a project and all associated entities (cascade).
    pub async fn delete(&self, id: Uuid) -> Result<bool, sqlx::Error> {
        let result = sqlx::query("DELETE FROM projects WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

/// Why a deployment was not recorded.
#[derive(Debug)]
pub enum DeploymentError {
    Database(sqlx::Error),
    /// The signing key failed to sign the deployment.
    Signing(String),
}

impl From<sqlx::Error> for DeploymentError {
    fn from(e: sqlx::Error) -> Self {
        Self::Database(e)
    }
}

impl From<DeploymentError> for crate::error::ProblemDetails {
    fn from(e: DeploymentError) -> Self {
        match e {
            DeploymentError::Database(e) => e.into(),
            DeploymentError::Signing(e) => {
                crate::error::ProblemDetails::internal_error_with_detail(format!(
                    "the deployment cannot be signed: {e}"
                ))
            }
        }
    }
}
