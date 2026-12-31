use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use gents_store::config_client::ConfigAccess;
use nuclei::sync::{mpsc, oneshot, watch};
use nuclei::task::{AbortHandle, JoinSet};
use nuclei::time::Instant;

use crate::client_projection::query::{
    load_node_snapshot_on, load_partial_read_on, PartialRead, SnapshotReadError,
};
use crate::client_projection::store::ClientStore;
use gents_store::client_journal::runtime_directory::RuntimeDirectory;

mod delivery;
mod projection_store;
mod remote;
pub use delivery::{reread, Reread};
pub use projection_store::{
    ObservedStore, ObservedStores, ObserverMetrics, ObserverMetricsSnapshot,
    RuntimeConnectionStatus, StoreProjectionRevision, StoreReadFence, StoreUpdateNotice,
};
use projection_store::{PartialPublication, RuntimeConnectionEvent};
pub use remote::change_subscription;

/// The back-off before the next full load after `failures` failed in a row.
pub fn snapshot_retry_delay(failures: u32) -> Duration {
    remote::reconnect_delay(failures)
}

/// `ObserverResync.Settlement` of a finished snapshot load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settlement {
    Published,
    /// A publication into the node's store since the capture rejected the
    /// reload; the store already shows newer rows, so the next load needs no
    /// back-off.
    Superseded,
    TransportFailed,
    /// The access owner refused the read; the source reconnects.
    Refused,
}

impl Settlement {
    /// The connection event the settlement reports, if any.
    fn connection_event(self) -> Option<RuntimeConnectionEvent> {
        match self {
            Self::Published => Some(remote::snapshot_event(remote::SnapshotOutcome::Succeeded)),
            Self::Superseded => None,
            Self::TransportFailed => Some(RuntimeConnectionEvent::TransportFailed),
            Self::Refused => Some(RuntimeConnectionEvent::Refused),
        }
    }
}

/// `ObserverResync.Retry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Retry {
    Nothing,
    Now,
    Backoff,
}

/// `ObserverResync.retry`.
pub fn retry(settlement: Settlement) -> Retry {
    match settlement {
        Settlement::Published | Settlement::Refused => Retry::Nothing,
        Settlement::Superseded => Retry::Now,
        Settlement::TransportFailed => Retry::Backoff,
    }
}

/// `ObserverResync.CollectionSettlement` of a finished partial read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionSettlement {
    Published,
    Superseded,
    Failed,
    /// A session scope it read does not derive alone; the full load reads it.
    Deferred,
}

/// `ObserverResync.Requeue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Requeue {
    Nothing,
    Parts,
    Node,
}

/// `ObserverResync.requeue`.
pub fn requeue(settlement: CollectionSettlement) -> Requeue {
    match settlement {
        CollectionSettlement::Published => Requeue::Nothing,
        CollectionSettlement::Superseded => Requeue::Parts,
        CollectionSettlement::Failed | CollectionSettlement::Deferred => Requeue::Node,
    }
}

/// The loop's per-node `ObserverResync.Slot` fields other than `loading` and
/// `reloadingCollections` (`Loads`) and `status` (the store's runtime
/// connection).
#[derive(Default)]
struct Queue {
    pending: BTreeSet<String>,
    /// `collections`: the roots and session scopes queued for a partial read,
    /// per node.
    collections: BTreeMap<String, PartialRead>,
    retry_at: BTreeMap<String, Instant>,
    failures: BTreeMap<String, u32>,
    /// The source generation whose every root is armed, per node. A replaced
    /// source has a new generation, so it is unarmed until its own notice.
    armed: BTreeMap<String, u64>,
}

/// A connection notice from the node's current source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceNotice {
    /// `ObserverResync.armed`.
    Armed,
    /// `ObserverResync.renewed`.
    Renewed,
    /// `ObserverResync.streamFailed`.
    StreamFailed,
    /// `ObserverResync.streamRefused`.
    Refused,
}

