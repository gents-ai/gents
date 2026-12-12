#[cfg(test)]
use crate::node_scope::ContextCalls as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use events::{DocumentChangeBatch, DocumentChangeSubscription, EventName, Subscription};
use nuclei::sync::watch;

use crate::local::document_acp;

/// Monotonic per-node Local ACP authorization revision and change broadcaster.
/// Read BEFORE opening a snapshot (`current_auth_rev`) and bumped AFTER a Local
/// ACP relationship write commits (`bump_local_auth_rev`), preserving the
/// `EventDelivery.TenantProbe` pre-snapshot ordering invariant.
struct LocalAuthRevision {
    rev: AtomicU64,
    tx: watch::Sender<u64>,
}

impl Default for LocalAuthRevision {
    fn default() -> Self {
        let (tx, _rx) = watch::channel(0u64);
        Self {
            rev: AtomicU64::new(0),
            tx,
        }
    }
}

impl LocalAuthRevision {
    fn for_arc(node: &Arc<EmbeddedNode>) -> Arc<Self> {
        crate::node_extension::attached_or_default::<Self>(node)
    }

    fn attached(node: &EmbeddedNode) -> Option<Arc<Self>> {
        crate::node_extension::attached::<Self>(node)
    }

    /// Advances the monotonic revision counter without emitting a second
    /// local watch wakeup (used when Vera's `AcpCacheInvalidated` event is
    /// already delivering the wakeup batch).
    fn bump_rev_only(&self) -> u64 {
        self.rev.fetch_add(1, Ordering::AcqRel) + 1
    }
}

/// Current monotonic Local ACP authorization revision for `node`.
/// Callers MUST read this BEFORE opening a DefraDB read snapshot when recording
/// per-actor `NotVisibleToActor` suppression (`EventDelivery.TenantProbe`).
pub fn current_auth_rev(node: &Arc<EmbeddedNode>) -> u64 {
    LocalAuthRevision::for_arc(node).rev.load(Ordering::Acquire)
}

/// Bump the monotonic Local ACP authorization revision AFTER a relationship
/// write has committed and become visible, waking all active change watchers.
pub fn bump_local_auth_rev(node: &Arc<EmbeddedNode>) -> u64 {
    let state = LocalAuthRevision::for_arc(node);
    let next = state.rev.fetch_add(1, Ordering::AcqRel) + 1;
    let _ = state.tx.send(next);
    next
}

/// Subscribe to Local ACP authorization-revision bumps on `node`.
pub fn subscribe_local_auth_rev(node: &Arc<EmbeddedNode>) -> watch::Receiver<u64> {
    LocalAuthRevision::for_arc(node).tx.subscribe()
}

pub(crate) fn attach_local_auth_rev(node: &Arc<EmbeddedNode>) {
    let _ = LocalAuthRevision::for_arc(node);
}

pub trait UpdateSubscriptionSource: Send + Sync {
    fn subscribe_updates(&self) -> Subscription;
    fn subscribe_changes(&self, collection_ids: Vec<String>) -> ChangeSubscription;
}

impl UpdateSubscriptionSource for EmbeddedNode {
    fn subscribe_updates(&self) -> Subscription {
        self.subscribe(&[EventName::Update])
    }

    fn subscribe_changes(&self, collection_ids: Vec<String>) -> ChangeSubscription {
        subscribe(self, collection_ids)
    }
}

impl UpdateSubscriptionSource for Arc<EmbeddedNode> {
    fn subscribe_updates(&self) -> Subscription {
        self.as_ref().subscribe(&[EventName::Update])
    }

    fn subscribe_changes(&self, collection_ids: Vec<String>) -> ChangeSubscription {
        subscribe_arc(self, collection_ids)
    }
}

/// What a watcher's change subscription delivers (`AccessWake.Event`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeEvent {
    RowsChanged,
    AccessChanged,
}

/// What a watcher reads again when an event arrives (`AccessWake.Delivery`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    ChangedDocuments,
    WholeScope,
}

/// `AccessWake.delivery`.
pub fn delivery(event: ChangeEvent) -> Delivery {
    match event {
        ChangeEvent::RowsChanged => Delivery::ChangedDocuments,
        ChangeEvent::AccessChanged => Delivery::WholeScope,
    }
}

