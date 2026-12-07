//! Obtain the replacement Vera RPC route over the home's device connection.

use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use tokio::sync::watch;

use defra_node::defra_pinc::{InboundStream, Priority, StreamHandler, StreamProtocol};
use defra_node::vera_embedded::{Error as EmbeddedError, HostError, HostedNode};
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DiscoveryFence {
    term: u64,
    retirement_cut: Option<(u64, [u8; 32])>,
}

impl DiscoveryFence {
    fn accepts(self, term: u64, height: u64, block: [u8; 32]) -> bool {
        match self.retirement_cut {
            Some(cut) => self.term.checked_add(1) == Some(term) && cut == (height, block),
            None => term > self.term,
        }
    }
}

enum FollowState {
    Discover(DiscoveryFence),
    Stopped,
    Idle,
}

async fn follow_state(hosted: &HostedNode) -> FollowState {
    match hosted.term().await {
        Err(EmbeddedError::Host(HostError::Retired(retirement))) => {
            FollowState::Discover(DiscoveryFence {
                term: retirement.term,
                retirement_cut: Some((retirement.cut.height, retirement.cut.block.0)),
            })
        }
        Err(EmbeddedError::Host(HostError::NotRunning)) => FollowState::Stopped,
        Ok(term) if !hosted.is_active().await => FollowState::Discover(DiscoveryFence {
            term,
            retirement_cut: None,
        }),
        _ => FollowState::Idle,
    }
}

async fn discover(
    node: &defra_node::Node,
    peer: &str,
    device: &PairedDevice,
    fence: DiscoveryFence,
) -> anyhow::Result<HybridTermAuthorization> {
    let hosted = node
        .embedded_vera()
        .ok_or_else(|| anyhow::anyhow!("no embedded Vera node"))?;
    let endpoint = hosted
        .hybrid_rpc()
        .ok_or_else(|| anyhow::anyhow!("no shared Vera RPC route"))?;
    let genesis = hosted.genesis_id();
    let challenge = endpoint.challenge()?;
    let query = device.sign_query(fence.term, challenge.0)?;
    let (mut send, mut recv) = node
        .open_p2p_stream(peer, &DISCOVERY, serde_json::to_vec(&query)?)
        .await?;
    send.finish().await?;
    let bytes = recv
        .read_to_end(HybridTermAuthorization::RPC_RESPONSE_BYTES)
        .await?;
    let authorization: HybridTermAuthorization = serde_json::from_slice(&bytes)?;
    let change = authorization.certificate.change;
    anyhow::ensure!(
        change.genesis_id.0 == genesis
            && fence.accepts(change.term, change.cut.height, change.cut.block.0)
            && authorization
                .rpc
                .as_ref()
                .is_some_and(|rpc| rpc.challenge == challenge),
        "device answered a different Vera term discovery request"
    );
    Ok(authorization)
}

async fn wait_for_retirement(hosted: &HostedNode) {
    if let Some(watch) = hosted.retirement_watch() {
        if watch.wait().await.is_some() {
            return;
        }
    }
    // A replacement or stop closes the old watch. The next sweep uses
    // the watch from the slot that is now linked.
    std::future::pending().await
}

/// Recheck connected peers while the local device can follow a certified holder.
pub async fn follow_new_terms(
    node: Arc<defra_node::Node>,
    device: PairedDevice,
    cadence: Duration,
    shutdown: watch::Receiver<bool>,
) {
    follow_new_terms_and_notify(node, device, cadence, shutdown, |_| {}).await;
}