impl SourceNotice {
    /// The notice a source task's `event` is, by
    /// `RuntimeConnectionObservation.armedAfter` and
    /// `RuntimeConnectionObservation.schedulesSnapshotOnArm`; `None` for an
    /// event no source task sends.
    fn of(event: RuntimeConnectionEvent) -> Option<Self> {
        match event {
            RuntimeConnectionEvent::Refused => Some(Self::Refused),
            _ if remote::schedules_snapshot_on_arm(event) => Some(Self::Armed),
            _ if remote::armed_after(false, event) => Some(Self::Renewed),
            _ if !remote::armed_after(true, event) => Some(Self::StreamFailed),
            _ => None,
        }
    }

    /// Whether the node's in-flight load is aborted.
    fn aborts_load(self) -> bool {
        !matches!(self, Self::Armed | Self::Renewed)
    }
}

/// The loop's handling of a notice from `node`'s current source at
/// `generation`: the slot transition (`Queue::notice`) and the connection
/// status and reconnect schedule (`Sources::observe`, origin `source`).
/// Returns the notice so the caller aborts the node's load when it says so.
fn apply_source_notice(
    queue: &mut Queue,
    sources: &mut remote::Sources,
    stores: &ObservedStores,
    node: &str,
    generation: u64,
    event: RuntimeConnectionEvent,
    metrics: &ObserverMetrics,
) -> Option<SourceNotice> {
    let kind = SourceNotice::of(event)?;
    let now = Instant::now();
    queue.notice(node, generation, kind, now);
    if kind == SourceNotice::Refused {
        sources.prepare_observe(node, remote::Origin::Source, event, now, metrics);
        stores.clear_node_with_connection(node, event);
    } else {
        sources.observe(node, remote::Origin::Source, event, stores, now, metrics);
    }
    Some(kind)
}

struct NodeReload<'a> {
    store: &'a ObservedStore,
    captured: &'a projection_store::StoreReadFence,
    result: Result<ClientStore, SnapshotReadError>,
}

/// Publishes and settles a finished full load of `reload.store`'s node:
/// snapshot rows, reload metrics, and `Connected` (or cleared rows and
/// `Refused`) commit under both store locks before one fleet change notice
/// (`ObserverSettlementVisibility.tla`).
fn finish_node_reload(
    queue: &mut Queue,
    sources: &mut remote::Sources,
    stores: &ObservedStores,
    reload: NodeReload<'_>,
    now: Instant,
    metrics: &ObserverMetrics,
) -> Settlement {
    let node = reload.store.node_did();
    let settlement = match reload.result {
        Ok(snapshot) => {
            let rows = snapshot.row_count() as u64;
            let event = remote::snapshot_event(remote::SnapshotOutcome::Succeeded);
            let published = stores.replace_reloaded_snapshot_with_connection(
                reload.store,
                reload.captured,
                snapshot,
                event,
                || {
                    metrics.scope_reloads.fetch_add(1, Ordering::Release);
                    metrics.docs_fetched.fetch_add(rows, Ordering::Release);
                },
            );
            if published {
                sources.prepare_observe(node, remote::Origin::Snapshot, event, now, metrics);
                metrics.notify_changed();
                Settlement::Published
            } else {
                Settlement::Superseded
            }
        }
        Err(error) => {
            tracing::warn!(node_did = %node, error = %error, "runtime snapshot failed");
            metrics.fetch_failures.fetch_add(1, Ordering::Release);
            let event = remote::snapshot_event(remote::snapshot_outcome(&error));
            if event == RuntimeConnectionEvent::Refused {
                sources.prepare_observe(node, remote::Origin::Snapshot, event, now, metrics);
                stores.clear_node_with_connection(node, event);
                Settlement::Refused
            } else {
                sources.observe(node, remote::Origin::Snapshot, event, stores, now, metrics);
                Settlement::TransportFailed
            }
        }
    };
    queue.settle(node, settlement, now);
    settlement
}

