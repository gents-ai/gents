//! Transport admission of enrolled peers. Lean owner: `PeerAdmission`.

use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::Utc;
use defra_node::defra_pinc::parse_public_peer_addr;
use defra_node::Node as EmbeddedNode;
use gents_protocol::enrollment::EnrollmentAuthorizationFence;
use gents_store::identity::NodeIdentity;
use nuclei::sync::CancellationToken;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde::{Deserialize, Serialize};

use super::enrollment_reconcile::EnrollmentAuthorityHandle;
use super::enrollment_store::{ActiveEnrollment, EnrollmentProjection, GraphqlEnrollmentStore};
use super::intervals::P2pIntervals;
use super::{EmbeddedRemoteP2pAdmin, RemoteP2pAdmin, RemoteP2pAdminError};

/// Lean `PeerAdmission.Standing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Member,
    Closed,
    Unreadable,
    Unnamed,
}

/// Lean `PeerAdmission.Admission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Admission {
    Absent,
    Current,
    Superseded,
}

/// Lean `PeerAdmission.Session`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Session {
    Reached,
    Absent,
    Unobserved,
}

/// Lean `PeerAdmission.Action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Admit,
    Dial,
    Teardown,
    Unbar,
    Rest,
}

#[derive(Debug, thiserror::Error)]
pub enum PeerAdmissionError {
    #[error("{step}: {source}")]
    Transport {
        step: &'static str,
        #[source]
        source: RemoteP2pAdminError,
    },
    #[error("the enrollment authority changed while peer {peer_id} was read")]
    AuthorityMoved { peer_id: String },
    #[error("peer {peer_id} has no enrollment to admit it for")]
    NotAMember { peer_id: String },
    #[error("record the route receipt: {0}")]
    Receipt(#[source] Box<dyn std::error::Error + Send + Sync>),
}

fn transport(step: &'static str) -> impl FnOnce(RemoteP2pAdminError) -> PeerAdmissionError {
    move |source| PeerAdmissionError::Transport { step, source }
}

/// Lean `PeerAdmission.closes`.
fn closes(standing: Standing, admission: Admission, replicating: bool, receipted: bool) -> bool {
    match standing {
        Standing::Member => {
            admission == Admission::Superseded
                || (admission == Admission::Absent && replicating && !receipted)
        }
        Standing::Closed | Standing::Unreadable => admission != Admission::Absent || replicating,
        Standing::Unnamed => admission != Admission::Absent,
    }
}

/// Lean `PeerAdmission.decide`.
pub fn decide(
    standing: Standing,
    admission: Admission,
    barred: bool,
    session: Session,
    replicating: bool,
    receipted: bool,
) -> Action {
    if closes(standing, admission, replicating, receipted) {
        return Action::Teardown;
    }
    match standing {
        Standing::Member if session == Session::Absent => Action::Dial,
        Standing::Member if admission == Admission::Current && !barred => Action::Rest,
        Standing::Member => Action::Admit,
        Standing::Closed | Standing::Unreadable | Standing::Unnamed if barred => Action::Unbar,
        Standing::Closed | Standing::Unreadable | Standing::Unnamed => Action::Rest,
    }
}

/// Lean `PeerAdmission.recordsReceipt`.
pub fn records_receipt(
    standing: Standing,
    admission: Admission,
    session: Session,
    receipted: bool,
) -> bool {
    standing == Standing::Member
        && admission == Admission::Current
        && session == Session::Reached
        && !receipted
}

/// Every transport peer the authority names an enrollment for: fresh, lapsed,
/// revoked or denied.
pub fn named_peers(projection: &EnrollmentProjection) -> BTreeSet<String> {
    let active = projection.active.iter().map(|entry| &entry.request);
    let expired = projection.expired.iter().map(|entry| &entry.request);
    let revoked = projection.revoked.iter().map(|entry| &entry.request);
    let denied = projection.denied.iter().map(|entry| &entry.request);
    active
        .chain(expired)
        .chain(revoked)
        .chain(denied)
        .map(|request| request.candidate_peer.clone())
        .collect()
}

/// Whether a transport address or peer ID is exactly `peer_id`'s.
pub fn transport_entry_names_peer(entry: &str, peer_id: &str) -> bool {
    parse_public_peer_addr(entry)
        .map(|(parsed, _)| parsed.as_str() == peer_id)
        .unwrap_or(entry == peer_id)
}

/// One member's unbroken run of authorizations, named by the sequence it
/// began at (Lean `PeerAdmission.Admission`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Generation {
    network_id: String,
    member_did: String,
    since: u64,
}

