//! A device joins a shared home through the enrolment exchange itself: its
//! signed request names a one-time key and where it listens, the active
//! device, whose client holds the account's key, registers the joining
//! device's Node, admits it on its running node, seals the pairing with that
//! registration into its signed approval, and the joining device opens it and
//! creates its home from it as any new home is created, checking the
//! registration. The active device keeps running through the pairing and
//! takes a write made meanwhile. The home opens as a backup that dials the
//! address the active device's node bound, catches up and verifies the active
//! device's writes, again after it is closed and reopened and after a second
//! device paired, and a home whose recorded registration or scope was changed
//! does not open.

use std::time::Duration;

use acp::{DocumentPermission, Identity};
use defra_node::QueryRequest;
use gents_p2p::p2p_reconcile::enrollment_candidate::request_enrollment_sealed_to;
use gents_p2p::p2p_reconcile::enrollment_offer::EnrollmentOfferIssuer;
use gents_p2p::p2p_reconcile::enrollment_rows::EnrollmentDecisionRow;
use gents_p2p::p2p_reconcile::GraphqlEnrollmentStore;
use gents_p2p::test_support::enrollment::{signed_enrollment_offer, wait_for_peer_identity};
use gents_protocol::enrollment::EnrollmentDecisionKind;
use gents_store::local::document_acp::{
    open_pairing, pair_and_seal_device, pair_device, recorded_devices, seal_pairing,
    DocumentAcpError, Pairing, PairingKey,
};
use gents_store::test_support::shared_home::{self, account_access, account_key, DeviceHome};

use crate::support::test_p2p_db;
use gents_store::test_support::{found_on_node, TestStore};

/// A change to a home's record that its open must refuse.
type Tamper = fn(&mut serde_json::Value);

const NETWORK_ID: &str = "net-sealed-pairing";
const STRANGER: &str = "did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR";
const POLICY: &str = "\
name: paired
resources:
  - name: users
    permissions:
      - name: read
        expr: writer + reader
      - name: update
        expr: writer
      - name: delete
        expr: writer
    relations:
      - name: writer
        types:
          - actor
      - name: reader
        types:
          - actor
";
const DECISION_QUERY: &str = "{ NetworkEnrollmentDecision { protocol_version decision_id \
     request_id request_digest network_id admin_did candidate_did candidate_peer owner_node_did \
     decision authorization_sequence authorization_expires_at decided_at signer_did \
     sealed_answer admin_sig } }";

async fn eventually<F>(node: &defra_node::Node, what: &str, mut check: F)
where
    F: AsyncFnMut() -> bool,
{
    found_on_node(node, what, async || check().await.then_some(())).await
}

async fn reads_doc(node: &defra_node::Node, actor: &str, policy: &str, doc: &str) -> bool {
    node.document_acp()
        .check_doc_access(
            &Identity::Authenticated(identity::Did::new(actor).expect("DID")),
            DocumentPermission::Read,
            policy,
            "users",
            doc,
        )
        .await
        .unwrap_or(false)
}

/// A device asking to join the home through the enrolment exchange, from
/// its own runtime `guest` with an invitation of `host`'s network.
struct Joining {
    key: PairingKey,
    request: gents_protocol::enrollment::EnrollmentRequestRecord,
}

async fn ask_to_join(host: &TestStore, guest: &TestStore) -> Joining {
    let invite = EnrollmentOfferIssuer::new(
        host.node.clone(),
        host.node_identity.clone(),
        gents_p2p::node_access::operations(&host.node).unwrap(),
        NETWORK_ID.to_owned(),
        host.node_identity.did().to_owned(),
        "client".to_owned(),
    )
    .mint()
    .await
    .unwrap();
    let key = PairingKey::generate().unwrap();
    let listen = shared_home::free_listen().unwrap();
    let request = request_enrollment_sealed_to(
        &guest.node,
        guest.node_identity.as_ref(),
        &invite.token,
        Some(key.public_key()),
        Some(listen),
    )
    .await
    .unwrap();
    let public_key = key.public_key();
    assert_eq!(request.candidate_sealing_key, Some(public_key.x25519));
    assert_eq!(request.candidate_sealing_kem_key, Some(public_key.ml_kem));
    assert_eq!(request.candidate_listen, Some(listen.to_string()));
    Joining { key, request }
}

