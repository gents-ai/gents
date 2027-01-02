use std::collections::BTreeSet;
use std::sync::Arc;

use defra_node::defra_pinc::parse_public_peer_addr;
use gents_store::config_client::ConfigAccess;
use gents_store::node_extension::Extensions;
use gents_store::test_support::transport::{
    test_p2p_config, wait_for_listen_addr, TestP2pAdmission,
};
use gents_store::test_support::{rows_when, TestStore};

use super::enrollment_candidate::push_enrollment_document;
use super::{
    reconcile_peer_tick, DiffOp, EmbeddedRemoteP2pAdmin, PairingDesired, PairingFilters,
    RemoteP2pAdmin,
};
use crate::operations::replication::{
    add_peer_collections, peer_replications, remove_peer_collections,
};
use crate::test_support::doubles::MockStore;

const RECIPE: &str = "type NativeRecipe { title: String }";
const LEDGER: &str = "type NativeLedger @branchable { entry: String }";
const PULLED: &str = "type NativePulled @branchable { entry: String }";
const INVITE: &str = "type NativeInvite { code: String @immutable }";
const DRAFT: &str = "type NativeDraft { text: String }";
const ROUTE_COLLECTION: &str = "PeerRegistry";

async fn node(name: &str, schemas: &[&str]) -> TestStore {
    let store = TestStore::start_configured(
        name,
        Extensions::none(),
        Arc::new(|home, builder| {
            builder.with_pinc(test_p2p_config(&TestP2pAdmission::default(), home))
        }),
    )
    .await;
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

fn names(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Two embedded nodes over the real transport: the enrollment route, native
/// replication of application collections beside it, and the teardown that
/// ends both.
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

    let enrolled = PairingDesired {
        replicator_addresses: names(&[&peer_address]),
        replicator_collections: names(&[ROUTE_COLLECTION]),
        replicator_filter: PairingFilters::new(),
        template_ids: BTreeSet::new(),
    };
    let route = MockStore::with_desired(Some(enrolled));
    let installed = reconcile_peer_tick(&home_admin, &route, &peer_id)
        .await
        .unwrap();
    assert_eq!(
        installed.ops_applied,
        vec![DiffOp::InstallReplicator(peer_address.clone())]
    );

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
    assert_eq!(added.managed_collection_count, 1);
    arrives(&peer, "NativeRecipe", "title", "before-add").await;
    arrives(&peer, "NativeLedger", "entry", "before-add").await;

    let repaired = reconcile_peer_tick(&home_admin, &route, &peer_id)
        .await
        .unwrap();
    assert!(repaired.live_route_matches, "{repaired:?}");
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
    assert_eq!(after_push.managed_collection_count, 1);

    let held = home_admin.peer_replicators().hold(&peer_id).await;
    let removed = remove_peer_collections(&home_admin, &held, &names(&["NativeRecipe"]))
        .await
        .unwrap();
    drop(held);
    assert_eq!(removed.collections, vec!["NativeLedger"]);
    assert_eq!(removed.managed_collection_count, 1);
    create(&home, "NativeRecipe", "title", "after-remove").await;
    create(&home, "NativeLedger", "entry", "after-remove").await;
    arrives(&peer, "NativeLedger", "entry", "after-remove").await;
    assert_eq!(
        values(&peer, "NativeRecipe", "title").await,
        names(&["before-add"])
    );

    *route.desired.lock().unwrap() = Ok(None);
    let revoked = reconcile_peer_tick(&home_admin, &route, &peer_id)
        .await
        .unwrap();
    assert_eq!(
        revoked.ops_applied,
        vec![DiffOp::TeardownReplicator(peer_address.clone())]
    );
    assert_eq!(home_admin.list_replicators().await.unwrap(), Vec::new());

    home_admin
        .add_replicator(
            &[peer_address],
            &[ROUTE_COLLECTION.to_owned()],
            &PairingFilters::new(),
        )
        .await
        .expect("a torn-down peer is admitted again when it enrolls again");

    home.node.shutdown().await.unwrap();
    peer.node.shutdown().await.unwrap();
}