impl Generation {
    fn of(active: &ActiveEnrollment) -> Self {
        Self {
            network_id: active.request.network_id.clone(),
            member_did: active.request.candidate_did.clone(),
            since: active.consent_since,
        }
    }
}

/// This process's memory of its own admissions: the generation each peer was
/// admitted for, the peers it barred and has not admitted again, and this
/// node's own transport peers.
#[derive(Debug, Default)]
pub(crate) struct Admissions {
    admitted: RapidHashMap<String, Generation>,
    barred: RapidHashSet<String>,
    own: Option<BTreeSet<String>>,
}

impl Admissions {
    #[cfg(test)]
    pub(crate) fn admitted_since(&self, peer_id: &str) -> Option<u64> {
        self.admitted
            .get(peer_id)
            .map(|generation| generation.since)
    }

    #[cfg(test)]
    pub(crate) fn is_barred(&self, peer_id: &str) -> bool {
        self.barred.contains(peer_id)
    }
}

struct Member {
    fence: EnrollmentAuthorizationFence,
    active: ActiveEnrollment,
}

struct Pass<'a> {
    admin: &'a dyn RemoteP2pAdmin,
    enrollment: &'a EnrollmentAuthorityHandle,
    receipts: Option<&'a GraphqlEnrollmentStore>,
    connected: Option<Vec<String>>,
}

