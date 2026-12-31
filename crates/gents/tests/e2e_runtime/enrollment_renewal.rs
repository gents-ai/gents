//! Renewal is a superseding re-enrollment of the same member: a fresh offer,
//! a request the member signs and an approval at the member's next sequence.
//! The runtime must keep the member admitted, record a route receipt for the new
//! generation and keep the principal and profile otherwise unchanged.

use nuclei::time::Instant;
use std::time::Duration;

use gents_p2p::p2p_reconcile::{
    enrollment_authority_channel, run_enrollment_reconciler, run_peer_admission,
    GraphqlEnrollmentStore,
};
use gents_protocol::enrollment::{
    AuthorizationLease, AuthorizationLeaseState, EnrollmentDecisionKind, EnrollmentRenewalPolicy,
};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use nuclei::sync::CancellationToken;

use crate::support::{self};
use gents_p2p::test_support::enrollment::{authorize_enrollment_generation, EnrollmentGeneration};
use gents_store::test_support::rows_when;
use gents_store::test_support::snapshot_reader::SnapshotReader;
use gents_store::test_support::TestStore;
use gents_store::test_support::STALL_CEILING;

/// The member renews at half of it, so the route exchange has the other half
/// and the restarted member's refusal the whole renewed lease.
const INITIAL_LEASE: Duration = Duration::from_secs(30);

fn fast_sweeps() -> gents_p2p::p2p_reconcile::intervals::P2pIntervals {
    gents_p2p::p2p_reconcile::intervals::P2pIntervals::with_overrides(Some(Duration::from_millis(
        200,
    )))
}

struct Stop(CancellationToken);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn route_receipt_query(peer: &str, sequence: i64) -> String {
    format!(
        r#"{{ NetworkEnrollmentRouteReceipt(filter: {{ member_peer: {{ _eq: "{}" }}, authorization_sequence: {{ _eq: {sequence} }} }}) {{
            request_digest authorization_expires_at
        }} }}"#,
        escape_graphql_string(peer)
    )
}

fn assert_receipt_expires_with(receipt: &serde_json::Value, expires_at: &str) {
    let instant = |value: &str| chrono::DateTime::parse_from_rfc3339(value).unwrap();
    assert_eq!(
        instant(receipt["authorization_expires_at"].as_str().unwrap()),
        instant(expires_at)
    );
}

/// The one receipt the server signs once the member of generation `sequence`
/// is admitted and connected.
async fn wait_for_route_receipt(db: &TestStore, peer: &str, sequence: i64) -> serde_json::Value {
    let rows = rows_when(
        &ConfigAccess::local(db.node.clone()),
        "NetworkEnrollmentRouteReceipt",
        &route_receipt_query(peer, sequence),
        |data| {
            data["NetworkEnrollmentRouteReceipt"]
                .as_array()
                .is_some_and(|rows| rows.len() == 1)
        },
    )
    .await;
    rows["NetworkEnrollmentRouteReceipt"][0].clone()
}