async fn pending(
    node: &defra_node::Node,
    store: &GraphqlEnrollmentStore,
    request: &gents_protocol::enrollment::EnrollmentRequestRecord,
) -> gents_protocol::enrollment::EnrollmentRequestRecord {
    let pending = found_on_node(node, "the request reaches the active device", async || {
        store
            .load_projection()
            .await
            .unwrap()
            .pending
            .into_iter()
            .find(|item| item.request.request_id == request.request_id)
            .map(|item| item.request)
    })
    .await;
    assert_eq!(&pending, request, "the request arrives as it was signed");
    pending
}

/// Seal `pairing` into the approval of `pending`, and open it on `guest` as
/// the joining device that asked.
async fn approve_and_open(
    store: &GraphqlEnrollmentStore,
    guest: &TestStore,
    joining: Joining,
    pending: &gents_protocol::enrollment::EnrollmentRequestRecord,
    pairing: Pairing,
    account: &identity::Did,
) -> Pairing {
    let device_key = pairing.device_key();
    let sealed = seal_pairing(pairing, pending).unwrap();
    let pairing = approve_sealed_and_open(store, guest, joining, pending, sealed, account).await;
    assert_eq!(pairing.device_key(), device_key);
    pairing
}

/// Approve `pending` with a pre-sealed answer (verifying unsealed approval is
/// refused and repeated sealed approval is idempotent) and open it on `guest`.
async fn approve_sealed_and_open(
    store: &GraphqlEnrollmentStore,
    guest: &TestStore,
    joining: Joining,
    pending: &gents_protocol::enrollment::EnrollmentRequestRecord,
    sealed: String,
    account: &identity::Did,
) -> Pairing {
    assert!(!sealed.is_empty());
    let unsealed_err = store
        .decide_request_with_lease(
            &pending.request_id,
            EnrollmentDecisionKind::Approved,
            Duration::from_secs(3600),
        )
        .await
        .expect_err("a request carrying sealing keys cannot be approved without a sealed answer");
    assert!(
        unsealed_err.to_string().contains("sealed answer"),
        "unexpected error: {unsealed_err}"
    );
    let approval = store
        .approve_request_with_sealed_answer(
            &pending.request_id,
            Duration::from_secs(3600),
            sealed.clone(),
        )
        .await
        .unwrap();
    assert_eq!(approval.state, "approved");
    let retried = store
        .approve_request_with_sealed_answer(
            &pending.request_id,
            Duration::from_secs(3600),
            sealed.clone(),
        )
        .await
        .unwrap();
    assert_eq!(retried.decision_doc_id, approval.decision_doc_id);
    let decision = found_on_node(
        &guest.node,
        "the approval reaches the joining device",
        async || {
            let response = gents_store::graphql::graphql_with_transaction_retry(
                &guest.node,
                DECISION_QUERY,
                "observe the sealed approval",
            )
            .await
            .unwrap();
            gents_store::graphql::rows::<EnrollmentDecisionRow>(
                &response,
                "NetworkEnrollmentDecision",
            )
            .unwrap()
            .into_iter()
            .find(|row| row.request_id == joining.request.request_id)
            .map(|row| row.to_record().unwrap())
        },
    )
    .await;
    assert_eq!(decision.sealed_answer.as_deref(), Some(sealed.as_str()));
    open_pairing(
        joining.key,
        &joining.request,
        &decision,
        account,
        guest.node_identity.as_ref(),
    )
    .await
    .unwrap()
}

