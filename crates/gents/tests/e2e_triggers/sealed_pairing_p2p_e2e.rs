//! A device joins a shared home through the enrolment exchange itself: its
//! signed request names a one-time key and where it listens, the active
//! device, whose client holds the account's key, registers the joining
//! device's Node, seals the pairing with that registration into its signed
//! approval, and the joining device opens it and creates its home from it as
//! any new home is created, checking the registration. The home opens as a
//! backup that catches up and verifies the active device's writes, again
//! after it is closed and reopened, and a home whose recorded registration
//! or scope was changed does not open.

use std::time::Duration;

use acp::{DocumentPermission, Identity};
use defra_node::QueryRequest;
use gents_p2p::p2p_reconcile::enrollment_candidate::request_enrollment_sealed_to;
use gents_p2p::p2p_reconcile::enrollment_offer::EnrollmentOfferIssuer;
use gents_p2p::p2p_reconcile::enrollment_rows::EnrollmentDecisionRow;
use gents_p2p::p2p_reconcile::GraphqlEnrollmentStore;
use gents_p2p::test_support::enrollment::{signed_enrollment_offer, wait_for_peer_identity};
use gents_store::local::document_acp::{open_pairing, pair_device, seal_pairing, PairingKey};
use gents_store::test_support::shared_home::{self, account_access, account_key, DeviceHome};
use tokio::time::Instant;

use crate::support::test_p2p_db;

/// A change to a home's record that its open must refuse.
type Tamper = fn(&mut serde_json::Value);

const NETWORK_ID: &str = "net-sealed-pairing";
const STRANGER: &str = "did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR";
const PATIENCE: Duration = Duration::from_secs(150);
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

async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    found(what, || {
        let next = check();
        async move { next.await.then_some(()) }
    })
    .await
}

async fn found<T, F, Fut>(what: &str, mut look: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(found) = look().await {
            return found;
        }
        assert!(Instant::now() < deadline, "{what} within {PATIENCE:?}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approved_request_carries_the_pairing_sealed_to_the_joining_device() {
    let _p2p_guard = super::P2P_E2E_LOCK.lock().await;
    let host = test_p2p_db("sealed-pairing-host").await;
    let guest = test_p2p_db("sealed-pairing-guest").await;
    wait_for_peer_identity(&host.node).await;
    wait_for_peer_identity(&guest.node).await;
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
    let owner = account_access(&url, &account_signer, &active).unwrap();
    let dial = active_home.listen().unwrap();
    let joining_home = DeviceHome::new(homes.path(), "joining", 43, guest.node_identity.clone())
        .await
        .unwrap();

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
    assert_eq!(request.candidate_sealing_key, Some(key.public_key()));
    assert_eq!(request.candidate_listen, Some(listen.to_string()));

    let store = GraphqlEnrollmentStore::new(host.node.clone(), host.node_identity.clone());
    let pending = found("the request reaches the active device", || async {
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
    assert_eq!(pending, request, "the request arrives as it was signed");

    let (pairing, (active, _)) =
        pair_device(&active_home.data, active, &owner, &pending, dial, |node| {
            let active_home = &active_home;
            async move {
                node.shutdown().await?;
                drop(node);
                active_home.serve().await
            }
        })
        .await
        .unwrap();
    let device_key = pairing.device_key();
    let sealed = seal_pairing(pairing, &pending).unwrap();
    eprintln!("the sealed pairing takes {} characters", sealed.len());
    let approval = store
        .approve_request_with_sealed_answer(
            &pending.request_id,
            Duration::from_secs(3600),
            sealed.clone(),
        )
        .await
        .unwrap();
    assert_eq!(approval.state, "approved");

    let decision = found("the approval reaches the joining device", || async {
        let response = gents_store::graphql::graphql_with_transaction_retry(
            &guest.node,
            DECISION_QUERY,
            "observe the sealed approval",
        )
        .await
        .unwrap();
        gents_store::graphql::rows::<EnrollmentDecisionRow>(&response, "NetworkEnrollmentDecision")
            .unwrap()
            .into_iter()
            .find(|row| row.request_id == request.request_id)
            .map(|row| row.to_record().unwrap())
    })
    .await;
    assert_eq!(decision.sealed_answer.as_deref(), Some(sealed.as_str()));

    let pairing = open_pairing(
        key,
        &request,
        &decision,
        &account,
        guest.node_identity.as_ref(),
    )
    .await
    .unwrap();
    assert_eq!(pairing.device_key(), device_key);
    joining_home.create_paired(pairing).await.unwrap();
    for data in [&active_home.data, &joining_home.data] {
        let holding = shared_home::files_holding(data, &account_secret);
        assert!(
            holding.is_empty(),
            "the account's key in files: {holding:?}"
        );
    }

    let (backup, _) = joining_home.serve().await.unwrap();
    let hosted = backup.embedded_vera().expect("the backup runs its node");
    assert!(!hosted.is_active().await);
    assert_eq!(
        hosted.consensus_key(),
        active.embedded_vera().expect("node").consensus_key()
    );

    let owner = active
        .vera_acp()
        .expect("access control")
        .self_did()
        .expect("actor")
        .to_owned();
    let policy = active
        .vera_acp()
        .expect("access control")
        .add_policy(&owner, POLICY, None)
        .await
        .unwrap();
    let users =
        format!("type Users @policy(id: \"{policy}\", resource: \"users\") {{ name: String }}");
    active.add_collection(&users).await.unwrap();
    let response = active
        .execute_request(
            QueryRequest::new("mutation { add_Users(input: {name: \"first\"}) { _docID } }")
                .with_identity(Some(identity::Did::new(&owner).unwrap())),
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    let doc = response.data.expect("data")["add_Users"][0]["_docID"]
        .as_str()
        .expect("document ID")
        .to_owned();
    eventually("the backup reads the active device's policy", || async {
        backup.add_collection(&users).await.is_ok()
    })
    .await;
    eventually(
        "the backup verifies the active device's document",
        || async { reads_doc(&backup, &owner, &policy, &doc).await },
    )
    .await;
    assert!(!reads_doc(&backup, STRANGER, &policy, &doc).await);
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
        "the reopened backup verifies the active device's document",
        || async { reads_doc(&reopened, &owner, &policy, &doc).await },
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
