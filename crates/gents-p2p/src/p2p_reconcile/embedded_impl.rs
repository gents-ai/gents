use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use defra_p2p_adapter::{P2PError, P2PResult};
use nuclei::time::timeout;

use defra_node::Node as EmbeddedNode;

use super::collections::{to_replication_filters, PairingFilters};
use super::{
    resolve_embedded_collection_id, CollectionNameCache, PeerReplicators, RemoteP2pAdmin,
    RemoteP2pAdminError, RemoteP2pAdminResult, RemoteReplicator,
};

pub(super) const DEFAULT_EMBEDDED_ADMIN_TIMEOUT: Duration = Duration::from_secs(10);

/// The collection versions a sync asked for, by whether this node holds them
/// afterwards.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncedCollectionVersions {
    pub confirmed: Vec<String>,
    pub inactive: Vec<String>,
    pub missing: Vec<String>,
}

#[derive(Clone)]
pub struct EmbeddedRemoteP2pAdmin {
    node: Arc<EmbeddedNode>,
    timeout: Duration,
    collection_names: CollectionNameCache,
    peer_replicators: Arc<PeerReplicators>,
}

impl EmbeddedRemoteP2pAdmin {
    pub fn new(node: Arc<EmbeddedNode>) -> Self {
        Self::with_timeout(node, DEFAULT_EMBEDDED_ADMIN_TIMEOUT)
    }

    pub fn with_timeout(node: Arc<EmbeddedNode>, timeout: Duration) -> Self {
        Self {
            peer_replicators: PeerReplicators::of(&node),
            node,
            timeout,
            collection_names: CollectionNameCache::default(),
        }
    }

    #[cfg(test)]
    pub(in crate::p2p_reconcile) fn node(&self) -> &Arc<EmbeddedNode> {
        &self.node
    }

    async fn require_replicable_collections(
        &self,
        collections: &[String],
    ) -> RemoteP2pAdminResult<()> {
        if collections.is_empty() {
            return Err(RemoteP2pAdminError::LocalError(
                "replication requires explicit collections".into(),
            ));
        }
        let mut application = std::collections::BTreeSet::new();
        for token in collections {
            let name = self
                .collection_names
                .resolve_name(&self.node, token)?
                .unwrap_or_else(|| token.clone());
            if gents_protocol::schemas::is_replicated_protocol_collection(&name) {
                continue;
            }
            if gents_protocol::peer_schema::is_managed_collection(&name) {
                return Err(RemoteP2pAdminError::RuntimeLocalCollection(name));
            }
            application.insert(name);
        }
        if application.is_empty() {
            return Ok(());
        }
        match super::collections::admit_app_collections(self.node.clone(), &application).await {
            Ok(_) => Ok(()),
            Err(
                super::collections::AppCollectionAdmissionError::Refused { collection, .. }
                | super::collections::AppCollectionAdmissionError::NotRegistered { collection },
            ) => Err(RemoteP2pAdminError::RuntimeLocalCollection(collection)),
            Err(error) => Err(RemoteP2pAdminError::LocalError(error.to_string())),
        }
    }

    #[cfg(test)]
    fn require_protocol_collections(&self, collections: &[String]) -> RemoteP2pAdminResult<()> {
        for token in collections {
            let name = self
                .collection_names
                .resolve_name(&self.node, token)?
                .unwrap_or_else(|| token.clone());
            if !gents_protocol::schemas::is_replicated_protocol_collection(&name) {
                return Err(RemoteP2pAdminError::RuntimeLocalCollection(name));
            }
        }
        Ok(())
    }