/// Changes in a watcher's collections and changes of the provider's access
/// state (`AccessWake`): on Vera via `AcpCacheInvalidated`, and on Local ACP
/// via `LocalAuthRevision` post-commit relationship-write notifications.
pub struct ChangeSubscription {
    rows: DocumentChangeSubscription,
    access: Option<Subscription>,
    local_access: Option<watch::Receiver<u64>>,
    local_rev: Option<Arc<LocalAuthRevision>>,
}

impl From<DocumentChangeSubscription> for ChangeSubscription {
    /// Row changes alone.
    fn from(rows: DocumentChangeSubscription) -> Self {
        Self {
            rows,
            access: None,
            local_access: None,
            local_rev: None,
        }
    }
}

impl ChangeSubscription {
    /// `access` delivers the node's `AcpCacheInvalidated` events.
    pub fn new(rows: DocumentChangeSubscription, access: Option<Subscription>) -> Self {
        Self {
            rows,
            access,
            local_access: None,
            local_rev: None,
        }
    }

    /// Attach both provider `AcpCacheInvalidated` and Local ACP `auth_rev` wakes.
    pub fn with_local_access(
        rows: DocumentChangeSubscription,
        access: Option<Subscription>,
        local_access: Option<watch::Receiver<u64>>,
    ) -> Self {
        Self {
            rows,
            access,
            local_access,
            local_rev: None,
        }
    }

    fn with_local_access_and_rev(
        rows: DocumentChangeSubscription,
        access: Option<Subscription>,
        local_access: Option<watch::Receiver<u64>>,
        local_rev: Option<Arc<LocalAuthRevision>>,
    ) -> Self {
        Self {
            rows,
            access,
            local_access,
            local_rev,
        }
    }

    /// The next batch of row changes, or an access change as a batch that
    /// asks for the whole scope. Every access change queued is taken with it:
    /// the read that follows sees all of them. Cancel-safe.
    pub async fn recv(&mut self) -> Option<DocumentChangeBatch> {
        loop {
            match (self.access.as_mut(), self.local_access.as_mut()) {
                (None, None) => return self.rows.recv().await,
                (Some(access), None) => {
                    nuclei::select! {
                        batch = self.rows.recv() => return batch,
                        message = access.recv() => match message {
                            Some(_) => {
                                while access.try_recv().is_ok() {}
                                if let Some(rev) = self.local_rev.as_ref() {
                                    rev.bump_rev_only();
                                }
                                if let Some(local) = self.local_access.as_mut() {
                                    let _ = local.borrow_and_update();
                                }
                                return Some(access_batch());
                            }
                            None => self.access = None,
                        },
                    }
                }
                (None, Some(local)) => {
                    nuclei::select! {
                        batch = self.rows.recv() => return batch,
                        changed = local.changed() => match changed {
                            Ok(()) => {
                                let _ = local.borrow_and_update();
                                return Some(access_batch());
                            }
                            Err(_) => self.local_access = None,
                        },
                    }
                }
                (Some(access), Some(local)) => {
                    nuclei::select! {
                        batch = self.rows.recv() => return batch,
                        message = access.recv() => match message {
                            Some(_) => {
                                while access.try_recv().is_ok() {}
                                if let Some(rev) = self.local_rev.as_ref() {
                                    rev.bump_rev_only();
                                }
                                if let Some(local) = self.local_access.as_mut() {
                                    let _ = local.borrow_and_update();
                                }
                                return Some(access_batch());
                            }
                            None => self.access = None,
                        },
                        changed = local.changed() => match changed {
                            Ok(()) => {
                                let _ = local.borrow_and_update();
                                return Some(access_batch());
                            }
                            Err(_) => self.local_access = None,
                        },
                    }
                }
            }
        }
    }