async fn add_doc(node: &defra_node::Node, owner: &str, name: &str) -> String {
    let response = node
        .execute_request(
            QueryRequest::new(format!(
                "mutation {{ add_Users(input: {{name: \"{name}\"}}) {{ _docID }} }}"
            ))
            .with_identity(Some(identity::Did::new(owner).unwrap())),
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    response.data.expect("data")["add_Users"][0]["_docID"]
        .as_str()
        .expect("document ID")
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approved_request_carries_the_pairing_sealed_to_the_joining_device() {
    let _p2p_guard = super::P2P_E2E_LOCK.lock().await;
    let host = test_p2p_db("sealed-pairing-host").await;
    let guest = test_p2p_db("sealed-pairing-guest").await;
    let second_guest = test_p2p_db("sealed-pairing-second").await;
    wait_for_peer_identity(&host.node).await;
    wait_for_peer_identity(&guest.node).await;
    wait_for_peer_identity(&second_guest.node).await;
    signed_enrollment_offer(
        &host.node,
        NETWORK_ID,
        "Sealed Pairing Net",
        host.node_identity.as_ref(),
        "setup-challenge".to_owned(),
    )
    .await;

    let homes = tempfile::tempdir().unwrap();
    let (account_signer, account_secret) = account_key(homes.path(), "account.key").await.unwrap();
    let account = identity::Did::new(account_signer.did()).unwrap();
    let active_home = DeviceHome::new(homes.path(), "active", 41, host.node_identity.clone())
        .await
        .unwrap();
    active_home.create_active(&account_signer).await.unwrap();
    let (active, url) = active_home.serve().await.unwrap();
    let owner_access = account_access(&url, &account_signer, &active).unwrap();
    let bound = active
        .embedded_vera_consensus_addr()
        .expect("the active device reports where its node listens");
    assert_eq!(active_home.listen().unwrap(), bound);
    let joining_home = DeviceHome::new(homes.path(), "joining", 43, guest.node_identity.clone())
        .await
        .unwrap();

    let joining = ask_to_join(&host, &guest).await;
    let store = GraphqlEnrollmentStore::new(host.node.clone(), host.node_identity.clone());
    let first_pending = pending(&host.node, &store, &joining.request).await;

    let mut bad_keys = first_pending.clone();
    bad_keys.candidate_sealing_key = Some("00".repeat(32));
    assert!(
        matches!(
            pair_and_seal_device(&active_home.data, &active, &owner_access, &bad_keys).await,
            Err(DocumentAcpError::NotPaired(_))
        ),
        "noncontributory sealing key must be rejected before mutating home membership"
    );
    assert_eq!(
        recorded_devices(&active_home.data).unwrap().len(),
        1,
        "rejected sealing request must leave the device list untouched"
    );

    let hosted = active
        .embedded_vera()
        .expect("the active device runs its node");
    let owner = active
        .vera_acp()
        .expect("access control")
        .self_did()
        .expect("actor")
        .to_owned();
    let (paired, policy) = tokio::join!(
        pair_device(&active_home.data, &active, &owner_access, &first_pending),
        async {
            active
                .vera_acp()
                .expect("access control")
                .add_policy(&owner, POLICY, None)
                .await
        },
    );
    let pairing = paired.unwrap();
    let policy = policy.expect("a write made while the device pairs succeeds");
    assert!(
        std::ptr::eq(
            hosted,
            active
                .embedded_vera()
                .expect("the active device runs its node")
        ),
        "the active device keeps the node it ran before the pairing"
    );
    assert!(hosted.is_active().await);
    assert_eq!(active.embedded_vera_consensus_addr(), Some(bound));
    assert_eq!(
        pairing.active(),
        bound,
        "the joining device dials the address the active device's node bound"
    );
    let pairing =
        approve_and_open(&store, &guest, joining, &first_pending, pairing, &account).await;
    joining_home.create_paired(pairing).await.unwrap();
    let offer = gents_protocol::enrollment::decode_offer(&first_pending.offer_token).unwrap();
    for data in [&active_home.data, &joining_home.data] {
        let devices = recorded_devices(data).unwrap();
        for (node, address) in [
            (host.node_identity.did(), offer.server_ticket.as_str()),
            (
                guest.node_identity.did(),
                first_pending.candidate_ticket.as_str(),
            ),
        ] {
            let device = devices.iter().find(|device| device.node == node).unwrap();
            assert_eq!(device.peer_address.as_deref(), Some(address));
        }
    }
    for data in [&active_home.data, &joining_home.data] {
        let holding = shared_home::files_holding(data, &account_secret);
        assert!(
            holding.is_empty(),
            "the account's key in files: {holding:?}"
        );
    }

    let (backup, _) = joining_home.serve().await.unwrap();
    let backup_hosted = backup.embedded_vera().expect("the backup runs its node");
    assert!(!backup_hosted.is_active().await);
    assert_eq!(backup_hosted.consensus_key(), hosted.consensus_key());

    let users =
        format!("type Users @policy(id: \"{policy}\", resource: \"users\") {{ name: String }}");
    active.add_collection(&users).await.unwrap();
    let doc = add_doc(&active, &owner, "first").await;
    eventually(
        &backup,
        "the backup reads the active device's policy",
        async || backup.add_collection(&users).await.is_ok(),
    )
    .await;
    eventually(
        &backup,
        "the backup verifies the active device's document",
        async || reads_doc(&backup, &owner, &policy, &doc).await,
    )
    .await;
    assert!(!reads_doc(&backup, STRANGER, &policy, &doc).await);

    let second_home = DeviceHome::new(
        homes.path(),
        "second",
        47,
        second_guest.node_identity.clone(),
    )
    .await
    .unwrap();
    let second = ask_to_join(&host, &second_guest).await;
    let second_pending = pending(&host.node, &store, &second.request).await;
    let sealed = pair_and_seal_device(&active_home.data, &active, &owner_access, &second_pending)
        .await
        .unwrap();
    assert!(std::ptr::eq(
        hosted,
        active
            .embedded_vera()
            .expect("the active device runs its node")
    ));
    let pairing = approve_sealed_and_open(
        &store,
        &second_guest,
        second,
        &second_pending,
        sealed,
        &account,
    )
    .await;
    assert_eq!(pairing.devices().len(), 3, "{:?}", pairing.devices());
    second_home.create_paired(pairing).await.unwrap();

    let fourth_guest = test_p2p_db("sealed-pairing-fourth").await;
    wait_for_peer_identity(&fourth_guest.node).await;
    let fourth = ask_to_join(&host, &fourth_guest).await;
    let fourth_pending = pending(&host.node, &store, &fourth.request).await;
    assert!(
        matches!(
            pair_and_seal_device(&active_home.data, &active, &owner_access, &fourth_pending).await,
            Err(DocumentAcpError::TooManyDevices)
        ),
        "pairing a fourth distinct device must be refused to preserve 2-of-3 quorum intersection"
    );
    assert_eq!(
        recorded_devices(&joining_home.data).unwrap().len(),
        2,
        "a backup paired earlier keeps the list it was paired with"
    );
    let (second_backup, _) = second_home.serve().await.unwrap();
    let later = add_doc(&active, &owner, "second").await;
    eventually(
        &backup,
        "the first backup still follows after a second device paired",
        async || reads_doc(&backup, &owner, &policy, &later).await,
    )
    .await;
    eventually(
        &second_backup,
        "the second backup reads the active device's policy",
        async || second_backup.add_collection(&users).await.is_ok(),
    )
    .await;
    eventually(
        &second_backup,
        "the second backup verifies the active device's documents",
        async || {
            reads_doc(&second_backup, &owner, &policy, &doc).await
                && reads_doc(&second_backup, &owner, &policy, &later).await
        },
    )
    .await;
    for data in [&active_home.data, &second_home.data] {
        let holding = shared_home::files_holding(data, &account_secret);
        assert!(
            holding.is_empty(),
            "the account's key in files: {holding:?}"
        );
    }
    second_backup.shutdown().await.unwrap();
    drop(second_backup);
    backup.shutdown().await.unwrap();
    drop(backup);

    let (reopened, _) = joining_home.serve().await.unwrap();
    assert!(
        !reopened
            .embedded_vera()
            .expect("the backup runs its node")
            .is_active()
            .await
    );
    eventually(
        &reopened,
        "the reopened backup verifies the active device's document",
        async || reads_doc(&reopened, &owner, &policy, &doc).await,
    )
    .await;
    reopened.shutdown().await.unwrap();
    drop(reopened);

    let tampered: [(&str, Tamper); 2] = [
        ("no registration", |record| {
            record["connection"]["device"]["registration"] = serde_json::Value::Null
        }),
        ("a registration of another Node", |record| {
            record["transport"]["device_node"] = "another-node".into()
        }),
    ];
    for (what, change) in tampered {
        let held = joining_home.change_record(change).unwrap();
        let refused = joining_home.serve().await;
        joining_home.restore_record(&held).unwrap();
        assert!(refused.is_err(), "a home with {what} opened");
    }

    active.shutdown().await.unwrap();
}
