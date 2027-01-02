use std::sync::{Arc, Mutex as StdMutex};

use defra_node::defra_pinc::parse_public_peer_addr;
use defra_node::Node as EmbeddedNode;
use nuclei::sync::{Mutex, OwnedMutexGuard};
use rapidhash::RapidHashMap;

/// The one owner of writes to each peer's replicator on a node. The transport
/// holds one replicator per peer and an add replaces what it carries, so a
/// writer holds the peer from its read of the live replicator to its write
/// (TLA+ `NativeReplicationRevocation`, `Serialized`).
#[derive(Default)]
pub struct PeerReplicators(StdMutex<RapidHashMap<String, Arc<Mutex<()>>>>);

/// Proof that the caller is the only writer of one peer's replicator.
pub struct HeldPeerReplicator {
    peer_id: String,
    _held: OwnedMutexGuard<()>,
}

impl PeerReplicators {
    /// The node's owner: every caller on one node receives the same one.
    pub fn of(node: &Arc<EmbeddedNode>) -> Arc<Self> {
        gents_store::node_extension::attached_or_default(node)
    }

    /// Waits for the peer `route` names, a transport peer ID or an address
    /// carrying one.
    pub async fn hold(&self, route: &str) -> HeldPeerReplicator {
        let peer_id = parse_public_peer_addr(route)
            .map(|(peer_id, _)| peer_id.to_string())
            .unwrap_or_else(|_| route.to_owned());
        let lock = Arc::clone(
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(peer_id.clone())
                .or_default(),
        );
        HeldPeerReplicator {
            peer_id,
            _held: lock.lock_owned().await,
        }
    }
}

impl HeldPeerReplicator {
    pub fn peer_id(&self) -> &str {
        &self.peer_id
    }
}
