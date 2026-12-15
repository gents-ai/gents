//! Multiplexed `defra-pinc` stream router for background WASM pack actors.
//!
//! `defra-pinc` fixes its registered `StreamProtocols` at `Node::build()`, so
//! Gents registers two static protocols once at node boot whenever P2P is
//! enabled (`/gents/pack-stream/1` for control frames and
//! `/gents/pack-stream-bulk/1` for bulk payloads). `PackStreamRouter` attaches
//! to `defra_node::Node` via `gents_store::node_extension::Extensions` and
//! dynamically binds/unbinds pack actors as packs are installed or removed.
//!
//! Every inbound frame undergoes cryptographic `PeerId <-> DID` verification
//! via `gents_store::node_access::operations` (`resolve_peer_identity`) before
//! delivery; unverified peers, undeclared protocols, and unregistered actors
//! are dropped fail-closed per Lean `Pack.PluginActor.routeInboundStream`.

use std::sync::{Arc, RwLock, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use defra_node::defra_pinc::{InboundStream, Priority, StreamHandler, StreamProtocol};
use defra_p2p_adapter::TransportPeerId;
use nuclei::sync::mpsc;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

pub const PACK_STREAM_PROTOCOL: StreamProtocol = StreamProtocol {
    tag: b"/gents/pack-stream/1",
    priority: Priority::Control,
    max_message: 64 * 1024,
    deadline: Duration::from_secs(30),
};

pub const PACK_STREAM_BULK_PROTOCOL: StreamProtocol = StreamProtocol {
    tag: b"/gents/pack-stream-bulk/1",
    priority: Priority::Bulk,
    max_message: 256 * 1024,
    deadline: Duration::from_secs(120),
};

const MAX_HEADER_BYTES: usize = 4 * 1024;
const MAX_BULK_FRAME_BYTES: usize = 2 * 1024 * 1024;
const PEER_DID_CACHE_TTL: Duration = Duration::from_secs(300);
const PEER_DID_CACHE_MAX: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum PackStreamError {
    #[error("invalid pack stream frame header: {0}")]
    InvalidHeader(String),
    #[error("pack stream frame exceeds max size ({bytes} bytes)")]
    FrameTooLarge { bytes: usize },
    #[error("p2p stream send failed: {0}")]
    Transport(String),
}

/// Lean owner: `Pack.PluginActor.StreamRouteAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamRouteAction {
    Deliver,
    DropUnregistered,
    DropUndeclaredProtocol,
    DropUnverifiedPeer,
    DropBackpressure,
}