    /// Fetches the named collection versions from connected peers and reads
    /// back which of them this node holds.
    ///
    /// External premise (pinned DefraDB `sync_collection_versions`): the call
    /// succeeds without fetching anything when no peer is connected, so its
    /// success does not say a version arrived; newly fetched versions arrive
    /// inactive (`is_active == false`) until explicitly activated.
    pub async fn sync_collection_versions(
        &self,
        version_ids: Vec<String>,
    ) -> RemoteP2pAdminResult<SyncedCollectionVersions> {
        let mut previously_held = rapidhash::RapidHashSet::default();
        for version_id in &version_ids {
            if self
                .node
                .get_collection_by_version_id(version_id)
                .await
                .map_err(|error| {
                    RemoteP2pAdminError::LocalError(format!(
                        "read collection version {version_id}: {error}"
                    ))
                })?
                .is_some()
            {
                previously_held.insert(version_id.clone());
            }
        }
        let p2p = self.p2p()?;
        self.run(
            "sync_collection_versions",
            p2p.sync_collection_versions(version_ids.clone()),
        )
        .await?;
        let mut synced = SyncedCollectionVersions::default();
        for version_id in version_ids {
            let held = self
                .node
                .get_collection_by_version_id(&version_id)
                .await
                .map_err(|error| {
                    RemoteP2pAdminError::LocalError(format!(
                        "read collection version {version_id}: {error}"
                    ))
                })?;
            match held {
                Some(collection) => {
                    if !collection.is_active && !previously_held.contains(&version_id) {
                        synced.inactive.push(version_id.clone());
                    }
                    synced.confirmed.push(version_id);
                }
                None => synced.missing.push(version_id),
            }
        }
        Ok(synced)
    }

    /// Catches a branchable collection up from connected peers.
    pub async fn sync_branchable_collection(
        &self,
        collection_id: &str,
    ) -> RemoteP2pAdminResult<()> {
        let p2p = self.p2p()?;
        self.run(
            "sync_branchable_collection",
            p2p.sync_branchable_collection(collection_id),
        )
        .await
    }

    /// For each document, whether the peer acknowledged the heads this node
    /// holds for it.
    pub async fn replication_acknowledged(
        &self,
        peer_id: &str,
        collection: &str,
        doc_ids: &[String],
    ) -> RemoteP2pAdminResult<Vec<bool>> {
        let p2p = self.p2p()?;
        self.run(
            "replication_acknowledged",
            p2p.replication_acknowledged(peer_id, collection, doc_ids),
        )
        .await
    }

    fn p2p(&self) -> RemoteP2pAdminResult<Arc<dyn defra_p2p_adapter::P2POperations>> {
        gents_store::node_access::operations(&self.node).ok_or_else(|| {
            RemoteP2pAdminError::LocalError("embedded node has no P2P transport".into())
        })
    }

    async fn run<T, F>(&self, operation: &'static str, future: F) -> RemoteP2pAdminResult<T>
    where
        F: Future<Output = P2PResult<T>>,
    {
        self.run_within(operation, self.timeout, future).await
    }

    async fn run_within<T, F>(
        &self,
        operation: &'static str,
        within: Duration,
        future: F,
    ) -> RemoteP2pAdminResult<T>
    where
        F: Future<Output = P2PResult<T>>,
    {
        match timeout(within, future).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(map_p2p_error(operation, error)),
            Err(_) => Err(RemoteP2pAdminError::RpcTimeout),
        }
    }
}

#[async_trait]
impl RemoteP2pAdmin for EmbeddedRemoteP2pAdmin {
    async fn peer_info(&self) -> RemoteP2pAdminResult<Vec<String>> {
        let p2p = self.p2p()?;
        self.run("listen_addresses", p2p.listen_addresses()).await
    }

    async fn active_peers(&self) -> RemoteP2pAdminResult<Vec<String>> {
        let p2p = self.p2p()?;
        self.run("connected_peers", p2p.connected_peers()).await
    }

