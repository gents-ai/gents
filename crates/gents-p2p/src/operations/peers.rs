//! The enrolled peers and their transport state, as every client lists them.

use chrono::{DateTime, Utc};
use defra_node::defra_pinc::parse_public_peer_addr;
use gents_protocol::enrollment::{
    authorization_lease_is_fresh_at, AuthorizationLease, AuthorizationRevisionRecord,
    EnrollmentRequestRecord,
};
use gents_protocol::operations::p2p::{
    pairing_replicating, EnrolledMember, EnrollmentMembers, NetworkPeer, Pairing, PairingLease,
};

use super::replication::PeerReplication;
use crate::p2p_reconcile::peer_admission::transport_entry_names_peer;
use crate::p2p_reconcile::{EnrollmentProjection, RemoteP2pAdmin, RemoteP2pAdminResult};

/// The transport peer ID `admin`'s node answers as, `None` while it reports no
/// address.
pub async fn own_peer_id(admin: &dyn RemoteP2pAdmin) -> RemoteP2pAdminResult<Option<String>> {
    Ok(admin
        .peer_info()
        .await?
        .iter()
        .find_map(|address| parse_public_peer_addr(address).ok())
        .map(|(peer_id, _)| peer_id.to_string()))
}

fn member(
    request: &EnrollmentRequestRecord,
    revision: &AuthorizationRevisionRecord,
    admitted: bool,
) -> EnrolledMember {
    EnrolledMember {
        request_id: request.request_id.clone(),
        network_id: request.network_id.clone(),
        candidate_did: request.candidate_did.clone(),
        candidate_peer: request.candidate_peer.clone(),
        candidate_name: request.candidate_name.clone(),
        candidate_listen: request.candidate_listen.clone(),
        candidate_ticket: request.candidate_ticket.clone(),
        profile: request.profile.clone(),
        authorization_sequence: revision.sequence,
        authorization_expires_at: revision.authorization_expires_at.clone(),
        admitted,
    }
}

/// The approved enrollments of a projection, by whether the lease is fresh at
/// `now`. `own_peer_id` is this node's transport peer, which is never its own
/// member.
pub fn enrollment_members(
    projection: &EnrollmentProjection,
    own_peer_id: Option<&str>,
    now: DateTime<Utc>,
) -> EnrollmentMembers {
    let remote =
        |request: &EnrollmentRequestRecord| own_peer_id != Some(request.candidate_peer.as_str());
    let mut listed = EnrollmentMembers::default();
    for entry in projection
        .active
        .iter()
        .filter(|entry| remote(&entry.request))
    {
        if authorization_lease_is_fresh_at(&entry.revision.authorization_expires_at, now) {
            let admitted = entry.route_receipt_doc_id.is_some();
            listed
                .members
                .push(member(&entry.request, &entry.revision, admitted));
        } else {
            listed
                .expired
                .push(member(&entry.request, &entry.revision, false));
        }
    }
    listed.expired.extend(
        projection
            .expired
            .iter()
            .filter(|entry| remote(&entry.request))
            .map(|entry| member(&entry.request, &entry.revision, false)),
    );
    listed
}

/// The fresh approved enrollments of a projection, one per member generation.
pub fn enrolled_members(
    projection: &EnrollmentProjection,
    own_peer_id: Option<&str>,
    now: DateTime<Utc>,
) -> Vec<EnrolledMember> {
    enrollment_members(projection, own_peer_id, now).members
}

fn is_connected(connected: &[String], peer_id: &str) -> bool {
    connected
        .iter()
        .any(|entry| transport_entry_names_peer(entry, peer_id))
}

/// The members as peers of this node's network. `connected` is the
/// transport's live session list.
pub fn network_peers(members: &[EnrolledMember], connected: &[String]) -> Vec<NetworkPeer> {
    let mut peers: Vec<_> = members
        .iter()
        .map(|member| NetworkPeer {
            peer_id: member.candidate_peer.clone(),
            node_did: member.candidate_did.clone(),
            display_name: member.candidate_name.clone(),
            network_id: member.network_id.clone(),
            addresses: member
                .candidate_listen
                .iter()
                .chain([&member.candidate_ticket])
                .cloned()
                .collect(),
            online: is_connected(connected, &member.candidate_peer),
            admitted: member.admitted,
        })
        .collect();
    peers.sort_by(|left, right| left.peer_id.cmp(&right.peer_id));
    peers
}

/// The members, expired ones included, as pairings: each one's lease at `now`,
/// its transport session and the application collections the live replicator
/// toward it carries.
pub fn pairings(
    enrollment: &EnrollmentMembers,
    connected: &[String],
    replications: &[PeerReplication],
    now: DateTime<Utc>,
) -> Vec<Pairing> {
    let mut pairings: Vec<_> = enrollment
        .members
        .iter()
        .chain(&enrollment.expired)
        .map(|member| {
            let collections = replications
                .iter()
                .find(|replication| replication.peer_id == member.candidate_peer)
                .map(|replication| replication.collections.clone())
                .unwrap_or_default();
            let lease = AuthorizationLease::at(&member.authorization_expires_at, now);
            let admitted = member.admitted
                && authorization_lease_is_fresh_at(&member.authorization_expires_at, now);
            Pairing {
                peer_id: member.candidate_peer.clone(),
                peer_did: member.candidate_did.clone(),
                network_id: member.network_id.clone(),
                profile: member.profile.clone(),
                replicating: pairing_replicating(admitted, !collections.is_empty()),
                collections,
                authorization_sequence: member.authorization_sequence,
                authorization_expires_at: member.authorization_expires_at.clone(),
                authorization_lease: PairingLease {
                    state: lease.state,
                    remaining_days: lease.remaining_days(),
                },
                admitted,
                connected: is_connected(connected, &member.candidate_peer),
            }
        })
        .collect();
    pairings.sort_by(|left, right| left.peer_id.cmp(&right.peer_id));
    pairings
}

#[cfg(test)]
mod tests {
    #[test]
    fn pairing_answers_match_lean() {
        gents_lean_vocab::families::peer_operations_pairing_replicating::replay(|input| {
            gents_protocol::operations::p2p::pairing_replicating(
                input.admitted,
                input.carries_collections,
            )
        });
    }
}
