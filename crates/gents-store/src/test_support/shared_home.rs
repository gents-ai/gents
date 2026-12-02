//! A shared home's active device, as the account's first device creates it,
//! for tests that pair other devices with it.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use crate::identity::NodeIdentity;
use crate::local::document_acp::{
    configure, configure_fresh, created, record, recorded_deployment, DocumentAcp, SharedDevice,
    VeraConnection,
};
use crate::local::store_key::StoreKey;

/// Create the home at `data` as `account`'s shared home with `node` as its
/// active device, and run its node.
pub async fn create_active(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    account: &identity::Did,
) -> anyhow::Result<defra_node::Node> {
    let connection = VeraConnection::Shared {
        account: account.clone(),
        device: SharedDevice::Active,
    };
    let builder = defra_node::Node::builder().with_node_identity_did(node.did().to_owned());
    let (builder, device) =
        configure_fresh(builder, data, key, DocumentAcp::Vera, node, &connection)?;
    let started = builder.build().await?;
    let deployment = created(&started, DocumentAcp::Vera, &connection, data, key, device)
        .await?
        .ok_or_else(|| anyhow::anyhow!("a shared home has a deployment"))?;
    record(data, &deployment)?;
    Ok(started)
}

/// Run the node of the home at `data` as its record describes it.
pub async fn open(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> anyhow::Result<defra_node::Node> {
    let builder = defra_node::Node::builder().with_node_identity_did(node.did().to_owned());
    Ok(configure(builder, data, key, DocumentAcp::Vera, node)
        .await?
        .build()
        .await?)
}

/// Where the account's other devices reach the home at `data`.
pub fn listen(data: &Path) -> anyhow::Result<SocketAddr> {
    recorded_deployment(data)?
        .and_then(|deployment| deployment.listen)
        .ok_or_else(|| anyhow::anyhow!("a shared home keeps its listener"))
}

/// A loopback address free when this returns, for a device to listen at.
pub fn free_listen() -> anyhow::Result<SocketAddr> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?)
}
