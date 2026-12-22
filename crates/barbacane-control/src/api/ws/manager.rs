//! Connection manager for tracking active WebSocket connections.

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{mpsc, watch, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use super::protocol::ControlPlaneMessage;

/// Default ceiling on concurrently handled WebSocket sessions, registered
/// and still registering.
pub const DEFAULT_MAX_SESSIONS: u32 = 1024;

/// Default ceiling on one project's concurrent sessions: the keys of 16
/// projects are needed to hold every session at the default total.
pub const DEFAULT_MAX_SESSIONS_PER_PROJECT: u32 = 64;

/// How many data-plane sessions the control plane serves at once, and how
/// many of them one project's data planes may hold, so one project's keys
/// cannot take every slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLimits {
    pub total: u32,
    pub per_project: u32,
}

impl Default for SessionLimits {
    fn default() -> Self {
        Self {
            total: DEFAULT_MAX_SESSIONS,
            per_project: DEFAULT_MAX_SESSIONS_PER_PROJECT,
        }
    }
}

impl SessionLimits {
    /// Limits where each is at least 1 and a project's share fits the total.
    pub fn new(total: u32, per_project: u32) -> Result<Self, String> {
        if total == 0 || per_project == 0 {
            return Err("session limits must be at least 1".to_string());
        }
        if per_project > total {
            return Err(format!(
                "a project's share of sessions ({per_project}) is above the total ({total})"
            ));
        }
        Ok(Self { total, per_project })
    }
}

/// The slots a session holds, released on drop: one of the control plane's,
/// one of its project's.
pub struct SessionSlot {
    _global: OwnedSemaphorePermit,
    _project: OwnedSemaphorePermit,
}

/// Why the control plane ends a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    /// The API key the data plane registered with was revoked.
    KeyRevoked,
    /// The API key was revoked or expired, as a periodic check found.
    KeyInactive,
    /// The data plane sent nothing for three heartbeat intervals.
    Silent,
    /// The data plane's record was deleted.
    Removed,
    /// The data plane's project was deleted, with its keys.
    ProjectDeleted,
    /// The control plane is shutting down.
    ShuttingDown,
}

impl SessionEnd {
    /// The reason sent in the `disconnect` message and the close frame.
    pub fn reason(self) -> &'static str {
        match self {
            Self::KeyRevoked => "API key revoked",
            Self::KeyInactive => "API key revoked or expired",
            Self::Silent => "no message from the data plane",
            Self::Removed => "data plane removed",
            Self::ProjectDeleted => "project deleted",
            Self::ShuttingDown => "control plane shutting down",
        }
    }

    /// Whether the data plane registers again: not once its record or its
    /// project is deleted.
    pub fn reconnect(self) -> bool {
        !matches!(self, Self::Removed | Self::ProjectDeleted)
    }
}

/// Information about a connected data plane.
#[derive(Debug, Clone)]
struct DataPlaneConnection {
    project_id: Uuid,
    /// The API key the data plane registered with.
    key_id: Uuid,
    tx: mpsc::Sender<ControlPlaneMessage>,
    /// Set to end the session, with the reason.
    close: Arc<watch::Sender<Option<SessionEnd>>>,
}

/// Manages active WebSocket connections to data planes.
#[derive(Debug)]
pub struct ConnectionManager {
    /// Active connections: data_plane_id -> connection info
    connections: DashMap<Uuid, DataPlaneConnection>,
    /// Index: project_id -> Vec<data_plane_id>
    project_connections: DashMap<Uuid, Vec<Uuid>>,
    /// Bounds concurrent WebSocket session handlers (pre-auth + registered).
    session_slots: Arc<Semaphore>,
    /// Bounds each project's share of them.
    project_slots: DashMap<Uuid, Arc<Semaphore>>,
    /// The sessions one project may hold.
    per_project: usize,
    /// How long a registered session may receive nothing before it is ended.
    silence_limit: std::time::Duration,
    /// How often a session rechecks its API key and its record.
    recheck_period: std::time::Duration,
    /// Per project, held from storing a deployment to sending it, so
    /// concurrent deploys reach the data planes in the order they were stored.
    deploy_locks: DashMap<Uuid, Arc<tokio::sync::Mutex<()>>>,
    /// How long a message may wait for room in a session's channel.
    send_timeout: std::time::Duration,
}