impl Queue {
    /// Applies `notice` from `node`'s source at `generation`.
    fn notice(&mut self, node: &str, generation: u64, notice: SourceNotice, now: Instant) {
        match notice {
            SourceNotice::Armed => {
                self.pending.insert(node.to_owned());
                self.armed.insert(node.to_owned(), generation);
            }
            SourceNotice::Renewed => {
                self.armed.insert(node.to_owned(), generation);
            }
            SourceNotice::StreamFailed => {
                self.armed.remove(node);
            }
            SourceNotice::Refused => {
                self.settle(node, Settlement::Refused, now);
            }
        }
    }

    /// The nodes and collections the stores asked to read again.
    fn take_requests(&mut self, stores: &ObservedStores) {
        self.pending.extend(stores.take_resync_requests());
        for (node, read) in stores.take_partial_requests() {
            self.collections.entry(node).or_default().extend(read);
        }
    }

    /// `ObserverResync.startable` for `node`'s source at `generation`;
    /// `reading` is a load or collection reload of the node in flight.
    fn startable(&self, node: &str, generation: u64, reading: bool) -> bool {
        self.pending.contains(node)
            && !self.retry_at.contains_key(node)
            && !reading
            && self.armed.get(node) == Some(&generation)
    }

    /// `ObserverResync.start`: the load takes the queued collections.
    fn start(&mut self, node: &str) {
        self.pending.remove(node);
        self.collections.remove(node);
    }

    /// `ObserverResync.collectionStartable` for `node`'s source at
    /// `generation`.
    fn collections_startable(&self, node: &str, generation: u64, reading: bool) -> bool {
        self.collections
            .get(node)
            .is_some_and(|read| !read.is_empty())
            && !self.pending.contains(node)
            && !self.retry_at.contains_key(node)
            && !reading
            && self.armed.get(node) == Some(&generation)
    }

    /// `ObserverResync.startCollections`: every queued collection and scope.
    fn start_collections(&mut self, node: &str) -> PartialRead {
        self.collections.remove(node).unwrap_or_default()
    }

    /// `ObserverResync.settleCollections` of a partial read of `read`.
    fn settle_collections(
        &mut self,
        node: &str,
        settlement: CollectionSettlement,
        read: PartialRead,
    ) {
        match requeue(settlement) {
            Requeue::Nothing => {}
            Requeue::Parts => {
                self.collections
                    .entry(node.to_owned())
                    .or_default()
                    .extend(read);
            }
            Requeue::Node => {
                self.pending.insert(node.to_owned());
            }
        }
    }

    fn settle(&mut self, node: &str, settlement: Settlement, now: Instant) {
        let failures = self.failures.remove(node).unwrap_or_default();
        match retry(settlement) {
            Retry::Nothing => {}
            Retry::Now => {
                self.pending.insert(node.to_owned());
            }
            Retry::Backoff => {
                self.pending.insert(node.to_owned());
                self.retry_at
                    .insert(node.to_owned(), now + snapshot_retry_delay(failures));
                self.failures
                    .insert(node.to_owned(), failures.saturating_add(1));
            }
        }
        if settlement == Settlement::Refused {
            self.pending.remove(node);
            self.collections.remove(node);
            self.retry_at.remove(node);
            self.armed.remove(node);
        }
    }

    fn retry_now(&mut self, node: &str) {
        self.armed.remove(node);
        self.retry_at.remove(node);
        self.failures
            .insert(node.to_owned(), remote::RETRY_NOW_COUNT);
    }

    /// A node no longer configured.
    fn forget(&mut self, node: &str) {
        self.pending.remove(node);
        self.collections.remove(node);
        self.retry_at.remove(node);
        self.failures.remove(node);
        self.armed.remove(node);
    }
}

fn resync_retry_ready(retry_not_before: Option<Instant>, now: Instant) -> bool {
    retry_not_before.is_none_or(|deadline| now >= deadline)
}

struct RetryNow {
    node: Option<String>,
    settled: Option<oneshot::Sender<Option<RuntimeConnectionStatus>>>,
}

