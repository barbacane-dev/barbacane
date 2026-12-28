//! Shared types for message broker dispatch (Kafka, NATS).
//!
//! Defines the common message, result, and error types used by both
//! `KafkaPublisher` and `NatsPublisher` host functions.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use thiserror::Error;

/// Errors from broker operations.
#[derive(Debug, Error)]
pub enum BrokerError {
    #[error("broker not configured")]
    NotConfigured,

    #[error("connection failed: {0}")]
    ConnectionFailed(String),

    #[error("publish failed: {0}")]
    PublishFailed(String),

    #[error("invalid message: {0}")]
    InvalidMessage(String),

    #[error("timeout")]
    Timeout,

    #[error("broker target blocked by SSRF policy: {0}")]
    Blocked(String),
}

/// Split a broker address into its host and port, stripping any `scheme://`
/// prefix and IPv6 brackets. Used to feed the SSRF guard. Falls back to
/// `default_port` when no port is present.
pub(crate) fn split_host_port(addr: &str, default_port: u16) -> (String, u16) {
    // Drop a leading scheme such as `nats://` or `tls://`.
    let addr = addr
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(addr)
        .trim();
    // Drop any path/query that may follow the authority.
    let authority = addr
        .split(['/', '?'])
        .next()
        .unwrap_or(addr)
        .trim_end_matches('.');

    // Bracketed IPv6: [::1]:4222 or [::1]
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((host, after)) = rest.split_once(']') {
            let port = after
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(default_port);
            return (host.to_string(), port);
        }
    }

    // host:port — but only treat the last colon as a port separator when what
    // follows parses as a port (avoids mangling a bare unbracketed IPv6).
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if let Ok(port) = port_str.parse::<u16>() {
            return (host.to_string(), port);
        }
    }

    (authority.to_string(), default_port)
}

/// A message to publish to a broker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerMessage {
    /// Broker URL (e.g., nats://localhost:4222 or kafka:9092).
    /// Provided per-message by the plugin from its dispatcher config.
    #[serde(default)]
    pub url: Option<String>,

    /// Topic (Kafka) or subject (NATS).
    pub topic: String,

    /// Message key (optional, used for partitioning in Kafka).
    #[serde(default)]
    pub key: Option<String>,

    /// Message payload, as text.
    pub payload: String,

    /// Message payload as base64, for bytes that are not UTF-8. When set, it is
    /// the payload and `payload` is ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_base64: Option<String>,

    /// Message headers/metadata.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,

    /// Connect to the Kafka brokers over TLS. A NATS broker takes a
    /// `tls://` URL instead.
    #[serde(default)]
    pub tls: bool,
}

impl BrokerMessage {
    /// The bytes to publish: `payload_base64` decoded when set, `payload`
    /// otherwise.
    pub fn payload_bytes(&self) -> Result<Vec<u8>, String> {
        match &self.payload_base64 {
            Some(encoded) => {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .map_err(|e| format!("payload_base64 is not base64: {e}"))
            }
            None => Ok(self.payload.as_bytes().to_vec()),
        }
    }
}

/// Result of a publish operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishResult {
    /// Whether the publish succeeded.
    pub success: bool,

    /// Error message if publish failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,

    /// Topic/subject the message was published to.
    pub topic: String,

    /// Partition the message was published to (Kafka only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partition: Option<i32>,

    /// Offset of the published message (Kafka only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,
}

impl PublishResult {
    /// Create a successful publish result.
    pub fn success(topic: String) -> Self {
        Self {
            success: true,
            error: None,
            topic,
            partition: None,
            offset: None,
        }
    }

    /// Create a failed publish result.
    pub fn failure(topic: String, error: String) -> Self {
        Self {
            success: false,
            error: Some(error),
            topic,
            partition: None,
            offset: None,
        }
    }
}

