use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use p2p::error::Result;
use p2p::message::{
    BranchableSyncReply, BranchableSyncRequest, DocSyncReply, DocSyncRequest, PushLogBroadcast,
    PushLogReply, PushLogRequest, PushSEArtifactsRequest,
};
use p2p::replicator::ReplicatorInfo;
use p2p::topics::DefraTopic;
use p2p::transport::{MessageId, P2PTransport, PeerAddr, PeerId};
use p2p::QueryId;

/// Recording `P2PTransport` wrapper around a real `PincTransport` used to
/// observe the exact `DefraTopic`s that DefraDB's production
/// `SyncCoordinator` + `Broadcaster` publish for each Lean conformance case.
#[derive(Clone)]
pub(crate) struct RecordingBroadcastTransport {
    inner: defra_node::defra_pinc::PincTransport,
    has_connected_peer: bool,
    published: Arc<Mutex<Vec<DefraTopic>>>,
}

impl RecordingBroadcastTransport {
    pub(crate) fn new(
        inner: defra_node::defra_pinc::PincTransport,
        has_connected_peer: bool,
    ) -> Self {
        Self {
            inner,
            has_connected_peer,
            published: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub(crate) fn published_topics(&self) -> Vec<DefraTopic> {
        self.published
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[async_trait]
impl P2PTransport for RecordingBroadcastTransport {
    type ResponseToken = <defra_node::defra_pinc::PincTransport as P2PTransport>::ResponseToken;

    fn local_peer_id(&self) -> &PeerId {
        self.inner.local_peer_id()
    }

    fn local_public_key_proto(&self) -> &[u8] {
        self.inner.local_public_key_proto()
    }

    fn sign(&self, data: &[u8]) -> Result<Vec<u8>> {
        self.inner.sign(data)
    }

    async fn dial(&self, peer_id: &PeerId, addrs: Vec<PeerAddr>) -> Result<()> {
        self.inner.dial(peer_id, addrs).await
    }

    async fn disconnect(&self, peer_id: &PeerId) -> Result<()> {
        self.inner.disconnect(peer_id).await
    }

    async fn connected_peers(&self) -> Result<Vec<PeerId>> {
        if self.has_connected_peer {
            Ok(vec![PeerId::new("connected-peer".to_owned())])
        } else {
            Ok(Vec::new())
        }
    }

    async fn listen_addresses(&self) -> Result<Vec<PeerAddr>> {
        self.inner.listen_addresses().await
    }

    async fn poll_until_connected(&self, peer_id: &PeerId, timeout: Duration) -> Result<()> {
        self.inner.poll_until_connected(peer_id, timeout).await
    }

    async fn peer_addresses(&self) -> Result<Vec<String>> {
        self.inner.peer_addresses().await
    }

    async fn subscribe(&self, topic: DefraTopic) -> Result<bool> {
        self.inner.subscribe(topic).await
    }

    async fn unsubscribe(&self, topic: DefraTopic) -> Result<bool> {
        self.inner.unsubscribe(topic).await
    }

    async fn publish(&self, topic: DefraTopic, _msg: PushLogBroadcast) -> Result<MessageId> {
        self.published
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(topic);
        Ok(MessageId::new("recorded".to_owned()))
    }

    async fn topic_peers(&self, topic: DefraTopic) -> Result<Vec<PeerId>> {
        self.inner.topic_peers(topic).await
    }

    async fn send_pushlog_response(
        &self,
        token: Self::ResponseToken,
        reply: PushLogReply,
    ) -> Result<()> {
        self.inner.send_pushlog_response(token, reply).await
    }

    async fn send_two_stream_request(
        &self,
        peer_id: &PeerId,
        req: PushLogRequest,
    ) -> Result<PushLogReply> {
        self.inner.send_two_stream_request(peer_id, req).await
    }

    async fn send_doc_sync_request(&self, peer_id: &PeerId, req: DocSyncRequest) -> Result<()> {
        self.inner.send_doc_sync_request(peer_id, req).await
    }

    async fn send_branchable_sync_request(
        &self,
        peer_id: &PeerId,
        req: BranchableSyncRequest,
    ) -> Result<()> {
        self.inner.send_branchable_sync_request(peer_id, req).await
    }

    async fn send_car_response_token(
        &self,
        token: Self::ResponseToken,
        car_data: Vec<u8>,
    ) -> Result<()> {
        self.inner.send_car_response_token(token, car_data).await
    }

    async fn send_doc_sync_response_token(
        &self,
        token: Self::ResponseToken,
        reply: DocSyncReply,
    ) -> Result<()> {
        self.inner.send_doc_sync_response_token(token, reply).await
    }

    async fn send_branchable_sync_response_token(
        &self,
        token: Self::ResponseToken,
        reply: BranchableSyncReply,
    ) -> Result<()> {
        self.inner
            .send_branchable_sync_response_token(token, reply)
            .await
    }

    async fn send_se_artifacts(&self, peer_id: &PeerId, req: PushSEArtifactsRequest) -> Result<()> {
        self.inner.send_se_artifacts(peer_id, req).await
    }

    async fn sync_blocks(
        &self,
        root: cid::Cid,
        providers: Vec<PeerId>,
        missing: Vec<cid::Cid>,
    ) -> Result<QueryId> {
        self.inner.sync_blocks(root, providers, missing).await
    }

    async fn cancel_sync(&self, query_id: QueryId) -> Result<bool> {
        self.inner.cancel_sync(query_id).await
    }

    async fn create_replicator(&self, peer_id: &PeerId, collections: Vec<String>) -> Result<()> {
        self.inner.create_replicator(peer_id, collections).await
    }

    async fn delete_replicator(&self, peer_id: &PeerId) -> Result<()> {
        self.inner.delete_replicator(peer_id).await
    }

    async fn list_replicators(&self) -> Result<Vec<ReplicatorInfo>> {
        self.inner.list_replicators().await
    }

    async fn get_replicator(&self, peer_id: &PeerId) -> Result<Option<ReplicatorInfo>> {
        self.inner.get_replicator(peer_id).await
    }

    async fn remove_replicator_collections(
        &self,
        peer_id: &PeerId,
        collections: Vec<String>,
    ) -> Result<bool> {
        self.inner
            .remove_replicator_collections(peer_id, collections)
            .await
    }

    async fn shutdown(&self) -> Result<()> {
        self.inner.shutdown().await
    }
}
