use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use defra_node::defra_pinc::parse_public_peer_addr;
use gents_store::config_client::ConfigAccess;
use gents_store::local::home::{wait_for_store_release, NodeConfigure};
use gents_store::node_extension::Extensions;
use gents_store::test_support::transport::{
    test_p2p_config, wait_for_listen_addr, TestP2pAdmission,
};
use gents_store::test_support::{rows_when, TestStore};

use super::enrollment_candidate::push_enrollment_document;
use super::enrollment_reconcile::test_support::{
    active_enrollment, projected_enrollment_authority, projection_with_active,
    projection_with_expired, projection_with_revoked,
};
use super::peer_admission::{admission_pass, Admissions};
use super::{ActiveEnrollment, EmbeddedRemoteP2pAdmin, PairingFilters, RemoteP2pAdmin};
use crate::operations::replication::{
    add_peer_collections, peer_replications, remove_peer_collections,
};

const RECIPE: &str = "type NativeRecipe { title: String }";
const LEDGER: &str = "type NativeLedger @branchable { entry: String }";
const PULLED: &str = "type NativePulled @branchable { entry: String }";
const INVITE: &str = "type NativeInvite { code: String @immutable }";
const DRAFT: &str = "type NativeDraft { text: String }";

fn transport() -> NodeConfigure {
    Arc::new(|home, builder| builder.with_pinc(test_p2p_config(&TestP2pAdmission::default(), home)))
}

async fn node(name: &str, schemas: &[&str]) -> TestStore {
    let store = TestStore::start_configured(name, Extensions::none(), transport()).await;
    for schema in schemas {
        store.node.add_collection(schema).await.unwrap();
    }
    store
}

fn access(store: &TestStore) -> ConfigAccess {
    let node = identity::Did::new(store.node.node_identity_did().unwrap()).unwrap();
    ConfigAccess::local_as(store.node.clone(), node)
}

async fn create(store: &TestStore, collection: &str, field: &str, value: &str) -> String {
    let created = access(store)
        .write(
            "test.native_replication",
            &format!(
                r#"mutation {{ create_{collection}(input: {{ {field}: "{value}" }}) {{ _docID }} }}"#
            ),
        )
        .await
        .unwrap();
    gents_store::graphql::created_doc_id(&created, collection).unwrap()
}

async fn arrives(store: &TestStore, collection: &str, field: &str, value: &str) {
    rows_when(
        &store.node,
        collection,
        &format!("{{ {collection} {{ {field} }} }}"),
        |data| {
            data[collection]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row[field] == value))
        },
    )
    .await;
}

async fn values(store: &TestStore, collection: &str, field: &str) -> BTreeSet<String> {
    access(store)
        .execute(&format!("{{ {collection} {{ {field} }} }}"))
        .await
        .unwrap()["data"][collection]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[field].as_str().unwrap().to_owned())
        .collect()
}

/// The peer at `address` enrolled under authorization `sequence`, which
/// begins a generation.
fn enrollment(sequence: u64, peer_id: &str, address: &str) -> ActiveEnrollment {
    let mut member = active_enrollment(sequence, "2999-01-01T00:00:00Z");
    member.request.candidate_peer = peer_id.to_owned();
    member.request.candidate_ticket = address.to_owned();
    member.decision.candidate_peer = peer_id.to_owned();
    member.revision.member_peer = peer_id.to_owned();
    member
}

async fn add_recipes(admin: &EmbeddedRemoteP2pAdmin, address: &str) {
    let held = admin.peer_replicators().hold(address).await;
    add_peer_collections(
        admin,
        &held,
        address,
        &names(&["NativeRecipe"]),
        &PairingFilters::new(),
    )
    .await
    .unwrap();
}

async fn carried(admin: &EmbeddedRemoteP2pAdmin, peer_id: &str) -> Vec<String> {
    peer_replications(admin, Some(peer_id))
        .await
        .unwrap()
        .into_iter()
        .flat_map(|replication| replication.collections)
        .collect()
}

async fn stop(store: TestStore) {
    let home = store.path().to_path_buf();
    store.node.shutdown().await.unwrap();
    drop(store);
    wait_for_store_release(&home, &home.join("data"))
        .await
        .unwrap();
}

async fn open(home: &Path) -> TestStore {
    TestStore::open_at(home, Some(transport()), Extensions::none())
        .await
        .unwrap()
}

