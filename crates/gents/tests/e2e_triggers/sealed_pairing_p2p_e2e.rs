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
use gents_p2p::p2p_reconcile::enrollment_candidate::{
    read_candidate_decision, CandidateDecisionError, PendingPairing,
};
use gents_p2p::p2p_reconcile::enrollment_offer::EnrollmentOfferIssuer;
use gents_p2p::p2p_reconcile::GraphqlEnrollmentStore;
use gents_p2p::test_support::enrollment::{
    sign_pairing_publication, signed_enrollment_offer, wait_for_peer_identity,
};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{grant_as_approver, EnrollmentApproval, EnrollmentApprovalError};
use gents_store::local::document_acp::{
    clear_pairing_journal, finish_prepared_pairing, pair_device, prepare_pairing, recorded_devices,
    resume_pairing, seal_pairing, sign_device_change, verify_pairing_registration,
    DocumentAcpError, Pairing,
};
use gents_store::test_support::shared_home::{self, account_access, account_key, DeviceHome};

use crate::support::test_p2p_db;
use gents_store::test_support::{found_on_node, TestStore};

fn loopback_pinc() -> defra_node::PincConfig {
    defra_node::PincConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        allowlist: defra_node::defra_pinc::PincAllowlistConfig::AcceptAll,
        ..Default::default()
    }
}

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

async fn ask_to_join(
    host: &TestStore,
    guest: &TestStore,
    account: &identity::Did,
) -> PendingPairing {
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
    let listen = shared_home::free_listen().unwrap();
    let pairing = PendingPairing::request(
        guest.node.clone(),
        guest.node_identity.clone(),
        account.clone(),
        &invite.token,
        listen,
    )
    .await
    .unwrap();
    assert!(pairing.signed_request().candidate_sealing_key.is_some());
    assert_eq!(
        pairing.signed_request().candidate_listen,
        Some(listen.to_string())
    );
    pairing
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
    joining: PendingPairing,
    pending: &gents_protocol::enrollment::EnrollmentRequestRecord,
    pairing: Pairing,
) -> Pairing {
    let device_key = pairing.device_key();
    let sealed = seal_pairing(pairing, pending).unwrap();
    let pairing = approve_sealed_and_open(store, guest, joining, pending, sealed).await;
    assert_eq!(pairing.device_key(), device_key);
    pairing
}

