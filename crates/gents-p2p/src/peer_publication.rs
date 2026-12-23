use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_store::identity::NodeIdentity;
use gents_store::local::document_acp::{node_periodic, Periodic, PeriodicLoop};
use nuclei::sync::{watch, CancellationToken};

use crate::p2p::broadcast_gating::{
    configured_hub_count, decide_broadcast_activity, record_broadcast_status, BroadcastActivity,
    BroadcastAudience, BroadcastStatusSnapshot, TransportMode,
};
use crate::p2p_reconcile::enrollment_member_authority::{
    load_status_enrollment_approvals, EnrollmentAuthorityOutcome,
};
use crate::p2p_reconcile::enrollment_reconcile::{
    EnrollmentAuthorityHandle, EnrollmentAuthorityState,
};

/// Wake collection written after the pairing reconciler installs a replicator
/// (`PeerPublicationGate.tla`, `WakeOnApplied`).
const PAIRING_APPLIED_COLLECTION: [&str; 1] = ["PeerPairingApplied"];

/// Whether `publication` stays idle on `node` (`Identity.NodePublication.periodic`):
/// when it does, this records `AwaitsTransportGrants` on the node, logs once,
/// and returns only once `cancel` fires so the caller opens no subscriptions
/// and writes nothing.
pub(crate) async fn idles(
    node: &Arc<EmbeddedNode>,
    publication: Periodic,
    cancel: &CancellationToken,
) -> bool {
    if node_periodic(node, publication) == PeriodicLoop::Beats {
        return false;
    }
    let transport = if gents_store::node_access::operations(node).is_some() {
        TransportMode::Enabled
    } else {
        TransportMode::Disabled
    };
    let hub_count = configured_hub_count(node);
    record_broadcast_status(
        node,
        BroadcastStatusSnapshot {
            activity: decide_broadcast_activity(
                transport,
                PeriodicLoop::Idle,
                BroadcastAudience::default(),
            ),
            connected_peer_count: 0,
            enrolled_peer_count: 0,
            replicator_count: 0,
            hub_count,
            audience_known: true,
        },
    );
    tracing::info!(
        ?publication,
        "peer publication waits for the home's provider to grant transport relationships"
    );
    cancel.cancelled().await;
    true
}

/// Record disabled broadcast state when an embedded node has no P2P transport
/// without opening event or collection subscriptions.
pub(crate) fn record_disabled(node: &Arc<EmbeddedNode>, publication: Periodic) {
    let provider = node_periodic(node, publication);
    record_broadcast_status(
        node,
        BroadcastStatusSnapshot {
            activity: decide_broadcast_activity(
                TransportMode::Disabled,
                provider,
                BroadcastAudience::default(),
            ),
            connected_peer_count: 0,
            enrolled_peer_count: 0,
            replicator_count: 0,
            hub_count: 0,
            audience_known: true,
        },
    );
}

/// Single owner of periodic peer-publication gating and wake subscriptions
/// (`Proofs/P2P/BroadcastGating.lean`, `PeerPublicationGate.tla`).
///
/// External premise: `defradb.rs@9c9d52a` (`pinc/src/endpoint.rs:571-607`)
/// inserts a peer into its connected-peers map before emitting `PeerConnected`,
/// so subscribing before initial observation and re-reading `connected_peers()`
/// after each wake observes every connected peer.
pub(crate) struct PeerPublicationGate {
    node: Arc<EmbeddedNode>,
    publication: Periodic,
    enrollment: Option<EnrollmentAuthorityHandle>,
    identity: Option<Arc<dyn NodeIdentity>>,
    connections: Option<events::Subscription>,
    pairing_applied: Option<gents_store::subscription_source::ChangeSubscription>,
    enrollment_changes: Option<watch::Receiver<EnrollmentAuthorityState>>,
    idle_logged: bool,
}

impl PeerPublicationGate {
    /// Subscribes to peer-connection, pairing-applied, and enrollment-authority
    /// events before any initial audience observation (`PeerPublicationGate.tla`,
    /// `SubscribeFirst`).
    pub(crate) fn new(
        node: Arc<EmbeddedNode>,
        publication: Periodic,
        enrollment: Option<EnrollmentAuthorityHandle>,
        identity: Option<Arc<dyn NodeIdentity>>,
    ) -> Self {
        let connections = Some(node.subscribe(&[events::EventName::PeerConnection]));
        let pairing_applied = match gents_store::subscription_source::subscribe_collections(
            &node,
            PAIRING_APPLIED_COLLECTION,
        ) {
            Ok(subscription) => Some(subscription),
            Err(error) => {
                tracing::warn!(
                    ?publication,
                    error = %error,
                    "peer publication gate failed to subscribe to PeerPairingApplied; replicator wakes fall back to periodic ticks"
                );
                None
            }
        };
        let enrollment_changes = enrollment
            .as_ref()
            .map(EnrollmentAuthorityHandle::subscribe_changes);
        Self {
            node,
            publication,
            enrollment,
            identity,
            connections,
            pairing_applied,
            enrollment_changes,
            idle_logged: false,
        }
    }

