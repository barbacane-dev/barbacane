//! Artifacts repository for CRUD operations.

use super::Page;
use sqlx::PgPool;
use uuid::Uuid;

use super::models::Artifact;

/// The columns of [`Artifact`]: every one but `data`, which only a download
/// reads.
const COLUMNS: &str = "id, project_id, manifest, sha256, size_bytes, compiler_version, compiled_at";

/// An artifact a compilation produced, with the spec revisions it was built
/// from.
pub struct CompiledArtifact {
    pub project_id: Option<Uuid>,
    pub manifest: serde_json::Value,
    pub data: Vec<u8>,
    pub sha256: String,
    pub compiler_version: String,
    /// Each spec compiled into it, with the revision compiled.
    pub specs: Vec<(Uuid, i32)>,
}

/// Insert `artifact` and return its row.
async fn insert<'e, E: sqlx::PgExecutor<'e>>(
    executor: E,
    artifact: &CompiledArtifact,
) -> Result<Artifact, sqlx::Error> {
    sqlx::query_as::<_, Artifact>(&format!(
        "INSERT INTO artifacts (project_id, manifest, data, sha256, size_bytes, compiler_version)
        VALUES ($1, $2, $3, $4, $5, $6)
        RETURNING {COLUMNS}"
    ))
    .bind(artifact.project_id)
    .bind(&artifact.manifest)
    .bind(&artifact.data)
    .bind(&artifact.sha256)
    .bind(artifact.data.len() as i64)
    .bind(&artifact.compiler_version)
    .fetch_one(executor)
    .await
}

/// Repository for artifact operations.
#[derive(Clone)]
pub struct ArtifactsRepository {
    pool: PgPool,
}

impl ArtifactsRepository {
    /// Create a new artifacts repository.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Store an artifact with no compilation, as tests set one up.
    #[cfg(test)]
    pub async fn create(
        &self,
        project_id: Option<Uuid>,
        manifest: serde_json::Value,
        data: Vec<u8>,
        sha256: &str,
        compiler_version: &str,
    ) -> Result<Artifact, sqlx::Error> {
        insert(
            &self.pool,
            &CompiledArtifact {
                project_id,
                manifest,
                data,
                sha256: sha256.to_string(),
                compiler_version: compiler_version.to_string(),
                specs: Vec::new(),
            },
        )
        .await
    }

    /// Store the artifact a compilation produced, link it to the spec
    /// revisions it was built from, and mark the compilation succeeded with
    /// its warnings, in one transaction: an artifact is stored only with its
    /// compilation succeeded.
    pub async fn record_compilation(
        &self,
        compilation_id: Uuid,
        artifact: &CompiledArtifact,
        warnings: serde_json::Value,
    ) -> Result<Artifact, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let stored = insert(&mut *tx, artifact).await?;
        for (spec_id, revision) in &artifact.specs {
            sqlx::query(
                "INSERT INTO artifact_specs (artifact_id, spec_id, spec_revision)
                VALUES ($1, $2, $3)
                ON CONFLICT (artifact_id, spec_id) DO NOTHING",
            )
            .bind(stored.id)
            .bind(spec_id)
            .bind(revision)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "UPDATE compilations
            SET status = 'succeeded', artifact_id = $2, warnings = $3, completed_at = $4
            WHERE id = $1",
        )
        .bind(compilation_id)
        .bind(stored.id)
        .bind(&warnings)
        .bind(chrono::Utc::now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        crate::metrics::metrics().compilation(true);
        Ok(stored)
    }

    /// List all artifacts.
    pub async fn list(&self, page: Page) -> Result<Vec<Artifact>, sqlx::Error> {
        sqlx::query_as::<_, Artifact>(&format!(
            "SELECT {COLUMNS} FROM artifacts ORDER BY compiled_at DESC, id LIMIT $1 OFFSET $2"
        ))
        .bind(page.limit)
        .bind(page.offset)
        .fetch_all(&self.pool)
        .await
    }

    /// List artifacts for a project.
    pub async fn list_for_project(
        &self,
        project_id: Uuid,
        page: Page,
    ) -> Result<Vec<Artifact>, sqlx::Error> {
        sqlx::query_as::<_, Artifact>(
            &format!(
                "SELECT {COLUMNS} FROM artifacts WHERE project_id = $1 ORDER BY compiled_at DESC, id LIMIT $2 OFFSET $3"
            ),
        )
        .bind(project_id)
        .bind(page.limit)
        .bind(page.offset)
        .fetch_all(&self.pool)
        .await
    }

    /// Get an artifact by ID (metadata only).
    pub async fn get(&self, id: Uuid) -> Result<Option<Artifact>, sqlx::Error> {
        sqlx::query_as::<_, Artifact>(&format!("SELECT {COLUMNS} FROM artifacts WHERE id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await
    }

    /// Get the binary data of an artifact for download.
    pub async fn get_data(&self, id: Uuid) -> Result<Option<Vec<u8>>, sqlx::Error> {
        let row: Option<(Vec<u8>,)> = sqlx::query_as("SELECT data FROM artifacts WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(data,)| data))
    }

    /// Check if any artifact's manifest references a given plugin name+version.
    pub async fn plugin_is_referenced(
        &self,
        name: &str,
        version: &str,
    ) -> Result<bool, sqlx::Error> {
        // The artifact manifest is JSONB with a `plugins` array of objects
        // containing `name` and `version` fields. Use the @> containment operator.
        let exists: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM artifacts
                WHERE manifest->'plugins' @> jsonb_build_array(
                    jsonb_build_object('name', $1::text, 'version', $2::text)
                )
            )
            "#,
        )
        .bind(name)
        .bind(version)
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }

    /// Delete an artifact.
    pub async fn delete(&self, id: Uuid) -> Result<bool, sqlx::Error> {
        let result = sqlx::query("DELETE FROM artifacts WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}
