use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use rapidhash::RapidHashMap;
use serde::{Deserialize, Serialize};

use gents_store::config_client::ConfigAccess;

/// Collections whose writes can change whether an active peer or pairing exists.
pub(crate) const BROADCAST_AUDIENCE_COLLECTIONS: [&str; 2] =
    ["NetworkAuthorizationRevision", "PeerPairingDesired"];

/// Whether the runtime has a P2P transport running (`Proofs/P2P/BroadcastGating.lean`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportMode {
    Disabled,
    Enabled,
}

/// Pure broadcast-gating decision (`Proofs/P2P/BroadcastGating.lean`, `P2pBroadcastGating.decide`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BroadcastActivity {
    Disabled,
    IdleNoPeers,
    Active,
}

impl BroadcastActivity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::IdleNoPeers => "idle_no_peers",
            Self::Active => "active",
        }
    }
}

/// Observed P2P audience inputs to [`decide_broadcast_activity`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BroadcastAudience {
    pub has_connected_peers: bool,
    pub has_enrolled_peers: bool,
    pub has_replicators: bool,
    pub has_hub: bool,
}

/// Decide whether P2P publishing is disabled, idle because no peer/replicator/hub
/// exists, or active (`Proofs/P2P/BroadcastGating.lean`, `P2pBroadcastGating.decide`).
pub fn decide_broadcast_activity(
    transport: TransportMode,
    audience: BroadcastAudience,
) -> BroadcastActivity {
    match transport {
        TransportMode::Disabled => BroadcastActivity::Disabled,
        TransportMode::Enabled => {
            if audience.has_connected_peers
                || audience.has_enrolled_peers
                || audience.has_replicators
                || audience.has_hub
            {
                BroadcastActivity::Active
            } else {
                BroadcastActivity::IdleNoPeers
            }
        }
    }
}

#[derive(Default)]
struct P2pConfiguredHubs(AtomicUsize);

/// Record the number of configured PINC hubs on `node` so P2P maintenance loops
/// observe hub presence without threading startup config through every task.
pub fn set_configured_hub_count(node: &Arc<EmbeddedNode>, count: usize) {
    gents_store::node_extension::attached_or_default::<P2pConfiguredHubs>(node)
        .0
        .store(count, Ordering::Relaxed);
}

pub fn configured_hub_count(node: &EmbeddedNode) -> usize {
    gents_store::node_extension::attached::<P2pConfiguredHubs>(node)
        .map_or(0, |hubs| hubs.0.load(Ordering::Relaxed))
}

#[derive(Deserialize)]
struct AuthorizationRevisionSummaryRow {
    network_id: String,
    member_did: String,
    sequence: i64,
    kind: String,
    #[serde(default)]
    authorization_expires_at: Option<String>,
}

const ACTIVE_ENROLLMENT_REVISIONS_QUERY: &str =
    "{ NetworkAuthorizationRevision { network_id member_did sequence kind authorization_expires_at } }";

/// Count members whose latest `NetworkAuthorizationRevision` in each network is
/// currently active and unexpired. Returns `0` when the collection is absent or
/// unreadable by the caller.
pub async fn count_active_enrolled_peers(access: &ConfigAccess) -> usize {
    let Ok(response) = access.execute(ACTIVE_ENROLLMENT_REVISIONS_QUERY).await else {
        return 0;
    };
    let Some(rows) = response
        .get("data")
        .and_then(|data| data.get("NetworkAuthorizationRevision"))
        .and_then(serde_json::Value::as_array)
    else {
        return 0;
    };
    count_active_enrolled_peers_from_rows(rows, Utc::now())
}

fn count_active_enrolled_peers_from_rows(rows: &[serde_json::Value], now: DateTime<Utc>) -> usize {
    let mut latest: RapidHashMap<(String, String), AuthorizationRevisionSummaryRow> =
        RapidHashMap::default();
    for raw in rows {
        let Ok(row) = serde_json::from_value::<AuthorizationRevisionSummaryRow>(raw.clone()) else {
            continue;
        };
        let key = (row.network_id.clone(), row.member_did.clone());
        match latest.get(&key) {
            Some(existing) if existing.sequence > row.sequence => {}
            Some(existing) if existing.sequence == row.sequence && existing.kind != "active" => {}
            _ => {
                latest.insert(key, row);
            }
        }
    }
    latest
        .values()
        .filter(|row| {
            row.kind == "active" && !revision_expired(row.authorization_expires_at.as_deref(), now)
        })
        .count()
}