impl Pass<'_> {
    async fn standing(
        &self,
        peer_id: &str,
    ) -> Result<(Standing, Option<Member>), PeerAdmissionError> {
        let fence = self.enrollment.fresh_peer_authorization(peer_id).await;
        let Ok(projection) = self.enrollment.current() else {
            return Ok((Standing::Unreadable, None));
        };
        if projection.no_local_authority {
            return Ok((Standing::Unnamed, None));
        }
        let fence = match fence {
            Ok(fence) => fence,
            Err(error) => {
                tracing::warn!(peer_id, error = %format!("{error:#}"), "enrollment authority is unreadable; the peer fails closed");
                return Ok((Standing::Unreadable, None));
            }
        };
        let Some(fence) = fence else {
            let standing = if named_peers(&projection).contains(peer_id) {
                Standing::Closed
            } else {
                Standing::Unnamed
            };
            return Ok((standing, None));
        };
        let active = projection
            .active
            .iter()
            .find(|active| {
                active.request.candidate_peer == peer_id
                    && active.request.request_digest == fence.request_digest
                    && active.revision.sequence == fence.authorization_sequence
            })
            .cloned()
            .ok_or_else(|| PeerAdmissionError::AuthorityMoved {
                peer_id: peer_id.to_owned(),
            })?;
        Ok((Standing::Member, Some(Member { fence, active })))
    }

    /// An unread replicator list counts as a replicator: the teardown it may
    /// cause removes nothing that is not there.
    async fn replicating(&self, peer_id: &str) -> bool {
        match self.admin.list_replicators().await {
            Ok(replicators) => replicators.iter().any(|replicator| {
                crate::operations::replication::replicator_peer(replicator).as_deref()
                    == Some(peer_id)
            }),
            Err(error) => {
                tracing::warn!(peer_id, error = %error, "replicators are unreadable; the peer is treated as replicated toward");
                true
            }
        }
    }

    fn session(&self, peer_id: &str) -> Session {
        match &self.connected {
            None => Session::Unobserved,
            Some(connected) => {
                if connected
                    .iter()
                    .any(|entry| transport_entry_names_peer(entry, peer_id))
                {
                    Session::Reached
                } else {
                    Session::Absent
                }
            }
        }
    }

    async fn admit<'m>(
        &self,
        peer_id: &str,
        member: Option<&'m Member>,
        memory: &mut Admissions,
    ) -> Result<&'m Member, PeerAdmissionError> {
        let member = member.ok_or_else(|| PeerAdmissionError::NotAMember {
            peer_id: peer_id.to_owned(),
        })?;
        self.admin
            .allow_peer(peer_id)
            .await
            .map_err(transport("admit peer"))?;
        memory.barred.remove(peer_id);
        memory
            .admitted
            .insert(peer_id.to_owned(), Generation::of(&member.active));
        Ok(member)
    }

    /// Lean `PeerAdmission.pass`: at most two actions, each over the state the
    /// one before it left (`PeerAdmission.applied`), then the receipt.
    async fn settle(
        &self,
        peer_id: &str,
        memory: &mut Admissions,
    ) -> Result<(), PeerAdmissionError> {
        let _held = self.admin.peer_replicators().hold(peer_id).await;
        let (standing, member) = self.standing(peer_id).await?;
        let authorization_receipted = member
            .as_ref()
            .is_some_and(|member| member.active.route_receipt_doc_id.is_some());
        let receipted = authorization_receipted
            || member
                .as_ref()
                .is_some_and(|member| member.active.consent_receipted);
        let mut admission = match (memory.admitted.get(peer_id), &member) {
            (None, _) => Admission::Absent,
            (Some(admitted), Some(member)) if *admitted != Generation::of(&member.active) => {
                Admission::Superseded
            }
            (Some(_), _) => Admission::Current,
        };
        let mut barred = memory.barred.contains(peer_id);
        let mut session = self.session(peer_id);
        let mut replicating = self.replicating(peer_id).await;
        for _ in 0..2 {
            match decide(standing, admission, barred, session, replicating, receipted) {
                Action::Rest => break,
                Action::Admit => {
                    self.admit(peer_id, member.as_ref(), memory).await?;
                    (admission, barred) = (Admission::Current, false);
                }
                Action::Dial => {
                    let admitted = self.admit(peer_id, member.as_ref(), memory).await?;
                    (admission, barred) = (Admission::Current, false);
                    self.admin
                        .connect(std::slice::from_ref(&admitted.fence.member_ticket))
                        .await
                        .map_err(transport("dial the member's signed ticket"))?;
                    session = Session::Reached;
                }
                Action::Teardown => {
                    memory.barred.insert(peer_id.to_owned());
                    self.admin
                        .deny_peer(peer_id)
                        .await
                        .map_err(transport("bar peer"))?;
                    memory.admitted.remove(peer_id);
                    self.admin
                        .allow_peer(peer_id)
                        .await
                        .map_err(transport("lift the bar on a torn-down peer"))?;
                    memory.barred.remove(peer_id);
                    (admission, barred) = (Admission::Absent, false);
                    (session, replicating) = (Session::Absent, false);
                }
                Action::Unbar => {
                    self.admin
                        .allow_peer(peer_id)
                        .await
                        .map_err(transport("lift the bar on a barred peer"))?;
                    memory.barred.remove(peer_id);
                    barred = false;
                }
            }
        }
        let (Some(member), Some(receipts)) = (member, self.receipts) else {
            return Ok(());
        };
        if records_receipt(standing, admission, session, authorization_receipted) {
            receipts
                .record_applied_route(&member.active, Utc::now())
                .await
                .map_err(|error| PeerAdmissionError::Receipt(error.into()))?;
        }
        Ok(())
    }
}

/// This node's own transport peers, remembered from the last read that
/// succeeded: they do not change while the process runs.
async fn own_peers(admin: &dyn RemoteP2pAdmin, memory: &mut Admissions) -> BTreeSet<String> {
    match admin.peer_info().await {
        Ok(addresses) => {
            let own: BTreeSet<String> = addresses
                .iter()
                .filter_map(|address| parse_public_peer_addr(address).ok())
                .map(|(peer_id, _)| peer_id.to_string())
                .collect();
            memory.own = Some(own);
        }
        Err(error) => {
            tracing::warn!(error = %error, "this node's transport addresses are unreadable");
        }
    }
    memory.own.clone().unwrap_or_default()
}