#[nuclei::test]
async fn opted_in_members_renew_over_authenticated_routes() {
    use gents_p2p::p2p_reconcile::enrollment_candidate::request_enrollment;
    use gents_p2p::p2p_reconcile::enrollment_member_authority::{
        load_status_enrollment_approvals, EnrollmentAuthorityOutcome,
    };
    use gents_store::identity::NodeIdentity as _;

    let mut offered = std::collections::BTreeMap::new();
    let server = support::test_p2p_db("automatic-renewal-server").await;
    let member = support::test_p2p_db("automatic-renewal-member").await;
    gents_documents::ensure_node(&server.node, server.node_identity.did())
        .await
        .unwrap();
    gents_documents::ensure_node(&member.node, member.node_identity.did())
        .await
        .unwrap();
    let (member_peer, _) =
        gents_p2p::test_support::enrollment::wait_for_peer_identity(&member.node).await;
    let (server_peer, _) =
        gents_p2p::test_support::enrollment::wait_for_peer_identity(&server.node).await;
    let (_, token) = gents_p2p::test_support::enrollment::signed_enrollment_offer(
        &server.node,
        "automatic-renewal-network",
        "Renewal network",
        server.node_identity.as_ref(),
        "automatic-renewal-bootstrap".into(),
    )
    .await;
    let first = request_enrollment(&member.node, member.node_identity.as_ref(), &token)
        .await
        .unwrap();
    let store = GraphqlEnrollmentStore::new(server.node.clone(), server.node_identity.clone());
    let mut changes = ConfigAccess::local(server.node.clone())
        .subscribe_changes("NetworkEnrollmentRequest")
        .await;
    loop {
        if store
            .load_projection()
            .await
            .unwrap()
            .pending
            .iter()
            .any(|pending| pending.request.request_id == first.request_id)
        {
            break;
        }
        if nuclei::time::timeout(STALL_CEILING, changes.recv())
            .await
            .is_err()
        {
            panic!("initial enrollment request did not arrive; NetworkEnrollmentRequest stalled for {STALL_CEILING:?}");
        }
    }
    store
        .decide_request_with_lease(
            &first.request_id,
            EnrollmentDecisionKind::Approved,
            INITIAL_LEASE,
        )
        .await
        .unwrap();
    let now = chrono::Utc::now();
    let mut forged = gents_protocol::enrollment::RenewalIntent {
        network_id: first.network_id.clone(),
        admin_did: first.admin_did.clone(),
        server_peer: first.server_peer.clone(),
        member_did: first.candidate_did.clone(),
        member_peer: first.candidate_peer.clone(),
        predecessor_sequence: 1,
        issued_at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        expires_at: (now + chrono::Duration::seconds(60))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        nonce: "invalid-signature".into(),
        member_sig: vec![0; 64],
    };
    let disabled_result = store.issue_renewal_offer(&forged).await;
    offered.insert("disabled", disabled_result.is_ok());
    let disabled = disabled_result.unwrap_err();
    assert!(disabled
        .to_string()
        .contains("automatic enrollment renewal is disabled"));
    store
        .set_renewal_policy(EnrollmentRenewalPolicy {
            enabled: true,
            lease_seconds: None,
        })
        .await
        .unwrap();
    let before_invalid_signature = store.load_projection().await.unwrap();
    let signature_result = store.issue_renewal_offer(&forged).await;
    offered.insert("unsigned", signature_result.is_ok());
    let invalid_signature = signature_result.unwrap_err();
    assert!(
        gents_protocol::error_chain::find_map_source(invalid_signature.as_ref(), |cause| {
            cause
                .downcast_ref::<gents_store::identity::IdentityError>()
                .map(|error| {
                    matches!(error, gents_store::identity::IdentityError::VerifyPayload { did, .. }
                    if did == member.node_identity.did())
                })
        })
        .unwrap_or(false),
        "expected the member signature to be rejected: {invalid_signature:#}",
    );
    assert_eq!(
        store.load_projection().await.unwrap(),
        before_invalid_signature
    );
    forged.member_sig = member
        .node_identity
        .sign(&forged.signing_payload())
        .await
        .unwrap();
    forged.member_peer = "another-peer".into();
    offered.insert(
        "wrong_peer",
        store.issue_renewal_offer(&forged).await.is_ok(),
    );
    let cancel = CancellationToken::new();
    let _stop = Stop(cancel.clone());
    let (server_owner, server_authority) = enrollment_authority_channel();
    let server_task = nuclei::spawn(run_enrollment_reconciler(
        server.node.clone(),
        server.node_identity.clone(),
        server_owner,
        fast_sweeps(),
        cancel.clone(),
    ));
    let admission_task = nuclei::spawn(run_peer_admission(
        server.node.clone(),
        server.node_identity.clone(),
        server_authority,
        fast_sweeps(),
        cancel.clone(),
    ));
    let mut changes = gents_store::subscription_source::subscribe_collections(
        &member.node,
        [
            "NetworkAdminPin",
            "NetworkEnrollmentRequest",
            "NetworkEnrollmentDecision",
            "NetworkAuthorizationRevision",
            "NetworkEnrollmentRouteReceipt",
        ],
    )
    .unwrap();
    loop {
        let (outcomes, _) = load_status_enrollment_approvals(
            &member.node,
            member.node_identity.as_ref(),
            &member_peer,
        )
        .await
        .unwrap();
        if matches!(
            outcomes.get(&server_peer),
            Some(EnrollmentAuthorityOutcome::Current(_))
        ) {
            break;
        }
        if nuclei::time::timeout(STALL_CEILING, changes.recv())
            .await
            .is_err()
        {
            panic!("member did not observe the initial signed route; its enrollment documents stalled for {STALL_CEILING:?}");
        }
    }
    let user = support::load_managed_fixture_user(&member).await;
    let user_access = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::as_principal(
            member.graphql_endpoint(),
            user.did(),
        )
        .with_client_signing_capability(user.client_signing_capability().unwrap())
        .unwrap(),
    );
    let nodes = user_access
        .execute(&format!(
            r#"{{ Node(filter: {{node_did: {{_eq: "{}"}}}}) {{_docID}} }}"#,
            escape_graphql_string(member.node_identity.did())
        ))
        .await
        .unwrap();
    let member_node = nodes["data"]["Node"][0]["_docID"].as_str().unwrap();
    let foreign = user_access
        .write(
            "test.renewal.foreign_pin",
            &format!(
                r#"mutation {{ create_NetworkAdminPin(input: {{pin_key:"foreign-renewal-pin", network_id:"{}", admin_did:"did:test:foreign-admin", offer_id:"foreign-renewal-pin", confirmed_at:"2026-01-01T00:00:00Z", parent_linked:false}}) {{_docID}} }}"#,
                escape_graphql_string(&first.network_id)
            ),
        )
        .await
        .unwrap();
    let foreign =
        gents_protocol::graphql::extract_mutation_doc_id(&foreign, "NetworkAdminPin").unwrap();
    user_access
        .add_resource_relationship("NetworkAdminPin", &foreign, "parent", "nodes", member_node)
        .await
        .unwrap();
    let (outcomes, _) =
        load_status_enrollment_approvals(&member.node, member.node_identity.as_ref(), &member_peer)
            .await
            .unwrap();
    assert!(
        matches!(
            outcomes.get(&server_peer),
            Some(EnrollmentAuthorityOutcome::Current(_))
        ),
        "a foreign admin pin conflicted the member's authority: {outcomes:?}"
    );
    let (member_owner, _member_authority) = enrollment_authority_channel();
    let member_task = nuclei::spawn(run_enrollment_reconciler(
        member.node.clone(),
        member.node_identity.clone(),
        member_owner,
        fast_sweeps(),
        cancel.clone(),
    ));
    let deadline = Instant::now() + Duration::from_secs(110);
    let mut changes = gents_store::subscription_source::subscribe_collections(
        &server.node,
        [
            "NetworkEnrollmentRequest",
            "NetworkEnrollmentDecision",
            "NetworkAuthorizationRevision",
        ],
    )
    .unwrap();
    loop {
        let projection = store.load_projection().await.unwrap();
        if let Some(active) = projection.active.iter().find(|entry| {
            entry.request.candidate_did == member.node_identity.did()
                && entry.revision.sequence == 2
        }) {
            offered.insert("valid", true);
            assert_ne!(active.request.request_id, first.request_id);
            assert_eq!(active.request.candidate_peer, member_peer);
            let lease =
                chrono::DateTime::parse_from_rfc3339(&active.revision.authorization_expires_at)
                    .unwrap()
                    - chrono::DateTime::parse_from_rfc3339(&active.decision.decided_at).unwrap();
            assert_eq!(
                lease.num_seconds(),
                i64::try_from(INITIAL_LEASE.as_secs()).unwrap()
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automatic renewal did not create the next generation"
        );
        let _ = nuclei::time::timeout_at(deadline, changes.recv()).await;
    }
    cancel.cancel();
    server_task.await.unwrap();
    member_task.await.unwrap();
    admission_task.await.unwrap();
    offered.insert(
        "wrong_transport",
        renewal_from_restarted_member(&store, &member, &first).await,
    );
    for case in gents_lean_vocab::families::enrollment_auto_renewal_offer::cases() {
        let allowed = offered
            .remove(case.input.name.as_str())
            .unwrap_or_else(|| panic!("the offer scenario never reached {}", case.input.name));
        case.check(gents_lean_vocab::families::enrollment_auto_renewal_offer::Offer { allowed });
    }
    assert!(
        offered.is_empty(),
        "unmodeled offer observations: {offered:?}"
    );
}

