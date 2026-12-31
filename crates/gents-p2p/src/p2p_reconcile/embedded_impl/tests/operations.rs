use chrono::{DateTime, Utc};
use gents_protocol::enrollment::AuthorizationLeaseState;

use crate::operations::peers::{enrolled_members, enrollment_members, network_peers, pairings};
use crate::operations::replication::PeerReplication;
use crate::p2p_reconcile::{EnrollmentProjection, ExpiredEnrollment};
use crate::test_support::enrollment::{active_enrollment, projection_with_active};

fn at(timestamp: &str) -> DateTime<Utc> {
    timestamp.parse().expect("timestamp")
}

#[test]
fn a_member_is_listed_with_its_transport_state_until_its_lease_expires() {
    let expires_at = "2030-02-01T00:00:00Z";
    let now = at("2030-01-02T00:00:00Z");
    let mut enrollment = active_enrollment(1, expires_at);
    enrollment.request.candidate_name = Some("Studio".to_owned());
    let peer_id = enrollment.request.candidate_peer.clone();
    let connected = [peer_id.clone()];
    let replications = [PeerReplication {
        peer_id: peer_id.clone(),
        collections: vec!["Recipe".to_owned()],
        ..PeerReplication::default()
    }];

    let waiting = enrollment_members(&projection_with_active(enrollment.clone()), None, now);
    let listed = network_peers(&waiting.members, &[]);
    let [peer] = listed.as_slice() else {
        panic!("one enrolled peer, found {listed:?}")
    };
    assert_eq!(peer.peer_id, peer_id);
    assert_eq!(peer.display_name.as_deref(), Some("Studio"));
    assert!(!peer.online && !peer.admitted, "{peer:?}");
    let unadmitted = &pairings(&waiting, &connected, &replications, now)[0];
    assert!(
        unadmitted.connected && !unadmitted.admitted && !unadmitted.replicating,
        "{unadmitted:?}"
    );

    enrollment.route_receipt_doc_id = Some("receipt".to_owned());
    let projection = projection_with_active(enrollment);
    let members = enrollment_members(&projection, None, now);
    let peer = &network_peers(&members.members, &connected)[0];
    assert!(peer.online && peer.admitted, "{peer:?}");
    let idle = &pairings(&members, &connected, &[], now)[0];
    assert!(idle.admitted && !idle.replicating, "{idle:?}");
    let replicating = &pairings(&members, &connected, &replications, now)[0];
    assert!(replicating.replicating, "{replicating:?}");
    assert_eq!(replicating.collections, ["Recipe"]);

    assert!(enrolled_members(&projection, None, at(expires_at)).is_empty());
    let lapsed = &pairings(&members, &connected, &replications, at(expires_at))[0];
    assert!(!lapsed.admitted && !lapsed.replicating, "{lapsed:?}");
}

#[test]
fn an_expired_enrollment_stays_a_pairing_and_is_no_member() {
    let now = at("2030-02-02T00:00:00Z");
    let lapsed = active_enrollment(1, "2030-02-01T00:00:00Z");
    let peer_id = lapsed.request.candidate_peer.clone();
    let projection = EnrollmentProjection {
        expired: vec![ExpiredEnrollment {
            request_doc_id: lapsed.request_doc_id,
            decision_doc_id: lapsed.decision_doc_id,
            revision_doc_id: lapsed.revision_doc_id,
            request: lapsed.request,
            decision: lapsed.decision,
            revision: lapsed.revision,
        }],
        ..EnrollmentProjection::default()
    };

    assert!(enrolled_members(&projection, None, now).is_empty());
    let listed = pairings(&enrollment_members(&projection, None, now), &[], &[], now);
    let [pairing] = listed.as_slice() else {
        panic!("one expired pairing, found {listed:?}")
    };
    assert_eq!(pairing.peer_id, peer_id);
    assert_eq!(
        pairing.authorization_lease.state,
        AuthorizationLeaseState::Expired
    );
    assert!(!pairing.admitted && !pairing.replicating, "{pairing:?}");
}

#[test]
fn a_node_is_never_its_own_member() {
    let now = at("2030-01-02T00:00:00Z");
    let enrollment = active_enrollment(1, "2030-02-01T00:00:00Z");
    let own = enrollment.request.candidate_peer.clone();
    let projection = projection_with_active(enrollment);

    assert_eq!(
        enrolled_members(&projection, Some("another-peer"), now).len(),
        1
    );
    let listed = enrollment_members(&projection, Some(&own), now);
    assert!(
        listed.members.is_empty() && listed.expired.is_empty(),
        "{listed:?}"
    );
}
