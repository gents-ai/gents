use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;

use crate::p2p_reconcile::collections::PairingFilters;
use crate::p2p_reconcile::enrollment_reconcile::EnrollmentProjectionReader;
use crate::p2p_reconcile::enrollment_store::EnrollmentProjection;
use crate::p2p_reconcile::{
    to_replication_filters, RemoteP2pAdmin, RemoteP2pAdminError, RemoteP2pAdminResult,
    RemoteReplicator,
};

pub(crate) struct CurrentProjectionReader(pub(crate) Arc<Mutex<EnrollmentProjection>>);

#[async_trait]
impl EnrollmentProjectionReader for CurrentProjectionReader {
    async fn load_authority_projection(&self) -> Result<EnrollmentProjection> {
        Ok(self.0.lock().unwrap().clone())
    }
}

pub(crate) struct CountingProjectionReader {
    pub(crate) projection: Mutex<EnrollmentProjection>,
    pub(crate) calls: Mutex<usize>,
}

impl CountingProjectionReader {
    pub(crate) fn new(projection: EnrollmentProjection) -> Self {
        Self {
            projection: Mutex::new(projection),
            calls: Mutex::new(0),
        }
    }

    pub(crate) fn calls(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

#[async_trait]
impl EnrollmentProjectionReader for CountingProjectionReader {
    async fn load_authority_projection(&self) -> Result<EnrollmentProjection> {
        *self.calls.lock().unwrap() += 1;
        Ok(self.projection.lock().unwrap().clone())
    }
}

pub(crate) fn mock_collection_id(name: &str) -> String {
    format!("col_{name}_id")
}

pub(crate) fn mock_live_filters(filters: &PairingFilters) -> defra_p2p_adapter::ReplicationFilters {
    to_replication_filters(filters)
        .expect("mock filters are representable")
        .into_iter()
        .map(|(collection, filter)| (mock_collection_id(&collection), filter))
        .collect()
}

#[derive(Default)]
pub(crate) struct MockAdmin {
    pub(crate) replicators: Mutex<BTreeMap<String, RemoteReplicator>>,
    pub(crate) connects: Mutex<Vec<Vec<String>>>,
    pub(crate) recorded_filters: Mutex<Vec<(Vec<String>, PairingFilters)>>,
    pub(crate) deleted_replicator_collections: Mutex<Vec<Vec<String>>>,
    pub(crate) active: Mutex<Vec<String>>,
    pub(crate) fail_active_peers: bool,
    pub(crate) active_peers_started: Option<Arc<nuclei::sync::Notify>>,
    pub(crate) active_peers_release: Option<Arc<nuclei::sync::Notify>>,
    pub(crate) fail_connect: bool,
    pub(crate) blocked_connect_address: Option<String>,
    pub(crate) blocked_connect_started: Option<Arc<nuclei::sync::Notify>>,
    pub(crate) blocked_connect_release: Option<Arc<nuclei::sync::Notify>>,
    pub(crate) replicator_installed: Option<Arc<nuclei::sync::Notify>>,
    pub(crate) fail_add_replicator_attempts: Mutex<usize>,
    pub(crate) active_peers_calls: Mutex<usize>,
    pub(crate) list_replicators_calls: Mutex<usize>,
    pub(crate) resolve_collection_name_calls: Mutex<usize>,
    pub(crate) fail_peer_info: bool,
    pub(crate) fail_allow_peer_attempts: Mutex<usize>,
    pub(crate) allowed_peers: Mutex<Vec<String>>,
    pub(crate) denied_peers: Mutex<Vec<String>>,
    pub(crate) peer_replicators: crate::p2p_reconcile::PeerReplicators,
}

#[async_trait]
impl RemoteP2pAdmin for MockAdmin {
    async fn peer_info(&self) -> RemoteP2pAdminResult<Vec<String>> {
        if self.fail_peer_info {
            return Err(RemoteP2pAdminError::RpcError("peer_info down".into()));
        }
        Ok(Vec::new())
    }

    async fn active_peers(&self) -> RemoteP2pAdminResult<Vec<String>> {
        *self.active_peers_calls.lock().unwrap() += 1;
        if let Some(started) = &self.active_peers_started {
            started.notify_one();
        }
        if let Some(release) = &self.active_peers_release {
            release.notified().await;
        }
        if self.fail_active_peers {
            return Err(RemoteP2pAdminError::RpcError("active_peers down".into()));
        }
        Ok(self.active.lock().unwrap().clone())
    }

    async fn connect(&self, addresses: &[String]) -> RemoteP2pAdminResult<()> {
        self.connects.lock().unwrap().push(addresses.to_vec());
        if self
            .blocked_connect_address
            .as_ref()
            .is_some_and(|blocked| addresses.iter().any(|address| address == blocked))
        {
            if let Some(started) = &self.blocked_connect_started {
                started.notify_one();
            }
            if let Some(release) = &self.blocked_connect_release {
                release.notified().await;
            }
        }
        if self.fail_connect {
            return Err(RemoteP2pAdminError::RpcTimeout);
        }
        Ok(())
    }

    async fn list_replicators(&self) -> RemoteP2pAdminResult<Vec<RemoteReplicator>> {
        *self.list_replicators_calls.lock().unwrap() += 1;
        Ok(self.replicators.lock().unwrap().values().cloned().collect())
    }

    async fn add_replicator(
        &self,
        addresses: &[String],
        collections: &[String],
        filters: &PairingFilters,
    ) -> RemoteP2pAdminResult<()> {
        self.recorded_filters
            .lock()
            .unwrap()
            .push((addresses.to_vec(), filters.clone()));
        let mut remaining_failures = self.fail_add_replicator_attempts.lock().unwrap();
        if *remaining_failures > 0 {
            *remaining_failures -= 1;
            return Err(RemoteP2pAdminError::RpcError(
                "transient add_replicator failure".into(),
            ));
        }
        drop(remaining_failures);
        let resolved_filters = mock_live_filters(filters);
        for address in addresses {
            let mut replicators = self.replicators.lock().unwrap();
            replicators.retain(|held, _| !mock_same_peer(held, address));
            replicators.insert(
                address.clone(),
                RemoteReplicator {
                    id: Some(format!("id-{address}")),
                    collections: collections.iter().map(|c| mock_collection_id(c)).collect(),
                    address: Some(address.clone()),
                    filters: Some(resolved_filters.clone()),
                },
            );
            drop(replicators);
            if let Some(installed) = &self.replicator_installed {
                installed.notify_one();
            }
        }
        Ok(())
    }

    async fn delete_replicator(
        &self,
        id: &str,
        collections: &[String],
    ) -> RemoteP2pAdminResult<()> {
        self.deleted_replicator_collections
            .lock()
            .unwrap()
            .push(collections.to_vec());
        let key = self
            .replicators
            .lock()
            .unwrap()
            .iter()
            .find_map(|(address, replicator)| {
                (replicator.id.as_deref() == Some(id) || address == id).then(|| address.clone())
            });
        if let Some(key) = key {
            let mut replicators = self.replicators.lock().unwrap();
            let emptied = replicators.get_mut(&key).is_none_or(|replicator| {
                replicator
                    .collections
                    .retain(|held| !collections.contains(held));
                if let Some(filters) = replicator.filters.as_mut() {
                    filters.retain(|held, _| !collections.contains(held));
                }
                collections.is_empty() || replicator.collections.is_empty()
            });
            if emptied {
                replicators.remove(&key);
            }
        }
        Ok(())
    }

    async fn allow_peer(&self, peer_id: &str) -> RemoteP2pAdminResult<()> {
        let mut failures = self.fail_allow_peer_attempts.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return Err(RemoteP2pAdminError::RpcTimeout);
        }
        self.allowed_peers.lock().unwrap().push(peer_id.to_owned());
        Ok(())
    }

    async fn deny_peer(&self, peer_id: &str) -> RemoteP2pAdminResult<()> {
        self.denied_peers.lock().unwrap().push(peer_id.to_owned());
        let mut replicators = self.replicators.lock().unwrap();
        let removed: Vec<_> = replicators
            .keys()
            .filter(|held| {
                held.as_str() == peer_id
                    || defra_node::defra_pinc::parse_public_peer_addr(held)
                        .is_ok_and(|(held, _)| held.as_str() == peer_id)
            })
            .cloned()
            .collect();
        for address in removed {
            let replicator = replicators.remove(&address).expect("listed above");
            self.deleted_replicator_collections
                .lock()
                .unwrap()
                .push(replicator.collections);
        }
        Ok(())
    }

    fn peer_replicators(&self) -> &crate::p2p_reconcile::PeerReplicators {
        &self.peer_replicators
    }

    async fn resolve_collection_id(&self, name: &str) -> RemoteP2pAdminResult<Option<String>> {
        Ok(Some(mock_collection_id(name)))
    }

    async fn resolve_collection_name(&self, id: &str) -> RemoteP2pAdminResult<Option<String>> {
        *self.resolve_collection_name_calls.lock().unwrap() += 1;
        Ok(id
            .strip_prefix("col_")
            .and_then(|rest| rest.strip_suffix("_id"))
            .map(str::to_string))
    }
}

/// The transport holds one replicator per peer.
fn mock_same_peer(left: &str, right: &str) -> bool {
    use defra_node::defra_pinc::parse_public_peer_addr;
    left == right
        || matches!(
            (parse_public_peer_addr(left), parse_public_peer_addr(right)),
            (Ok((left, _)), Ok((right, _))) if left == right
        )
}

struct NoToolSources;

pub(crate) fn no_tool_sources() -> Arc<dyn gents_store::local::ToolSourcePolicy> {
    Arc::new(NoToolSources)
}

impl gents_store::local::ToolSourcePolicy for NoToolSources {
    fn node_operation_sources(
        &self,
        _tools: &serde_json::Value,
        _surfaces: &[serde_json::Value],
    ) -> Result<Vec<gents_store::local::ProjectedOperationSource>> {
        Ok(Vec::new())
    }

    fn plugin_refs(
        &self,
        _tools: &serde_json::Value,
    ) -> Result<Vec<gents_store::local::ProjectedPluginRef>> {
        Ok(Vec::new())
    }

    fn selected_tools(&self, _node: &str, _context: &serde_json::Value) -> Option<String> {
        None
    }
}
