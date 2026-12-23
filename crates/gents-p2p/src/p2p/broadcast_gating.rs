use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_store::local::document_acp::PeriodicLoop;
use nuclei::sync::watch;
use serde::{Deserialize, Serialize};

/// Whether the runtime has a P2P transport running (`Proofs/P2P/BroadcastGating.lean`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportMode {
    Disabled,
    Enabled,
}

/// Composed periodic peer-publication decision (`Proofs/P2P/BroadcastGating.lean`,
/// `P2pBroadcastGating.activity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BroadcastActivity {
    Disabled,
    AwaitsTransportGrants,
    IdleNoPeers,
    ObservationUnavailable,
    Active,
}

impl BroadcastActivity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::AwaitsTransportGrants => "awaits_transport_grants",
            Self::IdleNoPeers => "idle_no_peers",
            Self::ObservationUnavailable => "observation_unavailable",
            Self::Active => "active",
        }
    }

    pub fn writes_peer_record(self) -> bool {
        matches!(self, Self::Active | Self::ObservationUnavailable)
    }
}

/// Observed P2P audience inputs to [`decide_broadcast_activity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BroadcastAudience {
    pub audience_known: bool,
    pub has_connected_peers: bool,
    pub has_enrolled_peers: bool,
    pub has_replicators: bool,
    pub has_hub: bool,
}

impl Default for BroadcastAudience {
    fn default() -> Self {
        Self {
            audience_known: true,
            has_connected_peers: false,
            has_enrolled_peers: false,
            has_replicators: false,
            has_hub: false,
        }
    }
}

/// Last periodic peer-publication decision recorded by the runtime's own gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BroadcastStatusSnapshot {
    pub activity: BroadcastActivity,
    pub connected_peer_count: usize,
    pub enrolled_peer_count: usize,
    pub replicator_count: usize,
    pub hub_count: usize,
    pub audience_known: bool,
}

/// Decide periodic peer-publication activity (`Proofs/P2P/BroadcastGating.lean`,
/// `P2pBroadcastGating.activity`).
pub fn decide_broadcast_activity(
    transport: TransportMode,
    provider: PeriodicLoop,
    audience: BroadcastAudience,
) -> BroadcastActivity {
    match (transport, provider) {
        (TransportMode::Disabled, _) => BroadcastActivity::Disabled,
        (TransportMode::Enabled, PeriodicLoop::Idle) => BroadcastActivity::AwaitsTransportGrants,
        (TransportMode::Enabled, PeriodicLoop::Beats) => {
            if audience.has_connected_peers
                || audience.has_enrolled_peers
                || audience.has_replicators
                || audience.has_hub
            {
                BroadcastActivity::Active
            } else if audience.audience_known {
                BroadcastActivity::IdleNoPeers
            } else {
                BroadcastActivity::ObservationUnavailable
            }
        }
    }
}

#[derive(Default)]
struct P2pConfiguredHubs(AtomicUsize);

/// Record the number of configured PINC hubs on `node` so the publication gate
/// and status endpoint read one count without duplicating hub parsing.
pub fn set_configured_hub_count(node: &Arc<EmbeddedNode>, count: usize) {
    gents_store::node_extension::attached_or_default::<P2pConfiguredHubs>(node)
        .0
        .store(count, Ordering::Relaxed);
}

pub fn configured_hub_count(node: &EmbeddedNode) -> usize {
    gents_store::node_extension::attached::<P2pConfiguredHubs>(node)
        .map_or(0, |hubs| hubs.0.load(Ordering::Relaxed))
}

struct PeerPublicationStatusChannel(watch::Sender<Option<BroadcastStatusSnapshot>>);

impl Default for PeerPublicationStatusChannel {
    fn default() -> Self {
        let (tx, _rx) = watch::channel(None);
        Self(tx)
    }
}

pub(crate) fn record_broadcast_status(node: &Arc<EmbeddedNode>, snapshot: BroadcastStatusSnapshot) {
    let channel =
        gents_store::node_extension::attached_or_default::<PeerPublicationStatusChannel>(node);
    channel.0.send_if_modified(|current| {
        if current.as_ref() == Some(&snapshot) {
            false
        } else {
            *current = Some(snapshot.clone());
            true
        }
    });
}

pub fn latest_broadcast_status(node: &EmbeddedNode) -> Option<BroadcastStatusSnapshot> {
    gents_store::node_extension::attached::<PeerPublicationStatusChannel>(node)
        .and_then(|channel| channel.0.borrow().clone())
}

