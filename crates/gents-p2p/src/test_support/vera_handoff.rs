use std::{future::Future, sync::Arc, time::Duration};

use acp::RemotePolicies as _;
use anyhow::{ensure, Context as _};
use defra_node::{vera_embedded::TermChange, Node, NodeBuilder};
use gents_store::{
    local::document_acp::device_transport::PairedDevice, test_support::STALL_CEILING,
};
use tokio::sync::{oneshot, watch};

use crate::device_route::{self, DeviceRoutes, DeviceTermDiscovery};

const RELAY_POLICY: &str = "\
name: handoff
resources:
  - name: document
    permissions:
      - name: read
        expr: reader
    relations:
      - name: reader
        types:
          - actor
";

/// Register the same Vera discovery and challenge handlers as a Gents runtime.
/// The fixture attaches the returned handler to the node after startup.
pub fn with_device_routes(builder: NodeBuilder) -> (NodeBuilder, Arc<DeviceRoutes>) {
    let routes = Arc::new(DeviceRoutes::default());
    let builder = builder
        .with_stream_protocol(device_route::PROTOCOL, routes.clone())
        .with_stream_protocol(
            device_route::DISCOVERY,
            Arc::new(DeviceTermDiscovery(routes.clone())),
        );
    (builder, routes)
}

/// Exercise a prepared retirement through real PINC discovery and the incumbent's ACP provider.
///
/// The caller owns the two live nodes, their protected fixture credentials, and the
/// independently prepared promotion. Both nodes must already have PINC access
/// and the standard Vera device stream handlers attached.
pub async fn verify_relay_after_promotion(
    incumbent: Arc<Node>,
    successor: &Arc<Node>,
    incumbent_device: PairedDevice,
    change: TermChange,
    incumbent_actor: &str,
    cadence: Duration,
    promote: impl Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<String> {
    let original = incumbent
        .embedded_vera()
        .context("the incumbent is missing Vera")?;
    let replacement = successor
        .embedded_vera()
        .context("the successor is missing Vera")?;
    let retirement = original
        .planned_retirement()
        .context("the prepared incumbent has not reached the certified retirement cut")?;
    ensure!(
        original.genesis_id() == change.genesis_id.0
            && replacement.genesis_id() == change.genesis_id.0
            && retirement.cut == change.cut
            && retirement.term.checked_add(1) == Some(change.term),
        "the fixture's promoted term differs from its certified retirement"
    );
    ensure!(
        !replacement.is_active().await
            && replacement.identity().await?.as_ref() == change.holder.as_slice(),
        "the prepared successor is not the nominated backup"
    );
    let endpoint = original
        .hybrid_rpc()
        .context("the incumbent is missing its shared Vera RPC route")?;
    let successor_rpc = successor
        .embedded_vera_rpc_addr()
        .context("the successor has no advertised Vera RPC listener")?;
    let peer = super::transport::wait_for_listen_addr(successor).await;
    let p2p = crate::node_access::operations(&incumbent)
        .context("the incumbent has no PINC interface")?;
    tokio::time::timeout(STALL_CEILING, p2p.connect_peer(&peer))
        .await
        .context("the incumbent could not connect to the successor over PINC")??;
    super::transport::wait_for_connected_peer(&incumbent).await;

    let (shutdown, stop) = watch::channel(false);
    let (followed, observed) = oneshot::channel();
    let mut followed = Some(followed);
    let worker = tokio::spawn(device_route::follow_new_terms_and_notify(
        incumbent.clone(),
        incumbent_device,
        cadence,
        stop,
        move |term| {
            if let Some(followed) = followed.take() {
                let _ = followed.send(term);
            }
        },
    ));
    let result = async {
        promote.await?;
        let term = tokio::time::timeout(STALL_CEILING, observed)
            .await
            .context("the incumbent did not discover the successor over PINC")??;
        ensure!(
            term == change.term
                && original.term().await? == term
                && !original.is_active().await
                && replacement.term().await? == term
                && replacement.is_active().await,
            "the two homes did not settle in the certified successor term"
        );
        let url = endpoint.url();
        ensure!(
            url.socket_addrs(|| None)?.as_slice() == [successor_rpc],
            "the incumbent did not authenticate the successor's Vera RPC listener"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    shutdown.send_replace(true);
    worker.await.context("the Vera discovery worker failed")?;
    result?;

    let old_provider = incumbent
        .vera_acp()
        .context("the incumbent is missing document ACP")?;
    let new_provider = successor
        .vera_acp()
        .context("the successor is missing document ACP")?;
    let policy = old_provider
        .add_policy(incumbent_actor, RELAY_POLICY, None)
        .await?;
    ensure!(
        old_provider.get_policy(&policy).await?.is_some()
            && new_provider.get_policy(&policy).await?.is_some(),
        "the relayed Vera policy was not visible to both verifying providers"
    );
    Ok(policy)
}
