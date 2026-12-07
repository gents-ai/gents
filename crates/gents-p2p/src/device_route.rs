//! Obtain the replacement Vera RPC route over the home's device connection.

use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use tokio::sync::watch;

use defra_node::defra_pinc::{InboundStream, Priority, StreamHandler, StreamProtocol};
use gents_store::local::document_acp::device_transport::{
    DeviceTransportKeys, DiscardedSubmission, HybridFollowRoute, HybridRpcRequest, HybridRpcRoute,
    HybridTermAuthorization, HybridTermQuery, PairedDevice,
};

const MAX_MESSAGE: usize = 16 * 1024;

/// Route requests and responses carry two signatures but no committee evidence.
pub const PROTOCOL: StreamProtocol = StreamProtocol {
    tag: b"/gents/device/route/1",
    priority: Priority::Control,
    max_message: MAX_MESSAGE,
    deadline: Duration::from_secs(10),
};

/// Certified evidence is larger than an ordinary route response.
pub const DISCOVERY: StreamProtocol = StreamProtocol {
    tag: b"/gents/device/term/1",
    priority: Priority::Sync,
    max_message: MAX_MESSAGE,
    deadline: Duration::from_secs(10),
};

/// Answers route challenges for the Vera deployment running in this node.
#[derive(Default)]
pub struct DeviceRoutes(OnceLock<Weak<defra_node::Node>>);

impl DeviceRoutes {
    /// Attach the node after its listeners have started.
    pub fn attach(&self, node: &Arc<defra_node::Node>) {
        let _ = self.0.set(Arc::downgrade(node));
    }

    fn running_node(&self) -> anyhow::Result<Arc<defra_node::Node>> {
        self.0
            .get()
            .and_then(Weak::upgrade)
            .filter(|node| !node.is_shutdown())
            .ok_or_else(|| anyhow::anyhow!("device route service is stopped"))
    }

    async fn answer(&self, request: &[u8]) -> anyhow::Result<Vec<u8>> {
        let request: HybridRpcRequest = serde_json::from_slice(request)?;
        let node = self.running_node()?;
        let hosted = node
            .embedded_vera()
            .ok_or_else(|| anyhow::anyhow!("no embedded Vera node"))?;
        Ok(serde_json::to_vec(
            &hosted.answer_hybrid_rpc(request).await?,
        )?)
    }
}

#[async_trait::async_trait]
impl StreamHandler for DeviceRoutes {
    async fn handle(&self, stream: &mut InboundStream) {
        let request = stream.request.release();
        let Ok(response) = self.answer(&request).await else {
            return;
        };
        if stream.send.write_all(&response).await.is_ok() {
            let _ = stream.send.finish().await;
        }
    }
}

/// Serve the certified term and its signed route on the discovery stream.
pub struct DeviceTermDiscovery(pub Arc<DeviceRoutes>);

#[async_trait::async_trait]
impl StreamHandler for DeviceTermDiscovery {
    async fn handle(&self, stream: &mut InboundStream) {
        let request = stream.request.release();
        if request.len() > MAX_MESSAGE {
            return;
        }
        let Ok(query) = serde_json::from_slice::<HybridTermQuery>(&request) else {
            return;
        };
        let Ok(node) = self.0.running_node() else {
            return;
        };
        let Some(hosted) = node.embedded_vera() else {
            return;
        };
        let Ok(response) = hosted.discover_hybrid_term(query).await else {
            return;
        };
        let Ok(response) = serde_json::to_vec(&response) else {
            return;
        };
        if response.len() <= HybridTermAuthorization::RPC_RESPONSE_BYTES
            && stream.send.write_all(&response).await.is_ok()
        {
            let _ = stream.send.finish().await;
        }
    }
}

async fn discover(
    node: &defra_node::Node,
    peer: &str,
    device: &PairedDevice,
    held: u64,
) -> anyhow::Result<HybridTermAuthorization> {
    let hosted = node
        .embedded_vera()
        .ok_or_else(|| anyhow::anyhow!("no embedded Vera node"))?;
    let endpoint = hosted
        .hybrid_rpc()
        .ok_or_else(|| anyhow::anyhow!("no shared Vera RPC route"))?;
    let genesis = hosted.genesis_id();
    let challenge = endpoint.challenge()?;
    let query = device.sign_query(held, challenge.0)?;
    let (mut send, mut recv) = node
        .open_p2p_stream(peer, &DISCOVERY, serde_json::to_vec(&query)?)
        .await?;
    send.finish().await?;
    let bytes = recv
        .read_to_end(HybridTermAuthorization::RPC_RESPONSE_BYTES)
        .await?;
    let authorization: HybridTermAuthorization = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        authorization.certificate.change.genesis_id.0 == genesis
            && authorization.certificate.change.term > held
            && authorization
                .rpc
                .as_ref()
                .is_some_and(|rpc| rpc.challenge == challenge),
        "device answered a different Vera term discovery request"
    );
    Ok(authorization)
}