/// How long a message waits for room in a session's channel.
const SESSION_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Why a message did not reach a data plane.
#[derive(Debug, PartialEq, Eq)]
pub enum SendFailure {
    /// The data plane has no session.
    NotConnected,
    /// Its session took nothing for the send timeout, and was ended.
    NotReading,
}

impl std::fmt::Display for SendFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConnected => f.write_str("the data plane has no session"),
            Self::NotReading => f.write_str("the data plane reads nothing; its session was ended"),
        }
    }
}

impl Default for ConnectionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionManager {
    /// Create a new connection manager with the default session limits.
    pub fn new() -> Self {
        Self::with_session_limits(SessionLimits::default())
    }

    /// Create a new connection manager serving at most `limits` sessions.
    pub fn with_session_limits(limits: SessionLimits) -> Self {
        Self {
            connections: DashMap::new(),
            project_connections: DashMap::new(),
            session_slots: Arc::new(Semaphore::new(limits.total as usize)),
            project_slots: DashMap::new(),
            per_project: limits.per_project as usize,
            silence_limit: std::time::Duration::from_secs(
                3 * u64::from(super::protocol::DEFAULT_HEARTBEAT_INTERVAL_SECS),
            ),
            recheck_period: std::time::Duration::from_secs(u64::from(
                super::protocol::DEFAULT_HEARTBEAT_INTERVAL_SECS,
            )),
            deploy_locks: DashMap::new(),
            send_timeout: SESSION_SEND_TIMEOUT,
        }
    }

    /// A manager whose messages wait at most `send_timeout` for a session.
    #[cfg(test)]
    pub fn with_send_timeout(send_timeout: std::time::Duration) -> Self {
        Self {
            send_timeout,
            ..Self::new()
        }
    }