    async fn connect(&self, addresses: &[String]) -> RemoteP2pAdminResult<()> {
        let p2p = self.p2p()?;
        for addr in addresses {
            let parsed_peer = crate::p2p::peer_id_from_addr(addr);
            let peer_id = parsed_peer.as_deref().unwrap_or("<unparsed>");
            let started = std::time::Instant::now();
            tracing::debug!(peer_id, "starting embedded P2P connect_peer dial");
            match self.run("connect_peer", p2p.connect_peer(addr)).await {
                Ok(()) => {
                    let elapsed = started.elapsed();
                    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                    if elapsed >= crate::p2p::SLOW_DIAL_WARN_THRESHOLD {
                        tracing::warn!(
                            peer_id,
                            elapsed_ms,
                            "embedded P2P connect_peer completed slowly"
                        );
                    } else {
                        tracing::debug!(peer_id, elapsed_ms, "embedded P2P connect_peer succeeded");
                    }
                }
                Err(error) => {
                    let elapsed_ms =
                        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    tracing::warn!(
                        peer_id,
                        elapsed_ms,
                        error = %error,
                        "embedded P2P connect_peer failed"
                    );
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    async fn list_replicators(&self) -> RemoteP2pAdminResult<Vec<RemoteReplicator>> {
        let p2p = self.p2p()?;
        let replicators = self.run("get_replicators", p2p.get_replicators()).await?;
        Ok(replicators
            .into_iter()
            .map(|r| RemoteReplicator {
                id: r.id,
                collections: r.collections,
                address: r.addresses.into_iter().next(),
                filters: Some(r.filters),
            })
            .collect())
    }

    async fn add_replicator(
        &self,
        addresses: &[String],
        collections: &[String],
        filters: &PairingFilters,
    ) -> RemoteP2pAdminResult<()> {
        self.require_replicable_collections(collections).await?;
        let p2p = self.p2p()?;
        let addr = addresses.first().map(String::as_str);
        let defra_filters =
            to_replication_filters(filters).map_err(RemoteP2pAdminError::LocalError)?;
        self.run(
            "add_replicator",
            p2p.add_replicator(collections.to_vec(), addr, defra_filters, Vec::new(), None),
        )
        .await
    }

    async fn delete_replicator(
        &self,
        id: &str,
        collections: &[String],
    ) -> RemoteP2pAdminResult<()> {
        let p2p = self.p2p()?;
        let addr = (!id.trim().is_empty()).then_some(id);
        self.run(
            "remove_replicator",
            p2p.remove_replicator(collections.to_vec(), addr),
        )
        .await
    }

    async fn allow_peer(&self, peer_id: &str) -> RemoteP2pAdminResult<()> {
        let p2p = self.p2p()?;
        let peer_id = transport_peer(peer_id)?;
        self.run("allow_peer", p2p.allow_peer(&peer_id)).await
    }

    async fn deny_peer(&self, peer_id: &str) -> RemoteP2pAdminResult<()> {
        let p2p = self.p2p()?;
        let peer_id = transport_peer(peer_id)?;
        self.run("deny_peer", p2p.deny_peer(&peer_id)).await
    }

    fn peer_replicators(&self) -> &PeerReplicators {
        &self.peer_replicators
    }

    async fn resolve_collection_id(&self, name: &str) -> RemoteP2pAdminResult<Option<String>> {
        resolve_embedded_collection_id(&self.node, name)
    }

    async fn resolve_collection_name(&self, id: &str) -> RemoteP2pAdminResult<Option<String>> {
        self.collection_names.resolve_name(&self.node, id)
    }
}

#[cfg(test)]
pub(super) async fn push_documents_to_peer(
    node: &Arc<EmbeddedNode>,
    peer_id: &str,
    documents: Vec<defra_p2p_adapter::P2pDocumentRequest>,
) -> anyhow::Result<()> {
    use anyhow::Context as _;

    let admin = EmbeddedRemoteP2pAdmin::new(node.clone());
    let collections = documents
        .iter()
        .map(|document| document.collection.clone())
        .collect::<Vec<_>>();
    admin.require_protocol_collections(&collections)?;
    let p2p = gents_store::node_access::operations(node)
        .context("embedded node has no P2P transport for document delivery")?;
    p2p.push_documents_to_peer(peer_id, documents)
        .await
        .with_context(|| format!("push documents to peer {peer_id}"))
}

fn transport_peer(peer_id: &str) -> RemoteP2pAdminResult<defra_p2p_adapter::TransportPeerId> {
    defra_p2p_adapter::TransportPeerId::new(peer_id.to_owned())
        .map_err(|error| RemoteP2pAdminError::LocalError(format!("peer {peer_id:?}: {error}")))
}

fn map_p2p_error(operation: &'static str, error: P2PError) -> RemoteP2pAdminError {
    match error {
        P2PError::NotFound(message) => RemoteP2pAdminError::RemoteNotFound(message),
        P2PError::Unauthorized(_) | P2PError::ManagementDenied(_) => {
            RemoteP2pAdminError::RemoteUnauthorized
        }
        P2PError::Transport(message) | P2PError::Internal(message) => {
            RemoteP2pAdminError::RpcError(format!("{operation}: {message}"))
        }
        P2PError::InvalidInput(message) | P2PError::Unsupported(message) => {
            RemoteP2pAdminError::LocalError(format!("{operation}: {message}"))
        }
        error => RemoteP2pAdminError::RpcError(format!("{operation}: {error}")),
    }
}

#[cfg(test)]
pub(super) mod tests;
