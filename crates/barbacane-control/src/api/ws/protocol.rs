//! WebSocket protocol messages for data plane communication.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Messages sent from data plane to control plane.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DataPlaneMessage {
    /// Initial registration with authentication.
    Register {
        project_id: Uuid,
        api_key: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        artifact_id: Option<Uuid>,
        #[serde(default)]
        metadata: serde_json::Value,
    },
    /// Periodic heartbeat.
    Heartbeat {
        #[serde(default)]
        artifact_id: Option<Uuid>,
        #[serde(default)]
        artifact_hash: Option<String>,
        #[serde(default)]
        uptime_secs: u64,
        #[serde(default)]
        requests_total: u64,
    },
    /// Acknowledgment of artifact download.
    ArtifactDownloaded {
        artifact_id: Uuid,
        success: bool,
        #[serde(default)]
        error: Option<String>,
    },
}

/// Messages sent from control plane to data plane.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlPlaneMessage {
    /// Registration successful.
    Registered {
        data_plane_id: Uuid,
        heartbeat_interval_secs: u32,
    },
    /// Registration failed.
    RegistrationFailed { reason: String },
    /// New artifact available for download.
    ArtifactAvailable {
        artifact_id: Uuid,
        download_url: String,
        sha256: String,
        /// The deployment's number, which rises with each deploy of the
        /// project.
        sequence: u64,
        /// The signature over the project, `sequence`, `artifact_id` and
        /// `sha256` (hex), when the control plane has a signing key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    /// Heartbeat acknowledgment with drift detection status.
    HeartbeatAck { drift_detected: bool },
    /// The session ends. With `reconnect` false the data plane does not
    /// register again until it restarts.
    Disconnect { reason: String, reconnect: bool },
    /// Error message.
    Error { message: String },
}

/// Default heartbeat interval in seconds.
pub const DEFAULT_HEARTBEAT_INTERVAL_SECS: u32 = 30;

/// Largest WebSocket message, and frame, the control plane reads. Protocol
/// messages are small JSON documents; this bounds what an unregistered
/// socket can make the control plane buffer.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// Longest data-plane name stored.
pub const MAX_NAME_CHARS: usize = 128;

/// Longest API key accepted in a registration.
pub const MAX_API_KEY_CHARS: usize = 256;

/// Largest registration `metadata` document stored, as serialized JSON.
pub const MAX_METADATA_BYTES: usize = 4096;

/// Longest artifact hash accepted in a heartbeat (a SHA-256 is 64 hex digits).
pub const MAX_ARTIFACT_HASH_CHARS: usize = 128;

/// Whether a registration's fields fit what the control plane stores.
pub fn check_registration(
    api_key: &str,
    name: Option<&str>,
    metadata: &serde_json::Value,
) -> Result<(), &'static str> {
    if api_key.chars().count() > MAX_API_KEY_CHARS {
        return Err("api_key is too long");
    }
    if name.is_some_and(|name| name.chars().count() > MAX_NAME_CHARS) {
        return Err("name is too long");
    }
    if !(metadata.is_object() || metadata.is_null()) {
        return Err("metadata is not an object");
    }
    if metadata.to_string().len() > MAX_METADATA_BYTES {
        return Err("metadata is too large");
    }
    Ok(())
}

