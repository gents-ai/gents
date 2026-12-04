use std::{path::Path, sync::Arc};

use crate::p2p_reconcile::enrollment_candidate::ENROLLMENT_P2P_TIMEOUT;
use anyhow::{ensure, Context, Result};
use defra_p2p_adapter::TransportPeerId;
use gents_documents::views::config::NodeList;
use gents_protocol::schemas::NODE_NAME;
use gents_store::{
    config_client::ConfigAccess,
    local::document_acp::{recorded_backup_source, transport_publisher_node},
};
use tokio::time::timeout;

/// A fresh backup holds the certified registration but still needs the Node
/// document in its local store. Sync the exact registered ID through DefraDB
/// so the backup reads the same Account-authored document as the active device.
pub async fn restore_registered_node(
    data: &Path,
    node: &Arc<defra_node::Node>,
    did: &str,
) -> Result<()> {
    let Some(source) = recorded_backup_source(data)? else {
        return Ok(());
    };
    let Some(document_id) = transport_publisher_node(node)? else {
        return Ok(());
    };
    let access = ConfigAccess::local_as(node.clone(), did.parse()?);
    let view = NodeList::new(did)
        .doc_ids(vec![document_id.clone()])
        .limit(1);
    if !access.read_view(&view).await?.is_empty() {
        return Ok(());
    }

    let ticket = source
        .peer_address
        .context("the active device has no recorded PINC address")?;
    let (peer, _) = defra_node::defra_pinc::parse_public_peer_addr(&ticket)?;
    let peer = TransportPeerId::new(peer.to_string()).map_err(anyhow::Error::msg)?;
    let p2p = crate::node_access::operations(node).context("PINC is required for pairing")?;

    timeout(ENROLLMENT_P2P_TIMEOUT, p2p.connect_peer(&ticket))
        .await
        .context("connecting to the active device timed out")?
        .map_err(anyhow::Error::msg)?;
    let resolved = timeout(ENROLLMENT_P2P_TIMEOUT, p2p.resolve_peer_identity(&peer))
        .await
        .context("authenticating the active device timed out")?
        .map_err(anyhow::Error::msg)?;
    ensure!(
        resolved.is_some_and(|did| did.as_str() == source.node),
        "the active device's authenticated Node differs from the pairing record"
    );
    p2p.sync_documents(NODE_NAME, vec![document_id], Some(ENROLLMENT_P2P_TIMEOUT))
        .await
        .map_err(anyhow::Error::msg)?;
    ensure!(
        !access.read_view(&view).await?.is_empty(),
        "the registered Node is unavailable from the active device"
    );
    Ok(())
}
