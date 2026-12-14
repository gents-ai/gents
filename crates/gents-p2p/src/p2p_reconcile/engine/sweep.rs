use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::Result;
use defra_node::Node as EmbeddedNode;
use futures::{stream, StreamExt};
use nuclei::sync::CancellationToken;
use rapidhash::{RapidHashMap, RapidHashSet};

use gents_store::identity::NodeIdentity;

use super::super::enrollment_reconcile::EnrollmentAuthorityHandle;
use super::super::intervals::P2pIntervals;
use super::super::{EmbeddedRemoteP2pAdmin, RemoteP2pAdmin};
use super::reconcile::{
    prepare_pairing_peer, reconcile_prepared_peer, transport_entry_names_peer,
    PrefetchedActivePeers,
};
use super::{GraphqlPairingStateStore, PairingStateStore, MAX_CONCURRENT_PEER_PREPARATIONS};

/// An application overlay contributes only while its author is an enabled
/// Agent holding the P2P mutation grant, and a standing replicator keeps
/// pushing until a sweep removes it, so the author's Agent, context and tools
/// wake the reconciler as the pairing documents do rather than waiting for the
/// periodic sweep (`tla/PairingGrantRevocation.tla`, `StrictNoLeak`).
const PAIRING_STATE_COLLECTIONS: [&str; 6] = [
    "PeerPairingDesired",
    "DataPlanePairingDesired",
    "PeerPairingApplied",
    "Agent",
    "AgentContext",
    "Tools",
];

pub async fn run_pairing_reconciler(
    node: Arc<EmbeddedNode>,
    identity: Arc<dyn NodeIdentity>,
    enrollment: EnrollmentAuthorityHandle,
    intervals: P2pIntervals,
    cancel: CancellationToken,
) -> Result<()> {
    if node.p2p_arc().is_none() {
        tracing::debug!(target: "gents::runtime::agent::p2p_reconcile::engine", "pairing reconciler idle because embedded node has no P2P transport");
        cancel.cancelled().await;
        return Ok(());
    }

    let admin = EmbeddedRemoteP2pAdmin::new(node.clone());
    let store =
        GraphqlPairingStateStore::with_enrollment_authority(node.clone(), identity, enrollment);
    let subscription =
        gents_store::subscription_source::subscribe_collections(&node, PAIRING_STATE_COLLECTIONS)?;
    let connections = node.subscribe(&[events::EventName::PeerConnection]);

    let catch_up_node = node.clone();
    let catch_up_cancel = cancel.clone();
    let ((), ()) = futures::join!(
        run_pairing_reconciler_loop(
            &admin,
            &store,
            subscription,
            connections,
            intervals.pairing_sweep,
            &cancel,
        ),
        crate::p2p::broadcast_policy::run_broadcast_catch_up(catch_up_node, catch_up_cancel),
    );
    Ok(())
}

struct PairingCollectionIds {
    peer_desired: Option<String>,
    data_plane_desired: Option<String>,
    peer_applied: Option<String>,
    agent: Option<String>,
    agent_context: Option<String>,
    tools: Option<String>,
}

impl PairingCollectionIds {
    async fn resolve(admin: &dyn RemoteP2pAdmin) -> Self {
        Self {
            peer_desired: admin
                .resolve_collection_id("PeerPairingDesired")
                .await
                .ok()
                .flatten(),
            data_plane_desired: admin
                .resolve_collection_id("DataPlanePairingDesired")
                .await
                .ok()
                .flatten(),
            peer_applied: admin
                .resolve_collection_id("PeerPairingApplied")
                .await
                .ok()
                .flatten(),
            agent: admin.resolve_collection_id("Agent").await.ok().flatten(),
            agent_context: admin
                .resolve_collection_id("AgentContext")
                .await
                .ok()
                .flatten(),
            tools: admin.resolve_collection_id("Tools").await.ok().flatten(),
        }
    }
}

#[derive(Default)]
struct PairingDocIndex {
    doc_peers: RapidHashMap<String, String>,
    data_plane_doc_peers: Option<RapidHashMap<String, String>>,
}