/// The member restarts under a new node identity with its P2P key and address,
/// so its transport peer now authenticates as another DID, and asks to renew
/// the current generation as the approved DID.
async fn renewal_from_restarted_member(
    store: &GraphqlEnrollmentStore,
    member: &TestStore,
    first: &gents_protocol::enrollment::EnrollmentRequestRecord,
) -> bool {
    let projection = store.load_projection().await.unwrap();
    let active = projection
        .active
        .iter()
        .find(|entry| entry.request.candidate_did == member.node_identity.did())
        .expect("the member's current generation");
    let address = gents_store::test_support::transport::wait_for_listen_addr(&member.node).await;
    let port: u16 = gents::defra_node::defra_pinc::parse_public_peer_addr(&address)
        .ok()
        .and_then(|(_, direct)| {
            direct
                .into_iter()
                .find_map(|addr| addr.as_str().parse::<std::net::SocketAddr>().ok())
        })
        .map(|socket| socket.port())
        .unwrap_or_else(|| panic!("the member's loopback address {address} names no port"));
    let key = ["p2p.key", "data/p2p.key"]
        .iter()
        .map(|relative| member.path().join(relative))
        .find(|path| path.exists())
        .expect("the member's P2P key");
    member.node.shutdown().await.unwrap();
    let tempdir = tempfile::Builder::new()
        .prefix("gents-automatic-renewal-restarted-")
        .tempdir()
        .unwrap();
    let restarted = gents::runtime::embedded::EmbeddedHome::in_tempdir(
        tempdir,
        Some(std::sync::Arc::new(move |data_path: &std::path::Path| {
            std::fs::create_dir_all(data_path).unwrap();
            std::fs::copy(&key, data_path.join("p2p.key")).unwrap();
            let mut config = gents_store::test_support::transport::test_p2p_config(
                &Default::default(),
                data_path,
            );
            config.bind.set_port(port);
            config
        })),
    )
    .await
    .unwrap();
    assert_ne!(restarted.did(), member.node_identity.did());
    let (restarted_peer, _) =
        gents_p2p::test_support::enrollment::wait_for_peer_identity(&restarted.node).await;
    assert_eq!(restarted_peer, active.request.candidate_peer);
    let now = chrono::Utc::now();
    let mut intent = gents_protocol::enrollment::RenewalIntent {
        network_id: first.network_id.clone(),
        admin_did: first.admin_did.clone(),
        server_peer: first.server_peer.clone(),
        member_did: first.candidate_did.clone(),
        member_peer: active.request.candidate_peer.clone(),
        predecessor_sequence: active.revision.sequence,
        issued_at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        expires_at: (now + chrono::Duration::seconds(60))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        nonce: "restarted-member".into(),
        member_sig: Vec::new(),
    };
    intent.member_sig = member
        .node_identity
        .sign(&intent.signing_payload())
        .await
        .unwrap();
    let result = store.issue_renewal_offer(&intent).await;
    if let Err(error) = &result {
        assert!(
            format!("{error:#}").contains("renewal transport identity mismatch"),
            "the restarted member's renewal was refused for another reason: {error:#}"
        );
    }
    restarted.node.shutdown().await.unwrap();
    result.is_ok()
}