fn names(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Two embedded nodes over the real transport: the admission of an enrolled
/// peer, native replication of application collections to it, and the
/// teardown that ends both.
#[nuclei::test]
async fn application_collections_replicate_natively_until_the_enrollment_ends() {
    let shared = [RECIPE, LEDGER, PULLED, INVITE];
    let home = node("native-replication-home", &[&shared[..], &[DRAFT]].concat()).await;
    let peer = node("native-replication-peer", &shared).await;
    let home_admin = EmbeddedRemoteP2pAdmin::new(home.node.clone());
    let peer_admin = EmbeddedRemoteP2pAdmin::new(peer.node.clone());
    let peer_address = wait_for_listen_addr(&peer.node).await;
    let peer_id = parse_public_peer_addr(&peer_address).unwrap().0.to_string();
    let draft_version = home
        .node
        .get_collection("NativeDraft")
        .unwrap()
        .unwrap()
        .version_id;

    let unreached = peer_admin
        .sync_collection_versions(vec![draft_version.clone()])
        .await
        .unwrap();
    assert!(unreached.confirmed.is_empty(), "{unreached:?}");
    assert_eq!(unreached.missing, vec![draft_version.clone()]);

    let member = enrollment(1, &peer_id, &peer_address);
    let (authority, enrollment) =
        projected_enrollment_authority(projection_with_active(member.clone()));
    let mut admitted = Admissions::default();
    admission_pass(&home_admin, &enrollment, None, &mut admitted).await;
    assert_eq!(
        admitted.admitted_since(&peer_id),
        Some(member.consent_since)
    );
    assert_eq!(home_admin.list_replicators().await.unwrap(), Vec::new());

    create(&home, "NativeRecipe", "title", "before-add").await;
    create(&home, "NativeLedger", "entry", "before-add").await;
    let held = home_admin.peer_replicators().hold(&peer_id).await;
    let added = add_peer_collections(
        &home_admin,
        &held,
        &peer_address,
        &names(&["NativeRecipe", "NativeLedger"]),
        &PairingFilters::new(),
    )
    .await
    .unwrap();
    drop(held);
    assert_eq!(added.collections, vec!["NativeLedger", "NativeRecipe"]);
    assert_eq!(added.managed_collection_count, 0);
    arrives(&peer, "NativeRecipe", "title", "before-add").await;
    arrives(&peer, "NativeLedger", "entry", "before-add").await;

    admission_pass(&home_admin, &enrollment, None, &mut admitted).await;
    assert_eq!(
        peer_replications(&home_admin, Some(&peer_id))
            .await
            .unwrap()[0]
            .collections,
        vec!["NativeLedger", "NativeRecipe"]
    );

    let reached = peer_admin
        .sync_collection_versions(vec![draft_version.clone()])
        .await
        .unwrap();
    assert_eq!(reached.confirmed, vec![draft_version]);
    assert!(reached.missing.is_empty(), "{reached:?}");
    assert!(peer.node.get_collection("NativeDraft").unwrap().is_some());

    create(&home, "NativePulled", "entry", "pulled").await;
    let pulled = peer_admin
        .resolve_collection_id("NativePulled")
        .await
        .unwrap()
        .unwrap();
    peer_admin
        .sync_branchable_collection(&pulled)
        .await
        .unwrap();
    arrives(&peer, "NativePulled", "entry", "pulled").await;

    let invite = create(&home, "NativeInvite", "code", "renewal").await;
    push_enrollment_document(
        &home.node,
        &peer_address,
        &peer_id,
        peer.node.node_identity_did().unwrap(),
        "NativeInvite",
        ("code", "renewal"),
        &invite,
    )
    .await
    .unwrap();
    arrives(&peer, "NativeInvite", "code", "renewal").await;
    let after_push = &peer_replications(&home_admin, Some(&peer_id))
        .await
        .unwrap()[0];
    assert_eq!(after_push.collections, vec!["NativeLedger", "NativeRecipe"]);
    assert_eq!(after_push.managed_collection_count, 0);

    let held = home_admin.peer_replicators().hold(&peer_id).await;
    let removed = remove_peer_collections(&home_admin, &held, &names(&["NativeRecipe"]))
        .await
        .unwrap();
    drop(held);
    assert_eq!(removed.collections, vec!["NativeLedger"]);
    create(&home, "NativeRecipe", "title", "after-remove").await;
    create(&home, "NativeLedger", "entry", "after-remove").await;
    arrives(&peer, "NativeLedger", "entry", "after-remove").await;
    assert_eq!(
        values(&peer, "NativeRecipe", "title").await,
        names(&["before-add"])
    );

    authority.replace(projection_with_revoked(&member));
    let mut restarted = Admissions::default();
    admission_pass(&home_admin, &enrollment, None, &mut restarted).await;
    assert_eq!(home_admin.list_replicators().await.unwrap(), Vec::new());

    authority.replace(projection_with_active(member));
    admission_pass(&home_admin, &enrollment, None, &mut restarted).await;
    let held = home_admin.peer_replicators().hold(&peer_id).await;
    add_peer_collections(
        &home_admin,
        &held,
        &peer_address,
        &names(&["NativeRecipe"]),
        &PairingFilters::new(),
    )
    .await
    .expect("a torn-down peer replicates again once it enrolls again");
    drop(held);

    home.node.shutdown().await.unwrap();
    peer.node.shutdown().await.unwrap();
}

/// A node stopped while a member's lease runs out restarts over the durable
/// replicator the earlier process added, and its first pass removes it.
#[nuclei::test]
async fn a_lease_that_ran_out_while_the_node_was_stopped_ends_replication_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let home = open(dir.path()).await;
    home.node.add_collection(RECIPE).await.unwrap();
    let peer = node("offline-expiry-peer", &[RECIPE]).await;
    let peer_address = wait_for_listen_addr(&peer.node).await;
    let peer_id = parse_public_peer_addr(&peer_address).unwrap().0.to_string();
    let member = enrollment(1, &peer_id, &peer_address);

    let home_admin = EmbeddedRemoteP2pAdmin::new(home.node.clone());
    let (_authority, enrolled) =
        projected_enrollment_authority(projection_with_active(member.clone()));
    admission_pass(&home_admin, &enrolled, None, &mut Admissions::default()).await;
    add_recipes(&home_admin, &peer_address).await;
    create(&home, "NativeRecipe", "title", "while-enrolled").await;
    arrives(&peer, "NativeRecipe", "title", "while-enrolled").await;
    drop(home_admin);
    stop(home).await;

    let home = open(dir.path()).await;
    let home_admin = EmbeddedRemoteP2pAdmin::new(home.node.clone());
    assert_eq!(carried(&home_admin, &peer_id).await, vec!["NativeRecipe"]);
    let (_authority, lapsed) = projected_enrollment_authority(projection_with_expired(&member));
    admission_pass(&home_admin, &lapsed, None, &mut Admissions::default()).await;
    assert_eq!(home_admin.list_replicators().await.unwrap(), Vec::new());

    home.node.shutdown().await.unwrap();
    peer.node.shutdown().await.unwrap();
}