async fn resolve_target_peers(
    admin_ids: &PairingCollectionIds,
    store: &dyn PairingStateStore,
    index: &mut PairingDocIndex,
    batches: &[events::DocumentChangeBatch],
) -> Option<RapidHashSet<String>> {
    if batches.iter().any(|batch| batch.resync_required) {
        return None;
    }
    let mut peer_desired_docs = Vec::new();
    let mut data_plane_docs = Vec::new();
    let mut applied_docs = Vec::new();
    let mut overlay_sources_changed = false;
    for batch in batches {
        for change in &batch.changes {
            if change.doc_id.trim().is_empty() {
                return None;
            }
            let cid = Some(change.collection_id.as_str());
            if cid == admin_ids.peer_desired.as_deref() {
                peer_desired_docs.push(change.doc_id.clone());
            } else if cid == admin_ids.data_plane_desired.as_deref() {
                data_plane_docs.push(change.doc_id.clone());
            } else if cid == admin_ids.peer_applied.as_deref() {
                applied_docs.push(change.doc_id.clone());
            } else if cid == admin_ids.agent.as_deref()
                || cid == admin_ids.agent_context.as_deref()
                || cid == admin_ids.tools.as_deref()
            {
                overlay_sources_changed = true;
            } else {
                return None;
            }
        }
    }

    let mut target_peers = RapidHashSet::default();
    if !peer_desired_docs.is_empty() || !data_plane_docs.is_empty() || !applied_docs.is_empty() {
        let resolved = match store
            .lookup_changed_doc_peers(&peer_desired_docs, &data_plane_docs, &applied_docs)
            .await
        {
            Ok(Some(resolved)) => resolved,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(
                    target: "gents::runtime::agent::p2p_reconcile::engine",
                    error = %error,
                    "targeted pairing change lookup failed; falling back to full sweep"
                );
                return None;
            }
        };
        for doc_id in peer_desired_docs.iter().chain(&applied_docs) {
            if let Some(peer_id) = resolved.matched.get(doc_id) {
                index.doc_peers.insert(doc_id.clone(), peer_id.clone());
                target_peers.insert(peer_id.clone());
            } else if resolved.ignored_doc_ids.contains(doc_id) {
                continue;
            } else {
                let peer_id = index.doc_peers.remove(doc_id)?;
                target_peers.insert(peer_id);
            }
        }
        for doc_id in &data_plane_docs {
            if let Some(peer_id) = resolved.data_plane_matched.get(doc_id) {
                index.doc_peers.insert(doc_id.clone(), peer_id.clone());
                if let Some(map) = index.data_plane_doc_peers.as_mut() {
                    map.insert(doc_id.clone(), peer_id.clone());
                }
                target_peers.insert(peer_id.clone());
            } else if resolved.ignored_doc_ids.contains(doc_id) {
                continue;
            } else {
                let peer_id = index.doc_peers.remove(doc_id)?;
                if let Some(map) = index.data_plane_doc_peers.as_mut() {
                    map.remove(doc_id);
                }
                target_peers.insert(peer_id);
            }
        }
    }
    if overlay_sources_changed {
        let map = index.data_plane_doc_peers.as_ref()?;
        target_peers.extend(map.values().cloned());
    }
    Some(target_peers)
}

struct PairingSweepState<'a> {
    replay_connections: &'a mut BTreeMap<String, bool>,
    failing_peers: &'a mut BTreeSet<String>,
    dropped: &'a mut BTreeSet<String>,
    doc_index: Option<&'a mut PairingDocIndex>,
}

