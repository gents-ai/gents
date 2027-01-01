use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use defra_node::defra_pinc::parse_public_peer_addr;
use gents_protocol::peer_schema::is_managed_collection;
use rapidhash::RapidHashMap;

use super::super::diff::owned;
use super::super::templates::{live_filter_predicate, PairingFilters};
use super::super::{
    DiffOp, HeldPeerReplicator, PairingActual, PairingDesired, RemoteP2pAdmin, RemoteP2pAdminError,
    RemoteReplicator, TransportEndpoint,
};

/// Remove every live replicator at an endpoint owned by a route being deleted.
/// Caller has already established ownership, so stale-route drift must not
/// protect these replicators.
pub async fn teardown_owned_replicators_at_endpoint(
    admin: &dyn RemoteP2pAdmin,
    address: &str,
) -> Result<usize> {
    let endpoint = TransportEndpoint::parse(address.to_string())?;
    let matches_endpoint = |replicator: &RemoteReplicator| {
        replicator.address.as_deref().is_some_and(|candidate| {
            candidate == address
                || TransportEndpoint::parse(candidate.to_string())
                    .is_ok_and(|candidate| candidate.peer_id() == endpoint.peer_id())
        }) || replicator.id.as_deref() == Some(endpoint.peer_id())
    };

    let replicators = admin
        .list_replicators()
        .await
        .context("list replicators for owned route teardown")?;
    let mut removed = 0;
    for replicator in replicators
        .iter()
        .filter(|replicator| matches_endpoint(replicator))
    {
        let id = replicator.id.as_deref().unwrap_or(endpoint.peer_id());
        match admin.delete_replicator(id, &replicator.collections).await {
            Ok(()) | Err(RemoteP2pAdminError::RemoteNotFound(_)) => removed += 1,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("teardown owned client replicator {id}"));
            }
        }
    }

    let remaining = admin
        .list_replicators()
        .await
        .context("verify owned route teardown")?;
    if remaining.iter().any(matches_endpoint) {
        anyhow::bail!(
            "owned client replicator at transport endpoint {} survived teardown",
            endpoint.peer_id()
        );
    }
    Ok(removed)
}

pub(super) struct ActualSnapshot {
    pub(super) state: PairingActual,
    pub(super) replicator_ids_by_addr: BTreeMap<String, String>,
    pub(super) replicator_collections_by_addr: BTreeMap<String, Vec<String>>,
}

pub(super) async fn read_actual(
    admin: &dyn RemoteP2pAdmin,
    applied_addresses: &BTreeSet<String>,
) -> Result<ActualSnapshot> {
    let mut resolved_names = RapidHashMap::default();
    read_actual_with_cached(admin, applied_addresses, &mut None, &mut resolved_names).await
}