async fn approve_sealed_and_open(
    store: &GraphqlEnrollmentStore,
    guest: &TestStore,
    joining: PendingPairing,
    pending: &gents_protocol::enrollment::EnrollmentRequestRecord,
    sealed: String,
) -> Pairing {
    eprintln!("the sealed pairing takes {} characters", sealed.len());
    let candidate_request = joining.signed_request().clone();
    let (pairing, approval) = tokio::join!(
        joining.wait(),
        store.approve_request_with_sealed_answer(
            &pending.request_id,
            Duration::from_secs(3600),
            sealed.clone(),
        ),
    );
    assert_eq!(approval.unwrap().state, "approved");
    let decision = read_candidate_decision(
        &guest.node,
        guest.node_identity.as_ref(),
        &candidate_request,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(decision.sealed_answer.as_deref(), Some(sealed.as_str()));
    pairing.unwrap()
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
    let (active, url) = active_home
        .serve_with(|builder| builder.with_pinc(loopback_pinc()))
        .await
        .unwrap();
    let owner_access = account_access(&url, &account_signer, &active).unwrap();
    let bound = active
        .embedded_vera_consensus_addr()
        .expect("the active device reports where its node listens");
    assert_eq!(active_home.listen().unwrap(), bound);
    let joining_home = DeviceHome::new(homes.path(), "joining", 43, guest.node_identity.clone())
        .await
        .unwrap();

    let joining = ask_to_join(&host, &guest, &account).await;
    let store = GraphqlEnrollmentStore::new(host.node.clone(), host.node_identity.clone());
    let first_pending = pending(&host.node, &store, joining.signed_request()).await;
    let approver = ConfigAccess::local_as(
        host.node.clone(),
        identity::Did::new(host.node_identity.did()).unwrap(),
    );
    let grant = grant_as_approver(&EnrollmentApproval {
        approver: &approver,
        runtime: &approver,
        nac_owner: &approver,
        node: host.node_identity.as_ref(),
        request: &first_pending,
        expected: None,
    })
    .await;
    assert!(matches!(
        grant,
        Err(EnrollmentApprovalError::Unapprovable(
            "this request requires shared-home pairing"
        ))
    ));
    let refusal = store
        .decide_request(
            &first_pending.request_id,
            gents_protocol::enrollment::EnrollmentDecisionKind::Approved,
        )
        .await
        .unwrap_err();
    assert!(refusal
        .to_string()
        .contains("requires a sealed pairing answer"));
    assert!(joining.decision().await.unwrap().is_none());
    assert!(matches!(
        read_candidate_decision(
            &host.node,
            host.node_identity.as_ref(),
            joining.signed_request()
        )
        .await,
        Err(CandidateDecisionError::WrongCandidate)
    ));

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
    let pairing = approve_and_open(&store, &guest, joining, &first_pending, pairing).await;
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

    let (_, active_ticket) = wait_for_peer_identity(&active).await;
    // The enrollment relay and the shared home's PINC listener are separate
    // in this fixture. The backup's address book now points at the live home.
    let mut active_device = recorded_devices(&joining_home.data)
        .unwrap()
        .into_iter()
        .find(|device| device.node == host.node_identity.did())
        .unwrap();
    active_device.peer_address = Some(active_ticket);
    gents_store::local::document_acp::list_device(&joining_home.data, active_device).unwrap();

    let (backup, _) = joining_home
        .serve_with(|builder| builder.with_pinc(loopback_pinc()))
        .await
        .unwrap();
    let joining_did = joining_home.identity.did();
    let registered = gents_store::local::document_acp::transport_publisher_node(&backup)
        .unwrap()
        .unwrap();
    let local = gents_store::config_client::ConfigAccess::local_as(
        backup.clone(),
        joining_did.parse().unwrap(),
    );
    let registered_node = gents_documents::views::config::NodeList::new(joining_did)
        .doc_ids(vec![registered.clone()]);
    assert!(local.read_view(&registered_node).await.unwrap().is_empty());
    gents_p2p::pairing_restore::restore_registered_node(&joining_home.data, &backup, joining_did)
        .await
        .unwrap();
    let rows = local.read_view(&registered_node).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].doc_id, registered);
    drop(local);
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
    let second = ask_to_join(&host, &second_guest, &account).await;
    let second_pending = pending(&host.node, &store, second.signed_request()).await;
    let runtime = identity::Did::new(host.node_identity.did()).unwrap();
    let candidate = identity::Did::new(second_guest.node_identity.did()).unwrap();
    let group = gents_store::config_client::ConfigAccess::local_as(active.clone(), runtime)
        .assigned_device_group(&account)
        .await
        .unwrap()
        .unwrap();
    let node_document = owner_access
        .set_shared_device_membership(&group, &candidate, true)
        .await
        .unwrap();
    let evidence = owner_access
        .device_registration_evidence(&candidate, &node_document)
        .await
        .unwrap();
    let registration = verify_pairing_registration(&active, &candidate, evidence)
        .await
        .unwrap();
    let prepared = prepare_pairing(
        &active_home.data,
        &active,
        second_pending.clone(),
        registration,
    )
    .await
    .unwrap();
    assert_eq!(recorded_devices(&active_home.data).unwrap().len(), 2);
    let consent = sign_device_change(
        &owner_access,
        &account,
        hosted.genesis_id(),
        &prepared.device_change(),
        prepared.addition(),
    )
    .await
    .unwrap();
    let mut altered = consent.clone();
    altered.request.expires_at += 1;
    assert!(matches!(
        finish_prepared_pairing(prepared.clone(), altered, |_| async {
            panic!("invalid Vera approval must be refused before signing the publication")
        })
        .await,
        Err(DocumentAcpError::DeviceApprovalMismatch)
    ));
    assert_eq!(recorded_devices(&active_home.data).unwrap().len(), 2);
    let owner_identity = host.node_identity.clone();
    let request = second_pending.clone();
    let publication = finish_prepared_pairing(
        prepared.clone(),
        consent.clone(),
        move |sealed| async move {
            sign_pairing_publication(owner_identity.as_ref(), &request, sealed).await
        },
    )
    .await
    .unwrap();
    let retried = finish_prepared_pairing(prepared, consent, |_| async {
        panic!("retry must reuse the exact signed publication")
    })
    .await
    .unwrap();
    assert!(publication == retried);
    let resumed = resume_pairing(&active_home.data, &active, &second_pending)
        .await
        .unwrap();
    assert!(resumed.as_ref() == Some(&publication));
    assert!(std::ptr::eq(hosted, active.embedded_vera().unwrap()));
    let sealed = publication.decision.sealed_answer.unwrap();
    let pairing =
        approve_sealed_and_open(&store, &second_guest, second, &second_pending, sealed).await;
    clear_pairing_journal(&active_home.data, &second_pending).unwrap();
    assert!(resume_pairing(&active_home.data, &active, &second_pending)
        .await
        .unwrap()
        .is_none());
    assert_eq!(pairing.devices().len(), 3, "{:?}", pairing.devices());
    second_home.create_paired(pairing).await.unwrap();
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
    gents_p2p::pairing_restore::restore_registered_node(&joining_home.data, &reopened, joining_did)
        .await
        .unwrap();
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