/// One pass over every peer the authority names, this process admitted or
/// barred, or the transport replicates toward. A transport read that fails
/// stops no teardown; a peer's failure is logged and retried by the next pass.
pub(crate) async fn admission_pass(
    admin: &dyn RemoteP2pAdmin,
    enrollment: &EnrollmentAuthorityHandle,
    receipts: Option<&GraphqlEnrollmentStore>,
    memory: &mut Admissions,
) {
    let named = enrollment
        .current()
        .map(|projection| named_peers(&projection))
        .unwrap_or_default();
    let own = own_peers(admin, memory).await;
    let connected = admin
        .active_peers()
        .await
        .inspect_err(|error| {
            tracing::warn!(error = %error, "connected peers are unreadable; no peer is dialed or receipted this pass");
        })
        .ok();
    let replicating: Vec<String> = admin
        .list_replicators()
        .await
        .inspect_err(|error| {
            tracing::warn!(error = %error, "replicators are unreadable; only named and admitted peers are visited this pass");
        })
        .unwrap_or_default()
        .iter()
        .filter_map(crate::operations::replication::replicator_peer)
        .collect();
    let peers: BTreeSet<String> = named
        .iter()
        .chain(memory.admitted.keys())
        .chain(memory.barred.iter())
        .chain(replicating.iter())
        .filter(|peer_id| !own.contains(*peer_id))
        .cloned()
        .collect();
    let pass = Pass {
        admin,
        enrollment,
        receipts,
        connected,
    };
    for peer_id in peers {
        if let Err(error) = pass.settle(&peer_id, memory).await {
            tracing::warn!(peer_id, error = %error, "peer admission did not settle; will retry");
        }
    }
}

