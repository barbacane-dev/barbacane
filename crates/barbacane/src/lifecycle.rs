//! Work that outlives the request that started it: WebSocket relays, and the
//! middleware `on_response` run after a streamed response. The drain at
//! shutdown waits for it, and a relay closes its WebSocket when shutdown begins.

use std::future::Future;
use std::sync::LazyLock;

use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// Background tasks and the shutdown they observe.
pub struct Background {
    tasks: TaskTracker,
    shutdown: CancellationToken,
}

impl Background {
    pub fn new() -> Self {
        Self {
            tasks: TaskTracker::new(),
            shutdown: CancellationToken::new(),
        }
    }

    /// Run `task`, counted by [`Background::running`] until it ends.
    pub fn spawn<F>(&self, task: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.tasks.spawn(task)
    }

    /// Tasks still running.
    pub fn running(&self) -> usize {
        self.tasks.len()
    }

    /// Signal shutdown to every task watching [`Background::shutdown`].
    pub fn begin_shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Cancelled once shutdown begins.
    pub fn shutdown(&self) -> CancellationToken {
        self.shutdown.clone()
    }
}

impl Default for Background {
    fn default() -> Self {
        Self::new()
    }
}

/// The process's background work.
pub fn background() -> &'static Background {
    static BACKGROUND: LazyLock<Background> = LazyLock::new(Background::new);
    &BACKGROUND
}

/// The WebSocket relays running, each with the fingerprint of the operation
/// it relays for, so a reload ends those whose operation it removes or
/// changes: a route taken out, or one that now authenticates, keeps no open
/// relay.
#[derive(Default)]
pub struct Relays {
    next: std::sync::atomic::AtomicU64,
    live: parking_lot::Mutex<std::collections::HashMap<u64, (u64, CancellationToken)>>,
}

/// A relay's place in [`Relays`]: its token ends the relay, and dropping it
/// takes the relay out.
pub struct RelayGuard<'a> {
    relays: &'a Relays,
    id: u64,
    token: CancellationToken,
}

impl RelayGuard<'_> {
    /// Cancelled at shutdown, or when a reload ends the relay.
    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }
}

impl Drop for RelayGuard<'_> {
    fn drop(&mut self) {
        self.relays.live.lock().remove(&self.id);
    }
}

impl Relays {
    /// Count a relay for the operation `fingerprint` names, ended when
    /// `shutdown` is cancelled or by [`Relays::end_unless`].
    pub fn register(&self, fingerprint: u64, shutdown: &CancellationToken) -> RelayGuard<'_> {
        let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let token = shutdown.child_token();
        self.live.lock().insert(id, (fingerprint, token.clone()));
        RelayGuard {
            relays: self,
            id,
            token,
        }
    }

    /// End every relay whose operation fingerprint `kept` does not hold;
    /// returns how many.
    pub fn end_unless(&self, kept: &std::collections::HashSet<u64>) -> usize {
        let live = self.live.lock();
        let mut ended = 0;
        for (fingerprint, token) in live.values() {
            if !kept.contains(fingerprint) && !token.is_cancelled() {
                token.cancel();
                ended += 1;
            }
        }
        ended
    }

    /// Relays running.
    pub fn len(&self) -> usize {
        self.live.lock().len()
    }

    /// Whether no relay runs.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The process's WebSocket relays.
pub fn relays() -> &'static Relays {
    static RELAYS: LazyLock<Relays> = LazyLock::new(Relays::default);
    &RELAYS
}

#[cfg(test)]
mod relay_tests {
    use super::*;

    #[test]
    fn a_reload_ends_the_relays_of_operations_it_does_not_keep() {
        let relays = Relays::default();
        let shutdown = CancellationToken::new();
        let kept = relays.register(1, &shutdown);
        let removed = relays.register(2, &shutdown);

        let ended = relays.end_unless(&[1].into_iter().collect());

        assert_eq!(ended, 1);
        assert!(!kept.token().is_cancelled());
        assert!(removed.token().is_cancelled());
    }

    #[test]
    fn shutdown_ends_every_relay_and_a_finished_relay_is_forgotten() {
        let relays = Relays::default();
        let shutdown = CancellationToken::new();
        let relay = relays.register(1, &shutdown);
        shutdown.cancel();
        assert!(relay.token().is_cancelled());
        drop(relay);
        assert!(relays.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_task_is_counted_until_it_ends() {
        let background = Background::new();
        assert_eq!(background.running(), 0);
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let handle = background.spawn(async move {
            let _ = wait.await;
        });
        assert_eq!(background.running(), 1);
        release.send(()).unwrap();
        handle.await.unwrap();
        // The tracker counts a task until its future is dropped.
        tokio::time::timeout(Duration::from_secs(1), async {
            while background.running() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the finished task is no longer counted");
    }

    #[tokio::test]
    async fn shutdown_reaches_every_watcher() {
        let background = Background::new();
        let watchers: Vec<_> = (0..3)
            .map(|_| {
                let shutdown = background.shutdown();
                background.spawn(async move { shutdown.cancelled().await })
            })
            .collect();
        assert!(!background.shutdown().is_cancelled());
        background.begin_shutdown();
        for watcher in watchers {
            tokio::time::timeout(Duration::from_secs(1), watcher)
                .await
                .expect("the watcher saw shutdown")
                .unwrap();
        }
        // A token taken after shutdown began is already cancelled.
        assert!(background.shutdown().is_cancelled());
    }
}
