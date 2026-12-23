//! Data planes repository for managing connected data plane records.

use super::Page;
use sqlx::PgPool;
use uuid::Uuid;

use super::models::{DataPlane, NewDataPlane};

/// The offline data-plane records a project keeps, the most recent first.
pub const MAX_OFFLINE_PER_PROJECT: i64 = 256;

/// Repository for data plane CRUD operations.
#[derive(Clone)]
pub struct DataPlanesRepository {
    pool: PgPool,
}

impl DataPlanesRepository {
    /// Create a new repository instance.
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Create a new data plane record (used when a data plane connects).
    ///
    /// The project keeps its [`MAX_OFFLINE_PER_PROJECT`] most recent offline
    /// records and no more: each registration stores a record, so a key holder
    /// registering in a loop would otherwise grow the table until the 24-hour
    /// retention sweep. Online records are bounded by the project's sessions.
    pub async fn create(&self, data_plane: NewDataPlane) -> Result<DataPlane, sqlx::Error> {
        sqlx::query_as::<_, DataPlane>(
            r#"
            WITH pruned AS (
                DELETE FROM data_planes
                WHERE id IN (
                    SELECT id FROM data_planes
                    WHERE project_id = $1 AND status = 'offline'
                    ORDER BY COALESCE(last_seen, connected_at, created_at) DESC
                    OFFSET $5
                )
            )
            INSERT INTO data_planes (project_id, name, artifact_id, status, connected_at, metadata)
            VALUES ($1, $2, $3, 'online', NOW(), $4)
            RETURNING *
            "#,
        )
        .bind(data_plane.project_id)
        .bind(&data_plane.name)
        .bind(data_plane.artifact_id)
        .bind(&data_plane.metadata)
        .bind(MAX_OFFLINE_PER_PROJECT)
        .fetch_one(&self.pool)
        .await
    }

