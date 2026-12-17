//! Asynchronous cleanup owed by a guard's synchronous `Drop`.

use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// The runtime a guard was created on, to which its synchronous `Drop` hands
/// asynchronous cleanup.
///
/// `Drop` may run on a thread without an active async context (an unwinding or
/// aborted task, a runtime shutting down), so a guard binds its runtime when
/// it is created. Cleanup handed over after that runtime shut down is dropped
/// without running.
#[derive(Clone, Debug)]
pub struct DropCleanup {
    edge: edge::Edge,
    tracker: Option<CleanupTracker>,
}

impl DropCleanup {
    /// Binds an explicit [`edge::Edge`] runtime handle.
    pub fn on(edge: edge::Edge) -> Self {
        Self {
            edge,
            tracker: None,
        }
    }

    /// Binds `edge` and counts the cleanup it spawns in `tracker`, so that
    /// tracker's owner can flush it.
    pub fn tracked(edge: edge::Edge, tracker: &CleanupTracker) -> Self {
        Self {
            edge,
            tracker: Some(tracker.clone()),
        }
    }

    /// Binds the [`edge::Edge`] attached to `node`, falling back to the
    /// process `Edge` for bare test nodes.
    #[cfg(feature = "embedded-node")]
    pub fn for_node(node: &defra_node::Node) -> Self {
        match crate::edge_runtime::node_edge(node) {
            Some(edge) => Self::on(edge),
            None => Self::on(fallback_edge()),
        }
    }

    /// Like [`Self::for_node`], counting spawned cleanups in `tracker`.
    #[cfg(feature = "embedded-node")]
    pub fn tracked_for_node(node: &defra_node::Node, tracker: &CleanupTracker) -> Self {
        match crate::edge_runtime::node_edge(node) {
            Some(edge) => Self::tracked(edge, tracker),
            None => Self::tracked(fallback_edge(), tracker),
        }
    }

    /// Binds the [`edge::Edge`] attached to `endpoint`, falling back to the
    /// process `Edge` when none is attached.
    pub fn for_endpoint(endpoint: &crate::config_client::GraphqlEndpoint) -> Self {
        match endpoint.extension::<edge::Edge>() {
            Some(edge) => Self::on((*edge).clone()),
            None => Self::on(fallback_edge()),
        }
    }

    /// Binds the [`edge::Edge`] attached to `access`'s node or endpoint,
    /// falling back to the process `Edge` when none is attached.
    pub fn for_access(access: &crate::config_client::ConfigAccess) -> Self {
        match access {
            #[cfg(feature = "embedded-node")]
            crate::config_client::ConfigAccess::Local(_) => match access.local_node() {
                Some(node) => Self::for_node(node),
                None => Self::on(fallback_edge()),
            },
            crate::config_client::ConfigAccess::Graphql(endpoint) => Self::for_endpoint(endpoint),
        }
    }

    /// Like [`Self::for_access`], counting spawned cleanups in `tracker`.
    pub fn tracked_for_access(
        access: &crate::config_client::ConfigAccess,
        tracker: &CleanupTracker,
    ) -> Self {
        let mut cleanup = Self::for_access(access);
        cleanup.tracker = Some(tracker.clone());
        cleanup
    }

    /// Binds the process `Edge` when no `Node` or explicit `Edge` is in scope
    /// (disk-only staging or temporary bridges).
    pub fn on_current_runtime() -> Self {
        Self::on(fallback_edge())
    }

    pub fn spawn<F>(&self, cleanup: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        match self.tracker.as_ref() {
            None => {
                drop(self.edge.spawn(cleanup));
            }
            Some(tracker) => {
                let in_flight = tracker.enter();
                drop(self.edge.spawn(async move {
                    let _in_flight = in_flight;
                    cleanup.await;
                }));
            }
        }
    }

    #[cfg(feature = "vera")]
    pub fn spawn_unsendable<F, Fut>(&self, operation: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + 'static,
    {
        let runner = self.edge.clone();
        drop(self.edge.spawn(async move {
            if let Err(error) =
                crate::local::storage_backend::drive_unsendable(&runner, operation).await
            {
                tracing::warn!(%error, "unsendable background store task ended");
            }
        }));
    }

    /// Counts work that still owns a guard of this tracker on a task nobody
    /// joins, until the returned value is dropped; `None` for an untracked
    /// guard. Drop it after the guard, so the cleanup the guard's `Drop`
    /// spawns is counted before this count ends.
    pub fn hold(&self) -> Option<CleanupInFlight> {
        self.tracker.as_ref().map(CleanupTracker::enter)
    }
}

fn fallback_edge() -> edge::Edge {
    if let Ok(edge) = gents_protocol::graphql::process_edge() {
        return edge;
    }
    #[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
    {
        crate::test_support::test_edge()
    }
    #[cfg(not(all(feature = "embedded-node", any(test, feature = "test-fixtures"))))]
    {
        panic!("process network edge is not installed; call gents_protocol::graphql::install_process_edge at the entry point")
    }
}

/// Counts the cleanup a set of guards has handed to the runtime and not yet
/// finished.
///
/// Cleanup spawned from `Drop` is detached, so a runtime that exits while it is
/// in flight drops it unrun and the guard loses the write its `Drop` owed.
/// [`CleanupTracker::idle`] is the flush point an owner awaits before releasing
/// the runtime it handed that work to; it has no deadline of its own.
#[derive(Clone, Debug, Default)]
pub struct CleanupTracker(Arc<TrackerState>);

#[derive(Debug, Default)]
struct TrackerState {
    in_flight: AtomicUsize,
    idle: nuclei::sync::Notify,
}

impl CleanupTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolves once no cleanup counted by this tracker is in flight.
    pub async fn idle(&self) {
        loop {
            let notified = self.0.idle.notified();
            let mut notified = pin!(notified);
            // Register before reading the count: a cleanup finishing between
            // the read and the wait would otherwise notify nobody.
            notified.as_mut().enable();
            if self.0.in_flight.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    fn enter(&self) -> CleanupInFlight {
        self.0.in_flight.fetch_add(1, Ordering::SeqCst);
        CleanupInFlight(self.0.clone())
    }
}

/// One unit of a [`CleanupTracker`]'s count. Counts one cleanup down on
/// completion, and equally when the runtime drops it unrun, so `idle` cannot
/// outlive the runtime it waits on.
#[derive(Debug)]
pub struct CleanupInFlight(Arc<TrackerState>);

impl Drop for CleanupInFlight {
    fn drop(&mut self) {
        if self.0.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}
