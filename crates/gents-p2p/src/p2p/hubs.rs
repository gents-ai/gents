use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use defra_node::Node as EmbeddedNode;

#[derive(Default)]
struct P2pConfiguredHubs(AtomicUsize);

/// Record the number of configured PINC hubs on `node` so the status endpoint
/// reads the count without parsing hubs again.
pub fn set_configured_hub_count(node: &Arc<EmbeddedNode>, count: usize) {
    gents_store::node_extension::attached_or_default::<P2pConfiguredHubs>(node)
        .0
        .store(count, Ordering::Relaxed);
}

pub fn configured_hub_count(node: &EmbeddedNode) -> usize {
    gents_store::node_extension::attached::<P2pConfiguredHubs>(node)
        .map_or(0, |hubs| hubs.0.load(Ordering::Relaxed))
}