fn settles_retry(event: RuntimeConnectionEvent) -> bool {
    matches!(
        event,
        RuntimeConnectionEvent::SnapshotSucceeded
            | RuntimeConnectionEvent::TransportFailed
            | RuntimeConnectionEvent::Refused
            | RuntimeConnectionEvent::EndpointMissing
    )
}

#[derive(Default)]
struct RetryWaiters(BTreeMap<String, Vec<oneshot::Sender<Option<RuntimeConnectionStatus>>>>);

impl RetryWaiters {
    fn settle(&mut self, node: &str, stores: &ObservedStores) {
        for waiter in self.0.remove(node).into_iter().flatten() {
            let _ = waiter.send(stores.runtime_connection(node));
        }
    }

    fn settle_unobserved(&mut self, sources: &remote::Sources, stores: &ObservedStores) {
        let gone: Vec<_> = self
            .0
            .keys()
            .filter(|node| !sources.entries.contains_key(*node))
            .cloned()
            .collect();
        for node in gone {
            self.settle(&node, stores);
        }
    }
}

fn apply_retry_now(
    queue: &mut Queue,
    sources: &mut remote::Sources,
    stores: &ObservedStores,
    node: &str,
    now: Instant,
) -> bool {
    if stores.runtime_connection(node) == Some(RuntimeConnectionStatus::Connected)
        || !sources.retry_now(node, now)
    {
        return false;
    }
    queue.retry_now(node);
    stores.ensure(node).observe_request_event();
    true
}

pub struct ObserverHandle {
    stop_tx: watch::Sender<bool>,
    task: nuclei::Task<()>,
    metrics: Arc<ObserverMetrics>,
    retries: mpsc::UnboundedSender<RetryNow>,
}

impl ObserverHandle {
    pub async fn shutdown(self) {
        let _ = self.stop_tx.send(true);
        let _ = self.task.await;
    }

    pub fn retry_now(
        &self,
        node: &str,
    ) -> impl std::future::Future<Output = Option<RuntimeConnectionStatus>> + Send + 'static {
        let (settled, answer) = oneshot::channel();
        let _ = self.retries.send(RetryNow {
            node: Some(node.to_owned()),
            settled: Some(settled),
        });
        async move { answer.await.ok().flatten() }
    }

    pub fn retry_all_now(&self) {
        let _ = self.retries.send(RetryNow {
            node: None,
            settled: None,
        });
    }

    pub fn metrics_snapshot(&self) -> ObserverMetricsSnapshot {
        self.metrics.snapshot()
    }

    pub fn metrics_notified(&self) -> nuclei::sync::futures::Notified<'_> {
        self.metrics.notified()
    }
}

/// What a finished read of a node fetched.
enum Fetched {
    Node(Result<ClientStore, SnapshotReadError>),
    Partial(PartialRead, Result<ClientStore, SnapshotReadError>),
}

struct Load {
    node: String,
    id: u64,
    store: Arc<ObservedStore>,
    captured: projection_store::StoreReadFence,
    fetched: Fetched,
}

struct InFlight {
    id: u64,
    source_generation: u64,
    abort: AbortHandle,
    /// A collection reload rather than a full load.
    collections: bool,
}

/// Each runtime's read runs as its own task so one stalled runtime delays
/// neither another runtime nor shutdown. At most one read per node, a full
/// load or a collection reload, is in flight; a read whose source was
/// replaced, removed or ended is aborted and its result, if it already
/// finished, is dropped by id.
#[derive(Default)]
struct Loads {
    tasks: JoinSet<Load>,
    in_flight: BTreeMap<String, InFlight>,
    next_id: u64,
}

impl Loads {
    fn start(&mut self, node: String, source: &remote::Source, store: Arc<ObservedStore>) {
        self.spawn(node, source, store, None);
    }

    fn start_collections(
        &mut self,
        node: String,
        source: &remote::Source,
        store: Arc<ObservedStore>,
        read: PartialRead,
    ) {
        self.spawn(node, source, store, Some(read));
    }

