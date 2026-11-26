//! The server's lifecycle signals, handed to handlers through the request extensions.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::context::PeerAddr;

/// Lets long-lived work (WebSocket sessions, SSE streams) take part in graceful shutdown.
///
/// The network server makes a `Shutdown` available in every request's extensions (`ctx.extensions().get::<Shutdown>()`).
/// It is **not** present for in-process (test client) requests, which have no server to shut down. The extensions map
/// is filled in the first time a handler, extractor or hook looks at it, not before: a request that never does costs
/// nothing for it.
///
/// * [`Shutdown::requested`] resolves when shutdown is signalled: finish up (send a close frame, end the stream).
/// * [`Shutdown::spawn`] runs a task the server **waits for** during the drain (up to `shutdown_deadline`);
///   when the deadline passes the task is dropped (cancelled) instead of keeping the process alive.
///
/// Cloning is one reference-count increment. The network server creates one `Shutdown` per connection (with its own
/// child tokens), so the clones that requests of different connections make never touch the same memory and waiting on
/// the tokens never takes a lock shared between connections.
#[derive(Debug, Clone)]
pub struct Shutdown {
    inner: Arc<Signals>,
}

#[derive(Debug)]
struct Signals {
    graceful: CancellationToken,
    force: CancellationToken,
    tracker: TaskTracker,
}

impl Shutdown {
    pub(crate) fn new(
        graceful: CancellationToken,
        force: CancellationToken,
        tracker: TaskTracker,
    ) -> Self {
        Self {
            inner: Arc::new(Signals {
                graceful,
                force,
                tracker,
            }),
        }
    }

    /// The same signals with tokens that belong to one connection (cancelled whenever the originals are).
    pub(crate) fn for_connection(&self) -> Self {
        Self::new(
            self.inner.graceful.child_token(),
            self.inner.force.child_token(),
            self.inner.tracker.clone(),
        )
    }

    pub(crate) fn graceful(&self) -> &CancellationToken {
        &self.inner.graceful
    }

    pub(crate) fn force(&self) -> &CancellationToken {
        &self.inner.force
    }

    /// Whether shutdown has been signalled.
    pub fn is_requested(&self) -> bool {
        self.inner.graceful.is_cancelled()
    }

    /// Resolves once shutdown is signalled.
    pub async fn requested(&self) {
        self.inner.graceful.cancelled().await;
    }

    /// Spawns `task` on the server's tracker: shutdown waits for it (bounded by the deadline) and then drops it.
    pub fn spawn<F>(&self, task: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let force = self.inner.force.clone();
        self.inner.tracker.spawn(async move {
            tokio::select! {
                () = task => {}
                () = force.cancelled() => {}
            }
        });
    }
}

/// What the network server knows about a connection and makes visible to handlers through the request extensions
/// (see [`crate::context::RequestHead::extensions`]).
#[derive(Debug)]
pub(crate) struct ConnInfo {
    pub(crate) peer: SocketAddr,
    pub(crate) signals: Shutdown,
}

impl ConnInfo {
    /// Puts [`PeerAddr`] and [`Shutdown`] into `extensions`.
    pub(crate) fn insert_into(&self, extensions: &mut http::Extensions) {
        extensions.insert(PeerAddr(self.peer));
        extensions.insert(self.signals.clone());
    }

    pub(crate) fn to_extensions(&self) -> http::Extensions {
        let mut extensions = http::Extensions::new();
        self.insert_into(&mut extensions);
        extensions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> Shutdown {
        Shutdown::new(
            CancellationToken::new(),
            CancellationToken::new(),
            TaskTracker::new(),
        )
    }

    #[tokio::test]
    async fn a_connection_scoped_copy_follows_the_root_signals() {
        let root = root();
        let connection = root.for_connection();
        let clone = connection.clone();
        assert!(!connection.is_requested() && !clone.is_requested());

        root.graceful().cancel();
        // Child tokens are cancelled synchronously by the parent.
        assert!(connection.is_requested() && clone.is_requested());
        clone.requested().await;
        assert!(!connection.force().is_cancelled());
        root.force().cancel();
        assert!(connection.force().is_cancelled());
    }

    #[tokio::test]
    async fn cancelling_one_connection_does_not_touch_the_root_or_another_connection() {
        let root = root();
        let (a, b) = (root.for_connection(), root.for_connection());
        a.graceful().cancel();
        assert!(a.is_requested());
        assert!(!b.is_requested());
        assert!(!root.is_requested());
    }

    #[tokio::test]
    async fn tasks_spawned_through_a_connection_copy_are_tracked_by_the_root_tracker() {
        let tracker = TaskTracker::new();
        let root = Shutdown::new(
            CancellationToken::new(),
            CancellationToken::new(),
            tracker.clone(),
        );
        let connection = root.for_connection();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        connection.spawn(async move {
            let _ = rx.await;
        });
        tracker.close();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), tracker.wait())
                .await
                .is_err(),
            "the drain must wait for the task"
        );
        let _ = tx.send(());
        tokio::time::timeout(std::time::Duration::from_secs(2), tracker.wait())
            .await
            .expect("finished tasks end the drain");
    }
}