    /// The project's deploy lock: held while a deployment is stored and
    /// sent, so the data planes end on the deployment stored last.
    pub async fn deploy_lock(&self, project_id: Uuid) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = Arc::clone(&self.deploy_locks.entry(project_id).or_default());
        lock.lock_owned().await
    }

    /// A manager whose sessions end after `silence_limit` without a message.
    #[cfg(test)]
    pub fn with_silence_limit(silence_limit: std::time::Duration) -> Self {
        Self {
            silence_limit,
            ..Self::new()
        }
    }

    /// How long a registered session may receive nothing before it is ended:
    /// three heartbeat intervals.
    pub fn silence_limit(&self) -> std::time::Duration {
        self.silence_limit
    }

    /// A manager whose sessions recheck their key and record every `period`.
    #[cfg(test)]
    pub fn with_recheck_period(period: std::time::Duration) -> Self {
        Self {
            recheck_period: period,
            ..Self::new()
        }
    }

    /// How often a registered session rechecks its API key and its record:
    /// one heartbeat interval.
    pub fn recheck_period(&self) -> std::time::Duration {
        self.recheck_period
    }

    /// Try to reserve a slot for a new session of `project_id`, whose key the
    /// upgrade presented. Returns `None` when the project's share or the
    /// control plane's cap is reached, so the handler can shed load instead of
    /// letting sockets pile up. The slot is held for the session's lifetime
    /// and released on drop.
    pub fn try_acquire_session(&self, project_id: Uuid) -> Option<SessionSlot> {
        let project = Arc::clone(
            &self
                .project_slots
                .entry(project_id)
                .or_insert_with(|| Arc::new(Semaphore::new(self.per_project))),
        );
        let project = project.try_acquire_owned().ok()?;
        let global = Arc::clone(&self.session_slots).try_acquire_owned().ok()?;
        Some(SessionSlot {
            _global: global,
            _project: project,
        })
    }

    /// Register a new connection, authenticated with the API key `key_id`.
    /// Returns the signal that ends the session, which carries why.
    pub fn register(
        &self,
        data_plane_id: Uuid,
        project_id: Uuid,
        key_id: Uuid,
        tx: mpsc::Sender<ControlPlaneMessage>,
    ) -> watch::Receiver<Option<SessionEnd>> {
        let (close, ended) = watch::channel(None);
        let conn = DataPlaneConnection {
            project_id,
            key_id,
            tx,
            close: Arc::new(close),
        };

        self.connections.insert(data_plane_id, conn);

        self.project_connections
            .entry(project_id)
            .or_default()
            .push(data_plane_id);

        tracing::info!(
            data_plane_id = %data_plane_id,
            project_id = %project_id,
            "Data plane registered"
        );
        ended
    }

    /// Data planes with an open session.
    pub fn connected(&self) -> usize {
        self.connections.len()
    }

    /// End every registered session. Returns how many were signalled.
    pub fn close_all(&self) -> usize {
        let mut closed = 0;
        for conn in self.connections.iter() {
            conn.close.send_replace(Some(SessionEnd::ShuttingDown));
            closed += 1;
        }
        closed
    }

    /// End every session registered with the API key `key_id`. Returns how
    /// many were signalled.
    pub fn close_sessions_for_key(&self, key_id: Uuid) -> usize {
        let mut closed = 0;
        for conn in self.connections.iter().filter(|c| c.key_id == key_id) {
            conn.close.send_replace(Some(SessionEnd::KeyRevoked));
            closed += 1;
        }
        closed
    }

    /// End the session of a data plane whose record is deleted: it stops
    /// receiving deployments at once, and does not register again until it
    /// restarts.
    pub fn remove(&self, data_plane_id: Uuid) {
        if let Some(conn) = self.take(data_plane_id) {
            conn.close.send_replace(Some(SessionEnd::Removed));
        }
    }

    /// End the sessions of a deleted project's data planes. Returns how many
    /// were signalled.
    pub fn close_project(&self, project_id: Uuid) -> usize {
        let mut closed = 0;
        for id in self.list_for_project(project_id) {
            if let Some(conn) = self.take(id) {
                conn.close.send_replace(Some(SessionEnd::ProjectDeleted));
                closed += 1;
            }
        }
        closed
    }

    /// Forget the connection of a session that ended.
    pub fn unregister(&self, data_plane_id: Uuid) {
        self.take(data_plane_id);
    }

    /// Remove a connection from the indexes, returning it.
    fn take(&self, data_plane_id: Uuid) -> Option<DataPlaneConnection> {
        let (_, conn) = self.connections.remove(&data_plane_id)?;
        if let Some(mut ids) = self.project_connections.get_mut(&conn.project_id) {
            ids.retain(|id| *id != data_plane_id);
        }
        Some(conn)
    }

    /// List all connected data plane IDs for a project.
    pub fn list_for_project(&self, project_id: Uuid) -> Vec<Uuid> {
        self.project_connections
            .get(&project_id)
            .map(|r| r.clone())
            .unwrap_or_default()
    }

    /// Get the number of connected data planes for a project.
    pub fn project_connection_count(&self, project_id: Uuid) -> usize {
        self.project_connections
            .get(&project_id)
            .map(|r| r.len())
            .unwrap_or(0)
    }

    /// Send a message to a specific data plane. The map's guard is released
    /// before waiting for room in the session's channel, so a session that
    /// ends meanwhile can unregister. A session with no room for
    /// `send_timeout` takes no message: its data plane stopped reading, so
    /// the session is ended, and the data plane is sent the deployment again
    /// when it registers anew. A deploy then never waits on it.
    pub async fn send(
        &self,
        data_plane_id: Uuid,
        message: ControlPlaneMessage,
    ) -> Result<(), SendFailure> {
        let tx = self
            .connections
            .get(&data_plane_id)
            .map(|conn| conn.tx.clone());
        let Some(tx) = tx else {
            return Err(SendFailure::NotConnected);
        };
        match tokio::time::timeout(self.send_timeout, tx.send(message)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(SendFailure::NotConnected),
            Err(_) => {
                self.unregister(data_plane_id);
                Err(SendFailure::NotReading)
            }
        }
    }

    /// Broadcast a message to all data planes in a project.
    pub async fn broadcast_to_project(&self, project_id: Uuid, message: ControlPlaneMessage) {
        let ids = self.list_for_project(project_id);
        for id in ids {
            if let Err(e) = self.send(id, message.clone()).await {
                tracing::warn!(
                    data_plane_id = %id,
                    error = %e,
                    "Failed to send message to data plane"
                );
            }
        }
    }

    /// Notify all data planes in a project about a new artifact.
    pub async fn notify_artifact_available(
        &self,
        project_id: Uuid,
        artifact_id: Uuid,
        download_url: String,
        sha256: String,
        sequence: u64,
        signature: Option<String>,
    ) {
        let message = ControlPlaneMessage::ArtifactAvailable {
            artifact_id,
            download_url,
            sha256,
            sequence,
            signature,
        };
        self.broadcast_to_project(project_id, message).await;

        let count = self.project_connection_count(project_id);
        tracing::info!(
            project_id = %project_id,
            artifact_id = %artifact_id,
            data_planes_notified = count,
            "Broadcast artifact availability"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOTAL: usize = DEFAULT_MAX_SESSIONS as usize;
    const PER_PROJECT: usize = DEFAULT_MAX_SESSIONS_PER_PROJECT as usize;

    #[test]
    fn one_project_cannot_hold_every_session_slot() {
        let manager = ConnectionManager::new();
        let flooding = Uuid::new_v4();
        let held: Vec<SessionSlot> = std::iter::from_fn(|| manager.try_acquire_session(flooding))
            .take(TOTAL)
            .collect();
        assert_eq!(held.len(), PER_PROJECT);
        assert!(manager.try_acquire_session(Uuid::new_v4()).is_some());
    }

    /// At the defaults, the keys of 4 projects leave most of the sessions to
    /// the others.
    #[test]
    fn a_few_projects_cannot_hold_every_session_slot() {
        let manager = ConnectionManager::new();
        let held: Vec<SessionSlot> = (0..4)
            .flat_map(|_| {
                let project = Uuid::new_v4();
                let manager = &manager;
                std::iter::from_fn(move || manager.try_acquire_session(project)).take(TOTAL)
            })
            .collect();
        assert_eq!(held.len(), 4 * PER_PROJECT);
        assert!(held.len() <= TOTAL / 4);
        assert!(manager.try_acquire_session(Uuid::new_v4()).is_some());
    }

    #[test]
    fn the_limits_are_settings() {
        let manager = ConnectionManager::with_session_limits(SessionLimits::new(3, 2).unwrap());
        let project = Uuid::new_v4();
        let first: Vec<SessionSlot> = std::iter::from_fn(|| manager.try_acquire_session(project))
            .take(10)
            .collect();
        assert_eq!(first.len(), 2);
        let other = manager.try_acquire_session(Uuid::new_v4());
        assert!(other.is_some());
        assert!(manager.try_acquire_session(Uuid::new_v4()).is_none());
        assert!(SessionLimits::new(2, 3).is_err());
        assert!(SessionLimits::new(0, 0).is_err());
    }

    #[test]
    fn the_control_planes_cap_still_binds_across_projects() {
        let manager = ConnectionManager::new();
        let projects = TOTAL / PER_PROJECT;
        let held: Vec<SessionSlot> = (0..projects)
            .flat_map(|_| {
                let project = Uuid::new_v4();
                let manager = &manager;
                std::iter::from_fn(move || manager.try_acquire_session(project)).take(PER_PROJECT)
            })
            .collect();
        assert_eq!(held.len(), TOTAL);
        assert!(manager.try_acquire_session(Uuid::new_v4()).is_none());
        drop(held);
        assert!(manager.try_acquire_session(Uuid::new_v4()).is_some());
    }

    #[tokio::test]
    async fn closing_a_key_signals_only_its_sessions() {
        let manager = ConnectionManager::new();
        let (revoked_key, other_key) = (Uuid::new_v4(), Uuid::new_v4());
        let (tx, _rx) = mpsc::channel(1);
        let revoked = manager.register(Uuid::new_v4(), Uuid::new_v4(), revoked_key, tx.clone());
        let other = manager.register(Uuid::new_v4(), Uuid::new_v4(), other_key, tx);

        assert_eq!(manager.close_sessions_for_key(revoked_key), 1);

        assert_eq!(*revoked.borrow(), Some(SessionEnd::KeyRevoked));
        assert_eq!(*other.borrow(), None);
    }

    #[tokio::test]
    async fn each_end_says_why_and_only_a_removal_is_final() {
        let manager = ConnectionManager::new();
        let (tx, _rx) = mpsc::channel(1);
        let (removed_id, kept_id) = (Uuid::new_v4(), Uuid::new_v4());
        let removed = manager.register(removed_id, Uuid::new_v4(), Uuid::new_v4(), tx.clone());
        let kept = manager.register(kept_id, Uuid::new_v4(), Uuid::new_v4(), tx);

        manager.remove(removed_id);
        assert_eq!(*removed.borrow(), Some(SessionEnd::Removed));
        assert!(!SessionEnd::Removed.reconnect());
        assert_eq!(manager.connected(), 1);

        manager.close_all();
        assert_eq!(*kept.borrow(), Some(SessionEnd::ShuttingDown));
        assert!(SessionEnd::ShuttingDown.reconnect());
        assert!(SessionEnd::KeyRevoked.reconnect());

        manager.unregister(kept_id);
        assert_eq!(manager.connected(), 0);
    }

    /// A session that reads nothing makes a broadcast wait at most the send
    /// timeout, and is ended, so a deploy never waits on it; the others get
    /// the message.
    #[tokio::test]
    async fn a_session_that_reads_nothing_does_not_hold_a_broadcast() {
        let ack = || ControlPlaneMessage::HeartbeatAck {
            drift_detected: false,
        };
        let manager = ConnectionManager::with_send_timeout(std::time::Duration::from_millis(100));
        let project = Uuid::new_v4();
        let (stuck, reading) = (Uuid::new_v4(), Uuid::new_v4());
        let (stuck_tx, _stuck_rx) = mpsc::channel(1);
        let (reading_tx, mut reading_rx) = mpsc::channel(4);
        manager.register(stuck, project, Uuid::new_v4(), stuck_tx);
        manager.register(reading, project, Uuid::new_v4(), reading_tx);
        manager.send(stuck, ack()).await.expect("room for one");

        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            manager.broadcast_to_project(project, ack()),
        )
        .await
        .expect("the broadcast ends");
        assert!(
            reading_rx.try_recv().is_ok(),
            "the reading data plane got it"
        );
        assert_eq!(manager.list_for_project(project), vec![reading]);
    }

    /// A send waiting for room in a full session channel holds no lock, so
    /// the session can be forgotten meanwhile (which then ends the wait).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_send_waiting_on_a_full_session_does_not_block_its_unregistering() {
        let ack = || ControlPlaneMessage::HeartbeatAck {
            drift_detected: false,
        };
        let manager = Arc::new(ConnectionManager::new());
        let id = Uuid::new_v4();
        let (tx, rx) = mpsc::channel(1);
        manager.register(id, Uuid::new_v4(), Uuid::new_v4(), tx);
        manager.send(id, ack()).await.expect("room for one");
        let sending = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move { manager.send(id, ack()).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let unregistering = tokio::task::spawn_blocking({
            let manager = Arc::clone(&manager);
            move || manager.unregister(id)
        });
        let unregistered =
            tokio::time::timeout(std::time::Duration::from_secs(2), unregistering).await;
        // The session's receiver goes with it, which ends the waiting send.
        drop(rx);
        assert!(
            unregistered.is_ok(),
            "unregister waited on the pending send"
        );
        let sent = tokio::time::timeout(std::time::Duration::from_secs(2), sending)
            .await
            .expect("the send ends")
            .expect("the task");
        assert!(sent.is_err(), "the session is gone");
    }
}