pub(super) async fn run_pairing_reconciler_loop(
    admin: &dyn RemoteP2pAdmin,
    store: &dyn PairingStateStore,
    mut subscription: gents_store::subscription_source::ChangeSubscription,
    mut connections: events::Subscription,
    sweep_interval: std::time::Duration,
    cancel: &CancellationToken,
) {
    let mut interval = nuclei::time::interval(sweep_interval);
    interval.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    let mut replay_connections = BTreeMap::new();
    let mut failing_peers = BTreeSet::<String>::new();
    let mut subscription_open = true;
    let mut dropped = BTreeSet::<String>::new();
    let mut connections_open = true;
    let collection_ids = PairingCollectionIds::resolve(admin).await;
    let mut doc_index = PairingDocIndex::default();

    match sweep_pairings_status_until_cancelled_for_peers(
        admin,
        store,
        &mut PairingSweepState {
            replay_connections: &mut replay_connections,
            failing_peers: &mut failing_peers,
            dropped: &mut dropped,
            doc_index: Some(&mut doc_index),
        },
        None,
        cancel,
    )
    .await
    {
        SweepStatus::Cancelled => return,
        SweepStatus::Succeeded => interval.reset(),
        SweepStatus::Failed => {}
    }

    loop {
        nuclei::select! {
            biased;
            _ = cancel.cancelled() => return,
            _ = interval.tick() => {
                if !sweep_pairings_logged_until_cancelled_for_peers(
                    admin,
                    store,
                    &mut PairingSweepState {
                        replay_connections: &mut replay_connections,
                        failing_peers: &mut failing_peers,
                        dropped: &mut dropped,
                        doc_index: Some(&mut doc_index),
                    },
                    None,
                    cancel,
                ).await {
                    return;
                }
            }
            message = connections.recv(), if connections_open => {
                let Some(message) = message else {
                    tracing::warn!(target: "gents::runtime::agent::p2p_reconcile::engine", "pairing reconciler peer-connection subscription closed; reconnects wait for periodic sweeps");
                    connections_open = false;
                    continue;
                };
                let mut reconnected = record_peer_connection(&message, &mut dropped);
                while let Ok(message) = connections.try_recv() {
                    reconnected |= record_peer_connection(&message, &mut dropped);
                }
                if connections.check_and_reset_dropped() > 0 {
                    // A lost disconnect cannot be attributed to a peer.
                    replay_connections.values_mut().for_each(|active| *active = false);
                    reconnected = true;
                }
                if !reconnected {
                    continue;
                }
                if !sweep_pairings_logged_until_cancelled_for_peers(
                    admin,
                    store,
                    &mut PairingSweepState {
                        replay_connections: &mut replay_connections,
                        failing_peers: &mut failing_peers,
                        dropped: &mut dropped,
                        doc_index: Some(&mut doc_index),
                    },
                    None,
                    cancel,
                ).await {
                    return;
                }
            }
            batch = subscription.recv(), if subscription_open => {
                let Some(batch) = batch else {
                    tracing::warn!(target: "gents::runtime::agent::p2p_reconcile::engine", "pairing reconciler document-change subscription closed; continuing with periodic sweeps");
                    subscription_open = false;
                    continue;
                };
                let mut batches = vec![batch];
                loop {
                    match subscription.try_recv() {
                        Ok(more) => batches.push(more),
                        Err(events::TryRecvError::Empty) => break,
                        Err(events::TryRecvError::Disconnected) => {
                            tracing::warn!(target: "gents::runtime::agent::p2p_reconcile::engine", "pairing reconciler document-change subscription closed; continuing with periodic sweeps");
                            subscription_open = false;
                            break;
                        }
                    }
                }
                for batch in &batches {
                    if gents_store::subscription_source::overflowed(batch) {
                        tracing::warn!(target: "gents::runtime::agent::p2p_reconcile::engine",
                            updates = batch.updates,
                            "pairing reconciler document-change capacity exceeded; performing authoritative sweep"
                        );
                    }
                }
                let target_peers = resolve_target_peers(
                    &collection_ids,
                    store,
                    &mut doc_index,
                    &batches,
                ).await;
                if let Some(peers) = target_peers.as_ref() {
                    if peers.is_empty() {
                        continue;
                    }
                }
                if !sweep_pairings_logged_until_cancelled_for_peers(
                    admin,
                    store,
                    &mut PairingSweepState {
                        replay_connections: &mut replay_connections,
                        failing_peers: &mut failing_peers,
                        dropped: &mut dropped,
                        doc_index: Some(&mut doc_index),
                    },
                    target_peers.as_ref(),
                    cancel,
                ).await {
                    return;
                }
            }
        }
    }
}

/// Record one transport connection change; true when a peer connected. A
/// disconnect is kept until a sweep consumes it, so a drop and reconnect
/// between two sweeps still replays.
fn record_peer_connection(message: &events::Message, dropped: &mut BTreeSet<String>) -> bool {
    let Some(change) = message.as_peer_connection() else {
        return false;
    };
    if !change.connected {
        dropped.insert(change.peer_id.clone());
    }
    change.connected
}