/// Broker connections by key, at most `capacity` of them, shared by every
/// plugin. A full cache drops the connection used least recently to make
/// room, so a plugin that publishes to many brokers costs the others a new
/// connection, never a refused one. A dropped connection stays usable by
/// whoever holds it.
pub(crate) struct ConnectionCache<C> {
    entries: HashMap<String, (C, u64)>,
    capacity: usize,
    uses: u64,
}

impl<C: Clone> ConnectionCache<C> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
            uses: 0,
        }
    }

    /// The connection cached for `key`, which becomes the most recently used.
    pub(crate) fn get(&mut self, key: &str) -> Option<C> {
        self.uses += 1;
        let (connection, used) = self.entries.get_mut(key)?;
        *used = self.uses;
        Some(connection.clone())
    }

    /// Cache `connection` for `key`, dropping the least recently used entry
    /// when the cache is full.
    pub(crate) fn insert(&mut self, key: String, connection: C) {
        if self.entries.len() >= self.capacity && !self.entries.contains_key(&key) {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            }
        }
        self.uses += 1;
        self.entries.insert(key, (connection, self.uses));
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full cache makes room for a new connection by dropping the one used
    /// least recently; it never refuses one.
    #[test]
    fn a_full_connection_cache_drops_the_least_recently_used() {
        let mut cache = ConnectionCache::new(2);
        cache.insert("a".to_string(), 1);
        cache.insert("b".to_string(), 2);
        assert_eq!(cache.get("a"), Some(1));
        cache.insert("c".to_string(), 3);
        assert_eq!(cache.len(), 2);
        assert!(
            cache.contains("a") && cache.contains("c"),
            "b was used least recently"
        );
        // Replacing a cached key drops nothing.
        cache.insert("c".to_string(), 4);
        assert_eq!(
            (cache.len(), cache.get("a"), cache.get("c")),
            (2, Some(1), Some(4))
        );
    }

    /// `payload_base64` carries bytes that are not UTF-8; without it the text
    /// payload is sent.
    #[test]
    fn the_payload_is_the_base64_bytes_when_set() {
        let text: BrokerMessage = serde_json::from_str(r#"{"topic":"t","payload":"hi"}"#).unwrap();
        assert_eq!(text.payload_bytes().unwrap(), b"hi");

        let binary: BrokerMessage =
            serde_json::from_str(r#"{"topic":"t","payload":"","payload_base64":"/wA="}"#).unwrap();
        assert_eq!(binary.payload_bytes().unwrap(), [0xff, 0x00]);

        let invalid: BrokerMessage =
            serde_json::from_str(r#"{"topic":"t","payload":"","payload_base64":"%%"}"#).unwrap();
        assert!(invalid.payload_bytes().is_err());
    }

    #[test]
    fn broker_message_url_roundtrip() {
        let message = BrokerMessage {
            url: Some("nats://localhost:4222".to_string()),
            topic: "test.subject".to_string(),
            key: None,
            payload: r#"{"data":"hello"}"#.to_string(),
            payload_base64: None,
            headers: BTreeMap::new(),
            tls: false,
        };

        let json = serde_json::to_string(&message).unwrap();
        let deserialized: BrokerMessage = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.url, Some("nats://localhost:4222".to_string()));
        assert_eq!(deserialized.topic, "test.subject");
        assert_eq!(deserialized.payload, r#"{"data":"hello"}"#);
    }

    #[test]
    fn broker_message_url_absent() {
        let json = r#"{"topic":"events","payload":"{}"}"#;
        let message: BrokerMessage = serde_json::from_str(json).unwrap();
        assert!(message.url.is_none());
        assert_eq!(message.topic, "events");
    }

    #[test]
    fn broker_message_with_key_and_headers() {
        let mut headers = BTreeMap::new();
        headers.insert("x-request-id".to_string(), "req-123".to_string());
        headers.insert("x-trace-id".to_string(), "trace-456".to_string());

        let message = BrokerMessage {
            url: Some("kafka:9092".to_string()),
            topic: "orders.placed".to_string(),
            key: Some("order-789".to_string()),
            payload: r#"{"orderId":"789"}"#.to_string(),
            payload_base64: None,
            headers,
            tls: false,
        };

        let json = serde_json::to_string(&message).unwrap();
        let deserialized: BrokerMessage = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.key, Some("order-789".to_string()));
        assert_eq!(deserialized.headers.len(), 2);
        assert_eq!(deserialized.headers["x-request-id"], "req-123");
        assert_eq!(deserialized.headers["x-trace-id"], "trace-456");
    }

    #[test]
    fn broker_message_key_defaults_to_none() {
        let json = r#"{"topic":"events","payload":"{}"}"#;
        let message: BrokerMessage = serde_json::from_str(json).unwrap();
        assert!(message.key.is_none());
        assert!(message.headers.is_empty());
    }

    #[test]
    fn publish_result_success_constructor() {
        let result = PublishResult::success("orders.placed".to_string());
        assert!(result.success);
        assert!(result.error.is_none());
        assert_eq!(result.topic, "orders.placed");
        assert!(result.partition.is_none());
        assert!(result.offset.is_none());
    }

    #[test]
    fn publish_result_failure_constructor() {
        let result = PublishResult::failure(
            "orders.placed".to_string(),
            "connection refused".to_string(),
        );
        assert!(!result.success);
        assert_eq!(result.error, Some("connection refused".to_string()));
        assert_eq!(result.topic, "orders.placed");
    }

    #[test]
    fn publish_result_success_serialization_skips_optional() {
        let result = PublishResult::success("events".to_string());
        let json = serde_json::to_string(&result).unwrap();

        // skip_serializing_if should omit error, partition, and offset
        assert!(!json.contains("error"));
        assert!(!json.contains("partition"));
        assert!(!json.contains("offset"));
        assert!(json.contains(r#""success":true"#));
    }

    #[test]
    fn publish_result_failure_serialization_includes_error() {
        let result = PublishResult::failure("events".to_string(), "timeout".to_string());
        let json = serde_json::to_string(&result).unwrap();

        assert!(json.contains(r#""error":"timeout""#));
        assert!(json.contains(r#""success":false"#));
    }

    #[test]
    fn publish_result_with_kafka_metadata_roundtrip() {
        let result = PublishResult {
            success: true,
            error: None,
            topic: "orders".to_string(),
            partition: Some(3),
            offset: Some(42),
        };

        let json = serde_json::to_string(&result).unwrap();
        let deserialized: PublishResult = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.partition, Some(3));
        assert_eq!(deserialized.offset, Some(42));
    }

    #[test]
    fn split_host_port_variants() {
        assert_eq!(split_host_port("kafka:9092", 9092), ("kafka".into(), 9092));
        assert_eq!(
            split_host_port("nats://example.com:4222", 4222),
            ("example.com".into(), 4222)
        );
        assert_eq!(
            split_host_port("broker.internal", 9092),
            ("broker.internal".into(), 9092)
        );
        assert_eq!(split_host_port("[::1]:4222", 4222), ("::1".into(), 4222));
        assert_eq!(split_host_port("[fe80::1]", 4222), ("fe80::1".into(), 4222));
        assert_eq!(
            split_host_port("tls://10.0.0.1:9093/path", 9092),
            ("10.0.0.1".into(), 9093)
        );
        // Bare IPv6 without brackets: no colon is treated as a port.
        assert_eq!(
            split_host_port("169.254.169.254:9092", 9092),
            ("169.254.169.254".into(), 9092)
        );
    }

    #[test]
    fn broker_error_display() {
        assert_eq!(
            BrokerError::NotConfigured.to_string(),
            "broker not configured"
        );
        assert_eq!(BrokerError::Timeout.to_string(), "timeout");
        assert_eq!(
            BrokerError::ConnectionFailed("refused".to_string()).to_string(),
            "connection failed: refused"
        );
        assert_eq!(
            BrokerError::PublishFailed("full".to_string()).to_string(),
            "publish failed: full"
        );
        assert_eq!(
            BrokerError::InvalidMessage("bad json".to_string()).to_string(),
            "invalid message: bad json"
        );
    }
}