    /// Evaluates live audience and provider eligibility, recording the latest
    /// snapshot on the node. Returns `None` if `cancel` fired before a decision
    /// completed so callers never write after cancellation.
    pub(crate) async fn evaluate(
        &mut self,
        cancel: &CancellationToken,
    ) -> Option<BroadcastStatusSnapshot> {
        if cancel.is_cancelled() {
            return None;
        }
        let provider = node_periodic(&self.node, self.publication);
        let Some(p2p) = gents_store::node_access::operations(&self.node) else {
            let snapshot = BroadcastStatusSnapshot {
                activity: decide_broadcast_activity(
                    TransportMode::Disabled,
                    provider,
                    BroadcastAudience::default(),
                ),
                connected_peer_count: 0,
                enrolled_peer_count: 0,
                replicator_count: 0,
                hub_count: 0,
                audience_known: true,
            };
            record_broadcast_status(&self.node, snapshot.clone());
            return Some(snapshot);
        };

        if provider == PeriodicLoop::Idle {
            let snapshot = BroadcastStatusSnapshot {
                activity: decide_broadcast_activity(
                    TransportMode::Enabled,
                    provider,
                    BroadcastAudience::default(),
                ),
                connected_peer_count: 0,
                enrolled_peer_count: 0,
                replicator_count: 0,
                hub_count: configured_hub_count(&self.node),
                audience_known: true,
            };
            record_broadcast_status(&self.node, snapshot.clone());
            return Some(snapshot);
        }

        let hub_count = configured_hub_count(&self.node);
        let mut audience_known = true;

        let mut connected_peer_count = match p2p.connected_peers().await {
            Ok(peers) => peers.len(),
            Err(error) => {
                tracing::warn!(
                    ?self.publication,
                    error = %error,
                    "peer publication gate failed to list connected peers"
                );
                audience_known = false;
                0
            }
        };

        let mut replicator_count = match p2p.get_replicators().await {
            Ok(replicators) => replicators.len(),
            Err(error) => {
                tracing::warn!(
                    ?self.publication,
                    error = %error,
                    "peer publication gate failed to list replicators"
                );
                audience_known = false;
                0
            }
        };

        let mut enrolled_peer_count = 0usize;
        if let Some(enrollment) = self.enrollment.clone() {
            if hub_count == 0
                && connected_peer_count == 0
                && replicator_count == 0
                && enrollment.active_enrolled_peer_count().is_none()
            {
                let woke_on_audience = self.wait_initial_authority_or_wake(cancel).await;
                if cancel.is_cancelled() {
                    return None;
                }
                if woke_on_audience {
                    if let Ok(peers) = p2p.connected_peers().await {
                        connected_peer_count = peers.len();
                    }
                    if let Ok(replicators) = p2p.get_replicators().await {
                        replicator_count = replicators.len();
                    }
                }
            }
            match enrollment.active_enrolled_peer_count() {
                Some(Ok(count)) => enrolled_peer_count = count,
                Some(Err(error)) => {
                    tracing::warn!(
                        ?self.publication,
                        error = %error,
                        "peer publication gate observed failed enrollment authority projection"
                    );
                    audience_known = false;
                }
                None => {
                    audience_known = false;
                }
            }
        }

        if hub_count == 0
            && connected_peer_count == 0
            && replicator_count == 0
            && enrolled_peer_count == 0
        {
            if let Some(identity) = &self.identity {
                match p2p.local_peer_id().await {
                    Ok(local_peer_id) => {
                        match load_status_enrollment_approvals(
                            &self.node,
                            identity.as_ref(),
                            &local_peer_id,
                        )
                        .await
                        {
                            Ok((outcomes, authorized_server_peers)) => {
                                let current_count = outcomes
                                    .values()
                                    .filter(|outcome| {
                                        matches!(outcome, EnrollmentAuthorityOutcome::Current(_))
                                    })
                                    .count();
                                enrolled_peer_count =
                                    current_count.max(authorized_server_peers.len());
                            }
                            Err(error) => {
                                tracing::warn!(
                                    ?self.publication,
                                    error = %error,
                                    "peer publication gate failed to verify member enrollment approvals"
                                );
                                audience_known = false;
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            ?self.publication,
                            error = %error,
                            "peer publication gate failed to read local peer id for member enrollment check"
                        );
                        audience_known = false;
                    }
                }
            }
        }

        if cancel.is_cancelled() {
            return None;
        }

        let activity = decide_broadcast_activity(
            TransportMode::Enabled,
            provider,
            BroadcastAudience {
                audience_known,
                has_connected_peers: connected_peer_count > 0,
                has_enrolled_peers: enrolled_peer_count > 0,
                has_replicators: replicator_count > 0,
                has_hub: hub_count > 0,
            },
        );
        let snapshot = BroadcastStatusSnapshot {
            activity,
            connected_peer_count,
            enrolled_peer_count,
            replicator_count,
            hub_count,
            audience_known,
        };
        record_broadcast_status(&self.node, snapshot.clone());

        if activity == BroadcastActivity::IdleNoPeers {
            if !self.idle_logged {
                tracing::debug!(
                    ?self.publication,
                    "periodic peer publication idle: no connected peers, enrolled peers, replicators, or hubs"
                );
                self.idle_logged = true;
            }
        } else {
            self.idle_logged = false;
        }
        Some(snapshot)
    }

    async fn wait_initial_authority_or_wake(&mut self, cancel: &CancellationToken) -> bool {
        let connections_open = self.connections.is_some();
        let pairing_open = self.pairing_applied.is_some();
        let enrollment_open = self.enrollment_changes.is_some();
        if !enrollment_open {
            return false;
        }
        nuclei::select! {
            _ = cancel.cancelled() => false,
            changed = async {
                match self.enrollment_changes.as_mut() {
                    Some(receiver) => receiver.changed().await,
                    None => std::future::pending().await,
                }
            } => {
                if changed.is_err() {
                    self.enrollment_changes = None;
                }
                false
            }
            message = async {
                match self.connections.as_mut() {
                    Some(subscription) => subscription.recv().await,
                    None => std::future::pending().await,
                }
            }, if connections_open => {
                if message.is_none() {
                    self.connections = None;
                } else if let Some(subscription) = self.connections.as_mut() {
                    while subscription.try_recv().is_ok() {}
                    let _ = subscription.check_and_reset_dropped();
                }
                true
            }
            change = async {
                match self.pairing_applied.as_mut() {
                    Some(subscription) => subscription.recv().await,
                    None => std::future::pending().await,
                }
            }, if pairing_open => {
                if change.is_none() {
                    self.pairing_applied = None;
                }
                true
            }
        }
    }

    pub(crate) async fn wait_for_wake(&mut self) {
        let connections_open = self.connections.is_some();
        let pairing_open = self.pairing_applied.is_some();
        let enrollment_open = self.enrollment_changes.is_some();
        if !connections_open && !pairing_open && !enrollment_open {
            std::future::pending::<()>().await;
            return;
        }

        nuclei::select! {
            message = async {
                match self.connections.as_mut() {
                    Some(subscription) => subscription.recv().await,
                    None => std::future::pending().await,
                }
            }, if connections_open => {
                let Some(_) = message else {
                    tracing::warn!(
                        ?self.publication,
                        "peer publication gate peer-connection subscription closed; wakes fall back to periodic ticks"
                    );
                    self.connections = None;
                    return;
                };
                if let Some(subscription) = self.connections.as_mut() {
                    while subscription.try_recv().is_ok() {}
                    let dropped = subscription.check_and_reset_dropped();
                    if dropped > 0 {
                        tracing::debug!(
                            ?self.publication,
                            dropped,
                            "peer publication gate coalesced dropped peer-connection events"
                        );
                    }
                }
            }
            change = async {
                match self.pairing_applied.as_mut() {
                    Some(subscription) => subscription.recv().await,
                    None => std::future::pending().await,
                }
            }, if pairing_open => {
                if change.is_none() {
                    tracing::warn!(
                        ?self.publication,
                        "peer publication gate PeerPairingApplied subscription closed; wakes fall back to periodic ticks"
                    );
                    self.pairing_applied = None;
                }
            }
            changed = async {
                match self.enrollment_changes.as_mut() {
                    Some(receiver) => receiver.changed().await,
                    None => std::future::pending().await,
                }
            }, if enrollment_open => {
                if changed.is_err() {
                    tracing::warn!(
                        ?self.publication,
                        "peer publication gate enrollment authority watch closed; wakes fall back to periodic ticks"
                    );
                    self.enrollment_changes = None;
                }
            }
        }
    }
}