#[nuclei::test]
async fn re_enrolling_an_active_member_renews_its_lease_in_place() {
    let server = support::test_p2p_db("renewal-server").await;
    let member = support::test_p2p_db("renewal-member").await;
    let member_did = member.node_identity.did().to_string();
    gents_documents::ensure_node(&server.node, server.node_identity.did())
        .await
        .unwrap();
    gents_documents::ensure_node(&member.node, &member_did)
        .await
        .unwrap();
    let (peer, address) =
        gents_p2p::test_support::enrollment::wait_for_peer_identity(&member.node).await;
    let cancel = CancellationToken::new();
    let _stop = Stop(cancel.clone());
    let (owner, authority) = enrollment_authority_channel();
    let enrollment_task = nuclei::spawn(run_enrollment_reconciler(
        server.node.clone(),
        server.node_identity.clone(),
        owner,
        gents_p2p::p2p_reconcile::intervals::P2pIntervals::default(),
        cancel.clone(),
    ));

    let admission_task = nuclei::spawn(run_peer_admission(
        server.node.clone(),
        server.node_identity.clone(),
        authority.clone(),
        gents_p2p::p2p_reconcile::intervals::P2pIntervals::default(),
        cancel.clone(),
    ));

    // The original enrollment, on a lease that is already inside the window.
    let original = authorize_enrollment_generation(
        server.node.clone(),
        EnrollmentGeneration {
            network_id: "renewal-network",
            network_name: "Renewal network",
            label: "",
            lease: Duration::from_secs(3 * 24 * 60 * 60),
        },
        server.node_identity.clone(),
        member.node_identity.clone(),
        &peer,
        &address,
    )
    .await;
    let first = authority
        .fresh_authorization(&member_did, &peer)
        .await
        .unwrap()
        .expect("original generation is current");
    assert_eq!(first.authorization_sequence, 1);
    assert_eq!(first.request_id, original.request_id);
    let first_lease = AuthorizationLease::at(&first.authorization_expires_at, chrono::Utc::now());
    assert_eq!(first_lease.state, AuthorizationLeaseState::RenewalDue);
    let first_receipt = wait_for_route_receipt(&server, &peer, 1).await;
    assert_receipt_expires_with(&first_receipt, &first.authorization_expires_at);

    // Renewal: the same member, peer and network re-enroll with a fresh offer.
    let renewal = authorize_enrollment_generation(
        server.node.clone(),
        EnrollmentGeneration {
            network_id: "renewal-network",
            network_name: "Renewal network",
            label: "-renewal-1",
            lease: Duration::from_secs(
                gents_protocol::enrollment::DEFAULT_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS,
            ),
        },
        server.node_identity.clone(),
        member.node_identity.clone(),
        &peer,
        &address,
    )
    .await;
    assert_ne!(renewal.request_id, original.request_id);

    let renewed = authority
        .fresh_authorization(&member_did, &peer)
        .await
        .unwrap()
        .expect("renewed generation is current");
    assert_eq!(renewed.authorization_sequence, 2);
    assert_eq!(renewed.request_id, renewal.request_id);
    assert!(renewed.authorization_expires_at > first.authorization_expires_at);
    // No widening: the same principal, transport peer, owner, network and profile.
    assert_eq!(renewed.member_did, first.member_did);
    assert_eq!(renewed.member_peer, first.member_peer);
    assert_eq!(renewed.owner_node, first.owner_node);
    assert_eq!(renewed.network_id, first.network_id);
    assert_eq!(renewed.admin_did, first.admin_did);
    assert_eq!(renewed.profile, first.profile);
    let renewed_lease =
        AuthorizationLease::at(&renewed.authorization_expires_at, chrono::Utc::now());
    assert_eq!(renewed_lease.state, AuthorizationLeaseState::Current);
    assert!(renewed_lease.remaining_days() >= 29);

    // The superseded generation is gone from the projection, and the member
    // DID and peer each resolve to exactly the new one.
    let store = GraphqlEnrollmentStore::new(server.node.clone(), server.node_identity.clone());
    let projection = store.load_projection().await.unwrap();
    assert!(projection.conflict.is_none());
    let active = projection
        .active
        .iter()
        .filter(|active| active.request.candidate_did == member_did)
        .collect::<Vec<_>>();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].request.request_id, renewal.request_id);
    assert_eq!(
        authority
            .fresh_member_authorization(&member_did)
            .await
            .unwrap()
            .map(|fence| fence.authorization_sequence),
        Some(2)
    );
    assert_eq!(
        authority
            .fresh_peer_authorization(&peer)
            .await
            .unwrap()
            .map(|fence| fence.authorization_sequence),
        Some(2)
    );

    // The renewed generation gets its own receipt.
    let receipt = wait_for_route_receipt(&server, &peer, 2).await;
    assert_eq!(
        receipt["request_digest"].as_str(),
        Some(renewal.request_digest.as_str())
    );
    assert_receipt_expires_with(&receipt, &renewed.authorization_expires_at);

    // Approving the renewal again is idempotent: it reports the existing
    // approval and signs no further generation.
    let repeated = store
        .decide_request(&renewal.request_id, EnrollmentDecisionKind::Approved)
        .await
        .expect("repeated approval reports the existing generation");
    assert_eq!(repeated.state, "approved");
    assert_eq!(repeated.request_id, renewal.request_id);
    let next = store.load_projection().await.unwrap();
    assert_eq!(
        next.next_authorization_sequences,
        projection.next_authorization_sequences
    );
    let after = authority
        .fresh_authorization(&member_did, &peer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after, renewed);
    let receipts = ConfigAccess::local(server.node.clone())
        .execute(&route_receipt_query(&peer, 2))
        .await
        .unwrap();
    assert_eq!(
        receipts["data"]["NetworkEnrollmentRouteReceipt"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    cancel.cancel();
    enrollment_task.await.unwrap();
    admission_task.await.unwrap();
}