/// Consent to replicate belongs to one generation: a renewal, which is a new
/// request, keeps it, and an enrollment that follows a revocation starts with
/// none, even when no pass ran between the two.
#[nuclei::test]
async fn an_enrollment_after_a_revocation_starts_with_no_replication() {
    let home = node("generation-home", &[RECIPE]).await;
    let peer = node("generation-peer", &[RECIPE]).await;
    let home_admin = EmbeddedRemoteP2pAdmin::new(home.node.clone());
    let peer_address = wait_for_listen_addr(&peer.node).await;
    let peer_id = parse_public_peer_addr(&peer_address).unwrap().0.to_string();
    let first = enrollment(1, &peer_id, &peer_address);
    let (authority, enrolled) =
        projected_enrollment_authority(projection_with_active(first.clone()));
    let mut admitted = Admissions::default();
    admission_pass(&home_admin, &enrolled, None, &mut admitted).await;
    add_recipes(&home_admin, &peer_address).await;

    let mut renewed = enrollment(2, &peer_id, &peer_address);
    renewed.consent_since = first.consent_since;
    assert_ne!(renewed.request.request_digest, first.request.request_digest);
    authority.replace(projection_with_active(renewed.clone()));
    admission_pass(&home_admin, &enrolled, None, &mut admitted).await;
    assert_eq!(carried(&home_admin, &peer_id).await, vec!["NativeRecipe"]);

    authority.replace(projection_with_revoked(&renewed));
    let second = enrollment(4, &peer_id, &peer_address);
    authority.replace(projection_with_active(second.clone()));
    admission_pass(&home_admin, &enrolled, None, &mut admitted).await;
    assert_eq!(home_admin.list_replicators().await.unwrap(), Vec::new());
    assert_eq!(
        admitted.admitted_since(&peer_id),
        Some(second.consent_since)
    );

    add_recipes(&home_admin, &peer_address).await;
    admission_pass(&home_admin, &enrolled, None, &mut Admissions::default()).await;
    assert_eq!(
        home_admin.list_replicators().await.unwrap(),
        Vec::new(),
        "a restarted process drops a replicator older than the unreceipted enrollment"
    );

    home.node.shutdown().await.unwrap();
    peer.node.shutdown().await.unwrap();
}