#[cfg(test)]
pub(super) async fn sweep_pairings_logged_until_cancelled(
    admin: &dyn RemoteP2pAdmin,
    store: &dyn PairingStateStore,
    replay_connections: &mut BTreeMap<String, bool>,
    failing_peers: &mut BTreeSet<String>,
    dropped: &mut BTreeSet<String>,
    cancel: &CancellationToken,
) -> bool {
    sweep_pairings_logged_until_cancelled_for_peers(
        admin,
        store,
        &mut PairingSweepState {
            replay_connections,
            failing_peers,
            dropped,
            doc_index: None,
        },
        None,
        cancel,
    )
    .await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SweepStatus {
    Cancelled,
    Succeeded,
    Failed,
}

async fn sweep_pairings_logged_until_cancelled_for_peers(
    admin: &dyn RemoteP2pAdmin,
    store: &dyn PairingStateStore,
    state: &mut PairingSweepState<'_>,
    target_peers: Option<&RapidHashSet<String>>,
    cancel: &CancellationToken,
) -> bool {
    sweep_pairings_status_until_cancelled_for_peers(admin, store, state, target_peers, cancel).await
        != SweepStatus::Cancelled
}

async fn sweep_pairings_status_until_cancelled_for_peers(
    admin: &dyn RemoteP2pAdmin,
    store: &dyn PairingStateStore,
    state: &mut PairingSweepState<'_>,
    target_peers: Option<&RapidHashSet<String>>,
    cancel: &CancellationToken,
) -> SweepStatus {
    nuclei::select! {
        biased;
        _ = cancel.cancelled() => SweepStatus::Cancelled,
        succeeded = sweep_pairings_logged(admin, store, state, target_peers) => {
            if succeeded {
                SweepStatus::Succeeded
            } else {
                SweepStatus::Failed
            }
        }
    }
}

async fn sweep_pairings_logged(
    admin: &dyn RemoteP2pAdmin,
    store: &dyn PairingStateStore,
    state: &mut PairingSweepState<'_>,
    target_peers: Option<&RapidHashSet<String>>,
) -> bool {
    match sweep_pairings_after_drops_with_scope(
        admin,
        store,
        state.replay_connections,
        state.failing_peers,
        state.dropped,
        target_peers,
        state.doc_index.as_deref_mut(),
    )
    .await
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(target: "gents::runtime::agent::p2p_reconcile::engine", error = %error, "pairing reconciler sweep failed; retrying on next tick");
            false
        }
    }
}

#[cfg(test)]
pub(super) async fn sweep_pairings(
    admin: &dyn RemoteP2pAdmin,
    store: &dyn PairingStateStore,
    replay_connections: &mut BTreeMap<String, bool>,
    failing_peers: &mut BTreeSet<String>,
) -> Result<()> {
    sweep_pairings_after_drops(
        admin,
        store,
        replay_connections,
        failing_peers,
        &mut BTreeSet::new(),
    )
    .await
}

#[cfg(test)]
pub(super) async fn sweep_pairings_after_drops(
    admin: &dyn RemoteP2pAdmin,
    store: &dyn PairingStateStore,
    replay_connections: &mut BTreeMap<String, bool>,
    failing_peers: &mut BTreeSet<String>,
    dropped: &mut BTreeSet<String>,
) -> Result<()> {
    sweep_pairings_after_drops_with_scope(
        admin,
        store,
        replay_connections,
        failing_peers,
        dropped,
        None,
        None,
    )
    .await
}