/// Lean owner: `Pack.PluginActor.routeInboundStream`.
pub fn route_inbound_stream(
    actor_registered: bool,
    protocol_declared: bool,
    peer_did_verified: bool,
    inbox_has_capacity: bool,
) -> StreamRouteAction {
    if !actor_registered {
        StreamRouteAction::DropUnregistered
    } else if !protocol_declared {
        StreamRouteAction::DropUndeclaredProtocol
    } else if !peer_did_verified {
        StreamRouteAction::DropUnverifiedPeer
    } else if !inbox_has_capacity {
        StreamRouteAction::DropBackpressure
    } else {
        StreamRouteAction::Deliver
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FrameHeader {
    pack_id: String,
    protocol: String,
}

#[derive(Debug, Clone)]
pub struct VerifiedPackFrame {
    pub pack_id: String,
    pub protocol: String,
    pub peer_id: String,
    pub verified_did: String,
    pub payload: Vec<u8>,
}

struct ActorBinding {
    protocols: RapidHashSet<String>,
    tx: mpsc::Sender<VerifiedPackFrame>,
}

pub struct PackStreamRouter {
    node: RwLock<Weak<defra_node::Node>>,
    actors: RwLock<RapidHashMap<String, ActorBinding>>,
    peer_did_cache: nuclei::sync::RwLock<RapidHashMap<String, (String, Instant)>>,
}

impl PackStreamRouter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            node: RwLock::new(Weak::new()),
            actors: RwLock::new(RapidHashMap::new()),
            peer_did_cache: nuclei::sync::RwLock::new(RapidHashMap::new()),
        })
    }

    /// Registers both multiplexed pack stream protocols on a P2P-enabled `NodeBuilder`.
    pub fn register_on(
        self: &Arc<Self>,
        builder: defra_node::NodeBuilder,
    ) -> defra_node::NodeBuilder {
        builder
            .with_stream_protocol(
                PACK_STREAM_PROTOCOL,
                Arc::new(PackStreamHandler {
                    router: Arc::clone(self),
                    read_tail: false,
                }),
            )
            .with_stream_protocol(
                PACK_STREAM_BULK_PROTOCOL,
                Arc::new(PackStreamHandler {
                    router: Arc::clone(self),
                    read_tail: true,
                }),
            )
    }

    pub fn attach_node(&self, node: &Arc<defra_node::Node>) {
        if let Ok(mut guard) = self.node.write() {
            *guard = Arc::downgrade(node);
        }
    }

    pub fn bind_actor<I>(
        &self,
        pack_id: &str,
        protocols: I,
        inbox_capacity: usize,
    ) -> mpsc::Receiver<VerifiedPackFrame>
    where
        I: IntoIterator<Item = String>,
    {
        let (tx, rx) = mpsc::channel(inbox_capacity.max(1));
        let mut set = RapidHashSet::new();
        set.extend(protocols);
        if let Ok(mut guard) = self.actors.write() {
            guard.insert(pack_id.to_owned(), ActorBinding { protocols: set, tx });
        }
        rx
    }

    pub fn unbind_actor(&self, pack_id: &str) {
        if let Ok(mut guard) = self.actors.write() {
            guard.remove(pack_id);
        }
    }

    pub fn has_actor(&self, pack_id: &str) -> bool {
        self.actors
            .read()
            .is_ok_and(|guard| guard.contains_key(pack_id))
    }

    async fn verify_peer_did(&self, peer_id: &str) -> Option<String> {
        if let Some((did, at)) = self.peer_did_cache.read().await.get(peer_id).cloned() {
            if at.elapsed() < PEER_DID_CACHE_TTL {
                return Some(did);
            }
        }
        let node = self.node.read().ok()?.upgrade()?;
        let p2p = gents_store::node_access::operations(&node)?;
        let transport_peer = TransportPeerId::new(peer_id).ok()?;
        match p2p.resolve_peer_identity(&transport_peer).await {
            Ok(Some(did)) => {
                let did_str = did.to_string();
                let mut cache = self.peer_did_cache.write().await;
                if cache.len() >= PEER_DID_CACHE_MAX {
                    cache.retain(|_, (_, at)| at.elapsed() < PEER_DID_CACHE_TTL);
                    if cache.len() >= PEER_DID_CACHE_MAX {
                        cache.clear();
                    }
                }
                cache.insert(peer_id.to_owned(), (did_str.clone(), Instant::now()));
                Some(did_str)
            }
            Ok(None) => {
                warn!(peer_id, "pack stream peer returned no DID");
                None
            }
            Err(err) => {
                warn!(peer_id, %err, "pack stream peer DID verification failed");
                None
            }
        }
    }

    async fn dispatch(&self, peer_id: String, raw: Vec<u8>) {
        let Ok((header, payload)) = decode_frame(&raw) else {
            warn!(peer_id, "dropping malformed pack stream frame");
            return;
        };
        let lookup = self.actors.read().ok().and_then(|guard| {
            guard.get(&header.pack_id).map(|binding| {
                (
                    binding.protocols.contains(&header.protocol),
                    binding.tx.clone(),
                )
            })
        });
        let Some((protocol_declared, tx)) = lookup else {
            let _ = route_inbound_stream(false, false, false, false);
            debug!(pack = %header.pack_id, protocol = %header.protocol, "dropping stream for unregistered pack actor");
            return;
        };
        if !protocol_declared {
            let _ = route_inbound_stream(true, false, false, false);
            warn!(pack = %header.pack_id, protocol = %header.protocol, "dropping stream for undeclared pack protocol");
            return;
        }
        let verified_did = self.verify_peer_did(&peer_id).await;
        let has_capacity = tx.capacity() > 0;
        match route_inbound_stream(true, true, verified_did.is_some(), has_capacity) {
            StreamRouteAction::Deliver => {
                let Some(verified_did) = verified_did else {
                    return;
                };
                let _ = tx.try_send(VerifiedPackFrame {
                    pack_id: header.pack_id,
                    protocol: header.protocol,
                    peer_id,
                    verified_did,
                    payload,
                });
            }
            StreamRouteAction::DropUnverifiedPeer => {
                warn!(peer_id, pack = %header.pack_id, "dropping pack stream from unverified peer");
            }
            StreamRouteAction::DropBackpressure => {
                debug!(pack = %header.pack_id, protocol = %header.protocol, "dropping pack stream frame under backpressure");
            }
            StreamRouteAction::DropUnregistered | StreamRouteAction::DropUndeclaredProtocol => {}
        }
    }
}