pub fn subscribe_broadcast_status(
    node: &Arc<EmbeddedNode>,
) -> watch::Receiver<Option<BroadcastStatusSnapshot>> {
    gents_store::node_extension::attached_or_default::<PeerPublicationStatusChannel>(node)
        .0
        .subscribe()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum LeanLoop {
        Beats,
        Idle,
    }

    impl From<LeanLoop> for PeriodicLoop {
        fn from(value: LeanLoop) -> Self {
            match value {
                LeanLoop::Beats => PeriodicLoop::Beats,
                LeanLoop::Idle => PeriodicLoop::Idle,
            }
        }
    }

    #[test]
    fn broadcast_gating_conforms_to_lean_model() {
        use gents_lean_vocab::families::{
            p2p_broadcast_gating_activity, p2p_broadcast_gating_writes_peer_record,
        };

        p2p_broadcast_gating_activity::replay::<BroadcastActivity, LeanLoop, TransportMode>(
            |input| {
                let activity = decide_broadcast_activity(
                    input.transport,
                    input.provider.into(),
                    BroadcastAudience {
                        audience_known: input.audience_known,
                        has_connected_peers: input.has_connected_peers,
                        has_enrolled_peers: input.has_enrolled_peers,
                        has_replicators: input.has_replicators,
                        has_hub: input.has_hub,
                    },
                );
                assert_eq!(
                    serde_json::to_value(activity).unwrap(),
                    serde_json::Value::String(activity.as_str().to_owned())
                );
                activity
            },
        );
        p2p_broadcast_gating_writes_peer_record::replay::<BroadcastActivity>(|input| {
            input.state.writes_peer_record()
        });
    }

    #[nuclei::test]
    async fn periodic_registry_heartbeat_idles_without_peers_and_resumes_on_inbound_connect(
    ) -> anyhow::Result<()> {
        use gents_protocol::document_query::{fields::peer_registry as fields, Query, Selection};
        use gents_store::node_extension::Extensions;
        use gents_store::test_support::transport::{test_p2p_config, TestP2pAdmission};
        use gents_store::test_support::{rows_when, TestStore, STALL_CEILING, UNREACHED_DEADLINE};
        use nuclei::sync::CancellationToken;

        let store_a = TestStore::start_configured(
            "broadcast-gating-a",
            Extensions::none(),
            Arc::new(|home, builder| {
                builder.with_pinc(test_p2p_config(&TestP2pAdmission::default(), home))
            }),
        )
        .await;
        let node_a = store_a.node.clone();
        let node_a_did = node_a
            .node_identity_did()
            .expect("test store has node identity DID")
            .to_owned();

        let store_b = TestStore::start_configured(
            "broadcast-gating-b",
            Extensions::none(),
            Arc::new(|home, builder| {
                builder.with_pinc(test_p2p_config(&TestP2pAdmission::default(), home))
            }),
        )
        .await;
        let node_b = store_b.node.clone();

        let mut status_rx = subscribe_broadcast_status(&node_a);
        let cancel = CancellationToken::new();
        let intervals = crate::p2p_reconcile::intervals::P2pIntervals::with_overrides(
            Some(UNREACHED_DEADLINE),
            Some(UNREACHED_DEADLINE),
            Some(UNREACHED_DEADLINE),
            Some(UNREACHED_DEADLINE),
        );
        let heartbeat = nuclei::spawn(crate::p2p_reconcile::run_registry_heartbeat(
            node_a.clone(),
            node_a_did.clone(),
            crate::p2p_reconcile::DEFAULT_NETWORK_ID.to_owned(),
            intervals,
            None,
            None,
            cancel.child_token(),
        ));

        let idle_snapshot = nuclei::time::timeout(STALL_CEILING, async {
            loop {
                if let Some(snapshot) = status_rx.borrow().clone() {
                    if snapshot.activity == BroadcastActivity::IdleNoPeers {
                        return Ok::<_, anyhow::Error>(snapshot);
                    }
                }
                status_rx.changed().await?;
            }
        })
        .await??;
        assert_eq!(idle_snapshot.activity, BroadcastActivity::IdleNoPeers);

        let registry_query = Query::select(
            Selection::new()
                .field(fields::PEER_ID)
                .field(fields::NODE_DID)
                .field(fields::STATUS),
        )
        .render();
        let before = gents_store::graphql::read_rendered(
            &node_a,
            &registry_query,
            "query PeerRegistry while peerless",
        )
        .await?;
        let before_rows = gents_store::graphql::rows::<serde_json::Value>(&before, "PeerRegistry")?;
        assert!(
            before_rows.is_empty(),
            "peerless node must not write PeerRegistry rows: {before_rows:?}"
        );

        let p2p_a =
            gents_store::node_access::operations(&node_a).expect("node A has PINC transport");
        let p2p_b =
            gents_store::node_access::operations(&node_b).expect("node B has PINC transport");
        let addr_a = p2p_a
            .listen_addresses()
            .await?
            .into_iter()
            .next()
            .expect("node A has listen address");
        p2p_b.connect_peer(&addr_a).await?;

        let active_snapshot = nuclei::time::timeout(STALL_CEILING, async {
            loop {
                if let Some(snapshot) = status_rx.borrow().clone() {
                    if snapshot.activity == BroadcastActivity::Active {
                        return Ok::<_, anyhow::Error>(snapshot);
                    }
                }
                status_rx.changed().await?;
            }
        })
        .await??;
        assert_eq!(active_snapshot.activity, BroadcastActivity::Active);
        assert!(active_snapshot.connected_peer_count >= 1);

        let after_data = rows_when(
            &node_a,
            "PeerRegistry",
            "{ PeerRegistry { peer_id node_did status } }",
            |data| {
                data.get("PeerRegistry")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row.get("node_did").and_then(serde_json::Value::as_str)
                                == Some(node_a_did.as_str())
                                && row.get("status").and_then(serde_json::Value::as_str)
                                    == Some("online")
                        })
                    })
            },
        )
        .await;
        assert!(after_data
            .get("PeerRegistry")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|rows| !rows.is_empty()));

        cancel.cancel();
        heartbeat.await?;
        node_b.shutdown().await?;
        node_a.shutdown().await?;
        Ok(())
    }
}