/// Sweep every pairing (or `target_peers` when scoped by a change batch); a peer
/// whose transport `dropped` since the last sweep replays even when it is
/// connected again.
async fn sweep_pairings_after_drops_with_scope(
    admin: &dyn RemoteP2pAdmin,
    store: &dyn PairingStateStore,
    replay_connections: &mut BTreeMap<String, bool>,
    failing_peers: &mut BTreeSet<String>,
    dropped: &mut BTreeSet<String>,
    target_peers: Option<&RapidHashSet<String>>,
    doc_index: Option<&mut PairingDocIndex>,
) -> Result<()> {
    if target_peers.is_some_and(RapidHashSet::is_empty) {
        return Ok(());
    }
    store.begin_sweep().await?;
    let (peer_ids, mut applied) = match target_peers {
        None => {
            let snapshot = store.load_sweep_snapshot().await?;
            if let Some(index) = doc_index {
                index.doc_peers = snapshot.doc_peers;
                index.data_plane_doc_peers = snapshot.data_plane_doc_peers;
            }
            (snapshot.peer_ids, snapshot.applied)
        }
        Some(peers) => {
            let peer_ids = peers.iter().cloned().collect::<BTreeSet<_>>();
            let applied = store.load_applied_many(&peer_ids).await?;
            if let Some(index) = doc_index {
                for (peer_id, row) in &applied {
                    if let Some(doc_id) = &row.doc_id {
                        index.doc_peers.insert(doc_id.clone(), peer_id.clone());
                    }
                    for doc_id in &row.duplicate_doc_ids {
                        index.doc_peers.insert(doc_id.clone(), peer_id.clone());
                    }
                }
            }
            (peer_ids, applied)
        }
    };
    if peer_ids.is_empty() {
        if target_peers.is_none() {
            dropped.clear();
        }
        store.end_sweep().await;
        return Ok(());
    }

    let prefetched_active_peers = match admin.active_peers().await {
        Ok(peers) => Some(peers),
        Err(error) => {
            tracing::debug!(target: "gents::runtime::agent::p2p_reconcile::engine",
                error = %error,
                "active-peer read failed; assuming peers are not connected"
            );
            None
        }
    };
    let mut cached_replicators = admin.list_replicators().await.ok();
    let mut resolved_names = RapidHashMap::default();

    let preparation_inputs = peer_ids
        .into_iter()
        .map(|peer_id| {
            let was_active = replay_connections.get(&peer_id).copied();
            (peer_id, was_active)
        })
        .collect::<Vec<_>>();
    let dropped_peers = &*dropped;
    let active_snapshot = PrefetchedActivePeers::Snapshot(prefetched_active_peers.as_deref());
    let mut preparations =
        stream::iter(preparation_inputs.into_iter().map(|(peer_id, was_active)| {
            let applied = applied.remove(&peer_id).unwrap_or_default();
            async move {
                let force_replay_when_active = was_active.is_none_or(|active| !active);
                prepare_pairing_peer(
                    admin,
                    store,
                    peer_id,
                    force_replay_when_active,
                    dropped_peers,
                    Some(applied),
                    active_snapshot,
                )
                .await
            }
        }))
        .buffer_unordered(MAX_CONCURRENT_PEER_PREPARATIONS);

    let mut swept_transport_peers = RapidHashSet::default();
    while let Some(prepared) = preparations.next().await {
        let peer_id = prepared.peer_id.clone();
        let active_before = prepared.active_before;
        let consumed_transport_peers = prepared.consumed_transport_peers.clone();
        let (tick_succeeded, active_after) = match reconcile_prepared_peer(
            admin,
            store,
            prepared,
            &mut cached_replicators,
            &mut resolved_names,
        )
        .await
        {
            Ok(outcome) => {
                if !outcome.ops_applied.is_empty() || !outcome.ensured_replicators.is_empty() {
                    cached_replicators = None;
                }
                if outcome.desired_read_failed {
                    let was_active = replay_connections.get(&peer_id).copied().unwrap_or(false);
                    replay_connections.insert(peer_id.clone(), was_active && active_before);
                    continue;
                }
                swept_transport_peers.insert(peer_id.clone());
                swept_transport_peers.extend(consumed_transport_peers);
                if !outcome.ops_applied.is_empty() {
                    tracing::info!(target: "gents::runtime::agent::p2p_reconcile::engine",
                        peer_id = %outcome.peer_id,
                        ops = ?outcome.ops_applied,
                        "pairing reconcile applied operations"
                    );
                }
                if !outcome.ensured_replicators.is_empty() {
                    tracing::info!(target: "gents::runtime::agent::p2p_reconcile::engine",
                        peer_id = %outcome.peer_id,
                        replicators = ?outcome.ensured_replicators,
                        "replayed agent-target replicators after peer reconnect"
                    );
                }
                (true, outcome.peer_active)
            }
            Err(error) => {
                cached_replicators = None;
                if failing_peers.insert(peer_id.clone()) {
                    tracing::warn!(target: "gents::runtime::agent::p2p_reconcile::engine",
                        peer_id = %peer_id,
                        error = ?error,
                        "pairing reconcile tick failing (will retry each sweep; further failures logged at debug)"
                    );
                } else {
                    tracing::debug!(target: "gents::runtime::agent::p2p_reconcile::engine",
                        peer_id = %peer_id,
                        error = ?error,
                        "pairing reconcile tick still failing"
                    );
                }
                (false, false)
            }
        };
        if tick_succeeded && failing_peers.remove(&peer_id) {
            tracing::info!(target: "gents::runtime::agent::p2p_reconcile::engine", peer_id = %peer_id, "pairing reconcile recovered for peer");
        }
        replay_connections.insert(peer_id.clone(), tick_succeeded && active_after);
    }
    drop(preparations);
    if target_peers.is_none() {
        dropped.clear();
    } else if !swept_transport_peers.is_empty() {
        dropped.retain(|entry| {
            !swept_transport_peers
                .iter()
                .any(|peer| transport_entry_names_peer(entry, peer))
        });
    }
    store.end_sweep().await;
    Ok(())
}