/// The one loop that admits enrolled peers to this node's transport and tears
/// down the ones whose enrollment closed (TLA+ `NativeReplicationRevocation`).
pub async fn run_peer_admission(
    node: Arc<EmbeddedNode>,
    identity: Arc<dyn NodeIdentity>,
    enrollment: EnrollmentAuthorityHandle,
    intervals: P2pIntervals,
    cancel: CancellationToken,
) -> Result<(), PeerAdmissionError> {
    if node.p2p_arc().is_none() {
        cancel.cancelled().await;
        return Ok(());
    }
    let admin = EmbeddedRemoteP2pAdmin::new(node.clone());
    let receipts = GraphqlEnrollmentStore::new(node.clone(), identity);
    let mut authority = enrollment.subscribe_changes();
    let mut authority_open = true;
    let mut connections = node.subscribe(&[events::EventName::PeerConnection]);
    let mut connections_open = true;
    let mut interval = nuclei::time::interval(intervals.sweep);
    interval.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    let mut memory = Admissions::default();
    loop {
        nuclei::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            () = admission_pass(&admin, &enrollment, Some(&receipts), &mut memory) => {}
        }
        nuclei::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            changed = authority.changed(), if authority_open => {
                if changed.is_err() {
                    tracing::warn!("enrollment authority owner stopped; admitted peers are torn down");
                    authority_open = false;
                }
            }
            message = connections.recv(), if connections_open => {
                if message.is_none() {
                    tracing::warn!("peer-connection subscription closed; reconnects wait for periodic passes");
                    connections_open = false;
                }
                while connections.try_recv().is_ok() {}
            }
            _ = interval.tick() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::p2p_reconcile::enrollment_reconcile::test_support::{
        active_enrollment, projected_enrollment_authority, projection_with_active,
        projection_with_expired, projection_with_revoked,
    };
    use crate::p2p_reconcile::RemoteReplicator;
    use crate::test_support::doubles::MockAdmin;

    #[test]
    fn decisions_match_the_lean_owner() {
        gents_lean_vocab::families::peer_admission_decide::replay(|input| {
            decide(
                input.standing,
                input.admission,
                input.barred,
                input.session,
                input.replicating,
                input.receipted,
            )
        });
        gents_lean_vocab::families::peer_admission_records_receipt::replay(|input| {
            records_receipt(
                input.standing,
                input.admission,
                input.session,
                input.receipted,
            )
        });
    }

    fn replicate_toward(admin: &MockAdmin, peer: &str) {
        admin.replicators.lock().unwrap().insert(
            peer.to_owned(),
            RemoteReplicator {
                id: Some(peer.to_owned()),
                collections: vec!["col_Recipe_id".into()],
                address: None,
                filters: None,
            },
        );
    }

    fn replicated(admin: &MockAdmin) -> bool {
        !admin.replicators.lock().unwrap().is_empty()
    }

    #[nuclei::test]
    async fn a_member_is_dialed_and_barred_once_its_enrollment_is_revoked() {
        let admin = MockAdmin::default();
        let active = active_enrollment(1, "2999-01-01T00:00:00Z");
        let peer = active.request.candidate_peer.clone();
        let (authority, enrollment) =
            projected_enrollment_authority(projection_with_active(active.clone()));
        let mut memory = Admissions::default();

        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert_eq!(*admin.allowed_peers.lock().unwrap(), vec![peer.clone()]);
        assert_eq!(
            *admin.connects.lock().unwrap(),
            vec![vec![active.request.candidate_ticket.clone()]]
        );
        assert!(admin.replicators.lock().unwrap().is_empty());

        admin.active.lock().unwrap().push(peer.clone());
        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert_eq!(admin.connects.lock().unwrap().len(), 1);
        assert!(admin.denied_peers.lock().unwrap().is_empty());

        authority.replace(projection_with_revoked(&active));
        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert_eq!(*admin.denied_peers.lock().unwrap(), vec![peer.clone()]);
        assert_eq!(admin.allowed_peers.lock().unwrap().len(), 2);

        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert_eq!(admin.denied_peers.lock().unwrap().len(), 1);
    }

    #[nuclei::test]
    async fn an_unreadable_authority_tears_down_admitted_and_replicated_peers() {
        let admin = MockAdmin::default();
        let active = active_enrollment(1, "2999-01-01T00:00:00Z");
        let peer = active.request.candidate_peer.clone();
        let (authority, enrollment) =
            projected_enrollment_authority(projection_with_active(active.clone()));
        let mut memory = Admissions::default();
        admission_pass(&admin, &enrollment, None, &mut memory).await;

        let mut conflicted = projection_with_active(active.clone());
        conflicted.conflict = Some("two roots".into());
        authority.replace(conflicted);
        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert_eq!(*admin.denied_peers.lock().unwrap(), vec![peer.clone()]);

        replicate_toward(&admin, &peer);
        replicate_toward(&admin, "an-administrators-peer");
        authority.fail("the store is closed");
        admission_pass(&admin, &enrollment, None, &mut Admissions::default()).await;
        assert!(!replicated(&admin));
    }

    #[nuclei::test]
    async fn a_readable_authority_leaves_an_unnamed_peers_replicator() {
        let admin = MockAdmin::default();
        let active = active_enrollment(1, "2999-01-01T00:00:00Z");
        let (_authority, enrollment) =
            projected_enrollment_authority(projection_with_active(active));
        replicate_toward(&admin, "an-administrators-peer");

        admission_pass(&admin, &enrollment, None, &mut Admissions::default()).await;
        assert!(replicated(&admin));
        assert!(admin.denied_peers.lock().unwrap().is_empty());
    }

    #[nuclei::test]
    async fn a_node_that_administers_no_network_leaves_its_replicators() {
        let admin = MockAdmin::default();
        let (_authority, enrollment) = projected_enrollment_authority(EnrollmentProjection {
            conflict: Some("expected exactly one Network, found 0".into()),
            no_local_authority: true,
            ..EnrollmentProjection::default()
        });
        replicate_toward(&admin, "an-administrators-peer");

        admission_pass(&admin, &enrollment, None, &mut Admissions::default()).await;
        assert!(replicated(&admin));
        assert!(admin.denied_peers.lock().unwrap().is_empty());
    }

    #[nuclei::test]
    async fn a_restarted_process_tears_down_a_lapsed_peers_replicator() {
        let admin = MockAdmin::default();
        let active = active_enrollment(1, "2999-01-01T00:00:00Z");
        let peer = active.request.candidate_peer.clone();
        let (_authority, enrollment) =
            projected_enrollment_authority(projection_with_expired(&active));
        replicate_toward(&admin, &peer);

        admission_pass(&admin, &enrollment, None, &mut Admissions::default()).await;
        assert!(!replicated(&admin));
        assert_eq!(*admin.denied_peers.lock().unwrap(), vec![peer.clone()]);
        assert_eq!(*admin.allowed_peers.lock().unwrap(), vec![peer]);
    }

    #[nuclei::test]
    async fn a_new_generation_drops_the_consent_of_the_one_before_it() {
        let admin = MockAdmin::default();
        let first = active_enrollment(1, "2999-01-01T00:00:00Z");
        let peer = first.request.candidate_peer.clone();
        let (authority, enrollment) =
            projected_enrollment_authority(projection_with_active(first.clone()));
        let mut memory = Admissions::default();
        admission_pass(&admin, &enrollment, None, &mut memory).await;
        admin.active.lock().unwrap().push(peer.clone());
        replicate_toward(&admin, &peer);

        let mut renewed = active_enrollment(2, "2999-01-01T00:00:00Z");
        renewed.consent_since = first.consent_since;
        assert_ne!(renewed.request.request_digest, first.request.request_digest);
        authority.replace(projection_with_active(renewed.clone()));
        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert!(
            replicated(&admin),
            "a renewal keeps the generation's consent"
        );
        assert!(admin.denied_peers.lock().unwrap().is_empty());

        renewed.consent_receipted = true;
        authority.replace(projection_with_active(renewed));
        admission_pass(&admin, &enrollment, None, &mut Admissions::default()).await;
        assert!(
            replicated(&admin),
            "a restarted process keeps the consent of a receipted generation"
        );
        assert!(admin.denied_peers.lock().unwrap().is_empty());

        let second = active_enrollment(4, "2999-01-01T00:00:00Z");
        authority.replace(projection_with_active(second.clone()));
        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert!(
            !replicated(&admin),
            "a new enrollment starts with no consent"
        );
        assert_eq!(*admin.denied_peers.lock().unwrap(), vec![peer.clone()]);
        assert_eq!(memory.admitted_since(&peer), Some(second.consent_since));

        replicate_toward(&admin, &peer);
        admission_pass(&admin, &enrollment, None, &mut Admissions::default()).await;
        assert!(
            !replicated(&admin),
            "a restarted process finds a replicator older than the unreceipted generation"
        );
    }

    #[nuclei::test]
    async fn a_bar_whose_lifting_failed_is_lifted_by_the_next_pass() {
        let admin = MockAdmin::default();
        let active = active_enrollment(1, "2999-01-01T00:00:00Z");
        let peer = active.request.candidate_peer.clone();
        let (authority, enrollment) =
            projected_enrollment_authority(projection_with_active(active.clone()));
        let mut memory = Admissions::default();
        admission_pass(&admin, &enrollment, None, &mut memory).await;

        authority.replace(projection_with_revoked(&active));
        *admin.fail_allow_peer_attempts.lock().unwrap() = 1;
        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert_eq!(*admin.denied_peers.lock().unwrap(), vec![peer.clone()]);
        assert!(memory.is_barred(&peer));
        assert_eq!(admin.allowed_peers.lock().unwrap().len(), 1);

        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert!(!memory.is_barred(&peer));
        assert_eq!(admin.allowed_peers.lock().unwrap().len(), 2);
        assert_eq!(admin.denied_peers.lock().unwrap().len(), 1);
    }

    #[nuclei::test]
    async fn unreadable_transport_state_stops_no_teardown_and_dials_nobody() {
        let admin = MockAdmin {
            fail_active_peers: true,
            fail_peer_info: true,
            ..MockAdmin::default()
        };
        let active = active_enrollment(1, "2999-01-01T00:00:00Z");
        let peer = active.request.candidate_peer.clone();
        let (authority, enrollment) =
            projected_enrollment_authority(projection_with_active(active.clone()));
        let mut memory = Admissions::default();

        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert_eq!(*admin.allowed_peers.lock().unwrap(), vec![peer.clone()]);
        assert!(admin.connects.lock().unwrap().is_empty());

        replicate_toward(&admin, &peer);
        authority.replace(projection_with_revoked(&active));
        admission_pass(&admin, &enrollment, None, &mut memory).await;
        assert!(!replicated(&admin));
        assert_eq!(*admin.denied_peers.lock().unwrap(), vec![peer]);
    }

    #[test]
    fn a_transport_entry_names_a_peer_only_by_its_whole_id() {
        assert!(transport_entry_names_peer("member-peer", "member-peer"));
        assert!(!transport_entry_names_peer("member-peer-2", "member-peer"));
        assert!(!transport_entry_names_peer(
            "/ip4/1.2.3.4/member-peer",
            "member-peer"
        ));
    }
}
