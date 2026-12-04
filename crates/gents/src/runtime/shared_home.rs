use std::sync::Arc;

use gents_p2p::device_channel::RemoteDevice;
use gents_store::local::document_acp::{self, DevicePeer, DocumentAcpError, HomeDesk, Moved};

pub async fn hand_over_on_leave(node: &Arc<defra_node::Node>) -> Result<Moved, DocumentAcpError> {
    let Some(desk) = gents_store::node_extension::attached::<HomeDesk>(node) else {
        return Ok(Moved::Stayed);
    };
    if !desk.standing().await?.active {
        return Ok(Moved::Stayed);
    }
    let devices = desk.reachable_peers().await?;
    let peers = devices
        .into_iter()
        .filter_map(|device| {
            let address = device.peer_address?;
            Some(
                Arc::new(RemoteDevice::new(node, desk.clone(), device.key, address))
                    as Arc<dyn DevicePeer>,
            )
        })
        .collect::<Vec<_>>();
    document_acp::leave(desk.data(), node, &peers, None).await
}
