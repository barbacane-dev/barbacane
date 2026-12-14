//! Database models for the control plane.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

/// A project record - the core organizing entity.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The artifact the last deploy named, which every data plane of the
    /// project is sent when it registers.
    pub deployed_artifact_id: Option<Uuid>,
    /// When it was deployed.
    pub deployed_at: Option<DateTime<Utc>>,
    /// The number of the last deploy; each deploy takes the next.
    #[serde(skip_serializing)]
    pub deployment_sequence: i64,
    /// The signature data planes check over the project, the number and the
    /// artifact (hex), when the control plane has a signing key.
    #[serde(skip_serializing)]
    pub deployment_signature: Option<String>,
}

/// Input for creating a new project.
#[derive(Debug, Clone, Deserialize)]
pub struct NewProject {
    pub name: String,
    pub description: Option<String>,
}

/// Input for updating a project.
#[derive(Debug, Clone, Deserialize)]
pub struct UpdateProject {
    pub name: Option<String>,
    /// `None` (missing) = no change, `Some(None)` (null) = clear.
    #[serde(default, deserialize_with = "present")]
    pub description: Option<Option<String>>,
}

/// A field that is present: `Some` of its value, `null` included, which plain
/// `Option<Option<T>>` reads as missing. A missing field takes the `default`,
/// `None`.
pub(crate) fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Project plugin configuration - per-project plugin settings.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ProjectPluginConfig {
    pub id: Uuid,
    pub project_id: Uuid,
    pub plugin_name: String,
    pub plugin_version: String,
    pub enabled: bool,
    /// Limits replacing the plugin's own, key by key; `None` sets none.
    pub limits: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Input for adding a plugin to a project.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProjectPluginConfig {
    pub plugin_name: String,
    pub plugin_version: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Limits replacing the plugin's own, key by key.
    #[serde(default)]
    pub limits: Option<serde_json::Value>,
}

fn default_enabled() -> bool {
    true
}

/// Input for updating a project plugin configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateProjectPluginConfig {
    pub plugin_version: Option<String>,
    pub enabled: Option<bool>,
    /// New limits; an empty object removes them.
    pub limits: Option<serde_json::Value>,
}

/// A spec metadata record.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Spec {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub current_sha256: String,
    pub spec_type: String,
    pub spec_version: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A spec revision record with content.
#[derive(Debug, Clone, FromRow)]
pub struct SpecRevision {
    /// Internal PK — populated by sqlx but not needed in application code.
    #[sqlx(rename = "id")]
    pub _id: Uuid,
    /// FK to parent spec — populated by sqlx but not needed in application code.
    #[sqlx(rename = "spec_id")]
    pub _spec_id: Uuid,
    pub revision: i32,
    pub sha256: String,
    pub content: Vec<u8>,
    pub filename: String,
    pub created_at: DateTime<Utc>,
}

/// Revision summary without content (for history listing).
#[derive(Debug, Clone, Serialize)]
pub struct SpecRevisionSummary {
    pub revision: i32,
    pub sha256: String,
    pub filename: String,
    pub created_at: DateTime<Utc>,
}

/// A plugin registry entry.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Plugin {
    pub name: String,
    pub version: String,
    pub plugin_type: String,
    pub description: Option<String>,
    pub capabilities: serde_json::Value,
    pub config_schema: serde_json::Value,
    pub sha256: String,
    pub registered_at: DateTime<Utc>,
}

/// Plugin data needed for WASM bundle assembly (type + binary only).
#[derive(Debug, Clone, FromRow)]
pub struct PluginWithBinary {
    pub name: String,
    pub version: String,
    pub plugin_type: String,
    pub wasm_binary: Vec<u8>,
}

/// A compiled artifact record.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Artifact {
    pub id: Uuid,
    pub project_id: Option<Uuid>,
    pub manifest: serde_json::Value,
    pub sha256: String,
    pub size_bytes: i64,
    pub compiler_version: String,
    pub compiled_at: DateTime<Utc>,
}

/// A compilation job record.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Compilation {
    pub id: Uuid,
    pub spec_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub status: String,
    pub production: bool,
    pub additional_specs: serde_json::Value,
    pub artifact_id: Option<Uuid>,
    pub errors: serde_json::Value,
    pub warnings: serde_json::Value,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

/// New spec input for creation.
#[derive(Debug, Clone, Deserialize)]
pub struct NewSpec {
    pub project_id: Uuid,
    pub name: String,
    pub spec_type: String,
    pub spec_version: String,
    pub sha256: String,
    pub content: Vec<u8>,
    pub filename: String,
}

/// New plugin input for registration.
#[derive(Debug, Clone, Deserialize)]
pub struct NewPlugin {
    pub name: String,
    pub version: String,
    pub plugin_type: String,
    pub description: Option<String>,
    pub capabilities: serde_json::Value,
    pub config_schema: serde_json::Value,
    pub wasm_binary: Vec<u8>,
    pub sha256: String,
}

// ============================================================================
// Data Plane Connection Models (M12)
// ============================================================================

/// A connected data plane record.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct DataPlane {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: Option<String>,
    pub artifact_id: Option<Uuid>,
    pub status: String,
    pub last_seen: Option<DateTime<Utc>>,
    pub connected_at: Option<DateTime<Utc>>,
    pub metadata: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub artifact_hash: Option<String>,
    pub drift_detected: bool,
    /// Why the data plane did not load the last artifact it was sent; `None`
    /// once it loads one.
    pub deploy_error: Option<String>,
}

/// Input for registering a data plane.
#[derive(Debug, Clone, Deserialize)]
pub struct NewDataPlane {
    pub project_id: Uuid,
    pub name: Option<String>,
    pub artifact_id: Option<Uuid>,
    #[serde(default = "default_metadata")]
    pub metadata: serde_json::Value,
}

fn default_metadata() -> serde_json::Value {
    serde_json::json!({})
}

/// An API key record.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ApiKey {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    #[serde(skip_serializing)]
    #[sqlx(rename = "key_hash")]
    pub _key_hash: String,
    pub key_prefix: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

/// Input for creating an API key.
#[derive(Debug, Clone, Deserialize)]
pub struct NewApiKey {
    pub name: String,
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

fn default_scopes() -> Vec<String> {
    vec!["data-plane:connect".to_string()]
}

/// Response when creating an API key (includes the full key once).
#[derive(Debug, Clone, Serialize)]
pub struct ApiKeyCreated {
    pub id: Uuid,
    pub name: String,
    pub key: String,
    pub key_prefix: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}