/// Whether a heartbeat's artifact hash fits what the control plane stores.
pub fn check_artifact_hash(artifact_hash: Option<&str>) -> Result<(), &'static str> {
    if artifact_hash.is_some_and(|hash| hash.chars().count() > MAX_ARTIFACT_HASH_CHARS) {
        return Err("artifact_hash is too long");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new message type fails to compile here: add it to the contract's
    /// `/ws/data-plane` description and to the instances below.
    fn every_variant(dp: DataPlaneMessage, cp: ControlPlaneMessage) {
        match dp {
            DataPlaneMessage::Register { .. }
            | DataPlaneMessage::Heartbeat { .. }
            | DataPlaneMessage::ArtifactDownloaded { .. } => {}
        }
        match cp {
            ControlPlaneMessage::Registered { .. }
            | ControlPlaneMessage::RegistrationFailed { .. }
            | ControlPlaneMessage::ArtifactAvailable { .. }
            | ControlPlaneMessage::HeartbeatAck { .. }
            | ControlPlaneMessage::Disconnect { .. }
            | ControlPlaneMessage::Error { .. } => {}
        }
    }

    /// The contract's `/ws/data-plane` description lists every message type
    /// of the protocol, and only those, each with the fields it carries.
    #[test]
    fn the_contract_lists_every_message_type() {
        let _ = every_variant;
        let id = Uuid::nil();
        let messages = [
            serde_json::to_value(DataPlaneMessage::Register {
                project_id: id,
                api_key: String::new(),
                name: None,
                artifact_id: None,
                metadata: serde_json::Value::Null,
            }),
            serde_json::to_value(DataPlaneMessage::Heartbeat {
                artifact_id: None,
                artifact_hash: None,
                uptime_secs: 0,
                requests_total: 0,
            }),
            serde_json::to_value(DataPlaneMessage::ArtifactDownloaded {
                artifact_id: id,
                success: true,
                error: None,
            }),
            serde_json::to_value(ControlPlaneMessage::Registered {
                data_plane_id: id,
                heartbeat_interval_secs: 30,
            }),
            serde_json::to_value(ControlPlaneMessage::RegistrationFailed {
                reason: String::new(),
            }),
            serde_json::to_value(ControlPlaneMessage::ArtifactAvailable {
                artifact_id: id,
                download_url: String::new(),
                sha256: String::new(),
                sequence: 1,
                signature: Some(String::new()),
            }),
            serde_json::to_value(ControlPlaneMessage::HeartbeatAck {
                drift_detected: false,
            }),
            serde_json::to_value(ControlPlaneMessage::Disconnect {
                reason: String::new(),
                reconnect: true,
            }),
            serde_json::to_value(ControlPlaneMessage::Error {
                message: String::new(),
            }),
        ];
        let fields = |message: &serde_json::Value| -> (String, Vec<String>) {
            let object = message.as_object().expect("an object");
            let mut keys: Vec<String> = object.keys().cloned().collect();
            keys.sort();
            (object["type"].as_str().expect("a type").to_string(), keys)
        };
        let produced: std::collections::BTreeMap<String, Vec<String>> = messages
            .into_iter()
            .map(|m| fields(&m.expect("JSON")))
            .collect();

        let contract: serde_json::Value =
            barbacane_compiler::yaml::from_str(include_str!("../../../openapi.yaml"))
                .expect("the contract");
        let description = contract["paths"]["/ws/data-plane"]["get"]["description"]
            .as_str()
            .expect("a description");
        // Each message is shown as a JSON example between backticks.
        let documented: std::collections::BTreeMap<String, Vec<String>> = description
            .match_indices("`{\"type\"")
            .map(|(at, _)| {
                let rest = &description[at + 1..];
                let example = &rest[..rest.find("}`").expect("a closing `}`") + 1];
                fields(&serde_json::from_str(example).expect("a JSON example"))
            })
            .collect();
        assert_eq!(documented, produced);
    }

    #[test]
    fn heartbeat_with_artifact_hash_deserialization() {
        let json = r#"{
            "type": "heartbeat",
            "artifact_hash": "sha256:abc123def",
            "uptime_secs": 3600,
            "requests_total": 500
        }"#;

        let msg: DataPlaneMessage = serde_json::from_str(json).unwrap();
        match msg {
            DataPlaneMessage::Heartbeat {
                artifact_hash,
                uptime_secs,
                ..
            } => {
                assert_eq!(artifact_hash, Some("sha256:abc123def".to_string()));
                assert_eq!(uptime_secs, 3600);
            }
            _ => panic!("Expected Heartbeat message"),
        }
    }

    #[test]
    fn heartbeat_without_artifact_hash_deserialization() {
        let json = r#"{
            "type": "heartbeat",
            "uptime_secs": 100,
            "requests_total": 0
        }"#;

        let msg: DataPlaneMessage = serde_json::from_str(json).unwrap();
        match msg {
            DataPlaneMessage::Heartbeat { artifact_hash, .. } => {
                assert!(artifact_hash.is_none());
            }
            _ => panic!("Expected Heartbeat message"),
        }
    }

    #[test]
    fn heartbeat_ack_drift_detected_serialization() {
        let msg = ControlPlaneMessage::HeartbeatAck {
            drift_detected: true,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"drift_detected\":true"));

        let msg = ControlPlaneMessage::HeartbeatAck {
            drift_detected: false,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"drift_detected\":false"));
    }

    #[test]
    fn heartbeat_ack_round_trip() {
        let original = ControlPlaneMessage::HeartbeatAck {
            drift_detected: true,
        };
        let json = serde_json::to_string(&original).unwrap();
        let deserialized: ControlPlaneMessage = serde_json::from_str(&json).unwrap();

        match deserialized {
            ControlPlaneMessage::HeartbeatAck { drift_detected } => {
                assert!(drift_detected);
            }
            _ => panic!("Expected HeartbeatAck"),
        }
    }
}

#[cfg(test)]
mod limit_tests {
    use super::*;

    #[test]
    fn a_registration_within_the_limits_is_accepted() {
        let metadata = serde_json::json!({"version": "1.0.0", "host": "dp-1"});
        assert_eq!(
            check_registration("bbk_abc", Some("edge-1"), &metadata),
            Ok(())
        );
        assert_eq!(
            check_registration("bbk_abc", None, &serde_json::Value::Null),
            Ok(())
        );
    }

    #[test]
    fn oversized_registration_fields_are_refused() {
        let ok = serde_json::Value::Null;
        assert!(check_registration(&"k".repeat(MAX_API_KEY_CHARS + 1), None, &ok).is_err());
        assert!(check_registration("bbk_abc", Some(&"n".repeat(MAX_NAME_CHARS + 1)), &ok).is_err());
        let big = serde_json::json!({ "pad": "x".repeat(MAX_METADATA_BYTES) });
        assert!(check_registration("bbk_abc", None, &big).is_err());
    }

    /// `metadata` is stored as an object: any other JSON value is refused.
    #[test]
    fn registration_metadata_that_is_not_an_object_is_refused() {
        for metadata in [
            serde_json::json!([1, 2]),
            serde_json::json!("text"),
            serde_json::json!(7),
            serde_json::json!(true),
        ] {
            assert_eq!(
                check_registration("bbk_abc", None, &metadata),
                Err("metadata is not an object"),
                "{metadata}"
            );
        }
    }

    #[test]
    fn an_oversized_artifact_hash_is_refused() {
        assert_eq!(check_artifact_hash(Some(&"a".repeat(64))), Ok(()));
        assert_eq!(check_artifact_hash(None), Ok(()));
        assert!(check_artifact_hash(Some(&"a".repeat(MAX_ARTIFACT_HASH_CHARS + 1))).is_err());
    }
}