    /// Non-blocking variant of [`Self::recv`].
    pub fn try_recv(&mut self) -> std::result::Result<DocumentChangeBatch, events::TryRecvError> {
        if let Some(access) = self.access.as_mut() {
            match access.try_recv() {
                Ok(_) => {
                    while access.try_recv().is_ok() {}
                    if let Some(rev) = self.local_rev.as_ref() {
                        rev.bump_rev_only();
                    }
                    if let Some(local) = self.local_access.as_mut() {
                        let _ = local.borrow_and_update();
                    }
                    return Ok(access_batch());
                }
                Err(events::TryRecvError::Empty) => {}
                Err(events::TryRecvError::Disconnected) => {
                    self.access = None;
                }
            }
        }
        if let Some(local) = self.local_access.as_mut() {
            match local.has_changed() {
                Ok(true) => {
                    let _ = local.borrow_and_update();
                    return Ok(access_batch());
                }
                Ok(false) => {}
                Err(_) => {
                    self.local_access = None;
                }
            }
        }
        self.rows.try_recv()
    }
}

fn access_batch() -> DocumentChangeBatch {
    DocumentChangeBatch {
        changes: Vec::new(),
        resync_required: delivery(ChangeEvent::AccessChanged) == Delivery::WholeScope,
        updates: 0,
    }
}

/// Whether `batch` is an access change rather than row changes: it asks for
/// the whole scope and carries no update.
pub fn access_changed(batch: &DocumentChangeBatch) -> bool {
    batch.resync_required && batch.updates == 0 && batch.changes.is_empty()
}

/// Whether `batch` asks for the whole scope because more documents changed
/// than the subscription holds, rather than because access changed.
pub fn overflowed(batch: &DocumentChangeBatch) -> bool {
    batch.resync_required && !access_changed(batch)
}

/// Subscribe to changes in `collection_ids` and to provider access changes
/// (Vera `AcpCacheInvalidated` and Local ACP `LocalAuthRevision`).
pub fn subscribe_arc(node: &Arc<EmbeddedNode>, collection_ids: Vec<String>) -> ChangeSubscription {
    let wakes = document_acp::access_wakes(document_acp::provider_of(node));
    let access = wakes.then(|| node.subscribe(&[EventName::AcpCacheInvalidated]));
    let local_rev = wakes.then(|| LocalAuthRevision::for_arc(node));
    let local_access = local_rev.as_ref().map(|rev| rev.tx.subscribe());
    ChangeSubscription::with_local_access_and_rev(
        node.subscribe_collection_changes(collection_ids),
        access,
        local_access,
        local_rev,
    )
}

/// Subscribe to changes in `collection_ids` and to provider access changes
/// (Vera `AcpCacheInvalidated` and attached Local ACP `LocalAuthRevision`).
pub fn subscribe(node: &EmbeddedNode, collection_ids: Vec<String>) -> ChangeSubscription {
    let wakes = document_acp::access_wakes(document_acp::provider_of(node));
    let access = wakes.then(|| node.subscribe(&[EventName::AcpCacheInvalidated]));
    let local_rev = wakes.then(|| LocalAuthRevision::attached(node)).flatten();
    let local_access = local_rev.as_ref().map(|rev| rev.tx.subscribe());
    ChangeSubscription::with_local_access_and_rev(
        node.subscribe_collection_changes(collection_ids),
        access,
        local_access,
        local_rev,
    )
}

/// Resolve installed collection names to the `collection_id`s that scoped
/// change subscriptions match. DefraDB keeps a collection's id stable across
/// schema patches, so a resolved scope never needs refreshing.
pub fn collection_ids<'a>(
    node: &EmbeddedNode,
    names: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<String>> {
    names
        .into_iter()
        .map(|name| {
            node.get_collection(name)?
                .map(|collection| collection.collection_id)
                .with_context(|| format!("{name} schema is not installed"))
        })
        .collect()
}