pub(crate) async fn follow_new_terms_and_notify(
    node: Arc<defra_node::Node>,
    device: PairedDevice,
    cadence: Duration,
    mut shutdown: watch::Receiver<bool>,
    mut followed: impl FnMut(u64),
) {
    async fn stop(shutdown: &mut watch::Receiver<bool>) {
        let _ = shutdown.wait_for(|stopped| *stopped).await;
    }

    let (Some(p2p), Some(hosted)) = (crate::node_access::operations(&node), node.embedded_vera())
    else {
        return;
    };
    if hosted.hybrid_rpc().is_none() {
        return;
    }
    let mut cadence = tokio::time::interval(cadence);
    cadence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut connections = node.subscribe(&[defra_node::EventName::PeerConnection]);
    let mut retired = false;
    loop {
        let connected = tokio::select! {
            biased;
            _ = stop(&mut shutdown) => return,
            () = wait_for_retirement(hosted), if !retired => None,
            _ = cadence.tick() => None,
            event = connections.recv() => {
                let Some(event) = event else { return };
                let Some(peer) = event.as_peer_connection().filter(|peer| peer.connected) else {
                    continue;
                };
                Some(peer.peer_id.clone())
            }
        };
        let state = tokio::select! {
            biased;
            _ = stop(&mut shutdown) => return,
            state = follow_state(hosted) => state,
        };
        retired = matches!(&state, FollowState::Discover(fence) if fence.retirement_cut.is_some());
        let fence = match state {
            FollowState::Discover(fence) => fence,
            FollowState::Stopped => {
                if connected.is_none() {
                    recover_follow(&node).await;
                }
                continue;
            }
            FollowState::Idle => continue,
        };
        let peers = if let Some(peer) = connected {
            vec![peer]
        } else {
            let peers = tokio::select! {
                biased;
                _ = stop(&mut shutdown) => return,
                peers = p2p.connected_peers() => peers,
            };
            match peers {
                Ok(peers) => peers,
                Err(error) => {
                    tracing::debug!(%error, "could not list peers for Vera term discovery");
                    continue;
                }
            }
        };
        for peer in peers {
            let result = tokio::select! {
                biased;
                _ = stop(&mut shutdown) => return,
                result = tokio::time::timeout(DISCOVERY.deadline, discover(&node, &peer, &device, fence)) => result,
            };
            let Ok(Ok(authorization)) = result else {
                continue;
            };
            // A peer reply may have crossed a local promotion or retirement.
            if !matches!(follow_state(hosted).await, FollowState::Discover(current) if current == fence)
            {
                break;
            }
            let term = authorization.certificate.change.term;
            // Once the switch starts, let it settle before shutting down the node.
            match node.follow_hybrid_embedded_vera(authorization).await {
                Ok(discarded) => {
                    retired = false;
                    followed(term);
                    tracing::info!(
                        term,
                        discarded = discarded.len(),
                        "followed certified Vera holder"
                    );
                    break;
                }
                Err(error) => {
                    tracing::debug!(term, %error, "refused Vera holder update");
                    if matches!(follow_state(hosted).await, FollowState::Stopped) {
                        recover_follow(&node).await;
                        break;
                    }
                }
            }
        }
    }
}

async fn recover_follow(node: &defra_node::Node) {
    match node.complete_embedded_vera_follow().await {
        Ok(()) => tracing::info!("completed interrupted Vera follow"),
        Err(error) => tracing::debug!(%error, "Vera follow recovery is still pending"),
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

#[cfg(test)]
mod tests {
    use super::DiscoveryFence;

    #[test]
    fn retired_discovery_requires_the_next_term_at_the_exact_cut() {
        let fence = DiscoveryFence {
            term: 3,
            retirement_cut: Some((11, [23; 32])),
        };
        assert!(fence.accepts(4, 11, [23; 32]));
        assert!(!fence.accepts(3, 11, [23; 32]));
        assert!(!fence.accepts(5, 11, [23; 32]));
        assert!(!fence.accepts(4, 11, [42; 32]));
        assert!(!fence.accepts(4, 10, [23; 32]));
        let exhausted = DiscoveryFence {
            term: u64::MAX,
            ..fence
        };
        assert!(!exhausted.accepts(0, 11, [23; 32]));
    }

    #[test]
    fn ordinary_backup_discovery_allows_missing_intermediate_terms() {
        let fence = DiscoveryFence {
            term: 3,
            retirement_cut: None,
        };
        assert!(fence.accepts(5, 11, [23; 32]));
        assert!(!fence.accepts(3, 11, [23; 32]));
    }
}
