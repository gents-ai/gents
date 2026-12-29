use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use gents_protocol::document_query::{
    fields::{network_authorization_revision, peer_pairing_applied, peer_pairing_desired},
    Query, QuerySet, Selection,
};
use gents_protocol::enrollment::{authorization_lease_is_fresh_at, AuthorizationLease};
use gents_protocol::graphql::graphql_rows_from_response;
use gents_protocol::operations::p2p::{
    pairing_connected, pairing_replicating, pairing_subscribed, ApplicationPairing,
    ApplicationPairingError, ApplicationPairingRemoved, Pairing, PairingLease, PairingReaderTarget,
    PairingReaderTargets,
};
use gents_store::config_client::{ConfigAccess, ConfigClientError};
use serde_json::Value;

use super::{optional_string, string_list};
use crate::p2p_reconcile::overlay_binding::operator_pairing_statuses;
use crate::p2p_reconcile::{resolve_template, Delivery, TransportEndpoint};

#[derive(Debug, thiserror::Error)]
pub enum PairingReadError {
    #[error("reading the pairing observations")]
    Access(#[source] ConfigClientError),
    #[error("the pairing response omitted {0}")]
    Omitted(&'static str),
    #[error("a pairing observation is malformed")]
    Malformed(#[source] serde_json::Error),
}

struct Applied {
    node_did: Option<String>,
    peer_id: String,
    collections: BTreeSet<String>,
    replicator_addresses: BTreeSet<String>,
}

/// The desired pairings this actor can read, ordered by peer ID, each with
/// its lease at `now` and what the applied observations and `connected_peers`
/// (the runtime's live connections, as it reports them) say about it.
pub async fn list_pairings(
    access: &ConfigAccess,
    connected_peers: &[String],
    now: DateTime<Utc>,
) -> Result<Vec<Pairing>, PairingReadError> {
    let desired = Query::select(
        Selection::new()
            .field(peer_pairing_desired::PEER_ID)
            .field(peer_pairing_desired::NODE_DID)
            .field(peer_pairing_desired::ACTOR_DID)
            .field(peer_pairing_desired::COLLECTIONS)
            .field(peer_pairing_desired::REPLICATOR_ADDRESSES)
            .field(peer_pairing_desired::PROFILES)
            .field(peer_pairing_desired::TEMPLATE)
            .field(peer_pairing_desired::CREATED_AT)
            .field(peer_pairing_desired::UPDATED_AT)
            .field(peer_pairing_desired::ENROLLMENT_AUTHORIZATION_SEQUENCE)
            .field(peer_pairing_desired::ENROLLMENT_AUTHORIZATION_EXPIRES_AT),
    )
    .render();
    let desired = graphql_rows_from_response(
        &access
            .read(&desired)
            .await
            .map_err(PairingReadError::Access)?,
        "PeerPairingDesired",
    );
    let applied = Query::select(
        Selection::doc_id()
            .field(peer_pairing_applied::PEER_ID)
            .field(peer_pairing_applied::NODE_DID)
            .field(peer_pairing_applied::COLLECTIONS)
            .field(peer_pairing_applied::REPLICATOR_ADDRESSES),
    )
    .render();
    let applied = access
        .read(&applied)
        .await
        .map(|response| graphql_rows_from_response(&response, "PeerPairingApplied"))
        .unwrap_or_default();
    let peer_dids = load_remote_peer_dids(access, now).await;
    let overlays = load_active_overlays_by_peer(access).await;
    Ok(observed_pairings(
        desired,
        &canonical_applied(applied),
        &peer_dids,
        &overlays,
        connected_peers,
        now,
    ))
}

#[derive(Default)]
struct ActiveOverlaySummary {
    collections: BTreeSet<String>,
    profiles: BTreeSet<String>,
}

/// Resolves each currently authorized peer ID to its member DID from the
/// highest-sequence revision per `(network_id, member_did)` that is active and
/// fresh at `now`. Unverified `PeerRegistry` rows and revoked/expired
/// historical revisions never supply an authoritative peer DID.
async fn load_remote_peer_dids(
    access: &ConfigAccess,
    now: DateTime<Utc>,
) -> BTreeMap<String, String> {
    let revisions = Query::select(
        Selection::new()
            .field(network_authorization_revision::NETWORK_ID)
            .field(network_authorization_revision::MEMBER_PEER)
            .field(network_authorization_revision::MEMBER_DID)
            .field(network_authorization_revision::SEQUENCE)
            .field(network_authorization_revision::KIND)
            .field(network_authorization_revision::AUTHORIZATION_EXPIRES_AT),
    )
    .render();
    let Ok(response) = access.read(&revisions).await else {
        return BTreeMap::new();
    };
    active_peer_dids_from_revisions(
        graphql_rows_from_response(&response, "NetworkAuthorizationRevision"),
        now,
    )
}

fn active_peer_dids_from_revisions(
    rows: Vec<Value>,
    now: DateTime<Utc>,
) -> BTreeMap<String, String> {
    struct LatestRevision {
        sequence: i64,
        active: bool,
        conflicted: bool,
        member_peer: String,
        expires_at: String,
    }
    let mut latest_by_member = BTreeMap::<(String, String), LatestRevision>::new();
    for row in rows {
        let Some(network_id) = optional_string(&row, "network_id") else {
            continue;
        };
        let Some(member_did) = optional_string(&row, "member_did") else {
            continue;
        };
        let Some(member_peer) = optional_string(&row, "member_peer") else {
            continue;
        };
        let Some(sequence) = row.get("sequence").and_then(Value::as_i64) else {
            continue;
        };
        let active = match row.get("kind").and_then(Value::as_str) {
            Some("active") => true,
            Some("revoked") => false,
            _ => continue,
        };
        let expires_at = optional_string(&row, "authorization_expires_at").unwrap_or_default();
        let key = (network_id, member_did);
        match latest_by_member.get_mut(&key) {
            None => {
                latest_by_member.insert(
                    key,
                    LatestRevision {
                        sequence,
                        active,
                        conflicted: false,
                        member_peer,
                        expires_at,
                    },
                );
            }
            Some(current) if sequence > current.sequence => {
                *current = LatestRevision {
                    sequence,
                    active,
                    conflicted: false,
                    member_peer,
                    expires_at,
                };
            }
            Some(current) if sequence == current.sequence => {
                if !active {
                    current.active = false;
                } else if current.active
                    && (current.member_peer != member_peer || current.expires_at != expires_at)
                {
                    current.conflicted = true;
                }
            }
            Some(_) => {}
        }
    }
    let mut resolved = BTreeMap::<String, Option<String>>::new();
    for ((_, member_did), latest) in latest_by_member {
        if latest.active
            && !latest.conflicted
            && authorization_lease_is_fresh_at(&latest.expires_at, now)
        {
            match resolved.get_mut(&latest.member_peer) {
                None => {
                    resolved.insert(latest.member_peer, Some(member_did));
                }
                Some(Some(existing)) if *existing == member_did => {}
                Some(slot) => {
                    *slot = None;
                }
            }
        }
    }
    resolved
        .into_iter()
        .filter_map(|(peer_id, member_did)| member_did.map(|did| (peer_id, did)))
        .collect()
}

async fn load_active_overlays_by_peer(
    access: &ConfigAccess,
) -> BTreeMap<String, ActiveOverlaySummary> {
    let mut by_peer = BTreeMap::<String, ActiveOverlaySummary>::new();
    let Ok(rows) = operator_pairing_statuses(access).await else {
        return by_peer;
    };
    for row in rows {
        if row.get("status").and_then(Value::as_str) != Some("active") {
            continue;
        }
        let Some(peer_id) = optional_string(&row, "peer_id") else {
            continue;
        };
        let entry = by_peer.entry(peer_id).or_default();
        for collection in string_list(&row, "collections") {
            entry.collections.insert(collection);
        }
        if let Some(template) = optional_string(&row, "template") {
            entry.profiles.insert(template);
        }
    }
    by_peer
}

fn canonical_applied(rows: Vec<Value>) -> Vec<Applied> {
    let mut rows: Vec<(String, Applied)> = rows
        .into_iter()
        .filter_map(|row| {
            Some((
                row.get("_docID")?.as_str()?.to_owned(),
                Applied {
                    peer_id: optional_string(&row, "peer_id")?,
                    node_did: row
                        .get("node_did")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    collections: string_list(&row, "collections").into_iter().collect(),
                    replicator_addresses: string_list(&row, "replicator_addresses")
                        .into_iter()
                        .collect(),
                },
            ))
        })
        .collect();
    rows.sort_by(|left, right| left.0.cmp(&right.0));
    let mut canonical = BTreeMap::new();
    for (_, row) in rows {
        canonical
            .entry((row.node_did.clone(), row.peer_id.clone()))
            .or_insert(row);
    }
    canonical.into_values().collect()
}

fn observed_pairings(
    rows: Vec<Value>,
    applied: &[Applied],
    peer_dids: &BTreeMap<String, String>,
    overlays: &BTreeMap<String, ActiveOverlaySummary>,
    connected_peers: &[String],
    now: DateTime<Utc>,
) -> Vec<Pairing> {
    let applied: BTreeMap<_, _> = applied
        .iter()
        .map(|row| ((row.node_did.as_deref(), row.peer_id.as_str()), row))
        .collect();
    let connected: BTreeSet<String> = connected_peers
        .iter()
        .flat_map(|peer| connected_peer_ids(peer))
        .collect();
    let mut pairings: Vec<Pairing> = rows
        .into_iter()
        .filter_map(|row| {
            let peer_id = optional_string(&row, "peer_id")?;
            let actor_did = optional_string(&row, "actor_did");
            let collections = string_list(&row, "collections");
            let replicator_addresses = string_list(&row, "replicator_addresses");
            let transport_peer_ids: Vec<String> = replicator_addresses
                .iter()
                .filter_map(|address| TransportEndpoint::parse(address.clone()).ok())
                .map(|endpoint| endpoint.peer_id().to_string())
                .collect();
            let template = optional_string(&row, "template");
            let observed = applied.get(&(actor_did.as_deref(), peer_id.as_str()));
            let replicating = pairing_replicating(
                !replicator_addresses.is_empty(),
                replicator_addresses.iter().all(|address| {
                    observed.is_some_and(|row| row.replicator_addresses.contains(address))
                }),
            );
            let subscribed = pairing_subscribed(
                template
                    .as_deref()
                    .and_then(resolve_template)
                    .is_some_and(|template| template.delivery == Delivery::Push),
                replicating,
                !collections.is_empty(),
                collections.iter().all(|collection| {
                    observed.is_some_and(|row| row.collections.contains(collection))
                }),
            );
            let is_connected = pairing_connected(
                !transport_peer_ids.is_empty(),
                transport_peer_ids
                    .iter()
                    .any(|peer_id| connected.contains(peer_id)),
                connected.contains(&peer_id),
            );
            let enrollment_authorization_expires_at =
                optional_string(&row, "enrollment_authorization_expires_at");
            let authorization_lease =
                enrollment_authorization_expires_at
                    .as_deref()
                    .map(|expires_at| {
                        let lease = AuthorizationLease::at(expires_at, now);
                        PairingLease {
                            state: lease.state,
                            remaining_days: lease.remaining_days(),
                        }
                    });
            let peer_did = peer_dids.get(&peer_id).cloned().or_else(|| {
                transport_peer_ids
                    .iter()
                    .find_map(|id| peer_dids.get(id).cloned())
            });
            let (overlay_collections, overlay_profiles) = overlays
                .get(&peer_id)
                .map(|summary| {
                    (
                        summary.collections.iter().cloned().collect(),
                        summary.profiles.iter().cloned().collect(),
                    )
                })
                .unwrap_or_default();
            Some(Pairing {
                peer_id,
                transport_peer_ids,
                peer_did,
                node_did: optional_string(&row, "node_did"),
                actor_did,
                collections,
                replicator_addresses,
                profiles: string_list(&row, "profiles"),
                overlay_collections,
                overlay_profiles,
                template,
                created_at: optional_string(&row, "created_at"),
                updated_at: optional_string(&row, "updated_at"),
                enrollment_authorization_sequence: row
                    .get("enrollment_authorization_sequence")
                    .and_then(Value::as_i64),
                enrollment_authorization_expires_at,
                authorization_lease,
                connected: is_connected,
                subscribed,
                replicating,
            })
        })
        .collect();
    pairings.sort_by(|left, right| left.peer_id.cmp(&right.peer_id));
    pairings
}

fn connected_peer_ids(peer: &str) -> Vec<String> {
    let peer = peer.trim();
    if peer.is_empty() {
        return Vec::new();
    }
    let mut ids = vec![peer.to_owned()];
    let parsed = defra_node::defra_pinc::parse_public_peer_addr(peer)
        .ok()
        .map(|(peer_id, _)| peer_id.to_string());
    if let Some(id) = parsed.filter(|id| id != peer) {
        ids.push(id);
    }
    ids
}

/// The pairing observations this actor can read, as the documents a reader
/// grant names.
pub async fn pairing_reader_targets(
    access: &ConfigAccess,
) -> Result<PairingReaderTargets, PairingReadError> {
    let desired = Query::select(
        Selection::doc_id()
            .field(peer_pairing_desired::PEER_ID)
            .field(peer_pairing_desired::NODE_DID)
            .field(peer_pairing_desired::ACTOR_DID),
    );
    let applied = Query::select(
        Selection::doc_id()
            .field(peer_pairing_applied::PEER_ID)
            .field(peer_pairing_applied::NODE_DID),
    );
    let response = access
        .read(&QuerySet::new().plain(&desired).plain(&applied).render())
        .await
        .map_err(PairingReadError::Access)?;
    let targets = |collection: &'static str| -> Result<Vec<PairingReaderTarget>, PairingReadError> {
        response
            .pointer(&format!("/data/{collection}"))
            .and_then(Value::as_array)
            .ok_or(PairingReadError::Omitted(collection))?
            .iter()
            .cloned()
            .map(|row| serde_json::from_value(row).map_err(PairingReadError::Malformed))
            .collect()
    };
    Ok(PairingReaderTargets {
        desired: targets("PeerPairingDesired")?,
        applied: targets("PeerPairingApplied")?,
    })
}

fn application_passthrough(error: impl Into<anyhow::Error>) -> ApplicationPairingError {
    ApplicationPairingError::Passthrough(gents_protocol::error_chain::PassedThrough::new(Into::<
        anyhow::Error,
    >::into(
        error
    )))
}

pub async fn list_application_pairings(
    access: &ConfigAccess,
) -> Result<Vec<ApplicationPairing>, ApplicationPairingError> {
    operator_pairing_statuses(access)
        .await
        .map_err(application_passthrough)?
        .into_iter()
        .map(|row| serde_json::from_value(row).map_err(ApplicationPairingError::Malformed))
        .collect()
}

pub async fn remove_application_pairing(
    access: &ConfigAccess,
    peer_id: &str,
) -> Result<ApplicationPairingRemoved, ApplicationPairingError> {
    let removed = access
        .remove_application_pairing(peer_id)
        .await
        .map_err(application_passthrough)?;
    Ok(ApplicationPairingRemoved {
        peer_id: peer_id.to_owned(),
        removed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn observed_pairings_resolves_remote_peer_did_and_active_overlays() {
        let now = Utc::now();
        let rows = vec![json!({
            "peer_id": "remote-peer-id",
            "node_did": "did:key:local-owner",
            "actor_did": "did:key:local-owner",
            "collections": ["PeerRegistry"],
            "replicator_addresses": [],
            "profiles": ["discovery"],
            "template": "client",
        })];
        let peer_dids = BTreeMap::from([(
            "remote-peer-id".to_string(),
            "did:key:remote-member".to_string(),
        )]);
        let overlays = BTreeMap::from([(
            "remote-peer-id".to_string(),
            ActiveOverlaySummary {
                collections: BTreeSet::from(["Notes".to_string()]),
                profiles: BTreeSet::from(["app_collections".to_string()]),
            },
        )]);
        let pairings = observed_pairings(rows, &[], &peer_dids, &overlays, &[], now);
        assert_eq!(pairings.len(), 1);
        assert_eq!(pairings[0].node_did.as_deref(), Some("did:key:local-owner"));
        assert_eq!(
            pairings[0].peer_did.as_deref(),
            Some("did:key:remote-member")
        );
        assert_eq!(pairings[0].overlay_collections, vec!["Notes".to_string()]);
        assert_eq!(
            pairings[0].overlay_profiles,
            vec!["app_collections".to_string()]
        );
    }

    #[test]
    fn active_peer_dids_ignores_revoked_and_expired_revisions() {
        let now = DateTime::parse_from_rfc3339("2026-05-20T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let rows = vec![
            // Member A: sequence 1 active, sequence 2 revoked -> must NOT resolve.
            json!({
                "network_id": "net-1",
                "member_did": "did:key:member-a",
                "member_peer": "peer-a-old",
                "sequence": 1,
                "kind": "active",
                "authorization_expires_at": "2026-05-20T13:00:00Z",
            }),
            json!({
                "network_id": "net-1",
                "member_did": "did:key:member-a",
                "member_peer": "peer-a-old",
                "sequence": 2,
                "kind": "revoked",
                "authorization_expires_at": "2026-05-20T13:00:00Z",
            }),
            // Member B: sequence 1 active but expired -> must NOT resolve.
            json!({
                "network_id": "net-1",
                "member_did": "did:key:member-b",
                "member_peer": "peer-b-expired",
                "sequence": 1,
                "kind": "active",
                "authorization_expires_at": "2026-05-20T11:59:00Z",
            }),
            // Member C: sequence 1 old peer, sequence 2 rotated peer active & fresh -> only seq 2 resolves.
            json!({
                "network_id": "net-1",
                "member_did": "did:key:member-c",
                "member_peer": "peer-c-old",
                "sequence": 1,
                "kind": "active",
                "authorization_expires_at": "2026-05-20T13:00:00Z",
            }),
            json!({
                "network_id": "net-1",
                "member_did": "did:key:member-c",
                "member_peer": "peer-c-current",
                "sequence": 2,
                "kind": "active",
                "authorization_expires_at": "2026-05-20T13:00:00Z",
            }),
        ];
        let resolved = active_peer_dids_from_revisions(rows, now);
        assert_eq!(
            resolved,
            BTreeMap::from([("peer-c-current".to_string(), "did:key:member-c".to_string())])
        );
    }

    #[test]
    fn active_peer_dids_fails_closed_on_equal_sequence_and_competing_member_conflicts() {
        let now = DateTime::parse_from_rfc3339("2026-05-20T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let rows = vec![
            // Equal-sequence conflicting active revisions for same member -> must fail closed.
            json!({
                "network_id": "net-1",
                "member_did": "did:key:member-conflict",
                "member_peer": "peer-conflict-1",
                "sequence": 2,
                "kind": "active",
                "authorization_expires_at": "2026-05-20T13:00:00Z",
            }),
            json!({
                "network_id": "net-1",
                "member_did": "did:key:member-conflict",
                "member_peer": "peer-conflict-2",
                "sequence": 2,
                "kind": "active",
                "authorization_expires_at": "2026-05-20T13:00:00Z",
            }),
            // Two distinct members claiming the same active transport peer -> must fail closed.
            json!({
                "network_id": "net-1",
                "member_did": "did:key:member-one",
                "member_peer": "peer-shared",
                "sequence": 1,
                "kind": "active",
                "authorization_expires_at": "2026-05-20T13:00:00Z",
            }),
            json!({
                "network_id": "net-1",
                "member_did": "did:key:member-two",
                "member_peer": "peer-shared",
                "sequence": 1,
                "kind": "active",
                "authorization_expires_at": "2026-05-20T13:00:00Z",
            }),
            // Unambiguous healthy peer still resolves.
            json!({
                "network_id": "net-1",
                "member_did": "did:key:member-clean",
                "member_peer": "peer-clean",
                "sequence": 1,
                "kind": "active",
                "authorization_expires_at": "2026-05-20T13:00:00Z",
            }),
        ];
        let resolved = active_peer_dids_from_revisions(rows, now);
        assert_eq!(
            resolved,
            BTreeMap::from([("peer-clean".to_string(), "did:key:member-clean".to_string())])
        );
    }
}