/// Subscribe to coalesced changes in the named collections only. Subscribe
/// before the initial read so a change committed in between stays pending.
pub fn subscribe_collections<'a>(
    node: &EmbeddedNode,
    names: impl IntoIterator<Item = &'a str>,
) -> Result<ChangeSubscription> {
    Ok(subscribe(node, collection_ids(node, names)?))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[derive(Debug, Clone, Copy, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Event {
        RowsChanged,
        AccessChanged,
    }

    #[derive(Debug, Clone, Copy, serde::Serialize)]
    #[serde(rename_all = "snake_case")]
    enum Scope {
        ChangedDocuments,
        WholeScope,
    }

    #[test]
    fn delivery_matches_the_lean_model() {
        gents_lean_vocab::families::access_wake_delivery::replay::<Scope, Event>(|input| {
            let event = match input.event {
                Event::RowsChanged => ChangeEvent::RowsChanged,
                Event::AccessChanged => ChangeEvent::AccessChanged,
            };
            match delivery(event) {
                Delivery::ChangedDocuments => Scope::ChangedDocuments,
                Delivery::WholeScope => Scope::WholeScope,
            }
        });
    }

    fn cache_invalidated() -> events::Message {
        events::Message::acp_cache_invalidated(events::AcpCacheInvalidatedData {
            height: 2,
            module_state_root: "new".into(),
            previous_root: "old".into(),
            entries_invalidated: 1,
        })
    }

    /// TLA `AccessWake`: an access change wakes the watcher once for all the
    /// changes queued before it reads, as a batch asking for its whole scope,
    /// and row changes still arrive as row changes.
    #[nuclei::test]
    async fn access_changes_wake_a_subscription_that_listens_for_them() {
        use events::Bus as _;
        let bus = events::ChannelBus::new();
        let mut listening = ChangeSubscription::new(
            bus.subscribe_collection_changes(vec!["watched".into()]),
            Some(bus.subscribe(&[EventName::AcpCacheInvalidated])),
        );
        let mut rows_only =
            ChangeSubscription::from(bus.subscribe_collection_changes(vec!["watched".into()]));
        bus.publish(cache_invalidated());
        bus.publish(cache_invalidated());

        let batch = nuclei::time::timeout(Duration::from_secs(5), listening.recv())
            .await
            .expect("an access change wakes a listening subscription")
            .expect("subscription open");
        assert!(access_changed(&batch), "{batch:?}");
        assert!(
            nuclei::time::timeout(Duration::from_millis(50), listening.recv())
                .await
                .is_err(),
            "queued access changes wake it once"
        );
        assert!(
            nuclei::time::timeout(Duration::from_millis(50), rows_only.recv())
                .await
                .is_err(),
            "a subscription on the node's own store is not woken by access changes"
        );

        let block = b"watched:doc".to_vec();
        let cid = defra_core::block::generate_cid_from_bytes(&block).unwrap();
        bus.publish(events::Message::update(events::Update::new(
            "doc".to_owned(),
            cid,
            "watched".to_owned(),
            block,
            false,
            true,
        )));
        for subscription in [&mut listening, &mut rows_only] {
            let batch = nuclei::time::timeout(Duration::from_secs(5), subscription.recv())
                .await
                .expect("a row change wakes the subscription")
                .expect("subscription open");
            assert!(!access_changed(&batch), "{batch:?}");
            assert_eq!(batch.changes.len(), 1);
        }
    }

    #[nuclei::test]
    async fn scoped_changes_survive_a_schema_patch_and_ignore_other_collections() {
        let node = EmbeddedNode::builder().build().await.unwrap();
        node.add_collection("type Watched { value: String } type Unwatched { value: String }")
            .await
            .unwrap();
        assert!(collection_ids(&node, ["Missing"]).is_err());
        let watched = collection_ids(&node, ["Watched"]).unwrap();
        let mut changes = subscribe_collections(&node, ["Watched"]).unwrap();
        node.patch_collection_as(
            &defra_core::RequestContext::default(),
            r#"[{"op":"add","path":"/Watched/Fields/-","value":{"Name":"extra","Kind":"String"}}]"#,
        )
        .await
        .unwrap();
        assert_eq!(collection_ids(&node, ["Watched"]).unwrap(), watched);

        let unwatched = node
            .execute(r#"mutation { create_Unwatched(input: { value: "x" }) { _docID } }"#)
            .await;
        assert!(!unwatched.has_errors(), "{:?}", unwatched.errors);
        let created = node
            .execute(r#"mutation { create_Watched(input: { value: "y", extra: "z" }) { _docID } }"#)
            .await;
        assert!(!created.has_errors(), "{:?}", created.errors);

        let batch = nuclei::time::timeout(Duration::from_secs(5), changes.recv())
            .await
            .expect("watched write wakes the subscription")
            .expect("subscription open");
        assert!(!batch.resync_required);
        assert!(!batch.changes.is_empty());
        assert!(batch
            .changes
            .iter()
            .all(|change| change.collection_id == watched[0]));
    }
}
