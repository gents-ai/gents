use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::collections::PairingFilters;
use super::peer_replicator::PeerReplicators;

#[derive(Debug, Error)]
pub enum RemoteP2pAdminError {
    #[error("remote admin RPC timed out")]
    RpcTimeout,

    #[error("remote admin RPC failed: {0}")]
    RpcError(String),

    #[error("remote reports not-found: {0}")]
    RemoteNotFound(String),

    #[error("remote admin rejected request as unauthorized")]
    RemoteUnauthorized,

    #[error("collection {0:?} is runtime-local; use authenticated GraphQL access")]
    RuntimeLocalCollection(String),

    #[error("local error: {0}")]
    LocalError(String),
}

impl RemoteP2pAdminError {
    /// `anyhow`'s own downcast, which also sees context values, not only the
    /// source chain.
    pub fn in_error(error: &anyhow::Error) -> Option<&Self> {
        error.downcast_ref::<Self>()
    }
}

pub type RemoteP2pAdminResult<T> = Result<T, RemoteP2pAdminError>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteReplicator {
    pub id: Option<String>,
    pub collections: Vec<String>,
    pub address: Option<String>,
    #[serde(default)]
    pub filters: Option<defra_p2p_adapter::ReplicationFilters>,
}

#[async_trait]
pub trait RemoteP2pAdmin: Send + Sync {
    async fn peer_info(&self) -> RemoteP2pAdminResult<Vec<String>>;

    async fn active_peers(&self) -> RemoteP2pAdminResult<Vec<String>>;

    async fn connect(&self, addresses: &[String]) -> RemoteP2pAdminResult<()>;

    async fn list_replicators(&self) -> RemoteP2pAdminResult<Vec<RemoteReplicator>>;

    async fn add_replicator(
        &self,
        addresses: &[String],
        collections: &[String],
        filters: &PairingFilters,
    ) -> RemoteP2pAdminResult<()>;

    async fn delete_replicator(&self, id: &str, collections: &[String])
        -> RemoteP2pAdminResult<()>;

    /// Admits the peer to this node's transport, lifting a bar
    /// [`Self::deny_peer`] set. It restores no replicator.
    async fn allow_peer(&self, peer_id: &str) -> RemoteP2pAdminResult<()>;

    /// External premise (pinned DefraDB `deny_peer`): two fallible steps. It
    /// first bars the peer in both directions, which ends its sessions, and
    /// then deregisters every replicator toward it with its retry markers. A
    /// failure between the two leaves the peer barred and still replicated
    /// toward, so a caller that gets an error calls it again.
    async fn deny_peer(&self, peer_id: &str) -> RemoteP2pAdminResult<()>;

    /// The owner every writer of a peer's replicator holds the peer through.
    fn peer_replicators(&self) -> &PeerReplicators;

    async fn resolve_collection_id(&self, name: &str) -> RemoteP2pAdminResult<Option<String>>;

    async fn resolve_collection_name(&self, id: &str) -> RemoteP2pAdminResult<Option<String>>;
}