    fn spawn(
        &mut self,
        node: String,
        source: &remote::Source,
        store: Arc<ObservedStore>,
        partial: Option<PartialRead>,
    ) {
        self.next_id += 1;
        let id = self.next_id;
        let access = ConfigAccess::Graphql(source.endpoint.clone());
        let captured = store.capture_read();
        let task_node = node.clone();
        let collections = partial.is_some();
        let abort = self.tasks.spawn(async move {
            let fetched = match partial {
                None => Fetched::Node(load_node_snapshot_on(&access, &task_node).await),
                Some(read) => {
                    let result = load_partial_read_on(&access, &task_node, &read).await;
                    Fetched::Partial(read, result)
                }
            };
            Load {
                node: task_node,
                id,
                store,
                captured,
                fetched,
            }
        });
        self.in_flight.insert(
            node,
            InFlight {
                id,
                source_generation: source.generation,
                abort,
                collections,
            },
        );
    }

    fn cancel(&mut self, node: &str) {
        if let Some(load) = self.in_flight.remove(node) {
            load.abort.abort();
        }
    }

    fn cancel_stale(&mut self, sources: &remote::Sources) {
        let stale: Vec<_> = self
            .in_flight
            .iter()
            .filter(|(node, load)| {
                !sources.entries.get(*node).is_some_and(|source| {
                    source.generation == load.source_generation && !source.ended()
                })
            })
            .map(|(node, _)| node.clone())
            .collect();
        for node in stale {
            self.cancel(&node);
        }
    }

    /// The finished load if it is still the node's current one.
    fn accept(&mut self, load: &Load) -> bool {
        if self
            .in_flight
            .get(&load.node)
            .is_some_and(|current| current.id == load.id)
        {
            self.in_flight.remove(&load.node);
            true
        } else {
            false
        }
    }

    /// The node of a read task that failed to join, and whether it was a
    /// collection reload.
    fn forget(&mut self, task: nuclei::task::Id) -> Option<(String, bool)> {
        let node = self
            .in_flight
            .iter()
            .find(|(_, load)| load.abort.id() == task)
            .map(|(node, _)| node.clone())?;
        let load = self.in_flight.remove(&node)?;
        Some((node, load.collections))
    }
}

/// Publishes a finished full load of `store`'s node through the fence
/// captured before it (`ObserverResync.settlement`).
pub fn settle_node_reload(
    store: &ObservedStore,
    captured: &projection_store::StoreReadFence,
    result: Result<ClientStore, SnapshotReadError>,
) -> Settlement {
    match result {
        Ok(snapshot) => match store.replace_reloaded_snapshot_at_read(captured, snapshot) {
            true => Settlement::Published,
            false => Settlement::Superseded,
        },
        Err(error) => {
            tracing::warn!(node_did = %store.node_did(), error = %error, "runtime snapshot failed");
            match remote::snapshot_event(remote::snapshot_outcome(&error)) {
                RuntimeConnectionEvent::Refused => Settlement::Refused,
                _ => Settlement::TransportFailed,
            }
        }
    }
}

/// Publishes a finished partial read (`ObserverResync.collectionSettlement`).
pub fn settle_collection_reload(
    store: &ObservedStore,
    captured: &projection_store::StoreReadFence,
    read: PartialRead,
    result: Result<ClientStore, SnapshotReadError>,
) -> CollectionSettlement {
    match result {
        Ok(rows) => match store.publish_partial_at_read(captured, read, rows) {
            PartialPublication::Published => CollectionSettlement::Published,
            PartialPublication::Superseded => CollectionSettlement::Superseded,
            PartialPublication::Deferred => CollectionSettlement::Deferred,
        },
        Err(error) => {
            tracing::warn!(node_did = %store.node_did(), error = %error, "runtime collection reload failed");
            CollectionSettlement::Failed
        }
    }
}

fn clear_node(stores: &ObservedStores, node: &str) {
    if let Some(store) = stores.store(node) {
        let captured = store.capture_read();
        store.replace_reloaded_snapshot_at_read(&captured, Default::default());
    }
}