fn revision_expired(expires_at: Option<&str>, now: DateTime<Utc>) -> bool {
    let Some(raw) = expires_at.map(str::trim).filter(|value| !value.is_empty()) else {
        return false;
    };
    DateTime::parse_from_rfc3339(raw)
        .map(|ts| ts.with_timezone(&Utc) <= now)
        .unwrap_or(false)
}

/// Observe the live P2P audience on an embedded node.
pub async fn observe_node_broadcast_audience(node: &Arc<EmbeddedNode>) -> BroadcastAudience {
    let has_hub = configured_hub_count(node) > 0;
    let Some(p2p) = gents_store::node_access::operations(node) else {
        return BroadcastAudience {
            has_hub,
            ..BroadcastAudience::default()
        };
    };
    let has_connected_peers = p2p
        .connected_peers()
        .await
        .is_ok_and(|peers| !peers.is_empty());
    let has_replicators = p2p
        .get_replicators()
        .await
        .is_ok_and(|replicators| !replicators.is_empty());
    let has_enrolled_peers =
        count_active_enrolled_peers(&ConfigAccess::local(node.clone())).await > 0;
    BroadcastAudience {
        has_connected_peers,
        has_enrolled_peers,
        has_replicators,
        has_hub,
    }
}

/// Evaluate [`decide_broadcast_activity`] for a live embedded node.
pub async fn observe_node_broadcast_activity(node: &Arc<EmbeddedNode>) -> BroadcastActivity {
    if gents_store::node_access::operations(node).is_none() {
        return decide_broadcast_activity(TransportMode::Disabled, BroadcastAudience::default());
    }
    let audience = observe_node_broadcast_audience(node).await;
    decide_broadcast_activity(TransportMode::Enabled, audience)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn broadcast_gating_conforms_to_lean_model() {
        use gents_lean_vocab::families::p2p_broadcast_gating_decide;

        p2p_broadcast_gating_decide::replay::<BroadcastActivity, TransportMode>(|input| {
            decide_broadcast_activity(
                input.transport,
                BroadcastAudience {
                    has_connected_peers: input.has_connected_peers,
                    has_enrolled_peers: input.has_enrolled_peers,
                    has_replicators: input.has_replicators,
                    has_hub: input.has_hub,
                },
            )
        });
    }

    #[test]
    fn active_enrolled_peer_count_tracks_latest_unexpired_revision() {
        let now = DateTime::parse_from_rfc3339("2026-12-21T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let rows = vec![
            // Active and unexpired -> counted.
            json!({
                "network_id": "net-1",
                "member_did": "did:key:alice",
                "sequence": 1,
                "kind": "active",
                "authorization_expires_at": "2026-12-22T12:00:00Z",
            }),
            // Active then revoked at higher sequence -> not counted.
            json!({
                "network_id": "net-1",
                "member_did": "did:key:bob",
                "sequence": 1,
                "kind": "active",
                "authorization_expires_at": "2026-12-22T12:00:00Z",
            }),
            json!({
                "network_id": "net-1",
                "member_did": "did:key:bob",
                "sequence": 2,
                "kind": "revoked",
                "authorization_expires_at": "2026-12-22T12:00:00Z",
            }),
            // Active but expired -> not counted.
            json!({
                "network_id": "net-1",
                "member_did": "did:key:carol",
                "sequence": 1,
                "kind": "active",
                "authorization_expires_at": "2026-12-21T11:59:59Z",
            }),
        ];
        assert_eq!(count_active_enrolled_peers_from_rows(&rows, now), 1);
    }

    #[nuclei::test]
    async fn periodic_registry_heartbeat_idles_without_peers_and_resumes_when_peer_connects(
    ) -> anyhow::Result<()> {
        use defra_node::defra_pinc::PincAllowlistConfig;
        use defra_node::PincConfig;
        use gents_store::identity::NodeIdentity as _;
        use gents_store::test_support::transport::{test_p2p_config, TestP2pAdmission};
        use nuclei::sync::CancellationToken;
        use std::time::Duration;

        let dir_a = tempfile::tempdir()?;
        let dir_b = tempfile::tempdir()?;
        let identity_a = gents_store::identity::KeyIdentity::load_or_create(
            dir_a.path().join("node.key"),
            None,
        )?;
        let key_a = gents_store::identity::load_file_identity(&dir_a.path().join("node.key"))?
            .private_key_bytes();
        let node_a = Arc::new(
            EmbeddedNode::builder()
                .with_node_identity_did(identity_a.did())
                .with_signing_key(defra_node::SigningKey::Ed25519(key_a))
                .with_node_acp_enabled()
                .with_pinc(test_p2p_config(&TestP2pAdmission::default(), dir_a.path()))
                .build()
                .await?,
        );
        gents_store::test_support::acp_policies::install_identity_acp_policies(&node_a).await?;
        gents_store::schema::catalog::ensure_runtime_owned(node_a.clone()).await?;
        ConfigAccess::local_as(node_a.clone(), identity::Did::new(identity_a.did())?)
            .write_with_variables(
                "test.broadcast_gating.node",
                "mutation($node: String) { create_Node(input: {node_did: $node}) { _docID } }",
                &json!({ "node": identity_a.did() }),
            )
            .await?;

        assert_eq!(
            observe_node_broadcast_activity(&node_a).await,
            BroadcastActivity::IdleNoPeers
        );

        let cancel = CancellationToken::new();
        let intervals = crate::p2p_reconcile::intervals::P2pIntervals::with_overrides(
            Some(Duration::from_secs(60)),
            Some(Duration::from_secs(60)),
            Some(Duration::from_secs(60)),
            Some(Duration::from_secs(180)),
        );
        let heartbeat = nuclei::spawn(crate::p2p_reconcile::run_registry_heartbeat(
            node_a.clone(),
            identity_a.did().to_owned(),
            crate::p2p_reconcile::DEFAULT_NETWORK_ID.to_owned(),
            intervals,
            cancel.child_token(),
        ));

        // Verify no PeerRegistry row exists while node_a has no peers/replicators/hubs.
        let before = ConfigAccess::local(node_a.clone())
            .execute("{ PeerRegistry { peer_id } }")
            .await?;
        assert_eq!(
            before["data"]["PeerRegistry"].as_array().map(Vec::len),
            Some(0),
            "peerless node must not write PeerRegistry: {before}"
        );

        // Start a second peer and connect it to node_a: heartbeat must resume automatically.
        let pinc_b = PincConfig {
            allowlist: PincAllowlistConfig::AcceptAll,
            secret_key_path: Some(dir_b.path().join("p2p-secret-key")),
            ..Default::default()
        };
        let node_b = Arc::new(EmbeddedNode::builder().with_pinc(pinc_b).build().await?);
        let addr_b = gents_store::node_access::operations(&node_b)
            .expect("node_b P2P")
            .shareable_address()
            .await?
            .expect("node_b shareable address");
        gents_store::node_access::operations(&node_a)
            .expect("node_a P2P")
            .connect_peer(&addr_b)
            .await?;

        assert_eq!(
            observe_node_broadcast_activity(&node_a).await,
            BroadcastActivity::Active
        );

        // Wait on PeerRegistry document-change event (bounded by suite STALL_CEILING, no sleep!).
        let data = gents_store::test_support::rows_when(
            &node_a,
            "PeerRegistry",
            "{ PeerRegistry { peer_id status } }",
            |data| {
                data["PeerRegistry"]
                    .as_array()
                    .is_some_and(|rows| !rows.is_empty())
            },
        )
        .await;
        let rows = data["PeerRegistry"].as_array().expect("PeerRegistry array");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["status"], "online");

        cancel.cancel();
        heartbeat.await?;
        node_b.shutdown().await?;
        node_a.shutdown().await?;
        Ok(())
    }
}