    /// Get a data plane by ID.
    pub async fn get(&self, id: Uuid) -> Result<Option<DataPlane>, sqlx::Error> {
        sqlx::query_as::<_, DataPlane>("SELECT * FROM data_planes WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
    }

    /// List all data planes for a project.
    pub async fn list_for_project(
        &self,
        project_id: Uuid,
        page: Page,
    ) -> Result<Vec<DataPlane>, sqlx::Error> {
        sqlx::query_as::<_, DataPlane>(
            "SELECT * FROM data_planes WHERE project_id = $1 ORDER BY created_at DESC, id LIMIT $2 OFFSET $3",
        )
        .bind(project_id)
        .bind(page.limit)
        .bind(page.offset)
        .fetch_all(&self.pool)
        .await
    }

    /// Update last_seen timestamp (called on heartbeat). A data plane the
    /// stale sweep took offline is online again: its session is open.
    pub async fn update_last_seen(&self, id: Uuid) -> Result<Option<DataPlane>, sqlx::Error> {
        sqlx::query_as::<_, DataPlane>(
            r#"
            UPDATE data_planes
            SET last_seen = NOW(),
                status = CASE WHEN status = 'offline' THEN 'online' ELSE status END
            WHERE id = $1
            RETURNING *
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
    }

    /// Update the artifact ID (called on a heartbeat naming the artifact the
    /// data plane runs). A data plane the stale sweep took offline is online
    /// again: its session is open.
    pub async fn update_artifact(
        &self,
        id: Uuid,
        artifact_id: Uuid,
    ) -> Result<Option<DataPlane>, sqlx::Error> {
        sqlx::query_as::<_, DataPlane>(
            r#"
            UPDATE data_planes
            SET artifact_id = $2, last_seen = NOW(),
                status = CASE WHEN status = 'offline' THEN 'online' ELSE status END
            WHERE id = $1
            RETURNING *
            "#,
        )
        .bind(id)
        .bind(artifact_id)
        .fetch_optional(&self.pool)
        .await
    }

    /// Mark a data plane as offline (called when connection drops).
    pub async fn mark_offline(&self, id: Uuid) -> Result<Option<DataPlane>, sqlx::Error> {
        sqlx::query_as::<_, DataPlane>(
            r#"
            UPDATE data_planes
            SET status = 'offline', last_seen = NOW()
            WHERE id = $1
            RETURNING *
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
    }

    /// Mark the project's connected data planes as loading a deployment; the
    /// refusal of an earlier one no longer applies.
    pub async fn mark_deploying(&self, project_id: Uuid) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE data_planes SET status = 'deploying', deploy_error = NULL WHERE project_id = $1 AND status = 'online'",
        )
        .bind(project_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Mark one data plane as loading a deployment; the refusal of an earlier
    /// one no longer applies.
    pub async fn mark_one_deploying(&self, id: Uuid) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE data_planes SET status = 'deploying', deploy_error = NULL WHERE id = $1 AND status <> 'offline'",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record the outcome of a deployment a data plane was sent: on success
    /// it runs `artifact_id`; on failure it keeps its artifact and `error`
    /// says why. Either way it is online again.
    pub async fn record_deploy_result(
        &self,
        id: Uuid,
        artifact_id: Option<Uuid>,
        error: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            UPDATE data_planes
            SET status = CASE WHEN status = 'offline' THEN status ELSE 'online' END,
                artifact_id = COALESCE($2, artifact_id),
                deploy_error = $3,
                last_seen = NOW()
            WHERE id = $1
            "#,
        )
        .bind(id)
        .bind(artifact_id)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Delete a data plane record.
    pub async fn delete(&self, id: Uuid) -> Result<bool, sqlx::Error> {
        let result = sqlx::query("DELETE FROM data_planes WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Mark every connected data plane (`online` or `deploying`) offline.
    ///
    /// Called on startup since the in-memory connection manager is empty
    /// and no WebSocket connections exist yet.
    pub async fn mark_all_offline(&self) -> Result<u64, sqlx::Error> {
        let result = sqlx::query(
            r#"
            UPDATE data_planes
            SET status = 'offline', last_seen = NOW()
            WHERE status <> 'offline'
            "#,
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Mark offline the connected data planes not seen in the last N minutes,
    /// by the database's clock, which wrote `last_seen`.
    pub async fn mark_stale_offline(&self, stale_minutes: i64) -> Result<u64, sqlx::Error> {
        let result = sqlx::query(
            r#"
            UPDATE data_planes
            SET status = 'offline'
            WHERE status <> 'offline' AND last_seen < NOW() - make_interval(mins => $1::int)
            "#,
        )
        .bind(stale_minutes)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Hard-delete data planes that have been offline beyond the retention
    /// window. Each WebSocket registration INSERTs a new row that is only marked
    /// offline (never deleted) on disconnect, so a client holding a valid
    /// `data-plane:connect` key could loop connect/register/disconnect and grow
    /// the table without bound. Reaping long-offline rows bounds that growth to
    /// roughly (reconnect rate x retention window).
    pub async fn delete_offline_older_than(
        &self,
        retention_minutes: i64,
    ) -> Result<u64, sqlx::Error> {
        let result = sqlx::query(
            r#"
            DELETE FROM data_planes
            WHERE status = 'offline' AND last_seen < NOW() - make_interval(mins => $1::int)
            "#,
        )
        .bind(retention_minutes)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Update the artifact hash reported by a data plane and reset drift status.
    pub async fn update_artifact_hash(
        &self,
        id: Uuid,
        artifact_hash: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            UPDATE data_planes
            SET artifact_hash = $2, drift_detected = false, last_seen = NOW()
            WHERE id = $1
            "#,
        )
        .bind(id)
        .bind(artifact_hash)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Set the drift detection status for a data plane.
    pub async fn set_drift_status(&self, id: Uuid, detected: bool) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            UPDATE data_planes
            SET drift_detected = $2
            WHERE id = $1
            "#,
        )
        .bind(id)
        .bind(detected)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The artifact hash a data plane should report: that of its project's
    /// deployment, `None` while the project has none.
    pub async fn get_expected_artifact_hash(
        &self,
        data_plane_id: Uuid,
    ) -> Result<Option<String>, sqlx::Error> {
        let result: Option<(Option<String>,)> = sqlx::query_as(
            r#"
            SELECT a.manifest->>'artifact_hash' as artifact_hash
            FROM data_planes dp
            JOIN projects p ON p.id = dp.project_id
            JOIN artifacts a ON a.id = p.deployed_artifact_id
            WHERE dp.id = $1
            "#,
        )
        .bind(data_plane_id)
        .fetch_optional(&self.pool)
        .await?;

        Ok(result.and_then(|(hash,)| hash))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewProject, ProjectsRepository};

    /// A key registering in a loop does not grow the project's records past
    /// the offline ones it keeps and those online.
    #[tokio::test]
    async fn a_project_keeps_a_bounded_number_of_offline_records() {
        let Some(pool) = crate::api::test_pool().await else {
            eprintln!("skip: no database");
            return;
        };
        let project = ProjectsRepository::new(pool.clone())
            .create(NewProject {
                name: format!("records-{}", Uuid::new_v4().simple()),
                description: None,
            })
            .await
            .expect("project");
        let repo = DataPlanesRepository::new(pool.clone());
        let registrations = MAX_OFFLINE_PER_PROJECT + 40;
        for i in 0..registrations {
            let record = repo
                .create(NewDataPlane {
                    project_id: project.id,
                    name: Some(format!("flood-{i}")),
                    artifact_id: None,
                    metadata: serde_json::json!({}),
                })
                .await
                .expect("data plane");
            repo.mark_offline(record.id).await.expect("offline");
        }
        let (stored,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM data_planes WHERE project_id = $1")
                .bind(project.id)
                .fetch_one(&pool)
                .await
                .expect("count");
        assert!(
            stored <= MAX_OFFLINE_PER_PROJECT + 1,
            "{registrations} registrations left {stored} records"
        );
    }

    /// A new deployment clears the refusal of the one before, so `deploy
    /// --wait` does not stop on it.
    #[tokio::test]
    async fn a_new_deployment_clears_the_last_refusal() {
        let Some(pool) = crate::api::test_pool().await else {
            eprintln!("skip: no database");
            return;
        };
        let project = ProjectsRepository::new(pool.clone())
            .create(NewProject {
                name: format!("refusal-{}", Uuid::new_v4().simple()),
                description: None,
            })
            .await
            .expect("project");
        let repo = DataPlanesRepository::new(pool.clone());
        let plane = repo
            .create(NewDataPlane {
                project_id: project.id,
                name: None,
                artifact_id: None,
                metadata: serde_json::json!({}),
            })
            .await
            .expect("data plane");
        let error = || async {
            repo.get(plane.id)
                .await
                .expect("get")
                .expect("row")
                .deploy_error
        };

        repo.record_deploy_result(plane.id, None, Some("signature"))
            .await
            .expect("refused");
        assert_eq!(error().await.as_deref(), Some("signature"));
        repo.mark_deploying(project.id).await.expect("deploying");
        assert_eq!(error().await, None);

        repo.record_deploy_result(plane.id, None, Some("signature"))
            .await
            .expect("refused");
        repo.mark_one_deploying(plane.id).await.expect("deploying");
        assert_eq!(error().await, None);
    }

    /// A data plane left `deploying` when the control plane stopped is not
    /// connected any more: the start-up and stale sweeps take it offline, as
    /// they take an `online` one, so `deploy --wait` does not wait on it.
    #[tokio::test]
    async fn the_sweeps_take_a_deploying_data_plane_offline() {
        let Some(pool) = crate::api::test_pool().await else {
            eprintln!("skip: no database");
            return;
        };
        let project = ProjectsRepository::new(pool.clone())
            .create(NewProject {
                name: format!("sweep-{}", Uuid::new_v4().simple()),
                description: None,
            })
            .await
            .expect("project");
        let repo = DataPlanesRepository::new(pool.clone());
        let register = || NewDataPlane {
            project_id: project.id,
            name: None,
            artifact_id: None,
            metadata: serde_json::json!({}),
        };

        let at_start = repo.create(register()).await.expect("data plane");
        repo.mark_deploying(project.id).await.expect("deploying");
        repo.mark_all_offline().await.expect("sweep");
        let status = repo
            .get(at_start.id)
            .await
            .expect("get")
            .expect("row")
            .status;
        assert_eq!(status, "offline");

        let stale = repo.create(register()).await.expect("data plane");
        repo.mark_deploying(project.id).await.expect("deploying");
        sqlx::query("UPDATE data_planes SET last_seen = NOW() - INTERVAL '1 hour' WHERE id = $1")
            .bind(stale.id)
            .execute(&pool)
            .await
            .expect("age it");
        repo.mark_stale_offline(5).await.expect("sweep");
        let status = repo.get(stale.id).await.expect("get").expect("row").status;
        assert_eq!(status, "offline");
    }

    /// A heartbeat from a data plane the stale sweep took offline brings it
    /// back online, since its session is open; a `deploying` one stays so.
    #[tokio::test]
    async fn a_heartbeat_brings_a_swept_data_plane_back_online() {
        let Some(pool) = crate::api::test_pool().await else {
            eprintln!("skip: no database");
            return;
        };
        let project = ProjectsRepository::new(pool.clone())
            .create(NewProject {
                name: format!("heartbeat-{}", Uuid::new_v4().simple()),
                description: None,
            })
            .await
            .expect("project");
        let repo = DataPlanesRepository::new(pool.clone());
        let plane = repo
            .create(NewDataPlane {
                project_id: project.id,
                name: None,
                artifact_id: None,
                metadata: serde_json::json!({}),
            })
            .await
            .expect("data plane");
        let artifact = crate::db::ArtifactsRepository::new(pool.clone())
            .create(
                Some(project.id),
                serde_json::json!({}),
                vec![0],
                "0",
                "1.0.0",
            )
            .await
            .expect("artifact");
        let status = || async { repo.get(plane.id).await.expect("get").expect("row").status };
        let sweep = || async {
            sqlx::query(
                "UPDATE data_planes SET last_seen = NOW() - INTERVAL '1 hour' WHERE id = $1",
            )
            .bind(plane.id)
            .execute(&pool)
            .await
            .expect("age it");
            repo.mark_stale_offline(5).await.expect("sweep");
            assert_eq!(status().await, "offline");
        };

        sweep().await;
        repo.update_last_seen(plane.id).await.expect("heartbeat");
        assert_eq!(status().await, "online");

        sweep().await;
        repo.update_artifact(plane.id, artifact.id)
            .await
            .expect("heartbeat with its artifact");
        assert_eq!(status().await, "online");

        repo.mark_deploying(project.id).await.expect("deploying");
        repo.update_last_seen(plane.id).await.expect("heartbeat");
        assert_eq!(status().await, "deploying");
    }
}