pub(super) async fn read_actual_with_cached(
    admin: &dyn RemoteP2pAdmin,
    applied_addresses: &BTreeSet<String>,
    cached_replicators: &mut Option<Vec<RemoteReplicator>>,
    resolved_names: &mut RapidHashMap<String, Option<String>>,
) -> Result<ActualSnapshot> {
    let remote_replicators = match cached_replicators.as_ref() {
        Some(replicators) => replicators.clone(),
        None => {
            let fetched = admin
                .list_replicators()
                .await
                .context("list remote P2P replicators")?;
            *cached_replicators = Some(fetched.clone());
            fetched
        }
    };
    let mut replicator_addresses = BTreeSet::new();
    let mut replicator_ids_by_addr: BTreeMap<String, String> = BTreeMap::new();
    let mut replicator_collections_by_addr: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut replicator_filters_by_addr: BTreeMap<String, defra_p2p_adapter::ReplicationFilters> =
        BTreeMap::new();
    let mut replicator_filters_unobserved = BTreeSet::new();
    let mut replicator_observed_addresses_by_addr: BTreeMap<String, BTreeSet<String>> =
        BTreeMap::new();
    for replicator in remote_replicators {
        let observed_address = replicator.address.clone();
        let address = canonical_replicator_address(&replicator, applied_addresses);
        let Some(address) = address else {
            tracing::warn!(
                target: "gents::runtime::agent::p2p_reconcile::engine",
                "remote replicator has neither a peer id nor an address; ignoring it"
            );
            continue;
        };
        replicator_addresses.insert(address.clone());
        if let Some(observed_address) = observed_address {
            replicator_observed_addresses_by_addr
                .entry(address.clone())
                .or_default()
                .insert(observed_address);
        }
        if let Some(id) = replicator.id {
            replicator_ids_by_addr
                .entry(address.clone())
                .and_modify(|existing| {
                    if id.as_str() < existing.as_str() {
                        existing.clone_from(&id);
                    }
                })
                .or_insert(id);
        }
        replicator_collections_by_addr
            .entry(address.clone())
            .or_default()
            .extend(replicator.collections);
        let Some(filters) = replicator.filters else {
            replicator_filters_unobserved.insert(address);
            continue;
        };
        let mut named_filters = defra_p2p_adapter::ReplicationFilters::new();
        for (collection_id, filter) in filters {
            let collection = resolve_cached_collection_name(
                admin,
                resolved_names,
                &collection_id,
                "resolve replicator filter collection",
            )
            .await?
            .unwrap_or(collection_id);
            named_filters.insert(collection, filter);
        }
        replicator_filters_by_addr
            .entry(address)
            .or_default()
            .extend(named_filters);
    }

    let mut replicator_collections = BTreeMap::new();
    for (address, ids) in &replicator_collections_by_addr {
        let mut names = BTreeSet::new();
        for id in ids {
            match resolve_cached_collection_name(
                admin,
                resolved_names,
                id,
                "resolve replicator collection name for id",
            )
            .await?
            {
                Some(name) => {
                    names.insert(name);
                }
                None => {
                    tracing::debug!(
                        target: "gents::runtime::agent::p2p_reconcile::engine",
                        collection = %id,
                        address = %address,
                        "replicator collection token has no local name; keeping it raw"
                    );
                    names.insert(id.clone());
                }
            }
        }
        replicator_collections.insert(address.clone(), names);
    }

    Ok(ActualSnapshot {
        state: PairingActual {
            replicator_addresses,
            replicator_collections,
            replicator_filters: replicator_filters_by_addr,
            replicator_filters_unobserved,
            replicator_observed_addresses: replicator_observed_addresses_by_addr,
        },
        replicator_ids_by_addr,
        replicator_collections_by_addr,
    })
}

async fn resolve_cached_collection_name(
    admin: &dyn RemoteP2pAdmin,
    cache: &mut RapidHashMap<String, Option<String>>,
    token: &str,
    context_label: &str,
) -> Result<Option<String>> {
    if let Some(cached) = cache.get(token) {
        return Ok(cached.clone());
    }
    let resolved = admin
        .resolve_collection_name(token)
        .await
        .with_context(|| format!("{context_label} {token}"))?;
    cache.insert(token.to_owned(), resolved.clone());
    Ok(resolved)
}

pub(super) fn canonical_replicator_address(
    replicator: &RemoteReplicator,
    applied_addresses: &BTreeSet<String>,
) -> Option<String> {
    if let Some(id) = replicator.id.as_deref() {
        let mut matches = applied_addresses.iter().filter(|address| {
            parse_public_peer_addr(address)
                .map(|(peer_id, _)| peer_id.as_str() == id)
                .unwrap_or(false)
        });
        let only_match = matches.next();
        if only_match.is_some() && matches.next().is_none() {
            return only_match.cloned();
        }
    }
    replicator.address.clone().or_else(|| replicator.id.clone())
}