/// Recheck connected peers while the paired backup is running.
pub async fn follow_new_terms(
    node: Arc<defra_node::Node>,
    device: PairedDevice,
    cadence: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    async fn stop(shutdown: &mut watch::Receiver<bool>) {
        let _ = shutdown.wait_for(|stopped| *stopped).await;
    }

    let (Some(p2p), Some(hosted)) = (node.p2p_arc(), node.embedded_vera()) else {
        return;
    };
    if hosted.hybrid_rpc().is_none() {
        return;
    }
    let mut cadence = tokio::time::interval(cadence);
    cadence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut connections = node.subscribe(&[defra_node::EventName::PeerConnection]);
    loop {
        let connected = tokio::select! {
            biased;
            _ = stop(&mut shutdown) => return,
            _ = cadence.tick() => None,
            event = connections.recv() => {
                let Some(event) = event else { return };
                let Some(peer) = event.as_peer_connection().filter(|peer| peer.connected) else {
                    continue;
                };
                Some(peer.peer_id.clone())
            }
        };
        let held = tokio::select! {
            biased;
            _ = stop(&mut shutdown) => return,
            held = hosted.term() => held,
        };
        let Ok(held) = held else {
            if connected.is_none() {
                match node.complete_embedded_vera_switch().await {
                    Ok(()) => tracing::info!("completed interrupted Vera switch"),
                    Err(error) => tracing::warn!(%error, "Vera switch recovery is still pending"),
                }
            }
            continue;
        };
        let peers = if let Some(peer) = connected {
            vec![peer]
        } else {
            let Ok(peers) = (tokio::select! {
                biased;
                _ = stop(&mut shutdown) => return,
                peers = p2p.connected_peers() => peers,
            }) else {
                continue;
            };
            peers
        };
        for peer in peers {
            if hosted.is_active().await {
                break;
            }
            let result = tokio::select! {
                biased;
                _ = stop(&mut shutdown) => return,
                result = tokio::time::timeout(DISCOVERY.deadline, discover(&node, &peer, &device, held)) => result,
            };
            let Ok(Ok(authorization)) = result else {
                continue;
            };
            let term = authorization.certificate.change.term;
            // Once the switch starts, let it settle before shutting down the node.
            match node.follow_hybrid_embedded_vera(authorization).await {
                Ok(discarded) => {
                    tracing::info!(
                        term,
                        discarded = discarded.len(),
                        "followed certified Vera holder"
                    );
                    break;
                }
                Err(error) => {
                    tracing::debug!(term, %error, "refused Vera holder update");
                }
            }
        }
    }
}

/// Ask the nominated holder for its route and follow it with the verified authorization.
pub async fn follow(
    node: &defra_node::Node,
    peer: &str,
    keys: &DeviceTransportKeys,
    device: [u8; 32],
    admission: u64,
    mut authorization: HybridTermAuthorization,
) -> anyhow::Result<Vec<DiscardedSubmission>> {
    let hosted = node
        .embedded_vera()
        .ok_or_else(|| anyhow::anyhow!("no embedded Vera node"))?;
    let endpoint = hosted
        .hybrid_rpc()
        .ok_or_else(|| anyhow::anyhow!("no shared Vera RPC route"))?;
    let challenge = endpoint.challenge()?;
    let request = keys.sign_rpc_request(
        device,
        admission,
        authorization.certificate.change,
        challenge.0,
    )?;
    let (mut send, mut recv) = node
        .open_p2p_stream(peer, &PROTOCOL, serde_json::to_vec(&request)?)
        .await?;
    send.finish().await?;
    let bytes = recv.read_to_end(MAX_MESSAGE).await?;
    let statement: HybridRpcRoute = serde_json::from_slice(&bytes)?;
    authorization.rpc = Some(HybridFollowRoute {
        challenge,
        statement,
    });
    Ok(node.follow_hybrid_embedded_vera(authorization).await?)
}