struct PackStreamHandler {
    router: Arc<PackStreamRouter>,
    read_tail: bool,
}

#[async_trait]
impl StreamHandler for PackStreamHandler {
    async fn handle(&self, stream: &mut InboundStream) {
        let peer_id = stream.peer.to_string();
        let mut bytes = stream.request.release();
        if self.read_tail {
            match stream.recv.read_to_end(MAX_BULK_FRAME_BYTES).await {
                Ok(rest) => bytes.extend_from_slice(&rest),
                Err(err) => {
                    warn!(peer_id, %err, "dropping truncated or oversized bulk pack stream");
                    return;
                }
            }
        }
        let _ = stream.send.finish().await;
        self.router.dispatch(peer_id, bytes).await;
    }
}

pub fn encode_frame(
    pack_id: &str,
    protocol: &str,
    payload: &[u8],
) -> Result<Vec<u8>, PackStreamError> {
    let header_bytes = serde_json::to_vec(&FrameHeader {
        pack_id: pack_id.to_owned(),
        protocol: protocol.to_owned(),
    })
    .map_err(|err| PackStreamError::InvalidHeader(err.to_string()))?;
    if header_bytes.len() > MAX_HEADER_BYTES {
        return Err(PackStreamError::InvalidHeader(format!(
            "header exceeds {MAX_HEADER_BYTES} bytes"
        )));
    }
    let total = 4 + header_bytes.len() + payload.len();
    if total > MAX_BULK_FRAME_BYTES {
        return Err(PackStreamError::FrameTooLarge { bytes: total });
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(header_bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(&header_bytes);
    out.extend_from_slice(payload);
    Ok(out)
}

fn decode_frame(raw: &[u8]) -> Result<(FrameHeader, Vec<u8>), PackStreamError> {
    if raw.len() < 4 {
        return Err(PackStreamError::InvalidHeader("truncated length".into()));
    }
    let header_len = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if header_len > MAX_HEADER_BYTES || raw.len() < 4 + header_len {
        return Err(PackStreamError::InvalidHeader(
            "invalid header length".into(),
        ));
    }
    let header: FrameHeader = serde_json::from_slice(&raw[4..4 + header_len])
        .map_err(|err| PackStreamError::InvalidHeader(err.to_string()))?;
    if header.pack_id.is_empty() || header.protocol.is_empty() {
        return Err(PackStreamError::InvalidHeader(
            "pack_id and protocol must be non-empty".into(),
        ));
    }
    Ok((header, raw[4 + header_len..].to_vec()))
}

pub async fn send_frame(
    node: &defra_node::Node,
    peer_addr: &str,
    pack_id: &str,
    protocol: &str,
    payload: &[u8],
    bulk: bool,
) -> Result<(), PackStreamError> {
    let frame = encode_frame(pack_id, protocol, payload)?;
    send_encoded_frame(node, peer_addr, frame, bulk).await
}

pub(crate) async fn send_encoded_frame(
    node: &defra_node::Node,
    peer_addr: &str,
    frame: Vec<u8>,
    bulk: bool,
) -> Result<(), PackStreamError> {
    let use_bulk = bulk || frame.len() > PACK_STREAM_PROTOCOL.max_message;
    if !use_bulk {
        let (mut send, _recv) = node
            .open_p2p_stream(peer_addr, &PACK_STREAM_PROTOCOL, frame)
            .await
            .map_err(|err| PackStreamError::Transport(err.to_string()))?;
        send.finish()
            .await
            .map_err(|err| PackStreamError::Transport(err.to_string()))?;
    } else {
        let split = frame.len().min(PACK_STREAM_BULK_PROTOCOL.max_message);
        let head = frame[..split].to_vec();
        let tail = &frame[split..];
        let (mut send, _recv) = node
            .open_p2p_stream(peer_addr, &PACK_STREAM_BULK_PROTOCOL, head)
            .await
            .map_err(|err| PackStreamError::Transport(err.to_string()))?;
        if !tail.is_empty() {
            send.write_all(tail)
                .await
                .map_err(|err| PackStreamError::Transport(err.to_string()))?;
        }
        send.finish()
            .await
            .map_err(|err| PackStreamError::Transport(err.to_string()))?;
    }
    Ok(())
}