/// Observes every configured node through its own connection into its own
/// store in `stores`.
pub fn spawn_observer(
    stores: Arc<ObservedStores>,
    configured_runtimes: RuntimeDirectory,
    endpoints: Arc<gents_store::config_client::runtime_endpoints::RuntimeEndpoints>,
) -> ObserverHandle {
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let metrics = Arc::new(ObserverMetrics::default());
    let metrics_for_task = metrics.clone();
    let mut resync_requests = stores.subscribe_resync_requests();
    let mut peer_updates = configured_runtimes.subscribe();
    let (notices, mut notice_rx) = mpsc::unbounded_channel();
    let (retries, mut retry_rx) = mpsc::unbounded_channel::<RetryNow>();

    let task = nuclei::spawn(async move {
        let mut sources = remote::Sources::default();
        let mut loads = Loads::default();
        let mut queue = Queue::default();
        let mut waiters = RetryWaiters::default();
        sources.reconcile(
            &configured_runtimes.records(),
            &endpoints,
            &notices,
            &stores,
            &metrics_for_task,
        );
        loop {
            let wake = queue
                .retry_at
                .values()
                .copied()
                .chain(sources.next_reconnect())
                .min();
            nuclei::select! {
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() { break; }
                }
                changed = peer_updates.changed() => {
                    if changed.is_err() { break; }
                    let previous: Vec<_> = sources.entries.keys().cloned().collect();
                    let removed = sources.reconcile(&configured_runtimes.records(), &endpoints,
                        &notices, &stores, &metrics_for_task);
                    for node in previous.iter().filter(|node| !sources.entries.contains_key(*node)) {
                        clear_node(&stores, node);
                        queue.forget(node);
                    }
                    for node in &removed {
                        queue.forget(node);
                    }
                    loads.cancel_stale(&sources);
                    waiters.settle_unobserved(&sources, &stores);
                }
                retry = retry_rx.recv() => {
                    let Some(RetryNow { node, settled }) = retry else { break; };
                    let now = Instant::now();
                    let nodes: Vec<_> = match &node {
                        Some(node) => vec![node.clone()],
                        None => sources.entries.keys().cloned().collect(),
                    };
                    let mut restarted = false;
                    for node in &nodes {
                        if apply_retry_now(&mut queue, &mut sources, &stores, node, now) {
                            loads.cancel(node);
                            restarted = true;
                        }
                    }
                    if let (Some(node), Some(settled)) = (node, settled) {
                        if restarted {
                            waiters.0.entry(node).or_default().push(settled);
                        } else {
                            let _ = settled.send(stores.runtime_connection(&node));
                        }
                    }
                }
                notice = notice_rx.recv() => {
                    let Some(notice) = notice else { break; };
                    if let Some(generation) = sources.entries.get(&notice.node).filter(|source| source.generation == notice.generation && !source.ended()).map(|source| source.generation) {
                        let applied = apply_source_notice(&mut queue, &mut sources, &stores,
                            &notice.node, generation, notice.event, &metrics_for_task);
                        if applied.is_some_and(SourceNotice::aborts_load) {
                            loads.cancel(&notice.node);
                        }
                        if settles_retry(notice.event) {
                            waiters.settle(&notice.node, &stores);
                        }
                    }
                }
                changed = resync_requests.changed() => {
                    if changed.is_err() { break; }
                    queue.take_requests(&stores);
                }
                // Every exit of this arm falls through to the starts below: a
                // settled read is what makes the node's next read startable.
                Some(joined) = loads.tasks.join_next(), if !loads.tasks.is_empty() => { 'settled: {
                    let load = match joined {
                        Ok(load) => load,
                        Err(error) => {
                            match loads.forget(error.id()) {
                                Some((node, true)) => {
                                    tracing::warn!(node_did = %node, error = %error, "runtime collection reload task failed");
                                    queue.settle_collections(&node, CollectionSettlement::Failed, PartialRead::default());
                                }
                                Some((node, false)) => {
                                    tracing::warn!(node_did = %node, error = %error, "runtime snapshot task failed");
                                    queue.settle(&node, Settlement::TransportFailed, Instant::now());
                                    waiters.settle(&node, &stores);
                                }
                                None => {}
                            }
                            break 'settled;
                        }
                    };
                    if !loads.accept(&load) {
                        break 'settled;
                    }
                    let Load { node, store, captured, fetched, .. } = load;
                    let result = match fetched {
                        Fetched::Node(result) => result,
                        Fetched::Partial(read, result) => {
                            let rows = result.as_ref().map_or(0, ClientStore::row_count) as u64;
                            let settlement = match result {
                                Ok(incoming) => match store.publish_partial_at_read_with(
                                    &captured,
                                    read.clone(),
                                    incoming,
                                    || {
                                        metrics_for_task
                                            .docs_fetched
                                            .fetch_add(rows, Ordering::Release);
                                    },
                                ) {
                                    PartialPublication::Published => {
                                        metrics_for_task.notify_changed();
                                        CollectionSettlement::Published
                                    }
                                    PartialPublication::Superseded => {
                                        CollectionSettlement::Superseded
                                    }
                                    PartialPublication::Deferred => CollectionSettlement::Deferred,
                                },
                                Err(error) => {
                                    tracing::warn!(node_did = %store.node_did(), error = %error, "runtime collection reload failed");
                                    metrics_for_task
                                        .fetch_failures
                                        .fetch_add(1, Ordering::Release);
                                    CollectionSettlement::Failed
                                }
                            };
                            queue.settle_collections(&node, settlement, read);
                            break 'settled;
                        }
                    };
                    let settlement = finish_node_reload(
                        &mut queue,
                        &mut sources,
                        &stores,
                        NodeReload {
                            store: &store,
                            captured: &captured,
                            result,
                        },
                        Instant::now(),
                        &metrics_for_task,
                    );
                    if settlement.connection_event().is_some_and(settles_retry) {
                        waiters.settle(&node, &stores);
                    }
                }}
                _ = async {
                    if let Some(deadline) = wake {
                        nuclei::time::sleep_until(deadline).await;
                    }
                }, if wake.is_some() => {}
            }
            let now = Instant::now();
            if sources.take_due_reconnects(now) {
                for node in sources.reconcile(
                    &configured_runtimes.records(),
                    &endpoints,
                    &notices,
                    &stores,
                    &metrics_for_task,
                ) {
                    queue.forget(&node);
                }
            }
            queue
                .retry_at
                .retain(|_, due| !resync_retry_ready(Some(*due), now));
            let runnable: Vec<_> = queue
                .pending
                .iter()
                .filter(|node| {
                    sources.entries.get(*node).is_some_and(|source| {
                        queue.startable(
                            node,
                            source.generation,
                            loads.in_flight.contains_key(*node),
                        )
                    })
                })
                .cloned()
                .collect();
            for node in runnable {
                queue.start(&node);
                if let Some(source) = sources.entries.get(&node) {
                    let store = stores.ensure(&node);
                    loads.start(node, source, store);
                }
            }
            let collection_runnable: Vec<_> = queue
                .collections
                .keys()
                .filter(|node| {
                    sources.entries.get(*node).is_some_and(|source| {
                        queue.collections_startable(
                            node,
                            source.generation,
                            loads.in_flight.contains_key(*node),
                        )
                    })
                })
                .cloned()
                .collect();
            for node in collection_runnable {
                let read = queue.start_collections(&node);
                if let Some(source) = sources.entries.get(&node) {
                    let store = stores.ensure(&node);
                    loads.start_collections(node, source, store, read);
                }
            }
        }
    });
    ObserverHandle {
        stop_tx,
        task,
        metrics,
        retries,
    }
}

#[cfg(test)]
mod conformance {
    #[test]
    fn requeue_matches_lean() {
        gents_lean_vocab::families::observer_resync_requeue::replay(|i| {
            super::requeue(i.settlement)
        });
    }

    #[test]
    fn retry_matches_lean() {
        gents_lean_vocab::families::observer_resync_retry::replay(|i| super::retry(i.settlement));
    }
}

#[cfg(test)]
mod tests;
