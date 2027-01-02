use std::collections::BTreeSet;

use defra_node::defra_pinc::parse_public_peer_addr;
use gents_protocol::peer_schema::is_managed_collection;
use serde::Serialize;

use crate::p2p_reconcile::{
    live_filter_predicate, HeldPeerReplicator, PairingFilters, RemoteP2pAdmin, RemoteP2pAdminError,
    RemoteReplicator,
};

#[derive(Debug, thiserror::Error)]
pub enum ReplicationError {
    #[error(fmt = gents_protocol::error_chain::held)]
    Admin(#[from] RemoteP2pAdminError),
    #[error(
        "the replicator for peer {peer_id} does not carry {collections:?} after the add; run the \
         call again"
    )]
    Displaced {
        peer_id: String,
        collections: Vec<String>,
    },
}

/// What this node replicates to one peer. `collections` are application
/// collections; protocol collections an enrollment push carries are only
/// counted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PeerReplication {
    pub peer_id: String,
    pub address: Option<String>,
    pub collections: Vec<String>,
    pub filtered_collections: Vec<String>,
    pub managed_collection_count: usize,
}

impl PeerReplication {
    /// What a replicator toward `peer_id` carries, from the names of its
    /// collections and of the ones it filters.
    pub fn named<C, F>(
        peer_id: String,
        address: Option<String>,
        collections: C,
        filtered_collections: F,
    ) -> Self
    where
        C: IntoIterator<Item = String>,
        F: IntoIterator<Item = String>,
    {
        let (managed, application): (BTreeSet<String>, BTreeSet<String>) = collections
            .into_iter()
            .partition(|name| is_managed_collection(name));
        Self {
            peer_id,
            address,
            collections: application.into_iter().collect(),
            filtered_collections: filtered_collections
                .into_iter()
                .filter(|name| !is_managed_collection(name))
                .collect(),
            managed_collection_count: managed.len(),
        }
    }
}

/// One live replicator with its collection tokens named.
pub(crate) struct Carried {
    peer_id: String,
    id: Option<String>,
    address: Option<String>,
    pub(crate) named: Vec<(String, String)>,
    pub(crate) filters: PairingFilters,
}

pub(crate) fn replicator_peer(replicator: &RemoteReplicator) -> Option<String> {
    replicator
        .address
        .as_deref()
        .and_then(|address| parse_public_peer_addr(address).ok())
        .map(|(peer_id, _)| peer_id.to_string())
        .or_else(|| replicator.id.clone())
}

pub(crate) async fn carried(
    admin: &dyn RemoteP2pAdmin,
    peer_id: Option<&str>,
) -> Result<Vec<Carried>, ReplicationError> {
    let mut found = Vec::new();
    for replicator in admin.list_replicators().await? {
        let Some(peer) = replicator_peer(&replicator) else {
            continue;
        };
        if peer_id.is_some_and(|wanted| wanted != peer) {
            continue;
        }
        let mut named = Vec::new();
        for token in &replicator.collections {
            if let Some(name) = admin.resolve_collection_name(token).await? {
                named.push((token.clone(), name));
            }
        }
        let mut filters = PairingFilters::new();
        for (token, filter) in replicator.filters.iter().flatten() {
            let name = named
                .iter()
                .find(|(held, name)| held == token || name == token)
                .map(|(_, name)| name.clone());
            if let (Some(name), Some(filter)) = (name, live_filter_predicate(filter)) {
                filters.insert(name, filter);
            }
        }
        found.push(Carried {
            peer_id: peer,
            id: replicator.id,
            address: replicator.address,
            named,
            filters,
        });
    }
    Ok(found)
}

impl Carried {
    fn view(&self) -> PeerReplication {
        PeerReplication::named(
            self.peer_id.clone(),
            self.address.clone(),
            self.named.iter().map(|(_, name)| name.clone()),
            self.filters.keys().cloned(),
        )
    }
}

/// The live replicators, one entry per peer, or only `peer_id`'s.
pub async fn peer_replications(
    admin: &dyn RemoteP2pAdmin,
    peer_id: Option<&str>,
) -> Result<Vec<PeerReplication>, ReplicationError> {
    let mut views: Vec<_> = carried(admin, peer_id)
        .await?
        .iter()
        .map(Carried::view)
        .collect();
    views.sort_by(|left, right| left.peer_id.cmp(&right.peer_id));
    Ok(views)
}

/// Starts replicating `collections` to the held peer at `address`, beside
/// whatever its replicator already carries.
///
/// External premise: the transport holds one replicator per peer and adding
/// one sets its collections and filters to exactly the ones given, so the
/// carried ones are read under the hold and named again.
pub async fn add_peer_collections(
    admin: &dyn RemoteP2pAdmin,
    held: &HeldPeerReplicator,
    address: &str,
    collections: &BTreeSet<String>,
    filters: &PairingFilters,
) -> Result<PeerReplication, ReplicationError> {
    let peer_id = held.peer_id();
    let mut names = collections.clone();
    let mut merged = PairingFilters::new();
    for carried in carried(admin, Some(peer_id)).await? {
        names.extend(carried.named.into_iter().map(|(_, name)| name));
        merged.extend(carried.filters);
    }
    for collection in collections {
        merged.remove(collection);
    }
    merged.extend(filters.clone());
    admin
        .add_replicator(
            &[address.to_owned()],
            &names.into_iter().collect::<Vec<_>>(),
            &merged,
        )
        .await?;
    let after = peer_replication(admin, peer_id).await?;
    let displaced: Vec<_> = collections
        .iter()
        .filter(|collection| !after.collections.contains(collection))
        .cloned()
        .collect();
    if !displaced.is_empty() {
        return Err(ReplicationError::Displaced {
            peer_id: peer_id.to_owned(),
            collections: displaced,
        });
    }
    Ok(after)
}

/// Stops replicating `collections` to the held peer and leaves the rest of
/// its replicator alone. A collection the replicator does not carry is
/// already stopped.
pub async fn remove_peer_collections(
    admin: &dyn RemoteP2pAdmin,
    held: &HeldPeerReplicator,
    collections: &BTreeSet<String>,
) -> Result<PeerReplication, ReplicationError> {
    let peer_id = held.peer_id();
    for carried in carried(admin, Some(peer_id)).await? {
        let tokens: Vec<_> = carried
            .named
            .iter()
            .filter(|(_, name)| collections.contains(name))
            .map(|(token, _)| token.clone())
            .collect();
        // An empty collection list removes the whole replicator.
        if tokens.is_empty() {
            continue;
        }
        match admin
            .delete_replicator(carried.id.as_deref().unwrap_or(peer_id), &tokens)
            .await
        {
            Ok(()) | Err(RemoteP2pAdminError::RemoteNotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    peer_replication(admin, peer_id).await
}

async fn peer_replication(
    admin: &dyn RemoteP2pAdmin,
    peer_id: &str,
) -> Result<PeerReplication, ReplicationError> {
    Ok(peer_replications(admin, Some(peer_id))
        .await?
        .into_iter()
        .next()
        .unwrap_or_else(|| PeerReplication {
            peer_id: peer_id.to_owned(),
            ..Default::default()
        }))
}