/// Applies one operation to the held peer's replicator. `actual` is read under
/// the hold, so the write keeps what the replicator carries now.
///
/// Decision: a teardown bars the peer, which removes every replicator toward
/// it with its retry markers in one transport step, and admits it again: the
/// peer's revocation is delivered to it over the same transport, and it
/// enrolls again by dialing in. An install admits the peer first, so a bar
/// left by a teardown that failed before its admit does not outlive the
/// enrollment that replaces it.
pub(super) async fn apply_op(
    admin: &dyn RemoteP2pAdmin,
    held: &HeldPeerReplicator,
    op: &DiffOp,
    desired: &PairingDesired,
    actual: &ActualSnapshot,
) -> Result<()> {
    match op {
        DiffOp::InstallReplicator(address) => {
            admin
                .allow_peer(held.peer_id())
                .await
                .with_context(|| format!("admit peer of P2P replicator {address}"))?;
            let addresses = vec![address.clone()];
            let (collections, filters) = installed_with_unowned(admin, address, desired, actual)
                .await
                .with_context(|| format!("read unowned collections at {address}"))?;
            admin
                .add_replicator(&addresses, &collections, &filters)
                .await
                .with_context(|| format!("install P2P replicator {address}"))
        }
        DiffOp::WithdrawReplicator(address) => {
            let parsed_peer_id = parse_public_peer_addr(address)
                .ok()
                .map(|(peer_id, _)| peer_id.to_string());
            let id = actual
                .replicator_ids_by_addr
                .get(address)
                .or(parsed_peer_id.as_ref())
                .map(String::as_str)
                .unwrap_or(address.as_str());
            let live = actual
                .replicator_collections_by_addr
                .get(address)
                .cloned()
                .unwrap_or_default();
            // An empty collection list removes the whole replicator, so a
            // route carrying nothing owned is left as it is.
            let owned = owned_tokens(admin, live, desired).await?;
            if owned.is_empty() {
                return Ok(());
            }
            match admin.delete_replicator(id, &owned).await {
                Ok(()) | Err(RemoteP2pAdminError::RemoteNotFound(_)) => Ok(()),
                Err(error) => {
                    Err(error).with_context(|| format!("withdraw P2P replicator {address}"))
                }
            }
        }
        DiffOp::TeardownReplicator(address) => {
            admin
                .deny_peer(held.peer_id())
                .await
                .with_context(|| format!("teardown P2P replicator {address}"))?;
            admin
                .allow_peer(held.peer_id())
                .await
                .with_context(|| format!("admit peer after teardown of {address}"))
        }
    }
}

fn same_peer(left: &str, right: &str) -> bool {
    left == right
        || matches!(
            (parse_public_peer_addr(left), parse_public_peer_addr(right)),
            (Ok((left, _)), Ok((right, _))) if left == right
        )
}

/// External premise: the transport holds one replicator per peer and adding
/// one sets its collections and filters to exactly the ones given, so an
/// install names the peer's unowned collections again to keep them. A
/// collection that no longer resolves locally cannot replicate and is left out.
async fn installed_with_unowned(
    admin: &dyn RemoteP2pAdmin,
    address: &str,
    desired: &PairingDesired,
    actual: &ActualSnapshot,
) -> Result<(Vec<String>, PairingFilters)> {
    let mut collections = BTreeSet::new();
    let mut filters = PairingFilters::new();
    for (route, carried) in &actual.state.replicator_collections {
        if !same_peer(route, address) {
            continue;
        }
        for collection in carried {
            if owned(&is_managed_collection, desired, collection)
                || admin.resolve_collection_id(collection).await?.is_none()
            {
                continue;
            }
            collections.insert(collection.clone());
            let filter = actual
                .state
                .replicator_filters
                .get(route)
                .and_then(|filters| filters.get(collection))
                .and_then(live_filter_predicate);
            if let Some(filter) = filter {
                filters.insert(collection.clone(), filter);
            }
        }
    }
    collections.extend(desired.replicator_collections.iter().cloned());
    filters.extend(desired.replicator_filter.clone());
    Ok((collections.into_iter().collect(), filters))
}

async fn owned_tokens(
    admin: &dyn RemoteP2pAdmin,
    tokens: Vec<String>,
    desired: &PairingDesired,
) -> Result<Vec<String>> {
    let mut kept = Vec::new();
    for token in tokens {
        let name = admin
            .resolve_collection_name(&token)
            .await
            .with_context(|| format!("resolve replicator collection name for id {token}"))?
            .unwrap_or_else(|| token.clone());
        if owned(&is_managed_collection, desired, &name) {
            kept.push(token);
        }
    }
    Ok(kept)
}
